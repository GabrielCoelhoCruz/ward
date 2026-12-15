//! `ward audit [--days N] [--json] [--examples]`: thin wrapper over [`ward_cli::audit`], which
//! streams Claude Code, Codex CLI, and OpenCode history across CPU cores.

pub use ward_cli::audit::{Sources, collect, run};
