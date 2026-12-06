//! Auto Clip: run `clip.auto` from the editor window, like the Export sheet.
//!
//! The editor window does not call the API dispatcher for this - the Export
//! sheet does not call it for export either. Instead this pane claims the
//! window-side one-at-a-time [`Clipper`] slot, then runs the `clipcut-clip`
//! pipeline on the foreground lane through [`spawn_clip`], reporting each
//! stage back to the window with [`on_ui`], exactly like export reports its
//! progress. The stages themselves are unchanged: download the YouTube
//! segment, transcribe it, let the AI provider pick the moments, track
//! faces, build the editable project.
//!
//! Batch 6 (Klipku parity): the dialog's format cards, moment focus and
//! Caption & Quick Options are assembled into a
//! [`clipcut_clip::options::ClipOptions`] and travel with the job into
//! [`run_clip`], so the caption style reaches the project builder through
//! the options instead of a post-open restyle. Every run is written to the
//! history store (`clipcut_clip::history`) at start and again when it
//! finishes, and the dialog lists that history under the form. The Auto
//! Clip window is a separate OS window with no app sidebar, so Klipku's
//! sidebar "Sedang diproses" card is a running banner at the top of this
//! window while a job runs.

use std::path::{Path, PathBuf};
use std::time::Instant;

use clipcut_clip::face::{DEFAULT_POV_ALPHA, TrackOptions};
use clipcut_clip::history::{self, HistoryEntry, JobStatus};
use clipcut_clip::options::{AiProvider, CaptionOptions, CaptionPreset, ClipOptions, FormatMode};
use clipcut_speech::JobStage;

use crate::host::{on_ui, spawn_clip, spawn_long};
use crate::i18n::{t, tf};
use crate::studio::Studio;
use crate::ui::{AutoClipData, AutoClipPhase};

/// The default subtitle font, the caption look the project builder writes.
const DEFAULT_CAPTION_FONT: &str = "Hanken Grotesk";
/// The default subtitle size, as a share of the frame height.
const DEFAULT_CAPTION_SIZE: f32 = 0.05;
/// The default subtitle colour, white.
const DEFAULT_CAPTION_COLOR: &str = "#ffffff";
const DEFAULT_CAPTION_OUTLINE_COLOR: &str = "#000000";
/// Vertical subtitle margin in pixels from the bottom of the frame,
/// like ASS `margin_v` in Klipku.
const DEFAULT_CAPTION_MARGIN_V: f64 = 40.0;
/// Download resolution choices in dialog order; index 0 is Best (no cap).
const RESOLUTION_HEIGHTS: [Option<u32>; 5] = [None, Some(1080), Some(720), Some(480), Some(360)];
/// Clip-duration presets in dialog order, `(min, max)` seconds:
/// 30, 60, 90, 30-60, 60-90.
const DURATION_PRESETS: [(f64, f64); 5] = [
    (30.0, 30.0),
    (60.0, 60.0),
    (90.0, 90.0),
    (30.0, 60.0),
    (60.0, 90.0),
];
/// Output resolution choices in dialog order, long-edge pixels:
/// 720p, 1080p, 1440p.
const OUTPUT_RESOLUTIONS: [u32; 3] = [1280, 1920, 2560];
/// Audio/subtitle language choices in dialog order; empty is auto-detect
/// for the audio and no translation for the subtitles.
const LANGUAGE_CODES: [&str; 12] = [
    "", "id", "en", "ms", "jw", "su", "ar", "ja", "ko", "es", "pt", "hi",
];

/// What the Auto Clip pane tells the studio.
#[derive(Debug, Clone)]
pub enum AutoClipMsg {
    /// Open the dialog, back at its idle state.
    Open,
    /// The YouTube URL field changed.
    UrlChanged(String),
    /// The start time field changed.
    StartChanged(String),
    /// The end time field changed.
    EndChanged(String),
    /// The channel name field changed.
    ChannelChanged(String),
    /// The POV (face tracking) switch changed.
    PovChanged(bool),
    /// The POV smoothing slider changed.
    AlphaChanged(f32),
    /// The subtitle font field changed.
    FontChanged(String),
    /// The subtitle size field changed.
    SizeChanged(f32),
    /// The subtitle colour field changed.
    ColorChanged(String),
    OutlineColorChanged(String),
    MarginVChanged(f64),
    SaveDirChanged(String),
    PickSaveDir,
    ResolutionChanged(i32),
    CookiesChanged(bool),
    /// Sumber: 0 URL YouTube, 1 berkas video lokal.
    SourceChanged(i32),
    LocalPathChanged(String),
    PickLocalFile,
    /// Mesin transkripsi: 0 Whisper lokal, 1 Gemini.
    TranscriptionEngineChanged(i32),
    /// Pilih klip hasil untuk pratinjau.
    SelectClip(i32),
    /// Frame pratinjau selesai diambil (None bila gagal: placeholder).
    PreviewReady {
        index: i32,
        path: Option<PathBuf>,
    },
    /// Output format card picked, index into `FormatMode::ALL`.
    FormatChanged(i32),
    /// Gaming facecam height slider changed, share of frame height.
    FacecamShareChanged(f32),
    /// The AI moment-focus field changed.
    FocusChanged(String),
    /// The "join into 1 clip (compilation)" switch changed.
    CompilationChanged(bool),
    /// Caption preset picked, index into `CaptionPreset::ALL`.
    PresetChanged(i32),
    /// The subtitles on/off switch changed.
    SubtitlesChanged(bool),
    /// The 5-second hook switch changed.
    HookFrontChanged(bool),
    /// The hook-title switch changed.
    HookTitleChanged(bool),
    /// Clip-duration preset picked, index into [`DURATION_PRESETS`].
    DurationChanged(i32),
    /// The clip-count number field changed.
    ClipCountChanged(f32),
    /// Output resolution picked, index into [`OUTPUT_RESOLUTIONS`].
    OutputResolutionChanged(i32),
    /// Audio language picked, index into [`LANGUAGE_CODES`].
    AudioLanguageChanged(i32),
    /// Subtitle translation language picked, index into [`LANGUAGE_CODES`].
    SubtitleLanguageChanged(i32),
    /// Open the finished job's result folder in the file manager.
    OpenResultFolder,
    /// Run the same source and options again.
    RenderAgain,
    /// Load a history entry's source and options back into the form.
    HistoryLoad(i32),
    /// Delete a history entry.
    HistoryDelete(i32),
    /// One-second tick while a job runs, for the elapsed timer.
    Tick,
    /// Start the job with the dialog's current fields.
    Start,
    /// Ask the running job to stop.
    Cancel,
    /// Close the dialog.
    Close,
    /// Open the finished project in the editor.
    OpenProject,
    /// One pipeline stage reported its progress, `0.0..=1.0` within the
    /// stage. `stage` is the pipeline's stage id ("download", ...); the
    /// pane derives the label, the 4-step position and the overall %.
    Progress {
        stage: String,
        fraction: f32,
    },
    /// The job finished, carrying the built project or why it stopped.
    Finished(Result<ClipDone, ClipFail>),
}

