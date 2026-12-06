//! Pilih momen terbaik dari transkrip segmen dengan Gemini.
//!
//! Langkah ketiga pipeline clip.auto: setelah transkripsi Whisper,
//! transkrip berstempel waktu dikirim ke Gemini, dan Gemini mengembalikan
//! daftar momen (awal/akhir dalam detik, judul, alasan, skor).
//!
//! The API key is never written in code: it is read from Settings first,
//! else from the CLIPCUT_GEMINI_API_KEY environment variable. Without a
//! key, this stage fails with a clear message. All API calls here are
//! synchronous, following this crate's rule (threads, not async).

use std::path::Path;
use std::time::Duration;

use clipcut_speech::transcribe::Segment;
use serde::{Deserialize, Serialize};

/// Model Gemini bawaan untuk memilih momen dan transkripsi, dipakai
/// bila Pengaturan tidak menyebut model lain. gemini-2.5-flash sudah
/// ditutup untuk pengguna baru (HTTP 404), jadi bawaannya model yang
/// menggantikannya.
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";

/// Environment variable tempat kunci API Gemini dibaca.
pub const GEMINI_API_KEY_ENV: &str = "CLIPCUT_GEMINI_API_KEY";

/// Batas waktu satu pemanggilan Gemini.
const GEMINI_TIMEOUT: Duration = Duration::from_secs(120);

/// Jumlah momen terbanyak yang diminta dari Gemini.
const MAX_MOMENTS: usize = 10;

const GEMINI_API_BASE: &str = "https://generativelanguage.googleapis.com/v1beta/models";

/// Satu momen terbaik dari segmen: potongan waktu dalam detik, beserta
/// judul dan alasan singkat dalam Bahasa Indonesia, dan skor 0..=1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    /// Awal momen, dalam detik dari awal segmen.
    pub start: f64,
    /// Akhir momen, dalam detik dari awal segmen.
    pub end: f64,
    /// Judul singkat momen, Bahasa Indonesia.
    #[serde(default)]
    pub title: String,
    /// Alasan singkat kenapa momen ini dipilih, Bahasa Indonesia.
    #[serde(default)]
    pub reason: String,
    /// Skor 0..=1; makin tinggi makin layak dijadikan klip.
    #[serde(default)]
    pub score: f32,
}

/// The Gemini API key to use: the key from Settings first, else the
/// `CLIPCUT_GEMINI_API_KEY` environment variable. A blank Settings key
/// counts as no key. The key is never logged.
pub fn gemini_api_key_from(settings_key: Option<&str>) -> Result<String, String> {
    clipcut_speech::tts::resolve_gemini_api_key(settings_key)
}

/// The Gemini API key from the `CLIPCUT_GEMINI_API_KEY` environment
/// variable. Prefer [`gemini_api_key_from`] when the Settings key is known.
pub fn gemini_api_key() -> Result<String, String> {
    gemini_api_key_from(None)
}

/// Format detik sebagai mm:ss.mmm untuk baris transkrip di prompt.
fn format_timestamp(seconds: f64) -> String {
    let seconds = seconds.max(0.0);
    let minutes = (seconds / 60.0).floor() as u64;
    let rest = seconds - minutes as f64 * 60.0;
    format!("{minutes:02}:{rest:06.3}")
}

