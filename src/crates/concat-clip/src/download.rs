//! Download segmen YouTube — port dari Klipku `downloader.rs`.
//!
//! Diubah dari tokio async jadi sync (`std::process::Command`),
//! mengikuti gaya ClipCut. Logika yt-dlp-nya sama persis:
//! `--download-sections`, `--force-keyframes-at-cuts`, retry 3x.
//!
//! Kalau klien web diblokir YouTube (HTTP 429 / bot check), unduhan diulang dengan klien
//! Android (`--extractor-args youtube:player_client=android`); formatnya dilonggarkan
//! supaya format 18 (360p) diterima, karena lewat klien Android cuma format rendah
//! yang tersedia.

use std::path::Path;
use std::process::{Command, Stdio};

/// Filter format yt-dlp untuk klien web: video+audio terbaik, mp4 diutamakan.
const WEB_FORMAT_FILTER: &str = "bv[ext=mp4]+ba[ext=m4a]/b[ext=mp4] / bv+ba/b";
/// Filter format yt-dlp untuk klien Android: format 18 (360p, mp4 gabungan)
/// dulu, lalu mp4 terbaik. Lewat klien Android cuma format rendah yang
/// tersedia, jadi filter web akan menolak hasil unduhan.
const ANDROID_FORMAT_FILTER: &str = "18/b[ext=mp4]/b";
/// Jumlah percobaan ulang per klien, sesuai perilaku sebelumnya (web: 3x).
const WEB_MAX_RETRIES: u32 = 3;
const ANDROID_MAX_RETRIES: u32 = 2;
/// Nilai `youtube:player_client=<nilai>` untuk klien Android.
const ANDROID_PLAYER_CLIENT: &str = "android";

/// Klien YouTube yang dipakai yt-dlp untuk mengunduh segmen.
#[derive(Clone, Copy, PartialEq, Eq)]
enum YoutubeClient {
    /// Klien web bawaan yt-dlp.
    Web,
    /// Klien Android (`youtube:player_client=android`); dipakai sebagai
    /// fallback kalau klien web diblokir YouTube (HTTP 429).
    Android,
}

impl YoutubeClient {
    /// Nama klien yang dipakai di pesan progres/log, supaya UI bisa
    /// menampilkan klien mana yang sedang dipakai.
    fn name(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Android => "android",
        }
    }
}

/// Cek apakah kegagalan yt-dlp terlihat seperti pemblokiran bot YouTube
/// (HTTP 429 / "Too Many Requests" / "Sign in to confirm you're not a bot").
/// Hanya kegagalan seperti ini yang memicu fallback ke klien Android.
fn is_bot_block_error(error: &str) -> bool {
    let lower = error.to_lowercase();
    lower.contains("429")
        || lower.contains("too many requests")
        || lower.contains("sign in to confirm you're not a bot")
}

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

    // 1) Klien web dulu, persis seperti sebelumnya: retry 3x.
    progress_callback("Mengunduh segmen YouTube (klien web)...".to_string());
    match download_with_client(
        url,
        &section_arg,
        output_path,
        yt_dlp_path,
        ffmpeg_path,
        YoutubeClient::Web,
        &mut progress_callback,
    ) {
        Ok(()) => Ok(()),
        Err(web_error) => {
            // Bukan blokir bot -> gagal seperti biasa, tanpa fallback.
            if !is_bot_block_error(&web_error) {
                return Err(web_error);
            }
            // 2) Klien web diblokir (mis. HTTP 429): coba klien Android.
            // Lewat API player Android, format yang tersedia cuma yang
            // rendah (mis. format 18, 360p), jadi filter formatnya
            // dilonggarkan supaya format 18 diterima.
            progress_callback(
                "YouTube memblokir klien web (HTTP 429). Mencoba lagi dengan klien android..."
                    .to_string(),
            );
            download_with_client(
                url,
                &section_arg,
                output_path,
                yt_dlp_path,
                ffmpeg_path,
                YoutubeClient::Android,
                &mut progress_callback,
            )
        }
    }
}

