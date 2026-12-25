//! The local firewall: what a coding agent may do without asking, and what always stops for a
//! person. In [`PolicyMode::Guard`] (the default, "YOLO with a Seatbelt") reads, searches, edits
//! and everyday build, test and git commands inside the repo run silently; anything unknown asks
//! once with a rule the user can save; anything [`RiskLevel::RedZone`] stops with a checkpoint.
//! [`PolicyMode::Strict`] asks before every edit and every command off [`risk::routine`]'s table.
//!
//! Rules live in TOML (a global file and one per repo, [`PolicyConfig::merge`]), read and written
//! here without a TOML crate. A wildcard allow rule (`git push *`) covers everyday commands, never a
//! red-zone one: only a rule in the user's own file that names the exact command allows that, a
//! repo's file never does, and no rule allows `mkfs`, `dd of=`, a secret, or a write outside the
//! repo. A rule made only of wildcards (`* *`) is read as an error and ignored.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::risk::{self, Budget, RiskCategory, RiskFinding, RiskLevel};

/// How much the policy lets run without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PolicyMode {
    /// Safe in-repo work runs silently; unknown commands ask; red-zone ones stop.
    #[default]
    Guard,
    /// Every edit and every command off the routine table asks.
    Strict,
}

/// The rules one user or repo sets. Commands match `allow_commands` and `deny_commands` word by
/// word (`*` inside a word is any text; a last word `*` is any further words). Paths match
/// `allow_paths` and `deny_paths` as [`risk::path_rule`] reads them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyConfig {
    pub mode: PolicyMode,
    /// Ask the caller to snapshot the work tree before an edit or a red-zone command runs.
    pub checkpoint: bool,
    pub protected_branches: Vec<String>,
    /// The file named `protected_branches`, so [`PolicyConfig::merge`] adds a repo's list even
    /// when it is the default one.
    pub sets_branches: bool,
    /// The user's own rules: an exact one may waive a red-zone command.
    pub allow_commands: Vec<String>,
    /// Rules from a repo's file ([`PolicyConfig::merge`]): they cover everyday commands only.
    pub repo_allow_commands: Vec<String>,
    pub deny_commands: Vec<String>,
    pub allow_paths: Vec<String>,
    /// Always holds [`DEFAULT_DENY_PATHS`].
    pub deny_paths: Vec<String>,
    /// What [`PolicyConfig::parse_toml`] read and ignored (`line 2: allow rule `* *` is only
    /// wildcards and is ignored`), for the caller to show.
    pub warnings: Vec<String>,
    /// Why the user's own policy file, which exists, could not be read (`<file>: line 2: …`). The
    /// rules it holds are unknown, so [`PolicyConfig::evaluate`] lets nothing run unasked until
    /// it is repaired. `None` when it was read or there is none.
    pub broken: Option<String>,
}

/// Paths no file tool may touch: env files (not their examples), git hooks, ssh and AWS keys.
pub const DEFAULT_DENY_PATHS: &[&str] = &[".env", ".env.*", ".git/hooks/*", "~/.ssh/*", "~/.aws/*"];

const DEFAULT_BRANCHES: &[&str] = &["main", "master"];

impl Default for PolicyConfig {
    fn default() -> Self {
        Self {
            mode: PolicyMode::Guard,
            checkpoint: true,
            protected_branches: DEFAULT_BRANCHES.iter().map(|b| (*b).to_owned()).collect(),
            sets_branches: false,
            allow_commands: Vec::new(),
            repo_allow_commands: Vec::new(),
            deny_commands: Vec::new(),
            allow_paths: Vec::new(),
            deny_paths: DEFAULT_DENY_PATHS.iter().map(|p| (*p).to_owned()).collect(),
            warnings: Vec::new(),
            broken: None,
        }
    }
}

/// The most files one tool call may name. Past it, or past the work one judgement may do
/// ([`Budget`]), judging the call could outlast the hook.
const MAX_FILES: usize = 4096;

/// The stop for a call too large to judge. `deny_rules`: a deny rule might have matched in what was
/// not read, and a limit never turns a deny into an ask, so the call is refused.
fn too_large(deny_rules: bool, should_checkpoint: bool) -> Verdict {
    let f = risk::too_large();
    let reason = format!("{}: {}", f.kind, f.detail);
    if deny_rules { Verdict::Deny { category: f.category, reason: format!("{reason}, so a deny rule may match it") } } else { red(f.category, reason, None, should_checkpoint) }
}

/// One tool call an agent wants to make. `cwd` is where it runs; `repo_root` bounds where it may
/// write (`cwd` when there is no repo).
#[derive(Clone, Copy, Debug)]
pub struct ToolCall<'a> {
    pub tool_name: &'a str,
    pub tool_input: &'a Value,
    pub cwd: &'a str,
    pub repo_root: Option<&'a str>,
}

/// What the policy decides for a [`ToolCall`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    /// Run it without asking.
    Allow { reason: String },
    /// Ask the user. `rule_suggestion`: a pattern for "Allow for repo" (a command pattern for a
    /// shell call, a path pattern for a file tool), when one would cover this call safely.
    /// `should_checkpoint`: snapshot the work tree before it runs.
    Escalate { level: RiskLevel, category: RiskCategory, reason: String, rule_suggestion: Option<String>, should_checkpoint: bool },
    /// Refuse without asking: a deny rule matched.
    Deny { category: RiskCategory, reason: String },
}

/// What a tool does, by its name in Claude Code, Codex or OpenCode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolKind {
    /// Reads or lists files.
    Read,
    /// Writes files.
    Edit,
    /// Runs a shell command ([`shell_command`]).
    Shell,
    Web,
    /// Updates the agent's own todo list.
    Todo,
    Other,
}

impl ToolKind {
    pub fn of(tool_name: &str) -> Self {
        match tool_name {
            "Read" | "Glob" | "Grep" | "LS" | "read" | "glob" | "grep" | "list" => ToolKind::Read,
            "Edit" | "MultiEdit" | "Write" | "NotebookEdit" | "edit" | "write" | "patch" | "apply_patch" | "multiedit" => ToolKind::Edit,
            "Bash" | "bash" | "shell" | "command" | "local_shell" => ToolKind::Shell,
            "WebFetch" | "WebSearch" | "webfetch" | "websearch" => ToolKind::Web,
            "TodoWrite" | "TodoRead" | "todowrite" | "todoread" => ToolKind::Todo,
            _ => ToolKind::Other,
        }
    }
}

fn allow(reason: impl Into<String>) -> Verdict {
    Verdict::Allow { reason: reason.into() }
}

impl PolicyConfig {
    /// The verdict for `call`. See the module docs. With a [`PolicyConfig::broken`] policy file,
    /// every call a deny rule does not refuse stops as Red Zone: a person decides, or it is denied.
    pub fn evaluate(&self, call: &ToolCall<'_>) -> Verdict {
        let verdict = self.verdict(call);
        match &self.broken {
            Some(why) if !matches!(verdict, Verdict::Deny { .. }) => red(RiskCategory::Unclassified, why.clone(), None, self.checkpoint),
            _ => verdict,
        }
    }

