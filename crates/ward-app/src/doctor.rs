//! `ward doctor`: what the rail can see on this Mac, tool by tool, and one fix line for
//! each gap. It reads files and opens loopback connections only; it never prints a token, a
//! password, or the contents of OpenCode's `service.json`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use crate::jump::App;
use crate::{claude_hook, feeds, login_item, rex_cli};

/// How a check came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// It works.
    Ok,
    /// The rail is missing something; the check's fix says what to run.
    Gap,
    /// Optional, or nothing to fix: a fact worth knowing.
    Note,
}

/// One line of the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub tool: &'static str,
    pub status: Status,
    pub what: String,
    pub fix: Option<String>,
}

impl Check {
    fn ok(tool: &'static str, what: impl Into<String>) -> Self {
        Self { tool, status: Status::Ok, what: what.into(), fix: None }
    }
    fn gap(tool: &'static str, what: impl Into<String>, fix: impl Into<String>) -> Self {
        Self { tool, status: Status::Gap, what: what.into(), fix: Some(fix.into()) }
    }
    fn note(tool: &'static str, what: impl Into<String>) -> Self {
        Self { tool, status: Status::Note, what: what.into(), fix: None }
    }
    fn note_fix(tool: &'static str, what: impl Into<String>, fix: impl Into<String>) -> Self {
        Self { tool, status: Status::Note, what: what.into(), fix: Some(fix.into()) }
    }
}

/// The report as the terminal shows it: one line per check, its fix indented under it.
pub fn render(checks: &[Check]) -> String {
    let mut out = String::new();
    for c in checks {
        let mark = match c.status {
            Status::Ok => "ok  ",
            Status::Gap => "FIX ",
            Status::Note => "--  ",
        };
        out.push_str(&format!("{mark} {:<13} {}\n", c.tool, c.what));
        if let Some(fix) = &c.fix {
            out.push_str(&format!("     {:<13} -> {fix}\n", ""));
        }
    }
    let gaps = checks.iter().filter(|c| c.status == Status::Gap).count();
    out.push_str(&match gaps {
        0 => "\nNothing to fix.\n".to_owned(),
        1 => "\n1 thing to fix.\n".to_owned(),
        n => format!("\n{n} things to fix.\n"),
    });
    out
}

