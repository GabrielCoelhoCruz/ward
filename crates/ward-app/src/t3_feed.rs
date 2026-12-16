//! The T3 Code feed and sender. The feed holds one WebSocket to the T3 Code server
//! (`ws://127.0.0.1:<port>/ws?orchestrationProtocol=2`, the port from `server-runtime.json`),
//! subscribes to the shell stream, acks each chunk, and reads each pending request's card on the
//! same socket. The sender opens a socket per answer or message.
//!
//! Both use one bearer token from `t3 auth session issue` (scopes `orchestration:read` and
//! `orchestration:operate`, one hour). It lives only in this process's memory: never on disk,
//! in a log or in a problem's text. A 401 drops it and the next call issues another; quitting
//! the rail revokes it.

use std::collections::{HashMap, HashSet};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ward_core::problem::{self, Problem};
use ward_core::t3::{self, Failure, Frame};
use ward_core::{Outgoing, Tool};
use serde_json::Value;
use tungstenite::client::IntoClientRequest;
use tungstenite::handshake::HandshakeError;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::{Message, WebSocket};

use crate::feeds::{ReplyError, Sink, apply_health, apply_off, run_within};

/// T3 Code sends a keepalive every 20 s (measured, proof/control/w3/premise-deltas.log). A stream
/// silent for this long is dead even if its socket is open (a sleep and wake, a hung server).
const SILENCE: Duration = Duration::from_secs(45);
/// How often to look again while T3 Code is closed or not installed.
const OFF_POLL: Duration = Duration::from_secs(5);
/// How long an answer or a message may take.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// The token's life; the rail issues the next one a minute before it ends.
const TOKEN_TTL: &str = "1h";
const TOKEN_LIFE: Duration = Duration::from_secs(59 * 60);
/// The first frame is 9.5 MB with 3,000 threads (measured); room for ten times as many.
const MAX_MESSAGE: usize = 256 << 20;

type Socket = WebSocket<TcpStream>;

/// T3 Code's data folder: `T3CODE_HOME`, else `~/.t3`.
fn home() -> PathBuf {
    match std::env::var_os("T3CODE_HOME").filter(|v| !v.is_empty()) {
        Some(home) => PathBuf::from(home),
        None => PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".t3"),
    }
}

fn cli(home: &Path) -> PathBuf {
    home.join("bin/t3")
}

/// Where the server listens. Only a loopback host: the rail sends its token nowhere else.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Server {
    host: String,
    port: u16,
}

/// The server's address from `userdata/server-runtime.json`, read again on each connect, since
/// T3 Code picks a port when it starts.
fn read_server(home: &Path) -> Result<Server, Problem> {
    let text = std::fs::read_to_string(home.join("userdata/server-runtime.json")).map_err(|_| problem::t3_not_running())?;
    let v: Value = serde_json::from_str(&text).map_err(|_| problem::t3_not_running())?;
    let origin = v.get("origin").and_then(Value::as_str).ok_or_else(problem::t3_not_running)?;
    let rest = origin.strip_prefix("http://").ok_or_else(|| problem::t3_not_local(origin))?;
    let rest = rest.split('/').next().unwrap_or_default();
    let (host, port) = rest.rsplit_once(':').ok_or_else(|| problem::t3_not_local(rest))?;
    let port = port.parse().map_err(|_| problem::t3_not_local(rest))?;
    if !["127.0.0.1", "localhost", "[::1]"].contains(&host) {
        return Err(problem::t3_not_local(host));
    }
    Ok(Server { host: host.to_owned(), port })
}

// ---------------------------------------------------------------- the token

/// A bearer token and the session T3 Code keeps for it. Its secret never prints.
struct Token {
    secret: String,
    session: String,
    until: Instant,
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Token {{ session: {}, secret: <hidden> }}", self.session)
    }
}

static TOKEN: Mutex<Option<Token>> = Mutex::new(None);

/// The token, issued now if there is none or it is about to end.
fn token(home: &Path) -> Result<String, Problem> {
    let mut held = TOKEN.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(t) = held.as_ref().filter(|t| t.until > Instant::now()) {
        return Ok(t.secret.clone());
    }
    let fresh = issue(&cli(home))?;
    let secret = fresh.secret.clone();
    if let Some(old) = held.replace(fresh) {
        revoke_later(home, old.session);
    }
    Ok(secret)
}

/// Runs `t3 auth session issue`. Its output holds the token, so no error repeats it.
fn issue(cli: &Path) -> Result<Token, Problem> {
    let mut cmd = Command::new(cli);
    cmd.args(["auth", "session", "issue", "--scope", "orchestration:read", "--scope", "orchestration:operate"]);
    cmd.args(["--ttl", TOKEN_TTL, "--label", "ward", "--json"]);
    let done = run_within(cmd, Duration::from_secs(20), 64 << 10).map_err(|e| problem::t3_no_token(&e))?;
    if !done.status.success() {
        return Err(problem::t3_no_token(&format!("t3 exited with {}", done.status)));
    }
    parse_token(&done.stdout).ok_or_else(|| problem::t3_no_token("its answer had no token"))
}

fn parse_token(json: &str) -> Option<Token> {
    let v: Value = serde_json::from_str(json).ok()?;
    let secret = v.get("token")?.as_str().filter(|t| !t.is_empty())?.to_owned();
    let session = v.get("sessionId")?.as_str()?.to_owned();
    Some(Token { secret, session, until: Instant::now() + TOKEN_LIFE })
}

