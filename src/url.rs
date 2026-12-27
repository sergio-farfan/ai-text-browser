// =============================================================================
//  Title        : atb addresses
//  File         : src/url.rs
//  Description  : Turns what was typed into an address or a search, and limits
//                 agents to web pages.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.0
//  Created      : 2026-12-27
//  Updated      : 2026-12-27
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! Turns what someone types into an address.
use anyhow::{Result, bail};

pub const SEARCH: &str = "https://www.google.com/search?q=";

pub fn encode(s: &str, keep: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || keep.as_bytes().contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn to_url(input: &str, search: &str) -> Result<String> {
    let s = input.trim();
    if s.is_empty() {
        bail!("type an address or a search");
    }
    let lower = s.to_ascii_lowercase();
    if ["http://", "https://", "file://", "about:", "chrome://", "view-source:"].iter().any(|p| lower.starts_with(p)) {
        return Ok(s.into());
    }
    if ["javascript:", "data:", "blob:"].iter().any(|p| lower.starts_with(p)) {
        bail!("that kind of address is not allowed");
    }
    if s.starts_with('/') || s.starts_with("./") || s.starts_with("../") || s.starts_with("~/") {
        return Ok(format!("file://{}", encode(&expand(s)?, "/")));
    }
    let host = s.split(['/', '?', '#']).next().unwrap_or_default();
    let (name, port) = host.split_once(':').unwrap_or((host, "80"));
    let last = name.rsplit('.').next().unwrap_or_default();
    let ip = name.split('.').count() == 4 && name.split('.').all(|p| p.parse::<u8>().is_ok());
    let dotted = name.contains('.') && !name.starts_with('.') && last.len() > 1 && last.chars().all(char::is_alphabetic);
    if !s.contains(char::is_whitespace) && port.parse::<u16>().is_ok() && (name == "localhost" || ip || dotted) {
        return Ok(format!("{}://{s}", if ip || name == "localhost" { "http" } else { "https" }));
    }
    Ok(format!("{search}{}", encode(s.trim_start_matches('?').trim(), "")))
}

/// An agent gets web pages only: no local files and no browser settings.
pub fn for_agent(input: &str, search: &str) -> Result<String> {
    let url = to_url(input, search)?;
    if is_web(&url) { Ok(url) } else { bail!("agents can only open http and https pages") }
}

pub fn is_web(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("https://") || lower.starts_with("http://")
}

pub fn expand(path: &str) -> Result<String> {
    let full = match path.strip_prefix("~/") {
        Some(rest) => format!("{}/{rest}", std::env::var("HOME")?),
        None => path.into(),
    };
    Ok(std::path::absolute(full)?.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_text() {
        for (typed, want) in [
            ("example.com", "https://example.com"),
            ("  example.com/a?b=c d", "S?example.com%2Fa%3Fb%3Dc%20d"),
            ("localhost:3000/x", "http://localhost:3000/x"),
            ("10.0.0.7:8080", "http://10.0.0.7:8080"),
            ("HTTPS://Example.com", "HTTPS://Example.com"),
            ("rust traits", "S?rust%20traits"),
            ("?node.js", "S?node.js"),
            ("3.14", "S?3.14"),
            ("user:pass", "S?user%3Apass"),
            ("caf\u{e9}", "S?caf%C3%A9"),
            ("/tmp/a b.html", "file:///tmp/a%20b.html"),
        ] {
            assert_eq!(to_url(typed, "S?").unwrap(), want, "{typed}");
        }
        for bad in ["", "  ", "javascript:alert(1)", "JavaScript:alert(1)", "data:text/html,x"] {
            assert!(to_url(bad, "S?").is_err(), "{bad}");
        }
    }

    #[test]
    fn agents_get_the_web_only() {
        for (typed, allowed) in [
            ("example.com", true),
            ("http://localhost:3000", true),
            ("two words", true),
            ("file:///etc/passwd", false),
            ("/etc/passwd", false),
            ("chrome://settings", false),
            ("view-source:https://example.com", false),
            ("about:blank", false),
        ] {
            assert_eq!(for_agent(typed, SEARCH).is_ok(), allowed, "{typed}");
        }
    }
}
