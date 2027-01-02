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
/// (the join and session keys). On top of exact values, everything
/// below is found anywhere in the line, not only in a token of its
/// own (RT-02): a long hex run is a key in StudioLeash's format, and
/// half a key is enough for a reader to join up, so runs of 32 or
/// more hex characters are hidden; any `http` or `https` URL is
/// hidden, and so is any host under trycloudflare.com, which covers
/// the tunnel URL in whatever shape a line carries it.
pub fn redact(line: &str, secrets: &[String]) -> String {
    let mut text = line.to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            text = text.replace(secret.as_str(), REDACTED_KEY);
        }
    }
    let text = redact_urls(&text);
    let text = redact_trycloudflare_hosts(&text);
    redact_hex_runs(&text)
}

/// Hide every `http://` or `https://` URL, wherever it starts in the
/// line (`url=http://...` included). A URL ends at whitespace or a
/// quote or bracket that opens a quoted span, and trailing sentence
/// punctuation after it is kept outside the redaction.
fn redact_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let start = [rest.find("http://"), rest.find("https://")]
            .into_iter()
            .flatten()
            .min();
        let Some(start) = start else {
            out.push_str(rest);
            return out;
        };
        let tail = &rest[start..];
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '"' || c == '\'' || c == '<' || c == '>')
            .unwrap_or(tail.len());
        let span = &tail[..end];
        let url_len = span
            .trim_end_matches(|c: char| {
                matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}')
            })
            .len();
        out.push_str(&rest[..start]);
        out.push_str(REDACTED_URL);
        out.push_str(&span[url_len..]);
        rest = &tail[end..];
    }
}

/// Hide any remaining bare host under trycloudflare.com, with a path
/// or query if one follows it in the same run of characters.
fn redact_trycloudflare_hosts(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let Some(at) = rest.find(".trycloudflare.com") else {
            out.push_str(rest);
            return out;
        };
        // The host starts after the last character that cannot be in
        // one before the suffix.
        let host_start = rest[..at]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
            .map(|index| index + 1)
            .unwrap_or(0);
        let after = &rest[at..];
        let end = after
            .find(|c: char| {
                c.is_whitespace()
                    || c == '"'
                    || c == '\''
                    || c == '<'
                    || c == '>'
                    || c == ')'
                    || c == ']'
                    || c == '}'
            })
            .unwrap_or(after.len());
        let span = &after[..end];
        let host_len = span.trim_end_matches(['.', ',', ';', ':', '!', '?']).len();
        out.push_str(&rest[..host_start]);
        out.push_str(REDACTED_URL);
        out.push_str(&span[host_len..]);
        rest = &after[end..];
    }
}

/// Hide every run of at least 32 hex characters, wherever it sits:
/// inside `key=<value>`, between other letters, or quoted. A run
/// longer than a key is hidden whole, and a key split in half by a
/// space leaves two runs of that size, both hidden.
fn redact_hex_runs(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut run_start: Option<usize> = None;
    for (index, ch) in text.char_indices() {
        if ch.is_ascii_hexdigit() {
            if run_start.is_none() {
                run_start = Some(index);
            }
            continue;
        }
        if let Some(start) = run_start.take() {
            push_run(&mut out, &text[start..index]);
        }
        out.push(ch);
    }
    if let Some(start) = run_start {
        push_run(&mut out, &text[start..]);
    }
    out
}

fn push_run(out: &mut String, run: &str) {
    if run.len() >= 32 {
        out.push_str(REDACTED_KEY);
    } else {
        out.push_str(run);
    }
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
    fn a_session_key_in_embedded_forms_is_removed() {
        // RT-02: the key used to survive whenever it was not a token
        // of its own. Every form the red team printed must go.
        let session = "a".repeat(64);
        for line in [
            format!("key={session}"),
            format!("x{session}y"),
            format!("{session}x"),
            format!("\"session_key\":\"{session}\""),
            format!("Bearer{session}"),
            format!("key:{session}"),
            format!("{}b", "a".repeat(65)),
            format!("Approved \"x{session}y\". It runs now."),
        ] {
            let clean = redact(&line, &[]);
            assert!(!clean.contains(&session), "{line:?} -> {clean:?}");
            assert!(
                !clean.contains(&"a".repeat(32)),
                "half the key survived: {line:?} -> {clean:?}"
            );
        }
        // A key split in half with a separator leaves two halves a
        // reader could join, so both halves go too.
        let half = "b".repeat(32);
        for line in [
            format!("{half} {half}"),
            format!("{half}?{half}"),
            format!("{half}\n{half}"),
        ] {
            let clean = redact(&line, &[]);
            assert!(!clean.contains(&half), "{line:?} -> {clean:?}");
        }
    }

    #[test]
    fn a_local_url_in_embedded_form_is_removed() {
        // RT-02: the URL does not have to start its token.
        for line in [
            "url=http://127.0.0.1:9999/mcp".to_owned(),
            "see url=https://quiet-owl-1.trycloudflare.com/mcp?x=1 end".to_owned(),
            "bare quiet-owl-1.trycloudflare.com/path here".to_owned(),
        ] {
            let clean = redact(&line, &[]);
            assert!(!clean.contains("127.0.0.1"), "{line:?} -> {clean:?}");
            assert!(!clean.contains("trycloudflare"), "{line:?} -> {clean:?}");
            assert!(!clean.contains("quiet-owl"), "{line:?} -> {clean:?}");
        }
        // Text around the URL keeps its shape.
        let clean = redact("url=http://127.0.0.1:9999/mcp ok", &[]);
        assert_eq!(clean, "url=[url removed] ok");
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
