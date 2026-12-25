//! The rail's side of Claude Code and Codex control: the socket server that holds each hook's
//! ask, the hooks themselves (`ward hook claude`, `ward hook codex`), a prompt typed into a
//! Claude session's terminal, and each hook's entry in its tool's settings (`ward claude-hook
//! install|uninstall`, `ward codex-hook install|uninstall`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc};
use std::time::{Duration, Instant};

use ward_core::claude_hook::{self, Agent, Arrival, Control, HookReply, HookRequest};
use ward_cli::policy_eval::{self, HookEnv};
use ward_core::policy::{ToolCall, Verdict};
use ward_core::risk::RiskLevel;
use ward_core::pre_tool::{PreToolAgent, PreToolRequest};
use ward_core::context::Change;
use ward_core::{Answer, Board, PromptTo, Reply, Route, claude, codex_hook};
use serde_json::{Value, json};

use crate::feeds::{ReplyError, Sink};

/// Overrides the socket path, for tests and for a second rail.
pub const SOCKET_ENV: &str = "WARD_CLAUDE_SOCKET";

/// Where the rail listens for its hook: `~/Library/Application Support/ward/claude.sock`,
/// or `$WARD_CLAUDE_SOCKET`.
pub fn socket_path() -> PathBuf {
    match std::env::var_os(SOCKET_ENV).filter(|p| !p.is_empty()) {
        Some(path) => path.into(),
        None => home().join("Library/Application Support/ward/claude.sock"),
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// The longest line either side reads: a `Write` ask carries the whole file.
const LINE_CAP: u64 = 32 << 20;

/// A hook that connects must send its ask within this.
const REQUEST_DEADLINE: Duration = Duration::from_secs(5);

/// A hook that stops reading must not hold up an answer.
const WRITE_DEADLINE: Duration = Duration::from_secs(2);

/// How long a file edit's ask waits for its change. A long file takes milliseconds, so past this a
/// read hangs (a dead network mount), and the ask shows without a change: it offers **Open session**.
const CHANGE_DEADLINE: Duration = Duration::from_secs(2);

/// The file edits that can wait for their change at once, far more than agents ask in one go. One
/// past it shows without a change.
const CHANGE_QUEUE: usize = 256;

// ---------------------------------------------------------------- the hook

/// `ward hook claude`: sends Claude's hook input to the rail at `socket` and waits for its
/// answer. Returns what to print, or `None` to print nothing, which leaves the ask to Claude's
/// own dialog: a session not run in a terminal (`CLAUDE_CODE_ENTRYPOINT` other than `cli`: T3
/// Code, `claude -p`, the SDK, an IDE), input that is not a hook's, no rail, or a rail that passes
/// or goes away. A session outside a terminal never shows `waiting` to `claude agents`, so the
/// rail could not tell when its ask ends, and it would hold the session up.
pub fn hook(stdin: &str, env: &HookEnv, socket: &Path) -> Option<String> {
    if env.entrypoint.as_deref().is_some_and(|e| e != "cli") {
        return None;
    }
    let mut req: HookRequest = serde_json::from_str(stdin).ok()?;
    req.config = env.config.clone();
    req.pid = env.pid;
    let stream = UnixStream::connect(socket).ok()?;
    let reply = exchange(&stream, &req, None, &Instant::now)?;
    claude_hook::decision(&req.tool_input, &reply)
}

/// Asks the running rail at `socket` about a call the `PreToolUse` policy escalated: the
/// escalation `ward hook claude|codex --pre-tool` plugs into [`ward_cli::policy_eval`]. Waits at
/// most [`HOLD`], well inside the hook's timeout, so the policy decides (a Red Zone call in bypass
/// is denied) before the tool could kill the hook and run the call. `None` when no rail answers.
pub fn escalate_pre_tool(req: &PreToolRequest, socket: &Path) -> Option<HookReply> {
    let agent = match req.agent {
        PreToolAgent::Claude => Agent::Claude,
        PreToolAgent::Codex => Agent::Codex,
    };
    let ask = HookRequest {
        agent,
        session_id: req.session_id.clone(),
        cwd: req.cwd.clone(),
        tool_name: req.tool_name.clone(),
        tool_input: req.tool_input.clone(),
        config: req.config.clone(),
        pid: req.pid,
        transcript_path: req.transcript_path.clone(),
        title: req.title.clone(),
        red_zone: None,
    };
    escalate_within(&ask, socket, HOLD)
}

/// The policy's Red Zone category for `req` in its own folder (`~/.config/ward/policy.toml`
/// merged with the repo's `.ward.toml`), as the `PreToolUse` firewall judges it: `scope escape`
/// for a write outside the repo, `protected branch push` for a push to `main`. `None` when the
/// policy does not call it Red Zone or there is no folder. A deny rule counts as Red Zone.
pub fn red_zone(req: &HookRequest) -> Option<String> {
    red_zone_under(req, &policy_eval::global_policy_path())
}

/// [`red_zone`] with the user's policy file at `global`.
fn red_zone_under(req: &HookRequest, global: &Path) -> Option<String> {
    if req.cwd.is_empty() {
        return None;
    }
    let (policy, root) = policy_eval::load_effective_policy(global, Path::new(&req.cwd), None);
    let call = ToolCall { tool_name: &req.tool_name, tool_input: &req.tool_input, cwd: &req.cwd, repo_root: root.as_deref().and_then(Path::to_str) };
    match policy.evaluate(&call) {
        Verdict::Escalate { level: RiskLevel::RedZone, category, .. } | Verdict::Deny { category, .. } => Some(category.label().to_owned()),
        Verdict::Escalate { .. } | Verdict::Allow { .. } => None,
    }
}

fn escalate_within(ask: &HookRequest, socket: &Path, hold: Duration) -> Option<HookReply> {
    let stream = UnixStream::connect(socket).ok()?;
    exchange(&stream, ask, Some(Instant::now() + hold), &Instant::now)
}

/// Sends `req` as one line and reads the rail's one reply: a line that ends in a newline (a rail
/// that closes first gave no answer), by `deadline` when there is one. The deadline covers the
/// send and every read, so a rail that stalls or answers in parts cannot run past it. `now` is
/// the clock.
fn exchange(mut stream: &UnixStream, req: &HookRequest, deadline: Option<Instant>, now: &dyn Fn() -> Instant) -> Option<HookReply> {
    let left = || match deadline {
        Some(end) => end.checked_duration_since(now()).filter(|d| !d.is_zero()).map(Some),
        None => Some(None),
    };
    let mut out = serde_json::to_vec(req).ok()?;
    out.push(b'\n');
    let mut sent = 0;
    while sent < out.len() {
        stream.set_write_timeout(left()?).ok()?;
        sent += stream.write(&out[sent..]).ok().filter(|n| *n > 0)?;
    }
    let (mut line, mut buf) = (Vec::new(), [0u8; 4096]);
    let end = loop {
        stream.set_read_timeout(left()?).ok()?;
        let n = stream.read(&mut buf).ok().filter(|n| *n > 0)?;
        line.extend_from_slice(&buf[..n]);
        if let Some(end) = line.iter().position(|b| *b == b'\n') {
            break end;
        }
        if line.len() as u64 > LINE_CAP {
            return None;
        }
    };
    // A read can return at its timeout with the line's end: a reply whole only by then is late.
    left()?;
    serde_json::from_slice(&line[..end]).ok()
}

/// How long `ward hook codex` waits for the rail. Codex shows its own prompt only after the hook
/// returns (codex-spike.md), so past this the hook prints nothing and Codex asks in the terminal.
pub const HOLD: Duration = Duration::from_secs(600);

/// The longest first line of a rollout the Codex hook reads: Codex's `session_meta` line, about
/// 29 KB in Codex 0.174.
const META_CAP: u64 = 1 << 20;

/// `ward hook codex`: sends Codex's hook input to the rail at `socket` and waits up to `hold` for
/// its answer. `parent` is the Codex process that runs the hook. Returns what to print, or `None`
/// to print nothing, which leaves the ask to Codex's own prompt: a session outside Codex's
/// terminal UI (its rollout says so), input that is not a hook's, no rail, a rail that passes or
/// goes away, or no whole answer within `hold`. Codex takes only an allow, a deny with its reason,
/// or a pass.
pub fn hook_codex(stdin: &str, socket: &Path, parent: Option<u32>, hold: Duration) -> Option<String> {
    let deadline = Instant::now() + hold;
    let mut req: HookRequest = serde_json::from_str(stdin).ok()?;
    let rollout = std::fs::File::open(req.transcript_path.as_deref()?).ok()?;
    let mut first = String::new();
    BufReader::new(rollout.take(META_CAP)).read_line(&mut first).ok()?;
    if !codex_hook::terminal_session(first.trim()) {
        return None;
    }
    (req.agent, req.pid, req.config) = (Agent::Codex, parent, None);
    req.title = codex_thread_name(&req.session_id);
    let stream = UnixStream::connect(socket).ok()?;
    let reply = match exchange(&stream, &req, Some(deadline), &Instant::now)? {
        reply @ (HookReply::Allow | HookReply::Pass) => reply,
        HookReply::Deny { message } if !message.trim().is_empty() => HookReply::Deny { message },
        HookReply::Deny { .. } | HookReply::Answer { .. } => return None,
    };
    claude_hook::decision(&req.tool_input, &reply)
}

/// The tail of `session_index.jsonl` the hook reads for a thread's name.
const INDEX_TAIL: u64 = 256 << 10;

/// Codex's name for thread `session`, from `$CODEX_HOME/session_index.jsonl` (else `~/.codex`).
/// Codex names a thread after its first prompt, so a first ask can come before its name.
fn codex_thread_name(session: &str) -> Option<String> {
    let mut file = std::fs::File::open(ward_cli::commands::codex_home().join("session_index.jsonl")).ok()?;
    let len = file.metadata().ok()?.len();
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(len.saturating_sub(INDEX_TAIL))).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    codex_hook::thread_name(&String::from_utf8_lossy(&bytes), session)
}

/// `ward try`: asks the running rail at `socket` to show the demo ask. The error says how to
/// open the app when no rail listens there.
pub fn try_demo(socket: &Path) -> Result<(), String> {
    let closed = "the ward app is not running. Open it with: open -a Ward\nThen run: ward try".to_owned();
    let mut stream = UnixStream::connect(socket).map_err(|_| closed.clone())?;
    let _ = stream.set_read_timeout(Some(WRITE_DEADLINE));
    writeln!(stream, "{}", serde_json::to_string(&Control::Demo).map_err(|e| e.to_string())?).map_err(|_| closed.clone())?;
    let mut line = String::new();
    BufReader::new(stream.take(1024)).read_line(&mut line).map_err(|_| closed.clone())?;
    match serde_json::from_str::<Control>(line.trim()) {
        Ok(Control::Shown) => Ok(()),
        _ => Err("the running ward did not show the demo; quit it from the menu bar icon, open it again, then run: ward try".to_owned()),
    }
}

// ---------------------------------------------------------------- the server

static SERVER: OnceLock<Arc<Server>> = OnceLock::new();

/// Shows the demo ask on the rail ([`try_demo`]).
pub type Demo = Arc<dyn Fn() + Send + Sync>;

/// Starts the rail's hook server at [`socket_path`] for the sender to use. `demo` shows the demo
/// ask when `ward try` asks for it.
pub fn serve(sink: Sink, demo: Demo) -> Result<(), String> {
    let path = socket_path();
    let server = Server::start_full(&path, sink, None, Some(demo), Box::new(claude_hook::change_of)).map_err(|e| format!("{}: {e}", path.display()))?;
    SERVER.set(server).map_err(|_| "the hook server already runs".to_owned())
}

/// The running hook server, if [`serve`] started one.
pub fn server() -> Option<&'static Arc<Server>> {
    SERVER.get()
}

