//! Property tests (tear-pbt) for the board: after any sequence of feed updates, dismissals and
//! health changes, every wait shows on the rail and the counts agree with the rows.

use tear_pbt::prelude::*;
use ward_core::{Ask, AskKind, Base, Board, Health, Jump, Key, Session, State, Tool};

#[derive(Clone, Debug)]
enum Op {
    /// A feed reports a session: its tool, id, base, process and pending ask.
    Report { tool: Tool, id: u8, base: Base, pid: Option<u32>, ask: Option<AskKind> },
    Dismiss { tool: Tool, id: u8 },
    Health { tool: Tool, live: bool },
}

const TOOLS: [Tool; 3] = [Tool::Claude, Tool::OpenCode, Tool::Rex];
const BASES: [Base; 4] = [Base::Idle, Base::Running, Base::Done, Base::Error];

fn op() -> Gen<Op> {
    let tool = || gens::constant_from(TOOLS.to_vec());
    let id = || gens::u8_range(0..=1);
    gens::one_of([
        gens::tuple((tool(), id(), gens::constant_from(BASES.to_vec()), gens::option(gens::u32_range(1..=2)), gens::option(gens::constant_from(vec![AskKind::Approval, AskKind::Input]))))
            .map(|(tool, id, base, pid, ask)| Op::Report { tool, id, base, pid, ask }),
        gens::tuple((tool(), id())).map(|(tool, id)| Op::Dismiss { tool, id }),
        gens::tuple((tool(), gens::bool())).map(|(tool, live)| Op::Health { tool, live }),
    ])
}

fn key(tool: Tool, id: u8) -> Key {
    Key::new(tool, format!("s{id}"))
}

fn apply(board: &mut Board, op: &Op, now: u64) {
    match op.clone() {
        Op::Report { tool, id, base, pid, ask } => {
            let Some(s) = board.entry(key(tool, id), |k| Session::new(k.clone(), "t", "/w", base, now, Jump::None)) else { return };
            s.set_base(base, now);
            s.pid = pid;
            s.asks = ask.map(|kind| Ask { id: format!("a{id}"), kind, summary: "shell: ls".into(), since: now, live: true, reply: None }).into_iter().collect();
        }
        Op::Dismiss { tool, id } => board.dismiss(&key(tool, id)),
        Op::Health { tool, live } => board.set_health(tool, if live { Health::Live { since: now } } else { Health::Down { since: now, reason: "down".into() } }),
    }
}

#[tear_pbt::test(runs = 1000)]
fn every_wait_shows_and_the_counts_agree_with_the_rows() {
    property(gens::vec(op(), 1..=12), |_cx, ops| {
        let mut board = Board::default();
        for (step, op) in ops.iter().enumerate() {
            let now = 1_000 + step as u64;
            apply(&mut board, op, now);
            let rows = board.rows(now);
            for tool in TOOLS {
                for k in board.keys(tool) {
                    let s = board.get(&k).expect("listed");
                    // A Rex record of a native session's process shows as that session's row.
                    let shown = |r: &&Session| r.key == k || (tool == Tool::Rex && r.key.tool != Tool::Rex && r.pid.is_some() && r.pid == s.pid);
                    prop_assert!(!s.state().needs_you() || rows.iter().any(shown), "step {step}: {k:?} waits ({:?}) but shows no row", s.state());
                }
            }
            let attention = rows.iter().filter(|r| !r.stale && matches!(r.state(), State::NeedsApproval | State::NeedsInput | State::Error)).count();
            prop_assert_eq!(board.attention(), attention, "step {step}: attention count");
            if let Some(next) = board.next_decision() {
                prop_assert!(rows.iter().any(|r| r.key == next.key), "step {step}: next decision {:?} has no row", next.key);
            }
        }
    })
    .check();
}
