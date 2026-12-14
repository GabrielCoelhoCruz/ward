//! ward's view, feeds and jumps. `main.rs` wires them to Rune's app and overlay; the live
//! tests in `tests/` call the feeds directly.

// One `unsafe` call, allowed where it is: `getpeereid` in claude_hook.rs, which std has no safe form of.
#![deny(unsafe_code)]

pub mod alert;
pub mod audit;
pub mod capy_feed;
pub mod claude_hook;
pub mod context_feed;
pub mod demo;
pub mod doctor;
pub mod feeds;
pub mod fx;
pub mod gfx;
pub mod jump;
pub mod login_item;
pub mod rex_cli;
pub mod settings;
pub mod t3_feed;
pub mod ui;
