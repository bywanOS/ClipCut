//! Download segmen YouTube — port dari Klipku `downloader.rs`.
//!
//! Diubah dari tokio async jadi sync (`std::process::Command`),
//! mengikuti gaya Concat. Logika yt-dlp-nya sama persis:
//! `--download-sections`, `--force-keyframes-at-cuts`, retry 3x.

use std::path::Path;
use std::process::{Command, Stdio};

/// Download hanya segmen START-END dari URL, bukan video full.
/// `start_time` / `end_time` format "mm:ss", contoh "01:30".
pub fn download_youtube_segment(
    url: &str,
    start_time: &str,
    end_time: &str,
    output_path: &Path,
    yt_dlp_path: &Path,
    ffmpeg_path: &Path,
    mut progress_callback: impl FnMut(String),
) -> Result<(), String> {
    let section_arg = format!("*{}-{}", start_time, end_time);
    let format_filter = "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4] / bv+ba/b";
    let max_retries = 3;

    for attempt in 1..=max_retries {
        let mut cmd = Command::new(yt_dlp_path);
        cmd.args([
            "--download-sections",
            &section_arg,
            "--force-keyframes-at-cuts",
            "-f",
            format_filter,
            "--js-runtimes",
            "node",
            "--concurrent-fragments",
            "4",
            "--no-playlist",
            "-o",
            &output_path.to_string_lossy(),
            url,
        ]);

        // Kalau ffmpeg_path punya parent dir, kasih --ffmpeg-location.
        // Kalau cuma "ffmpeg", biarkan yt-dlp cari di PATH.
        if let Some(parent) = ffmpeg_path.parent() {
            if !parent.as_os_str().is_empty() {
                cmd.arg("--ffmpeg-location");
                cmd.arg(ffmpeg_path);
            }
        }

        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        let output = match cmd.output() {
            Ok(o) => o,
            Err(e) => {
                if attempt >= max_retries {
                    return Err(format!(
                        "Gagal menjalankan yt-dlp setelah {} percobaan: {}",
                        max_retries, e
                    ));
                }
                progress_callback(format!(
                    "[Peringatan] Gagal spawn yt-dlp (Percobaan {}/{}). Mencoba lagi...",
                    attempt, max_retries
                ));
                std::thread::sleep(std::time::Duration::from_secs(2));
                continue;
            }
        };

        if output.status.success() {
            return Ok(());
        }

        // Gagal: hapus file korup, coba lagi.
        let _ = std::fs::remove_file(output_path);
        if attempt >= max_retries {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!(
                "yt-dlp gagal mengunduh setelah {} percobaan. {}",
                max_retries, stderr
            ));
        }
        progress_callback(format!(
            "[Peringatan] Download gagal (Percobaan {}/{}). Mengulang dalam 3 detik...",
            attempt, max_retries
        ));
        std::thread::sleep(std::time::Duration::from_secs(3));
    }

    Err("yt-dlp gagal mengunduh.".to_string())
}
