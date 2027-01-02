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
use unicode_width::UnicodeWidthChar;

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
    /// Arguments pretty printed, already sanitized, one line each. A
    /// line carries its Luau marking, so the detail view can lex a whole
    /// argument value as one block instead of one line at a time.
    pub arguments: Vec<DetailLine>,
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
            tool: markup::escape_display_name(tool),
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

/// One line of the detail view before it is wrapped to the terminal
/// width: its text, and whether it carries Luau worth highlighting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailLine {
    pub text: String,
    pub luau: bool,
}

impl DetailLine {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            luau: false,
        }
    }
}

/// A string argument is shown as its own real lines, with Luau
/// highlighting when the text looks like Luau. Used by the detail view
/// and the approval popup for the string values of the arguments.
pub fn highlighted_argument_lines(text: &str) -> Vec<DetailLine> {
    let luau = markup::looks_like_luau(text);
    text.lines()
        .map(|line| DetailLine {
            text: markup::escape_display_line(line),
            luau,
        })
        .collect()
}

/// Pretty print a JSON value for the detail view, escaping strings
/// and keys the way `json_escape_display` does, so a nested string
/// cannot break out of its quotes either (RT-03). The first returned
/// line carries no indent; following lines carry theirs, relative to
/// where the value starts.
fn value_lines(value: &serde_json::Value, level: usize) -> Vec<String> {
    match value {
        serde_json::Value::String(text) => vec![markup::json_escape_display(text)],
        serde_json::Value::Array(items) if items.is_empty() => vec!["[]".to_owned()],
        serde_json::Value::Array(items) => {
            let pad = "  ".repeat(level + 1);
            let mut lines = vec!["[".to_owned()];
            let total = items.len();
            for (index, item) in items.iter().enumerate() {
                let mut sub = value_lines(item, level + 1);
                for line in &mut sub {
                    *line = format!("{pad}{line}");
                }
                if index + 1 < total {
                    if let Some(last) = sub.last_mut() {
                        last.push(',');
                    }
                }
                lines.extend(sub);
            }
            lines.push(format!("{}]", "  ".repeat(level)));
            lines
        }
        serde_json::Value::Object(entries) if entries.is_empty() => vec!["{}".to_owned()],
        serde_json::Value::Object(entries) => {
            let pad = "  ".repeat(level + 1);
            let mut lines = vec!["{".to_owned()];
            let total = entries.len();
            for (index, (key, entry)) in entries.iter().enumerate() {
                let mut sub = value_lines(entry, level + 1);
                if let Some(first) = sub.first_mut() {
                    *first = format!("{pad}{}: {first}", markup::json_escape_display(key));
                }
                for line in sub.iter_mut().skip(1) {
                    *line = format!("{pad}{line}");
                }
                if index + 1 < total {
                    if let Some(last) = sub.last_mut() {
                        last.push(',');
                    }
                }
                lines.extend(sub);
            }
            lines.push(format!("{}}}", "  ".repeat(level)));
            lines
        }
        other => vec![other.to_string()],
    }
}

/// Turn the arguments object into detail lines, one real line per
/// argument line. A string value is expanded: a multi-line value such
/// as `execute_luau` code becomes the lines it actually is, marked for
/// Luau highlighting, instead of one JSON string full of `\n` escapes.
/// Everything else stays pretty printed JSON, plain. Nothing is
/// truncated here: an approval shows the whole request.
///
/// The framing is faithful (RT-03): keys and single-line values are
/// quoted with escapes, so a value cannot pose as a second field and
/// two different keys never display as the same key. Lines of a
/// multi-line value carry a `|` gutter after their indent, so no
/// value line can be mistaken for an argument field either, while
/// the code itself stays readable.
pub fn arguments_detail_lines(
    arguments: &serde_json::Map<String, serde_json::Value>,
) -> Vec<DetailLine> {
    let mut lines: Vec<DetailLine> = vec![DetailLine::plain("{")];
    let entries: Vec<(&String, &serde_json::Value)> = arguments.iter().collect();
    for (index, (key, value)) in entries.iter().enumerate() {
        let comma = if index + 1 == entries.len() { "" } else { "," };
        let shown_key = markup::json_escape_display(key);
        match value {
            serde_json::Value::String(text) => {
                let body: Vec<&str> = text.lines().collect();
                let luau = markup::looks_like_luau(text);
                if body.len() <= 1 {
                    lines.push(DetailLine {
                        text: format!(
                            "  {shown_key}: {}{comma}",
                            markup::json_escape_display(text)
                        ),
                        luau: false,
                    });
                } else {
                    lines.push(DetailLine::plain(format!("  {shown_key}:")));
                    for line in body {
                        lines.push(DetailLine {
                            text: format!("    | {}", markup::escape_display_line(line)),
                            luau,
                        });
                    }
                    if !comma.is_empty() {
                        lines.push(DetailLine::plain("  ,"));
                    }
                }
            }
            other => {
                let body = value_lines(other, 0);
                let total = body.len();
                for (offset, line) in body.into_iter().enumerate() {
                    let tail = if offset + 1 == total { comma } else { "" };
                    let head = if offset == 0 {
                        format!("  {shown_key}: ")
                    } else {
                        "  ".to_owned()
                    };
                    lines.push(DetailLine::plain(format!("{head}{line}{tail}")));
                }
            }
        }
    }
    lines.push(DetailLine::plain("}"));
    lines
}

