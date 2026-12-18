//! ONNX inference: ONNX Runtime when its DLL is available (feature `ort`),
//! otherwise tract (pure Rust).
//!
//! tract's fast matrix kernels on x86 need FMA/AVX2; on older processors
//! (e.g. Ivy Bridge, 2012) it falls back to a generic kernel and BGE small
//! takes about 15 s per 280-token chunk. ONNX Runtime has AVX kernels and
//! does the same chunk in about 0.3 s on two threads (ADR-0004).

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

impl Input {
    fn from_name(name: &str) -> TrantorResult<Self> {
        let name = name.to_lowercase();
        if name.contains("mask") {
            Ok(Self::Mask)
        } else if name.contains("type") {
            Ok(Self::TypeIds)
        } else if name.contains("ids") {
            Ok(Self::Ids)
        } else {
            Err(model_err(format!("unexpected input {name:?}")))
        }
    }
}

/// Which engine runs the model.
enum Engine {
    Tract(Plan),
    #[cfg(feature = "ort")]
    Ort(std::sync::Mutex<ort_rt::OrtModel>),
}

/// A loaded embedding model. Thread-safe; batches run one at a time.
pub struct OnnxEmbedder {
    config: ModelConfig,
    tokenizer: Tokenizer,
    engine: Engine,
    inputs: Vec<Input>,
    dimension: usize,
    model_id: String,
}

impl std::fmt::Debug for OnnxEmbedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnnxEmbedder")
            .field("model", &self.model_id)
            .field("engine", &self.engine_name())
            .field("dimension", &self.dimension)
            .finish_non_exhaustive()
    }
}

fn model_err(e: impl std::fmt::Display) -> TrantorError {
    TrantorError::new(ErrorKind::InvalidInput, format!("embedding model: {e}"))
}

/// Model output as a flat row-major array with its shape.
struct Output {
    shape: Vec<usize>,
    data: Vec<f32>,
}

impl OnnxEmbedder {
    /// Load and optimise the model in `config.dir`. Takes a few seconds for
    /// a small model; call off the UI thread. Uses ONNX Runtime if its DLL
    /// can be loaded (see [`ort_status`]), else tract.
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