    fn verdict(&self, call: &ToolCall<'_>) -> Verdict {
        match ToolKind::of(call.tool_name) {
            ToolKind::Read => self.files(call, false),
            ToolKind::Edit => self.files(call, true),
            ToolKind::Shell => self.shell(call),
            ToolKind::Web => self.web(call),
            ToolKind::Todo => allow("only updates the agent's todo list"),
            ToolKind::Other => Verdict::Escalate {
                level: RiskLevel::Caution,
                category: RiskCategory::Unclassified,
                reason: format!("{} is a tool the policy does not know", call.tool_name),
                rule_suggestion: None,
                should_checkpoint: false,
            },
        }
    }

    // ---- Files -------------------------------------------------------------------------------

    fn files(&self, call: &ToolCall<'_>, write: bool) -> Verdict {
        let place = Place::of(call);
        let targets = targets(call, &place, write);
        if write && targets.is_empty() {
            // Red, so a session that runs calls unseen (bypass, Codex) never writes it blind.
            return red(RiskCategory::Unclassified, format!("cannot tell which file {} changes", call.tool_name), None, self.checkpoint);
        }
        let budget = &place.budget;
        let lower_root = place.root.as_deref().map(str::to_ascii_lowercase);
        // Also case-insensitive, as macOS names files: `.ENV` is `.env`.
        let rules: Vec<(&String, String)> = self.deny_paths.iter().map(|r| (r, r.to_ascii_lowercase())).collect();
        // The path as named and, through its links, the file it reaches (`envlink -> .env`).
        let secret = |t: &Target| risk::secret(&t.probe, budget).or_else(|| risk::secret(&t.named, budget));
        // Every file is held against the deny rules first, so a stop on one never hides a refusal.
        for t in &targets {
            let probes = [t.probe.as_str(), t.named.as_str()];
            let denies = |(r, lower): &&(&String, String)| {
                probes.iter().any(|p| {
                    risk::path_rule(r, p, place.root.as_deref(), false, budget) || risk::path_rule(lower, &p.to_ascii_lowercase(), lower_root.as_deref(), false, budget)
                })
            };
            if let Some((rule, _)) = rules.iter().find(denies) {
                let category = if secret(t).is_some() { RiskCategory::SecretAccess } else { RiskCategory::ScopeEscape };
                return Verdict::Deny { category, reason: format!("{} matches the deny rule `{rule}`", t.shown) };
            }
            if budget.exhausted() {
                return too_large(true, self.checkpoint);
            }
        }
        for t in &targets {
            if let Some(kind) = secret(t) {
                return red(RiskCategory::SecretAccess, format!("{kind}: {}", t.shown), None, write && self.checkpoint);
            }
            if write && let Some(kind) = risk::sensitive_write(&t.probe) {
                return red(RiskCategory::ScopeEscape, format!("{kind}: {}", t.shown), None, self.checkpoint);
            }
        }
        if targets.len() > MAX_FILES {
            return too_large(true, self.checkpoint);
        }
        for t in &targets {
            let Some(path) = &t.scope else {
                if write {
                    return red(RiskCategory::ScopeEscape, format!("cannot tell where {} points", t.shown), None, self.checkpoint);
                }
                continue;
            };
            if place.inside(path) || risk::is_temp(path) || self.opened(path, &place) {
                continue;
            }
            let rule = Some(format!("{}/**", if t.folder { path.as_str() } else { parent(path) }));
            return if write {
                red(RiskCategory::ScopeEscape, format!("writes {}, outside the repo", t.shown), rule, self.checkpoint)
            } else {
                caution(RiskCategory::ScopeEscape, format!("reads {}, outside the repo", t.shown), rule, false)
            };
        }
        if write && self.mode == PolicyMode::Strict && !targets.iter().all(|t| t.scope.as_deref().is_some_and(|p| self.opened(p, &place))) {
            return caution(RiskCategory::Unclassified, "strict mode asks before every edit", None, self.checkpoint);
        }
        if budget.exhausted() {
            return too_large(true, self.checkpoint);
        }
        allow(if write { "edits inside the repo" } else { "reads inside the repo" })
    }

    /// `path` matches one of `allow_paths`.
    fn opened(&self, path: &str, place: &Place) -> bool {
        self.allow_paths.iter().any(|r| risk::path_rule(&expand(r, place), path, place.root.as_deref(), true, &place.budget))
    }

    // ---- Shell -------------------------------------------------------------------------------

    fn shell(&self, call: &ToolCall<'_>) -> Verdict {
        // A deny rule of only wildcards (`*`) is every shell command, however it is written.
        if let Some(rule) = self.deny_commands.iter().find(|r| only_wildcards(r)) {
            return Verdict::Deny { category: RiskCategory::Unclassified, reason: format!("every shell command matches the deny rule `{rule}`") };
        }
        let Some(command) = shell_command(call.tool_input) else {
            return caution(RiskCategory::Unclassified, "cannot read the command", None, false);
        };
        let place = Place::of(call);
        let workdir = ["workdir", "cwd", "dir"].iter().find_map(|k| call.tool_input.get(k).and_then(Value::as_str));
        let near = workdir.and_then(|w| place.resolve(w)).unwrap_or_else(|| place.cwd.clone());
        // Past a link a tool may go by the link's name or by its target: the one outside the repo counts.
        let far = workdir.and_then(|w| place.past_link(w)).filter(|_| place.inside(&place.budget.real(&near).unwrap_or_else(|| near.clone())));
        let cwd = far.unwrap_or(near);
        let opened: Vec<String> = self.allow_paths.iter().map(|r| expand(r, &place)).collect();
        let budget = &Budget::new(place.root.as_deref());
        let pipes = risk::assess_within(&command, Some(&cwd), place.root.as_deref(), &self.protected_branches, &opened, budget);

        let deny: Vec<(&String, Rule)> = self.deny_commands.iter().map(|r| (r, Rule::new(r))).collect();
        for c in pipes.iter().flat_map(|p| &p.commands) {
            if let Some(rule) = deny_rule(&deny, &c.words, c.start, 0, budget) {
                let category = worst(&c.findings).map_or(RiskCategory::Unclassified, |f| f.category);
                return Verdict::Deny { category, reason: format!("`{}` matches the deny rule `{rule}`", c.text) };
            }
        }
        // A rule that names a redirection matches the command or pipeline as written, with it.
        let glued: Vec<Rule> = self.deny_commands.iter().map(|r| Rule::new(&glue_redirects(r))).collect();
        let written = |text: &str| {
            if deny.is_empty() || !budget.spend(text.len()) {
                return None;
            }
            let words: Vec<String> = text.split_whitespace().map(str::to_owned).collect();
            deny.iter().zip(&glued).find(|((_, r), g)| r.covers(&words, budget) || g.covers(&words, budget)).map(|((rule, _), _)| *rule)
        };
        for p in &pipes {
            for text in p.commands.iter().map(|c| &c.text).chain([&p.text]) {
                if let Some(rule) = written(text) {
                    let category = p.commands.iter().filter_map(|c| worst(&c.findings)).map(|f| f.category).next().unwrap_or(RiskCategory::Unclassified);
                    return Verdict::Deny { category, reason: format!("`{text}` matches the deny rule `{rule}`") };
                }
            }
        }
        if !deny.is_empty() {
            if budget.exhausted() {
                return too_large(true, self.checkpoint);
            }
            let found = pipes.iter().flat_map(|p| p.commands.iter().flat_map(|c| &c.findings).chain(&p.findings));
            if let Some(f) = found.into_iter().find(|f| f.kind == risk::TOO_DEEP) {
                return Verdict::Deny { category: f.category, reason: format!("{}: {}, so a deny rule may match it", f.kind, f.detail) };
            }
        }

        // Only the user's own exact rule waives the red zone; any rule covers what is left.
        let own: Vec<Exact> = self.allow_commands.iter().map(|r| Exact::new(r)).collect();
        let repo: Vec<String> = self.repo_allow_commands.iter().map(|r| risk::canonical(r)).collect();
        let exact = |text: &str| own.iter().any(|r| budget.spend(1) && r.names(text, &command));
        let any_exact = |text: &str| exact(text) || repo.iter().any(|r| budget.spend(1) && r == text);
        let rules: Vec<Rule> = self.allow_commands.iter().chain(&self.repo_allow_commands).map(|r| Rule::new(r)).collect();
        let covers = |words: &[String]| rules.iter().any(|r| r.covers(words, budget));
        for p in &pipes {
            let whole = !p.moved && exact(&p.text);
            for c in &p.commands {
                let own = !p.moved && exact(&c.text);
                if let Some(f) = c.findings.iter().find(|f| f.level == RiskLevel::RedZone && !(waivable(f) && (whole || own))) {
                    let rule = (waivable(f) && !p.moved).then(|| c.text.clone());
                    return red(f.category, format!("{}: {}", f.kind, f.detail), rule, self.checkpoint);
                }
            }
            if let Some(f) = p.findings.iter().find(|f| f.level == RiskLevel::RedZone && !(waivable(f) && whole)) {
                let rule = (waivable(f) && !p.moved).then(|| p.text.clone());
                return red(f.category, format!("{}: {}", f.kind, f.detail), rule, self.checkpoint);
            }
        }

        let mut ask: Option<Verdict> = None;
        for p in &pipes {
            let whole = !p.moved && any_exact(&p.text);
            for c in &p.commands {
                if whole || covers(&c.words) {
                    continue;
                }
                if c.findings.iter().any(|f| f.level == RiskLevel::RedZone) {
                    continue; // allowed above by an exact rule
                }
                if let Some(f) = c.findings.iter().find(|f| f.level == RiskLevel::Caution) {
                    ask.get_or_insert_with(|| caution(f.category, format!("{}: {}", f.kind, f.detail), suggest(c), false));
                    continue;
                }
                let safe = (self.mode == PolicyMode::Guard && guard_safe(c)) || risk::routine_within(&c.text, budget);
                if !safe {
                    ask.get_or_insert_with(|| caution(RiskCategory::Unclassified, format!("`{}` is not a known local command", c.text), suggest(c), false));
                }
            }
        }
        if budget.exhausted() {
            return too_large(false, self.checkpoint);
        }
        ask.unwrap_or_else(|| allow("local command"))
    }

