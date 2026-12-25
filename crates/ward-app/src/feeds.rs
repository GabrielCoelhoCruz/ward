//! Background threads that read each tool and apply what they read to the board.

use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};

use base64::Engine;
use ward_core::problem::{self, Unreachable};
use ward_core::{Board, Delivery, Health, Millis, Outgoing, Problem, Tool, claude, opencode, rex};
use serde_json::Value;

use crate::rex_cli;

/// Runs a change on the board, on the UI thread.
pub type Sink = Arc<dyn Fn(Box<dyn FnOnce(&mut Board, Millis) + Send>) + Send + Sync>;

pub use ward_core::now_ms;

/// Starts one thread for each feed in `tools`. `optional`: Rex and T3 Code run because no
/// `--feeds` was given, so a Mac without them hears nothing about them.
pub fn start(sink: Sink, tools: &[Tool], optional: bool) {
    for &tool in tools {
        let sink = sink.clone();
        let (name, run): (&str, Box<dyn FnOnce(Sink) + Send>) = match tool {
            Tool::OpenCode => ("rail-opencode", Box::new(opencode_loop)),
            Tool::Claude => ("rail-claude", Box::new(claude_loop)),
            Tool::Rex => ("rail-rex", Box::new(move |sink| rex_loop(sink, optional))),
            Tool::T3 => ("rail-t3", Box::new(move |sink| crate::t3_feed::run(sink, optional))),
            Tool::Capy => ("rail-capy", Box::new(crate::capy_feed::run)),
            // No feed: Codex rows come only from its hook, through the hook server.
            Tool::Codex => continue,
            Tool::Demo => continue,
        };
        std::thread::Builder::new().name(name.into()).spawn(move || run(sink)).ok();
    }
}

/// Runs a callback once the rail's next frame is on screen, with the board that frame drew, its
/// clock, whether the panel was open, and how the frame ended (`OverlayHandle::after_presented`).
pub type OnPresented = Arc<dyn Fn(Box<dyn FnOnce(&Board, Millis, bool, rune::PresentedOutcome) + Send>) + Send + Sync>;

/// `WARD_TRACE=<file>`: `sink`, which also appends lines to the file for latency runs. For
/// each ask, one when it first reaches the board (the wall clock then, the ask's own `since`, its
/// kind and its summary's length in bytes, never the summary itself),
/// and one `drawn` line when the first frame after that is on screen (the display's scanout time,
/// or `clock=callback` when Rune could not read it), with the row's place among the board's rows
/// (`row=`; the closed strip draws the first nine) and whether the panel was open. Without the
/// variable, `sink` itself.
pub fn traced(sink: Sink, presented: OnPresented) -> Sink {
    match std::env::var_os("WARD_TRACE").filter(|v| !v.is_empty()) {
        Some(file) => traced_to(sink, std::path::Path::new(&file), presented),
        None => sink,
    }
}

fn traced_to(sink: Sink, file: &std::path::Path, presented: OnPresented) -> Sink {
    let seen = Arc::new(std::sync::Mutex::new(BTreeSet::<String>::new()));
    let file = file.to_owned();
    Arc::new(move |change| {
        let (seen, file, presented) = (seen.clone(), file.clone(), presented.clone());
        sink(Box::new(move |b, now| {
            change(b, now);
            let at = now_ms();
            let mut seen = seen.lock().unwrap_or_else(|p| p.into_inner());
            let mut lines = String::new();
            let mut new: Vec<(Tool, String, String)> = Vec::new();
            for tool in Tool::ALL {
                for key in b.keys(tool) {
                    for ask in b.get(&key).map(|s| s.asks.as_slice()).unwrap_or_default() {
                        if seen.insert(format!("{tool:?}/{}/{}", key.id, ask.id)) {
                            // The ask's kind and length, never its text: a summary can hold a command's secrets.
                            let kind = format!("{:?}", ask.kind).to_lowercase();
                            lines.push_str(&format!("{at} tool={} session={} ask={} since={} kind={kind} len={}\n", format!("{tool:?}").to_lowercase(), key.id, ask.id, ask.since, ask.summary.len()));
                            new.push((tool, key.id.clone(), ask.id.clone()));
                        }
                    }
                }
            }
            append(&file, &lines);
            if !new.is_empty() {
                presented(Box::new(move |b, now, open, outcome| {
                    let (at, clock) = match outcome {
                        rune::PresentedOutcome::Presented(Some(at)) => (at, "scanout"),
                        rune::PresentedOutcome::Presented(None) => (std::time::Instant::now(), "callback"),
                        rune::PresentedOutcome::Discarded => (std::time::Instant::now(), "discarded"),
                    };
                    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().saturating_sub(std::time::Instant::now().saturating_duration_since(at));
                    let rows = b.rows(now);
                    let mut lines = String::new();
                    for (tool, session, ask) in new {
                        let row = rows.iter().position(|s| s.key.tool == tool && s.key.id == session).map_or("none".to_owned(), |i| i.to_string());
                        lines.push_str(&format!("{} drawn tool={} session={session} ask={ask} clock={clock} row={row} open={open}\n", epoch.as_millis(), format!("{tool:?}").to_lowercase()));
                    }
                    append(&file, &lines);
                }));
            }
        }));
    })
}

fn append(file: &std::path::Path, lines: &str) {
    if !lines.is_empty()
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file)
    {
        let _ = std::io::Write::write_all(&mut f, lines.as_bytes());
    }
}

fn set_health(sink: &Sink, tool: Tool, up: Result<(), Problem>) {
    sink(Box::new(move |b, now| apply_health(b, tool, up, now)));
}

/// Records a feed's health. Keeps the first failure time while the feed stays down, and takes
/// the newest reason, so the panel names what is wrong now.
pub(crate) fn apply_health(b: &mut Board, tool: Tool, up: Result<(), Problem>, now: Millis) {
    match (up, b.health(tool)) {
        (Ok(()), Health::Live { .. }) => {}
        (Ok(()), _) => b.set_health(tool, Health::Live { since: now }),
        (Err(reason), Health::Down { since, reason: old }) if old != reason => b.set_health(tool, Health::Down { since, reason }),
        (Err(_), Health::Down { .. }) => {}
        (Err(reason), _) => b.set_health(tool, Health::Down { since: now, reason }),
    }
}

// ---------------------------------------------------------------- Claude Code

/// How often the feed looks at each config dir's session and job files. A look starts no process.
const CLAUDE_LOOK: Duration = Duration::from_millis(500);
/// A dir whose files did not change is still read this often, for anything its files miss.
const CLAUDE_SAFETY: Duration = Duration::from_secs(30);
/// The safety interval of a quiet dir: one with no session or job file, or whose last safety read
/// printed what the read before it printed. The 500 ms look still catches each file change.
const CLAUDE_SAFETY_QUIET: Duration = Duration::from_secs(300);
/// A dir whose last two reads hung rests this long before the next one, even when its files change:
/// the dirs are read one after another, so each hang holds up the others. Doubles at each further
/// hang. A dir with no other to hold up never rests.
const CLAUDE_HUNG_PAUSE: Duration = Duration::from_secs(30);
/// The longest rest: one dir that hangs then holds up the others about 10 s in 130. Until its next
/// good read its rows are stale, so the rail cannot answer their asks; a longer rest would only
/// draw that out.
const CLAUDE_HUNG_PAUSE_MAX: Duration = Duration::from_secs(120);

/// Runs `claude agents` for a config dir only when that dir's session or job files say its answer
/// changed, or its safety interval passed; other dirs keep their last answer. Each `claude agents`
/// costs about 0.1 s of CPU and 130 MB at its peak, so a poll on a timer cost ~10% of a core
/// (proof/review-2026-12-06/perf/report.md).
fn claude_loop(sink: Sink) {
    let mut watched = HashMap::new();
    loop {
        let mut wait = CLAUDE_LOOK;
        match read_claude(&mut watched) {
            Ok(Some(read)) => sink(Box::new(move |b, now| apply_claude(b, read, now))),
            Ok(None) => {}
            Err(reason) => {
                set_health(&sink, Tool::Claude, Err(reason));
                wait = CLAUDE_SAFETY;
            }
        }
        std::thread::sleep(wait);
    }
}

/// One read of every config dir, as of `taken`: when the feed looked at their files, before it
/// ran any `claude agents`.
pub(crate) struct ClaudeRead {
    pub snapshots: claude::Snapshots,
    /// The sessions T3 Code runs, which T3 Code shows.
    pub t3: BTreeSet<String>,
    pub taken: Millis,
}

/// Puts a read on the board. The board judges it as of when it was taken: an ask that arrived
/// after that is news the read could not show.
pub(crate) fn apply_claude(b: &mut Board, read: ClaudeRead, now: Millis) {
    let up = claude::apply_snapshots_hiding(b, &read.snapshots, &read.t3, read.taken.min(now)).map_err(|e| Problem::from(e.to_string()));
    apply_health(b, Tool::Claude, up, now);
    // Asks answered in the terminal: their hooks exit with no output.
    if let Some(server) = crate::claude_hook::server() {
        server.pass_dropped(b);
    }
}

/// A hung `claude agents` must not freeze the feed: past this, the read fails and the rows go stale.
const CLAUDE_DEADLINE: Duration = Duration::from_secs(10);

/// The Claude Code config dirs on this Mac: `~/.claude`, the rail's own `CLAUDE_CONFIG_DIR`,
/// and each `~/.claude-*` folder that holds running sessions (`claude::config_dirs`).
pub(crate) fn claude_dirs() -> Vec<claude::ConfigDir> {
    let home = std::env::var("HOME").unwrap_or_default();
    let found: Vec<(String, bool)> = std::fs::read_dir(&home)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            name.starts_with(".claude").then(|| (name, e.path().join("sessions").is_dir()))
        })
        .collect();
    let env = std::env::var("CLAUDE_CONFIG_DIR").ok();
    claude::config_dirs(&home, env.as_deref(), &found)
}

pub(crate) fn config_path(dir: &claude::ConfigDir) -> PathBuf {
    match dir {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".claude"),
    }
}

/// One `sessions/<pid>.json`, as far as `claude agents` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct WatchedSession {
    file: String,
    session: String,
    status: Option<String>,
    /// Its process runs: a session that crashed leaves its file behind.
    alive: bool,
}

/// What the feed watches in one config dir: it changes when `claude agents` would answer
/// differently. Sessions T3 Code runs are left out (T3 Code shows them), and only listed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct WatchState {
    sessions: Vec<WatchedSession>,
    /// Each background job's `state.json`, and the daemon's `roster.json`, with when it changed.
    jobs: Vec<(String, u128)>,
    t3: Vec<String>,
}

/// Reads `config`'s session files and the change times of its job files. No process runs.
fn watch_state(config: &std::path::Path) -> WatchState {
    let mut state = WatchState::default();
    let files = std::fs::read_dir(config.join("sessions")).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "json"));
    for entry in files {
        let file = entry.file_name().to_string_lossy().into_owned();
        let parsed = std::fs::read_to_string(entry.path()).ok().and_then(|t| claude::session_file(&t));
        if let Some(f) = &parsed
            && f.entrypoint.as_deref() == Some("t3-code")
        {
            state.t3.push(f.session_id.clone());
            continue;
        }
        let alive = file.trim_end_matches(".json").parse::<i32>().is_ok_and(process_runs);
        let (session, status) = parsed.map(|f| (f.session_id, f.status)).unwrap_or_default();
        state.sessions.push(WatchedSession { file, session, status, alive });
    }
    let changed = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos());
    let jobs = std::fs::read_dir(config.join("jobs")).into_iter().flatten().flatten().map(|e| e.path().join("state.json"));
    for path in jobs.chain([config.join("daemon/roster.json")]) {
        if let Some(t) = changed(&path) {
            state.jobs.push((path.to_string_lossy().into_owned(), t));
        }
    }
    state.sessions.sort_by(|a, b| a.file.cmp(&b.file));
    state.jobs.sort();
    state.t3.sort();
    state
}