/// What a finished Auto Clip job leaves behind.
#[derive(Debug, Clone)]
pub struct ClipDone {
    /// The built project file, `<segment-stem>/project.concat`.
    pub project: PathBuf,
    /// How many moments the provider picked.
    pub moments: usize,
    /// How many crop keyframes face tracking wrote.
    pub keyframes: usize,
    /// How many caption segments the transcription produced.
    pub captions: usize,
    /// Video segmen yang diproses (untuk pratinjau).
    pub segment: PathBuf,
    /// Momen/klip yang dibuat.
    pub clips: Vec<clipcut_clip::moments::Moment>,
    /// Keyframe crop face tracking untuk pratinjau 9:16.
    pub crop_keyframes: Vec<clipcut_clip::face::CropKeyframe>,
    /// Source segment duration, seconds, for the history entry.
    pub duration_seconds: f64,
}

/// Why an Auto Clip job stopped without a project.
#[derive(Debug, Clone)]
pub struct ClipFail {
    /// The error, as shown in the dialog and stored in history.
    pub message: String,
    /// The user cancelled, rather than the job failing.
    pub cancelled: bool,
}

impl std::fmt::Display for ClipFail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// The Auto Clip pane: the dialog's fields and the job's state.
#[derive(Debug, Clone)]
pub struct AutoClipPane {
    /// Whether the dialog is open.
    pub open: bool,
    /// The YouTube URL to cut from.
    pub url: String,
    /// Where the segment starts, `"mm:ss"` or `"hh:mm:ss"`.
    pub start: String,
    /// Where the segment ends, `"mm:ss"` or `"hh:mm:ss"`.
    pub end: String,
    /// The channel the video came from, stored in the built project. Empty means none.
    pub channel_name: String,
    /// Face tracking on, or a static centre crop.
    pub is_pov: bool,
    /// POV smoothing, `0.05` is smooth / cinematic.
    pub alpha: f32,
    /// The subtitle font family (Custom preset).
    pub caption_font: String,
    /// The subtitle size, as a share of the frame height (Custom preset).
    pub caption_size: f32,
    /// The subtitle colour, `"#rrggbb"` (Custom preset).
    pub caption_color: String,
    pub caption_outline_color: String,
    pub caption_margin_v: f64,
    pub save_dir: String,
    pub resolution_index: i32,
    pub cookies_from_browser: bool,
    /// Where the job is: idle, running, done or failed.
    pub phase: AutoClipPhase,
    /// The stage currently running, as a readable label.
    pub stage: String,
    /// The pipeline stage id currently running ("download", ...).
    pub stage_id: String,
    /// How far the current stage is, `0.0..=1.0`.
    pub fraction: f32,
    /// How far the whole job is, `0.0..=1.0`, for the big %.
    pub overall: f32,
    /// Which of the 4 steps (fetch, transcribe, moments, render) is
    /// current, `0..=3`; never moves backwards within a run.
    pub step: i32,
    /// Accumulated technical-log lines for the running/last job.
    pub log_lines: Vec<String>,
    /// When the running job started, for the elapsed timer.
    pub started_at: Option<Instant>,
    /// Elapsed seconds of the running/last job, ticked once a second.
    pub elapsed_seconds: u64,
    /// Why the job failed, or where the finished project is.
    pub message: String,
    /// The built project file, once the job is done.
    pub project_path: String,
    /// The finished job's result folder, for "open result folder".
    pub result_folder: String,
    /// How many moments the provider picked, once the job is done.
    pub moments: usize,
    /// How many crop keyframes face tracking wrote, once the job is done.
    pub keyframes: usize,
    /// How many caption segments the transcription produced, once done.
    pub captions: usize,
    /// Which source the user picked: 0 for a YouTube URL, 1 for a local file.
    pub source_kind: i32,
    /// The local file the user picked, when `source_kind` is 1.
    pub local_path: String,
    /// Which transcription engine the user picked: 0 for Whisper, 1 for Gemini.
    pub transcription_engine: i32,
    /// The clips the finished job produced, for the preview list.
    pub result_clips: Vec<clipcut_clip::moments::Moment>,
    /// The processed segment file, for previewing the selected clip.
    pub segment_path: String,
    /// Face-tracking crop keyframes for the 9:16 preview.
    pub crop_keyframes: Vec<clipcut_clip::face::CropKeyframe>,
    /// Which result clip is selected for preview.
    pub selected_clip: i32,
    /// The rendered preview image file for the selected clip.
    pub preview_path: String,
    /// Output format card picked, index into `FormatMode::ALL`.
    pub format_index: i32,
    /// Gaming facecam band height, share of frame height.
    pub facecam_share: f32,
    /// Free-text AI moment focus; empty is automatic viral picking.
    pub focus_prompt: String,
    /// Join all moments into one compilation clip.
    pub compilation: bool,
    /// Caption preset picked, index into `CaptionPreset::ALL`.
    pub preset_index: i32,
    /// Subtitles on at all.
    pub subtitles_on: bool,
    /// Prepend the strongest 5 seconds as a hook at each clip's front.
    pub hook_front: bool,
    /// Show the moment title as a hook title for the first 3 seconds.
    pub hook_title: bool,
    /// Clip-duration preset picked, index into [`DURATION_PRESETS`].
    pub duration_index: i32,
    /// How many clips to pick.
    pub clip_count: i32,
    /// Output resolution picked, index into [`OUTPUT_RESOLUTIONS`].
    pub output_resolution_index: i32,
    /// Audio language picked, index into [`LANGUAGE_CODES`].
    pub audio_language_index: i32,
    /// Subtitle translation language picked, index into [`LANGUAGE_CODES`].
    pub subtitle_language_index: i32,
    /// Past jobs from the history store, newest first.
    pub history: Vec<HistoryEntry>,
    /// The running/last job's history entry id.
    pub history_id: String,
}

impl Default for AutoClipPane {
    fn default() -> Self {
        Self {
            open: false,
            url: String::new(),
            start: String::new(),
            end: String::new(),
            channel_name: String::new(),
            is_pov: false,
            alpha: DEFAULT_POV_ALPHA,
            caption_font: DEFAULT_CAPTION_FONT.to_owned(),
            caption_size: DEFAULT_CAPTION_SIZE,
            caption_color: DEFAULT_CAPTION_COLOR.to_owned(),
            caption_outline_color: DEFAULT_CAPTION_OUTLINE_COLOR.to_owned(),
            caption_margin_v: DEFAULT_CAPTION_MARGIN_V,
            save_dir: String::new(),
            resolution_index: 0,
            cookies_from_browser: false,
            phase: AutoClipPhase::Idle,
            stage: String::new(),
            stage_id: String::new(),
            fraction: 0.0,
            overall: 0.0,
            step: 0,
            log_lines: Vec::new(),
            started_at: None,
            elapsed_seconds: 0,
            message: String::new(),
            project_path: String::new(),
            result_folder: String::new(),
            moments: 0,
            keyframes: 0,
            captions: 0,
            source_kind: 0,
            local_path: String::new(),
            transcription_engine: 0,
            result_clips: Vec::new(),
            segment_path: String::new(),
            crop_keyframes: Vec::new(),
            selected_clip: 0,
            preview_path: String::new(),
            format_index: 0,
            facecam_share: 0.4,
            focus_prompt: String::new(),
            compilation: false,
            preset_index: 0,
            subtitles_on: true,
            hook_front: false,
            hook_title: false,
            duration_index: 3,
            clip_count: 5,
            output_resolution_index: 1,
            audio_language_index: 0,
            subtitle_language_index: 0,
            history: Vec::new(),
            history_id: String::new(),
        }
    }
}

