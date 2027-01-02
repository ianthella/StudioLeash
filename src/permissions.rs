//! Per tool permission rules: Allow, Ask, Deny. Default Ask, including
//! tools this app has never seen. Rules persist in a JSON file.
//!
//! A missing or corrupt rules file, or a failed save, never widens a
//! rule: the effective rule for a tool is Ask until the file says
//! otherwise and the store can keep it that way.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// What a tool call may do. Order is the click cycle order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rule {
    Allow,
    Ask,
    Deny,
}

impl Rule {
    pub const CYCLE: [Rule; 3] = [Rule::Allow, Rule::Ask, Rule::Deny];

    pub fn next(self) -> Rule {
        match self {
            Rule::Allow => Rule::Ask,
            Rule::Ask => Rule::Deny,
            Rule::Deny => Rule::Allow,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Rule::Allow => "allow",
            Rule::Ask => "ask",
            Rule::Deny => "deny",
        }
    }

    /// Capitalised label for the UI. Always shown with a word.
    pub fn label(self) -> &'static str {
        match self {
            Rule::Allow => "Allow",
            Rule::Ask => "Ask",
            Rule::Deny => "Deny",
        }
    }

    /// Parse a rule from the file. Anything that is not exactly one of
    /// the three known words is not a rule: callers treat it as a
    /// corrupt file, never as Allow.
    pub fn parse(text: &str) -> Option<Rule> {
        match text {
            "allow" => Some(Rule::Allow),
            "ask" => Some(Rule::Ask),
            "deny" => Some(Rule::Deny),
            _ => None,
        }
    }
}

/// Longest tool name accepted from the rules file.
pub const MAX_TOOL_NAME_CHARS: usize = 256;
/// Most rule entries accepted from the rules file.
pub const MAX_RULE_ENTRIES: usize = 4096;
/// Rules file format version.
pub const RULES_VERSION: u64 = 1;

/// State of the rules file as last read or written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    /// The file did not exist. Nothing was granted, so everything is Ask.
    Missing,
    /// The file was read and every entry was understood.
    Loaded,
    /// The file could not be read or understood. Everything is Ask.
    Corrupt(String),
}

pub struct RuleStore {
    path: PathBuf,
    rules: BTreeMap<String, Rule>,
    file_state: FileState,
    /// False while a corrupt file or a failed write could lose a rule the
    /// user set. While false every Allow is treated as Ask.
    writable: bool,
    error: Option<String>,
}

impl RuleStore {
    /// Load the rules file. A missing file leaves every rule at the
    /// default Ask. A corrupt file is set aside as `<name>.corrupt` and
    /// also leaves every rule at Ask, and nothing is trusted as Allow
    /// until a save succeeds.
    pub fn load(path: PathBuf) -> Self {
        let mut store = Self {
            path,
            rules: BTreeMap::new(),
            file_state: FileState::Missing,
            writable: true,
            error: None,
        };
        let bytes = match std::fs::read(&store.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return store,
            Err(err) => {
                store.file_state =
                    FileState::Corrupt(format!("could not read the rules file: {err}"));
                store.writable = false;
                store.error = Some(store.corrupt_message());
                return store;
            }
        };
        match parse_rules(&bytes) {
            Ok(rules) => {
                store.rules = rules;
                store.file_state = FileState::Loaded;
            }
            Err(detail) => {
                store.file_state = FileState::Corrupt(detail);
                store.writable = false;
                store.preserve_corrupt();
                store.error = Some(store.corrupt_message());
            }
        }
        store
    }

    /// Build a store from rules text already in memory. Used by tests
    /// and by `load` after reading the file.
    pub fn from_text(path: PathBuf, text: &str) -> Self {
        let mut store = Self {
            path,
            rules: BTreeMap::new(),
            file_state: FileState::Missing,
            writable: true,
            error: None,
        };
        match parse_rules(text.as_bytes()) {
            Ok(rules) => {
                store.rules = rules;
                store.file_state = FileState::Loaded;
            }
            Err(detail) => {
                store.file_state = FileState::Corrupt(detail);
                store.writable = false;
                store.error = Some(store.corrupt_message());
            }
        }
        store
    }

    fn corrupt_message(&self) -> String {
        let detail = match &self.file_state {
            FileState::Corrupt(detail) => detail.clone(),
            _ => "the rules file is unusable".to_owned(),
        };
        format!(
            "Permission rules were not loaded ({detail}). Every tool asks until a rule is saved."
        )
    }

