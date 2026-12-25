//! Opens the session behind a row: focus the Rex block or terminal tab (Ghostty, iTerm2 or
//! Terminal.app) that runs it, else bring its app forward, else start the tool's resume command in
//! a new Rex session (when the Rex server runs), a new Ghostty window, or a new Terminal.app window.
//!
//! Rex maps a process to a block through each block's `process` method, because macOS does not
//! let one process read another's environment. Ghostty (1.4+), iTerm2 and Terminal.app expose each
//! tab's `tty` through AppleScript, so the first use of each asks for the Automation permission
//! once. The app that owns a tty is the `.app` among the shell's ancestors.

use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use ward_core::{Jump, rex};

use crate::feeds::{OUTPUT_CAP, run_within};
use crate::rex_cli;

/// `ps` and `lsof` answer at once; past this the lookup gives up.
const LOOKUP_DEADLINE: Duration = Duration::from_secs(5);
/// `open` launches an app.
const OPEN_DEADLINE: Duration = Duration::from_secs(10);
/// `osascript`'s first call to Ghostty or Rex shows macOS's Automation prompt and waits for the
/// user, so it gets longer.
const SCRIPT_DEADLINE: Duration = Duration::from_secs(60);

/// A jump is running. Each call below has a deadline, so it always ends.
static JUMPING: AtomicBool = AtomicBool::new(false);

/// Where a failed jump is told besides stderr: the live rail shows it on the row.
type Report = Box<dyn Fn(&Jump, String) + Send + Sync>;
static REPORT: OnceLock<Report> = OnceLock::new();

/// Tells `report` each jump that fails, with why. Set once, by the live rail.
pub fn on_failure(report: impl Fn(&Jump, String) + Send + Sync + 'static) {
    let _ = REPORT.set(Box::new(report));
}

fn failed(jump: &Jump, why: String) {
    eprintln!("ward: jump failed: {why}");
    if let Some(report) = REPORT.get() {
        report(jump, why);
    }
}

/// Opens the session behind a row titled `title`. A click while another jump still runs does
/// nothing, so repeated clicks never pile up workers.
pub fn open(jump: &Jump, title: &str) {
    let (jump, title) = (jump.clone(), title.to_owned());
    let busy = jump.clone();
    // rex, osascript and ps can take a moment; keep them off the UI thread.
    let started = one_at_a_time(&JUMPING, move || {
        if let Err(e) = run(&jump, &title) {
            failed(&jump, e);
        }
    });
    if !started {
        failed(&busy, "another session is still opening".into());
    }
}

