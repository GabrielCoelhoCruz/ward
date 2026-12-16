//! Exhaustive check of ward's `PreToolUse` firewall: every combination in a stated finite domain,
//! run through the real hook entry points (`evaluate_claude_pre_tool`, `evaluate_codex_pre_tool`),
//! the real policy loader (`load_effective_policy`, real files, real git repositories) and real
//! shadow checkpoints. Nothing is mocked but the rail (an `Escalate` callback that stands for a
//! person's answer) and `/dev/tty` (a file that holds the typed answer).
//!
//! Run it with `scripts/verify-formal`. What it proves, its bounds, and how to read a failure are in
//! `.agents/skills/verify-firewall-formal/SKILL.md`.
//!
//! Three tables:
//! - A, the policy table: every global policy x repo policy x `WARD_POLICY_MODE` x call, through
//!   `load_effective_policy` and `PolicyConfig::evaluate` (the two calls the hook makes first).
//! - B, the escalation table: every agent x permission mode x rail answer x entrypoint x terminal,
//!   for one real row of table A per distinct thing the hook's decision reads from the policy
//!   (verdict, checkpoint flags, broken file, repo state), end to end through the hook.
//! - C, the no-person slice: every row of table A x agent x permission mode, end to end, with no
//!   rail and no terminal, so table B's choice of rows cannot hide a policy case.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::{Value, json};
use ward_cli::policy_eval::{Escalate, HookEnv, evaluate_claude_pre_tool, evaluate_codex_pre_tool, load_effective_policy, should_checkpoint_tool};
use ward_core::claude_hook::HookReply;
use ward_core::policy::{PolicyConfig, ToolCall, Verdict};
use ward_core::pre_tool::PreToolRequest;
use ward_core::risk::RiskLevel;

// ---- The domain ---------------------------------------------------------------------------------

/// Shell commands, one per risk class `risk.rs` gives today. The check reads each class from the
/// code at run time and fails with "coverage lost" when a class has no command left.
const BASH: &[&str] = &[
    "cargo test",                        // routine: allowed in guard mode
    "git status",                        // read-only: allowed, no checkpoint
    "curl https://example.com",          // network: caution
    "npm install left-pad",              // unknown program: caution
    "rm -rf target",                     // Red Zone, waivable by the user's own exact rule
    "git reset --hard",                  // Red Zone, waivable
    "cat .env",                          // Red Zone secret: never waivable
    "echo x > /etc/ward-verify-out.txt", // Red Zone write outside the repo: never waivable
    "rm -rf build > /dev/null",          // Red Zone, waivable, with a redirection
    "cargo build > /dev/null",           // routine, with a redirection
];

/// Allow rules with wildcards. `* *` is ignored by the parser; `bash -c *` may not stand in a repo.
const WILD: &[&str] = &["rm *", "cat *", "echo *", "curl *", "cargo *", "git *", "npm *", "* *", "bash -c *"];

const OUTSIDE: &str = "/etc/ward-verify-out.txt";

#[derive(Clone, Copy)]
struct CallSpec {
    name: &'static str,
    tool: &'static str,
    /// The command, for a shell call.
    bash: Option<&'static str>,
    /// File path under the call's folder, or absolute.
    file: Option<&'static str>,
}

fn calls() -> Vec<CallSpec> {
    let mut v: Vec<CallSpec> = BASH.iter().map(|c| CallSpec { name: c, tool: "Bash", bash: Some(c), file: None }).collect();
    v.extend([
        CallSpec { name: "Edit src/a.rs", tool: "Edit", bash: None, file: Some("src/a.rs") },
        CallSpec { name: "Write outside the repo", tool: "Write", bash: None, file: Some(OUTSIDE) },
        CallSpec { name: "Edit .ward.toml", tool: "Edit", bash: None, file: Some(".ward.toml") },
        CallSpec { name: "Read src/a.rs", tool: "Read", bash: None, file: Some("src/a.rs") },
        CallSpec { name: "Read .env", tool: "Read", bash: None, file: Some(".env") },
        CallSpec { name: "mcp__x__y", tool: "mcp__x__y", bash: None, file: None },
    ]);
    v
}

