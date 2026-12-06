//! Transcribe a downloaded segment with the app's in-process speech engine.

use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use clipcut_core::Halt;
use clipcut_host::AppDirs;
use clipcut_media::{AudioDecoder, AudioOptions, SampleFormat};
use clipcut_speech::transcribe::{Segment, TranscribeRequest};
use clipcut_speech::{JobStage, Transcriber};

const SAMPLE_RATE: u32 = 16_000;
const BYTES_PER_SECOND: u64 = SAMPLE_RATE as u64 * 2;
static NEXT_AUDIO: AtomicU64 = AtomicU64::new(0);

/// The result of transcribing one segment: the caption count, the timed
/// transcript segments, and the segment duration in seconds.
#[derive(Debug)]
pub struct Transcription {
    /// Number of captions written to the SRT file.
    pub caption_count: usize,
    /// Timed transcript segments, in seconds from the segment start.
    pub segments: Vec<Segment>,
    /// Exact decoded duration of the segment, in seconds.
    pub duration_seconds: f64,
}

/// Extracts the segment audio through FFmpeg into mono 16 kHz PCM16 WAV,
/// then transcribes it with the same model directory and loader as Settings.
/// The returned transcription keeps the timed segments (for the moments
/// step) as well as the caption count written to `srt_path`.
pub fn transcribe_segment(
    input: &Path,
    srt_path: &Path,
    dirs: &AppDirs,
    transcriber: &Transcriber,
    model_id: &str,
    progress: impl FnMut(JobStage) + Send + 'static,
) -> Result<Transcription, String> {
    transcribe_segment_with_language(input, srt_path, dirs, transcriber, model_id, None, progress)
}

/// [`transcribe_segment`] with the spoken language named (a Whisper
/// language code like `"id"` or `"en"`; `None`/blank is auto-detect).
/// Naming it skips Whisper's language detection, which can mishear
/// short or mixed-language audio.
pub fn transcribe_segment_with_language(
    input: &Path,
    srt_path: &Path,
    dirs: &AppDirs,
    transcriber: &Transcriber,
    model_id: &str,
    language: Option<&str>,
    progress: impl FnMut(JobStage) + Send + 'static,
) -> Result<Transcription, String> {
    let audio_path = temporary_audio_path();
    let duration = extract_whisper_wav(input, &audio_path)?;
    let audio = RemoveOnDrop::new(audio_path);
    let request = TranscribeRequest {
        path: audio.path.to_string_lossy().into_owned(),
        audio_stream: None,
        source_start: 0.0,
        window: duration,
        model_id: model_id.to_owned(),
        language: language
            .map(str::trim)
            .filter(|language| !language.is_empty())
            .map(str::to_owned),
    };
    let segments = transcriber
        .transcribe(dirs, &request, progress)
        .map_err(|halt| match halt {
            Halt::Cancelled => "transcription was cancelled".to_owned(),
            Halt::Failed(message) => message,
        })?;
    let caption_count = write_srt(srt_path, &segments)?;
    Ok(Transcription {
        caption_count,
        segments,
        duration_seconds: duration,
    })
}

