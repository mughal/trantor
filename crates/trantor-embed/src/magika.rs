//! Optional file-type model: Google's [Magika](https://github.com/google/magika)
//! (Apache-2.0), run with tract. It tells a file's type from its first and
//! last kilobyte, for files whose name says nothing useful (no extension,
//! or one Trantor does not know). It is never bundled and never fetched by
//! itself: [`MAGIKA`] is downloaded only when the user presses Download,
//! from a pinned commit, and every file is checked against its SHA-256.

use crate::catalog::{Digest, ModelFile};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use tract_onnx::prelude::*;
use trantor_domain::{ErrorKind, TrantorError, TrantorResult};

/// Pinned commit of github.com/google/magika (model `standard_v3_3`).
pub const MAGIKA_REV: &str = "90e8d6fe2488e3b32efaacd85a278846f5c89303";
/// Folder name under the models folder.
pub const MAGIKA_ID: &str = "magika-standard-v3.3";
pub const MAGIKA_MODEL_FILE: &str = "model.onnx";
pub const MAGIKA_CONFIG_FILE: &str = "config.min.json";
/// Written after a verified download; its presence marks the folder done.
pub const MAGIKA_MARKER: &str = "trantor-filetype.json";

/// The files of the model, pinned to [`MAGIKA_REV`].
pub const MAGIKA_FILES: &[ModelFile] = &[
    ModelFile {
        name: MAGIKA_MODEL_FILE,
        url: "https://raw.githubusercontent.com/google/magika/90e8d6fe2488e3b32efaacd85a278846f5c89303/assets/models/standard_v3_3/model.onnx",
        digest: Digest::Sha256("fe2d2eb49c5f88a9e0a6c048e15d6ffdf86235519c2afc535044de433169ec8c"),
        size: 3_163_737,
    },
    ModelFile {
        name: MAGIKA_CONFIG_FILE,
        url: "https://raw.githubusercontent.com/google/magika/90e8d6fe2488e3b32efaacd85a278846f5c89303/assets/models/standard_v3_3/config.min.json",
        digest: Digest::Sha256("ae24c742205358f6ff6dfd5facb6743fb69743dbba8373e73da58ff0cbd695db"),
        size: 2_141,
    },
];

/// Display name.
pub const MAGIKA_NAME: &str = "Magika file-type model";

/// Download description for [`crate::download::FileSet`].
#[cfg(feature = "download")]
#[must_use]
pub fn magika_files() -> crate::download::FileSet {
    crate::download::FileSet {
        id: MAGIKA_ID,
        display_name: MAGIKA_NAME,
        files: MAGIKA_FILES,
        marker: MAGIKA_MARKER,
        marker_contents: format!(
            "{{\n  \"model\": \"magika standard_v3_3\",\n  \"revision\": \"{MAGIKA_REV}\"\n}}\n"
        ),
    }
}