/// Satu fase unduhan dengan satu klien YouTube: jalankan yt-dlp dengan
/// retry seperti semula, lalu kembalikan error terakhir kalau gagal.
fn download_with_client(
    url: &str,
    section_arg: &str,
    output_path: &Path,
    yt_dlp_path: &Path,
    ffmpeg_path: &Path,
    client: YoutubeClient,
    progress_callback: &mut impl FnMut(String),
) -> Result<(), String> {
    let (format_filter, max_retries) = match client {
        YoutubeClient::Web => (WEB_FORMAT_FILTER, WEB_MAX_RETRIES),
        YoutubeClient::Android => (ANDROID_FORMAT_FILTER, ANDROID_MAX_RETRIES),
    };
    let client_name = client.name();

    for attempt in 1..=max_retries {
        let mut cmd = Command::new(yt_dlp_path);
        cmd.args([
            "--download-sections",
            section_arg,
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

        // Fallback Android: pakai API player Android, bukan klien web.
        if client == YoutubeClient::Android {
            cmd.arg("--extractor-args");
            cmd.arg(format!("youtube:player_client={ANDROID_PLAYER_CLIENT}"));
        }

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
                    "[Peringatan] Gagal spawn yt-dlp (klien {client_name}, Percobaan {}/{}). Mencoba lagi...",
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
            "[Peringatan] Download gagal (klien {client_name}, Percobaan {}/{}). Mengulang dalam 3 detik...",
            attempt, max_retries
        ));
        std::thread::sleep(std::time::Duration::from_secs(3));
    }

    Err("yt-dlp gagal mengunduh.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    /// Fake yt-dlp (Unix only): mencatat argumen tiap pemanggilan ke
    /// `calls.log`, lalu berperilaku sesuai `behaviour`:
    /// - "ok": sukses (exit 0)
    /// - "429": selalu gagal, stderr berisi HTTP 429
    /// - "unavailable": selalu gagal, stderr non-429
    /// - "429-then-android-ok": gagal 429 tanpa argumen Android, sukses
    ///   kalau dipanggil dengan `player_client=android`
    #[cfg(unix)]
    fn fake_yt_dlp(dir: &tempfile::TempDir, behaviour: &str) -> std::path::PathBuf {
        let script = dir.path().join("fake-yt-dlp");
        let log = dir.path().join("calls.log");
        let mut file = std::fs::File::create(&script).unwrap();
        writeln!(file, "#!/bin/sh").unwrap();
        writeln!(file, "echo \"$@\" >> '{}'", log.display()).unwrap();
        writeln!(file, "case '{}' in", behaviour).unwrap();
        writeln!(file, "  ok) exit 0 ;;").unwrap();
        writeln!(
            file,
            "  429) echo 'ERROR: HTTP Error 429: Too Many Requests' >&2; exit 1 ;;"
        )
        .unwrap();
        writeln!(
            file,
            "  unavailable) echo 'ERROR: Video unavailable' >&2; exit 1 ;;"
        )
        .unwrap();
        writeln!(file, "  429-then-android-ok)").unwrap();
        writeln!(file, "    case \"$*\" in").unwrap();
        writeln!(file, "      *player_client=android*) exit 0 ;;").unwrap();
        writeln!(
            file,
            "      *) echo 'ERROR: HTTP Error 429: Too Many Requests' >&2; exit 1 ;;"
        )
        .unwrap();
        writeln!(file, "    esac").unwrap();
        writeln!(file, "    ;;").unwrap();
        writeln!(file, "esac").unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        script
    }

    #[cfg(unix)]
    fn calls(dir: &tempfile::TempDir) -> Vec<String> {
        let log = std::fs::read_to_string(dir.path().join("calls.log")).unwrap_or_default();
        log.lines().map(str::to_string).collect()
    }

    #[cfg(unix)]
    fn run_with_fake(
        dir: &tempfile::TempDir,
        behaviour: &str,
    ) -> (Result<(), String>, Vec<String>, Vec<String>) {
        let yt_dlp = fake_yt_dlp(dir, behaviour);
        let output = dir.path().join("out.mp4");
        let mut messages = Vec::new();
        let result = download_youtube_segment(
            "https://www.youtube.com/watch?v=gfGSGjh77tw",
            "00:00",
            "02:00",
            &output,
            &yt_dlp,
            std::path::Path::new("ffmpeg"),
            |message| messages.push(message),
        );
        (result, calls(dir), messages)
    }

    #[test]
    fn bot_block_error_detection() {
        assert!(is_bot_block_error(
            "ERROR: HTTP Error 429: Too Many Requests"
        ));
        assert!(is_bot_block_error(
            "Please sign in to confirm you're not a bot"
        ));
        assert!(is_bot_block_error("too many requests"));
        assert!(!is_bot_block_error("ERROR: Video unavailable"));
        assert!(!is_bot_block_error(""));
        assert!(!is_bot_block_error(
            "Gagal menjalankan yt-dlp setelah 3 percobaan"
        ));
    }

    #[test]
    #[cfg(unix)]
    fn web_client_succeeds_without_android_args() {
        let dir = tempfile::TempDir::new().unwrap();
        let (result, call_list, messages) = run_with_fake(&dir, "ok");
        assert!(result.is_ok(), "unexpected error: {result:?}");
        assert_eq!(call_list.len(), 1);
        assert!(!call_list[0].contains("player_client=android"));
        assert!(call_list[0].contains("bv[ext=mp4]+ba[ext=m4a]/b[ext=mp4]"));
        assert!(messages.iter().any(|m| m.contains("klien web")));
    }

    #[test]
    #[cfg(unix)]
    fn android_fallback_succeeds_after_web_429() {
        let dir = tempfile::TempDir::new().unwrap();
        let (result, call_list, messages) = run_with_fake(&dir, "429-then-android-ok");
        assert!(result.is_ok(), "unexpected error: {result:?}");
        // 3 percobaan web gagal, lalu 1 percobaan android berhasil.
        assert_eq!(call_list.len(), 4);
        assert!(call_list[..3]
            .iter()
            .all(|c| !c.contains("player_client=android")));
        assert!(call_list[3].contains("player_client=android"));
        // Filter format Android menerima format 18 (360p).
        assert!(call_list[3].contains("18/b[ext=mp4]/b"));
        assert!(messages.iter().any(|m| m.contains("klien web")));
        assert!(messages.iter().any(|m| m.contains("klien android")));
    }

    #[test]
    #[cfg(unix)]
    fn non_bot_failure_does_not_try_android() {
        let dir = tempfile::TempDir::new().unwrap();
        let (result, call_list, _messages) = run_with_fake(&dir, "unavailable");
        let error = result.expect_err("download should fail");
        assert!(error.contains("Video unavailable"), "error: {error}");
        assert_eq!(call_list.len(), 3);
        assert!(call_list
            .iter()
            .all(|c| !c.contains("player_client=android")));
    }

    #[test]
    #[cfg(unix)]
    fn both_clients_failing_returns_last_android_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let (result, call_list, _messages) = run_with_fake(&dir, "429");
        let error = result.expect_err("download should fail");
        assert!(error.contains("HTTP Error 429"), "error: {error}");
        // 3 percobaan web + 2 percobaan android.
        assert_eq!(call_list.len(), 5);
        assert!(call_list[4].contains("player_client=android"));
    }
}
