//! The Capy feed, its sender, and `ward capy login|logout`. Off until the user stores an API key
//! with `ward capy login`. The feed polls `GET /threads` every 15 s over HTTPS to api.capy.ai
//! only, newest first and back to [`capy::WINDOW_MS`], reads a thread's last reply only when
//! Capy's ask has no text, and backs off on 429 and errors, but not while this Mac has no network.
//!
//! The key lives in the macOS login Keychain and, while the rail runs, in this process's memory.
//! It never goes in argv, a log, an error's text, a Debug print or a file.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, IsTerminal, Read};
use std::net::SocketAddr;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{ConnectionDetails, Connector, DefaultConnector, NextTimeout, Transport};
use ward_core::capy::{self, ApiError, ApiKey, Fetched, Message, Thread};
use ward_core::problem::Problem;
use ward_core::{Millis, Outgoing, Tool};

use crate::doctor::{Check, Status};
use crate::feeds::{ReplyError, Sink, apply_health, apply_off};

/// How often the feed reads Capy while it works.
const POLL: Duration = Duration::from_secs(15);
/// The longest wait after errors, and how often to look for a key while the feed is off.
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const OFF_POLL: Duration = Duration::from_secs(30);
const TIMEOUT: Duration = Duration::from_secs(10);
/// Thread pages read per poll at most, of [`PAGE_SIZE`] each. Capy lists the newest activity
/// first, so the feed stops at the first page that reaches past [`capy::WINDOW_MS`].
const MAX_PAGES: usize = 10;
const PAGE_SIZE: usize = 50;
/// Transcript pages read for one thread's last reply.
const MAX_MESSAGE_PAGES: usize = 10;
const MESSAGE_PAGE: usize = 100;

#[cfg(target_os = "macos")]
const KEYCHAIN_SERVICE: &str = "dev.ward";
#[cfg(target_os = "macos")]
const KEYCHAIN_ACCOUNT: &str = "capy-api-key";

/// The key the feed read from the Keychain, shared with the sender.
static KEY: Mutex<Option<ApiKey>> = Mutex::new(None);
/// Asks the rail replied to, which stay off the rail until the thread moves on.
static ANSWERED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Set by a send to make the feed poll now rather than at its next tick.
static POKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ---------------------------------------------------------------- the API

/// How a call failed. No variant holds the key.
#[derive(Debug, PartialEq, Eq)]
pub enum CallError {
    Unauthorized,
    RateLimited { retry_after_s: Option<u64> },
    /// Never left this Mac: the name lookup failed, or this Mac has no route to Capy.
    NoNetwork(String),
    /// Not reached: refused, reset, TLS, a timeout.
    Offline(String),
    /// Reached, and refused with this status and tag.
    Status(u16, String),
    /// Reached, and answered with a body the rail cannot read.
    Unreadable(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Unauthorized => f.write_str("Capy rejected the API key"),
            CallError::RateLimited { .. } => f.write_str("Capy asked the rail to slow down"),
            CallError::NoNetwork(why) | CallError::Offline(why) => write!(f, "Capy did not answer: {why}"),
            CallError::Status(code, tag) => write!(f, "Capy answered HTTP {code} {tag}"),
            CallError::Unreadable(why) => f.write_str(why),
        }
    }
}

/// Capy's API at `base`, called with `key`.
pub struct Api {
    base: String,
    key: ApiKey,
    agent: ureq::Agent,
}

impl Api {
    /// api.capy.ai, HTTPS only.
    pub fn live(key: ApiKey) -> Self {
        Self::at(capy::API, key, true)
    }

    fn at(base: &str, key: ApiKey, https_only: bool) -> Self {
        Self { base: base.trim_end_matches('/').to_owned(), key, agent: ureq::Agent::with_parts(config(https_only, TIMEOUT).build(), Connect { ureq: DefaultConnector::default(), may_have_route }, Lookup(DefaultResolver::default())) }
    }

    fn get(&self, path_and_query: &str) -> Result<String, CallError> {
        let resp = self.agent.get(format!("{}{path_and_query}", self.base)).header("Authorization", &self.key.bearer()).call();
        read(resp)
    }

    fn post(&self, path: &str, body: &serde_json::Value) -> Result<String, CallError> {
        let resp = self.agent.post(format!("{}{path}", self.base)).header("Authorization", &self.key.bearer()).content_type("application/json").send(body.to_string().as_str());
        read(resp)
    }
}

fn config(https_only: bool, timeout: Duration) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder().timeout_global(Some(timeout)).http_status_as_error(false).https_only(https_only)
}

/// Marks a call that failed before it left this Mac. It is set where the call fails, because
/// ureq reports a failed lookup as an I/O error whose kind stable Rust cannot match.
#[derive(Debug)]
struct NeverLeft(ureq::Error);

impl std::fmt::Display for NeverLeft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for NeverLeft {}

fn never_left(e: ureq::Error) -> ureq::Error {
    ureq::Error::Other(Box::new(NeverLeft(e)))
}

/// ureq's lookup, with a failed one marked [`NeverLeft`]. One that times out is not marked.
#[derive(Debug)]
struct Lookup<R>(R);

impl<R: Resolver> Resolver for Lookup<R> {
    fn resolve(&self, uri: &ureq::http::Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        self.0.resolve(uri, config, timeout).map_err(|e| match e {
            ureq::Error::Io(_) | ureq::Error::HostNotFound => never_left(e),
            e => e,
        })
    }
}

/// ureq's connect, with a failed one marked [`NeverLeft`] when this Mac has no route to any address.
/// ureq reports only the last address's failure, so its error cannot tell.
#[derive(Debug)]
struct Connect<C> {
    ureq: C,
    may_have_route: fn(&SocketAddr) -> bool,
}

impl<C: Connector<Out = Box<dyn Transport>>> Connector for Connect<C> {
    type Out = Box<dyn Transport>;

    fn connect(&self, details: &ConnectionDetails, chained: Option<()>) -> Result<Option<Self::Out>, ureq::Error> {
        self.ureq.connect(details, chained).map_err(|e| {
            // Behind a proxy that resolves names the list is empty, which says nothing; ureq
            // connects to the proxy itself through a call of its own to this connector.
            let gone = !details.addrs.is_empty() && !details.addrs.iter().any(self.may_have_route);
            if gone { never_left(e) } else { e }
        })
    }
}

