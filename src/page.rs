// =============================================================================
//  Title        : atb one tab
//  File         : src/page.rs
//  Description  : Reads one tab and acts on it: clicks, typing, fields, frames,
//                 pictures and history.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.1
//  Created      : 2026-12-27
//  Updated      : 2027-01-01
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! One Chrome tab: reading it, acting on it, and following what happens in it.
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use futures_util::future::join_all;
use serde_json::{Value, json};
use tokio::sync::{Mutex, MutexGuard};
use tokio::time::sleep;

use crate::cdp::{Cdp, Event};
use crate::doc::{Block, Doc, Span, clean, clean_line};
use crate::{keys, url};

const PAGE_JS: &str = include_str!("page.js");
const NOTE: &str = "__atbNote";
const MAX_FRAMES: usize = 40;

/// One count for all tabs, so that a number from one tab means nothing in another.
static NUMBERED: AtomicU32 = AtomicU32::new(0);

/// The script's world in one document. Chrome starts its context ids again for each process, so
/// only `epoch` tells two documents apart.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct World {
    context: i64,
    epoch: u32,
}

/// Where an element lives.
#[derive(Clone)]
struct Place {
    session: String,
    frame: String,
    world: World,
    local: u32,
}

struct Kid {
    session: String,
    parent_session: String,
    parent_frame: String,
}

#[derive(Clone)]
struct Frame {
    id: String,
    session: String,
    parent: Option<(String, String)>,
}

#[derive(Clone)]
pub struct Dialog {
    pub kind: String,
    pub message: String,
    pub default: String,
    session: String,
}

pub enum Note {
    Nothing,
    Changed,
    Dialog,
    Popup(String),
    /// The page wants a file: session and element.
    Files(String, i64),
    Closed,
    Crashed,
}

pub struct Page {
    pub cdp: Cdp,
    pub session: String,
    pub target: String,
    /// False for a tab the user already had open in Chrome: its size and lifetime are left alone.
    pub ours: bool,
    pub loading: Cell<bool>,
    pub touched: Cell<Instant>,
    pub dialog: RefCell<Option<Dialog>>,
    kids: RefCell<HashMap<String, Kid>>,
    worlds: RefCell<HashMap<(String, String), World>>,
    epoch: Cell<u32>,
    owners: RefCell<HashMap<String, (String, String, u32)>>,
    ids: RefCell<HashMap<(World, u32), u32>>,
    places: RefCell<HashMap<u32, Place>>,
    /// Focusing a field and typing into it are separate messages; nothing may come in between.
    turn: Mutex<()>,
    url: RefCell<String>,
    /// Frames that did not answer at the last look, and those no longer worth waiting for.
    silent: RefCell<Vec<String>>,
    given_up: RefCell<HashSet<String>>,
}

struct Turn<'a> {
    page: &'a Page,
    _here: MutexGuard<'a, ()>,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.page.cdp.send("", "Hub.unlock", json!({ "targetId": self.page.target }));
    }
}

impl Page {
    pub async fn create(cdp: &Cdp) -> Result<Rc<Page>> {
        let hidden = cdp.call("", "Target.createTarget", json!({ "url": "about:blank", "hidden": true })).await;
        let made = match hidden {
            Ok(v) => v,
            // Chrome before hidden targets existed: a normal tab, opened without taking focus.
            Err(_) => cdp.call("", "Target.createTarget", json!({ "url": "about:blank", "background": true })).await?,
        };
        Page::attach(cdp, made["targetId"].as_str().unwrap_or_default(), true).await
    }

