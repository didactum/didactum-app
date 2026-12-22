use base64::Engine as _;
use protocol::constants::files::{self, FileKind};
use protocol::constants::limits;
use protocol::text::truncate_utf8;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::docx::extract_docx_text;
use crate::error::TutorError;
use crate::pptx::{extract_pptx_deck, format_pptx_text, format_slide_page};

pub const DEFAULT_IMAGE_MAX_DIM: u32 = 2048;
pub const DEFAULT_PDF_MAX_PAGES: u32 = 40;
pub const DEFAULT_PDF_MAX_OCR_PAGES: u32 = 6;
pub const MAX_EXTRACTED_TEXT_BYTES: usize = 64 * 1024;
pub use protocol::constants::files::{DOCX_MIME, PPTX_MIME};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKind {
    Image,
    Pdf,
    Pptx,
    Text,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProcessedAttachment {
    pub filename: String,
    pub mime_type: String,
    pub kind: AttachmentKind,
    pub sha256: String,
    pub byte_size: usize,
    pub extracted_text: Option<String>,
    pub page_count: Option<i64>,
    pub image_data_uris: Vec<String>,
    #[serde(skip)]
    pub normalized_bytes: Option<Vec<u8>>,
}

/// One recognized line of text with its box, normalized to 0..1 from the top-left of the image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OcrLineBox {
    pub text: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    pub confidence: f64,
}