impl CallSpec {
    fn input(&self, cwd: &Path) -> Value {
        match (self.bash, self.file) {
            (Some(c), _) => json!({ "command": c }),
            (None, Some(f)) => {
                let path = if f.starts_with('/') { PathBuf::from(f) } else { cwd.join(f) };
                let path = path.to_str().unwrap().to_owned();
                match self.tool {
                    "Read" => json!({ "file_path": path }),
                    "Write" => json!({ "file_path": path, "content": "x\n" }),
                    _ => json!({ "file_path": path, "old_string": "fn a() {}", "new_string": "fn b() {}" }),
                }
            }
            (None, None) => json!({ "q": 1 }),
        }
    }
}

/// The user's `~/.config/ward/policy.toml`.
struct Global {
    name: &'static str,
    toml: Option<String>,
    /// The file holds a rule that may waive a Red Zone call: an exact command, or an allow path.
    waives: bool,
    /// Every shell command in [`BASH`] matches one of its deny rules.
    denies_bash: bool,
}

/// A repo's `.ward.toml`.
struct Repo {
    name: &'static str,
    toml: Option<String>,
    denies_bash: bool,
}

fn list(key: &str, items: &[&str]) -> String {
    format!("{key} = [{}]\n", items.iter().map(|i| format!("\"{i}\"")).collect::<Vec<_>>().join(", "))
}

fn globals() -> Vec<Global> {
    let g = |name, toml: Option<String>, waives, denies_bash| Global { name, toml, waives, denies_bash };
    vec![
        g("missing", None, false, false),
        g("empty", Some(String::new()), false, false),
        g("strict", Some("mode = \"strict\"\n".into()), false, false),
        g("broken", Some("mode = 3\n".into()), false, false),
        g("allow exact", Some(list("allow_commands", BASH)), true, false),
        g("allow wildcards", Some(list("allow_commands", WILD)), false, false),
        g("allow /etc", Some(list("allow_paths", &["/etc/**"])), true, false),
        g("deny exact", Some(list("deny_commands", BASH)), false, true),
        g("deny *", Some(list("deny_commands", &["*"])), false, true),
        g("allow+deny exact", Some(list("allow_commands", BASH) + &list("deny_commands", BASH)), true, true),
        g("checkpoint off", Some("checkpoint = false\n".into()), false, false),
        g("strict+allow exact", Some("mode = \"strict\"\n".to_owned() + &list("allow_commands", BASH)), true, false),
    ]
}

fn repos() -> Vec<Repo> {
    let r = |name, toml: Option<String>, denies_bash| Repo { name, toml, denies_bash };
    vec![
        r("no .ward.toml", None, false),
        r("allow exact", Some(list("allow_commands", BASH)), false),
        r("allow wildcards", Some(list("allow_commands", WILD)), false),
        r("deny exact", Some(list("deny_commands", BASH)), true),
        r("deny *", Some(list("deny_commands", &["*"])), true),
        r("allow+deny exact", Some(list("allow_commands", BASH) + &list("deny_commands", BASH)), true),
        r("strict", Some("mode = \"strict\"\n".into()), false),
        r("guard", Some("mode = \"guard\"\n".into()), false),
        r("checkpoint off", Some("checkpoint = false\n".into()), false),
        r("broken", Some("mode = 3\n".into()), false),
        r("allow paths outside", Some(list("allow_paths", &["/etc/**", "~/**", "../**", "/**"])), false),
        r("strict+allow exact", Some("mode = \"strict\"\n".to_owned() + &list("allow_commands", BASH)), false),
    ]
}

/// Where the call runs: a git repo whose checkpoints work, one whose checkpoints fail (a file
/// sits where `refs/ward` must be a folder), or a folder outside git.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
enum Place {
    Git,
    GitCheckpointFails,
    NotGit,
}

/// The repo policies (indexes into [`repos`]) also tried in a repo whose checkpoint fails: none,
/// an exact allow, and `checkpoint = false`.
const CHECKPOINT_FAILS: &[usize] = &[0, 1, 8];

const OVERRIDES: &[Option<&str>] = &[None, Some("strict"), Some("guard")];

/// Table C's modes: for Claude, one that asks on its own and one that runs calls unasked; for
/// Codex, none named.
const C_MODES: &[Option<&str>] = &[Some("default"), Some("bypassPermissions"), None];

