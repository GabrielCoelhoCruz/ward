//! `ward run claude|codex`: one agent session under ward, with no edit to the user's own settings.
//!
//! Claude Code gets a temp settings file through `--settings`, which Claude layers over the user's
//! own settings. Codex gets a temp `CODEX_HOME` that links every entry of the real one except
//! `hooks.json`, which it writes fresh. Both live in one scratch folder that
//! [`EphemeralWorkspace`] removes when the run ends. `ward init` writes
//! [`default_repo_policy_toml`].

use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

/// The agent `ward run` starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunTarget {
    Claude,
    Codex,
}

impl RunTarget {
    pub fn program(self) -> &'static str {
        match self {
            RunTarget::Claude => "claude",
            RunTarget::Codex => "codex",
        }
    }
}

/// `ward run`'s arguments: the agent, ward's own flags, and the agent's args as typed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunArgs {
    pub target: RunTarget,
    /// `--strict` before the target.
    pub strict: bool,
    pub args: Vec<String>,
}

impl RunArgs {
    /// The policy mode the hooks read from `WARD_POLICY_MODE`: `strict` with `--strict`, else
    /// none, so the mode in the policy files holds.
    pub fn mode(&self) -> Option<&'static str> {
        self.strict.then_some("strict")
    }
}

pub const RUN_USAGE: &str = "usage: ward run [--strict] claude|codex [args...]";

/// Parses the args after `ward run`. Flags before the target are ward's; everything after it is
/// the agent's, verbatim, except one `--` right after the target, which only separates.
pub fn parse_run_args(args: &[&str]) -> Result<RunArgs, String> {
    let mut strict = false;
    let mut rest = args;
    let target = loop {
        match rest {
            [] => return Err(format!("ward run: name the agent to run\n{RUN_USAGE}")),
            ["--strict", tail @ ..] => {
                strict = true;
                rest = tail;
            }
            ["--", target, tail @ ..] => {
                rest = tail;
                break *target;
            }
            [flag, ..] if flag.starts_with('-') => return Err(format!("ward run: unknown option `{flag}`\n{RUN_USAGE}")),
            [target, tail @ ..] => {
                rest = tail;
                break *target;
            }
        }
    };
    let target = match target {
        "claude" => RunTarget::Claude,
        "codex" => RunTarget::Codex,
        other => return Err(format!("ward run: unknown agent `{other}`; ward runs claude or codex\n{RUN_USAGE}")),
    };
    let rest = match rest {
        ["--", tail @ ..] => tail,
        _ => rest,
    };
    Ok(RunArgs { target, strict, args: rest.iter().map(|a| (*a).to_owned()).collect() })
}

/// Everything one `ward run` needs: what to start, and the temp files and links it needs first.
/// Every path in `temp_files` and `temp_symlinks` lies inside `scratch_dir`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunPlan {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Files to write before the agent starts: (path, contents).
    pub temp_files: Vec<(PathBuf, String)>,
    /// Links to make before the agent starts: (link, target).
    pub temp_symlinks: Vec<(PathBuf, PathBuf)>,
    /// The folder the run owns, removed when it ends.
    pub scratch_dir: PathBuf,
}

/// The env var `ward hook` reads for the rail's socket (`claude_hook::SOCKET_ENV` in ward-app).
pub const SOCKET_ENV: &str = "WARD_CLAUDE_SOCKET";

/// How long Claude lets each ward hook run, as `ward claude-hook install` sets it. Left unset,
/// Claude's shorter default would kill a `PreToolUse` hook that waits on the rail, and the call
/// would run.
const CLAUDE_HOOK_TIMEOUT_S: u64 = 3600;

/// How long Codex lets each ward hook run, as `ward codex-hook install` sets it.
const CODEX_HOOK_TIMEOUT_S: u64 = 660;
const CODEX_STATUS: &str = "Waiting for your answer in ward";
/// The Codex tools the rail can show.
const CODEX_MATCHER: &str = "^(Bash|apply_patch)$";