impl AutoClipPane {
    /// Handle one message from the dialog, like `ExportPane::update`.
    pub fn update(&mut self, msg: AutoClipMsg, studio: &mut Studio) {
        match msg {
            AutoClipMsg::Open => {
                self.open = true;
                self.transcription_engine =
                    if studio.prefs.auto_clip_transcription_engine.as_deref() == Some("gemini") {
                        1
                    } else {
                        0
                    };
                if self.phase != AutoClipPhase::Running {
                    self.phase = AutoClipPhase::Idle;
                    self.stage = String::new();
                    self.stage_id = String::new();
                    self.fraction = 0.0;
                    self.overall = 0.0;
                    self.step = 0;
                    self.message = String::new();
                    self.project_path = String::new();
                }
                self.history = history::load(&history::history_path(&studio.host.dirs.data));
                // Settings defaults (YouTube & Folder): the output folder
                // and cookies source fill the form when it is still empty.
                if self.save_dir.trim().is_empty() {
                    if let Some(folder) = &studio.prefs.auto_clip_output_folder {
                        if !folder.trim().is_empty() {
                            self.save_dir = folder.clone();
                        }
                    }
                }
                if matches!(
                    studio.prefs.cookies_source.as_deref(),
                    Some(source) if source != "none" && !source.trim().is_empty()
                ) {
                    self.cookies_from_browser = true;
                }
            }
            AutoClipMsg::UrlChanged(url) => self.url = url,
            AutoClipMsg::StartChanged(start) => self.start = start,
            AutoClipMsg::EndChanged(end) => self.end = end,
            AutoClipMsg::ChannelChanged(channel_name) => self.channel_name = channel_name,
            AutoClipMsg::PovChanged(is_pov) => self.is_pov = is_pov,
            AutoClipMsg::AlphaChanged(alpha) => self.alpha = alpha,
            AutoClipMsg::FontChanged(font) => self.caption_font = font,
            AutoClipMsg::SizeChanged(size) => self.caption_size = size,
            AutoClipMsg::ColorChanged(color) => self.caption_color = color,
            AutoClipMsg::OutlineColorChanged(color) => self.caption_outline_color = color,
            AutoClipMsg::MarginVChanged(margin_v) => self.caption_margin_v = margin_v,
            AutoClipMsg::SaveDirChanged(dir) => self.save_dir = dir,
            AutoClipMsg::PickSaveDir => {
                let title = t("autoClip.saveFolder");
                let current = self.save_dir.clone();
                crate::host::after_dialog(
                    move || crate::platform::pick_folder(&title, &current),
                    |studio, _, _, folder| {
                        studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::SaveDirChanged(
                            folder.to_string_lossy().into_owned(),
                        )));
                    },
                );
            }
            AutoClipMsg::ResolutionChanged(index) => self.resolution_index = index,
            AutoClipMsg::CookiesChanged(enabled) => self.cookies_from_browser = enabled,
            AutoClipMsg::SourceChanged(kind) => self.source_kind = kind.clamp(0, 1),
            AutoClipMsg::LocalPathChanged(path) => self.local_path = path,
            AutoClipMsg::PickLocalFile => {
                let title = t("autoClip.pickLocalFile");
                crate::host::after_dialog(
                    move || {
                        crate::platform::pick_files(
                            &title,
                            Some(("Video", &["mp4", "mov", "mkv", "webm", "avi", "m4v"])),
                        )
                        .and_then(|paths| paths.into_iter().next())
                    },
                    |studio, _, _, path| {
                        studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::LocalPathChanged(
                            path.to_string_lossy().into_owned(),
                        )));
                        studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::SourceChanged(1)));
                    },
                );
            }
            AutoClipMsg::TranscriptionEngineChanged(engine) => {
                self.transcription_engine = engine.clamp(0, 1);
            }
            AutoClipMsg::SelectClip(index) => self.select_clip(index),
            AutoClipMsg::PreviewReady { index, path } => {
                if index == self.selected_clip {
                    self.preview_path = path
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_default();
                }
            }
            AutoClipMsg::FormatChanged(index) => {
                self.format_index = index.clamp(0, FormatMode::ALL.len() as i32 - 1);
            }
            AutoClipMsg::FacecamShareChanged(share) => {
                self.facecam_share = share.clamp(0.15, 0.7);
            }
            AutoClipMsg::FocusChanged(focus) => self.focus_prompt = focus,
            AutoClipMsg::CompilationChanged(on) => self.compilation = on,
            AutoClipMsg::PresetChanged(index) => {
                self.preset_index = index.clamp(0, CaptionPreset::ALL.len() as i32 - 1);
            }
            AutoClipMsg::SubtitlesChanged(on) => self.subtitles_on = on,
            AutoClipMsg::HookFrontChanged(on) => self.hook_front = on,
            AutoClipMsg::HookTitleChanged(on) => self.hook_title = on,
            AutoClipMsg::DurationChanged(index) => {
                self.duration_index = index.clamp(0, DURATION_PRESETS.len() as i32 - 1);
            }
            AutoClipMsg::ClipCountChanged(count) => {
                self.clip_count = (count.round() as i32).clamp(1, 20);
            }
            AutoClipMsg::OutputResolutionChanged(index) => {
                self.output_resolution_index = index.clamp(0, OUTPUT_RESOLUTIONS.len() as i32 - 1);
            }
            AutoClipMsg::AudioLanguageChanged(index) => {
                self.audio_language_index = index.clamp(0, LANGUAGE_CODES.len() as i32 - 1);
            }
            AutoClipMsg::SubtitleLanguageChanged(index) => {
                self.subtitle_language_index = index.clamp(0, LANGUAGE_CODES.len() as i32 - 1);
            }
            AutoClipMsg::OpenResultFolder => {
                if !self.result_folder.is_empty()
                    && let Err(error) = crate::platform::open_link(&self.result_folder)
                {
                    studio.notify(&error, true);
                }
            }
            AutoClipMsg::RenderAgain => {
                // Rerun the finished job's exact source and options, not
                // whatever the form was edited to since.
                if let Some(index) = self
                    .history
                    .iter()
                    .position(|entry| entry.id == self.history_id)
                {
                    self.load_history_entry(index as i32);
                }
                self.begin(studio);
            }
            AutoClipMsg::HistoryLoad(index) => self.load_history_entry(index),
            AutoClipMsg::HistoryDelete(index) => {
                if let Some(entry) = self.history.get(index.max(0) as usize) {
                    let id = entry.id.clone();
                    if let Ok(entries) =
                        history::delete(&history::history_path(&studio.host.dirs.data), &id)
                    {
                        self.history = entries;
                    }
                }
            }
            AutoClipMsg::Tick => {
                if self.phase == AutoClipPhase::Running {
                    self.refresh_elapsed();
                }
            }
            AutoClipMsg::Start => self.begin(studio),
            AutoClipMsg::Cancel => {
                studio.host.clipper.cancel();
            }
            AutoClipMsg::Close => self.open = false,
            AutoClipMsg::OpenProject => self.open_project(studio),
            AutoClipMsg::Progress { stage, fraction } => {
                if self.phase == AutoClipPhase::Running {
                    self.refresh_elapsed();
                    let label = stage_label(&stage);
                    if stage != self.stage_id {
                        self.push_log(label.clone());
                        self.stage_id = stage.clone();
                    }
                    self.stage = label;
                    self.fraction = fraction.clamp(0.0, 1.0);
                    self.step = self.step.max(stage_step(&stage));
                    self.overall = self
                        .overall
                        .max(overall_progress(&stage, self.fraction))
                        .clamp(0.0, 1.0);
                }
            }
            AutoClipMsg::Finished(Ok(done)) => {
                self.refresh_elapsed();
                self.phase = AutoClipPhase::Done;
                self.stage = t("autoClip.done");
                self.fraction = 1.0;
                self.overall = 1.0;
                self.step = 3;
                self.push_log(t("autoClip.done"));
                self.message = done.project.to_string_lossy().into_owned();
                self.project_path = done.project.to_string_lossy().into_owned();
                self.result_folder = done
                    .project
                    .parent()
                    .map(|parent| parent.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.moments = done.moments;
                self.keyframes = done.keyframes;
                self.captions = done.captions;
                self.result_clips = done.clips;
                self.segment_path = done.segment.to_string_lossy().into_owned();
                self.crop_keyframes = done.crop_keyframes;
                self.preview_path.clear();
                self.finish_history(
                    studio,
                    JobStatus::Done,
                    done.moments,
                    done.duration_seconds,
                    Some(done.project.to_string_lossy().into_owned()),
                    Some(done.segment.to_string_lossy().into_owned()),
                    String::new(),
                );
                self.select_clip(0);
            }
            AutoClipMsg::Finished(Err(fail)) => {
                self.refresh_elapsed();
                self.phase = AutoClipPhase::Failed;
                self.message = fail.message.clone();
                self.push_log(fail.message.clone());
                self.finish_history(
                    studio,
                    if fail.cancelled {
                        JobStatus::Cancelled
                    } else {
                        JobStatus::Failed
                    },
                    0,
                    0.0,
                    None,
                    None,
                    fail.message,
                );
            }
        }
    }

    /// The dialog's data, pushed to Slint after every message.
    pub fn data(&self) -> AutoClipData {
        AutoClipData {
            open: self.open,
            url: self.url.clone().into(),
            start: self.start.clone().into(),
            end: self.end.clone().into(),
            channel_name: self.channel_name.clone().into(),
            is_pov: self.is_pov,
            alpha: self.alpha,
            caption_font: self.caption_font.clone().into(),
            caption_size: self.caption_size,
            caption_color: self.caption_color.clone().into(),
            caption_outline_color: self.caption_outline_color.clone().into(),
            caption_margin_v: self.caption_margin_v as f32,
            save_dir: self.save_dir.clone().into(),
            resolution_index: self.resolution_index,
            cookies_from_browser: self.cookies_from_browser,
            phase: self.phase,
            stage: self.stage.clone().into(),
            progress: self.fraction,
            message: self.message.clone().into(),
            project_path: self.project_path.clone().into(),
            moments: self.moments as i32,
            keyframes: self.keyframes as i32,
            captions: self.captions as i32,
            source_kind: self.source_kind,
            local_path: self.local_path.clone().into(),
            transcription_engine: self.transcription_engine,
            result_clips: slint::ModelRc::new(slint::VecModel::from(
                self.result_clips
                    .iter()
                    .map(|clip| {
                        slint::SharedString::from(format!(
                            "{} \u{b7} {}-{} \u{b7} {:.0}",
                            clip.title,
                            format_time(clip.start),
                            format_time(clip.end),
                            clip.score
                        ))
                    })
                    .collect::<Vec<_>>(),
            )),
            selected_clip: self.selected_clip,
            has_preview: !self.preview_path.is_empty(),
            preview_image: if self.preview_path.is_empty() {
                slint::Image::default()
            } else {
                slint::Image::load_from_path(std::path::Path::new(&self.preview_path))
                    .unwrap_or_default()
            },
            format_index: self.format_index,
            facecam_share: self.facecam_share,
            focus_prompt: self.focus_prompt.clone().into(),
            compilation: self.compilation,
            preset_index: self.preset_index,
            subtitles_on: self.subtitles_on,
            hook_front: self.hook_front,
            hook_title: self.hook_title,
            duration_index: self.duration_index,
            clip_count: self.clip_count,
            output_resolution_index: self.output_resolution_index,
            audio_language_index: self.audio_language_index,
            subtitle_language_index: self.subtitle_language_index,
            audio_languages: language_labels(true),
            subtitle_languages: language_labels(false),
            overall_percent: (self.overall * 100.0).round() as i32,
            overall_progress: self.overall,
            step: self.step,
            elapsed: crate::format::running_time(self.elapsed_seconds as f64).into(),
            log_text: self.log_lines.join("\n").into(),
            history: slint::ModelRc::new(slint::VecModel::from(
                self.history
                    .iter()
                    .map(|entry| slint::SharedString::from(history_line(entry)))
                    .collect::<Vec<_>>(),
            )),
        }
    }

    /// The dialog's batch-6 choices as one [`ClipOptions`], ready to
    /// travel into the pipeline and the history store.
    pub fn clip_options(&self) -> ClipOptions {
        let preset = CaptionPreset::ALL[self.preset_index.clamp(0, 7) as usize];
        let mut captions = CaptionOptions::preset(preset);
        if preset == CaptionPreset::Custom {
            captions.font_family = self.caption_font.trim().to_owned();
            captions.font_size = self.caption_size as f64;
            captions.color = self.caption_color.trim().to_owned();
            captions.outline_color = self.caption_outline_color.trim().to_owned();
            captions.margin_v = self.caption_margin_v;
        }
        captions.enabled = self.subtitles_on;
        let (min_clip_seconds, max_clip_seconds) =
            DURATION_PRESETS[self.duration_index.clamp(0, 4) as usize];
        ClipOptions {
            format: FormatMode::ALL[self.format_index.clamp(0, 6) as usize],
            facecam_share: self.facecam_share,
            focus_prompt: self.focus_prompt.trim().to_owned(),
            compilation: self.compilation,
            captions,
            hook_front: self.hook_front,
            hook_title: self.hook_title,
            min_clip_seconds,
            max_clip_seconds,
            clip_count: self.clip_count.max(1) as usize,
            resolution: OUTPUT_RESOLUTIONS[self.output_resolution_index.clamp(0, 2) as usize],
            audio_language: LANGUAGE_CODES[self.audio_language_index.clamp(0, 11) as usize]
                .to_owned(),
            subtitle_language: LANGUAGE_CODES[self.subtitle_language_index.clamp(0, 11) as usize]
                .to_owned(),
            // Replaced from Settings > Tampilan & Watermark prefs when
            // the job starts; the dialog itself has no watermark fields.
            watermark: ClipOptions::default().watermark,
        }
        .sanitized()
    }

    /// Load a history entry's source and options back into the form.
    fn load_history_entry(&mut self, index: i32) {
        let Some(entry) = self.history.get(index.max(0) as usize).cloned() else {
            return;
        };
        if entry.local {
            self.source_kind = 1;
            self.local_path = entry.source.clone();
        } else {
            self.source_kind = 0;
            self.url = entry.source.clone();
        }
        self.apply_options(&entry.options);
        if self.phase != AutoClipPhase::Running {
            self.phase = AutoClipPhase::Idle;
            self.message = String::new();
        }
    }

    /// The reverse of [`Self::clip_options`]: form fields from options.
    fn apply_options(&mut self, options: &ClipOptions) {
        self.format_index = FormatMode::ALL
            .iter()
            .position(|mode| *mode == options.format)
            .unwrap_or(0) as i32;
        self.facecam_share = options.facecam_share;
        self.focus_prompt = options.focus_prompt.clone();
        self.compilation = options.compilation;
        self.preset_index = CaptionPreset::ALL
            .iter()
            .position(|preset| *preset == options.captions.preset)
            .unwrap_or(0) as i32;
        self.subtitles_on = options.captions.enabled;
        self.caption_font = options.captions.font_family.clone();
        self.caption_size = options.captions.font_size as f32;
        self.caption_color = options.captions.color.clone();
        self.caption_outline_color = options.captions.outline_color.clone();
        self.caption_margin_v = options.captions.margin_v;
        self.hook_front = options.hook_front;
        self.hook_title = options.hook_title;
        self.duration_index = DURATION_PRESETS
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                let distance = |preset: &(f64, f64)| {
                    (preset.0 - options.min_clip_seconds).abs()
                        + (preset.1 - options.max_clip_seconds).abs()
                };
                distance(a).total_cmp(&distance(b))
            })
            .map(|(index, _)| index)
            .unwrap_or(3) as i32;
        self.clip_count = options.clip_count as i32;
        self.output_resolution_index = OUTPUT_RESOLUTIONS
            .iter()
            .position(|resolution| *resolution == options.resolution)
            .unwrap_or(1) as i32;
        self.audio_language_index = language_index(&options.audio_language);
        self.subtitle_language_index = language_index(&options.subtitle_language);
    }

    /// Tick the elapsed timer from the job's start instant.
    fn refresh_elapsed(&mut self) {
        if let Some(started) = self.started_at {
            self.elapsed_seconds = started.elapsed().as_secs();
        }
    }

    /// One technical-log line, stamped with the elapsed time.
    fn push_log(&mut self, line: String) {
        let stamp = crate::format::running_time(self.elapsed_seconds as f64);
        self.log_lines.push(format!("[{stamp}] {line}"));
        if self.log_lines.len() > 200 {
            self.log_lines.drain(..self.log_lines.len() - 200);
        }
    }

    /// Close out the running job's history entry and refresh the list.
    #[allow(clippy::too_many_arguments)]
    fn finish_history(
        &mut self,
        studio: &Studio,
        status: JobStatus,
        clips: usize,
        duration_seconds: f64,
        project_path: Option<String>,
        segment_path: Option<String>,
        message: String,
    ) {
        let Some(mut entry) = self
            .history
            .iter()
            .find(|entry| entry.id == self.history_id)
            .cloned()
        else {
            return;
        };
        entry.status = status;
        entry.clips = clips;
        if duration_seconds > 0.0 {
            entry.duration_seconds = duration_seconds;
        }
        entry.project_path = project_path;
        entry.segment_path = segment_path;
        entry.message = message;
        if let Ok(entries) = history::upsert(&history::history_path(&studio.host.dirs.data), entry)
        {
            self.history = entries;
        }
    }
}

