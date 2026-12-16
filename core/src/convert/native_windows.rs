//! Windows native OCR via WinRT `Windows.Media.Ocr` (built into Windows,
//! on-device, no download), called from Rust with the `windows` crate.
//! Compiled only on Windows targets. Speech-to-text uses the SAPI 5
//! recognizer (see `transcribe` below) - file input, unpackaged,
//! no model download, dictation-grade accuracy.
//!
//! Also provides the scanned-PDF-page rasterizer: render a page with
//! `Windows.Data.Pdf` to PNG bytes — the Windows counterpart of the
//! PDFKit render shim on Apple. OCR of those bytes stays in the core's
//! OCR path, gated by the same `pdf_native_enabled()` switch the
//! frontend PDF-engine setting drives (`pdfkit` = rescue on, `text` =
//! text layer only).
//!
//! And media metadata (`StorageFile.Properties` music/video
//! properties), the counterpart of Apple's AVAsset common metadata.
//! Embedded caption extraction is deliberately absent: WinRT timed
//! metadata cues only arrive via playback events and the Media
//! Foundation source-reader route is unverifiable COM plumbing
//! here — see the research note on `media_metadata` below.

#![cfg(target_os = "windows")]

use std::path::Path;

fn ro_init() {
    unsafe {
        // MTA for this thread (idempotent-ish: RPC_E_CHANGED_MODE if the
        // thread already lives in an STA — treat as non-fatal).
        let _ = windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        );
    }
}

fn ocr_engine() -> Result<windows::Media::Ocr::OcrEngine, String> {
    windows::Media::Ocr::OcrEngine::TryCreateFromUserProfileLanguages()
        .map_err(|e| format!("Windows OCR unavailable (install OCR language pack): {e}"))
}

fn ocr_bitmap(
    engine: &windows::Media::Ocr::OcrEngine,
    bitmap: &windows::Graphics::Imaging::SoftwareBitmap,
) -> Result<String, String> {
    let result = engine
        .RecognizeAsync(bitmap)
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|e| e.to_string())?;
    let text = result.Text().map_err(|e| e.to_string())?;
    let text = text.to_string_lossy();
    if text.trim().is_empty() {
        return Err("Windows OCR found no text in image".to_string());
    }
    Ok(text + "\n")
}

pub fn ocr(path: &Path) -> Result<String, String> {
    use windows::core::HSTRING;
    use windows::Graphics::Imaging::BitmapDecoder;
    use windows::Storage::StorageFile;

    let path_str = path
        .to_str()
        .ok_or_else(|| "Path is not valid UTF-8 (required by WinRT)".to_string())?;

    unsafe {
        ro_init();
        let engine = ocr_engine()?;

        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path_str))
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|e| format!("Cannot open {}: {e}", path.display()))?;
        let stream = file
            .OpenReadAsync()
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|e| e.to_string())?;
        let decoder = BitmapDecoder::CreateAsync(&stream)
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|e| format!("Cannot decode image {}: {e}", path.display()))?;
        let bitmap = decoder
            .GetSoftwareBitmapAsync()
            .map_err(|e| e.to_string())?
            .join()
            .map_err(|e| e.to_string())?;
        ocr_bitmap(&engine, &bitmap)
    }
}

