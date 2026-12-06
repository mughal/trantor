//! ONNX inference with tract.

use crate::{ModelConfig, Pooling};
use tokenizers::{PaddingParams, PaddingStrategy, Tokenizer, TruncationParams};
use tract_onnx::prelude::*;
use trantor_domain::ports::Embedder;
use trantor_domain::{ErrorKind, TrantorError, TrantorResult};

type Plan = std::sync::Arc<TypedRunnableModel>;

/// Which model inputs exist, in the model's input order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    Ids,
    Mask,
    TypeIds,
}

/// A loaded embedding model. Thread-safe; batches run one at a time.
pub struct OnnxEmbedder {
    config: ModelConfig,
    tokenizer: Tokenizer,
    plan: Plan,
    inputs: Vec<Input>,
    dimension: usize,
    model_id: String,
}

impl std::fmt::Debug for OnnxEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnnxEmbedder")
            .field("model", &self.model_id)
            .field("dimension", &self.dimension)
            .finish_non_exhaustive()
    }
}

fn model_err(e: impl std::fmt::Display) -> TrantorError {
    TrantorError::new(ErrorKind::InvalidInput, format!("embedding model: {e}"))
}

impl OnnxEmbedder {
    /// Load and optimise the model in `config.dir`. Takes a few seconds for
    /// a small model; call off the UI thread.
    pub fn load(config: ModelConfig) -> TrantorResult<Self> {
        let mut tokenizer =
            Tokenizer::from_file(config.dir.join(crate::TOKENIZER_FILE)).map_err(model_err)?;
        tokenizer
            .with_truncation(Some(TruncationParams {
                max_length: config.max_tokens,
                ..TruncationParams::default()
            }))
            .map_err(model_err)?;
        tokenizer.with_padding(Some(PaddingParams {
            strategy: PaddingStrategy::BatchLongest,
            ..PaddingParams::default()
        }));

        let mut model = tract_onnx::onnx()
            .model_for_path(config.dir.join(crate::MODEL_FILE))
            .map_err(model_err)?;
        let batch = model.symbols.sym("B");
        let seq = model.symbols.sym("S");
        let mut inputs = Vec::new();
        for (i, outlet) in model
            .input_outlets()
            .map_err(model_err)?
            .to_vec()
            .iter()
            .enumerate()
        {
            let name = model.node(outlet.node).name.to_lowercase();
            let kind = if name.contains("mask") {
                Input::Mask
            } else if name.contains("type") {
                Input::TypeIds
            } else if name.contains("ids") {
                Input::Ids
            } else {
                return Err(model_err(format!("unexpected input {name:?}")));
            };
            inputs.push(kind);
            model
                .set_input_fact(
                    i,
                    InferenceFact::dt_shape(i64::datum_type(), tvec![batch.to_dim(), seq.to_dim()]),
                )
                .map_err(model_err)?;
        }
        if !inputs.contains(&Input::Ids) {
            return Err(model_err("model has no input_ids input"));
        }
        // Keep only the first output (token states or pooled vector).
        let first = *model
            .outputs
            .first()
            .ok_or_else(|| model_err("model has no output"))?;
        model.select_output_outlets(&[first]).map_err(model_err)?;
        let plan = model
            .into_optimized()
            .map_err(model_err)?
            .into_runnable()
            .map_err(model_err)?;

        let model_id = format!("{}@{}", config.id, config.version);
        let mut me = Self {
            config,
            tokenizer,
            plan,
            inputs,
            dimension: 0,
            model_id,
        };
        me.dimension = me.run(&["dimension probe".to_owned()])?[0].len();
        Ok(me)
    }

    #[must_use]
    pub fn config(&self) -> &ModelConfig {
        &self.config
    }

    /// Embed a search query (with the model's query prefix).
    pub fn embed_query(&self, query: &str) -> TrantorResult<Vec<f32>> {
        let text = format!("{}{}", self.config.query_prefix, query);
        Ok(self.run(&[text])?.remove(0))
    }

    /// Embed document chunks (with the model's passage prefix).
    pub fn embed_passages(&self, texts: &[String]) -> TrantorResult<Vec<Vec<f32>>> {
        if self.config.passage_prefix.is_empty() {
            return self.run(texts);
        }
        let prefixed: Vec<String> = texts
            .iter()
            .map(|t| format!("{}{t}", self.config.passage_prefix))
            .collect();
        self.run(&prefixed)
    }