/// `ward doctor`: runs every check and prints the report. Exits 1 when something needs a
/// fix. `doctor --alerts` prints only the notification permission, for [`notification_permission`].
pub fn run(args: &[&str]) {
    if args == ["--alerts"] {
        return println!("{:?}", read_permission());
    }
    let checks = all();
    print!("{}", render(&checks));
    if checks.iter().any(|c| c.status == Status::Gap) {
        std::process::exit(1);
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// This binary, with symlinks resolved, as `claude-hook install` writes it.
fn this_binary() -> Option<PathBuf> {
    std::env::current_exe().and_then(|p| p.canonicalize()).ok()
}

/// The `.app` folder this binary runs from, if any.
pub fn app_bundle(bin: &Path) -> Option<PathBuf> {
    let macos = bin.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app").then(|| app.to_path_buf())
}

/// How the user runs this binary in a fix line: `ward` when that name on PATH is this
/// binary, else its full path, quoted when it has a space (`Ward.app`).
fn command_name(bin: Option<&Path>) -> String {
    let on_path = feeds::find_on_path("ward").and_then(|p| p.canonicalize().ok());
    match bin {
        Some(bin) if on_path.as_deref() != Some(bin) => {
            let s = bin.to_string_lossy();
            if s.contains(' ') { format!("'{s}'") } else { s.into_owned() }
        }
        _ => "ward".to_owned(),
    }
}

fn all() -> Vec<Check> {
    let home = home();
    let bin = this_binary();
    let me = command_name(bin.as_deref());
    let mut checks = vec![this_rail(bin.as_deref())];
    checks.push(rail_running(&claude_hook::socket_path()));
    let opencode = feeds::find_on_path("opencode");
    let opencode_installed = opencode.is_some();
    checks.push(opencode_cli(opencode));
    checks.push(opencode_service(&home.join(".local/state/opencode/service.json"), opencode_installed, probe_opencode));
    let claude = feeds::find_on_path("claude");
    let claude_installed = claude.is_some();
    checks.push(claude_cli(claude));
    // `~/.claude` is where `claude-hook install` writes by default. A shell's own
    // CLAUDE_CONFIG_DIR (another account, or a host app's) gets a line too, but no fix to make.
    let want = bin.as_deref().map(claude_hook::hook_command);
    let default = home.join(".claude");
    let read = |dir: &Path| std::fs::read_to_string(dir.join("settings.json")).ok();
    checks.push(claude_hook_check(&default, read(&default).as_deref(), want.as_deref(), &me, claude_installed || default.is_dir()));
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|d| *d != default) {
        let mut check = claude_hook_check(&dir, read(&dir).as_deref(), want.as_deref(), &me, true);
        if check.status == Status::Gap {
            check.status = Status::Note;
            check.what = format!("this shell's CLAUDE_CONFIG_DIR: {}", check.what);
        }
        checks.push(check);
    }
    // Codex: `$CODEX_HOME`, else `~/.codex`, where `codex-hook install` writes by default.
    let codex_dir = ward_cli::commands::codex_home();
    let codex_in_use = feeds::find_on_path("codex").is_some() || codex_dir.is_dir();
    let codex_want = bin.as_deref().map(claude_hook::codex_hook_command);
    let hooks = std::fs::read_to_string(codex_dir.join("hooks.json")).ok();
    checks.push(codex_hook_check(&codex_dir, hooks.as_deref(), codex_want.as_deref(), &me, codex_in_use));
    checks.push(t3(&t3_home(&home), probe_tcp));
    checks.push(crate::capy_feed::doctor());
    checks.push(terminals(ghostty_version(&home), rex_cli::bin().is_some(), rex_running(), &other_terminals(&home)));
    checks.push(notifications(bin.as_deref().and_then(app_bundle).is_some(), bin.as_deref().and_then(notification_permission)));
    checks.push(login(&login_item::plist_path(&home), &me));
    checks
}

// ---------------------------------------------------------------- the rail itself

fn this_rail(bin: Option<&Path>) -> Check {
    let version = env!("CARGO_PKG_VERSION");
    match bin {
        Some(bin) => match app_bundle(bin) {
            Some(app) => Check::ok("ward", format!("{version}, from {}", app.display())),
            None => Check::note(
                "ward",
                format!("{version}, from {} (not an .app: alerts play a sound instead of a notification)", bin.display()),
            ),
        },
        None => Check::note("ward", format!("{version}, path unknown")),
    }
}

/// A rail listens on the hook socket. Connecting and closing is harmless: the rail reads no
/// line from an empty connection and passes it.
pub fn rail_running(socket: &Path) -> Check {
    if std::os::unix::net::UnixStream::connect(socket).is_ok() {
        Check::ok("rail", format!("running; it listens on {}", socket.display()))
    } else {
        Check::note_fix("rail", "not running", "open Ward.app, or run ward")
    }
}

// ---------------------------------------------------------------- OpenCode

fn opencode_cli(path: Option<PathBuf>) -> Check {
    match path {
        Some(p) => Check::ok("OpenCode", format!("CLI at {}", p.display())),
        None => Check::note_fix("OpenCode", "no opencode CLI on PATH (optional)", "install OpenCode 2.4+ to see its sessions"),
    }
}

/// How a request to the service ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Probe {
    Answered,
    Refused,
    Unauthorized,
    Other(String),
}

/// The service file says where the service is and its password. Only the host and port of its
/// URL ever reach the report. With no CLI (`installed`) and no state folder, OpenCode is not in
/// use: a note, not a fix.
pub fn opencode_service(file: &Path, installed: bool, probe: impl Fn(&str, &str) -> Probe) -> Check {
    let Ok(text) = std::fs::read_to_string(file) else {
        if !installed && !file.parent().is_some_and(Path::is_dir) {
            return Check::note("OpenCode", "not set up on this Mac (optional)");
        }
        return Check::gap("OpenCode", "background service not running (no service.json)", "opencode service start");
    };
    let Some((url, password)) = serde_json::from_str::<Value>(&text).ok().and_then(|v| {
        let url = v.get("url")?.as_str()?.trim_end_matches('/').to_owned();
        Some((url, v.get("password").and_then(Value::as_str).unwrap_or_default().to_owned()))
    }) else {
        return Check::gap("OpenCode", "service.json cannot be read", "opencode service restart");
    };
    let host = host_of(&url);
    match probe(&url, &password) {
        Probe::Answered => Check::ok("OpenCode", format!("service at {host} answers")),
        Probe::Refused => Check::gap("OpenCode", format!("service at {host} refused the connection"), "opencode service restart"),
        Probe::Unauthorized => Check::gap("OpenCode", format!("service at {host} rejected the password in service.json"), "opencode service restart"),
        Probe::Other(why) => Check::gap("OpenCode", format!("service at {host}: {why}"), "opencode service restart"),
    }
}

