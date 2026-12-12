//! Downloading a built-in model. Runs only on an explicit user request
//! (AGENTS.md rule 5): files go to a temporary folder, each is checked
//! against its pinned SHA-256, and the folder is renamed into place only
//! when everything matches. Nothing about the user is sent; it is a plain
//! HTTPS GET of public files.

use crate::catalog::{BuiltinModel, Digest, ModelFile};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use trantor_domain::{CancelToken, ErrorKind, TrantorError, TrantorResult};

/// A set of pinned files downloaded together into `models_dir/<id>`, with
/// a small marker file written last (a model's configuration). The folder
/// counts as installed only when every file and the marker are there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSet {
    pub id: &'static str,
    pub display_name: &'static str,
    pub files: &'static [ModelFile],
    /// Name of the marker file inside the folder.
    pub marker: &'static str,
    /// Its contents.
    pub marker_contents: String,
}

impl FileSet {
    /// The download of a built-in embedding model.
    #[must_use]
    pub fn of_model(model: &BuiltinModel) -> Self {
        Self {
            id: model.id,
            display_name: model.display_name,
            files: model.files,
            marker: crate::CONFIG_FILE,
            marker_contents: serde_json::to_string_pretty(&model.config()).unwrap_or_default(),
        }
    }

    /// Total download size in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// Folder of the installed set.
    #[must_use]
    pub fn dir(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(self.id)
    }

    fn partial_dir(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(format!(".{}.partial", self.id))
    }

    /// Whether every file is installed.
    #[must_use]
    pub fn is_installed(&self, models_dir: &Path) -> bool {
        let dir = self.dir(models_dir);
        self.files.iter().all(|f| dir.join(f.name).is_file()) && dir.join(self.marker).is_file()
    }

    /// True when every file of an earlier download is on disk at its full
    /// size but was never checked and moved into place (the app closed at
    /// the last moment). [`Self::finish_from_disk`] completes it offline.
    #[must_use]
    pub fn partial_is_complete(&self, models_dir: &Path) -> bool {
        let tmp = self.partial_dir(models_dir);
        self.files.iter().all(|f| {
            std::fs::metadata(tmp.join(f.name)).is_ok_and(|m| m.is_file() && m.len() == f.size)
        })
    }

    /// Usable without downloading anything: installed, or fully
    /// downloaded and only waiting for its checksum check.
    #[must_use]
    pub fn is_on_disk(&self, models_dir: &Path) -> bool {
        self.is_installed(models_dir) || self.partial_is_complete(models_dir)
    }

    /// Download the files (resuming an earlier attempt), check them and
    /// move them into place. `progress(done, total)` is called as bytes
    /// arrive. Returns the folder.
    pub fn download(
        &self,
        models_dir: &Path,
        progress: &dyn Fn(u64, u64),
        cancel: &CancelToken,
    ) -> TrantorResult<PathBuf> {
        let dest = self.dir(models_dir);
        if self.is_installed(models_dir) {
            return Ok(dest);
        }
        // Partial files are kept, so pressing Download again resumes.
        let tmp = self.partial_dir(models_dir);
        std::fs::create_dir_all(&tmp)?;
        let total = self.size();
        let mut done = 0u64;
        let agent = ureq::Agent::config_builder()
            .user_agent("trantor-model-download")
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_recv_response(Some(Duration::from_secs(60)))
            // A stalled connection is dropped and resumed rather than hanging.
            .timeout_per_read(Some(Duration::from_secs(60)))
            .build()
            .new_agent();
        for f in self.files {
            let path = tmp.join(f.name);
            let before = done;
            fetch_resumable(&agent, f.url, f.name, f.size, &path, cancel, &|got| {
                progress(before + got, total);
            })?;
            done = before + std::fs::metadata(&path)?.len();
        }
        self.install_verified(models_dir, &tmp)
    }

    /// Install a complete earlier download from disk: check each file
    /// against its pinned digest and move the folder into place. Never
    /// touches the network. Returns the folder.
    pub fn finish_from_disk(&self, models_dir: &Path) -> TrantorResult<PathBuf> {
        if self.is_installed(models_dir) {
            return Ok(self.dir(models_dir));
        }
        if !self.partial_is_complete(models_dir) {
            return Err(TrantorError::new(
                ErrorKind::NotFound,
                format!("{} is not fully downloaded", self.display_name),
            ));
        }
        self.install_verified(models_dir, &self.partial_dir(models_dir))
    }

