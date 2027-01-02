//! Text that came from the agent or from Studio is hostile. Nothing in
//! here ever leaves a character the terminal would act on: control
//! characters, DEL, C1 controls, zero width and bidirectional
//! formatting characters all become visible symbols first.
//!
//! Also holds the small hand written Luau highlighter used by the log
//! detail view and the approval popup.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// What a visible symbol stands for. `None` means the character is safe
/// to show as it is.
fn visible_symbol(c: char) -> Option<char> {
    match c {
        // C0 controls, DEL, and C1 controls, which include the
        // bidirectional controls left over from that range.
        c if c.is_control() => Some('?'),
        // Invisible characters that can hide or reorder text. This
        // covers the ranges the phase 6 red team found passing
        // through (RT-07): the Arabic letter mark, tag characters,
        // the line and paragraph separators, the soft hyphen, the
        // Mongolian vowel separator, U+2065 in the middle of the
        // format block, and the musical begin and end marks.
        '\u{00AD}'
        | '\u{061C}'
        | '\u{180E}'
        | '\u{200B}'..='\u{200F}'
        | '\u{2028}'
        | '\u{2029}'
        | '\u{202A}'..='\u{202E}'
        | '\u{2060}'..='\u{206F}'
        | '\u{FEFF}'
        | '\u{FFF9}'..='\u{FFFB}'
        | '\u{1D173}'..='\u{1D17A}'
        | '\u{E0000}'..='\u{E007F}' => Some('?'),
        _ => None,
    }
}

/// True when the character must never reach the terminal raw: control
/// characters, invisible characters, and bidirectional formatting
/// characters all count.
pub fn is_unsafe_char(c: char) -> bool {
    visible_symbol(c).is_some()
}

/// True when the text contains a character that must not reach the
/// terminal raw.
pub fn contains_unsafe(text: &str) -> bool {
    text.chars().any(is_unsafe_char)
}

/// Replace every unsafe character with a visible symbol, including
/// newlines and tabs. Use this for one-line text such as names.
pub fn sanitize(text: &str) -> String {
    text.chars()
        .map(|c| visible_symbol(c).unwrap_or(c))
        .collect()
}

/// Replace every unsafe character, but keep newlines for layout and
/// turn tabs into four spaces. No raw control character survives.
pub fn sanitize_display(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            other => out.push(visible_symbol(other).unwrap_or(other)),
        }
    }
    out
}

/// Split text into terminal-safe display lines.
pub fn display_lines(text: &str) -> Vec<String> {
    sanitize_display(text)
        .lines()
        .map(ToOwned::to_owned)
        .collect()
}

/// Encode one unsafe character as literal `\u{hex}` text, so two
/// different raw strings never collapse to the same display text the
/// way replacing with `?` would (RT-03). Safe characters pass through.
fn escape_char(c: char, out: &mut String) {
    if is_unsafe_char(c) {
        out.push_str(&format!("\\u{{{:x}}}", c as u32));
    } else {
        out.push(c);
    }
}

/// A faithful terminal-safe encoding of a name, for places where the
/// exact name matters: the approval popup, the call record, and the
/// Permissions tab (RT-03). Unsafe characters become `\u{hex}` and a
/// backslash is doubled, so the encoding stays unambiguous. Ordinary
/// names read exactly as they are.
pub fn escape_display_name(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\\' {
            out.push_str("\\\\");
        } else {
            escape_char(c, &mut out);
        }
    }
    out
}

/// A faithful JSON-style quoted encoding of a string, for argument
/// keys and single-line string values in the approval and detail
/// views (RT-03). Quotes and backslashes are escaped, and unsafe
/// characters become `\u{hex}`, so a value can never break out of its
/// quotes and pose as another field, and two different keys never
/// display as the same key.
pub fn json_escape_display(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => escape_char(other, &mut out),
        }
    }
    out.push('"');
    out
}

/// Encode a line of a multi-line string value for display: unsafe
/// characters become `\u{hex}` and tabs become four spaces, but the
/// line itself is otherwise shown as it is, so Luau code still reads
/// as code (RT-03). The caller frames these lines as value lines, so
/// they cannot be mistaken for argument fields.
pub fn escape_display_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => out.push_str("    "),
            other => escape_char(other, &mut out),
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LuauKind {
    Keyword,
    String,
    Comment,
    Number,
    Global,
    Plain,
}