/// Scanned-page rasterization: render PDF page `page_index` (0-based)
/// with Windows.Data.Pdf and return PNG bytes. Render only: the core
/// owns OCR, caps, caching and duplicate-page detection from here (the
/// same contract as the host renderer callback). `None` on any failure
/// so the caller keeps whatever the Rust text layer produced.
pub fn pdf_page_render(path: &Path, page_index: usize) -> Option<Vec<u8>> {
    use windows::core::{Interface as _, HSTRING};
    use windows::Data::Pdf::PdfDocument;
    use windows::Graphics::Imaging::{BitmapDecoder, BitmapEncoder};
    use windows::Storage::StorageFile;
    use windows::Storage::Streams::{DataReader, IRandomAccessStream, InMemoryRandomAccessStream};

    let path_str = path.to_str()?;

    unsafe {
        ro_init();

        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path_str))
            .ok()?
            .join()
            .ok()?;
        let doc = PdfDocument::LoadFromFileAsync(&file).ok()?.join().ok()?;
        let page = doc.GetPage(page_index as u32).ok()?;

        // Render into an in-memory stream (IRandomAccessStream is the
        // exact type the decoder/encoder factories take).
        let rendered: IRandomAccessStream = InMemoryRandomAccessStream::new().ok()?.cast().ok()?;
        page.RenderToStreamAsync(&rendered).ok()?.join().ok()?;
        rendered.Seek(0).ok()?;

        // The renderer's own bitmap format is unspecified, so decode it
        // and re-encode as PNG: the core (and every OCR engine) accepts
        // one self-describing format.
        let decoder = BitmapDecoder::CreateAsync(&rendered).ok()?.join().ok()?;
        let bitmap = decoder.GetSoftwareBitmapAsync().ok()?.join().ok()?;
        let png: IRandomAccessStream = InMemoryRandomAccessStream::new().ok()?.cast().ok()?;
        let encoder = BitmapEncoder::CreateAsync(BitmapEncoder::PngEncoderId().ok()?, &png)
            .ok()?
            .join()
            .ok()?;
        encoder.SetSoftwareBitmap(&bitmap).ok()?;
        encoder.FlushAsync().ok()?.join().ok()?;
        png.Seek(0).ok()?;

        let size = png.Size().ok()? as u32;
        let input: windows::Storage::Streams::IInputStream = png.cast().ok()?;
        let reader = DataReader::CreateDataReader(&input).ok()?;
        reader.LoadAsync(size).ok()?.join().ok()?;
        let mut bytes = vec![0u8; size as usize];
        reader.ReadBytes(&mut bytes).ok()?;
        Some(bytes)
    }
}

/// Media metadata (title/artist/album) as the same Markdown section
/// Apple's `md_media_metadata` produces, via
/// `StorageItemContentProperties` (`Storage_FileProperties`):
/// music properties first, video properties (title only — the type
/// has no artist/album) when music yields nothing. Content-bearing
/// fields only, mirroring the Swift side (no duration/bitrate).
/// `None` on any failure or when the file carries none of it.
///
/// Embedded captions have no equivalent binding here: WinRT
/// `TimedMetadataTrack.Cues` is only populated/delivered via
/// `CueEntered` events during playback (no offline enumeration),
/// and a Media Foundation `IMFSourceReader` reader would need
/// MFStartup/stream-discovery/sample-locking/format parsing that
/// cannot be compile-verified without a Windows MSVC toolchain.
pub fn media_metadata(path: &Path) -> Option<String> {
    use windows::core::HSTRING;
    use windows::Storage::StorageFile;

    fn clean(value: &HSTRING) -> String {
        value.to_string_lossy().trim().to_string()
    }
    fn push(lines: &mut Vec<String>, label: &str, value: &HSTRING) {
        let value = clean(value);
        if !value.is_empty() {
            lines.push(format!("- {label}: {value}"));
        }
    }

    let path_str = path.to_str()?;

    unsafe {
        ro_init();
        let file = StorageFile::GetFileFromPathAsync(&HSTRING::from(path_str))
            .ok()?
            .join()
            .ok()?;
        let props = file.Properties().ok()?;

        let mut lines: Vec<String> = Vec::new();
        if let Ok(music) = props.GetMusicPropertiesAsync().and_then(|op| op.join()) {
            if let Ok(v) = music.Title() {
                push(&mut lines, "Title", &v);
            }
            if let Ok(v) = music.Artist() {
                push(&mut lines, "Artist", &v);
            }
            if let Ok(v) = music.Album() {
                push(&mut lines, "Album", &v);
            }
        }
        if lines.is_empty() {
            if let Ok(video) = props.GetVideoPropertiesAsync().and_then(|op| op.join()) {
                if let Ok(v) = video.Title() {
                    push(&mut lines, "Title", &v);
                }
            }
        }
        if lines.is_empty() {
            return None;
        }
        let section = format!("## Media metadata\n\n{}\n", lines.join("\n"));
        let section = section.trim().to_string();
        (!section.is_empty()).then_some(section)
    }
}

// ---------------------------------------------------------------
// Speech-to-text (SAPI 5, file input)
// ---------------------------------------------------------------

/// File-based speech-to-text through the SAPI 5 Speech
/// Recognition engine. Unlike the Windows AI Speech APIs
/// this needs no MSIX package identity, no NPU and no model
/// download, so it works for unpackaged apps and the CLI. Accuracy
/// is dictation grade. Non-WAV audio is first transcoded to
/// 16 kHz mono 16-bit PCM WAV with MediaTranscoder (Media
/// Foundation decodes MP3 and friends).
pub fn transcribe(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    on_event: &mut (dyn FnMut(crate::JobEvent) + Send),
) -> Result<String, String> {
    // Always normalize: SAPI is fed one known format (16 kHz mono
    // 16-bit PCM), never a guess from the container header.
    let wav = transcode_to_speech_wav(path)?;
    let result = recognize_wav(&wav, cancel, on_event);
    let _ = std::fs::remove_file(&wav);
    result
}