/// Susun prompt Bahasa Indonesia untuk Gemini dari transkrip berstempel
/// waktu. Prompt meminta momen terbaik sebagai array JSON, dengan waktu
/// dalam detik.
pub fn build_moments_prompt(segments: &[Segment], duration_seconds: f64) -> String {
    let mut prompt = String::new();
    prompt.push_str("Kamu adalah editor video yang memilih momen terbaik dari sebuah video.\n");
    prompt.push_str("Di bawah ini adalah transkrip ucapan dalam Bahasa Indonesia, lengkap dengan stempel waktu.\n");
    prompt.push_str(&format!(
        "Durasi segmen: {duration_seconds:.1} detik. Pilih maksimal {MAX_MOMENTS} momen terbaik yang paling menarik, lucu, informatif, atau emosional, masing-masing berdurasi 5 sampai 60 detik.\n"
    ));
    prompt.push_str("Balas HANYA dengan array JSON, tanpa penjelasan lain. Setiap momen adalah objek dengan kunci:\n");
    prompt.push_str("- \"start\": awal momen dalam detik (angka, boleh desimal)\n");
    prompt.push_str("- \"end\": akhir momen dalam detik (angka, boleh desimal)\n");
    prompt.push_str("- \"title\": judul singkat momen dalam Bahasa Indonesia\n");
    prompt
        .push_str("- \"reason\": alasan singkat dalam Bahasa Indonesia kenapa momen ini dipilih\n");
    prompt.push_str("- \"score\": skor 0 sampai 1, makin tinggi makin layak dijadikan klip\n");
    prompt.push_str(
        "Waktu harus berada di dalam durasi segmen dan start harus lebih kecil dari end.\n\n",
    );
    prompt.push_str("Transkrip:\n");
    for segment in segments {
        prompt.push_str(&format!(
            "[{} - {}] {}\n",
            format_timestamp(segment.start),
            format_timestamp(segment.end),
            segment.text.trim()
        ));
    }
    prompt
}

/// Buang pagar kode Markdown (```json ... ```) dari jawaban model.
/// Gemini kadang membungkus JSON dengan pagar walau diminta JSON mentah.
fn strip_code_fences(text: &str) -> &str {
    let text = text.trim();
    let text = text.strip_prefix("```").unwrap_or(text);
    let text = text.strip_prefix("json").unwrap_or(text);
    let text = text.strip_prefix("JSON").unwrap_or(text);
    let text = text.trim_start();
    let text = text.strip_suffix("```").unwrap_or(text);
    text.trim()
}

/// Validasi momen terhadap batas segmen: jepit start/end ke
/// [0, duration], buang momen yang di luar batas, negatif, atau
/// terbalik (start >= end), dan jepit skor ke 0..=1. Hasil diurutkan
/// berdasarkan waktu mulai.
pub fn validate_moments(moments: Vec<Moment>, duration_seconds: f64) -> Vec<Moment> {
    if !duration_seconds.is_finite() || duration_seconds <= 0.0 {
        return Vec::new();
    }
    let mut valid: Vec<Moment> = moments
        .into_iter()
        .filter(|moment| moment.start.is_finite() && moment.end.is_finite())
        .map(|mut moment| {
            moment.start = moment.start.clamp(0.0, duration_seconds);
            moment.end = moment.end.clamp(0.0, duration_seconds);
            moment.score = moment.score.clamp(0.0, 1.0);
            moment
        })
        .filter(|moment| moment.start < moment.end)
        .collect();
    valid.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    valid
}

/// Parse jawaban Gemini menjadi daftar momen yang sudah divalidasi.
/// Menerima array JSON langsung, atau objek dengan kunci moments.
pub fn parse_moments_response(text: &str, duration_seconds: f64) -> Result<Vec<Moment>, String> {
    let json = strip_code_fences(text);
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("Gemini returned invalid JSON: {error}"))?;
    let array = match &value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(map) => match map.get("moments") {
            Some(serde_json::Value::Array(items)) => items,
            _ => return Err("Gemini returned JSON without a moments array".to_owned()),
        },
        _ => return Err("Gemini returned JSON without a moments array".to_owned()),
    };
    let mut moments = Vec::with_capacity(array.len());
    for item in array {
        let moment: Moment = serde_json::from_value(item.clone())
            .map_err(|error| format!("Gemini returned a moment in an unexpected shape: {error}"))?;
        moments.push(moment);
    }
    Ok(validate_moments(moments, duration_seconds))
}