    fn preserve_corrupt(&self) {
        let corrupt_path = self.path.with_extension("json.corrupt");
        let _ = std::fs::copy(&self.path, corrupt_path);
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn file_state(&self) -> &FileState {
        &self.file_state
    }

    /// Last problem with the rules file, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// True when the rules on disk can be trusted to keep what the user
    /// sets.
    pub fn writable(&self) -> bool {
        self.writable
    }

    /// The rule as stored. Unknown tools are Ask.
    pub fn rule_for(&self, tool: &str) -> Rule {
        self.rules.get(tool).copied().unwrap_or(Rule::Ask)
    }

    /// The rule that is actually applied. While the rules file is
    /// unusable an Allow becomes Ask, so a broken or missing file can
    /// never let a call through without the user.
    pub fn effective(&self, tool: &str) -> Rule {
        let rule = self.rule_for(tool);
        if rule == Rule::Allow && !self.writable {
            Rule::Ask
        } else {
            rule
        }
    }

    /// Every known tool with the rule that is actually applied, sorted
    /// by tool name.
    pub fn tools(&self) -> Vec<(String, Rule)> {
        self.rules
            .keys()
            .map(|tool| (tool.clone(), self.effective(tool)))
            .collect()
    }

    /// True when a tool name can be kept in the rules file. The name
    /// is stored exactly as Studio sent it (RT-11), control
    /// characters included: JSON carries them escaped, and the file
    /// parser accepts them. Only a name the parser would refuse, or
    /// one past the entry cap, is turned away, so a hostile or buggy
    /// tool list can never make this app write a file it will itself
    /// call corrupt at the next start.
    fn persistable(tool: &str) -> bool {
        !tool.is_empty() && tool.chars().count() <= MAX_TOOL_NAME_CHARS
    }

    /// Record a tool Studio has sent, so it appears on the Permissions
    /// tab with the default Ask. Existing rules are left alone. A
    /// name that cannot be kept is not recorded: its calls still Ask
    /// at call time, and nothing is written that would brick the
    /// file (RT-11).
    pub fn register_tool(&mut self, tool: &str) {
        if !Self::persistable(tool) || self.rules.contains_key(tool) {
            return;
        }
        if self.rules.len() >= MAX_RULE_ENTRIES {
            return;
        }
        self.rules.insert(tool.to_owned(), Rule::Ask);
        // Best effort: a new tool with the default rule is not worth
        // shouting about, but a failed write must still block Allow.
        let _ = self.save();
    }

    /// Set one rule and persist it. Returns the save error, if any. A
    /// failed save leaves the rule stored in memory but not trusted.
    /// A name that cannot be kept in the file is refused outright, so
    /// an unsaveable Allow can never take effect (RT-11).
    pub fn set_rule(&mut self, tool: &str, rule: Rule) -> Result<(), String> {
        if !Self::persistable(tool) {
            return Err(
                "that tool name is too long to save a rule for; the tool still asks".to_owned(),
            );
        }
        self.rules.insert(tool.to_owned(), rule);
        self.save()
    }

    /// Cycle one rule: Allow, Ask, Deny, back to Allow.
    pub fn cycle_rule(&mut self, tool: &str) -> Result<Rule, String> {
        let next = self.effective(tool).next();
        self.set_rule(tool, next)?;
        Ok(next)
    }

    /// Set every known tool to the same rule.
    pub fn set_all(&mut self, rule: Rule) -> Result<(), String> {
        for value in self.rules.values_mut() {
            *value = rule;
        }
        self.save()
    }

    fn save(&mut self) -> Result<(), String> {
        let document = json!({
            "version": RULES_VERSION,
            "rules": self.rules.iter().map(|(tool, rule)| (tool.clone(), json!(rule.as_str()))).collect::<serde_json::Map<String, Value>>(),
        });
        let text = serde_json::to_string_pretty(&document)
            .map_err(|err| format!("could not build the rules file: {err}"))?;
        match write_atomic(&self.path, &text) {
            Ok(()) => {
                self.writable = true;
                self.error = None;
                if self.file_state != FileState::Loaded {
                    self.file_state = FileState::Loaded;
                }
                Ok(())
            }
            Err(detail) => {
                // The rule the user set cannot be remembered, so no
                // Allow from this process is trusted any more.
                self.writable = false;
                let message = format!(
                    "Permission rules could not be saved ({detail}). Every tool asks until the file can be written."
                );
                self.error = Some(message.clone());
                Err(message)
            }
        }
    }
}

impl std::fmt::Debug for RuleStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleStore")
            .field("path", &self.path)
            .field("rules", &self.rules)
            .field("file_state", &self.file_state)
            .field("writable", &self.writable)
            .finish_non_exhaustive()
    }
}

