//! atb: a terminal browser that works inside the Chrome you already use, for people and for agents.
//! Author: Sergio Farfan
mod agent;
mod app;
mod cdp;
mod chrome;
mod ctl;
mod doc;
mod gfx;
mod keys;
mod mcp;
mod page;
mod ui;
mod url;

use std::io::stdout;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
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
    /// A folder agents may upload files from, besides the one atb is started in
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
  atb mcp          MCP server for Claude Code, Codex and others
  atb ctl --help   the same from a shell, with a running atb --agent or atb --serve
  atb skill        prints the skill that teaches an agent to use atb"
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
    first: std::rc::Rc<page::Page>,
    own: Option<chrome::Own>,
}

async fn connect(b: Browser) -> Result<Link> {
    let mut own = None;
    let endpoint = if let Some(name) = &b.own {
        let (url, child) = chrome::launch(name, b.headless).await?;
        own = child;
        url
    } else {
        let dir = b.chrome_dir.clone().unwrap_or_else(chrome::default_dir);
        let Some(url) = chrome::live_endpoint(&dir).await else { bail!("{}", chrome::HOW_TO_ENABLE) };
        url
    };
    let (tx, events) = mpsc::unbounded_channel();
    let cdp = match tokio::time::timeout(Duration::from_secs(300), cdp::Cdp::connect(&endpoint, tx)).await {
        Ok(r) => r.context("Chrome did not allow the connection. Have a Chrome window open, try again, and click Allow")?,
        Err(_) => bail!("nobody clicked Allow in Chrome within five minutes"),
    };
    cdp.send("", "Browser.setDownloadBehavior", json!({ "behavior": "default", "eventsEnabled": true }));
    let first = page::Page::create(&cdp).await?;
    Ok(Link { cdp, events, first, own })
}

fn folders(b: &Browser) -> Vec<PathBuf> {
    let real = |p: PathBuf| p.canonicalize().ok();
    let home = std::env::var_os("HOME").map(PathBuf::from).and_then(real);
    // Started from the home folder or above it, "the folder it was started in" would mean everything.
    let everything = |d: &PathBuf| d.parent().is_none() || home.as_ref().is_some_and(|h| h.starts_with(d));
    let here = std::env::current_dir().ok().and_then(real).filter(|d| !everything(d));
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

/// Closes what atb opened. Chrome gets the word first, so it also happens when the caller, such
/// as an agent that ends its MCP servers, leaves only a moment for it.
async fn finish(app: App, cdp: &cdp::Cdp, mut own: Option<chrome::Own>) {
    for t in &app.tabs {
        t.page.close();
    }
    if let Some(o) = &mut own {
        o.closing = true;
    }
    let last = if own.is_some() { "Browser.close" } else { "Browser.getVersion" };
    let _ = cdp.call_for("", last, json!({}), 2).await;
}

async fn browse(cli: Cli) -> Result<()> {
    let start = cli.url.join(" ");
    let start = if start.is_empty() { None } else { Some(url::to_url(&start, &cli.browser.search)?) };
    let agents = cli.agent || cli.serve;
    if cli.browser.own.is_none() {
        eprintln!("Connecting. If Chrome asks to allow remote debugging, click Allow.");
    }
    let mut stop: Stop = Box::pin(signals());
    let Link { cdp, mut events, first, own } = tokio::select! {
        l = connect(cli.browser.clone()) => l?,
        () = &mut stop => return Ok(()),
    };

    let (ctl_tx, mut requests) = mpsc::unbounded_channel();
    let _listening = if agents { Some(ctl::listen(ctl_tx.clone()).await?) } else { None };
    let (tx, mut msgs) = mpsc::unbounded_channel();
    let setup = Setup { search: cli.browser.search.clone(), folders: folders(&cli.browser), tui: !cli.serve, agent: agents };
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
    finish(app, &cdp, own).await;
    ran?;
    if why.is_empty() { Ok(()) } else { bail!("{why}") }
}

/// How long a tool call waits for the person to click Allow. Codex gives up after 60 seconds.
const ALLOW: Duration = Duration::from_secs(45);

async fn serve_mcp(b: Browser) -> Result<()> {
    let (tx, mut requests) = mpsc::unbounded_channel::<Request>();
    let server = mcp::Server { requests: tx, folders: folders(&b), browser: Default::default() };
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
        // With an atb open to agents, use that one: the person can watch, and Chrome need not ask.
        if dialing.is_none() && ctl::is_open().await {
            tokio::task::spawn_local(async move {
                let _ = r.reply.send(ctl::ask(&r.ask).await.unwrap_or_else(|e| Answer::error(&e)));
            });
            continue;
        }
        let dial = dialing.get_or_insert_with(|| tokio::task::spawn_local(connect(b.clone())));
        let linked = tokio::select! {
            l = tokio::time::timeout_at((r.since + ALLOW).into(), &mut *dial) => l,
            () = &mut stop => {
                // Waited for, so that a Chrome that is still starting is stopped too.
                dial.abort();
                let _ = dial.await;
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
        let Link { cdp, mut events, first, own } = match linked.map_err(anyhow::Error::from).and_then(|l| l) {
            Ok(l) => l,
            Err(e) => {
                let _ = r.reply.send(Answer::error(&e.context("not connected to Chrome")));
                continue;
            }
        };
        let (tx, mut msgs) = mpsc::unbounded_channel();
        let setup = Setup { search: b.search.clone(), folders: folders(&b), tui: false, agent: true };
        let mut app = App::new(cdp.clone(), tx, first, setup);
        app.on_ctl(r);
        run(&mut app, &mut events, &mut msgs, &mut requests, None, &mut stop).await?;
        let stopped = app.quit.is_none();
        finish(app, &cdp, own).await;
        if stopped {
            return Ok(());
        }
    }
}
