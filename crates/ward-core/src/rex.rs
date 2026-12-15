//! Rex feed: Program Status Protocol records (OSC 7501,
//! https://www.superlogical.com/rex/docs/build/program-status.md) as the Rex server reports them,
//! from `rex events --all --json` lines and a resync from `rex block call program_status` and
//! `process` per block after each (re)connect. Shapes are from Rex 1.0.1-preview.1.
//!
//! One record is one row, keyed by its block id and record id. The terminal already drops
//! `working` and `blocked` records when a program exits or a prompt starts, and says so with
//! `program_status_removed`.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::{Ask, AskKind, Base, Board, Jump, Key, Millis, Session, Tool, folder_name};

/// The rail's key id for a record: `block:…#` for the root record, `block:…#build/test` for a child.
/// A record id never holds `#`.
pub fn record_key(block: &str, id: &str) -> String {
    format!("{block}#{id}")
}

/// Per-block facts that records do not carry: the last known working directory.
#[derive(Default)]
pub struct Blocks {
    cwd: BTreeMap<String, String>,
}

/// Applies one line of `rex events --all --json`. Other output and broken JSON are skipped.
pub fn apply_line(board: &mut Board, line: &str, now: Millis) {
    let Ok(event) = serde_json::from_str::<Value>(line.trim()) else { return };
    let str_at = |v: &Value, p: &str| v.pointer(p).and_then(Value::as_str).map(str::to_owned);
    match event.get("type").and_then(Value::as_str) {
        Some("session_destroyed") => {
            if let Some(session) = str_at(&event, "/payload/session_id") {
                remove_where(board, |s, _| s == session);
            }
        }
        Some("session_event") => {
            let Some(session) = str_at(&event, "/payload/session_id") else { return };
            let inner = event.pointer("/payload/event").unwrap_or(&Value::Null);
            let payload = inner.get("payload").unwrap_or(&Value::Null);
            match inner.get("type").and_then(Value::as_str) {
                Some("block_closed") => {
                    if let Some(block) = str_at(payload, "/block_id") {
                        board.rex.cwd.remove(&block);
                        remove_where(board, |_, b| b == block);
                    }
                }
                Some("block_event") => {
                    let Some(block) = str_at(payload, "/block_id") else { return };
                    let body = payload.get("payload").unwrap_or(&Value::Null);
                    block_event(board, &session, &block, payload.get("name").and_then(Value::as_str), body, now);
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn block_event(board: &mut Board, session: &str, block: &str, name: Option<&str>, body: &Value, now: Millis) {
    match name {
        Some("program_status_changed") => {
            let id = body.get("id").and_then(Value::as_str).unwrap_or_default();
            apply_record(board, session, block, id, body.get("record").unwrap_or(&Value::Null), now);
        }
        Some("program_status_removed") => {
            for id in body.get("ids").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                board.remove(&Key::new(Tool::Rex, record_key(block, id)));
            }
        }
        // The server also sends `program_status_removed` for these; dropping them here as well
        // keeps the rail right if that event is lost.
        Some("child_exited") => {
            for key in block_keys(board, block) {
                // A blocked record runs too, with an ask.
                if board.get(&key).is_some_and(|s| s.base == Base::Running) {
                    board.remove(&key);
                }
            }
        }
        Some("process_changed") => {
            if let Some(cwd) = body.pointer("/foreground/cwd").and_then(Value::as_str) {
                set_cwd(board, block, cwd);
            }
        }
        _ => {}
    }
}

/// One block's state, fetched after a (re)connect.
pub struct BlockSnapshot {
    pub session: String,
    pub block: String,
    /// `rex block call process`.
    pub process: Value,
    /// `rex block call program_status`.
    pub status: Value,
}

/// Rebuilds Rex state from every block. Records that are not in the snapshot are gone.
pub fn reconcile(board: &mut Board, blocks: &[BlockSnapshot], now: Millis) {
    let mut seen = Vec::new();
    board.rex = Blocks::default();
    for b in blocks {
        if let Some(cwd) = ["/foreground/cwd", "/child/cwd"].iter().find_map(|p| b.process.pointer(p).and_then(Value::as_str)) {
            set_cwd(board, &b.block, cwd);
        }
        for record in b.status.get("records").and_then(Value::as_array).into_iter().flatten() {
            let id = record.get("id").and_then(Value::as_str).unwrap_or_default();
            seen.push(Key::new(Tool::Rex, record_key(&b.block, id)));
            apply_record(board, &b.session, &b.block, id, record, now);
        }
    }
    for key in board.keys(Tool::Rex) {
        if !seen.contains(&key) {
            board.remove(&key);
        }
    }
}

/// Applies one record. Each report replaces its record whole, so every field is set again.
fn apply_record(board: &mut Board, session: &str, block: &str, id: &str, record: &Value, now: Millis) {
    let s = |k: &str| record.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
    let app = s("effective_app").or(s("app")).map(str::to_owned);
    let owner = record.pointer("/owner/name").and_then(Value::as_str).filter(|v| !v.is_empty());
    let title = s("title").or(app.as_deref()).or(owner).unwrap_or("Rex").to_owned();
    let pid = record.pointer("/owner/pid").and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok());
    let msg = s("msg").map(str::to_owned);
    let dir = board.rex.cwd.get(block).cloned().unwrap_or_default();
    // When Rex got the report, so a wait seen first in a resync keeps its real start.
    let at = s("updated_at").and_then(parse_time).filter(|t| *t <= now).unwrap_or(now);

    let key = Key::new(Tool::Rex, record_key(block, id));
    let jump = Jump::Rex { session: session.to_owned(), block: block.to_owned() };
    let Some(row) = board.entry(key, |k| Session::new(k.clone(), "", "", Base::Idle, at, Jump::None)) else { return };
    row.title = title;
    row.dir = dir;
    row.app = app;
    row.pid = pid;
    row.jump = jump;

    let (base, ask) = match s("state") {
        Some("working") => (Base::Running, None),
        Some("blocked") => {
            let (kind, word) = match s("kind") {
                Some("permission") => (AskKind::Approval, "permission"),
                Some("question") => (AskKind::Input, "question"),
                Some("auth") => (AskKind::Input, "auth"),
                _ => (AskKind::Input, "needs you"),
            };
            (Base::Running, Some((kind, msg.clone().unwrap_or_else(|| word.to_owned()))))
        }
        Some("done") => (Base::Done, None),
        Some("error") => (Base::Error, None),
        // `idle`, and any state a later protocol revision adds.
        _ => (Base::Idle, None),
    };
    row.set_base(base, at);
    row.detail = if base == Base::Error { Some(msg.unwrap_or_else(|| "error".into())) } else { None };
    match ask {
        Some((kind, summary)) => {
            let ask_id = format!("{}:{kind:?}:{summary}", row.key.id);
            if row.asks.first().map(|a| a.id.as_str()) != Some(ask_id.as_str()) {
                row.asks = vec![Ask { id: ask_id, kind, summary, since: at, live: false, reply: None }];
            }
        }
        None => row.asks.clear(),
    }
}

/// Milliseconds since the epoch from an RFC 3339 time such as `2026-12-04T17:45:00.814922-03:00`.
pub(crate) fn parse_time(t: &str) -> Option<Millis> {
    let num = |r: std::ops::Range<usize>| t.get(r)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, sec) = (num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?);
    let rest = t.get(19..)?;
    let (frac, zone) = match rest.strip_prefix('.') {
        Some(r) => r.split_at(r.find(|c: char| !c.is_ascii_digit())?),
        None => ("", rest),
    };
    let ms = format!("{frac:0<3}").get(..3)?.parse::<i64>().ok()?;
    let offset = match zone {
        "Z" | "z" => 0,
        _ => {
            let sign = if zone.starts_with('-') { -1 } else if zone.starts_with('+') { 1 } else { return None };
            sign * (zone.get(1..3)?.parse::<i64>().ok()? * 60 + zone.get(4..6)?.parse::<i64>().ok()?)
        }
    };
    // Days from 1970-01-01 to the civil date (Howard Hinnant's days_from_civil).
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let days = era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468;
    let secs = days * 86_400 + h * 3600 + mi * 60 + sec - offset * 60;
    u64::try_from(secs * 1000 + ms).ok()
}

fn set_cwd(board: &mut Board, block: &str, cwd: &str) {
    board.rex.cwd.insert(block.to_owned(), cwd.to_owned());
    for key in block_keys(board, block) {
        if let Some(s) = board.get_mut(&key) {
            s.dir = cwd.to_owned();
        }
    }
}

fn block_keys(board: &Board, block: &str) -> Vec<Key> {
    rows_where(board, |_, b| b == block)
}

fn remove_where(board: &mut Board, pick: impl Fn(&str, &str) -> bool) {
    for key in rows_where(board, pick) {
        board.remove(&key);
    }
}

/// Rex rows whose (session, block) matches `pick`.
fn rows_where(board: &Board, pick: impl Fn(&str, &str) -> bool) -> Vec<Key> {
    board
        .keys(Tool::Rex)
        .into_iter()
        .filter(|k| matches!(board.get(k).map(|s| &s.jump), Some(Jump::Rex { session, block }) if pick(session, block)))
        .collect()
}

// ---------------------------------------------------------------- CLI results, for a jump

/// `rex ls --json`: each session's id and label.
pub fn sessions(ls: &Value) -> Vec<(String, String)> {
    list(ls, "sessions")
        .filter_map(|s| {
            let id = s.get("session_id")?.as_str()?.to_owned();
            Some((id, s.get("label").and_then(Value::as_str).unwrap_or_default().to_owned()))
        })
        .collect()
}

/// `rex block ls -s SESSION --json`: the block ids.
pub fn blocks(ls: &Value) -> Vec<String> {
    list(ls, "blocks").filter_map(|b| b.get("block_id")?.as_str().map(str::to_owned)).collect()
}

/// `rex block call process`: the foreground pid, then the terminal's child pid when it differs.
pub fn process_pids(process: &Value) -> Vec<u32> {
    let mut pids = Vec::new();
    for p in ["/foreground/pid", "/child/pid"] {
        if let Some(pid) = process.pointer(p).and_then(Value::as_u64).and_then(|p| u32::try_from(p).ok())
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
    }
    pids
}

fn list<'a>(v: &'a Value, field: &str) -> impl Iterator<Item = &'a Value> {
    v.get(field).and_then(Value::as_array).into_iter().flatten()
}