pub fn luau_style(kind: LuauKind) -> Style {
    match kind {
        LuauKind::Keyword => Style::default().fg(Color::Magenta),
        LuauKind::String => Style::default().fg(Color::Green),
        LuauKind::Comment => Style::default().fg(Color::DarkGray),
        LuauKind::Number => Style::default().fg(Color::Cyan),
        LuauKind::Global => Style::default().fg(Color::Yellow),
        LuauKind::Plain => Style::default(),
    }
}

const KEYWORDS: &[&str] = &[
    "and", "break", "continue", "do", "else", "elseif", "end", "for", "function", "if", "in",
    "local", "not", "or", "repeat", "return", "then", "until", "while",
];

/// Roblox and Luau globals. The list is short on purpose: this is a
/// highlighter, not a language server.
const GLOBALS: &[&str] = &[
    "game",
    "workspace",
    "script",
    "Instance",
    "Enum",
    "Color3",
    "Vector2",
    "Vector3",
    "CFrame",
    "UDim",
    "UDim2",
    "TweenInfo",
    "task",
    "wait",
    "spawn",
    "delay",
    "tick",
    "time",
    "print",
    "warn",
    "error",
    "assert",
    "pairs",
    "ipairs",
    "next",
    "select",
    "type",
    "typeof",
    "tostring",
    "tonumber",
    "setmetatable",
    "getmetatable",
    "pcall",
    "xpcall",
    "require",
    "string",
    "table",
    "math",
    "os",
    "coroutine",
    "utf8",
    "bit32",
    "SharedTable",
    "RaycastParams",
    "OverlapParams",
    "Random",
    "PhysicalProperties",
    "BrickColor",
    "NumberRange",
    "NumberSequence",
    "ColorSequence",
    "NumberSequenceKeypoint",
    "ColorSequenceKeypoint",
    "DateTime",
    "Rect",
    "Ray",
    "Region3",
    "Faces",
    "Axes",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: LuauKind,
    pub text: String,
}

fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Lex Luau into tokens. Handles keywords, quoted strings, long strings
/// and long comments with any number of `=` signs, line comments,
/// numbers, and Roblox globals. Everything else is plain text and the
/// original characters are kept in order.
pub fn tokenize(source: &str) -> Vec<Token> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens: Vec<Token> = Vec::new();
    let mut index = 0;
    let mut plain = String::new();

    fn flush(plain: &mut String, tokens: &mut Vec<Token>) {
        if !plain.is_empty() {
            tokens.push(Token {
                kind: LuauKind::Plain,
                text: std::mem::take(plain),
            });
        }
    }

    while index < chars.len() {
        let c = chars[index];

        // Comments: --[=[ long ]=] or -- to the end of the line.
        if c == '-' && chars.get(index + 1) == Some(&'-') {
            flush(&mut plain, &mut tokens);
            let start = index;
            index += 2;
            if let Some((equals, content_start)) = long_bracket(&chars, index) {
                index = content_start;
                while index < chars.len() && !at_long_close(&chars, index, equals) {
                    index += 1;
                }
                index = (index + equals + 2).min(chars.len());
            } else {
                while index < chars.len() && chars[index] != '\n' {
                    index += 1;
                }
            }
            tokens.push(Token {
                kind: LuauKind::Comment,
                text: chars[start..index].iter().collect(),
            });
            continue;
        }

        // Strings: 'x', "x", [[x]], [=[x]=].
        if c == '"' || c == '\'' {
            flush(&mut plain, &mut tokens);
            let start = index;
            index += 1;
            while index < chars.len() {
                let current = chars[index];
                index += 1;
                if current == '\\' && index < chars.len() {
                    index += 1;
                    continue;
                }
                if current == c || current == '\n' {
                    break;
                }
            }
            tokens.push(Token {
                kind: LuauKind::String,
                text: chars[start..index].iter().collect(),
            });
            continue;
        }
        if c == '[' {
            if let Some((equals, content_start)) = long_bracket(&chars, index) {
                flush(&mut plain, &mut tokens);
                let start = index;
                index = content_start;
                while index < chars.len() && !at_long_close(&chars, index, equals) {
                    index += 1;
                }
                index = (index + equals + 2).min(chars.len());
                tokens.push(Token {
                    kind: LuauKind::String,
                    text: chars[start..index].iter().collect(),
                });
                continue;
            }
        }

        // Numbers: 123, 1.5, .5, 0xFF, 0b1010, 1e-3.
        if c.is_ascii_digit()
            || (c == '.'
                && chars
                    .get(index + 1)
                    .is_some_and(|next| next.is_ascii_digit()))
        {
            flush(&mut plain, &mut tokens);
            let start = index;
            let radix_prefix = c == '0'
                && chars
                    .get(index + 1)
                    .is_some_and(|next| matches!(next, 'x' | 'X' | 'b' | 'B'));
            if radix_prefix {
                index += 2;
                while index < chars.len() && chars[index].is_ascii_hexdigit() {
                    index += 1;
                }
            } else {
                while index < chars.len() && chars[index].is_ascii_digit() {
                    index += 1;
                }
                if chars.get(index) == Some(&'.') {
                    index += 1;
                    while index < chars.len() && chars[index].is_ascii_digit() {
                        index += 1;
                    }
                }
                if chars
                    .get(index)
                    .is_some_and(|next| matches!(next, 'e' | 'E'))
                {
                    let mut look = index + 1;
                    if chars
                        .get(look)
                        .is_some_and(|next| matches!(next, '+' | '-'))
                    {
                        look += 1;
                    }
                    if chars.get(look).is_some_and(|next| next.is_ascii_digit()) {
                        index = look;
                        while index < chars.len() && chars[index].is_ascii_digit() {
                            index += 1;
                        }
                    }
                }
            }
            tokens.push(Token {
                kind: LuauKind::Number,
                text: chars[start..index].iter().collect(),
            });
            continue;
        }

        // Identifiers, keywords, and globals.
        if is_ident_start(c) {
            let start = index;
            while index < chars.len() && is_ident_continue(chars[index]) {
                index += 1;
            }
            let word: String = chars[start..index].iter().collect();
            let kind = if KEYWORDS.contains(&word.as_str()) {
                LuauKind::Keyword
            } else if GLOBALS.contains(&word.as_str()) {
                LuauKind::Global
            } else {
                LuauKind::Plain
            };
            if kind == LuauKind::Plain {
                plain.push_str(&word);
            } else {
                flush(&mut plain, &mut tokens);
                tokens.push(Token { kind, text: word });
            }
            continue;
        }

        plain.push(c);
        index += 1;
    }
    flush(&mut plain, &mut tokens);
    tokens
}