/// Plans `claude` with a temp settings file that adds ward's `PreToolUse` and `PermissionRequest`
/// hooks. A `--settings` the user passed (a path or inline JSON) is merged into that file, its own
/// hooks first, and dropped from the args, so Claude still reads one `--settings`. Settings ward
/// cannot read or merge stop the run.
pub fn plan_claude_run(ward_bin: &Path, user_args: &[String], scratch_dir: &Path, socket: Option<&Path>, mode: Option<&str>) -> Result<RunPlan, String> {
    let (theirs, mut args) = take_settings(user_args)?;
    let mut settings = match &theirs {
        Some(value) => read_settings(value)?,
        None => json!({}),
    };
    let ward = hook_command(ward_bin, "claude");
    let ours = [
        ("PreToolUse", json!({ "matcher": "*", "hooks": [{ "type": "command", "command": format!("{ward} --pre-tool"), "timeout": CLAUDE_HOOK_TIMEOUT_S }] })),
        ("PermissionRequest", json!({ "matcher": "*", "hooks": [{ "type": "command", "command": ward, "timeout": CLAUDE_HOOK_TIMEOUT_S }] })),
    ];
    add_hooks(&mut settings, ours).map_err(|e| format!("ward run: --settings {}: {e}", theirs.as_deref().unwrap_or_default()))?;

    let path = scratch_dir.join("claude-settings.json");
    args.splice(0..0, ["--settings".to_owned(), path.display().to_string()]);
    Ok(RunPlan {
        program: RunTarget::Claude.program().to_owned(),
        args,
        env: ward_env(socket, mode),
        temp_files: vec![(path, pretty(&settings))],
        temp_symlinks: vec![],
        scratch_dir: scratch_dir.to_path_buf(),
    })
}

/// Plans `codex` with `CODEX_HOME` set to `<scratch_dir>/codex-home`: a link to each entry of
/// `real_codex_home` (sign-in, config, sessions) except `hooks.json`, and a `hooks.json` that
/// holds only ward's hooks. The real `hooks.json` is never read or written.
pub fn plan_codex_run(ward_bin: &Path, user_args: &[String], real_codex_home: &Path, scratch_dir: &Path, socket: Option<&Path>, mode: Option<&str>) -> Result<RunPlan, String> {
    let home = scratch_dir.join("codex-home");
    let mut names = match std::fs::read_dir(real_codex_home) {
        Ok(entries) => entries.map(|e| e.map(|e| e.file_name())).collect::<Result<Vec<_>, _>>().map_err(|e| format!("ward run: {}: {e}", real_codex_home.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(format!("ward run: {}: {e}", real_codex_home.display())),
    };
    names.retain(|n| n != "hooks.json");
    names.sort();
    let temp_symlinks = names.into_iter().map(|n| (home.join(&n), real_codex_home.join(&n))).collect();

    let ward = hook_command(ward_bin, "codex");
    let hooks = json!({ "hooks": {
        "PreToolUse": [{ "matcher": CODEX_MATCHER, "hooks": [{ "type": "command", "command": format!("{ward} --pre-tool"), "timeout": CODEX_HOOK_TIMEOUT_S }] }],
        "PermissionRequest": [{ "matcher": CODEX_MATCHER, "hooks": [{ "type": "command", "command": ward, "timeout": CODEX_HOOK_TIMEOUT_S, "statusMessage": CODEX_STATUS }] }],
    } });
    let mut env = ward_env(socket, mode);
    env.push(("CODEX_HOME".to_owned(), home.display().to_string()));
    Ok(RunPlan {
        program: RunTarget::Codex.program().to_owned(),
        args: user_args.to_vec(),
        env,
        temp_files: vec![(home.join("hooks.json"), pretty(&hooks))],
        temp_symlinks,
        scratch_dir: scratch_dir.to_path_buf(),
    })
}

fn ward_env(socket: Option<&Path>, mode: Option<&str>) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = mode.map(|m| ("WARD_POLICY_MODE".to_owned(), m.to_owned())).into_iter().collect();
    env.push(("WARD_EPHEMERAL".to_owned(), "1".to_owned()));
    if let Some(socket) = socket {
        env.push((SOCKET_ENV.to_owned(), socket.display().to_string()));
    }
    env
}

/// `<ward_bin> hook <agent>`, the binary single-quoted when it holds more than `[A-Za-z0-9/._-]`,
/// as `ward claude-hook install` writes it.
fn hook_command(ward_bin: &Path, agent: &str) -> String {
    let bin = ward_bin.to_string_lossy();
    let plain = bin.chars().all(|c| c.is_ascii_alphanumeric() || "/-_.".contains(c));
    if plain { format!("{bin} hook {agent}") } else { format!("'{}' hook {agent}", bin.replace('\'', "'\\''")) }
}

fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("JSON values serialize");
    text.push('\n');
    text
}

