// SPDX-License-Identifier: AGPL-3.0-or-later

//! RVC voice conversion, stage 1: the pipeline around the model.
//!
//! Retrieval-based Voice Conversion turns a recording (a narration read,
//! a mic take) into another voice: content features from HuBERT, pitch
//! from RMVPE, then a VITS synthesizer trained on the target voice, with
//! an optional FAISS index pulling timbre toward the training set.
//!
//! Stage 1 is everything that does not need the model file itself, which
//! only the person using it can supply (their own trained `.pth`/ONNX
//! export): the config a conversion is described by, validation of the
//! model/index paths with honest errors, the chunk plan long audio is
//! cut into (RVC works on windows, overlap-add on the way out), and the
//! pitch-shift maths. Stage 2 wires ONNX Runtime inference
//! (HuBERT + RMVPE + synthesizer) behind [`RvcConfig::validate`], the
//! same way `chatterbox` and `kokoro` load their sessions.

use std::path::{Path, PathBuf};

/// Sample rates RVC models are trained at.
pub const SAMPLE_RATES: [u32; 3] = [32_000, 40_000, 48_000];

/// One voice-conversion job, as the UI will describe it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RvcConfig {
    /// The target voice model: an ONNX export (`.onnx`) for stage 2
    /// inference, or the original PyTorch checkpoint (`.pth`) it will be
    /// converted from.
    pub model: PathBuf,
    /// Optional FAISS index (`.index`) from the same training run.
    pub index: Option<PathBuf>,
    /// Pitch shift in semitones, -24..=24. Positive reads higher.
    pub pitch_shift: i32,
    /// Model sample rate; one of [`SAMPLE_RATES`].
    pub sample_rate: u32,
    /// How much of the index to blend in, 0.0..=1.0 (RVC's `index_rate`).
    pub index_rate: f32,
}

impl Default for RvcConfig {
    fn default() -> Self {
        Self {
            model: PathBuf::new(),
            index: None,
            pitch_shift: 0,
            sample_rate: 40_000,
            index_rate: 0.75,
        }
    }
}

/// Why a conversion cannot start yet. Each variant is a sentence the UI
/// can show as-is; nothing here is a raw OS error dump.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RvcError {
    /// No model chosen at all.
    NoModel,
    /// The model path does not exist.
    ModelMissing(PathBuf),
    /// The model file is neither `.onnx` nor `.pth`.
    ModelKind(PathBuf),
    /// An index was chosen but does not exist.
    IndexMissing(PathBuf),
    /// Sample rate outside the trained set.
    SampleRate(u32),
    /// Pitch shift outside -24..=24 semitones.
    PitchShift(i32),
    /// The input recording to convert does not exist.
    InputMissing(PathBuf),
    /// Config is valid but the ONNX inference engine (stage 2) is not
    /// wired yet, or the model is still a `.pth` needing ONNX export.
    EngineNotReady,
}

impl std::fmt::Display for RvcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoModel => write!(f, "Pilih file model RVC dulu (.onnx atau .pth)."),
            Self::ModelMissing(p) => write!(f, "Model RVC tidak ketemu: {}", p.display()),
            Self::ModelKind(p) => {
                write!(f, "Model RVC harus .onnx atau .pth: {}", p.display())
            }
            Self::IndexMissing(p) => write!(f, "Index RVC tidak ketemu: {}", p.display()),
            Self::SampleRate(r) => write!(f, "Sample rate RVC harus 32/40/48 kHz, bukan {r}."),
            Self::PitchShift(s) => write!(f, "Pitch shift harus -24..24 semitone, bukan {s}."),
            Self::InputMissing(p) => write!(f, "File suara yang mau diubah tidak ketemu: {}", p.display()),
            Self::EngineNotReady => write!(
                f,
                "Mesin RVC (ONNX) belum terpasang — model sudah valid, konversi jalan setelah stage 2."
            ),
        }
    }
}

impl std::error::Error for RvcError {}

fn has_ext(path: &Path, ext: &str) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

impl RvcConfig {
    /// Everything checkable before a model is loaded. Stage 2 inference
    /// starts from a config that passed this.
    pub fn validate(&self) -> Result<(), RvcError> {
        if self.model.as_os_str().is_empty() {
            return Err(RvcError::NoModel);
        }
        if !has_ext(&self.model, "onnx") && !has_ext(&self.model, "pth") {
            return Err(RvcError::ModelKind(self.model.clone()));
        }
        if !self.model.is_file() {
            return Err(RvcError::ModelMissing(self.model.clone()));
        }
        if let Some(index) = &self.index {
            if !index.is_file() {
                return Err(RvcError::IndexMissing(index.clone()));
            }
        }
        if !SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(RvcError::SampleRate(self.sample_rate));
        }
        if !(-24..=24).contains(&self.pitch_shift) {
            return Err(RvcError::PitchShift(self.pitch_shift));
        }
        Ok(())
    }

    /// True when the model still needs converting to ONNX (stage 2)
    /// before it can run.
    pub fn needs_onnx_export(&self) -> bool {
        has_ext(&self.model, "pth")
    }

    /// Frequency multiplier for the pitch shift: 2^(semitones/12).
    pub fn pitch_factor(&self) -> f64 {
        2f64.powf(f64::from(self.pitch_shift) / 12.0)
    }
}