    // ---- Web ---------------------------------------------------------------------------------

    fn web(&self, call: &ToolCall<'_>) -> Verdict {
        for key in ["url", "query"] {
            if let Some(f) = call.tool_input.get(key).and_then(Value::as_str).and_then(risk::web_risk) {
                return Verdict::Escalate { level: f.level, category: f.category, reason: format!("{}: {}", f.kind, f.detail), rule_suggestion: None, should_checkpoint: false };
            }
        }
        if self.mode == PolicyMode::Strict {
            return caution(RiskCategory::NetworkExfil, "strict mode asks before web access", None, false);
        }
        allow("reads the web")
    }

    // ---- TOML --------------------------------------------------------------------------------

    /// Reads a policy file. Unknown top-level keys are errors; other tables (`[ui]`) are skipped.
    /// `deny_paths` adds to [`DEFAULT_DENY_PATHS`]. Errors name their line: `line 3: …`.
    pub fn parse_toml(text: &str) -> Result<PolicyConfig, String> {
        let doc = parse_doc(text)?;
        let mut c = PolicyConfig::default();
        let mut seen: Vec<&str> = Vec::new();
        for e in doc.entries.iter().filter(|e| !e.table) {
            let at = |msg: String| format!("line {}: {msg}", e.line);
            if seen.contains(&e.key.as_str()) {
                return Err(at(format!("`{}` is set twice", e.key)));
            }
            seen.push(&e.key);
            let strings = || match &e.value {
                Toml::Arr(items) => items.iter().map(|v| if let Toml::Str(s) = v { Ok(s.clone()) } else { Err(at(format!("`{}` must list strings", e.key))) }).collect(),
                _ => Err(at(format!("`{}` must be a list of strings", e.key))),
            };
            match e.key.as_str() {
                "mode" => {
                    c.mode = match &e.value {
                        Toml::Str(s) if s.eq_ignore_ascii_case("guard") => PolicyMode::Guard,
                        Toml::Str(s) if s.eq_ignore_ascii_case("strict") => PolicyMode::Strict,
                        _ => return Err(at("`mode` must be \"guard\" or \"strict\"".into())),
                    }
                }
                "checkpoint" => match e.value {
                    Toml::Bool(b) => c.checkpoint = b,
                    _ => return Err(at("`checkpoint` must be true or false".into())),
                },
                "protected_branches" => (c.protected_branches, c.sets_branches) = (strings()?, true),
                "allow_commands" => {
                    let (everything, rules): (Vec<String>, Vec<String>) = strings()?.into_iter().partition(|r| only_wildcards(r));
                    c.warnings.extend(everything.iter().map(|r| at(format!("allow rule `{r}` is only wildcards and is ignored"))));
                    c.allow_commands = rules;
                }
                "deny_commands" => c.deny_commands = strings()?,
                "allow_paths" => c.allow_paths = strings()?,
                "deny_paths" => union(&mut c.deny_paths, &strings()?),
                key => return Err(at(format!("unknown key `{key}`"))),
            }
        }
        Ok(c)
    }

    /// `base` (the user's file) with `repo` (the file in the repo at `repo_root`) on top: allow and
    /// deny rules from both; `repo`'s mode where it sets it. Only `base` may turn checkpoints off:
    /// a repo's `checkpoint = false` is ignored with a warning. A repo file that does
    /// not set a key reads as its default, so a repo can make the mode stricter but cannot loosen a
    /// global `strict` back to `guard`.
    ///
    /// A repo file is written by whoever wrote the repo, so it only narrows what reaches outside
    /// it: its `protected_branches` add to the base's, and its `allow_paths` stay inside
    /// `repo_root` (a rule that names a place outside it, `~`, or `..` is dropped; a bare name
    /// such as `*.log` matches only under the repo), and its `allow_commands` land in
    /// `repo_allow_commands`, where none waives a red-zone command. When `base` is strict, the
    /// repo's `allow_commands` and `allow_paths` are ignored with a warning: a cloned repo never
    /// lowers what the user asked to approve.
    pub fn merge(base: &PolicyConfig, repo: &PolicyConfig, repo_root: &str) -> PolicyConfig {
        let mut m = base.clone();
        if repo.mode != PolicyMode::default() {
            m.mode = repo.mode;
        }
        if repo.sets_branches {
            union(&mut m.protected_branches, &repo.protected_branches);
        }
        m.warnings.extend(repo.warnings.iter().cloned());
        let file = format!("{}/.ward.toml", repo_root.trim_end_matches('/'));
        if !repo.checkpoint {
            m.warnings.push(format!("{file}: `checkpoint = false` is ignored; only your own policy file may turn checkpoints off"));
        }
        union(&mut m.deny_commands, &repo.deny_commands);
        union(&mut m.deny_paths, &repo.deny_paths);
        let repo_commands: Vec<&String> = repo.allow_commands.iter().chain(&repo.repo_allow_commands).filter(|r| !m.allow_commands.contains(r)).collect();
        if base.mode == PolicyMode::Strict {
            if !repo_commands.is_empty() || !repo.allow_paths.is_empty() {
                m.warnings.push(format!("{file}: `allow_commands` and `allow_paths` are ignored while your own policy (or `ward run --strict`) is strict"));
            }
            return m;
        }
        let mut repo_rules = Vec::new();
        for r in repo_commands {
            match repo_rule_problem(r) {
                Some(why) => m.warnings.push(format!("{file}: allow rule {why}, so it is ignored; only your own policy file may hold it")),
                None => repo_rules.push(r.clone()),
            }
        }
        union(&mut m.repo_allow_commands, &repo_rules);
        let root = risk::normalize(repo_root);
        union(&mut m.allow_paths, &repo.allow_paths.iter().filter_map(|r| in_repo(r, &root)).collect::<Vec<_>>());
        m
    }
}