    /// Check every file in `tmp` against its digest, write the marker and
    /// rename `tmp` to the folder.
    fn install_verified(&self, models_dir: &Path, tmp: &Path) -> TrantorResult<PathBuf> {
        let dest = self.dir(models_dir);
        for f in self.files {
            let path = tmp.join(f.name);
            // SHA-256 is computed from the finished file (a resumed
            // download has no single stream to hash).
            let mut hasher = Sha256::new();
            let mut file = std::fs::File::open(&path)?;
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            let hex = |d: &[u8]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
            let ok = match f.digest {
                Digest::Sha256(want) => hex(&hasher.finalize()) == want,
                Digest::GitBlobSha1(want) => {
                    let bytes = std::fs::read(&path)?;
                    hex(&git_blob_sha1(&bytes)) == want
                }
            };
            if !ok {
                let _ = std::fs::remove_dir_all(tmp);
                return Err(TrantorError::new(
                    ErrorKind::InvalidInput,
                    format!("{} failed its checksum; nothing was installed", f.name),
                ));
            }
        }
        std::fs::write(tmp.join(self.marker), &self.marker_contents)?;
        if dest.exists() {
            std::fs::remove_dir_all(&dest)?;
        }
        std::fs::rename(tmp, &dest)?;
        Ok(dest)
    }
}

/// Folder a built-in model lives in under `models_dir`.
#[must_use]
pub fn model_dir(models_dir: &Path, model: &BuiltinModel) -> PathBuf {
    models_dir.join(model.id)
}

/// Whether the model is fully downloaded.
#[must_use]
pub fn is_installed(models_dir: &Path, model: &BuiltinModel) -> bool {
    FileSet::of_model(model).is_installed(models_dir)
}

/// Download `model` into `models_dir/<id>`. `progress(done, total)` is
/// called as bytes arrive. Returns the model folder.
pub fn download(
    models_dir: &Path,
    model: &BuiltinModel,
    progress: &dyn Fn(u64, u64),
    cancel: &CancelToken,
) -> TrantorResult<PathBuf> {
    FileSet::of_model(model).download(models_dir, progress, cancel)
}

/// See [`FileSet::partial_is_complete`].
#[must_use]
pub fn partial_is_complete(models_dir: &Path, model: &BuiltinModel) -> bool {
    FileSet::of_model(model).partial_is_complete(models_dir)
}

/// See [`FileSet::is_on_disk`].
#[must_use]
pub fn is_on_disk(models_dir: &Path, model: &BuiltinModel) -> bool {
    FileSet::of_model(model).is_on_disk(models_dir)
}

/// See [`FileSet::finish_from_disk`].
pub fn finish_from_disk(models_dir: &Path, model: &BuiltinModel) -> TrantorResult<PathBuf> {
    FileSet::of_model(model).finish_from_disk(models_dir)
}

/// Attempts per file; each resumes where the last one stopped.
const ATTEMPTS: u32 = 8;

/// Download `url` to `path`, resuming with HTTP Range requests after a
/// dropped connection. `on_progress` gets the bytes stored so far.
#[allow(clippy::too_many_arguments)]
fn fetch_resumable(
    agent: &ureq::Agent,
    url: &str,
    name: &str,
    expected: u64,
    path: &Path,
    cancel: &CancelToken,
    on_progress: &dyn Fn(u64),
) -> TrantorResult<()> {
    let ext = |e: String| TrantorError::new(ErrorKind::External, format!("download {name}: {e}"));
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let mut last_err = String::new();
    for attempt in 0..ATTEMPTS {
        cancel.check()?;
        if attempt > 0 {
            std::thread::sleep(Duration::from_secs(u64::from(attempt.min(5)) * 2));
        }
        let have = out.metadata()?.len();
        if have == expected {
            return Ok(());
        }
        if have > expected {
            out.set_len(0)?;
            continue;
        }
        let mut req = agent.get(url);
        if have > 0 {
            req = req.header("Range", &format!("bytes={have}-"));
        }
        let resp = match req.call() {
            Ok(r) => r,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if have > 0 && resp.status().as_u16() != 206 {
            // Server ignored the range: start this file over.
            out.set_len(0)?;
            out.seek(std::io::SeekFrom::Start(0))?;
        }
        let mut got = out.metadata()?.len();
        let mut reader = resp.into_body().into_reader();
        let mut buf = vec![0u8; 256 * 1024];
        let result: Result<(), String> = loop {
            if cancel.is_cancelled() {
                return Err(TrantorError::cancelled());
            }
            match reader.read(&mut buf) {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    got += n as u64;
                    if got > expected {
                        return Err(TrantorError::new(
                            ErrorKind::LimitExceeded,
                            format!("{name} is larger than expected"),
                        ));
                    }
                    out.write_all(&buf[..n])?;
                    on_progress(got);
                }
                Err(e) => break Err(e.to_string()),
            }
        };
        out.flush()?;
        match result {
            Ok(()) if got == expected => {
                out.sync_all()?;
                return Ok(());
            }
            Ok(()) => last_err = format!("connection closed at {got} of {expected} bytes"),
            Err(e) => last_err = e,
        }
    }
    Err(ext(format!(
        "gave up after {ATTEMPTS} attempts: {last_err}"
    )))
}

