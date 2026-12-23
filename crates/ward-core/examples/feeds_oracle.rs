//! The reference for the Blood port of the board and its parsers in `blood/feeds`: reads one JSON
//! case per line, runs its steps on a fresh board, and prints everything the rail can see, one JSON
//! line each, so `scripts/feeds-parity` can compare the two.
//!
//! Case: `{"now", "steps": [{"do": "<step>", ..}]}`. Each step answers one value; the last answer is
//! the whole board.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};

use serde_json::{Value, json};
use ward_core::audit_v2::{self, AuditReport, AuditSource, AuditTally, Decision, OpenCodeRecord, Unscanned};
use ward_core::claude_hook::{self, Agent, Control, HookReply, HookRequest};
use ward_core::context::{self, Change, Context, DiffLine};
use ward_core::problem::{self, Unreachable};
use ward_core::t3::{self, Failure, Frame, Item, Thread};
use ward_core::{Answer, Ask, AskKind, Base, Board, Delivery, Health, Jump, Key, Outgoing, Problem, PromptTo, Reply, Route, Session, Shape, State, Tool, WaitLog};
use ward_core::{capy, claude, codex_hook, demo, folder_name, opencode, place_name, place_name_among, rex};

const TOOLS: [Tool; 7] = [Tool::OpenCode, Tool::Claude, Tool::Rex, Tool::T3, Tool::Codex, Tool::Demo, Tool::Capy];

fn tool(name: &str) -> Tool {
    TOOLS.into_iter().find(|t| t.label() == name).unwrap_or(Tool::OpenCode)
}

fn problem_json(p: &Problem) -> Value {
    json!({ "what": p.what, "fix": p.fix, "state": p.state })
}

fn route(r: &Route) -> Value {
    let (a, b) = match r {
        Route::OpenCode { session, request } => (session.as_str(), request.as_str()),
        Route::Claude { session, ask } | Route::Codex { session, ask } => (session.as_str(), ask.as_str()),
        Route::T3 { thread, request } => (thread.as_str(), request.as_str()),
        Route::Demo { ask } => ("", ask.as_str()),
        Route::Capy { thread, ask } => (thread.as_str(), ask.as_str()),
    };
    json!([r.tool().label(), a, b, r.request(), r.key().id])
}

fn shape(s: &Shape) -> Value {
    match s {
        Shape::Permission { always } => json!({ "always": always }),
        Shape::Question { question, field, choices, custom } => {
            json!({ "question": question, "field": field, "custom": custom, "choices": choices.iter().map(|c| json!([c.value, c.label])).collect::<Vec<_>>() })
        }
    }
}

fn jump(j: &Jump) -> Value {
    match j {
        Jump::None => json!(["none"]),
        Jump::OpenCode { session, dir } => json!(["opencode", session, dir]),
        Jump::ClaudeAttach { id, config } => json!(["attach", id, config]),
        Jump::ClaudeSession { session, cwd, pid, config } => json!(["claude", session, cwd, pid, config]),
        Jump::Rex { session, block } => json!(["rex", session, block]),
        Jump::T3 { thread } => json!(["t3", thread]),
        Jump::Codex { pid } => json!(["codex", pid]),
        Jump::Capy { thread } => json!(["capy", thread]),
    }
}

fn change(c: &Change) -> Value {
    let lines: Vec<Value> = c.lines.iter().map(diff_line).collect();
    json!({ "path": c.path, "lines": lines, "added": c.added, "removed": c.removed })
}

fn diff_line(l: &DiffLine) -> Value {
    match l {
        DiffLine::Same(t) => json!([" ", t]),
        DiffLine::Add(t) => json!(["+", t]),
        DiffLine::Del(t) => json!(["-", t]),
        DiffLine::Gap => json!(["gap"]),
        DiffLine::Hunk(t) => json!(["@@", t]),
    }
}

fn context_json(c: &Option<Context>) -> Value {
    c.as_ref().map_or(Value::Null, |c| json!({ "asked": c.asked, "said": c.said, "change": c.change.as_ref().map(change) }))
}

fn state(s: State) -> &'static str {
    match s {
        State::NeedsApproval => "approval",
        State::NeedsInput => "input",
        State::Error => "error",
        State::Running => "running",
        State::Done => "done",
        State::Idle => "idle",
    }
}

fn base(b: Base) -> &'static str {
    match b {
        Base::Idle => "idle",
        Base::Running => "running",
        Base::Done => "done",
        Base::Error => "error",
    }
}