/// Whether this Mac may have a route to `addr`; any doubt counts as one. A UDP connect looks the
/// route up and sends nothing.
fn may_have_route(addr: &SocketAddr) -> bool {
    use std::io::ErrorKind::{AddrNotAvailable, HostUnreachable, NetworkDown, NetworkUnreachable};
    let any = if addr.is_ipv4() { "0.0.0.0:0" } else { "[::]:0" };
    let Ok(socket) = std::net::UdpSocket::bind(any) else { return true };
    !socket.connect(addr).is_err_and(|e| matches!(e.kind(), NetworkUnreachable | HostUnreachable | NetworkDown | AddrNotAvailable))
}

/// A response's body, or why the call failed. A transport error's text holds the URL at most:
/// ureq never prints headers.
fn read(resp: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<String, CallError> {
    let mut resp = resp.map_err(|e| match e {
        ureq::Error::Other(e) if e.is::<NeverLeft>() => CallError::NoNetwork(e.to_string()),
        e => CallError::Offline(e.to_string()),
    })?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().read_to_string().unwrap_or_default();
    if (200..300).contains(&status) {
        return Ok(body);
    }
    Err(match (status, capy::error(&body)) {
        (401, _) | (_, ApiError::Unauthorized) => CallError::Unauthorized,
        (429, ApiError::RateLimited { retry_after_s }) => CallError::RateLimited { retry_after_s },
        (429, _) => CallError::RateLimited { retry_after_s: None },
        (_, ApiError::RateLimited { retry_after_s }) => CallError::RateLimited { retry_after_s },
        (code, ApiError::Other(tag)) => CallError::Status(code, tag),
    })
}

// ---------------------------------------------------------------- one poll

/// What the feed keeps between polls: each idle thread's transcript cursor and last reply, read
/// again only when the thread's activity changes, and project names.
#[derive(Default)]
pub struct Feed {
    tails: HashMap<String, Tail>,
    projects: BTreeMap<String, String>,
}

#[derive(Default)]
struct Tail {
    activity: Option<String>,
    cursor: Option<String>,
    reply: Option<Message>,
}

impl Feed {
    /// Reads every thread the key sees and each needed last reply.
    pub fn poll(&mut self, api: &Api, now: Millis) -> Result<Vec<Fetched>, CallError> {
        let threads = self.threads(api, now)?;
        if threads.iter().any(|t| t.project_id.as_ref().is_some_and(|p| !self.projects.contains_key(p))) {
            self.projects = capy::parse_projects(&api.get("/projects")?).map_err(CallError::Unreadable)?;
        }
        let mut out = Vec::with_capacity(threads.len());
        for t in threads {
            // A thread gone between the two calls, or an odd transcript, costs only its reply text.
            let reply = match capy::wants_reply(&t, now).then(|| self.reply(api, &t)) {
                Some(Err(e @ (CallError::Unauthorized | CallError::RateLimited { .. } | CallError::NoNetwork(_) | CallError::Offline(_)))) => return Err(e),
                Some(Ok(reply)) => reply,
                Some(Err(_)) | None => None,
            };
            out.push(Fetched { thread: t, reply });
        }
        let live: BTreeSet<&str> = out.iter().filter(|f| capy::wants_reply(&f.thread, now)).map(|f| f.thread.id.as_str()).collect();
        self.tails.retain(|id, _| live.contains(id.as_str()));
        Ok(out)
    }

    pub fn projects(&self) -> &BTreeMap<String, String> {
        &self.projects
    }

    /// `GET /threads` without a project lists every thread the key sees. The page's summary
    /// also calls the project "required"; if Capy refuses the call, list each project's.
    fn threads(&mut self, api: &Api, now: Millis) -> Result<Vec<Thread>, CallError> {
        match pages(api, "", now) {
            Err(CallError::Status(400 | 404, _)) => {
                self.projects = capy::parse_projects(&api.get("/projects")?).map_err(CallError::Unreadable)?;
                let mut all = Vec::new();
                for id in self.projects.keys() {
                    all.extend(pages(api, &format!("&projectId={}", encode(id)), now)?);
                }
                Ok(all)
            }
            other => other,
        }
    }

    /// The newest assistant reply of `t`, reading the transcript on from where the last read
    /// ended.
    fn reply(&mut self, api: &Api, t: &Thread) -> Result<Option<Message>, CallError> {
        let tail = self.tails.entry(t.id.clone()).or_default();
        if tail.activity.is_some() && tail.activity == t.last_activity_at {
            return Ok(tail.reply.clone());
        }
        for _ in 0..MAX_MESSAGE_PAGES {
            let after = tail.cursor.as_deref().map(|c| format!("&after={}", encode(c))).unwrap_or_default();
            let (messages, cursor) = capy::parse_messages(&api.get(&format!("/threads/{}/messages?limit={MESSAGE_PAGE}{after}", encode(&t.id)))?).map_err(CallError::Unreadable)?;
            if let Some(m) = capy::last_reply(&messages) {
                tail.reply = Some(m.clone());
            }
            let more = messages.len() >= MESSAGE_PAGE && cursor.is_some() && cursor != tail.cursor;
            if cursor.is_some() {
                tail.cursor = cursor;
            }
            if !more {
                break;
            }
        }
        tail.activity = t.last_activity_at.clone();
        Ok(tail.reply.clone())
    }
}

fn pages(api: &Api, filter: &str, now: Millis) -> Result<Vec<Thread>, CallError> {
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
        let at = cursor.as_deref().map(|c| format!("&cursor={}", encode(c))).unwrap_or_default();
        let (threads, next) = capy::parse_threads(&api.get(&format!("/threads?limit={PAGE_SIZE}{filter}{at}"))?).map_err(CallError::Unreadable)?;
        let past_window = threads.last().and_then(|t| t.last_activity_at.as_deref()).is_some_and(|at| capy::older_than_window(at, now));
        all.extend(threads);
        if past_window {
            break;
        }
        match next {
            Some(next) if Some(&next) != cursor.as_ref() => cursor = Some(next),
            _ => break,
        }
    }
    Ok(all)
}

/// Percent-encodes everything but letters, digits and `-_.~`.
fn encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

// ---------------------------------------------------------------- the feed thread

/// The feed: off with no key; else polls, and says when the key is rejected or Capy is out of
/// reach. It reads the Keychain again at least every [`OFF_POLL`], so a `ward capy logout` in
/// another process turns it off within 30 s and no call goes out after.
pub fn run(sink: Sink) {
    let mut feed = Feed::default();
    let mut pace = Pace::default();
    loop {
        let d = cycle(&mut feed, &mut pace, &sink, keychain::load, Api::live, std::time::Instant::now());
        if wait(d) {
            pace.due = None;
        }
    }
}