/// Magika label -> the type key (an extension Trantor groups by) it means.
/// Labels not listed (archives, fonts, audio...) leave the file as it is.
const LABEL_KEYS: &[(&str, &str)] = &[
    ("3gp", "3gp"),
    ("apk", "apk"),
    ("asm", "asm"),
    ("autohotkey", "ahk"),
    ("autoit", "au3"),
    ("awk", "awk"),
    ("batch", "bat"),
    ("bmp", "bmp"),
    ("c", "c"),
    ("clojure", "clj"),
    ("cmake", "cmake"),
    ("cobol", "cob"),
    ("coff", "obj"),
    ("cpp", "cc"),
    ("cs", "cs"),
    ("csproj", "csproj"),
    ("css", "css"),
    ("csv", "csv"),
    ("dart", "dart"),
    ("deb", "deb"),
    ("dex", "dex"),
    ("dmg", "dmg"),
    ("doc", "doc"),
    ("dockerfile", "dockerfile"),
    ("docx", "docx"),
    ("elf", "elf"),
    ("elixir", "ex"),
    ("erlang", "erl"),
    ("flv", "flv"),
    ("fortran", "f90"),
    ("gif", "gif"),
    ("go", "go"),
    ("gradle", "gradle"),
    ("groovy", "groovy"),
    ("haskell", "hs"),
    ("hcl", "hcl"),
    ("html", "html"),
    ("ico", "ico"),
    ("ini", "ini"),
    ("ipynb", "ipynb"),
    ("jar", "jar"),
    ("java", "java"),
    ("javabytecode", "class"),
    ("javascript", "js"),
    ("jpeg", "jpg"),
    ("json", "json"),
    ("jsonl", "jsonl"),
    ("julia", "jl"),
    ("kotlin", "kt"),
    ("latex", "tex"),
    ("lua", "lua"),
    ("macho", "macho"),
    ("makefile", "makefile"),
    ("markdown", "md"),
    ("mkv", "mkv"),
    ("mp4", "mp4"),
    ("msi", "msi"),
    ("objectivec", "m"),
    ("ocaml", "ml"),
    ("odp", "odp"),
    ("ods", "ods"),
    ("odt", "odt"),
    ("pascal", "pas"),
    ("pdf", "pdf"),
    ("pebin", "exe"),
    ("perl", "pl"),
    ("php", "php"),
    ("png", "png"),
    ("powershell", "ps1"),
    ("ppt", "ppt"),
    ("pptx", "pptx"),
    ("proto", "proto"),
    ("psd", "psd"),
    ("python", "py"),
    ("pythonbytecode", "pyc"),
    ("qt", "mov"),
    ("r", "r"),
    ("rpm", "rpm"),
    ("rtf", "rtf"),
    ("ruby", "rb"),
    ("rust", "rs"),
    ("scala", "scala"),
    ("scss", "scss"),
    ("shell", "sh"),
    ("snap", "snap"),
    ("solidity", "sol"),
    ("sql", "sql"),
    ("svg", "svg"),
    ("swift", "swift"),
    ("tcl", "tcl"),
    ("tiff", "tif"),
    ("toml", "toml"),
    ("tsv", "tsv"),
    ("txt", "txt"),
    ("typescript", "ts"),
    ("vba", "vbs"),
    ("vcxproj", "vcxproj"),
    ("verilog", "v"),
    ("vhdl", "vhd"),
    ("vue", "vue"),
    ("wasm", "wasm"),
    ("webm", "webm"),
    ("webp", "webp"),
    ("xar", "pkg"),
    ("xls", "xls"),
    ("xlsb", "xlsb"),
    ("xlsx", "xlsx"),
    ("xml", "xml"),
    ("yaml", "yml"),
    ("zig", "zig"),
];

/// Type key of a Magika label, if Trantor groups that type.
#[must_use]
pub fn label_key(label: &str) -> Option<&'static str> {
    LABEL_KEYS
        .iter()
        .find(|(l, _)| *l == label)
        .map(|(_, k)| *k)
}

#[derive(Debug, Deserialize)]
struct Config {
    beg_size: usize,
    end_size: usize,
    #[serde(default)]
    mid_size: usize,
    medium_confidence_threshold: f32,
    min_file_size_for_dl: usize,
    padding_token: i32,
    block_size: usize,
    target_labels_space: Vec<String>,
    #[serde(default)]
    thresholds: HashMap<String, f32>,
    #[serde(default)]
    overwrite_map: HashMap<String, String>,
}

/// A loaded Magika model.
pub struct Magika {
    plan: std::sync::Arc<TypedRunnableModel>,
    config: Config,
}

impl std::fmt::Debug for Magika {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Magika")
            .field("labels", &self.config.target_labels_space.len())
            .finish_non_exhaustive()
    }
}

fn model_err(e: impl std::fmt::Display) -> TrantorError {
    TrantorError::new(ErrorKind::External, format!("file-type model: {e:#}"))
}

/// What Magika found.
#[derive(Debug, Clone, PartialEq)]
pub struct Identified {
    /// Magika's label, e.g. "typescript" or "pebin".
    pub label: String,
    pub score: f32,
}

impl Magika {
    /// Load the model from its folder.
    pub fn load(dir: &Path) -> TrantorResult<Self> {
        let config: Config =
            serde_json::from_str(&std::fs::read_to_string(dir.join(MAGIKA_CONFIG_FILE))?)
                .map_err(model_err)?;
        if config.mid_size != 0
            || config.beg_size > config.block_size
            || config.end_size > config.block_size
        {
            return Err(model_err("unsupported model configuration"));
        }
        let features = config.beg_size + config.end_size;
        let onnx = tract_onnx::onnx();
        let mut proto = onnx
            .proto_model_for_path(dir.join(MAGIKA_MODEL_FILE))
            .map_err(model_err)?;
        fix_input_shape(&mut proto, features)?;
        let mut model = onnx.model_for_proto_model(&proto).map_err(model_err)?;
        // One file per run (see `fix_input_shape`); a run takes about a
        // millisecond.
        model
            .set_input_fact(
                0,
                InferenceFact::dt_shape(i32::datum_type(), tvec![1.to_dim(), features.to_dim()]),
            )
            .map_err(model_err)?;
        let plan = model
            .into_optimized()
            .map_err(model_err)?
            .into_runnable()
            .map_err(model_err)?;
        Ok(Self { plan, config })
    }