/// At `index`, is there a long bracket opener `[`, `=`, ..., `[`?
/// Returns how many `=` signs it has and the index just past it.
fn long_bracket(chars: &[char], index: usize) -> Option<(usize, usize)> {
    if chars.get(index) != Some(&'[') {
        return None;
    }
    let mut look = index + 1;
    let mut equals = 0;
    while chars.get(look) == Some(&'=') {
        equals += 1;
        look += 1;
    }
    if chars.get(look) == Some(&'[') {
        Some((equals, look + 1))
    } else {
        None
    }
}

/// At `index`, is there a long bracket closer `]`, `=`, ..., `]`?
fn at_long_close(chars: &[char], index: usize, equals: usize) -> bool {
    if chars.get(index) != Some(&']') {
        return false;
    }
    for offset in 1..=equals {
        if chars.get(index + offset) != Some(&'=') {
            return false;
        }
    }
    chars.get(index + equals + 1) == Some(&']')
}

/// Highlight Luau source into terminal-safe styled lines. Unsafe
/// characters are replaced before tokenizing, so no token can carry one
/// to the terminal. Long strings and long comments that span lines stay
/// highlighted on every line they cover.
pub fn highlight_luau(source: &str) -> Vec<Line<'static>> {
    let safe = sanitize_display(source);
    let tokens = tokenize(&safe);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut current: Vec<Span<'static>> = Vec::new();

    for token in tokens {
        let style = luau_style(token.kind);
        let mut parts = token.text.split('\n').peekable();
        while let Some(part) = parts.next() {
            if !part.is_empty() {
                current.push(Span::styled(part.to_owned(), style));
            }
            if parts.peek().is_some() {
                lines.push(Line::from(std::mem::take(&mut current)));
            }
        }
    }
    lines.push(Line::from(current));
    if lines.len() > 1 && lines.last().is_some_and(|line| line.spans.is_empty()) {
        lines.pop();
    }
    lines
}

