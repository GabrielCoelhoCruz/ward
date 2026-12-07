//! `ward login-item on|off`: opens the rail at login through a LaunchAgent,
//! `~/Library/LaunchAgents/dev.ward.plist`. From the .app it runs `open -a <app>`, so the
//! rail starts as the app (with its notifications); from a bare binary it runs the binary.
//!
//! A LaunchAgent, not `SMAppService`: it needs no Objective-C, works for an unbundled binary
//! too, and `off` removes one file.

use std::path::{Path, PathBuf};

pub const LABEL: &str = "dev.ward";

pub fn plist_path(home: &Path) -> PathBuf {
    home.join("Library/LaunchAgents").join(format!("{LABEL}.plist"))
}

/// The LaunchAgent for `binary`: through `open -a` when it lives in an .app.
pub fn plist(binary: &Path) -> String {
    let args: Vec<String> = match crate::doctor::app_bundle(binary) {
        Some(app) => vec!["/usr/bin/open".into(), "-a".into(), app.to_string_lossy().into_owned()],
        None => vec![binary.to_string_lossy().into_owned()],
    };
    let args: String = args.iter().map(|a| format!("\t\t<string>{}</string>\n", xml_escape(a))).collect();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\
\t<key>Label</key>\n\t<string>{LABEL}</string>\n\
\t<key>ProgramArguments</key>\n\t<array>\n{args}\t</array>\n\
\t<key>RunAtLoad</key>\n\t<true/>\n\
\t<key>ProcessType</key>\n\t<string>Interactive</string>\n\
</dict>\n</plist>\n"
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Writes or removes the LaunchAgent under `home`. It takes effect at the next login; the rail
/// that runs now is left alone. Returns what changed, one line each.
pub fn set(home: &Path, on: bool, binary: &Path) -> Result<Vec<String>, String> {
    let path = plist_path(home);
    if on {
        let text = plist(binary);
        if std::fs::read_to_string(&path).ok().as_deref() == Some(text.as_str()) {
            return Ok(vec![format!("{}: already opens ward at login", path.display())]);
        }
        let dir = path.parent().expect("has a parent");
        std::fs::create_dir_all(dir).and_then(|_| std::fs::write(&path, text)).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(vec![format!("{}: ward opens at your next login", path.display())])
    } else {
        match std::fs::remove_file(&path) {
            Ok(()) => Ok(vec![format!("{}: removed; ward no longer opens at login", path.display())]),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(vec![format!("{}: nothing to remove", path.display())]),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn on_writes_one_agent_that_opens_the_app_and_off_removes_it() {
        let home = std::env::temp_dir().join(format!("ward-login-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let bin = Path::new("/Applications/Ward.app/Contents/MacOS/ward");

        let first = set(&home, true, bin).unwrap();
        assert!(first[0].contains("next login"), "{first:?}");
        let text = std::fs::read_to_string(plist_path(&home)).unwrap();
        assert!(text.contains("<string>/usr/bin/open</string>") && text.contains("<string>/Applications/Ward.app</string>"), "{text}");
        assert!(text.contains("<key>RunAtLoad</key>\n\t<true/>"));
        assert!(set(&home, true, bin).unwrap()[0].contains("already"), "a second run changes nothing");

        assert!(set(&home, false, bin).unwrap()[0].contains("removed"));
        assert!(!plist_path(&home).exists());
        assert!(set(&home, false, bin).unwrap()[0].contains("nothing to remove"));
        let _ = std::fs::remove_dir_all(home);
    }

    #[test]
    fn a_bare_binary_runs_itself() {
        let text = plist(Path::new("/repo/target/release/ward"));
        assert!(text.contains("<string>/repo/target/release/ward</string>") && !text.contains("/usr/bin/open"), "{text}");
    }
}
