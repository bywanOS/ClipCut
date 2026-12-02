//! Face detection YuNet + POV tracker — port 1:1 dari Klipku `reframe.rs`.
//!
//! - Model: `face_detection_yunet_2023mar.onnx`, input 320x320, BGR float32.
//! - Threshold skor 0.5, ambil wajah dengan skor tertinggi.
//! - `POVTracker` pakai Exponential Moving Average, alpha 0.05 default.
//!
//! Bedanya dengan Klipku: fungsi ini HANYA mengembalikan `crop_x` per frame.
//! Di fork Concat, daftar `(t, crop_x)` itu disimpan jadi keyframe di timeline,
//! bukan di-render langsung jadi MP4 seperti Klipku.

use std::path::Path;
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
        let input_tensor = self.prepare_input(rgb_frame, frame_w, frame_h);

        let outputs = match self.model.run(tvec!(input_tensor.into())) {
            Ok(out) => out,
            Err(_) => return None,
        };
        if outputs.is_empty() {
            return None;
        }

        let output_tensor = &outputs[0];
        let shape = output_tensor.shape();
        let data = match output_tensor.to_array_view::<f32>() {
            Ok(arr) => arr,
            Err(_) => return None,
        };

        let mut best_face: Option<(f32, f32, f32, f32)> = None;
        let mut best_score = 0.5f32; // Threshold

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
                if score > best_score {
                    best_score = score;
                    best_face = Some((
                        (x / self.input_width as f32) * frame_w as f32,
                        (y / self.input_height as f32) * frame_h as f32,
                        (w / self.input_width as f32) * frame_w as f32,
                        (h / self.input_height as f32) * frame_h as f32,
                    ));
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
                if score > best_score {
                    best_score = score;
                    best_face = Some((
                        (x / self.input_width as f32) * frame_w as f32,
                        (y / self.input_height as f32) * frame_h as f32,
                        (w / self.input_width as f32) * frame_w as f32,
                        (h / self.input_height as f32) * frame_h as f32,
                    ));
                }
            }
        }

        best_face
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

pub struct POVTracker {
    pub current_x: f32,
    /// Smoothing factor 0.0 - 1.0, 0.05 = halus / cinematic.
    pub alpha: f32,
    pub default_x: f32,
    pub target_w: u32,
}

impl POVTracker {
    pub fn new(frame_w: u32, frame_h: u32, alpha: f32) -> Self {
        // Target 9:16 vertical crop width (even number)
        let mut target_w = (frame_h * 9) / 16;
        if !target_w.is_multiple_of(2) {
            target_w += 1;
        }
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

/// Hitung lebar crop 9:16 dari tinggi frame. Contoh 1920x1080 -> 607x1080.
pub fn target_crop_size(frame_w: u32, frame_h: u32) -> (u32, u32) {
    let target_w = (frame_h as f32 * 9.0 / 16.0).round() as u32;
    let crop_w = target_w.min(frame_w);
    (crop_w, frame_h)
}