/// The language select's labels: the auto/none row in the interface
/// language, then each language's own name (data, like the captions
/// sheet's list).
fn language_labels(audio: bool) -> slint::ModelRc<slint::SharedString> {
    let first = if audio {
        t("captions.autoDetect")
    } else {
        t("autoClip.subtitleLanguageNone")
    };
    let labels = std::iter::once(slint::SharedString::from(first))
        .chain(LANGUAGE_CODES[1..].iter().map(|code| {
            let name = clipcut_speech::transcribe::LANGUAGES
                .iter()
                .find(|(known, _)| known == code)
                .map(|(_, name)| *name)
                .unwrap_or(code);
            slint::SharedString::from(name)
        }))
        .collect::<Vec<_>>();
    slint::ModelRc::new(slint::VecModel::from(labels))
}

/// The [`LANGUAGE_CODES`] row for `code`; unknown is the auto/none row.
fn language_index(code: &str) -> i32 {
    LANGUAGE_CODES
        .iter()
        .position(|known| *known == code)
        .unwrap_or(0) as i32
}

/// One history row as the dialog lists it: source, when, status, length.
fn history_line(entry: &HistoryEntry) -> String {
    let status = match entry.status {
        JobStatus::Running => t("autoClip.historyRunning"),
        JobStatus::Done => tf("autoClip.historyDone", &[&entry.clips]),
        JobStatus::Cancelled => t("autoClip.historyCancelled"),
        JobStatus::Failed => t("autoClip.historyFailed"),
    };
    let when = crate::format::when_phrase((entry.started_unix.max(0) as u64) * 1000);
    let mut line = format!("{} \u{b7} {when} \u{b7} {status}", entry.source);
    if entry.duration_seconds > 0.0 {
        line.push_str(&format!(
            " \u{b7} {}",
            crate::format::span(entry.duration_seconds)
        ));
    }
    line
}