/// A block and the processes it runs.
pub struct BlockPids {
    pub session: String,
    pub block: String,
    pub pids: Vec<u32>,
}

/// The block that runs a process, given the process's ancestor chain (itself first). The
/// nearest ancestor wins: the agent itself, then the shell it runs in.
pub fn block_for_chain(chain: &[u32], blocks: &[BlockPids]) -> Option<Jump> {
    chain.iter().find_map(|pid| {
        blocks
            .iter()
            .find(|b| b.pids.contains(pid))
            .map(|b| Jump::Rex { session: b.session.clone(), block: b.block.clone() })
    })
}

/// A label for a new Rex session from a row's title: short, one line.
pub fn session_label(title: &str, dir: &str) -> String {
    let base = if title.trim().is_empty() { folder_name(dir) } else { title.trim() };
    base.chars().filter(|c| !c.is_control()).take(40).collect()
}

#[cfg(test)]
mod tests {
    //! `parse_time` reads every RFC 3339 time a tool writes as the instant it names, and any other
    //! text without a panic.

    use super::*;
    use tear_pbt::prelude::*;

    fn leap(y: i64) -> bool {
        (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
    }

    fn month_days(y: i64, mo: i64) -> i64 {
        [31, if leap(y) { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][(mo - 1) as usize]
    }

    /// Days from 1970-01-01, counted a year and a month at a time.
    fn days(y: i64, mo: i64, d: i64) -> i64 {
        (1970..y).map(|y| if leap(y) { 366 } else { 365 }).sum::<i64>() + (1..mo).map(|m| month_days(y, m)).sum::<i64>() + d - 1
    }

    #[tear_pbt::test(runs = 1000)]
    fn an_rfc_3339_time_reads_as_the_instant_it_names() {
        let date = gens::tuple((gens::i64_range(1971..=9998), gens::i64_range(1..=12), gens::i64_range(1..=31)));
        let clock = gens::tuple((gens::i64_range(0..=23), gens::i64_range(0..=59), gens::i64_range(0..=59), gens::option(gens::string_of(gens::char_range('0'..='9'), 1..=9))));
        let zone = gens::option(gens::i64_range(-(23 * 60 + 59)..=23 * 60 + 59));
        property(gens::tuple((date, clock, zone)), |_cx, ((y, mo, d), (h, mi, s, frac), zone)| {
            let d = d.min(month_days(y, mo));
            let zone_text = match zone {
                None => "Z".to_owned(),
                Some(z) => format!("{}{:02}:{:02}", if z < 0 { '-' } else { '+' }, z.abs() / 60, z.abs() % 60),
            };
            let frac_text = frac.as_ref().map(|f| format!(".{f}")).unwrap_or_default();
            let t = format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}{frac_text}{zone_text}");
            let ms = frac.map_or(0, |f| format!("{f:0<3}")[..3].parse::<i64>().unwrap());
            let want = (days(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s - zone.unwrap_or(0) * 60) * 1000 + ms;
            prop_assert_eq!(parse_time(&t), Some(want as Millis), "{t}");
        })
        .check();
    }

    #[tear_pbt::test(runs = 1000)]
    fn any_text_reads_without_a_panic() {
        // A real time with characters swapped in, so that each field gets odd text.
        let edit = gens::tuple((gens::u8_range(0..=40), gens::one_of([gens::char(), gens::constant_from(vec!['-', '+', '.', ':', 'Z', '9', 'é'])])));
        let text = gens::one_of([
            gens::string(),
            gens::vec(edit, 1..=6).map(|edits| {
                let mut t: Vec<char> = "2026-12-04T17:45:00.814922-03:00".chars().collect();
                for (at, c) in edits {
                    match usize::from(at) {
                        i if i < t.len() => t[i] = c,
                        i if i < t.len() + 4 => t.truncate(i - 4),
                        _ => t.push(c),
                    }
                }
                t.into_iter().collect::<String>()
            }),
        ]);
        property(text, |_cx, t| {
            let _ = parse_time(&t);
        })
        .check();
    }
}
