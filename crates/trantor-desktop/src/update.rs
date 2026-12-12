//! Updates on request: Help > About > "Check for updates".
//!
//! Nothing here runs by itself. Trantor never looks for updates on start,
//! on a timer or in the background; only the button in the About dialog
//! fetches the small version file, and only a second, explicit "Update and
//! restart" downloads anything.
//!
//! The version file (`MANIFEST_URL`) is served by the Utilities site from
//! GitHub's newest release:
//!
//! ```json
//! { "schema": 1, "name": "trantor", "version": "0.0.6", "tag": "v0.0.6",
//!   "date": "2026-12-14",
//!   "notes": "https://github.com/mughal/trantor/releases/tag/v0.0.6",
//!   "url": "https://github.com/mughal/trantor/releases/download/v0.0.6/trantor.exe",
//!   "size": 31457280, "sha256": "<64 hex digits>" }
//! ```
//!
//! The exe is only taken from this repository's GitHub releases
//! (`DOWNLOAD_PREFIX`), must have exactly the stated size and SHA-256, and
//! replaces the running exe by renaming (the old one is kept as
//! `trantor.exe.old` until the next start). The index, settings and models
//! live in the data folder and are not touched.

use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// Where "Check for updates" asks. Overridable with `TRANTOR_UPDATE_URL`
/// (for testing a release before it is published).
pub const MANIFEST_URL: &str = "https://utils.hrvertica.com/latest/trantor.json";

/// The only place an update is downloaded from.
pub const DOWNLOAD_PREFIX: &str = "https://github.com/mughal/trantor/releases/download/";

/// Largest exe accepted (the release exe is about 30 MB).
const MAX_SIZE: u64 = 512 * 1024 * 1024;

/// The version file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Manifest {
    pub version: String,
    #[serde(default)]
    pub date: Option<String>,
    /// The release page ("What's new").
    #[serde(default)]
    pub notes: Option<String>,
    pub url: String,
    pub size: u64,
    pub sha256: String,
}

/// Read and check a version file: the download must come from
/// `download_prefix`, and the size and SHA-256 must be usable.
pub fn parse_manifest(body: &str, download_prefix: &str) -> Result<Manifest, String> {
    let mut m: Manifest = serde_json::from_str(body)
        .map_err(|e| format!("the update information could not be read ({e})"))?;
    m.version = m.version.trim().trim_start_matches('v').to_owned();
    m.sha256 = m.sha256.trim().to_ascii_lowercase();
    if parse_version(&m.version).is_none() {
        return Err(format!(
            "the update has an unusual version \"{}\"",
            m.version
        ));
    }
    if !m.url.starts_with(download_prefix) || m.url.contains("..") {
        return Err("the update points somewhere other than Trantor's releases".to_owned());
    }
    if m.sha256.len() != 64 || !m.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("the update has no valid SHA-256".to_owned());
    }
    if m.size == 0 || m.size > MAX_SIZE {
        return Err("the update has an unusual size".to_owned());
    }
    Ok(m)
}

/// "0.0.6", "v1.2" or "1.2.3-rc.1" as numbers; a pre-release sorts before
/// its release.
fn parse_version(v: &str) -> Option<(Vec<u64>, bool)> {
    let v = v.trim().trim_start_matches('v');
    let (core, pre) = match v.split_once('-') {
        Some((c, _)) => (c, true),
        None => (v, false),
    };
    let nums: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    let mut nums = nums.filter(|n| !n.is_empty())?;
    while nums.len() < 3 {
        nums.push(0);
    }
    Some((nums, pre))
}

/// True when `latest` is a newer version than `current`.
pub fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some((a, a_pre)), Some((b, b_pre))) => match a.cmp(&b) {
            std::cmp::Ordering::Greater => true,
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => b_pre && !a_pre,
        },
        _ => false,
    }
}

/// Where an update stands, for the About dialog.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate {
        latest: String,
    },
    /// Newer version found; waiting for the user to confirm.
    Available(Manifest),
    Downloading {
        done: u64,
        total: u64,
    },
    /// Downloaded, checked and swapped in; restart to use it.
    Installed {
        version: String,
        exe: PathBuf,
    },
    Failed(String),
}