/// Kirim prompt ke Gemini dan kembalikan teks jawaban pertama.
/// Kunci API dikirim lewat header x-goog-api-key, bukan di URL, supaya
/// tidak muncul di log.
fn fetch_gemini(prompt: &str, api_key: &str, model: Option<&str>) -> Result<String, String> {
    let model = clipcut_speech::tts::normalize_gemini_model(model, DEFAULT_GEMINI_MODEL);
    let url = format!("{GEMINI_API_BASE}/{model}:generateContent");
    let body = serde_json::json!({
        "contents": [{ "parts": [{ "text": prompt }] }],
        "generationConfig": {
            "responseMimeType": "application/json",
            "temperature": 0.3,
        },
    });
    let agent = ureq::AgentBuilder::new().timeout(GEMINI_TIMEOUT).build();
    let response = agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("x-goog-api-key", api_key)
        .send_string(&body.to_string());
    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            let detail = response.into_string().unwrap_or_default();
            let detail: String = detail.chars().take(300).collect();
            return Err(format!("Gemini API returned HTTP {code}: {detail}"));
        }
        Err(error) => {
            return Err(format!("Failed to reach the Gemini API: {error}"));
        }
    };
    let text = response
        .into_string()
        .map_err(|error| format!("Failed to read the Gemini response: {error}"))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|error| format!("Gemini returned invalid JSON: {error}"))?;
    let text = value
        .get("candidates")
        .and_then(|candidates| candidates.as_array())
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("content"))
        .and_then(|content| content.get("parts"))
        .and_then(|parts| parts.as_array())
        .and_then(|parts| parts.first())
        .and_then(|part| part.get("text"))
        .and_then(|text| text.as_str())
        .ok_or_else(|| {
            "Gemini returned no text: the response had no candidates (the prompt may have been blocked)".to_owned()
        })?;
    Ok(text.to_owned())
}

/// Pick the best moments from the transcript with Gemini.
///
/// Reads the key from Settings first, else from CLIPCUT_GEMINI_API_KEY,
/// and fails with a clear message when no key is set. Do not call without
/// a key.
pub fn pick_moments(
    segments: &[Segment],
    duration_seconds: f64,
    settings_key: Option<&str>,
    model: Option<&str>,
) -> Result<Vec<Moment>, String> {
    let api_key = gemini_api_key_from(settings_key)?;
    pick_moments_with(segments, duration_seconds, |prompt| {
        fetch_gemini(prompt, &api_key, model)
    })
}

