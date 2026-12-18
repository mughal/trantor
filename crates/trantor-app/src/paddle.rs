//! Optional English PP-OCRv5 mobile. Network access only from explicit download.
use image::{
    RgbImage,
    imageops::{self, FilterType},
};
use sha2::{Digest as _, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use trantor_domain::CancelToken;
use trantor_embed::{
    ImageSession,
    catalog::{Digest, ModelFile},
    download::FileSet,
};
use trantor_extract::native::Recognition;

fn runtime_files() -> FileSet {
    FileSet {
        id: "onnxruntime-win-x64-1.32.0",
        display_name: "Microsoft ONNX Runtime",
        marker: "installed",
        marker_contents: "1.32.0".into(),
        files: &[
            ModelFile {
                name: "onnxruntime.dll",
                size: 20_602_168,
                url: "https://github.com/mughal/trantor/releases/download/v0.0.7/onnxruntime.dll",
                digest: Digest::Sha256(ImageSession::WINDOWS_X64_SHA256),
            },
            ModelFile {
                name: "LICENSE",
                size: 1073,
                url: "https://raw.githubusercontent.com/microsoft/onnxruntime/v1.32.0/LICENSE",
                digest: Digest::Sha256(
                    "2f07c72751aed99790b8a4869cf2311df85a860b22ded05fa22803587a48922c",
                ),
            },
            ModelFile {
                name: "ThirdPartyNotices.txt",
                size: 334795,
                url: "https://raw.githubusercontent.com/microsoft/onnxruntime/v1.32.0/ThirdPartyNotices.txt",
                digest: Digest::Sha256(
                    "d8696258afcf9df7827a5e01d6b6d55ee9b461b4e82020f5f48242deb9cc2270",
                ),
            },
        ],
    }
}

fn ensure_runtime(root: &Path) -> Result<(), String> {
    if ImageSession::available() {
        return Ok(());
    }
    let set = runtime_files();
    if !set.is_installed(root) {
        return Err("Download PaddleOCR to install ONNX Runtime.".into());
    }
    let dir = set.dir(root);
    ImageSession::activate_downloaded(&dir.join("onnxruntime.dll")).inspect_err(|_| {
        // Invalidate the cache so an explicit retry can replace a damaged file.
        let _ = std::fs::remove_file(dir.join(set.marker));
    })
}

fn files() -> FileSet {
    FileSet {
        id: "pp-ocrv5-mobile-en",
        display_name: "PaddleOCR English",
        marker: "installed",
        marker_contents: "1".into(),
        files: &[
            ModelFile {
                name: "det.onnx",
                url: "https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det_onnx/resolve/e6f4fa85f00e168c862bc462aebca69eef9b3d3d/inference.onnx",
                size: 4826518,
                digest: Digest::Sha256(
                    "a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d",
                ),
            },
            ModelFile {
                name: "rec.onnx",
                url: "https://huggingface.co/PaddlePaddle/en_PP-OCRv5_mobile_rec_onnx/resolve/3fafbc3b5dcf93dd72add9f48368be8a3a2cd33b/inference.onnx",
                size: 7848423,
                digest: Digest::Sha256(
                    "b5f833dfc5d0eb71da397b4efa06ebeee9b431b690a47d6af40d77d8eabc557f",
                ),
            },
            ModelFile {
                name: "inference.yml",
                url: "https://huggingface.co/PaddlePaddle/en_PP-OCRv5_mobile_rec_onnx/resolve/3fafbc3b5dcf93dd72add9f48368be8a3a2cd33b/inference.yml",
                size: 3964,
                digest: Digest::Sha256(
                    "27e91d0582f40168aa218303c76e184bc78fa7a5d105aad0cfbad8458b441067",
                ),
            },
        ],
    }
}

#[derive(Debug, Clone)]
pub enum Status {
    Missing,
    Downloading(f32),
    Ready,
    Failed(String),
}
impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}
pub struct Engine {
    dir: PathBuf,
    state: Mutex<(Status, Option<CancelToken>)>,
    models: Mutex<Option<Models>>,
}
impl Engine {
    pub(crate) fn new(dir: PathBuf) -> Arc<Self> {
        let status = if files().is_installed(&dir)
            && (ImageSession::runtime_present() || runtime_files().is_installed(&dir))
        {
            Status::Ready
        } else {
            Status::Missing
        };
        Arc::new(Self {
            dir,
            state: Mutex::new((status, None)),
            models: Mutex::new(None),
        })
    }
    pub fn status(&self) -> Status {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .0
            .clone()
    }
    pub fn cancel(&self) {
        if let Ok(state) = self.state.lock()
            && let Some(token) = &state.1
        {
            token.cancel();
        }
    }
    fn set(&self, status: Status) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = (status, None);
    }
    pub fn download(self: &Arc<Self>) {
        let token = CancelToken::new();
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(state.0, Status::Downloading(_) | Status::Ready) {
                return;
            }
            *state = (Status::Downloading(0.), Some(token.clone()));
        }
        let me = self.clone();
        if let Err(e) = std::thread::Builder::new()
            .name("paddle-install".into())
            .spawn(move || me.install(token))
        {
            self.set(Status::Failed(e.to_string()));
        }
    }
    fn install(&self, token: CancelToken) {
        let result = self.fetch(&token);
        match result {
            Err(_) if token.is_cancelled() => self.set(Status::Missing),
            Err(e) => self.set(Status::Failed(e)),
            Ok(()) => self.set(Status::Ready),
        }
    }
    fn fetch(&self, token: &CancelToken) -> Result<(), String> {
        let mut sets = Vec::new();
        if !ImageSession::available() {
            if !cfg!(target_arch = "x86_64") {
                return Err("The runtime download requires Windows x64.".into());
            }
            sets.push(runtime_files());
        }
        sets.push(files());
        sets.retain(|s| !s.is_installed(&self.dir));
        let total = sets.iter().map(FileSet::size).sum::<u64>();
        let mut done = 0;
        for set in sets {
            token.check().map_err(|e| e.message)?;
            let progress = |n, _| {
                if let Ok(mut s) = self.state.lock() {
                    s.0 = Status::Downloading((done + n) as f32 / total as f32);
                }
            };
            set.download(&self.dir, &progress, token)
                .map_err(|e| e.message)?;
            done += set.size();
        }
        token.check().map_err(|e| e.message)?;
        Models::open(&self.dir).map_err(|e| format!("Cannot load PaddleOCR. {e}"))?;
        token.check().map_err(|e| e.message)
    }
    pub(crate) fn recognize(&self, data: &[u8]) -> Result<Recognition, String> {
        let mut models = self
            .models
            .lock()
            .map_err(|_| "Restart Trantor to reset OCR")?;
        if models.is_none() {
            match Models::open(&self.dir) {
                Ok(m) => *models = Some(m),
                Err(e) => {
                    let message = format!(
                        "PaddleOCR unavailable. {e} Switch to Windows OCR or repair the installation."
                    );
                    self.set(Status::Failed(message.clone()));
                    return Err(message);
                }
            }
        }
        models.as_mut().ok_or("No OCR model")?.read(data)
    }
}
struct Models {
    det: ImageSession,
    rec: ImageSession,
    alphabet: Vec<String>,
}
impl Models {
    fn open(root: &Path) -> Result<Self, String> {
        let set = files();
        let dir = set.dir(root);
        if !set.is_installed(root) {
            return Err("Download the English models first.".into());
        }
        for file in set.files {
            let path = dir.join(file.name);
            let Digest::Sha256(expected) = file.digest else {
                return Err("Invalid manifest".into());
            };
            if path.metadata().map_err(|e| e.to_string())?.len() != file.size
                || Sha256::digest(std::fs::read(path).map_err(|e| e.to_string())?)
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
                    != expected
            {
                std::fs::remove_file(dir.join(set.marker)).map_err(|e| e.to_string())?;
                return Err(format!("{} failed verification.", file.name));
            }
        }
        ensure_runtime(root)?;
        let yaml = std::fs::read_to_string(dir.join("inference.yml")).map_err(|e| e.to_string())?;
        Ok(Self {
            det: ImageSession::open(&dir.join("det.onnx"))?,
            rec: ImageSession::open(&dir.join("rec.onnx"))?,
            alphabet: dictionary(&yaml)?,
        })
    }
    fn read(&mut self, data: &[u8]) -> Result<Recognition, String> {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(5000);
        limits.max_image_height = Some(5000);
        limits.max_alloc = Some(96 * 1024 * 1024);
        reader.limits(limits);
        let src = reader.decode().map_err(|e| e.to_string())?.into_rgb8();
        let (sw, sh) = src.dimensions();
        if sw == 0 || sh == 0 || sw * sh > 16_000_000 {
            return Err("Image too large or empty".into());
        }
        let scale = 960. / sw.max(sh) as f32;
        let side = |n: u32| ((n as f32 * scale / 32.).round() as u32).max(1) * 32;
        let (w, h) = (side(sw), side(sh));
        let small = imageops::resize(&src, w, h, FilterType::Triangle);
        let (shape, map) = self
            .det
            .run(h as usize, w as usize, input(&small, w, true))?;
        if shape != [1, 1, h as usize, w as usize] {
            return Err(format!("Unexpected detector output {shape:?}"));
        }
        let mut out = Recognition::default();
        for [left, top, right, bottom] in regions(map, w, h)? {
            let x = left * sw / w;
            let y = top * sh / h;
            let width = (right * sw).div_ceil(w) - x;
            let height = (bottom * sh).div_ceil(h) - y;
            let crop = imageops::crop_imm(&src, x, y, width, height).to_image();
            let rw = (width * 48).div_ceil(height).clamp(1, 1600);
            let line = imageops::resize(&crop, rw, 48, FilterType::Triangle);
            let padded = rw.max(320);
            let (shape, probs) = self
                .rec
                .run(48, padded as usize, input(&line, padded, false))?;
            if shape.len() != 3 || shape[0] != 1 || shape[2] != self.alphabet.len() {
                return Err(format!(
                    "Unexpected recognition output {shape:?}, dictionary length {}",
                    self.alphabet.len()
                ));
            }
            let text = decode(&probs, &self.alphabet);
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            if !out.text.is_empty() {
                out.text.push('\n');
            }
            let start = out.text.len();
            out.text.push_str(text);
            out.words.push((
                start..out.text.len(),
                [
                    x as f32 / sw as f32,
                    y as f32 / sh as f32,
                    width as f32 / sw as f32,
                    height as f32 / sh as f32,
                ],
            ));
        }
        Ok(out)
    }
}