impl AutoClipPane {
    /// Validate the dialog's fields, claim the clip slot, and start the job.
    fn begin(&mut self, studio: &mut Studio) {
        if self.phase == AutoClipPhase::Running {
            return;
        }
        let url = self.url.trim().to_owned();
        if self.source_kind == 0
            && (!(url.starts_with("http://") || url.starts_with("https://"))
                || !(url.contains("youtube.com") || url.contains("youtu.be")))
        {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.urlNeedsToBeYoutube");
            return;
        }
        // Start/end are optional: empty start means 0:00, empty end means
        // the whole video from the start point.
        let start_seconds = if self.start.trim().is_empty() {
            0.0
        } else {
            let Some(start_seconds) = parse_time(&self.start) else {
                self.phase = AutoClipPhase::Failed;
                self.message = t("autoClip.timeNeedsToBeMmSs");
                return;
            };
            start_seconds
        };
        let end_seconds = if self.end.trim().is_empty() {
            None
        } else {
            let Some(end_seconds) = parse_time(&self.end) else {
                self.phase = AutoClipPhase::Failed;
                self.message = t("autoClip.timeNeedsToBeMmSs");
                return;
            };
            Some(end_seconds)
        };
        if let Some(end_seconds) = end_seconds
            && end_seconds <= start_seconds
        {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.endMustBeAfterStart");
            return;
        }
        if self.source_kind == 1 && self.local_path.trim().is_empty() {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.localFileRequired");
            return;
        }
        // Moments are always picked by the AI provider from Settings,
        // even when Whisper transcribes locally, so that provider's key
        // is required either way. Gemini transcription additionally needs
        // the Gemini key itself, whatever the moments provider is.
        let ai = ai_settings(studio);
        if self.transcription_engine == 1 && ai.gemini_key.is_none() {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.geminiKeyRequired");
            return;
        }
        let Some(provider_key) = ai.provider_key.clone() else {
            self.phase = AutoClipPhase::Failed;
            self.message = tf(
                "autoClip.providerKeyRequired",
                &[&provider_name(ai.provider)],
            );
            return;
        };
        if !(0.0..=1.0).contains(&self.alpha) {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.alphaNeedsToBeBetweenZeroAndOne");
            return;
        }
        if self.preset_index == CaptionPreset::ALL.len() as i32 - 1 {
            if !(0.01..=0.2).contains(&self.caption_size) {
                self.phase = AutoClipPhase::Failed;
                self.message = t("autoClip.sizeNeedsToBeBetween");
                return;
            }
            if parse_color(&self.caption_color).is_none()
                || parse_color(&self.caption_outline_color).is_none()
            {
                self.phase = AutoClipPhase::Failed;
                self.message = t("autoClip.colorNeedsToBeHex");
                return;
            }
            if self.caption_font.trim().is_empty() {
                self.phase = AutoClipPhase::Failed;
                self.message = t("autoClip.fontNeedsAName");
                return;
            }
        }
        let job = match studio.host.clipper.begin() {
            Ok(job) => job,
            Err(error) => {
                self.phase = AutoClipPhase::Failed;
                self.message = error;
                return;
            }
        };
        let cancel = job.cancel_handle();
        let dirs = studio.host.dirs.clone();
        let transcriber = std::sync::Arc::clone(&studio.host.transcriber);
        let output = if self.save_dir.trim().is_empty() {
            dirs.data.join("auto-clip").join("segment.mp4")
        } else {
            std::path::PathBuf::from(self.save_dir.trim()).join("segment.mp4")
        };
        let mut options = self.clip_options();
        // Watermark from Settings > Tampilan & Watermark.
        options.watermark = clipcut_clip::options::WatermarkOptions {
            kind: studio
                .prefs
                .watermark_type
                .clone()
                .unwrap_or_else(|| "none".to_owned()),
            text: studio.prefs.watermark_text.clone().unwrap_or_default(),
            image_path: studio
                .prefs
                .watermark_image_path
                .clone()
                .unwrap_or_default(),
            position: studio
                .prefs
                .watermark_position
                .clone()
                .unwrap_or_else(|| "bottom-right".to_owned()),
            opacity: studio.prefs.watermark_opacity.unwrap_or(0.75),
        };
        // History first: the entry exists (Running) even if the app dies
        // mid-job, and Render ulang / load reuse these exact options.
        let started_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0);
        let entry = HistoryEntry {
            id: history::new_id(started_unix),
            started_unix,
            source: if self.source_kind == 1 {
                Path::new(self.local_path.trim())
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| self.local_path.trim().to_owned())
            } else {
                url.clone()
            },
            local: self.source_kind == 1,
            status: JobStatus::Running,
            clips: 0,
            duration_seconds: 0.0,
            project_path: None,
            segment_path: None,
            message: String::new(),
            options: options.clone(),
        };
        self.history_id = entry.id.clone();
        if let Ok(entries) = history::upsert(&history::history_path(&dirs.data), entry) {
            self.history = entries;
        }
        let clip_job = ClipJob {
            url,
            source_kind: self.source_kind,
            local_path: self.local_path.clone(),
            transcription_engine: self.transcription_engine,
            start: self.start.trim().to_owned(),
            end: self.end.trim().to_owned(),
            output,
            dirs,
            transcriber,
            is_pov: self.is_pov,
            alpha: self.alpha,
            channel_name: (!self.channel_name.trim().is_empty())
                .then(|| self.channel_name.trim().to_owned()),
            download_options: clipcut_clip::download::DownloadOptions {
                max_height: RESOLUTION_HEIGHTS
                    .get(self.resolution_index.max(0) as usize)
                    .copied()
                    .flatten(),
                cookies_from_browser: self.cookies_from_browser,
                cookies_browser: studio.prefs.cookies_source.clone(),
            },
            options,
            provider: ai.provider,
            provider_key,
            provider_model: ai.model,
            gemini_key: ai.gemini_key,
            gemini_model: ai.gemini_model,
            yunet_model_path: ai.yunet_model_path,
        };
        self.phase = AutoClipPhase::Running;
        self.stage_id = if self.source_kind == 1 {
            "prepare-local".to_owned()
        } else {
            "download".to_owned()
        };
        self.stage = stage_label(&self.stage_id);
        self.fraction = 0.0;
        self.overall = 0.0;
        self.step = 0;
        self.message = String::new();
        self.log_lines = Vec::new();
        self.started_at = Some(Instant::now());
        self.elapsed_seconds = 0;
        self.push_log(self.stage.clone());
        spawn_clip(
            move || run_clip(job, cancel, clip_job),
            |studio, _, _, result| {
                studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::Finished(result)));
            },
        );
    }

    /// Open the finished project in the editor. The caption style is
    /// already in the project: it travelled through
    /// [`ClipOptions::captions`] into the builder, so there is no
    /// post-open restyle any more.
    fn open_project(&mut self, studio: &mut Studio) {
        if self.project_path.is_empty() {
            return;
        }
        let folder = Path::new(&self.project_path)
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.project_path.clone());
        if let Err(error) = studio.open_project_at(&folder) {
            self.phase = AutoClipPhase::Failed;
            self.message = error;
            return;
        }
        self.open = false;
    }

    /// Pilih klip hasil dan ambil frame pratinjaunya di latar belakang.
    /// Kegagalan pratinjau hanya menampilkan placeholder.
    fn select_clip(&mut self, index: i32) {
        if self.result_clips.is_empty() {
            self.selected_clip = 0;
            return;
        }
        let index = index.clamp(0, self.result_clips.len() as i32 - 1);
        self.selected_clip = index;
        self.preview_path.clear();
        let clip = &self.result_clips[index as usize];
        let at = (clip.start + clip.end) / 2.0;
        let segment = PathBuf::from(&self.segment_path);
        let keyframes = self.crop_keyframes.clone();
        let out = segment.with_extension(format!("preview-{index}.png"));
        spawn_long(
            move || {
                let path =
                    clipcut_clip::preview::extract_preview_frame(&segment, at, &keyframes, &out)
                        .ok();
                (index, path)
            },
            |studio, _, _, (index, path)| {
                studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::PreviewReady {
                    index,
                    path,
                }))
            },
        );
    }
}

