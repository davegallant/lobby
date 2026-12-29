//! Where lobby keeps its files, following the XDG base directories.
//!
//! - Settings you edit (`channels`, `theme`): `$XDG_CONFIG_HOME/lobby`, else
//!   `~/.config/lobby`.
//! - State lobby writes (`state`, `pins`): `$XDG_STATE_HOME/lobby`, else
//!   `~/.local/state/lobby`. Files left in the config folder by older
//!   versions move here the first time they are needed.
//! - Folders named `agora`, lobby's old name, become `lobby` on first use.
//! - opencode's session database: `$XDG_DATA_HOME/opencode/opencode.db`,
//!   else `~/.local/share/opencode/opencode.db`. lobby only reads it.
//!
//! The XDG variables count only when absolute, as the spec says. Tests ignore
//! them, so a test can never touch a real config or state folder.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

fn base(home: &Path, var: Option<OsString>, fallback: &str) -> PathBuf {
    let root = match var.map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => home.join(fallback),
    };
    let dir = root.join("lobby");
    let old = root.join("agora");
    if !dir.exists() && old.is_dir() {
        let _ = fs::rename(&old, &dir);
    }
    dir
}

#[cfg(not(test))]
fn var(name: &str) -> Option<OsString> {
    std::env::var_os(name)
}

#[cfg(test)]
fn var(_: &str) -> Option<OsString> {
    None
}

/// A settings file, such as `channels`.
pub fn config(home: &Path, name: &str) -> PathBuf {
    base(home, var("XDG_CONFIG_HOME"), ".config").join(name)
}

/// opencode's database, which holds every opencode session.
pub fn opencode_db(home: &Path) -> PathBuf {
    let root = match var("XDG_DATA_HOME").map(PathBuf::from) {
        Some(p) if p.is_absolute() => p,
        _ => home.join(".local/share"),
    };
    root.join("opencode/opencode.db")
}

/// A state file, such as `pins`, moved from `~/.config/lobby` if it was left
/// there by an older version.
pub fn state(home: &Path, name: &str) -> PathBuf {
    let new = base(home, var("XDG_STATE_HOME"), ".local/state").join(name);
    let old = base(home, None, ".config").join(name);
    if !new.exists() && old.is_file() {
        if let Some(dir) = new.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if fs::rename(&old, &new).is_err() && fs::copy(&old, &new).is_ok() {
            let _ = fs::remove_file(&old);
        }
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xdg_variables_count_only_when_absolute() {
        let home = Path::new("/h");
        assert_eq!(base(home, None, ".config"), Path::new("/h/.config/lobby"));
        assert_eq!(
            base(home, Some("/x/cfg".into()), ".config"),
            Path::new("/x/cfg/lobby")
        );
        assert_eq!(
            base(home, Some("rel/cfg".into()), ".local/state"),
            Path::new("/h/.local/state/lobby")
        );
    }

    #[test]
    fn old_state_files_move_to_the_state_folder() {
        let home = std::env::temp_dir().join(format!("lobby-paths-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(home.join(".config/lobby")).unwrap();
        fs::write(home.join(".config/lobby/pins"), "claude a\n").unwrap();
        let p = state(&home, "pins");
        assert_eq!(p, home.join(".local/state/lobby/pins"));
        assert_eq!(fs::read_to_string(&p).unwrap(), "claude a\n");
        assert!(
            !home.join(".config/lobby/pins").exists(),
            "moved, not copied"
        );
        // A newer file in the state folder wins over a stale old one.
        fs::write(home.join(".config/lobby/pins"), "stale\n").unwrap();
        assert_eq!(
            fs::read_to_string(state(&home, "pins")).unwrap(),
            "claude a\n"
        );
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn agora_folders_become_lobby_folders() {
        let home = std::env::temp_dir().join(format!("lobby-rename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        fs::create_dir_all(home.join(".config/agora")).unwrap();
        fs::create_dir_all(home.join(".local/state/agora")).unwrap();
        fs::write(home.join(".config/agora/channels"), "work = ~/w\n").unwrap();
        fs::write(home.join(".config/agora/pins"), "claude old\n").unwrap();
        fs::write(home.join(".local/state/agora/state"), "sort=size\n").unwrap();
        let read = |p: PathBuf| fs::read_to_string(p).unwrap();
        // State first: the old config folder must still be found for `pins`.
        assert_eq!(read(state(&home, "pins")), "claude old\n");
        assert_eq!(read(state(&home, "state")), "sort=size\n");
        assert_eq!(read(config(&home, "channels")), "work = ~/w\n");
        assert!(!home.join(".config/agora").exists());
        assert!(!home.join(".local/state/agora").exists());
        fs::remove_dir_all(&home).unwrap();
    }
}
