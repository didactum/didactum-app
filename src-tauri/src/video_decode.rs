//! Hardware-accelerated H.264 Annex-B decoding (`VideoToolbox` on macOS, no-op stub elsewhere)
//! plus a pure-Rust Annex-B NAL unit splitter helper.

#[cfg(target_os = "macos")]
use std::ffi::c_void;
#[cfg(target_os = "macos")]
use std::panic::{catch_unwind, AssertUnwindSafe};

pub const NAL_TYPE_NON_IDR: u8 = 1;
pub const NAL_TYPE_IDR: u8 = 5;
pub const NAL_TYPE_SEI: u8 = 6;
pub const NAL_TYPE_SPS: u8 = 7;
pub const NAL_TYPE_PPS: u8 = 8;
pub const NAL_TYPE_AUD: u8 = 9;

/// Hard frame-rate cap on decoded JPEG emission so CPU stays <3%.
pub const MAX_DECODE_FPS: f64 = 15.0;
/// Default JPEG quality for hardware-decoded frames handed to the Cast pipeline.
pub const DEFAULT_JPEG_QUALITY: f32 = 0.80;

/// A single H.264 NAL unit sliced out of an Annex-B byte stream (without its start code).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NalUnit<'a> {
    pub nal_type: u8,
    pub data: &'a [u8],
}

fn find_annexb_start_code(data: &[u8], from: usize) -> Option<(usize, usize)> {
    if data.len() < 3 || from >= data.len() {
        return None;
    }
    let mut i = from;
    while i + 2 < data.len() {
        if data[i] == 0x00 && data[i + 1] == 0x00 {
            if i + 3 < data.len() && data[i + 2] == 0x00 && data[i + 3] == 0x01 {
                return Some((i, 4));
            }
            if data[i + 2] == 0x01 {
                return Some((i, 3));
            }
        }
        i += 1;
    }
    None
}

/// Splits an H.264 Annex-B byte stream (`00 00 01` or `00 00 00 01` start codes) into individual
/// [`NalUnit`] slices, ignoring leading bytes before the first start code and empty units.
pub fn split_annexb_nals(data: &[u8]) -> Vec<NalUnit<'_>> {
    let mut units = Vec::new();
    let Some((first_pos, first_prefix)) = find_annexb_start_code(data, 0) else {
        return units;
    };
    let mut pos = first_pos + first_prefix;

    while pos < data.len() {
        let (end, next_pos) = match find_annexb_start_code(data, pos) {
            Some((next_start, next_prefix)) => (next_start, Some(next_start + next_prefix)),
            None => (data.len(), None),
        };
        let slice = &data[pos..end];
        if !slice.is_empty() {
            units.push(NalUnit {
                nal_type: slice[0] & 0x1F,
                data: slice,
            });
        }
        match next_pos {
            Some(np) => pos = np,
            None => break,
        }
    }
    units
}

/// Converts video slice NALUs (types 1 and 5) in an Annex-B buffer to 4-byte big-endian
/// AVCC length-prefixed format.
pub fn annexb_slices_to_avcc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for nal in split_annexb_nals(data) {
        if matches!(nal.nal_type, NAL_TYPE_NON_IDR | NAL_TYPE_IDR) {
            if let Ok(len_u32) = u32::try_from(nal.data.len()) {
                out.extend_from_slice(&len_u32.to_be_bytes());
                out.extend_from_slice(nal.data);
            }
        }
    }
    out
}

pub type DecodedFrameCallback = Box<dyn FnMut(Vec<u8>, u32, u32) + Send + 'static>;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod ffi {
    use std::ffi::c_void;

    pub type DidactumJpegFrameCallback =
        extern "C" fn(ctx: *mut c_void, jpeg: *const u8, len: usize, width: u32, height: u32);

    extern "C" {
        pub fn didactum_h264_decoder_create(
            cb: DidactumJpegFrameCallback,
            ctx: *mut c_void,
            max_fps: f64,
            jpeg_quality: f32,
        ) -> *mut c_void;

        pub fn didactum_h264_decoder_push_annexb(
            decoder_ptr: *mut c_void,
            data: *const u8,
            len: usize,
        ) -> i32;

        pub fn didactum_h264_decoder_flush_pending(decoder_ptr: *mut c_void);

        pub fn didactum_h264_decoder_destroy(decoder_ptr: *mut c_void);
    }
}