/// One PDF page. `ocr` is true when the text came from Vision (the page had no usable text layer);
/// only those pages carry `lines`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfPage {
    pub page: i64,
    pub text: String,
    #[serde(default)]
    pub ocr: bool,
    #[serde(default)]
    pub lines: Vec<OcrLineBox>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PdfExtraction {
    pub page_count: i64,
    pub text: String,
    #[serde(default)]
    pub rendered_pages_b64: Vec<String>,
    #[serde(default)]
    pub pages: Vec<PdfPage>,
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_ffi {
    use std::ffi::{c_char, c_void, CStr};

    use std::ffi::CString;

    use super::{OcrLineBox, PdfExtraction, TutorError};

    extern "C" {
        fn didactum_normalize_image_to_jpeg(
            data: *const u8,
            len: usize,
            max_dim: u32,
            out_ptr: *mut *mut u8,
            out_len: *mut usize,
        ) -> i32;

        fn didactum_extract_pdf(
            data: *const u8,
            len: usize,
            max_pages: u32,
            max_ocr_pages: u32,
            out_json_utf8: *mut *mut c_char,
        ) -> i32;

        fn didactum_render_pdf_page(
            data: *const u8,
            len: usize,
            page_index: u32,
            out_ptr: *mut *mut u8,
            out_len: *mut usize,
        ) -> i32;
        fn didactum_ocr_image(data: *const u8, len: usize, out_utf8: *mut *mut c_char) -> i32;

        fn didactum_frame_luma_grid(data: *const u8, len: usize, out_16x16: *mut u8) -> i32;

        fn didactum_speech_available() -> i32;

        fn didactum_ocr_image_lines(data: *const u8, len: usize, out_json_utf8: *mut *mut c_char) -> i32;

        fn didactum_voice_count(lang_utf8: *const c_char) -> i32;

        fn didactum_speak(text_utf8: *const c_char, lang_utf8: *const c_char, rate: f32) -> i32;

        fn didactum_speak_stop() -> i32;

        fn didactum_dictation_start(lang_utf8: *const c_char) -> i32;

        fn didactum_dictation_stop();

        fn didactum_transcribe_pcm(
            samples: *const f32,
            count: usize,
            sample_rate: u32,
            lang_utf8: *const c_char,
            out_utf8: *mut *mut c_char,
        ) -> i32;

        fn didactum_dictation_poll(out_json_utf8: *mut *mut c_char) -> i32;

        fn didactum_free_buf(ptr: *mut c_void);
    }

    pub fn speech_recognition_available() -> bool {
        // SAFETY: pure Objective-C bundle Info.plist & class presence probe; never triggers TCC.
        unsafe { didactum_speech_available() == 1 }
    }

    pub fn frame_luma_grid(bytes: &[u8]) -> Option<[u8; 256]> {
        if bytes.is_empty() {
            return None;
        }
        let mut grid = [0u8; 256];
        // SAFETY: `bytes` is a valid non-empty slice and `grid` is a writable 256-byte buffer
        // for the duration of the FFI call.
        let rc = unsafe { didactum_frame_luma_grid(bytes.as_ptr(), bytes.len(), grid.as_mut_ptr()) };
        if rc == 0 {
            Some(grid)
        } else {
            None
        }
    }

    pub fn normalize_image_to_jpeg(bytes: &[u8], max_dim: u32) -> Result<Vec<u8>, TutorError> {
        if bytes.is_empty() {
            return Err(TutorError::Media("empty image payload".to_string()));
        }

        let mut out_ptr: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;

        // SAFETY: `bytes` is a valid non-empty slice for the duration of the call;
        // `out_ptr` and `out_len` are valid writable pointers; native allocates via `malloc`
        // and we free via `didactum_free_buf`.
        let rc = unsafe {
            didactum_normalize_image_to_jpeg(
                bytes.as_ptr(),
                bytes.len(),
                max_dim,
                &mut out_ptr,
                &mut out_len,
            )
        };

        if rc != 0 || out_ptr.is_null() || out_len == 0 {
            if !out_ptr.is_null() {
                // SAFETY: `out_ptr` was allocated by `didactum_normalize_image_to_jpeg`.
                unsafe { didactum_free_buf(out_ptr.cast()) };
            }
            return Err(TutorError::Media(format!(
                "macOS ImageIO JPEG normalization failed (rc={rc})"
            )));
        }

        // SAFETY: `out_ptr` points to `out_len` initialized bytes from `malloc`.
        let jpeg = unsafe { std::slice::from_raw_parts(out_ptr, out_len) }.to_vec();
        // SAFETY: freeing buffer allocated by `didactum_normalize_image_to_jpeg`.
        unsafe { didactum_free_buf(out_ptr.cast()) };

        if jpeg.len() < 4 || jpeg[0] != 0xFF || jpeg[1] != 0xD8 || jpeg[2] != 0xFF {
            return Err(TutorError::Media(
                "macOS ImageIO returned invalid JPEG payload".to_string(),
            ));
        }

        Ok(jpeg)
    }

    pub fn ocr_image_text(bytes: &[u8]) -> Result<String, TutorError> {
        if bytes.is_empty() {
            return Err(TutorError::Media("empty image payload".to_string()));
        }
        let mut out: *mut c_char = std::ptr::null_mut();
        // SAFETY: `bytes` is a valid slice; `out` receives a NUL-terminated UTF-8 buffer
        // allocated via `malloc`, which we free via `didactum_free_buf`.
        let rc = unsafe { didactum_ocr_image(bytes.as_ptr(), bytes.len(), &mut out) };
        if rc != 0 || out.is_null() {
            if !out.is_null() {
                // SAFETY: `out` was allocated by `didactum_ocr_image`.
                unsafe { didactum_free_buf(out.cast()) };
            }
            return Err(TutorError::Media(format!("macOS Vision OCR failed (rc={rc})")));
        }
        // SAFETY: `out` is a valid NUL-terminated C string from `didactum_ocr_image`.
        let text = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
        // SAFETY: freeing buffer allocated by `didactum_ocr_image`.
        unsafe { didactum_free_buf(out.cast()) };
        Ok(text)
    }

    pub fn ocr_image_lines(bytes: &[u8]) -> Result<Vec<OcrLineBox>, TutorError> {
        if bytes.is_empty() {
            return Err(TutorError::Media("empty image payload".to_string()));
        }
        let mut out: *mut c_char = std::ptr::null_mut();
        // SAFETY: `bytes` is a valid slice; `out` receives a NUL-terminated UTF-8 buffer
        // allocated via `malloc`, which we free via `didactum_free_buf`.
        let rc = unsafe { didactum_ocr_image_lines(bytes.as_ptr(), bytes.len(), &mut out) };
        if rc != 0 || out.is_null() {
            if !out.is_null() {
                // SAFETY: `out` was allocated by `didactum_ocr_image_lines`.
                unsafe { didactum_free_buf(out.cast()) };
            }
            return Err(TutorError::Media(format!("macOS Vision OCR failed (rc={rc})")));
        }
        // SAFETY: `out` is a valid NUL-terminated C string from `didactum_ocr_image_lines`.
        let json = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
        // SAFETY: freeing buffer allocated by `didactum_ocr_image_lines`.
        unsafe { didactum_free_buf(out.cast()) };
        serde_json::from_str(&json).map_err(|e| TutorError::Media(format!("OCR JSON parse error: {e}")))
    }

    pub fn voice_count(lang: &str) -> usize {
        let Ok(lang) = CString::new(lang) else { return 0 };
        // SAFETY: `lang` is a valid NUL-terminated string for the duration of the call.
        usize::try_from(unsafe { didactum_voice_count(lang.as_ptr()) }).unwrap_or(0)
    }

    pub fn speak(text: &str, lang: Option<&str>, rate: f32) -> bool {
        let Ok(text) = CString::new(text) else { return false };
        let lang = lang.and_then(|l| CString::new(l).ok());
        // SAFETY: both strings outlive the call; a null language selects the system default voice.
        unsafe {
            didactum_speak(
                text.as_ptr(),
                lang.as_ref().map_or(std::ptr::null(), |l| l.as_ptr()),
                rate,
            ) == 0
        }
    }

    pub fn stop_speaking() -> bool {
        // SAFETY: no arguments; stops the shared synthesizer.
        unsafe { didactum_speak_stop() == 1 }
    }

    pub fn dictation_start(lang: Option<&str>) -> bool {
        let lang = lang.and_then(|l| CString::new(l).ok());
        // SAFETY: the string outlives the call; null selects the system language. The native side
        // refuses (-1) in any process without the Info.plist speech and microphone usage strings.
        unsafe { didactum_dictation_start(lang.as_ref().map_or(std::ptr::null(), |l| l.as_ptr())) == 0 }
    }

    pub fn transcribe_pcm(samples: &[f32], sample_rate: u32, lang: &str) -> Result<String, i32> {
        let lang = CString::new(lang).map_err(|_| -3)?;
        let mut out: *mut c_char = std::ptr::null_mut();
        // SAFETY: `samples` and `lang` outlive the call; `out` receives a malloc'ed string freed below.
        let rc = unsafe {
            didactum_transcribe_pcm(samples.as_ptr(), samples.len(), sample_rate, lang.as_ptr(), &mut out)
        };
        if rc != 0 || out.is_null() {
            return Err(if rc == 0 { -4 } else { rc });
        }
        // SAFETY: valid NUL-terminated string from `didactum_transcribe_pcm`.
        let text = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
        // SAFETY: freeing the buffer allocated by `didactum_transcribe_pcm`.
        unsafe { didactum_free_buf(out.cast()) };
        Ok(text)
    }

    pub fn dictation_stop() {
        // SAFETY: no arguments; tears down the capture session if one exists.
        unsafe { didactum_dictation_stop() };
    }

    pub fn dictation_poll() -> Option<super::DictationSnapshot> {
        let mut out: *mut c_char = std::ptr::null_mut();
        // SAFETY: `out` receives a malloc'ed NUL-terminated buffer freed below.
        let rc = unsafe { didactum_dictation_poll(&mut out) };
        if rc != 0 || out.is_null() {
            return None;
        }
        // SAFETY: `out` is a valid NUL-terminated string from `didactum_dictation_poll`.
        let json = unsafe { CStr::from_ptr(out) }.to_string_lossy().into_owned();
        // SAFETY: freeing the buffer allocated by `didactum_dictation_poll`.
        unsafe { didactum_free_buf(out.cast()) };
        serde_json::from_str(&json).ok()
    }

    pub fn render_pdf_page(bytes: &[u8], page: u32) -> Result<Vec<u8>, TutorError> {
        let index = page
            .checked_sub(1)
            .filter(|_| !bytes.is_empty())
            .ok_or_else(|| TutorError::Media("no such PDF page".to_string()))?;
        let mut out: *mut u8 = std::ptr::null_mut();
        let mut out_len: usize = 0;
        // SAFETY: `bytes` is a valid slice; `out` receives a `malloc`ed buffer of `out_len` bytes,
        // freed below with `didactum_free_buf`.
        let rc = unsafe {
            didactum_render_pdf_page(bytes.as_ptr(), bytes.len(), index, &mut out, &mut out_len)
        };
        if rc != 0 || out.is_null() {
            return Err(TutorError::Media(format!("PDF page render failed (rc={rc})")));
        }
        // SAFETY: `out` points to `out_len` initialised bytes from the call above.
        let jpeg = unsafe { std::slice::from_raw_parts(out, out_len) }.to_vec();
        // SAFETY: freeing the buffer allocated by `didactum_render_pdf_page`.
        unsafe { didactum_free_buf(out.cast()) };
        Ok(jpeg)
    }

    pub fn extract_pdf(
        bytes: &[u8],
        max_pages: u32,
        max_ocr_pages: u32,
    ) -> Result<PdfExtraction, TutorError> {
        if bytes.is_empty() {
            return Err(TutorError::Media("empty PDF payload".to_string()));
        }

        let mut out_json: *mut c_char = std::ptr::null_mut();
        // SAFETY: `bytes` is a valid slice; `out_json` receives a NUL-terminated UTF-8 buffer
        // allocated via `malloc`, which we free via `didactum_free_buf`.
        let rc = unsafe {
            didactum_extract_pdf(
                bytes.as_ptr(),
                bytes.len(),
                max_pages,
                max_ocr_pages,
                &mut out_json,
            )
        };

        if rc != 0 || out_json.is_null() {
            if !out_json.is_null() {
                // SAFETY: `out_json` was allocated by `didactum_extract_pdf`.
                unsafe { didactum_free_buf(out_json.cast()) };
            }
            return Err(TutorError::Media(format!(
                "macOS PDFKit extraction failed (rc={rc})"
            )));
        }

        // SAFETY: `out_json` is a valid NUL-terminated C string from `didactum_extract_pdf`.
        let json_str = unsafe { CStr::from_ptr(out_json) }
            .to_str()
            .map_err(|e| TutorError::Media(format!("PDF extraction UTF-8 error: {e}")))?
            .to_owned();
        // SAFETY: freeing buffer allocated by `didactum_extract_pdf`.
        unsafe { didactum_free_buf(out_json.cast()) };

        serde_json::from_str::<PdfExtraction>(&json_str)
            .map_err(|e| TutorError::Media(format!("PDF extraction JSON parse error: {e}")))
    }
}

/// Decode an image (JPEG/PNG/HEIC/WebP) into a 16×16 8-bit grayscale luma grid
/// for fast spatial perceptual hashing and tile change detection.
///
/// Uses macOS ImageIO hardware DCT thumbnail scaling (<0.5ms) with a pure-Rust fallback
/// on non-macOS platforms.
pub fn frame_luma_grid(bytes: &[u8]) -> Option<[u8; 256]> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::frame_luma_grid(bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        fallback_frame_luma_grid(bytes)
    }
}