/// The arguments object as plain display lines, for the call records
/// the detail view shows.
pub fn arguments_lines(arguments: &serde_json::Map<String, serde_json::Value>) -> Vec<String> {
    arguments_detail_lines(arguments)
        .into_iter()
        .map(|line| line.text)
        .collect()
}

/// The detail view: a title, a body, and Copy and Back. Opening a log
/// entry or an approval popup uses the same view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailView {
    pub title: String,
    /// Logical lines. Each one wraps to as many rows as the width needs.
    pub lines: Vec<DetailLine>,
    /// What Copy puts on the clipboard. Never contains base64: images
    /// are placeholders there too.
    pub copy_text: String,
    /// First wrapped row shown, so scrolling by row can reach text that
    /// wraps past the popup height.
    pub scroll: usize,
    /// True when the view is an approval popup, so the copy label and
    /// the key hints match.
    pub approval: bool,
    /// Set by the last render: how many wrapped rows the body has, and
    /// how many of them fit. Used to clamp the scroll and to decide
    /// whether an approval may be given yet.
    pub rows: usize,
    pub visible_rows: usize,
    /// True once the last wrapped row has been on screen, so Allow is
    /// not offered before the whole request has been looked at.
    pub saw_end: bool,
}

impl DetailView {
    fn new(title: String, lines: Vec<DetailLine>, approval: bool) -> Self {
        let copy_text = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Self {
            title: markup::sanitize(&title),
            lines,
            copy_text,
            scroll: 0,
            approval,
            rows: 0,
            visible_rows: 0,
            saw_end: false,
        }
    }

    /// Build a detail view for a call record, with the record's own
    /// lines marked for Luau highlighting where they look like Luau.
    pub fn for_call(record: &CallRecord, title: &str) -> Self {
        let mut lines: Vec<DetailLine> = Vec::new();
        lines.push(DetailLine::plain(format!(
            "Tool: {}",
            markup::sanitize(&record.tool)
        )));
        lines.push(DetailLine::plain(format!(
            "Outcome: {}",
            markup::sanitize(&record.outcome)
        )));
        lines.push(DetailLine::plain(""));
        lines.push(DetailLine::plain("Arguments:"));
        if record.arguments.is_empty() {
            lines.push(DetailLine::plain("  (none)"));
        } else {
            // The Luau marking was decided for the whole argument value
            // when the record was made. Keep it: the detail view lexes a
            // run of marked lines as one block, so a long string or
            // comment that spans lines stays what it really is.
            for line in &record.arguments {
                lines.push(DetailLine {
                    text: format!("  {}", line.text),
                    luau: line.luau,
                });
            }
        }
        lines.push(DetailLine::plain(""));
        lines.push(DetailLine::plain(if record.is_error {
            "Result (error):"
        } else {
            "Result:"
        }));
        if record.result.is_empty() {
            lines.push(DetailLine::plain("  (empty)"));
        } else {
            for line in &record.result {
                lines.push(DetailLine::plain(format!("  {line}")));
            }
        }
        Self::new(title.to_owned(), lines, false)
    }