/// What each sender makes of `out`: the call, or why it stays.
fn sent(out: &Outgoing) -> Value {
    let call = |r: Result<opencode::Request, opencode::Refused>| r.map_or_else(|e| json!(e.to_string()), |r| json!([r.path, r.body]));
    json!([
        out.tool().label(),
        call(opencode::request(out)),
        t3::command(out, "ward-1").unwrap_or_else(|e| json!(e.to_string())),
        call(capy::message(out, "ward-1")),
    ])
}

/// Every kind of answer to `reply`, through each sender and the hook.
fn answers(reply: &Reply) -> Value {
    let mut all = vec![
        Answer::Allow,
        Answer::AllowAlways,
        Answer::Deny { reason: None },
        Answer::Deny { reason: Some(" \u{a0}".into()) },
        Answer::Deny { reason: Some(" use cargo clean\n".into()) },
        Answer::Choose("not offered".into()),
        Answer::Text(" typed \u{2003}".into()),
        Answer::Text("\t".into()),
    ];
    if let Shape::Question { choices, .. } = &reply.shape {
        all.extend(choices.iter().map(|c| Answer::Choose(c.value.clone())));
    }
    let input = json!({ "questions": [1], "answers": "old" });
    all.into_iter()
        .map(|a| {
            let hook = claude_hook::hook_reply(reply, &a);
            let printed = hook.as_ref().ok().and_then(|r| claude_hook::decision(&input, r)).map(|t| serde_json::from_str::<Value>(&t).expect("JSON"));
            let hook = hook.map_or_else(|why| json!(why), |r| serde_json::to_value(r).expect("JSON"));
            json!([sent(&Outgoing::Answer { to: reply.clone(), answer: a }), hook, printed])
        })
        .collect()
}

fn ask(b: &Board, a: &Ask) -> Value {
    // The Red Zone category alone: the command's own kinds are the firewall's to compare.
    let danger = if a.destructive() { Value::Null } else { json!(a.danger(b)) };
    json!({
        "id": a.id, "approval": a.kind == AskKind::Approval, "summary": a.summary, "since": a.since, "live": a.live, "edits": a.edits_file(), "danger": danger,
        "change": claude_hook::change(b, &a.id).map(change),
        "reply": a.reply.as_ref().map(|r| json!([route(&r.route), shape(&r.shape), r.request(), answers(r)])),
    })
}

fn prompts(p: &PromptTo) -> Value {
    let at = match p {
        PromptTo::Claude { session, pid, config } => json!([session, pid, config]),
        other => json!([other.key().id]),
    };
    let to = |text: &str, delivery: Delivery| sent(&Outgoing::Prompt { to: p.clone(), text: text.into(), delivery });
    json!([at, to(" go on ", Delivery::Queue), to("now", Delivery::Steer { run: "run-1".into() }), to("now", Delivery::Steer { run: String::new() }), to(" ", Delivery::Queue)])
}

fn session(b: &Board, s: &Session) -> Value {
    json!({
        "tool": s.key.tool.label(), "id": s.key.id, "title": s.title, "dir": s.dir, "base": base(s.base), "state": state(s.state()), "since": s.since,
        "asks": s.asks.iter().map(|a| ask(b, a)).collect::<Vec<_>>(), "top": s.top_ask().map(|a| &a.id), "waiting": s.waiting_since(), "detail": s.detail,
        "jump": jump(&s.jump), "click": jump(&b.jump(s)), "stale": s.stale, "app": s.app, "pid": s.pid, "dismissed": s.dismissed, "summary": s.summary, "run": s.run,
        "denied": s.denied.as_ref().map(|d| json!([d.command, d.reason, d.line()])), "prompt": s.prompt.as_ref().map(prompts), "transcript": s.transcript,
    })
}

fn health(h: &Health) -> Value {
    match h {
        Health::Unknown => json!("unknown"),
        Health::Live { since } => json!(["live", since]),
        Health::Down { since, reason } => json!(["down", since, problem_json(reason)]),
        Health::Off { reason } => json!(["off", problem_json(reason)]),
    }
}

