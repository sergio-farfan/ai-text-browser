// =============================================================================
//  Title        : atb shared connection
//  File         : src/hub.rs
//  Description  : The background process that holds the one approved connection
//                 to Chrome and keeps the tabs of each session apart.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.1
//  Created      : 2026-12-27
//  Updated      : 2027-01-01
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! The one connection to a Chrome that every atb on this machine shares.
//!
//! Chrome asks the person to allow each connection, so a small background process makes it once and
//! keeps it. Everyone else talks to that process over a socket only this user can open. Each client
//! has its own tabs and sees no other client's; only a person, with "atb watch", looks at another's.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Message, http::HeaderValue, protocol::WebSocketConfig};

use crate::cdp::{Cdp, Event};
use crate::chrome::{self, state_dir};
use crate::doc::clean_line;

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Chrome 162 gives this with an approved connection. Sent along with the next one, it saves the
/// person another click, until Chrome quits or 30 minutes after its last connection closed.
/// <https://github.com/chromium/chromium/commit/e79e8382b58236a86f68c2838015d38b973e51cd>, and
/// <https://github.com/chromium/chromium/commit/ef62e9cc3> for the 30 minutes.
const TOKEN: &str = "x-devtools-auth-token";
/// A tab can only be held this long by someone who types into it.
const LONGEST_TURN: Duration = Duration::from_secs(35);
/// How long to wait for a turn: longer than anyone can keep it.
pub const TURN_WAIT: u64 = 40;
/// How long a shared connection may take to end: atb's own Chrome gets 3 s to save its profile.
const LEAVING: Duration = Duration::from_secs(4);

/// Which Chrome: the person's, one in another folder, or a profile that belongs to atb.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Spec {
    pub own: Option<String>,
    pub headless: bool,
    pub dir: Option<PathBuf>,
}

impl Spec {
    fn key(&self) -> String {
        match (&self.own, &self.dir) {
            (Some(name), _) => format!("own-{name}"),
            (None, None) => "chrome".into(),
            (None, Some(dir)) => {
                // A socket path has to be short, so the folder is only told apart, not spelled out.
                let hash = dir
                    .as_os_str()
                    .as_encoded_bytes()
                    .iter()
                    .fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3));
                format!("chrome-{hash:016x}")
            }
        }
    }

    fn file(&self, kind: &str) -> PathBuf {
        file(&self.key(), kind)
    }
}

/// A file of the shared connection with this name, such as "chrome" or "own-work".
fn file(name: &str, kind: &str) -> PathBuf {
    state_dir().join(format!("hub-{name}.{kind}"))
}

/// Who asks for a connection, as the person sees it in "atb status".
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Who {
    /// A person may look at every client's tabs.
    pub person: bool,
    pub name: String,
    pub place: String,
}

impl Who {
    pub fn new(person: bool, name: &str) -> Who {
        let here = std::env::current_dir().unwrap_or_default().display().to_string();
        let home = std::env::var("HOME").unwrap_or_default();
        let short = here.strip_prefix(&home).filter(|_| !home.is_empty()).map(|r| format!("~{r}")).unwrap_or(here);
        // Herdr's name for the terminal, when there is one.
        let terminal = std::env::var("HC_TERMINAL_ID").map(|t| format!(" ({t})")).unwrap_or_default();
        Who { person, name: clean_line(name), place: clean_line(&(short + &terminal)) }
    }
}

#[derive(Serialize, Deserialize)]
enum Hello {
    Join { version: String, who: Who },
    Status,
    Stop,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct Session {
    pub id: u64,
    pub who: Who,
    pub tabs: Vec<String>,
    pub front: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Default)]
#[serde(default)]
pub struct Reply {
    pub error: String,
    pub connected: bool,
    pub sessions: Vec<Session>,
}

// ---- The side of a client

/// Joins the shared connection, starting it when nobody has. Waits as long as the person takes to
/// click Allow.
pub async fn join(spec: &Spec, who: Who, events: UnboundedSender<Event>) -> Result<Cdp> {
    chrome::private_dir(&state_dir())?;
    enter(reach(spec).await?, who, events).await
}

/// Joins a connection that is already there.
pub async fn join_named(name: &str, who: Who, events: UnboundedSender<Event>) -> Result<Cdp> {
    let stream = UnixStream::connect(file(name, "sock")).await?;
    enter(stream, who, events).await
}

async fn enter(mut stream: UnixStream, who: Who, events: UnboundedSender<Event>) -> Result<Cdp> {
    say(&mut stream, &Hello::Join { version: VERSION.into(), who }).await?;
    let mut reader = BufReader::new(stream);
    let reply = hear(&mut reader).await?;
    if !reply.error.is_empty() {
        bail!("{}", reply.error);
    }
    Ok(Cdp::over(reader, events))
}

