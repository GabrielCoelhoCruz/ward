//! The rail's state model, free of any UI. Feeds (`opencode`, `claude`, `rex`) turn tool output into
//! [`Session`]s on a [`Board`]; the app only reads [`Board::rows`] and calls [`Board::dismiss`].
//! Claude Code asks become answerable through the rail's `PermissionRequest` hook ([`claude_hook`]);
//! Codex CLI asks arrive through the same hook server ([`codex_hook`]). T3 Code threads come from
//! its server's shell stream ([`t3`]).

use std::collections::{BTreeMap, BTreeSet};

pub mod audit;
pub mod audit_v2;
pub mod capy;
pub mod checkpoint;
pub mod claude;
pub mod claude_hook;
pub mod codex_hook;
pub mod context;
pub mod demo;
pub mod opencode;
pub mod policy;
pub mod pre_tool;
pub mod problem;
pub mod rex;
pub mod risk;
pub mod runner;
pub mod t3;
mod waits;

pub use problem::Problem;
pub use waits::{Day, WaitLog};

/// Milliseconds since the Unix epoch.
pub type Millis = u64;

/// The clock, in [`Millis`].
pub fn now_ms() -> Millis {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as Millis)
}

/// A finished row stays on the rail this long, then goes quiet.
pub const DONE_TTL_MS: Millis = 2 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tool {
    OpenCode,
    Claude,
    /// Any program that reports through Rex's Program Status Protocol (OSC 7501).
    Rex,
    T3,
    /// The Codex CLI's terminal UI. It has no feed: its rows exist only while its hook holds an ask.
    Codex,
    /// The demo ask (`ward try`, [`demo`]): no feed, and its answer goes to no tool.
    Demo,
    /// Capy's cloud threads, through its REST API ([`capy`]). Off until `ward capy login`.
    Capy,
}

impl Tool {
    /// The tools with a feed, which `--feeds` names and the header lists. [`Tool::Codex`] and
    /// [`Tool::Demo`] have none.
    pub const ALL: [Tool; 5] = [Tool::OpenCode, Tool::Claude, Tool::Rex, Tool::T3, Tool::Capy];

    pub fn label(self) -> &'static str {
        match self {
            Tool::OpenCode => "OpenCode",
            Tool::Claude => "Claude Code",
            Tool::Rex => "Rex",
            Tool::T3 => "T3 Code",
            Tool::Codex => "Codex",
            Tool::Demo => "ward demo",
            Tool::Capy => "Capy",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Key {
    pub tool: Tool,
    pub id: String,
}

impl Key {
    pub fn new(tool: Tool, id: impl Into<String>) -> Self {
        Self { tool, id: id.into() }
    }
}

/// What the session is doing, before pending asks are taken into account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Base {
    Idle,
    Running,
    Done,
    Error,
}

/// What the rail shows. Pending asks win over the base state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    NeedsApproval,
    NeedsInput,
    Error,
    Running,
    Done,
    Idle,
}

impl State {
    pub fn needs_you(self) -> bool {
        matches!(self, State::NeedsApproval | State::NeedsInput)
    }