/// Git's blob id for `bytes`.
#[must_use]
pub fn git_blob_sha1(bytes: &[u8]) -> Vec<u8> {
    let mut h = Sha1::new();
    h.update(format!("blob {}\0", bytes.len()).as_bytes());
    h.update(bytes);
    h.finalize().to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;
    use std::net::TcpListener;

    /// Serves `body`; the first response is cut off after `cut` bytes, later
    /// ones honour `Range: bytes=N-` with 206.
    fn flaky_server(body: Vec<u8>, cut: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");
        std::thread::spawn(move || {
            for (i, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { return };
                let mut reader = std::io::BufReader::new(stream.try_clone().expect("clone"));
                let mut from = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(r) = line.to_lowercase().strip_prefix("range: bytes=") {
                        from = r.trim().trim_end_matches('-').parse().unwrap_or(0);
                    }
                }
                let rest = &body[from..];
                let status = if from > 0 {
                    "206 Partial Content"
                } else {
                    "200 OK"
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    rest.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let send = if i == 0 {
                    &rest[..cut.min(rest.len())]
                } else {
                    rest
                };
                let _ = stream.write_all(send);
            }
        });
        format!("http://{addr}/model.onnx")
    }

    #[test]
    fn dropped_connection_resumes_with_range() {
        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let url = flaky_server(body.clone(), 70_000);
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("f");
        let agent = ureq::Agent::config_builder()
            .timeout_per_read(Some(Duration::from_secs(5)))
            .build()
            .new_agent();
        fetch_resumable(
            &agent,
            &url,
            "f",
            body.len() as u64,
            &path,
            &CancelToken::new(),
            &|_| {},
        )
        .expect("download");
        assert_eq!(std::fs::read(&path).expect("read"), body);
    }

    #[test]
    fn partial_download_needs_every_byte_before_it_counts() {
        let d = tempfile::tempdir().expect("dir");
        let model = crate::catalog::default_model();
        assert!(!is_on_disk(d.path(), model));
        let tmp = FileSet::of_model(model).partial_dir(d.path());
        std::fs::create_dir_all(&tmp).expect("mkdir");
        for f in model.files {
            std::fs::write(tmp.join(f.name), b"short").expect("write");
        }
        assert!(!partial_is_complete(d.path(), model), "sizes differ");
        let err = finish_from_disk(d.path(), model).expect_err("incomplete");
        assert_eq!(err.kind, ErrorKind::NotFound);
        // Full-size files with the wrong bytes fail the checksum and are
        // removed, so the next attempt starts clean.
        for f in model.files {
            let file = std::fs::File::create(tmp.join(f.name)).expect("create");
            file.set_len(f.size).expect("size");
        }
        assert!(partial_is_complete(d.path(), model));
        assert!(is_on_disk(d.path(), model));
        assert!(finish_from_disk(d.path(), model).is_err());
        assert!(!tmp.exists());
        assert!(!is_installed(d.path(), model));
    }

    #[test]
    fn git_blob_id_matches_git() {
        // `printf 'hello\n' | git hash-object --stdin`
        let id: String = git_blob_sha1(b"hello\n")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(id, "ce013625030ba8dba906f756967f9e9ca394464a");
    }
}
