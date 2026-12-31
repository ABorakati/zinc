//! Host side of `zinc:plugin/chat` (`plugin-api/wit/chat.wit`): the ready-made prompts plugins offer
//! in AI Chat. The registry only holds text; AI Chat reads it, and no plugin is called.

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde_json::Value;
use zn_base::wake_signal::WakeSignal;

use crate::plugin_text::{clean_label, clean_text};
use crate::sandbox::ComponentImportError;

pub const MAX_PROMPTS_PER_PLUGIN: usize = 32;
pub const MAX_PROMPT_ID_CHARS: usize = 64;
pub const MAX_PROMPT_TITLE_CHARS: usize = 80;
pub const MAX_PROMPT_TEXT_CHARS: usize = 2_000;

/// One prompt, cleaned and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPrompt {
    pub id: String,
    pub title: String,
    /// Name of one of Zinc's icons.
    pub icon: Option<String>,
    pub text: String,
}

/// The prompts of all plugins. Clones share them.
#[derive(Clone, Default)]
pub struct ChatPrompts {
    prompts: Arc<Mutex<BTreeMap<String, Arc<[ChatPrompt]>>>>,
    revision: Arc<AtomicU64>,
    news: Arc<OnceLock<Arc<WakeSignal>>>,
}

impl ChatPrompts {
    fn held(&self) -> MutexGuard<'_, BTreeMap<String, Arc<[ChatPrompt]>>> {
        self.prompts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `news` is raised with every change.
    pub fn tell_with(&self, news: Arc<WakeSignal>) {
        let _ = self.news.set(news);
    }

    /// Goes up with every change, so that a reader knows without a lock whether to look again.
    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    /// Plugin id and prompts, by plugin id.
    pub fn list(&self) -> Vec<(String, Arc<[ChatPrompt]>)> {
        self.held().iter().map(|(plugin, prompts)| (plugin.clone(), prompts.clone())).collect()
    }

    fn set(&self, plugin: &str, prompts: Vec<ChatPrompt>) {
        let mut held = self.held();
        let before = held.remove(plugin);
        let changed = before.as_deref().unwrap_or_default() != prompts;
        if !prompts.is_empty() {
            held.insert(plugin.to_owned(), prompts.into());
        }
        if changed {
            self.revision.fetch_add(1, Ordering::Release);
            if let Some(news) = self.news.get() {
                news.raise();
            }
        }
    }

    /// The plugin stopped.
    pub(crate) fn clear(&self, plugin: &str) {
        self.set(plugin, Vec::new());
    }