#[cfg(not(target_os = "macos"))]
fn fallback_frame_luma_grid(bytes: &[u8]) -> Option<[u8; 256]> {
    if bytes.is_empty() {
        return None;
    }
    if let Some(grid) = decode_png_luma_16x16(bytes) {
        return Some(grid);
    }
    let mut grid = [0u8; 256];
    let len = bytes.len();
    for (idx, slot) in grid.iter_mut().enumerate() {
        let start = (idx * len) / 256;
        let end = (((idx + 1) * len) / 256).max(start + 1).min(len);
        let sum: u64 = bytes[start..end].iter().map(|&b| u64::from(b)).sum();
        *slot = (sum / (end - start) as u64) as u8;
    }
    Some(grid)
}

#[cfg(not(target_os = "macos"))]
fn decode_png_luma_16x16(bytes: &[u8]) -> Option<[u8; 256]> {
    use std::io::Read as _;

    if bytes.len() < 33 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let mut pos = 8usize;
    let mut width = 0u32;
    let mut height = 0u32;
    let mut bit_depth = 0u8;
    let mut color_type = 0u8;
    let mut idat = Vec::new();

    while pos + 12 <= bytes.len() {
        let chunk_len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start.checked_add(chunk_len)?;
        if data_end + 4 > bytes.len() {
            return None;
        }
        let data = &bytes[data_start..data_end];
        match chunk_type {
            b"IHDR" if data.len() >= 13 => {
                width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                bit_depth = data[8];
                color_type = data[9];
                if data[12] != 0 {
                    return None; // interlaced not handled in minimal fallback
                }
            }
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos = data_end + 4;
    }

    if width == 0 || height == 0 || bit_depth != 8 {
        return None;
    }
    let bpp: usize = match color_type {
        0 => 1, // Gray
        2 => 3, // RGB
        4 => 2, // Gray + Alpha
        6 => 4, // RGBA
        _ => return None,
    };
    let row_bytes = (width as usize).checked_mul(bpp)?;
    let expected = (height as usize).checked_mul(row_bytes + 1)?;
    if expected > 64 * 1024 * 1024 {
        return None;
    }

    let mut raw = Vec::with_capacity(expected);
    flate2::read::ZlibDecoder::new(idat.as_slice())
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() < expected {
        return None;
    }

    let mut prev_row = vec![0u8; row_bytes];
    let mut cur_row = vec![0u8; row_bytes];
    let mut accum = [0u64; 256];
    let mut counts = [0u64; 256];

    let paeth = |a: u8, b: u8, c: u8| -> u8 {
        let p = i32::from(a) + i32::from(b) - i32::from(c);
        let pa = (p - i32::from(a)).abs();
        let pb = (p - i32::from(b)).abs();
        let pc = (p - i32::from(c)).abs();
        if pa <= pb && pa <= pc {
            a
        } else if pb <= pc {
            b
        } else {
            c
        }
    };

    for y in 0..height as usize {
        let src = &raw[y * (row_bytes + 1)..(y + 1) * (row_bytes + 1)];
        let filter = src[0];
        let payload = &src[1..];
        for i in 0..row_bytes {
            let left = if i >= bpp { cur_row[i - bpp] } else { 0 };
            let up = prev_row[i];
            let up_left = if i >= bpp { prev_row[i - bpp] } else { 0 };
            cur_row[i] = match filter {
                0 => payload[i],
                1 => payload[i].wrapping_add(left),
                2 => payload[i].wrapping_add(up),
                3 => payload[i].wrapping_add(((u16::from(left) + u16::from(up)) / 2) as u8),
                4 => payload[i].wrapping_add(paeth(left, up, up_left)),
                _ => return None,
            };
        }
        let gy = (y * 16) / (height as usize);
        for x in 0..width as usize {
            let gx = (x * 16) / (width as usize);
            let px = &cur_row[x * bpp..(x + 1) * bpp];
            let luma: u64 = match color_type {
                0 => u64::from(px[0]),
                2 => (u64::from(px[0]) * 77 + u64::from(px[1]) * 150 + u64::from(px[2]) * 29) >> 8,
                4 => {
                    let a = u64::from(px[1]);
                    (u64::from(px[0]) * a + 255 * (255 - a)) / 255
                }
                6 => {
                    let y_val = (u64::from(px[0]) * 77 + u64::from(px[1]) * 150 + u64::from(px[2]) * 29) >> 8;
                    let a = u64::from(px[3]);
                    (y_val * a + 255 * (255 - a)) / 255
                }
                _ => 0,
            };
            let cell = gy * 16 + gx;
            accum[cell] += luma;
            counts[cell] += 1;
        }
        std::mem::swap(&mut prev_row, &mut cur_row);
    }

    let mut grid = [0u8; 256];
    for i in 0..256 {
        grid[i] = if counts[i] > 0 {
            (accum[i] / counts[i]) as u8
        } else {
            // Upsample for images smaller than 16x16.
            let gy = i / 16;
            let gx = i % 16;
            let sy = (gy * height as usize) / 16;
            let sx = (gx * width as usize) / 16;
            let ny = (sy * 16) / (height as usize);
            let nx = (sx * 16) / (width as usize);
            let idx = ny * 16 + nx;
            if counts[idx] > 0 {
                (accum[idx] / counts[idx]) as u8
            } else {
                0
            }
        };
    }
    Some(grid)
}

/// A `data:` URI for an already base64-encoded payload.
fn base64_data_uri(mime: &str, b64: &str) -> String {
    format!("data:{mime};base64,{b64}")
}

/// `bytes` as a `data:` URI.
pub fn data_uri(mime: &str, bytes: &[u8]) -> String {
    base64_data_uri(mime, &base64::engine::general_purpose::STANDARD.encode(bytes))
}

/// The text of each of `count` pages, placed by page number. Pages outside the range are dropped.
pub fn pdf_page_slots(count: usize, pages: &[PdfPage]) -> Vec<String> {
    let mut slots = vec![String::new(); count];
    for page in pages {
        if let Some(slot) = usize::try_from(page.page - 1).ok().and_then(|i| slots.get_mut(i)) {
            slot.clone_from(&page.text);
        }
    }
    slots
}

/// Returns `true` when `uri` is a well-formed `data:image/<subtype>;base64,<payload>` URI
/// carrying a non-empty, decodable base64 image payload.
pub fn is_valid_image_data_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    let Some(rest) = trimmed
        .get(..11)
        .filter(|prefix| prefix.eq_ignore_ascii_case("data:image/"))
        .map(|_| &trimmed[11..])
    else {
        return false;
    };
    let Some((subtype, payload)) = rest.split_once(";base64,") else {
        return false;
    };
    let subtype = subtype.trim();
    if subtype.is_empty()
        || !subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'+' | b'.'))
    {
        return false;
    }
    let payload = payload.trim();
    if payload.is_empty() || payload.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    base64::engine::general_purpose::STANDARD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(payload))
        .is_ok_and(|bytes| !bytes.is_empty())
}

