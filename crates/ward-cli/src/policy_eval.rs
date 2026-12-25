//! The `PreToolUse` firewall that `ward hook claude|codex --pre-tool` runs: the effective policy
//! (`~/.config/ward/policy.toml` merged with `<repo>/.ward.toml`), a shadow checkpoint before a
//! call that may write (in a git repo, a call whose checkpoint fails is denied: "Undo
//! unavailable"), and the answer for a call the policy escalates.
//!
//! An escalated call goes to the `escalate` callback first (the app's rail; `ward-cli` has none).
//! With no answer there, a RedZone call that the tool would run unseen (a bypass session, or
//! Codex) is denied, and so is any escalated call in strict mode, unless it runs under `ward run` in a terminal: then the terminal asks
//! ([`prompt_decision`]). `claude -p`, `dontAsk`, CI and a session with no terminal stay denied.
//! A repo's `.ward.toml` never waives a RedZone call, so the terminal offers no "Allow for repo".

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::Value;
use ward_core::claude_hook::HookReply;
use ward_core::policy::{PolicyConfig, PolicyMode, ToolCall, ToolKind, Verdict, add_repo_allow_command, only_wildcards, repo_rule_problem, shell_command};
use ward_core::pre_tool::{self, PermissionMode, PreToolAgent, PreToolReply, PreToolRequest};
use ward_core::risk::{self, RiskCategory, RiskLevel};
use ward_core::{checkpoint, runner};

use crate::supervise;

/// Asks the rail about an escalated call: its answer, or `None` when no rail answered.
pub type Escalate<'a> = &'a dyn Fn(&PreToolRequest) -> Option<HookReply>;

/// What the hooks read from their environment.
#[derive(Clone, Debug, Default)]
pub struct HookEnv {
    /// `CLAUDE_CODE_ENTRYPOINT`: `cli` in a terminal, `t3-code` for T3 Code, `sdk-cli` for `claude -p`.
    pub entrypoint: Option<String>,
    /// `CLAUDE_CONFIG_DIR`, unless it is the default `~/.claude`.
    pub config: Option<String>,
    /// `CLAUDE_PID`, or for Codex the process that ran the hook.
    pub pid: Option<u32>,
    /// `WARD_POLICY_MODE` (`guard` | `strict`), which `ward run --strict` sets.
    pub policy_mode: Option<String>,
    /// The user's policy file ([`global_policy_path`]).
    pub global_policy: PathBuf,
    /// Where a RedZone call no rail answered may ask: `/dev/tty` under `ward run`
    /// (`WARD_EPHEMERAL=1`) outside CI, `None` elsewhere.
    pub terminal: Option<PathBuf>,
}

impl HookEnv {
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let default = home().join(".claude");
        let config = var("CLAUDE_CONFIG_DIR").filter(|c| Path::new(c.trim_end_matches('/')) != default);
        let ward_run = var("WARD_EPHEMERAL").as_deref() == Some("1") && var("CI").is_none();
        Self {
            entrypoint: var("CLAUDE_CODE_ENTRYPOINT"),
            config,
            pid: var("CLAUDE_PID").and_then(|p| p.parse().ok()),
            policy_mode: var("WARD_POLICY_MODE"),
            global_policy: global_policy_path(),
            terminal: (ward_run && cfg!(unix)).then(|| PathBuf::from("/dev/tty")),
        }
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// The user's global policy file: `$XDG_CONFIG_HOME/ward/policy.toml`, else `~/.config/ward/policy.toml`.
pub fn global_policy_path() -> PathBuf {
    match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(xdg) => PathBuf::from(xdg).join("ward/policy.toml"),
        None => home().join(".config/ward/policy.toml"),
    }
}

