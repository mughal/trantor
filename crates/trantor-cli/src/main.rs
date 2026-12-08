//! `trantor-cli`: command-line entry point.
//!
//! - `--version` prints the build version.
//! - `doctor` runs local, offline self-checks and reports capability status.
//! - `roots add|list|remove` manages the folders Trantor may index.
//! - `scan [ROOT]` scans one root (or all) in the foreground.
//! - `search <query>` searches file names in the real index.
//!
//! The index lives in the per-user data directory (`TRANTOR_DATA_DIR`
//! overrides it), shared with the desktop app.

mod doctor;

use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::process::ExitCode;
use trantor_app::{AppCommands, LocalApp, LocalOptions};
use trantor_domain::{CancelToken, FileState, RootId, SearchMode, SearchRequest, TrantorResult};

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
    /// Manage the folders Trantor may index.
    Roots {
        #[command(subcommand)]
        command: RootsCommand,
    },
    /// Scan a folder now (all folders if no id is given), then read the
    /// text of new or changed documents. Resumes an interrupted scan.
    Scan {
        /// Root id from `roots list`.
        root: Option<i64>,
        /// Only record files; skip reading document text.
        #[arg(long)]
        no_content: bool,
    },
    /// Search file names, paths and document text in the index.
    Search {
        query: String,
        /// Match file names and paths only, not document text.
        #[arg(long)]
        names_only: bool,
        #[arg(long, default_value_t = 20)]
        limit: u32,
        /// Restrict to one root id.
        #[arg(long)]
        root: Option<i64>,
        /// Also show files that are missing or on offline drives.
        #[arg(long)]
        all: bool,
    },
    /// Semantic (meaning-based) search model: status, download, own model.
    Model {
        #[command(subcommand)]
        command: ModelCommand,
    },
}

#[derive(Debug, Subcommand)]
enum ModelCommand {
    /// Show the model and how many text chunks have vectors.
    Status,
    /// Download the built-in English model (BGE small, about 134 MB) and use it.
    Download,
    /// Use your own ONNX embedding model folder (model.onnx, tokenizer.json,
    /// optional trantor-model.json).
    Use { folder: PathBuf },
    /// Turn semantic search off (keyword search keeps working).
    Off,
}

#[derive(Debug, Subcommand)]
enum RootsCommand {
    /// Approve a folder for indexing (does not scan; run `scan` next).
    Add { path: PathBuf },
    /// List approved folders.
    List,
    /// Forget a folder and its index data. Your files are not touched.
    Remove { root: i64 },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Command::Doctor { check_database } = cli.command {
        let report = doctor::run(check_database);
        print!("{}", report.render());
        println!(
            "onnx runtime: {}",
            trantor_app::semantic::onnx_runtime_status()
        );
        return if report.healthy() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    let result = trantor_app::paths::database_path()
        .and_then(|db| {
            LocalApp::open_with(
                &db,
                LocalOptions {
                    background_indexer: false,
                },
            )
        })
        .and_then(|app| run(&app, cli.command));
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {}", e.message);
            ExitCode::from(2)
        }
    }
}

fn run(app: &LocalApp, command: Command) -> TrantorResult<ExitCode> {
    match command {
        Command::Doctor { .. } => unreachable!("handled in main"),
        Command::Roots { command } => roots(app, command),
        Command::Scan { root, no_content } => scan(app, root, !no_content),
        Command::Search {
            query,
            names_only,
            limit,
            root,
            all,
        } => search(app, &query, names_only, limit, root, all),
        Command::Model { command } => model(app, command),
    }
}