/// Paths and addresses one updater works with (tests point them elsewhere).
#[derive(Debug, Clone)]
pub struct UpdateConfig {
    pub manifest_url: String,
    pub download_prefix: String,
    pub current_version: String,
    pub exe: PathBuf,
}

impl UpdateConfig {
    /// The running exe, this build's version, the real addresses.
    pub fn for_this_exe() -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|e| format!("could not find Trantor's own exe ({e})"))?;
        Ok(Self {
            manifest_url: std::env::var("TRANTOR_UPDATE_URL")
                .ok()
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| MANIFEST_URL.to_owned()),
            download_prefix: DOWNLOAD_PREFIX.to_owned(),
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            exe,
        })
    }
}

/// Runs a check or an install on a background thread; the UI polls
/// [`Updater::state`].
#[derive(Debug, Default)]
pub struct Updater {
    state: Arc<Mutex<UpdateState>>,
    cancel: Arc<AtomicBool>,
}

impl Updater {
    pub fn state(&self) -> UpdateState {
        self.state.lock().map(|s| s.clone()).unwrap_or_default()
    }

    fn set(slot: &Mutex<UpdateState>, s: UpdateState) {
        if let Ok(mut g) = slot.lock() {
            *g = s;
        }
    }

    pub fn is_busy(&self) -> bool {
        matches!(
            self.state(),
            UpdateState::Checking | UpdateState::Downloading { .. }
        )
    }

    /// Ask the Utilities site for the newest version (the user pressed
    /// "Check for updates").
    pub fn check(&self, cfg: UpdateConfig) {
        if self.is_busy() {
            return;
        }
        Self::set(&self.state, UpdateState::Checking);
        let slot = Arc::clone(&self.state);
        std::thread::spawn(move || {
            let next = match fetch_manifest(&cfg) {
                Ok(m) if is_newer(&m.version, &cfg.current_version) => UpdateState::Available(m),
                Ok(m) => UpdateState::UpToDate { latest: m.version },
                Err(e) => UpdateState::Failed(e),
            };
            Self::set(&slot, next);
        });
    }

    /// Download, check and swap in the version found by [`Updater::check`]
    /// (the user confirmed with "Update and restart").
    pub fn install(&self, cfg: UpdateConfig) {
        let UpdateState::Available(m) = self.state() else {
            return;
        };
        self.cancel.store(false, Ordering::SeqCst);
        Self::set(
            &self.state,
            UpdateState::Downloading {
                done: 0,
                total: m.size,
            },
        );
        let slot = Arc::clone(&self.state);
        let cancel = Arc::clone(&self.cancel);
        std::thread::spawn(move || {
            let progress_slot = Arc::clone(&slot);
            let next = download_and_swap(&cfg, &m, &cancel, &move |done| {
                Self::set(
                    &progress_slot,
                    UpdateState::Downloading {
                        done,
                        total: m.size,
                    },
                );
            })
            .map(|exe| UpdateState::Installed {
                version: m.version.clone(),
                exe,
            })
            .unwrap_or_else(UpdateState::Failed);
            Self::set(&slot, next);
        });
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    /// Back to the plain About dialog ("Not now", or after a failure).
    pub fn dismiss(&self) {
        if !self.is_busy() {
            Self::set(&self.state, UpdateState::Idle);
        }
    }
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("trantor-update/", env!("CARGO_PKG_VERSION")))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(30)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .build()
        .new_agent()
}

/// Fetch and check the version file.
pub fn fetch_manifest(cfg: &UpdateConfig) -> Result<Manifest, String> {
    let resp = agent()
        .get(&cfg.manifest_url)
        .call()
        .map_err(|e| format!("could not reach the update server ({e})"))?;
    let mut body = String::new();
    resp.into_body()
        .into_reader()
        .take(64 * 1024)
        .read_to_string(&mut body)
        .map_err(|e| format!("could not read the update information ({e})"))?;
    parse_manifest(&body, &cfg.download_prefix)
}

/// Download `m` next to the exe, check it, and swap it in. Returns the
/// path of the (new) exe to start.
pub fn download_and_swap(
    cfg: &UpdateConfig,
    m: &Manifest,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<PathBuf, String> {
    if !m.url.starts_with(&cfg.download_prefix) {
        return Err("the update points somewhere other than Trantor's releases".to_owned());
    }
    let new = sibling(&cfg.exe, "new");
    let result = download_to(&m.url, m.size, &m.sha256, &new, cancel, progress);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&new);
        return Err(e);
    }
    swap_exe(&cfg.exe, &new)?;
    Ok(cfg.exe.clone())
}