#[cfg(target_os = "macos")]
struct CallbackSlot {
    cb: DecodedFrameCallback,
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
extern "C" fn jpeg_frame_trampoline(
    ctx: *mut c_void,
    jpeg: *const u8,
    len: usize,
    width: u32,
    height: u32,
) {
    if ctx.is_null() || jpeg.is_null() || len == 0 {
        return;
    }
    // SAFETY: `ctx` is a live `Box<CallbackSlot>` owned by `H264Decoder`, and
    // `didactum_h264_decoder_push_annexb` invokes this callback synchronously before
    // returning (and before `Drop` frees `ctx`). `jpeg` is valid for `len` bytes during the call.
    let slot = unsafe { &mut *(ctx as *mut CallbackSlot) };
    let bytes = unsafe { std::slice::from_raw_parts(jpeg, len) }.to_vec();
    let _ = catch_unwind(AssertUnwindSafe(|| {
        (slot.cb)(bytes, width, height);
    }));
}

/// Safe hardware-accelerated H.264 Annex-B decoder.
///
/// On macOS, wraps Apple `VideoToolbox` (`VTDecompressionSession`) + `CoreImage`/`ImageIO`
/// JPEG conversion throttled to `<= 15 fps`. On non-macOS platforms, compiles cleanly as a no-op.
pub struct H264Decoder {
    #[cfg(target_os = "macos")]
    native: *mut c_void,
    #[cfg(target_os = "macos")]
    cb_ctx: *mut CallbackSlot,
    #[cfg(not(target_os = "macos"))]
    _cb: DecodedFrameCallback,
}

// SAFETY: `H264Decoder` owns both `native` and `cb_ctx` exclusively (`&mut self` for decode),
// decodes synchronously on the calling thread, and requires `Send` on the callback closure.
#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
unsafe impl Send for H264Decoder {}

impl H264Decoder {
    /// Creates a new hardware H.264 decoder with default throttling (`15 fps`, JPEG quality `0.80`).
    pub fn new<F>(on_frame: F) -> Result<Self, String>
    where
        F: FnMut(Vec<u8>, u32, u32) + Send + 'static,
    {
        Self::with_options(MAX_DECODE_FPS, DEFAULT_JPEG_QUALITY, on_frame)
    }

    /// Creates a new hardware H.264 decoder with custom frame-rate cap (clamped to `<= 15 fps`)
    /// and JPEG quality (`0.05..=1.0`).
    pub fn with_options<F>(max_fps: f64, jpeg_quality: f32, on_frame: F) -> Result<Self, String>
    where
        F: FnMut(Vec<u8>, u32, u32) + Send + 'static,
    {
        let clamped_fps = if max_fps.is_finite() && max_fps > 0.0 {
            max_fps.min(MAX_DECODE_FPS)
        } else {
            MAX_DECODE_FPS
        };
        let clamped_quality = if jpeg_quality.is_finite() && (0.05..=1.0).contains(&jpeg_quality) {
            jpeg_quality
        } else {
            DEFAULT_JPEG_QUALITY
        };

        #[cfg(target_os = "macos")]
        {
            let boxed = Box::new(CallbackSlot {
                cb: Box::new(on_frame),
            });
            let cb_ctx = Box::into_raw(boxed);
            // SAFETY: `cb_ctx` stays valid until `Drop` destroys `native` first.
            #[allow(unsafe_code)]
            let native = unsafe {
                ffi::didactum_h264_decoder_create(
                    jpeg_frame_trampoline,
                    cb_ctx as *mut c_void,
                    clamped_fps,
                    clamped_quality,
                )
            };
            if native.is_null() {
                // SAFETY: `cb_ctx` was never retained on failure; reclaim immediately.
                #[allow(unsafe_code)]
                unsafe {
                    drop(Box::from_raw(cb_ctx));
                }
                return Err("failed to allocate native macOS H.264 decoder".to_string());
            }
            Ok(Self { native, cb_ctx })
        }

        #[cfg(not(target_os = "macos"))]
        {
            let _ = (clamped_fps, clamped_quality);
            Ok(Self {
                _cb: Box::new(on_frame),
            })
        }
    }