    /// Sort group on the rail: waiting first, then errors, running, done.
    fn group(self) -> u8 {
        match self {
            State::NeedsApproval | State::NeedsInput => 0,
            State::Error => 1,
            State::Running => 2,
            State::Done => 3,
            State::Idle => 4,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskKind {
    Approval,
    Input,
}

/// A pending permission request or question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub id: String,
    pub kind: AskKind,
    /// One line for the preview, for example `bash: rm -rf build`.
    pub summary: String,
    pub since: Millis,
    /// The rail saw this ask arrive in an event, so `since` is when it started. An ask first
    /// seen at a startup or a resync started at an unknown time.
    pub live: bool,
    /// Where the rail can send an answer: a permission, or a question it can answer in one step.
    pub reply: Option<Reply>,
}

impl Ask {
    /// A permission whose command destroys work (`shell: rm -rf target`). The text before the
    /// first `: ` names the tool, not the command.
    pub fn destructive(&self) -> bool {
        !self.destructive_kinds().is_empty()
    }

    /// The kinds of destructive command in a permission's command (`rm -r`), as
    /// [`risk::kinds`] names them. Empty for a routine command or anything but a permission.
    pub fn destructive_kinds(&self) -> Vec<&'static str> {
        let command = self.summary.split_once(": ").map_or(self.summary.as_str(), |(_, c)| c);
        if self.kind == AskKind::Approval { risk::kinds(command) } else { Vec::new() }
    }

    /// What makes this permission destructive where it runs: [`Ask::destructive_kinds`], else
    /// the policy's Red Zone category for the call in its folder (`scope escape` for a write
    /// outside the repo, `protected branch push`), which a held hook ask carries. A superset of
    /// [`Ask::destructive`].
    pub fn danger(&self, board: &Board) -> Vec<String> {
        let mut kinds: Vec<String> = self.destructive_kinds().into_iter().map(str::to_owned).collect();
        if kinds.is_empty()
            && self.kind == AskKind::Approval
            && let Some(category) = claude_hook::red_zone(board, &self.id)
        {
            kinds.push(category.to_owned());
        }
        kinds
    }

    /// A permission to run a shell command on [`risk::routine`]'s table (`shell: cargo test`),
    /// which one-click Allow may send on the first press.
    pub fn routine(&self) -> bool {
        match self.summary.split_once(": ") {
            Some(("shell" | "bash" | "Bash" | "command", command)) => self.kind == AskKind::Approval && risk::routine(command),
            _ => false,
        }
    }

    /// A permission to change a file (`Edit: src/a.rs`, OpenCode's `edit: src/a.rs`). The rail
    /// allows one only once it showed the change itself.
    pub fn edits_file(&self) -> bool {
        let tool = self.summary.split_once(": ").map_or(self.summary.as_str(), |(t, _)| t);
        self.kind == AskKind::Approval && matches!(tool, "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "edit" | "write" | "patch" | "apply_patch" | "multiedit" | "file change")
    }
}

/// One option of a question.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// What OpenCode stores as the answer.
    pub value: String,
    /// What the button says.
    pub label: String,
}

/// Where an answer from the rail goes, and what it answers. Each tool's sender reads the
/// route; the rows read the shape, so a permission or a question looks the same from any tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub route: Route,
    pub shape: Shape,
}

impl Reply {
    /// An OpenCode permission request, with the patterns "always" would save.
    pub fn opencode_permission(session: impl Into<String>, request: impl Into<String>, always: Vec<String>) -> Self {
        Self { route: Route::OpenCode { session: session.into(), request: request.into() }, shape: Shape::Permission { always } }
    }

    /// The ask's id, which pins a pending confirm or draft to one ask.
    pub fn request(&self) -> &str {
        self.route.request()
    }
}

/// The ask on a tool's side: which session holds it, and its id there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// A permission request (`per_…`) or a form (`frm_…`) of an OpenCode session.
    OpenCode { session: String, request: String },
    /// An ask of a Claude Code session, by the id the rail's hook server gave it.
    Claude { session: String, ask: String },
    /// A pending request of a T3 Code thread.
    T3 { thread: String, request: String },
    /// An ask of a Codex session, by the id the rail's hook server gave it.
    Codex { session: String, ask: String },
    /// The demo ask ([`demo`]). The rail answers it on the board; nothing leaves the rail.
    Demo { ask: String },
    /// An idle Capy thread's last reply, by the message id it answers ([`capy`]).
    Capy { thread: String, ask: String },
}

impl Route {
    pub fn tool(&self) -> Tool {
        match self {
            Route::OpenCode { .. } => Tool::OpenCode,
            Route::Claude { .. } => Tool::Claude,
            Route::T3 { .. } => Tool::T3,
            Route::Codex { .. } => Tool::Codex,
            Route::Demo { .. } => Tool::Demo,
            Route::Capy { .. } => Tool::Capy,
        }
    }

    /// The ask's id.
    pub fn request(&self) -> &str {
        match self {
            Route::OpenCode { request, .. } | Route::T3 { request, .. } => request,
            Route::Claude { ask, .. } | Route::Codex { ask, .. } | Route::Demo { ask } | Route::Capy { ask, .. } => ask,
        }
    }

