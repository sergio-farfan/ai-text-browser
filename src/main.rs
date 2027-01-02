// =============================================================================
//  Title        : atb command line
//  File         : src/main.rs
//  Description  : Entry point: the options, the subcommands (mcp, ctl, watch,
//                 status, stop, skill) and the terminal browser.
//  Author       : Sergio Farfan <sergio.farfan@gmail.com>
//  Version      : 0.2.1
//  Created      : 2026-12-27
//  Updated      : 2027-01-01
//  License      : MIT (see LICENSE)
//  Repository   : https://github.com/sergio-farfan/ai-text-browser
//  Runtime      : Rust 2024 edition, macOS, Google Chrome 144 or later
// =============================================================================
//! atb: a terminal browser that works inside the Chrome you already use, for people and for agents.
mod agent;
mod app;
mod cdp;
mod chrome;
mod ctl;
mod doc;
mod gfx;
mod hub;
mod keys;
mod mcp;
mod page;
mod ui;
mod url;

use std::io::stdout;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use clap::{Args, Parser};
use crossterm::event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, EventStream};
use crossterm::terminal::{Clear, ClearType};
use futures_util::StreamExt;
use rmcp::ServiceExt;
use serde_json::json;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{self, UnboundedReceiver};
use tokio::task::JoinHandle;

use agent::{Answer, Request};
use app::{App, Setup};
use hub::Who;

const SKILL: &str = include_str!("../skills/atb-web-browser/SKILL.md");

#[derive(Args, Clone)]
struct Browser {
    /// Use a separate Chrome profile that belongs to atb, instead of your own Chrome
    #[arg(long, value_name = "PROFILE", num_args = 0..=1, require_equals = true, default_missing_value = "default")]
    own: Option<String>,
    /// With --own: no Chrome icon in the Dock. Some sites treat this kind of Chrome as a robot
    #[arg(long, requires = "own")]
    headless: bool,
    /// Data directory of the Chrome to use, for Beta, Canary or another Chromium browser
    #[arg(long, value_name = "DIR", conflicts_with = "own")]
    chrome_dir: Option<PathBuf>,
    /// Address that searches are added to
    #[arg(long, value_name = "URL", default_value = url::SEARCH)]
    search: String,
    /// A folder agents may upload files from, besides the one atb is started in. Needed when that
    /// one is your home folder, hidden, or in a dot folder of your home
    #[arg(long, value_name = "DIR")]
    files: Vec<PathBuf>,
}

/// Browse in the terminal, inside the Chrome you already use: its logins, cookies and extensions
/// stay where they are.
#[derive(Parser)]
#[command(
    version,
    after_help = "\
For agents:
  atb mcp          MCP server for Claude Code, Codex and others; each session has its own tabs
  atb ctl --help   the same from a shell, with a running atb --agent or atb --serve
  atb skill        prints the skill that teaches an agent to use atb

For you:
  atb status       who is connected to Chrome through atb
  atb watch [N]    look at the tabs of an agent, and take over when you want
  atb stop         ends every connection; Chrome asks again next time"
)]
struct Cli {
    /// An address, or words to search for
    url: Vec<String>,
    /// Let programs on this machine use the browser through "atb ctl"
    #[arg(long)]
    agent: bool,
    /// Run without a screen, for agents only
    #[arg(long)]
    serve: bool,
    #[command(flatten)]
    browser: Browser,
}

/// MCP server on stdin and stdout. Connects to Chrome when the first tool is used.
#[derive(Parser)]
#[command(name = "atb mcp", version)]
struct McpCli {
    #[command(flatten)]
    browser: Browser,
}

/// Gives the terminal back however atb ends, a panic included.
struct Screen(ratatui::DefaultTerminal);

