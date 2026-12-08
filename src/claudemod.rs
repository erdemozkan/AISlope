//! Setting up the companion Claude Code mod from inside the app.
//!
//! The mod ships in the app bundle (`Resources/claude-mod`, a one-plugin
//! marketplace). Set-up copies it to the app's data folder, so it stays put
//! when the app moves, and registers it with Claude Code's own
//! `claude plugin install`. Nothing is done until the person asks for it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The mod's id once Claude Code has it: plugin name @ marketplace name.
const PLUGIN_ID: &str = "session-resources@aislope";
/// The line in the mod that lists where the app's binary is looked for.
const BINARIES_LINE: &str = "const BINARIES = [";

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// The mod inside the app bundle; `None` in a bare `cargo run` build.
pub fn bundled() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.parent()?.join("Resources/claude-mod");
    dir.join(".claude-plugin/marketplace.json").is_file().then_some(dir)
}

/// Where the copy Claude Code reads is kept.
pub fn copy_dir() -> Option<PathBuf> {
    Some(home()?.join("Library/Application Support/DiskBar/claude-mod"))
}

/// Whether Claude Code lists the mod as installed.
pub fn installed() -> bool {
    let Some(file) = home().map(|h| h.join(".claude/plugins/installed_plugins.json")) else { return false };
    std::fs::read_to_string(file).is_ok_and(|t| t.contains(PLUGIN_ID))
}

/// Claude Code's command line tool, in the places its installers put it.
pub fn claude_bin() -> Option<PathBuf> {
    let home = home()?;
    [
        home.join(".local/bin/claude"),
        home.join(".claude/local/claude"),
        PathBuf::from("/opt/homebrew/bin/claude"),
        PathBuf::from("/usr/local/bin/claude"),
    ]
    .into_iter()
    .find(|p| p.is_file())
}

/// The command set-up runs, for showing before anything is done.
pub fn command_shown() -> String {
    "claude plugin install session-resources --marketplace \"~/Library/Application Support/DiskBar/claude-mod\"".into()
}

fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// The mod's source with this app's own binary first in the list it tries.
fn with_binary(source: &str, exe: &Path) -> String {
    let path = exe.to_string_lossy();
    // A path with a quote or backslash would need escaping; such an app is left to the default places.
    if path.contains(['\'', '\\', '\n']) || source.contains(&format!("'{path}'")) {
        return source.to_string();
    }
    source.replacen(BINARIES_LINE, &format!("{BINARIES_LINE}\n  '{path}',"), 1)
}

/// Copies the mod out of the bundle and registers it with Claude Code.
/// Slow (it starts `claude`): call it off the main thread.
pub fn set_up() -> Result<(), String> {
    let from = bundled().ok_or("This build of AI Slope has no mod inside it.")?;
    let to = copy_dir().ok_or("No home folder.")?;
    let claude = claude_bin().ok_or("Claude Code’s command line tool was not found.")?;
    let _ = std::fs::remove_dir_all(&to);
    copy_tree(&from, &to).map_err(|e| format!("Couldn’t copy the mod: {e}"))?;
    let module = to.join("mod/session-resources/hooks/register.tsx");
    if let (Ok(source), Ok(exe)) = (std::fs::read_to_string(&module), std::env::current_exe()) {
        let _ = std::fs::write(&module, with_binary(&source, &exe));
    }
    // An app started from Finder has a bare PATH; `claude` may need node from one of these.
    let path = format!(
        "/opt/homebrew/bin:/usr/local/bin:{}:/usr/bin:/bin",
        home().map(|h| h.join(".local/bin").to_string_lossy().into_owned()).unwrap_or_default()
    );
    let out = Command::new(&claude)
        .args(["plugin", "install", "session-resources", "--marketplace"])
        .arg(&to)
        .args(["--json", "-y"])
        .env("PATH", path)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn’t start Claude Code: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(if out.stderr.is_empty() { &out.stdout } else { &out.stderr });
    let line: String = said.lines().last().unwrap_or("Claude Code refused the mod.").trim().chars().take(200).collect();
    Err(crate::claude::safe_text(&line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_apps_own_binary_goes_first_once() {
        let src = "const BINARIES = [\n  '/Applications/AI Slope.app/Contents/MacOS/DiskBar',\n]";
        let exe = Path::new("/Users/x/Apps/AI Slope.app/Contents/MacOS/DiskBar");
        let out = with_binary(src, exe);
        assert!(out.starts_with("const BINARIES = [\n  '/Users/x/Apps/AI Slope.app/Contents/MacOS/DiskBar',\n  '/Applications/"), "{out}");
        assert_eq!(with_binary(&out, exe), out);
        // The default place is already listed, and an odd path is left out.
        assert_eq!(with_binary(src, Path::new("/Applications/AI Slope.app/Contents/MacOS/DiskBar")), src);
        assert_eq!(with_binary(src, Path::new("/Users/x/it's/DiskBar")), src);
    }
}