/// `pid` runs (perhaps as another user).
#[allow(unsafe_code)]
fn process_runs(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    pid > 0 && (unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// One config dir's last read.
#[derive(Default)]
struct Watched {
    state: Option<WatchState>,
    at: Millis,
    out: Option<Result<String, String>>,
    /// The last read of unchanged files printed what the read before it printed.
    steady: bool,
    /// Its files changed since the last read, even if they changed back.
    changed: bool,
    /// How many reads in a row hung, up to the last.
    hangs: u32,
    /// When the last read ended.
    ended: Millis,
}

impl Watched {
    /// The dir needs a new `claude agents`: never read, its files changed, or its safety interval
    /// passed (long when the dir is quiet). Never while it rests after reads that hung.
    fn due(&self, state: &WatchState, now: Millis) -> bool {
        // A clock set back ends the rest rather than stretching it.
        if now.checked_sub(self.ended).is_some_and(|rested| rested < self.pause().as_millis() as Millis) {
            return false;
        }
        let quiet = self.steady || (state.sessions.is_empty() && state.jobs.is_empty());
        let interval = if quiet { CLAUDE_SAFETY_QUIET } else { CLAUDE_SAFETY };
        self.changed || self.state.as_ref() != Some(state) || now.saturating_sub(self.at) >= interval.as_millis() as Millis
    }

    /// Keeps a read of `state` taken at `at` that printed `out`.
    fn record(&mut self, state: WatchState, at: Millis, out: Result<String, String>) {
        self.steady = self.state.as_ref() == Some(&state) && self.out.as_ref() == Some(&out);
        (self.state, self.at, self.out, self.changed) = (Some(state), at, Some(out), false);
    }

    /// Notes that the read just kept ended at `now` after `took`. Any failed read that took the
    /// whole deadline counts as a hang, whatever its error says.
    fn rest(&mut self, took: Duration, now: Millis) {
        let hung = took >= CLAUDE_DEADLINE && matches!(self.out, Some(Err(_)));
        self.ended = now;
        self.hangs = if hung { self.hangs.saturating_add(1) } else { 0 };
    }

    /// The rest its hangs call for: none after a single one, which may be just a slow read.
    fn pause(&self) -> Duration {
        match self.hangs {
            0 | 1 => Duration::ZERO,
            n => CLAUDE_HUNG_PAUSE.saturating_mul(1 << (n - 2).min(8)).min(CLAUDE_HUNG_PAUSE_MAX),
        }
    }
}

/// Takes one look at `dirs` into what the feed keeps of each.
fn looked(watched: &mut HashMap<claude::ConfigDir, Watched>, dirs: &[(claude::ConfigDir, WatchState)]) {
    watched.retain(|d, _| dirs.iter().any(|(k, _)| k == d));
    for (dir, state) in dirs {
        let Some(w) = watched.get_mut(dir) else { continue };
        w.changed |= w.state.as_ref() != Some(state);
        if dirs.len() == 1 {
            w.hangs = 0;
        }
    }
}

/// Looks at every config dir and runs `claude agents --json --all` for each one that is due (as if
/// from a shell with that `CLAUDE_CONFIG_DIR`, none for the default dir). `None` when no dir is due.
fn read_claude(watched: &mut HashMap<claude::ConfigDir, Watched>) -> Result<Option<ClaudeRead>, Problem> {
    let bin = find_on_path("claude").ok_or_else(problem::claude_missing)?;
    let taken = now_ms();
    let dirs: Vec<(claude::ConfigDir, WatchState)> = claude_dirs().into_iter().map(|d| (d.clone(), watch_state(&config_path(&d)))).collect();
    looked(watched, &dirs);
    if !dirs.iter().any(|(d, state)| watched.get(d).is_none_or(|w| w.due(state, taken))) {
        return Ok(None);
    }
    let mut t3 = BTreeSet::new();
    let mut snapshots = Vec::new();
    for (dir, state) in dirs {
        t3.extend(state.t3.iter().cloned());
        let w = watched.entry(dir.clone()).or_default();
        if w.due(&state, taken) {
            let mut cmd = Command::new(&bin);
            cmd.args(["agents", "--json", "--all"]);
            match &dir {
                Some(dir) => cmd.env("CLAUDE_CONFIG_DIR", dir),
                None => cmd.env_remove("CLAUDE_CONFIG_DIR"),
            };
            let started = Instant::now();
            w.record(state, taken, stdout_within(cmd, CLAUDE_DEADLINE).map_err(|e| format!("claude agents: {e}")));
            w.rest(started.elapsed(), now_ms());
        }
        snapshots.push((dir, w.out.clone().expect("read above")));
    }
    Ok(Some(ClaudeRead { snapshots, t3, taken }))
}

/// Runs `cmd` and returns its stdout, or an error when it fails or runs past `deadline` (then it
/// is killed).
fn stdout_within(cmd: Command, deadline: Duration) -> Result<String, String> {
    let done = run_within(cmd, deadline, OUTPUT_CAP)?;
    if !done.status.success() {
        return Err(format!("exited with {}", done.status));
    }
    Ok(done.stdout)
}

/// The most a command may print on stdout, or on stderr, before the rail stops it.
pub(crate) const OUTPUT_CAP: usize = 8 << 20;

/// What a command printed, and how it exited.
#[derive(Debug)]
pub(crate) struct Done {
    pub status: std::process::ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

/// Runs `cmd` with no stdin. Kills it, and fails, when it runs past `deadline` or prints more
/// than `cap` bytes on stdout or stderr, so no caller waits forever or holds unbounded output.
/// Every subprocess of the rail goes through here.
pub(crate) fn run_within(mut cmd: Command, deadline: Duration, cap: usize) -> Result<Done, String> {
    let end = Instant::now() + deadline;
    let mut child = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
    // Read while it runs: a full pipe would block the command. Each reader stops one byte past the
    // cap, so it hands back early when the command prints too much. The feed blocks on the readers,
    // not on a timer: a pipe ends when the command exits.
    let (tx, rx) = mpsc::channel();
    for (stream, pipe) in [(0, child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>)), (1, child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>))] {
        let tx = tx.clone();
        let pipe = pipe.ok_or("no pipe")?;
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = tx.send((stream, pipe.take(cap as u64 + 1).read_to_end(&mut buf).map(|_| buf)));
        });
    }
    drop(tx);
    let stop = |child: &mut std::process::Child, why: String| {
        child.kill().ok();
        child.wait().ok();
        Err(why)
    };
    let mut got: [Option<Vec<u8>>; 2] = [None, None];
    while got.iter().any(Option::is_none) {
        // A process the command left behind can hold a pipe open; the deadline covers that too.
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok((_, Ok(buf))) if buf.len() > cap => return stop(&mut child, format!("printed more than {cap} bytes")),
            Ok((i, Ok(buf))) => got[i] = Some(buf),
            Ok((_, Err(e))) => return stop(&mut child, e.to_string()),
            Err(_) => return stop(&mut child, format!("no answer in {} s", deadline.as_secs_f32())),
        }
    }
    // Both pipes ended, so the command has exited or is about to.
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if Instant::now() >= end => return stop(&mut child, format!("no answer in {} s", deadline.as_secs_f32())),
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    let [stdout, stderr] = got.map(Option::unwrap_or_default);
    let stdout = String::from_utf8(stdout).map_err(|_| "printed non-UTF-8".to_owned())?;
    let stderr = String::from_utf8_lossy(&stderr).into_owned();
    Ok(Done { status, stdout, stderr })
}

/// `name` on PATH or in the usual install places, else the bare name. A GUI app does not get
/// the login shell's PATH, so the usual places count too.
pub fn find_bin(name: &str) -> PathBuf {
    find_on_path(name).unwrap_or_else(|| PathBuf::from(name))
}

/// `name` on PATH or in the usual install places.
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    let dirs = [format!("{home}/.local/bin"), format!("{home}/.claude/local"), "/opt/homebrew/bin".into(), "/usr/local/bin".into()];
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(str::to_owned)
        .chain(dirs)
        .map(|dir| PathBuf::from(dir).join(name))
        .find(|p| p.is_file())
}

// ---------------------------------------------------------------- OpenCode

#[derive(Clone)]
struct Service {
    url: String,
    auth: String,
    /// The process that wrote the file, when the file names one.
    pid: Option<i32>,
}

/// The background service writes its URL and password here (OpenCode v2.4.4).
fn service_file() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state/opencode/service.json")
}

fn read_service() -> Result<Service, Problem> {
    read_service_at(&service_file())
}

/// The service's address and password from `path`. Its text never leaves this function.
fn read_service_at(path: &std::path::Path) -> Result<Service, Problem> {
    let text = std::fs::read_to_string(path).map_err(|_| problem::opencode_no_service())?;
    let v: Value = serde_json::from_str(&text).map_err(|_| problem::opencode_bad_service_file())?;
    let url = v.get("url").and_then(Value::as_str).ok_or_else(problem::opencode_bad_service_file)?.trim_end_matches('/').to_owned();
    if !on_this_mac(&url) {
        return Err(problem::opencode_not_local(&url));
    }
    let password = v.get("password").and_then(Value::as_str).unwrap_or_default();
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}")));
    let pid = v.get("pid").and_then(Value::as_i64).and_then(|pid| i32::try_from(pid).ok());
    Ok(Service { url, auth, pid })
}

/// `url` is plain HTTP to loopback, the only place the rail sends OpenCode's password.
fn on_this_mac(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else { return false };
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit_once(':').map_or(host, |(h, port)| if port.bytes().all(|b| b.is_ascii_digit()) { h } else { host });
    ["127.0.0.1", "localhost", "[::1]"].contains(&host)
}

/// Why a call to the service at `url` failed, for the panel. An error that says nothing the
/// user can act on keeps its own words.
fn unreachable(url: &str, path: &str, e: &ureq::Error) -> Problem {
    let why = match e {
        ureq::Error::StatusCode(401 | 403) => Unreachable::Unauthorized,
        ureq::Error::StatusCode(code) => Unreachable::Status(*code),
        ureq::Error::Timeout(_) => Unreachable::TimedOut,
        ureq::Error::ConnectionFailed => Unreachable::Refused,
        ureq::Error::Io(io) if matches!(io.kind(), std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset) => Unreachable::Refused,
        ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => Unreachable::TimedOut,
        _ => return format!("{path}: {e}").into(),
    };
    problem::opencode_unreachable(url, why)
}

/// The session id of a line whose event is `kind` (any event for `None`), with only letters,
/// digits, `_` and `-`, since it goes into a URL path.
fn session_of(line: &str, kind: Option<&str>) -> Option<String> {
    let event: Value = serde_json::from_str(line.strip_prefix("data:")?.trim()).ok()?;
    let found = event.get("type")?.as_str()?;
    kind.is_none_or(|k| k == found).then_some(())?;
    let sid = event.pointer("/data/sessionID").or_else(|| event.pointer("/data/form/sessionID"))?.as_str()?;
    plain_id(sid).then(|| sid.to_owned())
}

/// The newest assistant messages are enough to find the last finished answer.
fn summary_path(sid: &str) -> String {
    format!("/api/session/{sid}/message?limit=5&type=assistant")
}

/// Fetches `sid`'s summary on its own thread and puts it on the board if the session is still done.
fn fetch_summary(svc: &Service, sink: &Sink, sid: String) {
    let (svc, sink) = (svc.clone(), sink.clone());
    std::thread::spawn(move || {
        if let Ok(messages) = get_json(&svc, &summary_path(&sid)) {
            sink(Box::new(move |b, _| opencode::apply_summary(b, &sid, &messages)));
        }
    });
}

/// The one-line summary of session `id`'s last answer, as the feed reads it.
pub fn session_summary(id: &str) -> Result<Option<String>, Problem> {
    Ok(opencode::last_brief(&get_json(&read_service()?, &summary_path(id))?))
}

/// The newest `limit` messages of session `id`, newest first: the turn behind its ask.
pub fn session_messages(id: &str, limit: usize) -> Result<Value, Problem> {
    if !plain_id(id) {
        return Err(format!("odd session id {id:?}").into());
    }
    get_json(&read_service()?, &format!("/api/session/{id}/message?limit={limit}"))
}

/// Permission request `request` of session `id` (`{ data: { source: { messageID, id }, … } }`):
/// it names the tool call that asks.
pub fn session_permission(id: &str, request: &str) -> Result<Value, Problem> {
    if !plain_id(id) || !plain_id(request) {
        return Err(format!("odd id {id:?} or {request:?}").into());
    }
    get_json(&read_service()?, &format!("/api/session/{id}/permission/{request}"))
}

fn get_json(svc: &Service, path: &str) -> Result<Value, Problem> {
    get(svc, path).map_err(|e| match e {
        GetError::NotFound => problem::opencode_unreachable(&svc.url, Unreachable::Status(404)),
        GetError::Other(p) => p,
    })
}