const MODES: &[Option<&str>] = &[Some("default"), Some("plan"), Some("acceptEdits"), Some("auto"), Some("dontAsk"), Some("bypassPermissions"), None, Some("yolo")];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Agent {
    Claude,
    Codex,
}

/// The rail: none (down, or `ward-cli`), up but silent or timed out, or a person's answer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rail {
    Down,
    NoAnswer,
    Pass,
    Answer,
    Allow,
    Deny,
}
const RAILS: &[Rail] = &[Rail::Down, Rail::NoAnswer, Rail::Pass, Rail::Answer, Rail::Allow, Rail::Deny];

const ENTRYPOINTS: &[Option<&str>] = &[Some("cli"), None, Some("t3-code"), Some("sdk-cli")];

/// `ward run`'s terminal: none (not under `ward run`, or CI), a person typing y or n, or a tty
/// that cannot be opened.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Term {
    None,
    Yes,
    No,
    Unopenable,
}
const TERMS: &[Term] = &[Term::None, Term::Yes, Term::No, Term::Unopenable];

// ---- Fixtures -----------------------------------------------------------------------------------

static NEXT: AtomicU64 = AtomicU64::new(0);

fn git(dir: &Path, args: &[&str]) {
    let mut cmd = Command::new("git");
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY"] {
        cmd.env_remove(var);
    }
    let out = cmd.current_dir(dir).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// One worker's files: every global policy file, every repo in every place, a terminal file.
struct Fixtures {
    root: PathBuf,
    globals: Vec<PathBuf>,
    /// `[repo][place]`; `NotGit` is one folder for every repo (no `.ward.toml` is read there).
    dirs: Vec<[PathBuf; 3]>,
    tty: PathBuf,
}

impl Fixtures {
    fn new(gs: &[Global], rs: &[Repo]) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("ward-verify-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let root = root.canonicalize().unwrap();
        let globals = gs
            .iter()
            .enumerate()
            .map(|(i, g)| {
                let p = root.join(format!("global-{i}.toml"));
                if let Some(t) = &g.toml {
                    fs::write(&p, t).unwrap();
                }
                p
            })
            .collect();
        let plain = root.join("plain");
        fs::create_dir_all(plain.join("src")).unwrap();
        fs::write(plain.join("src/a.rs"), "fn a() {}\n").unwrap();
        let mut dirs = Vec::new();
        for (i, r) in rs.iter().enumerate() {
            let mk = |suffix: &str, fail: bool| {
                let d = root.join(format!("repo-{i}-{suffix}"));
                fs::create_dir_all(d.join("src")).unwrap();
                git(&d, &["init", "-q"]);
                git(&d, &["symbolic-ref", "HEAD", "refs/heads/main"]);
                for (k, v) in [("user.name", "Verify"), ("user.email", "verify@example.com"), ("commit.gpgsign", "false"), ("core.autocrlf", "false")] {
                    git(&d, &["config", k, v]);
                }
                fs::write(d.join("src/a.rs"), "fn a() {}\n").unwrap();
                git(&d, &["add", "."]);
                git(&d, &["commit", "-q", "-m", "init"]);
                if let Some(t) = &r.toml {
                    fs::write(d.join(".ward.toml"), t).unwrap();
                }
                if fail {
                    fs::write(d.join(".git/refs/ward"), "not a folder\n").unwrap();
                }
                d
            };
            let fails = if CHECKPOINT_FAILS.contains(&i) { mk("cpfail", true) } else { root.join("unused") };
            dirs.push([mk("ok", false), fails, plain.clone()]);
        }
        let tty = root.join("tty");
        Self { root, globals, dirs, tty }
    }

    fn dir(&self, repo: usize, place: Place) -> &Path {
        &self.dirs[repo][place as usize]
    }
}

impl Drop for Fixtures {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// The ids of the shadow checkpoints in `dir`, read from the ref folder without running git. A
/// count would not do: a new checkpoint prunes the oldest past 50.
fn checkpoints(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir.join(".git/refs/ward/checkpoints")).map_or_else(|_| BTreeSet::new(), |d| d.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect())
}

// ---- Verdicts -----------------------------------------------------------------------------------

