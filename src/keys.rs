// =============================================================================
//  Title        : atb key names
//  File         : src/keys.rs
//  Description  : Turns key names into the key events Chrome expects.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.0
//  Created      : 2026-12-27
//  Updated      : 2026-12-27
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! Turns a key into the fields Chrome wants for a key event.
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

fn named(name: &str) -> Option<(&'static str, u32, &'static str)> {
    Some(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => ("Enter", 13, "\r"),
        "tab" => ("Tab", 9, ""),
        "escape" | "esc" => ("Escape", 27, ""),
        "backspace" => ("Backspace", 8, ""),
        "delete" | "del" => ("Delete", 46, ""),
        "up" | "arrowup" => ("ArrowUp", 38, ""),
        "down" | "arrowdown" => ("ArrowDown", 40, ""),
        "left" | "arrowleft" => ("ArrowLeft", 37, ""),
        "right" | "arrowright" => ("ArrowRight", 39, ""),
        "home" => ("Home", 36, ""),
        "end" => ("End", 35, ""),
        "pageup" => ("PageUp", 33, ""),
        "pagedown" => ("PageDown", 34, ""),
        "space" => (" ", 32, " "),
        _ => return None,
    })
}

const ALT: u32 = 1;
const CTRL: u32 = 2;
const META: u32 = 4;
const SHIFT: u32 = 8;

/// Key down and key up parameters for `Input.dispatchKeyEvent`, from a name such as `ctrl+Enter` or `j`.
pub fn events(spec: &str) -> Option<[Value; 2]> {
    let mut mods = 0;
    let mut rest = spec;
    while let Some((m, tail)) = rest.split_once('+') {
        mods |= match m.to_ascii_lowercase().as_str() {
            "alt" | "option" => ALT,
            "ctrl" | "control" => CTRL,
            "cmd" | "meta" => META,
            "shift" => SHIFT,
            _ => break,
        };
        rest = tail;
    }
    let mut chars = rest.chars();
    let (key, code, text) = match (named(rest), chars.next(), chars.next()) {
        (Some((k, c, t)), ..) => (k.to_string(), c, t.to_string()),
        (None, Some(c), None) => {
            let vk = if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() as u32 } else { 0 };
            (c.to_string(), vk, c.to_string())
        }
        _ => return None,
    };
    let text = if mods & (CTRL | META | ALT) != 0 { String::new() } else { text };
    let kind = if text.is_empty() { "rawKeyDown" } else { "keyDown" };
    let base = json!({ "key": key, "windowsVirtualKeyCode": code, "modifiers": mods });
    let (mut down, mut up) = (base.clone(), base);
    down["type"] = kind.into();
    down["text"] = text.into();
    up["type"] = "keyUp".into();
    Some([down, up])
}

pub fn spec(k: &KeyEvent) -> Option<String> {
    let name = match k.code {
        KeyCode::Char(' ') => "space".into(),
        KeyCode::Char(c) => c.to_string(),
        KeyCode::BackTab => "shift+tab".into(),
        KeyCode::Enter => "enter".into(),
        KeyCode::Tab => "tab".into(),
        KeyCode::Esc => "escape".into(),
        KeyCode::Backspace => "backspace".into(),
        KeyCode::Delete => "delete".into(),
        KeyCode::Up => "up".into(),
        KeyCode::Down => "down".into(),
        KeyCode::Left => "left".into(),
        KeyCode::Right => "right".into(),
        KeyCode::Home => "home".into(),
        KeyCode::End => "end".into(),
        KeyCode::PageUp => "pageup".into(),
        KeyCode::PageDown => "pagedown".into(),
        _ => return None,
    };
    let mut out = String::new();
    for (m, p) in [(KeyModifiers::CONTROL, "ctrl+"), (KeyModifiers::ALT, "alt+"), (KeyModifiers::SUPER, "cmd+")] {
        if k.modifiers.contains(m) {
            out.push_str(p);
        }
    }
    if k.modifiers.contains(KeyModifiers::SHIFT) && !matches!(k.code, KeyCode::Char(_) | KeyCode::BackTab) {
        out.push_str("shift+");
    }
    Some(out + &name)
}

#[cfg(test)]
mod tests {
    use super::events;

    #[test]
    fn key_specs() {
        // (spec, key, virtual key code, modifiers, text). Codes are the Windows virtual-key table's.
        for (spec, key, code, mods, text) in [
            ("Enter", "Enter", 13, 0, "\r"),
            ("j", "j", 74, 0, "j"),
            ("ctrl+a", "a", 65, 2, ""),
            ("shift+Tab", "Tab", 9, 8, ""),
            ("+", "+", 0, 0, "+"),
            ("ctrl++", "+", 0, 2, ""),
            ("space", " ", 32, 0, " "),
        ] {
            let [down, up] = events(spec).unwrap_or_else(|| panic!("{spec}"));
            assert_eq!((down["key"].as_str(), down["windowsVirtualKeyCode"].as_u64()), (Some(key), Some(code)), "{spec}");
            assert_eq!((down["modifiers"].as_u64(), down["text"].as_str()), (Some(mods), Some(text)), "{spec}");
            assert_eq!(up["type"], "keyUp");
        }
        assert!(events("Entre").is_none());
        assert!(events("").is_none());
    }
}
