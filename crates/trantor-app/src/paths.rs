//! Per-user data directory policy (`SPEC.md` §5).
//!
//! Resolution order:
//! 1. `TRANTOR_DATA_DIR` (explicit override, used by tests and portable runs)
//! 2. Windows: `%LOCALAPPDATA%\Trantor\data`
//! 3. Other: `$XDG_DATA_HOME/trantor` or `$HOME/.local/share/trantor`

use std::path::PathBuf;
use trantor_domain::{ErrorKind, TrantorError, TrantorResult};

pub const DATA_DIR_ENV: &str = "TRANTOR_DATA_DIR";
pub const DATABASE_FILE: &str = "trantor.sqlite3";

/// Resolve the data directory from the process environment.
pub fn data_dir() -> TrantorResult<PathBuf> {
    resolve(|k| std::env::var_os(k))
}

/// Full path of the index database.
pub fn database_path() -> TrantorResult<PathBuf> {
    Ok(data_dir()?.join(DATABASE_FILE))
}

/// Pure resolution logic, testable without mutating the process environment.
pub fn resolve(get: impl Fn(&str) -> Option<std::ffi::OsString>) -> TrantorResult<PathBuf> {
    let non_empty = |k: &str| get(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = non_empty(DATA_DIR_ENV) {
        return Ok(p);
    }
    if cfg!(windows) {
        if let Some(p) = non_empty("LOCALAPPDATA") {
            return Ok(p.join("Trantor").join("data"));
        }
    } else {
        if let Some(p) = non_empty("XDG_DATA_HOME") {
            return Ok(p.join("trantor"));
        }
        if let Some(p) = non_empty("HOME") {
            return Ok(p.join(".local").join("share").join("trantor"));
        }
    }
    Err(TrantorError::new(
        ErrorKind::Config,
        format!("cannot determine a per-user data directory; set {DATA_DIR_ENV}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        move |k| pairs.iter().find(|(pk, _)| pk == k).map(|(_, v)| v.into())
    }

    #[test]
    fn override_wins() {
        let p = resolve(env(&[
            (DATA_DIR_ENV, "/tmp/t"),
            ("HOME", "/h"),
            ("LOCALAPPDATA", "C:/x"),
        ]))
        .expect("resolve");
        assert_eq!(p, PathBuf::from("/tmp/t"));
    }

    #[test]
    fn empty_override_is_ignored() {
        let p = resolve(env(&[
            (DATA_DIR_ENV, ""),
            ("HOME", "/h"),
            ("LOCALAPPDATA", "C:/x"),
        ]))
        .expect("resolve");
        assert_ne!(p, PathBuf::from(""));
    }

    #[test]
    fn missing_environment_is_a_config_error() {
        let err = resolve(env(&[])).expect_err("no env");
        assert_eq!(err.kind, ErrorKind::Config);
    }

    #[cfg(windows)]
    #[test]
    fn windows_uses_local_app_data() {
        let p = resolve(env(&[("LOCALAPPDATA", r"C:\Users\u\AppData\Local")])).expect("resolve");
        assert!(p.ends_with(r"Trantor\data"));
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_uses_xdg_then_home() {
        assert_eq!(
            resolve(env(&[("XDG_DATA_HOME", "/x"), ("HOME", "/h")])).expect("xdg"),
            PathBuf::from("/x/trantor")
        );
        assert_eq!(
            resolve(env(&[("HOME", "/h")])).expect("home"),
            PathBuf::from("/h/.local/share/trantor")
        );
    }
}
