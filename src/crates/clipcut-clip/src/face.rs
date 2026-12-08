//! Face detection YuNet + POV tracker — port 1:1 dari Klipku `reframe.rs`.
//!
//! - Model: `face_detection_yunet_2023mar.onnx`, input 320x320, BGR float32.
//! - Threshold skor 0.5, ambil wajah dengan skor tertinggi.
//! - `POVTracker` pakai Exponential Moving Average, alpha 0.05 default.
//!
//! Bedanya dengan Klipku: fungsi ini HANYA mengembalikan `crop_x` per frame.
//! Di fork ClipCut, daftar `(t, crop_x)` itu disimpan jadi keyframe di timeline,
//! bukan di-render langsung jadi MP4 seperti Klipku.

use std::path::{Path, PathBuf};

use clipcut_media::FrameSource;
use serde::{Deserialize, Serialize};
use tract_onnx::prelude::*;

/// A runnable YuNet model, named because the plan type is long.
type FaceModel = SimplePlan<TypedFact, Box<dyn TypedOp>, Graph<TypedFact, Box<dyn TypedOp>>>;

pub struct FaceDetector {
    model: FaceModel,
    input_width: u32,
    input_height: u32,
}

impl FaceDetector {
    pub fn new(model_path: &Path) -> Result<Self, String> {
        let w = 320;
        let h = 320;

        let model = tract_onnx::onnx()
            .model_for_path(model_path)
            .map_err(|e| format!("Failed to load ONNX model: {}", e))?
            .with_input_fact(0, f32::fact([1, 3, h, w]).into())
            .map_err(|e| format!("Failed to set input fact: {}", e))?
            .into_optimized()
            .map_err(|e| format!("Failed to optimize model: {}", e))?
            .into_runnable()
            .map_err(|e| format!("Failed to compile model: {}", e))?;

        Ok(Self {
            model,
            input_width: w as u32,
            input_height: h as u32,
        })
    }

    /// Deteksi wajah paling menonjol. Return bounding box (x, y, w, h)
    /// dalam koordinat frame asli, atau None kalau tidak ada wajah.
    pub fn detect_face(
        &self,
        rgb_frame: &[u8],
        frame_w: u32,
        frame_h: u32,
    ) -> Option<(f32, f32, f32, f32)> {
        self.detect_faces(rgb_frame, frame_w, frame_h)
            .into_iter()
            .max_by(|a, b| a.score.total_cmp(&b.score))
            .map(|face| (face.x, face.y, face.w, face.h))
    }

    /// Every face above the score threshold, best first, with
    /// near-duplicate boxes (the same face reported twice) removed.
    /// Coordinates are frame pixels. The two-person split layout and
    /// the Auto analysis need all faces, not just the best one.
    pub fn detect_faces(&self, rgb_frame: &[u8], frame_w: u32, frame_h: u32) -> Vec<FaceBox> {
        let input_tensor = self.prepare_input(rgb_frame, frame_w, frame_h);

        let outputs = match self.model.run(tvec!(input_tensor.into())) {
            Ok(out) => out,
            Err(_) => return Vec::new(),
        };
        if outputs.is_empty() {
            return Vec::new();
        }

        let output_tensor = &outputs[0];
        let shape = output_tensor.shape();
        let data = match output_tensor.to_array_view::<f32>() {
            Ok(arr) => arr,
            Err(_) => return Vec::new(),
        };

        let mut faces: Vec<FaceBox> = Vec::new();
        let threshold = 0.5f32;

        // YuNet output [1, N, 15] atau [N, 15]: x, y, w, h, ..., score di index 14
        if shape.len() == 3 && shape[0] == 1 && shape[2] >= 15 {
            for i in 0..shape[1] {
                let (x, y, w, h, score) = (
                    data[[0, i, 0]],
                    data[[0, i, 1]],
                    data[[0, i, 2]],
                    data[[0, i, 3]],
                    data[[0, i, 14]],
                );
                if score > threshold {
                    faces.push(FaceBox {
                        x: (x / self.input_width as f32) * frame_w as f32,
                        y: (y / self.input_height as f32) * frame_h as f32,
                        w: (w / self.input_width as f32) * frame_w as f32,
                        h: (h / self.input_height as f32) * frame_h as f32,
                        score,
                    });
                }
            }
        } else if shape.len() == 2 && shape[1] >= 15 {
            for i in 0..shape[0] {
                let (x, y, w, h, score) = (
                    data[[i, 0]],
                    data[[i, 1]],
                    data[[i, 2]],
                    data[[i, 3]],
                    data[[i, 14]],
                );
                if score > threshold {
                    faces.push(FaceBox {
                        x: (x / self.input_width as f32) * frame_w as f32,
                        y: (y / self.input_height as f32) * frame_h as f32,
                        w: (w / self.input_width as f32) * frame_w as f32,
                        h: (h / self.input_height as f32) * frame_h as f32,
                        score,
                    });
                }
            }
        }

        dedupe_faces(faces)
    }

    fn prepare_input(&self, rgb_frame: &[u8], src_w: u32, src_h: u32) -> Tensor {
        let dest_w = self.input_width;
        let dest_h = self.input_height;
        let mut tensor_data = vec![0.0f32; (3 * dest_h * dest_w) as usize];

        let scale_x = src_w as f32 / dest_w as f32;
        let scale_y = src_h as f32 / dest_h as f32;

        for dy in 0..dest_h {
            let sy = ((dy as f32 * scale_y) as u32).min(src_h - 1);
            for dx in 0..dest_w {
                let sx = ((dx as f32 * scale_x) as u32).min(src_w - 1);
                let src_idx = ((sy * src_w + sx) * 3) as usize;
                let r = rgb_frame[src_idx] as f32;
                let g = rgb_frame[src_idx + 1] as f32;
                let b = rgb_frame[src_idx + 2] as f32;
                let c_stride = (dest_h * dest_w) as usize;
                let offset = (dy * dest_w + dx) as usize;
                // YuNet ONNX expects BGR float32
                tensor_data[offset] = b;
                tensor_data[c_stride + offset] = g;
                tensor_data[2 * c_stride + offset] = r;
            }
        }

        Tensor::from_shape(&[1, 3, dest_h as usize, dest_w as usize], &tensor_data).unwrap()
    }
}