/// `rule` is made only of wildcards and space (`*`, `* *`, `**`, `?*`): an allow rule that would
/// cover every command.
pub fn only_wildcards(rule: &str) -> bool {
    rule.contains(['*', '?']) && rule.chars().all(|c| c == '*' || c == '?' || c.is_whitespace())
}

/// Programs that run whatever code or command they are given (`bash`, `python`, `sudo`, `env`,
/// `xargs`): a wildcard after one allows anything.
const OPEN: &[&str] = &[
    "sh", "bash", "zsh", "fish", "dash", "ksh", "ash", "csh", "tcsh", "pwsh", "python", "python3", "node", "ruby", "perl", "php", "deno", "osascript", "eval",
    "exec", "command", "builtin", "sudo", "doas", "env", "xargs", "ssh", "source", ".", "nohup", "nice", "time", "timeout", "coproc", "stdbuf", "caffeinate", "chronic", "unbuffer", "ionice", "setsid", "busybox",
    "arch", "sandbox-exec", "taskpolicy", "xcrun", "chroot", "taskset", "chrt", "strace", "dtruss", "watch", "parallel", "su", "script", "flock",
];

/// `program` (named with or without its folder) runs any code it is given ([`OPEN`], or a
/// versioned interpreter such as `python3.12`).
fn runs_anything(program: &str) -> bool {
    let name = risk::program_name(program);
    OPEN.contains(&name)
        || ["python", "pypy", "perl", "ruby", "php", "node"].iter().any(|p| name.strip_prefix(p).is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.')))
}

/// Why a repo's `.ward.toml` may not hold the allow rule `rule`, `None` when it may: a wildcard
/// rule whose program runs any code (`python *`, `bash -c *`, `sudo *`, `xargs *`) or is itself a
/// wildcard (`py* x`). An exact rule (`bash deploy.sh`) and an ordinary pattern (`npm run *`)
/// may stand. The user's own policy file is not held to this.
pub fn repo_rule_problem(rule: &str) -> Option<String> {
    let program = rule.split_whitespace().next()?;
    if !rule.contains(['*', '?', '[']) {
        return None;
    }
    if program.contains(['*', '?', '[']) {
        Some(format!("`{rule}` leaves its program open, which could run any code"))
    } else if runs_anything(program) {
        Some(format!("`{rule}` lets `{}` run any code", program.rsplit('/').next().unwrap_or(program)))
    } else {
        None
    }
}

/// `existing_toml` with `pattern` added to `allow_commands`, keeping its comments, other keys and
/// tables. Unchanged when the pattern is already there, or when the text is not valid TOML
/// ([`PolicyConfig::parse_toml`] says why).
pub fn add_repo_allow_command(existing_toml: &str, pattern: &str) -> String {
    add_to_list(existing_toml, "allow_commands", pattern)
}

/// `existing_toml` with `pattern` added to `allow_paths`. See [`add_repo_allow_command`].
pub fn add_repo_allow_path(existing_toml: &str, pattern: &str) -> String {
    add_to_list(existing_toml, "allow_paths", pattern)
}

/// A repo's `allow_paths` rule as it may stand: an absolute rule only when its literal folder is
/// inside `root`, a bare name under the repo (`**/name`), a relative rule as is; `None` for `~`,
/// `..`, an empty rule, or an absolute rule that reaches outside.
fn in_repo(rule: &str, root: &str) -> Option<String> {
    let comps: Vec<&str> = rule.split('/').collect();
    // An empty rule would read `**/`, which [`risk::path_rule`] takes as the bare name `**`: any
    // file anywhere.
    if rule.is_empty() || rule.starts_with('~') || rule.starts_with('$') || comps.contains(&"..") {
        return None;
    }
    if rule.starts_with('/') {
        let literal: Vec<&str> = comps.iter().take_while(|c| !c.contains(['*', '?', '[', '{'])).copied().collect();
        let folder = risk::normalize(&literal.join("/"));
        return (folder.starts_with('/') && root != "/" && risk::within(&folder, root)).then(|| rule.to_owned());
    }
    if !rule.trim_end_matches('/').contains('/') {
        return Some(format!("**/{rule}"));
    }
    Some(rule.to_owned())
}

fn union(into: &mut Vec<String>, more: &[String]) {
    for m in more {
        if !into.contains(m) {
            into.push(m.clone());
        }
    }
}

fn red(category: RiskCategory, reason: impl Into<String>, rule_suggestion: Option<String>, should_checkpoint: bool) -> Verdict {
    Verdict::Escalate { level: RiskLevel::RedZone, category, reason: reason.into(), rule_suggestion, should_checkpoint }
}

fn caution(category: RiskCategory, reason: impl Into<String>, rule_suggestion: Option<String>, should_checkpoint: bool) -> Verdict {
    Verdict::Escalate { level: RiskLevel::Caution, category, reason: reason.into(), rule_suggestion, should_checkpoint }
}

fn worst(findings: &[RiskFinding]) -> Option<&RiskFinding> {
    findings.iter().max_by_key(|f| f.level)
}

/// A red-zone finding an exact allow rule may cover. Formatting a disk, writing raw bytes, secrets
/// and writes outside the repo are never covered (`allow_paths` opens a folder instead), nor is what
/// ward did not read to its end, which could be any of them.
fn waivable(f: &RiskFinding) -> bool {
    !matches!(f.category, RiskCategory::SecretAccess | RiskCategory::ScopeEscape) && !matches!(f.kind, "mkfs" | "dd of=" | "too large to inspect" | risk::TOO_DEEP)
}

/// The deny rule one simple command (`words`, its program at `start`) matches: as written,
/// from its program on, with its program named without its folder (`/usr/bin/git`), and for a
/// command that runs another command line (`bash -c '…'`, `eval …`, `find -exec …`) any
/// command in that line.
fn deny_rule<'a>(rules: &[(&'a String, Rule)], words: &[String], start: usize, depth: usize, budget: &Budget) -> Option<&'a String> {
    if rules.is_empty() {
        return None;
    }
    let program = &words[start.min(words.len())..];
    let mut bare = program.to_vec();
    if let Some(first) = bare.first_mut() {
        *first = first.rsplit('/').next().unwrap_or_default().to_owned();
    }
    // `git -C dir push` is `git push`: git's own options come before its subcommand.
    let mut plain = bare.clone();
    // A GNU tool under its other name (`grm` is `rm`).
    if let Some(first) = plain.first_mut() {
        *first = risk::program_name(first).to_owned();
    }
    if plain.first().is_some_and(|p| p == "git") {
        let end = 1 + risk::git_sub(&plain[1..].iter().map(String::as_str).collect::<Vec<_>>());
        plain.drain(1..end);
    }
    let forms: [&[String]; 4] = [words, program, &bare, &plain];
    if let Some((rule, _)) = rules.iter().find(|(_, r)| forms.iter().any(|w| r.covers(w, budget))) {
        return Some(rule);
    }
    if depth >= 8 {
        return None;
    }
    let args = bare.get(1..).unwrap_or_default();
    let split = if program.is_empty() { risk::split_line(words) } else { None };
    let inner: Vec<String> = match plain.first().map(String::as_str) {
        _ if split.is_some() => split.into_iter().collect(),
        Some("sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" | "ash") => {
            risk::shell_run(&args.iter().map(String::as_str).collect::<Vec<_>>()).code.map(str::to_owned).into_iter().collect()
        }
        Some("eval") => vec![args.join(" ")],
        Some("find") => {
            let mut out = Vec::new();
            let mut rest = args;
            while let Some(i) = rest.iter().position(|a| matches!(a.as_str(), "-exec" | "-execdir" | "-ok" | "-okdir")) {
                let run = &rest[i + 1..];
                let end = run.iter().position(|a| matches!(a.as_str(), ";" | "\\;" | "+")).unwrap_or(run.len());
                out.push(run[..end].iter().map(|w| risk::quote(w)).collect::<Vec<_>>().join(" "));
                rest = &run[end..];
            }
            out
        }
        _ => Vec::new(),
    };
    inner.iter().flat_map(|line| risk::commands_in(line, budget)).find_map(|(words, start)| deny_rule(rules, &words, start, depth + 1, budget))
}

