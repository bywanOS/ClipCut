//! Batch 6 Auto Clip options: output format, moment focus and caption style.
//!
//! These types are the contract between the dialog, the API and the project
//! builder. They carry plain values (no UI types) so every stage can be
//! tested without a window.

use serde::{Deserialize, Serialize};

/// How a finished clip is laid out in its sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum FormatMode {
    /// 9:16 crop following the face; two faces split top/bottom.
    #[default]
    Face,
    /// 9:16: facecam band on top, gameplay/screen below.
    Gaming,
    /// Whole video fitted over a blurred copy of itself.
    BlurBg,
    /// 1:1 square crop following the face/cursor.
    Square,
    /// 16:9, the source fitted whole.
    Landscape,
    /// 9:16 crop following the detected cursor.
    Cursor,
    /// Per-segment: talking head gets the face layout, tutorial/screen
    /// gets person overlay + screen with dynamic cursor focus.
    Auto,
}

impl FormatMode {
    /// Every mode, in dialog card order.
    pub const ALL: [FormatMode; 7] = [
        FormatMode::Auto,
        FormatMode::Face,
        FormatMode::Gaming,
        FormatMode::BlurBg,
        FormatMode::Square,
        FormatMode::Landscape,
        FormatMode::Cursor,
    ];

    /// Stable id for preferences/history.
    pub fn id(self) -> &'static str {
        match self {
            FormatMode::Face => "face",
            FormatMode::Gaming => "gaming",
            FormatMode::BlurBg => "blur-bg",
            FormatMode::Square => "square",
            FormatMode::Landscape => "landscape",
            FormatMode::Cursor => "cursor",
            FormatMode::Auto => "auto",
        }
    }

    /// Read an id back; unknown is Face (the pre-batch-6 behaviour).
    pub fn from_id(id: &str) -> FormatMode {
        match id {
            "gaming" => FormatMode::Gaming,
            "blur-bg" => FormatMode::BlurBg,
            "square" => FormatMode::Square,
            "landscape" => FormatMode::Landscape,
            "cursor" => FormatMode::Cursor,
            "auto" => FormatMode::Auto,
            _ => FormatMode::Face,
        }
    }

    /// Sequence size for this format at the chosen output resolution.
    /// `resolution` is the long-edge pixel count (1920 for 1080p portrait).
    pub fn frame_size(self, resolution: u32) -> (u32, u32) {
        let long = resolution.max(320);
        let short = (long * 9 / 16).max(2) & !1;
        match self {
            FormatMode::Landscape => (long, short),
            FormatMode::Square => (short, short),
            _ => (short, long),
        }
    }
}

/// Kata Aktif caption presets, Klipku's list plus the two-layer karaoke
/// reference style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum CaptionPreset {
    /// Bold white, active word yellow.
    #[default]
    TegasKuning,
    /// Clean white, active word scaled up.
    PutihBersih,
    /// White on a black plate, active word yellow.
    KotakHitam,
    /// Anton-style condensed, active word green.
    AntonHijau,
    /// Bebas-style condensed, active word red.
    BebasMerah,
    /// One big word at a time.
    SatuKata,
    /// Two layers: small karaoke line + big words, red keyword.
    KaraokeDuaLapis,
    /// The dialog's own font/size/colour fields.
    Custom,
}

impl CaptionPreset {
    /// Every preset, in dialog order.
    pub const ALL: [CaptionPreset; 8] = [
        CaptionPreset::TegasKuning,
        CaptionPreset::PutihBersih,
        CaptionPreset::KotakHitam,
        CaptionPreset::AntonHijau,
        CaptionPreset::BebasMerah,
        CaptionPreset::SatuKata,
        CaptionPreset::KaraokeDuaLapis,
        CaptionPreset::Custom,
    ];

    /// Stable id.
    pub fn id(self) -> &'static str {
        match self {
            CaptionPreset::TegasKuning => "tegas-kuning",
            CaptionPreset::PutihBersih => "putih-bersih",
            CaptionPreset::KotakHitam => "kotak-hitam",
            CaptionPreset::AntonHijau => "anton-hijau",
            CaptionPreset::BebasMerah => "bebas-merah",
            CaptionPreset::SatuKata => "satu-kata",
            CaptionPreset::KaraokeDuaLapis => "karaoke-dua-lapis",
            CaptionPreset::Custom => "custom",
        }
    }

    /// Read an id back.
    pub fn from_id(id: &str) -> CaptionPreset {
        match id {
            "putih-bersih" => CaptionPreset::PutihBersih,
            "kotak-hitam" => CaptionPreset::KotakHitam,
            "anton-hijau" => CaptionPreset::AntonHijau,
            "bebas-merah" => CaptionPreset::BebasMerah,
            "satu-kata" => CaptionPreset::SatuKata,
            "karaoke-dua-lapis" => CaptionPreset::KaraokeDuaLapis,
            "custom" => CaptionPreset::Custom,
            _ => CaptionPreset::TegasKuning,
        }
    }
}

