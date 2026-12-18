//! Local text embedding models for Trantor's semantic search (Phase 3).
//!
//! Models run fully offline with [`tract`](https://github.com/sonos/tract),
//! a pure-Rust ONNX runtime, so no native runtime DLL is needed and the
//! build never downloads binaries. A model is a folder holding
//! `model.onnx` (a BERT-style encoder: `input_ids`, `attention_mask`,
//! optional `token_type_ids` in; token states or a pooled vector out) and a
//! Hugging Face `tokenizer.json`, plus an optional `trantor-model.json`
//! ([`ModelConfig`]) describing pooling and query prefix.
//!
//! - [`catalog::BGE_SMALL_EN`] is the built-in default (English). It is
//!   never fetched automatically: [`download`] runs only when the user asks,
//!   checks every file's SHA-256 and writes atomically.
//! - Any other compatible ONNX model can be used by pointing Trantor at its
//!   folder ([`ModelConfig::load_dir`]).
//!
//! Vectors from different models are never compared: each model gets its
//! own vector namespace keyed on [`ModelConfig::namespace_key`].

pub mod catalog;
#[cfg(feature = "download")]
pub mod download;
pub mod magika;
mod onnx;

#[cfg(feature = "ort")]
pub use onnx::ImageSession;
pub use onnx::{OnnxEmbedder, ort_status};

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use trantor_domain::ports::CrateStatus;
use trantor_domain::{ErrorKind, TrantorError, TrantorResult};

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 3,
    implemented: true,
};

/// File names inside a model folder.
pub const MODEL_FILE: &str = "model.onnx";
pub const TOKENIZER_FILE: &str = "tokenizer.json";
pub const CONFIG_FILE: &str = "trantor-model.json";

/// How token vectors become one text vector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Pooling {
    /// First token (`[CLS]`), as BGE models expect.
    Cls,
    /// Average over real (unpadded) tokens, as most sentence-transformers.
    #[default]
    Mean,
}

/// Description of a model folder. Stored as `trantor-model.json`; every
/// field is optional there and falls back to the defaults below.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelConfig {
    /// Stable identifier, used for the vector namespace.
    pub id: String,
    /// Bump when weights change so old vectors are not reused.
    pub version: String,
    pub display_name: String,
    pub pooling: Pooling,
    /// L2-normalise vectors (cosine similarity == dot product).
    pub normalize: bool,
    /// Tokens per text; longer texts are truncated.
    pub max_tokens: usize,
    /// Prepended to search queries (some models are trained with one).
    pub query_prefix: String,
    /// Prepended to document chunks.
    pub passage_prefix: String,
    /// Semantic matches below this cosine similarity are not shown (models
    /// differ in how similar unrelated texts look).
    pub min_similarity: f32,
    /// Folder holding the files (not serialised).
    #[serde(skip)]
    pub dir: PathBuf,
}

impl Default for ModelConfig {
    fn default() -> Self {
        Self {
            id: "custom".into(),
            version: "1".into(),
            display_name: "Custom model".into(),
            pooling: Pooling::Mean,
            normalize: true,
            max_tokens: 512,
            query_prefix: String::new(),
            passage_prefix: String::new(),
            min_similarity: 0.3,
            dir: PathBuf::new(),
        }
    }
}

impl ModelConfig {
    /// Read a model folder: `model.onnx` and `tokenizer.json` must exist;
    /// `trantor-model.json` is optional. Without it the folder name becomes
    /// the id and mean pooling is assumed.
    pub fn load_dir(dir: &Path) -> TrantorResult<Self> {
        for f in [MODEL_FILE, TOKENIZER_FILE] {
            if !dir.join(f).is_file() {
                return Err(TrantorError::new(
                    ErrorKind::NotFound,
                    format!("{} has no {f}", dir.display()),
                ));
            }
        }
        let mut cfg = match std::fs::read_to_string(dir.join(CONFIG_FILE)) {
            Ok(text) => serde_json::from_str::<Self>(&text)
                .map_err(|e| TrantorError::new(ErrorKind::Config, format!("{CONFIG_FILE}: {e}")))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self {
                id: format!(
                    "custom:{}",
                    dir.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                ),
                display_name: dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Custom model".into()),
                ..Self::default()
            },
            Err(e) => return Err(e.into()),
        };
        if cfg.max_tokens == 0 {
            cfg.max_tokens = 512;
        }
        cfg.dir = dir.to_path_buf();
        Ok(cfg)
    }

    /// Key of the vector space this model produces.
    #[must_use]
    pub fn namespace_key(&self) -> (String, String) {
        (self.id.clone(), self.version.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_implemented() {
        const { assert!(STATUS.implemented) };
    }

    #[test]
    fn folder_without_files_is_refused() {
        let d = tempfile::tempdir().expect("dir");
        let err = ModelConfig::load_dir(d.path()).expect_err("empty");
        assert_eq!(err.kind, ErrorKind::NotFound);
    }

    #[test]
    fn config_defaults_and_overrides() {
        let d = tempfile::tempdir().expect("dir");
        std::fs::write(d.path().join(MODEL_FILE), b"x").expect("w");
        std::fs::write(d.path().join(TOKENIZER_FILE), b"x").expect("w");
        let c = ModelConfig::load_dir(d.path()).expect("cfg");
        assert!(c.id.starts_with("custom:"));
        assert_eq!(c.pooling, Pooling::Mean);
        std::fs::write(
            d.path().join(CONFIG_FILE),
            r#"{"id":"e5","pooling":"cls","query_prefix":"query: "}"#,
        )
        .expect("w");
        let c = ModelConfig::load_dir(d.path()).expect("cfg");
        assert_eq!((c.id.as_str(), c.pooling), ("e5", Pooling::Cls));
        assert_eq!(c.query_prefix, "query: ");
        assert_eq!(c.max_tokens, 512);
        assert_eq!(c.dir, d.path());
    }
}