/// Holds each hook's connection until the rail answers, passes, or the hook goes.
pub struct Server {
    pending: Mutex<HashMap<String, UnixStream>>,
    next: AtomicU64,
    /// The thread that diffs file edits ([`diff_edits`]).
    differ: mpsc::SyncSender<ToDiff>,
    sink: Sink,
    /// Shows the demo ask for `ward try`.
    demo: Demo,
    /// The only user whose hooks the rail hears.
    uid: u32,
}

impl Server {
    pub fn start(path: &Path, sink: Sink) -> std::io::Result<Arc<Server>> {
        Self::start_for(path, sink, None)
    }

    /// [`Server::start`] for hooks run by `uid`; `None` for the user that runs the rail.
    pub fn start_for(path: &Path, sink: Sink, uid: Option<u32>) -> std::io::Result<Arc<Server>> {
        Self::start_full(path, sink, uid, None, Box::new(claude_hook::change_of))
    }

    /// [`Server::start_for`] with what shows the demo ask (`None` puts it on the board alone) and
    /// what makes a file edit's change.
    fn start_full(path: &Path, sink: Sink, uid: Option<u32>, demo: Option<Demo>, change_of: ChangeOf) -> std::io::Result<Arc<Server>> {
        let demo = demo.unwrap_or_else(|| {
            let sink = sink.clone();
            Arc::new(move || sink(Box::new(ward_core::demo::show)))
        });
        let dir = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        if !dir.exists() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        if path.exists() {
            if UnixStream::connect(path).is_ok() {
                return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "another rail is listening"));
            }
            // Left by a rail that quit.
            std::fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        // The rail made the socket, so it owns it.
        let uid = match uid {
            Some(uid) => uid,
            None => std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(path)?),
        };
        let (differ, edits) = mpsc::sync_channel(CHANGE_QUEUE);
        std::thread::Builder::new().name("rail-edit-diff".into()).spawn(move || diff_edits(&edits, &change_of))?;
        let server = Arc::new(Server { pending: Mutex::new(HashMap::new()), next: AtomicU64::new(1), differ, sink, demo, uid });
        let accepting = server.clone();
        std::thread::Builder::new().name("rail-claude-hook".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                let server = accepting.clone();
                std::thread::spawn(move || server.hold(stream));
            }
        })?;
        Ok(server)
    }

    /// One hook's connection, from its ask until it goes.
    fn hold(self: Arc<Self>, stream: UnixStream) {
        if peer_uid(&stream) != Some(self.uid) {
            return;
        }
        let Ok(mut reader) = stream.try_clone().map(BufReader::new) else { return };
        let _ = stream.set_read_timeout(Some(REQUEST_DEADLINE));
        let _ = stream.set_write_timeout(Some(WRITE_DEADLINE));
        let mut line = String::new();
        let read = (&mut reader).take(LINE_CAP).read_line(&mut line);
        if read.is_ok() && matches!(serde_json::from_str::<Control>(line.trim()), Ok(Control::Demo)) {
            (self.demo)();
            reply_control(&stream, Control::Shown);
            return;
        }
        let Some(mut req) = read.ok().and_then(|_| serde_json::from_str::<HookRequest>(line.trim()).ok()) else {
            reply(&stream, &HookReply::Pass);
            return;
        };
        let _ = stream.set_read_timeout(None);
        // Off the UI thread: what the policy calls this call where it runs. A hook's own value
        // can only add a confirm, so the rail keeps it.
        req.red_zone = req.red_zone.take().or_else(|| red_zone(&req));
        // Off the UI thread too: a long file takes milliseconds to read and diff. Before `pending`
        // holds the connection, so when the diff crashes this closes it and the tool decides.
        let mut change = None;
        if req.agent == Agent::Claude && matches!(req.tool_name.as_str(), "Edit" | "MultiEdit" | "Write") {
            let asked = Arc::new(req);
            let Ok(made) = self.change(&asked) else { return };
            change = made;
            // Taken back from the queue: a diff nobody waits for any more does not run.
            req = Arc::unwrap_or_clone(asked);
            // Answered in the terminal meanwhile: the ask would only ring and go.
            if hung_up(&stream) {
                return;
            }
        }
        let prefix = match req.agent {
            Agent::Claude => "cc",
            Agent::Codex => "cx",
        };
        let id = format!("{prefix}-{}", self.next.fetch_add(1, Ordering::Relaxed));
        let Ok(held) = stream.try_clone() else { return };
        self.pending.lock().expect("not poisoned").insert(id.clone(), held);
        let (server, ask) = (self.clone(), id.clone());
        (self.sink)(Box::new(move |b, now| {
            let arrival = match req.agent {
                Agent::Claude => claude_hook::arrive_with(b, &req, change, &ask, now),
                // On the UI thread, where the row's layout can be measured.
                Agent::Codex => codex_hook::arrive(b, &req, &ask, now, &crate::ui::shows_whole),
            };
            if arrival == Arrival::Pass {
                server.pass(&ask);
            }
        }));
        // The hook sends nothing more: the read ends when it exits or is killed.
        let mut buf = [0u8; 64];
        while matches!(reader.read(&mut buf), Ok(n) if n > 0) {}
        // An ask the rail took out of `pending` was answered or passed: whoever took it tells the
        // board, so a hook that exits at once cannot overtake the answer.
        if self.pending.lock().expect("not poisoned").remove(&id).is_some() {
            (self.sink)(Box::new(move |b, _| claude_hook::closed(b, &id)));
        }
    }

    /// The change the file edit `req` makes, or `None` when it is not made by [`CHANGE_DEADLINE`] or
    /// too many edits wait already. An error when the diff crashed.
    fn change(&self, req: &Arc<HookRequest>) -> Result<Option<Change>, DiffCrashed> {
        let (back, made) = mpsc::channel();
        match self.differ.try_send((Arc::downgrade(req), back)) {
            Ok(()) => {}
            Err(mpsc::TrySendError::Full(_)) => return Ok(None),
            Err(mpsc::TrySendError::Disconnected(_)) => return Err(DiffCrashed),
        }
        match made.recv_timeout(CHANGE_DEADLINE) {
            Ok(change) => Ok(change),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(DiffCrashed),
        }
    }

    /// Sends the rail's `answer` to the hook that holds `to`'s ask. One answer per ask: a second,
    /// or one after the hook went, is [`ReplyError::AlreadyAnswered`].
    pub fn answer(&self, to: &Reply, answer: &Answer) -> Result<(), ReplyError> {
        let (Route::Claude { ask, .. } | Route::Codex { ask, .. }) = &to.route else { return Err(ReplyError::Failed("not an ask a hook holds".into())) };
        let message = claude_hook::hook_reply(to, answer).map_err(ReplyError::Failed)?;
        let stream = self.pending.lock().expect("not poisoned").remove(ask).ok_or(ReplyError::AlreadyAnswered)?;
        if !reply(&stream, &message) {
            let ask = ask.clone();
            (self.sink)(Box::new(move |b, _| claude_hook::closed(b, &ask)));
            return Err(ReplyError::AlreadyAnswered);
        }
        let (ask, rejected) = (ask.clone(), matches!(answer, Answer::Deny { .. }));
        (self.sink)(Box::new(move |b, now| claude_hook::answered(b, &ask, rejected, now)));
        Ok(())
    }

    /// Tells the hook holding `ask` that the rail will not answer, so it exits with no output.
    pub fn pass(&self, ask: &str) {
        if let Some(stream) = self.pending.lock().expect("not poisoned").remove(ask) {
            reply(&stream, &HookReply::Pass);
        }
    }

    /// Passes each ask the board cleared without an answer (answered in the terminal).
    pub fn pass_dropped(&self, board: &mut Board) {
        for ask in claude_hook::take_dropped(board) {
            self.pass(&ask);
        }
    }
}

/// What makes a file edit's change: [`claude_hook::change_of`], or a test's own.
type ChangeOf = Box<dyn Fn(&HookRequest) -> Option<Change> + Send>;

/// A file edit to diff, while its hook's thread still waits for it, and where its change goes.
type ToDiff = (Weak<HookRequest>, mpsc::Sender<Option<Change>>);

/// The diff of a file edit panicked, or the thread that makes them is gone.
struct DiffCrashed;

/// Diffs one file edit after another on one thread, which reuses its memory: a long file's diff
/// needs 16 MB, and a thread per hook would each keep its own. An edit whose diff crashes gets
/// nothing back.
fn diff_edits(edits: &mpsc::Receiver<ToDiff>, change_of: &ChangeOf) {
    for (req, back) in edits {
        let Some(req) = req.upgrade() else { continue };
        let change = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| change_of(&req)));
        drop(req);
        if let Ok(change) = change {
            let _ = back.send(change);
        }
    }
}

/// The hook at the other end of `stream` has gone. False on any doubt.
#[allow(unsafe_code)]
fn hung_up(stream: &UnixStream) -> bool {
    let mut byte = 0u8;
    // SAFETY: the fd is a live socket and the buffer is one valid byte; the call only looks at it.
    unsafe { libc::recv(stream.as_raw_fd(), (&raw mut byte).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) == 0 }
}

/// Writes one reply line; false when the hook is gone.
fn reply(mut stream: &UnixStream, message: &HookReply) -> bool {
    let Ok(line) = serde_json::to_string(message) else { return false };
    writeln!(stream, "{line}").and_then(|_| stream.flush()).is_ok()
}

/// Writes one control line, as [`reply`] does.
fn reply_control(mut stream: &UnixStream, message: Control) {
    if let Ok(line) = serde_json::to_string(&message) {
        let _ = writeln!(stream, "{line}").and_then(|_| stream.flush());
    }
}

/// The user that runs the other end of `stream`.
#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let mut cred = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: the fd is a live Unix socket, `cred` is a valid `ucred` and `len` holds its size.
    let ok = unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) } == 0;
    (ok && len as usize == std::mem::size_of::<libc::ucred>()).then_some(cred.uid)
}

/// The user that runs the other end of `stream`.
#[cfg(not(target_os = "linux"))]
#[allow(unsafe_code)]
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    let (mut uid, mut gid) = (0, 0);
    // SAFETY: the fd is a live Unix socket and both pointers are to valid locals.
    let ok = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
    ok.then_some(uid)
}

// ---------------------------------------------------------------- a typed prompt

/// The answer when a session is not idle: typed text would join its work or answer its dialog.
pub const BUSY: &str = "Claude is busy; send when it is idle";

/// The answer when the session left idle between the paste and Enter.
const WOKE: &str = "Claude started working before the rail pressed Enter; nothing was sent, so check its input box";

/// What a prompt does to the terminal that runs a session.
pub(crate) trait Typist {
    /// Stashes any unsent draft in Claude's input box (Ctrl-S; Claude puts it back after the next
    /// submit) and pastes `text` as one bracketed paste, which a permission dialog ignores.
    fn stash_and_paste(&self, text: &str) -> Result<(), String>;
    fn enter(&self) -> Result<(), String>;
}

impl Typist for crate::jump::Terminal {
    fn stash_and_paste(&self, text: &str) -> Result<(), String> {
        crate::jump::Terminal::stash_and_paste(self, text)
    }
    fn enter(&self) -> Result<(), String> {
        crate::jump::Terminal::enter(self)
    }
}

