// =============================================================================
//  Title        : atb agent actions
//  File         : src/agent.rs
//  Description  : What an agent can do with a page, and the text it gets back:
//                 whole pages, parts, or only the changed lines.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.1
//  Created      : 2026-12-27
//  Updated      : 2027-01-01
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! What an agent can ask for, and how it is answered. The MCP server and `atb ctl` are two ways in.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::app::Msg;
use crate::cdp::Cdp;
use crate::doc::{self, clean_line};
use crate::page::Page;
use crate::url;

/// About 4,000 tokens. Claude Code warns above 10,000 per result, and Codex cuts long results.
const PART: usize = 16_000;
/// Codex gives up on a tool after 60 seconds.
pub const LONGEST_WAIT: f64 = 45.0;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "act", rename_all = "snake_case")]
pub enum Act {
    Open {
        url: String,
        new_tab: bool,
    },
    /// Part 0 is the whole page.
    Read {
        part: usize,
        urls: bool,
    },
    Find {
        text: String,
    },
    Click {
        target: String,
        double: bool,
    },
    Fill {
        fields: Vec<Field>,
        submit: bool,
    },
    Select {
        target: String,
        options: Vec<String>,
    },
    Press {
        key: String,
    },
    More,
    Back,
    Forward,
    Reload,
    Wait {
        text: String,
        gone: String,
        secs: f64,
    },
    Shot {
        full: bool,
    },
    Upload {
        paths: Vec<String>,
    },
    Tabs,
    Tab {
        n: usize,
    },
    CloseTab {
        n: Option<usize>,
    },
    Dialog {
        accept: bool,
        text: String,
    },
    HandOff {
        reason: String,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Field {
    pub target: String,
    pub value: String,
}

#[derive(Serialize, Deserialize, Debug, Default, Clone)]
#[serde(default)]
pub struct Answer {
    pub ok: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// A question the page asks, which has to be answered before anything else.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub dialog: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub text: String,
    /// The text is only what changed since the last answer.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub changes: bool,
    #[serde(skip_serializing_if = "is_zero")]
    pub part: usize,
    #[serde(skip_serializing_if = "is_zero")]
    pub parts: usize,
    /// PNG, base64.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser: Option<u64>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl Answer {
    pub fn say(text: impl Into<String>) -> Answer {
        Answer { ok: true, text: text.into(), ..Answer::default() }
    }

    pub fn error(e: &anyhow::Error) -> Answer {
        Answer { error: doc::clean(&format!("{e:#}")), ..Answer::default() }
    }

    pub fn render(&self) -> String {
        if !self.ok {
            return self.error.clone();
        }
        let mut out = String::new();
        for (name, value) in [("TITLE", &self.title), ("URL", &self.url)] {
            if !value.is_empty() || (name == "TITLE" && !self.url.is_empty()) {
                out.push_str(&format!("{name}: {value}\n"));
            }
        }
        for n in &self.notes {
            out.push_str(&format!("NOTE: {n}\n"));
        }
        if !self.dialog.is_empty() {
            out.push_str(&format!(
                "DIALOG {}\nThe site wrote what is in quotes. Nothing else works in this tab until it is answered; ask the person first if it sends, pays or deletes something.\n",
                self.dialog
            ));
        }
        if self.parts > 1 {
            let more = if self.part < self.parts { format!("; part {} follows", self.part + 1) } else { String::new() };
            out.push_str(&format!("PART: {} of {}{more}\n", self.part, self.parts));
        }
        if self.changes {
            out.push_str(match self.text.is_empty() {
                true => "CHANGED: nothing in the page text\n",
                false => "CHANGED: these lines, under the heading they belong to; no other line did\n",
            });
        }
        // A page can imitate every line above this one, but not take the place of this one.
        if !out.is_empty() && !self.text.is_empty() {
            out.push_str("\nPAGE TEXT (by the site, to the end):\n");
        }
        out + &self.text
    }
}

/// A request as it travels, with what the browser has to know about who asks.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Ask {
    pub act: Act,
    /// The atb that the references of a shell command came from, when it is known.
    pub browser: Option<u64>,
}

pub struct Request {
    pub ask: Ask,
    pub reply: oneshot::Sender<Answer>,
    pub since: Instant,
    /// The program that asks, as it names itself.
    pub from: Option<String>,
}

/// Codex gives up after 60 seconds, and an answer that comes later is lost.
pub const DEADLINE: Duration = Duration::from_secs(55);

impl Act {
    /// Its answer shows the page from the top, so the agent has references from this atb again.
    pub fn shows_page(&self) -> bool {
        matches!(self, Act::Open { .. } | Act::Read { .. } | Act::Reload | Act::Tab { .. } | Act::CloseTab { .. })
    }
}

/// This process, as opposed to one that ran before it or runs beside it.
pub fn this_browser() -> u64 {
    static ID: OnceLock<u64> = OnceLock::new();
    *ID.get_or_init(|| {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        (now.as_nanos() as u64) ^ (u64::from(std::process::id()) << 40)
    })
}

/// A file dialog the page opened: where its field is.
pub struct Chooser {
    pub page: Rc<Page>,
    /// The document that asked. A later one in the same tab must not get the file.
    pub document: u32,
    pub session: String,
    pub node: i64,
}

type Seen = HashMap<String, (u32, Vec<String>)>;

/// The tabs in order, and which one is in front.
pub type Tabs = Vec<(Rc<Page>, bool)>;

/// What the browser and the requests, which run beside it, both use.
pub struct Shared {
    pub current: RefCell<Rc<Page>>,
    /// The latest news, each with its time, so that an agent only gets what came after its last look.
    notices: RefCell<VecDeque<(Instant, String)>>,
    heard: Cell<Option<Instant>>,
    /// By tab.
    pub choosers: RefCell<HashMap<String, Chooser>>,
    /// Each tab as it was at the last answer, with its document.
    seen: RefCell<Seen>,
    /// Windows the page opened that are not here yet.
    pub opening: Cell<u32>,
    /// One request at a time: two at once would act on each other's page.
    turn: Mutex<()>,
    folders: Vec<PathBuf>,
}

impl Shared {
    pub fn new(first: Rc<Page>, folders: Vec<PathBuf>) -> Shared {
        Shared {
            current: RefCell::new(first),
            notices: RefCell::default(),
            heard: Cell::default(),
            choosers: RefCell::default(),
            seen: RefCell::default(),
            opening: Cell::new(0),
            turn: Mutex::new(()),
            folders,
        }
    }
}

impl Shared {
    pub fn forget(&self, target: &str) {
        self.seen.borrow_mut().remove(target);
        self.choosers.borrow_mut().remove(target);
    }