// The pinned English config contains one scalar per entry, with YAML single-quoted punctuation.
fn dictionary(yaml: &str) -> Result<Vec<String>, String> {
    let (_, entries) = yaml
        .split_once("character_dict:")
        .ok_or("Missing character dictionary")?;
    let mut symbols = vec![String::new()];
    for line in entries.lines().skip(1) {
        let s = line
            .strip_prefix("  - ")
            .ok_or("Invalid character dictionary")?;
        symbols.push(
            s.strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
                .unwrap_or(s)
                .replace("''", "'"),
        );
    }
    symbols.push(" ".into());
    Ok(symbols)
}

// Greedy CTC collapse. A blank separates two copies of the same letter.
fn decode(probs: &[f32], symbols: &[String]) -> String {
    let mut text = String::new();
    let mut last = 0;
    let mut score = 0.;
    let mut count = 0;
    for row in probs.chunks_exact(symbols.len()) {
        if let Some((index, &p)) = row.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)) {
            if index != 0 && last != index {
                text.push_str(&symbols[index]);
                score += p;
                count += 1;
            }
            last = index;
        }
    }
    if score < 0.5 * count as f32 {
        text.clear();
    }
    text
}

fn input(img: &RgbImage, width: u32, det: bool) -> Vec<f32> {
    let plane = (width * img.height()) as usize;
    let mut values = vec![0.; plane * 3];
    for (x, y, p) in img.enumerate_pixels() {
        for c in 0..3 {
            let v = f32::from(p[2 - c]) / 255.;
            values[c * plane + (y * width + x) as usize] = if det {
                (v - [0.485, 0.456, 0.406][c]) / [0.229, 0.224, 0.225][c]
            } else {
                2. * v - 1.
            };
        }
    }
    values
}

