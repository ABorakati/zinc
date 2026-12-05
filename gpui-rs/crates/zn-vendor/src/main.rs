//! `zinc-vendor`: fetch the Zotero translation code and refresh the translators, without Bun.
//!
//! ```text
//! zinc-vendor fetch [--out <dir>] [--force] [--base-url <url>]
//! zinc-vendor update-translators [--data <dir>] [--from <folder | tarball URL>]
//! ```
//!
//! `fetch` does what `core/scripts/fetch-zotero-vendor.ts` did: it downloads five Zotero repositories
//! at the commits pinned in [`PINS`] (GitHub tarballs), keeps only the files the translation code
//! reads and writes them into `core/vendor/zotero/` with a README that holds the AGPL notice and
//! the pinned commits. A folder that already has `translators/` is left alone unless `--force`.
//!
//! `update-translators` does what `core/scripts/update-translators.ts` did: it writes the newest
//! `zotero/translators` (or a local folder / another tarball URL) into `<data dir>/translators`.
//! The set is replaced only when it holds enough valid translators, so a wrong source never
//! empties the folder in use. `library.sqlite` is never touched. The data folder is `--data`, else
//! `ZN_DATA_DIR`, else `data/` in a source checkout; the app reads `<ZN_DATA_DIR>/translators`
//! before the translators that ship with it.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;

/// The Zotero repositories and the commits this build vendors. Change a commit here to move the
/// baseline.
pub const PINS: [(&str, &str); 5] = [
    ("translate", "bea5b9afc1cc424f066c38e77a42ddbef152070f"),
    ("utilities", "4051881d59c6c12d34417d4c226f37218051be90"),
    ("translators", "9d04f4b8b4e44b46782c8572fdb834147df18979"),
    ("zotero-schema", "b86c79b56479cadac3288e1f122cf34ef04e8809"),
    (
        "translation-server",
        "672d4f3b6254c3afd4d62cdeef5aed7602d84078",
    ),
];

/// Where the pinned tarballs come from: `{base}/zotero/{repo}/tar.gz/{commit}`.
pub const DEFAULT_BASE_URL: &str = "https://codeload.github.com";

/// The newest translators (GitHub's tarball of the default branch).
pub const DEFAULT_TRANSLATORS_SOURCE: &str =
    "https://api.github.com/repos/zotero/translators/tarball/master";

/// A source with fewer valid translators than this is not the translators repository.
pub const MIN_TRANSLATORS: usize = 300;

const VENDOR_MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;
const VENDOR_MAX_TAR: u64 = 1024 * 1024 * 1024;
const UPDATE_MAX_DOWNLOAD: u64 = 64 * 1024 * 1024;
const UPDATE_MAX_TAR: u64 = 256 * 1024 * 1024;

/// Agent-config folders and files in some upstream repositories: never needed here.
const SKIPPED_NAMES: [&str; 4] = [".agents", ".claude", "CLAUDE.md", "AGENTS.md"];

// ---------------------------------------------------------------------------------------- download

fn agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(8)
        .timeout_global(Some(Duration::from_secs(120)))
        .build();
    ureq::Agent::new_with_config(config)
}

fn read_capped<R: Read>(reader: &mut R, max: u64, what: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    reader
        .take(max.saturating_add(1))
        .read_to_end(&mut out)
        .with_context(|| format!("reading the {what}"))?;
    if out.len() as u64 > max {
        bail!("the {what} is larger than {max} bytes");
    }
    Ok(out)
}

fn download(url: &str, accept: Option<&str>, max: u64) -> Result<Vec<u8>> {
    let req = agent().get(url).header("User-Agent", "zinc-vendor");
    let req = match accept {
        Some(a) => req.header("Accept", a),
        None => req,
    };
    let resp = req.call().map_err(|e| anyhow!("{url}: {e}"))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        bail!("download failed: HTTP {status} from {url}");
    }
    let mut reader = resp.into_body().into_reader();
    read_capped(&mut reader, max, "download")
}

/// Gunzip with a running size check, so a small archive cannot expand without limit.
fn gunzip_capped(gz: &[u8], max: u64) -> Result<Vec<u8>> {
    let mut dec = GzDecoder::new(gz);
    read_capped(&mut dec, max, "unpacked archive")
}

// ------------------------------------------------------------------------------------------- tar

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

/// A name that could leave the folder (or is not a plain relative path) is never written.
fn safe_tar_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\\')
        && !name.contains(':')
        && !name.starts_with('/')
        && !name.split('/').any(|part| part == "..")
}

