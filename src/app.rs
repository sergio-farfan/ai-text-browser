// =============================================================================
//  Title        : atb terminal browser
//  File         : src/app.rs
//  Description  : The browser a person uses in the terminal: tabs, keys, typing,
//                 pictures and watching an agent.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.1
//  Created      : 2026-12-27
//  Updated      : 2027-01-01
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! Browser state, and what every key, page event and agent request does to it.
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use base64::Engine;
use crossterm::event::{Event as Term, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind};
use ratatui::layout::Rect;
use serde_json::json;
use tokio::sync::{mpsc, oneshot};
use unicode_width::UnicodeWidthStr;

use crate::agent::{self, Chooser, Request, Shared, Tabs};
use crate::cdp::{Cdp, Event};
use crate::doc::{self, Doc, Line, clean_line};
use crate::page::{Note, Page};
use crate::{gfx, keys, url};

const VIEW: (u32, u32) = (1280, 1000);
const HINT_KEYS: &[u8] = b"asdfghjklqwertyuiopzxcvbnm";

pub struct Picture {
    pub png: String,
    pub css: (f64, f64),
}

pub enum Msg {
    Tab(Rc<Page>),
    Doc(String, Result<Doc>, Duration),
    Picture(String, Result<Picture>),
    /// What a control holds, asked for before it can be changed.
    Opened(Rc<Page>, u32, Result<Opened>),
    Targets(Vec<(String, String)>),
    Dirty(String),
    Say(String),
    /// An agent answered the page's file dialog.
    FileGiven,
    /// A new tab is here, or will not come.
    Landed,
    ShowTab(usize, oneshot::Sender<Result<()>>),
    CloseTab(Option<usize>, oneshot::Sender<Result<()>>),
    ListTabs(oneshot::Sender<Result<Tabs>>),
}

pub enum Opened {
    Field { name: String, text: String, multi: bool },
    List(Vec<(String, bool)>),
}

pub struct Tab {
    pub page: Rc<Page>,
    pub doc: Doc,
    pub lines: Vec<Line>,
    /// Lines that hold something selectable, in reading order.
    stops: Vec<(usize, u32)>,
    pub scroll: usize,
    pub sel: u32,
    dirty: bool,
    /// Looks in a row at which a part of the page did not answer.
    late: u32,
    busy: bool,
    read_at: Instant,
    cost: Duration,
}

pub enum What {
    Go { new: bool },
    Find,
    Fill(u32),
    Files(String, i64),
    Answer,
}

pub struct Edit {
    pub what: What,
    /// The page this belongs to, whichever tab is in front when it ends.
    page: Rc<Page>,
    /// The text at the start. A field is only written to when this changed.
    before: String,
    pub prompt: String,
    pub buf: Vec<char>,
    pub at: usize,
    pub mask: bool,
    pub multi: bool,
}

pub enum Rows {
    Options(Rc<Page>, u32),
    Tabs(Vec<Choice>),
}

pub enum Choice {
    Ours(String),
    Chrome(String),
}

pub struct List {
    pub title: &'static str,
    pub rows: Vec<(String, bool)>,
    pub at: usize,
    pub kind: Rows,
}

pub enum Mode {
    Normal,
    Pass,
    Help,
    Dialog,
    Edit(Edit),
    Hints {
        typed: String,
        labels: Vec<(String, u32)>,
    },
    List(List),
    /// A control is being asked what it holds. Keys typed meanwhile are for its editor.
    Opening(Vec<KeyEvent>),
}

/// How long after a key press someone still counts as typing.
const TYPING: Duration = Duration::from_millis(700);

pub struct Setup {
    pub search: String,
    /// Where agents may upload files from.
    pub folders: Vec<PathBuf>,
    pub tui: bool,
    pub agent: bool,
    /// The agent whose tabs a person looks at, instead of having their own.
    pub watch: Option<u64>,
}

pub struct App {
    cdp: Cdp,
    tx: mpsc::UnboundedSender<Msg>,
    pub tabs: Vec<Tab>,
    pub cur: usize,
    pub mode: Mode,
    pub say: String,
    pub agent: bool,
    pub agent_at: Option<Instant>,
    pub find: String,
    pub can_draw: bool,
    pub pixels: bool,
    pub body: Rect,
    pub quit: Option<String>,
    pub redraw: bool,
    tui: bool,
    pub watch: Option<u64>,
    /// When the last tab of the watched agent went.
    ended: Option<Instant>,
    search: String,
    downloads: HashMap<String, String>,
    /// Events for a tab whose setup has not finished.
    early: VecDeque<Event>,
    shared: Rc<Shared>,
    picture: Option<Picture>,
    picture_id: u32,
    shown: Rect,
    /// Editors put aside while the page asks something.
    parked: Vec<Mode>,
    key_at: Option<Instant>,
    deaf_until: Option<Instant>,
}

fn act(tx: &mpsc::UnboundedSender<Msg>, page: &Rc<Page>, work: impl Future<Output = Result<()>> + 'static) {
    let (tx, target) = (tx.clone(), page.target.clone());
    tokio::task::spawn_local(async move {
        if let Err(e) = work.await {
            let _ = tx.send(Msg::Say(format!("{e:#}")));
        }
        let _ = tx.send(Msg::Dirty(target));
    });
}

macro_rules! on_page {
    ($app:expr, |$p:ident| $work:expr) => {
        on_page!($app, $app.tab().page.clone(), |$p| $work)
    };
    ($app:expr, $page:expr, |$p:ident| $work:expr) => {{
        let $p = $page;
        let page = $p.clone();
        act(&$app.tx, &page, async move { $work });
    }};
}