/// A random suffix for a staging file, so the name is never one a
/// local process could plant ahead of time (RT-14).
pub(crate) fn unique_suffix() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::SeqCst);
    let mut bytes = [0u8; 8];
    let random = getrandom::fill(&mut bytes)
        .map(|()| {
            bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        })
        .unwrap_or_default();
    format!("{}-{}-{random}", std::process::id(), n)
}

/// Create a fresh staging file beside `target` with `create_new`, so
/// a planted symlink or regular file at a predictable temp name is
/// never written through (RT-14). Returns the path and the open file.
pub(crate) fn create_staging_file(
    target: &Path,
    prefix: &str,
) -> Result<(PathBuf, std::fs::File), String> {
    use std::io;
    let dir = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty());
    if let Some(parent) = dir {
        std::fs::create_dir_all(parent).map_err(|err| format!("{}: {err}", parent.display()))?;
    }
    let dir = dir.map(Path::to_path_buf).unwrap_or_default();
    let mut last_err: Option<io::Error> = None;
    for _ in 0..16 {
        let path = dir.join(format!("{prefix}.{}", unique_suffix()));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                last_err = Some(err);
                continue;
            }
            Err(err) => {
                return Err(format!("{}: {err}", path.display()));
            }
        }
    }
    Err(format!(
        "could not create a staging file {}: {}",
        dir.join(prefix).display(),
        last_err.map(|err| err.to_string()).unwrap_or_default()
    ))
}

