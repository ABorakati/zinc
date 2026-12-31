//! The `zinc` command, run by the assistant of Zinc's own AI Chat.
//!
//! The command changes the library without a question, because the person typed it. The assistant
//! can run it too, and then Zinc asks first, as for the tools it gives the assistant. Two hints say
//! who runs it: a mark that Zinc leaves in the environment of the assistant it starts, which the
//! programs under it inherit, and the programs above the command, where Zinc's window is one.
//!
//! This is for assistants that behave normally. One that wants to get around it can: it runs as the
//! same user, so it can remove the mark, leave its place under Zinc or write to the library itself.

use std::time::Duration;

use anyhow::Context as _;
use serde_json::{Value, json};

/// In the environment of AI Chat's assistant: the port on which Zinc's window can be asked. The
/// name has no `KEY`, `TOKEN` or `SECRET`, as some assistants hide such variables from commands.
pub const ASSISTANT_ENV: &str = "ZINC_AI_CHAT";

/// Longer than the question waits for its answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(75);
/// How long other questions may keep this one waiting.
const BUSY_TIMEOUT: Duration = Duration::from_secs(60);
const BUSY_PAUSE: Duration = Duration::from_millis(500);
/// Programs above the command that are looked at.
const MAX_PARENTS: usize = 64;

/// Whether AI Chat's assistant, or a program under it, runs this process.
pub fn run_by_assistant() -> bool {
    std::env::var_os(ASSISTANT_ENV).is_some() || is_below_zinc()
}

/// Whether Zinc is one of the programs above this one, which is itself started by `zinc`.
fn is_below_zinc() -> bool {
    let Some(own) = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.file_name()?.to_string_lossy().into_owned()))
    else {
        return false;
    };
    programs_above().iter().any(|name| *name == own)
}

/// File names of the programs above this one, nearest first.
#[cfg(target_os = "linux")]
fn programs_above() -> Vec<String> {
    let mut names = Vec::new();
    let mut pid = std::os::unix::process::parent_id();
    while pid > 1 && names.len() < MAX_PARENTS {
        // A program of another user hides its file, but not its parent.
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).unwrap_or_default();
        let name = exe.file_name().unwrap_or_default().to_string_lossy();
        // An update can replace the file of a running program.
        names.push(name.trim_end_matches(" (deleted)").to_owned());
        let Some(parent) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| parent_in_stat(&stat))
        else {
            break;
        };
        pid = parent;
    }
    names
}

/// The parent in `/proc/<pid>/stat`: `pid (name) state parent …`, where the name can hold anything.
#[cfg(target_os = "linux")]
fn parent_in_stat(stat: &str) -> Option<u32> {
    stat.rsplit_once(')')?.1.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(target_os = "macos")]
fn programs_above() -> Vec<String> {
    std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()
        .map(|out| {
            let list = String::from_utf8_lossy(&out.stdout);
            above_in_list(&list, std::os::unix::process::parent_id())
        })
        .unwrap_or_default()
}

/// Windows keeps no reliable line of parents: only the mark counts there.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn programs_above() -> Vec<String> {
    Vec::new()
}

/// Follows the parents from `pid` through lines of `pid parent /path/of/program`.
#[cfg(any(target_os = "macos", test))]
fn above_in_list(list: &str, mut pid: u32) -> Vec<String> {
    let programs: std::collections::HashMap<u32, (u32, &str)> = list
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let (parent, path) = rest.trim_start().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, (parent.parse().ok()?, path.trim())))
        })
        .collect();
    let mut names = Vec::new();
    while names.len() < MAX_PARENTS
        && let Some((parent, path)) = programs.get(&pid)
    {
        names.push(path.rsplit('/').next().unwrap_or(path).to_owned());
        pid = *parent;
    }
    names
}