/// The user's `--settings` value, if any, and the args without it.
fn take_settings(user_args: &[String]) -> Result<(Option<String>, Vec<String>), String> {
    let mut found = None;
    let mut args = Vec::with_capacity(user_args.len());
    let mut it = user_args.iter();
    while let Some(arg) = it.next() {
        let value = if arg == "--settings" {
            it.next().cloned().ok_or("ward run: --settings needs a value")?
        } else if let Some(v) = arg.strip_prefix("--settings=") {
            v.to_owned()
        } else {
            args.push(arg.clone());
            continue;
        };
        if found.replace(value).is_some() {
            return Err("ward run: pass --settings once; ward merges it with its own hooks".to_owned());
        }
    }
    Ok((found, args))
}

/// A `--settings` value as Claude reads it: inline JSON when it starts with `{`, else a file.
fn read_settings(value: &str) -> Result<Value, String> {
    let fail = |e: String| format!("ward run: --settings {value}: {e}");
    let text = if value.trim_start().starts_with('{') { value.to_owned() } else { std::fs::read_to_string(value).map_err(|e| fail(e.to_string()))? };
    let settings: Value = serde_json::from_str(&text).map_err(|e| fail(format!("not valid JSON ({e})")))?;
    if !settings.is_object() {
        return Err(fail("not a JSON object".to_owned()));
    }
    Ok(settings)
}

/// Appends each `(event, group)` to `settings.hooks.<event>`, after the groups already there.
fn add_hooks(settings: &mut Value, ours: impl IntoIterator<Item = (&'static str, Value)>) -> Result<(), String> {
    let root = settings.as_object_mut().expect("checked by read_settings");
    let hooks = root.entry("hooks").or_insert_with(|| Value::Object(Map::new())).as_object_mut().ok_or("`hooks` is not an object")?;
    for (event, group) in ours {
        let groups = hooks.entry(event).or_insert_with(|| json!([])).as_array_mut().ok_or(format!("`hooks.{event}` is not a list"))?;
        groups.push(group);
    }
    Ok(())
}

/// A fresh `<parent>/ward-run-<pid>-<nanos>-<n>` path, not yet created.
pub fn unique_scratch_dir(parent: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    parent.join(format!("ward-run-{}-{nanos}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// A plan's scratch folder, made by [`EphemeralWorkspace::materialize`] and removed with all it
/// holds on drop. Links are removed, never followed, so their targets survive.
#[derive(Debug)]
pub struct EphemeralWorkspace {
    dir: PathBuf,
}

impl EphemeralWorkspace {
    /// Creates `plan.scratch_dir`, which must not exist yet, writes `plan.temp_files`, and makes
    /// each of `plan.temp_symlinks` whose target exists. A path outside the scratch folder, or any
    /// failure, removes what was made and returns why.
    pub fn materialize(plan: &RunPlan) -> Result<Self, String> {
        let dir = plan.scratch_dir.clone();
        let fail = |what: &Path, e: std::io::Error| format!("ward run: {}: {e}", what.display());
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| fail(parent, e))?;
        }
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => format!("ward run: {} already exists; ward uses a fresh folder for each run", dir.display()),
            _ => fail(&dir, e),
        })?;
        // From here on, drop removes the folder, also when a later step fails.
        let ws = Self { dir };
        for (path, text) in &plan.temp_files {
            ws.check_inside(path)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| fail(parent, e))?;
            }
            std::fs::write(path, text).map_err(|e| fail(path, e))?;
        }
        for (link, target) in &plan.temp_symlinks {
            ws.check_inside(link)?;
            let Ok(meta) = std::fs::metadata(target) else { continue };
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent).map_err(|e| fail(parent, e))?;
            }
            symlink(target, link, meta.is_dir()).map_err(|e| fail(link, e))?;
        }
        Ok(ws)
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    fn check_inside(&self, path: &Path) -> Result<(), String> {
        let inside = path.strip_prefix(&self.dir).is_ok_and(|rest| rest.components().all(|c| matches!(c, Component::Normal(_))) && rest.components().next().is_some());
        if inside { Ok(()) } else { Err(format!("ward run: {} is outside the run's folder {}", path.display(), self.dir.display())) }
    }
}