    /// Bytes to read from each end of a file.
    #[must_use]
    pub fn block_size(&self) -> usize {
        self.config.block_size
    }

    /// Model input from a file's first and last `block_size` bytes (the
    /// same bytes when the file is shorter), or `None` when there is too
    /// little content for the model and the caller should go by name.
    #[must_use]
    pub fn features(&self, head: &[u8], tail: &[u8]) -> Option<Vec<i32>> {
        make_features(&self.config, head, tail)
    }

    /// Read a file's ends and make its features.
    pub fn file_features(&self, path: &Path) -> TrantorResult<Option<Vec<i32>>> {
        let mut f = std::fs::File::open(path)?;
        let len = f.metadata()?.len();
        let block = self.config.block_size;
        let mut head = vec![0u8; block];
        let n = read_up_to(&mut f, &mut head)?;
        head.truncate(n);
        let tail = if len as usize <= block {
            head.clone()
        } else {
            f.seek(SeekFrom::End(-(block as i64)))?;
            let mut t = vec![0u8; block];
            let n = read_up_to(&mut f, &mut t)?;
            t.truncate(n);
            t
        };
        Ok(self.features(&head, &tail))
    }

    /// Identify a batch. `None` for an input the model is not sure about.
    pub fn identify(&self, batch: &[Vec<i32>]) -> TrantorResult<Vec<Option<Identified>>> {
        if batch.is_empty() {
            return Ok(Vec::new());
        }
        let width = self.config.beg_size + self.config.end_size;
        let labels = &self.config.target_labels_space;
        let n = labels.len();
        let mut scores = Vec::with_capacity(batch.len() * n);
        for one in batch {
            let input = tract_ndarray::Array2::from_shape_vec((1, width), one.clone())
                .map(Tensor::from)
                .map_err(model_err)?;
            let out = self.plan.run(tvec![input.into()]).map_err(model_err)?;
            let view = out[0].to_plain_array_view::<f32>().map_err(model_err)?;
            if view.len() != n {
                return Err(model_err("unexpected output size"));
            }
            scores.extend(view.iter().copied());
        }
        Ok(scores
            .chunks(n)
            .map(|row| {
                let (i, score) = row
                    .iter()
                    .copied()
                    .enumerate()
                    .max_by(|a, b| a.1.total_cmp(&b.1))?;
                let label = &labels[i];
                let need = self
                    .config
                    .thresholds
                    .get(label)
                    .copied()
                    .unwrap_or(self.config.medium_confidence_threshold);
                if score < need {
                    return None;
                }
                let label = self
                    .config
                    .overwrite_map
                    .get(label)
                    .cloned()
                    .unwrap_or_else(|| label.clone());
                Some(Identified { label, score })
            })
            .collect())
    }
}

/// The model computes many shapes from its input's shape at run time
/// (`Shape(bytes)`), which tract cannot type. Trantor runs one file at a
/// time, so that shape is a constant: the `Shape` node is replaced by
/// `[1, features]` and tract folds the rest.
fn fix_input_shape(proto: &mut tract_onnx::pb::ModelProto, features: usize) -> TrantorResult<()> {
    let graph = proto
        .graph
        .as_mut()
        .ok_or_else(|| model_err("model has no graph"))?;
    let input = graph
        .input
        .first()
        .map(|i| i.name.clone())
        .ok_or_else(|| model_err("model has no input"))?;
    let mut outputs = Vec::new();
    graph.node.retain(|n| {
        let is_shape = n.op_type == "Shape" && n.input.first() == Some(&input);
        if is_shape {
            outputs.extend(n.output.iter().cloned());
        }
        !is_shape
    });
    if outputs.is_empty() {
        return Err(model_err("unexpected model layout"));
    }
    for name in outputs {
        graph.initializer.push(tract_onnx::pb::TensorProto {
            name,
            dims: vec![2],
            data_type: 7, // INT64
            int64_data: vec![1, i64::try_from(features).unwrap_or(2048)],
            ..Default::default()
        });
    }
    Ok(())
}