/// Forgets `secret` after T3 Code rejected it, so the next call issues a new one.
fn drop_token(home: &Path, secret: &str) {
    let mut held = TOKEN.lock().unwrap_or_else(|p| p.into_inner());
    if held.as_ref().is_some_and(|t| t.secret == secret)
        && let Some(old) = held.take()
    {
        revoke_later(home, old.session);
    }
}

fn revoke_later(home: &Path, session: String) {
    let cli = cli(home);
    std::thread::spawn(move || revoke_session(&cli, &session));
}

fn revoke_session(cli: &Path, session: &str) {
    let mut cmd = Command::new(cli);
    cmd.args(["auth", "session", "revoke", session]);
    if let Err(e) = run_within(cmd, Duration::from_secs(10), 64 << 10) {
        eprintln!("ward: could not revoke the T3 Code token: {e}");
    }
}

/// Revokes the rail's token, when it holds one. Call it when the rail quits.
pub fn revoke() {
    let held = TOKEN.lock().unwrap_or_else(|p| p.into_inner()).take();
    if let Some(t) = held {
        revoke_session(&cli(&home()), &t.session);
    }
}

// ---------------------------------------------------------------- the socket

/// Why a connection did not open.
#[derive(Debug)]
enum Refusal {
    /// Nothing listens: T3 Code is closed.
    Closed,
    /// 401 or 403: the token expired or was revoked.
    Unauthorized,
    Failed(Problem),
}

/// Opens TCP to `server`. Refused means T3 Code is closed; no token is issued for that.
fn dial(server: &Server, timeout: Duration) -> Result<TcpStream, Refusal> {
    let host = server.host.trim_start_matches('[').trim_end_matches(']');
    let addr = (host, server.port).to_socket_addrs().ok().and_then(|mut a| a.next()).ok_or(Refusal::Closed)?;
    let tcp = TcpStream::connect_timeout(&addr, timeout).map_err(|e| match e.kind() {
        std::io::ErrorKind::ConnectionRefused => Refusal::Closed,
        _ => Refusal::Failed(format!("T3 Code's server at {}:{}: {e}", server.host, server.port).into()),
    })?;
    tcp.set_nodelay(true).ok();
    Ok(tcp)
}

/// The WebSocket handshake on `tcp`, with the token. Reads after it wait up to `silence`.
fn handshake(server: &Server, tcp: TcpStream, token: &str, silence: Duration) -> Result<Socket, Refusal> {
    let failed = |e: String| Refusal::Failed(format!("T3 Code's server at {}:{}: {e}", server.host, server.port).into());
    tcp.set_read_timeout(Some(REPLY_TIMEOUT)).ok();
    tcp.set_write_timeout(Some(REPLY_TIMEOUT)).ok();
    let mut req = format!("ws://{}:{}/ws?orchestrationProtocol=2", server.host, server.port).into_client_request().map_err(|e| failed(e.to_string()))?;
    let bearer = format!("Bearer {token}").parse().map_err(|_| failed("the token is not a header value".into()))?;
    req.headers_mut().insert("Authorization", bearer);
    let config = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = tungstenite::client::client_with_config(req, tcp, Some(config)).map_err(|e| match e {
        HandshakeError::Failure(tungstenite::Error::Http(resp)) if matches!(resp.status().as_u16(), 401 | 403) => Refusal::Unauthorized,
        HandshakeError::Failure(e) => failed(e.to_string()),
        HandshakeError::Interrupted(_) => failed("the handshake did not finish".into()),
    })?;
    ws.get_ref().set_read_timeout(Some(silence)).ok();
    Ok(ws)
}

fn send_text(ws: &mut Socket, text: String) -> Result<(), String> {
    ws.send(Message::Text(text.into())).map_err(|e| e.to_string())
}

/// The text of the next message (not copied: the first one is 9.5 MB), or why the socket is
/// done. A read that waits past the socket's timeout is silence.
fn next_text(ws: &mut Socket) -> Result<tungstenite::Utf8Bytes, String> {
    loop {
        match ws.read() {
            Ok(Message::Text(text)) => return Ok(text),
            Ok(Message::Close(_)) => return Err("T3 Code closed the connection".into()),
            Ok(_) => {}
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => return Err("silent".into()),
            Err(e) => return Err(e.to_string()),
        }
    }
}

// ---------------------------------------------------------------- the feed

/// How one connection ended.
#[derive(Debug)]
enum End {
    /// T3 Code is closed or not installed: nothing to show, and nothing stale.
    Off(Problem),
    Unauthorized,
    /// It failed or went quiet. `synced`: it had put T3 Code's state on the board.
    Down { reason: Problem, synced: bool },
}