/// Write bytes to a unique staging file beside `target`, then rename
/// it over the target. The rename replaces a symlink at the target
/// itself rather than writing through it, and the staging name is
/// unguessable, so neither name can be planted to redirect the write
/// (RT-14).
pub(crate) fn write_atomic_bytes(target: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let prefix = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "staging".to_owned());
    let (temp, mut file) = create_staging_file(target, &prefix)?;
    let result = (|| -> Result<(), String> {
        file.write_all(bytes)
            .map_err(|err| format!("{}: {err}", temp.display()))?;
        drop(file);
        std::fs::rename(&temp, target).map_err(|err| format!("{}: {err}", target.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    write_atomic_bytes(path, text.as_bytes())
}

/// Parse rules file text. Every entry must be a known rule word for a
/// reasonable tool name, or the whole file is treated as corrupt. A
/// partly understood file is not trusted at all, so an unknown rule can
/// never be read as Allow.
pub fn parse_rules(bytes: &[u8]) -> Result<BTreeMap<String, Rule>, String> {
    let value: Value =
        serde_json::from_slice(bytes).map_err(|err| format!("not valid JSON: {err}"))?;
    let Some(object) = value.as_object() else {
        return Err("the rules file must be a JSON object".to_owned());
    };
    // The version field is required (RT-10). A file with no version
    // is not a rules file this build understands, so nothing in it
    // is trusted, exactly like a wrong version.
    let Some(version) = object.get("version") else {
        return Err("the rules file has no version".to_owned());
    };
    if version.as_u64() != Some(RULES_VERSION) {
        return Err("unsupported rules file version".to_owned());
    }
    let Some(entries) = object.get("rules").and_then(Value::as_object) else {
        return Err("the rules file has no rules object".to_owned());
    };
    if entries.len() > MAX_RULE_ENTRIES {
        return Err("the rules file has too many entries".to_owned());
    }
    let mut rules = BTreeMap::new();
    for (tool, value) in entries {
        if tool.is_empty() || tool.chars().count() > MAX_TOOL_NAME_CHARS {
            return Err("the rules file has an invalid tool name".to_owned());
        }
        let Some(text) = value.as_str() else {
            return Err("a rule in the rules file is not a string".to_owned());
        };
        let Some(rule) = Rule::parse(text) else {
            return Err("the rules file has an unknown rule".to_owned());
        };
        rules.insert(tool.clone(), rule);
    }
    Ok(rules)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_path(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "studioleash-rules-{}-{}-{}",
            std::process::id(),
            tag,
            n
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("permissions.json")
    }

    #[test]
    fn unknown_tools_default_to_ask() {
        let store = RuleStore::load(temp_path("default"));
        assert_eq!(store.rule_for("execute_luau"), Rule::Ask);
        assert_eq!(store.effective("execute_luau"), Rule::Ask);
        assert_eq!(store.file_state(), &FileState::Missing);
        assert!(store.error().is_none());
    }

    #[test]
    fn missing_file_means_ask_never_allow() {
        let store = RuleStore::load(temp_path("missing"));
        assert_eq!(store.effective("anything"), Rule::Ask);
        assert!(store.tools().is_empty());
    }

    #[test]
    fn corrupt_files_leave_everything_at_ask() {
        for text in [
            "",
            "not json at all",
            "[]",
            "{\"rules\": []}",
            "{\"version\": 99, \"rules\": {}}",
            "{\"rules\": {\"echo\": \"permit\"}}",
            "{\"rules\": {\"echo\": 1}}",
            "{\"rules\": {\"\": \"allow\"}}",
        ] {
            let store = RuleStore::from_text(temp_path("corrupt"), text);
            assert!(
                matches!(store.file_state(), FileState::Corrupt(_)),
                "{text:?} must be corrupt"
            );
            assert_eq!(store.effective("echo"), Rule::Ask, "{text:?}");
            assert!(!store.writable(), "{text:?}");
            assert!(store.error().is_some(), "{text:?}");
        }
    }

    #[test]
    fn a_corrupt_file_on_disk_is_set_aside_and_nothing_is_allowed() {
        let path = temp_path("corrupt-file");
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(&path, "{\"rules\": {\"echo\": \"allow-ish\"}}").expect("write");
        let store = RuleStore::load(path.clone());
        assert!(matches!(store.file_state(), FileState::Corrupt(_)));
        assert_eq!(store.effective("echo"), Rule::Ask);
        assert!(path.with_extension("json.corrupt").exists());
    }

    #[test]
    fn rules_persist_across_loads() {
        let path = temp_path("persist");
        let mut store = RuleStore::load(path.clone());
        store.set_rule("execute_luau", Rule::Deny).expect("save");
        store.set_rule("screen_capture", Rule::Allow).expect("save");
        store.set_rule("echo", Rule::Ask).expect("save");
        drop(store);

        let reloaded = RuleStore::load(path.clone());
        assert_eq!(reloaded.file_state(), &FileState::Loaded);
        assert_eq!(reloaded.effective("execute_luau"), Rule::Deny);
        assert_eq!(reloaded.effective("screen_capture"), Rule::Allow);
        assert_eq!(reloaded.effective("echo"), Rule::Ask);
        assert_eq!(reloaded.effective("never_seen"), Rule::Ask);
        assert_eq!(
            reloaded.tools(),
            vec![
                ("echo".to_owned(), Rule::Ask),
                ("execute_luau".to_owned(), Rule::Deny),
                ("screen_capture".to_owned(), Rule::Allow),
            ]
        );
    }

    #[test]
    fn cycle_walks_allow_ask_deny_and_wraps() {
        assert_eq!(Rule::Allow.next(), Rule::Ask);
        assert_eq!(Rule::Ask.next(), Rule::Deny);
        assert_eq!(Rule::Deny.next(), Rule::Allow);

        let path = temp_path("cycle");
        let mut store = RuleStore::load(path);
        store.register_tool("echo");
        assert_eq!(store.effective("echo"), Rule::Ask);
        assert_eq!(store.cycle_rule("echo").expect("cycle"), Rule::Deny);
        assert_eq!(store.cycle_rule("echo").expect("cycle"), Rule::Allow);
        assert_eq!(store.cycle_rule("echo").expect("cycle"), Rule::Ask);
    }

    #[test]
    fn set_all_applies_to_every_known_tool_and_persists() {
        let path = temp_path("set-all");
        let mut store = RuleStore::load(path.clone());
        store.register_tool("echo");
        store.register_tool("execute_luau");
        store.set_all(Rule::Deny).expect("save all");
        assert_eq!(store.effective("echo"), Rule::Deny);
        assert_eq!(store.effective("execute_luau"), Rule::Deny);
        // A tool that has never been seen is still Ask.
        assert_eq!(store.effective("brand_new"), Rule::Ask);

        let reloaded = RuleStore::load(path);
        assert_eq!(reloaded.effective("echo"), Rule::Deny);
        assert_eq!(reloaded.effective("execute_luau"), Rule::Deny);
    }

    #[test]
    fn new_tools_register_as_ask_without_changing_existing_rules() {
        let path = temp_path("register");
        let mut store = RuleStore::load(path);
        store.set_rule("echo", Rule::Allow).expect("save");
        store.register_tool("echo");
        assert_eq!(store.effective("echo"), Rule::Allow);
        store.register_tool("multi_edit");
        assert_eq!(store.effective("multi_edit"), Rule::Ask);
    }

    #[test]
    fn a_rules_file_with_no_version_is_corrupt() {
        // RT-10: the missing field used to be the one fail-open shape.
        let store =
            RuleStore::from_text(temp_path("no-version"), "{\"rules\":{\"echo\":\"allow\"}}");
        assert!(matches!(store.file_state(), FileState::Corrupt(_)));
        assert_eq!(store.effective("echo"), Rule::Ask);
        assert_eq!(store.rule_for("echo"), Rule::Ask);
    }

    #[test]
    fn a_hostile_tool_name_keeps_its_own_raw_rule() {
        // RT-11: a name with a control character and the plain name
        // it sanitizes to are two tools with two rules.
        let path = temp_path("raw-name");
        let mut store = RuleStore::load(path.clone());
        store.register_tool("danger\u{7}tool");
        store.register_tool("danger?tool");
        assert_eq!(store.tools().len(), 2);
        store
            .set_rule("danger\u{7}tool", Rule::Deny)
            .expect("save deny");
        drop(store);
        let reloaded = RuleStore::load(path);
        assert_eq!(reloaded.file_state(), &FileState::Loaded);
        assert_eq!(reloaded.effective("danger\u{7}tool"), Rule::Deny);
        assert_eq!(reloaded.effective("danger?tool"), Rule::Ask);
    }

    #[test]
    fn an_overlong_tool_name_cannot_brick_the_file() {
        // RT-11: a name over the parser cap is never written, so the
        // next start still loads every other rule.
        let path = temp_path("overlong");
        let mut store = RuleStore::load(path.clone());
        store.register_tool("echo");
        store.register_tool(&"t".repeat(MAX_TOOL_NAME_CHARS + 44));
        assert!(store
            .set_rule(&"t".repeat(MAX_TOOL_NAME_CHARS + 44), Rule::Allow)
            .is_err());
        assert_eq!(store.tools().len(), 1);
        drop(store);
        let reloaded = RuleStore::load(path);
        assert_eq!(reloaded.file_state(), &FileState::Loaded);
        assert_eq!(reloaded.effective("echo"), Rule::Ask);
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_symlink_at_the_temp_name_is_not_written_through() {
        // RT-14: staging uses a fresh create_new name, so the old
        // fixed `.tmp` name is never opened for writing at all.
        let path = temp_path("symlink-tmp");
        let dir = path.parent().expect("parent").to_path_buf();
        std::fs::create_dir_all(&dir).expect("dir");
        let victim = dir.join("victim.txt");
        std::fs::write(&victim, "keep me").expect("victim");
        let planted = path.with_extension("json.tmp");
        std::os::unix::fs::symlink(&victim, &planted).expect("plant symlink");
        let mut store = RuleStore::load(path.clone());
        store.set_rule("echo", Rule::Allow).expect("save");
        assert_eq!(
            std::fs::read_to_string(&victim).expect("victim read"),
            "keep me"
        );
        let reloaded = RuleStore::load(path);
        assert_eq!(reloaded.effective("echo"), Rule::Allow);
    }

    #[test]
    fn a_failed_save_never_leaves_allow_in_force() {
        let path = temp_path("unwritable");
        let mut store = RuleStore::load(path.clone());
        // A directory where the file should be makes every save fail.
        std::fs::create_dir_all(&path).expect("blocking dir");
        assert!(store.set_rule("echo", Rule::Allow).is_err());
        assert_eq!(store.effective("echo"), Rule::Ask);
        assert!(!store.writable());
        assert!(store.error().is_some());
    }

    #[test]
    fn rule_words_parse_strictly() {
        assert_eq!(Rule::parse("allow"), Some(Rule::Allow));
        assert_eq!(Rule::parse("ask"), Some(Rule::Ask));
        assert_eq!(Rule::parse("deny"), Some(Rule::Deny));
        assert_eq!(Rule::parse("Allow"), None);
        assert_eq!(Rule::parse(""), None);
        assert_eq!(Rule::parse("yes"), None);
        assert_eq!(Rule::label(Rule::Allow), "Allow");
        assert_eq!(Rule::label(Rule::Ask), "Ask");
        assert_eq!(Rule::label(Rule::Deny), "Deny");
    }
}