async fn reach(spec: &Spec) -> Result<UnixStream> {
    let socket = spec.file("sock");
    for attempt in 0..200 {
        if let Ok(s) = UnixStream::connect(&socket).await {
            return Ok(s);
        }
        if attempt == 0 && spec.own.is_none() {
            let dir = spec.dir.clone().unwrap_or_else(chrome::default_dir);
            if chrome::live_endpoint(&dir).await.is_none() {
                bail!("{}", chrome::HOW_TO_ENABLE);
            }
        }
        // Again from time to time: the one before may have been about to leave.
        if attempt % 40 == 0 {
            start(spec)?;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    bail!("the shared connection to Chrome did not start; see {}", spec.file("log").display())
}

fn start(spec: &Spec) -> Result<()> {
    let log = OpenOptions::new().create(true).append(true).mode(0o600).open(spec.file("log"))?;
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.arg("hub").arg(serde_json::to_string(spec)?).current_dir("/").stdin(Stdio::null()).stdout(Stdio::null()).stderr(log);
    // SAFETY: setsid is safe to call between fork and exec. In a session of its own, the shared
    // connection outlives the terminal or the agent that happened to need it first.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        })
    };
    cmd.spawn().context("cannot start the shared connection")?;
    Ok(())
}

async fn say(stream: &mut UnixStream, hello: &Hello) -> Result<()> {
    Ok(stream.write_all((serde_json::to_string(hello)? + "\n").as_bytes()).await?)
}

async fn hear(reader: &mut BufReader<UnixStream>) -> Result<Reply> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    if line.is_empty() {
        bail!("the shared connection to Chrome ended");
    }
    Ok(serde_json::from_str(&line)?)
}

/// The names of the shared connections that left a file of one of these kinds.
fn names(kinds: &[&str]) -> Result<BTreeSet<String>> {
    let dir = state_dir();
    let cannot = || format!("cannot read {}", dir.display());
    let files = match fs::read_dir(&dir) {
        // Nobody has used atb yet.
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
        files => files.with_context(cannot)?,
    };
    let mut names = BTreeSet::new();
    for f in files {
        let file = f.with_context(cannot)?.file_name().to_string_lossy().into_owned();
        if let Some((name, kind)) = file.strip_prefix("hub-").and_then(|n| n.rsplit_once('.'))
            && kinds.contains(&kind)
        {
            names.insert(name.to_string());
        }
    }
    Ok(names)
}

/// Asks one shared connection. `None` when nobody is there: after a crash the socket stays behind.
async fn ask(name: &str, hello: &Hello) -> Result<Option<Reply>> {
    let asked = async {
        let mut stream = match UnixStream::connect(file(name, "sock")).await {
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => return Ok(None),
            stream => stream?,
        };
        say(&mut stream, hello).await?;
        hear(&mut BufReader::new(stream)).await.map(Some)
    };
    tokio::time::timeout(Duration::from_secs(6), asked).await.map_err(|_| anyhow!("it does not answer"))?
}

/// What every shared connection answered, by name, and the names of those that did not.
#[derive(Default)]
pub struct Everyone {
    pub replies: BTreeMap<String, Reply>,
    pub silent: Vec<String>,
}

pub async fn status() -> Result<Everyone> {
    let mut all = Everyone::default();
    for name in names(&["sock"])? {
        match ask(&name, &Hello::Status).await {
            Ok(Some(r)) => drop(all.replies.insert(name, r)),
            Ok(None) => {}
            Err(_) => all.silent.push(name),
        }
    }
    Ok(all)
}

#[derive(Default)]
pub struct Stopped {
    /// A shared connection was there, and is gone.
    pub ended: bool,
    /// An approval was deleted.
    pub forgotten: bool,
    /// What may still be connected or remembered, by name, and why.
    pub failed: Vec<(String, anyhow::Error)>,
}

pub async fn stop() -> Result<Stopped> {
    let names = names(&["sock", "token", "lock"])?;
    // All at once: while a stuck one is waited for, the approvals of the others are gone already.
    let ends = futures_util::future::join_all(names.iter().map(|name| end(name))).await;
    let mut all = Stopped::default();
    for (name, end) in names.into_iter().zip(ends) {
        match end {
            Ok((ended, forgotten)) => {
                all.ended |= ended;
                all.forgotten |= forgotten;
            }
            Err(e) => all.failed.push((name, e)),
        }
    }
    Ok(all)
}

/// Deletes an approval; false when there is none.
fn forget(name: &str) -> Result<bool> {
    let token = file(name, "token");
    match fs::remove_file(&token) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow!("cannot delete {}: {e}", token.display())),
    }
}

/// Ends one shared connection and deletes its approval; tells whether each was there. To have its
/// lock is the proof that it is gone.
async fn end(name: &str) -> Result<(bool, bool)> {
    let mut forgotten = false;
    let mut there = false;
    let mut trouble = None;
    let mut lock = None;
    // Twice, because a session may have started it again before the lock was free.
    for _ in 0..2 {
        drop(lock.take());
        // Before it ends: a session that comes back in that moment must not find the approval.
        forgotten |= forget(name).unwrap_or(false);
        let answer = ask(name, &Hello::Stop).await;
        there |= matches!(answer, Ok(Some(_)));
        lock = take_lock(&file(name, "lock")).await?;
        match (answer, &lock) {
            (Ok(_), Some(_)) => {
                trouble = None;
                break;
            }
            (Ok(_), None) => trouble = Some(anyhow!("it is still running")),
            // It hung up. Asking again shows whether that was because it left.
            (Err(e), Some(_)) => trouble = Some(e),
            (Err(e), None) => {
                trouble = Some(e);
                break;
            }
        }
    }
    // Once more, because the person may have clicked Allow while it was ending.
    match (trouble, forget(name)) {
        (None, more) => Ok((there, more? || forgotten)),
        (Some(e), Ok(_)) => Err(e),
        (Some(e), Err(f)) => Err(anyhow!("{e:#}; {f:#}")),
    }
}