/// Decodes a media file to mono 16 kHz signed 16-bit PCM in a WAV container.
/// Returns the exact decoded duration in seconds.
pub fn extract_whisper_wav(input: &Path, output: &Path) -> Result<f64, String> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(output)
        .map_err(|error| format!("could not create {}: {error}", output.display()))?;
    let mut cleanup = RemoveOnDrop::new(output.to_path_buf());
    let result = (|| {
        write_wav_header(&mut file, 0)
            .map_err(|error| format!("could not write {}: {error}", output.display()))?;

        let mut decoder = AudioDecoder::open(
            input,
            &AudioOptions {
                rate: SAMPLE_RATE,
                channels: 1,
                format: SampleFormat::I16,
                ..AudioOptions::default()
            },
        )
        .map_err(|error| format!("could not decode audio from {}: {error}", input.display()))?;
        let mut data_bytes = 0_u64;
        while let Some(samples) = decoder
            .next_i16()
            .map_err(|error| format!("could not decode audio from {}: {error}", input.display()))?
        {
            let frame_bytes = u64::try_from(samples.len())
                .ok()
                .and_then(|length| length.checked_mul(2))
                .ok_or_else(|| "decoded audio is too large for a WAV file".to_owned())?;
            data_bytes = data_bytes
                .checked_add(frame_bytes)
                .filter(|length| *length <= u64::from(u32::MAX) - 36)
                .ok_or_else(|| "decoded audio is too large for a WAV file".to_owned())?;
            for sample in samples {
                file.write_all(&sample.to_le_bytes())
                    .map_err(|error| format!("could not write {}: {error}", output.display()))?;
            }
        }

        file.seek(SeekFrom::Start(0))
            .and_then(|_| write_wav_header(&mut file, data_bytes as u32))
            .map_err(|error| format!("could not finish {}: {error}", output.display()))?;
        file.flush()
            .map_err(|error| format!("could not finish {}: {error}", output.display()))?;
        Ok(data_bytes as f64 / BYTES_PER_SECOND as f64)
    })();
    drop(file);
    if result.is_ok() {
        cleanup.keep = true;
    }
    result
}

fn write_wav_header(file: &mut File, data_bytes: u32) -> std::io::Result<()> {
    file.write_all(b"RIFF")?;
    file.write_all(&(36_u32 + data_bytes).to_le_bytes())?;
    file.write_all(b"WAVEfmt ")?;
    file.write_all(&16_u32.to_le_bytes())?;
    file.write_all(&1_u16.to_le_bytes())?;
    file.write_all(&1_u16.to_le_bytes())?;
    file.write_all(&SAMPLE_RATE.to_le_bytes())?;
    file.write_all(&(SAMPLE_RATE * 2).to_le_bytes())?;
    file.write_all(&2_u16.to_le_bytes())?;
    file.write_all(&16_u16.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_bytes.to_le_bytes())
}

fn write_srt(path: &Path, segments: &[Segment]) -> Result<usize, String> {
    let mut output = String::new();
    let mut count = 0;
    for segment in segments {
        if segment.text.trim().is_empty() {
            continue;
        }
        if !segment.start.is_finite() || !segment.end.is_finite() || segment.end < segment.start {
            return Err("transcription returned an invalid caption time".to_owned());
        }
        let start = segment.start.max(0.0);
        let end = segment.end.max(start);
        count += 1;
        output.push_str(&format!(
            "{count}\n{} --> {}\n",
            srt_time(start),
            srt_time(end)
        ));
        for line in segment.text.lines().filter(|line| !line.trim().is_empty()) {
            output.push_str(line);
            output.push('\n');
        }
        output.push('\n');
    }
    std::fs::write(path, output)
        .map_err(|error| format!("could not write captions to {}: {error}", path.display()))?;
    Ok(count)
}

fn srt_time(seconds: f64) -> String {
    let milliseconds = (seconds * 1000.0).round() as u64;
    let (whole_seconds, milliseconds) = (milliseconds / 1000, milliseconds % 1000);
    format!(
        "{:02}:{:02}:{:02},{milliseconds:03}",
        whole_seconds / 3600,
        whole_seconds / 60 % 60,
        whole_seconds % 60
    )
}

fn temporary_audio_path() -> PathBuf {
    let sequence = NEXT_AUDIO.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "clipcut-auto-{}-{sequence}.wav",
        std::process::id()
    ))
}

struct RemoveOnDrop {
    path: PathBuf,
    keep: bool,
}

impl RemoveOnDrop {
    fn new(path: PathBuf) -> Self {
        Self { path, keep: false }
    }
}

