//! Built-in models that Trantor can download on request.

use crate::{ModelConfig, Pooling};

/// How a downloaded file is verified. Hugging Face publishes SHA-256 for
/// large (LFS) files and only the git blob SHA-1 for small ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Digest {
    /// Lowercase hex SHA-256 of the file.
    Sha256(&'static str),
    /// Lowercase hex git blob id: SHA-1 of `"blob <len>\0"` + file.
    GitBlobSha1(&'static str),
}

/// One file of a built-in model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelFile {
    /// Name inside the model folder.
    pub name: &'static str,
    pub url: &'static str,
    /// Expected digest; the download is rejected if it differs.
    pub digest: Digest,
    pub size: u64,
}

/// A model in the catalog.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BuiltinModel {
    pub id: &'static str,
    pub version: &'static str,
    pub display_name: &'static str,
    pub description: &'static str,
    pub license: &'static str,
    pub pooling: Pooling,
    pub query_prefix: &'static str,
    pub passage_prefix: &'static str,
    pub min_similarity: f32,
    pub files: &'static [ModelFile],
}

impl BuiltinModel {
    /// Total download size in bytes.
    #[must_use]
    pub fn download_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }

    /// Configuration written next to the files after download.
    #[must_use]
    pub fn config(&self) -> ModelConfig {
        ModelConfig {
            id: self.id.into(),
            version: self.version.into(),
            display_name: self.display_name.into(),
            pooling: self.pooling,
            normalize: true,
            max_tokens: 512,
            query_prefix: self.query_prefix.into(),
            passage_prefix: self.passage_prefix.into(),
            min_similarity: self.min_similarity,
            dir: Default::default(),
        }
    }
}

/// Pinned revision of `BAAI/bge-small-en-v1.5` on Hugging Face.
const BGE_REV: &str = "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a";

/// BGE small English v1.5: 384 dimensions, 33M parameters, MIT licence.
/// English only; other languages still work through keyword search.
pub const BGE_SMALL_EN: BuiltinModel = BuiltinModel {
    id: "bge-small-en-v1.5",
    version: BGE_REV,
    display_name: "BGE small English v1.5",
    description: "Fast English semantic search (384-dimensional vectors).",
    license: "MIT",
    pooling: Pooling::Cls,
    passage_prefix: "",
    query_prefix: "Represent this sentence for searching relevant passages: ",
    // BGE scores unrelated English text around 0.4-0.5; 0.6 missed some
    // clear paraphrases in testing on Windows.
    min_similarity: 0.55,
    files: &[
        ModelFile {
            name: crate::MODEL_FILE,
            url: "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/5c38ec7c405ec4b44b94cc5a9bb96e735b38267a/onnx/model.onnx",
            digest: Digest::Sha256(
                "828e1496d7fabb79cfa4dcd84fa38625c0d3d21da474a00f08db0f559940cf35",
            ),
            size: 133_093_490,
        },
        ModelFile {
            name: crate::TOKENIZER_FILE,
            url: "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/5c38ec7c405ec4b44b94cc5a9bb96e735b38267a/tokenizer.json",
            digest: Digest::GitBlobSha1("688882a79f44442ddc1f60d70334a7ff5df0fb47"),
            size: 711_396,
        },
    ],
};

/// intfloat/multilingual-e5-small, ONNX and tokenizer from the same revision.
/// https://huggingface.co/intfloat/multilingual-e5-small
pub const MULTILINGUAL_E5: BuiltinModel = BuiltinModel {
    id: "multilingual-e5-small",
    version: "614241f622f53c4eeff9890bdc4f31cfecc418b3",
    display_name: "Multilingual E5 small",
    description: "Search across languages with a local multilingual model.",
    license: "MIT",
    pooling: Pooling::Mean,
    query_prefix: "query: ",
    passage_prefix: "passage: ",
    // Initial cutoff, to be evaluated on a multilingual relevance fixture.
    min_similarity: 0.8,
    files: &[
        ModelFile {
            name: crate::MODEL_FILE,
            url: "https://huggingface.co/intfloat/multilingual-e5-small/resolve/614241f622f53c4eeff9890bdc4f31cfecc418b3/onnx/model.onnx",
            digest: Digest::Sha256(
                "ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665",
            ),
            size: 470_268_510,
        },
        ModelFile {
            name: crate::TOKENIZER_FILE,
            url: "https://huggingface.co/intfloat/multilingual-e5-small/resolve/614241f622f53c4eeff9890bdc4f31cfecc418b3/tokenizer.json",
            digest: Digest::Sha256(
                "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
            ),
            size: 17_082_730,
        },
    ],
};

/// Every downloadable model.
pub const MODELS: &[BuiltinModel] = &[BGE_SMALL_EN, MULTILINGUAL_E5];

/// The default model.
#[must_use]
pub fn default_model() -> &'static BuiltinModel {
    &BGE_SMALL_EN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_entries_are_pinned() {
        for m in MODELS {
            for f in m.files {
                match f.digest {
                    Digest::Sha256(h) => assert_eq!(h.len(), 64, "{}", f.name),
                    Digest::GitBlobSha1(h) => assert_eq!(h.len(), 40, "{}", f.name),
                }
                assert!(f.url.starts_with("https://"));
                assert!(f.url.contains(m.version), "url pinned to revision");
            }
        }
        assert_eq!(default_model().config().pooling, Pooling::Cls);
        let multilingual = MULTILINGUAL_E5.config();
        assert_eq!(multilingual.pooling, Pooling::Mean);
        assert_eq!(multilingual.query_prefix, "query: ");
        assert_eq!(multilingual.passage_prefix, "passage: ");
        assert_ne!(
            multilingual.namespace_key(),
            default_model().config().namespace_key()
        );
        assert_eq!(MULTILINGUAL_E5.download_size(), 487_351_240);
    }
}