    /// Build a detail view for an approval popup: the same view, with
    /// the countdown line on top. `arguments` are the argument lines
    /// already expanded from the request, so a Luau argument is shown as
    /// highlighted code lines.
    pub fn for_approval(tool: &str, arguments: &[DetailLine], countdown: &str, note: &str) -> Self {
        let mut lines: Vec<DetailLine> = Vec::new();
        lines.push(DetailLine::plain(format!(
            "Tool: {} asks for permission. Denies itself in {countdown}.",
            markup::sanitize(tool)
        )));
        lines.push(DetailLine::plain(markup::sanitize(note)));
        lines.push(DetailLine::plain(""));
        lines.push(DetailLine::plain("Arguments:"));
        if arguments.is_empty() {
            lines.push(DetailLine::plain("  (none)"));
        } else {
            for line in arguments {
                lines.push(DetailLine {
                    text: format!("  {}", line.text),
                    luau: line.luau,
                });
            }
        }
        Self::new("Approve tool call".to_owned(), lines, true)
    }

    /// Scroll by wrapped rows, clamped to the rows there are.
    pub fn scroll_by(&mut self, delta: i32) {
        let max = self.max_scroll();
        let next = self.scroll as i64 + i64::from(delta);
        self.scroll = next.clamp(0, max as i64) as usize;
    }

    pub fn page(&self) -> usize {
        self.visible_rows.max(1)
    }

    pub fn max_scroll(&self) -> usize {
        let page = self.page();
        self.rows.saturating_sub(page)
    }

    /// True when rows below the window are still hidden.
    pub fn more_below(&self) -> bool {
        self.scroll + self.page() < self.rows
    }

    /// True when the window is not at the top.
    pub fn more_above(&self) -> bool {
        self.scroll > 0
    }

    /// The logical lines as text, for tests and Copy.
    pub fn text(&self) -> String {
        self.copy_text.clone()
    }

    /// Draw the body into `height` rows at `width` columns. Wrapping is
    /// done here rather than by the terminal widget, so a scroll of one
    /// always moves exactly one screen row.
    pub fn body(&mut self, width: u16, height: u16) -> Vec<Line<'static>> {
        let width = width.max(1) as usize;
        let height = height.max(1) as usize;
        let mut rendered: Vec<Line<'static>> = Vec::new();
        let mut index = 0;
        while index < self.lines.len() {
            if self.lines[index].luau {
                // A run of Luau lines is one block. Lex the whole run at
                // once, not one line at a time: a long string or comment
                // that spans lines keeps its meaning, and a line such as
                // `--]] print("hi")` that closes a long string and then
                // runs code is not mistaken for a whole-line comment.
                let start = index;
                while index < self.lines.len() && self.lines[index].luau {
                    index += 1;
                }
                let block = self.lines[start..index]
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                for piece in markup::highlight_luau(&block) {
                    rendered.extend(row_wrap(piece, width));
                }
            } else {
                rendered.extend(row_wrap(
                    Line::from(Span::raw(self.lines[index].text.clone())),
                    width,
                ));
                index += 1;
            }
        }
        self.rows = rendered.len();
        self.visible_rows = height;
        if self.scroll > self.max_scroll() {
            self.scroll = self.max_scroll();
        }
        if self.scroll + height >= self.rows {
            self.saw_end = true;
        }
        rendered
            .into_iter()
            .skip(self.scroll)
            .take(height)
            .collect()
    }
}