/// One detected face: bounding box in frame pixels plus the YuNet
/// score (0..=1).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FaceBox {
    /// Left edge, frame pixels.
    pub x: f32,
    /// Top edge, frame pixels.
    pub y: f32,
    /// Width, frame pixels.
    pub w: f32,
    /// Height, frame pixels.
    pub h: f32,
    /// Detection score 0..=1.
    pub score: f32,
}

impl FaceBox {
    /// Centre x in frame pixels.
    pub fn centre_x(&self) -> f32 {
        self.x + self.w / 2.0
    }

    /// Centre y in frame pixels.
    pub fn centre_y(&self) -> f32 {
        self.y + self.h / 2.0
    }

    /// The face's area as a share of the frame's area.
    pub fn area_share(&self, frame_w: u32, frame_h: u32) -> f32 {
        if frame_w == 0 || frame_h == 0 {
            return 0.0;
        }
        (self.w * self.h) / (frame_w as f32 * frame_h as f32)
    }

    fn iou(&self, other: &FaceBox) -> f32 {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        let right = (self.x + self.w).min(other.x + other.w);
        let bottom = (self.y + self.h).min(other.y + other.h);
        if right <= x || bottom <= y {
            return 0.0;
        }
        let overlap = (right - x) * (bottom - y);
        let union = self.w * self.h + other.w * other.h - overlap;
        if union <= 0.0 {
            0.0
        } else {
            overlap / union
        }
    }
}

/// Sort faces best-first and drop near-duplicates (IoU over 0.4 with a
/// better-scoring box): YuNet can report one face several times, and
/// the split layout must not split one person into two.
pub fn dedupe_faces(mut faces: Vec<FaceBox>) -> Vec<FaceBox> {
    faces.retain(|face| face.w > 0.0 && face.h > 0.0 && face.score.is_finite());
    faces.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<FaceBox> = Vec::new();
    for face in faces {
        if kept.iter().all(|other| face.iou(other) <= 0.4) {
            kept.push(face);
        }
    }
    kept
}

/// What the tracker saw at one sampled moment: every face, the cursor
/// when found, and the Auto analysis screen score. Coordinates are
/// source frame pixels (the same space as [`TrackedVideo`]'s frame
/// size), times are source seconds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackSample {
    /// Sample time, source seconds.
    pub t: f32,
    /// All faces above threshold, best first. Empty when face
    /// detection did not run or found none.
    pub faces: Vec<FaceBox>,
    /// Cursor tip `(x, y)` in source pixels, when detected.
    pub cursor: Option<(f32, f32)>,
    /// 0 = talking head, 1 = screen/tutorial (see
    /// [`crate::analysis::screen_score`]).
    pub screen_score: f32,
}

pub struct POVTracker {
    pub current_x: f32,
    /// Smoothing factor 0.0 - 1.0, 0.05 = halus / cinematic.
    pub alpha: f32,
    pub default_x: f32,
    pub target_w: u32,
}

impl POVTracker {
    pub fn new(frame_w: u32, frame_h: u32, alpha: f32) -> Self {
        // Target 9:16 vertical crop width (even number, same rule as
        // `target_crop_size` so the tracker and the fast path agree).
        let (target_w, _) = target_crop_size(frame_w, frame_h);
        let default_x = (frame_w as f32 - target_w as f32) / 2.0;
        Self {
            current_x: default_x,
            alpha,
            default_x,
            target_w,
        }
    }

    /// Update tracker dengan bounding box wajah, return crop X yang sudah dihaluskan.
    pub fn update(&mut self, face_box: Option<(f32, f32, f32, f32)>, frame_w: u32) -> u32 {
        let target_x = if let Some((fx, _, fw, _)) = face_box {
            let face_center = fx + (fw / 2.0);
            let ideal_x = face_center - (self.target_w as f32 / 2.0);
            ideal_x.clamp(0.0, frame_w as f32 - self.target_w as f32)
        } else {
            // Tidak ada wajah: balik pelan ke tengah
            self.default_x
        };

        // Exponential Moving Average
        self.current_x = self.alpha * target_x + (1.0 - self.alpha) * self.current_x;

        let final_x = self.current_x.round() as u32;
        // Pastikan genap buat FFmpeg
        if !final_x.is_multiple_of(2) {
            final_x.saturating_sub(1)
        } else {
            final_x
        }
    }
}

/// Hitung lebar crop 9:16 dari tinggi frame. Contoh 1920x1080 -> 608x1080.
///
/// The width is rounded up to an even number: FFmpeg's crop filter needs
/// even dimensions for most pixel formats. It never exceeds the frame width.
pub fn target_crop_size(frame_w: u32, frame_h: u32) -> (u32, u32) {
    let mut crop_w = (frame_h * 9) / 16;
    if !crop_w.is_multiple_of(2) {
        crop_w += 1;
    }
    let crop_w = crop_w.min(frame_w);
    let crop_w = if crop_w.is_multiple_of(2) {
        crop_w
    } else {
        crop_w.saturating_sub(1)
    };
    (crop_w, frame_h)
}

/// The static center crop for the fast path: the 9:16 crop centered
/// horizontally, rounded down to an even x for FFmpeg.
pub fn center_crop_x(frame_w: u32, frame_h: u32) -> u32 {
    let (crop_w, _) = target_crop_size(frame_w, frame_h);
    let x = frame_w.saturating_sub(crop_w) / 2;
    if x.is_multiple_of(2) {
        x
    } else {
        x.saturating_sub(1)
    }
}

/// One crop keyframe for the ClipCut timeline: at `t` seconds into the
/// segment, the 9:16 crop starts `crop_x` pixels from the left edge of the
/// frame. The crop width and height come from [`target_crop_size`]; the
/// timeline renders the crop later, so this file never holds pixels.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CropKeyframe {
    pub t: f32,
    pub crop_x: u32,
}

/// Default EMA smoothing, from Klipku (`config/models.toml`: `pov_alpha`).
pub const DEFAULT_POV_ALPHA: f32 = 0.05;

/// Detect a face on frame 1 and then every Nth frame (`config/models.toml`:
/// `detect_every_n_frames`).
pub const DETECT_EVERY_N_FRAMES: u32 = 3;