fn board(b: &mut Board, now: u64) -> Value {
    let id = |s: &Session| json!([s.key.tool.label(), s.key.id]);
    let mut sessions = Vec::new();
    for t in TOOLS {
        for k in b.keys(t) {
            sessions.push(session(b, b.get(&k).expect("listed")));
        }
    }
    let out = json!({
        "sessions": sessions, "rows": b.rows(now).into_iter().map(id).collect::<Vec<_>>(), "attention": b.attention(), "stale": b.stale_waits(),
        "next": b.next_decision().map(id), "problems": b.problems().into_iter().map(|(t, p)| json!([t.label(), problem_json(p)])).collect::<Vec<_>>(),
        "health": TOOLS.map(|t| json!([health(&b.health(t)), b.partial(t).map(problem_json)])), "no_summary": opencode::done_without_summary(b),
    });
    let (answered, dropped) = (b.take_answered(), claude_hook::take_dropped(b));
    json!([out, answered, dropped])
}

fn thread(t: &Thread) -> Value {
    json!([
        t.id, t.project_id, t.title, t.status, t.pending_runtime_request.as_ref().map(|p| json!([p.id, p.kind, p.created_at])),
        t.lineage.as_ref().and_then(|l| l.relationship_to_parent.clone()), t.worktree_path, t.latest_run_started_at, t.latest_run_completed_at, t.last_error,
        t.updated_at, t.archived_at, t.deleted_at, t.active_run_id
    ])
}

fn project(p: &t3::Project) -> Value {
    json!([p.id, p.title, p.workspace_root])
}

fn item(i: &Item) -> Value {
    match i {
        Item::Snapshot { sequence, projects, threads, authoritative } => json!(["snapshot", sequence, projects.iter().map(project).collect::<Vec<_>>(), threads.iter().map(thread).collect::<Vec<_>>(), authoritative]),
        Item::Thread { sequence, thread: t } => json!(["thread", sequence, thread(t)]),
        Item::Unreadable { sequence } => json!(["unreadable", sequence]),
        Item::ThreadRemoved { sequence, thread } => json!(["removed", sequence, thread]),
        Item::Project(p) => json!(["project", project(p)]),
        Item::ProjectRemoved(id) => json!(["project removed", id]),
        Item::Other => json!(["other"]),
    }
}

fn frame(f: &Frame) -> Value {
    match f {
        Frame::Chunk { request, items } => json!(["chunk", request, items.iter().map(item).collect::<Vec<_>>(), t3::last_sequence(items), t3::pending_requests(items)]),
        Frame::Exit { request, result: Ok(v) } => json!(["exit", request, v]),
        Frame::Exit { request, result: Err(e) } => json!(["failed", request, match e {
            Failure::AlreadyAnswered => "already answered",
            Failure::NoThread => "no thread",
            Failure::Other(why) => why,
        }]),
        Frame::Pong => json!(["pong"]),
        Frame::Ping => json!(["ping"]),
        Frame::Other => json!(["other"]),
    }
}

fn capy_thread(t: &capy::Thread, now: u64) -> Value {
    let status = match t.status {
        capy::Status::Working => "working",
        capy::Status::Waiting => "waiting",
        capy::Status::Idle => "idle",
        capy::Status::Failed => "failed",
        capy::Status::Archived => "archived",
        capy::Status::Other => "other",
    };
    json!([
        t.id, t.project_id, t.title, status, t.archived, t.last_activity_at, t.updated_at, t.has_unreads, t.member, t.needs_you,
        t.ask.as_ref().map(|a| json!([a.key, a.kind, a.text])), capy::wants_reply(t, now), capy::needs_you(t, now)
    ])
}

fn capy_message(m: &capy::Message) -> Value {
    json!([m.id, m.source, m.text])
}

/// One poll: every page of threads, one transcript for the threads that want a reply, the projects.
fn capy_poll(b: &mut Board, step: &Value, now: u64) -> Value {
    let mut said = Vec::new();
    let mut threads = Vec::new();
    for page in strs(step, "pages") {
        match capy::parse_threads(&page) {
            Ok((t, cursor)) => {
                said.push(json!([t.iter().map(|t| capy_thread(t, now)).collect::<Vec<_>>(), cursor]));
                threads.extend(t);
            }
            Err(e) => said.push(json!(e)),
        }
    }
    let reply = match capy::parse_messages(text(step, "messages")) {
        Ok((m, cursor)) => {
            let last = capy::last_reply(&m).cloned();
            said.push(json!([m.iter().map(capy_message).collect::<Vec<_>>(), cursor, last.as_ref().map(capy_message)]));
            last
        }
        Err(e) => {
            said.push(json!(e));
            None
        }
    };
    let projects = capy::parse_projects(text(step, "projects")).unwrap_or_else(|e| {
        said.push(json!(e));
        BTreeMap::new()
    });
    let fetched: Vec<capy::Fetched> = threads.into_iter().map(|t| capy::Fetched { reply: if capy::wants_reply(&t, now) { reply.clone() } else { None }, thread: t }).collect();
    said.push(json!(fetched.iter().map(capy::ask_id).collect::<Vec<_>>()));
    let answered: BTreeSet<String> = strs(step, "answered").into_iter().collect();
    capy::apply(b, fetched, &projects, &answered, step["live"] == json!(true), now);
    json!(said)
}

fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or_default()
}

fn opt(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_owned)
}

fn strs(v: &Value, k: &str) -> Vec<String> {
    v.get(k).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

fn field(v: &Value, k: &str) -> Value {
    v.get(k).cloned().unwrap_or(Value::Null)
}

/// One hook line, as the rail's server reads it.
fn hook(b: &mut Board, step: &Value, now: u64) -> Value {
    let line = text(step, "line");
    let Ok(req) = serde_json::from_str::<HookRequest>(line) else { return json!("unread") };
    let id = text(step, "id");
    let arrival = match req.agent {
        Agent::Claude => claude_hook::arrive(b, &req, id, now),
        Agent::Codex => codex_hook::arrive(b, &req, id, now, &|c| c.lines.len() < 12),
    };
    json!([format!("{arrival:?}"), serde_json::to_value(&req).expect("JSON")])
}

fn wait_log(l: &WaitLog, day: u32) -> Value {
    json!([l.day, l.waits, l.count(day), if l.waits.iter().all(|w| *w < 1 << 62) { l.median(day) } else { None }, serde_json::from_str::<Value>(&l.to_json()).expect("JSON")])
}

fn audit(step: &Value) -> Value {
    let since = step.get("since").and_then(Value::as_u64).unwrap_or(0);
    let decision = |k: &str| Decision::ALL.into_iter().find(|d| d.key() == k).unwrap_or(Decision::Unknown);
    let (mut claude, mut codex, mut open) = (AuditTally::new(AuditSource::ClaudeCode), AuditTally::new(AuditSource::Codex), AuditTally::new(AuditSource::OpenCode));
    for f in strs(step, "claude") {
        let mut one = AuditTally::new(AuditSource::ClaudeCode);
        audit_v2::scan_claude_jsonl("file", &f, since, &mut one);
        claude.merge(one);
    }
    for f in strs(step, "codex") {
        audit_v2::scan_codex_jsonl("file", &f, since, &mut codex);
    }
    let records: Vec<OpenCodeRecord> = list(step, "opencode")
        .iter()
        .map(|r| OpenCodeRecord { session_id: text(r, "session").into(), tool: text(r, "tool").into(), input: field(r, "input"), cwd: text(r, "cwd").into(), time_ms: r.get("at").and_then(Value::as_u64).unwrap_or(0), decision: decision(text(r, "decision")) })
        .collect();
    audit_v2::scan_opencode_records(&records, since, &mut open);
    let incomplete = step.get("unscanned").and_then(Value::as_u64).map(|n| Unscanned { source: AuditSource::Codex, files: n as usize }).into_iter().collect();
    let report = AuditReport { days: 30, tallies: vec![claude, codex, open], notes: strs(step, "notes"), incomplete };
    let home = opt(step, "home");
    let read = |t: String| serde_json::from_str::<Value>(&t).expect("JSON");
    json!([report.render_text(true, home.as_deref()), read(report.render_json(true, home.as_deref())), report.render_text(false, None), read(report.render_json(false, None))])
}

fn step(b: &mut Board, step: &Value, now: u64) -> Value {
    let (t, id) = (text(step, "text"), text(step, "id"));
    match text(step, "do") {
        "opencode line" => opencode::apply_line(b, t, now),
        "opencode event" => opencode::apply_event(b, &field(step, "event"), now),
        "opencode info" => return json!(opencode::apply_info(b, &field(step, "info"), now).map(|s| s.key.id.clone())),
        "opencode reconcile" => {
            let details: Vec<_> = list(step, "details").iter().map(|d| opencode::Detail { info: field(d, "info"), permissions: field(d, "permissions"), forms: field(d, "forms") }).collect();
            opencode::reconcile(b, &field(step, "active"), &details, now);
        }
        "opencode summary" => {
            opencode::apply_summary(b, id, &field(step, "messages"));
            return json!(opencode::last_brief(&field(step, "messages")));
        }
        "opencode context" => return context_json(&context::from_opencode(&field(step, "messages"), step.get("source"), text(step, "dir"))),
        "rex line" => rex::apply_line(b, t, now),
        "rex reconcile" => {
            let blocks: Vec<_> = list(step, "blocks").iter().map(|x| rex::BlockSnapshot { session: text(x, "session").into(), block: text(x, "block").into(), process: field(x, "process"), status: field(x, "status") }).collect();
            rex::reconcile(b, &blocks, now);
        }
        "rex cli" => {
            let v = field(step, "value");
            let pids = rex::process_pids(&v);
            let blocks = [rex::BlockPids { session: "s".into(), block: "b".into(), pids: pids.clone() }];
            return json!([rex::sessions(&v), rex::blocks(&v), pids, rex::block_for_chain(&[7, 8256], &blocks).as_ref().map(jump)]);
        }
        "claude" => {
            let reads: Vec<_> = list(step, "reads").iter().map(|r| (opt(r, "config"), opt(r, "out").ok_or_else(|| text(r, "error").to_owned()))).collect();
            let hidden: BTreeSet<String> = strs(step, "hidden").into_iter().collect();
            return json!(claude::apply_snapshots_hiding(b, &reads, &hidden, now).err().map(|e| e.to_string()));
        }
        "claude config dirs" => {
            let found: Vec<(String, bool)> = strs(step, "found").into_iter().map(|n| (n.trim_start_matches('!').to_owned(), !n.starts_with('!'))).collect();
            return json!(claude::config_dirs(text(step, "home"), step.get("env").and_then(Value::as_str), &found));
        }
        "claude session file" => return json!(claude::session_file(t).map(|f| json!([f.session_id, f.entrypoint, f.status]))),
        "claude context" => return context_json(&context::from_claude_transcript(t)),
        "claude change" => return json!(context::claude_change(text(step, "tool"), &field(step, "input"), text(step, "cwd")).as_ref().map(change)),
        "hook" => return hook(b, step, now),
        "hook answered" => claude_hook::answered(b, id, step["rejected"] == json!(true), now),
        "hook closed" => claude_hook::closed(b, id),
        "hook reply" => return json!(serde_json::from_str::<HookReply>(t).ok().map(|r| serde_json::to_value(r).expect("JSON"))),
        "control" => return json!(serde_json::from_str::<Control>(t).ok().map(|c| serde_json::to_value(c).expect("JSON"))),
        "codex context" => return context_json(&context::from_codex_rollout(t)),
        "codex index" => return json!([codex_hook::thread_name(t, id), codex_hook::terminal_session(t)]),
        "codex patch" => return json!(codex_hook::patch_change(t, text(step, "cwd")).as_ref().map(change)),
        "t3" => {
            let frames = match t3::parse_message(t) {
                Ok(f) => f,
                Err(e) => return json!(e),
            };
            let said = json!(frames.iter().map(frame).collect::<Vec<_>>());
            for f in frames {
                if let Frame::Chunk { items, .. } = f {
                    t3::apply(b, items, now);
                }
            }
            return said;
        }
        "t3 detail" => t3::apply_detail(b, text(step, "thread"), id, &field(step, "value")),
        "t3 context" => return context_json(&t3::context(&field(step, "value"), id)),
        "t3 frames" => {
            let read = |t: String| serde_json::from_str::<Value>(&t).expect("JSON");
            return json!([read(t3::ack(id)), read(t3::subscribe(None)), read(t3::subscribe(Some(now))), read(t3::detail_request("2", t, id)), read(t3::projection_request(id, t)), t3::link(t, id)]);
        }
        "capy" => return capy_poll(b, step, now),
        "capy error" => {
            return match capy::error(t) {
                capy::ApiError::Unauthorized => json!("unauthorized"),
                capy::ApiError::RateLimited { retry_after_s } => json!(["limited", retry_after_s]),
                capy::ApiError::Other(why) => json!(["other", why]),
            };
        }
        "capy key" => return capy::ApiKey::parse(t).map_or_else(|e| json!(e.to_string()), |k| json!([k.expose(), k.bearer(), format!("{k:?}")])),
        "capy window" => return json!(capy::older_than_window(t, now)),
        "health" => {
            let reason = if step["fixable"] == json!(true) { problem::rex_missing() } else { Problem::from(t) };
            let h = match text(step, "health") {
                "live" => Health::Live { since: now },
                "down" => Health::Down { since: now, reason },
                "off" => Health::Off { reason },
                _ => Health::Unknown,
            };
            b.set_health(tool(text(step, "tool")), h);
        }
        "report" => {
            let base = match text(step, "base") {
                "running" => Base::Running,
                "done" => Base::Done,
                "error" => Base::Error,
                _ => Base::Idle,
            };
            let key = Key::new(tool(text(step, "tool")), id);
            let Some(s) = b.entry(key, |k| Session::new(k.clone(), "t", "/w", base, now, Jump::None)) else { return Value::Null };
            s.set_base(base, now);
            s.pid = step.get("pid").and_then(Value::as_u64).map(|p| p as u32);
            let kind = match text(step, "ask") {
                "approval" => Some(AskKind::Approval),
                "input" => Some(AskKind::Input),
                _ => None,
            };
            s.asks = kind.map(|kind| Ask { id: format!("a{id}"), kind, summary: t.to_owned(), since: now, live: true, reply: None }).into_iter().collect();
        }
        "dismiss" => b.dismiss(&Key::new(tool(text(step, "tool")), id)),
        "forget" => b.forget(Key::new(tool(text(step, "tool")), id)),
        "restore" => b.restore(&Key::new(tool(text(step, "tool")), id)),
        "demo" => demo::show(b, now),
        "demo answer" => return json!([demo::answer(b, id, &Answer::Deny { reason: opt(step, "text") }, now), context_json(&Some(demo::context()))]),
        "brief" => return json!(opencode::brief(t)),
        "place" => {
            let paths = strs(step, "paths");
            return json!([place_name(t), folder_name(t), place_name_among(t, paths.iter().map(String::as_str)), rex::session_label(t, t)]);
        }
        "diff" => return json!(context::diff(t, text(step, "new")).iter().map(diff_line).collect::<Vec<_>>()),
        "shows" => return json!(claude_hook::shows_as_is(t)),
        "problem" => {
            let all = [problem::opencode_no_service(), problem::opencode_bad_service_file(), problem::opencode_not_local(t), problem::claude_missing(), problem::rex_missing(), problem::t3_missing(), problem::t3_not_running(), problem::t3_not_local(t), problem::t3_no_token(t)];
            let why = [Unreachable::Refused, Unreachable::TimedOut, Unreachable::Unauthorized, Unreachable::Status(503)];
            return json!([all.iter().map(problem_json).collect::<Vec<_>>(), why.into_iter().map(|w| problem_json(&problem::opencode_unreachable(t, w))).collect::<Vec<_>>()]);
        }
        "waits" => {
            let day = step.get("day").and_then(Value::as_u64).unwrap_or(0) as u32;
            let mut l = WaitLog::from_json(t);
            let read = wait_log(&l, day);
            l.record(day, now);
            return json!([read, wait_log(&l, day)]);
        }
        "audit" => return audit(step),
        "audit call" => {
            let (name, input, cwd) = (text(step, "tool"), field(step, "input"), text(step, "cwd"));
            let found: Vec<Value> = audit_v2::findings(name, &input, cwd).iter().map(|f| json!([f.kind.key(), f.kind.label(), f.label])).collect();
            let signal = match audit_v2::classify_audit_event(name, &input, cwd) {
                audit_v2::AuditSignal::Harmless => "harmless",
                audit_v2::AuditSignal::Other => "other",
                audit_v2::AuditSignal::Danger(k) => k.key(),
            };
            return json!([audit_v2::tracked(name), found, signal]);
        }
        "redact" => return json!(audit_v2::redact(t, step.get("home").and_then(Value::as_str))),
        "patch paths" => return json!(audit_v2::patch_paths(t)),
        other => panic!("no step {other:?}"),
    }
    Value::Null
}

fn main() {
    let (stdin, mut out) = (std::io::stdin().lock(), std::io::BufWriter::new(std::io::stdout().lock()));
    for line in stdin.lines() {
        let case: Value = serde_json::from_str(&line.expect("stdin is UTF-8")).expect("one JSON case per line");
        let mut b = Board::default();
        let mut now = case["now"].as_u64().unwrap_or(0);
        let mut said = Vec::new();
        for s in list(&case, "steps") {
            now = s.get("now").and_then(Value::as_u64).unwrap_or(now + 1);
            said.push(step(&mut b, s, now));
        }
        said.push(board(&mut b, now));
        writeln!(out, "{}", Value::from(said)).expect("stdout is open");
    }
}