/// Why a GET failed: the service said 404, or anything else.
enum GetError {
    NotFound,
    Other(Problem),
}

fn get(svc: &Service, path: &str) -> Result<Value, GetError> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(5))).build().into();
    let mut resp = match agent.get(format!("{}{path}", svc.url)).header("Authorization", &svc.auth).call() {
        Ok(resp) => resp,
        Err(ureq::Error::StatusCode(404)) => return Err(GetError::NotFound),
        Err(e) => return Err(GetError::Other(unreachable(&svc.url, path, &e))),
    };
    let text = resp.body_mut().read_to_string().map_err(|e| GetError::Other(format!("GET {path}: {e}").into()))?;
    serde_json::from_str(&text).map_err(|e| GetError::Other(format!("GET {path}: {e}").into()))
}

// ---------------------------------------------------------------- OpenCode: what the rail sends

/// How long a send may take before the row shows it failed.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, PartialEq, Eq)]
pub enum ReplyError {
    /// 404 or 409 on an answer: OpenCode no longer has the request; someone answered it, here or
    /// in the session.
    AlreadyAnswered,
    Failed(String),
    /// The rail has no sender for this tool yet ([`sender`]). Its rows show no controls, so this
    /// never reaches one.
    Unsupported(Tool),
}

impl std::fmt::Display for ReplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReplyError::AlreadyAnswered => f.write_str("already answered"),
            ReplyError::Failed(reason) => write!(f, "failed: {reason}"),
            ReplyError::Unsupported(tool) => write!(f, "{} replies are not supported yet", tool.label()),
        }
    }
}

/// Sends an answer or a message to one tool's session.
type Sender = fn(&Outgoing) -> Result<(), ReplyError>;

/// The sender for each tool: the one place that says which tools the rail can answer and
/// message. A tool with none shows no reply buttons and no message bubble.
fn sender(tool: Tool) -> Option<Sender> {
    match tool {
        Tool::OpenCode => Some(send_opencode),
        Tool::Claude => Some(send_claude),
        Tool::T3 => Some(crate::t3_feed::send),
        Tool::Capy => Some(crate::capy_feed::send),
        Tool::Codex => Some(send_codex),
        // The demo's answer never leaves the rail: `Rail::answer` settles it on the board.
        Tool::Rex | Tool::Demo => None,
    }
}

/// The rail can answer `tool`'s asks and message its sessions: a tool with a sender, and the
/// demo ask, which the rail answers itself.
pub fn can_send(tool: Tool) -> bool {
    tool == Tool::Demo || sender(tool).is_some()
}

/// Sends an answer or a message to its tool. Blocks up to 5 s; call it off the UI thread.
pub fn send(out: &Outgoing) -> Result<(), ReplyError> {
    let tool = out.tool();
    // Only T3 Code can steer a running turn; no other tool gets the message at all.
    if tool != Tool::T3 && matches!(out, Outgoing::Prompt { delivery: Delivery::Steer { .. }, .. }) {
        return Err(ReplyError::Unsupported(tool));
    }
    sender(tool).ok_or(ReplyError::Unsupported(tool))?(out)
}

/// An answer goes back over the connection of the hook that holds the ask; a message is typed
/// into the session's terminal.
fn send_claude(out: &Outgoing) -> Result<(), ReplyError> {
    match out {
        Outgoing::Answer { to, answer } => crate::claude_hook::server().ok_or_else(|| ReplyError::Failed("the rail's Claude Code hook server is not running".into()))?.answer(to, answer),
        Outgoing::Prompt { to, text, .. } => crate::claude_hook::prompt(std::path::Path::new(&std::env::var("HOME").unwrap_or_default()), to, text),
    }
}

/// An answer goes back over the connection of the hook that holds the ask. Codex takes no typed
/// message: its rows have no message box.
fn send_codex(out: &Outgoing) -> Result<(), ReplyError> {
    match out {
        Outgoing::Answer { to, answer } => crate::claude_hook::server().ok_or_else(|| ReplyError::Failed("the rail's hook server is not running".into()))?.answer(to, answer),
        Outgoing::Prompt { .. } => Err(ReplyError::Unsupported(Tool::Codex)),
    }
}

fn send_opencode(out: &Outgoing) -> Result<(), ReplyError> {
    let svc = read_service().map_err(|p| ReplyError::Failed(p.what))?;
    send_to(&svc, out, REPLY_TIMEOUT)
}

fn send_to(svc: &Service, out: &Outgoing, timeout: Duration) -> Result<(), ReplyError> {
    // Ids that would change the path, and answers that do not fit their ask, stop here.
    let call = opencode::request(out).map_err(|refused| ReplyError::Failed(refused.to_string()))?;
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(timeout)).build().into();
    let answer = matches!(out, Outgoing::Answer { .. });
    match agent
        .post(format!("{}{}", svc.url, call.path))
        .header("Authorization", &svc.auth)
        .content_type("application/json")
        .send(call.body.to_string().as_str())
    {
        Ok(_) => Ok(()),
        Err(ureq::Error::StatusCode(404 | 409)) if answer => Err(ReplyError::AlreadyAnswered),
        Err(ureq::Error::StatusCode(404)) => Err(ReplyError::Failed("no such session".into())),
        Err(ureq::Error::StatusCode(code)) => Err(ReplyError::Failed(format!("HTTP {code}"))),
        Err(ureq::Error::Timeout(_)) => Err(ReplyError::Failed("timed out".into())),
        Err(e) => Err(ReplyError::Failed(e.to_string())),
    }
}

/// OpenCode sends a `: heartbeat` comment every 15 s on `/api/event` (measured on v2.4.4,
/// proof/council/fixes/heartbeat.log). A stream silent for this long is dead even if its socket
/// is open (a sleep and wake, a hung service): the feed reconnects and resyncs.
const EVENT_SILENCE: Duration = Duration::from_secs(40);

/// How often the feed looks for a service that is not there. A look reads one small file and, if it
/// names a service, tries one loopback connect; a refused one sends nothing.
const OPENCODE_LOOK: Duration = Duration::from_secs(1);
/// Where the wait starts over, and the longest one, for a service that is there but answers badly.
const MIN_BACKOFF: Duration = Duration::from_secs(1);
const MAX_BACKOFF: Duration = Duration::from_secs(15);

fn opencode_loop(sink: Sink) {
    opencode_feed(&service_file(), &sink, OPENCODE_LOOK, MIN_BACKOFF);
}

fn opencode_feed(file: &std::path::Path, sink: &Sink, look: Duration, mut backoff: Duration) {
    // The failure the board shows: the same one again is not sent, so a Mac without OpenCode
    // redraws nothing.
    let mut shown: Option<Problem> = None;
    let mut seen = file_stamp(file);
    loop {
        let (end, left_behind) = match read_service_at(file) {
            Ok(svc) => (opencode_session(&svc, sink, EVENT_SILENCE), svc.pid.is_some_and(|pid| !process_runs(pid))),
            Err(reason) => (Ended::NotThere(reason), false),
        };
        // Another program may take the port of a service that has ended, and would get its password:
        // only a new file, not that port, is looked for at every look.
        let wait = match end {
            Ended::NotThere(_) if !left_behind => look,
            _ => {
                backoff = next_backoff(backoff, &end);
                backoff
            }
        };
        if matches!(end, Ended::AfterSync(_)) {
            shown = None; // The sync put the feed live.
        }
        let (Ended::NotThere(reason) | Ended::BeforeSync(reason) | Ended::AfterSync(reason)) = end;
        if shown.as_ref() != Some(&reason) {
            set_health(sink, Tool::OpenCode, Err(reason.clone()));
            shown = Some(reason);
        }
        // OpenCode writes the file each time it starts: a new file is a new service, which does not
        // wait for the old one's turn. `seen` is from before the try, so a change during it counts.
        let until = Instant::now() + wait;
        loop {
            // Sleeping before the check keeps it to one try a look, however often the file changes.
            std::thread::sleep(until.saturating_duration_since(Instant::now()).min(look));
            let now = file_stamp(file);
            if now != seen {
                (seen, backoff) = (now, MIN_BACKOFF);
                break;
            }
            if Instant::now() >= until {
                break;
            }
        }
    }
}

/// What changes when `path` is written or replaced; `None` when it is not there.
fn file_stamp(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.ino()))
}

/// How a connection to the event stream ended.
#[derive(Debug)]
enum Ended {
    /// No service took the connection: no usable service file, or nothing listens at its address.
    NotThere(Problem),
    /// Before the resync put the service's state on the board: it is there but not usable yet.
    BeforeSync(Problem),
    /// After a resync: the stream closed or went silent.
    AfterSync(Problem),
}

/// The wait after a service that answered: 1 s after a connection that synced, else double the
/// last, up to 15 s.
fn next_backoff(last: Duration, end: &Ended) -> Duration {
    match end {
        Ended::AfterSync(_) => MIN_BACKOFF,
        _ => (last * 2).min(MAX_BACKOFF),
    }
}

/// Nothing listens at the address, so no request was sent. A reset is not this: a service took the
/// connection.
fn nothing_listens(e: &ureq::Error) -> bool {
    matches!(e, ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused)
}