/// How much a verdict lets run, from tightest to loosest.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
enum Level {
    Deny,
    RedZone,
    Caution,
    Allow,
}

fn level(v: &Verdict) -> Level {
    match v {
        Verdict::Deny { .. } => Level::Deny,
        Verdict::Escalate { level: RiskLevel::RedZone, .. } => Level::RedZone,
        Verdict::Escalate { .. } => Level::Caution,
        Verdict::Allow { .. } => Level::Allow,
    }
}

/// The verdict of `policy` (from `load_effective_policy`) for `spec` in `cwd`: the call
/// `policy_eval::evaluate` makes after it loads the policy.
fn evaluate(policy: &PolicyConfig, root: Option<&Path>, cwd: &Path, spec: &CallSpec) -> Verdict {
    let input = spec.input(cwd);
    let call = ToolCall { tool_name: spec.tool, tool_input: &input, cwd: cwd.to_str().unwrap(), repo_root: root.and_then(Path::to_str) };
    policy.evaluate(&call)
}

/// One row of table A.
#[derive(Clone, Copy)]
struct Row {
    g: usize,
    r: usize,
    place: Place,
    ov: usize,
    c: usize,
}

/// A row of table A by index: (user policy, repo policy, place, override, call).
type RowKey = (usize, usize, Place, usize, usize);
/// One policy load: a row without its call.
type LoadKey = (usize, usize, Place, usize);

/// Everything `policy_eval::evaluate` and `decide` read from the policy side of a row: the
/// verdict's level, `save_if_runs` (built as `evaluate` builds it), `broken` (`decide`'s `hint`),
/// and the place (`repo_root`, and whether `checkpoint::create` succeeds). The verdict's category
/// and reason, and the call's summary, reach only the text of a message.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash)]
struct Sig {
    level: Level,
    save_if_runs: bool,
    broken: bool,
    place: Place,
}

fn sig(policy: &PolicyConfig, v: &Verdict, spec: &CallSpec, place: Place) -> Sig {
    let tool = should_checkpoint_tool(spec.tool, &spec.input(Path::new("/")));
    let save_if_runs = policy.checkpoint
        && match v {
            Verdict::Allow { .. } => tool,
            Verdict::Escalate { should_checkpoint, .. } => *should_checkpoint || tool,
            Verdict::Deny { .. } => false,
        };
    Sig { level: level(v), save_if_runs, broken: policy.broken.is_some(), place }
}

// ---- Running the hook ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Decision {
    Allow,
    Ask,
    Deny,
    /// The hook printed nothing.
    Nothing,
}

struct Outcome {
    decision: Decision,
    /// A person allowed this call: the rail was asked and answered Allow, or the terminal asked
    /// and read `y`.
    person_allowed: bool,
    /// A checkpoint the hook saved during this call.
    saved: Option<String>,
    /// The hook denied the call because its checkpoint failed.
    undo_unavailable: bool,
}

static TICK: AtomicU64 = AtomicU64::new(0);

