// =============================================================================
//  Title        : atb page layout
//  File         : src/doc.rs
//  Description  : Turns what the page script reports into lines of text, for the
//                 terminal and for agents.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.1
//  Created      : 2026-12-27
//  Updated      : 2027-01-01
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! The page as text: what the page script returns, laid out for a screen or written out for an agent.
use std::collections::HashMap;

use serde::{Deserialize, Deserializer};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const STRIKE: u8 = 8;
pub const CODE: u8 = 16;

/// Page text reaches a terminal, where control characters are commands and bidi overrides can
/// disguise what a line says, so neither survives.
pub fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            // Line breaks to whoever reads the text, but not to what puts it on one line.
            '\u{2028}' | '\u{2029}' => out.push(' '),
            '\u{ad}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{feff}' => {}
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

pub fn clean_line(s: &str) -> String {
    clean(s).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn cleaned<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(clean(&String::deserialize(d)?))
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Span {
    #[serde(rename = "x", deserialize_with = "cleaned")]
    pub text: String,
    #[serde(rename = "b")]
    pub style: u8,
    #[serde(rename = "r")]
    pub id: u32,
    /// Kind of form control, empty for plain text.
    #[serde(rename = "c")]
    pub control: String,
    #[serde(rename = "v", deserialize_with = "cleaned")]
    pub value: String,
    #[serde(rename = "p", deserialize_with = "cleaned")]
    pub label: String,
    #[serde(rename = "o")]
    pub on: bool,
    #[serde(rename = "d")]
    pub disabled: bool,
    #[serde(rename = "w")]
    pub width: u16,
    #[serde(rename = "e")]
    pub expanded: Option<bool>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Cell {
    #[serde(rename = "s")]
    pub spans: Vec<Span>,
    #[serde(rename = "h")]
    pub head: bool,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Block {
    #[serde(rename = "t")]
    pub kind: String,
    #[serde(rename = "n")]
    pub level: u8,
    #[serde(rename = "i")]
    pub indent: u8,
    #[serde(rename = "q")]
    pub quote: u8,
    #[serde(rename = "g")]
    pub gap: bool,
    #[serde(rename = "m", deserialize_with = "cleaned")]
    pub mark: String,
    #[serde(rename = "s")]
    pub spans: Vec<Span>,
    pub rows: Vec<Vec<Cell>>,
    #[serde(rename = "r")]
    pub id: u32,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Doc {
    #[serde(deserialize_with = "cleaned")]
    pub title: String,
    #[serde(deserialize_with = "cleaned")]
    pub url: String,
    pub blocks: Vec<Block>,
    pub links: HashMap<u32, String>,
    #[serde(rename = "trunc")]
    pub truncated: bool,
    /// A frame did not answer in time, so its content is missing.
    #[serde(skip)]
    pub late: bool,
}

impl Doc {
    pub fn spans(&self) -> impl Iterator<Item = &Span> {
        self.blocks.iter().flat_map(|b| b.spans.iter().chain(b.rows.iter().flatten().flat_map(|c| &c.spans)))
    }

    pub fn control(&self, id: u32) -> Option<&Span> {
        self.spans().find(|s| s.id == id && !s.control.is_empty())
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Text,
    Head(u8),
    Control,
    Mark,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Seg {
    pub text: String,
    pub style: u8,
    pub id: u32,
    pub kind: Kind,
}

pub type Line = Vec<Seg>;

fn cut(s: &str, width: usize) -> String {
    let mut w = 0;
    s.chars()
        .take_while(|c| {
            w += c.width().unwrap_or(0);
            w <= width
        })
        .collect()
}

fn pad(s: &str, width: usize) -> String {
    let s = cut(s, width);
    let w = s.width();
    s + &" ".repeat(width.saturating_sub(w))
}

fn draw_control(s: &Span) -> String {
    let one = |t: &str| t.split_whitespace().collect::<Vec<_>>().join(" ");
    let field = |t: String| format!("[{}]", pad(&t, s.width.clamp(6, 60) as usize).replace(' ', "_"));
    match s.control.as_str() {
        "btn" => format!(
            "[ {}{} ]",
            one(&s.text),
            match s.expanded {
                Some(true) => " ▴",
                Some(false) => " ▾",
                None => "",
            }
        ),
        "check" => (if s.on { "[x]" } else { "[ ]" }).into(),
        "radio" => (if s.on { "(•)" } else { "( )" }).into(),
        "sel" => format!("[{} ▾]", cut(&one(&s.value), 40)),
        "file" => format!("[{}]", if s.value.is_empty() { "choose file".into() } else { one(&s.value) }),
        "pass" => field(if s.on { "••••••••".into() } else { String::new() }),
        _ if s.value.is_empty() => field(one(&s.label)),
        _ => field(one(&s.value)),
    }
}

/// Breaks at spaces, after wide characters, and anywhere when a word is longer than the line.
fn wrap(spans: &[Span], width: usize, kind: Kind) -> Vec<Line> {
    struct Ch {
        c: char,
        w: usize,
        span: usize,
        after: bool,
    }
    let width = width.max(4);
    let mut chars = Vec::new();
    for (span, s) in spans.iter().enumerate() {
        if s.control.is_empty() {
            chars.extend(s.text.chars().map(|c| {
                let w = c.width().unwrap_or(0);
                Ch { c, w, span, after: c == ' ' || w == 2 }
            }));
        } else {
            chars.extend(cut(&draw_control(s), width).chars().map(|c| Ch { c, w: c.width().unwrap_or(0), span, after: false }));
            if let Some(l) = chars.last_mut() {
                l.after = true;
            }
        }
    }
    let mut out = Vec::new();
    let mut emit = |part: &[Ch]| {
        let mut end = part.len();
        while end > 0 && part[end - 1].c == ' ' {
            end -= 1;
        }
        let mut line: Line = Vec::new();
        let mut last = usize::MAX;
        for ch in &part[..end] {
            if ch.span != last {
                let s = &spans[ch.span];
                let kind = if s.control.is_empty() { kind } else { Kind::Control };
                line.push(Seg { text: String::new(), style: s.style, id: s.id, kind });
                last = ch.span;
            }
            line.last_mut().unwrap().text.push(ch.c);
        }
        out.push(line);
    };
    let (mut start, mut i, mut col, mut stop) = (0, 0, 0, None);
    while i < chars.len() {
        if chars[i].c == '\n' {
            emit(&chars[start..i]);
            (start, col, stop) = (i + 1, 0, None);
        } else if col + chars[i].w > width && i > start && chars[i].c != ' ' {
            let next = stop.unwrap_or(i);
            emit(&chars[start..next]);
            (start, i, col, stop) = (next, next, 0, None);
            continue;
        } else {
            col += chars[i].w;
            if chars[i].after {
                stop = Some(i + 1);
            }
        }
        i += 1;
    }
    if start < chars.len() || start == 0 {
        emit(&chars[start..]);
    }
    out
}

fn line_width(l: &Line) -> usize {
    l.iter().map(|s| s.text.width()).sum()
}

fn plain(text: impl Into<String>, kind: Kind) -> Seg {
    Seg { text: text.into(), style: 0, id: 0, kind }
}

fn table(rows: &[Vec<Cell>], width: usize) -> Vec<Line> {
    const SEP: &str = " │ ";
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return Vec::new();
    }
    let mut natural = vec![1usize; cols];
    let mut least = vec![1usize; cols];
    for row in rows {
        for (i, c) in row.iter().enumerate() {
            for l in wrap(&c.spans, usize::MAX / 2, Kind::Text) {
                natural[i] = natural[i].max(line_width(&l));
                let words = l.iter().map(|s| s.text.as_str()).collect::<String>();
                let longest = words.split(' ').map(UnicodeWidthStr::width).max().unwrap_or(1);
                least[i] = least[i].max(longest.min(14));
            }
        }
    }
    let room = width.saturating_sub(SEP.width() * (cols - 1));
    let mut out = Vec::new();
    if least.iter().sum::<usize>() > room {
        // Too many columns for the screen: one line per row, cells joined.
        for row in rows {
            let mut spans: Vec<Span> = Vec::new();
            for c in row.iter().filter(|c| !c.spans.is_empty()) {
                if !spans.is_empty() {
                    spans.push(Span { text: " · ".into(), ..Span::default() });
                }
                spans.extend(c.spans.iter().cloned());
            }
            out.extend(wrap(&spans, width, Kind::Text));
        }
        return out;
    }
    let mut widths = natural;
    while widths.iter().sum::<usize>() > room {
        let i = (0..cols).filter(|&i| widths[i] > least[i]).max_by_key(|&i| widths[i]).unwrap();
        widths[i] -= 1;
    }
    for (n, row) in rows.iter().enumerate() {
        let cells: Vec<Vec<Line>> =
            (0..cols).map(|i| row.get(i).map_or_else(Vec::new, |c| wrap(&c.spans, widths[i], Kind::Text))).collect();
        for y in 0..cells.iter().map(Vec::len).max().unwrap_or(1) {
            let mut line = Line::new();
            for (i, cell) in cells.iter().enumerate() {
                if i > 0 {
                    line.push(plain(SEP, Kind::Mark));
                }
                let part = cell.get(y).cloned().unwrap_or_default();
                let space = widths[i].saturating_sub(line_width(&part));
                line.extend(part);
                if i + 1 < cols {
                    line.push(plain(" ".repeat(space), Kind::Text));
                }
            }
            out.push(line);
        }
        if n == 0 && row.iter().all(|c| c.head) && rows.len() > 1 {
            let rule = widths.iter().map(|w| "─".repeat(*w)).collect::<Vec<_>>().join("─┼─");
            out.push(vec![plain(rule, Kind::Mark)]);
        }
    }
    out
}

pub fn layout(doc: &Doc, width: usize) -> Vec<Line> {
    let width = width.max(20);
    let mut out: Vec<Line> = Vec::new();
    for b in &doc.blocks {
        if (b.gap || b.kind == "h") && out.last().is_some_and(|l| !l.is_empty()) {
            out.push(Vec::new());
        }
        let quote = "│ ".repeat(b.quote.min(6) as usize);
        let indent = "  ".repeat(b.indent.min(10) as usize);
        let mark = if b.mark.is_empty() || b.kind == "hr" { String::new() } else { format!("{} ", b.mark) };
        let first = format!("{quote}{indent}{mark}");
        let rest = format!("{quote}{indent}{}", " ".repeat(mark.width()));
        let room = width.saturating_sub(first.width()).max(10);
        let lines = match b.kind.as_str() {
            "hr" if b.mark.is_empty() => vec![vec![plain("─".repeat(room), Kind::Mark)]],
            "hr" => {
                let side = "─".repeat(room.saturating_sub(b.mark.width() + 4).max(4));
                vec![vec![plain(format!("── {} {side}", b.mark), Kind::Mark)]]
            }
            "table" => table(&b.rows, room),
            "h" => wrap(&b.spans, room, Kind::Head(b.level)),
            _ => wrap(&b.spans, room, Kind::Text),
        };
        for (i, mut l) in lines.into_iter().enumerate() {
            let prefix = if i == 0 { &first } else { &rest };
            if !prefix.is_empty() {
                l.insert(0, plain(prefix.as_str(), Kind::Mark));
            }
            out.push(l);
        }
        if b.kind == "h" {
            out.push(Vec::new());
        }
    }
    while out.last().is_some_and(Vec::is_empty) {
        out.pop();
    }
    out
}

/// The page for an agent: one block per line, and `[e7]` before everything it can act on.
pub fn to_text(doc: &Doc, urls: bool) -> String {
    let spans = |list: &[Span]| -> String {
        let mut out = String::new();
        let mut last = 0;
        for s in list {
            if urls
                && last != 0
                && last != s.id
                && let Some(u) = doc.links.get(&last)
            {
                out.push_str(&format!("({u})"));
            }
            if s.control.is_empty() {
                if s.id != 0 && s.id != last {
                    out.push_str(&format!("[e{}]", s.id));
                }
                last = s.id;
                out.push_str(&s.text);
                continue;
            }
            last = s.id;
            let mut parts = vec![match s.control.as_str() {
                "btn" => format!("button \"{}\"", s.text.trim()),
                "check" => format!("checkbox {}", if s.on { "on" } else { "off" }),
                "radio" => format!("radio {}", if s.on { "on" } else { "off" }),
                "sel" => format!("list = \"{}\"", s.value),
                "file" => format!("file = \"{}\"", s.value),
                "pass" => format!("password {}", if s.on { "filled" } else { "empty" }),
                _ => format!("field = \"{}\"", s.value.replace('\n', "\\n")),
            }];
            if !s.label.is_empty() {
                parts.push(format!("({})", s.label));
            }
            match s.expanded {
                Some(true) => parts.push("expanded".into()),
                Some(false) => parts.push("collapsed".into()),
                None => {}
            }
            if s.disabled {
                parts.push("disabled".into());
            }
            out.push_str(&format!("[e{}]<{}>", s.id, parts.join(" ")));
        }
        if urls && let Some(u) = doc.links.get(&last) {
            out.push_str(&format!("({u})"));
        }
        out
    };
    let mut out = String::new();
    for b in &doc.blocks {
        let lead = format!("{}{}", "> ".repeat(b.quote as usize), "  ".repeat(b.indent as usize));
        match b.kind.as_str() {
            "hr" => out.push_str(&format!("--- {}\n", b.mark)),
            "h" => out.push_str(&format!("{lead}{} {}\n", "#".repeat(b.level.clamp(1, 6) as usize), spans(&b.spans).trim())),
            "table" => {
                for r in &b.rows {
                    let cells: Vec<_> = r.iter().map(|c| spans(&c.spans).trim().replace('\n', " ")).collect();
                    out.push_str(&format!("{lead}| {} |\n", cells.join(" | ")));
                }
            }
            "pre" => out.push_str(&format!("```\n{}\n```\n", spans(&b.spans).trim_end())),
            _ => {
                let mark = match b.mark.as_str() {
                    "" => String::new(),
                    "•" => "- ".into(),
                    m => format!("{m} "),
                };
                out.push_str(&format!("{lead}{mark}{}\n", spans(&b.spans).trim()));
            }
        }
    }
    if doc.truncated {
        out.push_str("--- the page is longer than atb reads\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> Span {
        Span { text: t.into(), ..Span::default() }
    }
    fn para(spans: Vec<Span>) -> Block {
        Block { kind: "p".into(), spans, ..Block::default() }
    }
    fn shown(blocks: Vec<Block>, width: usize) -> Vec<String> {
        let doc = Doc { blocks, ..Doc::default() };
        layout(&doc, width).iter().map(|l| l.iter().map(|s| s.text.as_str()).collect()).collect()
    }

    #[test]
    fn terminal_commands_in_page_text_are_dropped() {
        for (page, safe) in [
            ("a\x1b]52;c;ZXZpbA==\x07b", "a]52;c;ZXZpbA==b"),
            ("a\u{9b}31mb", "a31mb"),
            ("pay\u{202e}gnp.exe", "paygnp.exe"),
            ("caf\u{e9} 日本 👍", "caf\u{e9} 日本 👍"),
            ("one\u{2028}NOTE: two\u{2029}three", "one NOTE: two three"),
        ] {
            let json = serde_json::json!({ "title": page, "blocks": [{ "t": "p", "s": [{ "x": page, "v": page, "p": page }] }] });
            let doc: Doc = serde_json::from_value(json).unwrap();
            let s = &doc.blocks[0].spans[0];
            assert_eq!([&doc.title, &s.text, &s.value, &s.label], [safe; 4]);
        }
    }

    #[test]
    fn wrapping() {
        for (input, width, want) in [
            ("the quick brown fox jumps over", 20, vec!["the quick brown fox", "jumps over"]),
            ("abcdefghijklmnopqrstuvwxyz", 20, vec!["abcdefghijklmnopqrst", "uvwxyz"]),
            ("日本語日本語日本語日本語", 20, vec!["日本語日本語日本語日", "本語"]),
            ("one\ntwo", 20, vec!["one", "two"]),
            ("exactly twenty chars next", 20, vec!["exactly twenty chars", "next"]),
        ] {
            assert_eq!(shown(vec![para(vec![text(input)])], width), want);
        }
    }

    #[test]
    fn a_word_split_over_spans_stays_whole() {
        let link = Span { text: "documentation".into(), id: 3, ..Span::default() };
        let lines = shown(vec![para(vec![text("please read "), link, text(".")])], 25);
        assert_eq!(lines, ["please read", "documentation."]);
    }

    #[test]
    fn lists_quotes_and_headings() {
        let item = |mark: &str, indent, t: &str| Block { mark: mark.into(), indent, ..para(vec![text(t)]) };
        let head = Block { kind: "h".into(), level: 1, ..para(vec![text("Title")]) };
        let quote = Block { quote: 1, ..para(vec![text("said once and then said again")]) };
        assert_eq!(
            shown(vec![para(vec![text("intro")]), head, item("•", 0, "a longer item that wraps"), item("2.", 1, "x"), quote], 20),
            ["intro", "", "Title", "", "• a longer item that", "  wraps", "  2. x", "│ said once and then", "│ said again"]
        );
    }

    #[test]
    fn tables_fit_the_width_or_fall_back() {
        let cell = |t: &str, head| Cell { spans: vec![text(t)], head };
        let rows =
            vec![vec![cell("Name", true), cell("Notes", true)], vec![cell("Ada", false), cell("wrote the first program", false)]];
        let table = Block { kind: "table".into(), rows, ..Block::default() };
        assert_eq!(
            shown(vec![table.clone()], 22),
            ["Name │ Notes", "─────┼────────────────", "Ada  │ wrote the first", "     │ program"]
        );
        let wide = Block { rows: vec![(0..9).map(|i| cell(&format!("col{i}"), false)).collect()], ..table };
        assert_eq!(shown(vec![wide], 30), ["col0 · col1 · col2 · col3 ·", "col4 · col5 · col6 · col7 ·", "col8"]);
    }

    #[test]
    fn agent_text() {
        let link = Span { text: "Home".into(), id: 1, ..Span::default() };
        let field = Span { control: "text".into(), id: 2, value: "ada".into(), label: "User".into(), ..Span::default() };
        let pass = Span { control: "pass".into(), id: 3, on: true, label: "Password".into(), ..Span::default() };
        let go = Span { control: "btn".into(), id: 4, text: "Sign in".into(), disabled: true, ..Span::default() };
        let doc = Doc {
            blocks: vec![para(vec![link]), para(vec![field, text(" "), pass, text(" "), go])],
            links: HashMap::from([(1, "https://example.com/".to_string())]),
            ..Doc::default()
        };
        assert_eq!(
            to_text(&doc, false),
            "[e1]Home\n[e2]<field = \"ada\" (User)> [e3]<password filled (Password)> [e4]<button \"Sign in\" disabled>\n"
        );
        assert!(to_text(&doc, true).starts_with("[e1]Home(https://example.com/)\n[e2]"));
    }
}