/// The feed's loop. `optional`: the user did not name `t3` in `--feeds`, so a Mac without T3
/// Code hears nothing about it.
pub fn run(sink: Sink, optional: bool) {
    let home = home();
    let mut after = None;
    let mut cards = Cards::default();
    let mut backoff = Duration::from_secs(1);
    let mut off = false;
    let mut rejected = 0;
    loop {
        let end = match ready(&home) {
            Ok(server) => match token(&home) {
                Ok(token) => stream(&server, &token, &sink, &mut after, &mut cards, SILENCE),
                Err(reason) => End::Down { reason, synced: false },
            },
            Err(end) => end,
        };
        match end {
            End::Off(reason) => {
                if !off {
                    let reason = if optional { Problem::from(reason.what) } else { reason };
                    sink(Box::new(move |b, _| apply_off(b, Tool::T3, reason)));
                }
                // The board dropped T3 Code's rows: the next connection needs the whole snapshot.
                (off, after, rejected) = (true, None, 0);
                cards.clear();
                std::thread::sleep(OFF_POLL);
                continue;
            }
            End::Unauthorized if rejected_token(&home, &mut rejected) => continue,
            End::Unauthorized => {
                let reason = Problem::from("T3 Code rejected two tokens in a row");
                sink(Box::new(move |b, now| apply_health(b, Tool::T3, Err(reason), now)));
                backoff = (backoff * 2).min(Duration::from_secs(15));
            }
            End::Down { reason, synced } => {
                rejected = 0;
                sink(Box::new(move |b, now| apply_health(b, Tool::T3, Err(reason), now)));
                backoff = if synced { Duration::from_secs(1) } else { (backoff * 2).min(Duration::from_secs(15)) };
            }
        }
        off = false;
        std::thread::sleep(backoff);
    }
}

/// T3 Code rejected the feed's token: drop it, so the next try issues another. True the first
/// time in a row, when the feed tries again at once; after that it backs off.
fn rejected_token(home: &Path, rejected: &mut u32) -> bool {
    // The guard must drop before `drop_token` locks again: an `if let` on the lock would hold it
    // through its body and hang the feed (the code before this fix did, on the first rejection).
    let held = TOKEN.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|t| t.secret.clone());
    if let Some(secret) = held {
        drop_token(home, &secret);
    }
    *rejected += 1;
    *rejected == 1
}

/// The server to connect to, or why T3 Code is off.
fn ready(home: &Path) -> Result<Server, End> {
    let runtime = home.join("userdata/server-runtime.json");
    if !cli(home).is_file() && !runtime.is_file() {
        return Err(End::Off(problem::t3_missing()));
    }
    match read_server(home) {
        Ok(server) => Ok(server),
        Err(p) if p == problem::t3_not_running() => Err(End::Off(p)),
        Err(reason) => Err(End::Down { reason, synced: false }),
    }
}

/// Pending runtime requests whose card has not arrived, by request id, with their thread. They
/// outlive a connection: a resumed stream does not name a request again, so a card lost to a drop
/// is asked for again on the next connection.
type Cards = HashMap<String, String>;

/// Forgets the cards of requests that `items` show are no longer pending.
fn forget_settled(cards: &mut Cards, items: &[t3::Item]) {
    for item in items {
        match item {
            t3::Item::Snapshot { authoritative: true, .. } => {
                let pending: HashSet<String> = t3::pending_requests(std::slice::from_ref(item)).into_iter().map(|(_, r)| r).collect();
                cards.retain(|r, _| pending.contains(r));
            }
            t3::Item::Thread { thread, .. } => {
                let now = thread.pending_runtime_request.as_ref().map(|p| p.id.as_str());
                cards.retain(|r, t| *t != thread.id || Some(r.as_str()) == now);
            }
            t3::Item::ThreadRemoved { thread, .. } => cards.retain(|_, t| t != thread),
            _ => {}
        }
    }
}