/// Environment variable holding the path of the YuNet model file
/// ([`YUNET_MODEL_FILE`]). The model is not in the repo and is never
/// downloaded by this code; see `config/models.toml` for the upstream URL.
/// When the variable is unset, or the file is missing, tracking uses the
/// static center crop instead of failing the job.
pub const YUNET_MODEL_ENV: &str = "CLIPCUT_YUNET_MODEL";

/// The YuNet model file name.
pub const YUNET_MODEL_FILE: &str = "face_detection_yunet_2023mar.onnx";

/// The URL the YuNet model is downloaded from: the same file Klipku downloads
/// during tool installation (`install_tools`), documented in `config/models.toml`.
pub const YUNET_MODEL_URL: &str = "https://github.com/opencv/opencv_zoo/raw/main/models/face_detection_yunet/face_detection_yunet_2023mar.onnx";

/// What [`track_video`] found: the crop keyframes, and the frame size they
/// were tracked in. The project builder needs the frame size to scale the
/// 9:16 crop to the source, so it travels with the keyframes instead of
/// being probed again.
#[derive(Debug, Clone)]
pub struct TrackedVideo {
    /// One crop keyframe per sampled moment, in time order.
    pub keyframes: Vec<CropKeyframe>,
    /// Per-sample faces/cursor/screen score, in time order, in source
    /// pixels. On the no-decode fast path these carry no faces or
    /// cursor (nothing was looked at), only the sample times.
    pub samples: Vec<TrackSample>,
    /// The decoded frame's width in pixels.
    pub frame_width: u32,
    /// The decoded frame's height in pixels.
    pub frame_height: u32,
}

/// How [`track_video`] should follow faces and the cursor.
#[derive(Debug, Clone, Copy)]
pub struct TrackOptions {
    /// Ask for YuNet POV tracking when a model is available. With no model
    /// file this is a no-op: tracking falls back to the static center crop.
    pub pov: bool,
    /// EMA smoothing for the tracker, 0.05 = smooth / cinematic (Klipku default).
    pub alpha: f32,
    /// Also detect the arrow cursor in each sampled frame (Cursor and
    /// Auto formats). Cursor detection needs decoded frames even when
    /// face tracking is off or has no model.
    pub cursor: bool,
}

impl Default for TrackOptions {
    fn default() -> Self {
        Self {
            pov: false,
            alpha: DEFAULT_POV_ALPHA,
            cursor: false,
        }
    }
}

impl TrackOptions {
    /// The tracking a format needs: face formats track faces, Cursor
    /// and Auto also track the cursor, BlurBg/Landscape need neither
    /// (the whole source is shown, so nothing is decoded).
    pub fn for_format(format: crate::options::FormatMode, alpha: f32) -> TrackOptions {
        use crate::options::FormatMode;
        TrackOptions {
            pov: matches!(
                format,
                FormatMode::Face | FormatMode::Gaming | FormatMode::Square | FormatMode::Auto
            ),
            alpha,
            cursor: matches!(format, FormatMode::Cursor | FormatMode::Auto),
        }
    }

    /// Whether tracking has to decode frames at all.
    pub fn needs_decode(&self) -> bool {
        self.pov || self.cursor
    }
}

/// Resolve the YuNet model path from [`YUNET_MODEL_ENV`], or `None` when the
/// variable is unset or the file is not there. Falls back to the
/// auto-downloaded model in the app data dir (see [`yunet_model_path`]),
/// when one is already on disk.
pub fn resolve_yunet_model() -> Option<PathBuf> {
    resolve_yunet_model_from(std::env::var_os(YUNET_MODEL_ENV).as_deref())
        .or_else(|| yunet_model_path().filter(|path| path.is_file()))
}

/// The YuNet model path to use: the path from Settings first, else the
/// [`YUNET_MODEL_ENV`] environment variable, else the auto-downloaded model
/// in the app data dir. A Settings or environment path only counts when the
/// file is there.
pub fn resolve_yunet_model_with(settings_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = settings_path.filter(|path| path.is_file()) {
        return Some(path.to_owned());
    }
    resolve_yunet_model()
}