/// `host:port` of a URL, with any user and password dropped.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or_default();
    host.rsplit_once('@').map_or(host, |(_, h)| h)
}

fn probe_opencode(url: &str, password: &str) -> Probe {
    use base64::Engine;
    let auth = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}")));
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(3))).build().into();
    match agent.get(format!("{url}/api/session/active")).header("Authorization", &auth).call() {
        Ok(_) => Probe::Answered,
        Err(ureq::Error::StatusCode(401 | 403)) => Probe::Unauthorized,
        Err(ureq::Error::StatusCode(code)) => Probe::Other(format!("answered HTTP {code}")),
        Err(ureq::Error::ConnectionFailed) => Probe::Refused,
        Err(ureq::Error::Io(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => Probe::Refused,
        Err(ureq::Error::Timeout(_)) => Probe::Other("did not answer in 3 s".into()),
        // Never the error's own text: it could carry the URL.
        Err(_) => Probe::Other("the request failed".into()),
    }
}

// ---------------------------------------------------------------- Claude Code

fn claude_cli(path: Option<PathBuf>) -> Check {
    match path {
        Some(p) => Check::ok("Claude Code", format!("CLI at {}", p.display())),
        None => Check::note_fix("Claude Code", "no claude CLI on PATH (optional)", "install Claude Code to see its sessions"),
    }
}

/// Whether `settings` (the text of `config/settings.json`) holds the rail's `PreToolUse` and
/// `PermissionRequest` hooks, and whether both run this binary (`want`, its hook command).
/// `in_use`: Claude Code's CLI or this config folder exists; without either, missing hooks are a
/// note, not a fix.
pub fn claude_hook_check(config: &Path, settings: Option<&str>, want: Option<&str>, me: &str, in_use: bool) -> Check {
    let default = config == home().join(".claude");
    let hook = HookLine { label: "Claude hook", agent: "claude", file: config.join("settings.json"), tool: "Claude Code", missing: "rows show; answers stay in the terminal", done: "" };
    hook.check(default, config, settings, want, me, in_use)
}

/// Whether `hooks` (the text of Codex's `dir/hooks.json`) holds the rail's two hooks, and whether
/// both run `want`. `in_use`: the codex CLI or this folder exists. Installed hooks still need the
/// user's trust in Codex, which only Codex can check.
pub fn codex_hook_check(dir: &Path, hooks: Option<&str>, want: Option<&str>, me: &str, in_use: bool) -> Check {
    let codex_home = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from);
    let default = dir == home().join(".codex") || codex_home.as_deref() == Some(dir);
    let hook = HookLine { label: "Codex hook", agent: "codex", file: dir.join("hooks.json"), tool: "Codex", missing: "asks stay in Codex's own prompt", done: "; trust it once in Codex (/hooks)" };
    hook.check(default, dir, hooks, want, me, in_use)
}

/// One tool's hook line in the report.
struct HookLine {
    label: &'static str,
    /// The word after `hook` in the rail's command, and after `ward` in its install command.
    agent: &'static str,
    file: PathBuf,
    tool: &'static str,
    /// Why a missing hook matters.
    missing: &'static str,
    /// What the line adds once the hook is installed here.
    done: &'static str,
}

impl HookLine {
    /// `default`: `dir` is where `<agent>-hook install` writes with no `--config`. `want` is this
    /// binary's `PermissionRequest` command; its `PreToolUse` command adds `--pre-tool`.
    fn check(&self, default: bool, dir: &Path, text: Option<&str>, want: Option<&str>, me: &str, in_use: bool) -> Check {
        let flag = if default { String::new() } else { format!(" --config {}", dir.display()) };
        let install = format!("{me} {}-hook install{flag}", self.agent);
        let settings = text.and_then(|t| serde_json::from_str::<Value>(t).ok());
        let permission = Found::in_event(settings.as_ref(), "PermissionRequest", &format!(" hook {}", self.agent), want);
        let firewall = Found::in_event(settings.as_ref(), "PreToolUse", &format!(" hook {} --pre-tool", self.agent), want.map(|w| format!("{w} --pre-tool")).as_deref());
        let (label, file) = (self.label, &self.file);
        match (firewall, permission) {
            (Found::None, Found::None) if !in_use => Check::note(label, format!("{} is not set up on this Mac (optional)", self.tool)),
            (Found::None, Found::None) => Check::gap(label, format!("not installed in {} ({})", file.display(), self.missing), install),
            (Found::Here, Found::Here) => Check::ok(label, format!("PreToolUse + PermissionRequest installed in {}, runs this binary{}", file.display(), self.done)),
            (Found::Many(n), _) | (_, Found::Many(n)) => Check::gap(label, format!("{n} ward hooks for one event in {}", file.display()), format!("{me} {}-hook uninstall{flag}, then {install}", self.agent)),
            (Found::Other(one), _) | (_, Found::Other(one)) => Check::gap(label, format!("runs another binary: {one}"), format!("{install}  (points it here)")),
            (Found::None, Found::Here) => Check::gap(label, "PermissionRequest installed, PreToolUse firewall missing", install),
            (Found::Here, Found::None) => Check::gap(label, format!("PreToolUse installed, PermissionRequest missing ({})", self.missing), install),
        }
    }
}