    /// The row that holds the ask.
    pub fn key(&self) -> Key {
        match self {
            Route::OpenCode { session, .. } | Route::Claude { session, .. } | Route::Codex { session, .. } => Key::new(self.tool(), session.clone()),
            Route::T3 { thread, .. } => Key::new(Tool::T3, thread.clone()),
            Route::Demo { .. } => demo::key(),
            Route::Capy { thread, .. } => Key::new(Tool::Capy, thread.clone()),
        }
    }
}

/// What an ask takes as its answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Allow or deny. `always`: the patterns an "always" answer saves (OpenCode's `save`, for
    /// example `echo *`); empty when the tool offers no standing rule.
    Permission { always: Vec<String> },
    /// One question with one answer. `field` keys the answer (OpenCode's form field); a tool that
    /// keys answers by the question's text uses `question`. `custom`: typed text is allowed
    /// beside the choices.
    Question { question: String, field: String, choices: Vec<Choice>, custom: bool },
}

/// An answer the rail may send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Allow a permission once.
    Allow,
    /// Allow a permission and save its `always` patterns, so matching asks run without asking.
    AllowAlways,
    /// Reject a permission; the reason reaches the agent.
    Deny { reason: Option<String> },
    /// Pick a question's option, by its value.
    Choose(String),
    /// Type the answer to a question.
    Text(String),
}

/// Where a message from the rail goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PromptTo {
    OpenCode { session: String },
    /// `config`: the session's `CLAUDE_CONFIG_DIR`, `None` for the default `~/.claude`.
    Claude { session: String, pid: Option<u32>, config: Option<String> },
    T3 { thread: String },
}

impl PromptTo {
    pub fn tool(&self) -> Tool {
        match self {
            PromptTo::OpenCode { .. } => Tool::OpenCode,
            PromptTo::Claude { .. } => Tool::Claude,
            PromptTo::T3 { .. } => Tool::T3,
        }
    }

    /// The row the message goes to.
    pub fn key(&self) -> Key {
        match self {
            PromptTo::OpenCode { session } | PromptTo::Claude { session, .. } => Key::new(self.tool(), session.clone()),
            PromptTo::T3 { thread } => Key::new(Tool::T3, thread.clone()),
        }
    }
}

/// Everything the rail sends to a tool. The app's sender picks the transport by [`Outgoing::tool`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outgoing {
    Answer { to: Reply, answer: Answer },
    /// A user message for the session. `delivery` says how a busy session takes it.
    Prompt { to: PromptTo, text: String, delivery: Delivery },
}

/// How a message reaches a busy session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// After the active run (T3 `queue_after_active`; other tools take it as they always did).
    Queue,
    /// Into the active run `run` now (T3 `steer_active`). Refused where the tool cannot.
    Steer { run: String },
}

impl Outgoing {
    pub fn tool(&self) -> Tool {
        match self {
            Outgoing::Answer { to, .. } => to.route.tool(),
            Outgoing::Prompt { to, .. } => to.tool(),
        }
    }
}

/// How a click reaches the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Jump {
    None,
    OpenCode { session: String, dir: String },
    /// `config`: the session's `CLAUDE_CONFIG_DIR`, `None` for the default `~/.claude`.
    ClaudeAttach { id: String, config: Option<String> },
    ClaudeSession { session: String, cwd: String, pid: Option<u32>, config: Option<String> },
    /// A Rex block, by its session and block ids.
    Rex { session: String, block: String },
    /// A T3 Code thread, opened in the desktop app.
    T3 { thread: String },
    /// The terminal that runs a Codex process.
    Codex { pid: Option<u32> },
    /// A Capy thread, opened in the browser.
    Capy { thread: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Session {
    pub key: Key,
    pub title: String,
    pub dir: String,
    pub base: Base,
    /// When `base` last changed.
    pub since: Millis,
    pub asks: Vec<Ask>,
    /// An error message or a retry note.
    pub detail: Option<String>,
    pub jump: Jump,
    /// The feed that owns this session is down, so this row may be out of date.
    pub stale: bool,
    /// The program that reported this row, when the tool hosts many (Rex), for example `cargo`.
    pub app: Option<String>,
    /// The process that runs this session (Claude Code) or that reported it (Rex), when known.
    pub pid: Option<u32>,
    /// The user cleared this done or failed row. It stays hidden until `base` changes or an ask
    /// arrives; a feed that repeats the same outcome does not bring it back.
    pub dismissed: bool,
    /// One line on what a finished session did (OpenCode): the first sentence of its last answer.
    pub summary: Option<String>,
    /// The id of the run that works now (T3 Code only).
    pub run: Option<String>,
    /// The command last denied on this session, until its base changes or a new ask arrives.
    /// The session works on without it, so a row in Working does not read as if it ran.
    pub denied: Option<Denied>,
    /// Where a message typed under this row goes, when its tool takes one.
    pub prompt: Option<PromptTo>,
    /// The file that records the session's turns, when the tool names it (Codex's hook does).
    pub transcript: Option<String>,
}

/// A permission the user denied: its command, and the reason sent with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denied {
    pub command: String,
    pub reason: Option<String>,
}

