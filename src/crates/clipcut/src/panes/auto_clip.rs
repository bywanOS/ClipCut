//! Auto Clip: run `clip.auto` from the editor window, like the Export sheet.
//!
//! The editor window does not call the API dispatcher for this - the Export
//! sheet does not call it for export either. Instead this pane claims the
//! window-side one-at-a-time [`Clipper`] slot, then runs the `clipcut-clip`
//! pipeline on the foreground lane through [`spawn_clip`], reporting each
//! stage back to the window with [`on_ui`], exactly like export reports its
//! progress. The stages themselves are unchanged: download the YouTube
//! segment, transcribe it, let Gemini pick the moments, track faces, build
//! the editable 1080x1920 project.
//!
//! The subtitle style the dialog collects is not part of the project
//! builder - the builder always writes its default caption look. It is
//! applied when the finished project is opened, with the existing
//! `Command::SetCaptionLook` on the project's caption lane, so opening an
//! Auto Clip project restyles its captions to what the dialog asked for.

use std::path::{Path, PathBuf};

use clipcut_clip::face::{DEFAULT_POV_ALPHA, TrackOptions};
use clipcut_doc::commands::Command;
use clipcut_doc::model::Color;
use clipcut_speech::JobStage;

use crate::host::{on_ui, spawn_clip, spawn_long};
use crate::i18n::t;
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
/// Resolution choices in dialog order; index 0 is Best (no height cap).
const RESOLUTION_HEIGHTS: [Option<u32>; 5] = [None, Some(1080), Some(720), Some(480), Some(360)];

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
    /// Start the job with the dialog's current fields.
    Start,
    /// Ask the running job to stop.
    Cancel,
    /// Close the dialog.
    Close,
    /// Open the finished project in the editor, with the dialog's subtitle style.
    OpenProject,
    /// One pipeline stage reported its progress, `0.0..=1.0` within the stage.
    Progress {
        stage: String,
        fraction: f32,
    },
    /// The job finished, carrying the built project or the error that stopped it.
    Finished(Result<ClipDone, String>),
}

/// What a finished Auto Clip job leaves behind.
#[derive(Debug, Clone)]
pub struct ClipDone {
    /// The built project file, `<segment-stem>/project.concat`.
    pub project: PathBuf,
    /// How many moments Gemini picked.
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
    /// The subtitle font family.
    pub caption_font: String,
    /// The subtitle size, as a share of the frame height.
    pub caption_size: f32,
    /// The subtitle colour, `"#rrggbb"`.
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
    /// How far the current stage is, `0.0..=1.0`.
    pub fraction: f32,
    /// Why the job failed, or where the finished project is.
    pub message: String,
    /// The built project file, once the job is done.
    pub project_path: String,
    /// How many moments Gemini picked, once the job is done.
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
            fraction: 0.0,
            message: String::new(),
            project_path: String::new(),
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
                self.phase = AutoClipPhase::Idle;
                self.stage = String::new();
                self.fraction = 0.0;
                self.message = String::new();
                self.project_path = String::new();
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
            AutoClipMsg::Start => self.begin(studio),
            AutoClipMsg::Cancel => {
                studio.host.clipper.cancel();
            }
            AutoClipMsg::Close => self.open = false,
            AutoClipMsg::OpenProject => self.open_project(studio),
            AutoClipMsg::Progress { stage, fraction } => {
                if self.phase == AutoClipPhase::Running {
                    self.stage = stage;
                    self.fraction = fraction.clamp(0.0, 1.0);
                }
            }
            AutoClipMsg::Finished(Ok(done)) => {
                self.phase = AutoClipPhase::Done;
                self.stage = t("autoClip.done");
                self.fraction = 1.0;
                self.message = done.project.to_string_lossy().into_owned();
                self.project_path = done.project.to_string_lossy().into_owned();
                self.moments = done.moments;
                self.keyframes = done.keyframes;
                self.captions = done.captions;
                self.result_clips = done.clips;
                self.segment_path = done.segment.to_string_lossy().into_owned();
                self.crop_keyframes = done.crop_keyframes;
                self.preview_path.clear();
                self.select_clip(0);
            }
            AutoClipMsg::Finished(Err(error)) => {
                self.phase = AutoClipPhase::Failed;
                self.message = error;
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
        }
    }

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
        // Moments are always picked with Gemini, even when Whisper
        // transcribes locally, so the key is required either way. The
        // CLIPCUT_GEMINI_API_KEY environment variable counts too.
        if clipcut_speech::tts::resolve_gemini_api_key(studio.prefs.gemini_api_key.as_deref())
            .is_err()
        {
            self.phase = AutoClipPhase::Failed;
            self.message = if self.transcription_engine == 1 {
                t("autoClip.geminiKeyRequired")
            } else {
                t("autoClip.momentsGeminiKeyRequired")
            };
            return;
        }
        if !(0.0..=1.0).contains(&self.alpha) {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.alphaNeedsToBeBetweenZeroAndOne");
            return;
        }
        if !(0.01..=0.2).contains(&self.caption_size) {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.sizeNeedsToBeBetween");
            return;
        }
        if parse_color(&self.caption_color).is_none() {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.colorNeedsToBeHex");
            return;
        }
        if self.caption_font.trim().is_empty() {
            self.phase = AutoClipPhase::Failed;
            self.message = t("autoClip.fontNeedsAName");
            return;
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
        let is_pov = self.is_pov;
        let alpha = self.alpha;
        let start = self.start.trim().to_owned();
        let end = self.end.trim().to_owned();
        let source_kind = self.source_kind;
        let local_path = self.local_path.clone();
        let transcription_engine = self.transcription_engine;
        let channel_name =
            (!self.channel_name.trim().is_empty()).then(|| self.channel_name.trim().to_owned());
        let resolution_index = self.resolution_index;
        let cookies_from_browser = self.cookies_from_browser;
        self.phase = AutoClipPhase::Running;
        self.stage = stage_label(if self.source_kind == 1 {
            "prepare-local"
        } else {
            "download"
        });
        self.fraction = 0.0;
        self.message = String::new();
        spawn_clip(
            move || {
                run_clip(
                    job,
                    cancel,
                    url,
                    source_kind,
                    local_path,
                    transcription_engine,
                    start,
                    end,
                    output,
                    dirs,
                    transcriber,
                    is_pov,
                    alpha,
                    channel_name,
                    clipcut_clip::download::DownloadOptions {
                        max_height: RESOLUTION_HEIGHTS
                            .get(resolution_index.max(0) as usize)
                            .copied()
                            .flatten(),
                        cookies_from_browser,
                    },
                )
            },
            |studio, _, _, result| {
                studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::Finished(result)));
            },
        );
    }
}

