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
    let audio_path = temporary_audio_path();
    let duration = extract_whisper_wav(input, &audio_path)?;
    let audio = RemoveOnDrop::new(audio_path);
    let request = TranscribeRequest {
        path: audio.path.to_string_lossy().into_owned(),
        audio_stream: None,
        source_start: 0.0,
        window: duration,
        model_id: model_id.to_owned(),
        language: None,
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
}