/// Normalize an image (HEIC/HEIF/PNG/TIFF/WebP/JPEG) to an EXIF-oriented RGB JPEG
/// bounded to `max_dim` pixels on the longer side.
pub fn normalize_image_to_jpeg(bytes: &[u8], max_dim: u32) -> Result<Vec<u8>, TutorError> {
    IMAGE_NORMALIZATIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(target_os = "macos")]
    {
        macos_ffi::normalize_image_to_jpeg(bytes, max_dim)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = max_dim;
        if bytes.is_empty() {
            return Err(TutorError::Media("empty image payload".to_string()));
        }
        Ok(bytes.to_vec())
    }
}

/// Returns `true` when macOS on-device speech recognition is safely available in the running
/// bundle (both `NSSpeechRecognitionUsageDescription` and `NSMicrophoneUsageDescription` are
/// present in `Info.plist` and `SFSpeechRecognizer` is loaded). Always returns `false` on
/// non-macOS hosts or in unbundled CLI/test binaries so TCC never aborts the process.
pub fn speech_recognition_available() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::speech_recognition_available()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Tiny 48×24 grayscale PNG reading "HI" used to compile macOS Vision's text recognition model
/// once per binary without blocking the first photo or cast.
const OCR_WARMUP_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x30, 0x00, 0x00, 0x00, 0x18, 0x08, 0x00, 0x00, 0x00, 0x00, 0x99, 0x96, 0x21,
    0x00, 0x00, 0x00, 0x00, 0x2b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xf8, 0x4f, 0x22, 0x60,
    0x18, 0x4e, 0x1a, 0x18, 0x18, 0x18, 0x30, 0x19, 0x10, 0x40, 0x33, 0x0d, 0x68, 0xec, 0xa1, 0xa1,
    0x01, 0xd3, 0x97, 0xd4, 0xd6, 0x30, 0x1c, 0x42, 0x89, 0xc6, 0x69, 0x69, 0x24, 0x65, 0x51, 0x00,
    0x7e, 0x5c, 0xda, 0x50, 0xd2, 0xc6, 0x59, 0x8f, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

/// Warm up on-device Vision text recognition on a tiny built-in image so the first learner photo
/// or cast frame after an app update does not stall on model compilation.
pub fn warm_up_ocr() -> Result<(), TutorError> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::ocr_image_text(OCR_WARMUP_PNG).map(|_| ())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(())
    }
}

/// Read the text in a photo (a printed syllabus, a whiteboard) with on-device Vision OCR.
pub fn ocr_image_text(bytes: &[u8]) -> Result<String, TutorError> {
    IMAGE_OCR_RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(target_os = "macos")]
    {
        macos_ffi::ocr_image_text(bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bytes;
        Err(TutorError::Media("reading text from photos needs macOS".to_string()))
    }
}

/// Render one PDF page (counted from 1) to a JPEG.
pub fn render_pdf_page(bytes: &[u8], page: u32) -> Result<Vec<u8>, TutorError> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::render_pdf_page(bytes, page)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (bytes, page);
        Err(TutorError::Media("showing PDF pages needs macOS".to_string()))
    }
}

/// Extract text and page count from a PDF document, running Vision OCR and JPEG
/// rasterization on pages with sparse native text (up to `max_ocr_pages`).
pub fn extract_pdf(
    bytes: &[u8],
    max_pages: u32,
    max_ocr_pages: u32,
) -> Result<PdfExtraction, TutorError> {
    PDF_EXTRACTIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(target_os = "macos")]
    {
        macos_ffi::extract_pdf(bytes, max_pages, max_ocr_pages)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (max_pages, max_ocr_pages);
        if !bytes.starts_with(b"%PDF-") {
            return Err(TutorError::Media("invalid PDF header".to_string()));
        }
        Ok(PdfExtraction {
            page_count: 0,
            text: String::new(),
            rendered_pages_b64: Vec::new(),
            pages: Vec::new(),
        })
    }
}

/// Recognized lines of a photo with their boxes (normalized 0..1, top-left origin), in reading order.
pub fn ocr_image_lines(bytes: &[u8]) -> Result<Vec<OcrLineBox>, TutorError> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::ocr_image_lines(bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = bytes;
        Err(TutorError::Media("reading text from photos needs macOS".to_string()))
    }
}

/// Installed system voices whose language starts with `lang` (`"en"`, `"fr-CA"`; empty counts all).
pub fn voice_count(lang: &str) -> usize {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::voice_count(lang)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = lang;
        0
    }
}

/// Read `text` aloud with the system voice for `lang` (BCP-47), replacing anything already
/// speaking. `rate` of 0 keeps the system default. False when no voice fits or off macOS.
pub fn speak(text: &str, lang: Option<&str>, rate: f32) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::speak(text, lang, rate)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (text, lang, rate);
        false
    }
}