/// Types `text` into the terminal that runs `to`'s session and presses Enter, so it arrives as
/// the user's own prompt. Only an idle session takes one, as its session file under `home`'s
/// config dir says, read again just before Enter: a dialog that opened meanwhile would take
/// Enter as its first option. A draft in the input box is stashed, not joined to the text.
pub fn prompt(home: &Path, to: &PromptTo, text: &str) -> Result<(), ReplyError> {
    prompt_via(home, to, text, |pid| crate::jump::terminal_of(pid).map(|t| Box::new(t) as Box<dyn Typist>))
}

pub(crate) fn prompt_via(home: &Path, to: &PromptTo, text: &str, find: impl FnOnce(u32) -> Result<Box<dyn Typist>, String>) -> Result<(), ReplyError> {
    let failed = |m: &str| ReplyError::Failed(m.to_owned());
    let PromptTo::Claude { session, pid, config } = to else { return Err(failed("not a Claude Code session")) };
    // Enter in the middle would send the first line alone; a control character could end the
    // bracketed paste early.
    let text: String = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ").chars().filter(|c| !c.is_control()).collect();
    if text.is_empty() {
        return Err(failed("nothing to send"));
    }
    let pid = pid.ok_or_else(|| failed("the rail does not know this session's process"))?;
    let dir = config.as_ref().map_or_else(|| home.join(".claude"), PathBuf::from);
    let idle = || -> Result<bool, ReplyError> {
        let file = std::fs::read_to_string(dir.join(format!("sessions/{pid}.json"))).ok().and_then(|f| claude::session_file(&f));
        let file = file.filter(|f| &f.session_id == session).ok_or_else(|| failed("Claude Code no longer runs this session"))?;
        Ok(file.status.as_deref() == Some("idle"))
    };
    if !idle()? {
        return Err(failed(BUSY));
    }
    if vim_mode(home, config.as_deref()) {
        return Err(failed("Claude Code is in vim mode, where typed text can run as commands; type it in the terminal"));
    }
    let terminal = find(pid).map_err(ReplyError::Failed)?;
    // Finding the terminal can take a second: look again.
    if !idle()? {
        return Err(failed(BUSY));
    }
    terminal.stash_and_paste(&text).map_err(ReplyError::Failed)?;
    if !idle()? {
        return Err(failed(WOKE));
    }
    terminal.enter().map_err(ReplyError::Failed)
}

/// Claude Code's `editorMode` is `vim`: in the config dir's `settings.json`, where Claude Code
/// keeps it now, or in its older global config, `~/.claude.json` for the default dir (or
/// `~/.claude/.claude.json` when `CLAUDE_CONFIG_DIR` names it), else `<dir>/.claude.json`.
fn vim_mode(home: &Path, config: Option<&str>) -> bool {
    let files = match config {
        Some(dir) => vec![PathBuf::from(dir).join("settings.json"), PathBuf::from(dir).join(".claude.json")],
        None => vec![home.join(".claude/settings.json"), home.join(".claude.json"), home.join(".claude/.claude.json")],
    };
    files.iter().any(|f| {
        let Ok(text) = std::fs::read_to_string(f) else { return false };
        serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("editorMode")?.as_str().map(|m| m == "vim")).unwrap_or(false)
    })
}

// ---------------------------------------------------------------- install

/// A tool's file of hooks, which the rail adds its one `PermissionRequest` entry to.
struct HookFile {
    path: PathBuf,
    /// The first copy of the file, made before the rail first changes it.
    backup: PathBuf,
    /// Present while the file is one the rail made, so uninstall removes it when nothing else is
    /// in it.
    made: PathBuf,
    /// The word after `hook` in the rail's command: `claude` or `codex`.
    agent: &'static str,
}

impl HookFile {
    fn new(dir: &Path, name: &str, agent: &'static str) -> Self {
        Self { path: dir.join(name), backup: dir.join(format!("{name}.ward-backup")), made: dir.join(format!("{name}.ward-made")), agent }
    }

    /// Claude Code's `settings.json` in `config`.
    fn claude(config: &Path) -> Self {
        Self::new(config, "settings.json", "claude")
    }

    /// Codex's `hooks.json` in `dir` (its `CODEX_HOME`).
    fn codex(dir: &Path) -> Self {
        Self::new(dir, "hooks.json", "codex")
    }
}

/// How long Claude lets the hook wait for the rail, in seconds.
const HOOK_TIMEOUT_S: u64 = 3600;

/// How long Codex lets the hook run, in seconds: a backstop a little past [`HOLD`].
const CODEX_HOOK_TIMEOUT_S: u64 = 660;

/// What Codex's status line shows while the hook waits for the rail.
const CODEX_STATUS: &str = "Waiting for your answer in ward";

/// The tools Codex asks about that the rail can show; any other tool never runs the hook.
const CODEX_MATCHER: &str = "^(Bash|apply_patch)$";

/// The hook's command line: `<binary> hook claude`, the binary quoted when it needs it.
pub fn hook_command(binary: &Path) -> String {
    command_for(binary, "claude")
}

/// Codex's hook command line: `<binary> hook codex`.
pub fn codex_hook_command(binary: &Path) -> String {
    command_for(binary, "codex")
}

fn command_for(binary: &Path, agent: &str) -> String {
    let bin = binary.to_string_lossy();
    let quoted = if bin.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.".contains(c)) { bin.into_owned() } else { format!("'{}'", bin.replace('\'', "'\\''")) };
    format!("{quoted} hook {agent}")
}

/// A hook entry the rail installed for `agent`, from any binary path: `<…/ward> hook <agent>`, or
/// the `agent-rail` binary from before the rename, so an install replaces that one in place.
fn ours(hook: &Value, agent: &str) -> bool {
    let suffix = format!(" hook {agent}");
    let Some(program) = hook.get("command").and_then(Value::as_str).and_then(|c| c.trim_end().strip_suffix(suffix.as_str())) else { return false };
    let program = program.trim().trim_matches('\'');
    matches!(Path::new(program).file_name().and_then(|n| n.to_str()), Some("ward" | "agent-rail"))
}

/// Removes the rail's `agent` hook entries from `PermissionRequest`, and each group and list that
/// leaves empty. True when it removed one.
fn remove_ours(settings: &mut Value, agent: &str) -> bool {
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else { return false };
    let Some(groups) = hooks.get_mut("PermissionRequest").and_then(Value::as_array_mut) else { return false };
    let mut removed = false;
    groups.retain_mut(|group| {
        let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else { return true };
        let before = list.len();
        list.retain(|h| !ours(h, agent));
        removed |= list.len() != before;
        !(list.is_empty() && before > 0)
    });
    if groups.is_empty() {
        hooks.remove("PermissionRequest");
    }
    if hooks.is_empty() {
        settings.as_object_mut().expect("checked by the caller").remove("hooks");
    }
    removed
}

/// Puts `entry` in `file`'s `PermissionRequest` list and `pre_tool_cmd` in its `PreToolUse` list
/// in place of the rail's own. `None` when both are there already, unchanged; else what changed,
/// and whether it replaced an older entry.
fn put_entry(file: &HookFile, entry: Value, pre_tool_cmd: &str, pre_tool_timeout_s: u64) -> Result<Option<(Vec<String>, bool)>, String> {
    let (mut settings, existed) = read_settings(&file.path)?;
    let current = settings.pointer("/hooks/PermissionRequest").and_then(Value::as_array).map(|groups| {
        groups.iter().filter(|g| g.get("hooks").and_then(Value::as_array).is_some_and(|l| l.iter().any(|h| ours(h, file.agent)))).collect::<Vec<_>>()
    });
    if settings.pointer("/hooks").is_some_and(|h| !h.is_object()) || settings.pointer("/hooks/PermissionRequest").is_some_and(|p| !p.is_array()) {
        return Err(format!("{}: `hooks.PermissionRequest` is not a list; left unchanged", file.path.display()));
    }
    let perm_same = current.as_deref() == Some(&[&entry]);
    let pre_changed = match file.agent {
        "claude" => ward_core::pre_tool::install_claude_pre_tool(&mut settings, pre_tool_cmd, pre_tool_timeout_s),
        _ => ward_core::pre_tool::install_codex_pre_tool(&mut settings, pre_tool_cmd, pre_tool_timeout_s),
    }
    .map_err(|e| format!("{}: {e}", file.path.display()))?;
    if perm_same && !pre_changed {
        return Ok(None);
    }
    let replaced = if perm_same {
        true
    } else {
        let had = remove_ours(&mut settings, file.agent);
        let hooks = settings.as_object_mut().expect("read_settings checks").entry("hooks").or_insert_with(|| json!({}));
        let groups = hooks.as_object_mut().expect("checked above").entry("PermissionRequest").or_insert_with(|| json!([]));
        groups.as_array_mut().expect("checked above").push(entry);
        had
    };
    let failed = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let mut changes = Vec::new();
    if existed && !file.backup.exists() {
        // `copy` follows a symlink and keeps the file's mode.
        std::fs::copy(&file.path, &file.backup).map_err(|e| failed(&file.backup, e))?;
        changes.push(format!("{}: saved a copy of the file before the first change", file.backup.display()));
    }
    write_settings(&file.path, &settings, existed)?;
    if !existed {
        std::fs::write(&file.made, "").map_err(|e| failed(&file.made, e))?;
    }
    Ok(Some((changes, replaced)))
}

/// Removes the rail's hooks (`PermissionRequest` and `PreToolUse`) from `file`, and nothing else;
/// a file the rail made goes too when the hook was all it held. It never saves a backup: the file
/// now holds the rail's own hook.
fn remove_entry(file: &HookFile) -> Result<Vec<String>, String> {
    let (mut settings, existed) = read_settings(&file.path)?;
    let removed_perm = existed && remove_ours(&mut settings, file.agent);
    let removed_pre = existed
        && match file.agent {
            "claude" => ward_core::pre_tool::remove_claude_pre_tool(&mut settings),
            _ => ward_core::pre_tool::remove_codex_pre_tool(&mut settings),
        };
    if !existed || (!removed_perm && !removed_pre) {
        return Ok(vec![format!("{}: no ward hook to remove", file.path.display())]);
    }
    let made = file.made.exists();
    let mut changes = Vec::new();
    if made && settings.as_object().is_some_and(serde_json::Map::is_empty) {
        std::fs::remove_file(&file.path).map_err(|e| format!("{}: {e}", file.path.display()))?;
        changes.push(format!("{}: removed the file, which ward made", file.path.display()));
    } else {
        write_settings(&file.path, &settings, existed)?;
        changes.push(format!("{}: removed the ward hooks (PreToolUse and PermissionRequest)", file.path.display()));
    }
    if made {
        // Anything left in the file is the user's now.
        let _ = std::fs::remove_file(&file.made);
    }
    Ok(changes)
}

/// Adds the rail's `PreToolUse` and `PermissionRequest` hooks to `config`'s settings, or updates
/// their commands. Returns what changed, one line each.
pub fn install(config: &Path, command: &str) -> Result<Vec<String>, String> {
    let file = HookFile::claude(config);
    let entry = json!({ "matcher": "*", "hooks": [{ "type": "command", "command": command, "timeout": HOOK_TIMEOUT_S }] });
    let pre_cmd = format!("{command} --pre-tool");
    let Some((mut changes, replaced)) = put_entry(&file, entry, &pre_cmd, HOOK_TIMEOUT_S)? else {
        return Ok(vec![format!("{}: the ward hook is already installed", file.path.display())]);
    };
    changes.push(if replaced {
        format!("{}: updated the ward hooks to `{command}` (and `--pre-tool`)", file.path.display())
    } else {
        format!("{}: added PreToolUse and PermissionRequest hooks (matcher `*`, timeout {HOOK_TIMEOUT_S} s) for `{command}`", file.path.display())
    });
    Ok(changes)
}

