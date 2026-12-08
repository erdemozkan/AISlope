//! User settings, persisted as JSON in ~/Library/Application Support/DiskBar.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Below this many GB free, the menu bar turns blue.
    pub warn_gb: f64,
    /// Below this many GB free, the menu bar turns red with "!".
    pub crit_gb: f64,
    /// Seconds between samples.
    pub interval_secs: f64,
    /// Count purgeable space as free (matches Finder).
    pub count_purgeable: bool,
    /// Also show swap usage in the menu bar.
    pub show_swap: bool,
    /// Also show CPU usage in the menu bar.
    pub show_cpu: bool,
    /// Also show RAM usage in the menu bar.
    pub show_ram: bool,
    /// What the menu bar item shows.
    pub menu_bar: MenuBar,
    /// Alerts: when to tell the person, and how.
    pub alerts: AlertSettings,
    /// Send daily totals for the public averages. Off unless the person turns it on.
    pub share_usage: bool,
    /// The History page's view: 0 bars, 1 calendar, 2 limits.
    pub history_view: usize,
    /// The History bars' range: 0 a week, 1 30 days, 2 90 days, 3 everything.
    pub history_range: usize,
}

/// When AI Slope tells the person something, and how.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertSettings {
    /// Send macOS notifications (the menu bar dot and the card show either way).
    pub notifications: bool,
    /// Free disk below this many GB.
    pub disk_gb: f64,
    /// Available memory below this many GB.
    pub memory_gb: f64,
    /// A plan limit below this share left, in percent.
    pub plan_left_pct: f64,
    /// When a limit, at its pace, runs out before it resets.
    pub runs_out: bool,
    /// When one session uses more than this share of a limit in an hour, in percent.
    pub session_pct_per_hour: f64,
    /// No notifications from 22:00 to 08:00 (they wait until morning). Off by default.
    pub quiet_hours: bool,
    /// When a limit is about to reset with a good part of it unused.
    pub unused: bool,
    /// ...looked at in this last part of the window, in percent of its length.
    pub unused_last_pct: f64,
    /// ...when at least this many points would go unused.
    pub unused_min_pct: f64,
    /// ...for a plan used at least this much in the window, in percent.
    pub unused_used_pct: f64,
}

impl Default for AlertSettings {
    fn default() -> Self {
        Self {
            notifications: true,
            disk_gb: 15.0,
            memory_gb: 2.0,
            plan_left_pct: 20.0,
            runs_out: true,
            session_pct_per_hour: 10.0,
            quiet_hours: false,
            unused: true,
            unused_last_pct: 30.0,
            unused_min_pct: 20.0,
            unused_used_pct: 10.0,
        }
    }
}

impl AlertSettings {
    /// The choices Settings offers, per value.
    pub const DISK_GB: [f64; 5] = [5.0, 10.0, 15.0, 25.0, 50.0];
    pub const MEMORY_GB: [f64; 4] = [1.0, 2.0, 4.0, 8.0];
    pub const PLAN_LEFT: [f64; 4] = [10.0, 20.0, 30.0, 50.0];
    pub const SESSION_PCT: [f64; 4] = [5.0, 10.0, 20.0, 30.0];
    pub const UNUSED_LAST: [f64; 4] = [15.0, 30.0, 50.0, 70.0];
    pub const UNUSED_MIN: [f64; 4] = [10.0, 20.0, 30.0, 50.0];
    pub const UNUSED_USED: [f64; 4] = [0.0, 10.0, 25.0, 50.0];
}

/// What DiskBar puts in the menu bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuBar {
    /// The icon alone.
    #[default]
    Icon,
    /// The app icon and the figures (free space, CPU, RAM, swap as chosen).
    IconAndNumbers,
    /// The figures only.
    Numbers,
}

impl MenuBar {
    /// In the Settings menu's order.
    pub const ALL: [MenuBar; 3] = [MenuBar::Icon, MenuBar::IconAndNumbers, MenuBar::Numbers];

    pub fn title(self) -> &'static str {
        match self {
            MenuBar::Icon => "Icon",
            MenuBar::IconAndNumbers => "Icon and numbers",
            MenuBar::Numbers => "Numbers only",
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            warn_gb: 50.0,
            crit_gb: 15.0,
            interval_secs: 2.0,
            count_purgeable: true,
            show_swap: false,
            show_cpu: true,
            show_ram: false,
            menu_bar: MenuBar::Icon,
            alerts: AlertSettings::default(),
            share_usage: false,
            history_view: 0,
            history_range: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warning,
    Critical,
}

impl Settings {
    pub fn level(&self, free_gb: f64) -> Level {
        if free_gb < self.crit_gb {
            Level::Critical
        } else if free_gb < self.warn_gb {
            Level::Warning
        } else {
            Level::Ok
        }
    }

    fn path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Application Support/DiskBar/settings.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
            .map(Settings::sanitized)
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        // Written beside, then renamed: a crash mid-write can't leave half a file.
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if crate::settings::write_private(&tmp, &json).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    fn sanitized(mut self) -> Self {
        self.warn_gb = self.warn_gb.clamp(1.0, 2000.0);
        self.crit_gb = self.crit_gb.clamp(1.0, self.warn_gb);
        self.interval_secs = self.interval_secs.clamp(1.0, 60.0);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_bar_shows_the_icon_unless_chosen_otherwise() {
        // A settings file from before the choice existed.
        let old: Settings = serde_json::from_str(r#"{"warn_gb": 50.0, "show_cpu": true}"#).unwrap();
        assert_eq!(old.menu_bar, MenuBar::Icon);
        let chosen: Settings = serde_json::from_str(r#"{"menu_bar": "icon_and_numbers"}"#).unwrap();
        assert_eq!(chosen.menu_bar, MenuBar::IconAndNumbers);
    }

    #[test]
    fn levels() {
        let s = Settings::default();
        assert_eq!(s.level(100.0), Level::Ok);
        assert_eq!(s.level(49.9), Level::Warning);
        assert_eq!(s.level(14.0), Level::Critical);
    }
}

/// Writes a state file only its owner can read: these hold project names,
/// session titles and command lines.
pub fn write_private(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    // A file from an older version keeps its mode unless it is set again.
    let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
    f.write_all(bytes)
}

/// Held while one of the app's state files is read, changed and written
/// back; released when dropped. `None` if the lock can't be taken, and the
/// caller goes on without it.
pub fn lock_file(name: &str) -> Option<std::fs::File> {
    use std::os::unix::io::AsRawFd;
    let dir = std::path::PathBuf::from(std::env::var_os("HOME")?).join("Library/Application Support/DiskBar");
    let _ = std::fs::create_dir_all(&dir);
    let f = std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(dir.join(name)).ok()?;
    (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(f)
}
