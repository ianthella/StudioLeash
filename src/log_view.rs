//! The log, and the detail view a log entry or an approval popup uses.
//!
//! Log history is capped in entries and in stored characters, so a long
//! session cannot grow the TUI's memory without limit. Images are shown
//! as a placeholder line, never as raw base64, and every line is
//! terminal-safe before it is stored or shown.

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use ratatui::text::{Line, Span};
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock, ResourceContents};

use crate::markup;

/// Most log entries kept. Older entries drop off the front.
pub const MAX_LOG_ENTRIES: usize = 500;
/// Most characters kept across all stored log entries.
pub const MAX_LOG_CHARS: usize = 512 * 1024;
/// Longest result kept for the detail view. A result longer than this
/// is cut with a line saying so.
pub const MAX_RESULT_CHARS: usize = 64 * 1024;
/// Most call records kept for the detail view.
pub const MAX_RECORDS: usize = 200;

/// One tool call, as the log detail view shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallRecord {
    /// Line in the log that opens this record.
    pub summary: String,
    /// Tool name as StudioLeash received it, terminal-safe.
    pub tool: String,
    /// Arguments pretty printed, already sanitized, one line each.
    pub arguments: Vec<String>,
    /// Result text, already sanitized, one line each. Empty when the
    /// call was refused or has no text result.
    pub result: Vec<String>,
    /// True when the result is a tool-level error.
    pub is_error: bool,
    /// True when the request was never sent to Studio.
    pub not_sent: bool,
    /// Direction and outcome line, for example "agent to Studio, ok".
    pub outcome: String,
}

impl CallRecord {
    /// A refusal or a rejection, with the reason as the result.
    pub fn refused(summary: impl Into<String>, tool: &str, reason: &str, outcome: &str) -> Self {
        Self {
            summary: markup::sanitize(&summary.into()),
            tool: markup::sanitize(tool),
            arguments: Vec::new(),
            result: markup::display_lines(reason),
            is_error: true,
            not_sent: true,
            outcome: outcome.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub text: String,
    /// Id of the call record behind this entry, when there is one.
    pub call: Option<u64>,
}

/// Bounded log history. Sum of entry lengths is tracked so the cap on
/// characters does not need a scan. Entry indices are absolute: they
/// keep counting up when old entries drop off the front, so a selection
/// stays pointed at the same line.
#[derive(Debug, Default)]
pub struct LogHistory {
    entries: VecDeque<LogEntry>,
    total_chars: usize,
    next_index: usize,
}

impl LogHistory {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn total_chars(&self) -> usize {
        self.total_chars
    }

    /// Absolute index of the oldest stored entry.
    pub fn first_index(&self) -> usize {
        self.next_index - self.entries.len()
    }

    /// Absolute index of the newest stored entry, when there is one.
    pub fn last_index(&self) -> Option<usize> {
        self.next_index
            .checked_sub(1)
            .filter(|_| !self.entries.is_empty())
    }

    /// Stored entries with their absolute indices.
    pub fn entries(&self) -> impl Iterator<Item = (usize, &LogEntry)> {
        let first = self.first_index();
        self.entries
            .iter()
            .enumerate()
            .map(move |(offset, entry)| (first + offset, entry))
    }

    /// One entry by absolute index.
    pub fn get(&self, index: usize) -> Option<&LogEntry> {
        let first = self.first_index();
        if index < first {
            return None;
        }
        self.entries.get(index - first)
    }

    /// Add a line, dropping the oldest entries until both caps hold.
    /// Returns the absolute index of the new entry.
    pub fn push(&mut self, text: String, call: Option<u64>) -> usize {
        let clean = markup::sanitize(&text);
        self.total_chars += clean.chars().count();
        let index = self.next_index;
        self.next_index += 1;
        self.entries.push_back(LogEntry { text: clean, call });
        while self.entries.len() > MAX_LOG_ENTRIES
            || (self.total_chars > MAX_LOG_CHARS && self.entries.len() > 1)
        {
            let Some(dropped) = self.entries.pop_front() else {
                break;
            };
            self.total_chars = self
                .total_chars
                .saturating_sub(dropped.text.chars().count());
        }
        index
    }
}

/// Bounded store of call records for the detail view. Ids are handed
/// out in order and stay valid until the record drops off the front.
#[derive(Debug, Default)]
pub struct RecordStore {
    records: VecDeque<CallRecord>,
    next_id: u64,
}

impl RecordStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Store a record and get its id.
    pub fn push(&mut self, record: CallRecord) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.records.push_back(record);
        while self.records.len() > MAX_RECORDS {
            self.records.pop_front();
        }
        id
    }

    pub fn get(&self, id: u64) -> Option<&CallRecord> {
        let first = self.next_id - self.records.len() as u64;
        if id < first {
            return None;
        }
        self.records.get((id - first) as usize)
    }
}