impl Drop for EphemeralWorkspace {
    fn drop(&mut self) {
        // `remove_dir_all` removes links themselves and does not descend into them.
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path, _dir: bool) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink(target: &Path, link: &Path, dir: bool) -> std::io::Result<()> {
    if dir { std::os::windows::fs::symlink_dir(target, link) } else { std::os::windows::fs::symlink_file(target, link) }
}

#[cfg(not(any(unix, windows)))]
fn symlink(_target: &Path, _link: &Path, _dir: bool) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "links are not supported on this platform"))
}

/// Makes the plan's workspace, runs its program with the terminal's stdin, stdout and stderr,
/// and returns its exit code (128 + the signal when a signal ended it). The workspace is removed
/// when the program ends, also when it fails to start. While the program runs, ward ignores the
/// terminal's Ctrl-C, Ctrl-\ and hangup, which the program gets too, so ward outlives it to
/// clean up.
pub fn execute(plan: &RunPlan) -> Result<i32, String> {
    let ws = EphemeralWorkspace::materialize(plan)?;
    let spawn = |program: &str| Command::new(program).args(&plan.args).envs(plan.env.iter().map(|(k, v)| (k, v))).spawn();
    let mut started = spawn(&plan.program);
    // npm installs a `.cmd` shim on Windows, which `Command` does not look for by itself.
    if cfg!(windows) && started.as_ref().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
        started = spawn(&format!("{}.cmd", plan.program));
    }
    let mut child = started.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("ward run: `{}` is not on PATH", plan.program),
        _ => format!("ward run: {}: {e}", plan.program),
    })?;
    let status = {
        let _quiet = interrupts::Ignored::new();
        child.wait().map_err(|e| format!("ward run: {}: {e}", plan.program))?
    };
    drop(ws);
    Ok(exit_code(status))
}

fn exit_code(status: ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return 128 + signal;
    }
    1
}

/// Ignores the terminal's interrupts in ward while the agent runs, and restores them after. Set
/// only after the agent starts: an ignored signal stays ignored across `exec`, and the agent must
/// still get its Ctrl-C.
mod interrupts {
    #[cfg(any(unix, windows))]
    mod imp {
        use std::ffi::c_int;

        const SIG_IGN: usize = 1;
        #[cfg(unix)]
        const SIGNALS: [c_int; 3] = [1, 2, 3]; // SIGHUP, SIGINT, SIGQUIT
        #[cfg(windows)]
        const SIGNALS: [c_int; 1] = [2]; // SIGINT

        unsafe extern "C" {
            fn signal(signum: c_int, handler: usize) -> usize;
        }

        pub struct Ignored([usize; SIGNALS.len()]);

        impl Ignored {
            pub fn new() -> Self {
                // SAFETY: `signal` with SIG_IGN installs no code; the previous handler is kept to
                // put back unchanged.
                Self(SIGNALS.map(|s| unsafe { signal(s, SIG_IGN) }))
            }
        }

        impl Drop for Ignored {
            fn drop(&mut self) {
                for (s, previous) in SIGNALS.iter().zip(self.0) {
                    // SAFETY: restores the handler `signal` returned for this signal.
                    unsafe { signal(*s, previous) };
                }
            }
        }
    }

    #[cfg(not(any(unix, windows)))]
    mod imp {
        pub struct Ignored;

        impl Ignored {
            pub fn new() -> Self {
                Self
            }
        }
    }

    pub use imp::Ignored;
}

/// The `.ward.toml` that `ward init` writes at a repo's root.
pub fn default_repo_policy_toml(repo_name: &str) -> String {
    let name: String = repo_name.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    format!(
        r#"# .ward.toml for {name}: how ward guards coding agents in this repo.
# Commit it so everyone who runs an agent here gets the same rules.

# guard: agents work freely; risky commands wait for you on the rail.
# strict: every command and file edit waits for you.
mode = "guard"

# Save the work tree before an agent changes it, so any step can be undone.
checkpoint = true

# Commits, pushes and resets on these branches always wait for you.
protected_branches = ["main", "master"]

# Rules for commands and paths. `*` inside a word matches any text; a trailing `*` matches
# further words. Wildcard allow rules cover everyday commands, never red-zone commands.
#
# allow_commands = ["make dist", "docker compose *"]
# deny_commands = ["terraform destroy *"]
# allow_paths = ["generated/**"]   # a repo file cannot open paths outside the repo
# deny_paths = ["secrets/**"]
"#
    )
}
