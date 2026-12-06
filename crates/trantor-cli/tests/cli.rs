//! Black-box tests of the built `trantor-cli` binary.

use std::process::Command;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_trantor-cli"))
}

#[test]
fn version_prints_package_version() {
    let out = cli().arg("--version").output().expect("run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains(env!("CARGO_PKG_VERSION")), "{stdout}");
}

#[test]
fn doctor_with_database_succeeds_in_temp_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let out = cli()
        .args(["doctor", "--check-database"])
        .env("TRANTOR_DATA_DIR", dir.path())
        .output()
        .expect("run");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("integrity ok"), "{stdout}");
    assert!(dir.path().join("trantor.sqlite3").exists());
}

fn cli_in(data: &std::path::Path) -> Command {
    let mut c = cli();
    c.env("TRANTOR_DATA_DIR", data);
    c
}

fn run_ok(data: &std::path::Path, args: &[&str]) -> String {
    let out = cli_in(data).args(args).output().expect("run");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "{args:?}: {stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

#[test]
fn add_scan_search_list_remove() {
    let data = tempfile::tempdir().expect("data");
    let files = tempfile::tempdir().expect("files");
    std::fs::create_dir_all(files.path().join("finance")).expect("mkdir");
    std::fs::write(files.path().join("finance/budget_final2.xlsx"), b"x").expect("write");
    std::fs::write(
        files.path().join("notes.txt"),
        b"Reservoir inspection is due in March.",
    )
    .expect("write");
    let root = files.path().to_str().expect("utf8");

    let out = run_ok(data.path(), &["roots", "add", root]);
    assert!(out.contains("added root 1"), "{out}");
    let out = run_ok(data.path(), &["search", "budget"]);
    assert!(out.contains("0 of 0"), "not scanned yet: {out}");
    assert!(out.contains("index incomplete"), "{out}");

    let out = run_ok(data.path(), &["scan"]);
    assert!(out.contains("2 files seen"), "{out}");
    assert!(
        out.contains("documents: 1 read, 1 could not be read"),
        "{out}"
    );
    let out = run_ok(data.path(), &["search", "budget"]);
    assert!(out.contains("budget_final2.xlsx"), "{out}");
    assert!(out.contains("1 of 1"), "{out}");
    let out = run_ok(data.path(), &["search", "reservoir inspection"]);
    assert!(out.contains("notes.txt"), "{out}");
    assert!(out.contains("Reservoir inspection is due"), "{out}");
    let out = run_ok(data.path(), &["search", "--names-only", "reservoir"]);
    assert!(out.contains("0 of 0"), "{out}");

    let out = run_ok(data.path(), &["roots", "list"]);
    assert!(out.contains("idle"), "{out}");
    run_ok(data.path(), &["roots", "remove", "1"]);
    let out = run_ok(data.path(), &["roots", "list"]);
    assert!(out.contains("no folders yet"), "{out}");
    assert!(files.path().join("notes.txt").exists());
}

#[test]
fn overlapping_root_is_refused() {
    let data = tempfile::tempdir().expect("data");
    let files = tempfile::tempdir().expect("files");
    std::fs::create_dir_all(files.path().join("inner")).expect("mkdir");
    run_ok(
        data.path(),
        &["roots", "add", files.path().to_str().expect("utf8")],
    );
    let out = cli_in(data.path())
        .args([
            "roots",
            "add",
            files.path().join("inner").to_str().expect("utf8"),
        ])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("overlap"));
}

#[test]
fn empty_search_fails_cleanly() {
    let data = tempfile::tempdir().expect("data");
    let out = cli_in(data.path())
        .args(["search", "  "])
        .output()
        .expect("run");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("query is empty"));
}

#[test]
fn unknown_command_is_rejected() {
    let out = cli().arg("frobnicate").output().expect("run");
    assert!(!out.status.success());
}