/// Turn a tool result into terminal-safe display lines. Images, audio,
/// and binary resources become a placeholder line, so base64 never
/// reaches the screen or the clipboard.
pub fn result_lines(result: &CallToolResult) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for block in &result.content {
        match block {
            ContentBlock::Text(text) => {
                lines.extend(markup::display_lines(&text.text));
            }
            ContentBlock::Image(image) => {
                lines.push(placeholder_line(
                    "image",
                    &image.mime_type,
                    image.data.len(),
                ));
            }
            ContentBlock::Audio(audio) => {
                lines.push(placeholder_line(
                    "audio",
                    &audio.mime_type,
                    audio.data.len(),
                ));
            }
            ContentBlock::Resource(resource) => match &resource.resource {
                ResourceContents::TextResourceContents {
                    uri,
                    mime_type,
                    text,
                    ..
                } => {
                    let label = mime_type.as_deref().unwrap_or("resource");
                    lines.push(format!(
                        "[resource {} ({})]",
                        markup::sanitize(uri),
                        markup::sanitize(label)
                    ));
                    lines.extend(markup::display_lines(text));
                }
                ResourceContents::BlobResourceContents {
                    uri,
                    mime_type,
                    blob,
                    ..
                } => {
                    lines.push(format!(
                        "[resource {}: {}]",
                        markup::sanitize(uri),
                        placeholder_body(mime_type.as_deref(), blob.len())
                    ));
                }
                _ => lines.push("[resource]".to_owned()),
            },
            ContentBlock::ResourceLink(link) => {
                lines.push(format!("[link {}]", markup::sanitize(&link.uri)));
            }
            other => {
                // A content type this build does not know. Show its
                // type name only, never the payload.
                let _ = other;
                lines.push("[unsupported content]".to_owned());
            }
        }
    }
    if let Some(structured) = &result.structured_content {
        // Structured content is shown as data, not highlighted.
        if let Ok(text) = serde_json::to_string_pretty(structured) {
            lines.extend(markup::display_lines(&text));
        }
    }
    lines
}

fn placeholder_line(kind: &str, mime_type: &str, data_len: usize) -> String {
    format!("[{kind}: {}]", placeholder_body(Some(mime_type), data_len))
}

fn placeholder_body(mime_type: Option<&str>, data_len: usize) -> String {
    let label = mime_type.unwrap_or("unknown type");
    let bytes = data_len * 3 / 4;
    format!("{} data, {bytes} bytes, not shown", markup::sanitize(label))
}

/// Lines for a call response. A response that is not a completed tool
/// result says so in plain text.
pub fn response_lines(response: &CallToolResponse) -> (Vec<String>, bool) {
    match response {
        CallToolResponse::Complete(result) => (result_lines(result), result.is_error == Some(true)),
        _ => (
            vec!["[Studio returned a result this build does not show]".to_owned()],
            false,
        ),
    }
}

/// Cut a long result to the stored cap and say so.
pub fn cap_result_lines(lines: Vec<String>) -> Vec<String> {
    let mut total = 0usize;
    let mut kept: Vec<String> = Vec::new();
    for line in lines {
        let chars = line.chars().count() + 1;
        if total + chars > MAX_RESULT_CHARS {
            kept.push(
                "[result too long to show here. The full result was returned to the agent.]"
                    .to_owned(),
            );
            break;
        }
        total += chars;
        kept.push(line);
    }
    kept
}

/// Lines for the arguments object: pretty printed JSON, sanitized.
pub fn arguments_lines(arguments: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    markup::display_lines(
        &serde_json::to_string_pretty(arguments)
            .unwrap_or_else(|_| "{\"error\": \"arguments could not be shown\"}".to_owned()),
    )
}

/// Highlighted lines for a single string argument when it looks like
/// Luau, plain text otherwise. Used by the detail view and the approval
/// popup.
pub fn highlighted_argument_lines(text: &str) -> Vec<Line<'static>> {
    if markup::looks_like_luau(text) {
        markup::highlight_luau(text)
    } else {
        markup::display_lines(text)
            .into_iter()
            .map(Line::from)
            .collect()
    }
}

/// The detail view: a title, a body, and Copy and Back. Opening a log
/// entry or an approval popup uses the same view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailView {
    pub title: String,
    pub lines: Vec<String>,
    /// What Copy puts on the clipboard. Never contains base64: images
    /// are placeholders there too.
    pub copy_text: String,
    pub scroll: usize,
    /// True when the view is an approval popup, so the copy label and
    /// the key hints match.
    pub approval: bool,
}

