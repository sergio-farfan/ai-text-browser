// =============================================================================
//  Title        : atb terminal pictures
//  File         : src/gfx.rs
//  Description  : Draws a page as a picture in terminals that support it.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.0
//  Created      : 2026-12-27
//  Updated      : 2026-12-27
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! Real pixels in terminals that speak the kitty graphics protocol.
//! <https://sw.kovidgoyal.net/kitty/graphics-protocol/>
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static SUPPORTED: AtomicBool = AtomicBool::new(false);

pub struct Cells {
    pub width: u32,
    pub height: u32,
}

/// Asks the terminal whether it draws images. Must run in raw mode, before anything else reads
/// input. The second question is one every terminal answers, so an unsupported one costs no wait.
pub fn supported() -> bool {
    let mut out = std::io::stdout();
    let _ = out.write_all(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[c");
    let _ = out.flush();
    let mut stdin = std::io::stdin().lock();
    let mut got = Vec::new();
    let end = Instant::now() + Duration::from_millis(400);
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let mut fd = libc::pollfd { fd: stdin.as_raw_fd(), events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd, and the count says so.
        if unsafe { libc::poll(&mut fd, 1, left.as_millis() as i32) } <= 0 {
            break;
        }
        let mut buf = [0; 256];
        match stdin.read(&mut buf) {
            Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
            _ => break,
        }
        if answered(&got) {
            break;
        }
    }
    let yes = got.windows(8).any(|w| w == b"_Gi=31;O");
    SUPPORTED.store(yes, Ordering::Relaxed);
    yes
}

/// The reply to the second question looks like `ESC [ ? 62 ; 4 c`.
fn answered(got: &[u8]) -> bool {
    got.windows(3).position(|w| w == b"\x1b[?").is_some_and(|i| got[i..].contains(&b'c'))
}

pub fn cell_size() -> Cells {
    let s = crossterm::terminal::window_size().ok().filter(|s| s.width > 0 && s.height > 0);
    match s {
        Some(s) => Cells { width: (s.width / s.columns.max(1)).max(1) as u32, height: (s.height / s.rows.max(1)).max(1) as u32 },
        None => Cells { width: 10, height: 20 },
    }
}

/// Draws a base64 PNG over a cell area, then drops the picture it replaces, so nothing flickers.
pub fn draw(out: &mut impl Write, png: &str, id: u32, (col, row): (u16, u16), (cols, rows): (u16, u16)) -> std::io::Result<()> {
    write!(out, "\x1b7\x1b[{};{}H", row + 1, col + 1)?;
    let mut parts = png.as_bytes().chunks(4096).peekable();
    let mut head = format!("a=T,f=100,t=d,q=2,C=1,i={id},p=1,c={cols},r={rows},");
    while let Some(p) = parts.next() {
        write!(out, "\x1b_G{head}m={};", parts.peek().is_some() as u8)?;
        out.write_all(p)?;
        out.write_all(b"\x1b\\")?;
        head.clear();
    }
    write!(out, "\x1b_Ga=d,d=I,i={},q=2\x1b\\\x1b8", other(id))?;
    out.flush()
}

pub fn other(id: u32) -> u32 {
    if id == 7001 { 7002 } else { 7001 }
}

pub fn clear(out: &mut impl Write) -> std::io::Result<()> {
    if !SUPPORTED.load(Ordering::Relaxed) {
        return Ok(());
    }
    write!(out, "\x1b_Ga=d,d=I,i=7001,q=2\x1b\\\x1b_Ga=d,d=I,i=7002,q=2\x1b\\")?;
    out.flush()
}
