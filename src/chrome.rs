// =============================================================================
//  Title        : atb Chrome discovery and start
//  File         : src/chrome.rs
//  Description  : Finds the running Chrome, or starts a separate one with a
//                 profile of its own.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.0
//  Created      : 2026-12-27
//  Updated      : 2026-12-27
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! Finds the Chrome to work in: the one already running, or a separate one with its own profile.
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, bail};

#[cfg(target_os = "macos")]
const CHROME_BIN: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
#[cfg(not(target_os = "macos"))]
const CHROME_BIN: &str = "google-chrome";

pub const HOW_TO_ENABLE: &str = "\
Chrome is not accepting connections yet. This is a one-time setting:
  1. In Chrome, open  chrome://inspect/#remote-debugging
  2. Tick \"Allow remote debugging for this browser instance\"
  3. Run atb again and click Allow when Chrome asks

Or run  atb --own  to use a separate Chrome profile that belongs to atb.";

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

pub fn state_dir() -> PathBuf {
    let dir = std::env::var_os("ATB_STATE").map(PathBuf::from).unwrap_or_else(|| home().join(".local/state/atb"));
    // The shared connection runs in another folder, where a relative one would be another place.
    std::path::absolute(&dir).unwrap_or(dir)
}

pub fn default_dir() -> PathBuf {
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support/Google/Chrome")
    } else {
        home().join(".config/google-chrome")
    }
}

/// Reads the endpoint Chrome publishes in its data directory: a port, then a path.
pub fn endpoint(dir: &Path) -> Option<String> {
    parse_endpoint(&fs::read_to_string(dir.join("DevToolsActivePort")).ok()?)
}

fn parse_endpoint(text: &str) -> Option<String> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let port: u16 = lines.next()?.parse().ok()?;
    let path = lines.next()?;
    (port > 0 && path.starts_with("/devtools/")).then(|| format!("ws://127.0.0.1:{port}{path}"))
}

/// The file outlives a crashed Chrome, so a published endpoint may lead nowhere.
pub async fn live_endpoint(dir: &Path) -> Option<String> {
    let url = endpoint(dir)?;
    let addr = url.strip_prefix("ws://")?.split('/').next()?.to_string();
    let probe = tokio::net::TcpStream::connect(addr);
    matches!(tokio::time::timeout(Duration::from_secs(2), probe).await, Ok(Ok(_))).then_some(url)
}

/// The Chrome atb started. It ends with atb, also when atb is stopped while Chrome still starts.
pub struct Own {
    child: Child,
    /// Chrome was told to close, and gets a moment to save its profile.
    pub closing: bool,
}

impl Drop for Own {
    fn drop(&mut self) {
        for _ in 0..if self.closing { 30 } else { 0 } {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub async fn launch(name: &str, headless: bool) -> Result<(String, Option<Own>)> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        bail!("a profile name can only use letters, digits, - and _");
    }
    let dir = state_dir().join("profiles").join(name);
    private_dir(&dir)?;
    if let Some(url) = live_endpoint(&dir).await {
        return Ok((url, None));
    }
    let _ = fs::remove_file(dir.join("DevToolsActivePort"));
    let bin = std::env::var("ATB_CHROME").unwrap_or_else(|_| CHROME_BIN.into());
    let mut cmd = Command::new(&bin);
    cmd.arg(format!("--user-data-dir={}", dir.display()))
        .args(["--remote-debugging-port=0", "--no-first-run", "--no-default-browser-check"])
        // Hidden tabs are all this Chrome has; by default they get the least of a busy machine.
        .args([
            "--disable-renderer-backgrounding",
            "--disable-background-timer-throttling",
            "--disable-backgrounding-occluded-windows",
        ])
        .arg(if headless { "--headless=new" } else { "--no-startup-window" })
        .args(std::env::var("ATB_CHROME_ARGS").unwrap_or_default().split_whitespace())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // On a busy machine Chrome sometimes aborts at once; a second try then works.
    let mut last = None;
    for _ in 0..2 {
        let child = cmd.spawn().with_context(|| format!("cannot start {bin}"))?;
        let mut own = Own { child, closing: false };
        for _ in 0..200 {
            if let Some(url) = live_endpoint(&dir).await {
                return Ok((url, Some(own)));
            }
            last = own.child.try_wait()?;
            if last.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if last.is_none() {
            bail!("Chrome did not start within 20 s");
        }
    }
    bail!("Chrome stopped while starting ({})", last.map(|s| s.to_string()).unwrap_or_default())
}

pub fn private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_endpoint;

    #[test]
    fn endpoint_file() {
        // Captured from Chrome 159: port, newline, path, no final newline.
        assert_eq!(
            parse_endpoint("61234\n/devtools/browser/5b1c-9e").as_deref(),
            Some("ws://127.0.0.1:61234/devtools/browser/5b1c-9e")
        );
        for bad in ["", "61234", "0\n/devtools/browser/x", "99999\n/devtools/browser/x", "80\n@evil.example/x"] {
            assert_eq!(parse_endpoint(bad), None, "{bad:?}");
        }
    }
}