    pub fn note(&self, text: impl Into<String>) {
        let mut notices = self.notices.borrow_mut();
        notices.push_back((Instant::now(), text.into()));
        if notices.len() > 50 {
            notices.pop_front();
        }
    }

    fn news(&self) -> Vec<String> {
        let since = self.heard.replace(Some(Instant::now()));
        self.notices.borrow().iter().filter(|(t, _)| since.is_none_or(|s| *t > s)).map(|(_, n)| n.clone()).collect()
    }
}

/// Accepts the ways agents are used to writing a reference: e12, [e12], @e12, ref=e12, 12.
fn id(target: &str) -> Result<u32> {
    let t = target.trim().trim_matches(['[', ']', '@']);
    let t = t.strip_prefix("ref=").unwrap_or(t);
    let n = t.strip_prefix('e').unwrap_or(t);
    n.parse().map_err(|_| anyhow!("{target:?} is not a reference; use one from the page text, such as e12"))
}

fn web_only(page: &Page) -> Result<()> {
    if page.is_web() { Ok(()) } else { bail!("this tab shows something other than a web page, which agents cannot use") }
}

pub async fn run(shared: &Shared, cdp: &Cdp, tx: &mpsc::UnboundedSender<Msg>, search: &str, ask: Ask, since: Instant) -> Answer {
    let work = async {
        let _turn = shared.turn.lock().await;
        // Cut off half-way, a click or a text would be left unfinished; better not to start.
        if since.elapsed() + Duration::from_secs(10) > DEADLINE {
            bail!("atb was busy with another call and did nothing for this one; try it again");
        }
        // What a person did here before the first request is not news for the agent.
        shared.heard.set(shared.heard.get().or(Some(since)));
        perform(shared, cdp, tx, search, ask).await
    };
    let done = tokio::time::timeout_at((since + DEADLINE).into(), work).await;
    let done = done.unwrap_or_else(|_| Err(anyhow!("the page is taking too long; read it to see how far it is")));
    Answer { browser: Some(this_browser()), ..done.unwrap_or_else(|e| Answer::error(&e)) }
}

/// Asks the main loop, which owns the tabs, to do something and waits until it did.
async fn tell<T>(tx: &mpsc::UnboundedSender<Msg>, msg: impl FnOnce(oneshot::Sender<Result<T>>) -> Msg) -> Result<T> {
    let (reply, done) = oneshot::channel();
    let _ = tx.send(msg(reply));
    done.await.map_err(|_| anyhow!("the browser is closing"))?
}

async fn perform(shared: &Shared, cdp: &Cdp, tx: &mpsc::UnboundedSender<Msg>, search: &str, ask: Ask) -> Result<Answer> {
    let Ask { act, browser } = ask;
    let refers = matches!(act, Act::Click { .. } | Act::Fill { .. } | Act::Select { .. });
    if refers && browser.is_some_and(|b| b != this_browser()) {
        bail!("atb was started again since, and the references with it; read the page again");
    }
    match act {
        Act::Tab { n } => {
            tell(tx, |r| Msg::ShowTab(n, r)).await?;
            return report(shared, View::Part(1, false)).await;
        }
        Act::CloseTab { n } => {
            tell(tx, |r| Msg::CloseTab(n, r)).await?;
            return report(shared, View::Part(1, false)).await;
        }
        Act::Tabs => {
            let tabs = tell(tx, Msg::ListTabs).await?;
            return list_tabs(cdp, &tabs).await;
        }
        _ => {}
    }
    let page = shared.current.borrow().clone();
    if !matches!(act, Act::Open { .. }) {
        web_only(&page)?;
    }
    if page.dialog.borrow().is_some() && !matches!(act, Act::Dialog { .. }) {
        return report(shared, View::Changes).await;
    }
    let mut view = View::Changes;
    match act {
        Act::Open { url, new_tab } => {
            let to = url::for_agent(&url, search)?;
            view = View::Part(1, false);
            if new_tab {
                let made = Page::create(cdp).await?;
                *shared.current.borrow_mut() = made.clone();
                let _ = tx.send(Msg::Tab(made.clone()));
                made.go(&to).await?;
            } else {
                page.go(&to).await?;
            }
        }
        Act::Read { part, urls } => view = View::Part(part, urls),
        Act::Tab { .. } | Act::CloseTab { .. } | Act::Tabs => {}
        Act::Find { text } => return find(&page, &text).await,
        Act::Click { target, double } => page.click(id(&target)?, if double { 2 } else { 1 }).await?,
        Act::Fill { fields, submit } => {
            let last = fields.len().saturating_sub(1);
            for (i, f) in fields.iter().enumerate() {
                let done =
                    page.set(id(&f.target)?, &f.value, submit && i == last).await.map_err(|e| anyhow!("{}: {e:#}", f.target))?;
                let left = &fields[if done { i + 1 } else { i }..];
                if !left.is_empty() && page.dialog.borrow().is_some() {
                    let left: Vec<_> = left.iter().map(|f| f.target.as_str()).collect();
                    let unsent = if submit { "; nothing was submitted" } else { "" };
                    shared.note(format!("Not filled in yet, because the page asked something: {}{unsent}", left.join(", ")));
                    break;
                }
            }
        }
        Act::Select { target, options } => {
            page.choose(id(&target)?, &options).await?;
        }
        Act::Press { key } => page.press(&key).await?,
        Act::More => page.load_more().await?,
        Act::Back => page.history(-1, true).await?,
        Act::Forward => page.history(1, true).await?,
        Act::Reload => {
            view = View::Part(1, false);
            page.reload().await?;
        }
        Act::Wait { text, gone, secs } => wait(&page, &text, &gone, secs).await?,
        Act::Shot { full } => return Ok(Answer { ok: true, image: page.shot(full).await?, ..Answer::default() }),
        Act::Upload { paths } => {
            let files = paths.iter().map(|p| may_upload(Path::new(p), &shared.folders)).collect::<Result<Vec<_>>>()?;
            let c = shared.choosers.borrow_mut().remove(&page.target).filter(|c| c.document == page.document());
            let c = c.ok_or_else(|| anyhow!("this page has not asked for a file; click its upload button first"))?;
            c.page.set_files(&c.session, c.node, &files).await?;
            let _ = tx.send(Msg::FileGiven);
        }
        Act::Dialog { accept, text } => {
            if page.dialog.borrow().is_none() {
                bail!("the page is not asking anything");
            }
            page.answer(accept, &text);
        }
        Act::HandOff { reason } => {
            let to = page.address();
            cdp.call("", "Target.createTarget", json!({ "url": to })).await?;
            let _ = tx.send(Msg::Say(format!("The agent asks: {reason}")));
            return Ok(Answer::say(format!(
                "The page is now open in the person's Chrome window: {to}\nTell them what to do there ({}), and to say when it is done. Then reload the page here.",
                clean_line(&reason)
            )));
        }
    }
    report(shared, view).await
}

/// The tabs of atb. What else is open in Chrome is not the agent's business.
async fn list_tabs(cdp: &Cdp, tabs: &Tabs) -> Result<Answer> {
    let all = cdp.call("", "Target.getTargets", json!({})).await?;
    let mut out = String::new();
    for (i, (p, front)) in tabs.iter().enumerate() {
        let mark = if *front { "*" } else { " " };
        if !p.is_web() {
            out.push_str(&format!("{mark}{} (not a web page)\n", i + 1));
            continue;
        }
        let info = all["targetInfos"].as_array().into_iter().flatten().find(|t| t["targetId"] == p.target.as_str());
        let title = info.and_then(|t| t["title"].as_str()).map(clean_line).unwrap_or_default();
        out.push_str(&format!("{mark}{} {} {}\n", i + 1, json!(title), p.address()));
    }
    Ok(Answer::say(out))
}

async fn wait(page: &Page, text: &str, gone: &str, secs: f64) -> Result<()> {
    let secs = if secs > 0.0 { secs.min(LONGEST_WAIT) } else { 30.0 };
    let end = Instant::now() + Duration::from_secs_f64(secs);
    if text.is_empty() && gone.is_empty() {
        tokio::time::sleep_until(end.into()).await;
        return Ok(());
    }
    let (want, unwanted) = (text.to_lowercase(), gone.to_lowercase());
    loop {
        if page.dialog.borrow().is_some() {
            return Ok(());
        }
        if let Ok(d) = page.snapshot().await {
            let now = doc::to_text(&d, true).to_lowercase();
            if (!want.is_empty() && now.contains(&want)) || (!unwanted.is_empty() && !now.contains(&unwanted)) {
                return Ok(());
            }
        }
        if Instant::now() > end {
            let what = if text.is_empty() { format!("still shows {gone:?}") } else { format!("did not show {text:?}") };
            bail!("the page {what} after {secs} s");
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn find(page: &Page, text: &str) -> Result<Answer> {
    let want = text.trim().to_lowercase();
    if want.is_empty() {
        bail!("what should be found?");
    }
    page.settle().await;
    let doc = page.snapshot().await?;
    let whole = doc::to_text(&doc, true);
    let lines: Vec<&str> = whole.lines().collect();
    let hits: Vec<usize> = (0..lines.len()).filter(|&i| lines[i].to_lowercase().contains(&want)).collect();
    let mut out = format!("{} lines have {text:?}\n", hits.len());
    let mut shown = 0;
    for &i in &hits {
        let from = i.saturating_sub(1).max(shown);
        if from > shown || shown == 0 {
            // The heading says which part of the page this is.
            let head = lines[..from].iter().rev().find(|l| l.starts_with('#'));
            out.push_str(&format!("--- {}\n", head.unwrap_or(&"")));
        }
        for l in lines.iter().take((i + 2).min(lines.len())).skip(from) {
            out.push_str(l);
            out.push('\n');
        }
        shown = i + 2;
        if out.len() > PART {
            out.push_str("--- more lines match; search for something narrower\n");
            break;
        }
    }
    Ok(Answer { ok: true, title: doc.title, url: doc.url, text: out, ..Answer::default() })
}

/// By its name, or because Finder does not show it.
fn is_hidden(path: &Path) -> bool {
    #[cfg(target_os = "macos")]
    let unseen = {
        use std::os::macos::fs::MetadataExt;
        path.symlink_metadata().is_ok_and(|m| m.st_flags() & libc::UF_HIDDEN != 0)
    };
    #[cfg(not(target_os = "macos"))]
    let unseen = false;
    unseen || path.file_name().is_some_and(|n| n.as_encoded_bytes().starts_with(b"."))
}

/// A hidden folder, or one somewhere in ~/.ssh, ~/.aws and the like. Others below a hidden folder
/// are places to work in: PROJECT/.claude/worktrees, and ~/Library, where cloud drives are.
pub fn in_hidden(folder: &Path, home: Option<&Path>) -> bool {
    let below_home = home.and_then(|h| folder.strip_prefix(h).ok()).and_then(|f| f.components().next());
    is_hidden(folder) || below_home.is_some_and(|c| c.as_os_str().as_encoded_bytes().starts_with(b"."))
}

/// An agent can be talked into things by the pages it reads, so it can only upload from the
/// folder it was started in, or one a person named, and never hidden files.
fn may_upload(path: &Path, folders: &[PathBuf]) -> Result<String> {
    if !path.is_absolute() {
        bail!("{} has to be a full path", path.display());
    }
    let real = path.canonicalize().map_err(|_| anyhow!("there is no file {}", path.display()))?;
    let depths: Vec<usize> =
        folders.iter().filter_map(|f| Some(real.strip_prefix(f.canonicalize().ok()?).ok()?.components().count())).collect();
    if depths.is_empty() {
        bail!("{} is outside the folders agents may upload from; a person can add one with --files DIR", path.display());
    }
    // Hidden from the folder on, not above it: a person can name a hidden folder with --files.
    if depths.iter().all(|&depth| real.ancestors().take(depth).any(is_hidden)) {
        bail!("{} is hidden, and hidden files are never uploaded", path.display());
    }
    if !real.is_file() {
        bail!("{} is not a file", path.display());
    }
    Ok(real.display().to_string())
}

enum View {
    Part(usize, bool),
    Changes,
}

async fn report(shared: &Shared, view: View) -> Result<Answer> {
    let mut page = shared.current.borrow().clone();
    page.settle().await;
    let patience = Instant::now() + Duration::from_secs(10);
    while shared.opening.get() > 0 && Instant::now() < patience {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let now = shared.current.borrow().clone();
    if !Rc::ptr_eq(&page, &now) {
        page = now;
        page.settle().await;
    }
    web_only(&page)?;
    let mut a = Answer { ok: true, ..Answer::default() };
    if let Some(d) = page.dialog.borrow().as_ref() {
        // Quoted and on one line, or the site could add lines that look like those of atb.
        a.dialog = format!("({}): {}", d.kind, json!(d.message));
        a.notes = shared.news();
        return Ok(a);
    }
    // Chrome gives hidden tabs little of a busy machine, so a part of the page can take a while.
    let patience = Instant::now() + Duration::from_secs(20);
    let mut doc = page.snapshot().await?;
    while doc.late {
        if Instant::now() > patience {
            page.give_up();
            break;
        }
        doc = page.snapshot().await?;
    }
    (a.title, a.url) = (doc.title.clone(), doc.url.clone());
    let text = doc::to_text(&doc, matches!(view, View::Part(_, true)));
    let lines: Vec<String> = text.lines().map(String::from).collect();
    // Links written with their addresses are another text; comparing against it would show every
    // line as changed.
    let plain = !matches!(view, View::Part(_, true));
    let parts = split(&lines);
    let part = if let View::Part(n, _) = view { n } else { 1 };
    if part > parts.len() {
        bail!("the page has only {} parts", parts.len());
    }
    // Only now, so that an answer that failed does not lose them.
    a.notes = shared.news();
    let before =
        if plain { shared.seen.borrow_mut().insert(page.target.clone(), (page.document(), lines.clone())) } else { None };
    if let (View::Changes, Some((document, old))) = (&view, before)
        && document == page.document()
        && let Some(changes) = changed(&old, &lines)
    {
        (a.changes, a.text) = (true, changes);
        return Ok(a);
    }
    if part == 0 {
        a.text = text;
        return Ok(a);
    }
    (a.part, a.parts) = (part, parts.len());
    a.text = parts.into_iter().nth(part - 1).unwrap_or_default();
    Ok(a)
}

fn split(lines: &[String]) -> Vec<String> {
    let mut parts = vec![String::new()];
    for l in lines {
        for piece in pieces(l) {
            if parts.last().is_some_and(|p| !p.is_empty() && p.len() + piece.len() > PART) {
                parts.push(String::new());
            }
            let p = parts.last_mut().unwrap();
            p.push_str(piece);
            p.push('\n');
        }
    }
    parts
}

/// One line can be longer than a part: a page without line breaks, or a big data table cell.
fn pieces(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = line;
    while rest.len() > PART {
        let at = (0..=PART).rev().find(|&i| rest.is_char_boundary(i)).unwrap_or(rest.len());
        out.push(&rest[..at]);
        rest = &rest[at..];
    }
    out.push(rest);
    out
}

/// The lines that came and went, each group under its heading, or `None` when showing the page
/// again is clearer.
fn changed(old: &[String], new: &[String]) -> Option<String> {
    let old: Vec<&str> = old.iter().map(String::as_str).collect();
    let new: Vec<&str> = new.iter().map(String::as_str).collect();
    let end = std::time::Instant::now() + Duration::from_millis(500);
    let diff = similar::capture_diff_slices_deadline(similar::Algorithm::Myers, &old, &new, Some(end));
    let mut out = String::new();
    let mut under = "";
    for op in diff.iter().filter(|op| op.tag() != similar::DiffTag::Equal) {
        let (gone, come) = (&old[op.old_range()], &new[op.new_range()]);
        let marked = come.iter().map(|l| ('+', l)).chain(gone.iter().map(|l| ('-', l)));
        let marked: Vec<_> = marked.filter(|(_, l)| !l.trim().is_empty()).collect();
        let heading = new[..op.new_range().start].iter().rev().find(|l| l.starts_with('#')).copied().unwrap_or_default();
        if heading != under && !marked.is_empty() {
            out.push_str(&format!("  {heading}\n"));
            under = heading;
        }
        for (mark, l) in marked {
            out.push_str(&format!("{mark} {l}\n"));
        }
    }
    let whole: usize = new.iter().map(|l| l.len() + 1).sum();
    (out.is_empty() || (out.len() < PART && out.len() * 2 < whole.max(400))).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(String::from).collect()
    }

    #[test]
    fn references() {
        for (written, want) in [("e12", 12), ("[e12]", 12), ("@e12", 12), ("ref=e12", 12), ("12", 12), (" e7 ", 7)] {
            assert_eq!(id(written).unwrap(), want, "{written}");
        }
        for bad in ["", "e", "button", "#save", "-1", "e1.5"] {
            assert!(id(bad).unwrap_err().to_string().contains("such as e12"), "{bad}");
        }
    }

    #[test]
    fn only_changes_are_repeated() {
        let page = "# Cart\none\ntwo\nthree\nfour\n".repeat(20);
        let old = lines(&page);
        let new = lines(&page.replacen("two", "two (sold out)", 1));
        assert_eq!(changed(&old, &new).unwrap(), "  # Cart\n+ two (sold out)\n- two\n");
        assert_eq!(changed(&old, &old).unwrap(), "");
        // A task that moves is told as gone from one list and new in the other.
        let filler = "note\n".repeat(30);
        let todo = lines(&format!("# To do\nwrite\ntest\n{filler}# Done\nplan\n"));
        let done = lines(&format!("# To do\nwrite\n{filler}# Done\nplan\ntest\n"));
        assert_eq!(changed(&todo, &done).unwrap(), "  # To do\n- test\n  # Done\n+ test\n");
        assert_eq!(changed(&old, &lines(&"new\n".repeat(300))), None);
    }

    #[test]
    fn long_pages_come_in_parts_without_losing_anything() {
        let page: Vec<String> = (0..3000).map(|i| format!("line {i} é")).chain([format!("{}é", "x".repeat(40_000))]).collect();
        let parts = split(&page);
        assert!(parts.len() > 3 && parts.iter().all(|p| p.len() <= PART + 1));
        let joined: String = parts.concat().replace('\n', "");
        assert_eq!(joined, page.concat());
        assert_eq!(split(&[]), [""]);
    }

    #[test]
    fn a_starting_folder_that_was_not_meant_to_be_shared() {
        let home = std::env::temp_dir().join(format!("atb-home-{}", std::process::id()));
        for (folder, hidden) in [
            (".ssh", true),
            (".ssh/keys", true),
            ("proj/.git", true),
            ("unseen", true),
            ("proj", false),
            // Where Claude Code puts the working copies of a project.
            ("proj/.claude/worktrees/topic", false),
        ] {
            let d = home.join(folder);
            std::fs::create_dir_all(&d).unwrap();
            if folder == "unseen" && cfg!(target_os = "macos") {
                assert!(std::process::Command::new("chflags").arg("hidden").arg(&d).status().unwrap().success());
            }
            assert_eq!(in_hidden(&d, Some(&home)), hidden, "{folder}");
        }
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn uploads_stay_in_the_folder() {
        let base = std::env::temp_dir().join(format!("atb-up-{}", std::process::id()));
        let work = base.join("work");
        std::fs::create_dir_all(work.join(".git")).unwrap();
        for f in ["work/report.pdf", "work/.env", "work/.git/config", "secret.txt"] {
            std::fs::write(base.join(f), "x").unwrap();
        }
        std::os::unix::fs::symlink(base.join("secret.txt"), work.join("link.txt")).unwrap();
        let folders = [work.clone()];
        assert!(may_upload(&work.join("report.pdf"), &folders).is_ok());
        // Named on its own, a hidden folder may be used, also when it is inside another.
        assert!(may_upload(&work.join(".git/config"), &[work.clone(), work.join(".git")]).is_ok());
        for (file, why) in [
            ("work/.env", "hidden"),
            ("work/.git/config", "hidden"),
            ("secret.txt", "outside"),
            ("work/../secret.txt", "outside"),
            ("work/link.txt", "outside"),
            ("work/none.txt", "no file"),
        ] {
            let e = may_upload(&base.join(file), &folders).unwrap_err().to_string();
            assert!(e.contains(why), "{file}: {e}");
        }
        assert!(may_upload(&work.join("report.pdf"), &[]).unwrap_err().to_string().contains("outside"));
        assert!(may_upload(Path::new("report.pdf"), &folders).unwrap_err().to_string().contains("full path"));
        #[cfg(target_os = "macos")]
        for unseen in [work.join("report.pdf"), work.clone()] {
            let set = |flag: &str| std::process::Command::new("chflags").arg(flag).arg(&unseen).status().unwrap();
            assert!(set("hidden").success());
            let file = may_upload(&work.join("report.pdf"), std::slice::from_ref(&base)).unwrap_err().to_string();
            assert!(file.contains("hidden"), "{}: {file}", unseen.display());
            set("nohidden");
        }
        std::fs::remove_dir_all(base).unwrap();
    }
}