/// Decode any Media Foundation-supported audio into the PCM WAV
/// SAPI wants (16 kHz, mono, 16-bit) in a temp file.
fn transcode_to_speech_wav(path: &Path) -> Result<std::path::PathBuf, String> {
    use windows::core::HSTRING;
    use windows::Media::MediaProperties::{AudioEncodingProperties, MediaEncodingProfile};
    use windows::Media::Transcoding::MediaTranscoder;
    use windows::Storage::StorageFile;

    let src = path
        .to_str()
        .ok_or_else(|| "Path is not valid UTF-8 (required by WinRT)".to_string())?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dst = std::env::temp_dir().join(format!(
        "markdownify-stt-{}-{unique}.wav",
        std::process::id()
    ));
    std::fs::File::create(&dst).map_err(|e| format!("Cannot create temp WAV: {e}"))?;
    let dst_str = dst
        .to_str()
        .ok_or_else(|| "Temp path is not valid UTF-8".to_string())?;

    let transcode = || -> windows::core::Result<()> {
        unsafe {
            ro_init();
            let source = StorageFile::GetFileFromPathAsync(&HSTRING::from(src))?.join()?;
            let dest = StorageFile::GetFileFromPathAsync(&HSTRING::from(dst_str))?.join()?;
            let profile = MediaEncodingProfile::CreateWav(
                windows::Media::MediaProperties::AudioEncodingQuality::Low,
            )?;
            profile.SetAudio(&AudioEncodingProperties::CreatePcm(16000, 1, 16)?)?;
            let prepared = MediaTranscoder::new()?
                .PrepareFileTranscodeAsync(&source, &dest, &profile)?
                .join()?;
            if !prepared.CanTranscode()? {
                return Err(windows::core::Error::new(
                    windows::core::HRESULT(0x8004_0005u32 as i32),
                    "no audio codec for this format",
                ));
            }
            prepared.TranscodeAsync()?.join()?;
        }
        Ok(())
    };
    if let Err(e) = transcode() {
        let _ = std::fs::remove_file(&dst);
        return Err(format!("Cannot decode audio {}: {e}", path.display()));
    }
    Ok(dst)
}

/// Recognizer for file input: the in-proc recognizer with the
/// default engine token (no shared UI state, works headless),
/// falling back to the shared recognizer if no engine token is set up.
fn create_recognizer() -> Result<windows::Win32::Media::Speech::ISpRecognizer, String> {
    use windows::core::PCWSTR;
    use windows::Win32::Media::Speech::{
        ISpObjectTokenCategory, ISpRecognizer, SpInprocRecognizer, SpObjectTokenCategory,
        SpSharedRecognizer, SPCAT_RECOGNIZERS,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};

    unsafe {
        let inproc = (|| -> windows::core::Result<ISpRecognizer> {
            let recognizer: ISpRecognizer =
                CoCreateInstance(&SpInprocRecognizer, None, CLSCTX_ALL)?;
            let category: ISpObjectTokenCategory =
                CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_ALL)?;
            category.SetId(SPCAT_RECOGNIZERS, false)?;
            let tokens = category.EnumTokens(PCWSTR::null(), PCWSTR::null())?;
            recognizer.SetRecognizer(&tokens.Item(0)?)?;
            Ok(recognizer)
        })();
        inproc
            .or_else(|_| CoCreateInstance(&SpSharedRecognizer, None, CLSCTX_ALL))
            .map_err(|e| {
                format!(
                    "Windows speech recognition unavailable: {e} \
                         (install a speech language pack in Windows Settings)"
                )
            })
    }
}

