//! Capy feed: cloud coding threads read through Capy's REST API (`https://api.capy.ai/api/v1`,
//! docs.capy.ai/api-reference), turned into rows; and the reply the rail sends to an idle thread.
//!
//! A thread needs you when Capy says so (`needsYou`, with its `ask`), or when its last run failed
//! and you have not read it (`hasUnreads`), and it moved in the last [`WINDOW_MS`]: older asks
//! stay in Capy. An idle thread Capy does not flag stays quiet, so the rail does not fill with
//! every idle thread the key can see. `working` and `waiting` threads you are a member of show as
//! working; `archived` never shows.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::opencode::{Refused, Request};
use crate::{Answer, Ask, AskKind, Base, Board, Jump, Key, Millis, Outgoing, Reply, Route, Session, Shape, Tool};

/// Every call goes here, over HTTPS.
pub const API: &str = "https://api.capy.ai/api/v1";

/// The longest reply text kept for a row; the rest is in Capy.
const REPLY_CHARS: usize = 4000;

// ---------------------------------------------------------------- the key

/// A Capy API key (`capy_…`). It prints as `ApiKey(…)`: never in a Debug print, a log or an
/// error. [`ApiKey::expose`] is the one way to read it, for the `Authorization` header and the
/// Keychain.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// A pasted key, trimmed. Only `capy_` keys with no space or control character: a line break
    /// would add a header to every request.
    pub fn parse(text: &str) -> Result<Self, KeyError> {
        let key = text.trim();
        if key.is_empty() {
            return Err(KeyError::Empty);
        }
        if key.chars().any(|c| c.is_whitespace() || c.is_control() || !c.is_ascii()) {
            return Err(KeyError::BadCharacter);
        }
        if !key.starts_with("capy_") {
            return Err(KeyError::NotCapy);
        }
        Ok(Self(key.to_owned()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// The `Authorization` header's value.
    pub fn bearer(&self) -> String {
        format!("Bearer {}", self.0)
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(…)")
    }
}

/// Why a pasted key was refused. The text names no part of the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    Empty,
    NotCapy,
    BadCharacter,
}

impl std::fmt::Display for KeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            KeyError::Empty => "no key given",
            KeyError::NotCapy => "that is not a Capy API key (they start with capy_)",
            KeyError::BadCharacter => "the key has a space or another character a key cannot have",
        })
    }
}

// ---------------------------------------------------------------- what the API sends

/// A thread's `status`.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Working,
    Waiting,
    Idle,
    Failed,
    Archived,
    /// A status Capy added after this rail: no row.
    #[default]
    #[serde(other)]
    Other,
}

/// The part of a `Thread` (`ThreadEncoded`) the rail reads.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Status,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub last_activity_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Capy marks the thread unread for the key's user.
    #[serde(default)]
    pub has_unreads: bool,
    /// The key's user is in the thread, not only able to see it.
    #[serde(default)]
    pub member: bool,
    /// Capy says the thread waits on the key's user: its `ask` says for what.
    #[serde(default, deserialize_with = "null_is_false")]
    pub needs_you: bool,
    #[serde(default)]
    pub ask: Option<ThreadAsk>,
}

/// `ThreadAsk`: what the thread waits on, when Capy says.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct ThreadAsk {
    /// Stable while the thread waits on this ask.
    #[serde(default)]
    pub key: Option<String>,
    /// `conversation` takes a typed reply; another kind (`environment`: a secret or a setting)
    /// is settled in Capy.
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

impl ThreadAsk {
    /// A typed reply from the rail settles it.
    fn takes_text(&self) -> bool {
        self.kind.as_deref().is_none_or(|k| k == "conversation")
    }
}

fn null_is_false<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Option::<bool>::deserialize(d)?.unwrap_or(false))
}

/// How far back the rail looks: an ask older than a week stays in Capy.
pub const WINDOW_MS: Millis = 7 * 24 * 3600 * 1000;

/// `at` (RFC 3339) is older than [`WINDOW_MS`] before `now`. An unreadable time is not.
pub fn older_than_window(at: &str, now: Millis) -> bool {
    crate::rex::parse_time(at).is_some_and(|t| now.saturating_sub(t) > WINDOW_MS)
}