fn leave() {
    let _ = gfx::clear(&mut stdout());
    let _ = crossterm::execute!(stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
}

impl Screen {
    fn enter() -> Result<(Screen, bool)> {
        let screen = Screen(ratatui::init());
        let show = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |p| {
            leave();
            show(p);
        }));
        let pictures = gfx::supported();
        // Terminals without the protocol may print part of the question.
        crossterm::execute!(stdout(), Clear(ClearType::All), EnableMouseCapture, EnableBracketedPaste)?;
        Ok((screen, pictures))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        leave();
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("async runtime");
    let local = tokio::task::LocalSet::new();
    let (first, rest) = args.split_first().map_or(("", &[][..]), |(f, r)| (f.as_str(), r));
    let done = local.block_on(&rt, async {
        match first {
            "ctl" => return ctl::run(rest.to_vec()).await,
            "skill" => {
                print!("{SKILL}");
                Ok(())
            }
            "hub" => match rest.first().map(|s| serde_json::from_str(s)) {
                Some(Ok(spec)) => hub::serve(spec, Box::pin(signals())).await,
                _ => Err(anyhow!("atb starts this by itself")),
            },
            "status" => status().await,
            "stop" => stop().await,
            "watch" => watch(rest.first().map(String::as_str)).await,
            "mcp" => serve_mcp(McpCli::parse_from(["atb mcp"].into_iter().chain(rest.iter().map(String::as_str))).browser).await,
            _ => browse(Cli::parse()).await,
        }
        .map_or_else(
            |e| {
                eprintln!("atb: {e:#}");
                ExitCode::FAILURE
            },
            |()| ExitCode::SUCCESS,
        )
    });
    if first == "mcp" {
        // A read of stdin that is still waiting would keep the process alive.
        std::process::exit(i32::from(done != ExitCode::SUCCESS));
    }
    done
}

/// Everything that goes with one connection to Chrome.
struct Link {
    cdp: cdp::Cdp,
    events: UnboundedReceiver<cdp::Event>,
    first: Rc<page::Page>,
}

fn spec(b: &Browser) -> Result<hub::Spec> {
    // The shared connection runs in another folder.
    let dir = b.chrome_dir.as_ref().map(std::path::absolute).transpose()?;
    Ok(hub::Spec { own: b.own.clone(), headless: b.headless, dir })
}

async fn connect(b: Browser, who: Who) -> Result<Link> {
    let (tx, events) = mpsc::unbounded_channel();
    let cdp = hub::join(&spec(&b)?, who, tx).await?;
    let first = page::Page::create(&cdp).await?;
    Ok(Link { cdp, events, first })
}

fn folders(b: &Browser) -> Vec<PathBuf> {
    let real = |p: PathBuf| p.canonicalize().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from).and_then(real);
    // Started from the home folder or above it, "the folder it was started in" would mean everything.
    let everything = |d: &PathBuf| d.parent().is_none() || home.as_ref().is_some_and(|h| h.starts_with(d));
    let here = std::env::current_dir().ok().and_then(real).filter(|d| !everything(d) && !agent::in_hidden(d, home.as_deref()));
    here.into_iter().chain(b.files.iter().cloned().filter_map(real)).collect()
}

type Stop<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;

async fn signals() {
    let on = |k| signal(k).expect("signal handler");
    let (mut int, mut term, mut hup) = (on(SignalKind::interrupt()), on(SignalKind::terminate()), on(SignalKind::hangup()));
    tokio::select! { _ = int.recv() => {}, _ = term.recv() => {}, _ = hup.recv() => {} }
}

/// Runs the browser until the person quits, Chrome goes away or stop is done.
async fn run(
    app: &mut App,
    events: &mut UnboundedReceiver<cdp::Event>,
    msgs: &mut UnboundedReceiver<app::Msg>,
    requests: &mut UnboundedReceiver<Request>,
    mut screen: Option<Screen>,
    stop: &mut Stop<'_>,
) -> Result<()> {
    let mut input = screen.is_some().then(EventStream::new);
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    while app.quit.is_none() {
        if let Some(s) = &mut screen
            && std::mem::take(&mut app.redraw)
        {
            s.0.draw(|f| ui::draw(app, f))?;
        }
        tokio::select! {
            Some(e) = events.recv() => app.on_cdp(e),
            Some(m) = msgs.recv() => app.on_msg(m),
            Some(r) = requests.recv() => app.on_ctl(r),
            Some(Ok(e)) = async { match &mut input { Some(i) => i.next().await, None => std::future::pending().await } } => app.on_term(e),
            _ = tick.tick() => app.on_tick(),
            () = &mut *stop => break,
        }
    }
    Ok(())
}

/// Closes the tabs. The shared connection does so too when a client is gone, which covers one that
/// was killed.
async fn finish(app: App, cdp: &cdp::Cdp) {
    for t in &app.tabs {
        t.page.close();
    }
    let _ = cdp.call_for("", "Browser.getVersion", json!({}), 2).await;
}

