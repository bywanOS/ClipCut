//! Pratinjau hasil Auto Clip: ambil satu frame dari segmen, potong 9:16.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::face::CropKeyframe;

/// Offset x crop pada waktu `at_seconds`: keyframe terakhir sebelum atau
/// pada waktu itu, atau yang pertama bila belum ada.
pub fn crop_x_at(keyframes: &[CropKeyframe], at_seconds: f64) -> Option<u32> {
    let mut chosen: Option<&CropKeyframe> = None;
    for keyframe in keyframes {
        if f64::from(keyframe.t) <= at_seconds {
            chosen = Some(keyframe);
        } else {
            break;
        }
    }
    chosen.or_else(|| keyframes.first()).map(|k| k.crop_x)
}

/// Filter ffmpeg untuk potongan 9:16. `crop_x` adalah offset kiri dari
/// pelacakan wajah (piksel sumber); tanpa itu potong di tengah.
pub fn preview_filter(crop_x: Option<u32>) -> String {
    let x = match crop_x {
        Some(x) => format!("min(max({x}\\,0)\\,iw-ow)"),
        None => "(iw-ow)/2".to_string(),
    };
    format!("crop=w='min(iw,ih*9/16)':h='min(ih,iw*16/9)':x='{x}':y='(ih-oh)/2',scale=360:640")
}

/// Ambil frame pratinjau 9:16 dari `segment` pada `at_seconds` ke `out`
/// (PNG). Kegagalan di sini tidak boleh menggagalkan pekerjaan Auto Clip;
/// pemanggil menampilkan placeholder.
pub fn extract_preview_frame(
    segment: &Path,
    at_seconds: f64,
    keyframes: &[CropKeyframe],
    out: &Path,
) -> Result<PathBuf, String> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("folder pratinjau tidak bisa dibuat: {e}"))?;
    }
    let at = at_seconds.max(0.0);
    let filter = preview_filter(crop_x_at(keyframes, at));
    let output = Command::new("ffmpeg")
        .args(["-y", "-v", "error", "-ss"])
        .arg(format!("{at:.3}"))
        .arg("-i")
        .arg(segment)
        .args(["-frames:v", "1", "-vf", &filter])
        .arg(out)
        .output()
        .map_err(|e| format!("ffmpeg tidak bisa dijalankan: {e}"))?;
    if !output.status.success() || !out.is_file() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.lines().last().unwrap_or("frame tidak dihasilkan");
        return Err(format!("pratinjau gagal diambil: {detail}"));
    }
    Ok(out.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyframe(t: f32, crop_x: u32) -> CropKeyframe {
        CropKeyframe { t, crop_x }
    }

    #[test]
    fn crop_x_at_picks_latest_keyframe_not_after_time() {
        let frames = [keyframe(0.0, 10), keyframe(5.0, 40), keyframe(9.0, 70)];
        assert_eq!(crop_x_at(&frames, 0.0), Some(10));
        assert_eq!(crop_x_at(&frames, 6.5), Some(40));
        assert_eq!(crop_x_at(&frames, 99.0), Some(70));
        assert_eq!(crop_x_at(&[], 1.0), None);
    }

    #[test]
    fn preview_filter_centres_without_keyframes() {
        assert!(preview_filter(None).contains("x='(iw-ow)/2'"));
        assert!(preview_filter(Some(120)).contains("max(120"));
        assert!(preview_filter(None).contains("scale=360:640"));
    }
}