/// When the feed polls next, and how it backs off.
struct Pace {
    backoff: Duration,
    first: bool,
    due: Option<std::time::Instant>,
    /// When the last rate limit ends.
    limited_until: Option<std::time::Instant>,
}

impl Default for Pace {
    fn default() -> Self {
        Self { backoff: POLL, first: true, due: None, limited_until: None }
    }
}

/// The key to call with: the one `load` finds now. None once it is gone, which also drops the
/// copy in memory; the copy in memory when the Keychain cannot be read.
fn current_key(load: impl FnOnce() -> Result<Option<ApiKey>, String>) -> Option<ApiKey> {
    let mut cached = lock(&KEY);
    match load() {
        Ok(Some(key)) => {
            *cached = Some(key.clone());
            Some(key)
        }
        Ok(None) => {
            *cached = None;
            None
        }
        Err(_) => cached.clone(),
    }
}

/// One look: off with no key, else a poll when one is due. Returns how long to wait, never more
/// than [`OFF_POLL`] so the key is read again in time.
fn cycle(feed: &mut Feed, pace: &mut Pace, sink: &Sink, load: impl FnOnce() -> Result<Option<ApiKey>, String>, api_for: impl FnOnce(ApiKey) -> Api, now: std::time::Instant) -> Duration {
    let Some(key) = current_key(load) else {
        sink(Box::new(|b, _| apply_off(b, Tool::Capy, off())));
        pace.first = true;
        pace.due = None;
        return OFF_POLL;
    };
    // A send clears `due` to poll early, which never cuts a rate limit short.
    if let Some(due) = pace.due.max(pace.limited_until)
        && now < due
    {
        return (due - now).min(OFF_POLL);
    }
    let api = api_for(key);
    let wait_for = match feed.poll(&api, crate::feeds::now_ms()) {
        Ok(threads) => {
            pace.backoff = POLL;
            let live = !pace.first;
            pace.first = false;
            let projects = feed.projects().clone();
            let answered = {
                let mut answered = lock(&ANSWERED);
                // An ask the rail answered stays off while Capy still says it needs you.
                let now = crate::feeds::now_ms();
                let current: BTreeSet<String> = threads.iter().filter(|f| capy::needs_you(&f.thread, now)).map(capy::ask_id).collect();
                answered.retain(|id| current.contains(id));
                answered.clone()
            };
            sink(Box::new(move |b, now| {
                capy::apply(b, threads, &projects, &answered, live, now);
                apply_health(b, Tool::Capy, Ok(()), now);
            }));
            POLL
        }
        Err(CallError::RateLimited { retry_after_s }) => {
            pace.backoff = (pace.backoff * 2).min(MAX_BACKOFF);
            let wait_for = retry_after_s.map_or(pace.backoff, |s| Duration::from_secs(s).clamp(POLL, MAX_BACKOFF));
            pace.limited_until = Some(now + wait_for);
            wait_for
        }
        Err(e) => {
            if e == CallError::Unauthorized {
                // A new `ward capy login` stores another key; read it again next time.
                lock(&KEY).take();
            }
            let reason = problem(&e);
            sink(Box::new(move |b, now| apply_health(b, Tool::Capy, Err(reason), now)));
            if matches!(e, CallError::NoNetwork(_)) {
                // Capy never saw this call, so it earns no backoff: the feed is back within
                // [`POLL`] of the network.
                POLL
            } else {
                pace.backoff = (pace.backoff * 2).min(MAX_BACKOFF);
                pace.backoff
            }
        }
    };
    pace.due = Some(now + wait_for);
    wait_for.min(OFF_POLL)
}

/// Why the feed is off: no key yet. No fix line, since Capy is opt-in.
fn off() -> Problem {
    "Capy is off: run ward capy login to turn it on".into()
}

fn problem(e: &CallError) -> Problem {
    match e {
        CallError::Unauthorized => Problem { what: "Capy rejected the API key".into(), fix: Some("Run ward capy login with a new key from capy.ai/settings/api".into()), state: Some("key rejected") },
        other => other.to_string().into(),
    }
}

/// Sleeps `d`, or less when a send pokes the feed. True when poked.
fn wait(d: Duration) -> bool {
    let (flag, cv) = &POKE;
    let guard = lock(flag);
    let (mut guard, _) = cv.wait_timeout_while(guard, d, |poked| !*poked).unwrap_or_else(|p| p.into_inner());
    std::mem::replace(&mut *guard, false)
}

fn poke() {
    let (flag, cv) = &POKE;
    *lock(flag) = true;
    cv.notify_all();
}

// ---------------------------------------------------------------- the sender

/// Sends a typed reply to an idle thread, queued behind any work that started meanwhile.
pub fn send(out: &Outgoing) -> Result<(), ReplyError> {
    send_with(out, keychain::load, Api::live)
}

/// Sends with the key `load` finds now, so nothing goes out after `ward capy logout`.
fn send_with(out: &Outgoing, load: impl FnOnce() -> Result<Option<ApiKey>, String>, api_for: impl FnOnce(ApiKey) -> Api) -> Result<(), ReplyError> {
    let key = current_key(load).ok_or_else(|| ReplyError::Failed("no Capy key; run ward capy login".into()))?;
    send_to(&api_for(key), out, &client_key())
}

fn send_to(api: &Api, out: &Outgoing, client_key: &str) -> Result<(), ReplyError> {
    let call = capy::message(out, client_key).map_err(|refused| ReplyError::Failed(refused.to_string()))?;
    match api.post(&call.path, &call.body) {
        Ok(_) => {
            if let Outgoing::Answer { to, .. } = out {
                lock(&ANSWERED).insert(to.request().to_owned());
            }
            poke();
            Ok(())
        }
        Err(CallError::Status(404, _)) => Err(ReplyError::Failed("the thread is gone".into())),
        Err(e) => Err(ReplyError::Failed(e.to_string())),
    }
}