async fn browse(cli: Cli) -> Result<()> {
    let start = cli.url.join(" ");
    let start = if start.is_empty() { None } else { Some(url::to_url(&start, &cli.browser.search)?) };
    let agents = cli.agent || cli.serve;
    if cli.browser.own.is_none() {
        eprintln!("Connecting. If Chrome asks to allow remote debugging, click Allow.");
    }
    let mut stop: Stop = Box::pin(signals());
    let who = Who::new(!cli.serve, if cli.serve { "atb ctl" } else { "you, in a terminal" });
    let Link { cdp, mut events, first } = tokio::select! {
        l = connect(cli.browser.clone(), who) => l?,
        () = &mut stop => return Ok(()),
    };

    let (ctl_tx, mut requests) = mpsc::unbounded_channel();
    let _listening = if agents { Some(ctl::listen(ctl_tx.clone()).await?) } else { None };
    let (tx, mut msgs) = mpsc::unbounded_channel();
    let setup =
        Setup { search: cli.browser.search.clone(), folders: folders(&cli.browser), tui: !cli.serve, agent: agents, watch: None };
    let mut app = App::new(cdp.clone(), tx, first, setup);
    let mut screen = None;
    if cli.serve {
        println!("atb is ready for agents. ctrl+c stops it.");
    } else {
        let (s, pictures) = Screen::enter()?;
        app.can_draw = pictures;
        screen = Some(s);
    }
    if let Some(u) = start {
        app.go(u);
    }
    let ran = run(&mut app, &mut events, &mut msgs, &mut requests, screen, &mut stop).await;
    let why = app.quit.take().unwrap_or_default();
    finish(app, &cdp).await;
    ran?;
    if why.is_empty() { Ok(()) } else { bail!("{why}") }
}

/// How long a tool call waits for the person to click Allow. Codex gives up after 60 seconds.
const ALLOW: Duration = Duration::from_secs(45);

async fn serve_mcp(b: Browser) -> Result<()> {
    let (tx, mut requests) = mpsc::unbounded_channel::<Request>();
    let server = mcp::Server { requests: tx };
    let service = server.serve(rmcp::transport::stdio()).await.map_err(|e| anyhow!("{e}"))?;
    let mut stop: Stop = Box::pin(async move {
        tokio::select! { () = signals() => {}, _ = service.waiting() => {} }
    });
    let mut dialing: Option<JoinHandle<Result<Link>>> = None;
    loop {
        let r = tokio::select! {
            r = requests.recv() => r,
            () = &mut stop => return Ok(()),
        };
        let Some(r) = r else { return Ok(()) };
        let dial = dialing.get_or_insert_with(|| {
            // Not a person, so this session never sees the tabs of another one.
            let who = Who::new(false, r.from.as_deref().unwrap_or("an agent"));
            tokio::task::spawn_local(connect(b.clone(), who))
        });
        let linked = tokio::select! {
            l = tokio::time::timeout_at((r.since + ALLOW).into(), &mut *dial) => l,
            () = &mut stop => {
                dial.abort();
                return Ok(());
            }
        };
        // Still waiting for the person: the attempt goes on, and the next call finds it done.
        let Ok(linked) = linked else {
            let _ = r.reply.send(Answer::error(&anyhow!(
                "Chrome is asking the person to allow remote debugging. Ask them to click Allow in the Chrome window, then try again."
            )));
            continue;
        };
        dialing = None;
        let Link { cdp, mut events, first } = match linked.map_err(anyhow::Error::from).and_then(|l| l) {
            Ok(l) => l,
            Err(e) => {
                let _ = r.reply.send(Answer::error(&e.context("not connected to Chrome")));
                continue;
            }
        };
        let (tx, mut msgs) = mpsc::unbounded_channel();
        let setup = Setup { search: b.search.clone(), folders: folders(&b), tui: false, agent: true, watch: None };
        let mut app = App::new(cdp.clone(), tx, first, setup);
        app.on_ctl(r);
        run(&mut app, &mut events, &mut msgs, &mut requests, None, &mut stop).await?;
        let stopped = app.quit.is_none();
        finish(app, &cdp).await;
        if stopped {
            return Ok(());
        }
    }
}