/// One transcript entry (`Message`).
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
pub struct Message {
    pub id: String,
    pub source: String,
    #[serde(default)]
    pub text: String,
}

/// A thread as the feed read it, with its last assistant reply when it needs one.
#[derive(Clone, Debug, PartialEq)]
pub struct Fetched {
    pub thread: Thread,
    pub reply: Option<Message>,
}

/// A value that is `None` when it is not the shape the rail expects, so one odd thread does not
/// fail its page.
struct Lenient<T>(Option<T>);

impl<'de, T: serde::de::DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Lenient(serde_json::from_value(Value::deserialize(d)?).ok()))
    }
}

#[derive(Deserialize)]
#[serde(bound = "T: serde::de::DeserializeOwned")]
struct Page<T> {
    items: Vec<Lenient<T>>,
    #[serde(default)]
    cursor: Option<String>,
}

fn page<T: serde::de::DeserializeOwned>(text: &str, what: &str) -> Result<(Vec<T>, Option<String>), String> {
    let page: Page<T> = serde_json::from_str(text).map_err(|e| format!("Capy sent {what} the rail cannot read: {e}"))?;
    Ok((page.items.into_iter().filter_map(|t| t.0).collect(), page.cursor))
}

/// `GET /threads`: one page of threads, and the cursor of the next page (`None` on the last).
pub fn parse_threads(text: &str) -> Result<(Vec<Thread>, Option<String>), String> {
    page(text, "a thread list")
}

/// `GET /threads/{id}/messages`: one page of the transcript, and the cursor to read on from.
pub fn parse_messages(text: &str) -> Result<(Vec<Message>, Option<String>), String> {
    page(text, "a transcript")
}

/// `GET /projects`: project names by id, for the rows' subtitles.
pub fn parse_projects(text: &str) -> Result<BTreeMap<String, String>, String> {
    #[derive(Deserialize)]
    struct Project {
        id: String,
        name: String,
    }
    let (projects, _) = page::<Project>(text, "a project list")?;
    Ok(projects.into_iter().map(|p| (p.id, p.name)).collect())
}

/// The newest assistant reply in `messages`, oldest first as Capy sends them.
pub fn last_reply(messages: &[Message]) -> Option<&Message> {
    messages.iter().rev().find(|m| m.source == "assistant" && !m.text.trim().is_empty())
}

/// How a call failed, from its `_tag` body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApiError {
    Unauthorized,
    RateLimited { retry_after_s: Option<u64> },
    Other(String),
}

pub fn error(body: &str) -> ApiError {
    let Ok(v) = serde_json::from_str::<Value>(body) else { return ApiError::Other("an answer the rail cannot read".into()) };
    match v.get("_tag").and_then(Value::as_str) {
        Some("capy/Unauthorized") => ApiError::Unauthorized,
        Some("capy/RateLimited") => ApiError::RateLimited { retry_after_s: v.get("retryAfterSeconds").and_then(Value::as_u64) },
        Some(tag) => ApiError::Other(tag.to_owned()),
        None => ApiError::Other("an answer the rail cannot read".into()),
    }
}

// ---------------------------------------------------------------- what the rail sends

/// Where a row click goes. The API names no link to a thread, so it opens Capy's threads page.
pub fn link(_thread: &str) -> String {
    "https://capy.ai/threads".into()
}

/// The call that sends a typed reply to an idle thread: `POST /threads/{id}/message`, queued so
/// it never cuts a run that started meanwhile. `client_key` makes a retried send post once.
pub fn message(out: &Outgoing, client_key: &str) -> Result<Request, Refused> {
    let Outgoing::Answer { to: Reply { route: Route::Capy { thread, .. }, .. }, answer } = out else { return Err(Refused::OtherTool) };
    let plain = !thread.is_empty() && thread.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    plain.then_some(()).ok_or(Refused::BadId)?;
    let Answer::Text(text) = answer else { return Err(Refused::DoesNotFit) };
    let text = Some(text.trim()).filter(|t| !t.is_empty()).ok_or(Refused::Empty)?;
    Ok(Request { path: format!("/threads/{thread}/message"), body: json!({ "text": text, "delivery": "queue", "clientKey": client_key }) })
}

// ---------------------------------------------------------------- onto the board

