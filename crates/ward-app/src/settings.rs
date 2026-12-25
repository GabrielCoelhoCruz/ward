//! What the user chose from the menu bar, kept in
//! `~/Library/Application Support/ward/settings.json` beside `waits.json`. Only the live
//! rail reads and writes it; headless scenes never do.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// Where the rail lives on screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LayoutMode {
    /// A floating panel under the menu bar, opened from the menu bar icon or Option-Shift-Space.
    /// Nothing is on screen at rest.
    #[default]
    Hud,
    /// The strip on a screen edge ([`Edge`]), which opens on hover.
    EdgeRail,
}

/// The screen edge the rail sits on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    #[default]
    Right,
    Left,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub layout: LayoutMode,
    /// The edge the strip sits on in [`LayoutMode::EdgeRail`], kept while the HUD shows.
    pub edge: Edge,
    /// Ring when an ask arrives while the panel is closed.
    pub alert: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { layout: LayoutMode::Hud, edge: Edge::Right, alert: true }
    }
}

impl Settings {
    pub fn to_json(&self) -> String {
        let edge = match self.edge {
            Edge::Right => "right",
            Edge::Left => "left",
        };
        let layout = match self.layout {
            LayoutMode::Hud => "hud",
            LayoutMode::EdgeRail => "edge",
        };
        json!({ "layout": layout, "edge": edge, "alert": self.alert }).to_string()
    }

    /// The settings in `text`. A missing, broken or unknown value keeps its default, so a file
    /// saved before the HUD opens the HUD. An old file's `one_click` is ignored: Allow on a
    /// command that destroys nothing takes one press.
    pub fn from_json(text: &str) -> Settings {
        let v: Value = serde_json::from_str(text).unwrap_or(Value::Null);
        let edge = match v.get("edge").and_then(Value::as_str) {
            Some("left") => Edge::Left,
            _ => Edge::Right,
        };
        let layout = match v.get("layout").and_then(Value::as_str) {
            Some("edge") => LayoutMode::EdgeRail,
            _ => LayoutMode::Hud,
        };
        let alert = v.get("alert").and_then(Value::as_bool).unwrap_or(true);
        Settings { layout, edge, alert }
    }

    /// The settings saved at `path`, or the defaults when there are none.
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path).map(|t| Settings::from_json(&t)).unwrap_or_default()
    }

    /// Saves to `path`, making its folder first.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, self.to_json())
    }
}

/// Moves `agent-rail/` (the app's name before it was ward) to `ward/` inside `support`
/// (`~/Library/Application Support`), so settings and the wait log carry over. Does nothing
/// when `ward/` already exists or there is nothing to move.
pub fn adopt_old_folder(support: &Path) {
    let (old, new) = (support.join("agent-rail"), support.join("ward"));
    if old.is_dir() && !new.exists() {
        let _ = std::fs::rename(old, new);
    }
}

/// `~/Library/Application Support/ward/settings.json`.
pub fn path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join("Library/Application Support/ward/settings.json"))
}

/// The settings for this run: `--edge left` or `--edge right` runs the edge rail on that edge for
/// this run only; else the saved choice.
pub fn for_run(args: &[String], saved: Settings) -> Settings {
    let edge = match args.windows(2).find(|w| w[0] == "--edge").map(|w| w[1].as_str()) {
        Some("left") => Edge::Left,
        Some("right") => Edge::Right,
        _ => return saved,
    };
    Settings { layout: LayoutMode::EdgeRail, edge, ..saved }
}

