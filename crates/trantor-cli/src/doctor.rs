//! `doctor`: offline diagnostics. Never prints document text or secrets and
//! makes no network calls.

use std::fmt::Write as _;
use trantor_storage as storage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Info,
    Warn,
    Fail,
}

#[derive(Debug)]
pub struct Check {
    pub level: Level,
    pub name: &'static str,
    pub detail: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub checks: Vec<Check>,
}

impl Report {
    fn push(&mut self, level: Level, name: &'static str, detail: impl Into<String>) {
        self.checks.push(Check {
            level,
            name,
            detail: detail.into(),
        });
    }

    /// Healthy when no check failed.
    pub fn healthy(&self) -> bool {
        self.checks.iter().all(|c| c.level != Level::Fail)
    }

    pub fn render(&self) -> String {
        let mut out = String::new();
        for c in &self.checks {
            let tag = match c.level {
                Level::Ok => "[ ok ]",
                Level::Info => "[info]",
                Level::Warn => "[warn]",
                Level::Fail => "[FAIL]",
            };
            let _ = writeln!(out, "{tag} {:<20} {}", c.name, c.detail);
        }
        let _ = writeln!(
            out,
            "\n{}",
            if self.healthy() {
                "doctor: no blocking problems found"
            } else {
                "doctor: problems found"
            }
        );
        out
    }
}

pub fn run(check_database: bool) -> Report {
    let mut r = Report::default();
    r.push(Level::Info, "version", env!("CARGO_PKG_VERSION"));
    r.push(
        Level::Info,
        "platform",
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
    );
    r.push(
        Level::Info,
        "contract version",
        trantor_domain::CONTRACT_VERSION.to_string(),
    );

    match trantor_app::paths::database_path() {
        Ok(p) => r.push(Level::Ok, "database path", p.display().to_string()),
        Err(e) => r.push(Level::Fail, "database path", e.to_string()),
    }

    r.push(Level::Info, "sqlite", storage::sqlite_version());
    match storage::open_in_memory() {
        Ok(conn) => {
            r.push(
                Level::Ok,
                "migrations",
                format!(
                    "self-test migrated to schema v{}",
                    storage::latest_version()
                ),
            );
            match storage::fts5_available(&conn) {
                Ok(true) => r.push(Level::Ok, "fts5", "available"),
                Ok(false) => r.push(
                    Level::Warn,
                    "fts5",
                    "not compiled in; content search unavailable",
                ),
                Err(e) => r.push(Level::Warn, "fts5", e.to_string()),
            }
            match conn.query_row("SELECT vec_version()", [], |row| row.get::<_, String>(0)) {
                Ok(v) => r.push(Level::Ok, "sqlite-vec", v),
                Err(_) => r.push(
                    Level::Warn,
                    "sqlite-vec",
                    "not compiled in; semantic search unavailable",
                ),
            }
        }
        Err(e) => r.push(Level::Fail, "migrations", e.to_string()),
    }

    if check_database {
        match trantor_app::paths::database_path().and_then(|p| {
            let conn = storage::open(&p)?;
            storage::integrity_check(&conn)?;
            storage::current_version(&conn)
        }) {
            Ok(v) => r.push(Level::Ok, "database", format!("schema v{v}, integrity ok")),
            Err(e) => r.push(Level::Fail, "database", e.to_string()),
        }
    }

    for cap in trantor_app::capabilities() {
        let detail = if cap.implemented {
            "implemented".to_owned()
        } else {
            format!("stub, planned for Phase {}", cap.phase)
        };
        r.push(Level::Info, cap.name, detail);
    }
    r.push(
        Level::Info,
        "network",
        "no network access required or attempted",
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_test_is_healthy() {
        let report = run(false);
        assert!(report.healthy(), "{}", report.render());
        assert!(report.render().contains("migrations"));
    }
}