fn recognize_wav(
    path: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    on_event: &mut (dyn FnMut(crate::JobEvent) + Send),
) -> Result<String, String> {
    use std::sync::atomic::Ordering;
    use windows::core::{Interface, HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Media::Speech::{
        ISpRecoResult, ISpStream, SpStream, SPEI_END_INPUT_STREAM, SPEI_RECOGNITION, SPEVENT,
        SPFM_OPEN_READONLY, SPGS_ENABLED, SPLOADOPTIONS, SPRST_ACTIVE, SPRST_INACTIVE, SPRS_ACTIVE,
        SPRS_INACTIVE,
    };
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

    let path_str = path
        .to_str()
        .ok_or_else(|| "Path is not valid UTF-8 (required by WinRT)".to_string())?;

    unsafe {
        ro_init();
        let recognizer = create_recognizer()?;
        let context = recognizer
            .CreateRecoContext()
            .map_err(|e| format!("Cannot create speech context: {e}"))?;
        let grammar = context.CreateGrammar(0).map_err(|e| e.to_string())?;
        grammar
            .LoadDictation(PCWSTR::null(), SPLOADOPTIONS(0))
            .map_err(|e| format!("Cannot load dictation grammar: {e}"))?;
        grammar
            .SetDictationState(SPRS_ACTIVE)
            .map_err(|e| e.to_string())?;

        let stream: ISpStream = CoCreateInstance(&SpStream, None, CLSCTX_ALL)
            .map_err(|e| format!("Cannot create speech stream: {e}"))?;
        // Explicit PCM format: with a null format id SAPI would
        // assume a text stream and never recognize anything.
        let format = windows::Win32::Media::Audio::WAVEFORMATEX {
            wFormatTag: 1, // WAVE_FORMAT_PCM
            nChannels: 1,
            nSamplesPerSec: 16000,
            nAvgBytesPerSec: 32000,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        const SPDFID_WAVE_FORMAT_EX: windows::core::GUID =
            windows::core::GUID::from_u128(0xC31ADBAE_527F_4ff5_A230_F62BB61FF70C);
        stream
            .BindToFile(
                &HSTRING::from(path_str),
                SPFM_OPEN_READONLY,
                Some(&SPDFID_WAVE_FORMAT_EX),
                Some(&format),
                0,
            )
            .map_err(|e| format!("Cannot bind speech stream: {e}"))?;
        recognizer
            .SetInput(&stream, true)
            .map_err(|e| format!("Cannot set speech input: {e}"))?;
        recognizer
            .SetRecoState(SPRST_ACTIVE)
            .map_err(|e| e.to_string())?;
        grammar
            .SetGrammarState(SPGS_ENABLED)
            .map_err(|e| e.to_string())?;

        let mut text = String::new();
        let mut idle_since = std::time::Instant::now();
        let mut ended = false;
        while !ended {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            // Block on the context's notify event, then drain.
            let _ = context.WaitForNotifyEvent(500);
            loop {
                let mut event = SPEVENT::default();
                let mut fetched = 0u32;
                if context.GetEvents(1, &mut event, &mut fetched).is_err() || fetched == 0 {
                    break;
                }
                idle_since = std::time::Instant::now();
                let event_id = event._bitfield & 0xFFFF;
                if event_id == SPEI_RECOGNITION.0 {
                    let result: ISpRecoResult =
                        Interface::from_raw(event.lParam.0 as *mut core::ffi::c_void);
                    let mut raw = PWSTR::null();
                    // SP_GETWHOLEPHRASE ((ULONG)-1) for both range
                    // ends: 0 elements means "no text returned".
                    let hr = result.GetText(u32::MAX, u32::MAX, true, &mut raw, None);
                    if hr.is_ok() && !raw.is_null() {
                        let phrase = raw.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
                        let phrase = phrase.trim();
                        if !phrase.is_empty() {
                            if !text.is_empty() {
                                text.push(' ');
                            }
                            text.push_str(phrase);
                            on_event(crate::JobEvent::Progress {
                                percent: None,
                                message: format!("Transcribing… {text}"),
                            });
                        }
                    }
                } else if event_id == SPEI_END_INPUT_STREAM.0 {
                    // Keep draining: recognitions queued behind the
                    // end event would otherwise be lost.
                    ended = true;
                }
            }
            // Safety net: SAPI normally raises END_INPUT_STREAM, but
            // never spin forever if it doesn't.
            if !ended && idle_since.elapsed() > std::time::Duration::from_secs(10) {
                break;
            }
        }
        let _ = grammar.SetDictationState(SPRS_INACTIVE);
        let _ = recognizer.SetRecoState(SPRST_INACTIVE);
        if cancel.load(Ordering::Relaxed) {
            return Err("cancelled".to_string());
        }
        let text = text.trim().to_string();
        if text.is_empty() {
            return Err("Windows speech recognition found no speech in audio".to_string());
        }
        Ok(text + "\n")
    }
}
