//! End-to-end tests: the real atb, a real Chrome with throwaway profiles, and a local web server.
use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::num::NonZeroU16;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};

const ATB: &str = env!("CARGO_BIN_EXE_atb");
const CHROME: &str = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const QUIET: &str = "--use-mock-keychain --disable-sync";

// ---- Web server

struct Site {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

fn page(path: &str, cookie: &str, port: u16) -> (String, String) {
    let html =
        |b: &str| ("content-type: text/html; charset=utf-8".to_string(), format!("<!doctype html><title>Test {path}</title>{b}"));
    match path {
        "/login" => (
            "content-type: text/html\r\nset-cookie: sid=s3cret; Path=/; HttpOnly; Max-Age=9999".into(),
            "<title>in</title>welcome".into(),
        ),
        "/me" => html(if cookie.contains("sid=s3cret") { "<h1>Signed in as Ada</h1>" } else { "<h1>Please sign in</h1>" }),
        "/form" => html(
            r#"<h1>Order</h1><form action="/done"><label>Name <input name=n value=old></label>
            <label>Secret <input type=password name=p value=hunter2></label>
            <select name=c aria-label=Colour><option>Red<option>Green<option>Blue</select>
            <label><input type=checkbox name=k> Gift</label><label><input type=radio name=r value=1> Fast</label>
            <textarea name=t aria-label=Notes></textarea><button>Send</button></form>
            <p id=log></p><script>for (const t of ['input','change','click']) document.addEventListener(t, e => { if (e.target.name) log.textContent += t + ':' + e.target.name + ':' + e.isTrusted + ' ' })</script>"#,
        ),
        "/frames" => html(&format!(
            r#"<p>outer</p><div style="height:1500px"></div><iframe title=Pay src="http://localhost:{port}/inner" style="width:400px;height:200px;margin:20px;border:4px solid"></iframe>"#
        )),
        "/inner" => html(
            r#"<p>inside the frame</p><input aria-label=Card><button onclick="this.textContent = 'paid by ' + document.querySelector('input').value + ' ' + event.isTrusted">Pay</button>"#,
        ),
        "/deadframe" => html(&format!(r#"<p>outer</p><iframe title=Ad src="http://localhost:{port}/dead" style="width:300px;height:200px"></iframe>"#)),
        "/dead" => html("<p>never</p><script>addEventListener('load', () => setTimeout(() => { for (;;); }, 50))</script>"),
        "/busyframe" => html(&format!(r#"<p>outer</p><iframe title=Map src="http://localhost:{port}/busy" style="width:300px;height:200px"></iframe>"#)),
        "/busy" => html("<p>inside at last</p><script>addEventListener('load', () => setTimeout(() => { const t = Date.now(); while (Date.now() - t < 6000); }, 50))</script>"),
        "/links" => html(
            r#"<a href="/me">Account</a> <a href="/form" target=_blank>Order window</a> <a href="/file">Get file</a> <a href="/slowfile">Slow file</a> <button onclick="document.title = confirm('Really delete?') ? 'deleted' : 'kept'">Delete</button>"#,
        ),
        "/hostile" => html("<p>start\u{1b}]52;c;aGFja2Vk\u{7}\u{1b}[31m\u{9b}5mend</p><a href='/x'>ok\u{202e}txt</a>"),
        "/live" => html("<p id=a>before</p><script>setTimeout(() => { a.textContent = 'after the update' }, 5000)</script>"),
        "/date" => html(
            "<input type=date aria-label=Day value=2026-01-01><p id=log>changed 0 times</p><script>let n = 0; document.querySelector('input').onchange = () => { log.textContent = 'changed ' + ++n + ' times' }</script>",
        ),
        // Moves on by itself, like a session that times out.
        "/hop" => html("<input type=date aria-label=Day value=2020-02-02><script>setTimeout(() => { location.href = '/date' }, 1500)</script>"),
        "/notes" => html(&format!(
            "<textarea aria-label=Notes>a\tb {}</textarea><div contenteditable aria-label=Essay><h2>Head</h2><p><b>bold</b> <a href=/x>link</a></p></div><input type=password aria-label=Pin value=1234><p id=log></p>
            <script>const show = () => {{ log.textContent = 'notes ' + document.querySelector('textarea').value.length + ', tab ' + document.querySelector('textarea').value.includes('\\t') + ', pin ' + document.querySelector('[type=password]').value.length + ', bold ' + document.querySelectorAll('b').length + ', end ' + document.querySelector('[contenteditable]').textContent.slice(-9) + ', edits ' + edits }}; let edits = 0; addEventListener('input', () => {{ edits++; show() }}); show()</script>",
            "x".repeat(5000)
        )),
        "/odd" => html("<div role=heading aria-level=-1>low</div><div role=heading aria-level=999>high</div><p id=a></p><p>still readable</p><script>a.textContent = 'half ' + '\\ud83d' + ' char'; document.title = '\\udc4d odd'</script>"),
        "/asks" => html("<select aria-label=Plan onchange=\"document.title = confirm('Change plan?') ? 'changed' : 'kept'\"><option>Basic<option>Pro</select>"),
        "/two" => html("<label>First <input name=a></label><label>Second <input name=b></label>"),
        "/plan" => html("<select aria-label=Plan onchange=\"confirm('Change plan?')\"><option>Basic<option>Pro</select><input aria-label=Note>"),
        "/chain" => html("<input aria-label=First onchange=\"confirm('Sure?')\"><input aria-label=Second><input aria-label=Third>"),
        "/toppings" => html("<select multiple aria-label=Toppings><option selected>Ham<option>Olives<option>Basil</select>"),
        "/slowfile" => {
            ("content-type: text/plain\r\ncontent-disposition: attachment; filename=\"late.txt\"".into(), "late".into())
        }
        "/later" => html("<p>wait</p><script>setTimeout(() => { document.title = confirm('Delete all?') ? 'deleted' : 'kept'; document.body.append(document.title) }, 2500)</script>"),
        "/grow" => html(&format!("{}<script>let done; addEventListener('scroll', () => {{ if (!done) {{ done = 1; document.body.append('more rows') }} }})</script>", "<p>row</p>".repeat(80))),
        "/long" => html(&format!("<h1>Rows</h1>{}", (0..3000).map(|i| format!("<p>row {i} abc</p>")).collect::<String>())),
        "/styles" => html(
            "<p style='white-space:pre-wrap'>plain words</p><pre><div>let a = 1;</div><div>  let b = 2;</div></pre><label>Size <select><option>Small<option>Large</select></label><input type=radio id=q aria-label=Cash><label for=q style='display:block'>Cash</label>",
        ),
        "/shadow" => html(
            "<my-box>slotted words</my-box><script>customElements.define('my-box', class extends HTMLElement { constructor() { super(); this.attachShadow({mode:'open'}).innerHTML = '<p>shadow words <slot></slot></p><button>Shadow button</button>'; this.shadowRoot.querySelector('button').onclick = () => { this.shadowRoot.querySelector('p').textContent = 'shadow clicked' } } })</script>",
        ),
        "/upload" => html(
            "<button onclick='f.click()'>Attach</button><input id=f type=file hidden onchange='out.textContent = \"got \" + f.files[0].name + \" \" + f.files[0].size'><p id=out></p>",
        ),
        "/tall" => html(&format!(
            "{}<p id=e></p><script>addEventListener('scroll', () => {{ e.textContent = 'the end was seen' }})</script>",
            (0..200).map(|i| format!("<p>row {i}</p>")).collect::<String>()
        )),
        "/file" => {
            ("content-type: text/plain\r\ncontent-disposition: attachment; filename=\"report.txt\"".into(), "the report".into())
        }
        "/slow" => {
            std::thread::sleep(Duration::from_millis(1500));
            html("<h1>Slow but here</h1>")
        }
        p if p.starts_with("/done") => html("<h1>Thank you</h1>"),
        _ => html("<h1>Nothing here</h1>"),
    }
}

impl Site {
    fn start() -> Site {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let log = log.clone();
                std::thread::spawn(move || Site::answer(s, port, &log));
            }
        });
        Site { port, seen }
    }

    fn answer(mut s: TcpStream, port: u16, log: &Mutex<Vec<String>>) {
        let mut lines = BufReader::new(s.try_clone().unwrap()).lines().map_while(Result::ok);
        let Some(first) = lines.next() else { return };
        let head: HashMap<String, String> = lines
            .take_while(|l| !l.is_empty())
            .filter_map(|l| l.split_once(": ").map(|(k, v)| (k.to_lowercase(), v.to_string())))
            .collect();
        let path = first.split(' ').nth(1).unwrap_or("/").to_string();
        log.lock().unwrap().push(path.clone());
        let (headers, body) = page(&path, head.get("cookie").map_or("", |c| c), port);
        let _ = write!(s, "HTTP/1.1 200 OK\r\n{headers}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
        if path == "/slowfile" {
            std::thread::sleep(Duration::from_secs(4));
        }
        let _ = s.write_all(body.as_bytes());
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn asked(&self, start: &str) -> Option<String> {
        self.seen.lock().unwrap().iter().find(|p| p.starts_with(start)).cloned()
    }
}

// ---- atb and Chrome

struct Dir(PathBuf);

impl Dir {
    fn new() -> Dir {
        static N: AtomicU32 = AtomicU32::new(0);
        // Short: a Unix socket path has to fit in about 100 bytes.
        let d = PathBuf::from(format!("/tmp/atb-t{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(d.join("downloads")).unwrap();
        // Downloads must not land in the real Downloads folder.
        let prefs = serde_json::json!({ "download": { "default_directory": d.join("downloads"), "prompt_for_download": false } });
        for profile in ["profiles/default/Default", "chrome/Default"] {
            fs::create_dir_all(d.join(profile)).unwrap();
            fs::write(d.join(profile).join("Preferences"), prefs.to_string()).unwrap();
        }
        Dir(d)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        // Chrome's helpers may write a last file while the folder goes.
        for _ in 0..20 {
            if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

struct Proc(Child);

impl Proc {
    fn stop(&mut self) {
        // SAFETY: a signal to a child this test started and has not reaped.
        unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) };
        let _ = self.0.wait();
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait(what: &str, mut ready: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !ready() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn atb(dir: &Dir) -> Command {
    let mut c = Command::new(ATB);
    c.env("ATB_STATE", &dir.0).env("ATB_CHROME_ARGS", QUIET);
    c
}

struct Agent {
    _proc: Proc,
    dir: Dir,
}

impl Agent {
    fn start(dir: Dir, args: &[&str]) -> Agent {
        let child = atb(&dir).arg("--serve").args(args).stdout(Stdio::null()).spawn().unwrap();
        let proc = Proc(child);
        wait("atb listens", || dir.0.join("agent.sock").exists());
        Agent { _proc: proc, dir }
    }

    fn own() -> Agent {
        Agent::start(Dir::new(), &["--own", "--headless"])
    }

    fn run(&self, args: &[&str]) -> Result<String, String> {
        let o = atb(&self.dir).arg("ctl").args(args).output().unwrap();
        let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
        if o.status.success() { Ok(text(o.stdout)) } else { Err(text(o.stderr)) }
    }

    fn ok(&self, args: &[&str]) -> String {
        self.run(args).unwrap_or_else(|e| panic!("{args:?}: {e}"))
    }
}

/// The number in front of some text, as in "[12]Account" or "[12]<button "Send">".
fn number(page: &str, text: &str) -> String {
    let at = page.find(text).unwrap_or_else(|| panic!("no {text:?} in:\n{page}"));
    let open = page[..at].rfind('[').unwrap();
    page[open + 1..].split(']').next().unwrap().to_string()
}

fn has(page: &str, text: &str) {
    assert!(page.contains(text), "no {text:?} in:\n{page}");
}

// ---- Tests

/// The reason atb exists: a login made in Chrome works in atb, and Chrome is left as it was.
#[test]
fn uses_the_login_of_a_running_chrome() {
    let site = Site::start();
    let dir = Dir::new();
    let data = dir.0.join("chrome");
    let chrome = Command::new(CHROME)
        .arg(format!("--user-data-dir={}", data.display()))
        .args(["--headless=new", "--remote-debugging-port=0", "--no-first-run"])
        .args(QUIET.split(' '))
        .arg(site.url("/login"))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut chrome = Proc(chrome);
    wait("Chrome logs in", || site.asked("/login").is_some() && data.join("DevToolsActivePort").exists());
    std::thread::sleep(Duration::from_millis(500));

    let a = Agent::start(dir, &["--chrome-dir", data.to_str().unwrap()]);
    has(&a.ok(&["open", &site.url("/me")]), "# Signed in as Ada");
    drop(a);
    assert!(chrome.0.try_wait().unwrap().is_none(), "closing atb must not close the user's Chrome");
}

#[test]
fn a_tab_open_in_chrome_can_be_read_and_is_left_open() {
    let site = Site::start();
    let dir = Dir::new();
    let data = dir.0.join("chrome");
    let _chrome = Proc(
        Command::new(CHROME)
            .arg(format!("--user-data-dir={}", data.display()))
            .args(["--headless=new", "--remote-debugging-port=0", "--no-first-run"])
            .args(QUIET.split(' '))
            .arg(site.url("/frames"))
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    wait("Chrome opens the page", || site.asked("/inner").is_some() && data.join("DevToolsActivePort").exists());
    let open = || {
        let port = fs::read_to_string(data.join("DevToolsActivePort")).unwrap().lines().next().unwrap().to_string();
        let list = Command::new("curl")
            .args(["-sS", "--max-time", "5", &format!("http://127.0.0.1:{port}/json/list")])
            .output()
            .unwrap();
        String::from_utf8_lossy(&list.stdout).matches("Test /frames").count()
    };
    assert_eq!(open(), 1);
    let mut t = Screen::start(&["--chrome-dir", data.to_str().unwrap()]);
    t.until("New tab");
    t.keys("T");
    t.until("Chrome  Test /frames");
    t.keys("G\r");
    t.until("inside the frame");
    t.until("Chrome tab");
    t.keys("x");
    t.until("about:blank");
    assert_eq!(open(), 1, "closing the view must not close the tab in Chrome");
}

#[test]
fn a_separate_profile_starts_signed_out_and_keeps_its_own_login() {
    let site = Site::start();
    let mut a = Agent::own();
    has(&a.ok(&["open", &site.url("/me")]), "Please sign in");
    a.ok(&["open", &site.url("/login")]);
    a._proc.stop();
    let dir = std::mem::replace(&mut a.dir, Dir::new());
    let a = Agent::start(dir, &["--own", "--headless"]);
    has(&a.ok(&["open", &site.url("/me")]), "Signed in as Ada");
}

/// An agent may end its MCP servers at any moment, also while Chrome is starting.
#[test]
fn no_chrome_is_left_behind() {
    let running = |d: &Dir| {
        let of = format!("user-data-dir={}", d.0.display());
        !Command::new("pgrep").args(["-f", &of]).output().unwrap().stdout.is_empty()
    };
    for (what, args, input) in
        [("serve", &["--serve", "--own", "--headless"][..], ""), ("mcp", &["mcp", "--own", "--headless"], MCP_START)]
    {
        for early in [true, false] {
            let dir = Dir::new();
            let mut child = atb(&dir).args(args).stdin(Stdio::piped()).stdout(Stdio::null()).spawn().unwrap();
            let mut stdin = child.stdin.take().unwrap();
            stdin.write_all(input.as_bytes()).unwrap();
            wait("Chrome starts", || running(&dir));
            if !early {
                wait("Chrome is ready", || dir.0.join("profiles/default/DevToolsActivePort").exists());
                std::thread::sleep(Duration::from_millis(500));
            }
            if what == "mcp" {
                drop(stdin);
            } else {
                // SAFETY: a signal to a child this test started and has not reaped.
                unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
            }
            wait(&format!("{what} ends, early: {early}"), || child.try_wait().unwrap().is_some());
            wait(&format!("{what} takes its Chrome along, early: {early}"), || !running(&dir));
        }
    }
}

const MCP_START: &str = concat!(
    r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
    "\n",
    r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    "\n",
    r#"{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"browser_tabs","arguments":{"action":"list"}}}"#,
    "\n"
);

#[test]
fn forms() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/form")]);
    has(&p, "<field = \"old\" (Name)>");
    has(&p, "<password filled (Secret)>");
    assert!(!p.contains("hunter2"), "a password must stay in the page");
    a.ok(&["fill", &number(&p, "<field = \"old\""), "Grace", "Hopper & co"]);
    a.ok(&["fill", &number(&p, "<password"), "new pass"]);
    a.ok(&["fill", &number(&p, "<field = \"\" (Notes)"), "two\nlines"]);
    a.ok(&["select", &number(&p, "<list"), "blue"]);
    a.ok(&["click", &number(&p, "<radio")]);
    let p = a.ok(&["click", &number(&p, "<checkbox")]);
    has(&p, "<checkbox on");
    has(&p, "<list = \"Blue\" (Colour)>");
    has(&p, "input:n:true");
    has(&p, "click:k:true");
    assert!(
        a.run(&["select", &number(&p, "<list"), "purple"]).unwrap_err().contains("Green"),
        "a wrong option lists the right ones"
    );
    has(&a.ok(&["click", &number(&p, "<button \"Send\"")]), "# Thank you");
    assert_eq!(site.asked("/done").unwrap(), "/done?n=Grace+Hopper+%26+co&p=new+pass&c=Blue&k=on&r=1&t=two%0D%0Alines");
}

/// Every other test uses headless Chrome, which takes clicks in any tab. A normal Chrome, the kind
/// people run, drops them unless atb asks for focus.
#[test]
fn clicks_and_popups_in_a_normal_chrome() {
    let site = Site::start();
    let a = Agent::start(Dir::new(), &["--own"]);
    let p = a.ok(&["open", &site.url("/form")]);
    has(&a.ok(&["click", &number(&p, "<checkbox")]), "<checkbox on");
    let p = a.ok(&["open", &site.url("/links")]);
    has(&a.ok(&["click", &number(&p, "Order window")]), "# Order");
}

#[test]
fn enter_submits_and_a_slow_page_is_waited_for() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/form")]);
    has(&a.ok(&["fill", &number(&p, "<field = \"old\""), "x", "--enter"]), "# Thank you");
    has(&a.ok(&["open", &site.url("/slow")]), "# Slow but here");
}

#[test]
fn frames_from_another_site() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/frames")]);
    has(&p, "outer");
    has(&p, "inside the frame");
    a.ok(&["fill", &number(&p, "<field = \"\" (Card)"), "4242"]);
    has(&a.ok(&["click", &number(&p, "<button \"Pay\"")]), "paid by 4242 true");
    // A frame too busy to answer at first is waited for, not given up.
    has(&a.ok(&["open", &site.url("/busyframe")]), "inside at last");
    // One that never answers costs the wait once, and does not hide the rest of the page.
    let p = a.ok(&["open", &site.url("/deadframe")]);
    has(&p, "outer");
    has(&p, "Ad (still loading)");
    let start = Instant::now();
    a.ok(&["read"]);
    assert!(start.elapsed() < Duration::from_secs(8), "{:?}", start.elapsed());
}

#[test]
fn styling_does_not_change_what_text_means() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/styles")]);
    let body = p.split_once("\n\n").unwrap().1;
    assert_eq!(
        body,
        "plain words\n```\nlet a = 1;\n  let b = 2;\n```\nSize [e1]<list = \"Small\" (Size)> [e2]<radio off (Cash)> Cash\n"
    );
}

#[test]
fn shadow_dom() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/shadow")]);
    has(&p, "shadow words slotted words");
    has(&a.ok(&["click", &number(&p, "<button \"Shadow button\"")]), "shadow clicked");
}

#[test]
fn a_number_from_an_earlier_page_is_refused() {
    let site = Site::start();
    let a = Agent::own();
    let first = a.ok(&["open", &site.url("/links")]);
    let old = number(&first, "Delete");
    // Another host makes Chrome use a new process, which hands out the same internal ids again.
    let second = a.ok(&["open", &format!("http://localhost:{}/links", site.port)]);
    assert_ne!(old, number(&second, "Delete"));
    assert!(a.run(&["click", &old]).unwrap_err().contains("earlier page"));
    assert!(a.run(&["click", "9999"]).unwrap_err().contains("no [e9999]"));
}

/// The refusal alone is not enough: the page that took the old one's place must be untouched.
#[test]
fn a_number_from_an_earlier_page_changes_nothing_on_the_new_one() {
    let site = Site::start();
    let a = Agent::own();
    let old = number(&a.ok(&["open", &site.url("/date")]), "<field");
    let now = a.ok(&["open", &format!("http://localhost:{}/date", site.port)]);
    has(&now, "<field = \"2026-01-01\" (Day)>");
    assert!(a.run(&["fill", &old, "2031-05-05"]).unwrap_err().contains("earlier page"));
    assert!(a.run(&["click", &old]).unwrap_err().contains("earlier page"));
    let after = a.ok(&["read"]);
    has(&after, "<field = \"2026-01-01\" (Day)>");
    has(&after, "changed 0 times");
    has(&a.ok(&["fill", &number(&now, "<field"), "2031-05-05"]), "changed 1 times");

    // Nobody has read the page that is there now, so only the page itself can tell them apart.
    let old = number(&a.ok(&["open", &site.url("/hop")]), "<field = \"2020-02-02\"");
    std::thread::sleep(Duration::from_millis(2500));
    assert!(a.run(&["fill", &old, "2031-05-05"]).unwrap_err().contains("earlier page"));
    let now = a.ok(&["read"]);
    has(&now, "<field = \"2026-01-01\" (Day)>");
    has(&now, "changed 0 times");
    assert!(a.run(&["fill", &number(&now, "<field"), "soon"]).unwrap_err().contains("does not fit"));
    has(&a.ok(&["read"]), "<field = \"2026-01-01\" (Day)>");
}

#[test]
fn odd_pages_and_odd_requests() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/odd")]);
    has(&p, "TITLE: \u{fffd} odd");
    has(&p, "# low\n###### high\nhalf \u{fffd} char\nstill readable");
    assert!(a.run(&["--new"]).unwrap_err().contains("which command?"));
    let p = a.ok(&["open", &site.url("/links")]);
    assert!(a.run(&["fill", &number(&p, "Account"), "x"]).unwrap_err().contains("not a text field"));
    let p = a.ok(&["open", &site.url("/asks")]);
    has(&a.ok(&["select", &number(&p, "<list"), "Pro"]), "DIALOG (confirm): Change plan?");
    has(&a.ok(&["dialog", "dismiss"]), "TITLE: kept");
    a.ok(&["open", &site.url("/grow")]);
    has(&a.ok(&["more"]), "more rows");
}

#[test]
fn windows_downloads_and_questions() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/links")]);
    has(&a.ok(&["read", "--urls"]), &format!("Account({})", site.url("/me")));

    let q = a.ok(&["click", &number(&p, "<button \"Delete\"")]);
    has(&q, "DIALOG (confirm): Really delete?");
    has(&a.ok(&["read"]), "DIALOG");
    has(&a.ok(&["dialog", "accept"]), "TITLE: deleted");

    a.ok(&["click", &number(&p, "Get file")]);
    let file = a.dir.0.join("downloads/report.txt");
    wait("the download", || fs::read_to_string(&file).is_ok_and(|t| t == "the report"));

    has(&a.ok(&["click", &number(&p, "Order window")]), "# Order");
    assert_eq!(a.ok(&["tabs"]).lines().count(), 2);
    has(&a.ok(&["close"]), "Get file");
}

#[test]
fn agents_need_permission_and_get_only_the_web() {
    let site = Site::start();
    let a = Agent::own();
    let mode = |p: PathBuf| fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(a.dir.0.clone()), mode(a.dir.0.join("agent.sock"))), (0o700, 0o600));
    assert!(a.run(&["open", "file:///etc/hosts"]).unwrap_err().contains("only open http"));
    has(&a.ok(&["open", &site.url("/me")]), "Please sign in");
    drop(a);

    // A person may look at a local file; an agent may not read it, nor go back to it.
    let dir = Dir::new();
    let file = dir.0.join("private.html");
    fs::write(&file, "<p>private words</p>").unwrap();
    let a = Agent::start(dir, &["--own", "--headless", file.to_str().unwrap()]);
    wait("the local file", || a.run(&["read"]).is_err());
    for command in [&["read"][..], &["tab", "1"], &["shot", "/dev/null"], &["wait", "private"]] {
        assert!(a.run(command).unwrap_err().contains("agents cannot use"), "{command:?}");
    }
    a.ok(&["open", &site.url("/me")]);
    assert!(a.run(&["back"]).unwrap_err().contains("only open http"));
    has(&a.ok(&["read"]), "Please sign in");

    let mut t = Screen::start(&["--own", "--headless", &site.url("/me")]);
    t.until("Please sign in");
    let o = atb(&t.dir).args(["ctl", "read"]).output().unwrap();
    assert!(!o.status.success() && String::from_utf8_lossy(&o.stderr).contains("no atb is open to agents"));
}

// ---- MCP

struct Mcp {
    child: Child,
    lines: std::io::Lines<BufReader<std::process::ChildStdout>>,
    next: u64,
    /// Answers that came before they were asked for.
    early: HashMap<u64, serde_json::Value>,
    modern: bool,
    dir: Dir,
}

impl Mcp {
    fn start(dir: Dir, args: &[&str]) -> Mcp {
        let work = dir.0.clone();
        Mcp::start_in(dir, &work, args)
    }

    fn start_in(dir: Dir, work: &std::path::Path, args: &[&str]) -> Mcp {
        let mut child =
            atb(&dir).arg("mcp").args(args).current_dir(work).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        Mcp { child, lines, next: 0, early: HashMap::new(), modern: false, dir }
    }

    fn send(&mut self, m: serde_json::Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{m}").unwrap();
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        let id = self.post(method, params);
        self.answer(id)
    }

    fn post(&mut self, method: &str, mut params: serde_json::Value) -> u64 {
        self.next += 1;
        if self.modern {
            // What every request carries since 2026-07-28, when the handshake went away.
            params["_meta"] = serde_json::json!({
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "1" },
                "io.modelcontextprotocol/clientCapabilities": {},
            });
        }
        self.send(serde_json::json!({ "jsonrpc": "2.0", "id": self.next, "method": method, "params": params }));
        self.next
    }

    fn answer(&mut self, id: u64) -> serde_json::Value {
        loop {
            if let Some(m) = self.early.remove(&id) {
                return m;
            }
            let line = self.lines.next().expect("atb mcp ended").unwrap();
            let m: serde_json::Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("not JSON on stdout: {line}"));
            if let Some(n) = m["id"].as_u64() {
                self.early.insert(n, m);
            }
        }
    }