/// Wrap one styled line into rows of at most `width` columns, keeping
/// each span's style. A word longer than the width is split, so no row
/// is ever wider than the terminal.
fn row_wrap(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();
    let mut used = 0usize;
    let width = width.max(1);
    for span in line.spans {
        let style = span.style;
        let mut chunk = String::new();
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width && used > 0 {
                if !chunk.is_empty() {
                    current.push(Span::styled(std::mem::take(&mut chunk), style));
                }
                rows.push(Line::from(std::mem::take(&mut current)));
                used = 0;
            }
            chunk.push(c);
            used += w;
        }
        if !chunk.is_empty() {
            current.push(Span::styled(chunk, style));
        }
    }
    rows.push(Line::from(current));
    rows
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
            arguments: arguments_detail_lines(
                json!({"code": "print('hi')"}).as_object().expect("object"),
            ),
            result: vec!["hi".to_owned()],
            is_error: false,
            not_sent: false,
            outcome: "agent to Studio, ok".to_owned(),
        };
        let view = DetailView::for_call(&record, "Call detail");
        let text = view.text();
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
            &highlighted_argument_lines("print('hi')"),
            "58s",
            "Allow (A), Deny (D).",
        );
        let text = view.text();
        assert!(text.contains("execute_luau asks for permission"), "{text}");
        assert!(text.contains("Denies itself in 58s"), "{text}");
        assert!(text.contains("print('hi')"), "{text}");
        assert!(text.contains("Allow (A)"), "{text}");
        assert!(view.approval);
    }

    fn styled_text(view: &mut DetailView) -> (String, bool) {
        let rows = view.body(80, 200);
        let text: String = rows
            .iter()
            .map(|row| {
                row.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        let styled = rows
            .iter()
            .flat_map(|row| row.spans.iter())
            .any(|span| span.style != ratatui::style::Style::default());
        (text, styled)
    }

    #[test]
    fn a_luau_argument_is_shown_as_highlighted_lines() {
        // One string argument carrying several lines of Luau becomes the
        // lines it really is, marked for highlighting.
        let arguments = json!({"code": "local part = Instance.new(\"Part\")\npart.Parent = workspace\nprint(part)"})
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        let luau: Vec<&DetailLine> = lines.iter().filter(|line| line.luau).collect();
        assert_eq!(luau.len(), 3, "{lines:#?}");
        assert!(
            luau[0].text.contains("local part = Instance.new(\"Part\")"),
            "{luau:#?}"
        );
        assert!(
            luau[1].text.contains("part.Parent = workspace"),
            "{luau:#?}"
        );
        // No JSON escaping and no join of the whole script onto one line.
        assert!(!luau[0].text.contains("\\n"), "{luau:#?}");

        let mut view =
            DetailView::for_approval("execute_luau", &lines, "58s", "Allow (A), Deny (D).");
        let (text, styled) = styled_text(&mut view);
        assert!(styled, "expected highlighted spans: {text}");
        assert!(text.contains("local part = Instance.new"), "{text}");

        // Plain JSON numbers and booleans stay plain.
        let arguments = json!({"count": 3, "flag": true})
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        assert!(lines.iter().all(|line| !line.luau), "{lines:#?}");
        let mut view = DetailView::for_approval("echo", &lines, "58s", "Allow (A).");
        let (text, styled) = styled_text(&mut view);
        assert!(!styled, "expected no styles: {text}");
        assert!(text.contains("\"count\": 3"), "{text}");
    }

    #[test]
    fn a_luau_block_is_lexed_as_a_whole_not_line_by_line() {
        // A long string closes on a line that begins with `--]]`, and
        // the code after it really runs. Lexing one line at a time would
        // call the whole line a comment and hide the code.
        let source = "local s = [[\nhello\n--]] print(\"hi\")";
        let arguments = json!({ "code": source })
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        assert_eq!(
            lines.iter().filter(|line| line.luau).count(),
            3,
            "{lines:#?}"
        );
        let mut view = DetailView::for_approval("execute_luau", &lines, "58s", "Allow (A).");
        let rows = view.body(80, 200);
        let string = markup::luau_style(markup::LuauKind::String);
        let comment = markup::luau_style(markup::LuauKind::Comment);
        let global = markup::luau_style(markup::LuauKind::Global);
        let closing = rows
            .iter()
            .find(|row| row.spans.iter().any(|span| span.content.contains("--]]")))
            .expect("closing row");
        let closing_span = closing
            .spans
            .iter()
            .find(|span| span.content.contains("--]]"))
            .expect("closing span");
        assert_eq!(closing_span.style, string, "{closing:?}");
        assert!(
            closing
                .spans
                .iter()
                .any(|span| span.content.contains("print") && span.style == global),
            "the code after the string close must not be a comment: {closing:?}"
        );
        assert!(
            closing
                .spans
                .iter()
                .any(|span| span.content.contains("\"hi\"") && span.style == string),
            "the string after the close must be a string: {closing:?}"
        );
        assert!(
            !closing.spans.iter().any(|span| span.style == comment),
            "no part of the closing line is a comment: {closing:?}"
        );
        // The line inside the long string is string styled too.
        let inside = rows
            .iter()
            .find(|row| row.spans.iter().any(|span| span.content.contains("hello")))
            .expect("inside row");
        assert!(
            inside.spans.iter().all(|span| span.style == string),
            "inside the long string: {inside:?}"
        );
    }

    #[test]
    fn a_long_comment_keeps_its_body_commented_on_every_line() {
        let source = "--[[\nthis is a comment\n]]\nlocal x = 1";
        let arguments = json!({ "code": source })
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        let mut view = DetailView::for_approval("execute_luau", &lines, "58s", "Allow (A).");
        let rows = view.body(80, 200);
        let comment = markup::luau_style(markup::LuauKind::Comment);
        let keyword = markup::luau_style(markup::LuauKind::Keyword);
        let body = rows
            .iter()
            .find(|row| {
                row.spans
                    .iter()
                    .any(|span| span.content.contains("this is a comment"))
            })
            .expect("comment body row");
        assert!(
            body.spans.iter().all(|span| span.style == comment),
            "the comment body stays a comment: {body:?}"
        );
        let code = rows
            .iter()
            .find(|row| row.spans.iter().any(|span| span.content.contains("local")))
            .expect("code row");
        assert!(
            code.spans
                .iter()
                .any(|span| span.content == "local" && span.style == keyword),
            "the code after the comment is code: {code:?}"
        );
    }

    #[test]
    fn a_single_line_string_argument_stays_on_one_line() {
        let arguments = json!({"text": "hello leash"})
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(text, vec!["{", "  \"text\": \"hello leash\"", "}"]);
    }

    #[test]
    fn argument_text_cannot_spoof_extra_fields() {
        // RT-03, case 1: a quote breakout in a single-line value
        // stays inside its quotes.
        let arguments = json!({"code": "safe\", \"admin\": true"})
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        let text: Vec<&str> = lines.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(
            text,
            vec!["{", "  \"code\": \"safe\\\", \\\"admin\\\": true\"", "}"],
            "{lines:#?}"
        );

        // Case 2: a newline followed by a fake field stays a value
        // line, behind the gutter.
        let arguments = json!({"code": "safe\n\"admin\": true,"})
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        assert!(
            lines
                .iter()
                .any(|line| line.text == "    | \"admin\": true,"),
            "{lines:#?}"
        );
        assert!(
            !lines
                .iter()
                .any(|line| line.text.starts_with("  \"admin\"")),
            "a value line poses as a field: {lines:#?}"
        );

        // Case 3: keys that used to sanitize to the same text stay
        // distinct, and a quote in a key is escaped.
        let mut object = serde_json::Map::new();
        object.insert("a\u{7}b".to_owned(), json!(1));
        object.insert("a?b".to_owned(), json!(2));
        object.insert("a\"b".to_owned(), json!(3));
        let lines = arguments_detail_lines(&object);
        let joined = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("\"a\\u{7}b\": 1"), "{joined}");
        assert!(joined.contains("\"a?b\": 2"), "{joined}");
        assert!(joined.contains("\"a\\\"b\": 3"), "{joined}");

        // Nested values get the same faithful quoting.
        let arguments = json!({"opts": {"note": "x\", \"admin\": true", "n": 1}})
            .as_object()
            .cloned()
            .expect("object");
        let lines = arguments_detail_lines(&arguments);
        let joined = lines
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("\\\"admin\\\""), "{joined}");
        assert!(!joined.contains(": \"x\", "), "{joined}");
    }

    #[test]
    fn a_long_result_is_cut_when_it_is_stored_but_not_when_it_is_approved() {
        // The stored copy is capped; the approval text is not.
        let big = "y".repeat(MAX_RESULT_CHARS + 1000);
        let stored = cap_result_lines(markup::display_lines(&big));
        assert!(stored.last().expect("last").contains("result too long"));
        let lines = highlighted_argument_lines(&big);
        let joined: usize = lines.iter().map(|line| line.text.chars().count()).sum();
        assert_eq!(joined, big.chars().count());
    }

    #[test]
    fn response_lines_report_tool_level_errors() {
        let error = CallToolResult::error(vec![ContentBlock::text("boom")]);
        let (lines, is_error) = response_lines(&CallToolResponse::Complete(error));
        assert!(is_error);
        assert_eq!(lines, vec!["boom".to_owned()]);
    }
}