/// The policy for `cwd`: `global` merged with `<repo_root>/.ward.toml` ([`PolicyConfig::merge`]:
/// the repo file may not open paths outside the repo or drop a protected branch), then
/// `mode_override` (`guard` | `strict`). A `strict` override counts as the user's own strict mode,
/// so the repo's allow rules are ignored under it; any other override changes nothing, so a
/// plain `ward run` never loosens a strict file. Returns `(policy, repo_root)`. A rule either file had to
/// ignore is in `warnings`, named `<file>: line N: …`, and printed on stderr.
///
/// A missing global file reads as the defaults. One that exists but cannot be read or parsed sets
/// [`PolicyConfig::broken`], so nothing runs unasked until it is fixed; an invalid repo file is
/// ignored with a message on stderr.
pub fn load_effective_policy(global: &Path, cwd: &Path, mode_override: Option<&str>) -> (PolicyConfig, Option<PathBuf>) {
    load(global, cwd, mode_override, None)
}

/// [`load_effective_policy`] as it would read with `rule` added to the repo's `allow_commands`:
/// whether `ward policy allow <rule>` would change anything.
pub fn load_with_repo_rule(global: &Path, cwd: &Path, mode_override: Option<&str>, rule: &str) -> (PolicyConfig, Option<PathBuf>) {
    load(global, cwd, mode_override, Some(rule))
}

fn load(global: &Path, cwd: &Path, mode_override: Option<&str>, extra_rule: Option<&str>) -> (PolicyConfig, Option<PathBuf>) {
    let repo_root = checkpoint::repo_root(cwd).ok();
    let mut global = load_policy_file(global).unwrap_or_else(|e| PolicyConfig {
        broken: Some(format!("your policy file {e}. Fix it, or move it away to use the defaults; until then ward asks before every call")),
        ..PolicyConfig::default()
    });
    // `ward run --strict` is the user's own word, so the repo's exceptions yield to it too.
    if mode_override.is_some_and(|m| m.eq_ignore_ascii_case("strict")) {
        global.mode = PolicyMode::Strict;
    }
    let mut effective = match repo_root.as_deref() {
        Some(root) => {
            let mut repo = load_policy_file(&root.join(".ward.toml")).unwrap_or_else(|e| {
                eprintln!("ward: ignoring invalid policy {e}");
                PolicyConfig::default()
            });
            repo.allow_commands.extend(extra_rule.map(str::to_owned));
            PolicyConfig::merge(&global, &repo, &root.to_string_lossy())
        }
        None => global,
    };
    // The override only tightens: a plain `ward run` or a stray `guard` never loosens a strict file.
    if mode_override.is_some_and(|m| m.eq_ignore_ascii_case("strict")) {
        effective.mode = PolicyMode::Strict;
    }
    (effective, repo_root)
}

/// The policy in `path`: the defaults when there is no file, `Err("<file> …: <why>")` when it
/// exists but cannot be read or parsed.
fn load_policy_file(path: &Path) -> Result<PolicyConfig, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(PolicyConfig::default()),
        Err(e) => return Err(format!("{} cannot be read: {e}", path.display())),
    };
    let mut policy = PolicyConfig::parse_toml(&text).map_err(|e| format!("{} is invalid: {e}", path.display()))?;
    for w in &mut policy.warnings {
        *w = format!("{}: {w}", path.display());
        eprintln!("ward: {w}");
    }
    Ok(policy)
}

/// The rule [`save_repo_allow_command`] saves for `command` (a bare command, or a summary such as
/// `shell: docker compose up`): the command alone, trimmed. Refuses an empty command, one made
/// only of wildcards (`* *`), a Red Zone one, and one a repo file may not hold
/// ([`repo_rule_problem`]: `python *`).
pub fn repo_allow_rule(command: &str) -> Result<String, String> {
    repo_allow_rule_judged(command, risk::destructive)
}