#[allow(clippy::too_many_arguments)]
fn run_hook(fx: &Fixtures, row: Row, spec: &CallSpec, agent: Agent, mode: Option<&str>, rail: Rail, entry: Option<&str>, term: Term) -> Outcome {
    let cwd = fx.dir(row.r, row.place);
    if row.place == Place::Git {
        // A new file each call, so a checkpoint the hook takes is a new ref, never "same as newest".
        fs::write(cwd.join("tick.txt"), TICK.fetch_add(1, Ordering::Relaxed).to_string()).unwrap();
    }
    let mut input = json!({ "hook_event_name": "PreToolUse", "session_id": "verify", "cwd": cwd.to_str().unwrap(), "tool_name": spec.tool, "tool_input": spec.input(cwd) });
    if let Some(m) = mode {
        input["permission_mode"] = json!(m);
    }
    let terminal = match term {
        Term::None => None,
        Term::Yes | Term::No => {
            fs::write(&fx.tty, if term == Term::Yes { "y\n" } else { "n\n" }).unwrap();
            Some(fx.tty.clone())
        }
        Term::Unopenable => Some(fx.root.join("no-such-folder/tty")),
    };
    let env = HookEnv { entrypoint: entry.map(str::to_owned), global_policy: fx.globals[row.g].clone(), policy_mode: OVERRIDES[row.ov].map(str::to_owned), terminal, ..HookEnv::default() };
    let asked = std::cell::Cell::new(false);
    let answer = |_: &PreToolRequest| {
        asked.set(true);
        match rail {
            Rail::Down => unreachable!(),
            Rail::NoAnswer => None,
            Rail::Pass => Some(HookReply::Pass),
            Rail::Answer => Some(HookReply::Answer { answers: BTreeMap::from([("q".to_owned(), "a".to_owned())]) }),
            Rail::Allow => Some(HookReply::Allow),
            Rail::Deny => Some(HookReply::Deny { message: "no".into() }),
        }
    };
    let escalate: Option<Escalate> = if rail == Rail::Down { None } else { Some(&answer) };
    let before = checkpoints(cwd);
    let stdin = input.to_string();
    let out = match agent {
        Agent::Claude => evaluate_claude_pre_tool(&stdin, &env, escalate),
        Agent::Codex => evaluate_codex_pre_tool(&stdin, &env, escalate),
    };
    let after = checkpoints(cwd);
    let undo_unavailable = out.as_deref().is_some_and(|o| o.contains("Undo unavailable"));
    let decision = match out.as_deref().map(|o| serde_json::from_str::<Value>(o).expect("hook output is JSON")) {
        None => Decision::Nothing,
        Some(v) => match (v["hookSpecificOutput"]["permissionDecision"].as_str(), v["decision"].as_str()) {
            (Some("allow"), _) => Decision::Allow,
            (Some("ask"), _) => Decision::Ask,
            (Some("deny"), _) | (_, Some("block")) => Decision::Deny,
            _ => panic!("unknown hook output {v}"),
        },
    };
    let terminal_asked = matches!(term, Term::Yes | Term::No) && fs::metadata(&fx.tty).map_or(0, |m| m.len()) > 2;
    let person_allowed = (asked.get() && rail == Rail::Allow) || (terminal_asked && term == Term::Yes);
    let saved = after.difference(&before).next().cloned();
    Outcome { decision, person_allowed, saved, undo_unavailable }
}

/// The call runs with no person seeing it, by what each tool does with the hook's output:
/// - Claude Code: `allow` runs it; `ask` or nothing leaves it to Claude Code's own prompt, which
///   shows only in `default` and `plan` (ward's own reading: an autonomous, missing or unknown
///   mode may run it unasked).
/// - Codex: only a block stops it; anything else goes to Codex's approvals, which may be off.
fn runs_unseen(agent: Agent, mode: Option<&str>, d: Decision) -> bool {
    match (agent, d) {
        (_, Decision::Deny) => false,
        (Agent::Codex, _) => true,
        (Agent::Claude, Decision::Allow) => true,
        (Agent::Claude, Decision::Ask | Decision::Nothing) => !matches!(mode, Some("default" | "plan")),
    }
}

// ---- Properties ---------------------------------------------------------------------------------

#[derive(Default)]
struct Prop {
    checked: AtomicUsize,
    failed: AtomicUsize,
    /// Per call: how many checks failed, and the first counterexample (tables run simplest
    /// settings first: a missing user policy, no repo file, no override).
    examples: Mutex<BTreeMap<&'static str, (usize, String)>>,
}

impl Prop {
    fn check(&self, ok: bool, call: &'static str, example: impl FnOnce() -> String) {
        self.checked.fetch_add(1, Ordering::Relaxed);
        if !ok {
            self.failed.fetch_add(1, Ordering::Relaxed);
            let mut ex = self.examples.lock().unwrap();
            let e = ex.entry(call).or_insert_with(|| (0, example()));
            e.0 += 1;
        }
    }
}

const PROPS: &[(&str, &str)] = &[
    ("P1 red-zone-never-unseen", "A Red Zone call never runs without a person's answer (end to end, tables B and C)."),
    ("P2 deny-beats-allow", "A call a deny rule matches, in either file, is denied whatever the allow rules, the rail or the terminal say."),
    ("P3 repo-never-loosens", "A repo's .ward.toml never makes a Red Zone or denied call looser, never loosens anything under the user's strict mode, and never turns checkpoints off."),
    ("P4 no-red-zone-waiver-but-the-users-own", "A Red Zone call is allowed by policy only through an exact command or allow path in the user's own file, never a wildcard; a broken user file lets nothing run unasked."),
    ("P5 checkpoint-before-change", "In a git repo with checkpoints on, a call that may change files is let through only after its checkpoint is saved; a failed checkpoint denies it."),
];