/// One connection: subscribe (after the last sequence the board has, if any), apply each chunk
/// and ack it, read each new pending request's card, until the stream ends or goes silent.
fn stream(server: &Server, token: &str, sink: &Sink, after: &mut Option<u64>, cards: &mut Cards, silence: Duration) -> End {
    let down = |reason: String, synced| End::Down { reason: reason.into(), synced };
    let mut ws = match dial(server, CONNECT_TIMEOUT).and_then(|tcp| handshake(server, tcp, token, silence)) {
        Ok(ws) => ws,
        Err(Refusal::Closed) => return End::Off(problem::t3_not_running()),
        Err(Refusal::Unauthorized) => return End::Unauthorized,
        Err(Refusal::Failed(reason)) => return End::Down { reason, synced: false },
    };
    if let Err(e) = send_text(&mut ws, t3::subscribe(*after)) {
        return down(format!("T3 Code subscription: {e}"), false);
    }
    let mut synced = false;
    // Cards asked for, by request id on this socket; and the runtime requests already read.
    let mut asked: HashMap<String, (String, String)> = HashMap::new();
    let mut read: HashSet<String> = HashSet::new();
    let mut next_id = 2u64;
    let mut ask_card = |ws: &mut Socket, asked: &mut HashMap<String, (String, String)>, thread: String, request: String| {
        let id = next_id.to_string();
        next_id += 1;
        send_text(ws, t3::detail_request(&id, &thread, &request))?;
        asked.insert(id, (thread, request));
        Ok::<(), String>(())
    };
    for (request, thread) in cards.clone() {
        read.insert(request.clone());
        if let Err(e) = ask_card(&mut ws, &mut asked, thread, request) {
            return down(format!("T3 Code card: {e}"), false);
        }
    }
    loop {
        let text = match next_text(&mut ws) {
            Ok(text) => text,
            Err(e) if e == "silent" => return down(format!("T3 Code sent nothing in {} s", silence.as_secs()), synced),
            Err(e) => return down(e, synced),
        };
        let frames = match t3::parse_message(&text) {
            Ok(frames) => frames,
            Err(e) => return down(e, synced),
        };
        drop(text);
        for frame in frames {
            match frame {
                Frame::Chunk { request, items } if request == t3::STREAM => {
                    if let Err(e) = send_text(&mut ws, t3::ack(t3::STREAM)) {
                        return down(format!("T3 Code stream: {e}"), synced);
                    }
                    if let Some(seq) = t3::last_sequence(&items) {
                        *after = Some(after.map_or(seq, |a| a.max(seq)));
                    }
                    forget_settled(cards, &items);
                    let new: Vec<(String, String)> = t3::pending_requests(&items).into_iter().filter(|(_, r)| read.insert(r.clone())).collect();
                    let first = !synced;
                    sink(Box::new(move |b, now| {
                        t3::apply(b, items, now);
                        if first {
                            apply_health(b, Tool::T3, Ok(()), now);
                        }
                    }));
                    synced = true;
                    for (thread, request) in new {
                        cards.insert(request.clone(), thread.clone());
                        if let Err(e) = ask_card(&mut ws, &mut asked, thread, request) {
                            return down(format!("T3 Code card: {e}"), synced);
                        }
                    }
                }
                Frame::Exit { request, result } if request == t3::STREAM => {
                    let why = match result {
                        Err(Failure::Other(m)) => format!("T3 Code ended the stream: {m}"),
                        _ => "T3 Code ended the stream".into(),
                    };
                    return down(why, synced);
                }
                Frame::Exit { request, result: Ok(value) } => {
                    if let Some((thread, request)) = asked.remove(&request) {
                        cards.remove(&request);
                        sink(Box::new(move |b, _| t3::apply_detail(b, &thread, &request, &value)));
                    }
                }
                Frame::Exit { request, .. } => {
                    // A card T3 Code refused is not asked for again.
                    if let Some((_, request)) = asked.remove(&request) {
                        cards.remove(&request);
                    }
                }
                Frame::Chunk { .. } | Frame::Pong | Frame::Ping | Frame::Other => {}
            }
        }
    }
}

// ---------------------------------------------------------------- the sender

static SENT: AtomicU64 = AtomicU64::new(0);

/// A command id no other client uses: this process, the time, and a count.
fn command_id() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("ward:{}:{nanos}:{}", std::process::id(), SENT.fetch_add(1, Ordering::Relaxed))
}

/// Sends an answer or a message to its thread. Blocks up to about 5 s; call it off the UI thread.
pub fn send(out: &Outgoing) -> Result<(), ReplyError> {
    let home = home();
    let server = read_server(&home).map_err(|p| ReplyError::Failed(p.what))?;
    for attempt in 0..2 {
        let token = token(&home).map_err(|p| ReplyError::Failed(p.what))?;
        match send_to(&server, &token, out, REPLY_TIMEOUT) {
            Err(Sent::Unauthorized) if attempt == 0 => drop_token(&home, &token),
            Err(Sent::Unauthorized) => return Err(ReplyError::Failed("T3 Code rejected the rail's token".into())),
            Err(Sent::Reply(e)) => return Err(e),
            Ok(()) => return Ok(()),
        }
    }
    unreachable!("the second attempt returns")
}

#[derive(Debug, PartialEq)]
enum Sent {
    Unauthorized,
    Reply(ReplyError),
}

/// Dispatches one raw orchestration command (`thread.create`, `thread.delete`, …) with the
/// rail's token. The live E2E sets up and removes its throwaway thread with it.
pub fn command(payload: Value) -> Result<Value, String> {
    let home = home();
    let server = read_server(&home).map_err(|p| p.what)?;
    let token = token(&home).map_err(|p| p.what)?;
    match dispatch(&server, &token, payload, REPLY_TIMEOUT) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(f)) => Err(format!("{f:?}")),
        Err(Sent::Unauthorized) => Err("unauthorized".into()),
        Err(Sent::Reply(e)) => Err(e.to_string()),
    }
}

/// `out` as one `orchestration.dispatchCommand` on its own socket.
fn send_to(server: &Server, token: &str, out: &Outgoing, timeout: Duration) -> Result<(), Sent> {
    let failed = |m: String| Sent::Reply(ReplyError::Failed(m));
    let payload = t3::command(out, &command_id()).map_err(|refused| failed(refused.to_string()))?;
    let answer = matches!(out, Outgoing::Answer { .. });
    match dispatch(server, token, payload, timeout)? {
        Ok(_) => Ok(()),
        Err(Failure::AlreadyAnswered) if answer => Err(Sent::Reply(ReplyError::AlreadyAnswered)),
        Err(Failure::NoThread) => Err(failed("no such thread".into())),
        Err(Failure::AlreadyAnswered) => Err(failed("already answered".into())),
        Err(Failure::Other(m)) => Err(failed(m)),
    }
}

/// One `orchestration.dispatchCommand` and its result.
fn dispatch(server: &Server, token: &str, payload: Value, timeout: Duration) -> Result<Result<Value, Failure>, Sent> {
    call(server, token, t3::request("1", "orchestration.dispatchCommand", payload), timeout)
}