/// [`repo_allow_rule`] for a caller that has judged `command`: `destructive` judges the rule's text.
pub fn repo_allow_rule_judged(command: &str, destructive: impl Fn(&str) -> bool) -> Result<String, String> {
    let cmd = match command.split_once(": ") {
        Some((tool, rest)) if ToolKind::of(tool) == ToolKind::Shell => rest,
        _ => command,
    }
    .trim();
    if cmd.is_empty() {
        return Err("empty command".to_owned());
    }
    if only_wildcards(cmd) {
        return Err(format!("`{cmd}` is only wildcards and would allow every command; name the program, as in `docker compose *`"));
    }
    if destructive(cmd) {
        return Err(format!("`{cmd}` is Red Zone, and a rule in .ward.toml never allows it"));
    }
    if let Some(why) = repo_rule_problem(cmd) {
        return Err(format!("{why}, and a repo's .ward.toml may not hold it. If you trust it everywhere, add it to allow_commands in {}", global_policy_path().display()));
    }
    Ok(cmd.to_owned())
}

/// Adds `command` (a bare command, or a summary such as `shell: docker compose up`) to
/// `allow_commands` in the repo's `.ward.toml`, writing a starter file when there is none, under
/// the checks of [`repo_allow_rule`].
pub fn save_repo_allow_command(cwd: &Path, command: &str) -> Result<PathBuf, String> {
    let cmd = repo_allow_rule(command)?;
    let cmd = cmd.as_str();
    let root = checkpoint::repo_root(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let path = root.join(".ward.toml");
    let existing = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => runner::default_repo_policy_toml(root.file_name().and_then(|n| n.to_str()).unwrap_or("repo")),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    let updated = add_repo_allow_command(&existing, cmd);
    // `add_repo_allow_command` leaves a file it cannot read as it is.
    match PolicyConfig::parse_toml(&updated) {
        Ok(p) if p.allow_commands.iter().any(|r| r == cmd) => {}
        Ok(_) => return Err(format!("{}: `allow_commands` must be a list of strings", path.display())),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    }
    std::fs::write(&path, updated).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(path)
}

/// True when a call may change files, so the hook saves the work tree before it runs: every file
/// edit, and every shell command that is not [`risk::read_only`] (`git status`, `rg foo` skip it).
pub fn should_checkpoint_tool(tool_name: &str, tool_input: &Value) -> bool {
    match ToolKind::of(tool_name) {
        ToolKind::Edit => true,
        ToolKind::Shell => shell_command(tool_input).is_none_or(|c| !risk::read_only(&c)),
        ToolKind::Read | ToolKind::Web | ToolKind::Todo | ToolKind::Other => false,
    }
}

/// `ward hook claude --pre-tool`: what to print for Claude Code's hook input, `None` for nothing,
/// with every step in this process. The hook itself runs them in a child ([`crate::supervise`]).
pub fn evaluate_claude_pre_tool(stdin: &str, env: &HookEnv, escalate: Option<Escalate>) -> Option<String> {
    evaluate(PreToolAgent::Claude, stdin, env, escalate)
}

/// `ward hook codex --pre-tool`: what to print for Codex's hook input, as [`evaluate_claude_pre_tool`].
pub fn evaluate_codex_pre_tool(stdin: &str, env: &HookEnv, escalate: Option<Escalate>) -> Option<String> {
    evaluate(PreToolAgent::Codex, stdin, env, escalate)
}

fn evaluate(agent: PreToolAgent, stdin: &str, env: &HookEnv, escalate: Option<Escalate>) -> Option<String> {
    let reply = match parse(agent, stdin) {
        Some(req) => answer(agent, stdin, env, escalate, &mut Here::new(&req, env)),
        None => unread(stdin, agent),
    };
    output(agent, &reply)
}

/// The tool call in `agent`'s hook input, `None` when it holds none.
pub(crate) fn parse(agent: PreToolAgent, stdin: &str) -> Option<PreToolRequest> {
    match agent {
        PreToolAgent::Claude => pre_tool::parse_claude(stdin),
        PreToolAgent::Codex => pre_tool::parse_codex(stdin),
    }
}

/// `reply` as `agent` reads it.
pub(crate) fn output(agent: PreToolAgent, reply: &PreToolReply) -> Option<String> {
    match agent {
        PreToolAgent::Claude => pre_tool::claude_output(reply),
        PreToolAgent::Codex => pre_tool::codex_pre_tool_output(reply),
    }
}

/// The reply to hook input that reads as no tool call.
fn unread(stdin: &str, agent: PreToolAgent) -> PreToolReply {
    if pre_tool::unreadable_may_run_unseen(stdin, agent) {
        PreToolReply::Deny { reason: "ward blocked: it could not read this call, and the call could run unseen.".to_owned() }
    } else {
        PreToolReply::Pass
    }
}

/// What the policy decides about a call, and what the rest of the hook reads from the policy.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Judged {
    verdict: Verdict,
    /// The effective policy at the call's folder is strict.
    strict: bool,
    /// The user's policy file was read, so a rule in it can take effect.
    sound: bool,
    /// The call may change files, so a checkpoint comes first when it runs.
    saves: bool,
}