/// Stop speech started by [`speak`]. True when something was speaking.
pub fn stop_speaking() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::stop_speaking()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// One reading of the on-device dictation session. `seq` rises with every change; `text` is the
/// whole transcript so far (interim until `final`); `state` is `starting`, `listening`, `ended`,
/// `idle` or `error`, with a short machine `error` code (`not-allowed`, `audio-capture`,
/// `language-not-supported`, `no-speech`) when it ends badly.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DictationSnapshot {
    pub seq: u64,
    pub text: String,
    #[serde(rename = "final")]
    pub is_final: bool,
    pub state: String,
    pub error: String,
}

/// Start on-device dictation in `lang` (BCP-47). False off macOS and in any process that lacks the
/// speech and microphone usage strings, where it never touches the permission system.
pub fn dictation_start(lang: Option<&str>) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::dictation_start(lang)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = lang;
        false
    }
}

/// Transcribe recorded mono PCM on-device. `Err` carries a short reason a caller can show or log.
pub fn transcribe_pcm(samples: &[f32], sample_rate_hz: u32, lang: &str) -> Result<String, String> {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::transcribe_pcm(samples, sample_rate_hz, lang).map_err(|rc| match rc {
            -1 => "on-device speech recognition is unavailable in this process".to_string(),
            -2 => format!("no on-device speech model for '{lang}'"),
            -3 => "no audio to transcribe".to_string(),
            _ => "on-device transcription failed".to_string(),
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (samples, sample_rate_hz, lang);
        Err("on-device speech recognition needs macOS".to_string())
    }
}

/// End the dictation session and release the microphone.
pub fn dictation_stop() {
    #[cfg(target_os = "macos")]
    macos_ffi::dictation_stop();
}

/// The current dictation reading; an idle snapshot when nothing runs.
pub fn dictation_poll() -> DictationSnapshot {
    #[cfg(target_os = "macos")]
    {
        macos_ffi::dictation_poll().unwrap_or_default()
    }
    #[cfg(not(target_os = "macos"))]
    {
        DictationSnapshot::default()
    }
}

/// Controls which outputs [`process_attachment_with_options`] computes during recovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttachmentProcessOptions {
    pub extract_text: bool,
    pub render_images: bool,
}

impl Default for AttachmentProcessOptions {
    fn default() -> Self {
        Self {
            extract_text: true,
            render_images: true,
        }
    }
}