/// What one hook event's list holds of the rail's hook.
enum Found {
    None,
    /// One, and it runs this binary.
    Here,
    /// One, running another binary: its command.
    Other(String),
    Many(usize),
}

impl Found {
    /// The rail's commands (a `ward` binary, ending in `suffix`) under `/hooks/<event>`.
    fn in_event(settings: Option<&Value>, event: &str, suffix: &str, want: Option<&str>) -> Found {
        let found: Vec<&str> = settings
            .and_then(|v| v.pointer(&format!("/hooks/{event}")))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|g| g.get("hooks").and_then(Value::as_array))
            .flatten()
            .filter_map(|h| h.get("command").and_then(Value::as_str))
            .filter(|c| c.contains("ward") && c.trim_end().ends_with(suffix))
            .collect();
        match found.as_slice() {
            [] => Found::None,
            [one] if Some(*one) == want => Found::Here,
            [one] => Found::Other((*one).to_owned()),
            many => Found::Many(many.len()),
        }
    }
}

// ---------------------------------------------------------------- T3 Code

fn t3_home(home: &Path) -> PathBuf {
    match std::env::var_os("T3CODE_HOME").filter(|v| !v.is_empty()) {
        Some(h) => PathBuf::from(h),
        None => home.join(".t3"),
    }
}

/// T3 Code is installed (its CLI or its server file) and its loopback server takes a connection.
/// The check issues no token.
pub fn t3(t3_home: &Path, connect: impl Fn(&str, u16) -> bool) -> Check {
    let runtime = std::fs::read_to_string(t3_home.join("userdata/server-runtime.json")).ok();
    if !t3_home.join("bin/t3").is_file() && runtime.is_none() {
        return Check::note_fix("T3 Code", "not installed (optional)", "install T3 Code to see its threads");
    }
    let Some(text) = runtime else { return Check::gap("T3 Code", "installed, server not running", "open T3 Code") };
    let origin = serde_json::from_str::<Value>(&text).ok().and_then(|v| v.get("origin").and_then(Value::as_str).map(str::to_owned));
    let Some(origin) = origin else { return Check::gap("T3 Code", "server file has no origin", "reopen T3 Code") };
    let Some((host, port)) = origin.strip_prefix("http://").and_then(|r| r.split('/').next()).and_then(|r| r.rsplit_once(':')).and_then(|(h, p)| Some((h.to_owned(), p.parse::<u16>().ok()?))) else {
        return Check::gap("T3 Code", format!("server at {origin} is not a local http address"), "run T3 Code on this Mac");
    };
    if !["127.0.0.1", "localhost", "[::1]"].contains(&host.as_str()) {
        return Check::gap("T3 Code", format!("server at {host} is not on this Mac; the rail sends its token only over loopback"), "run T3 Code on this Mac");
    }
    if connect(&host, port) {
        Check::ok("T3 Code", format!("server at {host}:{port} answers"))
    } else {
        Check::gap("T3 Code", format!("server at {host}:{port} does not answer"), "open T3 Code")
    }
}

fn probe_tcp(host: &str, port: u16) -> bool {
    use std::net::ToSocketAddrs;
    let host = host.trim_start_matches('[').trim_end_matches(']');
    (host, port).to_socket_addrs().ok().into_iter().flatten().any(|a| std::net::TcpStream::connect_timeout(&a, Duration::from_secs(2)).is_ok())
}

// ---------------------------------------------------------------- Ghostty and Rex