/// The regular files of a (gunzipped) tar archive as `(path, bytes)`. Reads ustar headers, GNU long
/// names (`L`) and pax `path=` records (`x`), which GitHub uses for long names.
pub fn read_tar(tar: &[u8]) -> Vec<(String, &[u8])> {
    let mut out = Vec::new();
    let mut long_name: Option<String> = None;
    let mut off = 0usize;
    while off + 512 <= tar.len() {
        let header = &tar[off..off + 512];
        if header.iter().all(|b| *b == 0) {
            break;
        }
        let mut name = cstr(&header[0..100]);
        let prefix = cstr(&header[345..500]);
        if !prefix.is_empty() {
            name = format!("{prefix}/{name}");
        }
        let size = usize::from_str_radix(cstr(&header[124..136]).trim(), 8).unwrap_or(0);
        let kind = header[156];
        let body_start = off + 512;
        let body_end = body_start.saturating_add(size).min(tar.len());
        let body = &tar[body_start.min(tar.len())..body_end];
        off = body_start.saturating_add(size.div_ceil(512) * 512);

        match kind {
            b'L' => {
                long_name = Some(cstr(body));
                continue;
            }
            b'x' | b'g' => {
                // pax header: "<len> path=<name>\n"
                if kind == b'x' {
                    let text = String::from_utf8_lossy(body);
                    if let Some(found) = text
                        .lines()
                        .find_map(|l| l.split_once(" path=").map(|(_, p)| p.to_owned()))
                    {
                        long_name = Some(found);
                    }
                }
                continue;
            }
            _ => {}
        }
        if let Some(long) = long_name.take() {
            name = long;
        }
        if (kind == b'0' || kind == 0) && safe_tar_name(&name) {
            out.push((name, body));
        }
    }
    out
}

/// `(root, rest)` of a tarball path: GitHub puts everything under `<repo>-<sha>/`.
fn split_root(path: &str) -> Option<(&str, &str)> {
    let (root, rest) = path.split_once('/')?;
    (!rest.is_empty()).then_some((root, rest))
}

// -------------------------------------------------------------------------------------- vendoring

/// Where a file of `repo` goes in the vendor folder, or `None` when it is not needed.
fn vendor_destination(repo: &str, rel: &str) -> Option<String> {
    if rel.split('/').any(|part| SKIPPED_NAMES.contains(&part)) {
        return None;
    }
    let top_level = !rel.contains('/');
    match repo {
        "translate" => {
            if rel.starts_with("src/") || rel == "COPYING" {
                Some(format!("translate/{rel}"))
            } else {
                None
            }
        }
        "utilities" => {
            if (top_level && (rel.ends_with(".js") || rel == "COPYING"))
                || rel.starts_with("resource/")
            {
                Some(format!("utilities/{rel}"))
            } else {
                None
            }
        }
        "translators" => {
            if top_level && (rel.ends_with(".js") || rel == "deleted.txt") {
                Some(format!("translators/{rel}"))
            } else {
                None
            }
        }
        "zotero-schema" => (rel == "schema.json").then(|| "zotero-schema/schema.json".to_owned()),
        "translation-server" => (rel == "COPYING").then(|| "translation-server/COPYING".to_owned()),
        _ => None,
    }
}

/// The vendored files of one repository tarball (already gunzipped).
fn select_repo_files(repo: &str, tar: &[u8]) -> Vec<(String, Vec<u8>)> {
    read_tar(tar)
        .into_iter()
        .filter_map(|(path, bytes)| {
            let (_root, rel) = split_root(&path)?;
            let dest = vendor_destination(repo, rel)?;
            Some((dest, bytes.to_vec()))
        })
        .collect()
}