/// The caption look the project builder writes, resolved from a preset
/// plus the dialog's custom fields. Colours are `#rrggbb`; sizes and
/// stroke are shares of the frame height (the model's units — a stroke
/// of 3.0 once swallowed the text, see commit 236b417).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CaptionOptions {
    /// Subtitles on at all.
    pub enabled: bool,
    /// Which preset.
    pub preset: CaptionPreset,
    /// Font family (preset default unless Custom).
    pub font_family: String,
    /// Cap height as a share of frame height.
    pub font_size: f64,
    /// CSS weight 100..=900.
    pub font_weight: f64,
    /// Base word colour `#rrggbb`.
    pub color: String,
    /// Active-word colour `#rrggbb`.
    pub active_color: String,
    /// Outline colour `#rrggbb`.
    pub outline_color: String,
    /// Outline thickness as a share of frame height.
    pub stroke_width: f64,
    /// Plate behind the words, `#rrggbb`, when the preset has one.
    pub plate: Option<String>,
    /// Uppercase the words.
    pub uppercase: bool,
    /// Vertical margin from the bottom, pixels at 1920 tall.
    pub margin_v: f64,
    /// One word per caption item (Satu Kata).
    pub one_word: bool,
}

impl Default for CaptionOptions {
    fn default() -> Self {
        CaptionOptions::preset(CaptionPreset::TegasKuning)
    }
}

impl CaptionOptions {
    /// A preset's look. Fonts name families the app bundles or the system
    /// commonly has; a missing family falls back in the text engine.
    pub fn preset(preset: CaptionPreset) -> CaptionOptions {
        let base = CaptionOptions {
            enabled: true,
            preset,
            font_family: "Hanken Grotesk".to_owned(),
            font_size: 0.05,
            font_weight: 800.0,
            color: "#ffffff".to_owned(),
            active_color: "#ffd400".to_owned(),
            outline_color: "#000000".to_owned(),
            stroke_width: 3.0 / 1920.0,
            plate: None,
            uppercase: false,
            margin_v: 40.0,
            one_word: false,
        };
        match preset {
            CaptionPreset::TegasKuning | CaptionPreset::Custom => base,
            CaptionPreset::PutihBersih => CaptionOptions {
                font_weight: 600.0,
                active_color: "#ffffff".to_owned(),
                stroke_width: 2.0 / 1920.0,
                ..base
            },
            CaptionPreset::KotakHitam => CaptionOptions {
                plate: Some("#000000".to_owned()),
                stroke_width: 0.0,
                ..base
            },
            CaptionPreset::AntonHijau => CaptionOptions {
                font_family: "Anton".to_owned(),
                font_size: 0.06,
                font_weight: 400.0,
                active_color: "#22c55e".to_owned(),
                uppercase: true,
                ..base
            },
            CaptionPreset::BebasMerah => CaptionOptions {
                font_family: "Bebas Neue".to_owned(),
                font_size: 0.065,
                font_weight: 400.0,
                active_color: "#ef4444".to_owned(),
                uppercase: true,
                ..base
            },
            CaptionPreset::SatuKata => CaptionOptions {
                font_size: 0.09,
                uppercase: true,
                one_word: true,
                ..base
            },
            CaptionPreset::KaraokeDuaLapis => CaptionOptions {
                font_size: 0.055,
                active_color: "#ef4444".to_owned(),
                uppercase: true,
                ..base
            },
        }
    }
}

/// Everything batch 6 adds to one Auto Clip run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipOptions {
    /// Output layout.
    pub format: FormatMode,
    /// Gaming facecam band height, share of frame height (0.4 default).
    pub facecam_share: f32,
    /// Free-text moment focus; empty is automatic viral picking.
    pub focus_prompt: String,
    /// Join all moments into one compilation clip.
    pub compilation: bool,
    /// Caption look.
    pub captions: CaptionOptions,
    /// Prepend the strongest 5 seconds as a hook at each clip's front.
    pub hook_front: bool,
    /// Show the moment title as a hook title for the first 3 seconds.
    pub hook_title: bool,
    /// Shortest clip the picker should aim for, seconds.
    pub min_clip_seconds: f64,
    /// Longest clip the picker should aim for, seconds.
    pub max_clip_seconds: f64,
    /// How many clips to pick.
    pub clip_count: usize,
    /// Output long-edge pixels (1920 = 1080p portrait).
    pub resolution: u32,
    /// Spoken language code for transcription; empty is auto-detect.
    pub audio_language: String,
    /// Translate subtitles to this language code; empty keeps original.
    pub subtitle_language: String,
    /// Watermark stamped on every clip (Settings > Tampilan & Watermark).
    #[serde(default)]
    pub watermark: WatermarkOptions,
}