/// `None` when the shared connection keeps it for longer than it needs to end.
async fn take_lock(path: &Path) -> Result<Option<File>> {
    let cannot = || format!("cannot lock {}", path.display());
    let lock = File::create(path).with_context(cannot)?;
    let end = Instant::now() + LEAVING;
    loop {
        match lock.try_lock() {
            Ok(()) => return Ok(Some(lock)),
            Err(TryLockError::WouldBlock) if Instant::now() > end => return Ok(None),
            Err(TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(20)).await,
            Err(TryLockError::Error(e)) => return Err(e).with_context(cannot),
        }
    }
}

// ---- The shared connection

enum In {
    Hello(u64, Hello, UnboundedSender<String>),
    Line(u64, String),
    Left(u64),
}

struct Client {
    who: Who,
    out: UnboundedSender<String>,
    front: Option<String>,
}

struct Tab {
    owner: u64,
    /// Closed with its owner. A tab opened for the person to see stays.
    hidden: bool,
}

/// What to do with an answer from Chrome.
enum Then {
    Pass,
    Created { hidden: bool },
    Attached,
    Listed,
    Drop,
}

struct Turn {
    client: u64,
    id: u64,
    since: Instant,
}

#[derive(Default)]
struct Hub {
    clients: BTreeMap<u64, Client>,
    chrome: Option<UnboundedSender<String>>,
    next: u64,
    waiting: HashMap<u64, (u64, u64, Then)>,
    tabs: BTreeMap<String, Tab>,
    /// Which client a session on a tab, or on a frame in it, belongs to.
    sessions: HashMap<String, u64>,
    /// Who started a download. Downloads of the person's own tabs have no entry and are nobody's.
    downloads: HashMap<String, BTreeSet<u64>>,
    unclaimed: VecDeque<(String, String)>,
    /// Who types into a tab, and who waits for it.
    turns: HashMap<String, VecDeque<Turn>>,
}

fn answer(id: u64, result: Value) -> String {
    json!({ "id": id, "result": result }).to_string()
}

fn refuse(id: u64, why: &str) -> String {
    json!({ "id": id, "error": { "message": why } }).to_string()
}

impl Hub {
    fn tell(&self, client: u64, line: String) {
        if let Some(c) = self.clients.get(&client) {
            let _ = c.out.send(line);
        }
    }

    fn ask_chrome(&mut self, client: u64, id: u64, then: Then, mut m: Value) {
        self.next += 1;
        self.waiting.insert(self.next, (client, id, then));
        m["id"] = self.next.into();
        if let Some(c) = &self.chrome {
            let _ = c.send(m.to_string());
        }
    }

    fn sessions(&self) -> Vec<Session> {
        let of = |id: u64| self.tabs.iter().filter(|(_, t)| t.owner == id && t.hidden).map(|(k, _)| k.clone()).collect();
        let shown = self.clients.iter().filter(|(_, c)| !c.who.name.is_empty());
        shown.map(|(id, c)| Session { id: *id, who: c.who.clone(), tabs: of(*id), front: c.front.clone() }).collect()
    }

    fn on_client(&mut self, client: u64, line: &str) {
        let Ok(m) = serde_json::from_str::<Value>(line) else { return };
        let id = m["id"].as_u64().unwrap_or_default();
        let method = m["method"].as_str().unwrap_or_default().to_string();
        let param = |k: &str| m["params"][k].as_str().unwrap_or_default().to_string();
        let person = self.clients.get(&client).is_some_and(|c| c.who.person);

        if let Some(session) = m["sessionId"].as_str() {
            let own = self.sessions.get(session) == Some(&client);
            // From inside a tab, these would reach outside it.
            let outside = (method.starts_with("Target.") && method != "Target.setAutoAttach") || method.starts_with("Browser.");
            if own && !outside {
                self.ask_chrome(client, id, Then::Pass, m);
            } else {
                self.tell(client, refuse(id, "that tab belongs to another session"));
            }
            return;
        }
        let target = param("targetId");
        let mine = self.tabs.get(&target).is_some_and(|t| t.owner == client);
        let then = match method.as_str() {
            "Target.createTarget" => {
                let hidden = m["params"]["hidden"] == true || m["params"]["background"] == true;
                Then::Created { hidden }
            }
            "Target.attachToTarget" if mine || person => Then::Attached,
            "Target.closeTarget" if mine => Then::Pass,
            "Target.detachFromTarget" if self.sessions.get(&param("sessionId")) == Some(&client) => Then::Pass,
            "Target.getTargets" => Then::Listed,
            "Browser.getVersion" => Then::Pass,
            "Hub.front" if mine => {
                if let Some(c) = self.clients.get_mut(&client) {
                    c.front = Some(target.clone());
                }
                let news = json!({ "method": "Hub.front", "params": { "session": client, "targetId": target } }).to_string();
                for (k, _) in self.clients.iter().filter(|(k, c)| c.who.person && **k != client) {
                    self.tell(*k, news.clone());
                }
                return self.tell(client, answer(id, json!({})));
            }
            "Hub.lock" if mine || person => {
                let line = self.turns.entry(target).or_default();
                line.push_back(Turn { client, id, since: Instant::now() });
                if line.len() == 1 {
                    self.tell(client, answer(id, json!({})));
                }
                return;
            }
            "Hub.unlock" => {
                self.end_turn(&target, client);
                return;
            }
            _ => return self.tell(client, refuse(id, "that is not possible from here")),
        };
        self.ask_chrome(client, id, then, m);
    }