/// A name for one connection, such as "chrome" or "own-work", in words.
fn which(name: &str) -> String {
    match name.strip_prefix("own-") {
        Some(p) => format!("atb's own Chrome profile \"{p}\""),
        None if name == "chrome" => "your Chrome".into(),
        None => "another Chrome".into(),
    }
}

fn silent(names: &[String]) -> Result<()> {
    if names.is_empty() {
        return Ok(());
    }
    bail!("no answer from the connection to {}", names.iter().map(|n| which(n)).collect::<Vec<_>>().join(" and "))
}

/// The number of a session, with the name of its Chrome when there is more than one.
fn number(all: &hub::Everyone, name: &str, id: u64) -> String {
    if all.replies.len() > 1 { format!("{name}:{id}") } else { id.to_string() }
}

async fn status() -> Result<()> {
    let all = hub::status().await?;
    if all.replies.is_empty() && all.silent.is_empty() {
        println!("atb is not connected to Chrome.");
    }
    for (name, r) in &all.replies {
        println!("{}: {}", which(name), if r.connected { "connected" } else { "waiting for you to click Allow" });
        for s in &r.sessions {
            let tabs = if s.who.person {
                String::new()
            } else {
                format!("  {} tab{}", s.tabs.len(), if s.tabs.len() == 1 { "" } else { "s" })
            };
            println!("  {:>3}  {}  {}{tabs}", number(&all, name, s.id), s.who.name, s.who.place);
        }
    }
    silent(&all.silent)
}

async fn stop() -> Result<()> {
    let all = hub::stop().await?;
    if !all.failed.is_empty() {
        let each: String = all.failed.iter().map(|(name, e)| format!("\n  {}: {e:#}", which(name))).collect();
        bail!("not everything has ended. Quit Chrome to be sure.{each}");
    }
    println!(
        "{}",
        match (all.ended, all.forgotten) {
            (true, _) => "Stopped. Chrome asks again the next time atb connects.",
            (false, true) => "atb was not connected to Chrome. The approval it had kept is deleted.",
            (false, false) => "atb was not connected to Chrome.",
        }
    );
    Ok(())
}

/// Shows the tabs of one agent in this terminal, and follows it from tab to tab.
async fn watch(wanted: Option<&str>) -> Result<()> {
    let all = hub::status().await?;
    let sessions = all.replies.iter().flat_map(|(name, r)| r.sessions.iter().map(move |s| (name, s)));
    let agents: Vec<_> = sessions.filter(|(_, s)| !s.who.person).collect();
    let is = |name: &str, id: u64, w: &str| w == format!("{name}:{id}") || w == id.to_string();
    let fits: Vec<_> = agents.iter().filter(|(name, s)| wanted.is_none_or(|w| is(name, s.id, w))).collect();
    let (name, session) = match fits[..] {
        [one] => one,
        [] if agents.is_empty() => {
            silent(&all.silent)?;
            bail!("no agent is using atb now");
        }
        [] => bail!("there is no agent {}; see atb status", wanted.unwrap_or_default()),
        _ => {
            status().await?;
            bail!("several agents are using atb; choose one: atb watch NUMBER");
        }
    };
    let front = session.front.as_ref().or(session.tabs.first()).ok_or_else(|| anyhow!("that agent has no tab open yet"))?;
    let (tx, mut events) = mpsc::unbounded_channel();
    let cdp = hub::join_named(name, Who::new(true, "you, watching"), tx).await?;
    let first = page::Page::attach(&cdp, front, false).await?;
    let (tx, mut msgs) = mpsc::unbounded_channel();
    let setup = Setup { search: url::SEARCH.into(), folders: Vec::new(), tui: true, agent: false, watch: Some(session.id) };
    let mut app = App::new(cdp.clone(), tx, first, setup);
    let (screen, pictures) = Screen::enter()?;
    app.can_draw = pictures;
    let (_keep, mut requests) = mpsc::unbounded_channel();
    let mut stop: Stop = Box::pin(signals());
    let ran = run(&mut app, &mut events, &mut msgs, &mut requests, Some(screen), &mut stop).await;
    let why = app.quit.take().unwrap_or_default();
    finish(app, &cdp).await;
    ran?;
    if !why.is_empty() {
        eprintln!("{why}");
    }
    Ok(())
}