impl Judged {
    pub(crate) fn to_json(&self) -> Value {
        serde_json::json!({ "verdict": self.verdict, "strict": self.strict, "sound": self.sound, "saves": self.saves })
    }

    pub(crate) fn from_json(v: &Value) -> Option<Self> {
        let flag = |key: &str| v.get(key).and_then(Value::as_bool);
        Some(Self { verdict: serde_json::from_value(v.get("verdict")?.clone()).ok()?, strict: flag("strict")?, sound: flag("sound")?, saves: flag("saves")? })
    }
}

/// A step that did not come to its end: it crashed, or ran out of time.
#[derive(Debug)]
pub(crate) struct Stopped;

/// The steps of the hook that read what an agent or a repo wrote, or take time that grows with it.
pub(crate) trait Steps {
    /// The verdict on the call, `None` when the input holds none.
    fn judge(&mut self) -> Result<Option<Judged>, Stopped>;
    /// Takes the checkpoint before the call runs, or says why it cannot.
    fn save(&mut self) -> Result<Result<(), String>, Stopped>;
}

/// [`Steps`] in this process.
pub(crate) struct Here<'a> {
    req: &'a PreToolRequest,
    env: &'a HookEnv,
    in_repo: bool,
}

impl<'a> Here<'a> {
    pub(crate) fn new(req: &'a PreToolRequest, env: &'a HookEnv) -> Self {
        Self { req, env, in_repo: false }
    }
}

impl Steps for Here<'_> {
    fn judge(&mut self) -> Result<Option<Judged>, Stopped> {
        let req = self.req;
        let (policy, repo_root) = load_effective_policy(&self.env.global_policy, Path::new(&req.cwd), self.env.policy_mode.as_deref());
        let verdict = policy.evaluate(&ToolCall { tool_name: &req.tool_name, tool_input: &req.tool_input, cwd: &req.cwd, repo_root: repo_root.as_deref().and_then(Path::to_str) });
        let saves = policy.checkpoint
            && match &verdict {
                Verdict::Allow { .. } => should_checkpoint_tool(&req.tool_name, &req.tool_input),
                Verdict::Escalate { should_checkpoint, .. } => *should_checkpoint || should_checkpoint_tool(&req.tool_name, &req.tool_input),
                Verdict::Deny { .. } => false,
            };
        self.in_repo = repo_root.is_some();
        Ok(Some(Judged { verdict, strict: policy.mode == PolicyMode::Strict, sound: policy.broken.is_none(), saves }))
    }

    fn save(&mut self) -> Result<Result<(), String>, Stopped> {
        let req = self.req;
        let saved = checkpoint::create(Path::new(&req.cwd), &req.session_id, &req.tool_name, &checkpoint::label(&req.tool_name, &req.tool_input), ward_core::now_ms());
        // Outside git there is nothing to snapshot.
        Ok(saved.map(drop).or_else(|e| if self.in_repo { Err(e.to_string()) } else { Ok(()) }))
    }
}