/// Pilih momen dari transkrip, memakai fetch untuk memanggil Gemini.
/// fetch menerima prompt dan mengembalikan teks jawaban model. Dipisah
/// supaya unit test bisa memakai jawaban palsu tanpa memanggil API.
pub fn pick_moments_with(
    segments: &[Segment],
    duration_seconds: f64,
    fetch: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Vec<Moment>, String> {
    if segments.is_empty() {
        return Ok(Vec::new());
    }
    let prompt = build_moments_prompt(segments, duration_seconds);
    let text = fetch(&prompt)?;
    parse_moments_response(&text, duration_seconds)
}

/// Prompt for [`pick_moments_with_options`]: the focus text, clip
/// count and duration bounds from the dialog, in the prompt itself
/// (they are also enforced afterwards by [`enforce_moments`], because
/// models drift).
pub fn build_moments_prompt_with_options(
    segments: &[Segment],
    duration_seconds: f64,
    options: &crate::options::ClipOptions,
) -> String {
    let options = options.clone().sanitized();
    let mut prompt = String::new();
    prompt.push_str("Kamu adalah editor video yang memilih momen terbaik dari sebuah video.\n");
    prompt.push_str("Di bawah ini adalah transkrip ucapan lengkap dengan stempel waktu.\n");
    prompt.push_str(&format!(
        "Durasi segmen: {duration_seconds:.1} detik. Pilih tepat {} momen terbaik, masing-masing berdurasi {:.0} sampai {:.0} detik.\n",
        options.clip_count, options.min_clip_seconds, options.max_clip_seconds
    ));
    let focus = options.focus_prompt.trim();
    if focus.is_empty() {
        prompt.push_str(
            "Pilih momen yang paling berpotensi viral: menarik, lucu, informatif, atau emosional, dengan pembuka yang langsung menarik perhatian.\n",
        );
    } else {
        prompt.push_str(&format!(
            "Fokus pencarian momen dari pengguna: {focus}\nPilih hanya momen yang sesuai fokus itu; momen di luar fokus jangan dipilih walau menarik.\n"
        ));
    }
    if options.compilation {
        prompt.push_str(
            "Momen-momen ini akan digabung menjadi satu klip kompilasi, jadi pilih momen yang saling melengkapi dan urutannya enak ditonton berurutan.\n",
        );
    }
    prompt.push_str("Balas HANYA dengan array JSON, tanpa penjelasan lain. Setiap momen adalah objek dengan kunci:\n");
    prompt.push_str("- \"start\": awal momen dalam detik (angka, boleh desimal)\n");
    prompt.push_str("- \"end\": akhir momen dalam detik (angka, boleh desimal)\n");
    prompt.push_str("- \"title\": judul singkat momen dalam Bahasa Indonesia\n");
    prompt
        .push_str("- \"reason\": alasan singkat dalam Bahasa Indonesia kenapa momen ini dipilih\n");
    prompt.push_str("- \"score\": skor 0 sampai 1, makin tinggi makin layak dijadikan klip\n");
    prompt.push_str(
        "Waktu harus berada di dalam durasi segmen dan start harus lebih kecil dari end. Momen tidak boleh tumpang tindih.\n\n",
    );
    prompt.push_str("Transkrip:\n");
    for segment in segments {
        prompt.push_str(&format!(
            "[{} - {}] {}\n",
            format_timestamp(segment.start),
            format_timestamp(segment.end),
            segment.text.trim()
        ));
    }
    prompt
}

/// Enforce the dialog's clip count and duration bounds on whatever
/// the model returned: keep the best-scored `clip_count` moments,
/// trim over-long ones to `max_clip_seconds`, extend short ones
/// toward `min_clip_seconds` (forward first, then backward), and drop
/// moments that mostly overlap a better one. When the whole segment
/// is shorter than the minimum, moments are kept as they are — there
/// is nothing to extend into. Result is in time order.
pub fn enforce_moments(
    moments: Vec<Moment>,
    duration_seconds: f64,
    options: &crate::options::ClipOptions,
) -> Vec<Moment> {
    let options = options.clone().sanitized();
    let mut moments = validate_moments(moments, duration_seconds);
    moments.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Moment> = Vec::new();
    for mut moment in moments {
        if kept.len() >= options.clip_count {
            break;
        }
        if moment.end - moment.start > options.max_clip_seconds {
            moment.end = moment.start + options.max_clip_seconds;
        }
        if moment.end - moment.start < options.min_clip_seconds
            && duration_seconds >= options.min_clip_seconds
        {
            moment.end = (moment.start + options.min_clip_seconds).min(duration_seconds);
            if moment.end - moment.start < options.min_clip_seconds {
                moment.start = (moment.end - options.min_clip_seconds).max(0.0);
            }
        }
        // Mostly the same stretch as a better moment: drop it.
        let overlaps_better = kept.iter().any(|other| {
            let overlap = (moment.end.min(other.end) - moment.start.max(other.start)).max(0.0);
            let shorter = (moment.end - moment.start).min(other.end - other.start);
            shorter > 0.0 && overlap / shorter > 0.5
        });
        if !overlaps_better {
            kept.push(moment);
        }
    }
    kept.sort_by(|a, b| a.start.total_cmp(&b.start));
    kept
}

/// Pick moments with the batch-6 options through any provider.
/// `api_key` is the provider's key from Settings (never logged);
/// an empty `model` uses the provider default. The compilation flag
/// is honoured by the project builder, not here: the same moments
/// come back either way, only their arrangement differs.
pub fn pick_moments_with_options(
    segments: &[Segment],
    duration_seconds: f64,
    provider: crate::options::AiProvider,
    api_key: &str,
    model: &str,
    options: &crate::options::ClipOptions,
) -> Result<Vec<Moment>, String> {
    pick_moments_options_with(segments, duration_seconds, options, |prompt| {
        crate::provider::chat_completion(provider, api_key, model, prompt)
    })
}

/// [`pick_moments_with_options`] with the provider call injected, so
/// tests can stub the model reply.
pub fn pick_moments_options_with(
    segments: &[Segment],
    duration_seconds: f64,
    options: &crate::options::ClipOptions,
    fetch: impl FnOnce(&str) -> Result<String, String>,
) -> Result<Vec<Moment>, String> {
    if segments.is_empty() {
        return Ok(Vec::new());
    }
    let prompt = build_moments_prompt_with_options(segments, duration_seconds, options);
    let text = fetch(&prompt)?;
    let moments = parse_moments_response(&text, duration_seconds)?;
    Ok(enforce_moments(moments, duration_seconds, options))
}

/// Segments per translation request: enough context for natural
/// lines, small enough that one reply stays reliable.
const TRANSLATE_CHUNK: usize = 40;

/// Prompt asking for subtitle lines translated to `target_language`
/// (a language code or name, as the dialog holds it), as a JSON array
/// of `{"i": index, "text": "..."}` so lines map back exactly.
pub fn build_translation_prompt(texts: &[&str], target_language: &str) -> String {
    let mut prompt = format!(
        "Terjemahkan baris subtitle berikut ke bahasa {target_language}. Pertahankan makna dan nada aslinya, buat singkat seperti subtitle. Balas HANYA dengan array JSON berisi objek {{\"i\": nomor baris, \"text\": hasil terjemahan}}, satu objek per baris, tanpa penjelasan lain.\n\n"
    );
    for (index, text) in texts.iter().enumerate() {
        prompt.push_str(&format!("{index}: {}\n", text.trim()));
    }
    prompt
}

/// Parse a translation reply into texts by line index. Lines the
/// model skipped come back as `None` so the caller keeps the
/// original instead of losing a caption.
pub fn parse_translation_response(
    text: &str,
    expected: usize,
) -> Result<Vec<Option<String>>, String> {
    let json = strip_code_fences(text);
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|error| format!("translation returned invalid JSON: {error}"))?;
    let array = match &value {
        serde_json::Value::Array(items) => items,
        serde_json::Value::Object(map) => {
            match map.get("lines").or_else(|| map.get("translations")) {
                Some(serde_json::Value::Array(items)) => items,
                _ => return Err("translation returned JSON without a lines array".to_owned()),
            }
        }
        _ => return Err("translation returned JSON without a lines array".to_owned()),
    };
    let mut lines: Vec<Option<String>> = vec![None; expected];
    for (position, item) in array.iter().enumerate() {
        // Accept {"i": n, "text": "..."} and plain strings in order.
        let (index, text) = match item {
            serde_json::Value::Object(map) => {
                let index = map
                    .get("i")
                    .or_else(|| map.get("index"))
                    .and_then(|index| index.as_u64())
                    .map(|index| index as usize)
                    .unwrap_or(position);
                let text = map.get("text").and_then(|text| text.as_str());
                (index, text)
            }
            serde_json::Value::String(text) => (position, Some(text.as_str())),
            _ => continue,
        };
        if let (Some(slot), Some(text)) = (lines.get_mut(index), text) {
            let text = text.trim();
            if !text.is_empty() {
                *slot = Some(text.to_owned());
            }
        }
    }
    Ok(lines)
}