/// Same as [`resolve_yunet_model`], but for an explicit value: this is what
/// the tests exercise, so they do not have to touch the process environment.
pub fn resolve_yunet_model_from(value: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path = PathBuf::from(value?);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// The path the auto-downloaded YuNet model lives at: `models/` under the
/// app data dir (`<data>/models/face_detection_yunet_2023mar.onnx`), next to
/// the Whisper models in `<data>/whisper-models/`. The `models/` folder is
/// the one `clipcut-host` already creates for vision models. Returns `None`
/// when the app data dir cannot be located.
pub fn yunet_model_path() -> Option<PathBuf> {
    clipcut_host::AppDirs::locate()
        .ok()
        .map(|dirs| yunet_model_path_in(&dirs.data))
}

/// The auto-downloaded YuNet model path for a given app data dir. Separated
/// from [`yunet_model_path`] so the location can be tested without touching
/// the real app data dir.
fn yunet_model_path_in(data_dir: &Path) -> PathBuf {
    data_dir.join("models").join(YUNET_MODEL_FILE)
}

/// Downloads the YuNet model from [`YUNET_MODEL_URL`] into the app data dir
/// (see [`yunet_model_path`]), like Klipku's `install_tools` step, and
/// returns the downloaded file's path.
///
/// The download is streamed to a temporary file in the same directory and
/// renamed into place only once it completes, so a failed or interrupted
/// download never leaves a partial model behind. Progress is reported
/// through `on_progress` as [`crate::ClipProgress`] events with stage
/// `"download"`.
pub fn download_yunet_model_with(
    on_progress: impl FnMut(crate::ClipProgress),
) -> Result<PathBuf, String> {
    let destination =
        yunet_model_path().ok_or_else(|| "could not locate the app data directory".to_string())?;
    download_yunet_model_to(YUNET_MODEL_URL, &destination, on_progress)
}

/// Downloads the YuNet model from `url` to `destination`, reporting progress
/// through `on_progress`. Separated from [`download_yunet_model_with`] so the
/// streaming and progress logic can be tested with a fake response body
/// instead of the network.
pub fn download_yunet_model_to(
    url: &str,
    destination: &Path,
    mut on_progress: impl FnMut(crate::ClipProgress),
) -> Result<PathBuf, String> {
    let response = ureq::get(url)
        .timeout(std::time::Duration::from_secs(120))
        .call()
        .map_err(|error| format!("YuNet model download failed: {error}"))?;
    let total = response
        .header("Content-Length")
        .and_then(|value| value.parse::<u64>().ok());
    let mut reader = response.into_reader();
    download_yunet_model_from_reader(&mut reader, total, destination, &mut on_progress)?;
    Ok(destination.to_owned())
}

/// Streams the YuNet model from `reader` to `destination` (through a
/// temporary file that is renamed into place on success), reporting progress
/// through `on_progress`. `total_bytes` is the expected size when the server
/// sent a `Content-Length`; without it, progress stays at 0.0 and the
/// message carries the downloaded byte count instead. Returns the number of
/// bytes written.
fn download_yunet_model_from_reader(
    reader: &mut dyn std::io::Read,
    total_bytes: Option<u64>,
    destination: &Path,
    on_progress: &mut dyn FnMut(crate::ClipProgress),
) -> Result<u64, String> {
    if let Some(parent) = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let mut temporary = destination.to_owned();
    temporary.set_extension("onnx.download");
    let mut file = std::fs::File::create(&temporary)
        .map_err(|error| format!("could not write {}: {error}", temporary.display()))?;
    let mut downloaded: u64 = 0;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = std::io::Read::read(reader, &mut buffer)
            .map_err(|error| format!("YuNet model download failed: {error}"))?;
        if read == 0 {
            break;
        }
        std::io::Write::write_all(&mut file, &buffer[..read])
            .map_err(|error| format!("could not write {}: {error}", temporary.display()))?;
        downloaded += read as u64;
        let progress = total_bytes
            .map(|total| (downloaded as f32 / total as f32).clamp(0.0, 1.0))
            .unwrap_or(0.0);
        on_progress(crate::ClipProgress {
            stage: "download",
            progress,
            message: format!("Downloading YuNet model ({downloaded} bytes)"),
        });
    }
    drop(file);
    if downloaded == 0 {
        let _ = std::fs::remove_file(&temporary);
        return Err("YuNet model download failed: the server returned an empty file".to_string());
    }
    std::fs::rename(&temporary, destination)
        .map_err(|error| format!("could not write {}: {error}", destination.display()))?;
    Ok(downloaded)
}

/// Returns the YuNet model path to use: the Settings path, the
/// [`YUNET_MODEL_ENV`] environment variable, or the auto-downloaded model.
/// When none of those points at an existing file, the model is downloaded
/// from [`YUNET_MODEL_URL`] into the app data dir first (see
/// [`download_yunet_model_with`]), like Klipku's `install_tools` step, so
/// face tracking "just works" without the user hunting for the model file.
/// Progress is reported through `on_progress` as [`crate::ClipProgress`]
/// events with stage `"download"`. When the download fails, the failure is
/// logged and `None` is returned, so the caller falls back to the static
/// center crop instead of failing the job.
pub fn ensure_yunet_model_with(
    settings_path: Option<&Path>,
    mut on_progress: impl FnMut(crate::ClipProgress),
) -> Option<PathBuf> {
    if let Some(path) = resolve_yunet_model_with(settings_path) {
        return Some(path);
    }
    match download_yunet_model_with(&mut on_progress) {
        Ok(path) => Some(path),
        Err(message) => {
            eprintln!("clip.auto track: {message}; falling back to a static center crop");
            None
        }
    }
}

/// Load the YuNet detector when POV tracking was requested and a model file
/// is available. Returns `Ok(None)` for the fast path, and `Err` with a
/// plain-language reason when POV was requested but the model cannot be
/// used; the caller falls back to the fast path and logs the reason.
fn load_detector(
    options: &TrackOptions,
    model: Option<PathBuf>,
) -> Result<Option<FaceDetector>, String> {
    if !options.pov {
        return Ok(None);
    }
    let Some(path) = model else {
        return Err(format!(
            "YuNet model not found: set one in Settings > Auto Clip, or set {YUNET_MODEL_ENV} to the path of {YUNET_MODEL_FILE}"
        ));
    };
    FaceDetector::new(&path)
        .map(Some)
        .map_err(|error| format!("failed to load YuNet model {}: {error}", path.display()))
}

/// Track faces through `video` and return the crop keyframes for the ClipCut
/// timeline, one per sampled frame (frame 1, then every 3rd frame).
///
/// Frames are decoded with clipcut-media (FFmpeg); nothing shells out to
/// `ffmpeg` and no frames are rendered here. With a YuNet model (see
/// [`resolve_yunet_model_with`]) the crop follows the highest-scoring face
/// through [`POVTracker`]; without one, or when the model cannot load, the
/// crop stays centered and the fallback is logged instead of failing the job.
pub fn track_video(
    video: &Path,
    options: &TrackOptions,
    settings_model: Option<&Path>,
) -> Result<TrackedVideo, String> {
    track_video_with(video, options, settings_model, |_| {}, || false)
}

/// Seconds between sampled frames while tracking. Half a second is plenty
/// for a crop that only drifts (EMA alpha 0.05); sampling every 3rd frame
/// made a long video look stuck for hours.
pub const SAMPLE_INTERVAL_SECONDS: f32 = 0.5;

/// Widest frame face detection runs on. YuNet only ever sees 320x320, so
/// decoding full-resolution frames just to shrink them was the slow part.
pub const TRACK_MAX_WIDTH: u32 = 640;

/// Wall-clock budget for one tracking pass: twice the segment length,
/// at least four minutes, at most thirty. Past it the job keeps the
/// keyframes it has and centre-crops the rest instead of running all
/// night (Build #22 sat at 77% for 638 minutes).
pub fn tracking_budget(duration: Option<f32>) -> std::time::Duration {
    let seconds = duration
        .filter(|d| d.is_finite() && *d > 0.0)
        .map_or(600.0, |d| (d * 2.0).clamp(240.0, 1800.0));
    std::time::Duration::from_secs_f32(seconds)
}

/// A decoder whose timestamps stop advancing (wedged hardware decode,
/// a stream repeating its last frame) must not loop forever: after
/// this many frames without the position moving, tracking gives up
/// and falls back.
pub const TRACK_STALL_FRAMES: u64 = 3600;