/// The watermark the project builder stamps on each sequence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct WatermarkOptions {
    /// "none", "text" or "image".
    pub kind: String,
    /// Words for a text watermark.
    pub text: String,
    /// Picture file for an image watermark.
    pub image_path: String,
    /// "top-left", "top-right", "bottom-left", "bottom-right" or "center".
    pub position: String,
    /// How solid, 0.0..=1.0.
    pub opacity: f32,
}

impl Default for ClipOptions {
    fn default() -> Self {
        ClipOptions {
            format: FormatMode::Auto,
            facecam_share: 0.4,
            focus_prompt: String::new(),
            compilation: false,
            captions: CaptionOptions::default(),
            hook_front: false,
            hook_title: false,
            min_clip_seconds: 30.0,
            max_clip_seconds: 60.0,
            clip_count: 5,
            resolution: 1920,
            audio_language: String::new(),
            subtitle_language: String::new(),
            watermark: WatermarkOptions {
                kind: "none".to_owned(),
                text: String::new(),
                image_path: String::new(),
                position: "bottom-right".to_owned(),
                opacity: 0.75,
            },
        }
    }
}

impl ClipOptions {
    /// Clamp user-typed values into the ranges the pipeline accepts.
    pub fn sanitized(mut self) -> ClipOptions {
        self.facecam_share = self.facecam_share.clamp(0.15, 0.7);
        self.min_clip_seconds = self.min_clip_seconds.clamp(3.0, 600.0);
        self.max_clip_seconds = self.max_clip_seconds.clamp(self.min_clip_seconds, 900.0);
        self.clip_count = self.clip_count.clamp(1, 20);
        self.resolution = match self.resolution {
            0..=854 => 854,
            855..=1280 => 1280,
            1281..=1920 => 1920,
            _ => 2560,
        };
        self.captions.font_size = self.captions.font_size.clamp(0.01, 0.2);
        self.captions.stroke_width = self.captions.stroke_width.clamp(0.0, 0.02);
        self
    }
}

/// Which AI provider picks moments / translates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum AiProvider {
    /// Google Gemini (the pre-batch-6 path).
    #[default]
    Gemini,
    /// OpenRouter chat completions.
    OpenRouter,
    /// Groq chat completions.
    Groq,
}

impl AiProvider {
    /// Stable id.
    pub fn id(self) -> &'static str {
        match self {
            AiProvider::Gemini => "gemini",
            AiProvider::OpenRouter => "openrouter",
            AiProvider::Groq => "groq",
        }
    }

    /// Read an id back.
    pub fn from_id(id: &str) -> AiProvider {
        match id {
            "openrouter" => AiProvider::OpenRouter,
            "groq" => AiProvider::Groq,
            _ => AiProvider::Gemini,
        }
    }

    /// Default model when Settings names none.
    pub fn default_model(self) -> &'static str {
        match self {
            AiProvider::Gemini => crate::moments::DEFAULT_GEMINI_MODEL,
            AiProvider::OpenRouter => "google/gemini-2.5-flash",
            AiProvider::Groq => "llama-3.3-70b-versatile",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_sizes_follow_the_format() {
        assert_eq!(FormatMode::Face.frame_size(1920), (1080, 1920));
        assert_eq!(FormatMode::Landscape.frame_size(1920), (1920, 1080));
        assert_eq!(FormatMode::Square.frame_size(1920), (1080, 1080));
        assert_eq!(FormatMode::Gaming.frame_size(1280), (720, 1280));
    }

    #[test]
    fn ids_round_trip() {
        for mode in FormatMode::ALL {
            assert_eq!(FormatMode::from_id(mode.id()), mode);
        }
        for preset in CaptionPreset::ALL {
            assert_eq!(CaptionPreset::from_id(preset.id()), preset);
        }
    }

    #[test]
    fn presets_stay_in_model_units() {
        for preset in CaptionPreset::ALL {
            let look = CaptionOptions::preset(preset);
            assert!(look.stroke_width < 0.02, "{preset:?} stroke swallows text");
            assert!((0.01..=0.2).contains(&look.font_size));
        }
        assert!(CaptionOptions::preset(CaptionPreset::SatuKata).one_word);
        assert!(CaptionOptions::preset(CaptionPreset::KotakHitam)
            .plate
            .is_some());
    }

    #[test]
    fn sanitized_clamps_everything() {
        let options = ClipOptions {
            facecam_share: 9.0,
            min_clip_seconds: 90.0,
            max_clip_seconds: 30.0,
            clip_count: 99,
            resolution: 4000,
            ..ClipOptions::default()
        }
        .sanitized();
        assert_eq!(options.facecam_share, 0.7);
        assert_eq!(options.max_clip_seconds, 90.0);
        assert_eq!(options.clip_count, 20);
        assert_eq!(options.resolution, 2560);
    }
}