/// Translate subtitle segments to `target_language` through a
/// provider, preserving every timing. Word timings are cleared:
/// they belong to the original words, and the caption builder
/// re-estimates them evenly over each segment. Lines the model
/// skips keep their original text.
pub fn translate_segments(
    segments: &[Segment],
    target_language: &str,
    provider: crate::options::AiProvider,
    api_key: &str,
    model: &str,
) -> Result<Vec<Segment>, String> {
    translate_segments_with(segments, target_language, |prompt| {
        crate::provider::chat_completion(provider, api_key, model, prompt)
    })
}

/// [`translate_segments`] with the provider call injected for tests.
pub fn translate_segments_with(
    segments: &[Segment],
    target_language: &str,
    mut fetch: impl FnMut(&str) -> Result<String, String>,
) -> Result<Vec<Segment>, String> {
    if target_language.trim().is_empty() || segments.is_empty() {
        return Ok(segments.to_vec());
    }
    let mut translated = Vec::with_capacity(segments.len());
    for chunk in segments.chunks(TRANSLATE_CHUNK) {
        let texts: Vec<&str> = chunk.iter().map(|segment| segment.text.as_str()).collect();
        let prompt = build_translation_prompt(&texts, target_language.trim());
        let reply = fetch(&prompt)?;
        let lines = parse_translation_response(&reply, chunk.len())?;
        for (segment, line) in chunk.iter().zip(lines) {
            translated.push(Segment {
                start: segment.start,
                end: segment.end,
                text: line.unwrap_or_else(|| segment.text.clone()),
                words: Vec::new(),
            });
        }
    }
    Ok(translated)
}