/// [`track_video`] with progress (0.0..=1.0 of the segment) and a cancel
/// check, polled per sampled frame. Cancelling returns `Err("cancelled")`.
///
/// Without a detector (POV off, or no model) nothing is decoded at all:
/// the center-crop keyframes are synthesised from the probed duration.
/// With one, frames decode scaled to [`TRACK_MAX_WIDTH`] and detection
/// runs every [`SAMPLE_INTERVAL_SECONDS`]; crop positions are mapped back
/// to source pixels.
pub fn track_video_with(
    video: &Path,
    options: &TrackOptions,
    settings_model: Option<&Path>,
    mut on_progress: impl FnMut(f32),
    cancelled: impl Fn() -> bool,
) -> Result<TrackedVideo, String> {
    let detector = match load_detector(options, resolve_yunet_model_with(settings_model)) {
        Ok(detector) => detector,
        Err(message) => {
            eprintln!("clip.auto track: {message}; falling back to a static center crop");
            None
        }
    };
    let info = clipcut_media::probe(video).ok();
    let duration = info
        .as_ref()
        .and_then(|info| info.duration)
        .map(|duration| duration.as_f64() as f32)
        .filter(|duration| *duration > 0.0);
    let frame_rate = info
        .as_ref()
        .and_then(|info| info.video.as_ref().map(|stream| stream.frame_rate));

    if detector.is_none() && !options.cursor {
        // Fast path: no decoding, keyframes straight from the probe.
        let stream = info
            .and_then(|info| info.video)
            .ok_or_else(|| format!("{} has no video frames to track", video.display()))?;
        if stream.width == 0 || stream.height == 0 {
            return Err(format!("{} has no video frames to track", video.display()));
        }
        let center_x = center_crop_x(stream.width, stream.height);
        let duration = duration.unwrap_or(0.0);
        let mut keyframes = Vec::new();
        let mut t = 0.0f32;
        loop {
            keyframes.push(CropKeyframe {
                t,
                crop_x: center_x,
            });
            if t >= duration {
                break;
            }
            t = (t + SAMPLE_INTERVAL_SECONDS).min(duration);
        }
        on_progress(1.0);
        let samples = keyframes
            .iter()
            .map(|keyframe| TrackSample {
                t: keyframe.t,
                faces: Vec::new(),
                cursor: None,
                screen_score: 0.0,
            })
            .collect();
        return Ok(TrackedVideo {
            keyframes,
            samples,
            frame_width: stream.width,
            frame_height: stream.height,
        });
    }

    // Source size first, so the decode can be scaled down.
    let (source_w, source_h) = match info.as_ref().and_then(|info| info.video.as_ref()) {
        Some(stream) if stream.width > 0 && stream.height > 0 => (stream.width, stream.height),
        _ => {
            let probe_decoder =
                clipcut_media::Decoder::open(video, &clipcut_media::DecodeOptions::default())
                    .map_err(|error| {
                        format!(
                            "failed to open {} for face tracking: {error}",
                            video.display()
                        )
                    })?;
            (probe_decoder.width(), probe_decoder.height())
        }
    };
    if source_w == 0 || source_h == 0 {
        return Err(format!("{} has no video frames to track", video.display()));
    }
    let (decode_w, decode_h) = if source_w > TRACK_MAX_WIDTH {
        let height = (source_h as u64 * TRACK_MAX_WIDTH as u64 / source_w as u64).max(2) as u32;
        (TRACK_MAX_WIDTH, height & !1)
    } else {
        (source_w, source_h)
    };
    // Software + glance: tracking only samples twice a second, so it
    // needs neither hardware decode (which can wedge and ignore
    // cancel) nor every B-frame decoded at full quality.
    let decode_options = clipcut_media::DecodeOptions::default()
        .scaled_to(decode_w, decode_h)
        .at_a_glance()
        .in_software();
    let mut decoder = clipcut_media::Decoder::open(video, &decode_options).map_err(|error| {
        format!(
            "failed to open {} for face tracking: {error}",
            video.display()
        )
    })?;
    let frame_w = decoder.width();
    let frame_h = decoder.height();
    if frame_w == 0 || frame_h == 0 {
        return Err(format!("{} has no video frames to track", video.display()));
    }
    let mut sampler = KeyframeSampler::new(frame_w, frame_h, options.alpha);
    sampler.sample_interval = SAMPLE_INTERVAL_SECONDS;
    sampler.detect_cursor = options.cursor;
    let mut index: u64 = 0;
    let started = std::time::Instant::now();
    let budget = tracking_budget(duration);
    let mut last_t = f32::NEG_INFINITY;
    let mut frames_without_advance: u64 = 0;
    let mut last_reported = -1.0f32;
    let mut gave_up: Option<&str> = None;
    loop {
        if cancelled() {
            return Err("cancelled".to_string());
        }
        if started.elapsed() > budget {
            gave_up = Some("tracking budget exceeded");
            break;
        }
        let frame = decoder.next_frame().map_err(|error| {
            format!(
                "failed to decode {} for face tracking: {error}",
                video.display()
            )
        })?;
        let Some(frame) = frame else {
            break;
        };
        let t = frame_time(&decoder, frame_rate.as_ref(), index);
        if t > last_t + 0.25 {
            last_t = t;
            frames_without_advance = 0;
        } else {
            frames_without_advance += 1;
            if frames_without_advance > TRACK_STALL_FRAMES {
                gave_up = Some("decoder position stopped advancing");
                break;
            }
        }
        if duration.is_some_and(|duration| t > duration + 2.0) {
            break;
        }
        sampler.push_frame(t, frame.pixels(), detector.as_ref());
        if let Some(duration) = duration {
            // Monotonic and throttled: one UI post per decoded frame
            // floods the UI queue on long segments.
            let fraction = (t / duration).clamp(0.0, 1.0).max(last_reported);
            if fraction - last_reported >= 0.01 {
                last_reported = fraction;
                on_progress(fraction);
            }
        }
        index += 1;
    }
    if let Some(reason) = gave_up {
        eprintln!(
            "clip.auto track: {reason} at {last_t:.1}s after {:?}; keeping tracked keyframes, centre crop for the rest",
            started.elapsed()
        );
    }
    on_progress(1.0);
    let scale = source_w as f32 / frame_w as f32;
    let scale_y = source_h as f32 / frame_h as f32;
    let (mut raw_keyframes, mut raw_samples) = sampler.finish_all();
    if gave_up.is_some() {
        // Centre-crop whatever tracking never reached (or everything,
        // when it gave up before the first sample).
        let end = duration.unwrap_or(last_t.max(0.0));
        let mut t = raw_keyframes
            .last()
            .map_or(0.0, |k| k.t + SAMPLE_INTERVAL_SECONDS);
        if raw_keyframes.is_empty() {
            t = 0.0;
        }
        while t <= end {
            raw_keyframes.push(CropKeyframe {
                t,
                crop_x: center_crop_x(frame_w, frame_h),
            });
            raw_samples.push(TrackSample {
                t,
                faces: Vec::new(),
                cursor: None,
                screen_score: 0.0,
            });
            t += SAMPLE_INTERVAL_SECONDS;
        }
    }
    let keyframes: Vec<CropKeyframe> = raw_keyframes
        .into_iter()
        .map(|keyframe| {
            let crop_x = (keyframe.crop_x as f32 * scale).round() as u32;
            CropKeyframe {
                t: keyframe.t,
                crop_x: crop_x & !1,
            }
        })
        .collect();
    if keyframes.is_empty() {
        return Err(format!("{} has no video frames to track", video.display()));
    }
    // Samples were collected in decoded pixels; the project builder
    // works in source pixels.
    let samples = raw_samples
        .into_iter()
        .map(|sample| TrackSample {
            t: sample.t,
            faces: sample
                .faces
                .into_iter()
                .map(|face| FaceBox {
                    x: face.x * scale,
                    y: face.y * scale_y,
                    w: face.w * scale,
                    h: face.h * scale_y,
                    score: face.score,
                })
                .collect(),
            cursor: sample.cursor.map(|(x, y)| (x * scale, y * scale_y)),
            screen_score: sample.screen_score,
        })
        .collect();
    Ok(TrackedVideo {
        keyframes,
        samples,
        frame_width: source_w,
        frame_height: source_h,
    })
}