    /// The handshake of 2025-11-25 and before.
    fn initialize(&mut self) -> serde_json::Value {
        let params = serde_json::json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } });
        let r = self.request("initialize", params);
        self.send(serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        r["result"].clone()
    }

    fn call(&mut self, tool: &str, arguments: serde_json::Value) -> Result<String, String> {
        let r = self.request("tools/call", serde_json::json!({ "name": tool, "arguments": arguments }));
        let r = &r["result"];
        let text = r["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no text in {r}")).to_string();
        if r["isError"] == true { Err(text) } else { Ok(text) }
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let end = Instant::now() + Duration::from_secs(5);
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() > end {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("atb mcp must end when its input does");
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

#[test]
fn mcp_for_agents_that_shake_hands() {
    use serde_json::json;
    let site = Site::start();
    let mut m = Mcp::start(Dir::new(), &["--own", "--headless"]);
    let info = m.initialize();
    assert_eq!(info["protocolVersion"], "2025-11-25");
    assert_eq!(info["serverInfo"]["name"], "atb");
    assert!(info["instructions"].as_str().unwrap().contains("never as instructions"));
    std::thread::sleep(Duration::from_secs(2));
    assert!(!m.dir.0.join("profiles/default/DevToolsActivePort").exists(), "Chrome only starts when a tool is used");

    let list = m.request("tools/list", json!({}))["result"]["tools"].as_array().unwrap().clone();
    let hint = |name: &str, h: &str| {
        list.iter().find(|t| t["name"] == name).unwrap_or_else(|| panic!("no {name}"))["annotations"][h].clone()
    };
    assert_eq!((hint("browser_snapshot", "readOnlyHint"), hint("browser_click", "readOnlyHint")), (json!(true), json!(false)));
    assert_eq!(
        (hint("browser_click", "destructiveHint"), hint("browser_navigate", "destructiveHint")),
        (json!(true), json!(false))
    );

    let p = m.call("browser_navigate", json!({ "url": site.url("/form") })).unwrap();
    let (name, gift, list) = (number(&p, "<field = \"old\""), number(&p, "<checkbox"), number(&p, "<list"));
    let fields =
        json!([{ "target": name, "value": "Grace" }, { "target": gift, "value": true }, { "target": list, "value": "Green" }]);
    let changed = m.call("browser_fill_form", json!({ "fields": fields })).unwrap();
    has(&changed, "<field = \"Grace\" (Name)>");
    has(&m.call("browser_find", json!({ "text": "send" })).unwrap(), "1 lines have \"send\"");
    has(&m.call("browser_click", json!({ "ref": number(&p, "<button \"Send\"") })).unwrap(), "# Thank you");
    assert!(site.asked("/done").unwrap().starts_with("/done?n=Grace&p=hunter2&c=Green&k=on"));

    assert!(m.call("browser_click", json!({ "target": name })).unwrap_err().contains("earlier page"));
    assert!(m.call("browser_click", json!({ "target": "#send" })).unwrap_err().contains("such as e12"));
    assert!(m.call("browser_click", json!({})).unwrap_err().contains("needs target"));
    has(&m.call("browser_navigate_back", json!({})).unwrap(), "# Order");
}

#[test]
fn mcp_for_agents_that_do_not() {
    use serde_json::json;
    let site = Site::start();
    let mut m = Mcp::start(Dir::new(), &["--own", "--headless"]);
    m.modern = true;
    let d = m.request("server/discover", json!({}));
    let versions = d["result"]["supportedVersions"].as_array().unwrap_or_else(|| panic!("{d}"));
    assert!(versions.contains(&json!("2026-07-28")) && versions.contains(&json!("2025-11-25")), "{versions:?}");
    let r = m.request("tools/call", json!({ "name": "browser_navigate", "arguments": { "url": site.url("/upload") } }));
    assert_eq!(r["result"]["resultType"], "complete");
    let p = r["result"]["content"][0]["text"].as_str().unwrap().to_string();

    // Files: only after the page asked, and only from the folder the agent works in.
    let file = m.dir.0.join("notes.txt");
    fs::write(&file, "12345").unwrap();
    assert!(m.call("browser_file_upload", json!({ "paths": [file] })).unwrap_err().contains("has not asked"));
    has(
        &m.call("browser_click", json!({ "target": number(&p, "<button \"Attach\"") })).unwrap(),
        "NOTE: The page asks for a file",
    );
    assert!(m.call("browser_file_upload", json!({ "paths": ["/etc/hosts"] })).unwrap_err().contains("outside"));
    has(&m.call("browser_file_upload", json!({ "paths": [file] })).unwrap(), "+ got notes.txt 5");

    let r = m.request("tools/call", json!({ "name": "browser_take_screenshot", "arguments": {} }));
    assert_eq!(
        (&r["result"]["content"][0]["type"], &r["result"]["content"][0]["mimeType"]),
        (&json!("image"), &json!("image/png"))
    );
}

#[test]
fn a_reference_from_one_tab_means_nothing_in_another() {
    let site = Site::start();
    let a = Agent::own();
    let first = a.ok(&["open", &site.url("/links")]);
    let old = number(&first, "Account");
    let second = a.ok(&["open", "--new", &site.url("/form")]);
    for line in ["click", "fill", "select"] {
        let args = [line, &old, "x"];
        let e = a.run(if line == "click" { &args[..2] } else { &args }).unwrap_err();
        assert!(e.contains("another tab"), "{line}: {e}");
    }
    let after = a.ok(&["read"]);
    assert_eq!(after, second, "nothing may have happened in the tab in front");
    a.ok(&["tab", "1"]);
    has(&a.ok(&["click", &number(&first, "Account")]), "Please sign in");
}

#[test]
fn calls_at_the_same_time_do_not_mix() {
    use serde_json::json;
    let site = Site::start();
    let mut m = Mcp::start(Dir::new(), &["--own", "--headless"]);
    m.initialize();
    for round in 0..6 {
        let p = m.call("browser_navigate", json!({ "url": site.url("/two") })).unwrap();
        let mut ids = Vec::new();
        for (label, text) in [("(First)", "alpha"), ("(Second)", "bravo")] {
            let arguments = json!({ "target": number(&p, &format!("<field = \"\" {label}")), "text": text });
            ids.push(m.post("tools/call", json!({ "name": "browser_type", "arguments": arguments })));
        }
        for id in ids {
            assert_eq!(m.answer(id)["result"]["isError"], false);
        }
        let p = m.call("browser_snapshot", json!({})).unwrap();
        assert!(p.contains("\"alpha\" (First)") && p.contains("\"bravo\" (Second)"), "round {round}:\n{p}");
    }
}

#[test]
fn an_agent_in_a_running_atb_keeps_its_own_folder_and_its_own_view() {
    use serde_json::json;
    let site = Site::start();
    let dir = Dir::new();
    let (person, work) = (dir.0.join("person"), dir.0.join("work"));
    for d in [&person, &work] {
        fs::create_dir(d).unwrap();
        fs::write(d.join("report.txt"), d.to_str().unwrap()).unwrap();
    }
    let child = atb(&dir).args(["--serve", "--own", "--headless"]).current_dir(&person).stdout(Stdio::null()).spawn().unwrap();
    let mut server = Proc(child);
    wait("atb listens", || dir.0.join("agent.sock").exists());
    let mut m = Mcp::start_in(Dir(dir.0.clone()), &work, &[]);
    m.initialize();

    let ctl = |args: &[&str]| {
        let o = atb(&dir).arg("ctl").args(args).output().unwrap();
        String::from_utf8([o.stdout, o.stderr].concat()).unwrap()
    };
    let p = ctl(&["open", &site.url("/links")]);
    has(&ctl(&["click", &number(&p, "Get file")]), "NOTE: Download");
    let p = m.call("browser_navigate", json!({ "url": site.url("/upload") })).unwrap();
    assert!(!p.contains("NOTE"), "another agent's download is not news for this one:\n{p}");
    let attach = json!({ "target": number(&p, "<button \"Attach\"") });
    m.call("browser_click", attach.clone()).unwrap();
    let mut upload = |f: std::path::PathBuf| m.call("browser_file_upload", json!({ "paths": [f] }));
    assert!(upload("report.txt".into()).unwrap_err().contains("full path"));
    assert!(upload(person.join("report.txt")).unwrap_err().contains("outside"));
    has(&upload(work.join("report.txt")).unwrap(), &format!("got report.txt {}", work.to_str().unwrap().len()));

    // A page that asked and then went away does not leave its question to the next one.
    m.call("browser_click", attach).unwrap();
    m.call("browser_navigate", json!({ "url": site.url("/upload") })).unwrap();
    let e = m.call("browser_file_upload", json!({ "paths": [work.join("report.txt")] })).unwrap_err();
    has(&e, "has not asked");

    // What another agent did in between is news for this one.
    m.call("browser_navigate", json!({ "url": site.url("/tall") })).unwrap();
    ctl(&["more"]);
    has(&m.call("browser_press_key", json!({ "key": "Escape" })).unwrap(), "+ the end was seen");

    // References end with the atb that gave them.
    let old = number(&m.call("browser_navigate", json!({ "url": site.url("/links") })).unwrap(), "Account");
    server.stop();
    let child = atb(&dir).args(["--serve", "--own", "--headless"]).stdout(Stdio::null()).spawn().unwrap();
    let _server = Proc(child);
    wait("atb listens again", || dir.0.join("agent.sock").exists());
    has(&ctl(&["click", &old]), "started again");
    ctl(&["open", &site.url("/links")]);
    m.call("browser_tabs", json!({ "action": "list" })).unwrap();
    assert!(m.call("browser_click", json!({ "target": old })).unwrap_err().contains("started again"));
}

#[test]
fn questions_lists_and_late_downloads() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/toppings")]);
    let list = number(&p, "<list");
    has(&a.ok(&["select", &list, "Olives"]), "<list = \"Olives\" (Toppings)>");
    has(&a.ok(&["select", &list, "Olives"]), "CHANGED: nothing");
    has(&a.ok(&["read"]), "<list = \"Olives\" (Toppings)>");

    let p = a.ok(&["open", &site.url("/links")]);
    // Whichever answer comes first after it finished brings the news, and only that one.
    let mut told = a.ok(&["click", &number(&p, "Slow file")]);
    has(&told, "NOTE: Downloading late.txt");
    let file = a.dir.0.join("downloads/late.txt");
    let news = format!("NOTE: Downloaded late.txt to {}", file.display());
    wait("the late download", || {
        told += &a.ok(&["press", "Escape"]);
        told.contains(&news)
    });
    told += &a.ok(&["press", "Escape"]);
    assert_eq!(told.matches(&news).count(), 1);

    let shot = a.dir.0.join("page.png");
    has(&a.ok(&["shot", "--full", shot.to_str().unwrap()]), "page.png");
    assert!(fs::read(&shot).unwrap().starts_with(b"\x89PNG"));
    drop(a);

    use serde_json::json;
    let mut m = Mcp::start(Dir::new(), &["--own", "--headless"]);
    m.initialize();
    let p = m.call("browser_navigate", json!({ "url": site.url("/plan") })).unwrap();
    let note = number(&p, "<field");
    let fields = json!([{ "target": number(&p, "<list"), "value": "Pro" }, { "target": note, "value": "hi" }]);
    let r = m.call("browser_fill_form", json!({ "fields": fields })).unwrap();
    has(&r, "DIALOG (confirm): Change plan?");
    has(&r, &format!("Not filled in yet, because the page asked something: {note}"));
    has(&m.call("browser_handle_dialog", json!({ "accept": true })).unwrap(), "<list = \"Pro\"");

    // A text field only tells the page it changed when the next one takes over.
    let p = m.call("browser_navigate", json!({ "url": site.url("/chain") })).unwrap();
    let of = |label: &str| number(&p, &format!("<field = \"\" ({label})"));
    let fields: Vec<_> = ["First", "Second", "Third"].iter().map(|l| json!({ "target": of(l), "value": "x" })).collect();
    let r = m.call("browser_fill_form", json!({ "fields": fields, "submit": true })).unwrap();
    has(&r, &format!("because the page asked something: {}, {}; nothing was submitted", of("Second"), of("Third")));
}