/// Tulis momen sebagai JSON ke path, di sebelah file SRT.
pub fn save_moments(path: &Path, moments: &[Moment]) -> Result<(), String> {
    let json = serde_json::to_string_pretty(moments)
        .map_err(|error| format!("Failed to encode moments as JSON: {error}"))?;
    let path_display = path.to_string_lossy();
    std::fs::write(path, json)
        .map_err(|error| format!("Failed to write moments to {path_display}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn segment(start: f64, end: f64, text: &str) -> Segment {
        Segment {
            start,
            end,
            text: text.to_owned(),
            words: Vec::new(),
        }
    }

    fn two_segments() -> Vec<Segment> {
        vec![
            segment(1.5, 4.0, "Halo semua, selamat datang di video ini."),
            segment(10.0, 15.5, "Ini bagian paling lucu dari videonya."),
        ]
    }

    const RESPONSE: &str = r#"[{"start": 1.5, "end": 4.0, "title": "Pembuka", "reason": "Sapaan yang hangat", "score": 0.9}, {"start": 10.0, "end": 15.5, "title": "Bagian lucu", "reason": "Paling menghibur", "score": 0.8}]"#;

    #[test]
    fn prompt_includes_timestamps_and_asks_for_json_seconds() {
        let prompt = build_moments_prompt(&two_segments(), 60.0);
        assert!(prompt.contains("[00:01.500 - 00:04.000] Halo semua, selamat datang di video ini."));
        assert!(prompt.contains("[00:10.000 - 00:15.500] Ini bagian paling lucu dari videonya."));
        assert!(prompt.contains("array JSON"));
        assert!(prompt.contains("detik"));
    }

    #[test]
    fn parses_plain_json_array() {
        let moments = pick_moments_with(&two_segments(), 60.0, |_| Ok(RESPONSE.to_owned()))
            .expect("stubbed response should parse");
        assert_eq!(moments.len(), 2);
        assert_eq!(moments[0].title, "Pembuka");
        assert_eq!(moments[0].start, 1.5);
        assert_eq!(moments[0].end, 4.0);
        assert_eq!(moments[1].score, 0.8);
    }

    #[test]
    fn parses_fenced_json_response() {
        let fenced = format!("```json\n{RESPONSE}\n```");
        let moments = pick_moments_with(&two_segments(), 60.0, |_| Ok(fenced))
            .expect("fenced response should parse");
        assert_eq!(moments.len(), 2);
        assert_eq!(moments[1].title, "Bagian lucu");
    }

    #[test]
    fn parses_object_with_moments_key() {
        let wrapped = format!("{{\"moments\": {RESPONSE}}}");
        let moments = pick_moments_with(&two_segments(), 60.0, |_| Ok(wrapped))
            .expect("wrapped response should parse");
        assert_eq!(moments.len(), 2);
    }

    #[test]
    fn clamps_and_drops_out_of_range_moments() {
        let text = r#"[{"start": -5.0, "end": 999.0, "title": "Terlalu lebar", "reason": "Dijepit", "score": 1.5}, {"start": 50.0, "end": 40.0, "title": "Terbalik", "reason": "Dibuang", "score": 0.5}, {"start": 20.0, "end": 20.0, "title": "Nol", "reason": "Dibuang", "score": 0.5}, {"start": 30.0, "end": 45.0, "title": "Bagus", "reason": "Disimpan", "score": 0.7}]"#;
        let moments = parse_moments_response(text, 60.0).expect("response should parse");
        assert_eq!(moments.len(), 2);
        assert_eq!(moments[0].start, 0.0);
        assert_eq!(moments[0].end, 60.0);
        assert_eq!(moments[0].score, 1.0);
        assert_eq!(moments[1].title, "Bagus");
    }

    #[test]
    fn never_emits_negative_or_inverted_ranges() {
        let text = r#"[{"start": -100.0, "end": -1.0, "title": "Negatif", "reason": "Dibuang", "score": 0.5}, {"start": 59.0, "end": 61.0, "title": "Ujung", "reason": "Dijepit", "score": 0.5}]"#;
        let moments = parse_moments_response(text, 60.0).expect("response should parse");
        assert_eq!(moments.len(), 1);
        assert!(moments[0].start >= 0.0);
        assert!(moments[0].end <= 60.0);
        assert!(moments[0].start < moments[0].end);
    }

    #[test]
    fn empty_transcript_needs_no_api_call() {
        let moments = pick_moments_with(&[], 60.0, |_| {
            panic!("fetch must not be called for an empty transcript")
        })
        .expect("empty transcript should return no moments");
        assert!(moments.is_empty());
    }

    #[test]
    fn fetch_error_is_propagated() {
        let error = pick_moments_with(&two_segments(), 60.0, |_| Err("jaringan putus".to_owned()))
            .expect_err("fetch error should fail");
        assert!(error.contains("jaringan putus"));
    }

    #[test]
    fn invalid_json_fails() {
        let error =
            parse_moments_response("bukan json", 60.0).expect_err("invalid JSON should fail");
        assert!(error.contains("invalid JSON"));
    }

    #[test]
    fn missing_api_key_fails_with_clear_error() {
        let saved = std::env::var(GEMINI_API_KEY_ENV).ok();
        unsafe { std::env::remove_var(GEMINI_API_KEY_ENV) };
        let error =
            pick_moments(&two_segments(), 60.0, None, None).expect_err("missing key should fail");
        if let Some(key) = saved {
            unsafe { std::env::set_var(GEMINI_API_KEY_ENV, key) };
        }
        assert!(error.contains(GEMINI_API_KEY_ENV));
    }

    #[test]
    fn settings_key_is_preferred() {
        assert_eq!(
            gemini_api_key_from(Some(" settings-key ")),
            Ok("settings-key".to_owned())
        );
        assert_eq!(
            gemini_api_key_from(Some("settings-key")),
            Ok("settings-key".to_owned())
        );
    }

    #[test]
    fn api_key_falls_back_to_the_environment() {
        let saved = std::env::var(GEMINI_API_KEY_ENV).ok();
        unsafe { std::env::set_var(GEMINI_API_KEY_ENV, "env-key") };
        assert_eq!(gemini_api_key_from(None), Ok("env-key".to_owned()));
        assert_eq!(gemini_api_key_from(Some(" ")), Ok("env-key".to_owned()));
        unsafe { std::env::remove_var(GEMINI_API_KEY_ENV) };
        assert!(gemini_api_key_from(None).is_err());
        if let Some(key) = saved {
            unsafe { std::env::set_var(GEMINI_API_KEY_ENV, key) };
        }
    }

    fn options() -> crate::options::ClipOptions {
        crate::options::ClipOptions {
            focus_prompt: "momen dia marah".to_owned(),
            clip_count: 2,
            min_clip_seconds: 30.0,
            max_clip_seconds: 60.0,
            ..crate::options::ClipOptions::default()
        }
    }

    #[test]
    fn options_prompt_carries_focus_count_and_duration() {
        let prompt = build_moments_prompt_with_options(&two_segments(), 600.0, &options());
        assert!(prompt.contains("momen dia marah"), "{prompt}");
        assert!(prompt.contains("tepat 2 momen"), "{prompt}");
        assert!(prompt.contains("30 sampai 60 detik"), "{prompt}");
        let viral = build_moments_prompt_with_options(
            &two_segments(),
            600.0,
            &crate::options::ClipOptions::default(),
        );
        assert!(viral.contains("viral"), "{viral}");
    }

    #[test]
    fn enforce_trims_extends_drops_and_keeps_the_best() {
        let moment = |start: f64, end: f64, score: f32| Moment {
            start,
            end,
            title: format!("{start}"),
            reason: String::new(),
            score,
        };
        let kept = enforce_moments(
            vec![
                moment(0.0, 200.0, 0.9),   // trimmed to 60
                moment(300.0, 310.0, 0.8), // extended to 30
                moment(10.0, 50.0, 0.7),   // overlaps the best: dropped
                moment(500.0, 545.0, 0.6), // over the count of 2: dropped
            ],
            600.0,
            &options(),
        );
        assert_eq!(kept.len(), 2);
        assert_eq!((kept[0].start, kept[0].end), (0.0, 60.0));
        assert_eq!((kept[1].start, kept[1].end), (300.0, 330.0));
    }

    #[test]
    fn enforce_extends_backwards_at_the_end_and_keeps_short_segments() {
        let moment = Moment {
            start: 590.0,
            end: 600.0,
            title: "ujung".to_owned(),
            reason: String::new(),
            score: 0.9,
        };
        let kept = enforce_moments(vec![moment.clone()], 600.0, &options());
        assert_eq!((kept[0].start, kept[0].end), (570.0, 600.0));
        // A segment shorter than the minimum keeps its moment as-is.
        let kept = enforce_moments(
            vec![Moment {
                start: 0.0,
                end: 10.0,
                ..moment
            }],
            10.0,
            &options(),
        );
        assert_eq!((kept[0].start, kept[0].end), (0.0, 10.0));
    }

    #[test]
    fn options_pick_enforces_the_reply() {
        let reply = r#"[{"start":0,"end":200,"title":"A","score":0.9},{"start":300,"end":320,"title":"B","score":0.8},{"start":400,"end":440,"title":"C","score":0.7}]"#;
        let moments = pick_moments_options_with(&two_segments(), 600.0, &options(), |prompt| {
            assert!(prompt.contains("momen dia marah"));
            Ok(reply.to_owned())
        })
        .expect("pick");
        assert_eq!(moments.len(), 2);
        assert_eq!(moments[0].end - moments[0].start, 60.0);
        assert_eq!(moments[1].end - moments[1].start, 30.0);
    }

    #[test]
    fn translation_preserves_timings_and_keeps_skipped_lines() {
        let segments = vec![
            segment(1.0, 3.0, "Halo dunia"),
            segment(3.0, 5.0, "Apa kabar"),
            segment(5.0, 7.0, "Sampai jumpa"),
        ];
        let translated = translate_segments_with(&segments, "en", |prompt| {
            assert!(prompt.contains("bahasa en"));
            assert!(prompt.contains("0: Halo dunia"));
            Ok(r#"[{"i":0,"text":"Hello world"},{"i":2,"text":"See you"}]"#.to_owned())
        })
        .expect("translate");
        assert_eq!(translated[0].text, "Hello world");
        assert_eq!(
            translated[1].text, "Apa kabar",
            "skipped line keeps the original"
        );
        assert_eq!(translated[2].text, "See you");
        for (before, after) in segments.iter().zip(&translated) {
            assert_eq!((before.start, before.end), (after.start, after.end));
            assert!(after.words.is_empty());
        }
        // No target language: untouched, no provider call.
        let same =
            translate_segments_with(&segments, " ", |_| panic!("must not fetch")).expect("no-op");
        assert_eq!(same, segments);
    }

    #[test]
    fn translation_parse_accepts_plain_strings_and_fences() {
        let lines =
            parse_translation_response("```json\n[\"satu\", \"dua\"]\n```", 3).expect("parse");
        assert_eq!(
            lines,
            vec![Some("satu".to_owned()), Some("dua".to_owned()), None]
        );
        assert!(parse_translation_response("bukan json", 1).is_err());
    }

    #[test]
    fn save_moments_round_trip() {
        let moments = parse_moments_response(RESPONSE, 60.0).expect("response should parse");
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("clipcut-moments-test-{pid}.json"));
        save_moments(&path, &moments).expect("moments should save");
        let read = std::fs::read_to_string(&path).expect("moments should read back");
        std::fs::remove_file(&path).expect("moments file should delete");
        let back: Vec<Moment> = serde_json::from_str(&read).expect("saved JSON should parse");
        assert_eq!(back, moments);
    }
}