/// Process a user-uploaded attachment (image, PDF, or text/markdown/code/CSV/JSON)
/// into normalized media and extracted text ready for Inkling multimodal prompts.
pub fn process_attachment(
    filename: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<ProcessedAttachment, TutorError> {
    process_attachment_with_options(
        filename,
        mime_type,
        bytes,
        AttachmentProcessOptions::default(),
    )
}

/// [`process_attachment`] with explicit control over OCR/text extraction and image data-URI
/// rendering so recovery skips redundant Vision/ImageIO passes when one half is already known
/// or unused by the active model.
pub fn process_attachment_with_options(
    filename: &str,
    mime_type: &str,
    bytes: &[u8],
    options: AttachmentProcessOptions,
) -> Result<ProcessedAttachment, TutorError> {
    let mut pages = Vec::new();
    process_attachment_into(filename, mime_type, bytes, options, &mut pages)
}

/// How many times a PDF has been parsed in this process.
pub static PDF_EXTRACTIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How many times on-device Vision OCR ran on an image in this process.
pub static IMAGE_OCR_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// How many times ImageIO image normalization ran in this process.
pub static IMAGE_NORMALIZATIONS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// [`process_attachment`], plus the text of each page when the file is a PDF read in full
/// (empty otherwise), so the document viewer never parses the same file again.
pub fn process_attachment_pages(
    filename: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<(ProcessedAttachment, Vec<String>), TutorError> {
    let mut pages = Vec::new();
    let processed = process_attachment_into(
        filename,
        mime_type,
        bytes,
        AttachmentProcessOptions::default(),
        &mut pages,
    )?;
    Ok((processed, pages))
}

fn process_attachment_into(
    filename: &str,
    mime_type: &str,
    bytes: &[u8],
    options: AttachmentProcessOptions,
    pages_out: &mut Vec<String>,
) -> Result<ProcessedAttachment, TutorError> {
    if bytes.is_empty() {
        return Err(TutorError::InvalidInput(format!(
            "attachment '{filename}' is empty"
        )));
    }
    if (bytes.len() as u64) > limits::ATTACHMENT_BYTES {
        return Err(TutorError::InvalidInput(format!(
            "attachment '{filename}' exceeds {} byte limit",
            limits::ATTACHMENT_BYTES
        )));
    }

    let sha256 = hex::encode(Sha256::digest(bytes));
    if is_docx(filename, mime_type) {
        let text = extract_docx_text(bytes)?;
        return Ok(ProcessedAttachment {
            filename: filename.to_string(),
            mime_type: DOCX_MIME.to_string(),
            kind: AttachmentKind::Text,
            sha256,
            byte_size: bytes.len(),
            extracted_text: (!text.is_empty())
                .then(|| truncate_utf8_with_notice(&text, MAX_EXTRACTED_TEXT_BYTES)),
            page_count: None,
            image_data_uris: Vec::new(),
            normalized_bytes: None,
        });
    }
    let kind = detect_attachment_kind(filename, mime_type, bytes)?;

    match kind {
        AttachmentKind::Image => {
            if !options.extract_text && !options.render_images {
                return Ok(ProcessedAttachment {
                    filename: filename.to_string(),
                    mime_type: mime_type.to_string(),
                    kind: AttachmentKind::Image,
                    sha256,
                    byte_size: bytes.len(),
                    extracted_text: None,
                    page_count: None,
                    image_data_uris: Vec::new(),
                    normalized_bytes: None,
                });
            }

            #[cfg(target_os = "macos")]
            let (out_mime, normalized) = (
                "image/jpeg".to_string(),
                normalize_image_to_jpeg(bytes, DEFAULT_IMAGE_MAX_DIM)?,
            );
            #[cfg(not(target_os = "macos"))]
            let (out_mime, normalized) = {
                let candidate = mime_type
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let mime = if candidate.starts_with("image/") {
                    candidate
                } else {
                    files::mime_type(filename)
                        .filter(|mime| mime.starts_with("image/"))
                        .unwrap_or("image/jpeg")
                        .to_string()
                };
                (mime, bytes.to_vec())
            };

            let image_data_uris = if options.render_images {
                let uri = data_uri(&out_mime, &normalized);
                if is_valid_image_data_uri(&uri) {
                    vec![uri]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };

            #[cfg(target_os = "macos")]
            let extracted_text = if options.extract_text {
                ocr_image_text(&normalized).ok().and_then(|raw| {
                    let trimmed = raw.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(truncate_utf8_with_notice(trimmed, MAX_EXTRACTED_TEXT_BYTES))
                    }
                })
            } else {
                None
            };
            #[cfg(not(target_os = "macos"))]
            let extracted_text = None;

            Ok(ProcessedAttachment {
                filename: filename.to_string(),
                mime_type: out_mime,
                kind: AttachmentKind::Image,
                sha256,
                byte_size: bytes.len(),
                extracted_text,
                page_count: None,
                image_data_uris,
                normalized_bytes: options.render_images.then_some(normalized),
            })
        }
        AttachmentKind::Pdf => {
            if !options.extract_text && !options.render_images {
                return Ok(ProcessedAttachment {
                    filename: filename.to_string(),
                    mime_type: "application/pdf".to_string(),
                    kind: AttachmentKind::Pdf,
                    sha256,
                    byte_size: bytes.len(),
                    extracted_text: None,
                    page_count: None,
                    image_data_uris: Vec::new(),
                    normalized_bytes: None,
                });
            }

            let extracted = extract_pdf(bytes, DEFAULT_PDF_MAX_PAGES, DEFAULT_PDF_MAX_OCR_PAGES)?;
            if extracted.page_count > 0 && extracted.page_count <= i64::from(DEFAULT_PDF_MAX_PAGES) {
                *pages_out = pdf_page_slots(extracted.page_count as usize, &extracted.pages);
            }
            let text = if !options.extract_text || extracted.text.trim().is_empty() {
                None
            } else {
                Some(truncate_utf8_with_notice(
                    extracted.text.trim(),
                    MAX_EXTRACTED_TEXT_BYTES,
                ))
            };
            let image_data_uris = if options.render_images {
                extracted
                    .rendered_pages_b64
                    .into_iter()
                    .filter_map(|b64| {
                        let trimmed = b64.trim();
                        if trimmed.is_empty() {
                            return None;
                        }
                        let uri = base64_data_uri("image/jpeg", trimmed);
                        is_valid_image_data_uri(&uri).then_some(uri)
                    })
                    .collect()
            } else {
                Vec::new()
            };

            Ok(ProcessedAttachment {
                filename: filename.to_string(),
                mime_type: "application/pdf".to_string(),
                kind: AttachmentKind::Pdf,
                sha256,
                byte_size: bytes.len(),
                extracted_text: text,
                page_count: if extracted.page_count > 0 {
                    Some(extracted.page_count)
                } else {
                    None
                },
                image_data_uris,
                normalized_bytes: None,
            })
        }
        AttachmentKind::Pptx => {
            let deck = extract_pptx_deck(bytes)?;
            *pages_out = deck.slides.iter().map(format_slide_page).collect();
            let text = format_pptx_text(&deck)
                .map(|t| truncate_utf8_with_notice(&t, MAX_EXTRACTED_TEXT_BYTES));
            let page_count = (!deck.slides.is_empty()).then_some(deck.slides.len() as i64);

            Ok(ProcessedAttachment {
                filename: filename.to_string(),
                mime_type: PPTX_MIME.to_string(),
                kind: AttachmentKind::Pptx,
                sha256,
                byte_size: bytes.len(),
                extracted_text: text,
                page_count,
                image_data_uris: Vec::new(),
                normalized_bytes: None,
            })
        }
        AttachmentKind::Text => {
            if bytes.contains(&0u8) {
                return Err(TutorError::Media(format!(
                    "attachment '{filename}' contains NUL bytes and cannot be decoded as text"
                )));
            }
            let decoded = String::from_utf8_lossy(bytes);
            // The registry outranks the sender: browsers call a `.ts` file `video/mp2t`.
            let declared = mime_type.trim().to_ascii_lowercase();
            let normalized_mime = match files::mime_type(filename) {
                Some(mime) if files::study_kind(filename) == Some(FileKind::Text) => mime.to_string(),
                _ if declared.is_empty() => "text/plain".to_string(),
                _ => declared,
            };
            let text = truncate_utf8_with_notice(decoded.as_ref(), MAX_EXTRACTED_TEXT_BYTES);

            Ok(ProcessedAttachment {
                filename: filename.to_string(),
                mime_type: normalized_mime,
                kind: AttachmentKind::Text,
                sha256,
                byte_size: bytes.len(),
                extracted_text: Some(text),
                page_count: None,
                image_data_uris: Vec::new(),
                normalized_bytes: None,
            })
        }
    }
}

/// A Word document, by name or declared type. Its text comes from [`extract_docx_text`].
pub fn is_docx(filename: &str, mime_type: &str) -> bool {
    files::study_kind(filename) == Some(FileKind::Docx)
        || mime_type.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case(DOCX_MIME)
}

/// A PowerPoint presentation, by name or declared type. Its slides come from [`extract_pptx_deck`].
pub fn is_pptx(filename: &str, mime_type: &str) -> bool {
    files::study_kind(filename) == Some(FileKind::Pptx)
        || mime_type.split(';').next().unwrap_or("").trim().eq_ignore_ascii_case(PPTX_MIME)
}

/// What a file's name and declared type say it is. `None` when neither says.
pub fn classify_attachment(filename: &str, mime_type: &str) -> Option<AttachmentKind> {
    let mime = mime_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let kind = files::study_kind(filename);

    if mime == "application/pdf" || kind == Some(FileKind::Pdf) {
        Some(AttachmentKind::Pdf)
    } else if mime.starts_with("image/") || kind == Some(FileKind::Image) {
        Some(AttachmentKind::Image)
    } else if is_pptx(filename, mime_type) {
        Some(AttachmentKind::Pptx)
    } else if mime.starts_with("text/")
        || files::TEXT_MIME_ALIASES.contains(&mime.as_str())
        || kind == Some(FileKind::Text)
        || is_docx(filename, mime_type)
    {
        Some(AttachmentKind::Text)
    } else {
        None
    }
}

/// The kind of study material the first bytes declare. Text has no magic number.
pub fn sniff_file_kind(head: &[u8]) -> Option<FileKind> {
    if head.starts_with(b"%PDF-") {
        Some(FileKind::Pdf)
    } else if head.starts_with(b"PK\x03\x04") {
        Some(FileKind::Docx)
    } else {
        files::sniff_image_mime(head).map(|_| FileKind::Image)
    }
}

fn detect_attachment_kind(
    filename: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<AttachmentKind, TutorError> {
    let sniffed = sniff_file_kind(bytes);
    if sniffed == Some(FileKind::Pdf) {
        return Ok(AttachmentKind::Pdf);
    }
    if let Some(kind) = classify_attachment(filename, mime_type) {
        return Ok(kind);
    }

    // Fallback: sniff clean UTF-8 without NUL bytes for generic octet-stream text files.
    if !bytes.contains(&0u8) && std::str::from_utf8(bytes).is_ok() {
        return Ok(AttachmentKind::Text);
    }
    // A photo that lost its name and type on the way here.
    if sniffed == Some(FileKind::Image) {
        return Ok(AttachmentKind::Image);
    }

    Err(TutorError::InvalidInput(format!(
        "unsupported attachment type for '{filename}' (mime='{mime_type}')"
    )))
}

fn truncate_utf8_with_notice(input: &str, max_bytes: usize) -> String {
    let kept = truncate_utf8(input, max_bytes);
    if kept.len() == input.len() {
        return input.to_string();
    }
    format!("{kept}\n\n[truncated at {} bytes]", kept.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    fn adler32(data: &[u8]) -> u32 {
        let mut a: u32 = 1;
        let mut b: u32 = 0;
        for &byte in data {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(chunk_type);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }

    /// Build a valid 2x2 RGBA PNG with uncompressed zlib/DEFLATE block (zero external deps).
    fn make_valid_png_2x2() -> Vec<u8> {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

        let mut ihdr = Vec::with_capacity(13);
        ihdr.extend_from_slice(&2u32.to_be_bytes()); // width
        ihdr.extend_from_slice(&2u32.to_be_bytes()); // height
        ihdr.push(8); // bit depth
        ihdr.push(6); // RGBA
        ihdr.push(0); // compression
        ihdr.push(0); // filter
        ihdr.push(0); // interlace
        push_png_chunk(&mut png, b"IHDR", &ihdr);

        // 2 scanlines: filter=0 + 2 RGBA pixels each = 18 bytes raw.
        let raw: Vec<u8> = vec![
            0, 21, 37, 31, 255, 247, 209, 108, 128, // row 0 (forest + translucent gold)
            0, 245, 241, 232, 255, 107, 79, 55, 255, // row 1 (paper + wood)
        ];
        let mut zlib = Vec::new();
        zlib.push(0x78);
        zlib.push(0x01);
        zlib.push(0x01); // final stored block
        let len = raw.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw);
        zlib.extend_from_slice(&adler32(&raw).to_be_bytes());
        push_png_chunk(&mut png, b"IDAT", &zlib);

        push_png_chunk(&mut png, b"IEND", &[]);
        png
    }

    /// Build a minimal standards-compliant 1-page PDF containing `text`.
    fn make_minimal_pdf(text: &str) -> Vec<u8> {
        let escaped = text
            .replace('\\', "\\\\")
            .replace('(', "\\(")
            .replace(')', "\\)");
        let stream_body = format!("BT /F1 18 Tf 72 720 Td ({escaped}) Tj ET\n");

        let objects = [
            "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".to_string(),
            "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".to_string(),
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n".to_string(),
            format!(
                "4 0 obj\n<< /Length {} >>\nstream\n{}endstream\nendobj\n",
                stream_body.len(),
                stream_body
            ),
            "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".to_string(),
        ];

        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for obj in &objects {
            offsets.push(pdf.len());
            pdf.extend_from_slice(obj.as_bytes());
        }

        let xref_offset = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
        pdf.extend_from_slice(b"0000000000 65535 f \n");
        for off in offsets.iter().skip(1) {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                objects.len() + 1,
                xref_offset
            )
            .as_bytes(),
        );
        pdf
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn scanned_pdf_pages_are_ocrd_one_by_one_with_line_boxes() {
        let pdf = include_bytes!("../tests/fixtures/scanned_two_pages.pdf");
        let out = extract_pdf(pdf, 10, 6).expect("PDFKit + Vision");
        assert_eq!(out.page_count, 2);
        assert_eq!(out.pages.len(), 2);
        assert!(out.pages.iter().all(|p| p.ocr && p.lines.len() >= 2), "{:?}", out.pages);
        assert!(out.pages[0].text.contains("Photosynthesis"), "{}", out.pages[0].text);
        assert!(out.pages[1].text.contains("Mitochondria"), "{}", out.pages[1].text);
        assert_eq!(out.rendered_pages_b64.len(), 2);
        assert!(out.text.contains("--- Page 2 ---"));

        // The OCR page budget is honored: page 2 is left unread, not silently dropped.
        let capped = extract_pdf(pdf, 10, 1).expect("capped");
        assert_eq!(capped.pages.len(), 2);
        assert!(capped.pages[0].ocr && !capped.pages[1].ocr && capped.pages[1].lines.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn photo_ocr_returns_top_left_line_boxes_in_reading_order() {
        let lines = ocr_image_lines(include_bytes!("../tests/fixtures/two_lines.png")).expect("Vision");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].text.contains("Photosynthesis") && lines[1].text.contains("chemical"));
        assert!(lines[0].y < lines[1].y, "top-left origin: first line sits above the second");
        assert!(lines.iter().all(|l| l.width > 0.2 && l.x + l.width <= 1.01 && l.y + l.height <= 1.01));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn speech_synthesis_rejects_blank_text_and_unknown_language() {
        assert!(!speak("   ", None, 0.0));
        assert!(!speak("hello", Some("xx-ZZ"), 0.0));
        assert!(voice_count("en") > 0);
        stop_speaking();
    }

    #[test]
    fn dictation_refuses_in_an_unbundled_process_without_touching_permissions() {
        assert!(!dictation_start(Some("en-US")));
        assert!(!matches!(dictation_poll().state.as_str(), "starting" | "listening"));
        dictation_stop();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_imageio_png_normalizes_to_valid_jpeg() {
        let png = make_valid_png_2x2();
        let processed = process_attachment("diagram.png", "image/png", &png)
            .expect("macOS ImageIO should normalize PNG to JPEG");

        assert_eq!(processed.kind, AttachmentKind::Image);
        assert_eq!(processed.mime_type, "image/jpeg");
        assert_eq!(processed.image_data_uris.len(), 1);
        assert!(processed.image_data_uris[0].starts_with("data:image/jpeg;base64,"));

        let jpeg = processed
            .normalized_bytes
            .as_ref()
            .expect("normalized JPEG bytes present");
        assert!(jpeg.len() > 16);
        assert_eq!(&jpeg[..3], &[0xFF, 0xD8, 0xFF], "valid JPEG SOI + marker");
        assert_eq!(
            &jpeg[jpeg.len() - 2..],
            &[0xFF, 0xD9],
            "valid JPEG EOI marker"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_pdfkit_extracts_single_page_pdf_text() {
        let page = render_pdf_page(&make_minimal_pdf("Page image"), 1).expect("renders");
        assert!(page.starts_with(&[0xFF, 0xD8, 0xFF]) && render_pdf_page(&page, 1).is_err());
        let phrase = "Didactum offline quantum wave mechanics chapter one notes for active study";
        let pdf = make_minimal_pdf(phrase);
        let processed = process_attachment("lecture.pdf", "application/pdf", &pdf)
            .expect("macOS PDFKit should extract minimal 1-page PDF");

        assert_eq!(processed.kind, AttachmentKind::Pdf);
        assert_eq!(processed.page_count, Some(1));
        let extracted = processed
            .extracted_text
            .as_deref()
            .expect("extracted PDF text present");
        assert!(
            extracted.contains("Didactum") && extracted.contains("quantum wave mechanics"),
            "unexpected PDF text: {extracted:?}"
        );
        // Native text has >= 40 chars so OCR rasterization is skipped.
        assert!(processed.image_data_uris.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_pdfkit_sparse_page_triggers_rasterization_for_vlm() {
        // Short text (< 40 chars) triggers 150 DPI rasterization + Vision OCR + JPEG data URI.
        let pdf = make_minimal_pdf("Short");
        let processed = process_attachment("scan.pdf", "application/pdf", &pdf)
            .expect("macOS PDFKit + Vision path should succeed");

        assert_eq!(processed.page_count, Some(1));
        assert_eq!(processed.image_data_uris.len(), 1);
        assert!(processed.image_data_uris[0].starts_with("data:image/jpeg;base64,"));
        let b64 = processed.image_data_uris[0]
            .strip_prefix("data:image/jpeg;base64,")
            .unwrap();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .expect("valid base64");
        assert_eq!(&decoded[..3], &[0xFF, 0xD8, 0xFF]);
    }

    /// A real 16x16 HEIC written by macOS `sips`, the format an iPhone AirDrops.
    const TINY_HEIC: &[u8] = include_bytes!("../tests/fixtures/tiny.heic");

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_imageio_heic_normalizes_to_valid_jpeg() {
        for name in ["IMG_0001.HEIC", "scan.heif"] {
            let processed = process_attachment(name, "", TINY_HEIC).expect("HEIC decodes");
            assert_eq!(processed.kind, AttachmentKind::Image);
            assert_eq!(processed.mime_type, "image/jpeg");
            let jpeg = processed.normalized_bytes.expect("JPEG bytes");
            assert_eq!(&jpeg[..3], &[0xFF, 0xD8, 0xFF], "{name}: JPEG SOI");
        }
    }

    #[test]
    fn heic_is_classified_as_an_image_on_every_platform() {
        assert_eq!(&TINY_HEIC[4..12], b"ftypheic");
        assert_eq!(
            detect_attachment_kind("IMG_0001.HEIC", "", TINY_HEIC).unwrap(),
            AttachmentKind::Image
        );
    }

    #[test]
    fn a_text_file_is_named_by_its_extension_not_by_the_sender() {
        let out = process_attachment("main.ts", "video/mp2t", b"let x = 1;").unwrap();
        assert_eq!((out.kind, out.mime_type.as_str()), (AttachmentKind::Text, "text/plain"));
    }

    #[test]
    fn docx_attachments_become_text_with_the_word_mime_type() {
        let doc = crate::docx::fixtures::docx(true);
        let processed = process_attachment("Notes.DOCX", "", &doc).expect("docx attachment");
        assert_eq!(processed.kind, AttachmentKind::Text);
        assert_eq!(processed.mime_type, DOCX_MIME);
        let text = processed.extracted_text.expect("docx text");
        assert!(text.contains("Photosynthesis") && text.contains("Input\tOutput"), "{text}");
        assert!(process_attachment("broken.docx", DOCX_MIME, b"PK\x03\x04junk").is_err());
    }

    #[test]
    fn pptx_attachments_preserve_slide_pages_and_notes() {
        let deck = crate::pptx::fixtures::pptx(true);
        let (processed, pages) =
            process_attachment_pages("Lecture.PPTX", "", &deck).expect("pptx attachment");
        assert_eq!(processed.kind, AttachmentKind::Pptx);
        assert_eq!(processed.mime_type, PPTX_MIME);
        assert_eq!(processed.page_count, Some(3));
        assert_eq!(pages.len(), 3);
        assert!(pages[0].contains("ATP Synthesis") && pages[0].contains("net 2 ATP in glycolysis"));
        let text = processed.extracted_text.expect("pptx text");
        assert!(text.contains("--- Page 1 ---") && text.contains("--- Page 3 ---"), "{text}");
        assert!(process_attachment("broken.pptx", PPTX_MIME, b"PK\x03\x04junk").is_err());
    }

    #[test]
    fn text_and_code_attachments_decode_cleanly() {
        let md = b"# Euler's Identity\n\n$e^{i\\pi} + 1 = 0$\n";
        let processed =
            process_attachment("notes.md", "text/markdown", md).expect("markdown attachment");
        assert_eq!(processed.kind, AttachmentKind::Text);
        assert_eq!(processed.page_count, None);
        assert!(processed.image_data_uris.is_empty());
        assert_eq!(
            processed.extracted_text.as_deref(),
            Some("# Euler's Identity\n\n$e^{i\\pi} + 1 = 0$\n")
        );
        assert_eq!(processed.sha256.len(), 64);
    }

    #[test]
    fn magic_bytes_name_study_material_and_nothing_else() {
        assert_eq!(sniff_file_kind(b"%PDF-1.7\n"), Some(FileKind::Pdf));
        assert_eq!(sniff_file_kind(b"PK\x03\x04\x14\x00"), Some(FileKind::Docx));
        assert_eq!(sniff_file_kind(b"\x89PNG\r\n\x1a\n...."), Some(FileKind::Image));
        assert_eq!(sniff_file_kind(&[0xFF, 0xD8, 0xFF, 0xE0]), Some(FileKind::Image));
        assert_eq!(sniff_file_kind(b"\0\0\0\x18ftypheic\0\0\0\0"), Some(FileKind::Image));
        assert_eq!(sniff_file_kind(b"\0\0\0\x18ftypisom\0\0\0\0"), None, "an mp4 is not a photo");
        assert_eq!(sniff_file_kind(b"hello"), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ocr_warmup_makes_first_real_recognition_fast() {
        let warm_start = std::time::Instant::now();
        warm_up_ocr().expect("Vision warm-up succeeds");
        let warm_elapsed = warm_start.elapsed();

        let real_start = std::time::Instant::now();
        let text = ocr_image_text(include_bytes!("../tests/fixtures/two_lines.png"))
            .expect("Vision OCR succeeds after warm-up");
        let real_elapsed = real_start.elapsed();

        eprintln!(
            "ocr_warmup_ms={} first_real_ocr_ms={} text={text:?}",
            warm_elapsed.as_millis(),
            real_elapsed.as_millis()
        );
        assert!(!text.trim().is_empty(), "expected recognized text");
        assert!(
            real_elapsed < std::time::Duration::from_secs(2),
            "first real recognition after warm-up took {} ms (>= 2000 ms)",
            real_elapsed.as_millis()
        );
    }
}