#[cfg(test)]
mod tests {
    //! Failure modes: a choice is lost on restart; a missing or broken file stops the rail or
    //! moves it, or turns alerts off; `--edge` is ignored, or overwrites the saved choice; saving
    //! one choice drops the other.

    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ward-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("nested/settings.json")
    }

    #[test]
    fn a_saved_edge_comes_back_on_the_next_load() {
        let path = temp("roundtrip");
        assert_eq!(Settings::load(&path), Settings::default(), "no file: the right edge");
        Settings { edge: Edge::Left, ..Settings::default() }.save(&path).expect("saves, making the folder");
        assert_eq!(Settings::load(&path).edge, Edge::Left);
        Settings { edge: Edge::Right, ..Settings::default() }.save(&path).unwrap();
        assert_eq!(Settings::load(&path).edge, Edge::Right);
    }

    #[test]
    fn alerts_are_on_until_turned_off_and_both_choices_come_back() {
        let path = temp("alert");
        assert!(Settings::load(&path).alert, "no file: alerts on");
        let chosen = Settings { layout: LayoutMode::EdgeRail, edge: Edge::Left, alert: false };
        chosen.save(&path).unwrap();
        assert_eq!(Settings::load(&path), chosen);
        for text in ["", "not json", r#"{"edge":"left"}"#, r#"{"alert":"no"}"#] {
            assert!(Settings::from_json(text).alert, "{text:?}");
        }
    }

    #[test]
    fn an_old_file_with_one_click_loads_its_other_choices() {
        for text in [r#"{"edge":"left","alert":false,"one_click":true}"#, r#"{"edge":"left","alert":false,"one_click":false}"#] {
            assert_eq!(Settings::from_json(text), Settings { layout: LayoutMode::Hud, edge: Edge::Left, alert: false }, "{text:?}");
        }
        assert!(!Settings::default().to_json().contains("one_click"), "a new save drops it");
    }

    #[test]
    fn the_hud_is_the_layout_until_the_edge_rail_is_chosen_and_the_choice_comes_back() {
        let path = temp("layout");
        assert_eq!(Settings::load(&path).layout, LayoutMode::Hud, "no file: the HUD");
        for text in ["", "not json", r#"{"edge":"left","alert":true}"#, r#"{"layout":"top"}"#, r#"{"layout":1}"#, r#"{"layout":"hud"}"#] {
            assert_eq!(Settings::from_json(text).layout, LayoutMode::Hud, "{text:?}");
        }
        let edge = Settings { layout: LayoutMode::EdgeRail, edge: Edge::Left, ..Settings::default() };
        edge.save(&path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"layout":"edge","edge":"left","alert":true}"#);
        assert_eq!(Settings::load(&path), edge);
        Settings { layout: LayoutMode::Hud, ..edge }.save(&path).unwrap();
        assert_eq!(Settings::load(&path), Settings { layout: LayoutMode::Hud, ..edge }, "the HUD keeps the edge for a later switch back");
    }

    #[test]
    fn a_broken_or_unknown_file_keeps_the_right_edge() {
        for text in ["", "not json", "[]", r#"{"edge":"top"}"#, r#"{"edge":3}"#] {
            assert_eq!(Settings::from_json(text).edge, Edge::Right, "{text:?}");
        }
    }

    #[test]
    fn the_edge_flag_runs_the_edge_rail_for_the_run_and_otherwise_the_saved_choice_wins() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        let hud = Settings { alert: false, ..Settings::default() };
        let edge = |edge| Settings { layout: LayoutMode::EdgeRail, edge, alert: false };
        assert_eq!(for_run(&args(&["ward"]), hud), hud);
        assert_eq!(for_run(&args(&["ward"]), edge(Edge::Left)), edge(Edge::Left));
        assert_eq!(for_run(&args(&["ward", "--edge", "left"]), hud), edge(Edge::Left));
        assert_eq!(for_run(&args(&["ward", "--edge", "right"]), edge(Edge::Left)), edge(Edge::Right));
        assert_eq!(for_run(&args(&["ward", "--edge", "top"]), hud), hud, "an unknown edge keeps the saved choice");
    }

    #[test]
    fn the_old_agent_rail_folder_moves_once_and_a_new_folder_is_never_overwritten() {
        let base = std::env::temp_dir().join(format!("ward-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("agent-rail")).unwrap();
        std::fs::write(base.join("agent-rail/settings.json"), r#"{"edge":"left"}"#).unwrap();
        adopt_old_folder(&base);
        assert_eq!(std::fs::read_to_string(base.join("ward/settings.json")).unwrap(), r#"{"edge":"left"}"#);
        assert!(!base.join("agent-rail").exists(), "moved, not copied");

        std::fs::create_dir_all(base.join("agent-rail")).unwrap();
        std::fs::write(base.join("agent-rail/settings.json"), "old").unwrap();
        adopt_old_folder(&base);
        assert_eq!(std::fs::read_to_string(base.join("ward/settings.json")).unwrap(), r#"{"edge":"left"}"#, "ward's own folder wins");
        let _ = std::fs::remove_dir_all(&base);
    }
}