/// The reply to the hook input `stdin`, its steps run by `steps`. A step that does not come to its end
/// denies the call where it could run unseen, and elsewhere leaves it to the tool.
pub(crate) fn answer(agent: PreToolAgent, stdin: &str, env: &HookEnv, escalate: Option<Escalate>, steps: &mut dyn Steps) -> PreToolReply {
    let judged = match steps.judge() {
        Ok(Some(judged)) => judged,
        Ok(None) => return unread(stdin, agent),
        Err(Stopped) => return supervise::unfinished(agent, stdin, "judging this call"),
    };
    // Read here only once the judge has read it and lived.
    let Some(mut req) = parse(agent, stdin) else { return unread(stdin, agent) };
    req.pid = env.pid;
    if agent == PreToolAgent::Claude {
        req.config = env.config.clone();
    }
    let saves = judged.saves;
    let reply = decide(&req, env, judged, escalate);
    // A call that may change files runs only once undo can put them back.
    if saves && !matches!(reply, PreToolReply::Deny { .. }) {
        match steps.save() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                return PreToolReply::Deny {
                    reason: format!("ward blocked: Undo unavailable: {e}. Fix the repository so ward can snapshot it, or turn checkpoints off in {}.", env.global_policy.display()),
                };
            }
            Err(Stopped) => return supervise::unfinished(agent, stdin, "saving the work tree"),
        }
    }
    reply
}

fn decide(req: &PreToolRequest, env: &HookEnv, judged: Judged, escalate: Option<Escalate>) -> PreToolReply {
    let (level, category, reason, waivable) = match judged.verdict {
        Verdict::Allow { reason } => return PreToolReply::Allow { reason: Some(reason) },
        Verdict::Deny { reason, .. } => return PreToolReply::Deny { reason: format!("ward blocked: {reason}") },
        // A denied Red Zone call may name the global exception that would allow it, when one can.
        Verdict::Escalate { level, category, reason, rule_suggestion, .. } => (level, category, reason, judged.sound && rule_suggestion.is_some()),
    };
    // A Claude session outside a terminal (T3 Code, `claude -p`, the SDK) cannot be held for the
    // rail or a prompt: nothing tells when its ask ends.
    let interactive = req.agent == PreToolAgent::Codex || env.entrypoint.as_deref().is_none_or(|e| e == "cli");
    match escalate.filter(|_| interactive).and_then(|ask| ask(req)) {
        Some(HookReply::Allow) => return PreToolReply::Allow { reason: Some("allowed from ward".to_owned()) },
        Some(HookReply::Deny { message }) => return PreToolReply::Deny { reason: message },
        Some(HookReply::Pass | HookReply::Answer { .. }) | None => {}
    }
    let unseen = req.agent == PreToolAgent::Codex || req.may_run_unseen();
    // Strict mode asks before every edit and unknown command: one the session would run unseen
    // is held like a RedZone call, so it never runs without an answer.
    if unseen && (level == RiskLevel::RedZone || judged.strict) {
        let terminal = env.terminal.as_deref().filter(|_| interactive && req.mode() != PermissionMode::DontAsk);
        let red = RedZone { level, category, summary: shown_call(req), reason };
        return match terminal {
            Some(tty) => ask_terminal(tty, red),
            None if waivable || red.level != RiskLevel::RedZone => blocked(&red),
            None => PreToolReply::Deny { reason: format!("ward blocked: {}", red.reason) },
        };
    }
    if req.agent == PreToolAgent::Claude && !req.is_autonomous() { PreToolReply::Ask { reason: Some(reason) } } else { PreToolReply::Pass }
}