impl App {
    pub fn new(cdp: Cdp, tx: mpsc::UnboundedSender<Msg>, first: Rc<Page>, setup: Setup) -> App {
        let Setup { search, folders, tui, agent, watch } = setup;
        let shared = Rc::new(Shared::new(first.clone(), folders));
        let mut app = App {
            cdp,
            tx,
            tabs: Vec::new(),
            cur: 0,
            mode: Mode::Normal,
            say: "? shows the keys".into(),
            agent,
            agent_at: None,
            find: String::new(),
            can_draw: false,
            pixels: false,
            body: Rect::new(0, 2, 80, 21),
            quit: None,
            redraw: true,
            tui,
            watch,
            ended: None,
            search,
            downloads: HashMap::new(),
            early: VecDeque::new(),
            shared,
            picture: None,
            picture_id: 7001,
            shown: Rect::ZERO,
            parked: Vec::new(),
            key_at: None,
            deaf_until: None,
        };
        app.add(first);
        app
    }

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.cur]
    }

    fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.cur]
    }

    fn add(&mut self, page: Rc<Page>) {
        self.tabs.push(Tab {
            page,
            doc: Doc::default(),
            lines: Vec::new(),
            stops: Vec::new(),
            scroll: 0,
            sel: 0,
            dirty: true,
            late: 0,
            busy: false,
            read_at: Instant::now(),
            cost: Duration::ZERO,
        });
        if self.ended.take().is_some() {
            self.tabs.remove(0);
        }
        self.show(self.tabs.len() - 1);
        for ev in std::mem::take(&mut self.early) {
            self.on_cdp(ev);
        }
    }

    pub fn show(&mut self, i: usize) {
        self.cur = i.min(self.tabs.len() - 1);
        *self.shared.current.borrow_mut() = self.tab().page.clone();
        self.tab_mut().dirty = true;
        if self.tab().page.ours {
            // For a person who watches this agent.
            self.cdp.send("", "Hub.front", json!({ "targetId": self.tab().page.target }));
        }
        match self.mode {
            Mode::Dialog => self.resume(),
            // These act on the tab in front, which is now another one.
            Mode::Pass | Mode::Hints { .. } => {
                self.mode = Mode::Normal;
                self.be_deaf();
            }
            _ => {}
        }
        if self.tab().page.dialog.borrow().is_some() {
            self.interrupt(Mode::Dialog);
        }
        self.picture = None;
        self.fit();
        self.redraw = true;
    }

    /// Puts what the page asks in front of what the user was doing, which comes back after it.
    fn interrupt(&mut self, mode: Mode) {
        let question = matches!(mode, Mode::Dialog);
        let old = std::mem::replace(&mut self.mode, mode);
        if matches!(old, Mode::Edit(_) | Mode::List(List { kind: Rows::Options(..), .. })) {
            self.parked.push(old);
        }
        if question {
            self.be_deaf();
        }
        self.redraw = true;
    }

    fn resume(&mut self) {
        self.mode = self.parked.pop().unwrap_or(Mode::Normal);
        self.redraw = true;
    }

    /// Keys already on their way were meant for what was there before, and one of them could say
    /// yes to a question nobody has read.
    fn be_deaf(&mut self) {
        if self.key_at.is_some_and(|t| t.elapsed() < TYPING) {
            self.deaf_until = Some(Instant::now() + TYPING);
        }
        self.redraw = true;
    }

    fn say(&mut self, text: impl Into<String>) {
        self.say = text.into();
        self.redraw = true;
    }

    /// Opens a tab in the background of whatever is happening, then goes to the address.
    pub fn open(&self, to: Option<String>) {
        let (cdp, tx) = (self.cdp.clone(), self.tx.clone());
        self.shared.opening.set(self.shared.opening.get() + 1);
        tokio::task::spawn_local(async move {
            let made = async {
                let page = Page::create(&cdp).await;
                let page = page.inspect(|p| drop(tx.send(Msg::Tab(p.clone()))));
                let _ = tx.send(Msg::Landed);
                let page = page?;
                if let Some(u) = to { page.go(&u).await } else { Ok(()) }
            };
            if let Err(e) = made.await {
                let _ = tx.send(Msg::Say(format!("{e:#}")));
            }
        });
    }

    pub fn go(&mut self, to: String) {
        self.say(String::new());
        on_page!(self, |p| p.go(&to).await);
    }

    fn close(&mut self, i: usize) {
        if self.watch.is_some() && self.tabs.len() == 1 {
            self.quit = Some(String::new());
            return;
        }
        self.tabs[i].page.close();
        self.after_close(i);
    }

    fn after_close(&mut self, i: usize) {
        if self.watch.is_some() && self.tabs.len() == 1 {
            // The agent may have moved to another tab, which is then on its way here.
            self.ended.get_or_insert_with(Instant::now);
            return;
        }
        let gone = self.tabs.remove(i);
        self.shared.forget(&gone.page.target);
        if self.tabs.is_empty() {
            self.quit = Some(String::new());
        } else if i == self.cur {
            self.show(self.cur);
        } else if i < self.cur {
            self.cur -= 1;
        }
        self.redraw = true;
    }

    // ---- Chrome

    pub fn on_cdp(&mut self, ev: Event) {
        let text = |k: &str| clean_line(ev.params[k].as_str().unwrap_or_default());
        match ev.method.as_str() {
            "" => self.quit = Some("Chrome closed, or the connection was stopped.".into()),
            "Hub.front" => {
                let target = text("targetId");
                if self.watch.is_none() || self.watch != ev.params["session"].as_u64() {
                    return;
                }
                match self.tabs.iter().position(|t| t.page.target == target) {
                    Some(i) => self.show(i),
                    None => self.bring_in(target),
                }
            }
            "Browser.downloadWillBegin" => {
                // In quotes, because the site chooses the name, and it can be a whole sentence.
                let line = format!("Downloading {}", json!(text("suggestedFilename")));
                self.shared.note(line.clone());
                self.say(line);
                self.downloads.insert(text("guid"), text("suggestedFilename"));
            }
            "Browser.downloadProgress" if ev.params["state"] != "inProgress" => {
                let Some(name) = self.downloads.remove(&text("guid")).map(|n| json!(n)) else { return };
                let done = ev.params["state"] == "completed";
                let place = match text("filePath") {
                    p if p.is_empty() => String::new(),
                    p => format!(" to {}", json!(p)),
                };
                let line = if done { format!("Downloaded {name}{place}") } else { format!("Download of {name} stopped") };
                self.shared.note(line.clone());
                self.say(line);
            }
            _ => {
                let gone = ev.params["sessionId"].as_str().filter(|_| ev.method == "Target.detachedFromTarget");
                let i = self.tabs.iter().position(|t| t.page.owns(&ev.session) || gone == Some(&t.page.session));
                match i {
                    Some(i) => self.on_page_event(i, &ev),
                    None if ev.method.starts_with("Target.") || !ev.session.is_empty() => {
                        self.early.push_back(ev);
                        if self.early.len() > 300 {
                            self.early.pop_front();
                        }
                    }
                    None => {}
                }
            }
        }
    }

    /// Shows a tab that atb did not open itself.
    fn bring_in(&self, target: String) {
        let (cdp, tx) = (self.cdp.clone(), self.tx.clone());
        tokio::task::spawn_local(async move {
            let _ = tx.send(match Page::attach(&cdp, &target, false).await {
                Ok(p) => Msg::Tab(p),
                Err(e) => Msg::Say(format!("{e:#}")),
            });
        });
    }

    fn on_page_event(&mut self, i: usize, ev: &Event) {
        let page = self.tabs[i].page.clone();
        match page.event(ev) {
            Note::Nothing => {}
            Note::Changed => {
                self.tabs[i].dirty = true;
                if matches!(self.mode, Mode::Dialog) && self.tab().page.dialog.borrow().is_none() {
                    self.resume();
                }
            }
            Note::Dialog if i == self.cur => self.interrupt(Mode::Dialog),
            Note::Dialog => self.say(format!("Tab {} is asking something", i + 1)),
            Note::Popup(to) => {
                let web = to.starts_with("http://") || to.starts_with("https://");
                if web {
                    self.open(Some(to))
                } else {
                    self.notice("The page tried to open a window atb cannot follow; O opens this page in Chrome")
                }
            }
            Note::Files(session, node) => {
                self.notice("The page asks for a file: give it one with upload");
                let ask = Chooser { page: page.clone(), document: page.document(), session: session.clone(), node };
                self.shared.choosers.borrow_mut().insert(page.target.clone(), ask);
                if self.tui && i == self.cur {
                    let ask = self.editor(What::Files(session, node), "File to upload", "", false, false);
                    self.interrupt(ask);
                }
            }
            Note::Closed => self.after_close(i),
            Note::Crashed => self.notice("The page crashed; r loads it again"),
        }
    }

    fn notice(&mut self, text: &str) {
        self.shared.note(text);
        self.say(text);
    }

    pub fn on_msg(&mut self, m: Msg) {
        let find = |tabs: &[Tab], target: &str| tabs.iter().position(|t| t.page.target == target);
        match m {
            Msg::Tab(p) => self.add(p),
            Msg::Landed => self.shared.opening.set(self.shared.opening.get().saturating_sub(1)),
            Msg::Say(s) => self.say(clean_line(&s)),
            Msg::ShowTab(n, reply) => {
                let _ = reply.send(self.tab_number(n).map(|i| self.show(i)));
            }
            Msg::CloseTab(n, reply) => {
                let which = if self.tabs.len() == 1 {
                    Err(anyhow!("this is the only tab"))
                } else {
                    n.map_or(Ok(self.cur), |n| self.tab_number(n))
                };
                let _ = reply.send(which.map(|i| self.close(i)));
            }
            Msg::ListTabs(reply) => {
                let tabs = self.tabs.iter().enumerate().map(|(i, t)| (t.page.clone(), i == self.cur));
                let _ = reply.send(Ok(tabs.collect()));
            }
            Msg::FileGiven => {
                if matches!(&self.mode, Mode::Edit(e) if matches!(e.what, What::Files(..))) {
                    self.resume();
                }
            }
            Msg::Dirty(t) => {
                if let Some(i) = find(&self.tabs, &t) {
                    self.tabs[i].dirty = true;
                }
            }
            Msg::Doc(t, doc, cost) => {
                let Some(i) = find(&self.tabs, &t) else { return };
                let tab = &mut self.tabs[i];
                (tab.busy, tab.read_at, tab.cost) = (false, Instant::now(), cost);
                match doc {
                    Ok(d) => {
                        let moved = tab.doc.url.split('#').next() != d.url.split('#').next();
                        // Try again for the part that was not there yet.
                        tab.late = if d.late { tab.late + 1 } else { 0 };
                        if tab.late > 4 {
                            tab.page.give_up();
                        }
                        tab.dirty |= d.late;
                        tab.doc = d;
                        tab.relayout(self.body.width, moved);
                    }
                    Err(e) if tab.lines.is_empty() => self.say = clean_line(&format!("{e:#}")),
                    Err(_) => {}
                }
                self.redraw = true;
            }
            Msg::Picture(t, r) => {
                if let Some(i) = find(&self.tabs, &t) {
                    (self.tabs[i].busy, self.tabs[i].read_at) = (false, Instant::now());
                }
                match r {
                    Ok(p) if self.pixels && t == self.tab().page.target => {
                        if self.picture.as_ref().is_none_or(|old| old.png != p.png) {
                            self.picture = Some(p);
                            if let Err(e) = self.paint() {
                                self.say(format!("cannot draw: {e}"));
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e) => self.say(clean_line(&format!("{e:#}"))),
                }
            }
            Msg::Opened(page, id, r) => {
                // Esc, or something the page asked, came first.
                let Mode::Opening(keys) = &mut self.mode else { return };
                let keys = std::mem::take(keys);
                self.resume();
                match r {
                    Ok(Opened::List(rows)) => {
                        let at = rows.iter().position(|r| r.1).unwrap_or(0);
                        self.mode = Mode::List(List { title: "Choose", rows, at, kind: Rows::Options(page, id) });
                    }
                    Ok(Opened::Field { name, text, multi }) => {
                        self.edit(What::Fill(id), &name, &text, false, multi);
                        if let Mode::Edit(e) = &mut self.mode {
                            e.page = page;
                        }
                    }
                    Err(e) => return self.say(clean_line(&format!("{e:#}"))),
                }
                for k in keys {
                    self.on_key(k);
                }
            }
            Msg::Targets(chrome) => {
                let mut rows = Vec::new();
                let mut picks = Vec::new();
                for (i, t) in self.tabs.iter().enumerate() {
                    rows.push((format!("{}  {}", i + 1, t.name()), i == self.cur));
                    picks.push(Choice::Ours(t.page.target.clone()));
                }
                for (id, name) in chrome {
                    if !self.tabs.iter().any(|t| t.page.target == id) {
                        rows.push((clean_line(&name), false));
                        picks.push(Choice::Chrome(id));
                    }
                }
                if matches!(self.mode, Mode::Normal) {
                    self.mode = Mode::List(List { title: "Tabs", rows, at: self.cur, kind: Rows::Tabs(picks) });
                    self.redraw = true;
                }
            }
        }
    }

    pub fn on_tick(&mut self) {
        if !self.tui {
            return;
        }
        if let Some(t) = self.ended {
            if t.elapsed() > Duration::from_secs(3) {
                self.quit = Some("That agent's session ended.".into());
            }
            return;
        }
        let pixels = self.pixels;
        let tab = self.tab_mut();
        if tab.busy || tab.page.dialog.borrow().is_some() {
            return;
        }
        let since = tab.read_at.elapsed();
        let (page, tx, target) = (tab.page.clone(), self.tx.clone(), self.tab().page.target.clone());
        let tab = self.tab_mut();
        if pixels {
            // Video and animation change pixels without changing the document.
            if since < Duration::from_millis(if tab.dirty { 80 } else { 400 }) {
                return;
            }
            (tab.busy, tab.dirty) = (true, false);
            tokio::task::spawn_local(async move {
                let r = async {
                    let png = page.shot(false).await?;
                    let m = page.cdp.call(&page.session, "Page.getLayoutMetrics", json!({})).await?;
                    let side = |k: &str| m["cssLayoutViewport"][k].as_f64().unwrap_or(1.0);
                    Ok(Picture { png, css: (side("clientWidth"), side("clientHeight")) })
                };
                let _ = tx.send(Msg::Picture(target, r.await));
            });
        } else if tab.dirty && since > Duration::from_millis(200).max(tab.cost * 3) {
            (tab.busy, tab.dirty) = (true, false);
            tokio::task::spawn_local(async move {
                let start = Instant::now();
                let doc = page.snapshot().await;
                let _ = tx.send(Msg::Doc(target, doc, start.elapsed()));
            });
        }
    }

    // ---- Pictures

    fn fit(&self) {
        if !self.tab().page.ours {
            return;
        }
        if self.pixels {
            let c = gfx::cell_size();
            let scale = if c.height > 28 { 2 } else { 1 };
            let (w, h) = (self.body.width as u32 * c.width / scale, self.body.height as u32 * c.height / scale);
            self.tab().page.resize(w.max(200), h.max(150), scale);
        } else {
            self.tab().page.resize(VIEW.0, VIEW.1, 1);
        }
    }

    pub fn paint(&mut self) -> std::io::Result<()> {
        if !self.pixels || !matches!(self.mode, Mode::Normal | Mode::Pass | Mode::Edit(_)) {
            return Ok(());
        }
        let Some(p) = &self.picture else { return Ok(()) };
        let c = gfx::cell_size();
        let (w, h) = (self.body.width as f64 * c.width as f64, self.body.height as f64 * c.height as f64);
        let k = (w / p.css.0).min(h / p.css.1);
        let cols = ((p.css.0 * k / c.width as f64).round() as u16).clamp(1, self.body.width);
        let rows = ((p.css.1 * k / c.height as f64).round() as u16).clamp(1, self.body.height);
        self.shown = Rect::new(self.body.x, self.body.y, cols, rows);
        self.picture_id = gfx::other(self.picture_id);
        gfx::draw(&mut std::io::stdout(), &p.png, self.picture_id, (self.body.x, self.body.y), (cols, rows))
    }

    fn set_pixels(&mut self, on: bool) {
        if on && !self.can_draw {
            return self.say("This terminal cannot show pictures. Ghostty, kitty, iTerm2 and WezTerm can.");
        }
        self.pixels = on;
        self.picture = None;
        if !on {
            let _ = gfx::clear(&mut std::io::stdout());
        }
        self.fit();
        self.tab_mut().dirty = true;
        self.redraw = true;
    }

    pub fn resized(&mut self, body: Rect) {
        if body == self.body {
            return;
        }
        self.body = body;
        for t in &mut self.tabs {
            t.relayout(body.width, false);
        }
        if self.pixels {
            self.fit();
        }
    }

    // ---- Keyboard and mouse

    pub fn on_term(&mut self, ev: Term) {
        self.redraw = true;
        match ev {
            Term::Key(k) if k.kind != KeyEventKind::Release => {
                self.key_at = Some(Instant::now());
                if self.deaf_until.is_none_or(|t| Instant::now() > t) {
                    self.on_key(k);
                }
            }
            Term::Paste(text) => match &mut self.mode {
                Mode::Edit(e) => {
                    for c in doc::clean(&text).chars().filter(|c| *c != '\n' || e.multi) {
                        e.buf.insert(e.at, c);
                        e.at += 1;
                    }
                }
                Mode::Pass => on_page!(self, |p| p.insert(&text).await),
                _ => {}
            },
            Term::Mouse(m) => {
                let inside = self.body.contains((m.column, m.row).into());
                match m.kind {
                    MouseEventKind::ScrollDown if inside => self.scroll(3),
                    MouseEventKind::ScrollUp if inside => self.scroll(-3),
                    MouseEventKind::Down(MouseButton::Left) if inside => self.tap(m.column, m.row),
                    MouseEventKind::Down(MouseButton::Left) if m.row == 0 => {
                        let mut x = 0;
                        for i in 0..self.tabs.len() {
                            x += self.tab_label(i).width() as u16;
                            if m.column < x {
                                return self.show(i);
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn tap(&mut self, x: u16, y: u16) {
        if !matches!(self.mode, Mode::Normal | Mode::Pass) {
            return;
        }
        if self.pixels {
            let (Some(p), true) = (&self.picture, self.shown.contains((x, y).into())) else { return };
            let at = |v: u16, from: u16, size: u16, css: f64| (f64::from(v - from) + 0.5) / f64::from(size) * css;
            let px = at(x, self.shown.x, self.shown.width, p.css.0);
            let py = at(y, self.shown.y, self.shown.height, p.css.1);
            return on_page!(self, |p| p.mouse(px, py, 1).await);
        }
        let tab = self.tab();
        let Some(line) = tab.lines.get(tab.scroll + (y - self.body.y) as usize) else { return };
        let mut left = self.body.x as usize;
        for s in line {
            left += s.text.width();
            if (x as usize) < left {
                if s.id != 0 {
                    let id = s.id;
                    self.tab_mut().sel = id;
                    self.activate(id);
                }
                return;
            }
        }
    }

    fn scroll(&mut self, by: isize) {
        let height = self.body.height as usize;
        if self.pixels {
            let (w, h) = self.picture.as_ref().map_or((400.0, 300.0), |p| p.css);
            let dy = by as f64 * h / height.max(1) as f64;
            return on_page!(self, |p| p.wheel(w / 2.0, h / 2.0, dy).await);
        }
        let tab = self.tab_mut();
        let end = tab.lines.len().saturating_sub(height);
        if by > 0 && tab.scroll >= end {
            return on_page!(self, |p| p.load_more().await);
        }
        tab.scroll = tab.scroll.saturating_add_signed(by).min(end);
    }

    fn step(&mut self, forward: bool) {
        let height = self.body.height as usize;
        let tab = self.tab_mut();
        let view = tab.scroll..tab.scroll + height;
        let here = tab.stops.iter().position(|(l, id)| *id == tab.sel && view.contains(l));
        let next = match (here, forward) {
            (Some(i), true) => i + 1,
            (Some(i), false) => i.wrapping_sub(1),
            (None, true) => tab.stops.iter().position(|(l, _)| *l >= view.start).unwrap_or(0),
            (None, false) => tab.stops.iter().rposition(|(l, _)| *l < view.end).unwrap_or(0),
        };
        if let Some(&(line, id)) = tab.stops.get(next) {
            tab.sel = id;
            if !view.contains(&line) {
                tab.scroll = line.saturating_sub(height / 3).min(tab.lines.len().saturating_sub(height));
            }
        }
    }

    pub fn activate(&mut self, id: u32) {
        let control = self.tab().doc.control(id).cloned().unwrap_or_default();
        let name = if control.label.is_empty() { "Text".to_string() } else { doc::clean_line(&control.label) };
        match control.control.as_str() {
            _ if control.disabled => self.say("That control is switched off"),
            "pass" => self.edit(What::Fill(id), &format!("{name} (empty keeps it)"), "", true, false),
            "edit" => self.edit(What::Fill(id), &format!("Add to {name}"), "", false, true),
            kind @ ("text" | "area" | "sel") => {
                let (page, tx) = (self.tab().page.clone(), self.tx.clone());
                let (list, multi) = (kind == "sel", kind == "area");
                self.mode = Mode::Opening(Vec::new());
                tokio::task::spawn_local(async move {
                    let r = if list {
                        page.options(id).await.map(Opened::List)
                    } else {
                        page.value(id).await.map(|text| Opened::Field { name, text, multi })
                    };
                    let _ = tx.send(Msg::Opened(page, id, r));
                });
            }
            _ => on_page!(self, |p| p.click(id, 1).await),
        }
    }

    fn editor(&self, what: What, prompt: &str, text: &str, mask: bool, multi: bool) -> Mode {
        let buf: Vec<char> = text.chars().filter(|c| *c != '\n' || multi).collect();
        let (page, before) = (self.tab().page.clone(), buf.iter().collect());
        Mode::Edit(Edit { what, page, before, prompt: prompt.into(), at: buf.len(), buf, mask, multi })
    }

    fn edit(&mut self, what: What, prompt: &str, text: &str, mask: bool, multi: bool) {
        self.mode = self.editor(what, prompt, text, mask, multi);
        self.redraw = true;
    }

    fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.mode {
            Mode::Help => self.mode = Mode::Normal,
            Mode::Pass => {
                if ctrl && k.code == KeyCode::Char('g') {
                    self.mode = Mode::Normal;
                } else if let Some(s) = keys::spec(&k) {
                    on_page!(self, |p| p.press(&s).await);
                }
            }
            Mode::Opening(_) if k.code == KeyCode::Esc => self.resume(),
            Mode::Opening(keys) => keys.push(k),
            Mode::Dialog => self.dialog_key(k),
            Mode::Edit(_) => self.edit_key(k, ctrl),
            Mode::Hints { typed, labels } => {
                let KeyCode::Char(c) = k.code else {
                    self.mode = Mode::Normal;
                    return;
                };
                typed.push(c.to_ascii_lowercase());
                let hit = labels.iter().find(|(l, _)| l == typed).map(|l| l.1);
                if let Some(id) = hit {
                    self.mode = Mode::Normal;
                    self.tab_mut().sel = id;
                    self.activate(id);
                } else if !labels.iter().any(|(l, _)| l.starts_with(typed.as_str())) {
                    self.mode = Mode::Normal;
                }
            }
            Mode::List(l) => match k.code {
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => l.at = (l.at + 1).min(l.rows.len().saturating_sub(1)),
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => l.at = l.at.saturating_sub(1),
                KeyCode::Home | KeyCode::Char('g') => l.at = 0,
                KeyCode::End | KeyCode::Char('G') => l.at = l.rows.len().saturating_sub(1),
                KeyCode::Enter => self.choose(),
                _ => self.resume(),
            },
            Mode::Normal => self.normal_key(k, ctrl),
        }
        if self.pixels {
            let _ = self.paint();
        }
    }

    fn choose(&mut self) {
        let Mode::List(l) = std::mem::replace(&mut self.mode, Mode::Normal) else { return };
        self.resume();
        match l.kind {
            Rows::Options(page, id) => {
                let at = l.at;
                on_page!(self, page, |p| p.pick(id, at).await);
            }
            Rows::Tabs(picks) => match picks.get(l.at) {
                Some(Choice::Ours(target)) => {
                    if let Some(i) = self.tabs.iter().position(|t| t.page.target == *target) {
                        self.show(i);
                    }
                }
                Some(Choice::Chrome(id)) => self.bring_in(id.clone()),
                None => {}
            },
        }
    }

    fn dialog_key(&mut self, k: KeyEvent) {
        let Some(d) = self.tab().page.dialog.borrow().clone() else { return self.resume() };
        match k.code {
            KeyCode::Enter | KeyCode::Char('y') if d.kind == "prompt" => {
                self.edit(What::Answer, "Answer", &d.default, false, false);
            }
            KeyCode::Enter | KeyCode::Char('y') => self.answer(true),
            KeyCode::Esc | KeyCode::Char('n') => self.answer(false),
            _ => {}
        }
    }

    fn answer(&mut self, accept: bool) {
        self.tab().page.answer(accept, "");
        self.tab_mut().dirty = true;
        self.resume();
    }

    fn edit_key(&mut self, k: KeyEvent, ctrl: bool) {
        let Mode::Edit(e) = &mut self.mode else { return };
        match k.code {
            KeyCode::Esc => self.finish(None, false),
            KeyCode::Enter if e.multi => {
                e.buf.insert(e.at, '\n');
                e.at += 1;
            }
            KeyCode::Enter => self.finish(Some(true), false),
            KeyCode::Char('d') if ctrl && e.multi => self.finish(Some(true), false),
            KeyCode::Tab => self.finish(Some(false), true),
            KeyCode::Char('u') if ctrl => {
                e.buf.drain(..e.at);
                e.at = 0;
            }
            KeyCode::Char('k') if ctrl => e.buf.truncate(e.at),
            KeyCode::Char('a') if ctrl => e.at = 0,
            KeyCode::Char('e') if ctrl => e.at = e.buf.len(),
            KeyCode::Char('w') if ctrl => {
                let word = e.buf[..e.at].iter().rposition(|c| !c.is_whitespace()).unwrap_or(0);
                let from = e.buf[..word].iter().rposition(|c| c.is_whitespace()).map_or(0, |i| i + 1);
                e.buf.drain(from..e.at);
                e.at = from;
            }
            KeyCode::Char(c) if !ctrl => {
                e.buf.insert(e.at, c);
                e.at += 1;
            }
            KeyCode::Backspace if e.at > 0 => {
                e.at -= 1;
                e.buf.remove(e.at);
            }
            KeyCode::Delete if e.at < e.buf.len() => {
                e.buf.remove(e.at);
            }
            KeyCode::Left => e.at = e.at.saturating_sub(1),
            KeyCode::Right => e.at = (e.at + 1).min(e.buf.len()),
            KeyCode::Home => e.at = 0,
            KeyCode::End => e.at = e.buf.len(),
            _ => {}
        }
    }

    /// Ends the line editor: `None` drops the text, `Some(true)` also presses Enter in the page.
    fn finish(&mut self, keep: Option<bool>, onward: bool) {
        let Mode::Edit(e) = std::mem::replace(&mut self.mode, Mode::Normal) else { return };
        self.resume();
        let text: String = e.buf.iter().collect();
        let page = e.page;
        let Some(enter) = keep else {
            if matches!(e.what, What::Answer) {
                page.answer(false, "");
            }
            return;
        };
        match e.what {
            What::Go { new } => match url::to_url(&text, &self.search) {
                Ok(u) if new => self.open(Some(u)),
                Ok(u) => on_page!(self, page, |p| p.go(&u).await),
                Err(e) => self.say(e.to_string()),
            },
            What::Find => {
                self.find = text.to_lowercase();
                self.find_next(true, true);
            }
            What::Fill(id) => {
                let text = Some(text).filter(|t| *t != e.before);
                on_page!(self, page, |p| p.fill(id, text.as_deref(), enter).await.map(drop));
                if onward {
                    self.step(true);
                }
            }
            What::Files(session, node) => {
                let path = match url::expand(text.trim()) {
                    Ok(p) if std::path::Path::new(&p).is_file() => p,
                    // A path dragged in from Finder arrives with its spaces escaped.
                    Ok(p) if std::path::Path::new(&p.replace('\\', "")).is_file() => p.replace('\\', ""),
                    _ => return self.say(format!("There is no file {text}")),
                };
                self.shared.choosers.borrow_mut().remove(&page.target);
                on_page!(self, page, |p| p.set_files(&session, node, &[path]).await);
            }
            What::Answer => page.answer(true, &text),
        }
    }

    fn find_next(&mut self, forward: bool, here: bool) {
        if self.find.is_empty() {
            return;
        }
        let height = self.body.height as usize;
        let find = self.find.clone();
        let tab = self.tab_mut();
        let hits: Vec<usize> =
            tab.lines.iter().enumerate().filter(|(_, l)| line_text(l).to_lowercase().contains(&find)).map(|(i, _)| i).collect();
        let at = tab.scroll;
        let next = if forward {
            hits.iter().find(|i| **i > at || (here && **i == at)).or(hits.first())
        } else {
            hits.iter().rev().find(|i| **i < at).or(hits.last())
        };
        match next {
            Some(&i) => {
                tab.scroll = i.min(tab.lines.len().saturating_sub(height));
                self.say(format!("{} lines have \"{find}\"", hits.len()));
            }
            None => self.say(format!("\"{find}\" is not on this page")),
        }
    }

    fn normal_key(&mut self, k: KeyEvent, ctrl: bool) {
        let page = self.body.height.saturating_sub(2) as isize;
        self.say.clear();
        match k.code {
            KeyCode::Char('q') => self.quit = Some(String::new()),
            KeyCode::Char('c') if ctrl => self.quit = Some(String::new()),
            KeyCode::Char('l') if ctrl => self.edit(What::Go { new: false }, "Go to", "", false, false),
            KeyCode::Char('d') if ctrl => self.scroll(page / 2),
            KeyCode::Char('u') if ctrl => self.scroll(-page / 2),
            KeyCode::Char('j') | KeyCode::Down => self.scroll(1),
            KeyCode::Char('k') | KeyCode::Up => self.scroll(-1),
            KeyCode::Char(' ') | KeyCode::PageDown => self.scroll(page),
            KeyCode::Char('b') | KeyCode::PageUp => self.scroll(-page),
            KeyCode::Char('g') | KeyCode::Home => self.scroll(-1_000_000),
            KeyCode::Char('G') | KeyCode::End => self.scroll(1_000_000),
            KeyCode::Tab => self.step(true),
            KeyCode::BackTab => self.step(false),
            KeyCode::Enter if self.tab().sel != 0 => self.activate(self.tab().sel),
            KeyCode::Char('f') if !self.pixels => self.hints(),
            KeyCode::Char('o') => self.edit(What::Go { new: false }, "Go to", "", false, false),
            KeyCode::Char('e') => {
                let u = self.tab().doc.url.clone();
                self.edit(What::Go { new: false }, "Go to", &u, false, false);
            }
            KeyCode::Char('t') => self.edit(What::Go { new: true }, "New tab", "", false, false),
            KeyCode::Char('x') => self.close(self.cur),
            KeyCode::Char('H') | KeyCode::Left | KeyCode::Backspace => on_page!(self, |p| p.history(-1, false).await),
            KeyCode::Char('L') | KeyCode::Right => on_page!(self, |p| p.history(1, false).await),
            KeyCode::Char('r') => on_page!(self, |p| p.reload().await),
            KeyCode::Char('[') => self.show((self.cur + self.tabs.len() - 1) % self.tabs.len()),
            KeyCode::Char(']') => self.show((self.cur + 1) % self.tabs.len()),
            KeyCode::Char(c @ '1'..='9') if (c as usize - '1' as usize) < self.tabs.len() => self.show(c as usize - '1' as usize),
            KeyCode::Char('T') => {
                // What is brought in here can be used through atb ctl, and other sessions are private.
                let shared = self.agent;
                let (cdp, tx) = (self.cdp.clone(), self.tx.clone());
                tokio::task::spawn_local(async move {
                    let _ = tx.send(match cdp.call("", "Target.getTargets", json!({})).await {
                        Ok(r) => Msg::Targets(
                            r["targetInfos"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .filter(|t| {
                                    t["type"] == "page"
                                        && !t["url"].as_str().unwrap_or_default().starts_with("devtools:")
                                        && !(shared && t["atbSession"].is_string())
                                })
                                .map(|t| {
                                    let s = |k: &str| t[k].as_str().unwrap_or_default();
                                    let title = if s("title").is_empty() { s("url") } else { s("title") };
                                    let whose = if s("atbSession").is_empty() { "Chrome" } else { s("atbSession") };
                                    (s("targetId").into(), format!("{whose} · {title}"))
                                })
                                .collect(),
                        ),
                        Err(e) => Msg::Say(format!("{e:#}")),
                    });
                });
            }
            KeyCode::Char('/') => self.edit(What::Find, "Find", "", false, false),
            KeyCode::Char('n') => self.find_next(true, false),
            KeyCode::Char('N') => self.find_next(false, false),
            KeyCode::Char('i') => self.mode = Mode::Pass,
            KeyCode::Char('v') => self.set_pixels(!self.pixels),
            KeyCode::Char('y') => {
                let tab = self.tab();
                let u = tab.doc.links.get(&tab.sel).unwrap_or(&tab.doc.url).clone();
                let _ = crossterm::execute!(
                    std::io::stdout(),
                    crossterm::style::Print(format!("\x1b]52;c;{}\x07", base64::prelude::BASE64_STANDARD.encode(&u)))
                );
                self.say(format!("Copied {u}"));
            }
            KeyCode::Char('O') => {
                let u = self.tab().doc.url.clone();
                self.cdp.send("", "Target.createTarget", json!({ "url": u }));
                self.say("Opened in the Chrome window. When you are done there, press r here.");
            }
            KeyCode::Char('?') => self.mode = Mode::Help,
            KeyCode::Esc => self.tab_mut().sel = 0,
            _ => {}
        }
        if self.pixels && !matches!(self.mode, Mode::Normal | Mode::Pass | Mode::Edit(_)) {
            let _ = gfx::clear(&mut std::io::stdout());
        }
    }

    fn hints(&mut self) {
        let tab = self.tab();
        let view = tab.scroll..tab.scroll + self.body.height as usize;
        let mut ids: Vec<u32> = Vec::new();
        for (_, id) in tab.stops.iter().filter(|(l, _)| view.contains(l)) {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        let n = HINT_KEYS.len();
        let label = |i: usize| match ids.len() <= n {
            true => (HINT_KEYS[i] as char).to_string(),
            false => format!("{}{}", HINT_KEYS[i / n % n] as char, HINT_KEYS[i % n] as char),
        };
        let labels: Vec<_> = ids.iter().enumerate().map(|(i, id)| (label(i), *id)).collect();
        if labels.is_empty() {
            return self.say("Nothing to select on this screen");
        }
        self.mode = Mode::Hints { typed: String::new(), labels };
    }

    pub fn tab_label(&self, i: usize) -> String {
        let name: String = self.tabs[i].name().chars().take(24).collect();
        format!(" {} {} ", i + 1, name)
    }

    // ---- Agents

    pub fn on_ctl(&mut self, r: Request) {
        self.agent_at = Some(Instant::now());
        self.redraw = true;
        let (shared, cdp, tx, search) = (self.shared.clone(), self.cdp.clone(), self.tx.clone(), self.search.clone());
        tokio::task::spawn_local(async move {
            let done = agent::run(&shared, &cdp, &tx, &search, r.ask, r.since).await;
            let page = shared.current.borrow().target.clone();
            let _ = tx.send(Msg::Dirty(page));
            let _ = r.reply.send(done);
        });
    }

    fn tab_number(&self, n: usize) -> Result<usize> {
        n.checked_sub(1).filter(|n| *n < self.tabs.len()).ok_or_else(|| anyhow!("there is no tab {n}"))
    }
}

pub fn line_text(l: &Line) -> String {
    l.iter().map(|s| s.text.as_str()).collect()
}

impl Tab {
    pub fn name(&self) -> &str {
        match (self.doc.title.as_str(), self.doc.url.as_str()) {
            ("", "" | "about:blank") => "New tab",
            ("", u) => u,
            (t, _) => t,
        }
    }

    /// Lays the page out again, keeping the first link on screen where it was.
    fn relayout(&mut self, width: u16, moved: bool) {
        let width = (width as usize).saturating_sub(1).min(120);
        let anchor = self.stops.iter().find(|(l, _)| *l >= self.scroll).copied();
        let from = self.scroll;
        self.lines = doc::layout(&self.doc, width);
        self.stops.clear();
        for (i, l) in self.lines.iter().enumerate() {
            for s in l.iter().filter(|s| s.id != 0) {
                if self.stops.last().is_none_or(|(_, id)| *id != s.id) {
                    self.stops.push((i, s.id));
                }
            }
        }
        if moved {
            (self.scroll, self.sel) = (0, 0);
        } else if let Some((line, id)) = anchor
            && let Some((now, _)) = self.stops.iter().find(|(_, i)| *i == id)
        {
            self.scroll = (now + from).saturating_sub(line);
        }
        self.scroll = self.scroll.min(self.lines.len().saturating_sub(1));
    }
}
