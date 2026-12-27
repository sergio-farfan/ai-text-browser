// =============================================================================
//  Title        : atb terminal drawing
//  File         : src/ui.rs
//  Description  : Draws the tab line, the page, the prompts and the help.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.0
//  Created      : 2026-12-27
//  Updated      : 2026-12-27
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! Draws the browser. Uses the terminal's own 16 colours, so it follows the user's theme.
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as Row, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Mode, line_text};
use crate::doc::{BOLD, CODE, ITALIC, Kind, STRIKE, Seg};

const HELP: &str = "\
Move        j k arrows   space b page   ctrl+d ctrl+u half   g G ends
Follow      f then the letters shown   Tab and Enter   or click
Open        o address or search   e edit address   t new tab
History     H back   L forward   r reload
Tabs        1-9   [ ]   T all tabs, also those in Chrome   x close
Find        /   n next   N previous
Pictures    v switches between text and the real page
Chrome      O opens this page in Chrome itself, for passkeys and permissions
Type        i sends every key to the page, ctrl+g stops
Copy        y copies the selected link, or this address
Quit        q

Text field        Enter keep and submit   Tab keep   Esc drop
Large text field  Enter new line   Tab keep   ctrl+d keep and send

Going down past the end of a page makes the site load more, if it can.";

pub fn body(area: Rect) -> Rect {
    Rect::new(1.min(area.width), 2, area.width.saturating_sub(1), area.height.saturating_sub(3))
}

fn style(s: &Seg, selected: bool) -> Style {
    let mut st = match s.kind {
        Kind::Head(1) => Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        Kind::Head(_) => Style::new().fg(Color::Magenta).add_modifier(Modifier::BOLD),
        Kind::Control => Style::new().fg(Color::Green),
        Kind::Mark => Style::new().fg(Color::DarkGray),
        Kind::Text => Style::new(),
    };
    if s.id != 0 && s.kind != Kind::Control {
        st = st.fg(Color::Cyan).add_modifier(Modifier::UNDERLINED);
    }
    for (bit, m) in [(BOLD, Modifier::BOLD), (ITALIC, Modifier::ITALIC), (STRIKE, Modifier::CROSSED_OUT)] {
        if s.style & bit != 0 {
            st = st.add_modifier(m);
        }
    }
    if s.style & CODE != 0 && s.id == 0 {
        st = st.fg(Color::Yellow);
    }
    if selected { st.add_modifier(Modifier::REVERSED) } else { st }
}