impl Drop for RemoveOnDrop {
    fn drop(&mut self) {
        if !self.keep {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Mesin transkripsi yang dipilih pengguna untuk Auto Clip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TranscriptionEngine {
    /// Whisper lokal (perilaku lama, bawaan).
    #[default]
    Whisper,
    /// Gemini lewat API (butuh kunci Gemini di Pengaturan).
    Gemini,
}

impl TranscriptionEngine {
    /// Nama stabil untuk disimpan di preferensi.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Whisper => "whisper",
            Self::Gemini => "gemini",
        }
    }

    /// Baca dari nilai preferensi; nilai tak dikenal kembali ke Whisper.
    pub fn from_pref(value: Option<&str>) -> Self {
        match value {
            Some("gemini") => Self::Gemini,
            _ => Self::Whisper,
        }
    }

    /// Label mesin untuk label tahap progres.
    pub fn label(self) -> &'static str {
        match self {
            Self::Whisper => "Whisper",
            Self::Gemini => "Gemini",
        }
    }
}

/// Panjang maksimum satu potongan audio per permintaan Gemini (detik).
/// WAV 16 kHz mono 16-bit = 32 KB/detik, jadi 5 menit sekitar 9,6 MB
/// mentah (sekitar 12,8 MB base64), di bawah batas inline Gemini.
pub const GEMINI_CHUNK_SECONDS: f64 = 300.0;

/// Rentang potongan audio untuk transkripsi Gemini: daftar
/// `(sampel_awal, sampel_akhir, offset_detik)` yang menutupi seluruh
/// audio tanpa celah. Offset ditambahkan ke cap waktu tiap potongan
/// supaya tetap selaras dengan garis waktu segmen.
pub fn gemini_chunk_ranges(total_samples: usize, sample_rate: u32) -> Vec<(usize, usize, f64)> {
    if total_samples == 0 || sample_rate == 0 {
        return Vec::new();
    }
    let chunk = ((GEMINI_CHUNK_SECONDS * f64::from(sample_rate)).round() as usize).max(1);
    let mut ranges = Vec::new();
    let mut start = 0_usize;
    while start < total_samples {
        let end = (start + chunk).min(total_samples);
        ranges.push((start, end, start as f64 / f64::from(sample_rate)));
        start = end;
    }
    ranges
}

/// Urai JSON transkrip dari Gemini menjadi segmen yang sama dengan
/// hasil Whisper. Menerima `{"segments":[...]}` atau array langsung;
/// tiap segmen punya `start`/`end` (detik, relatif terhadap potongan)
/// dan `text`. `offset_seconds` adalah awal potongan di segmen.
pub fn parse_gemini_transcript(text: &str, offset_seconds: f64) -> Result<Vec<Segment>, String> {
    let cleaned = text
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```")
        .trim_end_matches("```")
        .trim();
    let value: serde_json::Value = serde_json::from_str(cleaned)
        .map_err(|e| format!("transkrip Gemini bukan JSON valid: {e}"))?;
    let items = match &value {
        serde_json::Value::Array(items) => items.clone(),
        serde_json::Value::Object(map) => {
            map.get("segments")
                .and_then(|v| v.as_array())
                .cloned()
                .ok_or_else(|| "transkrip Gemini tidak punya daftar segments".to_string())?
        }
        _ => return Err("transkrip Gemini bukan objek/array JSON".to_string()),
    };
    let mut segments = Vec::new();
    for item in &items {
        let start = item.get("start").and_then(serde_json::Value::as_f64);
        let end = item.get("end").and_then(serde_json::Value::as_f64);
        let body = item
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim();
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        if body.is_empty() || !start.is_finite() || !end.is_finite() {
            continue;
        }
        let start = (start + offset_seconds).max(0.0);
        let end = (end + offset_seconds).max(start + 0.1);
        segments.push(Segment {
            start,
            end,
            text: body.to_string(),
            words: Vec::new(),
        });
    }
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
    Ok(segments)
}