fn download_to(
    url: &str,
    size: u64,
    sha256: &str,
    dest: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<(), String> {
    let resp = agent()
        .get(url)
        .call()
        .map_err(|e| format!("the download did not start ({e})"))?;
    let mut out = std::fs::File::create(dest).map_err(|e| {
        format!(
            "could not write next to Trantor ({}): {e}",
            dest.parent()
                .map(|p| p.display().to_string())
                .unwrap_or_default()
        )
    })?;
    let mut reader = resp.into_body().into_reader();
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut got = 0u64;
    loop {
        if cancel.load(Ordering::SeqCst) {
            return Err("the update was cancelled".to_owned());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("the download stopped ({e})"))?;
        if n == 0 {
            break;
        }
        got += n as u64;
        if got > size {
            return Err("the download is larger than the release says".to_owned());
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])
            .map_err(|e| format!("could not save the download ({e})"))?;
        progress(got);
    }
    if got != size {
        return Err(format!("the download ended early ({got} of {size} bytes)"));
    }
    let hash: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if hash != sha256 {
        return Err(
            "the download's SHA-256 does not match the release; nothing was changed".to_owned(),
        );
    }
    out.sync_all()
        .map_err(|e| format!("could not save the download ({e})"))?;
    Ok(())
}

/// `trantor.exe` -> `trantor.exe.<suffix>`.
fn sibling(exe: &Path, suffix: &str) -> PathBuf {
    let mut name = exe.file_name().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(suffix);
    exe.with_file_name(name)
}

/// Put `new` in place of `exe`. A running exe cannot be overwritten on
/// Windows but can be renamed, so the current one becomes `<exe>.old`
/// (removed on the next start) and is put back if the second rename fails.
pub fn swap_exe(exe: &Path, new: &Path) -> Result<(), String> {
    let old = sibling(exe, "old");
    if old.exists() {
        std::fs::remove_file(&old).map_err(|e| {
            format!(
                "could not remove the previous backup {} ({e})",
                old.display()
            )
        })?;
    }
    std::fs::rename(exe, &old)
        .map_err(|e| format!("could not move the current Trantor aside ({e})"))?;
    if let Err(e) = std::fs::rename(new, exe) {
        let _ = std::fs::rename(&old, exe);
        return Err(format!(
            "could not put the new Trantor in place ({e}); nothing was changed"
        ));
    }
    Ok(())
}

