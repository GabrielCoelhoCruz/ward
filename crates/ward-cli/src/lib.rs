//! ward's firewall and checkpoint commands without the app: the `PreToolUse` hooks, `ward run`,
//! the policy and checkpoint commands. It builds on every platform ward-core does; the app
//! (`ward-app`) runs the same code with its rail plugged in as the escalation.

#![forbid(unsafe_code)]

pub mod audit;
pub mod commands;
pub mod policy_eval;
pub mod supervise;