/// The sessions to read after a (re)connect: the active ones, then the idle ones with a
/// pending ask, and each one's info, permissions and forms. A session gone since the list
/// (404) is skipped. A list or detail that is not the expected shape fails the resync, so the
/// board keeps what it had rather than reading it as "nothing pending".
fn resync(svc: &Service) -> Result<(Value, Vec<opencode::Detail>), Problem> {
    let active = get_json(svc, "/api/session/active")?;
    let Some(running) = active.get("data").and_then(Value::as_object) else {
        return Err("GET /api/session/active: no session list in the answer".into());
    };
    let mut ids: Vec<String> = running.keys().cloned().collect();
    for id in idle_with_asks(svc)? {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut details = Vec::new();
    for id in &ids {
        match detail_of(svc, id) {
            Ok(detail) => details.push(detail),
            Err(GetError::NotFound) => {}
            Err(GetError::Other(p)) => return Err(p),
        }
    }
    Ok((active, details))
}

/// Sessions with a pending permission or form, from each location the service has loaded. An
/// ask on an idle session is in neither `/api/session/active` nor the stream the rail missed.
/// `/api/debug/location` is the only list of loaded locations in OpenCode v2.4.4's API; a
/// service without it (404) gives none, and only active sessions resync. Any other failure, or
/// a pending list that is not a list, fails the resync: reading it as "nothing pending" would
/// clear idle asks that still wait.
fn idle_with_asks(svc: &Service) -> Result<Vec<String>, Problem> {
    let locations = match get(svc, "/api/debug/location") {
        Ok(v) => v,
        Err(GetError::NotFound) => return Ok(Vec::new()),
        Err(GetError::Other(p)) => return Err(p),
    };
    let Some(locations) = locations.as_array() else {
        return Err("GET /api/debug/location: no list in the answer".into());
    };
    let dirs = locations.iter().filter_map(|l| l.get("directory").and_then(Value::as_str));
    let mut ids = Vec::new();
    for dir in dirs {
        let query = format!("?location%5Bdirectory%5D={}", percent(dir));
        for list in ["/api/permission/request", "/api/form"] {
            let pending = get_json(svc, &format!("{list}{query}")).map_err(|p| Problem { what: format!("{list} for {dir}: {}", p.what), ..p })?;
            let Some(asks) = pending.get("data").and_then(Value::as_array) else {
                return Err(format!("GET {list} for {dir}: no list in the answer").into());
            };
            for sid in asks.iter().filter_map(|a| a.get("sessionID").and_then(Value::as_str)) {
                if plain_id(sid) && !ids.iter().any(|i| i == sid) {
                    ids.push(sid.to_owned());
                }
            }
        }
    }
    Ok(ids)
}

/// `text` for a URL query value: everything but letters, digits and `-._~` percent-encoded.
fn percent(text: &str) -> String {
    text.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
        .collect()
}

/// An id that is safe in a URL path: letters, digits, `_` and `-`.
fn plain_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn detail_of(svc: &Service, id: &str) -> Result<opencode::Detail, GetError> {
    let detail = opencode::Detail {
        info: get(svc, &format!("/api/session/{id}"))?,
        permissions: get(svc, &format!("/api/session/{id}/permission"))?,
        forms: get(svc, &format!("/api/session/{id}/form"))?,
    };
    let listed = |v: &Value| v.get("data").is_some_and(Value::is_array);
    let named = detail.info.pointer("/data/id").or_else(|| detail.info.get("id")).is_some_and(Value::is_string);
    if !named || !listed(&detail.permissions) || !listed(&detail.forms) {
        return Err(GetError::Other(format!("GET /api/session/{id}: not the expected session, permissions and forms").into()));
    }
    Ok(detail)
}

/// One session's info, permissions and forms, as the feed's resync reads them.
pub fn session_detail(id: &str) -> Result<opencode::Detail, Problem> {
    let svc = read_service()?;
    detail_of(&svc, id).map_err(|e| match e {
        GetError::NotFound => problem::opencode_unreachable(&svc.url, Unreachable::Status(404)),
        GetError::Other(p) => p,
    })
}

/// One synchronous read of both feeds, for the `live` preview scene.
pub fn snapshot() -> Board {
    let now = now_ms();
    let mut b = Board::default();
    let oc = read_service().and_then(|svc| resync(&svc));
    match oc {
        Ok((active, details)) => {
            opencode::reconcile(&mut b, &active, &details, now);
            apply_health(&mut b, Tool::OpenCode, Ok(()), now);
        }
        Err(e) => apply_health(&mut b, Tool::OpenCode, Err(e), now),
    }
    match read_claude(&mut HashMap::new()) {
        Ok(Some(read)) => apply_claude(&mut b, read, now),
        Ok(None) => {}
        Err(e) => apply_health(&mut b, Tool::Claude, Err(e), now),
    }
    match rex_cli::status() {
        rex_cli::Status::Up => {
            let up = rex_cli::snapshot().map(|blocks| rex::reconcile(&mut b, &blocks, now)).map_err(Problem::from);
            apply_health(&mut b, Tool::Rex, up, now);
        }
        rex_cli::Status::Off(reason) => apply_off(&mut b, Tool::Rex, rex_off(reason, true)),
        rex_cli::Status::Down(reason) => apply_health(&mut b, Tool::Rex, Err(reason.into()), now),
    }
    // Reading T3 Code needs a token and its 9.5 MB snapshot; the preview leaves it out.
    apply_off(&mut b, Tool::T3, "the live preview does not read T3 Code".into());
    b
}

/// One connection: open the stream, resync, then apply events until the stream ends or stays
/// silent for `silence`.
fn opencode_session(svc: &Service, sink: &Sink, silence: Duration) -> Ended {
    // The stream has no overall deadline, but each read does: OpenCode sends a heartbeat while
    // idle, so a read that waits past `silence` means the stream is dead.
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_connect(Some(Duration::from_secs(3))).timeout_per_read(Some(silence)).build().into();
    // OpenCode wants one `types=` pair per type; a comma list is a 400.
    let mut req = agent.get(format!("{}/api/event", svc.url));
    for t in opencode::EVENT_TYPES {
        req = req.query("types", *t);
    }
    let resp = match req.header("Authorization", &svc.auth).header("Accept", "text/event-stream").call() {
        Ok(resp) => resp,
        Err(e) => {
            let reason = unreachable(&svc.url, "event stream", &e);
            return if nothing_listens(&e) { Ended::NotThere(reason) } else { Ended::BeforeSync(reason) };
        }
    };

    // Resync after subscribing, so nothing between the two is lost.
    let (active, details) = match resync(svc) {
        Ok(synced) => synced,
        Err(reason) => return Ended::BeforeSync(reason),
    };
    // Sessions whose title and folder the board has, or is fetching.
    let mut known: std::collections::HashSet<String> = details.iter().filter_map(|d| d.info.pointer("/data/id").and_then(Value::as_str)).map(str::to_owned).collect();
    let (summary_svc, summary_sink) = (svc.clone(), sink.clone());
    sink(Box::new(move |b, now| {
        opencode::reconcile(b, &active, &details, now);
        apply_health(b, Tool::OpenCode, Ok(()), now);
        // Sessions that finished while the stream was down.
        for sid in opencode::done_without_summary(b) {
            fetch_summary(&summary_svc, &summary_sink, sid);
        }
    }));

    let reader = BufReader::new(resp.into_body().into_reader());
    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            // ureq reports its per-read deadline as `Other("timeout: per read")`, not `TimedOut`.
            Err(e) if e.kind() == std::io::ErrorKind::TimedOut || e.to_string().contains("timeout") => return Ended::AfterSync(format!("event stream: no event or heartbeat in {} s", silence.as_secs_f32()).into()),
            Err(e) => return Ended::AfterSync(format!("event stream: {e}").into()),
        };
        if line.starts_with("data:") {
            let finished = session_of(&line, Some("session.execution.succeeded"));
            // A session first seen here (it existed before the rail started, or `session.created`
            // carries only a slug): fetch its title and folder on the side.
            let unseen = session_of(&line, None).filter(|sid| known.insert(sid.clone()));
            sink(Box::new(move |b, now| opencode::apply_line(b, &line, now)));
            if let Some(sid) = finished {
                fetch_summary(svc, sink, sid);
            }
            if let Some(sid) = unseen {
                let (svc, sink) = (svc.clone(), sink.clone());
                std::thread::spawn(move || {
                    if let Ok(info) = get_json(&svc, &format!("/api/session/{sid}")) {
                        sink(Box::new(move |b, now| {
                            opencode::apply_info(b, &info, now);
                        }));
                    }
                });
            }
        }
    }
    Ended::AfterSync("event stream closed".into())
}


// ---------------------------------------------------------------- Rex

/// How often to look again while Rex is not installed or its server is not running.
const REX_OFF_POLL: Duration = Duration::from_secs(5);

/// Marks a feed off. Its rows go away, because the tool is not running.
pub(crate) fn apply_off(b: &mut Board, tool: Tool, reason: Problem) {
    if !matches!(b.health(tool), Health::Off { .. }) {
        b.set_health(tool, Health::Off { reason });
    }
}

enum RexEnd {
    Off(Problem),
    Down(String),
}

/// Why Rex is off, as the panel shows it: with no fix when the user never asked for Rex.
fn rex_off(reason: Problem, optional: bool) -> Problem {
    if optional { reason.what.into() } else { reason }
}

fn rex_loop(sink: Sink, optional: bool) {
    let mut backoff = Duration::from_secs(1);
    // Only tell the rail when Rex turns off, not on every look while it stays off.
    let mut off = false;
    loop {
        match rex_connection(&sink) {
            RexEnd::Off(reason) => {
                if !off {
                    let reason = rex_off(reason, optional);
                    sink(Box::new(move |b, _| apply_off(b, Tool::Rex, reason)));
                }
                off = true;
                backoff = Duration::from_secs(1);
                std::thread::sleep(REX_OFF_POLL);
            }
            RexEnd::Down(reason) => {
                off = false;
                set_health(&sink, Tool::Rex, Err(reason.into()));
                std::thread::sleep(backoff);
                backoff = (backoff * 2).min(Duration::from_secs(15));
            }
        }
    }
}