impl DetailView {
    /// Build a detail view for a call record.
    pub fn for_call(record: &CallRecord, title: &str) -> Self {
        let mut lines: Vec<String> = Vec::new();
        lines.push(format!("Tool: {}", markup::sanitize(&record.tool)));
        lines.push(format!("Outcome: {}", markup::sanitize(&record.outcome)));
        lines.push(String::new());
        lines.push("Arguments:".to_owned());
        if record.arguments.is_empty() {
            lines.push("  (none)".to_owned());
        } else {
            for line in &record.arguments {
                lines.push(format!("  {line}"));
            }
        }
        lines.push(String::new());
        lines.push(if record.is_error {
            "Result (error):".to_owned()
        } else {
            "Result:".to_owned()
        });
        if record.result.is_empty() {
            lines.push("  (empty)".to_owned());
        } else {
            for line in &record.result {
                lines.push(format!("  {line}"));
            }
        }
        let copy_text = lines.join("\n");
        Self {
            title: markup::sanitize(title),
            lines,
            copy_text,
            scroll: 0,
            approval: false,
        }
    }

    /// Build a detail view for an approval popup: the same view, with
    /// the countdown line on top.
    pub fn for_approval(tool: &str, arguments: &[String], countdown: &str, note: &str) -> Self {
        let mut lines: Vec<String> = Vec::new();
        lines.push(format!(
            "Tool: {} asks for permission. Denies itself in {countdown}.",
            markup::sanitize(tool)
        ));
        lines.push(note.to_owned());
        lines.push(String::new());
        lines.push("Arguments:".to_owned());
        if arguments.is_empty() {
            lines.push("  (none)".to_owned());
        } else {
            for line in arguments {
                lines.push(format!("  {line}"));
            }
        }
        let copy_text = lines.join("\n");
        Self {
            title: "Approve tool call".to_owned(),
            lines,
            copy_text,
            scroll: 0,
            approval: true,
        }
    }

    pub fn scroll_by(&mut self, delta: i32) {
        let max = self.lines.len().saturating_sub(1);
        self.scroll = (self.scroll as i32 + delta).clamp(0, max as i32) as usize;
    }

    pub fn visible(&self) -> Vec<Line<'static>> {
        self.lines
            .iter()
            .skip(self.scroll)
            .map(|line| Line::from(Span::raw(line.clone())))
            .collect()
    }
}