// Bounded flood fill on the DB probability map. Expand the shrunken text
// kernels back to horizontal line crops, clipped to the original page.
fn regions(mut map: Vec<f32>, w: u32, h: u32) -> Result<Vec<[u32; 4]>, String> {
    let mut boxes = Vec::new();
    let mut stack = Vec::new();
    for seed in 0..w * h {
        if map[seed as usize] <= 0.3 {
            continue;
        }
        let mut sum = map[seed as usize];
        map[seed as usize] = 0.;
        stack.push(seed);
        let (mut l, mut t, mut r, mut b) = (w, h, 0, 0);
        let mut count = 0;
        while let Some(i) = stack.pop() {
            let (x, y) = (i % w, i / w);
            count += 1;
            l = l.min(x);
            t = t.min(y);
            r = r.max(x + 1);
            b = b.max(y + 1);
            for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for nx in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let idx = ny * w + nx;
                    let p = &mut map[idx as usize];
                    if *p > 0.3 {
                        sum += *p;
                        *p = 0.;
                        stack.push(idx);
                    }
                }
            }
        }
        if r - l < 3 || b - t < 3 || sum < 0.6 * count as f32 {
            continue;
        }
        let pad = ((r - l) * (b - t) * 3).div_ceil(4 * ((r - l) + (b - t)));
        boxes.push([
            l.saturating_sub(pad),
            t.saturating_sub(pad),
            (r + pad).min(w),
            (b + pad).min(h),
        ]);
        if boxes.len() > 256 {
            return Err("Too many text regions on one page".into());
        }
    }
    boxes.sort_by_key(|b| (b[1], b[0]));
    Ok(boxes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_letters_and_quoted_punctuation() {
        let symbols = dictionary("character_dict:\n  - o\n  - ''''\n").expect("dictionary");
        let mut data = vec![];
        for index in [1, 1, 0, 1, 3, 2] {
            let mut row = [0.; 4];
            row[index] = 1.;
            data.extend(row);
        }
        assert_eq!(decode(&data, &symbols), "oo '");
    }
    #[test]
    fn edge_boxes_are_clipped_and_noise_rejected() {
        let mut map = vec![0.; 100];
        for y in 0..3 {
            map[y * 10..y * 10 + 5].fill(0.95);
        }
        map[99] = 1.;
        assert_eq!(regions(map, 10, 10).expect("boxes"), vec![[0, 0, 7, 5]]);
    }
    #[test]
    fn corrupt_install_is_rejected_before_runtime_load() {
        let root = tempfile::tempdir().expect("root");
        let set = files();
        let dir = set.dir(root.path());
        std::fs::create_dir(&dir).expect("install");
        for f in set.files {
            std::fs::write(dir.join(f.name), b"invalid").expect("file");
        }
        std::fs::write(dir.join(set.marker), b"1").expect("marker");
        let engine = Engine::new(root.path().into());
        assert!(engine.recognize(&[]).is_err());
        assert!(matches!(engine.status(), Status::Failed(_)));
        assert!(!set.is_installed(root.path()));
    }
    #[test]
    fn legacy_settings_default_to_windows() {
        let p: crate::preview::Preferences =
            serde_json::from_str(r#"{"images":true}"#).expect("legacy");
        assert!(p.images && !p.paddle);
    }
    #[test]
    fn refuses_unverified_runtime() {
        let temp = tempfile::tempdir().expect("temp");
        let path = temp.path().join("onnxruntime.dll");
        std::fs::write(&path, b"synthetic").expect("file");
        assert!(
            ImageSession::activate_downloaded(&path)
                .expect_err("corrupt")
                .contains("verification")
        );
    }
    #[test]
    fn never_fetch_missing_models_during_recognition() {
        let dir = tempfile::tempdir().expect("tempdir");
        let engine = Engine::new(dir.path().into());
        assert!(matches!(engine.status(), Status::Missing));
        assert!(engine.recognize(&[]).is_err());
        assert_eq!(dir.path().read_dir().expect("files").count(), 0);
    }
}