/// Asks the person in Zinc's window whether the assistant may do this. An error says why not, in
/// words for the assistant.
pub fn ask(title: &str, details: &[(String, String)]) -> Result<(), String> {
    let marked = std::env::var(ASSISTANT_ENV).ok().and_then(|port| port.trim().parse().ok());
    // Zinc can have moved to its usual port since it started the assistant.
    let mut ports: Vec<u16> = marked.into_iter().collect();
    ports.push(crate::configured_api_port());
    ports.dedup();
    ask_at(&ports, title, details)
}

fn ask_at(ports: &[u16], title: &str, details: &[(String, String)]) -> Result<(), String> {
    let body = json!({ "title": title, "details": details }).to_string();
    let until = std::time::Instant::now() + BUSY_TIMEOUT;
    loop {
        // The first port on which Zinc answers.
        let Some((status, answer)) = ports.iter().find_map(|port| {
            post(*port, &body)
                .inspect_err(|err| log::debug!("zn-engine-ctl: no answer on port {port}: {err:#}"))
                .ok()
        }) else {
            return Err("Nothing was changed. Zinc has to ask the user before this change, and its \
                        window could not be reached. Use Zinc's own tools in the chat instead."
                .to_owned());
        };
        if status == 429 && std::time::Instant::now() < until {
            std::thread::sleep(BUSY_PAUSE);
            continue;
        }
        if answer["allowed"] == true {
            return Ok(());
        }
        let why = answer["error"].as_str().unwrap_or("Zinc could not ask the user.");
        return Err(format!("Nothing was changed. {why}"));
    }
}

fn post(port: u16, body: &str) -> anyhow::Result<(u16, Value)> {
    let config = ureq::Agent::config_builder()
        // It is on this computer: a proxy must never see the token.
        .proxy(None)
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(2)))
        .timeout_global(Some(ANSWER_TIMEOUT))
        .build();
    let token = crate::local_auth::load_token().context("no access token")?;
    let mut answer = ureq::Agent::new_with_config(config)
        .post(format!("http://127.0.0.1:{port}{ASK_PATH}"))
        .header("Content-Type", "application/json")
        .header("Authorization", format!("Bearer {token}"))
        .send(body)?;
    let status = answer.status().as_u16();
    let text = answer.body_mut().read_to_string()?;
    // Another program, or another version of Zinc, can have the port.
    let answer = serde_json::from_str::<Value>(&text).context("not Zinc's answer")?;
    anyhow::ensure!(answer.get("allowed").is_some(), "not Zinc's answer (HTTP {status})");
    Ok((status, answer))
}

/// Where Zinc's window is asked.
pub const ASK_PATH: &str = "/api/internal/allow-command";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_of_parents_is_read_from_a_process_list() {
        let list = "    1     0 /sbin/launchd\n  400     1 /Applications/Zinc.app/Contents/MacOS/zinc-gpui\n\
                    \x20 412   400 node\n  500   412 /bin/my shell\n  501     1 /bin/zsh\n";
        assert_eq!(above_in_list(list, 500), ["my shell", "node", "zinc-gpui", "launchd"]);
        assert_eq!(above_in_list(list, 501), ["zsh", "launchd"]);
        assert!(above_in_list(list, 9).is_empty());
        assert_eq!(above_in_list("7 7 loop", 7).len(), MAX_PARENTS, "it ends");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_tells_the_programs_above_this_one() {
        assert_eq!(parent_in_stat("12 (a) b (c)) S 34 12 12 0"), Some(34));
        assert_eq!(parent_in_stat("12 (zinc"), None);
        assert!(!programs_above().is_empty());
        assert!(!is_below_zinc(), "no test program runs under itself");
    }

    #[test]
    fn without_a_window_to_ask_nothing_is_allowed() {
        // Nothing listens on a port that was just closed.
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let why = ask_at(&[port], "Add tags", &[]).unwrap_err();
        assert!(why.starts_with("Nothing was changed."), "{why}");
    }
}