fn vendor_readme() -> String {
    let mut lines = vec![
        "# Vendored Zotero translation code".to_owned(),
        String::new(),
        "Fetched by `zinc-vendor fetch` (the pinned commits are in `gpui-rs/crates/zn-vendor/src/main.rs`).".to_owned(),
        String::new(),
        "NOTICE: everything in this folder is part of Zotero and is licensed under the GNU Affero General Public License, version 3".to_owned(),
        "(see `COPYING` in each subfolder). Zotero is Copyright (c) Corporation for Digital Scholarship, Vienna, Virginia, USA, and the".to_owned(),
        "Center for History and New Media, George Mason University. Individual translators carry their own authors and the AGPL header.".to_owned(),
        String::new(),
    ];
    for (repo, commit) in PINS {
        lines.push(format!(
            "- {repo}: https://github.com/zotero/{repo} @ {commit}"
        ));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Put every repository's selected files into one `(path, bytes)` list, in the vendor layout.
fn assemble_vendor(
    repos: BTreeMap<String, Vec<(String, Vec<u8>)>>,
) -> Result<Vec<(String, Vec<u8>)>> {
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for (_repo, list) in repos {
        for (dest, bytes) in list {
            files.insert(dest, bytes);
        }
    }
    for required in [
        "translate/COPYING",
        "zotero-schema/schema.json",
        "translation-server/COPYING",
    ] {
        if !files.contains_key(required) {
            bail!("the downloaded code has no {required}");
        }
    }
    if !files.keys().any(|k| k.starts_with("translate/src/")) {
        bail!("the downloaded code has no translate/src");
    }
    // The translators repository has no licence file of its own.
    let copying = files["translate/COPYING"].clone();
    files.insert("translators/COPYING".to_owned(), copying);
    files.insert("README.md".to_owned(), vendor_readme().into_bytes());
    Ok(files.into_iter().collect())
}

fn write_tree(root: &Path, files: &[(String, Vec<u8>)]) -> Result<()> {
    for (rel, bytes) in files {
        let mut path = root.to_path_buf();
        for part in rel.split('/') {
            path.push(part);
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
        }
        fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
    }
    Ok(())
}

/// Swap `staging` in for `target` (the old one is kept until the new one is in place).
fn swap_dirs(staging: &Path, target: &Path, tag: &str) -> Result<()> {
    let old = sibling(target, &format!("old-{tag}"));
    let _ = fs::remove_dir_all(&old);
    let had_old = target.exists();
    if had_old {
        fs::rename(target, &old).with_context(|| format!("moving {} aside", target.display()))?;
    }
    if let Err(e) = fs::rename(staging, target) {
        if had_old {
            let _ = fs::rename(&old, target);
        }
        return Err(anyhow!(e)).with_context(|| format!("placing {}", target.display()));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(format!(".{suffix}"));
    path.with_file_name(name)
}

fn unique_tag() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}", std::process::id())
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// The vendor folder to write (replaced as a whole).
    pub out: PathBuf,
    /// Fetch again even when `out/translators` exists.
    pub force: bool,
    /// Where tarballs come from (`DEFAULT_BASE_URL` unless a test or mirror says otherwise).
    pub base_url: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchOutcome {
    /// `out/translators` was there and `force` was off: nothing downloaded.
    AlreadyPresent,
    /// The vendor folder was written; `translators` counts the translator files in it.
    Fetched { translators: usize },
}

/// URL of a repository's pinned tarball.
pub fn pinned_url(base_url: &str, repo: &str, commit: &str) -> String {
    format!(
        "{}/zotero/{repo}/tar.gz/{commit}",
        base_url.trim_end_matches('/')
    )
}

pub fn fetch_vendor(opts: &FetchOptions) -> Result<FetchOutcome> {
    if opts.out.join("translators").exists() && !opts.force {
        return Ok(FetchOutcome::AlreadyPresent);
    }
    // Download every repository at the same time; the work is waiting on the network.
    let results: Vec<(String, Result<Vec<(String, Vec<u8>)>>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = PINS
            .iter()
            .map(|(repo, commit)| {
                let url = pinned_url(&opts.base_url, repo, commit);
                scope.spawn(move || {
                    let work = || -> Result<Vec<(String, Vec<u8>)>> {
                        let gz = download(&url, None, VENDOR_MAX_DOWNLOAD)?;
                        let tar = gunzip_capped(&gz, VENDOR_MAX_TAR)?;
                        Ok(select_repo_files(repo, &tar))
                    };
                    ((*repo).to_owned(), work())
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join().unwrap_or_else(|_| {
                    (
                        "(download thread)".to_owned(),
                        Err(anyhow!("a download stopped unexpectedly")),
                    )
                })
            })
            .collect()
    });
    let mut repos = BTreeMap::new();
    for (repo, result) in results {
        repos.insert(
            repo.clone(),
            result.with_context(|| format!("fetching zotero/{repo}"))?,
        );
    }
    let files = assemble_vendor(repos)?;
    let translators = files
        .iter()
        .filter(|(p, _)| p.starts_with("translators/") && p.ends_with(".js"))
        .count();

    let parent = opts
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    fs::create_dir_all(&parent).with_context(|| format!("creating {}", parent.display()))?;
    let staging = sibling(&opts.out, &format!("new-{}", unique_tag()));
    let _ = fs::remove_dir_all(&staging);
    let written =
        write_tree(&staging, &files).and_then(|()| swap_dirs(&staging, &opts.out, &unique_tag()));
    if written.is_err() {
        let _ = fs::remove_dir_all(&staging);
    }
    written?;
    Ok(FetchOutcome::Fetched { translators })
}

// ---------------------------------------------------------------------------------- translators

#[derive(Debug, Clone)]
pub struct UpdateOptions {
    /// A new set with fewer valid translators than this is refused.
    pub min_translators: usize,
}

impl Default for UpdateOptions {
    fn default() -> Self {
        Self {
            min_translators: MIN_TRANSLATORS,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateResult {
    pub dir: PathBuf,
    pub count: usize,
    pub source: String,
    pub commit: Option<String>,
}

fn is_translator_file(name: &str) -> bool {
    name.ends_with(".js") || name == "deleted.txt"
}

fn is_http_source(source: &str) -> bool {
    let lower = source.get(..8).unwrap_or(source).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The commit hash in a tarball root folder name such as `zotero-translators-9d04f4b`.
fn commit_of_root(root: &str) -> Option<String> {
    let (_, tail) = root.rsplit_once('-')?;
    ((7..=40).contains(&tail.len())
        && tail
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| tail.to_owned())
}

type TranslatorFiles = BTreeMap<String, Vec<u8>>;

fn load_source(source: &str) -> Result<(TranslatorFiles, Option<String>)> {
    let mut files = TranslatorFiles::new();
    if !is_http_source(source) {
        let entries = fs::read_dir(source).with_context(|| format!("reading {source}"))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !name.starts_with('.') && is_translator_file(&name) && entry.path().is_file() {
                files.insert(name, fs::read(entry.path())?);
            }
        }
        return Ok((files, None));
    }
    let gz = download(
        source,
        Some("application/vnd.github+json"),
        UPDATE_MAX_DOWNLOAD,
    )?;
    let tar = gunzip_capped(&gz, UPDATE_MAX_TAR)?;
    let mut commit = None;
    for (path, bytes) in read_tar(&tar) {
        // <repo>-<sha>/<name>.js at the top level of the repository only
        let Some((root, name)) = split_root(&path) else {
            continue;
        };
        if name.contains('/') {
            continue;
        }
        if is_translator_file(name) {
            files.insert(name.to_owned(), bytes.to_vec());
        }
        if commit.is_none() {
            commit = commit_of_root(root);
        }
    }
    Ok((files, commit))
}

/// Does `.js` content start with a translator header (a JSON object with `translatorID`)?
pub fn is_valid_translator(content: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(content) else {
        return false;
    };
    let text = text.trim_start_matches('\u{feff}').trim_start();
    if !text.starts_with('{') {
        return false;
    }
    let mut stream = serde_json::Deserializer::from_str(text).into_iter::<serde_json::Value>();
    match stream.next() {
        Some(Ok(serde_json::Value::Object(header))) => header
            .get("translatorID")
            .and_then(|v| v.as_str())
            .is_some_and(|id| !id.is_empty()),
        _ => false,
    }
}

/// How many `.js` files in `dir` are valid translators.
pub fn count_valid_translators(dir: &Path) -> usize {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().ends_with(".js"))
                .filter(|e| fs::read(e.path()).is_ok_and(|bytes| is_valid_translator(&bytes)))
                .count()
        })
        .unwrap_or(0)
}

/// Write the translators of `source` into `<data_dir>/translators`, replacing the set only when the
/// new one looks right. Nothing else in `data_dir` is touched.
pub fn update_translators(
    data_dir: &Path,
    source: &str,
    opts: &UpdateOptions,
) -> Result<UpdateResult> {
    let (files, commit) = load_source(source)?;
    let target = data_dir.join("translators");
    fs::create_dir_all(data_dir).with_context(|| format!("creating {}", data_dir.display()))?;
    let tag = unique_tag();
    let staging = data_dir.join(format!("translators.new-{tag}"));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    let run = || -> Result<usize> {
        for (name, bytes) in &files {
            fs::write(staging.join(name), bytes).with_context(|| format!("writing {name}"))?;
        }
        let count = count_valid_translators(&staging);
        if count < opts.min_translators {
            bail!("only {count} valid translators in {source}; not replacing the current set");
        }
        let info = serde_json::json!({
            "source": source,
            "commit": commit,
            "fetchedAt": utc_timestamp_iso8601(),
            "count": count,
        });
        fs::write(
            staging.join(".source.json"),
            format!("{}\n", serde_json::to_string_pretty(&info)?),
        )?;
        swap_dirs(&staging, &target, &tag)?;
        Ok(count)
    };
    let result = run();
    let _ = fs::remove_dir_all(&staging);
    Ok(UpdateResult {
        dir: target,
        count: result?,
        source: source.to_owned(),
        commit,
    })
}

// ------------------------------------------------------------------------------------------ main

fn repo_root() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    cwd.ancestors()
        .find(|dir| dir.join("core").join("native").is_dir() && dir.join("gpui-rs").is_dir())
        .map(Path::to_path_buf)
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn usage() -> &'static str {
    "usage:\n  zinc-vendor fetch [--out <dir>] [--force] [--base-url <url>]\n  zinc-vendor update-translators [--data <dir>] [--from <folder | tarball URL>]"
}

fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("fetch") => {
            let out = flag_value(args, "--out")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    repo_root()
                        .unwrap_or_else(|| PathBuf::from("."))
                        .join("core")
                        .join("vendor")
                        .join("zotero")
                });
            let opts = FetchOptions {
                out: out.clone(),
                force: args.iter().any(|a| a == "--force"),
                base_url: flag_value(args, "--base-url")
                    .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned()),
            };
            match fetch_vendor(&opts)? {
                FetchOutcome::AlreadyPresent => println!(
                    "{} already has the vendored code (pass --force to fetch it again)",
                    out.display()
                ),
                FetchOutcome::Fetched { translators } => println!(
                    "vendored Zotero translation code -> {} ({translators} translators)",
                    out.display()
                ),
            }
            Ok(())
        }
        Some("update-translators") => {
            let data = flag_value(args, "--data")
                .map(PathBuf::from)
                .or_else(|| {
                    std::env::var_os("ZN_DATA_DIR")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                })
                .or_else(|| repo_root().map(|root| root.join("data")))
                .ok_or_else(|| anyhow!("no data folder: pass --data <dir> or set ZN_DATA_DIR"))?;
            let source =
                flag_value(args, "--from").unwrap_or_else(|| DEFAULT_TRANSLATORS_SOURCE.to_owned());
            println!(
                "Updating translators in {} from {source}",
                data.join("translators").display()
            );
            let r = update_translators(&data, &source, &UpdateOptions::default())?;
            match r.commit {
                Some(c) => println!("Done: {} translators (zotero/translators {c}).", r.count),
                None => println!("Done: {} translators.", r.count),
            }
            Ok(())
        }
        _ => bail!("{}", usage()),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Err(e) = run(&args) {
        eprintln!("zinc-vendor: {e:#}");
        std::process::exit(1);
    }
}