    pub async fn attach(cdp: &Cdp, target: &str, ours: bool) -> Result<Rc<Page>> {
        let r = cdp.call("", "Target.attachToTarget", json!({ "targetId": target, "flatten": true })).await?;
        let page = Page {
            cdp: cdp.clone(),
            session: r["sessionId"].as_str().unwrap_or_default().into(),
            target: target.into(),
            ours,
            loading: Cell::new(false),
            touched: Cell::new(Instant::now()),
            dialog: RefCell::default(),
            kids: RefCell::default(),
            worlds: RefCell::default(),
            epoch: Cell::new(0),
            owners: RefCell::default(),
            ids: RefCell::default(),
            places: RefCell::default(),
            turn: Mutex::new(()),
            url: RefCell::default(),
            silent: RefCell::default(),
            given_up: RefCell::default(),
        };
        page.prepare(&page.session);
        if ours {
            page.resize(1280, 1000, 1);
            cdp.send(&page.session, "Page.setInterceptFileChooserDialog", json!({ "enabled": true }));
        }
        let tree = cdp.call(&page.session, "Page.getFrameTree", json!({})).await?;
        *page.url.borrow_mut() = tree["frameTree"]["frame"]["url"].as_str().unwrap_or_default().into();
        Ok(Rc::new(page))
    }

