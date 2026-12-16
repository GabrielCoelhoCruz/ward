//! The control actions against the running OpenCode service (v2.4.4), through the rail's own
//! sender (`feeds::send`) and the parser its feed uses (`opencode::reconcile` on
//! `feeds::session_detail`). Setup goes through `opencode api`. Only the message test starts a
//! run (on a free model), and it stops the run once the message is stored.
//!
//! ```sh
//! cargo test -p ward-app --test live_opencode -- --ignored --test-threads=1 --nocapture
//! ```

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ward_app::feeds::{self, find_bin};
use ward_core::{Answer, Board, Choice, Key, Outgoing, PromptTo, Reply, Route, Shape, Tool, opencode};
use serde_json::{Value, json};

fn oc_api(args: &[&str]) -> Value {
    let out = Command::new(find_bin("opencode")).arg("api").args(args).stdin(Stdio::null()).output().expect("opencode api");
    assert!(out.status.success(), "opencode api {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
}

/// A session in a fresh folder whose `opencode.json` makes shell commands ask. Deleted, with its
/// folder, when the test ends, passed or not.
struct TestSession {
    id: String,
    dir: PathBuf,
}

impl TestSession {
    fn new(name: &str) -> Self {
        Self::in_dir(name, std::env::temp_dir().join(format!("ward-{name}-{}", std::process::id())))
    }

    /// A session in a fresh git repo under /tmp: OpenCode gives it a project of its own, so a
    /// rule saved there never reaches OpenCode's global project.
    fn in_repo(name: &str) -> Self {
        let dir = PathBuf::from(format!("/tmp/ward-{name}-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        std::fs::create_dir_all(&dir).unwrap();
        for args in [&["init", "-q"][..], &["-c", "user.name=rail", "-c", "user.email=rail@example.invalid", "commit", "-q", "--allow-empty", "-m", "init"]] {
            let ok = Command::new("git").args(args).current_dir(&dir).stdin(Stdio::null()).status().expect("git").success();
            assert!(ok, "git {args:?} in {}", dir.display());
        }
        Self::in_dir(name, dir)
    }

    fn in_dir(name: &str, dir: PathBuf) -> Self {
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("opencode.json"), r#"{"permission":{"bash":"ask"}}"#).unwrap();
        let dir = dir.canonicalize().unwrap();
        let body = json!({
            "title": format!("rail e2e {name}"),
            "location": { "directory": dir },
            // A free model, in case the prompt test starts a run before the interrupt.
            "model": { "providerID": "opencode", "id": "deepseek-v4.1-flash-free" },
        });
        let created = oc_api(&["POST", "/api/session", "-d", &body.to_string()]);
        let id = created.pointer("/data/id").and_then(Value::as_str).expect("session id").to_owned();
        eprintln!("{name}: session {id} in {}", dir.display());
        Self { id, dir }
    }

    fn get(&self, rest: &str) -> Value {
        oc_api(&["GET", &format!("/api/session/{}{rest}", self.id)])
    }
}

impl Drop for TestSession {
    fn drop(&mut self) {
        let path = format!("/api/session/{}", self.id);
        let out = Command::new(find_bin("opencode")).args(["api", "DELETE", &path]).stdin(Stdio::null()).output();
        eprintln!("cleanup: DELETE {path}: {:?}", out.map(|o| o.status));
        std::fs::remove_dir_all(&self.dir).ok();
    }
}

/// The question tool's shape: one string field whose description is the question.
fn create_form(s: &TestSession) -> String {
    let form = json!({
        "title": "Questions",
        "fields": [{
            "key": "edge", "type": "string",
            "description": "Should the rail start on the left or the right screen edge?",
            "options": [{ "value": "left", "label": "Left" }, { "value": "right", "label": "Right" }],
        }],
    });
    let created = oc_api(&["POST", &format!("/api/session/{}/form", s.id), "-d", &form.to_string()]);
    created.pointer("/data/id").and_then(Value::as_str).expect("form id").to_owned()
}

/// The board the feed builds from this session after a resync.
fn feed_board(s: &TestSession) -> Board {
    let detail = feeds::session_detail(&s.id).expect("the feed's detail read");
    let mut board = Board::default();
    opencode::reconcile(&mut board, &json!({ "data": {} }), &[detail], 1);
    board
}

#[test]
#[ignore = "creates and deletes sessions on the OpenCode service"]
fn a_question_row_carries_its_choices_and_a_click_answers_it() {
    let s = TestSession::new("choose");
    let form = create_form(&s);

    // (d) The feed's parser turns the service's form into a row the rail can answer in one click.
    let board = feed_board(&s);
    let row = board.get(&Key::new(Tool::OpenCode, s.id.clone())).expect("the session's row");
    let reply = row.top_ask().and_then(|a| a.reply.clone()).expect("a reply target");
    let choices = vec![Choice { value: "left".into(), label: "Left".into() }, Choice { value: "right".into(), label: "Right".into() }];
    let shape = Shape::Question { question: "Should the rail start on the left or the right screen edge?".into(), field: "edge".into(), choices, custom: false };
    assert_eq!(reply, Reply { route: Route::OpenCode { session: s.id.clone(), request: form.clone() }, shape });
    eprintln!("choose: the row for {form} offers Left and Right");

    // (a) The rail's sender answers it with the option's value.
    feeds::send(&Outgoing::Answer { to: reply.clone(), answer: Answer::Choose("right".into()) }).expect("the rail's answer");
    let got = s.get(&format!("/form/{form}"));
    eprintln!("choose: GET form -> {}", got.pointer("/data/state").unwrap_or(&got));
    assert_eq!(got.pointer("/data/state/status").and_then(Value::as_str), Some("answered"), "{got}");
    assert_eq!(got.pointer("/data/state/answer"), Some(&json!({ "edge": "right" })), "{got}");
    // A second answer to the same form is the "already answered" the row shows.
    assert_eq!(feeds::send(&Outgoing::Answer { to: reply, answer: Answer::Choose("left".into()) }), Err(feeds::ReplyError::AlreadyAnswered));
}

#[test]
#[ignore = "creates and deletes sessions on the OpenCode service"]
fn deny_with_a_reason_answers_the_permission() {
    let s = TestSession::new("deny");
    // The service loads the folder's `opencode.json` on first use; until then a request may not ask.
    let start = Instant::now();
    let request = loop {
        let created = oc_api(&["POST", &format!("/api/session/{}/permission", s.id), "-d", r#"{"action":"shell","resources":["rm -rf build"]}"#]);
        let effect = created.pointer("/data/effect").and_then(Value::as_str).unwrap_or_default().to_owned();
        if effect == "ask" {
            break created.pointer("/data/id").and_then(Value::as_str).expect("request id").to_owned();
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no pending request: effect {effect}");
        std::thread::sleep(Duration::from_millis(300));
    };
    let pending = |s: &TestSession| s.get("/permission").get("data").and_then(Value::as_array).cloned().unwrap_or_default();
    assert!(pending(&s).iter().any(|p| p["id"] == request.as_str()), "the request waits");

    // The feed gives the row a permission target; the rail denies it with a reason.
    let board = feed_board(&s);
    let ask = board.get(&Key::new(Tool::OpenCode, s.id.clone())).and_then(|r| r.top_ask().cloned()).expect("the ask");
    let to = ask.reply.expect("a reply target");
    assert_eq!(to, Reply::opencode_permission(s.id.clone(), request.clone(), vec![]));
    feeds::send(&Outgoing::Answer { to, answer: Answer::Deny { reason: Some("use cargo clean instead".into()) } }).expect("the rail's deny");
    let left = pending(&s);
    eprintln!("deny: {request} denied with a reason; pending now {left:?}");
    assert!(left.iter().all(|p| p["id"] != request.as_str()), "the request left the pending list: {left:?}");
}

/// A permission on a session that is not running (it waits in `/api/permission/request`, not in
/// `/api/session/active`), read by the feed's own resync as a rail that starts now reads it.
#[test]
#[ignore = "creates and deletes sessions on the OpenCode service"]
fn an_ask_on_an_idle_session_shows_when_the_rail_starts() {
    let s = TestSession::new("idle-ask");
    let request = create_permission(&s, "rm -rf build");
    let active = oc_api(&["GET", "/api/session/active"]);
    assert!(active.pointer(&format!("/data/{}", s.id)).is_none(), "the session is idle: {active}");

    let board = feeds::snapshot();
    let row = board.get(&Key::new(Tool::OpenCode, s.id.clone())).expect("the idle session's row");
    eprintln!("idle-ask: row {:?} in {:?}, ask {:?}", row.title, row.dir, row.top_ask().map(|a| &a.summary));
    assert_eq!(row.top_ask().map(|a| a.id.as_str()), Some(request.as_str()));
    assert_eq!(row.title, "rail e2e idle-ask");
    assert_eq!(PathBuf::from(&row.dir), s.dir);
}

/// A shell permission on `s` for `command`, once the service has loaded the folder's config.
fn create_permission(s: &TestSession, command: &str) -> String {
    let body = json!({ "action": "shell", "resources": [command] });
    let start = Instant::now();
    loop {
        let (id, effect) = raise(s, &body);
        if effect == "ask" {
            return id;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no pending request: effect {effect}");
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// Raises the permission `body` on `s`: its request id, and the service's effect (`ask` waits,
/// `allow` runs without asking).
fn raise(s: &TestSession, body: &Value) -> (String, String) {
    let created = oc_api(&["POST", &format!("/api/session/{}/permission", s.id), "-d", &body.to_string()]);
    let field = |k: &str| created.pointer(&format!("/data/{k}")).and_then(Value::as_str).unwrap_or_default().to_owned();
    (field("id"), field("effect"))
}

/// Deletes the rules saved in a project when the test ends, passed or not.
struct SavedRules(String);

impl SavedRules {
    fn list(&self) -> Vec<Value> {
        let saved = oc_api(&["GET", &format!("/api/permission/saved?projectID={}", self.0)]);
        saved.get("data").and_then(Value::as_array).into_iter().flatten().filter(|r| r["projectID"] == self.0.as_str()).cloned().collect()
    }
}

impl Drop for SavedRules {
    fn drop(&mut self) {
        for rule in self.list() {
            let path = format!("/api/permission/saved/{}", rule["id"].as_str().unwrap_or_default());
            let out = Command::new(find_bin("opencode")).args(["api", "DELETE", &path]).stdin(Stdio::null()).output();
            eprintln!("cleanup: DELETE {path} ({} {}): {:?}", rule["action"], rule["resource"], out.map(|o| o.status));
        }
    }
}

/// "Always" from the rail saves OpenCode's own rule: the row offers the request's `save`
/// patterns, the rail's sender answers `always`, and the next matching command runs without
/// asking. The session lives in a throwaway git repo, so the rule lands in that repo's project,
/// and the test deletes it.
#[test]
#[ignore = "creates and deletes a session and a saved permission on the OpenCode service"]
fn allow_always_saves_a_rule_that_lets_the_next_matching_command_run() {
    let s = TestSession::in_repo("always");
    let project = s.get("").pointer("/data/projectID").and_then(Value::as_str).expect("the session's project").to_owned();
    // A folder that is not a repo falls in OpenCode's global project.
    let global = TestSession::new("always-global").get("").pointer("/data/projectID").and_then(Value::as_str).map(str::to_owned);
    eprintln!("always: project {project}; global project {global:?}");
    assert_ne!(Some(project.as_str()), global.as_deref(), "the repo has a project of its own");
    let rules = SavedRules(project);
    assert!(rules.list().is_empty(), "a fresh repo starts with no saved rules");

    let body = |command: &str| json!({ "action": "shell", "resources": [command], "save": ["echo *"] });
    let start = Instant::now();
    let request = loop {
        let (id, effect) = raise(&s, &body("echo rail-always-1"));
        if effect == "ask" {
            break id;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "no pending request: effect {effect}");
        std::thread::sleep(Duration::from_millis(300));
    };

    // The feed's row offers the request's patterns.
    let board = feed_board(&s);
    let to = board.get(&Key::new(Tool::OpenCode, s.id.clone())).and_then(|r| r.top_ask()).and_then(|a| a.reply.clone()).expect("a reply target");
    assert_eq!(to, Reply::opencode_permission(s.id.clone(), request.clone(), vec!["echo *".into()]));

    feeds::send(&Outgoing::Answer { to, answer: Answer::AllowAlways }).expect("the rail's always");
    let saved = rules.list();
    eprintln!("always: {request} answered always; saved in the project: {saved:?}");
    assert_eq!(saved.iter().map(|r| (r["action"].as_str(), r["resource"].as_str())).collect::<Vec<_>>(), [(Some("shell"), Some("echo *"))]);

    // A second matching command runs without asking; another command still asks.
    let (_, second) = raise(&s, &body("echo rail-always-2"));
    eprintln!("always: echo rail-always-2 -> {second}");
    assert_eq!(second, "allow");
    let (other, third) = raise(&s, &json!({ "action": "shell", "resources": ["ls"], "save": ["ls *"] }));
    eprintln!("always: ls -> {third}");
    assert_eq!(third, "ask", "the rule covers only echo");
    oc_api(&["POST", &format!("/api/session/{}/permission/{other}/reply", s.id), "-d", r#"{"decision":"reject"}"#]);
}

#[test]
#[ignore = "creates and deletes sessions on the OpenCode service"]
fn a_message_reaches_the_session() {
    let s = TestSession::new("prompt");
    let text = format!("ward e2e message {}", std::process::id());
    feeds::send(&Outgoing::Prompt { to: PromptTo::OpenCode { session: s.id.clone() }, text: text.clone(), delivery: ward_core::Delivery::Queue }).expect("the rail's message");
    // The message lands in the history once the run it starts takes it, then the run stops.
    let start = Instant::now();
    let stored = loop {
        let messages = s.get("/message?limit=50&order=asc");
        if messages.to_string().contains(&text) {
            break start.elapsed();
        }
        assert!(start.elapsed() < Duration::from_secs(15), "the user message is in GET /message within 15 s: {messages}");
        std::thread::sleep(Duration::from_millis(200));
    };
    oc_api(&["POST", &format!("/api/session/{}/interrupt", s.id), "-d", "{}"]);
    let messages = s.get("/message?limit=50&order=asc");
    let user = messages["data"].as_array().into_iter().flatten().find(|m| m.to_string().contains(&text)).cloned().unwrap_or_default();
    eprintln!("prompt: stored after {stored:?}, after the interrupt: type {} {}", user["type"], user.to_string().chars().take(160).collect::<String>());
    assert_eq!(user["type"], "user", "{messages}");
    // A message to a session that does not exist says so.
    let gone = Outgoing::Prompt { to: PromptTo::OpenCode { session: "ses_doesnotexist0000000000000".into() }, text: "hi".into(), delivery: ward_core::Delivery::Queue };
    let err = feeds::send(&gone).unwrap_err();
    eprintln!("prompt: to a missing session -> {err}");
    assert!(matches!(err, feeds::ReplyError::Failed(_)), "{err}");
}

/// The summary of a finished session, read the way the feed reads it when the session is done
/// (`feeds::session_summary`: the service's URL and password, `GET .../message?limit=5&type=
/// assistant`, `opencode::last_brief`), against the same messages read through `opencode api`.
/// Uses a session that already finished; no model runs. `POST /api/session/{id}/synthetic`
/// adds a "synthetic" message, not an assistant answer, so it cannot stand in for one.
#[test]
#[ignore = "reads the OpenCode service's finished sessions"]
fn a_finished_session_gives_the_first_sentence_of_its_last_answer() {
    let sessions = oc_api(&["GET", "/api/session?limit=50"]);
    let finished: Vec<String> = sessions
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|s| s.get("outcome").and_then(Value::as_str) == Some("succeeded"))
        .filter_map(|s| s.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect();
    assert!(!finished.is_empty(), "no finished session on this service to read");

    let mut checked = 0;
    for id in finished.iter().take(5) {
        let messages = oc_api(&["GET", &format!("/api/session/{id}/message?limit=5&type=assistant")]);
        let Some(expected) = opencode::last_brief(&messages) else { continue };
        let raw = messages.pointer("/data/0/content/0/text").and_then(Value::as_str).unwrap_or_default();
        let summary = feeds::session_summary(id).expect("the feed's fetch");
        eprintln!("summary: {id}: {summary:?}\n  answer starts: {:?}", raw.chars().take(120).collect::<String>());
        assert_eq!(summary.as_deref(), Some(expected.as_str()));
        assert!(!expected.contains('\n') && expected.chars().count() <= opencode::BRIEF_CHARS, "{expected}");
        checked += 1;
    }
    assert!(checked > 0, "no finished session with a final answer among {finished:?}");
}

/// Two parallel edits of one file: each permission request's row shows its own call's diff
/// (`context_feed::load`, what the rail runs for each ask), never the other's. A free model makes
/// the edits in a throwaway repo; the test answers each request once and deletes the session.
#[test]
#[ignore = "runs a free model on a throwaway OpenCode session"]
fn each_edit_request_shows_its_own_call_s_diff_when_one_turn_edits_a_file_twice() {
    let s = TestSession::in_repo("twoedits");
    std::fs::write(s.dir.join("opencode.json"), r#"{"permission":{"edit":"ask"}}"#).unwrap();
    std::fs::write(s.dir.join("a.txt"), (1..=30).map(|i| format!("line {i}\n")).collect::<String>()).unwrap();
    let prompt = "In a.txt, use the edit tool twice, in parallel in one message: change 'line 3' to 'LINE THREE', and change 'line 27' to 'LINE TWENTY-SEVEN'. Do not read the file first; do nothing else.";
    oc_api(&["POST", &format!("/api/session/{}/prompt", s.id), "-d", &json!({ "text": prompt }).to_string()]);

    let mut seen: Vec<(String, String, String)> = Vec::new();
    let start = Instant::now();
    while seen.len() < 2 && start.elapsed() < Duration::from_secs(150) {
        let pending = s.get("/permission").get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        let Some(request) = pending.into_iter().find(|p| !seen.iter().any(|(id, ..)| Some(id.as_str()) == p["id"].as_str())) else {
            std::thread::sleep(Duration::from_millis(500));
            continue;
        };
        let id = request["id"].as_str().unwrap().to_owned();
        // The call the request names, read from the service: what its row must show.
        let (message, part) = (request.pointer("/source/messageID").and_then(Value::as_str).expect("source"), request.pointer("/source/id").and_then(Value::as_str).expect("source"));
        let stored = s.get(&format!("/message/{message}"));
        let call = stored.pointer("/data/content").and_then(Value::as_array).into_iter().flatten().find(|p| p["id"] == part).cloned().expect("the named call");
        let (old, new) = (call.pointer("/state/input/oldString").and_then(Value::as_str).unwrap().to_owned(), call.pointer("/state/input/newString").and_then(Value::as_str).unwrap().to_owned());
        let siblings = stored.pointer("/data/content").and_then(Value::as_array).into_iter().flatten().filter(|p| p["type"] == "tool" && p["name"] == "edit").count();

        // The rail's row for this request, and the context its loader reads.
        let mut board = Board::default();
        opencode::apply_event(&mut board, &json!({ "type": "permission.asked", "data": request }), 1);
        let row = board.get(&Key::new(Tool::OpenCode, s.id.clone())).expect("a row").clone();
        assert_eq!(row.top_ask().map(|a| a.id.as_str()), Some(id.as_str()));
        let change = ward_app::context_feed::load(&row).and_then(|c| c.change).expect("this request's diff");
        let lines: Vec<String> = change.lines.iter().map(|l| format!("{l:?}")).collect();
        eprintln!("twoedits: {id} names {message}/{part} ({siblings} edit calls in that message) -> {} {lines:?}", change.path);
        assert_eq!(change.lines, vec![ward_core::context::DiffLine::Del(old.clone()), ward_core::context::DiffLine::Add(new.clone())], "{id}");
        seen.push((id.clone(), old, new));
        oc_api(&["POST", &format!("/api/session/{}/permission/{id}/reply", s.id), "-d", r#"{"decision":"once"}"#]);
    }
    oc_api(&["POST", &format!("/api/session/{}/interrupt", s.id), "-d", "{}"]);
    assert_eq!(seen.len(), 2, "two edit requests: {seen:?}");
    assert_ne!(seen[0].1, seen[1].1, "two different calls, each with its own diff");
}