        #[cfg(feature = "ort")]
        if let Some(m) = ort_rt::load(&config.dir.join(crate::MODEL_FILE)) {
            return Self::finish(config, tokenizer, m.inputs.clone(), Engine::Ort(m.into()));
        }
        let (plan, inputs) = load_tract(&config)?;
        Self::finish(config, tokenizer, inputs, Engine::Tract(plan))
    }

    /// Load with tract only, ignoring ONNX Runtime (tests, comparisons).
    pub fn load_with_tract(config: ModelConfig) -> TrantorResult<Self> {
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
        let (plan, inputs) = load_tract(&config)?;
        Self::finish(config, tokenizer, inputs, Engine::Tract(plan))
    }

    fn finish(
        config: ModelConfig,
        tokenizer: Tokenizer,
        inputs: Vec<Input>,
        engine: Engine,
    ) -> TrantorResult<Self> {
        if !inputs.contains(&Input::Ids) {
            return Err(model_err("model has no input_ids input"));
        }
        let model_id = format!("{}@{}", config.id, config.version);
        let mut me = Self {
            config,
            tokenizer,
            engine,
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

    /// "ONNX Runtime" or "tract": which engine runs this model.
    #[must_use]
    pub fn engine_name(&self) -> &'static str {
        match self.engine {
            Engine::Tract(_) => "tract",
            #[cfg(feature = "ort")]
            Engine::Ort(_) => "ONNX Runtime",
        }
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
        // Padding is BatchLongest, so every row has the same length.
        let s = enc
            .iter()
            .map(|e| e.get_ids().len())
            .max()
            .unwrap_or(0)
            .max(1);
        let grid = |f: &dyn Fn(&tokenizers::Encoding) -> &[u32]| -> Vec<i64> {
            let mut v = Vec::with_capacity(b * s);
            for e in &enc {
                let row = f(e);
                v.extend(row.iter().map(|x| i64::from(*x)));
                v.extend(std::iter::repeat_n(0, s.saturating_sub(row.len())));
            }
            v
        };
        let mask = grid(&|e| e.get_attention_mask());
        let feed: Vec<Vec<i64>> = self
            .inputs
            .iter()
            .map(|i| match i {
                Input::Ids => grid(&|e| e.get_ids()),
                Input::Mask => mask.clone(),
                Input::TypeIds => grid(&|e| e.get_type_ids()),
            })
            .collect();
        let out = match &self.engine {
            Engine::Tract(plan) => run_tract(plan, feed, b, s)?,
            #[cfg(feature = "ort")]
            Engine::Ort(m) => m
                .lock()
                .map_err(|_| model_err("ONNX Runtime session poisoned"))?
                .run(feed, b, s)?,
        };
        let mut vectors = pool(&out, &mask, b, s, self.config.pooling)?;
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

/// One vector per row: pool `[batch, seq, hidden]` token states, or take
/// `[batch, hidden]` as already pooled.
fn pool(
    out: &Output,
    mask: &[i64],
    b: usize,
    s: usize,
    pooling: Pooling,
) -> TrantorResult<Vec<Vec<f32>>> {
    let mut vectors = Vec::with_capacity(b);
    match out.shape.as_slice() {
        [ob, os, h] if *ob == b => {
            let (os, h) = (*os, *h);
            for bi in 0..b {
                let row = |si: usize| &out.data[(bi * os + si) * h..(bi * os + si + 1) * h];
                let v = match pooling {
                    Pooling::Cls => row(0).to_vec(),
                    Pooling::Mean => {
                        let mut v = vec![0f32; h];
                        let mut n = 0f32;
                        for si in 0..os.min(s) {
                            if mask[bi * s + si] == 0 {
                                continue;
                            }
                            n += 1.0;
                            v.iter_mut().zip(row(si)).for_each(|(a, x)| *a += x);
                        }
                        if n > 0.0 {
                            v.iter_mut().for_each(|x| *x /= n);
                        }
                        v
                    }
                };
                vectors.push(v);
            }
        }
        [ob, h] if *ob == b => {
            for bi in 0..b {
                vectors.push(out.data[bi * h..(bi + 1) * h].to_vec());
            }
        }
        other => return Err(model_err(format!("unexpected output shape {other:?}"))),
    }
    Ok(vectors)
}

fn load_tract(config: &ModelConfig) -> TrantorResult<(Plan, Vec<Input>)> {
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
        inputs.push(Input::from_name(&model.node(outlet.node).name)?);
        model
            .set_input_fact(
                i,
                InferenceFact::dt_shape(i64::datum_type(), tvec![batch.to_dim(), seq.to_dim()]),
            )
            .map_err(model_err)?;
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
    Ok((plan, inputs))
}

fn run_tract(plan: &Plan, feed: Vec<Vec<i64>>, b: usize, s: usize) -> TrantorResult<Output> {
    let mut values: TVec<TValue> = tvec![];
    for v in feed {
        let t = tract_ndarray::Array2::from_shape_vec((b, s), v)
            .map(Tensor::from)
            .map_err(model_err)?;
        values.push(t.into());
    }
    let out = plan.run(values).map_err(model_err)?;
    let view = out[0].to_plain_array_view::<f32>().map_err(model_err)?;
    Ok(Output {
        shape: view.shape().to_vec(),
        data: view.iter().copied().collect(),
    })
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

/// Whether ONNX Runtime is in use, and if not, why (for Settings and
/// `trantor-cli model status`).
#[must_use]
pub fn ort_status() -> String {
    #[cfg(feature = "ort")]
    {
        ort_rt::status()
    }
    #[cfg(not(feature = "ort"))]
    {
        "not built in (tract only)".to_owned()
    }
}

#[cfg(feature = "ort")]
pub use ort_rt::ImageSession;
#[cfg(feature = "ort")]
mod ort_rt {
    //! ONNX Runtime, loaded at run time from `onnxruntime.dll` so the build
    //! never downloads binaries and Trantor still runs (on tract) without it.

    use super::{Input, Output, model_err};
    use ort::session::Session;
    use ort::session::builder::GraphOptimizationLevel;
    use ort::value::Tensor;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use trantor_domain::TrantorResult;

    /// Overrides where `onnxruntime.dll` is looked for.
    pub const DLL_ENV: &str = "TRANTOR_ORT_DLL";
    #[cfg(windows)]
    const DLL_NAME: &str = "onnxruntime.dll";
    #[cfg(target_os = "macos")]
    const DLL_NAME: &str = "libonnxruntime.dylib";
    #[cfg(all(unix, not(target_os = "macos")))]
    const DLL_NAME: &str = "libonnxruntime.so";

    struct Runtime {
        env: Option<ort::environment::Environment>,
        status: String,
    }

    static RUNTIME: OnceLock<Runtime> = OnceLock::new();

    fn dll_path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os(DLL_ENV) {
            return Some(PathBuf::from(p));
        }
        let exe = std::env::current_exe().ok()?;
        let p = exe.parent()?.join(DLL_NAME);
        p.is_file().then_some(p)
    }

    fn runtime() -> &'static Runtime {
        if let Some(rt) = RUNTIME.get() {
            return rt;
        }
        // A standalone installation may acquire the runtime later in this process.
        static MISSING: OnceLock<Runtime> = OnceLock::new();
        match dll_path() {
            Some(path) => initialize(path),
            None => MISSING.get_or_init(|| Runtime {
                env: None,
                status: format!("not used: no {DLL_NAME} next to the program (using tract)"),
            }),
        }
    }

    fn initialize(path: PathBuf) -> &'static Runtime {
        RUNTIME.get_or_init(|| {
            // Loading a DLL that is missing a dependency (the Visual C++
            // runtime) must not take Trantor down: fall back to tract.
            let built = std::panic::catch_unwind(|| {
                ort::init_from(&path)
                    .map_err(|e| e.to_string())?
                    // Microsoft's builds send usage telemetry unless told
                    // not to; Trantor sends nothing (AGENTS.md rule 5).
                    .with_telemetry(false)
                    .with_name("trantor")
                    .build()
                    .map_err(|e| e.to_string())
            });
            match built {
                Ok(Ok(env)) => Runtime {
                    env: Some(env),
                    status: format!("in use ({})", path.display()),
                },
                Ok(Err(e)) => Runtime {
                    env: None,
                    status: format!(
                        "not used: {} could not be loaded: {e} (using tract)",
                        path.display()
                    ),
                },
                Err(_) => Runtime {
                    env: None,
                    status: format!(
                        "not used: {} crashed while loading (using tract)",
                        path.display()
                    ),
                },
            }
        })
    }

    pub fn status() -> String {
        runtime().status.clone()
    }

    /// Threads for one embedding batch: half the logical processors (the
    /// physical cores on most PCs), so the rest of the PC stays responsive.
    fn threads() -> usize {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get() / 2)
            .clamp(1, 8)
    }

    /// Serial CPU inference for a single NCHW image.
    #[derive(Debug)]
    pub struct ImageSession(Session);
    impl ImageSession {
        #[cfg(windows)]
        pub const WINDOWS_X64_SHA256: &'static str =
            "348c3d29d6995eee37e3451825eaddb7ea7400be3afda6ca2286b12bc775f042";

        #[cfg(windows)]
        pub fn runtime_present() -> bool {
            RUNTIME.get().is_some_and(|r| r.env.is_some())
                || dll_path().is_some_and(|p| p.is_file())
        }

        /// Check the pinned image on every cold load. Hold a read-only sharing
        /// handle through initialization so the file cannot be replaced mid-load.
        #[cfg(windows)]
        pub fn activate_downloaded(path: &Path) -> Result<(), String> {
            use sha2::{Digest, Sha256};
            use std::os::windows::fs::OpenOptionsExt;
            let path = path.canonicalize().map_err(|e| e.to_string())?;
            let mut file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&path)
                .map_err(|e| e.to_string())?;
            let mut hash = Sha256::new();
            let mut buf = [0u8; 16384];
            loop {
                let n = std::io::Read::read(&mut file, &mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
            }
            let digest = hash
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            if digest != Self::WINDOWS_X64_SHA256 {
                return Err("ONNX Runtime failed verification.".into());
            }
            let rt = initialize(path);
            if rt.env.is_none() {
                return Err(format!(
                    "Restart Trantor and check the Visual C++ runtime. {}",
                    rt.status
                ));
            }
            Ok(())
        }
        pub fn available() -> bool {
            runtime().env.is_some()
        }
        pub fn open(path: &Path) -> Result<Self, String> {
            let env = runtime().env.as_ref().ok_or("ONNX Runtime unavailable")?;
            let mut builder = Session::builder(env)
                .map_err(|e| e.to_string())?
                .with_intra_threads(1)
                .map_err(|e| e.to_string())?
                .with_inter_threads(1)
                .map_err(|e| e.to_string())?;
            builder
                .commit_from_file(path)
                .map(Self)
                .map_err(|e| e.to_string())
        }
        pub fn run(
            &mut self,
            h: usize,
            w: usize,
            pixels: Vec<f32>,
        ) -> Result<(Vec<usize>, Vec<f32>), String> {
            let input = Tensor::from_array(([1, 3, h, w], pixels)).map_err(|e| e.to_string())?;
            let outputs = self.0.run(ort::inputs![input]).map_err(|e| e.to_string())?;
            let (shape, data) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| e.to_string())?;
            Ok((shape.iter().map(|&x| x as usize).collect(), data.to_vec()))
        }
    }

    pub struct OrtModel {
        session: Session,
        names: Vec<String>,
        pub inputs: Vec<Input>,
    }

    /// The model on ONNX Runtime, or `None` (with the reason in
    /// [`status`]) to use tract instead.
    pub fn load(model: &Path) -> Option<OrtModel> {
        let env = runtime().env.as_ref()?;
        let open = || -> Result<Session, String> {
            let e = |e: &dyn std::fmt::Display| e.to_string();
            let mut b = Session::builder(env)
                .map_err(|x| e(&x))?
                .with_optimization_level(GraphOptimizationLevel::Level3)
                .map_err(|x| e(&x))?
                .with_intra_threads(threads())
                .map_err(|x| e(&x))?
                .with_inter_threads(1)
                .map_err(|x| e(&x))?;
            b.commit_from_file(model).map_err(|x| e(&x))
        };
        let session = match open() {
            Ok(s) => s,
            Err(e) => {
                tracing_note(&format!("ONNX Runtime could not open the model: {e}"));
                return None;
            }
        };
        let names: Vec<String> = session
            .inputs()
            .iter()
            .map(|i| i.name().to_owned())
            .collect();
        let inputs = names
            .iter()
            .map(|n| Input::from_name(n))
            .collect::<TrantorResult<Vec<_>>>()
            .ok()?;
        Some(OrtModel {
            session,
            names,
            inputs,
        })
    }

    fn tracing_note(msg: &str) {
        eprintln!("trantor-embed: {msg}; using tract");
    }

    impl OrtModel {
        pub fn run(&mut self, feed: Vec<Vec<i64>>, b: usize, s: usize) -> TrantorResult<Output> {
            let mut values = Vec::with_capacity(feed.len());
            for (name, v) in self.names.iter().zip(feed) {
                let t = Tensor::from_array(([b, s], v)).map_err(model_err)?;
                values.push((name.clone(), t));
            }
            let out = self.session.run(values).map_err(model_err)?;
            let (shape, data) = out[0].try_extract_tensor::<f32>().map_err(model_err)?;
            Ok(Output {
                shape: shape
                    .iter()
                    .map(|d| usize::try_from(*d).unwrap_or(0))
                    .collect(),
                data: data.to_vec(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_dir() -> std::path::PathBuf {
        std::env::var_os("TRANTOR_TEST_MODEL_DIR").map_or_else(
            || {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/tiny-embed-model")
            },
            std::path::PathBuf::from,
        )
    }

    fn check(m: &OnnxEmbedder) {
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

    /// Uses `TRANTOR_TEST_MODEL_DIR` (e.g. a downloaded BGE folder) if set,
    /// else the tiny synthetic fixture model. Runs on ONNX Runtime if
    /// `TRANTOR_ORT_DLL` points at one, else tract.
    #[test]
    fn embeds_with_a_model_folder() {
        let cfg = ModelConfig::load_dir(&model_dir()).expect("cfg");
        check(&OnnxEmbedder::load(cfg).expect("load"));
    }

    #[test]
    fn tract_engine_embeds() {
        let cfg = ModelConfig::load_dir(&model_dir()).expect("cfg");
        let m = OnnxEmbedder::load_with_tract(cfg).expect("load");
        assert_eq!(m.engine_name(), "tract");
        check(&m);
    }

    /// Both engines give the same vectors (only when an ONNX Runtime DLL is
    /// available through `TRANTOR_ORT_DLL`).
    #[cfg(feature = "ort")]
    #[test]
    fn ort_and_tract_agree() {
        if std::env::var_os("TRANTOR_ORT_DLL").is_none() {
            return;
        }
        let cfg = ModelConfig::load_dir(&model_dir()).expect("cfg");
        let o = OnnxEmbedder::load(cfg.clone()).expect("ort");
        assert_eq!(o.engine_name(), "ONNX Runtime", "{}", ort_status());
        let t = OnnxEmbedder::load_with_tract(cfg).expect("tract");
        let texts = vec![
            "the reservoir pump lost pressure".to_owned(),
            "a much longer passage about the capital plan for the hospital wing".to_owned(),
        ];
        let (a, b) = (
            o.embed_passages(&texts).expect("a"),
            t.embed_passages(&texts).expect("b"),
        );
        for (x, y) in a.iter().zip(&b) {
            let cos: f32 = x.iter().zip(y).map(|(p, q)| p * q).sum();
            assert!(cos > 0.999, "cosine {cos}");
        }
    }

    #[test]
    fn pools_cls_and_mean_over_unpadded_tokens() {
        // batch 1, seq 3 (last token padding), hidden 2
        let out = Output {
            shape: vec![1, 3, 2],
            data: vec![1.0, 2.0, 3.0, 4.0, 100.0, 100.0],
        };
        let mask = [1, 1, 0];
        assert_eq!(
            pool(&out, &mask, 1, 3, Pooling::Cls).expect("cls"),
            vec![vec![1.0, 2.0]]
        );
        assert_eq!(
            pool(&out, &mask, 1, 3, Pooling::Mean).expect("mean"),
            vec![vec![2.0, 3.0]]
        );
        let pooled = Output {
            shape: vec![1, 2],
            data: vec![5.0, 6.0],
        };
        assert_eq!(
            pool(&pooled, &mask, 1, 3, Pooling::Cls).expect("p"),
            vec![vec![5.0, 6.0]]
        );
    }
}