impl AutoClipPane {
    /// Open the finished project in the editor, with the dialog's subtitle style.
    ///
    /// This is the app's existing project-open path: the project folder is
    /// the parent of the built `project.concat` file, and
    /// [`Studio::open_project_at`] opens it. The subtitle style is then
    /// applied to the project's caption lane with the existing
    /// `Command::SetCaptionLook` - the project builder itself is untouched.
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
        self.apply_caption_style(studio);
        self.open = false;
    }

    /// Restyle the open project's caption lane to the dialog's subtitle style.
    fn apply_caption_style(&self, studio: &mut Studio) {
        let Some(lane) = crate::srt::busiest_title_lane(studio.doc()) else {
            return;
        };
        let Some(view) = crate::doc_view::lane(studio.doc(), lane) else {
            return;
        };
        let Some(mut look) = view.captions.clone() else {
            return;
        };
        look.title.font_family = self.caption_font.clone();
        look.title.font_size = self.caption_size as f64;
        if let Some(color) = parse_color(&self.caption_color) {
            look.title.color = color;
        }
        if let Some(color) = parse_color(&self.caption_outline_color) {
            look.title.stroke_color = color;
        }
        if look.title.stroke_width <= 0.0 {
            // Stroke width is a share of the frame height (0.012 is a
            // typical outline); 3.0 here once meant a stroke three frames
            // tall, which swallowed the caption text whole.
            look.title.stroke_width = 3.0 / 1920.0;
        }
        // margin_v is pixels from the bottom of the 1080x1920 frame;
        // offset_y is the caption centre as a share of frame height.
        look.offset_y = (0.5 - self.caption_margin_v / 1920.0).clamp(-0.5, 0.5);
        studio.apply(Command::SetCaptionLook {
            lane,
            look: Some(look),
        });
    }
}