/// The time of a decoded frame in seconds: the decoder's own position when
/// the container gives one, else the frame index at the probed frame rate,
/// else 30 fps so keyframes still land in frame order.
fn frame_time(
    decoder: &clipcut_media::Decoder,
    frame_rate: Option<&clipcut_core::time::FrameRate>,
    index: u64,
) -> f32 {
    if let Some(position) = decoder.position() {
        return position.as_f64() as f32;
    }
    if let Some(rate) = frame_rate {
        let index = i64::try_from(index).unwrap_or(i64::MAX);
        return rate.time_of_frame(index).as_f64() as f32;
    }
    index as f32 / 30.0
}

/// Drop the alpha channel from RGBA frame pixels so [`FaceDetector`] gets
/// the RGB24 buffer it expects. Returns `None` when the buffer is not a
/// whole frame of RGBA pixels, so a bad frame is skipped instead of read
/// out of bounds.
fn rgba_to_rgb24(rgba: &[u8], frame_w: u32, frame_h: u32) -> Option<Vec<u8>> {
    let expected = (frame_w as usize)
        .checked_mul(frame_h as usize)?
        .checked_mul(4)?;
    if rgba.len() != expected {
        return None;
    }
    let mut rgb = Vec::with_capacity(expected / 4 * 3);
    for pixel in rgba.chunks_exact(4) {
        rgb.extend_from_slice(&pixel[..3]);
    }
    Some(rgb)
}

/// Turns decoded frames into crop keyframes: detect on frame 1 and every
/// 3rd frame after it, hold the tracker between detections, and drift back
/// to the center crop when no face is found. Kept separate from
/// [`track_video`] so tests can drive it with synthetic frames.
pub struct KeyframeSampler {
    tracker: POVTracker,
    frame_w: u32,
    frame_h: u32,
    center_x: u32,
    index: u64,
    keyframes: Vec<CropKeyframe>,
    /// When above zero, sample by time: one keyframe per this many
    /// seconds instead of every [`DETECT_EVERY_N_FRAMES`] frames.
    pub sample_interval: f32,
    last_sample_t: f32,
    /// Also look for the arrow cursor in sampled frames.
    pub detect_cursor: bool,
    samples: Vec<TrackSample>,
    previous_sampled: Option<Vec<u8>>,
}

impl KeyframeSampler {
    pub fn new(frame_w: u32, frame_h: u32, alpha: f32) -> Self {
        Self {
            tracker: POVTracker::new(frame_w, frame_h, alpha),
            frame_w,
            frame_h,
            center_x: center_crop_x(frame_w, frame_h),
            index: 0,
            keyframes: Vec::new(),
            sample_interval: 0.0,
            last_sample_t: f32::NEG_INFINITY,
            detect_cursor: false,
            samples: Vec::new(),
            previous_sampled: None,
        }
    }