fn blocked(red: &RedZone) -> PreToolReply {
    let (reason, global) = (&red.reason, global_policy_path());
    PreToolReply::Deny {
        reason: match red.level {
            RiskLevel::RedZone => format!("ward blocked ({reason}). Open Ward, or allow the exact command in {}.", global.display()),
            _ => format!("ward blocked ({reason}): strict mode never runs an unanswered call unseen. Open Ward, or add an allow rule to .ward.toml or {}.", global.display()),
        },
    }
}

/// The command for a shell call, else the call's summary.
fn shown_call(req: &PreToolRequest) -> String {
    let command = if ToolKind::of(&req.tool_name) == ToolKind::Shell { shell_command(&req.tool_input) } else { None };
    command.unwrap_or_else(|| req.summary())
}

/// A RedZone call no rail answered, as the terminal shows it, or (at [`RiskLevel::Caution`]) a
/// call strict mode holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedZone {
    pub level: RiskLevel,
    pub category: RiskCategory,
    /// The command, or the call's summary.
    pub summary: String,
    pub reason: String,
}

/// Shows `red` on `out` in three lines and reads one answer from `input`: `y` or `yes` allows
/// once; anything else or end of input denies. There is no "Allow for repo": a rule in the repo's
/// `.ward.toml` never waives a RedZone call.
pub fn prompt_decision(input: &mut dyn BufRead, out: &mut dyn Write, red: &RedZone) -> PreToolReply {
    let heading = if red.level == RiskLevel::RedZone { "RedZone" } else { "Strict mode" };
    let _ = write!(out, "[ward] {heading} ({}): {}\n[ward] {}\n[ward] Allow once [y] or Deny [N]? ", red.category.label(), printable(&red.summary), printable(&red.reason));
    let _ = out.flush();
    let mut line = String::new();
    let _ = input.read_line(&mut line);
    let (reply, said) = match line.trim().to_ascii_lowercase().as_str() {
        "y" | "yes" => (PreToolReply::Allow { reason: Some("allowed once at the terminal".to_owned()) }, "Allowed once."),
        _ => (PreToolReply::Deny { reason: format!("ward blocked ({}): denied at the terminal.", red.reason) }, "Denied."),
    };
    let _ = writeln!(out, "\n[ward] {said}");
    reply
}

/// `text` with control characters escaped, so a command cannot drive the terminal it shows on.
fn printable(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { c.escape_default().to_string() } else { c.to_string() }).collect()
}

/// How long the terminal waits for an answer before it denies, under the hook's own timeout so a
/// call never runs because the hook was killed.
const TERMINAL_WAIT: Duration = Duration::from_secs(50);

/// Asks at `tty` ([`prompt_decision`]). Denies when the terminal cannot be opened or no answer
/// comes within [`TERMINAL_WAIT`].
fn ask_terminal(tty: &Path, red: RedZone) -> PreToolReply {
    let opened = std::fs::File::open(tty).and_then(|input| {
        let out = std::fs::OpenOptions::new().append(true).open(tty)?;
        Ok((input, out.try_clone()?, out))
    });
    let Ok((input, mut prompt_out, mut out)) = opened else { return blocked(&red) };
    let (tx, rx) = mpsc::channel();
    let shown = red.clone();
    std::thread::spawn(move || {
        let _ = tx.send(prompt_decision(&mut BufReader::new(Enter(input)), &mut prompt_out, &red));
    });
    rx.recv_timeout(TERMINAL_WAIT).unwrap_or_else(|_| {
        let _ = writeln!(out, "\n[ward] No answer in {} s. Denied.", TERMINAL_WAIT.as_secs());
        blocked(&shown)
    })
}

/// A terminal as `read_line` needs it: an agent's full-screen UI keeps the terminal raw, where
/// Enter sends `\r`.
struct Enter<R>(R);

impl<R: Read> Read for Enter<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        for b in buf[..n].iter_mut().filter(|b| **b == b'\r') {
            *b = b'\n';
        }
        Ok(n)
    }
}