/// Everything one Auto Clip run needs, gathered on the UI thread so
/// [`run_clip`] takes one value instead of twenty arguments.
struct ClipJob {
    url: String,
    source_kind: i32,
    local_path: String,
    transcription_engine: i32,
    start: String,
    end: String,
    output: PathBuf,
    dirs: clipcut_host::AppDirs,
    transcriber: std::sync::Arc<clipcut_speech::Transcriber>,
    is_pov: bool,
    alpha: f32,
    channel_name: Option<String>,
    download_options: clipcut_clip::download::DownloadOptions,
    /// The batch-6 choices: format, focus, captions, hooks, counts.
    options: ClipOptions,
    /// Which AI provider picks the moments (Settings > Auto Clip).
    provider: AiProvider,
    /// That provider's API key, already checked present.
    provider_key: String,
    /// The provider's model (Settings `aiModel`, else its default).
    provider_model: String,
    /// The Gemini key, for Gemini transcription whatever the provider.
    gemini_key: Option<String>,
    /// The Gemini model for Gemini transcription, when Settings names one.
    gemini_model: Option<String>,
    /// The YuNet model path from Settings, when set.
    yunet_model_path: Option<String>,
}

/// The AI settings one run reads: provider, keys and models from the
/// loaded preferences and `settings.json` (the keys the Settings pane
/// owns: `aiProvider`, `openRouterApiKey`/`openrouterApiKey`,
/// `groqApiKey`, `geminiApiKey`, `aiModel` or the per-provider
/// `openrouterModel`/`groqModel`/`geminiModel`, `yunetModelPath`), with
/// the Gemini environment variable as the last fallback for its key.
struct AiSettings {
    provider: AiProvider,
    provider_key: Option<String>,
    model: String,
    gemini_key: Option<String>,
    gemini_model: Option<String>,
    yunet_model_path: Option<String>,
}

