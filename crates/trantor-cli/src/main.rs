//! `trantor-cli`: command-line entry point.
//!
//! Phase 0 commands:
//! - `--version` prints the build version.
//! - `doctor` runs local, offline self-checks and reports capability status.
//! - `search <query>` runs against synthetic mock data (clearly labelled).

mod doctor;

use clap::{Parser, Subcommand};
use std::process::ExitCode;
use trantor_app::{AppCommands, MockApp};
use trantor_domain::{SearchMode, SearchRequest};

#[derive(Debug, Parser)]
#[command(
    name = "trantor-cli",
    version,
    about = "Find what you know is somewhere on your computer."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check the local environment: data directory, SQLite, migrations, capabilities.
    Doctor {
        /// Also open (and migrate) the real per-user database instead of only
        /// an in-memory self-test.
        #[arg(long)]
        check_database: bool,
    },
    /// Search synthetic mock data (Phase 0 placeholder; no real index yet).
    Search {
        query: String,
        #[arg(long, default_value_t = 20)]
        limit: u32,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Doctor { check_database } => {
            let report = doctor::run(check_database);
            print!("{}", report.render());
            if report.healthy() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Command::Search { query, limit } => search(&query, limit),
    }
}

fn search(query: &str, limit: u32) -> ExitCode {
    let app = MockApp::with_sample_data();
    let mut request = SearchRequest::new(query);
    request.mode = SearchMode::Filename;
    request.limit = limit;
    match app.search(&request) {
        Ok(page) => {
            println!("[mock data: Phase 0 placeholder, no real files were searched]");
            for hit in &page.hits {
                println!(
                    "{:<14} {}",
                    format!("{:?}", hit.match_kind),
                    hit.display_path
                );
            }
            println!(
                "{} of {} result(s)",
                page.hits.len(),
                page.total.unwrap_or(0)
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_doctor() {
        let cli = Cli::try_parse_from(["trantor-cli", "doctor"]).expect("parse");
        assert!(matches!(
            cli.command,
            Command::Doctor {
                check_database: false
            }
        ));
    }
}