/// The pipeline, off the UI thread - the same stages as the API's `clip.auto`.
///
/// `_job` is only held, not read: dropping it when this returns releases the
/// clip slot. `cancel` is polled between stages, so Cancel stops the job at
/// the next stage boundary.
#[allow(clippy::too_many_arguments)]
fn run_clip(
    _job: clipcut_host::jobs::Job,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
) -> Result<ClipDone, String> {
    use std::sync::atomic::Ordering;
    let cancelled = || cancel.load(Ordering::Relaxed);
    if let Some(parent) = output.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let segment = if source_kind == 1 {
        report_progress("prepare-local", 0.0);
        let save_dir = output.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        clipcut_clip::download::prepare_local_segment(
            std::path::Path::new(&local_path),
            &save_dir,
            parse_time(&start),
            parse_time(&end),
        )?
    } else {
        report_progress("download", 0.0);
        clipcut_clip::download::download_youtube_segment(
            &url,
            if start.trim().is_empty() {
                None
            } else {
                Some(start.as_str())
            },
            if end.trim().is_empty() {
                None
            } else {
                Some(end.as_str())
            },
            &output,
            Path::new("yt-dlp"),
            Path::new("ffmpeg"),
            download_options,
            |progress| {
                if let clipcut_clip::download::DownloadProgress::Percent(percent) = progress {
                    report_progress("download", percent / 100.0);
                }
            },
        )?;
        output.clone()
    };
    let srt_path = segment.with_extension("srt");
    let moments_path = segment.with_extension("moments.json");
    if cancelled() {
        return Err(t("autoClip.cancelled"));
    }
    let transcription = if transcription_engine == 1 {
        report_progress("transcribe-gemini", 0.0);
        let (gemini_key, _, gemini_model) = clip_auto_settings(&dirs);
        let gemini_key = gemini_key
            .map(|k| k.trim().to_string())
            .filter(|k| !k.is_empty())
            .ok_or_else(|| t("autoClip.geminiKeyRequired"))?;
        clipcut_clip::transcribe::transcribe_segment_gemini(
            &segment,
            &srt_path,
            &gemini_key,
            gemini_model.as_deref(),
        )?
    } else {
        report_progress("transcribe", 0.0);
        let model_id = clip_auto_model(&dirs).map_err(|_| t("autoClip.whisperModelMissing"))?;
        clipcut_clip::transcribe::transcribe_segment(
            &segment,
            &srt_path,
            &dirs,
            &transcriber,
            &model_id,
            |stage| match stage {
                JobStage::Reading | JobStage::Loading => report_progress("transcribe", 0.0),
                JobStage::Working { done, .. } => report_progress("transcribe", done),
            },
        )?
    };
    if cancelled() {
        return Err(t("autoClip.cancelled"));
    }
    let (gemini_api_key, yunet_model_path, gemini_model) = clip_auto_settings(&dirs);
    let yunet_model = yunet_model_path.as_deref().map(std::path::Path::new);
    report_progress("moments", 0.0);
    let moments = clipcut_clip::moments::pick_moments(
        &transcription.segments,
        transcription.duration_seconds,
        gemini_api_key.as_deref(),
        gemini_model.as_deref(),
    )?;
    clipcut_clip::moments::save_moments(&moments_path, &moments)?;
    if cancelled() {
        return Err(t("autoClip.cancelled"));
    }
    // When no YuNet model is configured yet, download it automatically
    // first (Klipku's `install_tools` behaviour), reporting progress the
    // same way as the other stages; a failed download falls back to the
    // static center crop inside `track_video`.
    // Only fetch the YuNet model when POV tracking is actually on; with it
    // off, tracking is a static center crop and needs no model or decode.
    let yunet_model = if is_pov {
        clipcut_clip::face::ensure_yunet_model_with(yunet_model, |progress| {
            report_progress(progress.stage, progress.progress);
        })
    } else {
        None
    };
    report_progress("track", 0.0);
    let tracked = clipcut_clip::face::track_video_with(
        &segment,
        &TrackOptions { pov: is_pov, alpha },
        yunet_model.as_deref(),
        |fraction| report_progress("track", fraction),
        cancelled,
    )
    .map_err(|error| {
        if error == "cancelled" {
            t("autoClip.cancelled")
        } else {
            error
        }
    })?;
    if cancelled() {
        return Err(t("autoClip.cancelled"));
    }
    report_progress("project", 0.0);
    let project =
        clipcut_clip::project::build_project(clipcut_clip::project::BuildProjectParams {
            segment: &segment,
            segments: &transcription.segments,
            moments: &moments,
            keyframes: &tracked.keyframes,
            duration_seconds: transcription.duration_seconds,
            source_width: tracked.frame_width,
            source_height: tracked.frame_height,
            channel_name: channel_name.as_deref(),
        })?;
    Ok(ClipDone {
        project,
        moments: moments.len(),
        keyframes: tracked.keyframes.len(),
        captions: transcription.caption_count,
        segment,
        clips: moments,
        crop_keyframes: tracked.keyframes,
    })
}

/// Report one stage's progress back to the window, like export's report.
fn report_progress(stage: &'static str, fraction: f32) {
    let label = stage_label(stage);
    on_ui(move |studio, _, _| {
        studio.handle(crate::panes::Msg::AutoClip(AutoClipMsg::Progress {
            stage: label,
            fraction,
        }));
    });
}

/// The readable label for a pipeline stage.
impl AutoClipPane {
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

fn format_time(seconds: f64) -> String {
    let total = seconds.max(0.0).round() as i64;
    format!("{}:{:02}", total / 60, total % 60)
}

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

/// The Whisper model to transcribe with: the one in Settings, or the first
/// downloaded one - the same choice as the API's `clip.auto`.
/// The Auto Clip settings: the Gemini API key and the YuNet model path, as
/// set in Settings; absent is no key or path there, and the stages fall
/// back to their environment variables then. A settings file that cannot
/// be read is no settings at all. Returns
/// `(gemini_api_key, yunet_model_path, gemini_model)`.
fn clip_auto_settings(
    dirs: &clipcut_host::AppDirs,
) -> (Option<String>, Option<String>, Option<String>) {
    let settings = std::fs::read_to_string(dirs.config.join("settings.json"))
        .ok()
        .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok());
    let string = |key: &str| {
        settings
            .as_ref()
            .and_then(|json| json.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    (
        string("geminiApiKey"),
        string("yunetModelPath"),
        string("geminiModel"),
    )
}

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

/// Parse `"#rrggbb"` or `"rrggbb"` into a colour.
fn parse_color(text: &str) -> Option<Color> {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some(Color::rgb(channel(0)?, channel(2)?, channel(4)?))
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
    }
}
