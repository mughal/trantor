//! Downloading a built-in model. Runs only on an explicit user request
//! (AGENTS.md rule 5): files go to a temporary folder, each is checked
//! against its pinned SHA-256, and the folder is renamed into place only
//! when everything matches. Nothing about the user is sent; it is a plain
//! HTTPS GET of public files.

use crate::catalog::{BuiltinModel, Digest};
use sha1::Sha1;
use sha2::{Digest as _, Sha256};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use trantor_domain::{CancelToken, ErrorKind, TrantorError, TrantorResult};

/// Folder a built-in model lives in under `models_dir`.
#[must_use]
pub fn model_dir(models_dir: &Path, model: &BuiltinModel) -> PathBuf {
    models_dir.join(model.id)
}

/// Whether the model is fully downloaded.
#[must_use]
pub fn is_installed(models_dir: &Path, model: &BuiltinModel) -> bool {
    let dir = model_dir(models_dir, model);
    model.files.iter().all(|f| dir.join(f.name).is_file()) && dir.join(crate::CONFIG_FILE).is_file()
}

/// Download `model` into `models_dir/<id>`. `progress(done, total)` is
/// called as bytes arrive. Returns the model folder.
pub fn download(
    models_dir: &Path,
    model: &BuiltinModel,
    progress: &dyn Fn(u64, u64),
    cancel: &CancelToken,
) -> TrantorResult<PathBuf> {
    let dest = model_dir(models_dir, model);
    let tmp = models_dir.join(format!(".{}.partial", model.id));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir_all(&tmp)?;
    let total = model.download_size();
    let mut done = 0u64;
    let agent = ureq::Agent::config_builder()
        .user_agent("trantor-model-download")
        .build()
        .new_agent();
    for f in model.files {
        let resp = agent.get(f.url).call().map_err(|e| {
            TrantorError::new(ErrorKind::External, format!("download {}: {e}", f.name))
        })?;
        let mut reader = resp.into_body().into_reader();
        let path = tmp.join(f.name);
        let mut out = std::fs::File::create(&path)?;
        // SHA-256 is computed while streaming; a git blob id needs the
        // length first, so it is computed from the stored file afterwards.
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 256 * 1024];
        let mut got = 0u64;
        loop {
            cancel.check()?;
            let n = reader.read(&mut buf).map_err(|e| {
                TrantorError::new(ErrorKind::External, format!("download {}: {e}", f.name))
            })?;
            if n == 0 {
                break;
            }
            got += n as u64;
            if got > f.size.saturating_mul(2) {
                return Err(TrantorError::new(
                    ErrorKind::LimitExceeded,
                    format!("{} is larger than expected", f.name),
                ));
            }
            hasher.update(&buf[..n]);
            out.write_all(&buf[..n])?;
            done += n as u64;
            progress(done, total);
        }
        out.sync_all()?;
        let hex = |d: &[u8]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let ok = match f.digest {
            Digest::Sha256(want) => hex(&hasher.finalize()) == want,
            Digest::GitBlobSha1(want) => {
                let bytes = std::fs::read(&path)?;
                hex(&git_blob_sha1(&bytes)) == want
            }
        };
        if !ok {
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                format!("{} failed its checksum; nothing was installed", f.name),
            ));
        }
    }
    let cfg = serde_json::to_string_pretty(&model.config())
        .map_err(|e| TrantorError::internal(e.to_string()))?;
    std::fs::write(tmp.join(crate::CONFIG_FILE), cfg)?;
    if dest.exists() {
        std::fs::remove_dir_all(&dest)?;
    }
    std::fs::rename(&tmp, &dest)?;
    Ok(dest)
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