    /// `chat.<func>`. `localize` turns a `localized-string` into text.
    pub(crate) fn call(
        &self,
        plugin: &str,
        func: &str,
        args: &[Value],
        localize: impl Fn(&Value) -> String,
    ) -> Result<Value, ComponentImportError> {
        if func != "set-prompts" {
            return Err(ComponentImportError::wit("unavailable", format!("chat.{func}")));
        }
        let list = args
            .first()
            .and_then(Value::as_array)
            .ok_or_else(|| ComponentImportError::invalid_argument("missing prompts"))?;
        if list.len() > MAX_PROMPTS_PER_PLUGIN {
            return Err(too_long(format!("at most {MAX_PROMPTS_PER_PLUGIN} prompts per plugin")));
        }
        let mut ids = HashSet::new();
        let prompts = list
            .iter()
            .map(|raw| {
                let prompt = checked(raw, &localize)?;
                if !ids.insert(prompt.id.clone()) {
                    return Err(invalid(format!("prompt id {} is used twice", prompt.id)));
                }
                Ok(prompt)
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.set(plugin, prompts);
        Ok(Value::Null)
    }
}

fn invalid(message: String) -> ComponentImportError {
    ComponentImportError::invalid_argument(message)
}

fn too_long(message: String) -> ComponentImportError {
    ComponentImportError::limit_exceeded(message)
}

fn checked(raw: &Value, localize: impl Fn(&Value) -> String) -> Result<ChatPrompt, ComponentImportError> {
    let id = raw["id"].as_str().unwrap_or_default();
    if id.is_empty() || id.chars().count() > MAX_PROMPT_ID_CHARS {
        return Err(invalid(format!("a prompt id has 1 to {MAX_PROMPT_ID_CHARS} characters")));
    }
    let title = clean_label(&localize(&raw["title"]));
    let text = clean_text(&localize(&raw["text"]));
    if title.is_empty() || text.is_empty() {
        return Err(invalid(format!("prompt {id} has no title or no text")));
    }
    for (what, value, max) in
        [("title", &title, MAX_PROMPT_TITLE_CHARS), ("text", &text, MAX_PROMPT_TEXT_CHARS)]
    {
        if value.chars().count() > max {
            return Err(too_long(format!("the {what} of prompt {id} is over {max} characters")));
        }
    }
    if text.starts_with(['/', '!']) {
        return Err(invalid(format!("the text of prompt {id} starts like a command")));
    }
    Ok(ChatPrompt { id: id.to_owned(), title, icon: icon(&raw["icon"]), text })
}

/// The name of a `builtin` icon, unless it would look like one of Zinc's own safety signs.
fn icon(raw: &Value) -> Option<String> {
    const SIGNS: &[&str] = &["shield", "lock", "key", "alert", "warning", "check"];
    let name = raw["val"].as_str().filter(|_| raw["tag"] == "builtin")?;
    let plain = !name.is_empty()
        && name.len() <= 48
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    (plain && !SIGNS.iter().any(|sign| name.contains(sign))).then(|| name.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn prompt(id: &str, title: &str, text: &str) -> Value {
        json!({ "id": id, "title": title, "icon": null, "text": text })
    }

    fn set(prompts: &ChatPrompts, plugin: &str, list: Value) -> Result<Value, ComponentImportError> {
        prompts.call(plugin, "set-prompts", &[list], |text| text.as_str().unwrap_or_default().to_owned())
    }

    fn refused(list: Value) -> String {
        let prompts = ChatPrompts::default();
        set(&prompts, "a", json!([prompt("kept", "Kept", "Kept")])).unwrap();
        let Err(ComponentImportError::Wit(error)) = set(&prompts, "a", list) else {
            panic!("not refused")
        };
        assert_eq!(prompts.list()[0].1[0].id, "kept", "all or none");
        error["tag"].as_str().unwrap().to_owned()
    }

    #[test]
    fn a_plugin_replaces_only_its_own_prompts_and_a_change_is_seen_without_a_lock() {
        let prompts = ChatPrompts::default();
        set(&prompts, "a", json!([prompt("1", "One", "Text"), prompt("2", "Two", "Text")])).unwrap();
        set(&prompts, "b", json!([prompt("1", "Other", "Text")])).unwrap();
        let revision = prompts.revision();
        set(&prompts, "a", json!([prompt("1", "One", "Text"), prompt("2", "Two", "Text")])).unwrap();
        assert_eq!(prompts.revision(), revision, "nothing changed");
        set(&prompts, "a", json!([prompt("2", "Two", "Text")])).unwrap();
        assert!(prompts.revision() > revision);
        let titles: Vec<_> = prompts.list().iter().map(|(p, l)| (p.clone(), l[0].title.clone())).collect();
        assert_eq!(titles, [("a".into(), "Two".into()), ("b".into(), "Other".to_owned())]);
        prompts.clear("a");
        set(&prompts, "b", json!([])).unwrap();
        assert!(prompts.list().is_empty());
    }

    #[test]
    fn prompts_that_could_deceive_or_flood_are_refused_as_a_whole() {
        let ok = prompt("ok", "Ok", "Ok");
        let many: Vec<_> = (0..33).map(|i| prompt(&i.to_string(), "T", "T")).collect();
        for (list, tag) in [
            (json!(many), "limit-exceeded"),
            (json!([ok, prompt("x", &"t".repeat(81), "T")]), "limit-exceeded"),
            (json!([ok, prompt("x", "T", &"t".repeat(2001))]), "limit-exceeded"),
            (json!([ok, prompt("x", "\u{202e}\u{200b} ", "T")]), "invalid-argument"),
            (json!([ok, prompt("x", "T", "\u{e0041}\n")]), "invalid-argument"),
            (json!([ok, prompt("x", "T", " \u{200b}/clear")]), "invalid-argument"),
            (json!([ok, prompt("x", "T", "\u{feff}!rm -rf")]), "invalid-argument"),
            (json!([ok, ok]), "invalid-argument"),
            (json!([prompt("", "T", "T")]), "invalid-argument"),
            (json!("none"), "invalid-argument"),
        ] {
            assert_eq!(refused(list.clone()), tag, "{list}");
        }
        assert_eq!(refused(json!([{ "id": "x" }])), "invalid-argument");
    }

    #[test]
    fn hidden_characters_and_safety_icons_are_left_out() {
        let prompts = ChatPrompts::default();
        let entry = |icon: Value| json!({ "id": "x", "title": "Al\u{202e}low", "icon": icon, "text": "a\u{e0041}\n\n\n\nb" });
        for (icon, shown) in [
            (json!({ "tag": "builtin", "val": "list-checks" }), None),
            (json!({ "tag": "builtin", "val": "book-open" }), Some("book-open")),
            (json!({ "tag": "builtin", "val": "shield-check" }), None),
            (json!({ "tag": "builtin", "val": "../../secret" }), None),
            (json!({ "tag": "svg", "val": "<svg/>" }), None),
            (Value::Null, None),
        ] {
            set(&prompts, "a", json!([entry(icon.clone())])).unwrap();
            let list = prompts.list();
            let made = &list[0].1[0];
            assert_eq!((made.title.as_str(), made.text.as_str()), ("Allow", "a\n\nb"));
            assert_eq!(made.icon.as_deref(), shown, "{icon}");
        }
    }
}