fn ai_settings(studio: &Studio) -> AiSettings {
    let settings = std::fs::read_to_string(studio.host.dirs.config.join("settings.json"))
        .ok()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok());
    let string = |key: &str| {
        settings
            .as_ref()
            .and_then(|json| json.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let pref = |value: &Option<String>| {
        value
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let provider = AiProvider::from_id(
        pref(&studio.prefs.ai_provider)
            .or_else(|| string("aiProvider"))
            .as_deref()
            .unwrap_or("gemini"),
    );
    let gemini_key = clipcut_speech::tts::resolve_gemini_api_key(
        string("geminiApiKey")
            .as_deref()
            .or(studio.prefs.gemini_api_key.as_deref()),
    )
    .ok();
    let provider_key = match provider {
        AiProvider::Gemini => gemini_key.clone(),
        AiProvider::OpenRouter => string("openRouterApiKey")
            .or_else(|| string("openrouterApiKey"))
            .or_else(|| pref(&studio.prefs.openrouter_api_key)),
        AiProvider::Groq => string("groqApiKey").or_else(|| pref(&studio.prefs.groq_api_key)),
    };
    let gemini_model = string("geminiModel").or_else(|| pref(&studio.prefs.gemini_model));
    let provider_model = match provider {
        AiProvider::Gemini => gemini_model.clone(),
        AiProvider::OpenRouter => {
            string("openrouterModel").or_else(|| pref(&studio.prefs.openrouter_model))
        }
        AiProvider::Groq => string("groqModel").or_else(|| pref(&studio.prefs.groq_model)),
    };
    let model = string("aiModel")
        .or(provider_model)
        .unwrap_or_else(|| provider.default_model().to_owned());
    AiSettings {
        provider,
        provider_key,
        model,
        gemini_key,
        gemini_model,
        yunet_model_path: string("yunetModelPath")
            .or_else(|| studio.prefs.yunet_model_path.clone()),
    }
}

/// A provider's display name, for error messages. Proper nouns, not
/// translated.
fn provider_name(provider: AiProvider) -> &'static str {
    match provider {
        AiProvider::Gemini => "Gemini",
        AiProvider::OpenRouter => "OpenRouter",
        AiProvider::Groq => "Groq",
    }
}

/// The pipeline, off the UI thread - the same stages as the API's `clip.auto`.
///
/// `_job` is only held, not read: dropping it when this returns releases the
/// clip slot. `cancel` is polled between stages, so Cancel stops the job at
/// the next stage boundary.
fn run_clip(
    _job: clipcut_host::jobs::Job,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    job: ClipJob,
) -> Result<ClipDone, ClipFail> {
    use std::sync::atomic::Ordering;
    let cancelled = || cancel.load(Ordering::Relaxed);
    let fail = |message: String| ClipFail {
        cancelled: cancelled() || message == t("autoClip.cancelled"),
        message,
    };
    let options = &job.options;
    if let Some(parent) = job.output.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let segment = if job.source_kind == 1 {
        report_progress("prepare-local", 0.0);
        let save_dir = job
            .output
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_default();
        clipcut_clip::download::prepare_local_segment(
            std::path::Path::new(&job.local_path),
            &save_dir,
            parse_time(&job.start),
            parse_time(&job.end),
        )
        .map_err(fail)?
    } else {
        report_progress("download", 0.0);
        clipcut_clip::download::download_youtube_segment(
            &job.url,
            if job.start.trim().is_empty() {
                None
            } else {
                Some(job.start.as_str())
            },
            if job.end.trim().is_empty() {
                None
            } else {
                Some(job.end.as_str())
            },
            &job.output,
            Path::new("yt-dlp"),
            Path::new("ffmpeg"),
            job.download_options,
            |progress| {
                if let clipcut_clip::download::DownloadProgress::Percent(percent) = progress {
                    report_progress("download", percent / 100.0);
                }
            },
        )
        .map_err(fail)?;
        job.output.clone()
    };
    let srt_path = segment.with_extension("srt");
    let moments_path = segment.with_extension("moments.json");
    if cancelled() {
        return Err(fail(t("autoClip.cancelled")));
    }
    let audio_language = (!options.audio_language.trim().is_empty())
        .then(|| options.audio_language.trim().to_owned());
    let transcription = if job.transcription_engine == 1 {
        report_progress("transcribe-gemini", 0.0);
        let gemini_key = job
            .gemini_key
            .clone()
            .ok_or_else(|| fail(t("autoClip.geminiKeyRequired")))?;
        clipcut_clip::transcribe::transcribe_segment_gemini_with_language(
            &segment,
            &srt_path,
            &gemini_key,
            job.gemini_model.as_deref(),
            audio_language.as_deref(),
        )
        .map_err(fail)?
    } else {
        report_progress("transcribe", 0.0);
        let model_id =
            clip_auto_model(&job.dirs).map_err(|_| fail(t("autoClip.whisperModelMissing")))?;
        clipcut_clip::transcribe::transcribe_segment_with_language(
            &segment,
            &srt_path,
            &job.dirs,
            &job.transcriber,
            &model_id,
            audio_language.as_deref(),
            |stage| match stage {
                JobStage::Reading | JobStage::Loading => report_progress("transcribe", 0.0),
                JobStage::Working { done, .. } => report_progress("transcribe", done),
            },
        )
        .map_err(fail)?
    };
    if cancelled() {
        return Err(fail(t("autoClip.cancelled")));
    }
    report_progress("moments", 0.0);
    let moments = clipcut_clip::moments::pick_moments_with_options(
        &transcription.segments,
        transcription.duration_seconds,
        job.provider,
        &job.provider_key,
        &job.provider_model,
        options,
    )
    .map_err(fail)?;
    clipcut_clip::moments::save_moments(&moments_path, &moments).map_err(fail)?;
    // Subtitle translation keeps every timing; the moments above were
    // picked from the original words, the captions show the translation.
    let caption_segments = if options.subtitle_language.trim().is_empty() {
        transcription.segments.clone()
    } else {
        clipcut_clip::moments::translate_segments(
            &transcription.segments,
            options.subtitle_language.trim(),
            job.provider,
            &job.provider_key,
            &job.provider_model,
        )
        .map_err(fail)?
    };
    if cancelled() {
        return Err(fail(t("autoClip.cancelled")));
    }
    // When no YuNet model is configured yet, download it automatically
    // first (Klipku's `install_tools` behaviour), reporting progress the
    // same way as the other stages; a failed download falls back to the
    // static center crop inside `track_video`.
    // Only fetch the YuNet model when POV tracking is actually on; with it
    // off, tracking is a static center crop and needs no model or decode.
    // The format decides what tracking looks for (faces, cursor, or
    // neither); the dialog's POV switch can still turn face following
    // off for a static centre crop.
    let mut track_options = TrackOptions::for_format(options.format, job.alpha);
    if !job.is_pov {
        track_options.pov = false;
    }
    let yunet_model_path = job.yunet_model_path.as_deref().map(Path::new);
    let yunet_model = if track_options.pov {
        clipcut_clip::face::ensure_yunet_model_with(yunet_model_path, |progress| {
            report_progress(progress.stage, progress.progress);
        })
    } else {
        None
    };
    report_progress("track", 0.0);
    let tracked = clipcut_clip::face::track_video_with(
        &segment,
        &track_options,
        yunet_model.as_deref(),
        |fraction| report_progress("track", fraction),
        cancelled,
    )
    .map_err(|error| {
        if error == "cancelled" {
            fail(t("autoClip.cancelled"))
        } else {
            fail(error)
        }
    })?;
    if cancelled() {
        return Err(fail(t("autoClip.cancelled")));
    }
    report_progress("project", 0.0);
    // The caption style reaches the builder through `options.captions`;
    // there is no post-open restyle any more.
    let project = clipcut_clip::project::build_project_with_options(
        clipcut_clip::project::BuildProjectParams {
            segment: &segment,
            segments: &caption_segments,
            moments: &moments,
            keyframes: &tracked.keyframes,
            duration_seconds: transcription.duration_seconds,
            source_width: tracked.frame_width,
            source_height: tracked.frame_height,
            channel_name: job.channel_name.as_deref(),
        },
        clipcut_clip::project::LayoutInput {
            options,
            tracked: Some(&tracked),
        },
    )
    .map_err(fail)?;
    Ok(ClipDone {
        project,
        moments: moments.len(),
        keyframes: tracked.keyframes.len(),
        captions: transcription.caption_count,
        segment,
        clips: moments,
        crop_keyframes: tracked.keyframes,
        duration_seconds: transcription.duration_seconds,
    })
}

/// Report one stage's progress back to the window, like export's report.
fn report_progress(stage: &'static str, fraction: f32) {
    on_ui(move |studio, _, _| {
        studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::Progress {
            stage: stage.to_owned(),
            fraction,
        }));
    });
}