impl Denied {
    /// The command of an ask's summary (`shell: rm -rf target` gives `rm -rf target`).
    pub fn of(ask: &Ask) -> Self {
        let command = ask.summary.split_once(": ").map_or(ask.summary.as_str(), |(_, c)| c);
        Self { command: command.to_owned(), reason: None }
    }

    /// `Denied: rm -rf target`, then `· “reason”` when one was sent.
    pub fn line(&self) -> String {
        match &self.reason {
            Some(reason) => format!("Denied: {} · “{reason}”", self.command),
            None => format!("Denied: {}", self.command),
        }
    }
}

impl Session {
    pub fn new(key: Key, title: impl Into<String>, dir: impl Into<String>, base: Base, since: Millis, jump: Jump) -> Self {
        Self { key, title: title.into(), dir: dir.into(), base, since, asks: Vec::new(), detail: None, jump, stale: false, app: None, pid: None, dismissed: false, summary: None, run: None, denied: None, prompt: None, transcript: None }
    }

    pub fn state(&self) -> State {
        if self.asks.iter().any(|a| a.kind == AskKind::Approval) {
            State::NeedsApproval
        } else if !self.asks.is_empty() {
            State::NeedsInput
        } else {
            match self.base {
                Base::Idle => State::Idle,
                Base::Running => State::Running,
                Base::Done => State::Done,
                Base::Error => State::Error,
            }
        }
    }

    /// When the oldest pending ask started.
    pub fn waiting_since(&self) -> Option<Millis> {
        self.asks.iter().map(|a| a.since).min()
    }

    /// The most relevant ask for a preview: approvals first, then the oldest.
    pub fn top_ask(&self) -> Option<&Ask> {
        self.asks.iter().min_by_key(|a| (a.kind != AskKind::Approval, a.since))
    }

    /// Moves to `base`, keeping `since` when nothing changed. A change ends a dismissal and drops
    /// the last run's summary.
    pub fn set_base(&mut self, base: Base, now: Millis) {
        if self.base != base {
            self.base = base;
            self.since = now;
            self.dismissed = false;
            self.summary = None;
            self.denied = None;
        }
    }