/// Removes the rail's hooks from `config`'s settings, and nothing else.
pub fn uninstall(config: &Path) -> Result<Vec<String>, String> {
    remove_entry(&HookFile::claude(config))
}

/// Adds the rail's `PreToolUse` and `PermissionRequest` hooks to Codex's `dir/hooks.json`, or
/// updates their commands. Codex runs a new or changed hook only once the user trusts it, so the
/// last line says how.
pub fn codex_install(dir: &Path, command: &str) -> Result<Vec<String>, String> {
    let file = HookFile::codex(dir);
    let entry = json!({ "matcher": CODEX_MATCHER, "hooks": [{ "type": "command", "command": command, "timeout": CODEX_HOOK_TIMEOUT_S, "statusMessage": CODEX_STATUS }] });
    let pre_cmd = format!("{command} --pre-tool");
    let Some((mut changes, replaced)) = put_entry(&file, entry, &pre_cmd, CODEX_HOOK_TIMEOUT_S)? else {
        return Ok(vec![format!("{}: the ward hook is already installed", file.path.display())]);
    };
    changes.push(if replaced {
        format!("{}: updated the ward hooks to `{command}` (and `--pre-tool`)", file.path.display())
    } else {
        format!("{}: added PreToolUse and PermissionRequest hooks for `{command}`", file.path.display())
    });
    changes.push("Codex skips a new or changed hook until you trust it: start codex and choose \"Review hooks\", or run /hooks".to_owned());
    Ok(changes)
}

/// Removes the rail's hook from Codex's `dir/hooks.json`, and nothing else.
pub fn codex_uninstall(dir: &Path) -> Result<Vec<String>, String> {
    remove_entry(&HookFile::codex(dir))
}

/// The settings as JSON, `{}` when the file does not exist yet, and whether it did.
fn read_settings(path: &Path) -> Result<(Value, bool), String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((json!({}), false)),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let settings: Value = serde_json::from_str(&text).map_err(|e| format!("{}: not valid JSON ({e}); left unchanged", path.display()))?;
    if !settings.is_object() {
        return Err(format!("{}: not a JSON object; left unchanged", path.display()));
    }
    Ok((settings, true))
}