/// One connection: start `rex events`, resync, then apply events until the stream ends.
fn rex_connection(sink: &Sink) -> RexEnd {
    match rex_cli::status() {
        rex_cli::Status::Up => {}
        rex_cli::Status::Off(reason) => return RexEnd::Off(reason),
        rex_cli::Status::Down(reason) => return RexEnd::Down(reason),
    }
    let Some(mut cmd) = rex_cli::command(&["events", "--all", "--json"]) else { return RexEnd::Off(problem::rex_missing()) };
    let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::null()).spawn() {
        Ok(child) => child,
        Err(e) => return RexEnd::Down(format!("rex events: {e}")),
    };
    let Some(stdout) = child.stdout.take() else { return RexEnd::Down("rex events: no output".into()) };

    // Resync after the stream starts, so nothing between the two is lost.
    let end = match rex_cli::snapshot() {
        Ok(blocks) => {
            sink(Box::new(move |b, now| {
                rex::reconcile(b, &blocks, now);
                apply_health(b, Tool::Rex, Ok(()), now);
            }));
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                sink(Box::new(move |b, now| rex::apply_line(b, &line, now)));
            }
            "event stream closed".to_owned()
        }
        Err(reason) => reason,
    };
    child.kill().ok();
    child.wait().ok();
    // The stream also ends when the server stops; that is off, not down.
    match rex_cli::status() {
        rex_cli::Status::Off(reason) => RexEnd::Off(reason),
        _ => RexEnd::Down(end),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ward_core::{Answer, PromptTo, Reply, Route, Shape};

    #[test]
    fn a_created_session_id_is_read_and_kept_out_of_paths_when_odd() {
        let line = |sid: &str| format!(r#"data: {{"type":"session.created","data":{{"sessionID":"{sid}","slug":"kind-falcon"}}}}"#);
        assert_eq!(super::session_of(&line("ses_dbb5ae7f8ffer51pa2AdY4Q520"), Some("session.created")).as_deref(), Some("ses_dbb5ae7f8ffer51pa2AdY4Q520"));
        assert_eq!(super::session_of(&line("../x"), Some("session.created")), None);
        assert_eq!(super::session_of(r#"data: {"type":"session.status","data":{"sessionID":"ses_1"}}"#, Some("session.created")), None);
        let done = r#"data: {"type":"session.execution.succeeded","data":{"sessionID":"ses_1"}}"#;
        assert_eq!(super::session_of(done, Some("session.execution.succeeded")).as_deref(), Some("ses_1"));
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        cmd
    }

    /// A config dir with one session file per `(pid, session, status, entrypoint)`.
    fn config_dir(name: &str, files: &[(u32, &str, &str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ward-watch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sessions")).unwrap();
        for (pid, session, status, entry) in files {
            let json = serde_json::json!({ "pid": pid, "sessionId": session, "status": status, "entrypoint": entry, "updatedAt": 1 });
            std::fs::write(dir.join(format!("sessions/{pid}.json")), json.to_string()).unwrap();
        }
        dir
    }

    #[test]
    fn the_claude_watch_sees_what_claude_agents_would_report_and_ignores_the_rest() {
        // Perf 1-3: the rail ran `claude agents` ~60 times a minute even with nothing changing.
        // It now runs it for a dir only when that dir's watched state changes.
        let me = std::process::id();
        let dir = config_dir("state", &[(me, "s1", "idle", "cli"), (me + 1_000_000, "t3", "busy", "t3-code")]);
        let first = watch_state(&dir);
        assert_eq!(watch_state(&dir), first, "nothing changed");
        assert_eq!(first.t3, ["t3"], "the T3 Code session is listed for hiding");

        // A T3 Code session's own changes do not matter: T3 Code shows it.
        std::fs::write(dir.join(format!("sessions/{}.json", me + 1_000_000)), serde_json::json!({ "pid": 1, "sessionId": "t3", "status": "idle", "entrypoint": "t3-code" }).to_string()).unwrap();
        assert_eq!(watch_state(&dir), first);

        // A CLI session that starts waiting does.
        std::fs::write(dir.join(format!("sessions/{me}.json")), serde_json::json!({ "pid": me, "sessionId": "s1", "status": "waiting", "entrypoint": "cli" }).to_string()).unwrap();
        let waiting = watch_state(&dir);
        assert_ne!(waiting, first);

        // So does a background job's state, and a session whose process died without its file going.
        std::fs::create_dir_all(dir.join("jobs/ab12")).unwrap();
        std::fs::write(dir.join("jobs/ab12/state.json"), "{}").unwrap();
        let with_job = watch_state(&dir);
        assert_ne!(with_job, waiting);
        let mut dead = std::process::Command::new("/usr/bin/true").spawn().unwrap();
        let gone = dead.id();
        dead.wait().unwrap();
        std::fs::write(dir.join(format!("sessions/{gone}.json")), serde_json::json!({ "pid": gone, "sessionId": "s2", "status": "idle", "entrypoint": "cli" }).to_string()).unwrap();
        assert!(watch_state(&dir).sessions.iter().any(|s| s.session == "s2" && !s.alive));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_dir_is_read_again_only_when_its_state_changed_or_the_safety_interval_passed() {
        let ms = |d: Duration| d.as_millis() as Millis;
        let busy = WatchState { sessions: vec![WatchedSession { file: "1.json".into(), session: "s1".into(), status: Some("busy".into()), alive: true }], ..WatchState::default() };
        let mut watched = Watched::default();
        assert!(watched.due(&busy, 0), "never read");
        watched.record(busy.clone(), 0, Ok("[a]".into()));
        assert!(!watched.due(&busy, 1_000));
        assert!(!watched.due(&busy, ms(CLAUDE_SAFETY) - 1));
        assert!(watched.due(&busy, ms(CLAUDE_SAFETY)), "the safety read");
        let other = WatchState { jobs: vec![("x".into(), 1)], ..busy.clone() };
        assert!(watched.due(&other, 1_000), "a change");

        // A safety read that found nothing new: the next one waits the long interval.
        let t = ms(CLAUDE_SAFETY);
        watched.record(busy.clone(), t, Ok("[a]".into()));
        assert!(!watched.due(&busy, t + ms(CLAUDE_SAFETY)), "steady: no read at 30 s");
        assert!(watched.due(&busy, t + ms(CLAUDE_SAFETY_QUIET)), "but still at 300 s");
        assert!(watched.due(&other, t + 1_000), "a change still reads at once");
        // One that did find something goes back to the short interval.
        watched.record(busy.clone(), t, Ok("[a, b]".into()));
        assert!(watched.due(&busy, t + ms(CLAUDE_SAFETY)));
    }

    /// What the feed keeps of the first of `dirs` config dirs, whose files are at version `n`.
    struct Rested {
        watched: HashMap<claude::ConfigDir, Watched>,
        dirs: usize,
        now: Millis,
    }

    impl Rested {
        fn new(dirs: usize) -> Self {
            Self { watched: HashMap::from([(None, Watched::default())]), dirs, now: 1_000_000 }
        }

        fn state(n: u128) -> WatchState {
            WatchState { jobs: vec![("x".into(), n)], ..WatchState::default() }
        }

        /// One look, `after` seconds from the last step: is a read due?
        fn due(&mut self, n: u128, after: Millis) -> bool {
            self.now += after * 1_000;
            let dirs: Vec<_> = (0..self.dirs).map(|i| ((i > 0).then(|| format!("/h/.claude-{i}")), Self::state(n))).collect();
            looked(&mut self.watched, &dirs);
            self.watched[&None].due(&dirs[0].1, self.now)
        }

        fn read(&mut self, n: u128, out: Result<&str, &str>, took: Duration) {
            let w = self.watched.get_mut(&None).unwrap();
            w.record(Self::state(n), self.now, out.map(str::to_owned).map_err(str::to_owned));
            self.now += took.as_millis() as Millis;
            w.rest(took, self.now);
        }

        fn hang(&mut self, n: u128) {
            self.read(n, Err("no answer in 10 s"), CLAUDE_DEADLINE);
        }
    }

    #[test]
    fn one_slow_read_costs_what_it_did_and_the_rest_starts_at_the_second_hang_in_a_row() {
        let quick = Duration::from_millis(400);
        let mut r = Rested::new(2);
        r.hang(1);
        assert!(r.due(2, 1), "a change after one hang is read at the next look");
        for rest in [30, 60, 120, 120] {
            r.hang(2);
            assert!(!r.due(3, rest - 1), "rests {rest} s");
            assert!(r.due(3, 1), "for {rest} s and no longer");
        }
        // A read that ends any other way clears it: an answer, one at the deadline too, or a quick failure.
        for (out, took) in [(Ok("[]"), quick), (Ok("[]"), CLAUDE_DEADLINE), (Err("exited with 3"), quick)] {
            r.hang(4);
            r.hang(4);
            assert!(!r.due(5, 1));
            r.due(5, 120);
            r.read(5, out, took);
            assert!(r.due(6, 1), "a change is read at the next look");
            r.hang(6);
            assert!(r.due(7, 1), "and the next hang is a first one");
            r.read(7, Ok("[]"), quick);
        }
        r.hang(8);
        r.hang(8);
        r.now -= 60_000;
        assert!(r.due(9, 0), "a clock set back does not stretch the rest");
    }

    #[test]
    fn a_dir_with_no_other_to_hold_up_never_rests() {
        let mut r = Rested::new(1);
        for n in 0..5 {
            r.hang(n);
            assert!(r.due(n + 1, 1), "hang {n}");
        }
        // Nor when the other dirs go away while it rests.
        let mut r = Rested::new(2);
        r.hang(1);
        r.hang(1);
        assert!(!r.due(2, 1));
        r.dirs = 1;
        assert!(r.due(2, 1));
    }

    #[test]
    fn a_change_that_came_and_went_while_a_dir_rested_is_read_once_when_the_rest_ends() {
        let mut r = Rested::new(2);
        r.hang(1);
        r.hang(1);
        assert!(!r.due(2, 1), "it changes");
        assert!(!r.due(1, 1), "and changes back");
        assert!(r.due(1, 28), "the rest ends");
        r.hang(1);
        // Quiet from here on: only the safety read of a quiet dir, as before.
        assert!(!r.due(1, 200));
        assert!(r.due(1, 100));
    }

    #[test]
    fn the_trace_logs_each_ask_once_when_it_reaches_the_board() {
        use ward_core::{Ask, AskKind, Base, Jump, Key, Session};
        let file = std::env::temp_dir().join(format!("rail-trace-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let board = Arc::new(std::sync::Mutex::new(Board::default()));
        let b = board.clone();
        let inner: Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), 1_000));
        let sink = traced_to(inner, &file, Arc::new(|_| {}));
        let ask = |id: &'static str| {
            Box::new(move |b: &mut Board, _| {
                let s = b.entry(Key::new(Tool::Claude, "s1"), |k| Session::new(k.clone(), "t", "/w", Base::Running, 0, Jump::None)).unwrap();
                s.asks.push(Ask { id: id.into(), kind: AskKind::Approval, summary: "shell: ls".into(), since: 900, live: true, reply: None });
            }) as Box<dyn FnOnce(&mut Board, Millis) + Send>
        };
        sink(ask("a1"));
        sink(Box::new(|_, _| {}));
        sink(ask("a2"));
        let log = std::fs::read_to_string(&file).unwrap();
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "{log}");
        assert!(lines[0].contains("tool=claude") && lines[0].contains("ask=a1") && lines[0].contains("since=900"), "{log}");
        assert!(lines[1].contains("ask=a2"), "{log}");
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn the_trace_never_writes_what_an_ask_says() {
        use ward_core::{Ask, AskKind, Base, Jump, Key, Session};
        let file = std::env::temp_dir().join(format!("rail-trace-private-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let board = Arc::new(std::sync::Mutex::new(Board::default()));
        let b = board.clone();
        let inner: Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), 1_000));
        let sink = traced_to(inner, &file, Arc::new(|_| {}));
        sink(Box::new(|b: &mut Board, _| {
            let s = b.entry(Key::new(Tool::Claude, "s1"), |k| Session::new(k.clone(), "t", "/w", Base::Running, 0, Jump::None)).unwrap();
            s.asks.push(Ask { id: "a1".into(), kind: AskKind::Approval, summary: "bash: OPENAI_API_KEY=sk-secret curl https://x".into(), since: 900, live: true, reply: None });
        }));
        let log = std::fs::read_to_string(&file).unwrap();
        let _ = std::fs::remove_file(&file);
        assert!(!log.contains("sk-secret") && !log.contains("curl"), "no command text in the trace: {log}");
        assert!(log.contains("tool=claude") && log.contains("ask=a1") && log.contains("kind=approval") && log.contains("len=45"), "{log}");
    }

    #[test]
    fn the_trace_logs_the_first_presented_frame_after_an_ask_reaches_the_board_with_its_row() {
        use ward_core::{Ask, AskKind, Base, Jump, Key, Session};
        type Waiting = Box<dyn FnOnce(&Board, Millis, bool, rune::PresentedOutcome) + Send>;
        let file = std::env::temp_dir().join(format!("rail-trace-drawn-{}.log", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let board = Arc::new(std::sync::Mutex::new(Board::default()));
        let b = board.clone();
        let inner: Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), 1_000));
        let frames: Arc<std::sync::Mutex<Vec<Waiting>>> = Arc::default();
        let f = frames.clone();
        let sink = traced_to(inner, &file, Arc::new(move |cb| f.lock().unwrap().push(cb)));
        let ask = |sid: &'static str, id: &'static str| {
            Box::new(move |b: &mut Board, _| {
                let s = b.entry(Key::new(Tool::OpenCode, sid), |k| Session::new(k.clone(), "t", "/w", Base::Running, 0, Jump::None)).unwrap();
                s.asks.push(Ask { id: id.into(), kind: AskKind::Approval, summary: "shell: ls".into(), since: 900, live: true, reply: None });
            }) as Box<dyn FnOnce(&mut Board, Millis) + Send>
        };
        sink(ask("s1", "a1"));
        sink(Box::new(|_, _| {}));
        assert_eq!(frames.lock().unwrap().len(), 1, "only a new ask waits for a frame");
        sink(ask("s2", "a2"));
        let waiting: Vec<Waiting> = std::mem::take(&mut *frames.lock().unwrap());
        let shown = board.lock().unwrap();
        let mut outcomes = [rune::PresentedOutcome::Presented(None), rune::PresentedOutcome::Discarded].into_iter();
        for cb in waiting {
            cb(&shown, 1_000, false, outcomes.next().unwrap());
        }
        drop(shown);
        let log = std::fs::read_to_string(&file).unwrap();
        let drawn: Vec<&str> = log.lines().filter(|l| l.contains(" drawn ")).collect();
        assert_eq!(drawn.len(), 2, "{log}");
        assert!(drawn[0].contains("ask=a1") && drawn[0].contains("clock=callback") && drawn[0].contains("open=false"), "{log}");
        assert!(drawn[0].contains(" row=0") || drawn[0].contains(" row=1"), "the row's place among the rows drawn: {log}");
        assert!(drawn[1].contains("ask=a2") && drawn[1].contains("clock=discarded"), "a frame that never showed says so: {log}");
        let board_at: u128 = log.lines().find(|l| l.contains("ask=a1") && !l.contains(" drawn ")).unwrap().split(' ').next().unwrap().parse().unwrap();
        let drawn_at: u128 = drawn[0].split(' ').next().unwrap().parse().unwrap();
        assert!(drawn_at >= board_at, "drawn after it reached the board: {log}");
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn a_dir_with_no_sessions_and_no_jobs_waits_the_long_interval() {
        let empty = WatchState::default();
        let mut watched = Watched::default();
        watched.record(empty.clone(), 0, Ok("[]".into()));
        assert!(!watched.due(&empty, CLAUDE_SAFETY.as_millis() as Millis));
        assert!(watched.due(&empty, CLAUDE_SAFETY_QUIET.as_millis() as Millis));
    }

    #[test]
    fn a_slow_claude_read_does_not_drop_an_ask_that_arrived_after_it_started() {
        // Finding 7: the reads ran serially for up to 30 s, and the 8 s grace was measured from
        // when the board applied them, so a read that began before the ask dropped it.
        use ward_core::claude_hook::{Arrival, HookRequest, arrive};
        let mut b = Board::default();
        let started = 100_000;
        let req = HookRequest { session_id: "s1".into(), cwd: "/w".into(), tool_name: "Bash".into(), tool_input: serde_json::json!({ "command": "ls" }), config: None, pid: None, ..Default::default() };
        assert_eq!(arrive(&mut b, &req, "cc-1", started + 1_000), Arrival::Shown);
        let read = ClaudeRead { snapshots: vec![(None, Ok("[]".into()))], t3: Default::default(), taken: started };
        apply_claude(&mut b, read, started + 12_000);
        let key = ward_core::Key::new(Tool::Claude, "s1");
        assert_eq!(b.get(&key).map(|s| s.asks.len()), Some(1), "a read from before the ask says nothing about it");
        assert!(matches!(b.health(Tool::Claude), Health::Live { .. }));
    }

    #[test]
    fn a_command_that_finishes_in_time_returns_its_output() {
        assert_eq!(stdout_within(sh("echo hi"), Duration::from_secs(5)).as_deref(), Ok("hi\n"));
        // More than a pipe buffer holds, so the wait must read while the command runs.
        let big = stdout_within(sh("head -c 300000 /dev/zero | tr '\\0' a"), Duration::from_secs(5)).expect("big output");
        assert_eq!(big.len(), 300_000);
    }

    #[test]
    fn a_failing_command_is_an_error() {
        assert!(stdout_within(sh("exit 3"), Duration::from_secs(5)).is_err());
    }

    /// A one-request HTTP server: answers with `status` after `delay`, and hands back the
    /// request it read.
    fn mock(status: u16, delay: Duration) -> (Service, std::thread::JoinHandle<String>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let server = std::thread::spawn(move || {
            // A client that never connects must not hang the test.
            let start = Instant::now();
            let mut conn = loop {
                match listener.accept() {
                    Ok((conn, _)) => break conn,
                    Err(_) if start.elapsed() < Duration::from_secs(30) => std::thread::sleep(Duration::from_millis(10)),
                    Err(_) => return String::new(),
                }
            };
            conn.set_nonblocking(false).ok();
            conn.set_read_timeout(Some(Duration::from_secs(30))).ok();
            let mut req = Vec::new();
            let mut buf = [0u8; 4096];
            // Headers, then the body that Content-Length announces.
            while let Ok(n) = conn.read(&mut buf) {
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0))).unwrap_or(0);
                    if req.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            std::thread::sleep(delay);
            let body = if status == 404 { r#"{"name":"PermissionNotFoundError"}"# } else { "" };
            let _ = write!(conn, "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            String::from_utf8_lossy(&req).into_owned()
        });
        (Service { url, auth: "Basic b3BlbmNvZGU6cHc=".into(), pid: None }, server)
    }

    fn per() -> Reply {
        Reply::opencode_permission("ses_1", "per_2", vec!["echo *".into()])
    }

    fn prompt(session: &str, text: &str) -> Outgoing {
        Outgoing::Prompt { to: PromptTo::OpenCode { session: session.into() }, text: text.into(), delivery: Delivery::Queue }
    }

    fn to_per(answer: Answer) -> Outgoing {
        Outgoing::Answer { to: per(), answer }
    }

    #[test]
    fn each_send_posts_its_body_to_its_path_with_the_service_password() {
        let shape = Shape::Question { question: "Which edge?".into(), field: "edge".into(), choices: vec![], custom: true };
        let form = Reply { route: Route::OpenCode { session: "ses_1".into(), request: "frm_3".into() }, shape };
        let cases = [
            (to_per(Answer::Allow), "/api/session/ses_1/permission/per_2/reply", r#"{"decision":"once"}"#),
            (to_per(Answer::AllowAlways), "/api/session/ses_1/permission/per_2/reply", r#"{"decision":"always"}"#),
            (to_per(Answer::Deny { reason: Some("no".into()) }), "/api/session/ses_1/permission/per_2/reply", r#"{"decision":"reject","message":"no"}"#),
            (Outgoing::Answer { to: form, answer: Answer::Text("top".into()) }, "/api/session/ses_1/form/frm_3/reply", r#"{"answer":{"edge":"top"}}"#),
            (prompt("ses_1", "hi"), "/api/session/ses_1/prompt", r#"{"text":"hi"}"#),
        ];
        for (out, path, body) in cases {
            let (svc, server) = mock(204, Duration::ZERO);
            assert_eq!(send_to(&svc, &out, Duration::from_secs(5)), Ok(()));
            let req = server.join().unwrap();
            assert!(req.starts_with(&format!("POST {path} HTTP/1.1\r\n")), "{req}");
            assert!(req.lines().any(|l| l.eq_ignore_ascii_case("authorization: Basic b3BlbmNvZGU6cHc=")), "{req}");
            assert!(req.lines().any(|l| l.eq_ignore_ascii_case("content-type: application/json")), "{req}");
            assert!(req.ends_with(body), "{req}");
        }
    }

    #[test]
    fn a_reply_to_an_answered_request_says_so_and_other_failures_give_the_reason() {
        for status in [404, 409] {
            let (svc, server) = mock(status, Duration::ZERO);
            assert_eq!(send_to(&svc, &to_per(Answer::Allow), Duration::from_secs(5)), Err(ReplyError::AlreadyAnswered));
            server.join().unwrap();
        }
        assert_eq!(ReplyError::AlreadyAnswered.to_string(), "already answered");

        let (svc, server) = mock(500, Duration::ZERO);
        let err = send_to(&svc, &to_per(Answer::Allow), Duration::from_secs(5)).unwrap_err();
        assert!(matches!(&err, ReplyError::Failed(_)) && err.to_string().starts_with("failed: "), "{err}");
        server.join().unwrap();
    }

    #[test]
    fn a_message_to_a_session_that_is_gone_says_so() {
        let (svc, server) = mock(404, Duration::ZERO);
        assert_eq!(send_to(&svc, &prompt("ses_1", "hi"), Duration::from_secs(5)), Err(ReplyError::Failed("no such session".into())));
        server.join().unwrap();
    }

    #[test]
    fn a_slow_service_times_out() {
        // Without the deadline the send would get the 204 and succeed.
        let (svc, _server) = mock(204, Duration::from_secs(6));
        let start = Instant::now();
        assert!(matches!(send_to(&svc, &to_per(Answer::Allow), Duration::from_millis(300)), Err(ReplyError::Failed(_))));
        assert!(start.elapsed() < Duration::from_secs(4), "{:?}", start.elapsed());
    }

    #[test]
    fn a_refused_send_makes_no_request() {
        // Port 9 has no listener: a request would fail with a connection error, not these.
        let svc = Service { url: "http://127.0.0.1:9".into(), auth: String::new(), pid: None };
        let bad = Outgoing::Answer { to: Reply::opencode_permission("ses_1/../x", "per_2", vec![]), answer: Answer::Allow };
        assert_eq!(send_to(&svc, &bad, Duration::from_secs(1)), Err(ReplyError::Failed("bad request id".into())));
        assert_eq!(send_to(&svc, &to_per(Answer::Choose("x".into())), Duration::from_secs(1)), Err(ReplyError::Failed("that answer does not fit this request".into())));
        assert_eq!(send_to(&svc, &prompt("ses_1", " "), Duration::from_secs(1)), Err(ReplyError::Failed("nothing to send".into())));
    }

    #[test]
    fn opencode_claude_and_t3_have_senders_and_rex_says_not_yet() {
        assert!(can_send(Tool::OpenCode) && can_send(Tool::Claude) && can_send(Tool::T3));
        assert!(!can_send(Tool::Rex));
        // This test process runs no hook server, so a Claude answer says so.
        let claude = Reply { route: Route::Claude { session: "c1".into(), ask: "a1".into() }, shape: Shape::Permission { always: vec![] } };
        assert!(matches!(send(&Outgoing::Answer { to: claude, answer: Answer::Allow }), Err(ReplyError::Failed(m)) if m.contains("not running")));
        assert_eq!(ReplyError::Unsupported(Tool::Rex).to_string(), "Rex replies are not supported yet");
    }

    #[test]
    fn a_steer_is_unsupported_for_every_tool_but_t3_and_sends_nothing() {
        // The Claude prompt would type into a terminal and OpenCode's would post to its server;
        // a refused steer reaches neither, so no hook server or service is needed here.
        for (to, tool) in [
            (PromptTo::OpenCode { session: "ses_1".into() }, Tool::OpenCode),
            (PromptTo::Claude { session: "c1".into(), pid: None, config: None }, Tool::Claude),
        ] {
            let steer = Outgoing::Prompt { to, text: "stop".into(), delivery: Delivery::Steer { run: "r1".into() } };
            assert_eq!(send(&steer), Err(ReplyError::Unsupported(tool)));
        }
    }

    fn oc_api(args: &[&str]) -> Value {
        let out = Command::new(find_bin("opencode")).arg("api").args(args).stdin(Stdio::null()).output().expect("opencode api");
        assert!(out.status.success(), "opencode api {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
    }

    /// Deletes the test session when the test ends, passed or not.
    struct DeleteSession(String);

    impl Drop for DeleteSession {
        fn drop(&mut self) {
            let path = format!("/api/session/{}", self.0);
            let out = Command::new(find_bin("opencode")).args(["api", "DELETE", &path]).stdin(Stdio::null()).output();
            eprintln!("live_opencode_reply: DELETE {path}: {:?}", out.map(|o| o.status));
        }
    }

    fn pending(sid: &str) -> Vec<Value> {
        oc_api(&["GET", &format!("/api/session/{sid}/permission")]).get("data").and_then(Value::as_array).cloned().unwrap_or_default()
    }

    /// Makes a real OpenCode session ask for bash, answers "once" with the rail's own reply
    /// function, and checks that OpenCode no longer holds the request. Deletes the session.
    /// Run with `cargo test -p ward-app -- --ignored live_opencode_reply`.
    #[test]
    #[ignore = "creates and deletes a session on the OpenCode service, and runs a free model"]
    fn live_opencode_reply() {
        let dir = std::env::temp_dir().join(format!("agent-ward-approve-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("opencode.json"), r#"{"permission":{"bash":"ask"}}"#).unwrap();
        let dir = dir.to_string_lossy().into_owned();

        let body = serde_json::json!({
            "title": "rail e2e approve",
            "location": { "directory": dir },
            "model": { "providerID": "opencode", "id": "deepseek-v4.1-flash-free" },
        });
        let created = oc_api(&["POST", "/api/session", "-d", &body.to_string()]);
        let sid = created.pointer("/data/id").or_else(|| created.get("id")).and_then(Value::as_str).expect("session id").to_owned();
        let _cleanup = DeleteSession(sid.clone());
        eprintln!("live_opencode_reply: session {sid} in {dir}");

        oc_api(&["POST", &format!("/api/session/{sid}/prompt"), "-d", r#"{"text":"Use the bash tool to run exactly: echo ward-approve-ok"}"#]);
        let start = Instant::now();
        let request = loop {
            if let Some(id) = pending(&sid).first().and_then(|p| p.get("id")).and_then(Value::as_str) {
                break id.to_owned();
            }
            assert!(start.elapsed() < Duration::from_secs(120), "no permission request within 120 s");
            std::thread::sleep(Duration::from_millis(500));
        };
        eprintln!("live_opencode_reply: pending {request} after {:?}", start.elapsed());

        let allow = |request: &str| Outgoing::Answer { to: Reply::opencode_permission(sid.clone(), request, vec![]), answer: Answer::Allow };
        send(&allow(&request)).expect("the rail's reply");
        let start = Instant::now();
        while !pending(&sid).is_empty() {
            assert!(start.elapsed() < Duration::from_secs(10), "the request is still pending 10 s after the reply");
            std::thread::sleep(Duration::from_millis(200));
        }
        eprintln!("live_opencode_reply: {request} answered once; no pending permission left");
        // A second reply to the same request is the 404 the row shows as "already answered".
        assert_eq!(send(&allow(&request)), Err(ReplyError::AlreadyAnswered));
    }

    fn temp_file(name: &str, text: Option<&str>) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("ward-{name}-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        if let Some(text) = text {
            std::fs::write(&path, text).unwrap();
        }
        path
    }

    #[test]
    fn a_missing_or_broken_service_file_says_so_with_its_fix() {
        let missing = temp_file("missing", None);
        assert_eq!(read_service_at(&missing).err(), Some(problem::opencode_no_service()));
        for text in ["not json", r#"{"password":"pw"}"#] {
            let broken = temp_file("broken", Some(text));
            assert_eq!(read_service_at(&broken).err(), Some(problem::opencode_bad_service_file()), "{text}");
        }
    }

    #[test]
    fn a_service_off_this_mac_never_gets_the_password() {
        for url in ["http://192.168.1.5:4096", "https://127.0.0.1:4096", "http://evil.com:4096", "http://127.0.0.1.evil.com:80", "http://x@evil.com:1"] {
            let file = temp_file("remote", Some(&format!(r#"{{"url":"{url}","password":"pw"}}"#)));
            assert!(matches!(read_service_at(&file), Err(p) if p == problem::opencode_not_local(url)), "{url}");
        }
        for url in ["http://127.0.0.1:4096", "http://localhost:4096/", "http://[::1]:4096"] {
            let file = temp_file("local", Some(&format!(r#"{{"url":"{url}","password":"pw"}}"#)));
            assert!(read_service_at(&file).is_ok(), "{url}");
        }
    }

    #[test]
    fn an_unreachable_service_says_how_it_failed() {
        // Port 9 has no listener: refused.
        let svc = Service { url: "http://127.0.0.1:9".into(), auth: String::new(), pid: None };
        assert_eq!(get_json(&svc, "/api/session/active").err(), Some(problem::opencode_unreachable("http://127.0.0.1:9", Unreachable::Refused)));
        for (status, why) in [(401, Unreachable::Unauthorized), (403, Unreachable::Unauthorized), (500, Unreachable::Status(500))] {
            let (svc, server) = mock(status, Duration::ZERO);
            let url = svc.url.clone();
            assert_eq!(get_json(&svc, "/api/session/active").err(), Some(problem::opencode_unreachable(&url, why)), "{status}");
            server.join().unwrap();
        }
    }

    #[test]
    fn a_service_that_does_not_answer_times_out() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_millis(200))).build().into();
        let err = agent.get(format!("{url}/api/event")).call().unwrap_err();
        assert_eq!(unreachable(&url, "event stream", &err), problem::opencode_unreachable(&url, Unreachable::TimedOut));
        drop(listener);
    }

    #[test]
    fn a_health_change_keeps_the_first_failure_time_and_the_newest_reason() {
        let mut b = Board::default();
        apply_health(&mut b, Tool::OpenCode, Err(problem::opencode_no_service()), 10);
        apply_health(&mut b, Tool::OpenCode, Err(problem::opencode_unreachable("http://h:1", Unreachable::Refused)), 20);
        assert_eq!(b.health(Tool::OpenCode), Health::Down { since: 10, reason: problem::opencode_unreachable("http://h:1", Unreachable::Refused) });
        apply_health(&mut b, Tool::OpenCode, Ok(()), 30);
        assert_eq!(b.health(Tool::OpenCode), Health::Live { since: 30 });
    }

    #[test]
    fn rex_left_out_of_an_explicit_feed_list_is_quietly_off() {
        assert_eq!(rex_off(problem::rex_missing(), true).fix, None, "the default feeds: Rex is optional");
        assert_eq!(rex_off(problem::rex_missing(), false), problem::rex_missing(), "--feeds named rex: say how to fix it");
    }

    // ------------------------------------------------------------ the OpenCode feed's session
    //
    // How it fails: a stream that goes silent without closing keeps stale rows looking live; a
    // reconnect after a long healthy run waits the full backoff; one session that vanishes
    // between the active list and its detail drops the whole feed; a 200 with no list (or a
    // detail with no list) reads as "nothing pending" and clears real asks; asks on idle sessions
    // never show after a (re)start; an event for a session the rail never saw makes a nameless
    // row with no folder.

    /// What the fake service answers on one path.
    enum Fake {
        Json(u16, String),
        /// An event stream: these lines at once, then the connection stays open this long.
        Stream(Vec<String>, Duration),
        /// No answer: the connection closes, or is reset.
        Close,
        Reset,
    }

    /// A fake OpenCode service on a local port. Each connection gets its own thread, so the
    /// event stream and the resync's calls run side by side. `route` sees the path with its query.
    fn fake(route: impl Fn(&str) -> Fake + Send + Sync + 'static) -> Service {
        fake_on(0, route)
    }

    fn fake_on(port: u16, route: impl Fn(&str) -> Fake + Send + Sync + 'static) -> Service {
        use std::io::Write;
        let listener = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let route = Arc::new(route);
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let route = route.clone();
                std::thread::spawn(move || {
                    let mut conn = conn;
                    let mut head = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        match conn.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split_whitespace().nth(1).unwrap_or_default().to_owned();
                    match route(&path) {
                        Fake::Json(status, body) => {
                            let _ = write!(conn, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                        }
                        Fake::Stream(lines, hold) => {
                            let _ = write!(conn, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n");
                            for line in lines {
                                let _ = writeln!(conn, "{line}");
                            }
                            let _ = conn.flush();
                            std::thread::sleep(hold);
                        }
                        Fake::Close => {}
                        Fake::Reset => reset(conn),
                    }
                });
            }
        });
        Service { url, auth: "Basic b3BlbmNvZGU6cHc=".into(), pid: None }
    }

    /// Closes `conn` so that the other end reads "connection reset", not an end.
    #[allow(unsafe_code)]
    fn reset(conn: std::net::TcpStream) {
        use std::os::fd::AsRawFd;
        let now = libc::linger { l_onoff: 1, l_linger: 0 };
        // SAFETY: the socket is open, and the value is a `linger` of the length given.
        let set = unsafe { libc::setsockopt(conn.as_raw_fd(), libc::SOL_SOCKET, libc::SO_LINGER, (&raw const now).cast(), size_of::<libc::linger>() as libc::socklen_t) };
        assert_eq!(set, 0);
    }

    /// A free port below the ones the system hands to other tests, another one at each call.
    fn unused_port() -> u16 {
        static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let first = ((std::process::id() + 100 * CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst)) % 10_000) as u16;
        (0..10_000).map(|i| 20_000 + (first + i) % 10_000).find(|port| std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok()).expect("a free port")
    }

    fn json_ok(v: Value) -> Fake {
        Fake::Json(200, v.to_string())
    }

    fn not_found() -> Fake {
        Fake::Json(404, r#"{"name":"NotFoundError"}"#.into())
    }

    /// A sink that applies each change to a board of its own, at once.
    fn board_sink() -> (Sink, Arc<std::sync::Mutex<Board>>) {
        let board = Arc::new(std::sync::Mutex::new(Board::default()));
        let b = board.clone();
        let sink: Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), now_ms()));
        (sink, board)
    }

    fn info(id: &str, title: &str, dir: &str) -> Fake {
        json_ok(serde_json::json!({ "data": { "id": id, "title": title, "location": { "directory": dir } } }))
    }

    fn permission(id: &str, sid: &str, command: &str) -> Value {
        serde_json::json!({ "id": id, "sessionID": sid, "action": "shell", "resources": [command] })
    }

    fn oc(id: &str) -> ward_core::Key {
        ward_core::Key::new(Tool::OpenCode, id)
    }

    #[test]
    fn a_silent_event_stream_hits_its_deadline_and_ends_so_the_feed_reconnects() {
        let svc = fake(|path| match path {
            p if p.starts_with("/api/event") => Fake::Stream(vec![": heartbeat".into(), String::new()], Duration::from_secs(10)),
            "/api/session/active" => json_ok(serde_json::json!({ "data": {} })),
            _ => not_found(),
        });
        let (sink, board) = board_sink();
        // The limit also covers the first bytes, so it leaves room for a busy machine.
        let start = Instant::now();
        let end = opencode_session(&svc, &sink, Duration::from_secs(1));
        assert!(start.elapsed() < Duration::from_secs(5), "returned at the deadline, not when the service closed: {:?}", start.elapsed());
        assert!(matches!(&end, Ended::AfterSync(p) if p.what.contains("no event or heartbeat")), "it had synced, so the next try starts at once, and it says why: {:?}", match &end { Ended::AfterSync(p) | Ended::BeforeSync(p) | Ended::NotThere(p) => p.what.clone() });
        assert!(matches!(board.lock().unwrap().health(Tool::OpenCode), Health::Live { .. }));
    }

    #[test]
    fn the_backoff_starts_over_after_a_synced_connection_and_doubles_up_to_15_s_before_one() {
        let s = Duration::from_secs;
        assert_eq!(next_backoff(s(15), &Ended::AfterSync("event stream closed".into())), s(1));
        assert_eq!(next_backoff(s(1), &Ended::BeforeSync("refused".into())), s(2));
        assert_eq!(next_backoff(s(8), &Ended::BeforeSync("refused".into())), s(15));
        assert_eq!(next_backoff(s(15), &Ended::BeforeSync("refused".into())), s(15));
    }

    // How the wait for a service fails: a service that comes back waits out a long sleep; an idle
    // Mac without OpenCode redraws for news it already has; a broken service is asked more often
    // than before, or a service that replaces it waits for the broken one's turn.

    /// `board_sink`, which also counts the changes sent to the UI thread.
    fn counting_sink() -> (Sink, Arc<std::sync::Mutex<Board>>, Arc<std::sync::atomic::AtomicUsize>) {
        let (to_board, board) = board_sink();
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = sent.clone();
        let sink: Sink = Arc::new(move |change| {
            to_board(change);
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        });
        (sink, board, sent)
    }

    /// Runs the feed on its own thread with a short look and the longest backoff already reached.
    fn feed_after_a_long_outage(file: &std::path::Path, sink: Sink) {
        let file = file.to_owned();
        std::thread::spawn(move || opencode_feed(&file, &sink, Duration::from_millis(5), MAX_BACKOFF));
    }

    /// Whether `ok` holds within 8 s: well under [`MAX_BACKOFF`], so a feed that sleeps it out fails.
    fn soon(ok: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while !ok() {
            if start.elapsed() > Duration::from_secs(8) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        true
    }

    fn write_service(file: &std::path::Path, url: &str) {
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, serde_json::json!({ "url": url, "password": "pw" }).to_string()).unwrap();
        std::fs::rename(tmp, file).unwrap();
    }

    /// A service with one ask waiting on `ses_a`.
    fn one_ask(path: &str) -> Fake {
        match path {
            p if p.starts_with("/api/event") => Fake::Stream(vec![": heartbeat".into(), String::new()], Duration::from_secs(30)),
            "/api/session/active" => json_ok(serde_json::json!({ "data": { "ses_a": {} } })),
            "/api/session/ses_a" => info("ses_a", "Waits", "/w/a"),
            "/api/session/ses_a/permission" => json_ok(serde_json::json!({ "data": [permission("per_a", "ses_a", "ls")] })),
            "/api/session/ses_a/form" => json_ok(serde_json::json!({ "data": [] })),
            _ => not_found(),
        }
    }

    fn shows_the_ask(board: &std::sync::Mutex<Board>) -> bool {
        let b = board.lock().unwrap();
        matches!(b.health(Tool::OpenCode), Health::Live { .. }) && b.get(&oc("ses_a")).and_then(|s| s.top_ask()).is_some_and(|a| a.id == "per_a")
    }

    #[test]
    fn an_absent_service_is_news_once_and_its_ask_shows_soon_after_it_starts() {
        let file = temp_file("starts", None);
        let (sink, board, sent) = counting_sink();
        feed_after_a_long_outage(&file, sink);
        let down = |why: Problem| soon(|| matches!(board.lock().unwrap().health(Tool::OpenCode), Health::Down { reason, .. } if reason == why));
        assert!(down(problem::opencode_no_service()));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 1, "the same news is sent once, however often the feed looks");

        // Nothing listens at the port the file names.
        let port = unused_port();
        let url = format!("http://127.0.0.1:{port}");
        write_service(&file, &url);
        assert!(down(problem::opencode_unreachable(&url, Unreachable::Refused)), "the panel names what is wrong now");
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 2);

        // It comes back at the same address, and its file does not change.
        fake_on(port, one_ask);
        assert!(soon(|| shows_the_ask(&board)), "the ask shows without waiting out the backoff");
    }

    #[test]
    fn a_broken_service_keeps_its_backoff_and_a_new_service_file_ends_it() {
        for how in ["401", "500", "closes", "resets"] {
            let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let n = asked.clone();
            let broken = fake(move |_| {
                n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                match how {
                    "closes" => Fake::Close,
                    "resets" => Fake::Reset,
                    status => Fake::Json(status.parse().unwrap(), "{}".into()),
                }
            });
            let file = temp_file(&format!("broken-{how}"), None);
            write_service(&file, &broken.url);
            let (sink, board, _) = counting_sink();
            feed_after_a_long_outage(&file, sink);
            assert!(soon(|| matches!(board.lock().unwrap().health(Tool::OpenCode), Health::Down { .. })));
            std::thread::sleep(Duration::from_millis(300));
            assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1, "{how}: one request, then the backoff");

            write_service(&file, &fake(one_ask).url);
            assert!(soon(|| shows_the_ask(&board)), "{how}: the new service does not wait for the broken one's turn");
        }
    }

    /// Asks must not look answerable while the service is gone, also the second time it goes for the
    /// same reason.
    #[test]
    fn a_service_that_goes_again_for_the_same_reason_shows_as_gone_again() {
        let svc = fake(|path| match one_ask(path) {
            Fake::Stream(lines, _) => Fake::Stream(lines, Duration::from_millis(50)),
            other => other,
        });
        let file = temp_file("goes-again", None);
        write_service(&file, &svc.url);
        let (to_board, board) = board_sink();
        let states = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = states.clone();
        let sink: Sink = Arc::new(move |change| {
            to_board(change);
            let state = match board.lock().unwrap().health(Tool::OpenCode) {
                Health::Down { reason, .. } => reason.what.clone(),
                Health::Live { .. } => "live".to_owned(),
                _ => return,
            };
            let mut seen = seen.lock().unwrap();
            if seen.last() != Some(&state) {
                seen.push(state);
            }
        });
        feed_after_a_long_outage(&file, sink);
        assert!(soon(|| states.lock().unwrap().len() >= 4), "live, gone, live, gone: {:?}", states.lock().unwrap());
        let states = states.lock().unwrap();
        assert_eq!((states[0].as_str(), states[2].as_str()), ("live", "live"));
        assert_eq!(states[1], states[3], "the same reason twice");
    }

    /// The password must not go sooner to whatever takes the port of an OpenCode that has ended.
    #[test]
    fn the_port_an_ended_service_left_behind_keeps_the_long_wait_and_a_new_file_ends_it() {
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let port = unused_port();
        let file = temp_file("left-behind", None);
        std::fs::write(&file, serde_json::json!({ "url": format!("http://127.0.0.1:{port}"), "password": "pw", "pid": ended.id() }).to_string()).unwrap();
        let (sink, board, _) = counting_sink();
        feed_after_a_long_outage(&file, sink);
        assert!(soon(|| matches!(board.lock().unwrap().health(Tool::OpenCode), Health::Down { .. })));

        let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let n = asked.clone();
        fake_on(port, move |_| {
            n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            not_found()
        });
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0, "the other program is not asked at every look");

        write_service(&file, &fake(one_ask).url);
        assert!(soon(|| shows_the_ask(&board)), "a new service shows at the next look");
    }

    #[test]
    fn a_session_gone_between_the_active_list_and_its_detail_is_skipped() {
        let svc = fake(|path| match path {
            "/api/session/active" => json_ok(serde_json::json!({ "data": { "ses_a": {}, "ses_b": {} } })),
            "/api/session/ses_a" | "/api/session/ses_a/permission" | "/api/session/ses_a/form" => not_found(),
            "/api/session/ses_b" => info("ses_b", "Still here", "/w/b"),
            "/api/session/ses_b/permission" => json_ok(serde_json::json!({ "data": [permission("per_b", "ses_b", "ls")] })),
            "/api/session/ses_b/form" => json_ok(serde_json::json!({ "data": [] })),
            _ => not_found(),
        });
        let (active, details) = resync(&svc).expect("one missing session does not fail the resync");
        let mut b = Board::default();
        opencode::reconcile(&mut b, &active, &details, 1);
        assert!(b.get(&oc("ses_a")).is_none());
        assert_eq!(b.get(&oc("ses_b")).and_then(|s| s.top_ask()).map(|a| a.id.as_str()), Some("per_b"));
    }

    #[test]
    fn a_200_without_a_list_is_an_error_and_the_board_keeps_its_asks() {
        for (active, perms) in [
            (serde_json::json!({ "data": null }), serde_json::json!({ "data": [] })),
            (serde_json::json!({ "nope": 1 }), serde_json::json!({ "data": [] })),
            (serde_json::json!({ "data": { "ses_a": {} } }), serde_json::json!({ "data": null })),
        ] {
            let (a, p) = (active.to_string(), perms.to_string());
            let svc = fake(move |path| match path {
                q if q.starts_with("/api/event") => Fake::Stream(vec![], Duration::from_secs(5)),
                "/api/session/active" => Fake::Json(200, a.clone()),
                "/api/session/ses_a" => info("ses_a", "Waits", "/w/a"),
                "/api/session/ses_a/permission" => Fake::Json(200, p.clone()),
                "/api/session/ses_a/form" => json_ok(serde_json::json!({ "data": [] })),
                _ => not_found(),
            });
            assert!(resync(&svc).is_err(), "{active} / {perms}");
            let (sink, board) = board_sink();
            let mut known = Board::default();
            opencode::apply_line(&mut known, &format!("data: {}", serde_json::json!({ "type": "permission.asked", "data": permission("per_a", "ses_a", "rm -rf build") })), 1);
            *board.lock().unwrap() = known;
            let end = opencode_session(&svc, &sink, Duration::from_secs(5));
            assert!(matches!(end, Ended::BeforeSync(_)), "{active} / {perms}");
            assert_eq!(board.lock().unwrap().get(&oc("ses_a")).map(|s| s.asks.len()), Some(1), "the known ask stays: {active} / {perms}");
        }
    }

    #[test]
    fn asks_on_idle_sessions_come_back_after_a_resync() {
        let svc = fake(|path| match path {
            "/api/session/active" => json_ok(serde_json::json!({ "data": {} })),
            "/api/debug/location" => json_ok(serde_json::json!([{ "directory": "/w/idle" }, { "directory": "/w/quiet" }])),
            "/api/permission/request?location%5Bdirectory%5D=%2Fw%2Fidle" => json_ok(serde_json::json!({ "data": [permission("per_i", "ses_i", "rm -rf dist")] })),
            "/api/form?location%5Bdirectory%5D=%2Fw%2Fidle" => json_ok(serde_json::json!({ "data": [] })),
            "/api/permission/request?location%5Bdirectory%5D=%2Fw%2Fquiet" | "/api/form?location%5Bdirectory%5D=%2Fw%2Fquiet" => json_ok(serde_json::json!({ "data": [] })),
            "/api/session/ses_i" => info("ses_i", "Waits while idle", "/w/idle"),
            "/api/session/ses_i/permission" => json_ok(serde_json::json!({ "data": [permission("per_i", "ses_i", "rm -rf dist")] })),
            "/api/session/ses_i/form" => json_ok(serde_json::json!({ "data": [] })),
            _ => not_found(),
        });
        let (active, details) = resync(&svc).expect("resync");
        let mut b = Board::default();
        opencode::reconcile(&mut b, &active, &details, 1);
        let s = b.get(&oc("ses_i")).expect("the idle session's row");
        assert_eq!((s.title.as_str(), s.dir.as_str()), ("Waits while idle", "/w/idle"));
        assert_eq!(s.top_ask().map(|a| a.summary.as_str()), Some("shell: rm -rf dist"));
    }

    #[test]
    fn a_pending_list_that_fails_fails_the_resync_so_the_board_keeps_its_idle_asks() {
        // Sol round 2: a 503 on one folder's permission list read as "nothing pending" and
        // cleared an idle ask that was still waiting.
        for broken in ["/api/permission/request", "/api/form"] {
            let svc = fake(move |path| match path {
                "/api/session/active" => json_ok(serde_json::json!({ "data": {} })),
                "/api/debug/location" => json_ok(serde_json::json!([{ "directory": "/w/idle" }])),
                p if p.starts_with(broken) => Fake::Json(503, "{}".into()),
                p if p.starts_with("/api/permission/request") || p.starts_with("/api/form") => json_ok(serde_json::json!({ "data": [] })),
                _ => not_found(),
            });
            assert!(resync(&svc).is_err(), "a failed {broken} must fail the resync");
        }
    }

    #[test]
    fn a_location_list_that_fails_other_than_404_fails_the_resync() {
        let svc = fake(|path| match path {
            "/api/session/active" => json_ok(serde_json::json!({ "data": {} })),
            "/api/debug/location" => Fake::Json(500, "{}".into()),
            _ => not_found(),
        });
        assert!(resync(&svc).is_err());
    }

    #[test]
    fn a_location_list_that_is_not_a_list_fails_the_resync_and_a_failed_folder_is_named() {
        // Sol round 3: a 200 with `null` read as "no folders" and cleared an idle ask.
        let svc = fake(|path| match path {
            "/api/session/active" => json_ok(serde_json::json!({ "data": {} })),
            "/api/debug/location" => Fake::Json(200, "null".into()),
            _ => not_found(),
        });
        assert!(resync(&svc).is_err());
        let svc = fake(|path| match path {
            "/api/session/active" => json_ok(serde_json::json!({ "data": {} })),
            "/api/debug/location" => json_ok(serde_json::json!([{ "directory": "/w/broken" }])),
            p if p.starts_with("/api/permission/request") => Fake::Json(503, "{}".into()),
            _ => not_found(),
        });
        let err = resync(&svc).err().expect("a failed folder fails the resync");
        assert!(err.what.contains("/w/broken"), "the error names the folder: {}", err.what);
    }

    #[test]
    fn without_the_location_list_the_resync_still_reads_the_active_sessions() {
        let svc = fake(|path| match path {
            "/api/session/active" => json_ok(serde_json::json!({ "data": { "ses_b": {} } })),
            "/api/session/ses_b" => info("ses_b", "Works", "/w/b"),
            "/api/session/ses_b/permission" | "/api/session/ses_b/form" => json_ok(serde_json::json!({ "data": [] })),
            _ => not_found(),
        });
        let (_, details) = resync(&svc).expect("a service without /api/debug/location still syncs");
        assert_eq!(details.len(), 1);
    }

    #[test]
    fn an_event_for_a_session_the_rail_never_saw_fetches_its_title_and_folder() {
        // The real `permission.asked` of a session that existed before the rail started
        // (proof/council/neon/opencode-sse-full.json), with its ids kept.
        let line = r#"data: {"id":"evt_24890e90d002dwBMA1hWh5iubt","created":1796513786125,"type":"permission.asked","location":{"directory":"/private/var/folders/l9/T/ward-neon-preexisting-fmnjbzr9"},"data":{"id":"per_24890e90d0015adiq23pjWAVRX","sessionID":"ses_db76f1ab4ffeI5e34Z4IJpjEJx","action":"shell","resources":["rm -rf dist"]}}"#;
        let svc = fake(move |path| match path {
            p if p.starts_with("/api/event") => Fake::Stream(vec![line.into(), String::new()], Duration::from_millis(600)),
            "/api/session/active" => json_ok(serde_json::json!({ "data": {} })),
            "/api/session/ses_db76f1ab4ffeI5e34Z4IJpjEJx" => info("ses_db76f1ab4ffeI5e34Z4IJpjEJx", "Clean the build output", "/private/var/folders/l9/T/ward-neon-preexisting-fmnjbzr9"),
            _ => not_found(),
        });
        let (sink, board) = board_sink();
        opencode_session(&svc, &sink, Duration::from_secs(5));
        let start = Instant::now();
        let key = oc("ses_db76f1ab4ffeI5e34Z4IJpjEJx");
        while board.lock().unwrap().get(&key).is_none_or(|s| s.title != "Clean the build output") {
            assert!(start.elapsed() < Duration::from_secs(30), "the title came: {:?}", board.lock().unwrap().get(&key).map(|s| s.title.clone()));
            std::thread::sleep(Duration::from_millis(20));
        }
        let b = board.lock().unwrap();
        let s = b.get(&key).unwrap();
        assert_eq!(s.dir, "/private/var/folders/l9/T/ward-neon-preexisting-fmnjbzr9");
        assert_eq!(s.top_ask().map(|a| a.id.as_str()), Some("per_24890e90d0015adiq23pjWAVRX"));
    }

    #[test]
    fn a_command_that_prints_past_the_cap_is_stopped() {
        let start = Instant::now();
        let out = run_within(sh("yes"), Duration::from_secs(60), 64 * 1024);
        assert!(matches!(&out, Err(e) if e.contains("more than")), "stopped at the cap, not the deadline: {out:?}");
        assert!(start.elapsed() < Duration::from_secs(5), "{:?}", start.elapsed());
    }

    #[test]
    fn a_failed_command_gives_its_error_text() {
        let done = run_within(sh("echo out; echo 'Error: not running' >&2; exit 2"), Duration::from_secs(5), OUTPUT_CAP).expect("it ran");
        assert!(!done.status.success());
        assert_eq!((done.stdout.as_str(), done.stderr.as_str()), ("out\n", "Error: not running\n"));
    }

    #[test]
    fn a_hung_command_is_killed_at_the_deadline() {
        let pid_file = std::env::temp_dir().join(format!("ward-deadline-{}", std::process::id()));
        let start = Instant::now();
        let out = stdout_within(sh(&format!("echo $$ > '{}'; exec sleep 60", pid_file.display())), Duration::from_secs(2));
        assert!(out.is_err(), "past the deadline is an error: {out:?}");
        assert!(start.elapsed() < Duration::from_secs(6), "returns at the deadline, took {:?}", start.elapsed());
        let pid = std::fs::read_to_string(&pid_file).expect("it ran");
        let _ = std::fs::remove_file(&pid_file);
        while Command::new("kill").args(["-0", pid.trim()]).stderr(std::process::Stdio::null()).status().unwrap().success() {
            assert!(start.elapsed() < Duration::from_secs(45), "the command was killed, not left to run");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