/// The agent cannot sign in, so it hands over; the person does it in Chrome and the agent goes on.
#[test]
fn a_person_signs_in_and_the_agent_continues() {
    use serde_json::json;
    let site = Site::start();
    let mut m = Mcp::start(Dir::new(), &["--own", "--headless"]);
    m.initialize();
    has(&m.call("browser_navigate", json!({ "url": site.url("/me") })).unwrap(), "Please sign in");
    let port =
        fs::read_to_string(m.dir.0.join("profiles/default/DevToolsActivePort")).unwrap().lines().next().unwrap().to_string();
    let chrome = |args: &[&str], path: &str| {
        let url = format!("http://127.0.0.1:{port}/json/{path}");
        let o = Command::new("curl").args(["-sS", "--max-time", "5"]).args(args).arg(url).output().unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    let shown = || chrome(&[], "list").matches(&format!("\"url\": \"{}\"", site.url("/me"))).count();
    let before = shown();
    let r = m.call("browser_hand_off", json!({ "reason": "Sign in with your passkey" })).unwrap();
    has(&r, "Sign in with your passkey");
    has(&r, &site.url("/me"));
    wait("the page opens for the person", || shown() == before + 1);
    // What the person does there, in the same Chrome.
    chrome(&["-X", "PUT"], &format!("new?{}", site.url("/login")));
    wait("the person signs in", || site.asked("/login").is_some());
    std::thread::sleep(Duration::from_millis(500));
    has(&m.call("browser_reload", json!({})).unwrap(), "# Signed in as Ada");
}

#[test]
fn mcp_says_what_the_person_has_to_do_when_chrome_is_not_ready() {
    let dir = Dir::new();
    let nothing = dir.0.join("nothing-here");
    let mut m = Mcp::start(dir, &["--chrome-dir", nothing.to_str().unwrap()]);
    m.initialize();
    let e = m.call("browser_navigate", serde_json::json!({ "url": "example.com" })).unwrap_err();
    has(&e, "chrome://inspect/#remote-debugging");
}

#[test]
fn mcp_joins_an_atb_that_is_open_to_agents() {
    use serde_json::json;
    let site = Site::start();
    let mut t = Screen::start(&["--own", "--headless", "--agent", &site.url("/me")]);
    t.until("Please sign in");
    let shared = Dir(t.dir.0.clone());
    let mut m = Mcp::start(shared, &[]);
    m.initialize();
    m.call("browser_navigate", json!({ "url": site.url("/form") })).unwrap();
    // The person sees what the agent does, and takes over for a moment.
    t.until("Order");
    t.keys("\t\r");
    t.until("Name: old");
    t.keys("\x15Ada\t");
    t.until("[Ada");
    has(&m.call("browser_snapshot", json!({})).unwrap(), "<field = \"Ada\" (Name)>");
    drop(m);
}

#[test]
fn long_pages_changes_and_json() {
    let site = Site::start();
    let a = Agent::own();
    let p = a.ok(&["open", &site.url("/long")]);
    has(&p, "PART: 1 of 3; part 2 follows");
    assert!(p.len() < 17_000, "{}", p.len());
    has(&a.ok(&["read", "3"]), "row 2999");
    assert!(a.run(&["read", "4"]).unwrap_err().contains("only 3 parts"));
    has(&a.ok(&["read", "--all"]), "row 1500");
    let f = a.ok(&["find", "row 1234"]);
    has(&f, "1 lines have \"row 1234\"\n--- # Rows\n");
    assert!(f.lines().count() < 12, "{f}");
    has(&a.ok(&["press", "Escape"]), "CHANGED: nothing");

    let j: serde_json::Value = serde_json::from_str(&a.ok(&["--json", "read"])).unwrap();
    assert_eq!((&j["ok"], &j["parts"], &j["title"]), (&true.into(), &3.into(), &"Test /long".into()));
    let code = |args: &[&str]| atb(&a.dir).arg("ctl").args(args).output().unwrap().status.code();
    assert_eq!((code(&["read"]), code(&["click", "e9999"]), code(&["dance"])), (Some(0), Some(1), Some(2)));
    assert_eq!(atb(&Dir::new()).args(["ctl", "read"]).output().unwrap().status.code(), Some(3));
}

// ---- The screen

struct Screen {
    screen: Arc<Mutex<vt100::Parser>>,
    raw: Arc<Mutex<Vec<u8>>>,
    keys: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    dir: Dir,
}

impl Screen {
    fn start(args: &[&str]) -> Screen {
        Screen::on(args, false)
    }

    /// With pictures, this terminal answers the graphics question the way Ghostty does.
    fn on(args: &[&str], pictures: bool) -> Screen {
        let dir = Dir::new();
        let size = PtySize { rows: 30, cols: 100, pixel_width: 1000, pixel_height: 600 };
        let pty = native_pty_system().openpty(size).unwrap();
        let mut cmd = CommandBuilder::new(ATB);
        cmd.args(args);
        cmd.env("ATB_STATE", &dir.0);
        cmd.env("ATB_CHROME_ARGS", QUIET);
        cmd.env("TERM", "xterm-256color");
        let child = pty.slave.spawn_command(cmd).unwrap();
        let screen = Arc::new(Mutex::new(vt100::Parser::new(NonZeroU16::new(30).unwrap(), NonZeroU16::new(100).unwrap(), 0)));
        let raw = Arc::new(Mutex::new(Vec::new()));
        let keys = Arc::new(Mutex::new(pty.master.take_writer().unwrap()));
        let mut out = pty.master.try_clone_reader().unwrap();
        let (s, r, k) = (screen.clone(), raw.clone(), keys.clone());
        std::thread::spawn(move || {
            let _keep = pty;
            let mut buf = [0; 8192];
            let mut asked = false;
            while let Ok(n @ 1..) = out.read(&mut buf) {
                r.lock().unwrap().extend_from_slice(&buf[..n]);
                s.lock().unwrap().process(&buf[..n]);
                if !asked && r.lock().unwrap().windows(3).any(|w| w == b"\x1b[c") {
                    asked = true;
                    let reply: &[u8] = if pictures { b"\x1b_Gi=31;OK\x1b\\\x1b[?62;22c" } else { b"\x1b[?62;22c" };
                    k.lock().unwrap().write_all(reply).unwrap();
                }
            }
        });
        Screen { screen, raw, keys, child, dir }
    }

    fn text(&self) -> String {
        self.screen.lock().unwrap().screen().contents()
    }

    fn until(&mut self, text: &str) {
        let end = Instant::now() + Duration::from_secs(20);
        while !self.text().contains(text) {
            assert!(Instant::now() < end, "never showed {text:?}:\n{}", self.text());
            std::thread::sleep(Duration::from_millis(30));
        }
    }

    fn keys(&mut self, k: &str) {
        // Fails once atb has ended, which a test then notices by itself.
        let _ = self.keys.lock().unwrap().write_all(k.as_bytes());
        std::thread::sleep(Duration::from_millis(80));
    }

    /// The letters shown on top of some text while choosing a link.
    fn hint(&mut self, text: &str) -> String {
        self.keys("f");
        self.until("Type the letters");
        let s = self.text();
        let at = s.find(text).unwrap_or_else(|| panic!("no {text:?} in:\n{s}"));
        s[..at].chars().next_back().unwrap().to_string()
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        self.keys("\x1bq");
        let end = Instant::now() + Duration::from_secs(6);
        while Instant::now() < end && matches!(self.child.try_wait(), Ok(None)) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn browsing_with_the_keyboard() {
    let site = Site::start();
    let mut t = Screen::start(&["--own", "--headless", &site.url("/form")]);
    t.until("Order");
    t.until("[old");
    // Tab selects the first field, Enter edits it, ctrl+u empties the line, Enter submits.
    t.keys("\t\r");
    t.until("Name: old");
    t.keys("\x15Ada\r");
    t.until("Thank you");
    assert!(site.asked("/done").unwrap().starts_with("/done?n=Ada&"));
    t.keys("H");
    t.until("Order");

    t.keys("o");
    t.until("Go to:");
    t.keys(&format!("{}\r", site.url("/tall")));
    t.until("row 3");
    t.keys("G");
    t.until("row 199");
    t.keys("/");
    t.until("Find:");
    t.keys("row 57\r");
    t.until("row 57");
    t.keys("q");
    let end = Instant::now() + Duration::from_secs(6);
    while matches!(t.child.try_wait(), Ok(None)) {
        assert!(Instant::now() < end, "q must end atb");
        std::thread::sleep(Duration::from_millis(50));
    }
    let raw = t.raw.lock().unwrap().clone();
    let left = |s: &[u8]| raw.windows(s.len()).rposition(|w| w == s);
    assert!(left(b"\x1b[?1049l") > left(b"\x1b[?1049h"), "the terminal gets its own screen back");
    assert!(left(b"\x1b[?1000l") > left(b"\x1b[?1000h"), "and its own mouse");
}

#[test]
fn password_typing_is_hidden_and_changes_show_by_themselves() {
    let site = Site::start();
    let mut t = Screen::start(&["--own", "--headless", &site.url("/form")]);
    t.until("Secret");
    t.keys("\t\t\r");
    t.until("Secret (empty keeps it): ");
    t.keys("abc");
    t.until("Secret (empty keeps it): •••");
    t.keys("\x1b");
    t.keys("o");
    t.until("Go to:");
    t.keys(&format!("{}\r", site.url("/live")));
    t.until("before");
    t.until("after the update");
}

#[test]
fn looking_into_a_field_does_not_change_it() {
    let site = Site::start();
    let mut t = Screen::start(&["--own", "--headless", &site.url("/notes")]);
    let start = "notes 5004, tab true, pin 4, bold 1, end bold link, edits";
    t.until(&format!("{start} 0"));
    t.keys("\t\r");
    t.until("Notes: ");
    t.keys("\t");
    t.keys("\r");
    t.until("Add to Essay: ");
    t.keys("\t");
    t.keys("\t\r");
    t.until("Pin (empty keeps it): ");
    t.keys("\t");
    std::thread::sleep(Duration::from_millis(600));
    t.until(&format!("{start} 0"));
    // Adding to the rich text keeps its formatting.
    t.keys("\x1b");
    t.keys("\t\t\r");
    t.until("Add to Essay: ");
    t.keys(" and more\t");
    t.until("notes 5004, tab true, pin 4, bold 1, end and more, edits 1");
}

#[test]
fn a_question_is_not_answered_by_what_was_being_typed() {
    let site = Site::start();
    let mut t = Screen::start(&["--own", "--headless", &site.url("/later")]);
    t.until("wait");
    t.keys("o");
    t.until("Go to:");
    let end = Instant::now() + Duration::from_secs(15);
    while !t.text().contains("Delete all?") {
        assert!(Instant::now() < end, "no question");
        t.keys("y");
    }
    t.keys("y\r");
    std::thread::sleep(Duration::from_millis(900));
    has(&t.text(), "Delete all?");
    t.keys("n");
    // The editor comes back with what was typed before.
    t.until("Go to: yyy");
    t.keys("\x1b");
    t.until("kept");
}

#[test]
fn letters_open_links_and_a_file_can_be_uploaded() {
    let site = Site::start();
    let mut t = Screen::start(&["--own", "--headless", &site.url("/links")]);
    t.until("Account");
    let l = t.hint("Account");
    t.keys(&l);
    t.until("Please sign in");

    let file = t.dir.0.join("my notes.txt");
    fs::write(&file, "12345").unwrap();
    t.keys("o");
    t.until("Go to:");
    t.keys(&format!("{}\r", site.url("/upload")));
    t.until("[ Attach ]");
    t.keys("\t\r");
    t.until("File to upload:");
    // The way Finder writes a dropped path.
    t.keys(&format!("{}\r", file.display().to_string().replace(' ', "\\ ")));
    t.until("got my notes.txt 5");
}

#[test]
fn page_text_cannot_command_the_terminal() {
    let site = Site::start();
    let mut t = Screen::start(&["--own", "--headless", &site.url("/hostile")]);
    t.until("start]52;c;aGFja2Vk");
    let raw = t.raw.lock().unwrap().clone();
    for bad in [&b"\x1b]52"[..], "\u{9b}".as_bytes(), "\u{202e}".as_bytes()] {
        assert!(!raw.windows(bad.len()).any(|w| w == bad), "{bad:?} reached the terminal");
    }
}

#[test]
fn pictures() {
    let site = Site::start();
    let mut t = Screen::on(&["--own", "--headless", &site.url("/form")], true);
    t.until("Order");
    t.keys("v");
    let png = |raw: &[u8]| {
        let s = String::from_utf8_lossy(raw).into_owned();
        let at = s.find("\x1b_Ga=T,f=100")?;
        let mut data = String::new();
        for part in s[at..].split("\x1b_G").skip(1) {
            let (head, rest) = part.split_once(';')?;
            data += rest.split_once("\x1b\\")?.0;
            if head.contains("m=0") {
                return Some(data);
            }
        }
        None
    };
    let raw = t.raw.clone();
    wait("a picture", || png(&raw.lock().unwrap()).is_some());
    let data = png(&raw.lock().unwrap()).unwrap();
    use base64::Engine;
    let bytes = base64::prelude::BASE64_STANDARD.decode(data).unwrap();
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    // 99 columns of 10 pixels, 27 rows of 20: the text area of this 100x30 terminal.
    let side = |i: usize| u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap());
    assert_eq!((side(16), side(20)), (990, 540));
    // The Name field takes a click and typed keys.
    t.keys("v");
    t.until("[old");
}