fn roots(app: &LocalApp, command: RootsCommand) -> TrantorResult<ExitCode> {
    match command {
        RootsCommand::Add { path } => {
            let r = app.add_root(&path)?;
            println!("added root {}: {}", r.id, r.path.display());
            println!("run `trantor-cli scan {}` to index it", r.id);
        }
        RootsCommand::List => {
            let roots = app.roots()?;
            if roots.is_empty() {
                println!("no folders yet; add one with `trantor-cli roots add <path>`");
            }
            for r in roots {
                println!(
                    "{:>4}  {:<12} {}",
                    r.id.0,
                    format!("{:?}", r.state).to_lowercase(),
                    r.path.display()
                );
            }
        }
        RootsCommand::Remove { root } => {
            app.remove_root(RootId(root))?;
            println!("removed root {root} from the index (files on disk untouched)");
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn scan(app: &LocalApp, root: Option<i64>, content: bool) -> TrantorResult<ExitCode> {
    let ids: Vec<RootId> = match root {
        Some(id) => vec![RootId(id)],
        None => app.roots()?.into_iter().map(|r| r.id).collect(),
    };
    if ids.is_empty() {
        println!("no folders to scan; add one with `trantor-cli roots add <path>`");
        return Ok(ExitCode::SUCCESS);
    }
    let mut failed = false;
    for id in ids {
        let progress = |n: u64| eprint!("\r  {n} files seen");
        match app.scan_now(id, &CancelToken::new(), &progress) {
            Ok(r) => {
                eprintln!();
                let s = &r.summary;
                println!(
                    "root {id}: {} files seen, {} skipped, {} unreadable, {} newly missing{}",
                    s.discovered,
                    s.skipped,
                    s.failed,
                    r.marked_missing,
                    if r.resumed { " (resumed)" } else { "" }
                );
            }
            Err(e) => {
                eprintln!();
                eprintln!("root {id}: {}", e.message);
                failed = true;
            }
        }
    }
    if content {
        extract_all(app)?;
        let n = app.embed_now(&|n| eprint!("\r  {n} text chunks embedded"))?;
        if n > 0 {
            eprintln!();
            println!("semantic: {n} text chunks embedded");
        }
    }
    Ok(if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

/// Read the text of every document waiting for extraction.
fn extract_all(app: &LocalApp) -> TrantorResult<()> {
    let (mut ok, mut not) = (0u64, 0u64);
    loop {
        let r = trantor_app::content::extract_batch(
            app.store(),
            &CancelToken::new(),
            &|| false,
            &|_| {},
        )?;
        if r.processed() == 0 {
            break;
        }
        ok += u64::from(r.extracted);
        not += u64::from(r.not_extracted);
        eprint!("\r  {ok} documents read");
    }
    if ok + not > 0 {
        eprintln!();
        println!("documents: {ok} read, {not} could not be read (still found by name)");
    }
    Ok(())
}

fn model(app: &LocalApp, command: ModelCommand) -> TrantorResult<ExitCode> {
    use trantor_app::SemanticState;
    match command {
        ModelCommand::Status => app.prepare_semantic()?,
        ModelCommand::Download => {
            app.download_semantic_model()?;
            let mut last_mb = u64::MAX;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(250));
                match app.semantic_status().state {
                    SemanticState::Downloading { done, total } => {
                        // Print only when the whole-MB figure changes.
                        if done / 1_000_000 != last_mb {
                            last_mb = done / 1_000_000;
                            eprint!("\r  {} of {} MB", last_mb, total / 1_000_000);
                        }
                    }
                    SemanticState::Failed(e) => {
                        eprintln!();
                        eprintln!("{e}");
                        return Ok(ExitCode::FAILURE);
                    }
                    _ => break,
                }
            }
            eprintln!();
            app.embed_now(&|_| {})?;
        }
        ModelCommand::Use { folder } => {
            app.use_semantic_model_folder(&folder)?;
            app.embed_now(&|_| {})?;
        }
        ModelCommand::Off => app.disable_semantic()?,
    }
    let s = app.semantic_status();
    let state = match &s.state {
        SemanticState::Unavailable => "not in this build".to_owned(),
        SemanticState::Off => format!(
            "off\n\n{}\n\n{}\n\n{}\nRun `trantor-cli model download` to fetch it ({} MB).",
            trantor_app::semantic_copy::TITLE,
            trantor_app::semantic_copy::PITCH,
            trantor_app::semantic_copy::PRIVACY,
            s.download_bytes / 1_000_000
        ),
        SemanticState::Downloading { done, total } => {
            format!(
                "downloading {} of {} MB",
                done / 1_000_000,
                total / 1_000_000
            )
        }
        SemanticState::Loading => "loading".to_owned(),
        SemanticState::Ready => format!(
            "ready: {} on {} ({} chunks embedded, {} waiting)",
            s.model_name.as_deref().unwrap_or("model"),
            s.engine.as_deref().unwrap_or("tract"),
            s.embedded,
            s.pending
        ),
        SemanticState::Failed(e) => format!("failed: {e}"),
    };
    println!("semantic search: {state}");
    Ok(if matches!(s.state, SemanticState::Failed(_)) {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

fn search(
    app: &LocalApp,
    query: &str,
    names_only: bool,
    limit: u32,
    root: Option<i64>,
    all: bool,
) -> TrantorResult<ExitCode> {
    let mut request = SearchRequest::new(query);
    if names_only {
        request.mode = SearchMode::Filename;
    } else {
        app.prepare_semantic()?;
    }
    request.limit = limit;
    request.filters.include_non_present = all;
    if let Some(r) = root {
        request.filters.roots = vec![RootId(r)];
    }
    let page = app.search(&request)?;
    for hit in &page.hits {
        let tag = match hit.state {
            FileState::Present => "",
            FileState::Missing => " [missing]",
            FileState::Offline => " [offline]",
            FileState::Excluded => " [excluded]",
            FileState::Unreadable => " [unreadable]",
        };
        println!("{}{tag}", hit.path.display());
        if hit.match_kind == trantor_domain::MatchKind::Semantic {
            println!("    (similar meaning)");
        }
        if let Some(e) = &hit.excerpt {
            let at = hit.provenance.as_ref().and_then(|p| {
                p.page
                    .map(|n| format!("page {n}"))
                    .or_else(|| p.slide.map(|n| format!("slide {n}")))
                    .or_else(|| p.sheet.as_ref().map(|s| format!("sheet {s}")))
            });
            match at {
                Some(at) => println!("    {at}: {e}"),
                None => println!("    {e}"),
            }
        }
    }
    println!(
        "{} of {} result(s){}",
        page.hits.len(),
        page.total.unwrap_or(0),
        if page.index_incomplete {
            " (index incomplete: some folders or documents are still being indexed)"
        } else {
            ""
        }
    );
    Ok(ExitCode::SUCCESS)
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