/// A key unique to this send, so a retried POST posts once.
fn client_key() -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!("ward-{}-{}-{}", std::process::id(), crate::feeds::now_ms(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

// ---------------------------------------------------------------- ward capy login|logout

/// `ward capy login|logout`.
pub fn cli(args: &[&str]) {
    let result = match args {
        ["login"] => login_from_stdin(),
        ["logout"] => logout(),
        _ => Err("usage: ward capy login|logout".into()),
    };
    match result {
        Ok(line) => println!("{line}"),
        Err(e) => {
            eprintln!("ward: {e}");
            std::process::exit(1);
        }
    }
}

fn login_from_stdin() -> Result<String, String> {
    let stdin = std::io::stdin();
    let typed = if stdin.is_terminal() {
        eprint!("Paste your Capy API key (capy.ai/settings/api); it will not show: ");
        let _echo = NoEcho::new();
        let mut line = String::new();
        stdin.lock().read_line(&mut line).map_err(|e| format!("cannot read the key: {e}"))?;
        eprintln!();
        line
    } else {
        let mut all = String::new();
        stdin.lock().take(4096).read_to_string(&mut all).map_err(|e| format!("cannot read the key: {e}"))?;
        all
    };
    login(&typed, |key| Api::live(key.clone()), keychain::store)
}

/// Checks the key with a read call (`GET /projects`) and stores it only if Capy takes it.
fn login(typed: &str, api: impl FnOnce(&ApiKey) -> Api, store: impl FnOnce(&ApiKey) -> Result<(), String>) -> Result<String, String> {
    let key = ApiKey::parse(typed).map_err(|e| e.to_string())?;
    let projects = match api(&key).get("/projects") {
        Ok(body) => capy::parse_projects(&body)?,
        Err(CallError::Unauthorized) => return Err("Capy rejected this key. Nothing was stored.".into()),
        Err(e) => return Err(format!("{e}. Nothing was stored.")),
    };
    store(&key)?;
    let n = projects.len();
    Ok(format!("Capy key stored in your login Keychain ({n} project{} visible). The rail shows Capy threads that need you within 30 s.", if n == 1 { "" } else { "s" }))
}

fn logout() -> Result<String, String> {
    keychain::delete()?;
    Ok("Capy key removed from your login Keychain. The rail turns Capy off within 30 s.".into())
}

/// Turns terminal echo off while it lives, through `stty` on the terminal: no secret is in its
/// arguments.
struct NoEcho;

impl NoEcho {
    fn new() -> Self {
        let _ = std::process::Command::new("stty").arg("-echo").stdin(std::process::Stdio::inherit()).status();
        NoEcho
    }
}

impl Drop for NoEcho {
    fn drop(&mut self) {
        let _ = std::process::Command::new("stty").arg("echo").stdin(std::process::Stdio::inherit()).status();
    }
}

// ---------------------------------------------------------------- `ward doctor`

/// What `ward doctor` reports for Capy: off, the key rejected or unreachable, or live with the
/// count of threads it sees and of those that need you.
pub fn doctor() -> Check {
    doctor_with(keychain::load(), |key| {
        let now = crate::feeds::now_ms();
        let threads = Feed::default().threads(&Api::live(key), now)?;
        Ok((threads.len(), threads.iter().filter(|t| capy::needs_you(t, now)).count()))
    })
}

fn doctor_with(key: Result<Option<ApiKey>, String>, probe: impl FnOnce(ApiKey) -> Result<(usize, usize), CallError>) -> Check {
    let check = |status, what: String, fix: Option<&str>| Check { tool: "Capy", status, what, fix: fix.map(str::to_owned) };
    match key {
        Err(e) => check(Status::Gap, format!("cannot read the Keychain: {e}"), Some("run ward capy login again")),
        Ok(None) => check(Status::Note, "off (optional)".into(), Some("run ward capy login to see Capy threads")),
        Ok(Some(key)) => match probe(key) {
            Ok((seen, need)) => check(Status::Ok, format!("live, {seen} threads seen, {need} need you"), None),
            Err(CallError::Unauthorized) => check(Status::Gap, "key rejected".into(), Some("run ward capy login with a new key from capy.ai/settings/api")),
            Err(e) => check(Status::Gap, e.to_string(), Some("check your connection; the rail retries on its own")),
        },
    }
}

// ---------------------------------------------------------------- the Keychain

mod keychain {
    #[cfg(target_os = "macos")]
    use super::{KEYCHAIN_ACCOUNT, KEYCHAIN_SERVICE};
    use ward_core::capy::ApiKey;

    #[cfg(target_os = "macos")]
    const NOT_FOUND: i32 = -25300; // errSecItemNotFound

    #[cfg(target_os = "macos")]
    pub fn load() -> Result<Option<ApiKey>, String> {
        match security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
            Ok(bytes) => Ok(String::from_utf8(bytes).ok().and_then(|s| ApiKey::parse(&s).ok())),
            Err(e) if e.code() == NOT_FOUND => Ok(None),
            Err(e) => Err(format!("Keychain error {}", e.code())),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn store(key: &ApiKey) -> Result<(), String> {
        security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, key.expose().as_bytes()).map_err(|e| format!("cannot store the key in the Keychain (error {})", e.code()))
    }

    #[cfg(target_os = "macos")]
    pub fn delete() -> Result<(), String> {
        match security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == NOT_FOUND => Ok(()),
            Err(e) => Err(format!("cannot remove the key from the Keychain (error {})", e.code())),
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn load() -> Result<Option<ApiKey>, String> {
        Ok(None)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn store(_: &ApiKey) -> Result<(), String> {
        Err("the Capy key needs the macOS Keychain".into())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn delete() -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{ErrorKind, Write};
    use std::sync::Arc;
    use ward_core::{Answer, Reply, Route, Shape};

    /// 2026-12-14T10:10:00Z, a few minutes after the fixtures' last activity.
    const NOW: Millis = 1_797_243_000_000;

    const SECRET: &str = "capy_t3stsecretkey42";
    const PAGE1: &str = include_str!("../../ward-core/tests/fixtures/capy-threads-page1.json");
    const PAGE2: &str = include_str!("../../ward-core/tests/fixtures/capy-threads-page2.json");
    const MESSAGES: &str = include_str!("../../ward-core/tests/fixtures/capy-messages.json");
    const PROJECTS: &str = include_str!("../../ward-core/tests/fixtures/capy-projects.json");
    const ADMIT: &str = include_str!("../../ward-core/tests/fixtures/capy-admit.json");

    /// An HTTP server on loopback that answers each request with the first route whose path
    /// prefix matches, and records every request it read.
    fn mock(routes: Vec<(&'static str, u16, &'static str)>) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(mut conn) = conn else { break };
                conn.set_read_timeout(Some(Duration::from_secs(2))).ok();
                let mut req = Vec::new();
                let mut buf = [0u8; 8192];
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
                let text = String::from_utf8_lossy(&req).into_owned();
                let target = text.split_whitespace().nth(1).unwrap_or_default().trim_start_matches("/api/v1").to_owned();
                let (status, body) = routes.iter().find(|(p, ..)| target.starts_with(p)).map_or((404, r#"{"_tag":"capy/NotFound"}"#), |(_, s, b)| (*s, *b));
                lock(&log).push(text);
                let _ = write!(conn, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            }
        });
        (url, seen)
    }

    fn api(url: &str) -> Api {
        wired(url, DefaultResolver::default(), DefaultConnector::default(), may_have_route)
    }

    /// The feed's API with a lookup, a connect and a route table of the test's, and no proxy from
    /// the environment.
    fn wired(url: &str, lookup: impl Resolver, connect: impl Connector<Out = Box<dyn Transport>>, may_have_route: fn(&SocketAddr) -> bool) -> Api {
        with_config(url, config(false, TIMEOUT).proxy(None).build(), lookup, connect, may_have_route)
    }

    fn with_config(url: &str, config: ureq::config::Config, lookup: impl Resolver, connect: impl Connector<Out = Box<dyn Transport>>, may_have_route: fn(&SocketAddr) -> bool) -> Api {
        Api { base: url.into(), key: ApiKey::parse(SECRET).unwrap(), agent: ureq::Agent::with_parts(config, Connect { ureq: connect, may_have_route }, Lookup(lookup)) }
    }

    /// A lookup that gives these addresses, or fails, and asks no name server.
    #[derive(Debug)]
    enum Names {
        Are(&'static [&'static str]),
        Fail(fn() -> ureq::Error),
    }

    impl Resolver for Names {
        fn resolve(&self, _: &ureq::http::Uri, _: &ureq::config::Config, _: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
            match self {
                Names::Are(addrs) => {
                    let mut out = self.empty();
                    addrs.iter().for_each(|a| out.push(a.parse().unwrap()));
                    Ok(out)
                }
                Names::Fail(e) => Err(e()),
            }
        }
    }

    /// A connect that fails with this kind and opens no socket.
    #[derive(Debug)]
    struct ConnectFails(ErrorKind);

    impl Connector for ConnectFails {
        type Out = Box<dyn Transport>;

        fn connect(&self, _: &ConnectionDetails, _: Option<()>) -> Result<Option<Self::Out>, ureq::Error> {
            Err(ureq::Error::Io(self.0.into()))
        }
    }

    const CAPY: &str = "http://capy.test/api/v1";

    fn no_lookup() -> Api {
        wired(CAPY, Names::Fail(|| ureq::Error::Io(std::io::Error::other("failed to lookup address information"))), DefaultConnector::default(), |_| true)
    }

    /// A connect to `addrs` that ends in "no route", with the routes `may_have_route` tells.
    fn unreachable_at(addrs: &'static [&'static str], may_have_route: fn(&SocketAddr) -> bool) -> Api {
        wired(CAPY, Names::Are(addrs), ConnectFails(ErrorKind::HostUnreachable), may_have_route)
    }

    fn no_route() -> Api {
        unreachable_at(&["192.0.2.1:80", "[2001:db8::1]:80"], |_| false)
    }

    #[test]
    fn login_refuses_a_key_capy_rejects_and_stores_nothing() {
        let (url, seen) = mock(vec![("/projects", 401, r#"{"_tag":"capy/Unauthorized"}"#)]);
        let mut stored = false;
        let err = login(SECRET, |_| api(&url), |_| {
            stored = true;
            Ok(())
        })
        .unwrap_err();
        assert!(!stored, "a rejected key never reaches the Keychain");
        assert_eq!(err, "Capy rejected this key. Nothing was stored.");
        assert!(!err.contains(SECRET));
        let req = lock(&seen).join("\n");
        assert!(req.starts_with("GET /api/v1/projects "), "a read call checks it: {req}");
    }

    #[test]
    fn login_stores_a_key_capy_takes() {
        let (url, seen) = mock(vec![("/projects", 200, PROJECTS)]);
        let mut stored = None;
        let said = login(&format!("{SECRET}\n"), |_| api(&url), |k| {
            stored = Some(k.clone());
            Ok(())
        })
        .unwrap();
        assert_eq!(stored.as_ref().map(ApiKey::expose), Some(SECRET));
        assert!(said.contains("1 project visible"), "{said}");
        assert!(lock(&seen)[0].contains(&format!("authorization: Bearer {SECRET}")) || lock(&seen)[0].contains(&format!("Authorization: Bearer {SECRET}")), "sent as a bearer header");
    }

    #[test]
    fn login_refuses_what_is_not_a_capy_key_without_a_call() {
        let mut called = false;
        let err = login("sk-ant-abc", |k| {
            called = true;
            api(&format!("http://127.0.0.1:1/{}", k.expose()))
        }, |_| Ok(()))
        .unwrap_err();
        assert!(!called && err.contains("not a Capy API key"), "{err}");
    }

    #[test]
    fn a_poll_reads_every_page_and_no_transcript_when_capy_says_what_it_asks() {
        // The first page's cursor leads to the second.
        let (url, seen) = mock(vec![
            ("/threads?limit=50&cursor=", 200, PAGE2),
            ("/threads?limit=50", 200, PAGE1),
            ("/projects", 200, PROJECTS),
            ("/threads/jam_01idleunread/messages", 200, MESSAGES),
        ]);
        let mut feed = Feed::default();
        let threads = feed.poll(&api(&url), NOW).unwrap();
        assert_eq!(threads.len(), 8);
        let idle = threads.iter().find(|f| f.thread.id == "jam_01idleunread").unwrap();
        assert_eq!(idle.reply, None, "Capy's ask carries the text: no transcript read");
        let paths: Vec<String> = lock(&seen).iter().map(|r| r.split_whitespace().nth(1).unwrap_or_default().to_owned()).collect();
        assert_eq!(paths.iter().filter(|p| p.contains("/messages")).count(), 0, "{paths:?}");
        assert!(paths.iter().any(|p| p.contains("cursor=1765706400000%3Ajam_05archived")), "{paths:?}");
        assert_eq!(feed.projects().get("project_ward").map(String::as_str), Some("ward"));

    }

    /// Page 1 with Capy's ask carrying no text, so the rail falls back to the last reply.
    fn page1_no_ask_text() -> &'static str {
        let page = PAGE1.replace(r#""text": "Should I also bump the timeout?","#, r#""text": null,"#);
        assert_ne!(page, PAGE1);
        Box::leak(page.into_boxed_str())
    }

    #[test]
    fn an_ask_with_no_text_shows_the_last_reply_read_once() {
        let (url, seen) = mock(vec![
            ("/threads?limit=50&cursor=", 200, PAGE2),
            ("/threads?limit=50", 200, page1_no_ask_text()),
            ("/projects", 200, PROJECTS),
            ("/threads/jam_01idleunread/messages", 200, MESSAGES),
        ]);
        let mut feed = Feed::default();
        let threads = feed.poll(&api(&url), NOW).unwrap();
        let idle = threads.iter().find(|f| f.thread.id == "jam_01idleunread").unwrap();
        assert_eq!(idle.reply.as_ref().map(|m| m.id.as_str()), Some("evt_0000000000003"));
        // Nothing changed: the transcript is not read again.
        feed.poll(&api(&url), NOW).unwrap();
        assert_eq!(lock(&seen).iter().filter(|r| r.contains("/messages")).count(), 1);
    }

    #[test]
    fn a_transcript_that_fails_costs_only_that_rows_reply_text() {
        let (url, _) = mock(vec![
            ("/threads?limit=50&cursor=", 200, PAGE2),
            ("/threads?limit=50", 200, page1_no_ask_text()),
            ("/projects", 200, PROJECTS),
            ("/threads/jam_01idleunread/messages", 404, r#"{"_tag":"capy/ThreadNotFound","threadId":"jam_01idleunread"}"#),
        ]);
        let threads = Feed::default().poll(&api(&url), NOW).expect("the poll still works");
        assert_eq!(threads.iter().find(|f| f.thread.id == "jam_01idleunread").map(|f| f.reply.is_none()), Some(true));
        let (url, _) = mock(vec![("/threads", 200, "<html>")]);
        assert!(matches!(Feed::default().poll(&api(&url), NOW), Err(CallError::Unreadable(_))));
    }

    #[test]
    fn a_rejected_key_and_a_rate_limit_read_as_the_feed_acts_on_them() {
        let (url, _) = mock(vec![("/threads", 401, r#"{"_tag":"capy/Unauthorized"}"#)]);
        assert_eq!(Feed::default().poll(&api(&url), NOW).unwrap_err(), CallError::Unauthorized);
        let (url, _) = mock(vec![("/threads", 429, r#"{"_tag":"capy/RateLimited","retryAfterSeconds":45}"#)]);
        assert_eq!(Feed::default().poll(&api(&url), NOW).unwrap_err(), CallError::RateLimited { retry_after_s: Some(45) });
        assert_eq!(problem(&CallError::Unauthorized).fix.as_deref(), Some("Run ward capy login with a new key from capy.ai/settings/api"));
    }

    #[test]
    fn a_typed_reply_posts_a_queued_message() {
        let _one = lock(&KEY_TESTS); // another test's poll would prune ANSWERED
        let (url, seen) = mock(vec![("/threads/jam_01idleunread/message", 200, ADMIT)]);
        let to = Reply { route: Route::Capy { thread: "jam_01idleunread".into(), ask: "evt_x".into() }, shape: Shape::Question { question: String::new(), field: String::new(), choices: vec![], custom: true } };
        let out = Outgoing::Answer { to, answer: Answer::Text("Yes, bump it.".into()) };
        assert_eq!(send_to(&api(&url), &out, "ward-k1"), Ok(()));
        let req = lock(&seen)[0].clone();
        assert!(req.starts_with("POST /api/v1/threads/jam_01idleunread/message "), "{req}");
        let body: serde_json::Value = serde_json::from_str(req.split("\r\n\r\n").nth(1).unwrap_or_default()).unwrap();
        assert_eq!(body, serde_json::json!({ "text": "Yes, bump it.", "delivery": "queue", "clientKey": "ward-k1" }));
        assert!(lock(&ANSWERED).contains("evt_x"), "the ask stays off until the thread moves on");
    }

    /// Tests that read or write the key the feed keeps in memory.
    static KEY_TESTS: Mutex<()> = Mutex::new(());

    fn board_sink() -> (Sink, Arc<Mutex<ward_core::Board>>) {
        let board = Arc::new(Mutex::new(ward_core::Board::default()));
        let b = board.clone();
        (Arc::new(move |change| change(&mut lock(&b), NOW)), board)
    }

    #[test]
    fn a_logout_in_another_process_stops_the_running_feed_within_30_s() {
        let _one = lock(&KEY_TESTS);
        let (url, seen) = mock(vec![("/threads?limit=50&cursor=", 200, PAGE2), ("/threads?limit=50", 200, PAGE1), ("/projects", 200, PROJECTS)]);
        let (sink, board) = board_sink();
        let (mut feed, mut pace) = (Feed::default(), Pace::default());
        let key = || Ok(Some(ApiKey::parse(SECRET).unwrap()));
        let t0 = std::time::Instant::now();
        assert_eq!(cycle(&mut feed, &mut pace, &sink, key, |_| api(&url), t0), POLL);
        let polled = lock(&seen).len();
        assert!(polled > 0, "logged in: the feed reads Capy");
        // A Keychain that cannot be read keeps the key the feed had.
        cycle(&mut feed, &mut pace, &sink, || Err("locked".into()), |_| api(&url), t0 + POLL);
        let polled = lock(&seen).len();
        // `ward capy logout` ran elsewhere: the next look, at most 30 s on even in a long backoff,
        // turns Capy off and sends nothing.
        pace.due = Some(t0 + MAX_BACKOFF);
        assert_eq!(cycle(&mut feed, &mut pace, &sink, key, |_| unreachable!("not due"), t0 + POLL * 2), OFF_POLL, "a long wait is cut to 30 s");
        assert_eq!(cycle(&mut feed, &mut pace, &sink, || Ok(None), |_| api(&url), t0 + POLL * 2 + OFF_POLL), OFF_POLL);
        assert_eq!(lock(&seen).len(), polled, "no call after the key is gone");
        assert!(matches!(lock(&board).health(Tool::Capy), ward_core::Health::Off { .. }), "Capy shows off");
        assert!(lock(&KEY).is_none(), "the copy in memory is gone");
        // A failing Keychain read now has no key to fall back on.
        cycle(&mut feed, &mut pace, &sink, || Err("locked".into()), |_| api(&url), t0 + POLL * 4);
        assert_eq!(lock(&seen).len(), polled);
    }

    /// The feed as `run` drives it, on a clock the test sets. `at` is in seconds.
    struct Clock {
        feed: Feed,
        pace: Pace,
        sink: Sink,
        board: Arc<Mutex<ward_core::Board>>,
        t0: std::time::Instant,
    }

    impl Clock {
        fn new() -> Self {
            let (sink, board) = board_sink();
            Self { feed: Feed::default(), pace: Pace::default(), sink, board, t0: std::time::Instant::now() }
        }

        /// One look at `at`. True when it called `api`.
        fn look(&mut self, at: u64, api: Api) -> bool {
            let (mut called, mut key_read) = (false, false);
            let key = || {
                key_read = true;
                Ok(Some(ApiKey::parse(SECRET).unwrap()))
            };
            let next = cycle(&mut self.feed, &mut self.pace, &self.sink, key, |_| {
                called = true;
                api
            }, self.t0 + Duration::from_secs(at));
            assert!(key_read && next <= OFF_POLL, "a logout is seen within 30 s, whatever failed");
            called
        }

        /// Calls `api` at `at`, and gives the seconds until the next call is due.
        fn wait_after(&mut self, at: u64, api: Api) -> u64 {
            assert!(self.look(at, api), "a call is due at {at} s");
            (self.pace.due.unwrap() - self.t0).as_secs() - at
        }

        fn live(&self) -> bool {
            matches!(lock(&self.board).health(Tool::Capy), ward_core::Health::Live { .. })
        }
    }

    fn capy_up() -> (String, Arc<Mutex<Vec<String>>>) {
        mock(vec![("/threads?limit=50&cursor=", 200, PAGE2), ("/threads?limit=50", 200, PAGE1), ("/projects", 200, PROJECTS)])
    }

    #[test]
    fn the_feed_is_back_15_s_after_a_long_loss_of_network() {
        let _one = lock(&KEY_TESTS);
        for (what, away) in [("no lookup", no_lookup as fn() -> Api), ("no route", no_route)] {
            let (url, seen) = capy_up();
            let mut clock = Clock::new();
            assert_eq!(clock.wait_after(0, api(&url)), 15);
            // Ten minutes with no network: one try every 15 s, and Capy shows as down.
            for at in (15..=600).step_by(15) {
                assert_eq!(clock.wait_after(at, away()), 15, "{what} at {at} s");
                assert!(!clock.live());
            }
            let before = lock(&seen).len();
            assert!(!clock.look(614, api(&url)), "never more than one poll per 15 s");
            assert_eq!(lock(&seen).len(), before);
            assert!(clock.look(615, api(&url)));
            assert!(lock(&seen).len() > before && clock.live(), "the first try after the network returns reads Capy");
        }
    }

    #[test]
    fn a_loss_of_network_neither_grows_nor_resets_the_wait_a_sick_capy_earned() {
        let _one = lock(&KEY_TESTS);
        let (sick, _) = mock(vec![("/threads", 503, "{}")]);
        let mut clock = Clock::new();
        assert_eq!(clock.wait_after(0, api(&sick)), 30);
        assert_eq!(clock.wait_after(30, api(&sick)), 60);
        assert_eq!(clock.wait_after(90, no_lookup()), 15);
        assert_eq!(clock.wait_after(105, api(&sick)), 120);
    }

    #[test]
    fn every_other_failure_still_doubles_the_wait() {
        let _one = lock(&KEY_TESTS);
        let hang_up = |answer: &'static [u8], hold: Duration| {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let host = listener.local_addr().unwrap().to_string();
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    let Ok(mut conn) = conn else { break };
                    let _ = conn.write_all(answer);
                    std::thread::sleep(hold);
                }
            });
            host
        };
        let status = |code, body| api(&mock(vec![("/threads", code, body)]).0);
        let plain = hang_up(b"HTTP/1.1 200 OK\r\n\r\n", Duration::ZERO);
        let closed = hang_up(b"", Duration::ZERO);
        let silent = hang_up(b"", Duration::from_secs(5));
        type Failing = Box<dyn Fn() -> Api>;
        let cases: Vec<(&str, Failing)> = vec![
            ("refused", Box::new(|| api("http://127.0.0.1:1/api/v1"))),
            ("refused by a proxy", Box::new(|| {
                let proxy = ureq::Proxy::new("http://127.0.0.1:1").unwrap();
                with_config(CAPY, config(false, TIMEOUT).proxy(Some(proxy)).build(), Names::Are(&["127.0.0.1:1"]), DefaultConnector::default(), may_have_route)
            })),
            ("a lookup that times out", Box::new(|| wired(CAPY, Names::Fail(|| ureq::Error::Timeout(ureq::Timeout::Resolve)), DefaultConnector::default(), |_| false))),
            ("closed with no answer", Box::new(move || api(&format!("http://{closed}/api/v1")))),
            ("not TLS", Box::new(move || api(&format!("https://{plain}/api/v1")))),
            ("a timeout", Box::new(move || with_config(&format!("http://{silent}"), config(false, Duration::from_millis(100)).proxy(None).build(), DefaultResolver::default(), DefaultConnector::default(), may_have_route))),
            ("a login page", Box::new(move || status(200, "<html>"))),
            ("503", Box::new(move || status(503, "{}"))),
            ("401", Box::new(move || status(401, "{}"))),
            ("429", Box::new(move || status(429, "{}"))),
        ];
        for (what, failing) in cases {
            let mut clock = Clock::new();
            let waits: Vec<u64> = [0, 30, 90, 210, 450].map(|at| clock.wait_after(at, failing())).into();
            assert_eq!(waits, [30, 60, 120, 240, 300], "{what}");
        }
    }

    /// ureq keeps only the last address's failure, and none of these are a loss of network.
    #[test]
    fn no_route_to_one_address_is_no_loss_of_network_while_another_may_have_one() {
        let _one = lock(&KEY_TESTS);
        type Failing = fn() -> Api;
        let cases: [(&str, Failing); 5] = [
            ("the first of two IPv4 addresses was reached", || unreachable_at(&["192.0.2.1:80", "192.0.2.2:80"], |a| a.to_string() == "192.0.2.1:80")),
            ("the last one was", || unreachable_at(&["192.0.2.1:80", "192.0.2.2:80"], |a| a.to_string() == "192.0.2.2:80")),
            ("IPv4 was, and there is no IPv6", || unreachable_at(&["192.0.2.1:80", "[2001:db8::1]:80"], |a| a.is_ipv4())),
            ("a router answered for the only address", || unreachable_at(&["192.0.2.1:80"], |_| true)),
            ("a proxy resolves the name, so there is no address to look at", || unreachable_at(&[], |_| false)),
        ];
        let waits = cases.map(|(what, failing)| (what, Clock::new().wait_after(0, failing())));
        assert_eq!(waits, cases.map(|(what, _)| (what, 30)));
    }

    #[test]
    fn a_rate_limit_holds_every_call_until_it_ends_even_after_a_send() {
        let _one = lock(&KEY_TESTS);
        for (body, limit) in [(r#"{"_tag":"capy/RateLimited","retryAfterSeconds":120}"#, 120), ("{}", 30)] {
            let (url, seen) = capy_up();
            let (limited, _) = mock(vec![("/threads", 429, body)]);
            let mut clock = Clock::new();
            assert_eq!(clock.wait_after(0, api(&limited)), limit);
            for at in [1, 10, limit - 1] {
                // `run` clears `due` when a send wants the feed to poll now.
                clock.pace.due = None;
                assert!(!clock.look(at, api(&url)), "a call at {at} s of {limit}");
            }
            assert!(lock(&seen).is_empty());
            // The limit over, a loss of network waits 15 s, and Capy is read after it.
            assert_eq!(clock.wait_after(limit, no_lookup()), 15);
            assert!(clock.look(limit + 15, api(&url)) && clock.live());
        }
    }

    #[test]
    fn a_reply_after_logout_sends_nothing() {
        let _one = lock(&KEY_TESTS);
        let (url, seen) = mock(vec![("/threads/jam_01idleunread/message", 200, ADMIT)]);
        *lock(&KEY) = Some(ApiKey::parse(SECRET).unwrap());
        let to = Reply { route: Route::Capy { thread: "jam_01idleunread".into(), ask: "evt_y".into() }, shape: Shape::Question { question: String::new(), field: String::new(), choices: vec![], custom: true } };
        let out = Outgoing::Answer { to, answer: Answer::Text("Yes.".into()) };
        let err = send_with(&out, || Ok(None), |_| api(&url)).unwrap_err();
        assert_eq!(err, ReplyError::Failed("no Capy key; run ward capy login".into()));
        assert!(lock(&seen).is_empty(), "nothing reached Capy");
        assert!(lock(&KEY).is_none());
    }

    #[test]
    fn errors_never_hold_the_key() {
        let (url, _) = mock(vec![("/threads", 500, r#"{"_tag":"capy/Internal"}"#)]);
        let e = Feed::default().poll(&api(&url), NOW).unwrap_err();
        let unreachable = Feed::default().poll(&api("http://127.0.0.1:1/api/v1"), NOW).unwrap_err();
        let no_network = Feed::default().poll(&no_lookup(), NOW).unwrap_err();
        assert!(matches!(no_network, CallError::NoNetwork(_)), "{no_network:?}");
        for text in [e.to_string(), format!("{e:?}"), unreachable.to_string(), format!("{unreachable:?}"), no_network.to_string(), format!("{no_network:?}")] {
            assert!(!text.contains("t3stsecret"), "{text}");
        }
    }

    #[test]
    fn the_live_api_takes_only_https() {
        let (url, seen) = mock(vec![("/projects", 200, PROJECTS)]);
        let e = Api::at(&url, ApiKey::parse(SECRET).unwrap(), true).get("/projects").unwrap_err();
        assert!(matches!(e, CallError::Offline(_)), "{e:?}");
        assert!(lock(&seen).is_empty(), "the key never left over plain HTTP");
    }

    #[test]
    fn a_capy_row_shows_its_question_and_its_answer_box_sends_a_reply_to_capy() {
        use crate::ui::{self, DraftTarget};
        let mut rt = rune::Runtime::new(crate::demo::capy_rail(), ui::view, ui::SIZE, rune::Env { system_dark: true, scale: 2.0 });
        for _ in 0..120 {
            rt.frame(1.0 / 60.0);
        }
        let texts: Vec<String> = rt.elements().into_iter().filter_map(|e| e.text).collect();
        assert!(texts.iter().any(|t| t.contains("Should I also raise the timeout")), "the reply's question shows: {texts:?}");
        let answer = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("answer-jam_retry")).expect("an Answer button");
        assert_eq!(answer.label.as_deref(), Some("Answer…"));
        let (x, y) = rt.find("answer-jam_retry").unwrap();
        rt.pointer_move(x, y);
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
        let target = rt.state.draft.clone().expect("the answer box opened");
        assert!(matches!(&target, DraftTarget::Text { to } if to.route == Route::Capy { thread: "jam_retry".into(), ask: "evt_retry".into() }), "{target:?}");
        let out = target.outgoing("Yes, raise it").expect("Enter sends it");
        let call = capy::message(&out, "k").unwrap();
        assert_eq!(call.path, "/threads/jam_retry/message");
        assert_eq!(call.body["delivery"], "queue");
        assert!(crate::feeds::can_send(Tool::Capy), "the rail has a sender for Capy");
    }

    /// Writes the login Keychain: `cargo test -p ward-app --lib keychain -- --ignored`. It refuses
    /// to run over a key you stored.
    #[test]
    #[ignore = "writes the login Keychain"]
    fn the_keychain_stores_loads_and_removes_the_key() {
        assert_eq!(keychain::load(), Ok(None), "a Capy key is stored; run ward capy logout first");
        let key = ApiKey::parse(SECRET).unwrap();
        keychain::store(&key).unwrap();
        assert_eq!(keychain::load(), Ok(Some(key)));
        keychain::delete().unwrap();
        assert_eq!(keychain::load(), Ok(None));
        assert_eq!(keychain::delete(), Ok(()), "removing twice is fine");
    }

    #[test]
    fn doctor_says_off_rejected_or_live() {
        let line = |c: Check| (c.status, c.what);
        assert_eq!(line(doctor_with(Ok(None), |_| unreachable!())), (Status::Note, "off (optional)".into()));
        let key = || Ok(Some(ApiKey::parse(SECRET).unwrap()));
        assert_eq!(line(doctor_with(key(), |_| Err(CallError::Unauthorized))), (Status::Gap, "key rejected".into()));
        assert_eq!(line(doctor_with(key(), |_| Ok((8, 2)))), (Status::Ok, "live, 8 threads seen, 2 need you".into()));
    }
}
