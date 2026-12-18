//! Windows PDF rendering and OCR. All inputs stay in memory on a worker.
use windows::{
    Data::Pdf::{PdfDocument, PdfPageRenderOptions},
    Graphics::Imaging::{BitmapAlphaMode, BitmapDecoder, BitmapPixelFormat},
    Media::Ocr::OcrEngine,
    Storage::Streams::{DataReader, DataWriter, InMemoryRandomAccessStream},
    core::Result,
};

fn stream(bytes: &[u8]) -> Result<InMemoryRandomAccessStream> {
    let s = InMemoryRandomAccessStream::new()?;
    let writer = DataWriter::CreateDataWriter(&s)?;
    writer.WriteBytes(bytes)?;
    writer.StoreAsync()?.join()?;
    writer.DetachStream()?;
    s.Seek(0)?;
    Ok(s)
}

pub fn pdf(bytes: &[u8]) -> Result<PdfDocument> {
    PdfDocument::LoadFromStreamAsync(&stream(bytes)?)?.join()
}

/// One-based page. Bound both dimensions regardless of the PDF media box.
pub fn render(doc: &PdfDocument, page: u32) -> Result<Vec<u8>> {
    let p = doc.GetPage(
        page.checked_sub(1)
            .ok_or_else(windows::core::Error::empty)?,
    )?;
    let size = p.Size()?;
    if !size.Width.is_finite()
        || !size.Height.is_finite()
        || size.Width <= 0.0
        || size.Height <= 0.0
    {
        return Err(windows::core::Error::empty());
    }
    let scale = 1600.0 / size.Width.max(size.Height);
    let options = PdfPageRenderOptions::new()?;
    options.SetDestinationWidth((size.Width * scale).max(1.0) as u32)?;
    options.SetDestinationHeight((size.Height * scale).max(1.0) as u32)?;
    let out = InMemoryRandomAccessStream::new()?;
    p.RenderWithOptionsToStreamAsync(&out, &options)?.join()?;
    p.Close()?;
    let n = out.Size()?;
    if n == 0 || n > 16 * 1024 * 1024 {
        return Err(windows::core::Error::empty());
    }
    out.Seek(0)?;
    let reader = DataReader::CreateDataReader(&out)?;
    reader.LoadAsync(n as u32)?.join()?;
    let mut bytes = vec![0; n as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

#[derive(Debug, Default)]
pub struct Recognition {
    pub text: String,
    /// Byte span and normalized x, y, width and height.
    pub words: Vec<(std::ops::Range<usize>, [f32; 4])>,
}

pub fn recognize(bytes: &[u8]) -> Result<Recognition> {
    let engine = OcrEngine::TryCreateFromUserProfileLanguages()?;
    let decoder = BitmapDecoder::CreateAsync(&stream(bytes)?)?.join()?;
    let (w, h) = (decoder.PixelWidth()?, decoder.PixelHeight()?);
    let max = OcrEngine::MaxImageDimension()?;
    if w == 0 || h == 0 || w.max(h) > max || u64::from(w) * u64::from(h) > 16_000_000 {
        return Err(windows::core::Error::new(
            windows::core::HRESULT(0x80070057u32 as i32),
            "Image exceeds OCR dimensions",
        ));
    }
    let bitmap = decoder
        .GetSoftwareBitmapConvertedAsync(BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied)?
        .join()?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;
    let mut out = Recognition::default();
    for line in result.Lines()? {
        if !out.text.is_empty() {
            out.text.push('\n');
        }
        for (i, word) in line.Words()?.into_iter().enumerate() {
            if i > 0 {
                out.text.push(' ');
            }
            let start = out.text.len();
            out.text.push_str(&word.Text()?.to_string_lossy());
            let rect = word.BoundingRect()?;
            out.words.push((
                start..out.text.len(),
                [
                    rect.X / w as f32,
                    rect.Y / h as f32,
                    rect.Width / w as f32,
                    rect.Height / h as f32,
                ],
            ));
        }
    }
    Ok(out)
}