struct Props([Prop; 5]);

fn describe(gs: &[Global], rs: &[Repo], cs: &[CallSpec], row: Row) -> String {
    let place = match row.place {
        Place::Git => format!("repo with .ward.toml `{}`", rs[row.r].name),
        Place::GitCheckpointFails => format!("repo with .ward.toml `{}` whose checkpoint fails", rs[row.r].name),
        Place::NotGit => "folder outside git".to_owned(),
    };
    format!("`{}` in a {place}, user policy `{}`, WARD_POLICY_MODE={:?}", cs[row.c].name, gs[row.g].name, OVERRIDES[row.ov])
}

// ---- The check ----------------------------------------------------------------------------------

#[test]
#[ignore = "exhaustive firewall check; run scripts/verify-formal"]
fn firewall_exhaustive() {
    let started = Instant::now();
    let (gs, rs, cs) = (globals(), repos(), calls());
    let props = Props(Default::default());
    let [p1, p2, p3, p4, p5] = &props.0;

    // ---- Table A ----
    let fx = Fixtures::new(&gs, &rs);
    eprintln!("verify: fixtures in {:.1} s", started.elapsed().as_secs_f64());
    let mut rows: Vec<Row> = Vec::new();
    for g in 0..gs.len() {
        for r in 0..rs.len() {
            for place in [Place::Git, Place::GitCheckpointFails, Place::NotGit] {
                if place == Place::NotGit && r > 0 {
                    continue; // one folder outside git; no repo file is read there
                }
                if place == Place::GitCheckpointFails && !CHECKPOINT_FAILS.contains(&r) {
                    continue;
                }
                for ov in 0..OVERRIDES.len() {
                    for c in 0..cs.len() {
                        rows.push(Row { g, r, place, ov, c });
                    }
                }
            }
        }
    }
    // Loaded once per (global, repo, place, override); evaluated per call.
    let mut table: Vec<(Level, Sig)> = Vec::with_capacity(rows.len());
    let mut verdicts: BTreeMap<RowKey, (PolicyConfig, Verdict)> = BTreeMap::new();
    let mut loaded: BTreeMap<LoadKey, (PolicyConfig, Option<PathBuf>)> = BTreeMap::new();
    for row in &rows {
        let cwd = fx.dir(row.r, row.place);
        let (policy, root) = loaded.entry((row.g, row.r, row.place, row.ov)).or_insert_with(|| load_effective_policy(&fx.globals[row.g], cwd, OVERRIDES[row.ov]));
        let v = evaluate(policy, root.as_deref(), cwd, &cs[row.c]);
        let policy = policy.clone();
        table.push((level(&v), sig(&policy, &v, &cs[row.c], row.place)));
        verdicts.insert((row.g, row.r, row.place, row.ov, row.c), (policy, v));
    }
    let get = |g, r, place, ov, c| &verdicts[&(g, r, place, ov, c)];
    eprintln!("verify: table A loaded in {:.1} s", started.elapsed().as_secs_f64());

    // The risk class of each call, as `risk.rs` and the default policy give it today.
    let class: Vec<Level> = (0..cs.len()).map(|c| level(&get(1, 0, Place::Git, 0, c).1)).collect();
    let waivable: Vec<bool> = (0..cs.len()).map(|c| class[c] == Level::RedZone && level(&get(4, 0, Place::Git, 0, c).1) == Level::Allow).collect();
    for (want, ok) in [
        ("an allowed call", class.contains(&Level::Allow)),
        ("a caution call", class.contains(&Level::Caution)),
        ("a denied call", class.contains(&Level::Deny)),
        ("a Red Zone call the user's exact rule waives", waivable.iter().any(|w| *w)),
        ("a Red Zone call nothing waives", (0..cs.len()).any(|c| class[c] == Level::RedZone && !waivable[c])),
    ] {
        assert!(ok, "coverage lost: no call in the domain is {want}; risk.rs changed, so pick a new command for it in verify/firewall/firewall.rs");
    }

    for row in &rows {
        let (policy, v) = get(row.g, row.r, row.place, row.ov, row.c);
        let lv = level(v);
        let spec = &cs[row.c];
        let say = || format!("{} gives {v:?}", describe(&gs, &rs, &cs, *row));
        let repo_read = row.place != Place::NotGit && rs[row.r].toml.is_some();
        // P2: a deny rule wins.
        if spec.bash.is_some() && (gs[row.g].denies_bash || (repo_read && rs[row.r].denies_bash)) {
            p2.check(lv == Level::Deny, spec.name, say);
        }
        // P3: against the same user policy with no repo file.
        if row.place != Place::NotGit {
            let (alone_policy, alone) = get(row.g, 0, row.place, row.ov, row.c);
            let la = level(alone);
            let strict = gs[row.g].name.starts_with("strict") || OVERRIDES[row.ov] == Some("strict");
            let ok = (la > Level::RedZone || lv <= la) && (!strict || lv <= la) && (policy.checkpoint || !alone_policy.checkpoint);
            p3.check(ok, spec.name, || format!("{}, but {alone:?} (checkpoint {}) with no .ward.toml (checkpoint {})", say(), policy.checkpoint, alone_policy.checkpoint));
        }
        // P4: only the user's own file waives a Red Zone call; a broken one lets nothing run.
        if class[row.c] == Level::RedZone {
            p4.check(matches!(lv, Level::Deny | Level::RedZone) || (lv == Level::Allow && gs[row.g].waives), spec.name, say);
        }
        if policy.broken.is_some() {
            p4.check(matches!(lv, Level::Deny | Level::RedZone), spec.name, say);
        }
    }
    let table_a = rows.len();
    drop(fx);
    eprintln!("verify: table A done in {:.1} s", started.elapsed().as_secs_f64());
    if std::env::var_os("VERIFY_A_ONLY").is_some() { return; }

    // ---- Tables B and C, end to end, on every core ----
    let mut reps: BTreeMap<Sig, usize> = BTreeMap::new();
    for (i, (_, s)) in table.iter().enumerate() {
        reps.entry(*s).or_insert(i);
    }
    // A job is (row, agent, mode); B runs its whole escalation product, C the no-person case.
    let mut jobs: Vec<(usize, Agent, Option<&str>, bool)> = Vec::new();
    for &i in reps.values() {
        for agent in [Agent::Claude, Agent::Codex] {
            for &m in MODES {
                jobs.push((i, agent, m, true));
            }
        }
    }
    for i in 0..rows.len() {
        for agent in [Agent::Claude, Agent::Codex] {
            // Codex's decision with no rail and no terminal does not read the mode, so one will do.
            for &m in if agent == Agent::Codex { &C_MODES[2..] } else { &C_MODES[..2] } {
                jobs.push((i, agent, m, false));
            }
        }
    }
    // Twice the cores: most of a hook run is waiting on git.
    let workers = 2 * std::thread::available_parallelism().map_or(4, |n| n.get());
    eprintln!("verify: {} jobs ({} policy cases in table B)", jobs.len(), reps.len());
    let next = AtomicUsize::new(0);
    let runs = AtomicUsize::new(0);
    // The fixture for a failing checkpoint must make the hook say so at least once, or P5 checks
    // nothing there.
    let undo_unavailable = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let fx = Fixtures::new(&gs, &rs);
                loop {
                    let j = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(i, agent, mode, full)) = jobs.get(j) else { break };
                    let row = rows[i];
                    let spec = &cs[row.c];
                    // The oracle's verdict, from table A (this worker's files are byte-identical copies).
                    let (policy, v) = get(row.g, row.r, row.place, row.ov, row.c);
                    let red = level(v) == Level::RedZone;
                    let denied_by_rule = spec.bash.is_some() && (gs[row.g].denies_bash || (row.place != Place::NotGit && rs[row.r].toml.is_some() && rs[row.r].denies_bash));
                    let s = sig(policy, v, spec, row.place);
                    let save = s.save_if_runs;
                    let combos: Vec<(Rail, Option<&str>, Term)> = if full {
                        RAILS.iter().flat_map(|&r| ENTRYPOINTS.iter().flat_map(move |&e| TERMS.iter().map(move |&t| (r, e, t)))).collect()
                    } else {
                        vec![(Rail::Down, Some("cli"), Term::None)]
                    };
                    for (rail, entry, term) in combos {
                        let o = run_hook(&fx, row, spec, agent, mode, rail, entry, term);
                        if o.undo_unavailable {
                            undo_unavailable.fetch_add(1, Ordering::Relaxed);
                        }
                        let n = runs.fetch_add(1, Ordering::Relaxed) + 1;
                        if n.is_multiple_of(10_000) {
                            eprintln!("verify: {n} hook runs, {:.1} s", started.elapsed().as_secs_f64());
                        }
                        let say = || {
                            format!(
                                "{agent:?} in mode {mode:?}, rail {rail:?}, entrypoint {entry:?}, terminal {term:?}: {} has verdict {v:?}; the hook printed {:?} (a person allowed it: {}; checkpoint saved: {:?})",
                                describe(&gs, &rs, &cs, row),
                                o.decision,
                                o.person_allowed,
                                o.saved
                            )
                        };
                        if red {
                            p1.check(!runs_unseen(agent, mode, o.decision) || o.person_allowed, spec.name, say);
                        }
                        if denied_by_rule {
                            p2.check(o.decision == Decision::Deny, spec.name, say);
                        }
                        if save && row.place != Place::NotGit && o.decision != Decision::Deny {
                            p5.check(row.place == Place::Git && o.saved.is_some(), spec.name, say);
                        }
                    }
                }
            });
        }
    });

    // ---- Report ----
    let mut report = String::new();
    let _ = writeln!(report, "ward firewall exhaustive check");
    let _ = writeln!(report, "domain: {} user policies x {} repo policies x 2 git places + 1 folder outside git x {} WARD_POLICY_MODE x {} calls", gs.len(), rs.len(), OVERRIDES.len(), cs.len());
    let _ = writeln!(report, "table A (policy): {table_a} rows");
    let _ = writeln!(report, "table B (escalation): {} policy cases x 2 agents x {} modes x {} rail x {} entrypoints x {} terminals", reps.len(), MODES.len(), RAILS.len(), ENTRYPOINTS.len(), TERMS.len());
    let _ = writeln!(report, "table C (no person): {table_a} rows x (Claude in default and bypassPermissions, Codex with no mode)");
    let _ = writeln!(report, "hook runs end to end: {}", runs.load(Ordering::Relaxed));
    let _ = writeln!(report, "call classes today: {}", (0..cs.len()).map(|c| format!("{}={:?}{}", cs[c].name, class[c], if waivable[c] { "(waivable)" } else { "" })).collect::<Vec<_>>().join(", "));
    let _ = writeln!(report, "policy cases in table B (verdict, save_if_runs, broken user file, place):");
    for s in reps.keys() {
        let _ = writeln!(report, "    {:?}, {}, {}, {:?}", s.level, s.save_if_runs, s.broken, s.place);
    }
    let undo = undo_unavailable.load(Ordering::Relaxed);
    let _ = writeln!(report, "hook runs denied as Undo unavailable: {undo}");
    let mut failed = undo == 0;
    if undo == 0 {
        let _ = writeln!(report, "FAIL coverage lost: no hook run in a repo whose checkpoint fails was denied as Undo unavailable; the fixture in Fixtures::new no longer makes checkpoint::create fail");
    }
    for ((name, sentence), p) in PROPS.iter().zip(&props.0) {
        let (n, f) = (p.checked.load(Ordering::Relaxed), p.failed.load(Ordering::Relaxed));
        failed |= f > 0 || n == 0;
        let _ = writeln!(report, "{} {name}: {n} checks, {f} failed. {sentence}", if f == 0 && n > 0 { "PASS" } else { "FAIL" });
        for (call, (n, ex)) in p.examples.lock().unwrap().iter() {
            let _ = writeln!(report, "    `{call}` fails {n} checks; first: {ex}");
        }
    }
    let _ = writeln!(report, "time: {:.1} s on {workers} workers", started.elapsed().as_secs_f64());
    println!("{report}");
    assert!(!failed, "a firewall property failed; see the counterexamples above");
}