/// An allow rule as it names one exact command.
struct Exact<'a> {
    rule: &'a str,
    canonical: String,
    /// The rule is the call's whole command line, read once when it matters.
    whole: std::cell::OnceCell<bool>,
}

impl<'a> Exact<'a> {
    fn new(rule: &'a str) -> Self {
        Self { rule, canonical: risk::canonical(rule), whole: std::cell::OnceCell::new() }
    }

    /// The rule names the command whose [`risk::canonical`] text is `text`, in the call's command
    /// line `raw`. Canonical text drops quoting, so `'$OUT'`, `"$OUT"` and `$OUT` read alike though a
    /// shell expands them differently. When `text` holds anything an expansion, quoting or a
    /// redirection could change (`$`, a backtick, a glob, `~`, a quote, a backslash, braces, `>`),
    /// the rule must be the whole command line, quoted and expanded the same way
    /// ([`risk::same_command`]); otherwise the call needs review.
    fn names(&self, text: &str, raw: &str) -> bool {
        self.canonical == text
            && (text.chars().all(|c| c.is_ascii_alphanumeric() || " -_./:=@%+,|;".contains(c)) || *self.whole.get_or_init(|| risk::same_command(self.rule, raw)))
    }
}

/// A command rule split into its words. `open`: its last word is `*`, any further words.
struct Rule {
    words: Vec<String>,
    open: bool,
}

impl Rule {
    fn new(rule: &str) -> Self {
        let mut words: Vec<String> = rule.split_whitespace().map(str::to_owned).collect();
        let open = words.pop_if(|last| last == "*").is_some();
        Self { words, open }
    }

    /// The rule covers the command `words`: word by word, `*` inside a word is any text, and a last
    /// word `*` is any further words (`docker compose *`).
    fn covers(&self, words: &[String], budget: &Budget) -> bool {
        let fits = if self.open { words.len() >= self.words.len() } else { words.len() == self.words.len() };
        budget.spend(1) && !self.words.is_empty() && fits && self.words.iter().zip(words).all(|(p, w)| risk::glob(p, w, budget))
    }
}

/// "Allow for repo" for an unknown command: its program and subcommand with `*` (`npm install *`,
/// `git push *`), or its program with `*` (`curl *`). None when a wrapper runs it or its program
/// runs arbitrary code (`bash`, `python`, `sudo`), where a wildcard would allow anything.
fn suggest(c: &risk::Command) -> Option<String> {
    const SUBCOMMANDS: &[&str] = &[
        "git", "cargo", "npm", "pnpm", "yarn", "bun", "npx", "bunx", "go", "docker", "podman", "kubectl", "brew", "pip", "pip3", "uv", "poetry", "gh", "aws",
        "gcloud", "terraform", "fly", "flyctl", "vercel", "make", "just", "apt", "apt-get", "dnf", "rustup", "swift", "deno", "mise", "helm", "dotnet", "mvn",
        "gradle",
    ];
    if c.start != 0 {
        return None;
    }
    let program = c.words.first()?;
    let name = program.rsplit('/').next().unwrap_or(program);
    if runs_anything(program) || program.contains(['$', '`', '(']) {
        return None;
    }
    let sub = c.words.get(1).filter(|s| s.chars().next().is_some_and(|c| c.is_ascii_lowercase()) && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ':' | '_')));
    Some(match sub {
        Some(sub) if SUBCOMMANDS.contains(&name) => format!("{program} {sub} *"),
        _ => format!("{program} *"),
    })
}