/// Magika's features: whitespace stripped from both ends, the start
/// left-aligned and the end right-aligned, padded with `padding_token`.
fn make_features(c: &Config, head: &[u8], tail: &[u8]) -> Option<Vec<i32>> {
    let beg = strip_start(head);
    if beg.len() < c.min_file_size_for_dl {
        return None;
    }
    let end = strip_end(tail);
    let mut out = vec![c.padding_token; c.beg_size + c.end_size];
    let n = beg.len().min(c.beg_size);
    for (d, s) in out[..n].iter_mut().zip(&beg[..n]) {
        *d = i32::from(*s);
    }
    let n = end.len().min(c.end_size);
    let dst = &mut out[c.beg_size + c.end_size - n..];
    for (d, s) in dst.iter_mut().zip(&end[end.len() - n..]) {
        *d = i32::from(*s);
    }
    Some(out)
}

fn read_up_to(f: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

fn is_space(b: u8) -> bool {
    b.is_ascii_whitespace() || b == 0x0b
}

fn strip_start(b: &[u8]) -> &[u8] {
    let i = b.iter().position(|x| !is_space(*x)).unwrap_or(b.len());
    &b[i..]
}

fn strip_end(b: &[u8]) -> &[u8] {
    let i = b.iter().rposition(|x| !is_space(*x)).map_or(0, |i| i + 1);
    &b[..i]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Config {
        Config {
            beg_size: 4,
            end_size: 4,
            mid_size: 0,
            medium_confidence_threshold: 0.5,
            min_file_size_for_dl: 3,
            padding_token: 256,
            block_size: 16,
            target_labels_space: vec![],
            thresholds: HashMap::new(),
            overwrite_map: HashMap::new(),
        }
    }

    /// Features as Magika makes them: whitespace stripped, the start
    /// left-aligned and the end right-aligned, padded with 256.
    #[test]
    fn features_strip_whitespace_and_pad() {
        let c = config();
        let f = |b: &[u8]| make_features(&c, b, b);
        assert_eq!(f(b"  \n"), None);
        assert_eq!(f(b" ab"), None, "two bytes is below the minimum");
        assert_eq!(f(b"\tab \n"), Some(vec![97, 98, 32, 10, 256, 9, 97, 98]));
        assert_eq!(
            f(b"abcdefgh"),
            Some(vec![97, 98, 99, 100, 101, 102, 103, 104])
        );
    }

    #[test]
    fn labels_map_to_type_keys() {
        assert_eq!(label_key("typescript"), Some("ts"));
        assert_eq!(label_key("pebin"), Some("exe"));
        assert_eq!(label_key("java"), Some("java"));
        assert_eq!(label_key("zip"), None);
        for f in MAGIKA_FILES {
            assert!(f.url.contains(MAGIKA_REV), "pinned");
        }
    }

    /// Runs the real model when `TRANTOR_MAGIKA_DIR` points at a
    /// downloaded copy (not in CI: it is never fetched by tests).
    #[test]
    fn real_model_tells_code_from_programs() {
        let Some(dir) = std::env::var_os("TRANTOR_MAGIKA_DIR") else {
            return;
        };
        let m = Magika::load(Path::new(&dir)).expect("load");
        let ts = b"import { readFile } from 'fs';\n\nexport interface Budget {\n  year: number;\n  total: number;\n}\n\nexport async function load(path: string): Promise<Budget> {\n  const text = await readFile(path, 'utf8');\n  return JSON.parse(text) as Budget;\n}\n";
        let java = b"package com.example.budget;\n\nimport java.util.List;\n\npublic class Report {\n    private final List<String> lines;\n\n    public Report(List<String> lines) {\n        this.lines = lines;\n    }\n\n    public static void main(String[] args) {\n        System.out.println(\"Budget report\");\n    }\n}\n";
        let py = b"#!/usr/bin/env python3\nimport sys\n\ndef total(rows):\n    return sum(r['amount'] for r in rows)\n\nif __name__ == '__main__':\n    print(total([]))\n";
        let feats: Vec<_> = [&ts[..], &java[..], &py[..]]
            .iter()
            .map(|b| m.features(b, b).expect("features"))
            .collect();
        let got: Vec<_> = m
            .identify(&feats)
            .expect("run")
            .into_iter()
            .map(|r| r.map(|r| r.label))
            .collect();
        assert_eq!(
            got,
            vec![
                Some("typescript".to_owned()),
                Some("java".to_owned()),
                Some("python".to_owned())
            ]
        );
    }
}
