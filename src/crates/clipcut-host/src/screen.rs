// SPDX-License-Identifier: AGPL-3.0-or-later
//! CutRec stage 1: screen recording through FFmpeg capture.
//! Windows ddagrab (fallback gdigrab), macOS avfoundation, Linux x11grab.
//! Stop sends `q` to ffmpeg stdin so the mp4 finalises cleanly.
//! Cursor positions sampled beside the video as JSON for auto-zoom later.
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(missing_docs)]
pub enum CaptureBackend {
    DdaGrab,
    GdiGrab,
    AvFoundation,
    X11Grab,
}
#[allow(missing_docs)]
impl CaptureBackend {
    pub fn for_os(os: &str) -> Self {
        match os {
            "windows" => Self::DdaGrab,
            "macos" => Self::AvFoundation,
            _ => Self::X11Grab,
        }
    }
    pub fn ffmpeg_args(self, fps: u32) -> Vec<String> {
        match self {
            Self::DdaGrab => vec![
                "-f".into(),
                "lavfi".into(),
                "-i".into(),
                format!("ddagrab=framerate={fps}"),
            ],
            Self::GdiGrab => vec![
                "-f".into(),
                "gdigrab".into(),
                "-framerate".into(),
                fps.to_string(),
                "-i".into(),
                "desktop".into(),
            ],
            Self::AvFoundation => vec![
                "-f".into(),
                "avfoundation".into(),
                "-framerate".into(),
                fps.to_string(),
                "-i".into(),
                "1:none".into(),
            ],
            Self::X11Grab => vec![
                "-f".into(),
                "x11grab".into(),
                "-framerate".into(),
                fps.to_string(),
                "-i".into(),
                ":0.0".into(),
            ],
        }
    }
}
#[allow(missing_docs)]
pub fn ffmpeg_command(
    backend: CaptureBackend,
    fps: u32,
    mic: Option<&str>,
    out: &Path,
) -> Vec<String> {
    let mut a = vec!["-y".to_string()];
    a.extend(backend.ffmpeg_args(fps));
    if let Some(m) = mic {
        a.extend([
            "-f".into(),
            "dshow".into(),
            "-i".into(),
            format!("audio={m}"),
        ]);
    }
    a.extend([
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-pix_fmt".into(),
        "yuv420p".into(),
    ]);
    if mic.is_some() {
        a.extend(["-c:a".into(), "aac".into()]);
    }
    a.push(out.to_string_lossy().into_owned());
    a
}
#[allow(missing_docs)]
pub struct ScreenRecorder {
    child: Child,
    pub output: PathBuf,
    started: Instant,
    stop_cursor: Arc<AtomicBool>,
    cursor: Option<std::thread::JoinHandle<Vec<(f64, i32, i32)>>>,
}
#[allow(missing_docs)]
impl ScreenRecorder {
    pub fn start(
        ffmpeg: &str,
        backend: CaptureBackend,
        fps: u32,
        mic: Option<&str>,
        out: PathBuf,
    ) -> Result<Self, String> {
        let args = ffmpeg_command(backend, fps, mic, &out);
        let child = Command::new(ffmpeg)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("ffmpeg capture gagal jalan: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let cursor = std::thread::spawn(move || {
            let t0 = Instant::now();
            let mut v = Vec::new();
            while !flag.load(Ordering::Relaxed) {
                if let Some((x, y)) = cursor_pos() {
                    v.push((t0.elapsed().as_secs_f64(), x, y));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            v
        });
        Ok(Self {
            child,
            output: out,
            started: Instant::now(),
            stop_cursor: stop,
            cursor: Some(cursor),
        })
    }
    pub fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }
    pub fn stop(mut self) -> Result<PathBuf, String> {
        if let Some(mut stdin) = self.child.stdin.take() {
            let _ = stdin.write_all(b"q\n");
        }
        let _ = self.child.wait();
        self.stop_cursor.store(true, Ordering::Relaxed);
        if let Some(h) = self.cursor.take() {
            if let Ok(points) = h.join() {
                let side = self.output.with_extension("cursor.json");
                let body = points
                    .iter()
                    .map(|(t, x, y)| format!("{{\"t\":{t:.3},\"x\":{x},\"y\":{y}}}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let _ = std::fs::write(side, format!("[{body}]"));
            }
        }
        if self.output.exists() {
            Ok(self.output)
        } else {
            Err("rekaman tidak tercipta, cek ffmpeg capture".into())
        }
    }
}
#[cfg(windows)]
fn cursor_pos() -> Option<(i32, i32)> {
    #[repr(C)]
    struct P {
        x: i32,
        y: i32,
    }
    extern "system" {
        fn GetCursorPos(p: *mut P) -> i32;
    }
    let mut p = P { x: 0, y: 0 };
    if unsafe { GetCursorPos(&mut p) } != 0 {
        Some((p.x, p.y))
    } else {
        None
    }
}
#[cfg(not(windows))]
fn cursor_pos() -> Option<(i32, i32)> {
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_ddagrab_command() {
        let a = ffmpeg_command(CaptureBackend::DdaGrab, 30, None, Path::new("out.mp4"));
        assert!(a.iter().any(|s| s.contains("ddagrab")));
        assert_eq!(a.last().unwrap(), "out.mp4");
    }
    #[test]
    fn gdigrab_fallback_and_mic() {
        let a = ffmpeg_command(CaptureBackend::GdiGrab, 60, Some("Mic"), Path::new("o.mp4"));
        assert!(a.contains(&"gdigrab".into()));
        assert!(a.iter().any(|s| s == "audio=Mic"));
    }
    #[test]
    fn backend_per_os() {
        assert_eq!(CaptureBackend::for_os("windows"), CaptureBackend::DdaGrab);
        assert_eq!(
            CaptureBackend::for_os("macos"),
            CaptureBackend::AvFoundation
        );
    }
}