    fn run(&self, texts: &[String]) -> TrantorResult<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let enc = self
            .tokenizer
            .encode_batch(texts.to_vec(), true)
            .map_err(model_err)?;
        let b = enc.len();
        let s = enc.first().map_or(0, |e| e.get_ids().len()).max(1);
        let grid = |f: &dyn Fn(&tokenizers::Encoding) -> &[u32]| -> TrantorResult<Tensor> {
            let mut v = Vec::with_capacity(b * s);
            for e in &enc {
                let row = f(e);
                v.extend(row.iter().map(|x| i64::from(*x)));
                v.extend(std::iter::repeat_n(0, s.saturating_sub(row.len())));
            }
            tract_ndarray::Array2::from_shape_vec((b, s), v)
                .map(Tensor::from)
                .map_err(model_err)
        };
        let mask = grid(&|e| e.get_attention_mask())?;
        let mut feed: TVec<TValue> = tvec![];
        for i in &self.inputs {
            let t = match i {
                Input::Ids => grid(&|e| e.get_ids())?,
                Input::Mask => mask.clone(),
                Input::TypeIds => grid(&|e| e.get_type_ids())?,
            };
            feed.push(t.into());
        }
        let out = self.plan.run(feed).map_err(model_err)?;
        let out = out[0].to_plain_array_view::<f32>().map_err(model_err)?;
        let mask = mask.to_plain_array_view::<i64>().map_err(model_err)?;
        let mut vectors = Vec::with_capacity(b);
        match out.ndim() {
            // [batch, seq, hidden]: pool.
            3 => {
                let h = out.shape()[2];
                for bi in 0..b {
                    let mut v = vec![0f32; h];
                    match self.config.pooling {
                        Pooling::Cls => {
                            for (k, x) in v.iter_mut().enumerate() {
                                *x = out[[bi, 0, k]];
                            }
                        }
                        Pooling::Mean => {
                            let mut n = 0f32;
                            for si in 0..out.shape()[1] {
                                if mask[[bi, si]] == 0 {
                                    continue;
                                }
                                n += 1.0;
                                for (k, x) in v.iter_mut().enumerate() {
                                    *x += out[[bi, si, k]];
                                }
                            }
                            if n > 0.0 {
                                v.iter_mut().for_each(|x| *x /= n);
                            }
                        }
                    }
                    vectors.push(v);
                }
            }
            // [batch, hidden]: already pooled.
            2 => {
                for bi in 0..b {
                    vectors.push((0..out.shape()[1]).map(|k| out[[bi, k]]).collect());
                }
            }
            n => return Err(model_err(format!("unexpected output rank {n}"))),
        }
        if self.config.normalize {
            for v in &mut vectors {
                let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
                if norm > 0.0 {
                    v.iter_mut().for_each(|x| *x /= norm);
                }
            }
        }
        Ok(vectors)
    }
}

impl Embedder for OnnxEmbedder {
    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dimension(&self) -> usize {
        self.dimension
    }

    fn embed_batch(&self, texts: &[String]) -> TrantorResult<Vec<Vec<f32>>> {
        self.embed_passages(texts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses `TRANTOR_TEST_MODEL_DIR` (e.g. a downloaded BGE folder) if set,
    /// else the tiny synthetic fixture model.
    #[test]
    fn embeds_with_a_model_folder() {
        let dir = std::env::var_os("TRANTOR_TEST_MODEL_DIR").map_or_else(
            || {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/tiny-embed-model")
            },
            std::path::PathBuf::from,
        );
        let cfg = ModelConfig::load_dir(&dir).expect("cfg");
        let m = OnnxEmbedder::load(cfg).expect("load");
        let q = m.embed_query("pump pressure").expect("q");
        let docs = m
            .embed_passages(&[
                "the reservoir pump lost pressure at night".to_owned(),
                "picnic menu and cake for the party".to_owned(),
            ])
            .expect("d");
        let dot = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>();
        assert_eq!(q.len(), m.dimension());
        assert!(dot(&q, &docs[0]) > dot(&q, &docs[1]));
        let n = q.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((n - 1.0).abs() < 1e-3);
    }
}