/// The readable label for a pipeline stage.
fn stage_label(stage: &str) -> String {
    match stage {
        "download" => t("autoClip.downloading"),
        "transcribe" => t("autoClip.transcribingWhisper"),
        "transcribe-gemini" => t("autoClip.transcribingGemini"),
        "prepare-local" => t("autoClip.preparingLocal"),
        "moments" => t("autoClip.pickingMoments"),
        "track" => t("autoClip.trackingFaces"),
        "project" => t("autoClip.buildingProject"),
        _ => stage.to_owned(),
    }
}

/// Which of the 4 dialog steps a stage belongs to: get video, transcribe,
/// find moments, render/project (tracking is part of rendering).
fn stage_step(stage: &str) -> i32 {
    match stage {
        "download" | "prepare-local" => 0,
        "transcribe" | "transcribe-gemini" => 1,
        "moments" => 2,
        _ => 3,
    }
}

/// The whole job's progress from one stage's: each stage owns a slice of
/// the bar, roughly by how long it takes on a typical segment.
fn overall_progress(stage: &str, fraction: f32) -> f32 {
    let fraction = fraction.clamp(0.0, 1.0);
    match stage {
        "download" | "prepare-local" => 0.20 * fraction,
        "transcribe" | "transcribe-gemini" => 0.20 + 0.30 * fraction,
        "moments" => 0.50 + 0.15 * fraction,
        "track" => 0.65 + 0.25 * fraction,
        "project" => 0.90 + 0.10 * fraction,
        _ => fraction,
    }
}

fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as i64;
    format!("{}:{:02}", total / 60, total % 60)
}

/// The Whisper model to transcribe with: the one in Settings, or the first
/// downloaded one - the same choice as the API's `clip.auto`.
fn clip_auto_model(dirs: &clipcut_host::AppDirs) -> Result<String, String> {
    let selected = std::fs::read_to_string(dirs.config.join("settings.json"))
        .ok()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
        .and_then(|json| {
            json.get("transcriberModel")
                .and_then(|model| model.as_str())
                .map(str::to_owned)
        });
    let status = clipcut_speech::Transcriber::status(dirs)?;
    let downloaded: Vec<_> = status
        .models
        .iter()
        .filter(|model| model.downloaded)
        .collect();
    if let Some(model) = selected
        && downloaded.iter().any(|download| download.id == model)
    {
        return Ok(model);
    }
    downloaded
        .first()
        .map(|model| model.id.clone())
        .ok_or_else(|| t("autoClip.noTranscriptionModel"))
}

/// Parse `"mm:ss"` or `"hh:mm:ss"` into seconds, like the download step expects.
fn parse_time(text: &str) -> Option<f64> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    if parts.len() != 2 && parts.len() != 3 {
        return None;
    }
    let mut seconds = 0.0;
    for part in &parts {
        let value: f64 = part.parse().ok()?;
        if !(0.0..60.0).contains(&value) && *part != parts.last().copied().unwrap_or("") {
            return None;
        }
        seconds = seconds * 60.0 + value;
    }
    Some(seconds)
}

/// Whether `text` is a `"#rrggbb"` (or bare `"rrggbb"`) colour.
fn parse_color(text: &str) -> Option<()> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_parses_mm_ss_and_hh_mm_ss() {
        assert_eq!(parse_time("00:00"), Some(0.0));
        assert_eq!(parse_time("01:30"), Some(90.0));
        assert_eq!(parse_time("01:02:03"), Some(3723.0));
        assert_eq!(parse_time("2:05"), Some(125.0));
        assert_eq!(parse_time(""), None);
        assert_eq!(parse_time("90"), None);
        assert_eq!(parse_time("01:02:03:04"), None);
        assert_eq!(parse_time("ab:cd"), None);
    }

    #[test]
    fn color_parses_hex_with_and_without_hash() {
        assert!(parse_color("#ffffff").is_some());
        assert!(parse_color("ff0000").is_some());
        assert!(parse_color("#fff").is_none());
        assert!(parse_color("gggggg").is_none());
        assert!(parse_color("").is_none());
    }

    #[test]
    fn defaults_match_the_pipeline() {
        let pane = AutoClipPane::default();
        assert!(!pane.is_pov);
        assert!(pane.channel_name.is_empty());
        assert_eq!(pane.alpha, DEFAULT_POV_ALPHA);
        assert_eq!(pane.caption_size, DEFAULT_CAPTION_SIZE);
        assert_eq!(pane.phase, AutoClipPhase::Idle);
        assert_eq!(pane.facecam_share, 0.4);
        assert!(pane.subtitles_on);
    }

    #[test]
    fn dialog_defaults_assemble_to_default_options() {
        let options = AutoClipPane::default().clip_options();
        assert_eq!(options, ClipOptions::default());
    }

    #[test]
    fn options_round_trip_through_the_form() {
        let mut pane = AutoClipPane {
            format_index: 2,
            facecam_share: 0.55,
            focus_prompt: "momen marah".to_owned(),
            compilation: true,
            preset_index: 7,
            caption_font: "Anton".to_owned(),
            caption_size: 0.07,
            caption_color: "#ffd400".to_owned(),
            caption_outline_color: "#111111".to_owned(),
            caption_margin_v: 80.0,
            subtitles_on: false,
            hook_front: true,
            hook_title: true,
            duration_index: 4,
            clip_count: 8,
            output_resolution_index: 0,
            audio_language_index: 1,
            subtitle_language_index: 2,
            ..AutoClipPane::default()
        };
        let options = pane.clip_options();
        assert_eq!(options.format, FormatMode::Gaming);
        assert_eq!(options.resolution, 1280);
        assert_eq!(options.audio_language, "id");
        assert_eq!(options.subtitle_language, "en");
        assert_eq!(
            (options.min_clip_seconds, options.max_clip_seconds),
            (60.0, 90.0)
        );
        assert!(!options.captions.enabled);
        assert_eq!(options.captions.font_family, "Anton");

        let mut loaded = AutoClipPane::default();
        loaded.apply_options(&options);
        assert_eq!(loaded.clip_options(), options);
        pane.format_index = 0;
        assert_eq!(pane.clip_options().format, FormatMode::Auto);
    }

    #[test]
    fn stages_map_to_steps_and_overall() {
        assert_eq!(stage_step("download"), 0);
        assert_eq!(stage_step("prepare-local"), 0);
        assert_eq!(stage_step("transcribe"), 1);
        assert_eq!(stage_step("transcribe-gemini"), 1);
        assert_eq!(stage_step("moments"), 2);
        assert_eq!(stage_step("track"), 3);
        assert_eq!(stage_step("project"), 3);
        assert_eq!(overall_progress("download", 1.0), 0.20);
        assert_eq!(overall_progress("transcribe", 1.0), 0.50);
        assert_eq!(overall_progress("project", 1.0), 1.0);
    }
}