/// A short local timestamp for log lines. UTC, because the log is a
/// record and a wrong timezone guess is worse than none.
pub fn log_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (hours, minutes, secs) = ((seconds / 3600) % 24, (seconds / 60) % 60, seconds % 60);
    format!("{hours:02}:{minutes:02}:{secs:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{CallToolResponse, TextContent};
    use serde_json::json;

    fn result_of(blocks: Vec<ContentBlock>) -> CallToolResult {
        CallToolResult::success(blocks)
    }

    #[test]
    fn log_history_is_capped_by_entries_and_by_characters() {
        let mut history = LogHistory::new();
        for index in 0..(MAX_LOG_ENTRIES + 50) {
            history.push(format!("line {index}"), None);
        }
        assert_eq!(history.len(), MAX_LOG_ENTRIES);
        assert!(history.total_chars() <= MAX_LOG_CHARS);
        // The oldest lines went, the newest stayed, and the index of a
        // line does not change when older lines drop off.
        assert_eq!(history.last_index(), Some(MAX_LOG_ENTRIES + 49));
        assert_eq!(
            history
                .get(MAX_LOG_ENTRIES + 49)
                .map(|entry| entry.text.as_str()),
            Some("line 549")
        );
        assert!(history.get(0).is_none());

        // A few very long lines are capped by characters, not only by
        // entry count.
        let mut history = LogHistory::new();
        history.push("x".repeat(MAX_LOG_CHARS / 2), None);
        history.push("y".repeat(MAX_LOG_CHARS / 2), None);
        history.push("z".repeat(MAX_LOG_CHARS / 2), None);
        assert!(
            history.total_chars() <= MAX_LOG_CHARS,
            "{}",
            history.total_chars()
        );
        assert!(history.len() < 3);

        // One absurd line still leaves a single line rather than nothing.
        let mut history = LogHistory::new();
        history.push("q".repeat(MAX_LOG_CHARS * 2), None);
        assert_eq!(history.len(), 1);
    }

    #[test]
    fn log_lines_are_sanitized_on_the_way_in() {
        let mut history = LogHistory::new();
        let index = history.push("bad\u{1b}[31m and\u{202e}".to_owned(), None);
        let text = &history.get(index).expect("entry").text;
        assert!(!text.contains('\u{1b}'), "{text:?}");
        assert!(!text.contains('\u{202e}'), "{text:?}");
        assert!(text.contains("?[31m"), "{text:?}");
    }

    #[test]
    fn records_are_capped_and_old_ids_expire() {
        let mut store = RecordStore::new();
        let record = CallRecord::refused("line", "echo", "denied", "denied");
        let first = store.push(record.clone());
        assert_eq!(first, 0);
        for _ in 0..(MAX_RECORDS + 10) {
            store.push(record.clone());
        }
        assert_eq!(store.len(), MAX_RECORDS);
        assert!(store.get(first).is_none());
        let last = first + MAX_RECORDS as u64 + 10;
        assert!(store.get(last).is_some());
    }

    #[test]
    fn images_become_a_placeholder_not_base64() {
        let base64 = "A".repeat(4096);
        let result = result_of(vec![
            ContentBlock::Text(TextContent::new("before")),
            ContentBlock::image(base64.clone(), "image/png"),
            ContentBlock::Text(TextContent::new("after")),
        ]);
        let lines = result_lines(&result);
        assert_eq!(lines[0], "before");
        assert_eq!(lines.last().expect("last").as_str(), "after");
        let placeholder = lines
            .iter()
            .find(|line| line.starts_with("[image:"))
            .expect("image placeholder");
        assert!(placeholder.contains("image/png"), "{placeholder}");
        assert!(placeholder.contains("not shown"), "{placeholder}");
        assert!(placeholder.contains("bytes"), "{placeholder}");
        let joined = lines.join("\n");
        assert!(!joined.contains(&"A".repeat(32)), "{joined}");
    }

    #[test]
    fn audio_and_blob_resources_are_placeholders_too() {
        let result = result_of(vec![
            ContentBlock::audio("B".repeat(2048), "audio/wav"),
            ContentBlock::resource(ResourceContents::BlobResourceContents {
                uri: "file://x".to_owned(),
                mime_type: Some("application/octet-stream".to_owned()),
                blob: "C".repeat(2048),
                meta: None,
            }),
        ]);
        let joined = result_lines(&result).join("\n");
        assert!(joined.contains("[audio:"), "{joined}");
        assert!(joined.contains("not shown"), "{joined}");
        assert!(!joined.contains(&"B".repeat(32)), "{joined}");
        assert!(!joined.contains(&"C".repeat(32)), "{joined}");
    }

    #[test]
    fn a_long_result_is_cut_with_a_note() {
        let lines: Vec<String> = (0..1000)
            .map(|i| format!("{i} {}", "x".repeat(200)))
            .collect();
        let kept = cap_result_lines(lines);
        assert!(kept.len() < 1000);
        let last = kept.last().expect("last line");
        assert!(last.contains("result too long to show here"), "{last}");
    }

    #[test]
    fn detail_view_shows_arguments_and_result_with_copy_text() {
        let record = CallRecord {
            summary: "execute_luau".to_owned(),
            tool: "execute_luau".to_owned(),
            arguments: arguments_lines(json!({"code": "print('hi')"}).as_object().expect("object")),
            result: vec!["hi".to_owned()],
            is_error: false,
            not_sent: false,
            outcome: "agent to Studio, ok".to_owned(),
        };
        let view = DetailView::for_call(&record, "Call detail");
        let text = view.lines.join("\n");
        assert!(text.contains("Tool: execute_luau"), "{text}");
        assert!(text.contains("print('hi')"), "{text}");
        assert!(text.contains("Result:"), "{text}");
        assert!(text.contains("hi"), "{text}");
        assert_eq!(view.copy_text, text);
        assert!(!view.approval);
    }

    #[test]
    fn approval_view_uses_the_same_view_with_a_countdown() {
        let view = DetailView::for_approval(
            "execute_luau",
            &["{\n  \"code\": \"print('hi')\"\n}".to_owned()],
            "58s",
            "Allow (A), Deny (D).",
        );
        let text = view.lines.join("\n");
        assert!(text.contains("execute_luau asks for permission"), "{text}");
        assert!(text.contains("Denies itself in 58s"), "{text}");
        assert!(text.contains("print('hi')"), "{text}");
        assert!(text.contains("Allow (A)"), "{text}");
        assert!(view.approval);
    }

    #[test]
    fn a_single_string_argument_that_is_luau_gets_highlighted() {
        let lines = highlighted_argument_lines("local part = Instance.new(\"Part\")");
        let styled = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .any(|span| span.style != ratatui::style::Style::default());
        assert!(styled, "expected highlighted spans");

        let plain = highlighted_argument_lines("{\"just\": \"json\"}");
        assert!(plain
            .iter()
            .flat_map(|line| line.spans.iter())
            .all(|span| span.style == ratatui::style::Style::default()));
    }

    #[test]
    fn response_lines_report_tool_level_errors() {
        let error = CallToolResult::error(vec![ContentBlock::text("boom")]);
        let (lines, is_error) = response_lines(&CallToolResponse::Complete(error));
        assert!(is_error);
        assert_eq!(lines, vec!["boom".to_owned()]);
    }
}
