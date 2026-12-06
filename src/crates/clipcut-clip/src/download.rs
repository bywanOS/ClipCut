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

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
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
pub enum YoutubeClient {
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
/// Opsi unduhan dari dialog Auto Clip: batas resolusi klien web dan
/// cookies browser untuk melewati gerbang bot YouTube.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DownloadOptions {
    /// Batas tinggi video (mis. 720 untuk 720p); `None` = kualitas terbaik.
    pub max_height: Option<u32>,
    /// Tambahkan `--cookies-from-browser <browser>` ke argumen yt-dlp.
    pub cookies_from_browser: bool,
    /// Which browser's cookies (Settings > YouTube & Folder); `None`
    /// with the toggle on keeps the old Chrome default.
    pub cookies_browser: Option<String>,
}

/// Kemajuan unduhan yang diteruskan ke pemanggil: pesan tahap (klien web /
/// fallback android) atau persen unduhan langsung dari stdout yt-dlp.
#[derive(Debug, Clone, PartialEq)]
pub enum DownloadProgress {
    Message(String),
    Percent(f32),
}

/// Argumen `--download-sections` untuk rentang opsional: kosong di kedua
/// sisi berarti seluruh video (tanpa section), akhir kosong berarti
/// terbuka sampai akhir video, awal kosong berarti mulai dari 0:00.
pub fn download_section(start_time: Option<&str>, end_time: Option<&str>) -> Option<String> {
    let start = start_time.map(str::trim).filter(|t| !t.is_empty());
    let end = end_time.map(str::trim).filter(|t| !t.is_empty());
    match (start, end) {
        (None, None) => None,
        (Some(start), None) => Some(format!("*{start}-inf")),
        (None, Some(end)) => Some(format!("*00:00-{end}")),
        (Some(start), Some(end)) => Some(format!("*{start}-{end}")),
    }
}

/// Selektor format yt-dlp: klien web menghormati batas resolusi pilihan
/// pengguna, fallback android tetap format progresif 18 (maks 360p).
pub fn format_selector(client: YoutubeClient, max_height: Option<u32>) -> String {
    match client {
        YoutubeClient::Android => ANDROID_FORMAT_FILTER.to_string(),
        YoutubeClient::Web => match max_height {
            None => WEB_FORMAT_FILTER.to_string(),
            Some(height) => format!(
                "bv[ext=mp4][height<={height}]+ba[ext=m4a]/b[ext=mp4][height<={height}]/bv[height<={height}]+ba/b[height<={height}]"
            ),
        },
    }
}

/// Persen dari baris progres yt-dlp, mis.
/// `[download]  45.2% of 9.74MiB at 1.23MiB/s ETA 00:04` -> `Some(45.2)`.
pub fn parse_download_percent(line: &str) -> Option<f32> {
    let rest = line.trim().strip_prefix("[download]")?.trim_start();
    let percent = rest.split('%').next()?.trim();
    if percent.is_empty() || !percent.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    percent.parse::<f32>().ok().map(|p| p.clamp(0.0, 100.0))
}

struct YtDlpOutput {
    status: std::process::ExitStatus,
    stderr: Vec<u8>,
}

/// Jalankan yt-dlp sambil membaca stdout baris demi baris: persen unduhan
/// diteruskan langsung ke callback, stderr dikumpulkan di thread terpisah
/// agar pipe tidak deadlock. Di Windows jendela konsol disembunyikan
/// (CREATE_NO_WINDOW) supaya tidak muncul terminal hitam.
fn run_yt_dlp(
    cmd: &mut Command,
    progress_callback: &mut impl FnMut(DownloadProgress),
) -> std::io::Result<YtDlpOutput> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn()?;
    let stderr_thread = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        })
    });
    if let Some(stdout) = child.stdout.take() {
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if let Some(percent) = parse_download_percent(&line) {
                progress_callback(DownloadProgress::Percent(percent));
            }
        }
    }
    let status = child.wait()?;
    let stderr = stderr_thread
        .and_then(|thread| thread.join().ok())
        .unwrap_or_default();
    Ok(YtDlpOutput { status, stderr })
}

#[allow(clippy::too_many_arguments)]
pub fn download_youtube_segment(
    url: &str,
    start_time: Option<&str>,
    end_time: Option<&str>,
    output_path: &Path,
    yt_dlp_path: &Path,
    ffmpeg_path: &Path,
    options: DownloadOptions,
    mut progress_callback: impl FnMut(DownloadProgress),
) -> Result<(), String> {
    let section_arg = download_section(start_time, end_time);

    // 1) Klien web dulu, persis seperti sebelumnya: retry 3x.
    progress_callback(DownloadProgress::Message(
        "Mengunduh segmen YouTube (klien web)...".to_string(),
    ));
    match download_with_client(
        url,
        section_arg.as_deref(),
        output_path,
        yt_dlp_path,
        ffmpeg_path,
        YoutubeClient::Web,
        options.clone(),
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
            progress_callback(DownloadProgress::Message(
                "YouTube memblokir klien web (HTTP 429). Mencoba lagi dengan klien android..."
                    .to_string(),
            ));
            download_with_client(
                url,
                section_arg.as_deref(),
                output_path,
                yt_dlp_path,
                ffmpeg_path,
                YoutubeClient::Android,
                options,
                &mut progress_callback,
            )
        }
    }
}