/// Why T3 Code thread `thread` raised request `request`: the turn behind it, from the thread's
/// projection. Blocks up to about 5 s; call it off the UI thread. `None` when T3 Code is off or the
/// turn holds no words.
pub fn context(thread: &str, request: &str) -> Option<ward_core::context::Context> {
    let home = home();
    let server = read_server(&home).ok()?;
    for attempt in 0..2 {
        let token = token(&home).ok()?;
        match context_from(&server, &token, thread, request, REPLY_TIMEOUT) {
            Err(Sent::Unauthorized) if attempt == 0 => drop_token(&home, &token),
            Ok(context) => return context,
            Err(_) => return None,
        }
    }
    None
}

/// The context from `server`'s projection of `thread`; a failed read is no context.
fn context_from(server: &Server, token: &str, thread: &str, request: &str, timeout: Duration) -> Result<Option<ward_core::context::Context>, Sent> {
    Ok(call(server, token, t3::projection_request("1", thread), timeout)?.ok().and_then(|projection| t3::context(&projection, request)))
}

/// Sends request frame `frame` (id `1`) on its own socket and waits for its result.
fn call(server: &Server, token: &str, frame: String, timeout: Duration) -> Result<Result<Value, Failure>, Sent> {
    let failed = |m: String| Sent::Reply(ReplyError::Failed(m));
    let mut ws = match dial(server, timeout.min(CONNECT_TIMEOUT)).and_then(|tcp| handshake(server, tcp, token, timeout)) {
        Ok(ws) => ws,
        Err(Refusal::Closed) => return Err(failed("T3 Code is not running".into())),
        Err(Refusal::Unauthorized) => return Err(Sent::Unauthorized),
        Err(Refusal::Failed(p)) => return Err(failed(p.what)),
    };
    send_text(&mut ws, frame).map_err(failed)?;
    let end = Instant::now() + timeout;
    while Instant::now() < end {
        let text = next_text(&mut ws).map_err(|e| failed(if e == "silent" { "timed out".into() } else { e }))?;
        for frame in t3::parse_message(&text).map_err(failed)? {
            if let Frame::Exit { request, result } = frame
                && request == "1"
            {
                ws.close(None).ok();
                return Ok(result);
            }
        }
    }
    Err(failed("timed out".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ward_core::{Answer, Board, Delivery, Health, Key, PromptTo, Reply, Route, Shape, State};
    use serde_json::json;
    use std::net::TcpListener;
    use std::sync::Arc;
    use tungstenite::handshake::server::{Request, Response};

    /// What a fake T3 Code server saw: the Authorization header and each text it got.
    #[derive(Default)]
    struct Seen {
        auth: Vec<String>,
        texts: Vec<String>,
    }

    /// A fake T3 Code server. `script` runs once per connection with the socket and the log.
    fn fake(script: impl Fn(&mut WebSocket<TcpStream>, &Arc<Mutex<Seen>>) + Send + Sync + 'static) -> (Server, Arc<Mutex<Seen>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let (log, script) = (seen.clone(), Arc::new(script));
        std::thread::spawn(move || {
            for conn in listener.incoming().flatten() {
                let (log, script) = (log.clone(), script.clone());
                std::thread::spawn(move || {
                    let auth_log = log.clone();
                    let callback = move |req: &Request, resp: Response| {
                        let auth = req.headers().get("authorization").and_then(|v| v.to_str().ok()).unwrap_or_default().to_owned();
                        auth_log.lock().unwrap().auth.push(auth.clone());
                        if auth == "Bearer stale" {
                            let mut no = tungstenite::handshake::server::ErrorResponse::new(None);
                            *no.status_mut() = tungstenite::http::StatusCode::UNAUTHORIZED;
                            return Err(no);
                        }
                        Ok(resp)
                    };
                    if let Ok(mut ws) = tungstenite::accept_hdr(conn, callback) {
                        script(&mut ws, &log);
                    }
                });
            }
        });
        (Server { host: "127.0.0.1".into(), port }, seen)
    }

    /// Reads the next text and logs it.
    fn recv(ws: &mut WebSocket<TcpStream>, seen: &Arc<Mutex<Seen>>) -> Option<Value> {
        loop {
            match ws.read().ok()? {
                Message::Text(t) => {
                    seen.lock().unwrap().texts.push(t.to_string());
                    return serde_json::from_str(&t).ok();
                }
                Message::Close(_) => return None,
                _ => {}
            }
        }
    }

    fn chunk(values: Value) -> Message {
        Message::Text(json!({ "_tag": "Chunk", "requestId": "1", "values": values }).to_string().into())
    }

    fn shell(id: &str, status: &str, pending: Value) -> Value {
        json!({ "id": id, "projectId": "p1", "title": "Fix the rail", "status": status, "pendingRuntimeRequest": pending,
            "latestRunStartedAt": "2026-12-06T06:00:00.000Z", "updatedAt": "2026-12-06T06:00:00.000Z" })
    }

    fn snapshot(seq: u64, threads: Value) -> Value {
        json!({ "kind": "snapshot", "snapshot": { "schemaVersion": 2, "snapshotSequence": seq,
            "projects": [{ "id": "p1", "title": "rail", "workspaceRoot": "/w/rail" }], "threads": threads, "archivedThreads": [] } })
    }

    fn board_sink() -> (Sink, Arc<Mutex<Board>>) {
        let board = Arc::new(Mutex::new(Board::default()));
        let b = board.clone();
        let sink: Sink = Arc::new(move |change| change(&mut b.lock().unwrap(), crate::feeds::now_ms()));
        (sink, board)
    }

    fn wait_for(board: &Arc<Mutex<Board>>, what: &str, ok: impl Fn(&Board) -> bool) {
        let start = Instant::now();
        while !ok(&board.lock().unwrap()) {
            assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn t3k(id: &str) -> Key {
        Key::new(Tool::T3, id)
    }

    #[test]
    fn the_stream_sends_the_next_chunk_only_after_an_ack_and_a_live_ask_gets_its_card() {
        // The premise the first probe missed: without an Ack, T3 Code never sends a delta.
        let (server, seen) = fake(|ws, seen| {
            recv(ws, seen); // the subscription
            ws.send(chunk(json!([snapshot(10, json!([shell("t1", "running", Value::Null)]))]))).unwrap();
            let ack = recv(ws, seen).unwrap();
            assert_eq!(ack, json!({ "_tag": "Ack", "requestId": "1" }));
            let pending = json!({ "id": "r1", "kind": "command", "createdAt": "2026-12-06T06:01:00.000Z", "blocking": true });
            ws.send(chunk(json!([{ "kind": "thread.updated", "sequence": 11, "location": "active", "thread": shell("t1", "running", pending) }]))).unwrap();
            recv(ws, seen); // its Ack
            let card = recv(ws, seen).unwrap();
            let id = card["id"].as_str().unwrap().to_owned();
            let item = json!({ "item": { "type": "approval_request", "requestId": "r1", "requestKind": "command", "prompt": "touch rail-a.txt" } });
            ws.send(Message::Text(json!({ "_tag": "Exit", "requestId": id, "exit": { "_tag": "Success", "value": item } }).to_string().into())).unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        let (sink, board) = board_sink();
        let mut after = None;
        let feed = std::thread::spawn(move || {
            let end = stream(&server, "tok-1", &sink, &mut after, &mut Cards::default(), Duration::from_millis(1500));
            (end, after)
        });
        wait_for(&board, "the card", |b| b.get(&t3k("t1")).and_then(|s| s.top_ask()).is_some_and(|a| a.summary == "command: touch rail-a.txt"));
        {
            let b = board.lock().unwrap();
            let s = b.get(&t3k("t1")).unwrap();
            assert_eq!(s.state(), State::NeedsApproval);
            let ask = s.top_ask().unwrap();
            assert!(ask.live);
            assert_eq!(ask.reply, Some(Reply { route: Route::T3 { thread: "t1".into(), request: "r1".into() }, shape: Shape::Permission { always: vec![] } }));
            assert!(matches!(b.health(Tool::T3), Health::Live { .. }));
        }
        let (end, after) = feed.join().unwrap();
        assert!(matches!(end, End::Down { synced: true, .. }), "{end:?}");
        assert_eq!(after, Some(11), "a reconnect resumes after the newest sequence");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.auth, ["Bearer tok-1"]);
        let sub: Value = serde_json::from_str(&seen.texts[0]).unwrap();
        assert_eq!((sub["tag"].as_str(), sub["payload"].clone()), (Some("orchestration.subscribeShell"), json!({})));
        let card: Value = serde_json::from_str(&seen.texts[3]).unwrap();
        assert_eq!(card["tag"], "orchestration.getTurnItem");
    }

    #[test]
    fn a_card_lost_to_a_dropped_connection_is_read_again_after_the_reconnect() {
        // Finding 9: the card was asked for once per connection; a drop before it came left the
        // ask with no buttons, and a resumed stream never names the request again.
        let conn = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (server, seen) = fake(move |ws, seen| {
            let n = conn.fetch_add(1, Ordering::SeqCst);
            recv(ws, seen); // the subscription
            if n == 0 {
                let pending = json!({ "id": "r1", "kind": "command", "createdAt": "2026-12-06T06:01:00.000Z" });
                ws.send(chunk(json!([snapshot(10, json!([shell("t1", "running", pending)]))]))).unwrap();
                recv(ws, seen); // its Ack
                recv(ws, seen); // the card request, which this connection drops
                return;
            }
            // The resumed stream has nothing new; the card must be asked for again.
            let card = recv(ws, seen).unwrap();
            assert_eq!(card["tag"], "orchestration.getTurnItem", "{card}");
            let item = json!({ "item": { "type": "approval_request", "requestId": "r1", "requestKind": "command", "prompt": "touch a.txt" } });
            ws.send(Message::Text(json!({ "_tag": "Exit", "requestId": card["id"], "exit": { "_tag": "Success", "value": item } }).to_string().into())).unwrap();
            std::thread::sleep(Duration::from_secs(2));
        });
        let (sink, board) = board_sink();
        let (mut after, mut cards) = (None, Cards::default());
        stream(&server, "tok", &sink, &mut after, &mut cards, Duration::from_millis(800));
        assert!(board.lock().unwrap().get(&t3k("t1")).and_then(|s| s.top_ask()).is_some_and(|a| a.reply.is_none()), "no card yet");
        stream(&server, "tok", &sink, &mut after, &mut cards, Duration::from_millis(800));
        let b = board.lock().unwrap();
        let ask = b.get(&t3k("t1")).and_then(|s| s.top_ask()).unwrap();
        assert_eq!(ask.summary, "command: touch a.txt");
        assert!(ask.reply.is_some(), "the ask has its buttons");
        drop(seen);
    }

    #[test]
    fn a_silent_stream_ends_at_its_deadline_and_a_reconnect_resumes_after_its_sequence() {
        let (server, seen) = fake(|ws, seen| {
            recv(ws, seen);
            ws.send(chunk(json!([snapshot(7, json!([]))]))).unwrap();
            recv(ws, seen);
            std::thread::sleep(Duration::from_secs(3));
        });
        let (sink, board) = board_sink();
        let mut after = Some(5);
        let start = Instant::now();
        let end = stream(&server, "tok", &sink, &mut after, &mut Cards::default(), Duration::from_millis(400));
        assert!(start.elapsed() < Duration::from_secs(2), "ended at the deadline: {:?}", start.elapsed());
        assert!(matches!(&end, End::Down { reason, synced: true } if reason.what.contains("sent nothing")), "{end:?}");
        assert_eq!(after, Some(7));
        let sub: Value = serde_json::from_str(&seen.lock().unwrap().texts[0]).unwrap();
        assert_eq!(sub["payload"], json!({ "afterSequence": 5 }));
        assert!(matches!(board.lock().unwrap().health(Tool::T3), Health::Live { .. }));
    }

    #[test]
    fn a_rejected_token_is_unauthorized_and_a_closed_port_is_off() {
        let (server, _) = fake(|_, _| {});
        let (sink, _) = board_sink();
        assert!(matches!(stream(&server, "stale", &sink, &mut None, &mut Cards::default(), SILENCE), End::Unauthorized));
        let closed = { TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port() };
        let end = stream(&Server { host: "127.0.0.1".into(), port: closed }, "tok", &sink, &mut None, &mut Cards::default(), SILENCE);
        assert!(matches!(&end, End::Off(p) if *p == problem::t3_not_running()), "{end:?}");
    }

    fn runtime_home(origin: Option<&str>) -> PathBuf {
        let home = std::env::temp_dir().join(format!("ward-t3home-{}-{}", std::process::id(), SENT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(home.join("userdata")).unwrap();
        if let Some(origin) = origin {
            std::fs::write(home.join("userdata/server-runtime.json"), json!({ "origin": origin, "port": 1 }).to_string()).unwrap();
        }
        home
    }

    #[test]
    fn the_server_comes_from_its_runtime_file_and_only_on_this_mac() {
        assert_eq!(read_server(&runtime_home(Some("http://127.0.0.1:3773"))), Ok(Server { host: "127.0.0.1".into(), port: 3773 }));
        assert_eq!(read_server(&runtime_home(Some("http://127.0.0.1:4100"))).map(|s| s.port), Ok(4100), "a new port after a restart");
        assert_eq!(read_server(&runtime_home(Some("http://100.64.0.9:3773"))), Err(problem::t3_not_local("100.64.0.9")));
        assert_eq!(read_server(&runtime_home(Some("https://t3.example.com"))).map_err(|p| p.fix.is_some()), Err(true));
        assert_eq!(read_server(&runtime_home(None)), Err(problem::t3_not_running()));
    }

    #[test]
    fn t3_code_closed_or_missing_is_off_not_an_error() {
        assert!(matches!(ready(&runtime_home(None)), Err(End::Off(p)) if p == problem::t3_missing()), "no t3 and no server file");
        let home = runtime_home(None);
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::write(home.join("bin/t3"), "").unwrap();
        assert!(matches!(ready(&home), Err(End::Off(p)) if p == problem::t3_not_running()), "installed, closed");
    }

    #[test]
    fn every_rejection_drops_the_token_so_the_next_try_issues_a_fresh_one() {
        // Finding 6: after the second rejection the feed kept the rejected token for up to 59 min.
        let home = runtime_home(None);
        let hold = |secret: &str| *TOKEN.lock().unwrap() = Some(Token { secret: secret.into(), session: "s".into(), until: Instant::now() + TOKEN_LIFE });
        let mut rejected = 0;
        hold("first");
        assert!(rejected_token(&home, &mut rejected), "the first rejection retries at once");
        assert!(TOKEN.lock().unwrap().is_none());
        hold("second");
        assert!(!rejected_token(&home, &mut rejected), "the second backs off");
        assert!(TOKEN.lock().unwrap().is_none(), "and still drops the token");
    }

    #[test]
    fn a_token_never_prints() {
        let t = parse_token(r#"{"sessionId":"s-1","token":"secret-abc","expiresAt":"2026-12-06T07:00:00Z"}"#).unwrap();
        assert!(!format!("{t:?}").contains("secret-abc"));
        assert!(parse_token(r#"{"sessionId":"s-1","token":""}"#).is_none());
        let p = problem::t3_no_token("its answer had no token");
        assert!(!p.what.contains("secret"));
    }

    fn deny() -> Outgoing {
        let to = Reply { route: Route::T3 { thread: "t1".into(), request: "r1".into() }, shape: Shape::Permission { always: vec![] } };
        Outgoing::Answer { to, answer: Answer::Deny { reason: Some("write b.txt instead".into()) } }
    }

    /// A fake server that answers the one dispatch with `exit`.
    fn answering(exit: Value) -> (Server, Arc<Mutex<Seen>>) {
        fake(move |ws, seen| {
            let req = recv(ws, seen).unwrap();
            let id = req["id"].as_str().unwrap().to_owned();
            ws.send(Message::Text(json!({ "_tag": "Exit", "requestId": id, "exit": exit }).to_string().into())).ok();
        })
    }

    #[test]
    fn an_answer_reaches_t3_code_as_one_dispatch_and_a_raced_one_reads_already_answered() {
        let (server, seen) = answering(json!({ "_tag": "Success", "value": { "sequence": 1 } }));
        assert_eq!(send_to(&server, "tok", &deny(), REPLY_TIMEOUT), Ok(()));
        let sent: Value = serde_json::from_str(&seen.lock().unwrap().texts[0]).unwrap();
        assert_eq!(sent["tag"], "orchestration.dispatchCommand");
        assert_eq!((sent["payload"]["decision"].as_str(), sent["payload"]["feedback"].as_str()), (Some("decline"), Some("write b.txt instead")));

        let resolved = json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": { "message": "Runtime request r1 is resolved." } }] });
        let (server, _) = answering(resolved);
        assert_eq!(send_to(&server, "tok", &deny(), REPLY_TIMEOUT), Err(Sent::Reply(ReplyError::AlreadyAnswered)));

        let gone = json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": { "message": "No orchestration projection exists for thread t1." } }] });
        let (server, _) = answering(gone);
        let prompt = Outgoing::Prompt { to: PromptTo::T3 { thread: "t1".into() }, text: "hi".into(), delivery: Delivery::Queue };
        assert_eq!(send_to(&server, "tok", &prompt, REPLY_TIMEOUT), Err(Sent::Reply(ReplyError::Failed("no such thread".into()))));
    }

    #[test]
    fn a_queued_and_a_steered_message_reach_t3_code_with_their_exact_dispatch_mode_and_thread() {
        let message = |delivery| Outgoing::Prompt { to: PromptTo::T3 { thread: "t9".into() }, text: " go on ".into(), delivery };
        let ok = json!({ "_tag": "Success", "value": { "sequence": 1 } });
        let (server, seen) = answering(ok.clone());
        assert_eq!(send_to(&server, "tok", &message(Delivery::Queue), REPLY_TIMEOUT), Ok(()));
        let sent: Value = serde_json::from_str(&seen.lock().unwrap().texts[0]).unwrap();
        assert_eq!(sent["tag"], "orchestration.dispatchCommand");
        assert_eq!(sent["payload"]["threadId"], "t9");
        assert_eq!(sent["payload"]["text"], "go on");
        assert_eq!(sent["payload"]["dispatchMode"], json!({ "type": "queue_after_active" }));
        assert_eq!(sent["payload"]["explicitQueue"], true);

        let (server, seen) = answering(ok);
        assert_eq!(send_to(&server, "tok", &message(Delivery::Steer { run: "run:t9:4".into() }), REPLY_TIMEOUT), Ok(()));
        let sent: Value = serde_json::from_str(&seen.lock().unwrap().texts[0]).unwrap();
        assert_eq!(sent["payload"]["threadId"], "t9");
        assert_eq!(sent["payload"]["dispatchMode"], json!({ "type": "steer_active", "targetRunId": "run:t9:4" }));
        assert!(sent["payload"].get("explicitQueue").is_none());
    }

    #[test]
    fn a_thread_s_context_comes_from_its_projection_read_with_the_token_and_a_failure_is_none() {
        let projection = json!({ "turnItems": [
            { "ordinal": 1, "type": "user_message", "text": "clean up" },
            { "ordinal": 2, "type": "assistant_message", "text": "Removing the build folder." },
            { "ordinal": 3, "type": "approval_request", "requestId": "r1", "requestKind": "command" },
        ]});
        let (server, seen) = answering(json!({ "_tag": "Success", "value": projection }));
        let c = context_from(&server, "tok", "t1", "r1", REPLY_TIMEOUT).unwrap().expect("a context");
        assert_eq!((c.asked.as_deref(), c.said.as_deref()), (Some("clean up"), Some("Removing the build folder.")));
        let sent: Value = serde_json::from_str(&seen.lock().unwrap().texts[0]).unwrap();
        assert_eq!((sent["tag"].as_str(), sent["payload"].clone()), (Some("orchestration.getThreadProjection"), json!({ "threadId": "t1" })));
        assert_eq!(seen.lock().unwrap().auth, ["Bearer tok"]);

        let gone = json!({ "_tag": "Failure", "cause": [{ "_tag": "Fail", "error": { "message": "No orchestration projection exists for thread t1." } }] });
        let (server, _) = answering(gone);
        assert_eq!(context_from(&server, "tok", "t1", "r1", REPLY_TIMEOUT), Ok(None));
        let (server, _) = fake(|_, _| {});
        assert_eq!(context_from(&server, "stale", "t1", "r1", REPLY_TIMEOUT), Err(Sent::Unauthorized), "the caller drops the token and tries once more");
    }

    #[test]
    fn a_send_with_a_stale_token_is_unauthorized_and_a_silent_server_times_out() {
        let (server, _) = fake(|_, _| {});
        assert_eq!(send_to(&server, "stale", &deny(), REPLY_TIMEOUT), Err(Sent::Unauthorized));
        let (server, _) = fake(|ws, seen| {
            recv(ws, seen);
            std::thread::sleep(Duration::from_secs(3));
        });
        let start = Instant::now();
        assert_eq!(send_to(&server, "tok", &deny(), Duration::from_millis(300)), Err(Sent::Reply(ReplyError::Failed("timed out".into()))));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