    /// The time the rail sorts this row by within its group.
    fn sort_time(&self) -> Millis {
        self.waiting_since().unwrap_or(self.since)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Health {
    #[default]
    Unknown,
    Live { since: Millis },
    Down { since: Millis, reason: Problem },
    /// The tool is not installed or not running, so it has nothing to show and nothing is stale.
    Off { reason: Problem },
}

#[derive(Default)]
pub struct Board {
    sessions: BTreeMap<Key, Session>,
    health: BTreeMap<Tool, Health>,
    /// Sessions the user archived or deleted; later events must not bring them back.
    gone: BTreeSet<Key>,
    /// What the Rex feed knows about blocks beyond their records.
    pub(crate) rex: rex::Blocks,
    /// How long each live ask waited, for asks answered since the last [`Board::take_answered`].
    answered: Vec<Millis>,
    /// A live feed that could read only part of its sources (a Claude Code config dir whose poll
    /// failed), and why. Rows from that part are stale.
    partial: BTreeMap<Tool, Problem>,
    /// The Claude Code and Codex asks that the rail's hook server holds open.
    pub(crate) hooks: claude_hook::Hooks,
    /// T3 Code's project folders, by project id.
    pub(crate) t3: t3::Projects,
    /// T3 Code cards already read, for asks that show after their card or come back.
    pub(crate) t3_cards: t3::Cards,
}

impl Board {
    pub fn get(&self, key: &Key) -> Option<&Session> {
        self.sessions.get(key)
    }

    pub fn get_mut(&mut self, key: &Key) -> Option<&mut Session> {
        self.sessions.get_mut(key)
    }

    pub fn upsert(&mut self, mut session: Session) {
        session.stale = self.is_down(session.key.tool);
        self.sessions.insert(session.key.clone(), session);
    }

    /// The session for `key`, made with `make` if it is new. `None` when the user removed it.
    pub fn entry(&mut self, key: Key, make: impl FnOnce(&Key) -> Session) -> Option<&mut Session> {
        if self.gone.contains(&key) {
            return None;
        }
        if !self.sessions.contains_key(&key) {
            let session = make(&key);
            self.upsert(session);
        }
        self.sessions.get_mut(&key)
    }

    pub fn remove(&mut self, key: &Key) {
        self.sessions.remove(key);
    }

    /// Removes the session and ignores its later events until [`Board::restore`].
    pub fn forget(&mut self, key: Key) {
        self.sessions.remove(&key);
        self.gone.insert(key);
    }

    pub fn restore(&mut self, key: &Key) {
        self.gone.remove(key);
    }

    pub fn keys(&self, tool: Tool) -> Vec<Key> {
        self.sessions.keys().filter(|k| k.tool == tool).cloned().collect()
    }

    /// Visible rows in rail order. Idle rows and done rows older than [`DONE_TTL_MS`] are hidden.
    pub fn rows(&self, now: Millis) -> Vec<&Session> {
        let mut rows: Vec<&Session> = self
            .visible()
            .filter(|s| match s.state() {
                State::Idle => false,
                State::Done => now.saturating_sub(s.since) < DONE_TTL_MS,
                _ => true,
            })
            .collect();
        rows.sort_by(|a, b| {
            let (ga, gb) = (a.state().group(), b.state().group());
            ga.cmp(&gb).then_with(|| {
                if ga == State::Done.group() {
                    b.sort_time().cmp(&a.sort_time())
                } else {
                    a.sort_time().cmp(&b.sort_time())
                }
            })
        });
        rows
    }

    /// Rows that need the user, from live feeds only: waiting sessions and errors.
    pub fn attention(&self) -> usize {
        self.visible()
            .filter(|s| !s.stale && matches!(s.state(), State::NeedsApproval | State::NeedsInput | State::Error))
            .count()
    }

    /// Waiting sessions whose feed is down: they may have moved on since.
    pub fn stale_waits(&self) -> usize {
        self.visible().filter(|s| s.stale && s.state().needs_you()).count()
    }

    /// The live session that has waited longest for the user, else the oldest stale wait.
    pub fn next_decision(&self) -> Option<&Session> {
        self.visible().filter(|s| s.state().needs_you()).min_by_key(|s| (s.stale, s.sort_time()))
    }

    /// Hides a done or failed row until its state changes. A waiting row stays until its ask clears.
    pub fn dismiss(&mut self, key: &Key) {
        if let Some(s) = self.sessions.get_mut(key)
            && matches!(s.state(), State::Done | State::Error)
        {
            s.dismissed = true;
        }
    }

    pub fn health(&self, tool: Tool) -> Health {
        self.health.get(&tool).cloned().unwrap_or_default()
    }

    /// Feeds that are down or off for a reason the user can fix, with that reason, in feed order.
    pub fn problems(&self) -> Vec<(Tool, &Problem)> {
        Tool::ALL
            .into_iter()
            .filter_map(|tool| match self.health.get(&tool)? {
                Health::Down { reason, .. } | Health::Off { reason } if reason.fix.is_some() => Some((tool, reason)),
                _ => None,
            })
            .collect()
    }

    /// What a live `tool` could not read, when it read only part of its sources.
    pub fn partial(&self, tool: Tool) -> Option<&Problem> {
        self.partial.get(&tool)
    }

    pub fn set_partial(&mut self, tool: Tool, reason: Option<Problem>) {
        match reason {
            Some(reason) => self.partial.insert(tool, reason),
            None => self.partial.remove(&tool),
        };
    }

    pub fn set_health(&mut self, tool: Tool, health: Health) {
        let down = matches!(health, Health::Down { .. });
        if !matches!(health, Health::Live { .. }) {
            self.partial.remove(&tool);
        }
        if matches!(health, Health::Off { .. }) {
            self.sessions.retain(|k, _| k.tool != tool);
            if tool == Tool::Rex {
                self.rex = rex::Blocks::default();
            }
        }
        self.health.insert(tool, health);
        for s in self.sessions.values_mut().filter(|s| s.key.tool == tool) {
            s.stale = down;
        }
    }

    /// Sessions the rail shows: not dismissed (an ask always shows), and not a Rex record that
    /// is a native session seen twice: from the same process as a native session (the same pid),
    /// or from OpenCode's TUI while the OpenCode feed is live.
    fn visible(&self) -> impl Iterator<Item = &Session> {
        self.sessions
            .values()
            .filter(|s| (!s.dismissed || s.state().needs_you()) && self.native_twin(s).is_none() && !self.opencode_echo(s))
    }

    /// A Rex record from OpenCode's TUI. Its OpenCode row has the same session and a click on
    /// that row already focuses the Rex block.
    fn opencode_echo(&self, s: &Session) -> bool {
        s.key.tool == Tool::Rex && s.app.as_deref() == Some("opencode") && matches!(self.health.get(&Tool::OpenCode), Some(Health::Live { .. }))
    }

    /// The native session that a Rex record duplicates, while that session has a row the record
    /// can hide behind: not idle and not dismissed. Without one, a waiting record would show
    /// nowhere.
    fn native_twin(&self, s: &Session) -> Option<&Session> {
        let pid = s.pid.filter(|_| s.key.tool == Tool::Rex)?;
        self.sessions
            .values()
            .find(|o| o.key.tool != Tool::Rex && o.pid == Some(pid) && o.state() != State::Idle && (!o.dismissed || o.state().needs_you()))
    }

    /// Where a click on `s` goes. A native session whose process also reports through Rex jumps
    /// to that Rex block, the exact terminal that runs it.
    pub fn jump(&self, s: &Session) -> Jump {
        let Some(pid) = s.pid.filter(|_| s.key.tool != Tool::Rex) else { return s.jump.clone() };
        self.sessions
            .values()
            .find(|o| o.key.tool == Tool::Rex && o.pid == Some(pid))
            .map(|o| o.jump.clone())
            .unwrap_or_else(|| s.jump.clone())
    }

    /// Takes the waits of the asks answered since the last call: only asks the rail saw arrive,
    /// so each wait is real.
    pub fn take_answered(&mut self) -> Vec<Millis> {
        std::mem::take(&mut self.answered)
    }

    /// Removes the ask `id` from `key`'s session because it was answered; a deny is noted on
    /// the session.
    pub(crate) fn answer_ask(&mut self, key: &Key, id: &str, rejected: bool, now: Millis) {
        let Some(s) = self.sessions.get_mut(key) else { return };
        let Some(i) = s.asks.iter().position(|a| a.id == id) else { return };
        let ask = s.asks.remove(i);
        if rejected {
            s.denied = Some(Denied::of(&ask));
        }
        if ask.live {
            self.answered.push(now.saturating_sub(ask.since));
        }
    }

    fn is_down(&self, tool: Tool) -> bool {
        matches!(self.health.get(&tool), Some(Health::Down { .. }))
    }
}

/// The last path component, for a title when a session has none.
pub fn folder_name(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(path)
}

/// The longest [`place_name`], in characters, with its `…`.
pub const PLACE_CHARS: usize = 24;

/// Where a session works, as a row's subtitle shows it: the project of a worktree
/// (`…/worktrees/<project>/<worktree>`, as T3 Code and Herdr make them), else the folder's name
/// without a trailing hash (`review-landing-f0a82ae4f9e250dd` reads `review-landing`), cut at a
/// word with `…` past [`PLACE_CHARS`].
pub fn place_name(path: &str) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let name = match parts.iter().rposition(|p| *p == "worktrees") {
        Some(i) if i + 1 < parts.len() => parts[i + 1],
        _ => parts.last().copied().unwrap_or_default(),
    };
    let name = unhashed(name);
    if name.chars().count() <= PLACE_CHARS {
        return name.to_owned();
    }
    // Cut after the last word that fits with the ellipsis, else mid-word.
    let fits: String = name.chars().take(PLACE_CHARS - 1).collect();
    let cut = fits.rfind(['-', '_', ' ', '.']).filter(|&i| i > 0).map_or(fits.as_str(), |i| &fits[..i]);
    format!("{cut}…")
}

/// [`place_name`] of `path`, unless another of `paths` has the same name: then the fewest last
/// folders of `path`, two or more, that end no other one (`a/api` and `b/api` for two `api`
/// projects), else the whole path. Those folders drop a trailing hash
/// (`t3-2ac4ebb2-fdfe75e683e492cc` reads `t3-2ac4ebb2`) unless the hash is what tells two apart.
pub fn place_name_among<'a>(path: &str, paths: impl IntoIterator<Item = &'a str>) -> String {
    let name = place_name(path);
    let folders = |p: &'a str| p.split('/').filter(|f| !f.is_empty()).collect::<Vec<_>>();
    let own: Vec<&str> = path.split('/').filter(|f| !f.is_empty()).collect();
    let same: Vec<Vec<&str>> = paths.into_iter().filter(|p| folders(p) != own && place_name(p) == name).map(folders).collect();
    if same.is_empty() {
        return name;
    }
    for k in 2..=own.len() {
        let (raw, short) = tails(&own, k);
        // A label that no other path's last `k` folders read as, either way: then the labels of
        // two paths differ whichever form each takes.
        let taken: Vec<(String, String)> = same.iter().filter(|p| p.len() >= k).map(|p| tails(p, k)).collect();
        let free = |label: &str| taken.iter().all(|(r, s)| r != label && s != label);
        if free(&short) {
            return short;
        }
        if free(&raw) {
            return raw;
        }
    }
    path.to_owned()
}