    /// Gives a tab to the next in line, if this client had it.
    fn end_turn(&mut self, target: &str, client: u64) {
        let Some(line) = self.turns.get_mut(target) else { return };
        if line.front().is_some_and(|t| t.client == client) {
            line.pop_front();
            self.next_turn(target);
        } else if let Some(i) = line.iter().position(|t| t.client == client) {
            // It gave up waiting.
            line.remove(i);
        }
    }

    fn next_turn(&mut self, target: &str) {
        let next = self.turns.get_mut(target).and_then(|l| l.front_mut()).map(|t| {
            t.since = Instant::now();
            (t.client, t.id)
        });
        match next {
            Some((client, id)) => self.tell(client, answer(id, json!({}))),
            None => drop(self.turns.remove(target)),
        }
    }

    fn on_tick(&mut self) {
        let late = |l: &VecDeque<Turn>| l.front().is_some_and(|t| t.since.elapsed() > LONGEST_TURN);
        let stuck: Vec<_> = self.turns.iter().filter(|(_, l)| late(l)).map(|(k, _)| k.clone()).collect();
        for target in stuck {
            self.turns.get_mut(&target).and_then(VecDeque::pop_front);
            self.next_turn(&target);
        }
    }

    fn on_chrome(&mut self, text: String) {
        let (text, mut m) = match serde_json::from_str::<Value>(&text) {
            Ok(m) => (text, m),
            Err(_) => {
                let text = mend(&text);
                let Ok(m) = serde_json::from_str(&text) else { return };
                (text, m)
            }
        };
        if let Some(id) = m["id"].as_u64() {
            let Some((client, theirs, then)) = self.waiting.remove(&id) else { return };
            self.answered(client, then, &mut m);
            m["id"] = theirs.into();
            return self.tell(client, m.to_string());
        }
        let method = m["method"].as_str().unwrap_or_default();
        let param = |k: &str| m["params"][k].as_str().unwrap_or_default().to_string();
        if let Some(session) = m["sessionId"].as_str() {
            let Some(&client) = self.sessions.get(session) else { return };
            match method {
                "Target.attachedToTarget" => drop(self.sessions.insert(param("sessionId"), client)),
                "Target.detachedFromTarget" => drop(self.sessions.remove(&param("sessionId"))),
                "Page.downloadWillBegin" => self.claim(param("guid"), client),
                _ => {}
            }
            return self.tell(client, text);
        }
        match method {
            "Target.detachedFromTarget" => {
                if let Some(client) = self.sessions.remove(&param("sessionId")) {
                    self.tell(client, text);
                }
            }
            "Target.targetDestroyed" => {
                self.tabs.remove(&param("targetId"));
                self.turns.remove(&param("targetId"));
            }
            "Browser.downloadWillBegin" | "Browser.downloadProgress" => {
                let guid = param("guid");
                let over = matches!(m["params"]["state"].as_str(), Some("completed" | "canceled"));
                match self.downloads.get(&guid) {
                    Some(clients) => {
                        clients.iter().for_each(|c| self.tell(*c, text.clone()));
                        if over {
                            self.downloads.remove(&guid);
                        }
                    }
                    // The tab that started it may tell so a moment later.
                    None => {
                        self.unclaimed.push_back((guid, text));
                        if self.unclaimed.len() > 200 {
                            self.unclaimed.pop_front();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn claim(&mut self, guid: String, client: u64) {
        let (now, later): (VecDeque<_>, _) = std::mem::take(&mut self.unclaimed).into_iter().partition(|(g, _)| *g == guid);
        self.unclaimed = later;
        now.into_iter().for_each(|(_, text)| self.tell(client, text));
        self.downloads.entry(guid).or_default().insert(client);
    }

    fn answered(&mut self, client: u64, then: Then, m: &mut Value) {
        let here = self.clients.contains_key(&client);
        let result = &mut m["result"];
        match then {
            Then::Pass | Then::Drop => {}
            Then::Created { hidden } => {
                let Some(target) = result["targetId"].as_str().map(String::from) else { return };
                self.tabs.insert(target.clone(), Tab { owner: client, hidden });
                if !here && hidden {
                    self.close(target);
                }
            }
            Then::Attached => {
                let Some(session) = result["sessionId"].as_str().map(String::from) else { return };
                if here {
                    self.sessions.insert(session, client);
                } else {
                    self.detach(session);
                }
            }
            Then::Listed => {
                let person = self.clients.get(&client).is_some_and(|c| c.who.person);
                let Some(list) = result["targetInfos"].as_array_mut() else { return };
                list.retain(|t| {
                    person || self.tabs.get(t["targetId"].as_str().unwrap_or_default()).is_some_and(|t| t.owner == client)
                });
                for t in list {
                    let owner = self.tabs.get(t["targetId"].as_str().unwrap_or_default()).filter(|t| t.hidden).map(|t| t.owner);
                    if let Some(c) = owner.filter(|o| *o != client).and_then(|o| self.clients.get(&o)) {
                        t["atbSession"] = format!("{} {}", c.who.name, c.who.place).into();
                    }
                }
            }
        }
    }

    fn close(&mut self, target: String) {
        self.tabs.remove(&target);
        self.ask_chrome(0, 0, Then::Drop, json!({ "method": "Target.closeTarget", "params": { "targetId": target } }));
    }

    fn detach(&mut self, session: String) {
        self.ask_chrome(0, 0, Then::Drop, json!({ "method": "Target.detachFromTarget", "params": { "sessionId": session } }));
    }

    fn left(&mut self, client: u64) {
        self.clients.remove(&client);
        // Those for a new tab still matter: it has to be closed.
        self.waiting.retain(|_, (c, _, then)| *c != client || !matches!(then, Then::Pass | Then::Listed));
        let tabs: Vec<_> = self.tabs.iter().filter(|(_, t)| t.owner == client).map(|(k, t)| (k.clone(), t.hidden)).collect();
        for (target, hidden) in tabs {
            self.tabs.remove(&target);
            if hidden {
                self.close(target);
            }
        }
        let sessions: Vec<_> = self.sessions.iter().filter(|(_, c)| **c == client).map(|(s, _)| s.clone()).collect();
        for s in sessions {
            self.sessions.remove(&s);
            self.detach(s);
        }
        self.downloads.retain(|_, c| {
            c.remove(&client);
            !c.is_empty()
        });
        let lines: Vec<_> = self.turns.keys().cloned().collect();
        for target in lines {
            let line = self.turns.get_mut(&target).unwrap();
            let had = line.front().is_some_and(|t| t.client == client);
            line.retain(|t| t.client != client);
            if had {
                self.next_turn(&target);
            }
        }
    }
}

/// JavaScript strings may hold half of a surrogate pair. Chrome passes it on as an escape that is
/// not valid JSON, and without this one such character would lose the whole message.
fn mend(json: &str) -> String {
    let b = json.as_bytes();
    let unit = |i: usize| {
        let hex = b.get(i..i + 6).filter(|h| h.starts_with(b"\\u"))?;
        u16::from_str_radix(std::str::from_utf8(&hex[2..]).ok()?, 16).ok()
    };
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let n = match unit(i) {
            Some(0xd800..=0xdbff) if matches!(unit(i + 6), Some(0xdc00..=0xdfff)) => 12,
            Some(0xd800..=0xdfff) => {
                out.extend_from_slice(b"\\ufffd");
                i += 6;
                continue;
            }
            Some(_) => 6,
            None if b[i] == b'\\' => 2.min(b.len() - i),
            None => 1,
        };
        out.extend_from_slice(&b[i..i + n]);
        i += n;
    }
    String::from_utf8(out).unwrap_or_default()
}

struct Chrome {
    to: UnboundedSender<String>,
    from: UnboundedReceiver<String>,
    own: Option<chrome::Own>,
}

async fn connect(spec: Spec) -> Result<Chrome> {
    let (url, own) = match &spec.own {
        Some(name) => chrome::launch(name, spec.headless).await?,
        None => {
            let dir = spec.dir.clone().unwrap_or_else(chrome::default_dir);
            (chrome::live_endpoint(&dir).await.ok_or_else(|| anyhow!("{}", chrome::HOW_TO_ENABLE))?, None)
        }
    };
    let token = spec.file("token");
    let mut request = url.into_client_request()?;
    if let Some(t) = fs::read_to_string(&token).ok().and_then(|t| HeaderValue::from_str(t.trim()).ok()) {
        request.headers_mut().insert(TOKEN, t);
    }
    // Full-page screenshots pass the default 16 MiB frame limit.
    let config = WebSocketConfig::default().max_message_size(None).max_frame_size(None);
    let (ws, response) = tokio_tungstenite::connect_async_with_config(request, Some(config), true)
        .await
        .context("Chrome did not allow the connection. Have a Chrome window open, try again, and click Allow")?;
    if let Some(t) = response.headers().get(TOKEN) {
        let _ = fs::remove_file(&token);
        OpenOptions::new().create_new(true).write(true).mode(0o600).open(&token)?.write_all(t.as_bytes())?;
    }
    let (mut sink, mut stream) = ws.split();
    let (to, mut outgoing) = mpsc::unbounded_channel::<String>();
    let (incoming, from) = mpsc::unbounded_channel();
    tokio::task::spawn_local(async move {
        while let Some(m) = outgoing.recv().await {
            if sink.send(Message::text(m)).await.is_err() {
                break;
            }
        }
    });
    tokio::task::spawn_local(async move {
        while let Some(Ok(m)) = stream.next().await {
            if let Message::Text(t) = m
                && incoming.send(t.to_string()).is_err()
            {
                break;
            }
        }
    });
    Ok(Chrome { to, from, own })
}

fn accept(listener: UnixListener, tx: UnboundedSender<In>) {
    tokio::task::spawn_local(async move {
        let next = RefCell::new(0);
        while let Ok((stream, _)) = listener.accept().await {
            let id = next.replace_with(|n| *n + 1) + 1;
            let tx = tx.clone();
            tokio::task::spawn_local(async move {
                let (r, mut w) = stream.into_split();
                let mut lines = BufReader::new(r).lines();
                let Ok(Some(first)) = lines.next_line().await else { return };
                let Ok(hello) = serde_json::from_str(&first) else { return };
                let (out, mut outgoing) = mpsc::unbounded_channel::<String>();
                let _ = tx.send(In::Hello(id, hello, out));
                tokio::task::spawn_local(async move {
                    while let Some(m) = outgoing.recv().await {
                        if w.write_all((m + "\n").as_bytes()).await.is_err() {
                            break;
                        }
                    }
                });
                while let Ok(Some(l)) = lines.next_line().await {
                    let _ = tx.send(In::Line(id, l));
                }
                let _ = tx.send(In::Left(id));
            });
        }
    });
}

/// Runs the shared connection. For the person's Chrome it lasts until Chrome quits or "atb stop";
/// a profile of atb's own is closed when nobody uses it any more.
pub async fn serve(spec: Spec, mut stop: std::pin::Pin<Box<dyn Future<Output = ()>>>) -> Result<()> {
    chrome::private_dir(&state_dir())?;
    let lock = File::create(spec.file("lock"))?;
    if lock.try_lock().is_err() {
        // Someone else was a moment faster.
        return Ok(());
    }
    let socket = spec.file("sock");
    let _ = fs::remove_file(&socket);
    let listener = crate::ctl::bind_private(&socket)?;
    let (tx, mut rx) = mpsc::unbounded_channel();
    accept(listener, tx);

    // Only now that it is sure to be this process that writes to it.
    let _ = OpenOptions::new().write(true).truncate(true).open(spec.file("log"));

    // Chrome is asked when the first client is here: only then is someone told how it went.
    let mut dial: Option<tokio::task::JoinHandle<Result<Chrome>>> = None;
    let mut dialed = false;
    let mut hub = Hub::default();
    let mut from: Option<UnboundedReceiver<String>> = None;
    let mut own = None;
    let mut alone = Instant::now() + Duration::from_secs(10);
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    let mut ending: Vec<UnboundedSender<String>> = Vec::new();
    loop {
        tokio::select! {
            Some(m) = rx.recv() => match m {
                In::Hello(id, Hello::Join { version, who }, out) => {
                    if version != VERSION {
                        let error = format!("another version of atb ({VERSION}) holds the connection to Chrome; run: atb stop");
                        let _ = out.send(serde_json::to_string(&Reply { error, ..Reply::default() })?);
                        continue;
                    }
                    if from.is_some() {
                        let _ = out.send(serde_json::to_string(&Reply { connected: true, ..Reply::default() })?);
                    }
                    hub.clients.insert(id, Client { who, out, front: None });
                    dial.get_or_insert_with(|| tokio::task::spawn_local(connect(spec.clone())));
                }
                In::Hello(_, Hello::Status, out) => {
                    let reply = Reply { connected: from.is_some(), sessions: hub.sessions(), ..Reply::default() };
                    let _ = out.send(serde_json::to_string(&reply)?);
                }
                In::Hello(_, Hello::Stop, out) => {
                    ending.push(out);
                    break;
                }
                In::Line(id, line) => hub.on_client(id, &line),
                In::Left(id) if hub.clients.contains_key(&id) => {
                    hub.left(id);
                    alone = Instant::now() + Duration::from_secs(if from.is_some() { 2 } else { 0 });
                }
                In::Left(_) => {}
            },
            linked = async { match &mut dial { Some(d) => d.await, None => std::future::pending().await } }, if !dialed => {
                dialed = true;
                match linked.map_err(anyhow::Error::from).and_then(|l| l) {
                Ok(c) => {
                    hub.chrome = Some(c.to);
                    from = Some(c.from);
                    own = c.own;
                    hub.ask_chrome(0, 0, Then::Drop, json!({ "method": "Browser.setDownloadBehavior", "params": { "behavior": "default", "eventsEnabled": true } }));
                    hub.ask_chrome(0, 0, Then::Drop, json!({ "method": "Target.setDiscoverTargets", "params": { "discover": true } }));
                    for c in hub.clients.values() {
                        let _ = c.out.send(serde_json::to_string(&Reply { connected: true, ..Reply::default() })?);
                    }
                }
                Err(e) => {
                    let reply = serde_json::to_string(&Reply { error: format!("{e:#}"), ..Reply::default() })?;
                    for c in hub.clients.values() {
                        let _ = c.out.send(reply.clone());
                    }
                    break;
                }
            }
            },
            m = async { match &mut from { Some(f) => f.recv().await, None => std::future::pending().await } } => match m {
                Some(text) => hub.on_chrome(text),
                None => break,
            },
            _ = tick.tick() => hub.on_tick(),
            () = &mut stop => break,
        }
        // Before the person has answered, nobody waiting means there is nothing to ask for.
        let leaves = spec.own.is_some() || from.is_none();
        if leaves && hub.clients.is_empty() && Instant::now() >= alone {
            break;
        }
    }
    let _ = fs::remove_file(&socket);
    if let Some(dial) = dial.filter(|_| !dialed) {
        // Waited for, so that a Chrome that is still starting is stopped too.
        dial.abort();
        if let Ok(Ok(c)) = dial.await {
            own = c.own;
        }
    }
    let hidden: Vec<_> = hub.tabs.iter().filter(|(_, t)| t.hidden).map(|(k, _)| k.clone()).collect();
    hidden.into_iter().for_each(|t| hub.close(t));
    // Also one that an earlier shared connection started and could not close any more.
    if let Some(to) = hub.chrome.as_ref().filter(|_| spec.own.is_some()) {
        let _ = to.send(json!({ "id": 0, "method": "Browser.close" }).to_string());
    }
    if let Some(o) = &mut own {
        o.closing = hub.chrome.is_some();
    }
    // Lets the last messages out before everything is dropped.
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(own);
    for out in ending {
        let _ = out.send(serde_json::to_string(&Reply::default())?);
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(lock);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_characters() {
        // (JSON as Chrome sends it, the string it should mean)
        for (json, want) in [
            (r#""a\ud83d b""#, "a\u{fffd} b"),
            (r#""a\udc4d""#, "a\u{fffd}"),
            (r#""\ud83d\ud83d\udc4d""#, "\u{fffd}\u{1f44d}"),
            (r#""\ud83d\udc4d ok""#, "\u{1f44d} ok"),
            (r#""back\\ud83d slash""#, "back\\ud83d slash"),
            (r#""caf\u00e9 日本""#, "café 日本"),
        ] {
            assert_eq!(serde_json::from_str::<String>(&mend(json)).unwrap(), want, "{json}");
        }
    }

    /// A hub with an agent (1), another agent (2) and a person (3); the first has tab T1 on S1.
    struct Bench {
        hub: Hub,
        out: HashMap<u64, UnboundedReceiver<String>>,
        chrome: UnboundedReceiver<String>,
    }

    impl Bench {
        fn new() -> Bench {
            let (to, chrome) = mpsc::unbounded_channel();
            let mut b = Bench { hub: Hub { chrome: Some(to), ..Hub::default() }, out: HashMap::new(), chrome };
            for (id, person) in [(1, false), (2, false), (3, true)] {
                let (out, rx) = mpsc::unbounded_channel();
                let who = Who { person, name: format!("client {id}"), place: "~/x".into() };
                b.hub.clients.insert(id, Client { who, out, front: None });
                b.out.insert(id, rx);
            }
            b.ask(1, json!({ "id": 7, "method": "Target.createTarget", "params": { "url": "about:blank", "hidden": true } }));
            b.reply(json!({ "targetId": "T1" }));
            b.ask(1, json!({ "id": 8, "method": "Target.attachToTarget", "params": { "targetId": "T1", "flatten": true } }));
            b.reply(json!({ "sessionId": "S1" }));
            b.heard(1);
            b
        }

        fn ask(&mut self, client: u64, m: Value) {
            self.hub.on_client(client, &m.to_string());
        }

        /// What reached Chrome, and an answer to the last of it.
        fn reply(&mut self, result: Value) {
            let m: Value = serde_json::from_str(&self.chrome.try_recv().expect("nothing reached Chrome")).unwrap();
            self.hub.on_chrome(json!({ "id": m["id"], "result": result }).to_string());
        }

        fn heard(&mut self, client: u64) -> Vec<Value> {
            let rx = self.out.get_mut(&client).unwrap();
            std::iter::from_fn(|| rx.try_recv().ok()).map(|l| serde_json::from_str(&l).unwrap()).collect()
        }

        fn reached(&mut self) -> Vec<Value> {
            std::iter::from_fn(|| self.chrome.try_recv().ok()).map(|l| serde_json::from_str(&l).unwrap()).collect()
        }
    }

    #[test]
    fn an_agent_cannot_reach_another_agents_tab() {
        let mut b = Bench::new();
        for m in [
            json!({ "id": 1, "method": "Target.attachToTarget", "params": { "targetId": "T1", "flatten": true } }),
            json!({ "id": 2, "method": "Target.closeTarget", "params": { "targetId": "T1" } }),
            json!({ "id": 3, "method": "Target.detachFromTarget", "params": { "sessionId": "S1" } }),
            json!({ "id": 4, "method": "Runtime.evaluate", "sessionId": "S1", "params": { "expression": "1" } }),
            json!({ "id": 5, "method": "Hub.front", "params": { "targetId": "T1" } }),
            json!({ "id": 6, "method": "Browser.close" }),
            json!({ "id": 7, "method": "Storage.getCookies" }),
        ] {
            let id = m["id"].clone();
            b.ask(2, m.clone());
            assert!(b.reached().is_empty(), "{m}");
            let heard = b.heard(2);
            assert!(heard.len() == 1 && heard[0]["id"] == id && heard[0]["error"].is_object(), "{m}: {heard:?}");
        }
        // Nor from inside its own tab, and its owner can do all that to it.
        b.ask(1, json!({ "id": 8, "method": "Target.getTargets", "sessionId": "S1" }));
        b.ask(1, json!({ "id": 9, "method": "Runtime.evaluate", "sessionId": "S1" }));
        b.ask(1, json!({ "id": 10, "method": "Target.closeTarget", "params": { "targetId": "T1" } }));
        let methods: Vec<_> = b.reached().iter().map(|m| m["method"].as_str().unwrap().to_string()).collect();
        assert_eq!(methods, ["Runtime.evaluate", "Target.closeTarget"]);
    }

    #[test]
    fn answers_events_and_lists_go_to_their_owner() {
        let mut b = Bench::new();
        // Both use the same id for their own request.
        b.ask(2, json!({ "id": 7, "method": "Target.getTargets" }));
        let infos =
            json!({ "targetInfos": [{ "targetId": "T1", "title": "private" }, { "targetId": "X", "title": "the person's" }] });
        b.reply(infos.clone());
        assert_eq!(b.heard(2), [json!({ "id": 7, "result": { "targetInfos": [] } })]);
        assert!(b.heard(1).is_empty());
        b.ask(3, json!({ "id": 1, "method": "Target.getTargets" }));
        b.reply(infos);
        let list = b.heard(3)[0]["result"]["targetInfos"].clone();
        assert_eq!((&list[0]["atbSession"], &list[1]["atbSession"]), (&json!("client 1 ~/x"), &Value::Null));

        b.hub.on_chrome(json!({ "method": "Page.loadEventFired", "sessionId": "S1", "params": {} }).to_string());
        // A frame of another site has a session of its own, which belongs to the same client.
        b.hub.on_chrome(
            json!({ "method": "Target.attachedToTarget", "sessionId": "S1", "params": { "sessionId": "S1f" } }).to_string(),
        );
        b.hub.on_chrome(json!({ "method": "Page.frameNavigated", "sessionId": "S1f", "params": {} }).to_string());
        assert_eq!((b.heard(1).len(), b.heard(2).len(), b.heard(3).len()), (3, 0, 0));
    }

    #[test]
    fn downloads_are_told_only_to_who_started_them() {
        let mut b = Bench::new();
        let event = |method: &str, guid: &str| json!({ "method": method, "params": { "guid": guid } }).to_string();
        // One of the person's own tabs, then one of agent 1, told in either order.
        b.hub.on_chrome(event("Browser.downloadWillBegin", "person"));
        b.hub.on_chrome(event("Browser.downloadWillBegin", "g1"));
        b.hub.on_chrome(json!({ "method": "Page.downloadWillBegin", "sessionId": "S1", "params": { "guid": "g1" } }).to_string());
        b.hub.on_chrome(event("Browser.downloadProgress", "g1"));
        b.hub.on_chrome(event("Browser.downloadProgress", "person"));
        let methods: Vec<_> = b.heard(1).iter().map(|m| m["method"].as_str().unwrap().to_string()).collect();
        assert_eq!(methods, ["Browser.downloadWillBegin", "Page.downloadWillBegin", "Browser.downloadProgress"]);
        assert!(b.heard(2).is_empty() && b.heard(3).is_empty());
    }

    #[test]
    fn a_client_that_leaves_takes_its_tabs_along() {
        let mut b = Bench::new();
        // A page opened for the person to see stays, a tab still being made does not.
        b.ask(1, json!({ "id": 9, "method": "Target.createTarget", "params": { "url": "https://a.example/" } }));
        b.reply(json!({ "targetId": "SHOWN" }));
        b.ask(1, json!({ "id": 10, "method": "Target.createTarget", "params": { "url": "about:blank", "hidden": true } }));
        b.hub.left(1);
        b.reply(json!({ "targetId": "LATE" }));
        let closed: Vec<_> = b
            .reached()
            .into_iter()
            .filter(|m| m["method"] == "Target.closeTarget")
            .map(|m| m["params"]["targetId"].clone())
            .collect();
        assert_eq!(closed, ["T1", "LATE"]);
        assert!(b.hub.tabs.is_empty() && b.hub.sessions.is_empty());
    }

    #[test]
    fn one_types_at_a_time() {
        let mut b = Bench::new();
        let lock = |id: u64| json!({ "id": id, "method": "Hub.lock", "params": { "targetId": "T1" } });
        let unlock = json!({ "id": 0, "method": "Hub.unlock", "params": { "targetId": "T1" } });
        b.ask(1, lock(1));
        b.ask(3, lock(1));
        assert_eq!((b.heard(1).len(), b.heard(3).len()), (1, 0));
        // Someone who only waits can give up, but not end the turn of the one who types.
        b.ask(3, unlock.clone());
        b.ask(3, lock(1));
        assert!(b.heard(3).is_empty());
        b.ask(1, unlock);
        assert_eq!(b.heard(3), [json!({ "id": 1, "result": {} })]);
        b.ask(1, lock(2));
        b.hub.left(3);
        assert_eq!(b.heard(1), [json!({ "id": 2, "result": {} })]);
    }
}