/// Ghostty's version from its Info.plist, in `/Applications` or `~/Applications`.
fn ghostty_version(home: &Path) -> Option<String> {
    [PathBuf::from("/Applications/Ghostty.app"), home.join("Applications/Ghostty.app")].iter().find_map(|app| {
        let plist = std::fs::read_to_string(app.join("Contents/Info.plist")).ok()?;
        let after = plist.split("<key>CFBundleShortVersionString</key>").nth(1)?;
        Some(after.split("<string>").nth(1)?.split("</string>").next()?.trim().to_owned())
    })
}

fn rex_running() -> bool {
    matches!(rex_cli::status(), rex_cli::Status::Up)
}

/// iTerm2 and Terminal.app, when installed.
fn other_terminals(home: &Path) -> Vec<App> {
    let found = |name: &str| [PathBuf::from("/Applications"), home.join("Applications")].iter().any(|d| d.join(name).is_dir());
    let mut apps = Vec::new();
    if found("iTerm.app") {
        apps.push(App::ITerm);
    }
    if Path::new("/System/Applications/Utilities/Terminal.app").is_dir() {
        apps.push(App::Terminal);
    }
    apps
}

/// A click on a row and a message to a Claude Code session need a terminal the rail can drive:
/// Ghostty 1.4+ or a Rex block for both; iTerm2 for both; Terminal.app for clicks only.
pub fn terminals(ghostty: Option<String>, rex_installed: bool, rex_up: bool, others: &[App]) -> Check {
    let rex = match (rex_installed, rex_up) {
        (true, true) => Some("Rex server running"),
        (true, false) => Some("Rex installed, server off"),
        _ => None,
    };
    let ghostty_ok = ghostty.as_deref().is_some_and(|v| version_at_least(v, (1, 4)));
    let what = match (&ghostty, rex) {
        (Some(v), Some(r)) => format!("Ghostty {v}, {r}"),
        (Some(v), None) => format!("Ghostty {v}"),
        (None, Some(r)) => r.to_owned(),
        (None, None) => "no Ghostty and no Rex".to_owned(),
    };
    if ghostty_ok || rex_up {
        Check::ok("terminals", format!("{what}: clicks jump, Claude Code prompts can be typed"))
    } else if others.contains(&App::ITerm) {
        Check::ok("terminals", format!("{what}, iTerm2: clicks jump, Claude Code prompts can be typed"))
    } else if others.contains(&App::Terminal) {
        Check::ok("terminals", format!("{what}, Terminal.app: clicks jump; typing a Claude Code prompt needs Ghostty 1.4+, iTerm2 or Rex"))
    } else if ghostty.is_some() {
        Check::gap("terminals", format!("{what}: Ghostty is older than 1.4"), "update Ghostty (ghostty.org)")
    } else if rex_installed {
        Check::gap("terminals", what, "start Rex, or install Ghostty 1.4+ (ghostty.org)")
    } else {
        Check::gap("terminals", format!("{what}: a click on a row opens nothing"), "install Ghostty 1.4+ (ghostty.org) or Rex (superlogical.com/rex)")
    }
}

fn version_at_least(v: &str, (major, minor): (u32, u32)) -> bool {
    let mut parts = v.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let have = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    have >= (major, minor)
}

// ---------------------------------------------------------------- notifications

/// The notification permission of the app that holds `bin`, without asking. Run through a
/// symlink such as `~/.local/bin/ward`, macOS does not see the app's bundle, so the
/// doctor asks a copy of itself started from its real path.
fn notification_permission(bin: &Path) -> Option<rune_notify::Permission> {
    use rune_notify::Permission as P;
    if rune_notify::available() {
        return read_permission();
    }
    app_bundle(bin)?;
    let out = std::process::Command::new(bin).args(["doctor", "--alerts"]).output().ok()?;
    match String::from_utf8_lossy(&out.stdout).trim() {
        "Some(Allowed)" => Some(P::Allowed),
        "Some(Provisional)" => Some(P::Provisional),
        "Some(NotDetermined)" => Some(P::NotDetermined),
        "Some(Denied)" => Some(P::Denied),
        _ => None,
    }
}