/// Writes the settings to `path`. The new text goes to a temporary file beside the real file (the
/// target of a symlinked file), with the old file's mode, and is synced before it replaces the
/// old one, so a crash leaves the old or the new settings and a symlink stays a symlink.
fn write_settings(path: &Path, settings: &Value, existed: bool) -> Result<(), String> {
    let failed = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| failed(dir, e))?;
    let target = if existed { std::fs::canonicalize(path).map_err(|e| failed(path, e))? } else { path.to_path_buf() };
    let mode = if existed { std::fs::metadata(&target).map_err(|e| failed(&target, e))?.permissions().mode() & 0o7777 } else { 0o600 };
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())? + "\n";
    let mut tmp_name = target.file_name().unwrap_or_default().to_owned();
    tmp_name.push(".ward-tmp");
    let tmp = target.with_file_name(tmp_name);
    let written = (|| {
        let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(mode).open(&tmp)?;
        // `mode` on open is masked by the umask; set it exactly.
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, &target)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(failed(&target, e));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ward_core::{Key, Shape, State, Tool};
    use std::time::Instant;

    /// A path in a fresh folder that is removed when the value drops.
    struct Scratch {
        dir: PathBuf,
        path: PathBuf,
    }

    impl Scratch {
        /// `name` in this folder, which then lives as long as the result.
        fn file(self, name: &str) -> Scratch {
            let me = std::mem::ManuallyDrop::new(self);
            let dir = me.dir.clone();
            Scratch { path: dir.join(name), dir }
        }
    }

    impl std::ops::Deref for Scratch {
        type Target = Path;
        fn deref(&self) -> &Path {
            &self.path
        }
    }

    impl AsRef<Path> for Scratch {
        fn as_ref(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn temp_dir(name: &str) -> Scratch {
        // Short: a socket path must fit in 104 bytes.
        let dir = PathBuf::from(format!("/tmp/ar-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch { path: dir.clone(), dir }
    }

    fn board_sink() -> (Sink, Arc<Mutex<Board>>) {
        let board = Arc::new(Mutex::new(Board::default()));
        let b = board.clone();
        let sink: Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), crate::feeds::now_ms()));
        (sink, board)
    }

    fn input(session: &str, tool: &str, tool_input: Value) -> String {
        json!({ "session_id": session, "transcript_path": "/t.jsonl", "cwd": "/work/app", "permission_mode": "default",
            "hook_event_name": "PermissionRequest", "tool_name": tool, "tool_input": tool_input, "permission_suggestions": [] })
        .to_string()
    }

    fn env() -> HookEnv {
        HookEnv { entrypoint: Some("cli".into()), pid: Some(4242), ..HookEnv::default() }
    }

    /// Runs the hook on its own thread, as Claude would.
    fn run_hook(stdin: String, env: HookEnv, socket: &Path) -> std::thread::JoinHandle<Option<String>> {
        let socket = socket.to_owned();
        std::thread::spawn(move || hook(&stdin, &env, &socket))
    }

    /// What the hook printed, if it ended within 3 s: a hook the rail should refuse must not hang.
    fn hook_within(stdin: String, env: HookEnv, socket: &Path) -> Option<Option<String>> {
        let (tx, rx) = std::sync::mpsc::channel();
        let socket = socket.to_owned();
        std::thread::spawn(move || tx.send(hook(&stdin, &env, &socket)));
        rx.recv_timeout(Duration::from_secs(3)).ok()
    }

    fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
        let start = Instant::now();
        while !ok() {
            assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn top_reply(board: &Mutex<Board>, session: &str) -> Option<Reply> {
        board.lock().unwrap().get(&Key::new(Tool::Claude, session))?.top_ask()?.reply.clone()
    }

    fn started(name: &str) -> (Scratch, Arc<Server>, Arc<Mutex<Board>>) {
        let socket = temp_dir(name).file("claude.sock");
        let (sink, board) = board_sink();
        let server = Server::start(&socket, sink).unwrap();
        (socket, server, board)
    }

    /// A Bash ask through the hook, until the rail shows it. Returns the hook and the ask's reply.
    fn ask(socket: &Path, board: &Mutex<Board>, session: &str, command: &str) -> (std::thread::JoinHandle<Option<String>>, Reply) {
        let hook = run_hook(input(session, "Bash", json!({ "command": command })), env(), socket);
        wait_for("the ask", || top_reply(board, session).is_some());
        (hook, top_reply(board, session).unwrap())
    }

    /// A git repository in a fresh folder, with one commit on `main`.
    fn repo(name: &str) -> Scratch {
        let dir = temp_dir(name);
        let git = |args: &[&str]| assert!(std::process::Command::new("git").current_dir(&*dir).args(args).output().unwrap().status.success(), "git {args:?}");
        git(&["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("a.txt"), "a\n").unwrap();
        git(&["add", "a.txt"]);
        git(&["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "commit", "-qm", "init"]);
        dir
    }

    #[test]
    fn the_rail_judges_red_zone_by_where_the_call_runs() {
        let dir = repo("rz");
        let root = std::fs::canonicalize(&*dir).unwrap();
        let cwd = root.to_string_lossy().into_owned();
        let no_policy = Path::new("/nonexistent/ward/policy.toml");
        let req = |tool: &str, input: Value| HookRequest { session_id: "s1".into(), cwd: cwd.clone(), tool_name: tool.into(), tool_input: input, ..Default::default() };
        let outside = req("Write", json!({ "file_path": "/Users/nobody-ward/notes.txt", "content": "x" }));
        assert_eq!(red_zone_under(&outside, no_policy).as_deref(), Some("scope escape"));
        assert_eq!(red_zone_under(&req("Bash", json!({ "command": "git push origin main" })), no_policy).as_deref(), Some("protected branch push"));
        let inside = req("Write", json!({ "file_path": root.join("b.txt"), "content": "x" }));
        assert_eq!(red_zone_under(&inside, no_policy), None, "a write inside the repo");
        assert_eq!(red_zone_under(&req("Bash", json!({ "command": "git push origin feature" })), no_policy), None);
        assert_eq!(red_zone_under(&req("Bash", json!({ "command": "ls" })), no_policy), None);
        assert_eq!(red_zone_under(&HookRequest { cwd: String::new(), ..outside }, no_policy), None, "no folder, no verdict");
    }

    #[test]
    fn a_held_ask_carries_the_policy_s_red_zone_to_the_rail() {
        let (socket, _server, board) = started("rzh");
        let dir = repo("rzr");
        let cwd = std::fs::canonicalize(&*dir).unwrap().to_string_lossy().into_owned();
        let line = json!({ "session_id": "s1", "cwd": cwd, "hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": { "command": "git push origin main" } }).to_string();
        let _hook = run_hook(line, env(), &socket);
        wait_for("the ask", || top_reply(&board, "s1").is_some());
        let b = board.lock().unwrap();
        let ask = b.get(&Key::new(Tool::Claude, "s1")).unwrap().top_ask().unwrap().clone();
        assert!(!ask.destructive(), "no command in it destroys anything");
        assert_eq!(ask.danger(&b), ["protected branch push"]);
    }

    #[test]
    fn an_edit_s_change_is_made_before_the_ui_thread_runs() {
        // A UI thread that is busy: board changes wait here until the test runs them.
        type Queued = Box<dyn FnOnce(&mut Board, ward_core::Millis) + Send>;
        let queue: Arc<Mutex<Vec<Queued>>> = Arc::default();
        let waiting = queue.clone();
        let sink: Sink = Arc::new(move |change| waiting.lock().unwrap().push(change));
        let dir = temp_dir("late");
        let socket = dir.join("claude.sock");
        let server = Server::start(&socket, sink).unwrap();
        let calls = [
            ("Write", json!({ "file_path": dir.join("Write"), "content": "one\n2\n" })),
            ("Edit", json!({ "file_path": dir.join("Edit"), "old_string": "two", "new_string": "2", "replace_all": true })),
        ];
        for (tool, tool_input) in calls {
            let file = dir.join(tool);
            std::fs::write(&file, "one\ntwo\n").unwrap();
            let hook = run_hook(input("s1", tool, tool_input), env(), &socket);
            wait_for("the ask to reach the UI thread", || !queue.lock().unwrap().is_empty());
            std::fs::write(&file, "another call wrote this\n").unwrap();
            let mut board = Board::default();
            for change in std::mem::take(&mut *queue.lock().unwrap()) {
                change(&mut board, 1_000);
            }
            let asks = &board.get(&Key::new(Tool::Claude, "s1")).expect("the ask is on the board").asks;
            let shown = claude_hook::change(&board, &asks[0].id).expect("and has its change at once");
            use ward_core::context::DiffLine::{Add, Del, Same};
            assert_eq!(shown.lines, [Same("one".into()), Del("two".into()), Add("2".into())], "{tool}");
            server.pass(&asks[0].id);
            assert_eq!(hook.join().unwrap(), None, "a pass prints nothing");
        }
    }

    /// A rail whose diffs are made by `change_of`.
    fn started_with(name: &str, sink: Sink, change_of: impl Fn(&HookRequest) -> Option<Change> + Send + 'static) -> (Scratch, Arc<Server>) {
        let socket = temp_dir(name).file("claude.sock");
        let server = Server::start_full(&socket, sink, None, None, Box::new(change_of)).unwrap();
        (socket, server)
    }

    /// A new file's `Write` in `session`.
    fn write(session: &str) -> String {
        input(session, "Write", json!({ "file_path": "/nonexistent-ward/new.txt", "content": "new\n" }))
    }

    /// `session`'s ask: its id, that it is a file edit, and that the rail has its change.
    fn shown_edit(board: &Mutex<Board>, session: &str) -> Option<(String, bool, bool)> {
        let b = board.lock().unwrap();
        let ask = b.get(&Key::new(Tool::Claude, session))?.top_ask()?;
        Some((ask.id.clone(), ask.edits_file(), claude_hook::change(&b, &ask.id).is_some()))
    }

    #[test]
    fn a_read_that_hangs_leaves_every_edit_s_ask_on_the_rail_without_its_change() {
        let (sink, board) = board_sink();
        let (resume, hang) = std::sync::mpsc::channel::<()>();
        let made: Arc<Mutex<Vec<String>>> = Arc::default();
        let log = made.clone();
        let (socket, server) = started_with("hang", sink, move |req| {
            log.lock().unwrap().push(req.session_id.clone());
            if req.session_id == "stuck" {
                let _ = hang.recv();
            }
            claude_hook::change_of(req)
        });
        let mut hooks = vec![run_hook(write("stuck"), env(), &socket)];
        wait_for("the read to hang", || !made.lock().unwrap().is_empty());
        hooks.push(run_hook(write("later"), env(), &socket));
        for session in ["stuck", "later"] {
            wait_for("the ask", || shown_edit(&board, session).is_some());
            let (_, edits_file, has_change) = shown_edit(&board, session).unwrap();
            assert!(edits_file && !has_change, "{session}: a file edit with no change, so it offers Open session");
        }
        // Once the disk answers, edits have their change again, and the one that gave up is skipped.
        resume.send(()).unwrap();
        hooks.push(run_hook(write("after"), env(), &socket));
        wait_for("the next edit", || shown_edit(&board, "after").is_some());
        assert!(shown_edit(&board, "after").unwrap().2, "with its change");
        assert_eq!(*made.lock().unwrap(), ["stuck", "after"]);
        for session in ["stuck", "later", "after"] {
            server.pass(&shown_edit(&board, session).unwrap().0);
        }
        for hook in hooks {
            assert_eq!(hook.join().unwrap(), None);
        }
    }

    #[test]
    fn a_hook_that_goes_while_its_edit_waits_never_reaches_the_board() {
        let (inner, board) = board_sink();
        let updates = Arc::new(AtomicU64::new(0));
        let count = updates.clone();
        let sink: Sink = Arc::new(move |change| {
            count.fetch_add(1, Ordering::SeqCst);
            inner(change);
        });
        let (resume, hang) = std::sync::mpsc::channel::<()>();
        let (began, begun) = std::sync::mpsc::channel::<()>();
        let (socket, server) = started_with("gone", sink, move |req| {
            if req.session_id == "gone" {
                began.send(()).unwrap();
                let _ = hang.recv();
            }
            claude_hook::change_of(req)
        });
        let mut conn = UnixStream::connect(&socket).unwrap();
        writeln!(conn, "{}", write("gone")).unwrap();
        begun.recv_timeout(Duration::from_secs(5)).expect("its change is being made");
        drop(conn);
        resume.send(()).unwrap();
        let hook = run_hook(write("next"), env(), &socket);
        wait_for("the next edit", || shown_edit(&board, "next").is_some());
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(updates.load(Ordering::SeqCst), 1, "only the next edit's ask reached the board");
        server.pass(&shown_edit(&board, "next").unwrap().0);
        assert_eq!(hook.join().unwrap(), None);
    }

    #[test]
    fn twenty_edits_at_once_all_have_their_change() {
        let (sink, board) = board_sink();
        let (socket, server) = started_with("many", sink, |req| {
            // Slow enough that the others queue up behind it.
            std::thread::sleep(Duration::from_millis(5));
            claude_hook::change_of(req)
        });
        let sessions: Vec<String> = (0..20).map(|i| format!("s{i}")).collect();
        let hooks: Vec<_> = sessions.iter().map(|s| run_hook(write(s), env(), &socket)).collect();
        for session in &sessions {
            wait_for("the ask", || shown_edit(&board, session).is_some());
            let (id, _, has_change) = shown_edit(&board, session).unwrap();
            assert!(has_change, "{session}");
            server.pass(&id);
        }
        for hook in hooks {
            assert_eq!(hook.join().unwrap(), None);
        }
    }

    fn decision(out: &str) -> Value {
        serde_json::from_str::<Value>(out).unwrap()["hookSpecificOutput"]["decision"].clone()
    }

    #[test]
    fn with_no_rail_the_hook_prints_nothing_at_once() {
        let dir = temp_dir("down");
        let start = Instant::now();
        assert_eq!(hook(&input("s1", "Bash", json!({ "command": "ls" })), &env(), &dir.join("absent.sock")), None);
        // A socket file left by a rail that quit refuses.
        let stale = dir.join("stale.sock");
        drop(UnixListener::bind(&stale).unwrap());
        assert_eq!(hook(&input("s1", "Bash", json!({ "command": "ls" })), &env(), &stale), None);
        assert!(start.elapsed() < Duration::from_secs(1), "Claude's dialog is not held up");
    }

    #[test]
    fn allow_reaches_claude_and_clears_the_ask() {
        let (socket, server, board) = started("allow");
        let (hook, reply) = ask(&socket, &board, "s1", "ls -la");
        {
            let b = board.lock().unwrap();
            let s = b.get(&Key::new(Tool::Claude, "s1")).unwrap();
            assert_eq!(s.state(), State::NeedsApproval);
            assert_eq!(s.top_ask().unwrap().summary, "shell: ls -la");
            assert!(matches!(s.jump, ward_core::Jump::ClaudeSession { pid: Some(4242), .. }), "the hook's CLAUDE_PID finds the terminal");
        }
        server.answer(&reply, &Answer::Allow).unwrap();
        assert_eq!(decision(&hook.join().unwrap().expect("printed")), json!({ "behavior": "allow" }));
        let mut b = board.lock().unwrap();
        assert!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().asks.is_empty());
        assert_eq!(b.take_answered().len(), 1);
    }

    #[test]
    fn an_answer_counts_its_wait_even_when_the_hook_exits_before_the_rail_records_it() {
        // Finding 10: the hook reads the answer and exits; if its "closed" reached the board
        // before the answerer's "answered", the ask went with no wait counted. A sink that is slow
        // on the answering thread forces that order.
        let board = Arc::new(Mutex::new(Board::default()));
        let b = board.clone();
        let sink: Sink = Arc::new(move |change| {
            if std::thread::current().name() == Some("answerer") {
                std::thread::sleep(Duration::from_millis(300));
            }
            change(&mut b.lock().unwrap(), crate::feeds::now_ms())
        });
        let socket = temp_dir("race").file("claude.sock");
        let server = Server::start(&socket, sink).unwrap();
        let (hook, reply) = ask(&socket, &board, "s1", "ls");
        let answerer = std::thread::Builder::new().name("answerer".into()).spawn(move || server.answer(&reply, &Answer::Deny { reason: None })).unwrap();
        hook.join().unwrap();
        answerer.join().unwrap().unwrap();
        let mut b = board.lock().unwrap();
        assert_eq!(b.take_answered().len(), 1, "the answer is counted");
        assert!(b.get(&Key::new(Tool::Claude, "s1")).unwrap().denied.is_some(), "the row shows the deny");
    }

    #[test]
    fn a_deny_carries_its_reason_and_a_second_answer_is_refused() {
        let (socket, server, board) = started("deny");
        let (hook, reply) = ask(&socket, &board, "s1", "rm -rf build");
        server.answer(&reply, &Answer::Deny { reason: Some("use cargo clean".into()) }).unwrap();
        assert_eq!(decision(&hook.join().unwrap().unwrap()), json!({ "behavior": "deny", "message": "use cargo clean" }));
        assert_eq!(server.answer(&reply, &Answer::Allow), Err(ReplyError::AlreadyAnswered), "one answer per ask");
        assert!(board.lock().unwrap().get(&Key::new(Tool::Claude, "s1")).unwrap().denied.is_some());
    }

    #[test]
    fn a_question_is_answered_by_its_label() {
        let (socket, server, board) = started("question");
        let question = json!({ "questions": [{ "question": "Which edge?", "header": "Edge", "multiSelect": false, "options": [{ "label": "Left" }, { "label": "Right" }] }] });
        let hook = run_hook(input("s1", "AskUserQuestion", question), env(), &socket);
        wait_for("the question", || top_reply(&board, "s1").is_some());
        let reply = top_reply(&board, "s1").unwrap();
        assert!(matches!(reply.shape, Shape::Question { .. }));
        assert!(server.answer(&reply, &Answer::Choose("Up".into())).is_err(), "not one of its options");
        server.answer(&reply, &Answer::Choose("Right".into())).unwrap();
        let d = decision(&hook.join().unwrap().unwrap());
        assert_eq!((d["behavior"].as_str(), &d["updatedInput"]["answers"]), (Some("allow"), &json!({ "Which edge?": "Right" })));
    }

    #[test]
    fn a_question_the_rail_cannot_answer_passes_at_once() {
        let (socket, _server, board) = started("passq");
        let multi = json!({ "questions": [{ "question": "Which?", "multiSelect": true, "options": [{ "label": "A" }, { "label": "B" }] }] });
        assert_eq!(run_hook(input("s1", "AskUserQuestion", multi), env(), &socket).join().unwrap(), None);
        assert!(board.lock().unwrap().get(&Key::new(Tool::Claude, "s1")).is_none());
    }

    #[test]
    fn a_killed_hook_takes_its_ask_off_the_rail() {
        let (socket, server, board) = started("killed");
        let mut conn = UnixStream::connect(&socket).unwrap();
        let req = HookRequest { session_id: "s1".into(), cwd: "/w".into(), tool_name: "Bash".into(), tool_input: json!({ "command": "ls" }), config: None, pid: None, ..Default::default() };
        writeln!(conn, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        wait_for("the ask", || top_reply(&board, "s1").is_some());
        let reply = top_reply(&board, "s1").unwrap();
        drop(conn);
        wait_for("the ask to go", || top_reply(&board, "s1").is_none());
        assert_eq!(server.answer(&reply, &Answer::Allow), Err(ReplyError::AlreadyAnswered), "too late");
    }

    #[test]
    fn a_duplicate_answer_is_refused_and_the_hook_reads_one_line() {
        let (socket, server, board) = started("dup");
        let conn = UnixStream::connect(&socket).unwrap();
        let req = HookRequest { session_id: "s1".into(), cwd: "/w".into(), tool_name: "Bash".into(), tool_input: json!({ "command": "ls" }), config: None, pid: None, ..Default::default() };
        writeln!(&conn, "{}", serde_json::to_string(&req).unwrap()).unwrap();
        wait_for("the ask", || top_reply(&board, "s1").is_some());
        let reply = top_reply(&board, "s1").unwrap();
        server.answer(&reply, &Answer::Allow).unwrap();
        assert_eq!(server.answer(&reply, &Answer::Deny { reason: None }), Err(ReplyError::AlreadyAnswered), "the hook is still connected");
        conn.shutdown(std::net::Shutdown::Write).unwrap();
        let mut lines = String::new();
        BufReader::new(&conn).read_to_string(&mut lines).unwrap();
        assert_eq!(lines.lines().collect::<Vec<_>>(), [r#"{"decision":"allow"}"#]);
    }

    #[test]
    fn an_answer_in_the_terminal_ends_the_hook_with_no_output() {
        let (socket, server, board) = started("terminal");
        let (hook, _) = ask(&socket, &board, "s1", "ls");
        let listed = |status: &str| json!([{ "kind": "interactive", "cwd": "/work/app", "startedAt": 1, "pid": 4242, "sessionId": "s1", "status": status, "waitingFor": "permission prompt" }]).to_string();
        {
            let mut b = board.lock().unwrap();
            claude::apply_snapshot(&mut b, &listed("waiting"), crate::feeds::now_ms()).unwrap();
            claude::apply_snapshot(&mut b, &listed("busy"), crate::feeds::now_ms()).unwrap();
            server.pass_dropped(&mut b);
        }
        assert_eq!(hook.join().unwrap(), None, "Claude keeps the terminal's answer");
        assert!(top_reply(&board, "s1").is_none());
    }

    #[test]
    fn a_rail_that_goes_away_mid_wait_leaves_claude_s_dialog() {
        let socket = temp_dir("restart").file("claude.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let hook = run_hook(input("s1", "Bash", json!({ "command": "ls" })), env(), &socket);
        let (conn, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&conn).read_line(&mut line).unwrap();
        drop(conn);
        drop(listener);
        assert_eq!(hook.join().unwrap(), None);
    }

    #[test]
    fn a_malformed_line_gets_a_pass_and_shows_nothing() {
        let (socket, _server, board) = started("malformed");
        let mut conn = UnixStream::connect(&socket).unwrap();
        writeln!(conn, "{{\"cwd\": 3}}").unwrap();
        let mut line = String::new();
        BufReader::new(&conn).read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<HookReply>(line.trim()).unwrap(), HookReply::Pass);
        assert!(board.lock().unwrap().keys(Tool::Claude).is_empty());
        // Malformed stdin never reaches the rail.
        assert_eq!(hook("not json", &env(), &socket), None);
        assert!(board.lock().unwrap().keys(Tool::Claude).is_empty());
    }

    #[test]
    fn a_t3_code_session_s_hook_stays_out_of_the_rail() {
        let (socket, _server, board) = started("t3");
        let t3 = HookEnv { entrypoint: Some("t3-code".into()), ..env() };
        assert_eq!(hook_within(input("s1", "Bash", json!({ "command": "ls" })), t3, &socket), Some(None), "prints nothing, at once");
        assert!(board.lock().unwrap().keys(Tool::Claude).is_empty());
    }

    #[test]
    fn a_print_mode_sdk_or_ide_session_s_hook_stays_out_of_the_rail() {
        // Finding 8: `claude -p` (entrypoint `sdk-cli`, proof/w5/print-mode-probe-*.txt) never
        // shows `waiting`, so its ask held the session until the board dropped it.
        let (socket, _server, board) = started("sdk");
        for entry in ["sdk-cli", "sdk-ts", "claude-vscode"] {
            let other = HookEnv { entrypoint: Some(entry.into()), ..env() };
            assert_eq!(hook_within(input("s1", "Bash", json!({ "command": "ls" })), other, &socket), Some(None), "{entry}: prints nothing, at once");
        }
        assert!(board.lock().unwrap().keys(Tool::Claude).is_empty());
    }

    #[test]
    fn two_asks_in_one_session_are_answered_apart() {
        let (socket, server, board) = started("two");
        let (first, reply1) = ask(&socket, &board, "s1", "ls");
        let second = run_hook(input("s1", "Bash", json!({ "command": "pwd" })), env(), &socket);
        wait_for("both asks", || board.lock().unwrap().get(&Key::new(Tool::Claude, "s1")).unwrap().asks.len() == 2);
        server.answer(&reply1, &Answer::Deny { reason: None }).unwrap();
        assert_eq!(decision(&first.join().unwrap().unwrap())["behavior"], "deny");
        let reply2 = top_reply(&board, "s1").expect("the second still waits");
        assert_ne!(reply2.request(), reply1.request());
        server.answer(&reply2, &Answer::Allow).unwrap();
        assert_eq!(decision(&second.join().unwrap().unwrap())["behavior"], "allow");
    }

    #[test]
    fn only_the_owner_can_reach_the_socket() {
        let (socket, _server, _board) = started("perms");
        assert_eq!(std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777, 0o600);
        let fresh = temp_dir("perms2").file("sub/claude.sock");
        let (sink, board) = board_sink();
        let me = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(&socket).unwrap());
        let _strict = Server::start_for(&fresh, sink, Some(me + 1)).unwrap();
        assert_eq!(std::fs::metadata(fresh.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700, "a dir the rail makes is private");
        assert_eq!(hook_within(input("s1", "Bash", json!({ "command": "ls" })), env(), &fresh), Some(None), "another user's hook is refused at once");
        assert!(board.lock().unwrap().keys(Tool::Claude).is_empty());
    }

    #[test]
    fn a_second_rail_does_not_take_a_live_socket_but_reuses_a_stale_one() {
        let (socket, _server, _board) = started("second");
        let (sink, _) = board_sink();
        assert_eq!(Server::start(&socket, sink.clone()).err().map(|e| e.kind()), Some(std::io::ErrorKind::AddrInUse));
        let stale = temp_dir("stale").file("claude.sock");
        drop(UnixListener::bind(&stale).unwrap());
        // A fork in another test can hold the listener's fd for a moment before its exec.
        wait_for("the old listener to close", || UnixStream::connect(&stale).is_err());
        if let Err(e) = Server::start(&stale, sink) {
            panic!("a socket left by a rail that quit: {e}");
        }
    }

    // ------------------------------------------------------------ Codex
    //
    // Failure modes: with no rail the hook makes Codex wait; a session outside Codex's terminal UI
    // (T3 Code, `codex exec`) is held; an allow or a deny never reaches Codex in its format; a hook
    // holds Codex's prompt forever; a Codex answer is refused by the server; the ask stays after
    // its hook ends.

    /// A rollout file whose first line names `originator`, and Codex's hook input that points at it.
    fn codex_input(dir: &Path, originator: &str, command: &str) -> String {
        let rollout = dir.join(format!("rollout-{originator}.jsonl"));
        std::fs::write(&rollout, format!("{}\n", json!({ "type": "session_meta", "payload": { "id": "x1", "originator": originator } }))).unwrap();
        json!({ "session_id": "x1", "turn_id": "t1", "transcript_path": rollout, "cwd": "/work/api", "hook_event_name": "PermissionRequest",
            "model": "gpt-6.2-sol", "permission_mode": "default", "tool_name": "Bash", "tool_input": { "command": command, "description": "?" } })
        .to_string()
    }

    fn run_codex(stdin: String, socket: &Path, hold: Duration) -> std::thread::JoinHandle<Option<String>> {
        let socket = socket.to_owned();
        std::thread::spawn(move || hook_codex(&stdin, &socket, Some(77), hold))
    }

    fn codex_row(board: &Mutex<Board>) -> Option<Reply> {
        board.lock().unwrap().get(&Key::new(Tool::Codex, "x1"))?.top_ask()?.reply.clone()
    }

    #[test]
    fn a_codex_hook_with_no_rail_prints_nothing_at_once() {
        let dir = temp_dir("cx-down");
        let start = Instant::now();
        assert_eq!(hook_codex(&codex_input(&dir, "codex-tui", "ls"), &dir.join("absent.sock"), Some(77), HOLD), None);
        assert!(start.elapsed() < Duration::from_secs(1), "Codex's prompt is not held up");
    }

    #[test]
    fn a_codex_session_outside_the_terminal_ui_never_reaches_the_rail() {
        let (socket, _server, board) = started("cx-other");
        let dir = socket.parent().unwrap().to_owned();
        for originator in ["codex_exec", "t3code"] {
            let out = run_codex(codex_input(&dir, originator, "ls"), &socket, HOLD);
            assert_eq!(out.join().unwrap(), None, "{originator}");
        }
        let no_transcript = json!({ "session_id": "x1", "cwd": "/w", "tool_name": "Bash", "tool_input": { "command": "ls" } }).to_string();
        assert_eq!(hook_codex(&no_transcript, &socket, Some(77), HOLD), None);
        assert!(board.lock().unwrap().keys(Tool::Codex).is_empty());
    }

    #[test]
    fn a_codex_allow_and_a_deny_with_its_reason_reach_codex_and_clear_the_row() {
        let (socket, server, board) = started("cx-answer");
        let dir = socket.parent().unwrap().to_owned();
        let hook = run_codex(codex_input(&dir, "codex-tui", "touch b.txt"), &socket, HOLD);
        wait_for("the Codex ask", || codex_row(&board).is_some());
        {
            let b = board.lock().unwrap();
            let s = b.get(&Key::new(Tool::Codex, "x1")).unwrap();
            assert_eq!((s.top_ask().unwrap().summary.as_str(), &s.jump), ("shell: touch b.txt", &ward_core::Jump::Codex { pid: Some(77) }));
        }
        let reply = codex_row(&board).unwrap();
        assert!(server.answer(&reply, &Answer::AllowAlways).is_err(), "no Always for Codex");
        server.answer(&reply, &Answer::Allow).unwrap();
        assert_eq!(decision(&hook.join().unwrap().expect("printed")), json!({ "behavior": "allow" }));
        wait_for("the row to go", || board.lock().unwrap().keys(Tool::Codex).is_empty());

        let hook = run_codex(codex_input(&dir, "codex-tui", "rm -rf target"), &socket, HOLD);
        wait_for("the second ask", || codex_row(&board).is_some());
        server.answer(&codex_row(&board).unwrap(), &Answer::Deny { reason: Some("use cargo clean".into()) }).unwrap();
        assert_eq!(decision(&hook.join().unwrap().unwrap()), json!({ "behavior": "deny", "message": "use cargo clean" }));
    }

    #[test]
    fn a_codex_ask_nobody_answers_goes_back_to_codex_s_prompt_after_the_hold() {
        let (socket, server, board) = started("cx-hold");
        let dir = socket.parent().unwrap().to_owned();
        let hook = run_codex(codex_input(&dir, "codex-tui", "ls"), &socket, Duration::from_millis(300));
        wait_for("the Codex ask", || codex_row(&board).is_some());
        let reply = codex_row(&board).unwrap();
        assert_eq!(hook.join().unwrap(), None, "no output: Codex shows its own prompt");
        wait_for("the row to go", || board.lock().unwrap().keys(Tool::Codex).is_empty());
        assert_eq!(server.answer(&reply, &Answer::Allow), Err(ReplyError::AlreadyAnswered), "too late");
    }

    /// A fake rail at `socket` that reads the hook's line, then plays `script`: each step waits
    /// until its time from the read, then writes its bytes. The rail closes after the last step.
    fn scripted_rail(socket: &Path, script: Vec<(u64, &'static [u8])>) -> std::thread::JoinHandle<()> {
        let listener = UnixListener::bind(socket).unwrap();
        std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&conn).read_line(&mut line).unwrap();
            let start = Instant::now();
            for (at, bytes) in script {
                std::thread::sleep(Duration::from_millis(at).saturating_sub(start.elapsed()));
                if conn.write_all(bytes).and_then(|_| conn.flush()).is_err() {
                    return;
                }
            }
        })
    }

    #[test]
    fn a_codex_reply_that_ends_after_the_hold_is_ignored() {
        // verify-v2 #7: the timeout applied to each read, so a reply sent in parts could finish
        // past the hold and still allow.
        let socket = temp_dir("cx-late").file("claude.sock");
        let rail = scripted_rail(&socket, vec![(60, b"{\"decision\":"), (200, b"\"allow\"}\n")]);
        let dir = socket.parent().unwrap().to_owned();
        let out = run_codex(codex_input(&dir, "codex-tui", "ls"), &socket, Duration::from_millis(150)).join().unwrap();
        assert_eq!(out, None, "past the hold, Codex's own prompt decides");
        rail.join().unwrap();
    }

    #[test]
    fn a_reply_whose_last_read_ends_at_the_hold_is_ignored() {
        // recheck-r1 #7: the deadline was checked before each read but not after the last one, so
        // a read that returned at the hold's end still allowed. Here each look at the clock takes
        // one tick: the send looks at tick 0, the read at tick 1, and the whole line is back at
        // tick 2. A hold of 2 ticks ends as the line comes back; a hold of 3 does not.
        let tick = Duration::from_millis(1);
        for (ticks, want) in [(2, None), (3, Some(HookReply::Allow))] {
            let (hook, rail) = UnixStream::pair().unwrap();
            (&rail).write_all(b"{\"decision\":\"allow\"}\n").unwrap();
            let start = Instant::now();
            let looks = std::cell::Cell::new(0);
            let clock = || {
                looks.set(looks.get() + 1);
                start + tick * (looks.get() - 1)
            };
            let got = exchange(&hook, &HookRequest::default(), Some(start + tick * ticks), &clock);
            assert_eq!(got, want, "a hold of {ticks} ticks");
        }
    }

    #[test]
    fn a_reply_without_its_newline_is_no_reply() {
        // verify-v2 #7: EOF after a whole JSON object without a newline was taken as the answer.
        let socket = temp_dir("cx-eof").file("claude.sock");
        let rail = scripted_rail(&socket, vec![(0, b"{\"decision\":\"allow\"}")]);
        let dir = socket.parent().unwrap().to_owned();
        assert_eq!(run_codex(codex_input(&dir, "codex-tui", "ls"), &socket, HOLD).join().unwrap(), None, "Codex");
        rail.join().unwrap();
        std::fs::remove_file(&socket).unwrap();
        let rail = scripted_rail(&socket, vec![(0, b"{\"decision\":\"allow\"}")]);
        assert_eq!(run_hook(input("s1", "Bash", json!({ "command": "ls" })), env(), &socket).join().unwrap(), None, "Claude Code");
        rail.join().unwrap();
    }

    #[test]
    fn codex_takes_only_allow_a_deny_with_its_reason_or_a_pass() {
        // verify-v2 #7: an `answer` reply became an allow with an `updatedInput` for Codex.
        let replies: [&'static [u8]; 4] =
            [b"{\"decision\":\"answer\",\"answers\":{\"q\":\"a\"}}\n", b"{\"decision\":\"deny\",\"message\":\"  \"}\n", b"{\"decision\":\"allow\"}\n{\"decision\":\"deny\",\"message\":\"x\"}\n", b"{\"decision\":\"pass\"}\n"];
        for (i, reply) in replies.into_iter().enumerate() {
            let socket = temp_dir(&format!("cx-shape{i}")).file("claude.sock");
            let rail = scripted_rail(&socket, vec![(0, reply)]);
            let dir = socket.parent().unwrap().to_owned();
            let out = run_codex(codex_input(&dir, "codex-tui", "ls"), &socket, HOLD).join().unwrap();
            rail.join().unwrap();
            let want = (i == 2).then(|| json!({ "behavior": "allow" }));
            assert_eq!(out.as_deref().map(decision), want, "{}", String::from_utf8_lossy(reply));
        }
    }

    #[test]
    fn a_codex_hook_whose_rail_never_reads_still_ends_at_the_hold() {
        // verify-v2 #7: the send came before any deadline, so a rail that stopped reading held
        // Codex until Codex killed the hook.
        let socket = temp_dir("cx-deaf").file("claude.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let deaf = std::thread::spawn(move || {
            let conn = listener.accept().unwrap().0;
            std::thread::sleep(Duration::from_secs(3));
            drop(conn);
        });
        let dir = socket.parent().unwrap().to_owned();
        let big: String = "x".repeat(8 << 20);
        let (tx, rx) = std::sync::mpsc::channel();
        let (stdin, path) = (codex_input(&dir, "codex-tui", &big), socket.to_path_buf());
        std::thread::spawn(move || tx.send(hook_codex(&stdin, &path, Some(77), Duration::from_millis(200))));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(None), "the hold covers the send");
        deaf.join().unwrap();
    }

    #[test]
    fn a_claude_pre_tool_escalation_the_rail_never_answers_ends_by_its_hold() {
        let dir = temp_dir("pre-tool-hold");
        let socket = dir.join("w.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let deaf = std::thread::spawn(move || {
            let conn = listener.accept().unwrap().0;
            std::thread::sleep(Duration::from_secs(3));
            drop(conn);
        });
        let ask = HookRequest { agent: Agent::Claude, session_id: "s1".into(), cwd: "/w".into(), tool_name: "Bash".into(), tool_input: json!({ "command": "git push --force" }), ..Default::default() };
        let (tx, rx) = std::sync::mpsc::channel();
        let path = socket.to_path_buf();
        std::thread::spawn(move || tx.send(escalate_within(&ask, &path, Duration::from_millis(200))));
        assert_eq!(rx.recv_timeout(Duration::from_secs(2)), Ok(None), "no answer by the hold leaves the decision to the policy");
        deaf.join().unwrap();
    }

    #[test]
    fn the_pre_tool_hook_decides_before_either_tool_kills_it() {
        let wait = HOLD.as_secs() + 50 + 5;
        assert!(wait <= CODEX_HOOK_TIMEOUT_S.min(HOOK_TIMEOUT_S), "rail hold plus the terminal ask end before the hook timeout");
    }

    #[test]
    fn the_codex_hook_waits_less_than_codex_lets_it() {
        assert!(HOLD.as_secs() + 30 <= CODEX_HOOK_TIMEOUT_S, "the hook passes before Codex kills it");
    }

    const CODEX_COMMAND: &str = "/Applications/ward hook codex";

    #[test]
    fn codex_install_adds_one_entry_keeps_other_hooks_backs_up_once_and_uninstall_restores() {
        let dir = temp_dir("cx-install");
        let file = dir.join("hooks.json");
        let original = r#"{ "hooks": { "PermissionRequest": [ { "matcher": "Bash", "hooks": [ { "type": "command", "command": "/usr/local/bin/policy" } ] } ],
            "Stop": [ { "hooks": [ { "type": "command", "command": "say done" } ] } ] } }"#;
        std::fs::write(&file, original).unwrap();
        let changes = codex_install(&dir, CODEX_COMMAND).unwrap();
        assert!(changes.iter().any(|c| c.contains("/hooks")), "says how to trust it in Codex: {changes:?}");
        assert_eq!(std::fs::read_to_string(dir.join("hooks.json.ward-backup")).unwrap(), original);
        let after = read(&file);
        let groups = after["hooks"]["PermissionRequest"].as_array().unwrap();
        assert_eq!(groups[0]["hooks"][0]["command"], "/usr/local/bin/policy");
        assert_eq!(
            groups[1],
            json!({ "matcher": "^(Bash|apply_patch)$", "hooks": [{ "type": "command", "command": CODEX_COMMAND, "timeout": CODEX_HOOK_TIMEOUT_S, "statusMessage": CODEX_STATUS }] })
        );
        let bytes = std::fs::read(&file).unwrap();
        assert!(codex_install(&dir, CODEX_COMMAND).unwrap()[0].contains("already installed"));
        assert_eq!(std::fs::read(&file).unwrap(), bytes, "a second install changes nothing, so Codex's trust holds");
        assert!(install(&dir, COMMAND).is_ok() && read(&file) == after, "Claude's install never touches hooks.json");
        assert!(codex_uninstall(&dir).unwrap().last().unwrap().contains("removed"));
        assert_eq!(read(&file), serde_json::from_str::<Value>(original).unwrap());
        assert!(codex_uninstall(&dir).unwrap()[0].contains("no ward hook"));
    }

    #[test]
    fn codex_and_claude_installs_each_remove_only_their_own_hook() {
        let dir = temp_dir("cx-mixed");
        codex_install(&dir, CODEX_COMMAND).unwrap();
        let file = dir.join("hooks.json");
        let mut v = read(&file);
        v["hooks"]["PermissionRequest"].as_array_mut().unwrap().push(json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "/Applications/ward hook claude" }] }));
        std::fs::write(&file, v.to_string()).unwrap();
        codex_uninstall(&dir).unwrap();
        let left = read(&file);
        assert_eq!(left["hooks"]["PermissionRequest"][0]["hooks"][0]["command"], "/Applications/ward hook claude");
    }

    // ------------------------------------------------------------ a typed prompt

    fn session_file(home: &Path, pid: u32, session: &str, status: &str) {
        let dir = home.join(".claude/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{pid}.json")), json!({ "pid": pid, "sessionId": session, "kind": "interactive", "status": status }).to_string()).unwrap();
    }

    fn to(session: &str, pid: u32) -> PromptTo {
        PromptTo::Claude { session: session.into(), pid: Some(pid), config: None }
    }

    #[test]
    fn a_busy_or_waiting_session_refuses_a_prompt() {
        let home = temp_dir("busy");
        for status in ["busy", "waiting"] {
            session_file(&home, 1, "s1", status);
            assert_eq!(prompt(&home, &to("s1", 1), "run the tests"), Err(ReplyError::Failed(BUSY.into())), "{status}");
        }
    }

    #[test]
    fn a_prompt_to_a_session_that_is_gone_or_has_no_terminal_says_why() {
        let home = temp_dir("noterm");
        let err = |to: &PromptTo, text: &str| match prompt(&home, to, text) {
            Err(ReplyError::Failed(m)) => m,
            other => panic!("{other:?}"),
        };
        assert_eq!(err(&to("s1", 1), "hi"), "Claude Code no longer runs this session");
        session_file(&home, 1, "another", "idle");
        assert_eq!(err(&to("s1", 1), "hi"), "Claude Code no longer runs this session", "a reused pid");
        // launchd: idle by its file, with no terminal.
        session_file(&home, 1, "s1", "idle");
        assert!(err(&to("s1", 1), "hi").contains("terminal"));
        assert_eq!(err(&to("s1", 1), " \n "), "nothing to send");
    }

    /// A terminal that records what the rail sends it, and runs `on_paste` when the text lands.
    struct FakeTerminal {
        sent: Arc<Mutex<Vec<String>>>,
        on_paste: Box<dyn Fn()>,
    }

    impl Typist for FakeTerminal {
        fn stash_and_paste(&self, text: &str) -> Result<(), String> {
            self.sent.lock().unwrap().push(format!("stash+paste {text}"));
            (self.on_paste)();
            Ok(())
        }
        fn enter(&self) -> Result<(), String> {
            self.sent.lock().unwrap().push("enter".into());
            Ok(())
        }
    }

    fn fake_prompt(home: &Path, text: &str, on_paste: impl Fn() + 'static) -> (Result<(), ReplyError>, Vec<String>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let term = FakeTerminal { sent: sent.clone(), on_paste: Box::new(on_paste) };
        let result = prompt_via(home, &to("s1", 7), text, move |_| Ok(Box::new(term) as Box<dyn Typist>));
        let sent = sent.lock().unwrap().clone();
        (result, sent)
    }

    #[test]
    fn an_idle_session_gets_its_draft_stashed_then_one_line_of_text_then_enter() {
        let home = temp_dir("typed");
        session_file(&home, 7, "s1", "idle");
        let (result, sent) = fake_prompt(&home, "run the\n tests\u{1b}[201~ now", || {});
        assert_eq!(result, Ok(()));
        assert_eq!(sent, ["stash+paste run the tests[201~ now", "enter"], "one line, no control characters that could end the paste");
    }

    #[test]
    fn a_session_that_wakes_up_before_enter_gets_no_enter() {
        // Finding 1: a permission dialog that opens while the rail types takes Enter as "1. Yes".
        let home = temp_dir("woke");
        session_file(&home, 7, "s1", "idle");
        let h = home.to_path_buf();
        let (result, sent) = fake_prompt(&home, "2 more tests", move || session_file(&h, 7, "s1", "waiting"));
        assert!(matches!(&result, Err(ReplyError::Failed(m)) if m.contains("before")), "{result:?}");
        assert!(!sent.contains(&"enter".to_owned()), "{sent:?}");
    }

    #[test]
    fn a_session_in_vim_mode_refuses_a_prompt_before_any_key() {
        // Finding 2: in vim's normal mode the text runs as commands.
        let home = temp_dir("vim");
        session_file(&home, 7, "s1", "idle");
        for (file, mode) in [(".claude/settings.json", "normal"), (".claude.json", "vim")] {
            std::fs::write(home.join(file), format!(r#"{{ "editorMode": "{mode}", "numStartups": 3 }}"#)).unwrap();
        }
        let (result, sent) = fake_prompt(&home, "run the tests", || {});
        assert!(matches!(&result, Err(ReplyError::Failed(m)) if m.contains("vim")), "the older global config: {result:?}");
        assert!(sent.is_empty(), "{sent:?}");
        // Where Claude Code keeps it now.
        std::fs::write(home.join(".claude.json"), "{}").unwrap();
        std::fs::write(home.join(".claude/settings.json"), r#"{ "editorMode": "vim" }"#).unwrap();
        let (result, sent) = fake_prompt(&home, "run the tests", || {});
        assert!(matches!(&result, Err(ReplyError::Failed(m)) if m.contains("vim")), "settings.json: {result:?}");
        assert!(sent.is_empty(), "{sent:?}");
        std::fs::write(home.join(".claude/settings.json"), r#"{ "editorMode": "normal" }"#).unwrap();
        assert_eq!(fake_prompt(&home, "run the tests", || {}).0, Ok(()), "normal mode takes the prompt");
    }

    #[test]
    fn rex_gets_ctrl_s_then_the_text_as_one_bracketed_paste() {
        assert_eq!(crate::jump::rex_paste("run the tests"), "\u{13}\u{1b}[200~run the tests\u{1b}[201~");
    }

    // ------------------------------------------------------------ install

    const SETTINGS: &str = r#"{
  "model": "opus",
  "permissions": { "allow": ["Bash(ls:*)"] },
  "hooks": {
    "PermissionRequest": [ { "matcher": "Bash", "hooks": [ { "type": "command", "command": "/usr/local/bin/other-hook" } ] } ],
    "Stop": [ { "hooks": [ { "type": "command", "command": "say done" } ] } ]
  },
  "env": { "A": "1" }
}
"#;

    const COMMAND: &str = "/Applications/ward hook claude";

    fn read(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn install_adds_one_entry_backs_up_once_and_uninstall_restores_the_rest() {
        let config = temp_dir("install");
        let settings = config.join("settings.json");
        std::fs::write(&settings, SETTINGS).unwrap();
        let original: Value = serde_json::from_str(SETTINGS).unwrap();

        let changes = install(&config, COMMAND).unwrap();
        assert_eq!(changes.len(), 2, "{changes:?}");
        assert_eq!(std::fs::read_to_string(config.join("settings.json.ward-backup")).unwrap(), SETTINGS, "the backup is the file as it was");
        let after = read(&settings);
        let groups = after["hooks"]["PermissionRequest"].as_array().unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0], original["hooks"]["PermissionRequest"][0], "the other hook is kept");
        assert_eq!(groups[1], json!({ "matcher": "*", "hooks": [{ "type": "command", "command": COMMAND, "timeout": 3600 }] }));
        for k in ["model", "permissions", "env"] {
            assert_eq!(after[k], original[k], "{k}");
        }
        assert_eq!(after["hooks"]["Stop"], original["hooks"]["Stop"]);
        let keys: Vec<&String> = after.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["model", "permissions", "hooks", "env"], "the keys keep their order");

        let bytes = std::fs::read(&settings).unwrap();
        assert!(install(&config, COMMAND).unwrap()[0].contains("already installed"));
        assert_eq!(std::fs::read(&settings).unwrap(), bytes, "a second install writes nothing");

        let moved = install(&config, "/elsewhere/ward hook claude").unwrap();
        assert!(moved.last().unwrap().contains("updated"), "{moved:?}");
        assert_eq!(read(&settings)["hooks"]["PermissionRequest"].as_array().unwrap().len(), 2, "replaced, not added");
        assert_eq!(std::fs::read_to_string(config.join("settings.json.ward-backup")).unwrap(), SETTINGS, "the first backup stays");

        assert!(uninstall(&config).unwrap().last().unwrap().contains("removed"));
        assert_eq!(read(&settings), original, "everything else as it was");
        assert!(uninstall(&config).unwrap()[0].contains("no ward hook"));
    }

    #[test]
    fn install_replaces_the_old_agent_rail_hook_and_leaves_a_hook_that_only_contains_ward() {
        let config = temp_dir("rename");
        let settings = config.join("settings.json");
        let old = r#"{ "hooks": { "PermissionRequest": [
            { "matcher": "*", "hooks": [ { "type": "command", "command": "/repo/agent-rail/target/release/agent-rail hook claude", "timeout": 3600 } ] },
            { "matcher": "*", "hooks": [ { "type": "command", "command": "/usr/local/bin/forward hook claude" } ] }
        ] } }"#;
        std::fs::write(&settings, old).unwrap();
        let changes = install(&config, COMMAND).unwrap();
        assert!(changes.last().unwrap().contains("updated"), "{changes:?}");
        let groups = read(&settings)["hooks"]["PermissionRequest"].as_array().unwrap().clone();
        let commands: Vec<&str> = groups.iter().map(|g| g["hooks"][0]["command"].as_str().unwrap()).collect();
        assert_eq!(commands, ["/usr/local/bin/forward hook claude", COMMAND], "the old hook is replaced; the other one stays");
    }

    #[test]
    fn install_writes_through_a_symlinked_private_settings_file_and_leaves_no_temp_file() {
        // Finding 3: a dotfiles symlink became a plain file, and a 0600 file with secrets in `env`
        // became 0644.
        let root = temp_dir("symlink");
        let (dotfiles, config) = (root.join("dotfiles"), root.join("config"));
        std::fs::create_dir_all(&dotfiles).unwrap();
        std::fs::create_dir_all(&config).unwrap();
        let real = dotfiles.join("claude-settings.json");
        std::fs::write(&real, SETTINGS).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = config.join("settings.json");
        std::os::unix::fs::symlink(&real, &link).unwrap();

        install(&config, COMMAND).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays a link");
        assert_eq!(std::fs::read_link(&link).unwrap(), real);
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600, "the file stays private");
        assert_eq!(read(&real)["hooks"]["PermissionRequest"].as_array().unwrap().len(), 2, "the change is in the real file");
        let backup = config.join("settings.json.ward-backup");
        assert_eq!(std::fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o600, "the backup is as private");

        uninstall(&config).unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
        for dir in [&dotfiles, &config] {
            let names: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            assert!(names.iter().all(|n| !n.contains("tmp")), "no temp file left in {}: {names:?}", dir.display());
        }
    }

    /// The names in `dir`, sorted.
    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn install_into_a_fresh_config_creates_the_file_and_uninstall_leaves_no_trace() {
        // verify-v1 #5: uninstall saved a "backup" that held ward's own hook.
        let config = temp_dir("fresh");
        install(&config, COMMAND).unwrap();
        assert!(!config.join("settings.json.ward-backup").exists(), "nothing to back up");
        uninstall(&config).unwrap();
        assert_eq!(names(&config), Vec::<String>::new(), "the file ward made is gone, and no backup holds its hook");

        let codex = temp_dir("cx-fresh");
        codex_install(&codex, CODEX_COMMAND).unwrap();
        codex_uninstall(&codex).unwrap();
        assert_eq!(names(&codex), Vec::<String>::new());
    }

    #[test]
    fn a_file_ward_made_keeps_what_the_user_added_and_uninstall_never_backs_up_ward_s_hook() {
        for (config, file, command, put, remove) in [
            (temp_dir("fresh-kept"), "settings.json", COMMAND, install as fn(&Path, &str) -> Result<Vec<String>, String>, uninstall as fn(&Path) -> Result<Vec<String>, String>),
            (temp_dir("cx-fresh-kept"), "hooks.json", CODEX_COMMAND, codex_install, codex_uninstall),
        ] {
            put(&config, command).unwrap();
            let path = config.join(file);
            let mut v = read(&path);
            v["model"] = json!("opus");
            std::fs::write(&path, v.to_string()).unwrap();
            remove(&config).unwrap();
            assert_eq!(read(&path), json!({ "model": "opus" }), "{file}: the user's setting stays");
            assert_eq!(names(&config), [file], "{file}: no backup with ward's hook");
        }
        // A file that existed, whose first backup the user deleted: uninstall saves no new one.
        let config = temp_dir("no-backup");
        std::fs::write(config.join("settings.json"), SETTINGS).unwrap();
        install(&config, COMMAND).unwrap();
        std::fs::remove_file(config.join("settings.json.ward-backup")).unwrap();
        uninstall(&config).unwrap();
        assert_eq!(names(&config), ["settings.json"]);
    }

    #[test]
    fn broken_settings_are_left_alone() {
        let config = temp_dir("broken");
        let settings = config.join("settings.json");
        for text in ["{ not json", "[1, 2]", r#"{ "hooks": { "PermissionRequest": {} } }"#] {
            std::fs::write(&settings, text).unwrap();
            assert!(install(&config, COMMAND).is_err(), "{text}");
            assert_eq!(std::fs::read_to_string(&settings).unwrap(), text);
        }
        assert!(!config.join("settings.json.ward-backup").exists());
    }

    #[test]
    fn the_command_quotes_a_path_with_spaces() {
        assert_eq!(hook_command(Path::new("/opt/ward")), "/opt/ward hook claude");
        assert_eq!(hook_command(Path::new("/Users/me/My Apps/ward")), "'/Users/me/My Apps/ward' hook claude");
        assert!(ours(&json!({ "command": hook_command(Path::new("/Users/me/My Apps/ward")) }), "claude"));
        assert!(!ours(&json!({ "command": "/usr/local/bin/other-hook" }), "claude"));
    }

    // ------------------------------------------------------------ ward try

    #[test]
    fn ward_try_puts_the_demo_ask_on_the_running_rail_and_no_claude_row() {
        let (socket, _server, board) = started("try");
        assert_eq!(try_demo(&socket), Ok(()));
        wait_for("the demo row", || board.lock().unwrap().get(&ward_core::demo::key()).is_some());
        assert!(board.lock().unwrap().keys(Tool::Claude).is_empty(), "it is no Claude Code ask");
    }

    #[test]
    fn ward_try_with_no_rail_says_how_to_open_it() {
        let dir = temp_dir("trydown");
        let err = try_demo(&dir.join("absent.sock")).unwrap_err();
        assert!(err.contains("open -a Ward") && err.contains("ward try"), "{err}");
    }

    #[test]
    fn another_user_s_ward_try_is_refused() {
        let socket = temp_dir("tryuid").file("claude.sock");
        let (sink, board) = board_sink();
        let me = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(socket.parent().unwrap()).unwrap());
        let _strict = Server::start_for(&socket, sink, Some(me + 1)).unwrap();
        assert!(try_demo(&socket).is_err());
        std::thread::sleep(Duration::from_millis(100));
        assert!(board.lock().unwrap().get(&ward_core::demo::key()).is_none());
    }
}