pub fn draw(app: &mut App, f: &mut Frame) {
    let area = f.area();
    if area.width < 10 || area.height < 5 {
        return;
    }
    app.resized(body(area));
    let dim = Style::new().fg(Color::DarkGray);

    let mut tabs = Vec::new();
    for i in 0..app.tabs.len() {
        let st = if i == app.cur { Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD) } else { dim };
        tabs.push(Span::styled(app.tab_label(i), st));
    }
    f.render_widget(Row::from(tabs), Rect::new(0, 0, area.width, 1));

    let tab = app.tab();
    let mut right = Vec::new();
    if tab.page.loading.get() {
        right.push("loading".to_string());
    }
    if app.agent {
        right.push(if app.agent_at.is_some_and(|t| t.elapsed().as_secs() < 5) {
            "AGENT WORKING".into()
        } else {
            "agent on".into()
        });
    }
    if !tab.page.ours {
        right.push("Chrome tab".into());
    }
    if !app.pixels && !tab.lines.is_empty() {
        let seen = (tab.scroll + app.body.height as usize).min(tab.lines.len());
        right.push(format!("{}%", seen * 100 / tab.lines.len()));
    }
    let right = right.join(" · ");
    f.render_widget(
        Row::styled(format!(" {}", tab.doc.url), dim),
        Rect::new(0, 1, area.width.saturating_sub(right.width() as u16 + 2), 1),
    );
    f.render_widget(Row::styled(right, dim).right_aligned(), Rect::new(0, 1, area.width.saturating_sub(1), 1));

    if !app.pixels {
        text(app, f);
    }
    let status = Rect::new(0, area.height - 1, area.width, 1);
    match &app.mode {
        Mode::Edit(e) => {
            let hint = if e.multi { "Tab keep · ctrl+d keep and send" } else { "" };
            let shown: Vec<char> = e
                .buf
                .iter()
                .map(|c| match c {
                    _ if e.mask => '•',
                    '\n' => '⏎',
                    '\t' => '⇥',
                    c if c.is_control() => '·',
                    c => *c,
                })
                .collect();
            let prompt = format!(" {}: ", e.prompt.chars().take(30).collect::<String>());
            let room = (area.width as usize).saturating_sub(prompt.width() + hint.width() + 2).max(4);
            let mut from = e.at;
            let mut used = 1;
            while from > 0 && used + shown[from - 1].width().unwrap_or(0) < room {
                from -= 1;
                used += shown[from].width().unwrap_or(0);
            }
            let line: String = shown[from..].iter().collect();
            f.render_widget(
                Row::from(vec![Span::styled(prompt.clone(), Style::new().add_modifier(Modifier::BOLD)), Span::raw(line)]),
                status,
            );
            f.render_widget(Row::styled(hint, dim).right_aligned(), status);
            f.set_cursor_position((prompt.width() as u16 + used as u16 - 1, status.y));
        }
        Mode::Pass => f.render_widget(Row::styled(" Keys go to the page · ctrl+g stops", Style::new().fg(Color::Yellow)), status),
        Mode::Hints { .. } => f.render_widget(Row::styled(" Type the letters next to what you want", dim), status),
        _ => {
            let link = tab.doc.links.get(&tab.sel).cloned().unwrap_or_default();
            f.render_widget(Row::styled(format!(" {}", if app.say.is_empty() { &link } else { &app.say }), dim), status);
        }
    }
    match &app.mode {
        Mode::Help => {
            let at = middle(
                area,
                HELP.lines().map(UnicodeWidthStr::width).max().unwrap_or(0) as u16 + 2,
                HELP.lines().count() as u16 + 2,
            );
            f.render_widget(Clear, at);
            f.render_widget(Paragraph::new(HELP).block(Block::bordered().title(" Keys ")), at);
        }
        Mode::Dialog => {
            if let Some(d) = app.tab().page.dialog.borrow().as_ref() {
                let width = area.width.min(70);
                let lines = d.message.lines().map(|l| l.width() / (width as usize - 4).max(1) + 1).sum::<usize>() as u16;
                let at = middle(area, width, lines + 4);
                let keys = if d.kind == "alert" {
                    "Enter ok"
                } else if d.kind == "beforeunload" {
                    "Leave this page?  y leave · n stay"
                } else {
                    "y yes · n no"
                };
                f.render_widget(Clear, at);
                let text = Paragraph::new(format!("{}\n\n{keys}", d.message)).wrap(ratatui::widgets::Wrap { trim: false });
                f.render_widget(text.block(Block::bordered().title(" The page asks ")), at);
            }
        }
        Mode::List(l) => {
            let at = middle(area, 80, l.rows.len() as u16 + 2);
            let height = at.height.saturating_sub(2) as usize;
            let from = l.at.saturating_sub(height.saturating_sub(1));
            let rows: Vec<Row> = l
                .rows
                .iter()
                .enumerate()
                .skip(from)
                .take(height)
                .map(|(i, (t, on))| {
                    let st = if i == l.at { Style::new().add_modifier(Modifier::REVERSED) } else { Style::new() };
                    Row::styled(format!(" {} {t}", if *on { "•" } else { " " }), st)
                })
                .collect();
            f.render_widget(Clear, at);
            f.render_widget(Paragraph::new(rows).block(Block::bordered().title(format!(" {} ", l.title))), at);
        }
        _ => {}
    }
}

fn middle(area: Rect, width: u16, height: u16) -> Rect {
    let (w, h) = (width.min(area.width), height.min(area.height.saturating_sub(2)));
    Rect::new((area.width - w) / 2, (area.height - h) / 2, w, h)
}

fn text(app: &App, f: &mut Frame) {
    let (tab, body) = (app.tab(), app.body);
    let mark = Style::new().fg(Color::Black).bg(Color::Yellow).add_modifier(Modifier::BOLD);
    let mut labelled = Vec::new();
    for (y, line) in tab.lines.iter().skip(tab.scroll).take(body.height as usize).enumerate() {
        let y = body.y + y as u16;
        let mut x = body.x;
        for s in line {
            if x >= body.right() {
                break;
            }
            if let Mode::Hints { typed, labels } = &app.mode
                && let Some((l, id)) = labels.iter().find(|(l, id)| *id == s.id && l.starts_with(typed.as_str()))
                && !labelled.contains(id)
            {
                labelled.push(*id);
                f.buffer_mut().set_stringn(x, y, l, (body.right() - x) as usize, mark);
                x = (x + l.len() as u16).min(body.right());
            }
            let room = (body.right() - x) as usize;
            f.buffer_mut().set_stringn(x, y, &s.text, room, style(s, s.id != 0 && s.id == tab.sel));
            x = x.saturating_add(s.text.width() as u16);
        }
        if !app.find.is_empty() {
            let whole = line_text(line);
            // Lower-casing can change a string's length, and then positions no longer match.
            let low = whole.to_lowercase();
            if low.len() == whole.len() {
                for (at, hit) in low.match_indices(&app.find) {
                    let from = body.x + whole.get(..at).map_or(0, UnicodeWidthStr::width) as u16;
                    let area = Rect::new(from, y, hit.width() as u16, 1).intersection(body);
                    f.buffer_mut().set_style(area, Style::new().fg(Color::Black).bg(Color::Yellow));
                }
            }
        }
    }
}
