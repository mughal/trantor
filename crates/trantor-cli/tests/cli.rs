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

#[test]
fn search_is_labelled_as_mock() {
    let out = cli().args(["search", "budget"]).output().expect("run");
    assert!(out.status.success());
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("mock data"), "{stdout}");
    assert!(stdout.contains("budget_final2.xlsx"), "{stdout}");
}

#[test]
fn empty_search_fails_cleanly() {
    let out = cli().args(["search", "  "]).output().expect("run");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("query is empty"));
}

#[test]
fn unknown_command_is_rejected() {
    let out = cli().arg("frobnicate").output().expect("run");
    assert!(!out.status.success());
}