/// Encode base64 standar (dengan padding) tanpa dependensi tambahan.
pub fn base64_encode(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        out.push(TABLE[(b[0] >> 2) as usize] as char);
        out.push(TABLE[(((b[0] & 0x03) << 4) | (b[1] >> 4)) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[(((b[1] & 0x0f) << 2) | (b[2] >> 6)) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(b[2] & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// Bungkus PCM s16le mono 16 kHz menjadi byte WAV lengkap.
fn wav_bytes(pcm: &[u8]) -> Vec<u8> {
    let data_len = u32::try_from(pcm.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    out.extend_from_slice(&2_u16.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

/// Ambil teks dari respons generateContent Gemini.
fn gemini_response_text(body: &serde_json::Value) -> Result<String, String> {
    let parts = body
        .get("candidates")
        .and_then(|v| v.get(0))
        .and_then(|v| v.get("content"))
        .and_then(|v| v.get("parts"))
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| "respons Gemini tidak punya candidates".to_string())?;
    let mut text = String::new();
    for part in parts {
        if let Some(chunk) = part.get("text").and_then(serde_json::Value::as_str) {
            text.push_str(chunk);
        }
    }
    if text.trim().is_empty() {
        return Err("respons Gemini kosong".to_string());
    }
    Ok(text)
}

/// The Gemini transcription prompt. A named language (code or name)
/// is given as a hint; without one the model is told the speech is
/// likely Indonesian, as before.
pub fn gemini_transcribe_prompt(language: Option<&str>) -> String {
    let hint = match language
        .map(str::trim)
        .filter(|language| !language.is_empty())
    {
        Some(language) => {
            format!("The speech is in the language \"{language}\"; transcribe it in that language.")
        }
        None => "The speech is likely Indonesian, possibly mixed with English.".to_owned(),
    };
    format!(
        "Transcribe this audio exactly as spoken. {hint} Keep the original language and wording, do not translate. Return only JSON in this shape: {{\"segments\":[{{\"start\":0.0,\"end\":2.5,\"text\":\"...\"}}]}} where start and end are seconds from the start of this audio clip. Split into short caption-sized segments of at most about 6 seconds each, covering all speech in order."
    )
}

/// Transkripsi satu potongan WAV lewat Gemini.
fn gemini_transcribe_chunk(
    api_key: &str,
    model: &str,
    wav: &[u8],
    offset_seconds: f64,
    language: Option<&str>,
) -> Result<Vec<Segment>, String> {
    let prompt = gemini_transcribe_prompt(language);
    let payload = serde_json::json!({
        "contents": [{"parts": [
            {"text": prompt.as_str()},
            {"inline_data": {"mime_type": "audio/wav", "data": base64_encode(wav)}}
        ]}],
        "generationConfig": {"response_mime_type": "application/json", "temperature": 0.0}
    });
    let url =
        format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
    let agent = ureq::AgentBuilder::new()
        .timeout(std::time::Duration::from_secs(300))
        .build();
    let response = agent
        .post(&url)
        .set("x-goog-api-key", api_key)
        .set("Content-Type", "application/json")
        .send_string(&payload.to_string());
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let detail = response.into_string().unwrap_or_default();
            let detail: String = detail.chars().take(300).collect();
            return Err(format!("Gemini API returned HTTP {code}: {detail}"));
        }
        Err(error) => return Err(format!("Failed to reach the Gemini API: {error}")),
    };
    let text = response
        .into_string()
        .map_err(|e| format!("respons Gemini tidak terbaca: {e}"))?;
    let body: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("respons Gemini bukan JSON: {e}"))?;
    parse_gemini_transcript(&gemini_response_text(&body)?, offset_seconds)
}

/// Transkripsi segmen lewat Gemini: ekstrak audio 16 kHz mono yang sama
/// dengan jalur Whisper, kirim per potongan sekitar 5 menit dengan
/// offset cap waktu, lalu tulis SRT di samping segmen seperti biasa.
pub fn transcribe_segment_gemini(
    input: &Path,
    srt_path: &Path,
    api_key: &str,
    model: Option<&str>,
) -> Result<Transcription, String> {
    transcribe_segment_gemini_with_language(input, srt_path, api_key, model, None)
}

/// [`transcribe_segment_gemini`] with the spoken language named as a
/// prompt hint (`None`/blank keeps the likely-Indonesian default).
pub fn transcribe_segment_gemini_with_language(
    input: &Path,
    srt_path: &Path,
    api_key: &str,
    model: Option<&str>,
    language: Option<&str>,
) -> Result<Transcription, String> {
    let model =
        clipcut_speech::tts::normalize_gemini_model(model, crate::moments::DEFAULT_GEMINI_MODEL);
    if api_key.trim().is_empty() {
        return Err("kunci API Gemini belum diisi di Pengaturan > Auto Clip".to_string());
    }
    let wav_path = temporary_audio_path();
    let duration_seconds = extract_whisper_wav(input, &wav_path)?;
    let _cleanup = RemoveOnDrop::new(wav_path.clone());
    let bytes = std::fs::read(&wav_path)
        .map_err(|e| format!("audio hasil ekstraksi tidak terbaca: {e}"))?;
    let pcm = bytes.get(44..).unwrap_or(&[]);
    let total_samples = pcm.len() / 2;
    let mut segments = Vec::new();
    for (start, end, offset) in gemini_chunk_ranges(total_samples, SAMPLE_RATE) {
        let chunk = wav_bytes(&pcm[start * 2..end * 2]);
        segments.extend(gemini_transcribe_chunk(
            api_key.trim(),
            &model,
            &chunk,
            offset,
            language,
        )?);
    }
    segments.sort_by(|a, b| a.start.total_cmp(&b.start));
    if segments.is_empty() {
        return Err("Gemini tidak menemukan ucapan di segmen ini".to_string());
    }
    let caption_count = write_srt(srt_path, &segments)?;
    Ok(Transcription {
        caption_count,
        segments,
        duration_seconds,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_segment(start: f64, end: f64, text: &str) -> Segment {
        Segment {
            start,
            end,
            text: text.to_owned(),
            words: Vec::new(),
        }
    }

    #[test]
    fn writes_srt_compatible_timed_captions() {
        let scratch = tempfile::tempdir().expect("scratch");
        let path = scratch.path().join("captions.srt");
        let count = write_srt(
            &path,
            &[
                sample_segment(1.234, 2.5, "Hello\nworld"),
                sample_segment(3.0, 3.5, "  "),
            ],
        )
        .expect("writes captions");

        assert_eq!(count, 1);
        assert_eq!(
            std::fs::read_to_string(path).expect("reads captions"),
            "1\n00:00:01,234 --> 00:00:02,500\nHello\nworld\n\n"
        );
    }

    #[test]
    fn refuses_invalid_caption_times() {
        let scratch = tempfile::tempdir().expect("scratch");
        let path = scratch.path().join("captions.srt");
        assert!(write_srt(&path, &[sample_segment(2.0, 1.0, "backwards")]).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn extracted_wav_is_mono_16khz_pcm16() {
        let scratch = tempfile::tempdir().expect("scratch");
        let input = scratch.path().join("source.wav");
        let output = scratch.path().join("speech.wav");
        let mut source = File::create(&input).expect("creates source");
        let samples = [12_i16, -12_i16].repeat(800);
        source.write_all(b"RIFF").expect("writes RIFF");
        source
            .write_all(&(36_u32 + (samples.len() * 2) as u32).to_le_bytes())
            .expect("writes RIFF size");
        source.write_all(b"WAVEfmt ").expect("writes format");
        source
            .write_all(&16_u32.to_le_bytes())
            .expect("writes format size");
        source
            .write_all(&1_u16.to_le_bytes())
            .expect("writes PCM format");
        source
            .write_all(&2_u16.to_le_bytes())
            .expect("writes channels");
        source
            .write_all(&8_000_u32.to_le_bytes())
            .expect("writes sample rate");
        source
            .write_all(&32_000_u32.to_le_bytes())
            .expect("writes byte rate");
        source
            .write_all(&4_u16.to_le_bytes())
            .expect("writes block align");
        source
            .write_all(&16_u16.to_le_bytes())
            .expect("writes bit depth");
        source.write_all(b"data").expect("writes data marker");
        source
            .write_all(&((samples.len() * 2) as u32).to_le_bytes())
            .expect("writes data size");
        for sample in samples {
            source
                .write_all(&sample.to_le_bytes())
                .expect("writes source samples");
        }
        source.flush().expect("flushes source");

        let duration = extract_whisper_wav(&input, &output).expect("extracts audio");
        let extracted = std::fs::read(output).expect("reads extracted audio");
        assert!((duration - 0.1).abs() < 0.01);
        assert_eq!(&extracted[20..22], &1_u16.to_le_bytes());
        assert_eq!(&extracted[22..24], &1_u16.to_le_bytes());
        assert_eq!(&extracted[24..28], &SAMPLE_RATE.to_le_bytes());
        assert_eq!(&extracted[34..36], &16_u16.to_le_bytes());
        assert_eq!(
            u32::from_le_bytes(extracted[40..44].try_into().expect("data size")),
            extracted.len() as u32 - 44
        );
    }

    #[test]
    fn gemini_transcript_parses_segments_with_offset() {
        let text = r#"{"segments":[{"start":1.0,"end":3.5,"text":" halo dunia "},{"start":4.0,"end":5.0,"text":""},{"start":6.0,"end":6.0,"text":"kedua"}]}"#;
        let segments = parse_gemini_transcript(text, 300.0).unwrap();
        assert_eq!(segments.len(), 2);
        assert_eq!(segments[0].start, 301.0);
        assert_eq!(segments[0].end, 303.5);
        assert_eq!(segments[0].text, "halo dunia");
        assert!(segments[0].words.is_empty());
        assert_eq!(segments[1].start, 306.0);
        assert!(segments[1].end > segments[1].start);
    }

    #[test]
    fn gemini_transcript_accepts_bare_array_and_fences() {
        let text = "```json\n[{\"start\":0,\"end\":1,\"text\":\"satu\"}]\n```";
        let segments = parse_gemini_transcript(text, 0.0).unwrap();
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].text, "satu");
        assert!(parse_gemini_transcript("bukan json", 0.0).is_err());
    }

    #[test]
    fn gemini_chunk_ranges_cover_audio_with_offsets() {
        assert!(gemini_chunk_ranges(0, 16_000).is_empty());
        let ranges = gemini_chunk_ranges(16_000 * 720, 16_000);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0], (0, 16_000 * 300, 0.0));
        assert_eq!(ranges[1].2, 300.0);
        assert_eq!(ranges[2], (16_000 * 600, 16_000 * 720, 600.0));
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
        }
    }

    #[test]
    fn base64_encode_matches_known_values() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"hello world"), "aGVsbG8gd29ybGQ=");
    }

    #[test]
    fn gemini_prompt_carries_the_language_hint() {
        let named = gemini_transcribe_prompt(Some("en"));
        assert!(named.contains("\"en\""), "{named}");
        assert!(!named.contains("likely Indonesian"));
        let auto = gemini_transcribe_prompt(None);
        assert!(auto.contains("likely Indonesian"));
        assert_eq!(gemini_transcribe_prompt(Some("  ")), auto);
    }

    #[test]
    fn transcription_engine_pref_round_trip() {
        assert_eq!(TranscriptionEngine::default(), TranscriptionEngine::Whisper);
        assert_eq!(
            TranscriptionEngine::from_pref(Some("gemini")),
            TranscriptionEngine::Gemini
        );
        assert_eq!(
            TranscriptionEngine::from_pref(Some("lain")),
            TranscriptionEngine::Whisper
        );
        assert_eq!(TranscriptionEngine::Gemini.as_str(), "gemini");
    }
}