/// The current UTC time as `YYYY-MM-DDTHH:MM:SS.mmmZ`. A copy of `zn_ui_theme::telemetry::utc_timestamp_iso8601`, so that
/// this tool does not pull in the GPUI tree.
fn utc_timestamp_iso8601() -> String {
    let dur = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let total_secs = dur.as_secs() as i64;
    let millis = dur.subsec_millis();
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let (hour, min, sec) = (
        secs_of_day / 3600,
        (secs_of_day % 3600) / 60,
        secs_of_day % 60,
    );
    // Howard Hinnant's civil-from-days algorithm
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("zinc-vendor-test-{tag}-{}", unique_tag()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn octal(value: usize, width: usize) -> Vec<u8> {
        let mut s = format!("{value:0w$o}", w = width - 1).into_bytes();
        s.push(0);
        s
    }

    /// One tar entry: `kind` is the type flag byte (`b'0'` file, `b'x'` pax, `b'L'` GNU long name).
    fn tar_entry(name: &str, kind: u8, data: &[u8]) -> Vec<u8> {
        let mut header = vec![0u8; 512];
        let name_bytes = name.as_bytes();
        let n = name_bytes.len().min(100);
        header[..n].copy_from_slice(&name_bytes[..n]);
        header[100..108].copy_from_slice(&octal(0o644, 8));
        header[124..136].copy_from_slice(&octal(data.len(), 12));
        header[156] = kind;
        header[257..262].copy_from_slice(b"ustar");
        let mut out = header;
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
        out
    }

    fn make_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, data) in entries {
            out.extend(tar_entry(name, b'0', data));
        }
        out.extend(vec![0u8; 1024]);
        out
    }

    fn gzip(bytes: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
        enc.write_all(bytes).unwrap();
        enc.finish().unwrap()
    }

    fn translator_js(id: &str, label: &str) -> Vec<u8> {
        format!(
            "{{\n\t\"translatorID\": \"{id}\",\n\t\"label\": \"{label}\",\n\t\"translatorType\": 4\n}}\n\nfunction detectWeb() {{}}\n"
        )
        .into_bytes()
    }

    /// A local HTTP server for `routes` (path -> body). It answers `max_requests` requests, then
    /// stops. `hits` lists the paths asked for, in order.
    struct FakeServer {
        base: String,
        hits: Arc<Mutex<Vec<String>>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl FakeServer {
        fn start(routes: BTreeMap<String, Vec<u8>>, max_requests: usize) -> Self {
            let server = tiny_http::Server::http("127.0.0.1:0").expect("fake server");
            let port = server.server_addr().to_ip().expect("ip address").port();
            let hits = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&hits);
            let handle = std::thread::spawn(move || {
                for _ in 0..max_requests {
                    let Ok(request) = server.recv() else {
                        break;
                    };
                    let path = request.url().to_owned();
                    seen.lock().unwrap().push(path.clone());
                    let response = match routes.get(&path) {
                        Some(body) => tiny_http::Response::from_data(body.clone()).boxed(),
                        None => tiny_http::Response::from_string("not found")
                            .with_status_code(404)
                            .boxed(),
                    };
                    let _ = request.respond(response);
                }
            });
            Self {
                base: format!("http://127.0.0.1:{port}"),
                hits,
                handle: Some(handle),
            }
        }

        fn finish(mut self) -> Vec<String> {
            if let Some(h) = self.handle.take() {
                h.join().unwrap();
            }
            let mut hits = self.hits.lock().unwrap().clone();
            hits.sort();
            hits
        }
    }

    fn vendor_routes() -> BTreeMap<String, Vec<u8>> {
        let mut routes = BTreeMap::new();
        for (repo, commit) in PINS {
            let root = format!("{repo}-{commit}");
            let mut entries: Vec<(String, Vec<u8>)> = vec![
                (format!("{root}/README.md"), b"readme".to_vec()),
                (format!("{root}/CLAUDE.md"), b"agent notes".to_vec()),
                (format!("{root}/.agents/skills/x.md"), b"skill".to_vec()),
            ];
            match repo {
                "translate" => {
                    entries.push((
                        format!("{root}/src/translator.js"),
                        b"// translator".to_vec(),
                    ));
                    entries.push((format!("{root}/src/sub/inner.js"), b"// inner".to_vec()));
                    entries.push((format!("{root}/COPYING"), b"AGPL text".to_vec()));
                    entries.push((format!("{root}/test/skip.js"), b"// test".to_vec()));
                }
                "utilities" => {
                    entries.push((format!("{root}/utilities.js"), b"// utils".to_vec()));
                    entries.push((format!("{root}/COPYING"), b"AGPL".to_vec()));
                    entries.push((
                        format!("{root}/resource/schema/global/x.json"),
                        b"{}".to_vec(),
                    ));
                    entries.push((format!("{root}/test/skip.js"), b"// test".to_vec()));
                }
                "translators" => {
                    entries.push((format!("{root}/A.js"), translator_js("id-a", "A")));
                    entries.push((format!("{root}/B.js"), translator_js("id-b", "B")));
                    entries.push((format!("{root}/deleted.txt"), b"gone".to_vec()));
                    entries.push((format!("{root}/sub/C.js"), translator_js("id-c", "C")));
                }
                "zotero-schema" => {
                    entries.push((format!("{root}/schema.json"), b"{\"version\":1}".to_vec()));
                    entries.push((format!("{root}/other.txt"), b"other".to_vec()));
                }
                "translation-server" => {
                    entries.push((format!("{root}/COPYING"), b"AGPL ts".to_vec()));
                    entries.push((format!("{root}/src/x.js"), b"// x".to_vec()));
                }
                _ => {}
            }
            let refs: Vec<(&str, &[u8])> = entries
                .iter()
                .map(|(n, d)| (n.as_str(), d.as_slice()))
                .collect();
            routes.insert(
                format!("/zotero/{repo}/tar.gz/{commit}"),
                gzip(&make_tar(&refs)),
            );
        }
        routes
    }

    #[test]
    fn fetch_downloads_each_pinned_commit_and_writes_the_vendor_layout() {
        let tmp = TempDir::new("fetch");
        let server = FakeServer::start(vendor_routes(), PINS.len());
        let out = tmp.0.join("core").join("vendor").join("zotero");
        let outcome = fetch_vendor(&FetchOptions {
            out: out.clone(),
            force: false,
            base_url: server.base.clone(),
        })
        .unwrap();
        assert_eq!(outcome, FetchOutcome::Fetched { translators: 2 });

        // Exactly the pinned commits were requested.
        let mut expected: Vec<String> = PINS
            .iter()
            .map(|(repo, commit)| format!("/zotero/{repo}/tar.gz/{commit}"))
            .collect();
        expected.sort();
        assert_eq!(server.finish(), expected);

        let has = |rel: &str| out.join(rel).is_file();
        assert!(has("translate/src/translator.js"));
        assert!(has("translate/src/sub/inner.js"));
        assert!(has("translate/COPYING"));
        assert!(has("utilities/utilities.js"));
        assert!(has("utilities/COPYING"));
        assert!(has("utilities/resource/schema/global/x.json"));
        assert!(has("translators/A.js"));
        assert!(has("translators/B.js"));
        assert!(has("translators/deleted.txt"));
        assert!(has("translators/COPYING"));
        assert!(has("zotero-schema/schema.json"));
        assert!(has("translation-server/COPYING"));
        assert!(has("README.md"));
        // Not selected: other files, nested translators, agent notes.
        assert!(!has("translate/test/skip.js"));
        assert!(!has("utilities/test/skip.js"));
        assert!(!has("translators/sub/C.js"));
        assert!(!has("translators/README.md"));
        assert!(!has("zotero-schema/other.txt"));
        assert!(!has("translation-server/src/x.js"));
        assert!(!out.join("translate").join("CLAUDE.md").exists());
        assert!(!out.join("translate").join(".agents").exists());
        assert_eq!(
            fs::read(out.join("translators/COPYING")).unwrap(),
            b"AGPL text"
        );

        // The README records every pin.
        let readme = fs::read_to_string(out.join("README.md")).unwrap();
        for (repo, commit) in PINS {
            assert!(
                readme.contains(&format!(
                    "- {repo}: https://github.com/zotero/{repo} @ {commit}"
                )),
                "{readme}"
            );
        }
        assert!(readme.contains("GNU Affero General Public License"));
    }

    #[test]
    fn fetch_skips_a_folder_that_is_already_vendored_unless_forced() {
        let tmp = TempDir::new("skip");
        let out = tmp.0.join("zotero");
        fs::create_dir_all(out.join("translators")).unwrap();
        // The address is not listening: any download attempt would fail.
        let outcome = fetch_vendor(&FetchOptions {
            out: out.clone(),
            force: false,
            base_url: "http://127.0.0.1:9".to_owned(),
        })
        .unwrap();
        assert_eq!(outcome, FetchOutcome::AlreadyPresent);

        let forced = fetch_vendor(&FetchOptions {
            out,
            force: true,
            base_url: "http://127.0.0.1:9".to_owned(),
        });
        assert!(forced.is_err());
    }

    #[test]
    fn fetch_failure_leaves_the_existing_folder_alone() {
        let tmp = TempDir::new("fail");
        let out = tmp.0.join("zotero");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("keep.txt"), "keep").unwrap();
        // Only one of the five tarballs exists: the rest are 404.
        let mut routes = BTreeMap::new();
        let (repo, commit) = PINS[0];
        routes.insert(
            format!("/zotero/{repo}/tar.gz/{commit}"),
            gzip(&make_tar(&[("x/COPYING", b"c")])),
        );
        let server = FakeServer::start(routes, PINS.len());
        let err = fetch_vendor(&FetchOptions {
            out: out.clone(),
            force: true,
            base_url: server.base.clone(),
        })
        .unwrap_err();
        let _ = server.finish();
        assert!(format!("{err:#}").contains("404"), "{err:#}");
        assert_eq!(fs::read_to_string(out.join("keep.txt")).unwrap(), "keep");
        assert!(!out.join("translators").exists());
    }

    #[test]
    fn update_translators_replaces_the_set_and_records_the_commit() {
        let tmp = TempDir::new("update");
        let data = tmp.0.join("data");
        fs::create_dir_all(data.join("translators")).unwrap();
        fs::write(
            data.join("translators").join("Stale.js"),
            translator_js("stale", "Stale"),
        )
        .unwrap();
        fs::write(data.join("library.sqlite"), "not touched").unwrap();

        let root = "zotero-translators-0123abc";
        let tar = make_tar(&[
            (&format!("{root}/A.js"), &translator_js("id-a", "A")),
            (&format!("{root}/B.js"), &translator_js("id-b", "B")),
            (&format!("{root}/deleted.txt"), b"gone"),
            (&format!("{root}/README.md"), b"readme"),
            (&format!("{root}/sub/C.js"), &translator_js("id-c", "C")),
        ]);
        let mut routes = BTreeMap::new();
        routes.insert("/tarball/master".to_owned(), gzip(&tar));
        let server = FakeServer::start(routes, 1);
        let source = format!("{}/tarball/master", server.base);

        let r = update_translators(&data, &source, &UpdateOptions { min_translators: 2 }).unwrap();
        let _ = server.finish();
        assert_eq!(r.count, 2);
        assert_eq!(r.commit.as_deref(), Some("0123abc"));
        let dir = data.join("translators");
        assert!(dir.join("A.js").is_file());
        assert!(dir.join("B.js").is_file());
        assert!(dir.join("deleted.txt").is_file());
        assert!(!dir.join("Stale.js").exists(), "the old set is replaced");
        assert!(!dir.join("README.md").exists());
        assert!(!dir.join("sub").exists());
        let info: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join(".source.json")).unwrap()).unwrap();
        assert_eq!(info["commit"], "0123abc");
        assert_eq!(info["count"], 2);
        assert_eq!(info["source"], source.as_str());
        assert_eq!(
            fs::read_to_string(data.join("library.sqlite")).unwrap(),
            "not touched"
        );
        // No staging or aside folders are left behind.
        let leftovers: Vec<String> = fs::read_dir(&data)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".new-") || n.contains(".old-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn update_translators_refuses_a_source_with_too_few_translators() {
        let tmp = TempDir::new("few");
        let data = tmp.0.join("data");
        fs::create_dir_all(data.join("translators")).unwrap();
        fs::write(
            data.join("translators").join("Keep.js"),
            translator_js("keep", "Keep"),
        )
        .unwrap();
        let source = tmp.0.join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("One.js"), translator_js("one", "One")).unwrap();
        fs::write(source.join("NotATranslator.js"), "console.log(1)").unwrap();

        let err = update_translators(
            &data,
            &source.to_string_lossy(),
            &UpdateOptions { min_translators: 2 },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("only 1 valid translators"),
            "{err}"
        );
        assert!(data.join("translators").join("Keep.js").is_file());
        assert!(!data.join("translators").join("One.js").exists());
    }

    #[test]
    fn update_translators_reads_a_local_folder() {
        let tmp = TempDir::new("local");
        let data = tmp.0.join("data");
        let source = tmp.0.join("source");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("One.js"), translator_js("one", "One")).unwrap();
        fs::write(source.join("Two.js"), translator_js("two", "Two")).unwrap();
        fs::write(source.join(".hidden.js"), translator_js("hidden", "Hidden")).unwrap();
        fs::write(source.join("notes.txt"), "x").unwrap();
        let r = update_translators(
            &data,
            &source.to_string_lossy(),
            &UpdateOptions { min_translators: 2 },
        )
        .unwrap();
        assert_eq!(r.count, 2);
        assert_eq!(r.commit, None);
        assert!(data.join("translators").join("One.js").is_file());
        assert!(!data.join("translators").join(".hidden.js").exists());
        assert!(!data.join("translators").join("notes.txt").exists());
    }

    #[test]
    fn tar_reader_handles_long_names_and_drops_unsafe_paths() {
        let long = format!("root/{}", "d/".repeat(80) + "file.js");
        let pax = format!("{} path={long}\n", 0);
        let mut tar = Vec::new();
        tar.extend(tar_entry("PaxHeader", b'x', pax.as_bytes()));
        tar.extend(tar_entry("truncated", b'0', b"long body"));
        tar.extend(tar_entry("L-header", b'L', b"root/gnu-long.js\0"));
        tar.extend(tar_entry("ignored", b'0', b"gnu body"));
        tar.extend(tar_entry("root/../escape.js", b'0', b"bad"));
        tar.extend(tar_entry("/abs.js", b'0', b"bad"));
        tar.extend(tar_entry("root\\win.js", b'0', b"bad"));
        tar.extend(tar_entry("root/dir", b'5', b""));
        tar.extend(tar_entry("root/ok.js", b'0', b"ok"));
        tar.extend(vec![0u8; 1024]);
        let files = read_tar(&tar);
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec![long.as_str(), "root/gnu-long.js", "root/ok.js"]);
        assert_eq!(files[0].1, b"long body");
        assert_eq!(files[1].1, b"gnu body");
    }

    #[test]
    fn download_cap_stops_an_oversized_archive() {
        let big = gzip(&vec![b'a'; 100_000]);
        let err = gunzip_capped(&big, 1000).unwrap_err();
        assert!(err.to_string().contains("larger than 1000 bytes"), "{err}");
        let small = gunzip_capped(&gzip(b"hello"), 1000).unwrap();
        assert_eq!(small, b"hello");
    }

    #[test]
    fn translator_header_check() {
        assert!(is_valid_translator(&translator_js("x", "X")));
        assert!(!is_valid_translator(b"function f() {}"));
        assert!(!is_valid_translator(b"{\"label\":\"no id\"}\n"));
        assert!(!is_valid_translator(b"{ broken"));
    }
}