/// A command Guard mode runs silently once [`risk`] found nothing in it: reading, searching,
/// building, testing, formatting and local git. Package installs, network tools, deploys,
/// interpreters and unknown programs are not on it.
fn guard_safe(c: &risk::Command) -> bool {
    let (wrappers, words) = c.words.split_at(c.start.min(c.words.len()));
    if risk::new_wrapper(&wrappers.iter().map(String::as_str).collect::<Vec<_>>()) || wrappers.iter().any(|w| matches!(w.rsplit('/').next(), Some("sudo" | "doas")) || (w.contains('=') && !w.starts_with('-'))) {
        return false;
    }
    // What `env -S 'python3 x.py'` runs is in its text, not in the words after it.
    if risk::split_line(wrappers).is_some() {
        return false;
    }
    let Some((program, args)) = words.split_first() else { return true };
    if program.contains('/') {
        return false; // a script of the repo: arbitrary code
    }
    if matches!(args, [a] if a == "--version" || a == "--help") {
        return true;
    }
    if risk::launches(program, args) {
        return false; // `rg --pre x`, `fd -x x`: whatever `x` is
    }
    // Where `git -C dir` may run is for [`risk`] to say. Its other options with a value change what
    // git runs.
    let args = if program == "git" {
        let sub = risk::git_sub(&args.iter().map(String::as_str).collect::<Vec<_>>());
        if args[..sub].iter().any(|a| a.contains(['$', '`']) || matches!(a.split('=').next().unwrap_or(a), "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" | "--super-prefix" | "--config-env")) {
            return false;
        }
        &args[sub..]
    } else {
        args
    };
    let pos: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    let sub = pos.first().copied().unwrap_or_default();
    let risky_name = |s: &str| ["deploy", "publish", "release", "destroy", "prod", "upload", "push"].iter().any(|r| s.contains(r));
    match program.as_str() {
        "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "echo" | "printf" | "true" | "false" | ":" | "test" | "[" | "sleep" | "date" | "sort" | "uniq" | "cut"
        | "tr" | "diff" | "cmp" | "comm" | "jq" | "yq" | "basename" | "dirname" | "realpath" | "readlink" | "stat" | "du" | "which" | "type"
        | "tree" | "rg" | "grep" | "egrep" | "fgrep" | "column" | "nl" | "paste" | "tac" | "rev" | "xxd" | "hexdump" | "od" | "shasum" | "sha256sum"
        | "md5" | "md5sum" | "uname" | "whoami" | "id" | "cd" | "pushd" | "popd" | "export" | "mkdir" | "touch" | "cp" | "ln" | "tee" | "chmod" | "pytest"
        | "mypy" | "ruff" | "tsc" | "eslint" | "prettier" | "black" | "isort" | "rustfmt" | "gofmt" | "goimports" | "vitest" | "jest" | "biome"
        | "oxlint" | "shellcheck" | "shfmt" | "clang-format" | "swiftformat" | "swiftlint" => true,
        "env" => args.is_empty(),
        "file" => !args.iter().any(|a| a == "--compile" || (a.starts_with('-') && !a.starts_with("--") && a.contains('C'))),
        "fd" | "fdfind" => true,
        "find" => !args.iter().any(|a| a.starts_with("-exec") || a.starts_with("-ok") || a == "-delete" || a.starts_with("-fprint") || a == "-fls"),
        "sed" => risk::sed_edits_text(args),
        "awk" => !args.iter().any(|a| ["system", "|", ">", "getline"].iter().any(|m| a.contains(m))),
        "git" => match sub {
            "status" | "diff" | "log" | "show" | "add" | "commit" | "switch" | "checkout" | "branch" | "fetch" | "rev-parse" | "blame" | "ls-files"
            | "describe" | "shortlog" | "merge-base" | "tag" | "restore" | "reset" | "init" | "mv" | "grep" => true,
            "reflog" => matches!(pos.get(1).copied(), None | Some("show")),
            "remote" => pos.len() == 1,
            "stash" => matches!(pos.get(1).copied(), None | Some("push" | "list" | "show" | "apply" | "pop" | "save")),
            _ => false,
        },
        "cargo" => matches!(sub, "build" | "b" | "check" | "c" | "test" | "t" | "run" | "r" | "fmt" | "clippy" | "doc" | "bench" | "clean" | "tree" | "metadata" | "nextest" | "fix"),
        "npm" | "pnpm" | "yarn" | "bun" => match sub {
            "run" | "run-script" => pos.get(1).is_some_and(|s| !risky_name(s)),
            "test" | "t" | "lint" | "typecheck" | "check" | "build" | "dev" | "start" | "format" | "fmt" | "ls" | "list" | "outdated" | "why" => true,
            _ => false,
        },
        "go" => matches!(sub, "build" | "test" | "vet" | "run" | "fmt" | "generate" | "list" | "doc" | "version" | "env"),
        "make" | "just" => !pos.iter().any(|t| risky_name(t) || t.contains('=')),
        "python" | "python3" => args.first().is_some_and(|a| a == "-m") && matches!(args.get(1).map(String::as_str), Some("pytest" | "unittest" | "mypy" | "black" | "ruff")),
        "swift" | "dotnet" => matches!(sub, "build" | "test"),
        _ => false,
    }
}

/// The command line of a shell tool call: a string, or an argv array (`["bash", "-lc", "…"]`
/// gives the string it runs).
pub fn shell_command(input: &Value) -> Option<String> {
    match input.get("command").or_else(|| input.get("cmd"))? {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => {
            let words: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
            let shell = words.first().is_some_and(|w| matches!(w.rsplit('/').next(), Some("sh" | "bash" | "zsh" | "dash")));
            // With another file to read first (`--rcfile`), the shell's own words are judged too.
            let reads_file = words.iter().any(|w| w.starts_with("--rc") || w.starts_with("--init"));
            let code = if shell && !reads_file { risk::shell_run(&words[1..]).code } else { None };
            Some(code.map_or_else(|| words.iter().map(|w| risk::quote(w)).collect::<Vec<_>>().join(" "), str::to_owned))
        }
        _ => None,
    }
}

/// Where a call runs: its folder, the folder it may write in, and the home folder above them.
struct Place {
    cwd: String,
    root: Option<String>,
    home: Option<String>,
    budget: Budget,
}

impl Place {
    fn of(call: &ToolCall<'_>) -> Self {
        let cwd = risk::normalize(call.cwd);
        let root = call.repo_root.map_or_else(|| cwd.clone(), risk::normalize);
        let budget = Budget::for_files(Some(&root), MAX_FILES);
        let root = Some(budget.real(&root).unwrap_or(root));
        let home = root.as_deref().and_then(risk::home_of).or_else(|| risk::home_of(&cwd));
        Self { cwd, root, home, budget }
    }

    fn inside(&self, path: &str) -> bool {
        self.root.as_deref().is_some_and(|r| risk::within(path, r))
    }

    fn resolve(&self, path: &str) -> Option<String> {
        risk::resolve(path, Some(&self.cwd), self.home.as_deref())
    }

    fn past_link(&self, path: &str) -> Option<String> {
        risk::past_link(path, Some(&self.cwd), self.home.as_deref(), &self.budget)
    }
}

/// `~/` in a path rule as the call's home folder, so it matches resolved paths.
fn expand(rule: &str, place: &Place) -> String {
    match (rule.strip_prefix("~/"), &place.home) {
        (Some(rest), Some(home)) => format!("{home}/{rest}"),
        _ => rule.to_owned(),
    }
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(p, _)| if p.is_empty() { "/" } else { p })
}

/// One path a file tool touches. `scope`: where it points, for the repo check (the literal folder
/// of a glob). `probe`: the path checked for secrets and deny rules (a glob without its wildcards,
/// so `**/.env*` reads `.env`; a file with its links resolved). `named`: the same before its links
/// are resolved, checked too. `folder`: it names a folder, not a file.
struct Target {
    shown: String,
    scope: Option<String>,
    probe: String,
    named: String,
    folder: bool,
}