    /// Feeds an Annex-B H.264 buffer (containing SPS/PPS and/or slice NALUs) into the decoder.
    pub fn push_annexb(&mut self, data: &[u8]) -> Result<(), String> {
        if data.is_empty() {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: `self.native` is a live opaque decoder created by `didactum_h264_decoder_create`,
            // and `data` is a valid byte slice of length `data.len()`.
            #[allow(unsafe_code)]
            let status = unsafe {
                ffi::didactum_h264_decoder_push_annexb(self.native, data.as_ptr(), data.len())
            };
            if status == 0 {
                Ok(())
            } else {
                Err(format!("VideoToolbox decode error (OSStatus {status})"))
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = data;
            Ok(())
        }
    }

    /// Emits any trailing throttled frame once the 15 fps pacing window has elapsed.
    pub fn flush_pending(&mut self) {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: `self.native` is valid for the lifetime of `self`, and `&mut self`
            // guarantees exclusive single-threaded access during the flush callback.
            #[allow(unsafe_code)]
            unsafe {
                ffi::didactum_h264_decoder_flush_pending(self.native);
            }
        }
    }
}

/// Offloads synchronous VideoToolbox + CoreImage + JPEG decoding onto a dedicated OS thread
/// with an automatic 70ms trailing-edge flush tick so Tokio async worker threads are never
/// blocked and resting iOS 60 Hz burst frames are always emitted.
pub struct DedicatedH264Decoder {
    tx: Option<std::sync::mpsc::SyncSender<Vec<u8>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl DedicatedH264Decoder {
    pub fn spawn<F>(label: &'static str, on_frame: F) -> Result<Self, String>
    where
        F: FnMut(Vec<u8>, u32, u32) + Send + 'static,
    {
        let mut decoder = H264Decoder::new(on_frame)?;
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
        let worker = std::thread::Builder::new()
            .name(format!("didactum-{label}-decode"))
            .spawn(move || {
                let mut err_count: u64 = 0;
                loop {
                    match rx.recv_timeout(std::time::Duration::from_millis(70)) {
                        Ok(annexb) => {
                            if let Err(err) = decoder.push_annexb(&annexb) {
                                err_count = err_count.saturating_add(1);
                                if err_count == 1 || err_count.is_multiple_of(20) {
                                    tracing::warn!(
                                        decoder = label,
                                        errors = err_count,
                                        error = %err,
                                        "H.264 frame decode error"
                                    );
                                }
                            }
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                            decoder.flush_pending();
                        }
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                            decoder.flush_pending();
                            break;
                        }
                    }
                }
            })
            .map_err(|e| format!("failed to spawn H.264 decode thread: {e}"))?;

        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
        })
    }

    pub fn push_annexb(&self, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        if let Some(tx) = self.tx.as_ref() {
            // Bounded send: blocks only if 64 frames (~4s at 15fps) are queued; never drops
            // reference P-frames silently under normal load.
            let _ = tx.send(data);
        }
    }

    pub fn try_push_annexb(&self, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        if let Some(tx) = self.tx.as_ref() {
            if tx.try_send(data).is_err() {
                tracing::debug!("H.264 decode queue full; dropped frame");
            }
        }
    }
}

