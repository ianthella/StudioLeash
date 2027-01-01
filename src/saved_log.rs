//! "Save Logs To File". Every line goes through `redact` before it is
//! written, so a saved log never holds a join key, a session key, or
//! the tunnel URL. The Session tab already hides those; this is the
//! second guard for the file on disk.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::markup::sanitize_display;

pub const LOG_FILE: &str = "studioleash.log";
const REDACTED_KEY: &str = "[key removed]";
const REDACTED_URL: &str = "[url removed]";

/// Remove secrets from one line. `secrets` are exact values to hide
/// (the join key, for one). Any 64-character hex run is a key in
/// StudioLeash's format and is hidden too. Any URL, and any host under
/// trycloudflare.com, is hidden, which covers the tunnel URL.
pub fn redact(line: &str, secrets: &[String]) -> String {
    let mut text = line.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            text = text.replace(secret.as_str(), REDACTED_KEY);
        }
    }
    let mut out = String::with_capacity(text.len());
    for token in split_keep_separators(&text) {
        out.push_str(&redact_token(token));
    }
    out
}

/// Split into alternating words and separators, keeping separators, so
/// the output has the same spacing as the input.
fn split_keep_separators(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_word: Option<bool> = None;
    for (index, ch) in text.char_indices() {
        let word = !ch.is_whitespace();
        match in_word {
            None => in_word = Some(word),
            Some(current) if current != word => {
                parts.push(&text[start..index]);
                start = index;
                in_word = Some(word);
            }
            Some(_) => {}
        }
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

fn redact_token(token: &str) -> String {
    if token.chars().all(char::is_whitespace) {
        return token.to_owned();
    }
    // Peel punctuation off both ends so `"https://x"` still matches.
    let trimmed_start = token.trim_start_matches(|ch: char| !ch.is_alphanumeric());
    let lead = &token[..token.len() - trimmed_start.len()];
    let core = trimmed_start.trim_end_matches(|ch: char| !ch.is_alphanumeric());
    let tail = &trimmed_start[core.len()..];
    let replacement = if core.starts_with("http://")
        || core.starts_with("https://")
        || core.contains("trycloudflare.com")
    {
        REDACTED_URL.to_owned()
    } else if core.len() == 64 && core.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        REDACTED_KEY.to_owned()
    } else {
        core.to_owned()
    };
    format!("{lead}{replacement}{tail}")
}

/// Appends redacted lines to the log file in the data folder.
#[derive(Debug)]
pub struct SavedLog {
    path: PathBuf,
}

impl SavedLog {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join(LOG_FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Redact, make the text safe for a terminal, and append one line.
    pub fn write_line(&self, line: &str, secrets: &[String]) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let clean = sanitize_display(&redact(line, secrets));
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|err| format!("could not open saved log: {err}"))?;
        writeln!(file, "{clean}").map_err(|err| format!("could not write saved log: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> String {
        "0123456789abcdef".repeat(4)
    }

    #[test]
    fn a_known_secret_is_removed() {
        let join = "joinsecretvalue123";
        let line = format!("Join key: {join} ok");
        let clean = redact(&line, &[join.to_owned()]);
        assert!(!clean.contains(join), "{clean}");
        assert!(clean.contains("[key removed]"));
    }

    #[test]
    fn a_hex_key_is_removed_even_without_a_known_value() {
        let line = format!("session {} done", key());
        let clean = redact(&line, &[]);
        assert!(!clean.contains(&key()), "{clean}");
    }

    #[test]
    fn a_tunnel_url_is_removed_in_every_form() {
        let url = "https://quiet-owl-123.trycloudflare.com";
        for line in [
            format!("Tunnel: {url}"),
            format!("(\"{url}/mcp\")"),
            "open quiet-owl-123.trycloudflare.com now".to_owned(),
            format!("see {url}."),
        ] {
            let clean = redact(&line, &[]);
            assert!(!clean.contains("trycloudflare"), "{clean}");
            assert!(!clean.contains("quiet-owl"), "{clean}");
        }
    }

    #[test]
    fn ordinary_text_and_spacing_are_kept() {
        let line = "Approved \"execute_luau\".  It runs now.";
        assert_eq!(redact(line, &[]), line);
    }

    #[test]
    fn a_short_hex_word_is_not_a_key() {
        assert_eq!(redact("deadbeef cafe", &[]), "deadbeef cafe");
    }

    #[test]
    fn saved_lines_never_hold_keys_or_the_url() {
        let dir = std::env::temp_dir().join(format!("studioleash-savedlog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let log = SavedLog::new(&dir);
        let secret = "joinsecretvalue123".to_owned();
        log.write_line(
            &format!("Join key: {secret}"),
            std::slice::from_ref(&secret),
        )
        .expect("write");
        log.write_line("Tunnel up at https://a-b-c.trycloudflare.com", &[])
            .expect("write");
        log.write_line(&format!("key {}", key()), &[])
            .expect("write");
        let text = std::fs::read_to_string(log.path()).expect("read");
        assert!(!text.contains(&secret));
        assert!(!text.contains("trycloudflare"));
        assert!(!text.contains(&key()));
        assert_eq!(text.lines().count(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