/// The permission as rune-notify reads it in this process. `None` outside an .app or when macOS
/// did not answer in 3 s.
fn read_permission() -> Option<rune_notify::Permission> {
    if !rune_notify::available() {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    rune_notify::permission(move |p| {
        let _ = tx.send(p);
    });
    rx.recv_timeout(Duration::from_secs(3)).ok()
}

pub fn notifications(bundled: bool, permission: Option<rune_notify::Permission>) -> Check {
    use rune_notify::Permission as P;
    if !bundled {
        return Check::note("alerts", "this binary is not inside Ward.app, so a new ask plays the Glass sound; the .app posts a notification");
    }
    match permission {
        Some(p) if p.is_allowed() => Check::ok("alerts", "notifications allowed"),
        Some(P::NotDetermined) => Check::note_fix("alerts", "not answered yet: macOS asks when Ward opens", "click Allow on the notification prompt"),
        Some(P::Denied) => Check::gap("alerts", "notifications are off for Ward", "System Settings > Notifications > Ward > Allow Notifications"),
        _ => Check::note("alerts", "macOS did not report the notification permission"),
    }
}

// ---------------------------------------------------------------- launch at login

fn login(plist: &Path, me: &str) -> Check {
    if plist.is_file() {
        Check::ok("login", format!("opens at login ({})", plist.display()))
    } else {
        Check::note_fix("login", "does not open at login", format!("{me} login-item on"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ward-doctor-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_opencode_check_never_prints_the_password_or_the_url_s_credentials() {
        let dir = scratch("oc");
        let file = dir.join("service.json");
        std::fs::write(&file, r#"{"url":"http://opencode:hunter2-pw@127.0.0.1:4096/","password":"hunter2-pw"}"#).unwrap();
        for probe in [Probe::Answered, Probe::Refused, Probe::Unauthorized, Probe::Other("x".into())] {
            let seen = std::sync::Mutex::new(None);
            let check = opencode_service(&file, true, |url, pw| {
                *seen.lock().unwrap() = Some((url.to_owned(), pw.to_owned()));
                match &probe {
                    Probe::Other(s) => Probe::Other(s.clone()),
                    Probe::Answered => Probe::Answered,
                    Probe::Refused => Probe::Refused,
                    Probe::Unauthorized => Probe::Unauthorized,
                }
            });
            let out = render(std::slice::from_ref(&check));
            assert!(!out.contains("hunter2"), "{out}");
            assert!(out.contains("127.0.0.1:4096"), "{out}");
            assert_eq!(seen.lock().unwrap().as_ref().map(|s| s.1.as_str()), Some("hunter2-pw"), "the probe gets the password");
            assert_eq!(check.status == Status::Ok, probe == Probe::Answered);
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_or_broken_service_file_says_how_to_start_the_service() {
        let dir = scratch("oc-missing");
        let missing = opencode_service(&dir.join("service.json"), true, |_, _| unreachable!("no probe without a file"));
        assert_eq!((missing.status, missing.fix.as_deref()), (Status::Gap, Some("opencode service start")));
        std::fs::write(dir.join("service.json"), "not json").unwrap();
        let broken = opencode_service(&dir.join("service.json"), true, |_, _| unreachable!("no probe without a url"));
        assert_eq!((broken.status, broken.fix.as_deref()), (Status::Gap, Some("opencode service restart")));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A settings file with these commands under `PreToolUse` and `PermissionRequest`.
    fn hooks(pre: &[&str], perm: &[&str]) -> String {
        let group = |cmds: &[&str]| serde_json::json!([{"matcher": "*", "hooks": cmds.iter().map(|c| serde_json::json!({"type": "command", "command": c})).collect::<Vec<_>>()}]);
        let mut events = serde_json::Map::new();
        if !pre.is_empty() {
            events.insert("PreToolUse".into(), group(pre));
        }
        if !perm.is_empty() {
            events.insert("PermissionRequest".into(), group(perm));
        }
        serde_json::json!({ "hooks": events }).to_string()
    }

    #[test]
    fn the_claude_hook_check_needs_both_the_firewall_and_the_permission_hook_from_this_binary() {
        let config = home().join(".claude");
        let want = claude_hook::hook_command(Path::new("/Applications/Ward.app/Contents/MacOS/ward"));
        let pre = format!("{want} --pre-tool");
        let check = |text: &str| claude_hook_check(&config, Some(text), Some(&want), "ward", true);

        let ok = check(&hooks(&[&pre], &[&want]));
        assert_eq!(ok.status, Status::Ok, "{ok:?}");
        assert!(ok.what.starts_with("PreToolUse + PermissionRequest installed in ") && ok.what.contains("settings.json") && ok.what.contains("runs this binary"), "{ok:?}");

        let no_firewall = check(&hooks(&[], &[&want]));
        assert_eq!((no_firewall.status, no_firewall.what.as_str(), no_firewall.fix.as_deref()), (Status::Gap, "PermissionRequest installed, PreToolUse firewall missing", Some("ward claude-hook install")));

        let no_permission = check(&hooks(&[&pre], &[]));
        assert_eq!((no_permission.status, no_permission.fix.as_deref()), (Status::Gap, Some("ward claude-hook install")));
        assert!(no_permission.what.contains("PermissionRequest missing"), "{no_permission:?}");

        for (pre_cmd, perm_cmd) in [("/tmp/x/ward hook claude --pre-tool", want.as_str()), (pre.as_str(), "/tmp/x/ward hook claude")] {
            let other = check(&hooks(&[pre_cmd], &[perm_cmd]));
            assert_eq!(other.status, Status::Gap);
            assert!(other.what.contains("/tmp/x/ward"), "names the binary it runs: {other:?}");
            assert_eq!(other.fix.as_deref(), Some("ward claude-hook install  (points it here)"));
        }

        let twice = check(&hooks(&[&pre, "/tmp/x/ward hook claude --pre-tool"], &[&want]));
        assert_eq!((twice.status, twice.fix.as_deref()), (Status::Gap, Some("ward claude-hook uninstall, then ward claude-hook install")));

        for text in ["{}", "not json", r#"{"hooks":{"PermissionRequest":[{"hooks":[{"command":"other-tool hook"}]}]}}"#] {
            let missing = check(text);
            assert_eq!((missing.status, missing.fix.as_deref()), (Status::Gap, Some("ward claude-hook install")), "{text:?}");
        }
        let missing = claude_hook_check(&config, None, Some(&want), "ward", true);
        assert_eq!((missing.status, missing.fix.as_deref()), (Status::Gap, Some("ward claude-hook install")));
    }

    #[test]
    fn a_tool_whose_cli_and_config_are_absent_is_a_note_not_a_fix() {
        let dir = scratch("unused");
        let unused = opencode_service(&dir.join("state/opencode/service.json"), false, |_, _| unreachable!());
        assert_eq!((unused.status, unused.fix.as_deref()), (Status::Note, None), "{unused:?}");
        let installed = opencode_service(&dir.join("state/opencode/service.json"), true, |_, _| unreachable!());
        assert_eq!(installed.status, Status::Gap, "the CLI is there, the service is not");
        std::fs::create_dir_all(dir.join("state/opencode")).unwrap();
        let used = opencode_service(&dir.join("state/opencode/service.json"), false, |_, _| unreachable!());
        assert_eq!(used.status, Status::Gap, "its state folder says it was used");

        let config = dir.join(".claude");
        let unused = claude_hook_check(&config, None, Some("a hook claude"), "ward", false);
        assert_eq!((unused.status, unused.fix.as_deref()), (Status::Note, None), "{unused:?}");
        let used = claude_hook_check(&config, None, Some("a hook claude"), "ward", true);
        assert_eq!(used.status, Status::Gap);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn terminal_app_or_iterm_lets_a_click_jump_without_ghostty_or_rex() {
        let terminal = terminals(None, false, false, &[App::Terminal]);
        assert_eq!(terminal.status, Status::Ok, "{terminal:?}");
        assert!(terminal.what.contains("Terminal.app"), "{terminal:?}");
        let iterm = terminals(None, false, false, &[App::ITerm, App::Terminal]);
        assert!(iterm.what.contains("iTerm2"), "{iterm:?}");
    }

    #[test]
    fn the_codex_hook_check_reads_both_hooks_in_hooks_json_and_says_to_trust_them_in_codex() {
        let dir = home().join(".codex");
        let want = claude_hook::codex_hook_command(Path::new("/Applications/Ward.app/Contents/MacOS/ward"));
        let pre = format!("{want} --pre-tool");
        let check = |text: &str| codex_hook_check(&dir, Some(text), Some(&want), "ward", true);

        let ok = check(&hooks(&[&pre], &[&want]));
        assert_eq!(ok.status, Status::Ok, "{ok:?}");
        assert!(ok.what.contains("PreToolUse + PermissionRequest") && ok.what.contains("hooks.json") && ok.what.contains("/hooks"), "where, and how Codex trusts it: {ok:?}");

        let no_firewall = check(&hooks(&[], &[&want]));
        assert_eq!((no_firewall.status, no_firewall.what.as_str(), no_firewall.fix.as_deref()), (Status::Gap, "PermissionRequest installed, PreToolUse firewall missing", Some("ward codex-hook install")));
        let no_permission = check(&hooks(&[&pre], &[]));
        assert_eq!((no_permission.status, no_permission.fix.as_deref()), (Status::Gap, Some("ward codex-hook install")));

        let other = check(&hooks(&["/tmp/x/ward hook codex --pre-tool"], &["/tmp/x/ward hook codex"]));
        assert_eq!((other.status, other.fix.as_deref()), (Status::Gap, Some("ward codex-hook install  (points it here)")));

        let claude_only = check(&hooks(&["/Applications/ward hook claude --pre-tool"], &["/Applications/ward hook claude"]));
        assert_eq!((claude_only.status, claude_only.fix.as_deref()), (Status::Gap, Some("ward codex-hook install")), "a Claude hook is not Codex's");
        let unused = codex_hook_check(&dir, None, Some(&want), "ward", false);
        assert_eq!((unused.status, unused.fix.as_deref()), (Status::Note, None), "no Codex on this Mac: {unused:?}");
        let elsewhere = codex_hook_check(Path::new("/tmp/codex-home"), None, Some(&want), "ward", true);
        assert_eq!(elsewhere.fix.as_deref(), Some("ward codex-hook install --config /tmp/codex-home"));
    }

    #[test]
    fn another_config_folder_puts_its_flag_in_the_fix() {
        let check = claude_hook_check(Path::new("/Users/x/.claude-work"), None, Some("a hook claude"), "ward", true);
        assert_eq!(check.fix.as_deref(), Some("ward claude-hook install --config /Users/x/.claude-work"));
    }

    #[test]
    fn t3_is_optional_when_absent_and_a_gap_when_installed_but_closed_or_remote() {
        let dir = scratch("t3");
        let none = t3(&dir, |_, _| unreachable!());
        assert_eq!(none.status, Status::Note);

        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::write(dir.join("bin/t3"), "").unwrap();
        let closed = t3(&dir, |_, _| unreachable!());
        assert_eq!((closed.status, closed.fix.as_deref()), (Status::Gap, Some("open T3 Code")));

        std::fs::create_dir_all(dir.join("userdata")).unwrap();
        let runtime = |origin: &str| std::fs::write(dir.join("userdata/server-runtime.json"), format!(r#"{{"origin":"{origin}"}}"#)).unwrap();
        runtime("http://127.0.0.1:3773");
        assert_eq!(t3(&dir, |h, p| (h, p) == ("127.0.0.1", 3773)).status, Status::Ok);
        assert_eq!(t3(&dir, |_, _| false).status, Status::Gap);
        runtime("http://10.0.0.5:3773");
        let remote = t3(&dir, |_, _| unreachable!("never dials a remote host"));
        assert_eq!(remote.status, Status::Gap);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_terminal_is_needed_for_jumps_and_ghostty_must_be_1_4() {
        assert_eq!(terminals(Some("1.4.0".into()), false, false, &[]).status, Status::Ok);
        assert_eq!(terminals(None, true, true, &[]).status, Status::Ok);
        assert_eq!(terminals(Some("1.3.9".into()), false, false, &[]).status, Status::Gap);
        assert_eq!(terminals(None, true, false, &[]).status, Status::Gap);
        let none = terminals(None, false, false, &[]);
        assert!(none.fix.unwrap().contains("Ghostty"));
    }

    #[test]
    fn alerts_report_the_sound_fallback_outside_the_app_and_the_permission_inside() {
        use rune_notify::Permission as P;
        assert_eq!(notifications(false, None).status, Status::Note);
        assert_eq!(notifications(true, Some(P::Allowed)).status, Status::Ok);
        assert_eq!(notifications(true, Some(P::Denied)).status, Status::Gap);
        assert_eq!(notifications(true, Some(P::NotDetermined)).status, Status::Note);
    }

    #[test]
    fn the_app_bundle_is_found_only_at_contents_macos() {
        assert_eq!(app_bundle(Path::new("/Applications/Ward.app/Contents/MacOS/ward")), Some(PathBuf::from("/Applications/Ward.app")));
        assert_eq!(app_bundle(Path::new("/repo/target/release/ward")), None);
    }

    #[test]
    fn the_report_counts_what_to_fix() {
        let out = render(&[Check::ok("a", "fine"), Check::gap("b", "broken", "do x")]);
        assert!(out.contains("FIX  b") && out.contains("-> do x") && out.ends_with("1 thing to fix.\n"), "{out}");
        assert!(render(&[Check::ok("a", "fine")]).ends_with("Nothing to fix.\n"));
    }
}