impl Drop for DedicatedH264Decoder {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for H264Decoder {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            // SAFETY: Destroy the native VideoToolbox session first so no further callbacks can
            // fire, then reclaim the boxed `CallbackSlot`.
            #[allow(unsafe_code)]
            unsafe {
                if !self.native.is_null() {
                    ffi::didactum_h264_decoder_destroy(self.native);
                    self.native = std::ptr::null_mut();
                }
                if !self.cb_ctx.is_null() {
                    drop(Box::from_raw(self.cb_ctx));
                    self.cb_ctx = std::ptr::null_mut();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn split_annexb_nals_handles_3_and_4_byte_start_codes_and_types() {
        let mut stream = Vec::new();
        // Leading noise before first start code should be ignored.
        stream.extend_from_slice(&[0xAA, 0xBB]);
        // 4-byte start code + SPS (type 7)
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E]);
        // 3-byte start code + PPS (type 8)
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0x68, 0xCE, 0x38, 0x80]);
        // 4-byte start code + SEI (type 6)
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x06, 0x05, 0x01, 0xFF]);
        // 3-byte start code + IDR slice (type 5)
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21]);
        // 4-byte start code + non-IDR slice (type 1)
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x22]);

        let nals = split_annexb_nals(&stream);
        assert_eq!(nals.len(), 5);
        assert_eq!(nals[0].nal_type, NAL_TYPE_SPS);
        assert_eq!(nals[0].data, &[0x67, 0x42, 0x00, 0x1E]);
        assert_eq!(nals[1].nal_type, NAL_TYPE_PPS);
        assert_eq!(nals[1].data, &[0x68, 0xCE, 0x38, 0x80]);
        assert_eq!(nals[2].nal_type, NAL_TYPE_SEI);
        assert_eq!(nals[2].data, &[0x06, 0x05, 0x01, 0xFF]);
        assert_eq!(nals[3].nal_type, NAL_TYPE_IDR);
        assert_eq!(nals[3].data, &[0x65, 0x88, 0x84, 0x21]);
        assert_eq!(nals[4].nal_type, NAL_TYPE_NON_IDR);
        assert_eq!(nals[4].data, &[0x41, 0x9A, 0x22]);

        // Trailing 0x00 bytes inside CABAC slices must never be stripped.
        let trailing_zero_slice = [
            0x00, 0x00, 0x00, 0x01, 0x41, 0x9A, 0x00,
            0x00, 0x00, 0x00, 0x01, 0x41, 0x77, 0x00,
        ];
        let zero_nals = split_annexb_nals(&trailing_zero_slice);
        assert_eq!(zero_nals.len(), 2);
        assert_eq!(zero_nals[0].data, &[0x41, 0x9A, 0x00]);
        assert_eq!(zero_nals[1].data, &[0x41, 0x77, 0x00]);

        assert!(split_annexb_nals(&[]).is_empty());
        assert!(split_annexb_nals(&[0x01, 0x02, 0x03]).is_empty());
    }

    #[test]
    fn annexb_slices_to_avcc_prefixes_only_video_slices_with_big_endian_lengths() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x1E]); // SPS (skip)
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0x68, 0xCE, 0x38]); // PPS (skip)
        stream.extend_from_slice(&[0x00, 0x00, 0x00, 0x01, 0x65, 0xAA, 0xBB, 0xCC]); // IDR (4 bytes)
        stream.extend_from_slice(&[0x00, 0x00, 0x01, 0x41, 0x11, 0x22]); // non-IDR (3 bytes)

        let avcc = annexb_slices_to_avcc(&stream);
        assert_eq!(
            avcc,
            vec![
                0x00, 0x00, 0x00, 0x04, 0x65, 0xAA, 0xBB, 0xCC,
                0x00, 0x00, 0x00, 0x03, 0x41, 0x11, 0x22,
            ]
        );
    }

    #[test]
    fn h264_decoder_constructs_handles_empty_and_parameter_sets_and_drops_cleanly() {
        let frames = Arc::new(Mutex::new(Vec::new()));
        let frames_cb = Arc::clone(&frames);
        let mut decoder = H264Decoder::new(move |jpeg, w, h| {
            frames_cb.lock().unwrap().push((jpeg, w, h));
        })
        .expect("H264Decoder::new");

        // Empty and non-Annex-B buffers are harmless no-ops.
        decoder.push_annexb(&[]).expect("empty push");
        decoder.push_annexb(&[0xDE, 0xAD, 0xBE, 0xEF]).expect("non-annexb push");

        // Standard Constrained Baseline 16x16 SPS + PPS + I_PCM IDR slice (valid H.264 Annex-B).
        // Feeding SPS + PPS initializes the VideoToolbox decompression session cleanly.
        let sps_pps: &[u8] = &[
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x0A, 0xD9, 0x0F, 0x88, 0x40,
            0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x38, 0x80,
        ];
        decoder.push_annexb(sps_pps).expect("SPS+PPS push");
        drop(decoder);
    }
}