/// Remove the exe an earlier update left behind. Called on start.
pub fn clean_after_update(exe: &Path) {
    for suffix in ["old", "new"] {
        let p = sibling(exe, suffix);
        if p.exists() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Start the new exe; the caller then closes this window.
pub fn restart(exe: &Path) -> Result<(), String> {
    std::process::Command::new(exe)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("the update is installed, but Trantor could not restart ({e}); open it again yourself"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

    fn body(url: &str, sha: &str) -> String {
        format!(
            r#"{{"schema":1,"name":"trantor","version":"v0.0.6","tag":"v0.0.6",
               "url":"{url}","size":10,"sha256":"{sha}","notes":"https://example.test/n"}}"#
        )
    }

    #[test]
    fn versions_compare_by_number() {
        assert!(is_newer("0.0.6", "0.0.5"));
        assert!(is_newer("v0.1.0", "0.0.9"));
        assert!(is_newer("0.0.10", "0.0.9"));
        assert!(is_newer("1.0", "0.9.9"));
        assert!(is_newer("0.1.0", "0.1.0-rc.1"));
        assert!(!is_newer("0.1.0-rc.1", "0.1.0"));
        assert!(!is_newer("0.0.5", "0.0.5"));
        assert!(!is_newer("0.0.4", "0.0.5"));
        assert!(!is_newer("nightly", "0.0.5"));
    }

    #[test]
    fn manifest_must_point_at_the_releases_and_carry_a_hash() {
        let ok = parse_manifest(
            &body(
                &format!("{DOWNLOAD_PREFIX}v0.0.6/trantor.exe"),
                &HASH.to_uppercase(),
            ),
            DOWNLOAD_PREFIX,
        )
        .expect("valid");
        assert_eq!(ok.version, "0.0.6");
        assert_eq!(ok.sha256, HASH);
        assert_eq!(ok.size, 10);

        let elsewhere = parse_manifest(
            &body("https://evil.test/trantor.exe", HASH),
            DOWNLOAD_PREFIX,
        );
        assert!(elsewhere.is_err());
        let dotdot = parse_manifest(
            &body(&format!("{DOWNLOAD_PREFIX}../../x/trantor.exe"), HASH),
            DOWNLOAD_PREFIX,
        );
        assert!(dotdot.is_err());
        let no_hash = parse_manifest(
            &body(&format!("{DOWNLOAD_PREFIX}v0.0.6/trantor.exe"), "abc"),
            DOWNLOAD_PREFIX,
        );
        assert!(no_hash.is_err());
        assert!(parse_manifest("<html>", DOWNLOAD_PREFIX).is_err());
    }

    #[test]
    fn swap_keeps_the_old_exe_until_next_start() {
        let dir = tempfile::tempdir().expect("tmp");
        let exe = dir.path().join("trantor.exe");
        let new = dir.path().join("trantor.exe.new");
        std::fs::write(&exe, b"old build").expect("write");
        std::fs::write(&new, b"new build").expect("write");
        swap_exe(&exe, &new).expect("swap");
        assert_eq!(std::fs::read(&exe).expect("read"), b"new build");
        assert_eq!(
            std::fs::read(dir.path().join("trantor.exe.old")).expect("read"),
            b"old build"
        );
        assert!(!new.exists());
        clean_after_update(&exe);
        assert!(!dir.path().join("trantor.exe.old").exists());
        assert!(exe.exists());
    }

    #[test]
    fn a_failed_swap_puts_the_old_exe_back() {
        let dir = tempfile::tempdir().expect("tmp");
        let exe = dir.path().join("trantor.exe");
        std::fs::write(&exe, b"old build").expect("write");
        let missing = dir.path().join("trantor.exe.new");
        assert!(swap_exe(&exe, &missing).is_err());
        assert_eq!(std::fs::read(&exe).expect("read"), b"old build");
    }

    /// One-shot HTTP server on localhost serving `bytes`.
    fn serve(bytes: Vec<u8>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut req = [0u8; 2048];
                let _ = s.read(&mut req);
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    bytes.len()
                );
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(&bytes);
            }
        });
        format!("http://{addr}/")
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn setup(payload: &[u8], claimed_sha: &str) -> (tempfile::TempDir, UpdateConfig, Manifest) {
        let dir = tempfile::tempdir().expect("tmp");
        let exe = dir.path().join("trantor.exe");
        std::fs::write(&exe, b"old build").expect("write");
        let prefix = serve(payload.to_vec());
        let cfg = UpdateConfig {
            manifest_url: String::new(),
            download_prefix: prefix.clone(),
            current_version: "0.0.5".to_owned(),
            exe,
        };
        let m = Manifest {
            version: "0.0.6".to_owned(),
            date: None,
            notes: None,
            url: format!("{prefix}trantor.exe"),
            size: payload.len() as u64,
            sha256: claimed_sha.to_owned(),
        };
        (dir, cfg, m)
    }

    #[test]
    fn a_checked_download_replaces_the_exe() {
        let payload = b"synthetic new trantor build".to_vec();
        let (_dir, cfg, m) = setup(&payload, &sha(&payload));
        let stop = AtomicBool::new(false);
        let exe = download_and_swap(&cfg, &m, &stop, &|_| {}).expect("update");
        assert_eq!(std::fs::read(exe).expect("read"), payload);
    }

    #[test]
    fn a_hash_mismatch_changes_nothing() {
        let payload = b"tampered build".to_vec();
        let (dir, cfg, m) = setup(&payload, HASH);
        let stop = AtomicBool::new(false);
        let err = download_and_swap(&cfg, &m, &stop, &|_| {}).expect_err("rejected");
        assert!(err.contains("SHA-256"), "{err}");
        assert_eq!(std::fs::read(&cfg.exe).expect("read"), b"old build");
        assert!(!dir.path().join("trantor.exe.new").exists());
    }
}