/// What a thread's row is, or `None` for no row.
fn row_base(t: &Thread, now: Millis) -> Option<Base> {
    if t.archived || t.last_activity_at.as_deref().is_some_and(|at| older_than_window(at, now)) {
        return None;
    }
    match t.status {
        Status::Archived => None,
        Status::Failed if t.has_unreads || t.needs_you => Some(Base::Error),
        _ if t.needs_you => Some(Base::Idle),
        Status::Working | Status::Waiting if t.member => Some(Base::Running),
        _ => None,
    }
}

/// The id a reply answers: Capy's ask, else the assistant message it follows, else the thread's
/// last activity.
pub fn ask_id(f: &Fetched) -> String {
    if let Some(key) = f.thread.ask.as_ref().and_then(|a| a.key.clone()).filter(|k| !k.is_empty()) {
        return key;
    }
    match &f.reply {
        Some(m) => m.id.clone(),
        None => format!("{}@{}", f.thread.id, f.thread.last_activity_at.as_deref().unwrap_or_default()),
    }
}

/// Sets the whole Capy board from one poll. `answered`: asks the rail replied to, which stay off
/// while the thread still reads `idle` before the agent picks the reply up. `live`: the rail saw
/// these threads change (not its first poll), so a new ask alerts.
pub fn apply(board: &mut Board, threads: Vec<Fetched>, projects: &BTreeMap<String, String>, answered: &BTreeSet<String>, live: bool, now: Millis) {
    let mut keep = BTreeSet::new();
    for f in threads {
        let Some(base) = row_base(&f.thread, now) else { continue };
        let id = ask_id(&f);
        if base == Base::Idle && answered.contains(&id) {
            continue;
        }
        let t = &f.thread;
        let at = t.last_activity_at.as_deref().or(t.updated_at.as_deref()).and_then(crate::rex::parse_time).unwrap_or(now);
        let key = Key::new(Tool::Capy, t.id.clone());
        let Some(s) = board.entry(key.clone(), |k| Session::new(k.clone(), "", "", base, at, Jump::None)) else { continue };
        keep.insert(t.id.clone());
        s.title = t.title.as_deref().map(str::trim).filter(|t| !t.is_empty()).unwrap_or("Capy thread").to_owned();
        s.dir = t.project_id.as_ref().and_then(|p| projects.get(p)).cloned().unwrap_or_default();
        s.jump = Jump::Capy { thread: t.id.clone() };
        s.set_base(base, at);
        s.detail = (base == Base::Error).then(|| "The last run ended with an error".to_owned());
        if base != Base::Idle {
            s.asks.clear();
            continue;
        }
        if s.asks.iter().any(|a| a.id == id) {
            continue;
        }
        let text = t.ask.as_ref().and_then(|a| a.text.as_deref()).map(str::trim).filter(|t| !t.is_empty()).or(f.reply.as_ref().map(|m| last_paragraph(&m.text))).filter(|t| !t.is_empty());
        let summary = text.map_or_else(|| "Waiting for your reply".to_owned(), |t| t.chars().take(REPLY_CHARS).collect());
        let shape = Shape::Question { question: summary.clone(), field: String::new(), choices: vec![], custom: true };
        let reply = t.ask.as_ref().is_none_or(ThreadAsk::takes_text).then(|| Reply { route: Route::Capy { thread: t.id.clone(), ask: id.clone() }, shape });
        s.asks = vec![Ask { id, kind: AskKind::Input, summary, since: at, live, reply }];
    }
    for key in board.keys(Tool::Capy) {
        if !keep.contains(&key.id) {
            board.remove(&key);
        }
    }
}

/// A reply's last paragraph: a row shows two lines, and a reply ends with its question or result.
fn last_paragraph(text: &str) -> &str {
    text.rsplit("\n\n").map(str::trim).find(|p| !p.is_empty()).unwrap_or_default()
}

/// The thread needs you and Capy's ask has no text, so the rail reads its last reply instead.
pub fn wants_reply(t: &Thread, now: Millis) -> bool {
    row_base(t, now) == Some(Base::Idle) && t.ask.as_ref().and_then(|a| a.text.as_deref()).is_none_or(|x| x.trim().is_empty())
}

/// The thread waits on you or failed unread, within [`WINDOW_MS`].
pub fn needs_you(t: &Thread, now: Millis) -> bool {
    matches!(row_base(t, now), Some(Base::Idle | Base::Error))
}