/// One window of the chunk plan: `start..end` samples of input, of which
/// the middle `keep_start..keep_end` is kept after overlap-add trimming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chunk {
    /// First input sample read for this window (includes overlap).
    pub start: usize,
    /// One past the last input sample read.
    pub end: usize,
    /// First sample kept in the output.
    pub keep_start: usize,
    /// One past the last sample kept.
    pub keep_end: usize,
}

/// Cut `total` samples into windows of `window` with `overlap` shared
/// samples on each side, so conversion artefacts at a window edge are
/// trimmed away instead of landing in the output. The kept ranges tile
/// `0..total` exactly, in order, with no gaps.
pub fn chunk_plan(total: usize, window: usize, overlap: usize) -> Vec<Chunk> {
    if total == 0 || window == 0 {
        return Vec::new();
    }
    let step = window.saturating_sub(2 * overlap).max(1);
    let mut chunks = Vec::new();
    let mut keep_start = 0;
    while keep_start < total {
        let keep_end = (keep_start + step).min(total);
        chunks.push(Chunk {
            start: keep_start.saturating_sub(overlap),
            end: (keep_end + overlap).min(total),
            keep_start,
            keep_end,
        });
        keep_start = keep_end;
    }
    chunks
}

/// One conversion as the UI/pipeline describes it: which recording,
/// with which voice, written where. Persistable so a queued job
/// survives a restart; stage 2 executes it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RvcJob {
    /// Recording to convert (WAV).
    pub input: PathBuf,
    /// Where the converted voice is written (WAV).
    pub output: PathBuf,
    /// Target voice + settings.
    pub config: RvcConfig,
}

impl RvcJob {
    /// Everything checkable before inference: config valid and the
    /// input recording present. Clear, showable errors — never a raw
    /// OS dump, and never a silent no-op.
    pub fn validate(&self) -> Result<(), RvcError> {
        self.config.validate()?;
        if !self.input.is_file() {
            return Err(RvcError::InputMissing(self.input.clone()));
        }
        Ok(())
    }

    /// The chunk plan for `total_samples` of input at the model's
    /// rate: 10s windows, 0.5s overlap each side (RVC's usual shape).
    pub fn plan(&self, total_samples: usize) -> Vec<Chunk> {
        let rate = self.config.sample_rate as usize;
        chunk_plan(total_samples, rate * 10, rate / 2)
    }
}

/// Convert one recording to the target voice. Stage 1 validates the
/// whole job and then says plainly that the ONNX engine is not wired
/// yet — a valid model gets [`RvcError::EngineNotReady`], a missing
/// one gets its own error first. Stage 2 replaces the last line with
/// HuBERT + RMVPE + synthesizer inference over [`RvcJob::plan`].
pub fn convert(job: &RvcJob) -> Result<PathBuf, RvcError> {
    job.validate()?;
    Err(RvcError::EngineNotReady)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitch_factor_is_octaves_and_unison() {
        let mut c = RvcConfig::default();
        assert_eq!(c.pitch_factor(), 1.0);
        c.pitch_shift = 12;
        assert_eq!(c.pitch_factor(), 2.0);
        c.pitch_shift = -12;
        assert_eq!(c.pitch_factor(), 0.5);
    }

    #[test]
    fn validate_rejects_missing_and_wrong_kind() {
        assert_eq!(RvcConfig::default().validate(), Err(RvcError::NoModel));
        let c = RvcConfig {
            model: PathBuf::from("voice.txt"),
            ..Default::default()
        };
        assert!(matches!(c.validate(), Err(RvcError::ModelKind(_))));
        let c = RvcConfig {
            model: PathBuf::from("no-such-voice.onnx"),
            ..Default::default()
        };
        assert!(matches!(c.validate(), Err(RvcError::ModelMissing(_))));
    }

    #[test]
    fn convert_without_model_errors_clearly_not_silently() {
        let job = RvcJob {
            input: PathBuf::from("take.wav"),
            output: PathBuf::from("out.wav"),
            config: RvcConfig::default(),
        };
        assert_eq!(convert(&job), Err(RvcError::NoModel));
        assert!(RvcError::NoModel.to_string().contains("model RVC"));
        assert!(RvcError::EngineNotReady.to_string().contains("ONNX"));
    }

    #[test]
    fn job_plan_uses_model_rate_windows() {
        let job = RvcJob {
            input: PathBuf::from("take.wav"),
            output: PathBuf::from("out.wav"),
            config: RvcConfig::default(),
        };
        let plan = job.plan(40_000 * 25);
        assert_eq!(plan.first().unwrap().keep_start, 0);
        assert_eq!(plan.last().unwrap().keep_end, 40_000 * 25);
    }

    #[test]
    fn chunk_plan_tiles_the_input_exactly() {
        for (total, window, overlap) in [(0, 100, 10), (50, 100, 10), (1000, 256, 32), (44100, 16000, 1600)] {
            let plan = chunk_plan(total, window, overlap);
            let mut at = 0;
            for chunk in &plan {
                assert_eq!(chunk.keep_start, at);
                assert!(chunk.start <= chunk.keep_start);
                assert!(chunk.end >= chunk.keep_end);
                assert!(chunk.end <= total);
                at = chunk.keep_end;
            }
            assert_eq!(at, total);
        }
    }
}
