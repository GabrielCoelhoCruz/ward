//! Why a feed is empty or broken, in words for the panel, with the fix when the user has one.

/// What is wrong with a feed, and what the user can do about it. A reason with no fix (a
/// reconnect, a feed turned off on purpose) only shows as the feed's help text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub what: String,
    pub fix: Option<String>,
    /// The feed's state in a word or two, for a feed that waiting will not bring back
    /// (`password rejected`). `None`: the feed is offline and may come back.
    pub state: Option<&'static str>,
}

impl Problem {
    fn fixable(what: impl Into<String>, fix: &str) -> Self {
        Self { what: what.into(), fix: Some(fix.to_owned()), state: None }
    }
}

impl From<String> for Problem {
    fn from(what: String) -> Self {
        Self { what, fix: None, state: None }
    }
}

impl From<&str> for Problem {
    fn from(what: &str) -> Self {
        what.to_owned().into()
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.what)
    }
}

/// How a call to OpenCode's service failed before it got an answer the rail can use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unreachable {
    Refused,
    TimedOut,
    /// 401 or 403: the password in the service file is not the service's.
    Unauthorized,
    Status(u16),
}

const RESTART: &str = "Run opencode service restart";

/// `~/.local/state/opencode/service.json` is missing: the service never started.
pub fn opencode_no_service() -> Problem {
    Problem::fixable("OpenCode's background service is not running", "Run opencode service start, or open the OpenCode TUI (v2.4+)")
}

/// The service file is there but is not JSON or has no url.
pub fn opencode_bad_service_file() -> Problem {
    Problem::fixable("OpenCode's service file cannot be read", RESTART)
}

/// OpenCode's service file names a server off this Mac. The rail sends its password only over
/// loopback, so it does not connect. Only the host shows.
pub fn opencode_not_local(url: &str) -> Problem {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    Problem::fixable(format!("OpenCode's service at {host} is not on this Mac"), "Run OpenCode on this Mac, or start the rail with --feeds claude,t3,rex")
}

/// The service at `url` did not answer as it should. Only its host and port show: never a
/// user, password or path.
pub fn opencode_unreachable(url: &str, why: Unreachable) -> Problem {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split('/').next().unwrap_or_default();
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let how = match why {
        Unreachable::Refused => "refused the connection".to_owned(),
        Unreachable::TimedOut => "did not answer".to_owned(),
        Unreachable::Unauthorized => "rejected the rail's password".to_owned(),
        Unreachable::Status(code) => format!("answered HTTP {code}"),
    };
    let state = matches!(why, Unreachable::Unauthorized).then_some("password rejected");
    Problem { state, ..Problem::fixable(format!("OpenCode's service at {host} {how}"), RESTART) }
}

/// The Claude Code feed is on and there is no `claude` to run.
pub fn claude_missing() -> Problem {
    Problem::fixable("claude is not on PATH", "Install Claude Code, or start the rail with --feeds opencode,rex")
}

/// The Rex feed is on and there is no `rex` CLI.
pub fn rex_missing() -> Problem {
    Problem::fixable("Rex is not installed", "Install Rex (superlogical.com/rex), or start the rail with --feeds opencode,claude")
}

/// The T3 Code feed is on and there is no T3 Code (no `~/.t3/bin/t3`, no server file).
pub fn t3_missing() -> Problem {
    Problem::fixable("T3 Code is not installed", "Install T3 Code, or start the rail with --feeds opencode,claude,rex")
}

/// T3 Code is installed and its server does not answer: the app is closed.
pub fn t3_not_running() -> Problem {
    Problem::fixable("T3 Code is not running", "Open T3 Code")
}

/// T3 Code's server file names a host that is not this Mac. The rail sends its token only to a
/// server on this Mac, over loopback.
pub fn t3_not_local(host: &str) -> Problem {
    Problem::fixable(format!("T3 Code's server at {host} is not on this Mac"), "Run T3 Code on this Mac, or start the rail with --feeds opencode,claude,rex")
}

/// `t3 auth session issue` failed, so the rail has no token to read T3 Code with.
pub fn t3_no_token(why: &str) -> Problem {
    Problem::fixable(format!("T3 Code gave the rail no token: {why}"), "Update T3 Code (t3 update), then reopen it")
}