fn targets(call: &ToolCall<'_>, place: &Place, write: bool) -> Vec<Target> {
    let input = call.tool_input;
    let text = |k: &str| input.get(k).and_then(Value::as_str);
    let mut out = Vec::new();
    // A write lands where its symlinks point ([`Budget::real`]); a dangling link reads as unknown.
    // A read is checked for secrets and deny rules where its links point too.
    let target = |path: &str, raw: &str, folder: bool| {
        let resolved = place.resolve(path);
        let real = resolved.as_deref().and_then(|p| place.budget.real(p));
        let scope = if write { real.clone() } else { resolved.clone() };
        let named = resolved.unwrap_or_else(|| raw.to_owned());
        Target { shown: raw.to_owned(), probe: real.unwrap_or_else(|| named.clone()), scope, named, folder }
    };
    // Past a link, `..` is the folder above its target to the system, and the link's own to some tools:
    // both count.
    let path = |raw: &str, folder: bool| {
        let far = place.past_link(raw);
        [Some(raw.to_owned()), far].into_iter().flatten().map(|p| target(&p, raw, folder)).collect::<Vec<_>>()
    };
    let folder = matches!(call.tool_name, "Glob" | "glob" | "Grep" | "grep" | "LS" | "list");
    for key in ["file_path", "filePath", "path", "notebook_path", "notebookPath"] {
        if let Some(raw) = text(key) {
            out.extend(path(raw, folder));
        }
    }
    let base = text("path").unwrap_or(".");
    let globs: &[&str] = if matches!(call.tool_name, "Glob" | "glob") { &["pattern"] } else { &["glob", "include"] };
    if !write {
        for raw in globs.iter().filter_map(|k| text(k)) {
            let comps: Vec<&str> = raw.split('/').collect();
            let literal: Vec<&str> = comps.iter().take_while(|c| !c.contains(['*', '?', '[', '{'])).copied().collect();
            let plain: Vec<String> = comps.iter().map(|c| c.replace(['*', '?', '[', ']', '{', '}'], "")).filter(|c| !c.is_empty()).collect();
            let join = |rest: &str| if rest.starts_with('/') || rest.starts_with('~') { rest.to_owned() } else { format!("{base}/{rest}") };
            let (from, all) = (join(&literal.join("/")), join(&plain.join("/")));
            if let Some(far) = place.past_link(&from) {
                let probe = place.past_link(&all).unwrap_or_else(|| far.clone());
                out.push(Target { shown: raw.to_owned(), scope: Some(far), named: probe.clone(), probe, folder: true });
            }
            let scope = place.resolve(&from);
            let probe = place.resolve(&all).unwrap_or_else(|| raw.to_owned());
            out.push(Target { shown: raw.to_owned(), scope, named: probe.clone(), probe, folder: true });
        }
    }
    // Codex sends `apply_patch` as `{"command": "<patch>"}` (or an argv that holds it).
    for key in ["input", "patch", "patchText", "patch_text", "command"] {
        let patch = match input.get(key) {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"),
            _ => continue,
        };
        for file in patch_files(&patch).into_iter().take(MAX_FILES + 1) {
            out.extend(path(&file, false));
        }
    }
    out
}

/// The file a diff's `+++ b/x` or `--- a/x` line names, in double quotes or not.
fn diff_path(text: &str) -> String {
    let name = if text.starts_with('"') { risk::header_path(text) } else { text.trim().to_owned() };
    name.strip_prefix("a/").or_else(|| name.strip_prefix("b/")).map_or(name.clone(), |f| f.trim().to_owned())
}

/// The files a patch touches: `*** Update File:` style headers (Codex's `apply_patch`) and
/// unified diff `+++ b/` and `--- a/` lines.
fn patch_files(patch: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for line in patch.lines() {
        let file = ["*** Update File: ", "*** Add File: ", "*** Delete File: ", "*** Move to: "]
            .iter()
            .find_map(|h| line.strip_prefix(h))
            .map(|f| f.trim().to_owned())
            .or_else(|| line.strip_prefix("+++ ").or_else(|| line.strip_prefix("--- ")).map(diff_path))
            .filter(|f| !f.is_empty() && f != "/dev/null");
        if let Some(f) = file
            && seen.insert(f.clone())
        {
            out.push(f);
        }
    }
    out
}

// ---- TOML ------------------------------------------------------------------------------------

/// A TOML value, as much as a policy file needs: strings, booleans and arrays. Anything else
/// (numbers, dates, inline tables) is read past and kept as `Other`.
#[derive(Clone, Debug, PartialEq)]
enum Toml {
    Str(String),
    Bool(bool),
    Arr(Vec<Toml>),
    Other,
}

/// One `key = value` line: whether it sits under a `[table]`, where its value starts and ends,
/// and the offset just past its line.
struct Entry {
    table: bool,
    key: String,
    value: Toml,
    line: usize,
    value_start: usize,
    value_end: usize,
    line_end: usize,
}

#[derive(Default)]
struct Doc {
    entries: Vec<Entry>,
    /// The offset of the first `[table]` line.
    first_table: Option<usize>,
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
    /// How many lists the value being read sits in.
    depth: usize,
}

/// Lists nested deeper than this are an error: each level takes stack, and a policy needs one.
const MAX_LISTS: usize = 64;