/// True when the text has the shape of Luau worth highlighting. Used to
/// choose the highlighter over plain text for one string argument.
pub fn looks_like_luau(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower
        .split(|c: char| !is_ident_continue(c))
        .any(|word| matches!(word, "local" | "function" | "end" | "return" | "then"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(source: &str) -> Vec<(LuauKind, String)> {
        tokenize(source)
            .into_iter()
            .map(|token| (token.kind, token.text))
            .collect()
    }

    #[test]
    fn control_and_invisible_characters_become_visible() {
        assert_eq!(sanitize("a\u{7}b"), "a?b");
        assert_eq!(sanitize("a\u{1b}[31mb"), "a?[31mb");
        assert_eq!(sanitize("a\nb"), "a?b");
        assert_eq!(sanitize("a\u{7f}b"), "a?b");
        // C1 controls
        assert_eq!(sanitize("a\u{9b}b"), "a?b");
        // Zero width characters
        assert_eq!(sanitize("a\u{200b}b"), "a?b");
        assert_eq!(sanitize("a\u{200e}b"), "a?b");
        // Bidirectional overrides and isolates
        assert_eq!(sanitize("a\u{202e}b"), "a?b");
        assert_eq!(sanitize("a\u{2066}b"), "a?b");
        assert_eq!(sanitize("a\u{feff}b"), "a?b");
        assert_eq!(sanitize("plain"), "plain");
    }

    #[test]
    fn display_sanitize_keeps_newlines_and_expands_tabs() {
        assert_eq!(sanitize_display("a\nb\tc\u{7}"), "a\nb    c?");
        assert_eq!(display_lines("a\nb").len(), 2);
        assert_eq!(display_lines("a\tb"), vec!["a    b".to_owned()]);
    }

    #[test]
    fn missed_invisible_and_bidi_characters_become_visible() {
        // RT-07: every character the red team found passing through
        // unchanged is now an unsafe character.
        for bad in [
            '\u{061C}',  // Arabic letter mark
            '\u{E0001}', // language tag
            '\u{E0020}', // first tag character
            '\u{E0041}', // tag 'A'
            '\u{E007F}', // tag delete
            '\u{2028}',  // line separator
            '\u{2029}',  // paragraph separator
            '\u{00AD}',  // soft hyphen
            '\u{180E}',  // Mongolian vowel separator
            '\u{2065}',  // unassigned in the format block
            '\u{1D173}', // musical begin beam
            '\u{1D17A}', // musical end phrase
        ] {
            assert!(is_unsafe_char(bad), "U+{:04X} must be unsafe", bad as u32);
            assert_eq!(sanitize(&format!("a{bad}b")), "a?b", "U+{:04X}", bad as u32);
            assert!(
                contains_unsafe(&format!("agent{bad}")),
                "U+{:04X} must fail a name check",
                bad as u32
            );
        }
        // Ordinary combining marks are text, not findings, and stay.
        assert!(!is_unsafe_char('\u{0301}'));
        assert!(!contains_unsafe("agent\u{0301}"));
    }

    #[test]
    fn escaping_keeps_names_distinct() {
        // RT-03: two names that differ only in an unsafe character
        // encode differently, and a literal backslash cannot be
        // mistaken for an encoded character.
        assert_eq!(escape_display_name("plain"), "plain");
        assert_eq!(escape_display_name("danger\u{7}tool"), "danger\\u{7}tool");
        assert_eq!(escape_display_name("danger?tool"), "danger?tool");
        assert_ne!(escape_display_name("a\u{7}b"), escape_display_name("a?b"));
        assert_eq!(escape_display_name("a\\u{7}b"), "a\\\\u{7}b");
        assert_eq!(escape_display_name("a\nb"), "a\\u{a}b");
        // Quoted JSON form escapes quotes too.
        assert_eq!(json_escape_display("a\"b"), "\"a\\\"b\"");
        assert_eq!(json_escape_display("a\u{7}b"), "\"a\\u{7}b\"");
        assert_eq!(json_escape_display("plain"), "\"plain\"");
        assert_eq!(escape_display_line("a\tb\u{202e}"), "a    b\\u{202e}");
    }

    #[test]
    fn unsafe_detection_covers_names_and_text() {
        assert!(contains_unsafe("agent\u{202e}name"));
        assert!(contains_unsafe("agent\u{200b}"));
        assert!(contains_unsafe("agent\u{7}"));
        assert!(!contains_unsafe("plain-agent_1"));
    }

    #[test]
    fn keywords_strings_comments_numbers_and_globals() {
        assert_eq!(
            kinds("local x = 42 -- note"),
            vec![
                (LuauKind::Keyword, "local".to_owned()),
                (LuauKind::Plain, " x = ".to_owned()),
                (LuauKind::Number, "42".to_owned()),
                (LuauKind::Plain, " ".to_owned()),
                (LuauKind::Comment, "-- note".to_owned()),
            ]
        );

        assert_eq!(
            kinds("print(\"hi\")"),
            vec![
                (LuauKind::Global, "print".to_owned()),
                (LuauKind::Plain, "(".to_owned()),
                (LuauKind::String, "\"hi\"".to_owned()),
                (LuauKind::Plain, ")".to_owned()),
            ]
        );

        let tokens = kinds("game.Workspace:FindFirstChild('x')");
        assert_eq!(tokens[0], (LuauKind::Global, "game".to_owned()));
        assert_eq!(
            tokens[1],
            (LuauKind::Plain, ".Workspace:FindFirstChild(".to_owned())
        );
        assert_eq!(tokens[2], (LuauKind::String, "'x'".to_owned()));
    }

    #[test]
    fn long_strings_and_long_comments_keep_their_body_plain() {
        assert_eq!(
            kinds("local s = [[local x = 1]]"),
            vec![
                (LuauKind::Keyword, "local".to_owned()),
                (LuauKind::Plain, " s = ".to_owned()),
                (LuauKind::String, "[[local x = 1]]".to_owned()),
            ]
        );

        let tokens = kinds("local s = [==[a ]] b]==]");
        assert_eq!(tokens.last().expect("string token").1, "[==[a ]] b]==]");
        assert_eq!(tokens.last().expect("string token").0, LuauKind::String);

        let tokens = kinds("--[[\nlocal x\n]]\nreturn x");
        assert_eq!(tokens[0].0, LuauKind::Comment);
        assert_eq!(tokens[0].1, "--[[\nlocal x\n]]");
        // The local inside the long comment is not a keyword: it never
        // becomes its own token.
        assert!(
            !tokens
                .iter()
                .any(|(kind, text)| *kind == LuauKind::Keyword && text == "local"),
            "{tokens:?}"
        );
        assert!(tokens
            .iter()
            .any(|(kind, text)| *kind == LuauKind::Keyword && text == "return"));

        let tokens = kinds("--[=[ long ]=] end");
        assert_eq!(tokens[0], (LuauKind::Comment, "--[=[ long ]=]".to_owned()));
        assert_eq!(tokens[2], (LuauKind::Keyword, "end".to_owned()));
    }

    #[test]
    fn numbers_cover_hex_binary_floats_and_exponents() {
        for text in ["0xFF", "1.5", "1e-3", "0b1010"] {
            let tokens = kinds(text);
            assert_eq!(tokens[0], (LuauKind::Number, text.to_owned()), "{text}");
        }
    }

    #[test]
    fn unterminated_strings_stop_at_the_end() {
        let tokens = kinds("print(\"never closed");
        assert_eq!(tokens.last().expect("string").0, LuauKind::String);
        assert_eq!(tokens.last().expect("string").1, "\"never closed");

        let tokens = kinds("local s = [[abc");
        assert_eq!(tokens.last().expect("string").0, LuauKind::String);
        assert_eq!(tokens.last().expect("string").1, "[[abc");
    }

    #[test]
    fn highlighting_splits_multiline_tokens_and_sanitizes() {
        let lines = highlight_luau("local s = [[\nline\ntext]] -- end");
        assert_eq!(lines.len(), 3, "{lines:?}");
        // The middle line is still inside the string, so it is styled.
        assert!(
            !lines[1].spans.is_empty()
                && lines[1]
                    .spans
                    .iter()
                    .all(|span| span.style == luau_style(LuauKind::String)),
            "{:?}",
            lines[1]
        );

        // Escape sequences in a string cannot reach the terminal.
        let lines = highlight_luau("print(\"\u{1b}[31mred\")");
        let rendered: String = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .map(|span| span.content.as_ref())
            .collect();
        assert!(!rendered.contains('\u{1b}'), "{rendered:?}");
        assert!(rendered.contains("?[31mred"), "{rendered:?}");
    }

    #[test]
    fn luau_detection_is_purposeful() {
        assert!(looks_like_luau("local part = Instance.new(\"Part\")"));
        assert!(looks_like_luau("return game.Workspace"));
        assert!(!looks_like_luau("{\"text\": \"hello\"}"));
        assert!(!looks_like_luau("just a sentence"));
    }
}