/// Satu fase unduhan dengan satu klien YouTube: jalankan yt-dlp dengan
/// retry seperti semula, lalu kembalikan error terakhir kalau gagal.
#[allow(clippy::too_many_arguments)]
fn download_with_client(
    url: &str,
    section_arg: Option<&str>,
    output_path: &Path,
    yt_dlp_path: &Path,
    ffmpeg_path: &Path,
    client: YoutubeClient,
    options: DownloadOptions,
    progress_callback: &mut impl FnMut(DownloadProgress),
) -> Result<(), String> {
    let format_filter = format_selector(client, options.max_height);
    let max_retries = match client {
        YoutubeClient::Web => WEB_MAX_RETRIES,
        YoutubeClient::Android => ANDROID_MAX_RETRIES,
    };
    let client_name = client.name();

    for attempt in 1..=max_retries {
        let mut cmd = Command::new(yt_dlp_path);
        if let Some(section_arg) = section_arg {
            cmd.args(["--download-sections", section_arg]);
        }
        if options.cookies_from_browser {
            let browser = options
                .cookies_browser
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty() && *name != "none")
                .unwrap_or("chrome");
            cmd.args(["--cookies-from-browser", browser]);
        }
        cmd.args([
            "--force-keyframes-at-cuts",
            "--newline",
            "-f",
            format_filter.as_str(),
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

        let output = match run_yt_dlp(&mut cmd, progress_callback) {
            Ok(o) => o,
            Err(e) => {
                if attempt >= max_retries {
                    return Err(format!(
                        "Gagal menjalankan yt-dlp setelah {} percobaan: {}",
                        max_retries, e
                    ));
                }
                progress_callback(DownloadProgress::Message(format!(
                    "[Peringatan] Gagal spawn yt-dlp (klien {client_name}, Percobaan {}/{}). Mencoba lagi...",
                    attempt, max_retries
                )));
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
        progress_callback(DownloadProgress::Message(format!(
            "[Peringatan] Download gagal (klien {client_name}, Percobaan {}/{}). Mengulang dalam 3 detik...",
            attempt, max_retries
        )));
        std::thread::sleep(std::time::Duration::from_secs(3));
    }

    Err("yt-dlp gagal mengunduh.".to_string())
}

/// Hasil pembaruan yt-dlp: versi sebelum dan sesudah.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YtDlpUpdate {
    pub before: String,
    pub after: String,
}

/// Versi yt-dlp yang terpasang (`yt-dlp --version`).
pub fn yt_dlp_version() -> Result<String, String> {
    let output = std::process::Command::new("yt-dlp")
        .arg("--version")
        .output()
        .map_err(|e| format!("yt-dlp tidak bisa dijalankan: {e}"))?;
    if !output.status.success() {
        return Err("yt-dlp --version gagal".to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Perbarui yt-dlp ke rilis terbaru. Aplikasi menyelesaikan yt-dlp dari
/// PATH (tidak ada folder tools sendiri), jadi pembaruan memakai
/// self-update bawaan yt-dlp (`yt-dlp -U`), cara yang sama dengan
/// unduhan rilis resmi. Instalasi dari package manager akan menolak
/// dengan pesan yt-dlp sendiri, yang diteruskan apa adanya.
pub fn update_yt_dlp() -> Result<YtDlpUpdate, String> {
    let before = yt_dlp_version()?;
    let output = std::process::Command::new("yt-dlp")
        .arg("-U")
        .output()
        .map_err(|e| format!("yt-dlp tidak bisa dijalankan: {e}"))?;
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .chain(stdout.lines())
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("yt-dlp -U gagal")
            .to_string();
        return Err(detail);
    }
    let after = yt_dlp_version().unwrap_or_else(|_| before.clone());
    Ok(YtDlpUpdate { before, after })
}

/// Siapkan segmen dari berkas video lokal: salin ke folder simpan, atau
/// potong bagian start..end dengan ffmpeg bila rentang diisi. Hasilnya
/// segmen yang sama seperti hasil unduhan, jadi tahap berikutnya
/// (transkripsi, momen, face tracking, project) tidak berubah.
pub fn prepare_local_segment(
    input: &Path,
    save_dir: &Path,
    start: Option<f64>,
    end: Option<f64>,
) -> Result<PathBuf, String> {
    if !input.is_file() {
        return Err(format!("berkas video tidak ditemukan: {}", input.display()));
    }
    std::fs::create_dir_all(save_dir)
        .map_err(|e| format!("folder simpan tidak bisa dibuat: {e}"))?;
    let stem = input
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("video");
    let extension = input
        .extension()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("mp4");
    let out = save_dir.join(format!("{stem}-segment.{extension}"));
    if out == input {
        return Ok(out);
    }
    match (start, end) {
        (None, None) => {
            std::fs::copy(input, &out)
                .map_err(|e| format!("berkas video tidak bisa disalin: {e}"))?;
        }
        (start, end) => {
            trim_local_segment(input, &out, start, end)?;
        }
    }
    Ok(out)
}

/// Potong berkas lokal dengan ffmpeg. Coba stream-copy dulu (cepat,
/// tanpa kehilangan kualitas); bila container/codec menolak, encode
/// ulang H.264/AAC.
fn trim_local_segment(
    input: &Path,
    out: &Path,
    start: Option<f64>,
    end: Option<f64>,
) -> Result<(), String> {
    let run = |codec: &[&str]| -> Result<std::process::Output, String> {
        let mut command = std::process::Command::new("ffmpeg");
        command.args(["-y", "-v", "error"]);
        if let Some(start) = start {
            command.arg("-ss").arg(format!("{:.3}", start.max(0.0)));
        }
        command.arg("-i").arg(input);
        if let Some(end) = end {
            let duration = match start {
                Some(start) => (end - start).max(0.1),
                None => end.max(0.1),
            };
            command.arg("-t").arg(format!("{duration:.3}"));
        }
        command.args(codec).arg(out);
        command
            .output()
            .map_err(|e| format!("ffmpeg tidak bisa dijalankan: {e}"))
    };
    let copied = run(&["-c", "copy"])?;
    if copied.status.success() && out.is_file() {
        return Ok(());
    }
    let encoded = run(&[
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "18", "-c:a", "aac",
    ])?;
    if encoded.status.success() && out.is_file() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&encoded.stderr);
    let detail = stderr
        .lines()
        .last()
        .unwrap_or("ffmpeg gagal memotong video");
    Err(format!("video lokal gagal dipotong: {detail}"))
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
    ) -> (Result<(), String>, Vec<String>, Vec<DownloadProgress>) {
        let yt_dlp = fake_yt_dlp(dir, behaviour);
        let output = dir.path().join("out.mp4");
        let mut messages = Vec::new();
        let result = download_youtube_segment(
            "https://www.youtube.com/watch?v=gfGSGjh77tw",
            Some("00:00"),
            Some("02:00"),
            &output,
            &yt_dlp,
            std::path::Path::new("ffmpeg"),
            DownloadOptions::default(),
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
        assert!(messages
            .iter()
            .any(|m| matches!(m, DownloadProgress::Message(t) if t.contains("klien web"))));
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
        assert!(messages
            .iter()
            .any(|m| matches!(m, DownloadProgress::Message(t) if t.contains("klien web"))));
        assert!(messages.iter().any(
            |m| matches!(m, DownloadProgress::Message(text) if text.contains("klien android"))
        ));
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
    #[test]
    fn download_percent_parsing() {
        assert_eq!(
            parse_download_percent("[download]  45.2% of 9.74MiB at 1.23MiB/s ETA 00:04"),
            Some(45.2)
        );
        assert_eq!(
            parse_download_percent("[download] 100% of 9.74MiB in 00:00:03"),
            Some(100.0)
        );
        assert_eq!(
            parse_download_percent("[download]   0.0% of ~9.74MiB"),
            Some(0.0)
        );
        assert_eq!(
            parse_download_percent("[download] Destination: out.mp4"),
            None
        );
        assert_eq!(
            parse_download_percent("[Merger] Merging formats into out.mp4"),
            None
        );
        assert_eq!(parse_download_percent(""), None);
    }

    #[test]
    fn optional_time_section_building() {
        assert_eq!(download_section(None, None), None);
        assert_eq!(download_section(Some(""), Some("  ")), None);
        assert_eq!(
            download_section(Some("01:30"), None).as_deref(),
            Some("*01:30-inf")
        );
        assert_eq!(
            download_section(None, Some("02:00")).as_deref(),
            Some("*00:00-02:00")
        );
        assert_eq!(
            download_section(Some("00:30"), Some("02:00")).as_deref(),
            Some("*00:30-02:00")
        );
    }

    #[test]
    fn format_selector_mapping() {
        assert_eq!(format_selector(YoutubeClient::Web, None), WEB_FORMAT_FILTER);
        assert_eq!(
            format_selector(YoutubeClient::Web, Some(720)),
            "bv[ext=mp4][height<=720]+ba[ext=m4a]/b[ext=mp4][height<=720]/bv[height<=720]+ba/b[height<=720]"
        );
        assert!(format_selector(YoutubeClient::Web, Some(1080)).contains("height<=1080"));
        // Fallback android tetap format 18 apa pun pilihan resolusi.
        assert_eq!(
            format_selector(YoutubeClient::Android, Some(1080)),
            ANDROID_FORMAT_FILTER
        );
        assert_eq!(
            format_selector(YoutubeClient::Android, None),
            ANDROID_FORMAT_FILTER
        );
    }
}