/// [`place_name_among`] of each of `paths` among them all, in order. It counts the labels of each
/// name's folders once, where naming one path at a time compares every pair.
pub fn place_names(paths: &[String]) -> Vec<String> {
    let folders: Vec<Vec<&str>> = paths.iter().map(|p| p.split('/').filter(|f| !f.is_empty()).collect()).collect();
    let names: Vec<String> = paths.iter().map(|p| place_name(p)).collect();
    // The different folders with each name: two spellings of one path are one folder.
    let mut same: BTreeMap<&str, BTreeSet<&[&str]>> = BTreeMap::new();
    for (name, own) in names.iter().zip(&folders) {
        same.entry(name).or_default().insert(own);
    }
    let mut labels: BTreeMap<&[&str], String> = BTreeMap::new();
    for (name, mut open) in same {
        if open.len() == 1 {
            labels.extend(open.into_iter().map(|own| (own, name.to_owned())));
            continue;
        }
        let all = open.clone();
        for k in 2.. {
            open.retain(|own| own.len() >= k);
            if open.is_empty() {
                break;
            }
            // How many folders read as each label in their last `k`, either way.
            let mut taken: BTreeMap<String, usize> = BTreeMap::new();
            for (raw, short) in all.iter().filter(|p| p.len() >= k).map(|p| tails(p, k)) {
                if raw != short {
                    *taken.entry(raw).or_default() += 1;
                }
                *taken.entry(short).or_default() += 1;
            }
            open.retain(|own| {
                let (raw, short) = tails(own, k);
                let Some(label) = [short, raw].into_iter().find(|label| taken[label] == 1) else { return true };
                labels.insert(own, label);
                false
            });
        }
    }
    paths.iter().zip(&folders).map(|(path, own)| labels.get(own.as_slice()).unwrap_or(path).clone()).collect()
}

/// The last `k` folders of `path`, each as written and with its hash dropped.
fn tails(path: &[&str], k: usize) -> (String, String) {
    let tail = &path[path.len().saturating_sub(k)..];
    (tail.join("/"), tail.iter().map(|f| unhashed(f)).collect::<Vec<_>>().join("/"))
}

/// `folder` without a trailing `-` and 8 or more hex digits.
fn unhashed(folder: &str) -> &str {
    match folder.rsplit_once('-') {
        Some((head, hash)) if !head.is_empty() && hash.len() >= 8 && hash.chars().all(|c| c.is_ascii_hexdigit()) => head,
        _ => folder,
    }
}
