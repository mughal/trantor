# ADR 0014 — Background document previews and Windows OCR

## Decision

Use the Windows PDF and OCR APIs behind the `windows-documents` feature
on Windows. Keep indexed text highlighting portable. Avoid a new runtime
installer and any automatic downloads. An external OCR executable would
also require executable discovery, version checks and process isolation.

The native preview keeps at most one outstanding worker, waits for a stable
selection, and discards responses for earlier selections. It requests
indexed passages separately from the rendered page. Rendered pages have
a 1,600 pixel long edge. Word rectangles are computed on demand, held in
memory and labelled approximate. The renderer and OCR are in-process
Windows components. They have no separate Trantor process sandbox.

OCR uses the existing indexer after normal work, in file ID order. It
checks for pause, shutdown and preference changes between pages. Spacing
calls by elapsed time reduces sustained load but cannot cap the peak CPU
use of a Windows call. Only explicitly enabled inputs are considered.
The source must remain within a selected root and meet its content policy.
A native OCR failure records a terminal status until retry or file change.

## Optional English engine

Windows builds with both `windows-documents` and `semantic` can use
PP-OCRv5 Mobile through the existing ONNX Runtime loader. The default
remains Windows OCR. Only the download button initiates HTTPS requests.
The detector, recognizer and English dictionary are pinned by revision,
size and SHA-256. The model set lives in `models/pp-ocrv5-mobile-en`.
The standalone Windows x64 EXE fetches the pinned ONNX Runtime DLL from
the v0.0.7 Trantor release and Microsoft notices from GitHub only when
the user requests PaddleOCR and no working runtime is available. The
runtime lives in models/onnxruntime-win-x64-1.32.0. The loader verifies
the SHA-256 again on every cold load and initializes the shared process
runtime even after an earlier check found no DLL. The embedding fallback
does not run OCR. No changes to PATH or system installation are needed.

A mutex serializes preview and background inference. Sessions are
initialized off the UI thread with one thread each and reused until exit.
The detector operates on a grid with a maximum side of 960 pixels.
Connected components yield up to 256 horizontal crops. Greedy CTC decoding
returns approximate line boxes. No deskew, orientation model or layout
analysis is provided. Pages with more regions report an error.
Document decoding and inference run in-process. The normal page pacing,
folder exclusions and pause controls apply.

The optional `paddle` flag defaults to false in older preferences.
The existing extractor column can also hold `paddle-ocr-en`. The queue
skips completed runs for either engine, including pages with no text.
Switching engines leaves previous extractions intact. A missing model
pauses PaddleOCR work until restored or Windows OCR is selected.

For a local full-engine smoke test, set `TRANTOR_TEST_WINDOWS_OCR=1`,
`TRANTOR_TEST_PADDLE_DIR` to the installed model folder, and
`TRANTOR_ORT_DLL` to the packaged DLL. Run
`cargo test -p trantor-app --test local windows_ocr_indexes_screenshot_and_scanned_pdf`.
The test copies the installed models into a temporary directory and uses
synthetic documents. Omit the Paddle directory to test Windows OCR.
To test a fresh installation with networking, leave both DLL and model
overrides unset, start without a DLL next to the test binary, and set
TRANTOR_TEST_WINDOWS_OCR=1 and TRANTOR_TEST_PADDLE_DOWNLOAD=1. This
explicit test downloads the components into a temporary directory.

## Data and rollback

The existing settings repository stores `document_preview_v1`. Existing
extraction rows and chunks store the `windows-ocr` extractor, text, hash,
page and warnings. No schema or domain contract changes. A previous
version can read the text. Turning OCR off stops new background work.
Remove and re-add a root with OCR disabled to rebuild without OCR text.

## Verification

On Windows with English OCR available, set
`$env:TRANTOR_TEST_WINDOWS_OCR='1'` and run `cargo test --workspace`.
Synthetic fixtures cover native rendering, screenshot and image-only PDF
recognition, search, overlay positions, settings, pause and retry. Release
QA should also check real displays, high DPI, language packs and CPU use
on large image collections.