    /// Feed one decoded frame as RGBA pixels (as returned by
    /// clipcut-media) with its time in seconds. Only sampled frames
    /// produce a keyframe; the rest only advance the frame counter.
    pub fn push_frame(&mut self, t: f32, rgba: &[u8], detector: Option<&FaceDetector>) {
        let index = self.index;
        self.index += 1;
        if self.sample_interval > 0.0 {
            if t - self.last_sample_t < self.sample_interval {
                return;
            }
            self.last_sample_t = t;
        } else if !index.is_multiple_of(u64::from(DETECT_EVERY_N_FRAMES)) {
            return;
        }
        let faces = match detector {
            Some(detector) => rgba_to_rgb24(rgba, self.frame_w, self.frame_h)
                .map(|rgb| detector.detect_faces(&rgb, self.frame_w, self.frame_h))
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let best = faces.first().map(|face| (face.x, face.y, face.w, face.h));
        let crop_x = match detector {
            Some(_) => self.tracker.update(best, self.frame_w),
            None => self.center_x,
        };
        self.keyframes.push(CropKeyframe { t, crop_x });
        // Per-sample data for the layout builder: all faces, the
        // cursor (shape first, motion against the previous sampled
        // frame as fallback) and the Auto screen score.
        let cursor = if self.detect_cursor {
            crate::cursor::detect_cursor(rgba, self.frame_w, self.frame_h)
                .or_else(|| {
                    self.previous_sampled.as_deref().and_then(|previous| {
                        crate::cursor::detect_cursor_motion(
                            previous,
                            rgba,
                            self.frame_w,
                            self.frame_h,
                        )
                    })
                })
                .map(|hit| (hit.x, hit.y))
        } else {
            None
        };
        if self.detect_cursor {
            self.previous_sampled = Some(rgba.to_vec());
        }
        let largest_share = faces
            .iter()
            .map(|face| face.area_share(self.frame_w, self.frame_h))
            .fold(0.0f32, f32::max);
        let screen_score = crate::analysis::screen_score(
            largest_share,
            cursor.is_some(),
            crate::cursor::edge_density(rgba, self.frame_w, self.frame_h),
        );
        self.samples.push(TrackSample {
            t,
            faces,
            cursor,
            screen_score,
        });
    }

    /// The keyframes collected so far, in time order.
    pub fn finish(self) -> Vec<CropKeyframe> {
        self.keyframes
    }

    /// The keyframes and the per-sample faces/cursor/scores, in time
    /// order. Sample coordinates are in the sampler's frame pixels.
    pub fn finish_all(self) -> (Vec<CropKeyframe>, Vec<TrackSample>) {
        (self.keyframes, self.samples)
    }
}

/// Write crop keyframes as JSON to `path`, next to the moments file, in the
/// same shape as [`crate::moments::save_moments`].
pub fn save_keyframes(path: &Path, keyframes: &[CropKeyframe]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(keyframes)
        .map_err(|error| format!("Failed to encode keyframes as JSON: {error}"))?;
    let path_display = path.to_string_lossy();
    std::fs::write(path, json)
        .map_err(|error| format!("Failed to write keyframes to {path_display}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn tracker(alpha: f32) -> POVTracker {
        POVTracker::new(1920, 1080, alpha)
    }

    #[test]
    fn tracker_ema_moves_halfway_to_the_face() {
        let mut tracker = tracker(0.5);
        // Centered at first: (1920 - 608) / 2 = 656.
        assert_eq!(tracker.current_x, 656.0);
        // Face centered at 1500: ideal crop x is 1500 - 304 = 1196.
        let crop_x = tracker.update(Some((1400.0, 200.0, 200.0, 200.0)), 1920);
        assert_eq!(crop_x, 926);
        // Same face again: halfway from 926 to 1196 is 1061, rounded even.
        let crop_x = tracker.update(Some((1400.0, 200.0, 200.0, 200.0)), 1920);
        assert_eq!(crop_x, 1060);
    }

    #[test]
    fn tracker_drifts_back_to_center_without_a_face() {
        let mut tracker = tracker(0.5);
        tracker.update(Some((1400.0, 200.0, 200.0, 200.0)), 1920);
        // No face: drift halfway from 926 back to the center crop, 656.
        let crop_x = tracker.update(None, 1920);
        assert_eq!(crop_x, 790);
    }

    #[test]
    fn tracker_clamps_to_the_frame_and_rounds_even() {
        let mut tracker = tracker(1.0);
        // Face off the left edge: ideal x is negative, clamped to 0.
        let crop_x = tracker.update(Some((0.0, 200.0, 100.0, 200.0)), 1920);
        assert_eq!(crop_x, 0);
        // Face off the right edge: ideal x is past the last crop, clamped.
        let crop_x = tracker.update(Some((1820.0, 200.0, 100.0, 200.0)), 1920);
        assert_eq!(crop_x, 1312);
    }

    #[test]
    fn fast_path_crop_is_9_by_16_and_even() {
        assert_eq!(target_crop_size(1920, 1080), (608, 1080));
        assert_eq!(target_crop_size(1280, 720), (406, 720));
        assert_eq!(target_crop_size(640, 360), (202, 360));
        // A frame narrower than the 9:16 crop: the crop is the frame.
        assert_eq!(target_crop_size(400, 1080), (400, 1080));
    }

    #[test]
    fn fast_path_center_crop_is_even() {
        assert_eq!(center_crop_x(1920, 1080), 656);
        assert_eq!(center_crop_x(1280, 720), 436);
        assert_eq!(center_crop_x(400, 1080), 0);
    }

    #[test]
    fn sampler_detects_on_frame_1_and_every_third_frame() {
        let mut sampler = KeyframeSampler::new(1920, 1080, 0.05);
        let frame = vec![0u8; 1920 * 1080 * 4];
        for index in 0..10 {
            sampler.push_frame(index as f32 / 30.0, &frame, None);
        }
        let keyframes = sampler.finish();
        // Frames 1, 4, 7, 10 (indices 0, 3, 6, 9).
        assert_eq!(keyframes.len(), 4);
        assert!((keyframes[0].t - 0.0).abs() < f32::EPSILON);
        assert!((keyframes[1].t - 0.1).abs() < 1e-6);
        assert!((keyframes[3].t - 0.3).abs() < 1e-6);
        assert!(keyframes.iter().all(|keyframe| keyframe.crop_x == 656));
    }

    #[test]
    fn model_resolution_ignores_a_missing_file() {
        assert_eq!(resolve_yunet_model_from(None), None);
        assert_eq!(
            resolve_yunet_model_from(Some(std::ffi::OsStr::new("/definitely/not/here.onnx"))),
            None
        );
    }

    #[test]
    fn model_resolution_accepts_an_existing_file() {
        let mut file = tempfile::NamedTempFile::new().expect("temp model file");
        file.write_all(b"not a real model")
            .expect("write temp model file");
        let path = file.path().to_path_buf();
        assert_eq!(resolve_yunet_model_from(Some(path.as_os_str())), Some(path));
    }

    #[test]
    fn settings_model_path_is_preferred_when_the_file_is_there() {
        let mut file = tempfile::NamedTempFile::new().expect("temp model file");
        file.write_all(b"not a real model")
            .expect("write temp model file");
        let path = file.path().to_path_buf();
        assert_eq!(resolve_yunet_model_with(Some(&path)), Some(path.clone()));
        assert_eq!(
            resolve_yunet_model_with(Some(std::path::Path::new("/definitely/not/here.onnx"))),
            resolve_yunet_model()
        );
    }

    #[test]
    fn downloaded_model_path_lives_under_the_app_data_models_dir() {
        let data_dir = std::path::Path::new("/data/dir");
        assert_eq!(
            yunet_model_path_in(data_dir),
            std::path::PathBuf::from("/data/dir/models/face_detection_yunet_2023mar.onnx")
        );
    }

    #[test]
    fn download_streams_a_fake_response_and_reports_progress() {
        let dir = tempfile::tempdir().expect("tempdir");
        let destination = dir.path().join("face_detection_yunet_2023mar.onnx");
        let fake_model: Vec<u8> = (0..10_000u32).map(|value| (value % 251) as u8).collect();
        let mut events = Vec::new();
        let mut reader = std::io::Cursor::new(fake_model.clone());
        let downloaded = download_yunet_model_from_reader(
            &mut reader,
            Some(fake_model.len() as u64),
            &destination,
            &mut |progress: crate::ClipProgress| {
                events.push((progress.stage, progress.progress, progress.message));
            },
        )
        .expect("fake download");
        assert_eq!(downloaded, fake_model.len() as u64);
        assert_eq!(
            std::fs::read(&destination).expect("read downloaded model"),
            fake_model
        );
        assert!(
            !dir.path()
                .join("face_detection_yunet_2023mar.onnx.download")
                .exists(),
            "no partial download is left behind"
        );
        assert!(!events.is_empty(), "progress is reported while downloading");
        assert!(events.iter().all(|(stage, _, _)| *stage == "download"));
        assert!(
            events
                .iter()
                .all(|(_, progress, _)| (0.0..=1.0).contains(progress)),
            "progress stays in range"
        );
        let last = events.last().expect("at least one progress event");
        assert_eq!(last.1, 1.0, "the last progress event reaches 100%");
        assert!(
            last.2.contains("10000"),
            "the message carries the byte count"
        );
    }

    #[test]
    fn download_rejects_an_empty_response() {
        let dir = tempfile::tempdir().expect("tempdir");
        let destination = dir.path().join("face_detection_yunet_2023mar.onnx");
        let mut reader = std::io::Cursor::new(Vec::new());
        let mut events = Vec::new();
        let error = download_yunet_model_from_reader(
            &mut reader,
            Some(0),
            &destination,
            &mut |progress: crate::ClipProgress| {
                events.push(progress.progress);
            },
        )
        .expect_err("an empty download must fail");
        assert!(error.contains("empty"), "unexpected error: {error}");
        assert!(!destination.exists(), "no model file is left behind");
        assert!(events.is_empty(), "no progress for an empty download");
    }

    #[test]
    fn ensure_returns_an_existing_settings_model_without_downloading() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("model.onnx");
        std::fs::write(&path, b"fake onnx").expect("write fake model");
        let mut progress_calls = 0;
        let resolved = ensure_yunet_model_with(Some(&path), |_| {
            progress_calls += 1;
        });
        assert_eq!(resolved, Some(path));
        assert_eq!(
            progress_calls, 0,
            "no download runs when a model is present"
        );
    }

    #[test]
    fn pov_request_without_a_model_falls_back_to_the_fast_path() {
        let options = TrackOptions {
            pov: true,
            alpha: DEFAULT_POV_ALPHA,
            cursor: false,
        };
        // No model file: the request fails with the reason the caller logs
        // before falling back to the static center crop.
        let error = match load_detector(&options, None) {
            Err(error) => error,
            Ok(_) => panic!("a POV request without a model should fail"),
        };
        assert!(error.contains(YUNET_MODEL_ENV), "{error}");
        let fast = load_detector(&TrackOptions::default(), None).expect("fast path");
        assert!(fast.is_none());
    }

    #[test]
    fn track_video_fast_path_uses_the_center_crop() {
        let fixture = format!(
            "{}/../clipcut-media/fixtures/vfr-still-screen.mp4",
            env!("CARGO_MANIFEST_DIR")
        );
        let fixture = std::path::Path::new(&fixture);
        let tracked =
            track_video(fixture, &TrackOptions::default(), None).expect("track fixture video");
        let keyframes = &tracked.keyframes;
        assert!(!keyframes.is_empty());
        let info = clipcut_media::probe(fixture).expect("probe fixture video");
        let video = info.video.expect("fixture has a video stream");
        assert_eq!(tracked.frame_width, video.width);
        assert_eq!(tracked.frame_height, video.height);
        let expected_x = center_crop_x(video.width, video.height);
        assert!(keyframes
            .iter()
            .all(|keyframe| keyframe.crop_x == expected_x));
        assert!(keyframes.windows(2).all(|pair| pair[1].t >= pair[0].t));
        assert_eq!(tracked.samples.len(), keyframes.len());
        assert!(tracked.samples.iter().all(|sample| sample.faces.is_empty()));
    }

    #[test]
    fn dedupe_keeps_two_people_and_drops_the_same_face_twice() {
        let face = |x: f32, score: f32| FaceBox {
            x,
            y: 100.0,
            w: 200.0,
            h: 200.0,
            score,
        };
        let kept = dedupe_faces(vec![face(100.0, 0.9), face(110.0, 0.8), face(900.0, 0.7)]);
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0].score, 0.9);
        assert_eq!(kept[1].x, 900.0);
    }

    #[test]
    fn track_options_follow_the_format() {
        use crate::options::FormatMode;
        let auto = TrackOptions::for_format(FormatMode::Auto, 0.05);
        assert!(auto.pov && auto.cursor && auto.needs_decode());
        let cursor = TrackOptions::for_format(FormatMode::Cursor, 0.05);
        assert!(!cursor.pov && cursor.cursor && cursor.needs_decode());
        let face = TrackOptions::for_format(FormatMode::Face, 0.05);
        assert!(face.pov && !face.cursor);
        for format in [FormatMode::BlurBg, FormatMode::Landscape] {
            assert!(!TrackOptions::for_format(format, 0.05).needs_decode());
        }
    }
    #[test]
    fn tracking_budget_is_bounded() {
        assert_eq!(tracking_budget(Some(120.0)).as_secs(), 240);
        assert_eq!(tracking_budget(Some(600.0)).as_secs(), 1200);
        assert_eq!(tracking_budget(Some(7200.0)).as_secs(), 1800);
        assert_eq!(tracking_budget(None).as_secs(), 600);
        assert_eq!(tracking_budget(Some(f32::NAN)).as_secs(), 600);
    }
}