/// Runs `f` on its own thread unless `gate` says one already runs. False when it did not start.
fn one_at_a_time(gate: &'static AtomicBool, f: impl FnOnce() + Send + 'static) -> bool {
    if gate.swap(true, Ordering::SeqCst) {
        return false;
    }
    /// Opens the gate when the thread ends, a panic included.
    struct Open(&'static AtomicBool);
    impl Drop for Open {
        fn drop(&mut self) {
            self.0.store(false, Ordering::SeqCst);
        }
    }
    let spawned = std::thread::Builder::new().name("rail-jump".into()).spawn(move || {
        let _open = Open(gate);
        f();
    });
    if spawned.is_err() {
        gate.store(false, Ordering::SeqCst);
    }
    spawned.is_ok()
}

fn run(jump: &Jump, title: &str) -> Result<(), String> {
    match jump {
        Jump::None => Ok(()),
        Jump::Rex { session, block } => focus_rex(session, block),
        Jump::Capy { thread } => command("open", &[&ward_core::capy::link(thread)]),
        Jump::T3 { thread } => {
            // The desktop app opens `t3code://threads/<environment>/<thread>` at that thread.
            let home = std::env::var_os("T3CODE_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".t3"));
            let environment = std::fs::read_to_string(home.join("userdata/environment-id")).map_err(|e| format!("T3 Code's environment id: {e}"))?;
            command("open", &[&ward_core::t3::link(&environment, thread)])
        }
        Jump::OpenCode { session, dir } => {
            if let Some(pid) = opencode_process(session, dir)
                && focus_running(pid)?
            {
                return Ok(());
            }
            resume(dir, title, &["opencode", "-s", session])
        }
        Jump::ClaudeSession { session, cwd, pid, config } => {
            if let Some(pid) = pid.filter(|p| alive(*p)) {
                if focus_running(pid)? {
                    return Ok(());
                }
                // Alive but in no terminal the rail knows (an IDE, another terminal): bring that
                // app forward rather than start a second copy of the session.
                if let Some(app) = owning_app(pid) {
                    return command("open", &[&app]);
                }
            }
            resume(cwd, title, &claude_argv(config, &["--resume", session]))
        }
        // The hook's Codex process is alive while its row shows: focus its terminal.
        Jump::Codex { pid } => {
            let Some(pid) = pid.filter(|p| alive(*p)) else { return Err("Codex no longer runs this session".into()) };
            if focus_running(pid)? {
                return Ok(());
            }
            match owning_app(pid) {
                Some(app) => command("open", &[&app]),
                None => Err("no terminal found for this Codex session".into()),
            }
        }
        Jump::ClaudeAttach { id, config } => {
            let home = std::env::var("HOME").unwrap_or_default();
            resume(&home, title, &claude_argv(config, &["attach", id]))
        }
    }
}

/// `claude ARGS…`, under `env CLAUDE_CONFIG_DIR=…` when the session lives in another config
/// dir, so `--resume` and `attach` find it.
fn claude_argv<'a>(config: &'a Option<String>, args: &[&'a str]) -> Vec<String> {
    let mut argv: Vec<String> = match config {
        Some(dir) => vec!["env".into(), format!("CLAUDE_CONFIG_DIR={dir}"), "claude".into()],
        None => vec!["claude".into()],
    };
    argv.extend(args.iter().map(|a| (*a).to_owned()));
    argv
}

/// Focuses the Rex block or the Ghostty terminal that runs `pid`. `Ok(false)` when neither does.
fn focus_running(pid: u32) -> Result<bool, String> {
    match rex_block_of(pid) {
        Ok(Some(Jump::Rex { session, block })) => return focus_rex(&session, &block).map(|_| true),
        Ok(_) => {}
        // Rex is optional: a failed lookup falls through to Ghostty.
        Err(e) => eprintln!("ward: rex lookup failed: {e}"),
    }
    focus_pid(pid)
}

/// The Rex block that runs `pid` or its nearest ancestor. `None` when the Rex server is not up.
fn rex_block_of(pid: u32) -> Result<Option<Jump>, String> {
    if !matches!(rex_cli::status(), rex_cli::Status::Up) {
        return Ok(None);
    }
    let blocks = rex_cli::block_pids(|_, _| true)?;
    Ok(rex::block_for_chain(&ancestors(pid), &blocks))
}

/// Focuses a Rex block, then shows its session in the Rex app.
fn focus_rex(session: &str, block: &str) -> Result<(), String> {
    rex_cli::output(&["focus", block, "-s", session])?;
    show_rex_session(session)
}

/// Brings the Rex app forward on `session`. The app opens on a session of its own choosing, so a
/// focus alone can leave another session on screen; Rex's AppleScript `show` selects this one.
/// The app names a session `<host id>/<session id>`.
fn show_rex_session(session: &str) -> Result<(), String> {
    command("open", &["-a", "Rex"])?;
    let script = format!(r#"tell application "Rex" to show (first session whose id ends with "/{}")"#, applescript_escape(session));
    // A Rex app that just launched may not list its sessions yet.
    let mut last = String::new();
    for _ in 0..10 {
        match osascript(&script) {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    Err(format!("Rex show: {last}"))
}

/// Starts `argv` in `dir`: in a new Rex session named after the row when the Rex server runs,
/// else in a new Ghostty window.
fn resume<S: AsRef<str>>(dir: &str, title: &str, argv: &[S]) -> Result<(), String> {
    let argv: Vec<&str> = argv.iter().map(AsRef::as_ref).collect();
    if matches!(rex_cli::status(), rex_cli::Status::Up) {
        let label = rex::session_label(title, dir);
        let mut args = vec!["new", label.as_str(), "-c", dir, "--interactive", "--"];
        args.extend_from_slice(&argv);
        match rex_cli::output(&args) {
            // `rex new` prints the new session's id.
            Ok(out) => {
                return match out.split_whitespace().find(|w| w.starts_with("session:")) {
                    Some(id) => show_rex_session(id.trim_matches(|c: char| c == '"' || c == ',')),
                    None => command("open", &["-a", "Rex"]),
                };
            }
            Err(e) => eprintln!("ward: rex new failed, using Ghostty: {e}"),
        }
    }
    let line = argv.iter().map(|a| shell_quote(a)).collect::<Vec<_>>().join(" ");
    if ghostty_installed() { new_ghostty_window(dir, &line) } else { new_terminal_window(dir, &line) }
}

fn ghostty_installed() -> bool {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
    std::path::Path::new("/Applications/Ghostty.app").is_dir() || home.join("Applications/Ghostty.app").is_dir()
}

/// Runs `input` in `dir` in a new Terminal.app window: the fallback on a Mac without Ghostty.
fn new_terminal_window(dir: &str, input: &str) -> Result<(), String> {
    let line = format!("cd {} && {input}", shell_quote(dir));
    osascript(&format!("tell application \"Terminal\"\n  do script \"{}\"\n  activate\nend tell", applescript_escape(&line))).map(|_| ())
}

/// `pid`, its parent, and so on up to (not including) launchd.
fn ancestors(pid: u32) -> Vec<u32> {
    let mut chain = vec![pid];
    while chain.len() < 64 {
        let last = chain[chain.len() - 1];
        let Some(ppid) = capture("ps", &["-o", "ppid=", "-p", &last.to_string()]).and_then(|s| s.trim().parse::<u32>().ok()) else { break };
        if ppid <= 1 || chain.contains(&ppid) {
            break;
        }
        chain.push(ppid);
    }
    chain
}

/// A terminal app the rail drives by tty through AppleScript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum App {
    Ghostty,
    ITerm,
    Terminal,
}

impl App {
    /// The app of a `.app` bundle path, when the rail can drive it.
    fn of_bundle(bundle: &str) -> Option<App> {
        match bundle.rsplit('/').next()? {
            "Ghostty.app" => Some(App::Ghostty),
            "iTerm.app" | "iTerm2.app" => Some(App::ITerm),
            "Terminal.app" => Some(App::Terminal),
            _ => None,
        }
    }

    /// AppleScript that runs `body` on the tab whose tty is `tty` (Ghostty's terminal `t`,
    /// iTerm2's session `s` in tab `tb` of window `w`, Terminal.app's tab `t` of window `w`), and
    /// returns "ok", or "miss" when the app is not running or no tab has that tty.
    fn on_tty(self, tty: &str, body: &str) -> String {
        let tty = applescript_escape(tty);
        let (name, find) = match self {
            App::Ghostty => ("Ghostty", format!("repeat with t in terminals\n    if tty of t is \"{tty}\" then\n      {body}\n      return \"ok\"\n    end if\n  end repeat")),
            App::ITerm => (
                "iTerm",
                format!("repeat with w in windows\n    repeat with tb in tabs of w\n      repeat with s in sessions of tb\n        if tty of s is \"{tty}\" then\n          {body}\n          return \"ok\"\n        end if\n      end repeat\n    end repeat\n  end repeat"),
            ),
            App::Terminal => ("Terminal", format!("repeat with w in windows\n    repeat with t in tabs of w\n      if tty of t is \"{tty}\" then\n        {body}\n        return \"ok\"\n      end if\n    end repeat\n  end repeat")),
        };
        format!("if application \"{name}\" is not running then return \"miss\"\ntell application \"{name}\"\n  {find}\nend tell\nreturn \"miss\"")
    }

    /// The body that brings the matched tab to the front.
    fn focus(self) -> &'static str {
        match self {
            App::Ghostty => "focus t\n      activate",
            App::ITerm => "select w\n          select tb\n          select s\n          activate",
            App::Terminal => "set selected of t to true\n        set index of w to 1\n        activate",
        }
    }

    fn name(self) -> &'static str {
        match self {
            App::Ghostty => "Ghostty",
            App::ITerm => "iTerm2",
            App::Terminal => "Terminal.app",
        }
    }
}

/// Runs `body` on `app`'s tab on `tty`. `Ok(false)` when no tab has it.
fn on_tty(app: App, tty: &str, body: &str) -> Result<bool, String> {
    Ok(osascript(&app.on_tty(tty, body))?.trim() == "ok")
}

/// The terminal app whose tab runs `pid`: the `.app` among its ancestors. A tty in no app the rail
/// knows (tmux, ssh, an IDE) is tried as Ghostty, as before this lookup existed.
fn app_of(pid: u32) -> App {
    owning_app(pid).as_deref().and_then(App::of_bundle).unwrap_or(App::Ghostty)
}

/// Focuses the terminal tab on `pid`'s tty. `Ok(false)` when no tab has it.
fn focus_pid(pid: u32) -> Result<bool, String> {
    let Some(tty) = tty_of(pid) else { return Ok(false) };
    let app = app_of(pid);
    on_tty(app, &tty, app.focus())
}

/// The terminal that runs a process: a Rex block, or a terminal app's tab found by its tty.
#[derive(Debug)]
pub enum Terminal {
    Rex { session: String, block: String },
    App { app: App, tty: String },
}

/// The Rex block or the terminal tab that runs `pid`. Looking it up can take a second.
pub fn terminal_of(pid: u32) -> Result<Terminal, String> {
    match rex_block_of(pid) {
        Ok(Some(Jump::Rex { session, block })) => return Ok(Terminal::Rex { session, block }),
        Ok(_) => {}
        Err(e) => eprintln!("ward: rex lookup failed: {e}"),
    }
    let tty = tty_of(pid).ok_or("no terminal runs this session")?;
    Ok(Terminal::App { app: app_of(pid), tty })
}

/// `text` as an AppleScript expression for iTerm2's `write text`, with each control character
/// (Ctrl-S, ESC, CR) as `character id N`.
fn iterm_input(text: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut plain = String::new();
    for c in text.chars() {
        if c.is_control() {
            if !plain.is_empty() {
                parts.push(format!("\"{}\"", applescript_escape(&std::mem::take(&mut plain))));
            }
            parts.push(format!("(character id {})", c as u32));
        } else {
            plain.push(c);
        }
    }
    if !plain.is_empty() {
        parts.push(format!("\"{}\"", applescript_escape(&plain)));
    }
    parts.join(" & ")
}

/// Terminal.app's only input command, `do script`, presses Enter after its text, so the rail
/// could not check that Claude Code is idle before Enter.
const TERMINAL_APP_TYPING: &str = "Terminal.app cannot type without pressing Enter at once; open the session to type there";

/// Ctrl-S, then `text` as one bracketed paste: what Rex sends for [`Terminal::stash_and_paste`].
pub fn rex_paste(text: &str) -> String {
    format!("\u{13}\u{1b}[200~{text}\u{1b}[201~")
}

impl Terminal {
    /// Presses Ctrl-S, which stashes an unsent draft in Claude Code's input box (Claude puts it
    /// back after the next submit), then pastes `text`. A permission dialog ignores both
    /// (proof/w5/input-probe3.txt). `text` holds no control characters.
    pub fn stash_and_paste(&self, text: &str) -> Result<(), String> {
        match self {
            Terminal::Rex { session, block } => rex_cli::output(&["send", "-s", session, "-b", block, "--", &rex_paste(text)]).map(|_| ()),
            // Ghostty's `input text` is a paste.
            Terminal::App { app: App::Ghostty, tty } => in_tab(App::Ghostty, tty, &format!("send key \"s\" modifiers \"control\" to t\n      input text \"{}\" to t", applescript_escape(text))),
            // iTerm2's `write text … newline no` writes the bytes as typed and holds Enter back.
            Terminal::App { app: App::ITerm, tty } => in_tab(App::ITerm, tty, &format!("tell s to write text {} newline no", iterm_input(&rex_paste(text)))),
            Terminal::App { app: App::Terminal, .. } => Err(TERMINAL_APP_TYPING.into()),
        }
    }

    pub fn enter(&self) -> Result<(), String> {
        match self {
            Terminal::Rex { session, block } => rex_cli::output(&["send-key", "-s", session, "-b", block, "enter"]).map(|_| ()),
            Terminal::App { app: App::Ghostty, tty } => in_tab(App::Ghostty, tty, "send key \"enter\" to t"),
            Terminal::App { app: App::ITerm, tty } => in_tab(App::ITerm, tty, &format!("tell s to write text {} newline no", iterm_input("\r"))),
            Terminal::App { app: App::Terminal, .. } => Err(TERMINAL_APP_TYPING.into()),
        }
    }
}

/// Runs AppleScript `body` on `app`'s tab on `tty`, or says that no tab has it.
fn in_tab(app: App, tty: &str, body: &str) -> Result<(), String> {
    if on_tty(app, tty, body)? { Ok(()) } else { Err(format!("no {} tab runs this session", app.name())) }
}

fn new_ghostty_window(dir: &str, input: &str) -> Result<(), String> {
    let script = format!(
        r#"tell application "Ghostty"
  set cfg to new surface configuration
  set initial working directory of cfg to "{}"
  set initial input of cfg to "{}" & linefeed
  new window with configuration cfg
  activate
end tell"#,
        applescript_escape(dir),
        applescript_escape(input),
    );
    osascript(&script).map(|_| ())
}

/// `/dev/ttys012` for a process with a terminal.
fn tty_of(pid: u32) -> Option<String> {
    let out = capture("ps", &["-o", "tty=", "-p", &pid.to_string()])?;
    let tty = out.trim();
    // No terminal: `??` on macOS, `?` on Linux.
    (!tty.is_empty() && tty != "??" && tty != "?").then(|| format!("/dev/{tty}"))
}

fn alive(pid: u32) -> bool {
    capture("ps", &["-o", "pid=", "-p", &pid.to_string()]).is_some_and(|s| !s.trim().is_empty())
}

/// The `opencode` process that runs `session` in `dir`, when the rail can tell which one.
fn opencode_process(session: &str, dir: &str) -> Option<u32> {
    let procs: Vec<(u32, String)> = processes_in_dir("opencode", dir)
        .into_iter()
        .map(|pid| (pid, capture("ps", &["-o", "command=", "-p", &pid.to_string()]).unwrap_or_default().trim().to_owned()))
        .collect();
    pick_process(&procs, session)
}

/// Picks the process for `session` from the (pid, command line) of each candidate in its folder.
/// One candidate is the session. Of several, only one whose command line names the session
/// qualifies; otherwise the rail does not guess.
fn pick_process(procs: &[(u32, String)], session: &str) -> Option<u32> {
    if let [(pid, _)] = procs {
        return Some(*pid);
    }
    // A whole word, so `ses_a` never matches `ses_ab`; `--session=ses_a` counts too.
    let names = |cmd: &str| cmd.split(|c: char| c.is_whitespace() || c == '=').any(|w| w == session);
    match procs.iter().filter(|(_, cmd)| names(cmd)).collect::<Vec<_>>().as_slice() {
        [(pid, _)] => Some(*pid),
        _ => None,
    }
}

/// Processes named `name` with a terminal whose working directory is `dir`.
fn processes_in_dir(name: &str, dir: &str) -> Vec<u32> {
    let Some(list) = capture("ps", &["-axo", "pid=,tty=,comm="]) else { return Vec::new() };
    list.lines()
        .filter_map(|l| {
            let mut parts = l.split_whitespace();
            let pid: u32 = parts.next()?.parse().ok()?;
            let tty = parts.next()?;
            let comm = parts.collect::<Vec<_>>().join(" ");
            (tty != "??" && comm.rsplit('/').next() == Some(name)).then_some(pid)
        })
        .filter(|pid| cwd_of(*pid).is_some_and(|c| same_dir(&c, dir)))
        .collect()
}

fn cwd_of(pid: u32) -> Option<String> {
    let out = capture("lsof", &["-a", "-d", "cwd", "-p", &pid.to_string(), "-Fn"])?;
    out.lines().find_map(|l| l.strip_prefix('n')).map(str::to_owned)
}

/// macOS reports `/tmp/x` as `/private/tmp/x` in some places.
fn same_dir(a: &str, b: &str) -> bool {
    let norm = |p: &str| p.trim_end_matches('/').trim_start_matches("/private").to_owned();
    norm(a) == norm(b)
}

/// The `.app` bundle of the first ancestor that lives in one.
fn owning_app(pid: u32) -> Option<String> {
    let mut pid = pid;
    for _ in 0..32 {
        let out = capture("ps", &["-o", "ppid=,comm=", "-p", &pid.to_string()])?;
        let line = out.trim();
        let (ppid, comm) = line.split_once(char::is_whitespace)?;
        if let Some(i) = comm.find(".app/") {
            return Some(comm[..i + 4].to_owned());
        }
        pid = ppid.trim().parse().ok().filter(|p: &u32| *p > 1)?;
    }
    None
}

fn osascript(script: &str) -> Result<String, String> {
    let mut cmd = Command::new("osascript");
    cmd.args(["-e", script]);
    let done = run_within(cmd, SCRIPT_DEADLINE, OUTPUT_CAP).map_err(|e| format!("osascript: {e}"))?;
    if done.status.success() { Ok(done.stdout) } else { Err(done.stderr.trim().to_owned()) }
}

fn capture(cmd: &str, args: &[&str]) -> Option<String> {
    let mut c = Command::new(cmd);
    c.args(args);
    let done = run_within(c, LOOKUP_DEADLINE, OUTPUT_CAP).ok()?;
    done.status.success().then_some(done.stdout)
}

fn command(cmd: &str, args: &[&str]) -> Result<(), String> {
    let mut c = Command::new(cmd);
    c.args(args);
    let done = run_within(c, OPEN_DEADLINE, OUTPUT_CAP).map_err(|e| format!("{cmd}: {e}"))?;
    if done.status.success() { Ok(()) } else { Err(format!("{cmd} exited with {}", done.status)) }
}

fn applescript_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Single-quotes a shell word. Session ids are plain, but a name could hold anything.
fn shell_quote(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) { s.to_owned() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_jump_while_one_runs_is_dropped_so_clicks_do_not_pile_up() {
        static GATE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(one_at_a_time(&GATE, move || {
            rx.recv().ok();
        }));
        assert!(!one_at_a_time(&GATE, || panic!("must not run")), "a click while a jump runs starts nothing");
        tx.send(()).unwrap();
        let start = std::time::Instant::now();
        while GATE.load(std::sync::atomic::Ordering::SeqCst) {
            assert!(start.elapsed() < std::time::Duration::from_secs(30));
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (done, ran) = std::sync::mpsc::channel();
        assert!(one_at_a_time(&GATE, move || done.send(()).unwrap()), "after it ends, the next click runs");
        ran.recv_timeout(std::time::Duration::from_secs(30)).expect("it ran");
    }

    #[test]
    fn a_session_in_another_config_dir_resumes_with_that_dir() {
        assert_eq!(claude_argv(&None, &["--resume", "s1"]), ["claude", "--resume", "s1"]);
        let t3 = Some("/Users/me/.claude-t3".to_owned());
        assert_eq!(claude_argv(&t3, &["attach", "bg1"]), ["env", "CLAUDE_CONFIG_DIR=/Users/me/.claude-t3", "claude", "attach", "bg1"]);
    }

    #[test]
    fn shell_quote_keeps_plain_ids_and_quotes_the_rest() {
        assert_eq!(shell_quote("ses_ab12-3"), "ses_ab12-3");
        assert_eq!(shell_quote("auth refactor"), "'auth refactor'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn applescript_strings_escape_quotes_and_backslashes() {
        assert_eq!(applescript_escape(r#"a"b\c"#), r#"a\"b\\c"#);
    }

    /// Opens a real Ghostty window, finds it again by tty and focuses it, then closes it.
    /// Run with `cargo test -p ward-app -- --ignored live_ghostty`.
    #[test]
    #[ignore = "opens a Ghostty window"]
    fn live_ghostty_opens_a_window_then_focuses_it_by_tty() {
        let dir = "/tmp/ward-jump-test";
        std::fs::create_dir_all(dir).unwrap();
        new_ghostty_window(dir, "echo rail-jump-ok").expect("new window");
        std::thread::sleep(std::time::Duration::from_secs(2));

        let find = format!(
            "tell application \"Ghostty\"\n  repeat with t in terminals\n    if working directory of t is \"{dir}\" then return tty of t\n  end repeat\nend tell\nreturn \"\""
        );
        let tty = osascript(&find).unwrap().trim().to_owned();
        assert!(tty.starts_with("/dev/tty"), "the new terminal has a tty: {tty:?}");

        // The shell in that terminal is the process a jump looks for.
        let ps = capture("ps", &["-t", tty.trim_start_matches("/dev/"), "-o", "pid="]).unwrap();
        let pid: u32 = ps.split_whitespace().next().unwrap().parse().unwrap();
        assert_eq!(focus_pid(pid), Ok(true));

        let close = format!(
            "tell application \"Ghostty\"\n  repeat with t in terminals\n    if tty of t is \"{tty}\" then close t\n  end repeat\nend tell"
        );
        osascript(&close).unwrap();
    }

    /// Types a prompt the way the rail does into a real Ghostty terminal that runs `cat -v`, and
    /// reads what the program got: Ctrl-S, the text as a bracketed paste, then Enter.
    /// Run with `cargo test -p ward-app -- --ignored live_ghostty_prompt`.
    #[test]
    #[ignore = "opens a Ghostty window"]
    fn live_ghostty_prompt_sends_ctrl_s_a_paste_and_enter() {
        let dir = "/tmp/ward-prompt-test";
        let out = format!("{dir}/got.txt");
        std::fs::create_dir_all(dir).unwrap();
        let _ = std::fs::remove_file(&out);
        // A tty in raw mode keeps the keys as bytes; `cat -v` makes them visible.
        new_ghostty_window(dir, &format!("printf '\\033[?2004h'; stty raw -echo; cat -uv > {out}")).expect("new window");
        std::thread::sleep(std::time::Duration::from_secs(2));
        let find = format!("tell application \"Ghostty\"\n  repeat with t in terminals\n    if working directory of t is \"{dir}\" then return tty of t\n  end repeat\nend tell\nreturn \"\"");
        let tty = osascript(&find).unwrap().trim().to_owned();
        assert!(tty.starts_with("/dev/tty"), "{tty:?}");
        let terminal = Terminal::App { app: App::Ghostty, tty: tty.clone() };
        terminal.stash_and_paste("run the tests").unwrap();
        terminal.enter().unwrap();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let close = format!("tell application \"Ghostty\"\n  repeat with t in terminals\n    if tty of t is \"{tty}\" then close t\n  end repeat\nend tell");
        let got = std::fs::read_to_string(&out).unwrap_or_default();
        osascript(&close).ok();
        eprintln!("live_ghostty_prompt: the program read {got:?}");
        assert!(got.starts_with("^S"), "Ctrl-S first: {got:?}");
        assert!(got.contains("^[[200~run the tests^[[201~"), "one bracketed paste: {got:?}");
        assert!(got.ends_with("^M"), "then Enter: {got:?}");
    }

    #[test]
    fn the_ancestor_chain_starts_at_the_process_and_climbs_to_its_parents() {
        let me = std::process::id();
        let chain = ancestors(me);
        assert_eq!(chain[0], me);
        let parent: u32 = capture("ps", &["-o", "ppid=", "-p", &me.to_string()]).unwrap().trim().parse().unwrap();
        assert_eq!(chain.get(1), Some(&parent).filter(|p| **p > 1));
        assert!(!chain.contains(&1), "launchd is never a terminal's process");
    }

    /// Finds the probe in the `rail-rex-test` Rex session (a program that reports a blocked
    /// permission, `proof/scripts/rex-probe.sh`), maps its pid to its block with the code a click
    /// uses, and focuses that block. Reads and focuses only that session.
    /// Run with `cargo test -p ward-app -- --ignored live_rex`.
    #[test]
    #[ignore = "needs the rail-rex-test Rex session with a probe; focuses a block and opens Rex"]
    fn live_rex_maps_the_probe_pid_to_its_block_and_focuses_it() {
        assert!(matches!(rex_cli::status(), rex_cli::Status::Up), "the Rex server runs");
        let blocks = rex_cli::block_pids(|_, label| label == "rail-rex-test").expect("block pids");
        assert!(!blocks.is_empty(), "the rail-rex-test session has blocks");
        let session = &blocks[0].session;
        assert!(blocks.iter().all(|b| &b.session == session), "only the test session is read");

        // The probe's record, as the feed reads it.
        let probe = blocks.iter().find_map(|b| {
            let status = rex_cli::json(&["block", "call", "program_status", "-s", &b.session, "-b", &b.block]).ok()?;
            let record = status.pointer("/records/0")?;
            let waits = record.get("state")?.as_str()? == "blocked" && record.get("kind")?.as_str()? == "permission";
            let pid = u32::try_from(record.pointer("/owner/pid")?.as_u64()?).ok()?;
            (waits && record.get("app")?.as_str()? == "probe").then(|| (b.block.clone(), pid))
        });
        let (block, pid) = probe.expect("a probe waits for permission in rail-rex-test");

        let jump = rex::block_for_chain(&ancestors(pid), &blocks);
        assert_eq!(jump, Some(Jump::Rex { session: session.clone(), block: block.clone() }));
        focus_rex(session, &block).expect("rex focus, then show the session in Rex");
        let shown = osascript(r#"tell application "Rex" to return name of current session"#).expect("Rex current session");
        assert_eq!(shown.trim(), "rail-rex-test", "the Rex app shows the probe's session");
        eprintln!("live_rex: pid {pid} -> {session} {block}, focused, Rex shows {}", shown.trim());
    }

    #[test]
    fn a_lone_opencode_in_the_folder_is_the_session() {
        assert_eq!(pick_process(&[(41, "opencode".into())], "ses_a"), Some(41));
    }

    #[test]
    fn several_in_the_folder_pick_the_one_started_with_the_session_id() {
        let procs = [(41, "opencode".to_owned()), (42, "/opt/homebrew/bin/opencode -s ses_b".into()), (43, "opencode -s ses_a".into())];
        assert_eq!(pick_process(&procs, "ses_a"), Some(43));
        assert_eq!(pick_process(&procs, "ses_b"), Some(42));
    }

    #[test]
    fn several_with_no_clear_match_do_not_guess() {
        let plain = [(41, "opencode".to_owned()), (42, "opencode".into())];
        assert_eq!(pick_process(&plain, "ses_a"), None, "no command line names the session");
        let twice = [(41, "opencode -s ses_a".to_owned()), (42, "opencode --session ses_a".into())];
        assert_eq!(pick_process(&twice, "ses_a"), None, "two name it");
        assert_eq!(pick_process(&[], "ses_a"), None);
    }

    #[test]
    fn the_terminal_app_is_read_from_the_bundle_that_owns_the_shell() {
        assert_eq!(App::of_bundle("/System/Applications/Utilities/Terminal.app"), Some(App::Terminal));
        assert_eq!(App::of_bundle("/Applications/iTerm.app"), Some(App::ITerm));
        assert_eq!(App::of_bundle("/Applications/Ghostty.app"), Some(App::Ghostty));
        assert_eq!(App::of_bundle("/Applications/Visual Studio Code.app"), None);
    }

    #[test]
    fn terminal_app_refuses_to_type_a_prompt_because_it_cannot_hold_enter_back() {
        // `do script` always presses Enter after its text, so the rail could not check that
        // Claude Code is still idle before Enter. Nothing is typed.
        let t = Terminal::App { app: App::Terminal, tty: "/dev/ttys999".into() };
        let e = t.stash_and_paste("run the tests").unwrap_err();
        assert!(e.contains("Terminal.app"), "{e}");
        assert!(t.enter().is_err());
    }

    #[test]
    fn iterm_types_ctrl_s_and_one_bracketed_paste_with_no_enter_and_enter_alone() {
        let paste = iterm_input(&rex_paste("say \"hi\""));
        assert_eq!(paste, r#"(character id 19) & (character id 27) & "[200~say \"hi\"" & (character id 27) & "[201~""#);
        assert_eq!(iterm_input("\r"), "(character id 13)");
    }

    /// Opens a Terminal.app window of its own, finds its shell by tty, and checks that a jump
    /// focuses it and a prompt is refused. Closes only the windows it opened (with Terminal.app's
    /// launch window when the test launched it), then quits Terminal.app if the test launched it.
    /// Run with `cargo test -p ward-app --lib -- --ignored live_terminal_app`.
    #[test]
    #[ignore = "opens a Terminal.app window"]
    fn live_terminal_app_jump_focuses_its_own_window_by_tty() {
        let was_running = osascript(r#"return application "Terminal" is running"#).unwrap().trim() == "true";
        // `do script ""` opens a new window of its own with a login shell.
        let tty = osascript("tell application \"Terminal\"\n  set t to do script \"\"\n  delay 1\n  return tty of t\nend tell").unwrap().trim().to_owned();
        // Launched by this test, Terminal.app also opens its default window: that one is ours too.
        let ours: Vec<String> = if was_running {
            vec![tty.clone()]
        } else {
            osascript("tell application \"Terminal\" to get tty of selected tab of every window").unwrap_or_default().trim().split(", ").map(str::to_owned).collect()
        };
        let close = || {
            for t in &ours {
                let _ = osascript(&format!("tell application \"Terminal\"\n  repeat with w in windows\n    if tty of selected tab of w is \"{t}\" then close w saving no\n  end repeat\nend tell"));
            }
            if !was_running {
                let _ = osascript(r#"tell application "Terminal" to if (count of windows) is 0 then quit"#);
            }
        };
        let outcome = std::panic::catch_unwind(|| {
            assert!(tty.starts_with("/dev/ttys"), "the new tab has a tty: {tty:?}");
            let ps = capture("ps", &["-t", tty.trim_start_matches("/dev/"), "-o", "pid=,comm="]).unwrap();
            eprintln!("live_terminal_app: {tty} runs\n{ps}");
            let shell: u32 = ps.lines().find(|l| l.contains("sh")).and_then(|l| l.split_whitespace().next()).unwrap().parse().unwrap();
            let terminal = terminal_of(shell).expect("a terminal");
            assert!(matches!(&terminal, Terminal::App { app: App::Terminal, tty: t } if *t == tty), "found as Terminal.app by tty");
            assert_eq!(focus_pid(shell), Ok(true), "the jump focused it");
            let front = osascript("tell application \"Terminal\" to return tty of selected tab of front window").unwrap();
            assert_eq!(front.trim(), tty, "its tab is the front one");
            assert!(terminal.stash_and_paste("x").is_err(), "a prompt is refused, not typed");
            eprintln!("live_terminal_app: shell {shell} on {tty}: terminal_of = Terminal.app, focus_pid = Ok(true), front tab = {}", front.trim());
        });
        close();
        outcome.unwrap();
    }

    #[test]
    fn private_tmp_matches_tmp() {
        assert!(same_dir("/private/tmp/x/", "/tmp/x"));
        assert!(!same_dir("/tmp/x", "/tmp/y"));
    }
}