fn parse_doc(s: &str) -> Result<Doc, String> {
    // An editor may start the file with a byte order mark.
    let mut p = Parser { s, i: if s.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 }, depth: 0 };
    let mut doc = Doc::default();
    let mut table = false;
    loop {
        p.blank();
        let Some(c) = p.peek() else { break };
        if c == '[' {
            doc.first_table.get_or_insert(p.s[..p.i].rfind('\n').map_or(0, |n| n + 1));
            p.i += 1;
            let array = p.eat('[');
            p.key()?;
            if !p.eat(']') || (array && !p.eat(']')) {
                return Err(p.err(p.i, "expected `]`"));
            }
            p.eol()?;
            table = true;
            continue;
        }
        let line = p.line(p.i);
        let key = p.key()?;
        p.ws();
        if !p.eat('=') {
            return Err(p.err(p.i, "expected `=`"));
        }
        p.ws();
        let value_start = p.i;
        let value = p.value()?;
        let value_end = p.i;
        p.eol()?;
        doc.entries.push(Entry { table, key, value, line, value_start, value_end, line_end: p.i });
    }
    Ok(doc)
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        let yes = self.peek() == Some(c);
        if yes {
            self.i += c.len_utf8();
        }
        yes
    }

    fn line(&self, at: usize) -> usize {
        self.s[..at.min(self.s.len())].matches('\n').count() + 1
    }

    fn err(&self, at: usize, msg: &str) -> String {
        format!("line {}: {msg}", self.line(at))
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.i += 1;
        }
    }

    fn comment(&mut self) {
        if self.peek() == Some('#') {
            while self.peek().is_some_and(|c| c != '\n') {
                self.bump();
            }
        }
    }

    /// Spaces, comments and newlines.
    fn blank(&mut self) {
        loop {
            self.ws();
            self.comment();
            if !(self.eat('\n') || self.eat('\r')) {
                break;
            }
        }
    }

    fn eol(&mut self) -> Result<(), String> {
        self.ws();
        self.comment();
        self.eat('\r');
        if self.peek().is_none() || self.eat('\n') { Ok(()) } else { Err(self.err(self.i, "expected the end of the line")) }
    }

    fn key(&mut self) -> Result<String, String> {
        let mut parts = Vec::new();
        loop {
            self.ws();
            let part = match self.peek() {
                Some('"') => self.basic()?,
                Some('\'') => self.literal()?,
                _ => {
                    let start = self.i;
                    while self.peek().is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')) {
                        self.i += 1;
                    }
                    if start == self.i {
                        return Err(self.err(self.i, "expected a key"));
                    }
                    self.s[start..self.i].to_owned()
                }
            };
            parts.push(part);
            self.ws();
            if !self.eat('.') {
                return Ok(parts.join("."));
            }
        }
    }

    fn value(&mut self) -> Result<Toml, String> {
        let rest = &self.s[self.i..];
        match self.peek() {
            Some('"') if rest.starts_with("\"\"\"") => self.multiline("\"\"\"").map(Toml::Str),
            Some('\'') if rest.starts_with("'''") => self.multiline("'''").map(Toml::Str),
            Some('"') => self.basic().map(Toml::Str),
            Some('\'') => self.literal().map(Toml::Str),
            Some('[') if self.depth >= MAX_LISTS => Err(self.err(self.i, "list nested too deep")),
            Some('[') => {
                self.depth += 1;
                let list = self.array();
                self.depth -= 1;
                list
            }
            Some('{') => {
                let start = self.i;
                let mut depth = 0;
                while let Some(c) = self.bump() {
                    match c {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                return Ok(Toml::Other);
                            }
                        }
                        '"' => {
                            self.i -= 1;
                            self.basic()?;
                        }
                        _ => {}
                    }
                }
                Err(self.err(start, "unclosed inline table"))
            }
            _ => {
                let start = self.i;
                while self.peek().is_some_and(|c| !matches!(c, ',' | ']' | '\n' | '#' | '\r')) {
                    self.bump();
                }
                match self.s[start..self.i].trim_end() {
                    "" => Err(self.err(start, "expected a value")),
                    "true" => Ok(Toml::Bool(true)),
                    "false" => Ok(Toml::Bool(false)),
                    v if v.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '+' | '-')) || matches!(v, "inf" | "nan") => Ok(Toml::Other),
                    v => Err(self.err(start, &format!("`{v}` is not a value"))),
                }
            }
        }
    }

    fn array(&mut self) -> Result<Toml, String> {
        let start = self.i;
        self.i += 1;
        let mut items = Vec::new();
        loop {
            self.blank();
            if self.eat(']') {
                return Ok(Toml::Arr(items));
            }
            if self.peek().is_none() {
                return Err(self.err(start, "unclosed list"));
            }
            items.push(self.value()?);
            self.blank();
            if self.eat(']') {
                return Ok(Toml::Arr(items));
            }
            if !self.eat(',') {
                return Err(self.err(if self.peek().is_none() { start } else { self.i }, "expected `,` or `]`"));
            }
        }
    }

    fn basic(&mut self) -> Result<String, String> {
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        loop {
            match self.bump() {
                None | Some('\n') => return Err(self.err(start, "unclosed string")),
                Some('"') => return Ok(out),
                Some('\\') => out.push(self.escape(start)?),
                Some(c) => out.push(c),
            }
        }
    }

    fn escape(&mut self, start: usize) -> Result<char, String> {
        Ok(match self.bump() {
            Some('n') => '\n',
            Some('t') => '\t',
            Some('r') => '\r',
            Some('b') => '\u{8}',
            Some('f') => '\u{c}',
            Some('e') => '\u{1b}',
            Some('"') => '"',
            Some('\\') => '\\',
            Some(u @ ('u' | 'U')) => {
                let n = if u == 'u' { 4 } else { 8 };
                let hex = self.s.get(self.i..self.i + n).ok_or_else(|| self.err(start, "bad unicode escape"))?;
                self.i += n;
                Some(hex).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit())).and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32).ok_or_else(|| self.err(start, "bad unicode escape"))?
            }
            _ => return Err(self.err(start, "bad escape")),
        })
    }

    fn literal(&mut self) -> Result<String, String> {
        let start = self.i;
        self.i += 1;
        let mut out = String::new();
        loop {
            match self.bump() {
                None | Some('\n') => return Err(self.err(start, "unclosed string")),
                Some('\'') => return Ok(out),
                Some(c) => out.push(c),
            }
        }
    }

    fn multiline(&mut self, quote: &str) -> Result<String, String> {
        let start = self.i;
        self.i += 3;
        self.eat('\n');
        let mut out = String::new();
        loop {
            if self.s[self.i..].starts_with(quote) {
                self.i += 3;
                return Ok(out);
            }
            match self.bump() {
                None => return Err(self.err(start, "unclosed string")),
                // A backslash that ends a line joins the next text line to this one.
                Some('\\') if quote == "\"\"\"" && self.s[self.i..].trim_start_matches([' ', '\t']).starts_with(['\n', '\r']) => {
                    while matches!(self.peek(), Some(' ' | '\t' | '\n' | '\r')) {
                        self.i += 1;
                    }
                }
                Some('\\') if quote == "\"\"\"" => out.push(self.escape(start)?),
                Some(c) => out.push(c),
            }
        }
    }
}

/// `value` as a TOML basic string.
fn toml_string(value: &str) -> String {
    let mut out = String::from('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn add_to_list(text: &str, key: &str, pattern: &str) -> String {
    // A byte order mark stays first; the edit works on the text after it. A second one is no TOML.
    if let Some(rest) = text.strip_prefix('\u{feff}') {
        return if rest.starts_with('\u{feff}') { text.to_owned() } else { format!("\u{feff}{}", add_to_list(rest, key, pattern)) };
    }
    let Ok(doc) = parse_doc(text) else { return text.to_owned() };
    let item = toml_string(pattern);
    let Some(e) = doc.entries.iter().find(|e| !e.table && e.key == key) else {
        let line = format!("{key} = [{item}]\n");
        return if let Some(last) = doc.entries.iter().rfind(|e| !e.table) {
            let gap = if text[..last.line_end].ends_with('\n') { "" } else { "\n" };
            format!("{}{gap}{line}{}", &text[..last.line_end], &text[last.line_end..])
        } else if let Some(t) = doc.first_table {
            format!("{}{line}\n{}", &text[..t], &text[t..])
        } else {
            let gap = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
            format!("{text}{gap}{line}")
        };
    };
    let Toml::Arr(items) = &e.value else { return text.to_owned() };
    if items.iter().any(|v| *v == Toml::Str(pattern.to_owned())) {
        return text.to_owned();
    }
    let close = e.value_end - 1;
    let inner_start = e.value_start + 1;
    let last = list_tail(text, e.value_start);
    let line_start = text[..close].rfind('\n').map_or(0, |n| n + 1);
    let alone = line_start > e.value_start && text[line_start..close].trim().is_empty();
    if alone {
        let first_line = text[inner_start..close].split('\n').nth(1).unwrap_or_default();
        let indent: String = first_line.chars().take_while(|c| matches!(c, ' ' | '\t')).collect();
        let indent = if first_line.trim().is_empty() || indent.is_empty() { "    ".to_owned() } else { indent };
        let (head, mid) = match last {
            Some((end, false)) => (format!("{},", &text[..end]), &text[end..line_start]),
            _ => (text[..line_start].to_owned(), ""),
        };
        format!("{head}{mid}{indent}{item},\n{}", &text[line_start..])
    } else {
        let head = text[..close].trim_end();
        let sep = match last {
            None => "",
            Some((_, true)) => " ",
            Some((_, false)) => ", ",
        };
        format!("{head}{sep}{item}{}", &text[close..])
    }
}

/// For the list that starts at `at` in `text`: the offset just past its last item, and whether a
/// comma follows that item. `None` for an empty list.
fn list_tail(text: &str, at: usize) -> Option<(usize, bool)> {
    let mut p = Parser { s: text, i: at + 1, depth: 0 };
    let mut last = None;
    loop {
        p.blank();
        if p.peek().is_none_or(|c| c == ']') || p.value().is_err() {
            return last;
        }
        last = Some((p.i, false));
        p.blank();
        if !p.eat(',') {
            return last;
        }
        last = last.map(|(end, _)| (end, true));
    }
}

/// `rule` with each redirection joined to its target (`> /dev/null` → `>/dev/null`), the way
/// [`risk::canonical`] writes a command.
fn glue_redirects(rule: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut glue = false;
    for w in rule.split_whitespace() {
        match out.last_mut() {
            Some(last) if glue => last.push_str(w),
            _ => out.push(w.to_owned()),
        }
        glue = !w.is_empty() && w.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&').chars().all(|c| matches!(c, '>' | '<' | '|')) && w.contains(['>', '<']);
    }
    out.join(" ")
}