    fn prepare(&self, session: &str) {
        self.cdp.send(session, "Page.enable", json!({}));
        // Without this Chrome silently drops clicks in a tab that is not in front.
        self.cdp.send(session, "Emulation.setFocusEmulationEnabled", json!({ "enabled": true }));
        self.cdp.send(
            session,
            "Target.setAutoAttach",
            json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true, "filter": [{ "type": "iframe" }] }),
        );
    }

    /// Also keeps out someone who watches this tab from another atb.
    async fn take_turn(&self) -> Result<Turn<'_>> {
        // Made before the wait, so that giving up also gives back the place in the line.
        let turn = Turn { page: self, _here: self.turn.lock().await };
        let lock = self.cdp.call_for("", "Hub.lock", json!({ "targetId": self.target }), crate::hub::TURN_WAIT);
        lock.await.map_err(|_| anyhow!("someone else is typing in this tab; try again"))?;
        Ok(turn)
    }

    pub fn resize(&self, width: u32, height: u32, scale: u32) {
        let size = json!({ "width": width, "height": height, "deviceScaleFactor": scale, "mobile": false });
        self.cdp.send(&self.session, "Emulation.setDeviceMetricsOverride", size);
    }

    pub fn close(&self) {
        let (method, key, id) = if self.ours {
            ("Target.closeTarget", "targetId", &self.target)
        } else {
            ("Target.detachFromTarget", "sessionId", &self.session)
        };
        self.cdp.send("", method, json!({ key: id }));
    }

    pub fn owns(&self, session: &str) -> bool {
        self.session == session || self.kids.borrow().values().any(|k| k.session == session)
    }

    pub fn event(&self, ev: &Event) -> Note {
        let p = &ev.params;
        let text = |k: &str| p[k].as_str().unwrap_or_default().to_string();
        let main = ev.session == self.session;
        match ev.method.as_str() {
            "Runtime.bindingCalled" if p["name"] == NOTE => {
                self.touched.set(Instant::now());
                return Note::Changed;
            }
            "Target.attachedToTarget" => {
                let info = &p["targetInfo"];
                let (session, frame) = (text("sessionId"), info["targetId"].as_str().unwrap_or_default().to_string());
                self.prepare(&session);
                self.kids.borrow_mut().insert(
                    frame,
                    Kid {
                        session,
                        parent_session: ev.session.clone(),
                        parent_frame: info["parentFrameId"].as_str().unwrap_or_default().into(),
                    },
                );
                return Note::Changed;
            }
            "Target.detachedFromTarget" => {
                let gone = text("sessionId");
                if gone == self.session {
                    return Note::Closed;
                }
                self.kids.borrow_mut().retain(|_, k| k.session != gone);
                self.worlds.borrow_mut().retain(|(s, _), _| *s != gone);
                return Note::Changed;
            }
            "Page.frameNavigated" => {
                let frame = p["frame"]["id"].as_str().unwrap_or_default().to_string();
                self.worlds.borrow_mut().remove(&(ev.session.clone(), frame));
                if main && p["frame"]["parentId"].is_null() {
                    *self.url.borrow_mut() = p["frame"]["url"].as_str().unwrap_or_default().into();
                }
                self.touched.set(Instant::now());
                return Note::Changed;
            }
            "Page.frameRequestedNavigation" | "Page.frameStartedNavigating" | "Page.frameStartedLoading"
                if main && text("frameId") == self.target =>
            {
                self.loading.set(true);
                self.touched.set(Instant::now());
            }
            "Page.frameStoppedLoading" if main && text("frameId") == self.target => {
                self.loading.set(false);
                return Note::Changed;
            }
            "Page.downloadWillBegin" => self.loading.set(false),
            "Page.navigatedWithinDocument" | "Page.loadEventFired" | "Page.domContentEventFired" => return Note::Changed,
            "Page.windowOpen" if self.ours => return Note::Popup(text("url")),
            "Page.fileChooserOpened" => {
                let node = p["backendNodeId"].as_i64().unwrap_or_default();
                return Note::Files(ev.session.clone(), node);
            }
            "Page.javascriptDialogOpening" => {
                *self.dialog.borrow_mut() = Some(Dialog {
                    kind: text("type"),
                    message: clean(&text("message")),
                    default: clean_line(&text("defaultPrompt")),
                    session: ev.session.clone(),
                });
                return Note::Dialog;
            }
            "Page.javascriptDialogClosed" => {
                self.dialog.borrow_mut().take();
                return Note::Changed;
            }
            "Inspector.targetCrashed" => return Note::Crashed,
            _ => {}
        }
        Note::Nothing
    }

    pub fn answer(&self, accept: bool, text: &str) {
        if let Some(d) = self.dialog.borrow_mut().take() {
            self.cdp.send(&d.session, "Page.handleJavaScriptDialog", json!({ "accept": accept, "promptText": text }));
        }
    }

    /// The script's world in a frame, installed on first use. `Runtime.enable` is never sent:
    /// sites use its side effects to spot automation, and this is the user's own browser.
    async fn world(&self, session: &str, frame: &str) -> Result<World> {
        let key = (session.to_string(), frame.to_string());
        if let Some(w) = self.worlds.borrow().get(&key) {
            return Ok(*w);
        }
        let r = self.cdp.call(session, "Page.createIsolatedWorld", json!({ "frameId": frame, "worldName": "atb" })).await?;
        let context = r["executionContextId"].as_i64().ok_or_else(|| anyhow!("no access to this frame"))?;
        self.cdp.send(session, "Runtime.addBinding", json!({ "name": NOTE, "executionContextId": context }));
        self.epoch.set(self.epoch.get() + 1);
        // The document keeps the first token it is given, also when two callers install at once.
        let code = format!("{PAGE_JS}\n__atb.open({})", self.epoch.get());
        let args = json!({ "expression": code, "contextId": context, "returnByValue": true });
        let r = self.cdp.call(session, "Runtime.evaluate", args).await?;
        let epoch = r["result"]["value"].as_u64().ok_or_else(|| anyhow!("the page script could not start"))? as u32;
        let world = World { context, epoch };
        let mut worlds = self.worlds.borrow_mut();
        worlds.insert(key, world);
        // Numbers of documents that are gone can only be refused, which needs no record of them.
        let live = |w: &World| worlds.values().any(|v| v == w);
        self.places.borrow_mut().retain(|_, p| live(&p.world));
        self.ids.borrow_mut().retain(|(w, _), _| live(w));
        Ok(world)
    }

    async fn eval(&self, session: &str, frame: &str, code: &str) -> Result<(World, Value)> {
        for attempt in 0..2 {
            let world = self.world(session, frame).await?;
            let args = json!({ "expression": code, "contextId": world.context, "returnByValue": true });
            match self.cdp.call(session, "Runtime.evaluate", args).await {
                // A new document whose context happens to have the old one's id.
                Ok(r) if attempt == 0 && r["exceptionDetails"].to_string().contains("__atb is not defined") => {
                    self.worlds.borrow_mut().remove(&(session.to_string(), frame.to_string()));
                }
                Ok(r) => {
                    if let Some(e) = r.get("exceptionDetails") {
                        let text = e["exception"]["description"].as_str().unwrap_or("the page script failed");
                        let line = text.lines().next().unwrap_or_default();
                        bail!("{}", clean_line(line.trim_start_matches("Error: ")));
                    }
                    return Ok((world, r["result"]["value"].clone()));
                }
                // The frame moved to a new document between the two calls.
                Err(e) if attempt == 0 && e.to_string().contains("context") => {
                    self.worlds.borrow_mut().remove(&(session.to_string(), frame.to_string()));
                }
                Err(e) => return Err(e),
            }
        }
        bail!("the page is changing too fast to read")
    }

    /// How long a frame gets to answer: a page often holds one that never does, such as a dead ad.
    fn patience(&self, session: &str, secs: u64) -> u64 {
        if self.given_up.borrow().contains(session) { 1 } else { secs }
    }

    /// Stops waiting for the frames that did not answer at the last look.
    pub fn give_up(&self) {
        self.given_up.borrow_mut().extend(self.silent.borrow_mut().drain(..));
    }

    /// The frames of the page, except those that do not answer.
    async fn frames(&self) -> Result<Vec<Frame>> {
        fn walk(tree: &Value, session: &str, parent: Option<(String, String)>, out: &mut Vec<Frame>) {
            let id = tree["frame"]["id"].as_str().unwrap_or_default().to_string();
            for kid in tree["childFrames"].as_array().into_iter().flatten() {
                walk(kid, session, Some((session.to_string(), id.clone())), out);
            }
            out.push(Frame { id, session: session.to_string(), parent });
        }
        let mut out = Vec::new();
        let tree = self.cdp.call(&self.session, "Page.getFrameTree", json!({})).await?;
        walk(&tree["frameTree"], &self.session, None, &mut out);
        let kids: Vec<_> = self
            .kids
            .borrow()
            .values()
            .map(|k| (k.session.clone(), (k.parent_session.clone(), k.parent_frame.clone())))
            .collect();
        for (session, parent) in kids {
            match self.cdp.call_for(&session, "Page.getFrameTree", json!({}), self.patience(&session, 3)).await {
                Ok(tree) => {
                    self.given_up.borrow_mut().remove(&session);
                    walk(&tree["frameTree"], &session, Some(parent), &mut out);
                }
                Err(_) => self.silent.borrow_mut().push(session),
            }
        }
        // The main frame is pushed after its children; it must survive the limit.
        out.sort_by_key(|f| f.parent.is_some());
        out.truncate(MAX_FRAMES);
        Ok(out)
    }

    /// Finds which element of the parent document holds a frame.
    async fn owner(&self, f: &Frame) -> Option<(String, String, u32)> {
        let (session, frame) = f.parent.clone()?;
        let world = self.world(&session, &frame).await.ok()?;
        let owner = self.cdp.call(&session, "DOM.getFrameOwner", json!({ "frameId": f.id })).await.ok()?;
        let args = json!({ "backendNodeId": owner["backendNodeId"], "executionContextId": world.context });
        let node = self.cdp.call(&session, "DOM.resolveNode", args).await.ok()?;
        let args = json!({
            "objectId": node["object"]["objectId"],
            "functionDeclaration": "function () { return __atb.id(this); }",
            "returnByValue": true,
        });
        let r = self.cdp.call(&session, "Runtime.callFunctionOn", args).await.ok()?;
        Some((session, frame, r["result"]["value"].as_u64()? as u32))
    }

    pub async fn snapshot(&self) -> Result<Doc> {
        self.silent.borrow_mut().clear();
        let frames = self.frames().await?;
        let mut docs: HashMap<String, (Frame, World, Doc)> = HashMap::new();
        // A busy frame must not hold up the page around it.
        let read = |f: Frame| async move {
            let limit = Duration::from_secs(if f.parent.is_some() { self.patience(&f.session, 4) } else { 15 });
            let Ok(r) = tokio::time::timeout(limit, self.eval(&f.session, &f.id, "__atb.snap()")).await else {
                self.silent.borrow_mut().push(f.session);
                return Ok(None);
            };
            let (world, v) = r?;
            Ok::<_, anyhow::Error>(Some((f, world, serde_json::from_value::<Doc>(v)?)))
        };
        let main = frames.first().ok_or_else(|| anyhow!("the tab has no page"))?.id.clone();
        for r in join_all(frames.iter().cloned().map(read)).await {
            match r {
                Ok(Some((f, w, d))) => drop(docs.insert(f.id.clone(), (f, w, d))),
                Ok(None) => {}
                Err(e) if docs.is_empty() && frames.len() == 1 => return Err(e),
                Err(_) => {}
            }
        }
        let mut inside: HashMap<(String, u32), String> = HashMap::new();
        for f in frames.iter().filter(|f| f.parent.is_some() && docs.contains_key(&f.id)) {
            if let Some(o) = self.owner(f).await {
                inside.insert((o.1.clone(), o.2), f.id.clone());
                self.owners.borrow_mut().insert(f.id.clone(), o);
            }
        }
        let late = self.silent.borrow().iter().any(|s| !self.given_up.borrow().contains(s));
        let mut out = Doc { late, ..Doc::default() };
        let (_, _, top) = docs.get(&main).ok_or_else(|| anyhow!("the page could not be read"))?;
        (out.title, out.url) = (clean_line(&top.title), clean_line(&top.url));
        self.join(&main, &docs, &inside, (0, 0), &mut out);
        Ok(out)
    }

    fn join(
        &self,
        id: &str,
        docs: &HashMap<String, (Frame, World, Doc)>,
        inside: &HashMap<(String, u32), String>,
        (indent, quote): (u8, u8),
        out: &mut Doc,
    ) {
        let Some((frame, world, doc)) = docs.get(id) else { return };
        let number = |local: u32| self.number(frame, *world, local);
        out.truncated |= doc.truncated;
        for b in &doc.blocks {
            let mut b = b.clone();
            b.indent = b.indent.saturating_add(indent);
            b.quote = b.quote.saturating_add(quote);
            if b.kind == "frame" {
                match inside.get(&(id.to_string(), b.id)) {
                    Some(kid) if docs[kid].2.blocks.is_empty() => {}
                    Some(kid) => self.join(kid, docs, inside, (b.indent, b.quote), out),
                    None => {
                        let what = if b.mark.is_empty() { "embedded page" } else { &b.mark };
                        let spans = vec![Span {
                            text: format!("▣ {what} ({})", if out.late { "still loading" } else { "not readable" }),
                            id: number(b.id),
                            ..Span::default()
                        }];
                        out.blocks.push(Block { kind: "p".into(), mark: String::new(), id: 0, spans, ..b });
                    }
                }
                continue;
            }
            for s in b.spans.iter_mut().chain(b.rows.iter_mut().flatten().flat_map(|c| &mut c.spans)) {
                if s.id != 0 {
                    s.id = number(s.id);
                }
            }
            out.blocks.push(b);
        }
        // After the blocks, so that numbers follow the reading order.
        for (local, href) in &doc.links {
            out.links.insert(number(*local), clean_line(href));
        }
    }

    /// Numbers only ever go up, over all tabs, so one read from an earlier page can fail but never
    /// point at a different element.
    fn number(&self, f: &Frame, world: World, local: u32) -> u32 {
        *self.ids.borrow_mut().entry((world, local)).or_insert_with(|| {
            let n = NUMBERED.fetch_add(1, Ordering::Relaxed) + 1;
            let place = Place { session: f.session.clone(), frame: f.id.clone(), world, local };
            self.places.borrow_mut().insert(n, place);
            n
        })
    }

    fn place(&self, id: u32) -> Result<Place> {
        match self.places.borrow().get(&id) {
            Some(p) => Ok(p.clone()),
            None if (1..=NUMBERED.load(Ordering::Relaxed)).contains(&id) => {
                bail!("[e{id}] was on an earlier page or is in another tab; read the page again")
            }
            None => bail!("there is no [e{id}] on this page; read it again"),
        }
    }

    async fn on(&self, id: u32, call: impl Fn(u32) -> String) -> Result<(Place, Value)> {
        let p = self.place(id)?;
        let code = format!("__atb.of({}, {id}).{}", p.world.epoch, call(p.local));
        let (_, v) = self.eval(&p.session, &p.frame, &code).await?;
        Ok((p, v))
    }

    /// Waits for something the page has to handle. `None` means it opened a dialog, which holds
    /// the reply back until someone answers.
    async fn held<T>(&self, work: impl Future<Output = Result<T>>) -> Result<Option<T>> {
        tokio::pin!(work);
        loop {
            tokio::select! {
                r = &mut work => return r.map(Some),
                _ = sleep(Duration::from_millis(50)) => if self.dialog.borrow().is_some() { return Ok(None) },
            }
        }
    }

    async fn input(&self, session: &str, method: &str, params: Value) -> Result<()> {
        self.held(self.cdp.call(session, method, params)).await.map(drop)
    }

    pub async fn mouse(&self, x: f64, y: f64, clicks: u32) -> Result<()> {
        let _turn = self.take_turn().await?;
        self.press_mouse(x, y, clicks).await
    }

    async fn press_mouse(&self, x: f64, y: f64, clicks: u32) -> Result<()> {
        let at = json!({ "type": "mouseMoved", "x": x, "y": y, "button": "none" });
        self.input(&self.session, "Input.dispatchMouseEvent", at).await?;
        for n in 1..=clicks {
            for kind in ["mousePressed", "mouseReleased"] {
                let args = json!({ "type": kind, "x": x, "y": y, "button": "left", "clickCount": n });
                self.input(&self.session, "Input.dispatchMouseEvent", args).await?;
            }
        }
        Ok(())
    }

    pub async fn wheel(&self, x: f64, y: f64, dy: f64) -> Result<()> {
        let args = json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": dy });
        self.input(&self.session, "Input.dispatchMouseEvent", args).await
    }

    pub async fn click(&self, id: u32, clicks: u32) -> Result<()> {
        let _turn = self.take_turn().await?;
        let (place, mut at) = self.on(id, |n| format!("point({n})")).await?;
        if at["ok"] == true {
            if place.session != self.session {
                // Scrolling the outer document from inside a cross-site frame is not immediate.
                sleep(Duration::from_millis(80)).await;
                at = self.on(id, |n| format!("point({n})")).await?.1;
            }
            let (mut x, mut y) = (at["x"].as_f64().unwrap_or_default(), at["y"].as_f64().unwrap_or_default());
            let mut frame = place.frame.clone();
            loop {
                let Some((session, parent, local)) = self.owners.borrow().get(&frame).cloned() else { break };
                let (_, o) = self.eval(&session, &parent, &format!("__atb.offset({local})")).await?;
                x += o[0].as_f64().unwrap_or_default();
                y += o[1].as_f64().unwrap_or_default();
                frame = parent;
            }
            return self.press_mouse(x, y, clicks).await;
        }
        // Covered or drawn with no size of its own, such as a restyled checkbox.
        let args = json!({ "expression": format!("__atb.of({}, {id}).click({})", place.world.epoch, place.local), "contextId": place.world.context, "userGesture": true });
        self.input(&place.session, "Runtime.evaluate", args).await
    }

    /// What a text field holds, complete and unchanged.
    pub async fn value(&self, id: u32) -> Result<String> {
        let (_, v) = self.on(id, |n| format!("value({n})")).await?;
        Ok(v.as_str().unwrap_or_default().into())
    }

    /// Without a text the field keeps what it has and only gets the focus. False means the page
    /// opened a dialog before the text was in, which leaving the field before this one can do.
    pub async fn fill(&self, id: u32, text: Option<&str>, enter: bool) -> Result<bool> {
        let _turn = self.take_turn().await?;
        let value = Value::from(text).to_string();
        let Some((place, left)) = self.held(self.on(id, |n| format!("fill({n}, {value})"))).await? else { return Ok(false) };
        match (left.as_str(), text) {
            (Some("replace"), Some("")) => self.press_in(&place.session, "delete").await?,
            (Some("replace" | "add"), Some(t)) if !t.is_empty() => {
                self.input(&place.session, "Input.insertText", json!({ "text": t })).await?;
            }
            _ => {}
        }
        if enter {
            self.press_in(&place.session, "enter").await?;
        }
        Ok(true)
    }

    pub async fn press(&self, key: &str) -> Result<()> {
        let _turn = self.take_turn().await?;
        self.press_in(&self.session, key).await
    }

    async fn press_in(&self, session: &str, key: &str) -> Result<()> {
        for e in keys::events(key).ok_or_else(|| anyhow!("unknown key: {key}"))? {
            self.input(session, "Input.dispatchKeyEvent", e).await?;
        }
        Ok(())
    }

    pub async fn insert(&self, text: &str) -> Result<()> {
        let _turn = self.take_turn().await?;
        self.input(&self.session, "Input.insertText", json!({ "text": text })).await
    }

    /// The choices of a list, with the ones that are selected.
    pub async fn options(&self, id: u32) -> Result<Vec<(String, bool)>> {
        let (_, v) = self.on(id, |n| format!("options({n})")).await?;
        let list = v.as_array().into_iter().flatten();
        Ok(list.map(|o| (clean_line(o["x"].as_str().unwrap_or_default()), o["o"] == true)).collect())
    }

    /// Chooses by text: the whole text first, then a part of it. Nothing changes unless all fit.
    pub async fn choose(&self, id: u32, options: &[String]) -> Result<()> {
        let rows = self.options(id).await?;
        let mut wanted = Vec::new();
        for option in options {
            let want = clean_line(option).to_lowercase();
            let whole = rows.iter().position(|r| r.0.to_lowercase() == want);
            let part = || rows.iter().position(|r| !want.is_empty() && r.0.to_lowercase().contains(&want));
            let Some(at) = whole.or_else(part) else {
                let all: Vec<_> = rows.iter().take(200).map(|r| json!(r.0).to_string()).collect();
                bail!("there is no option {option:?}; choose from:\n  {}", all.join("\n  "));
            };
            wanted.push(at);
        }
        self.held(self.on(id, |n| format!("choose({n}, {wanted:?})"))).await.map(drop)
    }

    /// Gives any kind of field a value: text, an option, or true and false.
    /// False as for `fill`.
    pub async fn set(&self, id: u32, value: &str, enter: bool) -> Result<bool> {
        let (place, k) = self.on(id, |n| format!("kind({n})")).await?;
        match k["kind"].as_str() {
            Some("list") => self.choose(id, &[value.to_string()]).await?,
            Some(kind @ ("check" | "radio")) => {
                let want = match value.trim().to_lowercase().as_str() {
                    "true" | "on" | "yes" => true,
                    "false" | "off" | "no" if kind == "check" => false,
                    _ => bail!("use true{} here", if kind == "check" { " or false" } else { "" }),
                };
                if want != (k["on"] == true) {
                    self.click(id, 1).await?;
                }
            }
            _ => return self.fill(id, Some(value), enter).await,
        }
        let _turn = self.take_turn().await?;
        if enter {
            self.press_in(&place.session, "enter").await?;
        }
        Ok(true)
    }

    pub async fn pick(&self, id: u32, index: usize) -> Result<()> {
        self.held(self.on(id, |n| format!("pick({n}, {index})"))).await.map(drop)
    }

    pub async fn set_files(&self, session: &str, node: i64, files: &[String]) -> Result<()> {
        self.cdp.call(session, "DOM.setFileInputFiles", json!({ "files": files, "backendNodeId": node })).await.map(drop)
    }

    /// Scrolls the real page to its end, which is what makes many sites load more.
    pub async fn load_more(&self) -> Result<()> {
        self.eval(&self.session, &self.target, "__atb.end()").await.map(drop)
    }

    pub async fn go(&self, url: &str) -> Result<()> {
        self.loading.set(true);
        let r = self.cdp.call_for(&self.session, "Page.navigate", json!({ "url": url }), 40).await;
        match r {
            Ok(r) => match r["errorText"].as_str() {
                Some(_) if r["isDownload"] == true => {
                    self.loading.set(false);
                    Ok(())
                }
                Some(e) => {
                    self.loading.set(false);
                    bail!("could not open {}: {}", clean_line(url), clean_line(e))
                }
                None => Ok(()),
            },
            Err(e) => {
                self.loading.set(false);
                Err(e)
            }
        }
    }

    pub fn address(&self) -> String {
        clean_line(&self.url.borrow())
    }

    /// Tells one document of this tab from another; 0 before the first is read.
    pub fn document(&self) -> u32 {
        self.worlds.borrow().get(&(self.session.clone(), self.target.clone())).map_or(0, |w| w.epoch)
    }

    pub fn is_web(&self) -> bool {
        let u = self.url.borrow();
        url::is_web(&u) || u.is_empty() || *u == "about:blank" || u.starts_with("chrome-error:")
    }

    pub async fn history(&self, step: i64, only_web: bool) -> Result<()> {
        let h = self.cdp.call(&self.session, "Page.getNavigationHistory", json!({})).await?;
        let at = h["currentIndex"].as_i64().unwrap_or_default() + step;
        let entry = usize::try_from(at).ok().and_then(|i| h["entries"].get(i));
        let entry =
            entry.ok_or_else(|| anyhow!("{}", if step < 0 { "this is the first page" } else { "this is the last page" }))?;
        if only_web && !url::is_web(entry["url"].as_str().unwrap_or_default()) {
            bail!("agents can only open http and https pages");
        }
        self.cdp.call(&self.session, "Page.navigateToHistoryEntry", json!({ "entryId": entry["id"] })).await.map(drop)
    }

    pub async fn reload(&self) -> Result<()> {
        self.loading.set(true);
        self.cdp.call(&self.session, "Page.reload", json!({})).await.map(drop)
    }

    /// The visible part of the page, or all of it, as base64 PNG.
    pub async fn shot(&self, full: bool) -> Result<String> {
        let mut args = json!({ "format": "png", "optimizeForSpeed": true });
        if full {
            let m = self.cdp.call(&self.session, "Page.getLayoutMetrics", json!({})).await?;
            let side = |k: &str| m["cssContentSize"][k].as_f64().unwrap_or(1000.0).max(1.0);
            // Beyond this the picture is too large for a model to take in.
            let clip = json!({ "x": 0, "y": 0, "width": side("width"), "height": side("height").min(8000.0), "scale": 1 });
            args = json!({ "format": "png", "captureBeyondViewport": true, "clip": clip });
        }
        let r = self.cdp.call(&self.session, "Page.captureScreenshot", args).await?;
        Ok(r["data"].as_str().unwrap_or_default().to_string())
    }

    /// Waits for the page to finish loading and stop changing, for at most ten seconds.
    pub async fn settle(&self) {
        let start = Instant::now();
        sleep(Duration::from_millis(200)).await;
        while start.elapsed() < Duration::from_secs(10) && self.dialog.borrow().is_none() {
            if !self.loading.get() {
                // Changes are only reported once the script is in the new document.
                let _ = self.world(&self.session, &self.target).await;
                // The loading events alone are not enough: a late one can belong to the page before.
                if self.touched.get().elapsed() > Duration::from_millis(400)
                    && matches!(self.eval(&self.session, &self.target, "document.readyState").await, Ok((_, s)) if s == "complete")
                {
                    return;
                }
            }
            sleep(Duration::from_millis(50)).await;
        }
    }
}
