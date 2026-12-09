//! Build an editable ClipCut project from the `clip.auto` outputs.
//!
//! Klipku auto-cut step 5 (project builder), batch 6 layouts. The
//! pipeline produces a downloaded segment, a transcript, moments and
//! tracking (crop keyframes plus per-sample faces/cursor/screen
//! scores). This module turns those into a ClipCut project the user
//! can still fix in the timeline, laid out per
//! [`crate::options::FormatMode`]:
//!
//! - Face 9:16: cover crop following the face keyframes; two faces
//!   split top/bottom as two items.
//! - Gaming/tutorial: main content full frame, facecam as a rounded
//!   overlay in the bottom-right corner.
//! - BlurBg: blurred cover copy behind the whole fitted video.
//! - Square 1:1 / Landscape 16:9 frame sizes.
//! - Cursor 9:16: crop keyframes following the detected cursor.
//! - Auto: per-span talking-head (face layout) or tutorial (screen
//!   with dynamic cursor-focus zoom + person overlay), switching
//!   inside one clip.
//!
//! Compilation keeps every moment in one sequence, separated by a
//! clear gap with a titled marker per moment; without it each moment
//! is its own sequence (tab). Captions are word-timed items
//! with the active word styled (Kata Aktif presets), on a caption
//! lane whose look matches the items.
//!
//! The project is a ClipCut project folder, written with the same
//! code the editor uses: `clipcut_host::projects::create` writes the
//! `concat.json` manifest, and `clipcut_doc::save::save_document`
//! writes the document as `project.concat` inside it.
//!
//! Keyframe placement: animated picture values are keyed by absolute
//! source time. The model evaluates a key through
//! `share_of(item, key.at)`, which is `(key.at - item.offset) /
//! item.len`, so a key's `at` tick is a time in the source file and
//! the clip's `offset` (the moment's start) is subtracted by the
//! engine. The builder stores each key at its absolute source time.
//!
//! Picture geometry: a picture is fitted (contain) into the frame,
//! `picture.scale` multiplies that fitted size, and
//! `picture.offset_x/y` move it from centred as shares of the frame
//! width/height. `picture.crop` cuts shares off the source edges
//! before fitting. A band layout (split, gaming, overlay) crops a
//! window around the subject and scales it to exactly fill its band,
//! so nothing spills into the neighbouring band; only `offset_x`
//! animates inside the crop's margin.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use clipcut_doc::model::{
    Animated, CaptionLook, Color, ColorSpace, Content, Crop, Effect, Entry, Frame, Item, ItemId,
    Key, Lane, LaneId, Marker, MarkerId, Mask, MaskId, MaskMode, MaskShape, MaskSource, Media,
    MediaCut, MediaId, MediaKind, Model, OrderKey, Residual, Sequence, SequenceId, Size,
    SoundStream, TextCase, TextRun, Title,
};
use clipcut_doc::{
    Document, Draft, Origin, Rate, Rejected, Tick, TickDur, TickLen, TICKS_PER_SECOND,
};
use clipcut_speech::transcribe::Segment;

use crate::analysis::{layout_spans, LayoutKind};
use crate::face::{CropKeyframe, TrackSample, TrackedVideo};
use crate::moments::Moment;
use crate::options::{CaptionOptions, CaptionPreset, ClipOptions, FormatMode};

/// Width of the default project timeline, in pixels (9:16 portrait).
pub const PROJECT_WIDTH: u32 = 1080;
/// Height of the default project timeline, in pixels (9:16 portrait).
pub const PROJECT_HEIGHT: u32 = 1920;
/// Timeline frame rate, frames per second.
pub const PROJECT_RATE_NUM: i64 = 30;
/// Timeline frame rate denominator.
pub const PROJECT_RATE_DEN: i64 = 1;
/// The blur package the BlurBg background uses (verified against the
/// effects catalogue manifest: `radius` param, 1..=50 px).
pub const BLUR_PACKAGE: &str = "concat.gaussian-blur";
/// Blur radius for the BlurBg background, in the package's pixels.
pub const BLUR_RADIUS: f64 = 40.0;
/// Seconds of the strongest moment prepended as a hook.
pub const HOOK_SECONDS: f64 = 5.0;
/// Seconds the hook title stays up.
pub const HOOK_TITLE_SECONDS: f64 = 3.0;
/// Empty seconds between moments in one compilation timeline, so each
/// titled moment reads as its own clip without spawning projects.
pub const MOMENT_GAP_SECONDS: f64 = 2.0;

/// Inputs for [`build_project`].
#[derive(Debug, Clone, Copy)]
pub struct BuildProjectParams<'a> {
    /// The downloaded segment file. Only its path and name are stored.
    pub segment: &'a Path,
    /// The transcript.
    pub segments: &'a [Segment],
    /// The picked moments.
    pub moments: &'a [Moment],
    /// The face tracking crop keyframes.
    pub keyframes: &'a [CropKeyframe],
    /// The segment's length, in seconds.
    pub duration_seconds: f64,
    /// The segment video's frame width, as probed by the track stage.
    pub source_width: u32,
    /// The segment video's frame height, as probed by the track stage.
    pub source_height: u32,
    /// The uploader channel name, stored in the manifest when non-blank.
    pub channel_name: Option<&'a str>,
}

/// The batch-6 layout inputs for [`build_project_with_options`]: the
/// dialog options and the full tracking result (per-sample faces,
/// cursor and screen scores). Without `tracked`, layouts that need
/// samples fall back to the crop keyframes / centre.
#[derive(Debug, Clone, Copy)]
pub struct LayoutInput<'a> {
    /// Format, captions, hook, compilation, resolution.
    pub options: &'a ClipOptions,
    /// Tracking samples, when the track stage produced them.
    pub tracked: Option<&'a TrackedVideo>,
}

/// Build the project with the pre-batch-6 behaviour: Face 9:16, all
/// moments back to back in one sequence, default captions.
pub fn build_project(params: BuildProjectParams<'_>) -> Result<PathBuf, String> {
    let options = ClipOptions {
        format: FormatMode::Face,
        compilation: true,
        ..ClipOptions::default()
    };
    build_project_with_options(
        params,
        LayoutInput {
            options: &options,
            tracked: None,
        },
    )
}

/// Build the ClipCut project for a finished `clip.auto` run and save
/// it next to the segment, laid out per `layout.options`.
///
/// The segment file itself is never read: only its path and name are
/// stored, so building from fake inputs needs no real video file.
/// Returns the path of the saved project file
/// (`<segment-stem>/project.concat`).
pub fn build_project_with_options(
    params: BuildProjectParams<'_>,
    layout: LayoutInput<'_>,
) -> Result<PathBuf, String> {
    let options = layout.options.clone().sanitized();
    if params.duration_seconds <= 0.0 || !params.duration_seconds.is_finite() {
        return Err(format!(
            "cannot build a project for a segment of {} seconds",
            params.duration_seconds
        ));
    }
    if params.source_width == 0 || params.source_height == 0 {
        return Err(format!(
            "cannot build a project for a {}x{} source",
            params.source_width, params.source_height
        ));
    }
    let segment = params.segment;
    let name = segment
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .ok_or_else(|| format!("segment has no file name: {}", segment.display()))?;
    let parent = segment
        .parent()
        .ok_or_else(|| format!("segment has no parent folder: {}", segment.display()))?;
    let parent_str = parent.to_string_lossy().into_owned();
    let root = parent.join(&name);
    if clipcut_host::projects::is_project(&root) {
        // A project this pipeline built before: a re-run replaces its
        // own output, like the .moments.json beside it.
        std::fs::remove_dir_all(&root)
            .map_err(|error| format!("could not replace {}: {error}", root.display()))?;
    } else if root.exists() {
        return Err(format!(
            "{} already exists and is not a ClipCut project",
            root.display()
        ));
    }
    let (frame_w, frame_h) = options.format.frame_size(options.resolution);
    let channel_name = params
        .channel_name
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let info = clipcut_host::projects::create_with_channel(
        &parent_str,
        &name,
        frame_w,
        frame_h,
        PROJECT_RATE_NUM,
        PROJECT_RATE_DEN,
        [0, 0, 0, 255],
        channel_name,
    )
    .map_err(|error| format!("could not create the project folder: {error}"))?;
    let samples: &[TrackSample] = layout
        .tracked
        .map(|tracked| tracked.samples.as_slice())
        .unwrap_or(&[]);
    let document = build_document(&params, &name, &options, samples)?;
    let project_path = Path::new(&info.path).join(clipcut_host::session::DOCUMENT);
    clipcut_doc::save::save_document(&project_path, &document)
        .map_err(|error| format!("could not save {}: {error}", project_path.display()))?;
    Ok(project_path)
}

/// One moment as a clip range on the source timeline.
#[derive(Debug, Clone, PartialEq)]
struct ClipRange {
    start: f64,
    end: f64,
    title: String,
    score: f32,
}

/// The moments as clip ranges, in time order, clamped to the segment
/// and never overlapping. With no usable moments, one whole-segment
/// clip titled with the segment name.
fn clip_ranges(moments: &[Moment], duration_seconds: f64, name: &str) -> Vec<ClipRange> {
    if moments.is_empty() {
        return vec![ClipRange {
            start: 0.0,
            end: duration_seconds,
            title: name.to_string(),
            score: 1.0,
        }];
    }
    let mut sorted: Vec<&Moment> = moments.iter().collect();
    sorted.sort_by(|a, b| a.start.total_cmp(&b.start));
    let mut ranges = Vec::new();
    let mut previous_end = 0.0;
    for moment in sorted {
        let start = moment.start.max(previous_end).max(0.0);
        let end = moment.end.min(duration_seconds);
        if end - start <= 0.0 {
            continue;
        }
        ranges.push(ClipRange {
            start,
            end,
            title: moment.title.clone(),
            score: moment.score,
        });
        previous_end = end;
    }
    if ranges.is_empty() {
        return vec![ClipRange {
            start: 0.0,
            end: duration_seconds,
            title: name.to_string(),
            score: 1.0,
        }];
    }
    ranges
}

/// Which lane of a sequence an item goes on. Lanes are created on
/// first use, in stack order: main picture, second picture (split
/// bottom / gameplay / blurred foreground / person overlay),
/// captions, the small karaoke line, the hook title on top.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Main,
    Second,
    Caption,
    Karaoke,
    HookTitle,
    Watermark,
}

impl Role {
    fn order_key(self) -> &'static str {
        match self {
            Role::Main => "a",
            Role::Second => "c",
            Role::Caption => "e",
            Role::Karaoke => "g",
            Role::HookTitle => "i",
            Role::Watermark => "k",
        }
    }
}

/// How one media item's picture is placed.
#[derive(Debug, Clone)]
struct Placement {
    scale: Animated<f64>,
    offset_x: Animated<f64>,
    offset_y: Animated<f64>,
    crop: Option<Crop>,
    /// Rounded-corner mask size (width, height in picture shorter-side
    /// units) for a facecam overlay; None for full-frame/band items.
    rounded: Option<(f64, f64)>,
}

impl Placement {
    /// The whole source fitted into the frame, centred.
    fn fitted() -> Placement {
        Placement {
            scale: Animated::fixed(1.0),
            offset_x: Animated::fixed(0.0),
            offset_y: Animated::fixed(0.0),
            crop: None,
            rounded: None,
        }
    }
}

struct Builder<'a> {
    draft: Draft<Model>,
    media_id: MediaId,
    options: &'a ClipOptions,
    segments: &'a [Segment],
    keyframes: &'a [CropKeyframe],
    samples: &'a [TrackSample],
    duration: f64,
    source_w: u32,
    source_h: u32,
    frame_w: u32,
    frame_h: u32,
    lanes: Vec<(SequenceId, Role, LaneId)>,
    /// Occupied tick intervals per lane, so no two items ever overlap
    /// on one lane however the timings arrived (overlapping Whisper
    /// segments, hook + compilation blocks, tick rounding).
    occupied: Vec<(LaneId, i64, i64)>,
}

fn build_document(
    params: &BuildProjectParams<'_>,
    name: &str,
    options: &ClipOptions,
    samples: &[TrackSample],
) -> Result<Document<Model>, String> {
    let clips = clip_ranges(params.moments, params.duration_seconds, name);
    let (frame_w, frame_h) = options.format.frame_size(options.resolution);
    let doc = Document::<Model>::new();
    let mut draft = doc.begin("Build auto-cut project", Origin(0));
    let media_id: MediaId = draft
        .mint()
        .map_err(|error| format!("could not mint a media id: {error:?}"))?;
    draft
        .media
        .insert(
            media_id,
            Media {
                path: params.segment.to_string_lossy().into_owned(),
                name: name.to_string(),
                kind: MediaKind::Video,
                length: Some(tick_len(params.duration_seconds)),
                rate: None,
                size: Size::new(params.source_width, params.source_height),
                has_sound: true,
                streams: vec![SoundStream {
                    index: 1,
                    channels: 2,
                    sample_rate: 48_000,
                    codec: "aac".to_string(),
                    ..SoundStream::default()
                }],
                ..Media::default()
            },
        )
        .map_err(|error| format!("could not add the segment as media: {error:?}"))?;
    let mut builder = Builder {
        draft,
        media_id,
        options,
        segments: params.segments,
        keyframes: params.keyframes,
        samples,
        duration: params.duration_seconds,
        source_w: params.source_width,
        source_h: params.source_height,
        frame_w,
        frame_h,
        lanes: Vec::new(),
        occupied: Vec::new(),
    };
    // Compilation: every moment in one sequence. Otherwise one
    // sequence (tab) per moment, so each clip exports on its own.
    let sequences: Vec<(String, Vec<ClipRange>)> = if options.compilation || clips.len() == 1 {
        let title = if options.compilation && clips.len() > 1 {
            format!("{name} (Kompilasi)")
        } else if clips.len() == 1 && !clips[0].title.trim().is_empty() {
            clips[0].title.clone()
        } else {
            name.to_string()
        };
        vec![(title, clips.clone())]
    } else {
        clips
            .iter()
            .enumerate()
            .map(|(index, clip)| {
                let title = if clip.title.trim().is_empty() {
                    format!("Klip {}", index + 1)
                } else {
                    clip.title.clone()
                };
                (title, vec![clip.clone()])
            })
            .collect()
    };
    // The hook is the strongest moment's first seconds.
    let strongest = clips
        .iter()
        .max_by(|a, b| a.score.total_cmp(&b.score))
        .cloned();
    let mut sequence_ids = Vec::new();
    for (title, sequence_clips) in &sequences {
        let sequence = builder.add_sequence(title)?;
        sequence_ids.push(sequence);
        let mut timeline = 0.0;
        if options.hook_front {
            if let Some(hook) = &strongest {
                let hook_range = ClipRange {
                    start: hook.start,
                    end: (hook.start + HOOK_SECONDS).min(hook.end),
                    title: hook.title.clone(),
                    score: hook.score,
                };
                if hook_range.end > hook_range.start {
                    builder.add_block(sequence, &hook_range, timeline)?;
                    timeline += hook_range.end - hook_range.start;
                }
            }
        }
        for (index, clip) in sequence_clips.iter().enumerate() {
            if index > 0 && sequence_clips.len() > 1 {
                timeline += MOMENT_GAP_SECONDS;
            }
            if sequence_clips.len() > 1 {
                builder.add_moment_marker(sequence, clip, timeline)?;
            }
            builder.add_block(sequence, clip, timeline)?;
            timeline += clip.end - clip.start;
        }
        if options.hook_title {
            let title = sequence_clips
                .first()
                .map(|clip| clip.title.trim())
                .filter(|title| !title.is_empty())
                .unwrap_or(title.as_str());
            builder.add_hook_title(sequence, title, timeline.min(HOOK_TITLE_SECONDS))?;
        }
        builder.add_watermark(sequence, timeline)?;
    }
    builder.draft.view.showing = sequence_ids.first().copied();
    builder.draft.view.tabs = sequence_ids;
    let commit = builder.draft.commit().map_err(|rejected| match rejected {
        Rejected::Invalid(violations) => format!(
            "Proyek gagal dibangun: {} aturan dokumen dilanggar. Coba Render ulang; kalau tetap gagal, laporkan ke Wanna.",
            violations.len()
        ),
        Rejected::Unminted(ids) => format!(
            "Proyek gagal dibangun: {} id tidak dikenal. Coba Render ulang.",
            ids.len()
        ),
    })?;
    Ok(commit.into_document())
}

impl Builder<'_> {
    fn add_sequence(&mut self, title: &str) -> Result<SequenceId, String> {
        let sequence: SequenceId = self
            .draft
            .mint()
            .map_err(|error| format!("could not mint a sequence id: {error:?}"))?;
        let frame = Frame {
            width: NonZeroU32::new(self.frame_w).expect("frame width above zero"),
            height: NonZeroU32::new(self.frame_h).expect("frame height above zero"),
            rate: Rate::FPS_30,
            canvas: Color::BLACK,
            color: ColorSpace::Sdr,
        };
        let title = if title.trim().is_empty() {
            "Klip"
        } else {
            title.trim()
        };
        self.draft
            .sequences
            .insert(sequence, Sequence::new(title, frame))
            .map_err(|error| format!("could not add the sequence: {error:?}"))?;
        Ok(sequence)
    }

    fn add_moment_marker(
        &mut self,
        sequence: SequenceId,
        clip: &ClipRange,
        timeline: f64,
    ) -> Result<(), String> {
        let id: MarkerId = self
            .draft
            .mint()
            .map_err(|error| format!("could not mint a marker id: {error:?}"))?;
        let name = if clip.title.trim().is_empty() {
            "Klip".to_string()
        } else {
            clip.title.trim().to_string()
        };
        let marker = Marker {
            id,
            at: tick(timeline),
            len: TickDur::new(((clip.end - clip.start) * TICKS_PER_SECOND as f64).round() as i64),
            name,
            color: Some(Color::rgb(0xff, 0xc8, 0x00)),
            residual: Residual::default(),
        };
        self.draft
            .sequences
            .update(sequence, |value| value.markers.push(Entry::Known(marker)))
            .map_err(|error| format!("could not add a moment marker: {error:?}"))
    }

    fn lane(&mut self, sequence: SequenceId, role: Role) -> Result<LaneId, String> {
        if let Some((_, _, lane)) = self
            .lanes
            .iter()
            .find(|(seq, held, _)| *seq == sequence && *held == role)
        {
            return Ok(*lane);
        }
        let lane: LaneId = self
            .draft
            .mint()
            .map_err(|error| format!("could not mint a lane id: {error:?}"))?;
        let mut value = Lane::new(
            sequence,
            OrderKey::parse(role.order_key())
                .map_err(|error| format!("bad lane order: {error:?}"))?,
        );
        match role {
            Role::Caption => value.captions = Some(caption_look_for(&self.options.captions)),
            Role::Karaoke => value.captions = Some(karaoke_small_look(&self.options.captions)),
            _ => {}
        }
        self.draft
            .lanes
            .insert(lane, value)
            .map_err(|error| format!("could not add a lane: {error:?}"))?;
        self.lanes.push((sequence, role, lane));
        Ok(lane)
    }

    fn add_item(&mut self, mut item: Item) -> Result<(), String> {
        // Lane-overlap guard in ticks: shift a start that lands inside
        // an occupied stretch to its end, trim an end that runs into
        // the next stretch, drop what is left with no length. This is
        // the last line of defence behind the caption-plan sanitiser.
        let mut start = item.start.get();
        let mut end = start.saturating_add(item.len.get());
        for &(lane, from, to) in &self.occupied {
            if lane != item.lane {
                continue;
            }
            if start >= from && start < to {
                start = to;
            }
            if start < from && end > from {
                end = from;
            }
        }
        if end <= start {
            return Ok(());
        }
        let shift = start - item.start.get();
        if shift != 0 {
            item.offset = Tick::new(item.offset.get().saturating_add(shift));
        }
        item.start = Tick::new(start);
        item.len = TickLen::new(end - start).expect("positive length checked above");
        self.occupied.push((item.lane, start, end));
        let id: ItemId = self
            .draft
            .mint()
            .map_err(|error| format!("could not mint a clip id: {error:?}"))?;
        self.draft
            .items
            .insert(id, item)
            .map_err(|error| format!("could not add a clip: {error:?}"))
    }

    /// One media item showing `range` at `timeline`, placed per
    /// `placement`. Only one item per stretch is audible; duplicates
    /// (split bottom, gameplay, blurred background, overlay) are
    /// muted so the sound never doubles.
    #[allow(clippy::too_many_arguments)]
    fn add_media(
        &mut self,
        sequence: SequenceId,
        role: Role,
        range: &ClipRange,
        timeline: f64,
        name: &str,
        placement: Placement,
        muted: bool,
        blur: bool,
    ) -> Result<(), String> {
        let lane = self.lane(sequence, role)?;
        let mut item = Item::new(
            lane,
            tick(timeline),
            tick_len(range.end - range.start),
            Content::Media(MediaCut::whole(self.media_id)),
        );
        item.offset = tick(range.start);
        item.name = name.to_string();
        item.picture.scale = placement.scale;
        item.picture.offset_x = placement.offset_x;
        item.picture.offset_y = placement.offset_y;
        item.picture.crop = placement.crop;
        if name.contains("(overlay)") || name.contains("(facecam)") {
            if let Some((width, height)) = placement.rounded {
                let mask_id: MaskId = self
                    .draft
                    .mint()
                    .map_err(|error| format!("could not mint a mask id: {error:?}"))?;
                item.masks.push(Entry::Known(Mask {
                    id: mask_id,
                    name: "Facecam rounded".to_string(),
                    mode: MaskMode::Add,
                    invert: false,
                    source: MaskSource::Shape {
                        shape: MaskShape::Rectangle,
                        width: Animated::fixed(width),
                        height: Animated::fixed(height),
                        roundness: Animated::fixed(0.18),
                    },
                    x: Animated::fixed(0.0),
                    y: Animated::fixed(0.0),
                    scale: Animated::fixed(1.0),
                    rotation: Animated::fixed(0.0),
                    feather: Animated::fixed(0.0),
                    expand: Animated::fixed(0.0),
                    opacity: Animated::fixed(1.0),
                    residual: Residual::default(),
                }));
            }
        }
        item.sound.muted = muted;
        if blur {
            let effect_id = self
                .draft
                .mint()
                .map_err(|error| format!("could not mint an effect id: {error:?}"))?;
            let mut effect = Effect::new(effect_id, BLUR_PACKAGE);
            effect.params.insert(
                "radius".to_string(),
                Animated {
                    value: Some(BLUR_RADIUS),
                    keys: Vec::new(),
                },
            );
            item.effects.push(Entry::Known(effect));
        }
        self.add_item(item)
    }

    /// One clip block: its layout items plus its captions.
    fn add_block(
        &mut self,
        sequence: SequenceId,
        range: &ClipRange,
        timeline: f64,
    ) -> Result<(), String> {
        match self.options.format {
            FormatMode::Face | FormatMode::Square => {
                self.face_layout(sequence, range, timeline, range.start, range.end)?
            }
            FormatMode::Gaming => self.gaming_layout(sequence, range, timeline)?,
            FormatMode::BlurBg => {
                let cover = Placement {
                    scale: Animated::fixed(cover_scale(
                        self.source_w,
                        self.source_h,
                        self.frame_w,
                        self.frame_h,
                    )),
                    ..Placement::fitted()
                };
                self.add_media(
                    sequence,
                    Role::Main,
                    range,
                    timeline,
                    &format!("{} (latar blur)", range.title),
                    cover,
                    true,
                    true,
                )?;
                self.add_media(
                    sequence,
                    Role::Second,
                    range,
                    timeline,
                    &range.title,
                    Placement::fitted(),
                    false,
                    false,
                )?;
            }
            FormatMode::Landscape => {
                self.add_media(
                    sequence,
                    Role::Main,
                    range,
                    timeline,
                    &range.title,
                    Placement::fitted(),
                    false,
                    false,
                )?;
            }
            FormatMode::Cursor => {
                let placement = Placement {
                    scale: Animated::fixed(cover_scale(
                        self.source_w,
                        self.source_h,
                        self.frame_w,
                        self.frame_h,
                    )),
                    offset_x: self.cursor_offset_track(range.start, range.end),
                    ..Placement::fitted()
                };
                self.add_media(
                    sequence,
                    Role::Main,
                    range,
                    timeline,
                    &range.title,
                    placement,
                    false,
                    false,
                )?;
            }
            FormatMode::Auto => self.auto_layout(sequence, range, timeline)?,
        }
        self.add_captions(sequence, range, timeline)
    }

    /// Face layout for the source stretch `[start, end]` of `range`
    /// (the whole range, or one talking-head span inside it in Auto):
    /// two faces split top/bottom, one face cover-crops following the
    /// tracking keyframes.
    fn face_layout(
        &mut self,
        sequence: SequenceId,
        range: &ClipRange,
        timeline: f64,
        start: f64,
        end: f64,
    ) -> Result<(), String> {
        let sub = ClipRange {
            start,
            end,
            title: range.title.clone(),
            score: range.score,
        };
        let sub_timeline = timeline + (start - range.start);
        if self.options.format != FormatMode::Square {
            if let Some((left, right)) = self.split_faces(start, end) {
                let top = self.band_placement(
                    (0.0, 0.0, 1.0, 0.5),
                    left,
                    &self.face_track(start, end, FaceSide::Left),
                    1.0,
                    start,
                    end,
                );
                self.add_media(
                    sequence,
                    Role::Main,
                    &sub,
                    sub_timeline,
                    &format!("{} (atas)", range.title),
                    top,
                    false,
                    false,
                )?;
                let bottom = self.band_placement(
                    (0.0, 0.5, 1.0, 0.5),
                    right,
                    &self.face_track(start, end, FaceSide::Right),
                    1.0,
                    start,
                    end,
                );
                self.add_media(
                    sequence,
                    Role::Second,
                    &sub,
                    sub_timeline,
                    &format!("{} (bawah)", range.title),
                    bottom,
                    true,
                    false,
                )?;
                return Ok(());
            }
        }
        let placement = Placement {
            scale: Animated::fixed(cover_scale(
                self.source_w,
                self.source_h,
                self.frame_w,
                self.frame_h,
            )),
            offset_x: offset_x_track(
                self.keyframes,
                start,
                end,
                self.source_w,
                self.source_h,
                self.frame_w,
                self.frame_h,
            ),
            ..Placement::fitted()
        };
        self.add_media(
            sequence,
            Role::Main,
            &sub,
            sub_timeline,
            &range.title,
            placement,
            false,
            false,
        )
    }

    /// Gaming: gameplay full frame, facecam rounded overlay in the
    /// bottom-right corner (Mr Wan reference 2026-12-09).
    fn gaming_layout(
        &mut self,
        sequence: SequenceId,
        range: &ClipRange,
        timeline: f64,
    ) -> Result<(), String> {
        let gameplay = Placement {
            scale: Animated::fixed(cover_scale(
                self.source_w,
                self.source_h,
                self.frame_w,
                self.frame_h,
            )),
            ..Placement::fitted()
        };
        self.add_media(
            sequence,
            Role::Main,
            range,
            timeline,
            &format!("{} (gameplay)", range.title),
            gameplay,
            false,
            false,
        )?;
        let centre = self
            .median_face_centre(range.start, range.end, FaceSide::Best)
            .unwrap_or((0.5, 0.35));
        let height =
            (f64::from(self.options.facecam_share.clamp(0.15, 0.7)) * 0.7).clamp(0.2, 0.35);
        let facecam = self.band_placement(
            (0.62, 0.97 - height, 0.35, height),
            centre,
            &self.face_track(range.start, range.end, FaceSide::Best),
            0.55,
            range.start,
            range.end,
        );
        self.add_media(
            sequence,
            Role::Second,
            range,
            timeline,
            &format!("{} (facecam)", range.title),
            facecam,
            true,
            false,
        )
    }

    /// Auto: cut the block by the analysis spans; talking-head spans
    /// get the face layout, tutorial spans the screen with dynamic
    /// cursor focus plus the person as a corner overlay.
    fn auto_layout(
        &mut self,
        sequence: SequenceId,
        range: &ClipRange,
        timeline: f64,
    ) -> Result<(), String> {
        let spans = layout_spans(self.samples, self.duration);
        let mut cuts: Vec<(f64, f64, LayoutKind)> = Vec::new();
        for span in &spans {
            let start = span.start.max(range.start);
            let end = span.end.min(range.end);
            if end > start {
                cuts.push((start, end, span.kind));
            }
        }
        if cuts.is_empty() {
            cuts.push((range.start, range.end, LayoutKind::TalkingHead));
        }
        for (start, end, kind) in cuts {
            match kind {
                LayoutKind::TalkingHead => {
                    self.face_layout(sequence, range, timeline, start, end)?;
                }
                LayoutKind::Tutorial => {
                    let sub = ClipRange {
                        start,
                        end,
                        title: range.title.clone(),
                        score: range.score,
                    };
                    let sub_timeline = timeline + (start - range.start);
                    let screen = self.cursor_focus_placement(start, end);
                    self.add_media(
                        sequence,
                        Role::Main,
                        &sub,
                        sub_timeline,
                        &format!("{} (layar)", range.title),
                        screen,
                        false,
                        false,
                    )?;
                    if let Some(centre) = self.median_face_centre(start, end, FaceSide::Best) {
                        let overlay = self.band_placement(
                            (0.62, 0.69, 0.35, 0.28),
                            centre,
                            &[],
                            0.42,
                            start,
                            end,
                        );
                        self.add_media(
                            sequence,
                            Role::Second,
                            &sub,
                            sub_timeline,
                            &format!("{} (overlay)", range.title),
                            overlay,
                            true,
                            false,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Which face of a sample to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FaceSide {
    Best,
    Left,
    Right,
}

impl Builder<'_> {
    fn samples_in(&self, start: f64, end: f64) -> Vec<&TrackSample> {
        self.samples
            .iter()
            .filter(|sample| {
                f64::from(sample.t) >= start - 0.26 && f64::from(sample.t) <= end + 0.26
            })
            .collect()
    }

    /// Median face centre (source shares) over a stretch, when faces
    /// were seen there.
    fn median_face_centre(&self, start: f64, end: f64, side: FaceSide) -> Option<(f64, f64)> {
        let mut xs = Vec::new();
        let mut ys = Vec::new();
        for sample in self.samples_in(start, end) {
            if let Some(face) = pick_face(sample, side) {
                xs.push(f64::from(face.centre_x()) / f64::from(self.source_w));
                ys.push(f64::from(face.centre_y()) / f64::from(self.source_h));
            }
        }
        Some((median(&mut xs)?, median(&mut ys)?))
    }

    /// Face centre-x track (source seconds, centre share) over a stretch.
    fn face_track(&self, start: f64, end: f64, side: FaceSide) -> Vec<(f64, f64)> {
        self.samples_in(start, end)
            .into_iter()
            .filter_map(|sample| {
                pick_face(sample, side).map(|face| {
                    (
                        f64::from(sample.t),
                        f64::from(face.centre_x()) / f64::from(self.source_w),
                    )
                })
            })
            .collect()
    }

    /// Two-person split centres when most samples in the stretch see
    /// two faces: `(left centre, right centre)` in source shares.
    fn split_faces(&self, start: f64, end: f64) -> Option<((f64, f64), (f64, f64))> {
        let samples = self.samples_in(start, end);
        if samples.is_empty() {
            return None;
        }
        let two = samples
            .iter()
            .filter(|sample| sample.faces.len() >= 2)
            .count();
        if two * 2 < samples.len() {
            return None;
        }
        let left = self.median_face_centre(start, end, FaceSide::Left)?;
        let right = self.median_face_centre(start, end, FaceSide::Right)?;
        // The same person reported twice was deduped in tracking; a
        // split still needs the centres meaningfully apart.
        if (right.0 - left.0).abs() < 0.12 {
            return None;
        }
        Some((left, right))
    }

    /// Cursor-follow `offset_x`: EMA-smoothed cursor centre-x mapped
    /// through the cover-crop window, centre fallback with no cursor.
    fn cursor_offset_track(&self, start: f64, end: f64) -> Animated<f64> {
        let points: Vec<(f64, f64)> = self
            .samples_in(start, end)
            .into_iter()
            .filter_map(|sample| {
                sample
                    .cursor
                    .map(|(x, _)| (f64::from(sample.t), f64::from(x)))
            })
            .collect();
        if points.is_empty() {
            // No cursor seen: the face keyframes, else centred.
            return offset_x_track(
                self.keyframes,
                start,
                end,
                self.source_w,
                self.source_h,
                self.frame_w,
                self.frame_h,
            );
        }
        let window = crop_window_width(self.source_w, self.source_h, self.frame_w, self.frame_h);
        let smoothed = ema_points(&points, 0.4);
        animated_from_points(start, end, &smoothed, |centre_x| {
            let crop_x =
                (centre_x - window / 2.0).clamp(0.0, (f64::from(self.source_w) - window).max(0.0));
            crop_offset(
                crop_x,
                self.source_w,
                self.source_h,
                self.frame_w,
                self.frame_h,
            )
        })
    }

    /// Auto tutorial screen placement: the whole source fitted, with
    /// animated scale+offset zooming toward the cursor (Recordly-style
    /// dynamic focus), easing back out when no cursor is seen. Zoom
    /// and centre are EMA-smoothed and the offset is clamped so the
    /// picture always covers the frame.
    fn cursor_focus_placement(&self, start: f64, end: f64) -> Placement {
        let (fitted_w, fitted_h) =
            fitted_size(self.source_w, self.source_h, self.frame_w, self.frame_h);
        let base_scale = cover_scale(self.source_w, self.source_h, self.frame_w, self.frame_h);
        let samples = self.samples_in(start, end);
        if samples.iter().all(|sample| sample.cursor.is_none()) {
            return Placement {
                scale: Animated::fixed(base_scale),
                ..Placement::fitted()
            };
        }
        // Per-sample (zoom over fitted, centre shares), smoothed.
        let mut zooms: Vec<(f64, f64)> = Vec::new();
        let mut centres_x: Vec<(f64, f64)> = Vec::new();
        let mut centres_y: Vec<(f64, f64)> = Vec::new();
        let mut last_centre = (0.5, 0.5);
        for sample in &samples {
            let t = f64::from(sample.t);
            match sample.cursor {
                Some((x, y)) => {
                    last_centre = (
                        f64::from(x) / f64::from(self.source_w),
                        f64::from(y) / f64::from(self.source_h),
                    );
                    zooms.push((t, base_scale * 1.45));
                }
                None => zooms.push((t, base_scale)),
            }
            centres_x.push((t, last_centre.0));
            centres_y.push((t, last_centre.1));
        }
        let zooms = ema_points(&zooms, 0.35);
        let centres_x = ema_points(&centres_x, 0.35);
        let centres_y = ema_points(&centres_y, 0.35);
        let zoom_at = |t: f64| value_at_points(&zooms, t, base_scale);
        let offset = |centre: f64, fitted: f64, frame: u32, t: f64| {
            let displayed = fitted * zoom_at(t);
            let limit = ((displayed - f64::from(frame)) / 2.0 / f64::from(frame)).max(0.0);
            (-(centre - 0.5) * displayed / f64::from(frame)).clamp(-limit, limit)
        };
        Placement {
            scale: animated_from_points(start, end, &zooms, |zoom| zoom),
            offset_x: animated_from_timed_points(start, end, &centres_x, |t, centre| {
                offset(centre, fitted_w, self.frame_w, t)
            }),
            offset_y: animated_from_timed_points(start, end, &centres_y, |t, centre| {
                offset(centre, fitted_h, self.frame_h, t)
            }),
            crop: None,
            rounded: None,
        }
    }

    /// Place a cropped window around `centre` (source shares) so it
    /// exactly fills `rect` (frame shares `(x, y, w, h)`).
    /// `window_h_share` is the window height as a share of the source
    /// height; the crop is widened by a margin so `track` (centre-x
    /// shares over time) can move `offset_x` without a gap opening.
    #[allow(clippy::too_many_arguments)]
    fn band_placement(
        &self,
        rect: (f64, f64, f64, f64),
        centre: (f64, f64),
        track: &[(f64, f64)],
        window_h_share: f64,
        start: f64,
        end: f64,
    ) -> Placement {
        let (sw, sh) = (f64::from(self.source_w), f64::from(self.source_h));
        let (fw, fh) = (f64::from(self.frame_w), f64::from(self.frame_h));
        let (rect_x, rect_y, rect_w, rect_h) = rect;
        let rect_cx = rect_x + rect_w / 2.0;
        let rect_cy = rect_y + rect_h / 2.0;
        let win_h = window_h_share.clamp(0.1, 1.0);
        // Displayed height of the window is the rect height; from
        // that, the displayed width of the whole source and the
        // window's width share.
        let disp_h = rect_h * fh / win_h;
        let disp_w = disp_h * sw / sh;
        let win_w_share = (rect_w * fw / disp_w).clamp(0.02, 1.0);
        // Crop: exact window height around the centre, widened
        // horizontally for tracking margin.
        let crop_top = (centre.1 - win_h / 2.0).clamp(0.0, 1.0 - win_h);
        let crop_w_share = (win_w_share * 1.35).min(1.0);
        let crop_left = (centre.0 - crop_w_share / 2.0).clamp(0.0, 1.0 - crop_w_share);
        let crop = Crop {
            left: crop_left,
            top: crop_top,
            right: 1.0 - crop_left - crop_w_share,
            bottom: 1.0 - crop_top - win_h,
        };
        // The cropped source is fitted, then scaled so its displayed
        // height is the rect height.
        let cropped_w = crop_w_share * sw;
        let cropped_h = win_h * sh;
        let contain = (fw / cropped_w).min(fh / cropped_h);
        let fitted_cropped_h = cropped_h * contain;
        let scale = (rect_h * fh) / fitted_cropped_h;
        let disp_crop_w = cropped_w * contain * scale;
        let crop_centre_x = crop_left + crop_w_share / 2.0;
        // The crop exactly fills the band vertically, so its centre
        // sits on the band centre. When the window clamped against a
        // source edge the face sits off-centre in the band instead of
        // the crop spilling into the neighbouring band.
        let offset_y = rect_cy - 0.5;
        // Centre-x may move only while the window stays inside the crop.
        let min_cx = crop_left + win_w_share / 2.0;
        let max_cx = (crop_left + crop_w_share - win_w_share / 2.0).max(min_cx);
        let offset_for = |cx: f64| {
            let cx = cx.clamp(min_cx, max_cx);
            (rect_cx - 0.5) - ((cx - crop_centre_x) / crop_w_share) * disp_crop_w / fw
        };
        let offset_x = if track.is_empty() {
            Animated::fixed(offset_for(centre.0))
        } else {
            let smoothed = ema_points(track, 0.4);
            animated_from_points(start, end, &smoothed, offset_for)
        };
        let visible_w = rect_w * fw;
        let visible_h = rect_h * fh;
        let shorter = disp_crop_w.min(visible_h).max(1.0);
        Placement {
            scale: Animated::fixed(scale),
            offset_x,
            offset_y: Animated::fixed(offset_y),
            crop: Some(crop),
            rounded: Some((visible_w / shorter, visible_h / shorter)),
        }
    }

    /// The whole source contained inside `rect` (frame shares),
    /// letterboxed within it.
    fn contain_in_rect(&self, rect: (f64, f64, f64, f64)) -> Placement {
        let (fitted_w, fitted_h) =
            fitted_size(self.source_w, self.source_h, self.frame_w, self.frame_h);
        let scale = ((rect.2 * f64::from(self.frame_w)) / fitted_w)
            .min((rect.3 * f64::from(self.frame_h)) / fitted_h);
        Placement {
            scale: Animated::fixed(scale),
            offset_x: Animated::fixed(rect.0 + rect.2 / 2.0 - 0.5),
            offset_y: Animated::fixed(rect.1 + rect.3 / 2.0 - 0.5),
            crop: None,
            rounded: None,
        }
    }

    /// The hook title: the moment title, big, for the first seconds.
    fn add_hook_title(
        &mut self,
        sequence: SequenceId,
        title: &str,
        len: f64,
    ) -> Result<(), String> {
        if len <= 0.0 || title.trim().is_empty() {
            return Ok(());
        }
        let lane = self.lane(sequence, Role::HookTitle)?;
        let captions = &self.options.captions;
        let look = Title {
            content: title.trim().to_string(),
            font_family: captions.font_family.clone(),
            font_size: (captions.font_size * 1.3).max(0.07),
            font_weight: 800.0,
            color: Color::WHITE,
            case: TextCase::Upper,
            max_width: 0.92,
            stroke_color: Color::BLACK,
            stroke_width: captions.stroke_width.max(2.0 / 1920.0),
            plate: Some(Color::BLACK),
            ..Title::default()
        };
        let mut item = Item::new(lane, tick(0.0), tick_len(len), Content::Title(look));
        item.name = "Judul hook".to_string();
        item.picture.offset_y = Animated::fixed(-0.36);
        self.add_item(item)
    }

    /// The watermark from Settings, over the whole sequence: words as a
    /// title, or the picture as a small media item in the chosen corner.
    fn add_watermark(&mut self, sequence: SequenceId, len: f64) -> Result<(), String> {
        let watermark = self.options.watermark.clone();
        if len <= 0.0 {
            return Ok(());
        }
        let (offset_x, offset_y) = match watermark.position.as_str() {
            "top-left" => (-0.36, -0.44),
            "top-right" => (0.36, -0.44),
            "bottom-left" => (-0.36, 0.44),
            "center" => (0.0, 0.0),
            _ => (0.36, 0.44),
        };
        let opacity = f64::from(watermark.opacity.clamp(0.0, 1.0));
        match watermark.kind.as_str() {
            "text" if !watermark.text.trim().is_empty() => {
                let lane = self.lane(sequence, Role::Watermark)?;
                let look = Title {
                    content: watermark.text.trim().to_string(),
                    font_size: 0.028,
                    font_weight: 700.0,
                    color: Color::WHITE,
                    opacity,
                    max_width: 0.5,
                    stroke_color: Color::BLACK,
                    stroke_width: 2.0 / 1920.0,
                    ..Title::default()
                };
                let mut item = Item::new(lane, tick(0.0), tick_len(len), Content::Title(look));
                item.name = "Watermark".to_string();
                item.picture.offset_x = Animated::fixed(offset_x);
                item.picture.offset_y = Animated::fixed(offset_y);
                self.add_item(item)
            }
            "image" if !watermark.image_path.trim().is_empty() => {
                let media_id: MediaId = self
                    .draft
                    .mint()
                    .map_err(|error| format!("could not mint a watermark id: {error:?}"))?;
                let path = Path::new(watermark.image_path.trim());
                self.draft
                    .media
                    .insert(
                        media_id,
                        Media {
                            path: watermark.image_path.trim().to_string(),
                            name: path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| "Watermark".to_string()),
                            kind: MediaKind::Image,
                            ..Media::default()
                        },
                    )
                    .map_err(|error| format!("could not add the watermark picture: {error:?}"))?;
                let lane = self.lane(sequence, Role::Watermark)?;
                let mut item = Item::new(
                    lane,
                    tick(0.0),
                    tick_len(len),
                    Content::Media(MediaCut::whole(media_id)),
                );
                item.name = "Watermark".to_string();
                // Fitted size scaled down to a corner stamp; the exact
                // size is the editor's to adjust afterwards.
                item.picture.scale = Animated::fixed(0.18);
                item.picture.offset_x = Animated::fixed(offset_x);
                item.picture.offset_y = Animated::fixed(offset_y);
                item.picture.opacity = Animated::fixed(opacity);
                item.sound.muted = true;
                self.add_item(item)
            }
            _ => Ok(()),
        }
    }

    /// Word-timed captions for one block, per the caption options:
    /// off means no caption lane at all; one-word and the two-layer
    /// karaoke get their own item shapes; otherwise each word's item
    /// shows its line with the active word styled.
    fn add_captions(
        &mut self,
        sequence: SequenceId,
        range: &ClipRange,
        timeline: f64,
    ) -> Result<(), String> {
        let captions = self.options.captions.clone();
        if !captions.enabled {
            return Ok(());
        }
        let karaoke = captions.preset == CaptionPreset::KaraokeDuaLapis;
        let look = caption_look_for(&captions);
        let small_look = karaoke_small_look(&captions);
        // (role, timeline start, timeline end, title, offset_y)
        let mut plans: Vec<(Role, f64, f64, Title, f64)> = Vec::new();
        for segment in self.segments {
            if segment.end <= range.start || segment.start >= range.end {
                continue;
            }
            let words = segment_words(segment);
            let group_size = if captions.one_word || karaoke { 1 } else { 5 };
            for group in words.chunks(group_size.max(1)) {
                // The line text and each word's char range in it.
                let mut line = String::new();
                let mut char_ranges: Vec<(u32, u32)> = Vec::new();
                for (_, _, word) in group {
                    if !line.is_empty() {
                        line.push(' ');
                    }
                    let start = line.chars().count() as u32;
                    line.push_str(word);
                    char_ranges.push((start, line.chars().count() as u32));
                }
                for (index, (word_start, word_end, word)) in group.iter().enumerate() {
                    let start = word_start.max(range.start);
                    let end = word_end.min(range.end);
                    if end - start < 0.02 {
                        continue;
                    }
                    let at = timeline + (start - range.start);
                    let until = timeline + (end - range.start);
                    if karaoke {
                        // Small karaoke line: whole segment line so
                        // far grouped by 5, active word yellow. The
                        // group here is one word for the big layer,
                        // so rebuild the small line from the segment.
                        plans.push((
                            Role::Caption,
                            at,
                            until,
                            look.title_for(
                                word.clone(),
                                vec![TextRun {
                                    start: 0,
                                    end: word.chars().count() as u32,
                                    color: Some(parse_color(&captions.active_color, Color::WHITE)),
                                    ..TextRun::default()
                                }],
                            ),
                            look.offset_y,
                        ));
                    } else if captions.one_word {
                        plans.push((
                            Role::Caption,
                            at,
                            until,
                            look.title_for(
                                word.clone(),
                                vec![TextRun {
                                    start: 0,
                                    end: word.chars().count() as u32,
                                    color: Some(parse_color(&captions.active_color, Color::WHITE)),
                                    ..TextRun::default()
                                }],
                            ),
                            look.offset_y,
                        ));
                    } else {
                        let (char_start, char_end) = char_ranges[index];
                        plans.push((
                            Role::Caption,
                            at,
                            until,
                            look.title_for(
                                line.clone(),
                                vec![TextRun {
                                    start: char_start,
                                    end: char_end,
                                    color: Some(parse_color(&captions.active_color, Color::WHITE)),
                                    font_scale: (captions.preset == CaptionPreset::PutihBersih)
                                        .then_some(1.18),
                                    ..TextRun::default()
                                }],
                            ),
                            look.offset_y,
                        ));
                    }
                }
            }
            if karaoke {
                // The small line over the big words: groups of five
                // words, the active one yellow.
                let words = segment_words(segment);
                for group in words.chunks(5) {
                    let mut line = String::new();
                    let mut char_ranges: Vec<(u32, u32)> = Vec::new();
                    for (_, _, word) in group {
                        if !line.is_empty() {
                            line.push(' ');
                        }
                        let start = line.chars().count() as u32;
                        line.push_str(word);
                        char_ranges.push((start, line.chars().count() as u32));
                    }
                    for (index, (word_start, word_end, _)) in group.iter().enumerate() {
                        let start = word_start.max(range.start);
                        let end = word_end.min(range.end);
                        if end - start < 0.02 {
                            continue;
                        }
                        let (char_start, char_end) = char_ranges[index];
                        plans.push((
                            Role::Karaoke,
                            timeline + (start - range.start),
                            timeline + (end - range.start),
                            small_look.title_for(
                                line.clone(),
                                vec![TextRun {
                                    start: char_start,
                                    end: char_end,
                                    color: Some(parse_color("#ffd400", Color::WHITE)),
                                    ..TextRun::default()
                                }],
                            ),
                            small_look.offset_y,
                        ));
                    }
                }
            }
        }
        // Items on one lane must not overlap: sort, merge neighbours
        // showing the same caption, then trim each end to the next
        // start on the same lane and drop zero/negative leftovers.
        // Overlapping Whisper segments/words land here routinely.
        plans.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)));
        let mut merged: Vec<(Role, f64, f64, Title, f64)> = Vec::with_capacity(plans.len());
        for plan in plans {
            if plan.2 <= plan.1 {
                continue;
            }
            match merged.last_mut() {
                Some(last)
                    if last.0 == plan.0
                        && last.3 == plan.3
                        && last.4 == plan.4
                        && plan.1 <= last.2 + 0.02 =>
                {
                    last.2 = last.2.max(plan.2);
                }
                _ => merged.push(plan),
            }
        }
        let mut plans = merged;
        for index in 0..plans.len() {
            let (role, _, end, _, _) = plans[index];
            if let Some(next_start) = plans[index + 1..]
                .iter()
                .find(|plan| plan.0 == role)
                .map(|plan| plan.1)
            {
                if end > next_start {
                    plans[index].2 = next_start;
                }
            }
        }
        for (role, start, end, title, offset_y) in plans {
            if end - start < 0.02 {
                continue;
            }
            let lane = self.lane(sequence, role)?;
            let mut item = Item::new(
                lane,
                tick(start),
                tick_len(end - start),
                Content::Title(title),
            );
            item.picture.offset_y = Animated::fixed(offset_y);
            self.add_item(item)?;
        }
        Ok(())
    }
}

fn pick_face(sample: &TrackSample, side: FaceSide) -> Option<&crate::face::FaceBox> {
    match side {
        FaceSide::Best => sample.faces.first(),
        FaceSide::Left => sample
            .faces
            .iter()
            .min_by(|a, b| a.centre_x().total_cmp(&b.centre_x())),
        FaceSide::Right => sample
            .faces
            .iter()
            .max_by(|a, b| a.centre_x().total_cmp(&b.centre_x())),
    }
}

fn median(values: &mut [f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    Some(values[values.len() / 2])
}

/// EMA-smooth a `(t, value)` series.
fn ema_points(points: &[(f64, f64)], alpha: f64) -> Vec<(f64, f64)> {
    let mut smoothed = Vec::with_capacity(points.len());
    let mut current: Option<f64> = None;
    for &(t, value) in points {
        let next = match current {
            None => value,
            Some(previous) => alpha * value + (1.0 - alpha) * previous,
        };
        current = Some(next);
        smoothed.push((t, next));
    }
    smoothed
}

/// Linear interpolation over a `(t, value)` series, clamped at the ends.
fn value_at_points(points: &[(f64, f64)], t: f64, fallback: f64) -> f64 {
    if points.is_empty() {
        return fallback;
    }
    if t <= points[0].0 {
        return points[0].1;
    }
    for pair in points.windows(2) {
        if t <= pair[1].0 {
            let span = pair[1].0 - pair[0].0;
            if span <= 0.0 {
                return pair[1].1;
            }
            let share = (t - pair[0].0) / span;
            return pair[0].1 + share * (pair[1].1 - pair[0].1);
        }
    }
    points[points.len() - 1].1
}

/// An animated value from `(t, value)` points over `[start, end]`:
/// a key at the start (interpolated), then one per point inside.
fn animated_from_points(
    start: f64,
    end: f64,
    points: &[(f64, f64)],
    map: impl Fn(f64) -> f64,
) -> Animated<f64> {
    if points.is_empty() {
        return Animated::fixed(map(0.0));
    }
    let first = map(value_at_points(points, start, points[0].1));
    let mut keys = vec![Key::linear(tick(start), first)];
    for &(t, value) in points {
        if t <= start || t > end {
            continue;
        }
        let at = tick(t);
        if Some(at) == keys.last().map(|key| key.at) {
            continue;
        }
        keys.push(Key::linear(at, map(value)));
    }
    Animated { value: first, keys }
}

/// [`animated_from_points`] where the mapping also sees the time
/// (the cursor-focus offset depends on the zoom at that moment).
fn animated_from_timed_points(
    start: f64,
    end: f64,
    points: &[(f64, f64)],
    map: impl Fn(f64, f64) -> f64,
) -> Animated<f64> {
    if points.is_empty() {
        return Animated::fixed(map(start, 0.0));
    }
    let first = map(start, value_at_points(points, start, points[0].1));
    let mut keys = vec![Key::linear(tick(start), first)];
    for &(t, value) in points {
        if t <= start || t > end {
            continue;
        }
        let at = tick(t);
        if Some(at) == keys.last().map(|key| key.at) {
            continue;
        }
        keys.push(Key::linear(at, map(t, value)));
    }
    Animated { value: first, keys }
}

/// Word timings for a segment: the recogniser's when present, else
/// the words spread evenly over the segment.
fn segment_words(segment: &Segment) -> Vec<(f64, f64, String)> {
    if !segment.words.is_empty() {
        let mut words: Vec<(f64, f64, String)> = segment
            .words
            .iter()
            .filter(|word| {
                !word.text.trim().is_empty()
                    && word.end > word.start
                    && word.start.is_finite()
                    && word.end.is_finite()
            })
            .map(|word| (word.start, word.end, word.text.trim().to_string()))
            .collect();
        words.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        // Trim each word to the next word's start; drop duplicates
        // and zero-length leftovers so timings never overlap.
        let mut clean: Vec<(f64, f64, String)> = Vec::with_capacity(words.len());
        for word in words {
            if let Some(last) = clean.last_mut() {
                if word.0 < last.1 {
                    last.1 = word.0;
                }
            }
            clean.retain(|held| held.1 > held.0);
            if word.1 > word.0
                && !clean
                    .last()
                    .is_some_and(|held| held.0 == word.0 && held.2 == word.2)
            {
                clean.push(word);
            }
        }
        return clean;
    }
    let words: Vec<&str> = segment.text.split_whitespace().collect();
    if words.is_empty() || segment.end <= segment.start {
        return Vec::new();
    }
    let step = (segment.end - segment.start) / words.len() as f64;
    words
        .into_iter()
        .enumerate()
        .map(|(index, word)| {
            (
                segment.start + step * index as f64,
                segment.start + step * (index + 1) as f64,
                word.to_string(),
            )
        })
        .collect()
}

/// Parse `#rrggbb` into a model colour, falling back when malformed.
pub fn parse_color(text: &str, fallback: Color) -> Color {
    let hex = text.trim().strip_prefix('#').unwrap_or(text.trim());
    if hex.len() != 6 {
        return fallback;
    }
    let channel = |range: std::ops::Range<usize>| u8::from_str_radix(&hex[range], 16).ok();
    match (channel(0..2), channel(2..4), channel(4..6)) {
        (Some(r), Some(g), Some(b)) => Color::rgb(r, g, b),
        _ => fallback,
    }
}

/// The caption lane look for the dialog's caption options: preset
/// font/size/colour/stroke/plate/uppercase in model units, placed
/// `margin_v` pixels (at 1920 tall) above the bottom.
pub fn caption_look_for(captions: &CaptionOptions) -> CaptionLook {
    let title = Title {
        content: String::new(),
        font_family: captions.font_family.clone(),
        font_size: captions.font_size,
        font_weight: captions.font_weight,
        color: parse_color(&captions.color, Color::WHITE),
        case: if captions.uppercase {
            TextCase::Upper
        } else {
            TextCase::Original
        },
        max_width: 0.92,
        stroke_color: parse_color(&captions.outline_color, Color::BLACK),
        stroke_width: captions.stroke_width,
        plate: captions
            .plate
            .as_deref()
            .map(|plate| parse_color(plate, Color::BLACK)),
        ..Title::default()
    };
    let offset_y = (0.5 - captions.margin_v / 1920.0 - captions.font_size * 0.9).clamp(-0.45, 0.45);
    CaptionLook { title, offset_y }
}

/// The small karaoke line's look (KaraokeDuaLapis): smaller, white,
/// sitting above the big words; its active word is yellow.
fn karaoke_small_look(captions: &CaptionOptions) -> CaptionLook {
    let mut look = caption_look_for(captions);
    look.title.font_size = captions.font_size * 0.55;
    look.title.color = Color::WHITE;
    look.title.case = TextCase::Original;
    look.offset_y = (look.offset_y - captions.font_size * 1.7).clamp(-0.45, 0.45);
    look
}

/// A time in seconds as a document tick.
fn tick(seconds: f64) -> Tick {
    Tick::new((seconds * TICKS_PER_SECOND as f64).round() as i64)
}

/// A length in seconds as a document tick length, at least one tick.
fn tick_len(seconds: f64) -> TickLen {
    let seconds = seconds.max(1.0 / TICKS_PER_SECOND as f64);
    TickDur::new((seconds * TICKS_PER_SECOND as f64).round() as i64)
        .to_len()
        .expect("a length above zero")
}

/// The fitted (contain) size of the source in the frame, in pixels.
fn fitted_size(source_w: u32, source_h: u32, frame_w: u32, frame_h: u32) -> (f64, f64) {
    let contain =
        (f64::from(frame_w) / f64::from(source_w)).min(f64::from(frame_h) / f64::from(source_h));
    (f64::from(source_w) * contain, f64::from(source_h) * contain)
}

/// The picture scale, as a factor over its fitted size, that makes
/// the source cover the frame.
fn cover_scale(source_w: u32, source_h: u32, frame_w: u32, frame_h: u32) -> f64 {
    let contain =
        (f64::from(frame_w) / f64::from(source_w)).min(f64::from(frame_h) / f64::from(source_h));
    let cover =
        (f64::from(frame_w) / f64::from(source_w)).max(f64::from(frame_h) / f64::from(source_h));
    cover / contain
}

/// Width of the cover-crop window in source pixels.
fn crop_window_width(source_w: u32, source_h: u32, frame_w: u32, frame_h: u32) -> f64 {
    (f64::from(source_h) * f64::from(frame_w) / f64::from(frame_h)).min(f64::from(source_w))
}

/// `picture.offset_x` for one crop window starting at `crop_x`
/// source pixels: across from centred, as a share of the frame width.
fn crop_offset(crop_x: f64, source_w: u32, source_h: u32, frame_w: u32, frame_h: u32) -> f64 {
    let cover =
        (f64::from(frame_w) / f64::from(source_w)).max(f64::from(frame_h) / f64::from(source_h));
    let window = crop_window_width(source_w, source_h, frame_w, frame_h);
    let centre = crop_x + window / 2.0;
    -(centre - f64::from(source_w) / 2.0) * cover / f64::from(frame_w)
}

/// The animated `picture.offset_x` for one clip from the tracking
/// keyframes: one key per keyframe inside the range, keyed by
/// absolute source time, plus a key at the start. With no keyframes
/// the picture stays centred.
fn offset_x_track(
    keyframes: &[CropKeyframe],
    start: f64,
    end: f64,
    source_w: u32,
    source_h: u32,
    frame_w: u32,
    frame_h: u32,
) -> Animated<f64> {
    let mut sorted: Vec<CropKeyframe> = keyframes.to_vec();
    sorted.sort_by(|a, b| a.t.total_cmp(&b.t));
    let first = crop_offset_at(&sorted, start, source_w, source_h, frame_w, frame_h);
    let mut keys = vec![Key::linear(tick(start), first)];
    for keyframe in &sorted {
        let t = f64::from(keyframe.t);
        if t <= start || t > end {
            continue;
        }
        let at = tick(t);
        if Some(at) == keys.last().map(|key| key.at) {
            continue;
        }
        keys.push(Key::linear(
            at,
            crop_offset(
                f64::from(keyframe.crop_x),
                source_w,
                source_h,
                frame_w,
                frame_h,
            ),
        ));
    }
    Animated { value: first, keys }
}

/// The crop offset at a source time, interpolated between keyframes.
fn crop_offset_at(
    keyframes: &[CropKeyframe],
    t: f64,
    source_w: u32,
    source_h: u32,
    frame_w: u32,
    frame_h: u32,
) -> f64 {
    if keyframes.is_empty() {
        return 0.0;
    }
    let mut before: Option<&CropKeyframe> = None;
    let mut after: Option<&CropKeyframe> = None;
    for keyframe in keyframes {
        if f64::from(keyframe.t) <= t {
            before = Some(keyframe);
        } else {
            after = Some(keyframe);
            break;
        }
    }
    match (before, after) {
        (Some(before), Some(after)) => {
            let span = f64::from(after.t) - f64::from(before.t);
            if span <= 0.0 {
                return crop_offset(
                    f64::from(before.crop_x),
                    source_w,
                    source_h,
                    frame_w,
                    frame_h,
                );
            }
            let share = (t - f64::from(before.t)) / span;
            let x = f64::from(before.crop_x)
                + share * (f64::from(after.crop_x) - f64::from(before.crop_x));
            crop_offset(x, source_w, source_h, frame_w, frame_h)
        }
        (Some(only), None) | (None, Some(only)) => {
            crop_offset(f64::from(only.crop_x), source_w, source_h, frame_w, frame_h)
        }
        (None, None) => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face::FaceBox;
    use tempfile::TempDir;

    fn segment(start: f64, end: f64, text: &str) -> Segment {
        Segment {
            start,
            end,
            text: text.to_string(),
            words: Vec::new(),
        }
    }

    fn moment(start: f64, end: f64, title: &str) -> Moment {
        Moment {
            start,
            end,
            title: title.to_string(),
            reason: String::new(),
            score: 1.0,
        }
    }

    fn keyframe(t: f32, crop_x: u32) -> CropKeyframe {
        CropKeyframe { t, crop_x }
    }

    fn fake_segments() -> Vec<Segment> {
        vec![
            segment(0.0, 2.0, "Hello world"),
            segment(2.0, 4.0, "Second line"),
            segment(5.0, 7.0, "Later on"),
        ]
    }

    fn fake_moments() -> Vec<Moment> {
        vec![moment(1.0, 5.0, "First"), moment(6.0, 9.0, "Second")]
    }

    fn fake_keyframes() -> Vec<CropKeyframe> {
        vec![
            keyframe(0.0, 656),
            keyframe(2.0, 0),
            keyframe(4.0, 100),
            keyframe(7.0, 656),
        ]
    }

    fn params<'a>(
        segments: &'a [Segment],
        moments: &'a [Moment],
        keyframes: &'a [CropKeyframe],
    ) -> BuildProjectParams<'a> {
        BuildProjectParams {
            segment: Path::new("segment.mp4"),
            segments,
            moments,
            keyframes,
            duration_seconds: 10.0,
            source_width: 1920,
            source_height: 1080,
            channel_name: None,
        }
    }

    fn face_options() -> ClipOptions {
        ClipOptions {
            format: FormatMode::Face,
            compilation: true,
            ..ClipOptions::default()
        }
    }

    fn build(
        segments: &[Segment],
        moments: &[Moment],
        keyframes: &[CropKeyframe],
        options: &ClipOptions,
        samples: &[TrackSample],
    ) -> Document<Model> {
        build_document(
            &params(segments, moments, keyframes),
            "segment",
            &options.clone().sanitized(),
            samples,
        )
        .expect("build the document")
    }

    fn seconds(tick: Tick) -> f64 {
        tick.get() as f64 / TICKS_PER_SECOND as f64
    }

    fn seconds_len(len: TickLen) -> f64 {
        len.get() as f64 / TICKS_PER_SECOND as f64
    }

    fn media_clips(document: &Document<Model>) -> Vec<&Item> {
        let mut clips: Vec<&Item> = document
            .items
            .iter()
            .map(|(_, item)| item.as_ref())
            .filter(|item| matches!(item.content, Content::Media(_)))
            .collect();
        clips.sort_by(|a, b| a.start.get().cmp(&b.start.get()).then(a.name.cmp(&b.name)));
        clips
    }

    fn title_clips(document: &Document<Model>) -> Vec<&Item> {
        let mut clips: Vec<&Item> = document
            .items
            .iter()
            .map(|(_, item)| item.as_ref())
            .filter(|item| matches!(item.content, Content::Title(_)))
            .collect();
        clips.sort_by_key(|item| item.start.get());
        clips
    }

    fn caption_text(item: &Item) -> &str {
        match &item.content {
            Content::Title(title) => &title.content,
            _ => panic!("expected a title clip"),
        }
    }

    fn caption_lanes(document: &Document<Model>) -> Vec<&Lane> {
        document
            .lanes
            .iter()
            .map(|(_, lane)| lane.as_ref())
            .filter(|lane| lane.captions.is_some())
            .collect()
    }

    fn sample(t: f32, faces: Vec<FaceBox>, cursor: Option<(f32, f32)>, score: f32) -> TrackSample {
        TrackSample {
            t,
            faces,
            cursor,
            screen_score: score,
        }
    }

    fn face_at(x: f32, y: f32, size: f32) -> FaceBox {
        FaceBox {
            x,
            y,
            w: size,
            h: size,
            score: 0.9,
        }
    }

    #[test]
    fn builds_project_from_fake_inputs_with_no_real_video_file() {
        let dir = TempDir::new().expect("temp dir");
        let segment = dir.path().join("segment.mp4");
        let project = build_project(BuildProjectParams {
            segment: &segment,
            segments: &fake_segments(),
            moments: &fake_moments(),
            keyframes: &fake_keyframes(),
            duration_seconds: 10.0,
            source_width: 1920,
            source_height: 1080,
            channel_name: None,
        })
        .expect("build the project");
        assert_eq!(project, dir.path().join("segment").join("project.concat"));
        assert!(project.is_file(), "project file exists");
        assert!(
            dir.path().join("segment").join("concat.json").is_file(),
            "manifest exists"
        );
        let opened = clipcut_doc::save::open(&project).expect("reopen the saved project");
        let document = &opened.document;
        assert_eq!(document.sequences.len(), 1);
        let sequence = document.sequences.iter().next().expect("one sequence").1;
        assert_eq!(sequence.frame.width.get(), PROJECT_WIDTH);
        assert_eq!(sequence.frame.height.get(), PROJECT_HEIGHT);
        assert_eq!(sequence.frame.rate, Rate::FPS_30);
        assert_eq!(document.media.values().count(), 1);
        let video = media_clips(document);
        assert_eq!(video.len(), 2, "one video clip per moment");
        assert_eq!(seconds(video[0].start), 0.0);
        assert_eq!(seconds_len(video[0].len), 4.0);
        assert_eq!(seconds(video[0].offset), 1.0, "trimmed to the moment");
        assert_eq!(video[0].name, "First");
        assert_eq!(seconds(video[1].start), 6.0, "2s gap between moments");
        assert_eq!(seconds_len(video[1].len), 3.0);
        assert_eq!(seconds(video[1].offset), 6.0, "trimmed to the moment");
        assert_eq!(video[1].name, "Second");
        // Word-timed captions: "world" (clipped), "Second", "line",
        // "on" (clipped) — each item shows its line, active styled.
        let captions = title_clips(document);
        assert_eq!(captions.len(), 4, "{captions:?}");
        assert_eq!(caption_text(captions[0]), "Hello world");
        assert_eq!(seconds(captions[0].start), 0.0);
        assert_eq!(seconds_len(captions[0].len), 1.0);
        assert_eq!(caption_text(captions[1]), "Second line");
        assert_eq!(seconds(captions[1].start), 1.0);
        assert_eq!(caption_text(captions[3]), "Later on");
        assert_eq!(
            seconds(captions[3].start),
            6.0,
            "caption follows gap offset"
        );
        // The active word carries the preset's active colour.
        let Content::Title(title) = &captions[1].content else {
            panic!("title")
        };
        assert_eq!(title.runs.len(), 1);
        assert_eq!((title.runs[0].start, title.runs[0].end), (0, 6));
        assert_eq!(title.runs[0].color, Some(Color::rgb(0xff, 0xd4, 0x00)));
    }

    #[test]
    fn build_project_stores_the_channel_name_in_the_manifest() {
        let dir = TempDir::new().expect("temporary folder");
        let segment = dir.path().join("segment.mp4");
        let build_with_channel = |channel: Option<&str>| {
            build_project(BuildProjectParams {
                segment: &segment,
                segments: &fake_segments(),
                moments: &fake_moments(),
                keyframes: &fake_keyframes(),
                duration_seconds: 10.0,
                source_width: 1920,
                source_height: 1080,
                channel_name: channel,
            })
            .expect("build the project")
        };
        build_with_channel(Some("Example Channel"));
        let manifest = std::fs::read_to_string(dir.path().join("segment").join("concat.json"))
            .expect("read the manifest");
        let parsed: serde_json::Value =
            serde_json::from_str(&manifest).expect("parse the manifest");
        assert_eq!(parsed["channel"], "Example Channel");
        assert_eq!(parsed["name"], "segment");
        build_with_channel(Some("   "));
        let manifest = std::fs::read_to_string(dir.path().join("segment").join("concat.json"))
            .expect("read the manifest");
        let parsed: serde_json::Value =
            serde_json::from_str(&manifest).expect("parse the manifest");
        assert!(
            parsed.get("channel").is_none(),
            "a blank channel stores nothing"
        );
    }

    #[test]
    fn falls_back_to_a_single_whole_segment_clip() {
        let document = build(
            &fake_segments(),
            &[],
            &fake_keyframes(),
            &face_options(),
            &[],
        );
        let video = media_clips(&document);
        assert_eq!(video.len(), 1, "one clip of the whole segment");
        assert_eq!(seconds_len(video[0].len), 10.0);
        assert_eq!(video[0].name, "segment");
        assert_eq!(title_clips(&document).len(), 6, "two words per segment");
    }

    #[test]
    fn caption_overlap_is_clipped_to_the_moment() {
        let segments = vec![segment(4.0, 7.0, "Spanning")];
        let document = build(&segments, &fake_moments(), &[], &face_options(), &[]);
        let captions = title_clips(&document);
        assert_eq!(captions.len(), 2, "the word appears once per moment");
        assert_eq!(seconds(captions[0].start), 3.0);
        assert_eq!(seconds_len(captions[0].len), 1.0);
        assert_eq!(seconds(captions[1].start), 6.0, "second moment after gap");
        assert_eq!(seconds_len(captions[1].len), 1.0);
    }

    #[test]
    fn overlapping_word_and_segment_timings_never_overlap_on_the_lane() {
        // The v0.013 field failure: hundreds of Overlap violations at
        // 90% from overlapping/duplicated word timings.
        use clipcut_speech::words::Word;
        let word = |start: f64, end: f64, text: &str| Word {
            start,
            end,
            text: text.to_string(),
            confidence: 0.9,
        };
        let mut first = segment(0.0, 4.0, "satu dua tiga empat");
        first.words = vec![
            word(0.0, 1.5, "satu"),
            word(1.0, 2.5, "dua"),
            word(1.0, 2.5, "dua"),
            word(2.0, 2.0, "nol"),
            word(2.4, 4.0, "tiga"),
            word(3.9, 5.0, "empat"),
        ];
        // A second, overlapping segment repeating the same stretch.
        let mut second = segment(1.0, 5.0, "dua tiga empat lima");
        second.words = vec![
            word(1.0, 2.5, "dua"),
            word(2.4, 4.0, "tiga"),
            word(3.9, 5.0, "empat"),
            word(4.8, 6.0, "lima"),
        ];
        let segments = vec![first, second];
        let moments = vec![moment(0.0, 6.0, "Klip")];
        let mut options = face_options();
        options.hook_front = true;
        let document = build(&segments, &moments, &[], &options, &[]);
        // No two items overlap on any lane.
        let mut by_lane: Vec<(LaneId, i64, i64)> = document
            .items
            .iter()
            .map(|(_, item)| {
                (
                    item.lane,
                    item.start.get(),
                    item.start.get() + item.len.get(),
                )
            })
            .collect();
        by_lane.sort();
        for pair in by_lane.windows(2) {
            if pair[0].0 == pair[1].0 {
                assert!(pair[1].1 >= pair[0].2, "overlap on lane: {pair:?}");
            }
        }
        assert!(!title_clips(&document).is_empty(), "captions survive");
    }

    #[test]
    fn keyframe_times_are_absolute_source_time() {
        let document = build(
            &fake_segments(),
            &fake_moments(),
            &fake_keyframes(),
            &face_options(),
            &[],
        );
        let video = media_clips(&document);
        let first_times: Vec<f64> = video[0]
            .picture
            .offset_x
            .keys
            .iter()
            .map(|key| seconds(key.at))
            .collect();
        assert_eq!(first_times, vec![1.0, 2.0, 4.0]);
        let second_times: Vec<f64> = video[1]
            .picture
            .offset_x
            .keys
            .iter()
            .map(|key| seconds(key.at))
            .collect();
        assert_eq!(second_times, vec![6.0, 7.0]);
    }

    #[test]
    fn centred_crop_has_zero_offset_and_cover_scale_fills_the_frame() {
        assert!(
            (cover_scale(1920, 1080, PROJECT_WIDTH, PROJECT_HEIGHT) - 256.0 / 81.0).abs() < 1e-9
        );
        assert!(crop_offset(656.0, 1920, 1080, PROJECT_WIDTH, PROJECT_HEIGHT).abs() < 0.01);
        assert!(crop_offset(0.0, 1920, 1080, PROJECT_WIDTH, PROJECT_HEIGHT) > 1.0);
        assert!(crop_offset(1312.0, 1920, 1080, PROJECT_WIDTH, PROJECT_HEIGHT) < -1.0);
        assert_eq!(cover_scale(1080, 1920, PROJECT_WIDTH, PROJECT_HEIGHT), 1.0);
        assert_eq!(
            crop_offset(0.0, 1080, 1920, PROJECT_WIDTH, PROJECT_HEIGHT),
            0.0
        );
    }

    #[test]
    fn overlapping_moments_are_clamped_so_clips_do_not_overlap() {
        let moments = vec![moment(1.0, 5.0, "A"), moment(4.0, 8.0, "B")];
        let ranges = clip_ranges(&moments, 10.0, "segment");
        assert_eq!(ranges.len(), 2);
        assert_eq!((ranges[1].start, ranges[1].end), (5.0, 8.0));
        assert_eq!(clip_ranges(&[], 10.0, "segment")[0].end, 10.0);
    }

    #[test]
    fn compilation_is_one_sequence_and_otherwise_one_tab_per_moment() {
        let compiled = build(&fake_segments(), &fake_moments(), &[], &face_options(), &[]);
        assert_eq!(compiled.sequences.len(), 1);
        let sequence = compiled.sequences.iter().next().expect("sequence").1;
        assert_eq!(sequence.name, "segment (Kompilasi)");
        assert_eq!(compiled.view.tabs.len(), 1);
        let markers: Vec<&Marker> = sequence
            .markers
            .iter()
            .filter_map(|entry| entry.known())
            .collect();
        assert_eq!(markers.len(), 2, "one titled marker per moment");
        assert_eq!(markers[0].name, "First");
        assert_eq!(seconds(markers[0].at), 0.0);
        assert_eq!(markers[1].name, "Second");
        assert_eq!(seconds(markers[1].at), 6.0, "marker after 2s gap");

        let separate = build(
            &fake_segments(),
            &fake_moments(),
            &[],
            &ClipOptions {
                compilation: false,
                ..face_options()
            },
            &[],
        );
        assert_eq!(separate.sequences.len(), 2);
        assert_eq!(separate.view.tabs.len(), 2);
        let mut names: Vec<&str> = separate
            .sequences
            .iter()
            .map(|(_, sequence)| sequence.name.as_str())
            .collect();
        names.sort();
        assert_eq!(names, vec!["First", "Second"]);
        // Each sequence's clip starts at its own zero.
        let video = media_clips(&separate);
        assert!(video.iter().all(|clip| seconds(clip.start) == 0.0));
    }

    #[test]
    fn two_faces_split_top_and_bottom_with_one_muted() {
        let samples: Vec<TrackSample> = (0..20)
            .map(|index| {
                sample(
                    index as f32 * 0.5,
                    vec![face_at(200.0, 300.0, 300.0), face_at(1400.0, 300.0, 300.0)],
                    None,
                    0.1,
                )
            })
            .collect();
        let document = build(
            &fake_segments(),
            &[moment(0.0, 10.0, "Duo")],
            &[],
            &face_options(),
            &samples,
        );
        let video = media_clips(&document);
        assert_eq!(video.len(), 2, "split into two items");
        let audible = video.iter().filter(|clip| !clip.sound.muted).count();
        assert_eq!(audible, 1, "only one item audible");
        let offsets: Vec<f64> = video
            .iter()
            .map(|clip| clip.picture.offset_y.value)
            .collect();
        assert!(
            offsets.iter().any(|offset| *offset < -0.2),
            "top band above centre: {offsets:?}"
        );
        assert!(
            offsets.iter().any(|offset| *offset > 0.2),
            "bottom band below centre: {offsets:?}"
        );
        assert!(video.iter().all(|clip| clip.picture.crop.is_some()));
    }

    #[test]
    fn gaming_full_frame_with_rounded_facecam_overlay_bottom_right() {
        let samples: Vec<TrackSample> = (0..20)
            .map(|index| {
                sample(
                    index as f32 * 0.5,
                    vec![face_at(60.0, 60.0, 220.0)],
                    None,
                    0.8,
                )
            })
            .collect();
        let options = ClipOptions {
            format: FormatMode::Gaming,
            facecam_share: 0.4,
            ..face_options()
        };
        let document = build(
            &fake_segments(),
            &[moment(0.0, 10.0, "Game")],
            &[],
            &options,
            &samples,
        );
        let video = media_clips(&document);
        assert_eq!(video.len(), 2);
        assert_eq!(video.iter().filter(|clip| !clip.sound.muted).count(), 1);
        let facecam = video
            .iter()
            .find(|clip| clip.name.contains("facecam"))
            .expect("facecam item");
        let gameplay = video
            .iter()
            .find(|clip| clip.name.contains("gameplay"))
            .expect("gameplay item");
        // Gameplay full frame centred; facecam overlay bottom-right.
        assert!(gameplay.picture.offset_y.value.abs() < 0.01);
        assert!(facecam.picture.offset_x.value > 0.1, "overlay right");
        assert!(facecam.picture.offset_y.value > 0.1, "overlay bottom");
        assert!(facecam.picture.crop.is_some(), "facecam is cropped");
        assert!(gameplay.picture.crop.is_none(), "gameplay is whole");
        assert_eq!(facecam.masks.len(), 1, "rounded-corner mask");
        let Entry::Known(mask) = &facecam.masks[0] else {
            panic!("mask")
        };
        let MaskSource::Shape {
            shape, roundness, ..
        } = &mask.source
        else {
            panic!("shape")
        };
        assert_eq!(*shape, MaskShape::Rectangle);
        assert!(roundness.value > 0.0);
    }

    #[test]
    fn blur_bg_has_a_blurred_cover_behind_the_fitted_video() {
        let options = ClipOptions {
            format: FormatMode::BlurBg,
            ..face_options()
        };
        let document = build(
            &fake_segments(),
            &[moment(0.0, 10.0, "Blur")],
            &[],
            &options,
            &[],
        );
        let video = media_clips(&document);
        assert_eq!(video.len(), 2);
        let background = video
            .iter()
            .find(|clip| !clip.effects.is_empty())
            .expect("blurred background");
        assert!(background.sound.muted);
        assert!(background.picture.scale.value > 1.0, "cover scale");
        let Entry::Known(effect) = &background.effects[0] else {
            panic!("known effect")
        };
        assert_eq!(effect.package, BLUR_PACKAGE);
        assert_eq!(effect.params["radius"].value, Some(BLUR_RADIUS));
        let foreground = video
            .iter()
            .find(|clip| clip.effects.is_empty())
            .expect("foreground");
        assert!(!foreground.sound.muted);
        assert_eq!(foreground.picture.scale.value, 1.0, "fitted whole");
    }

    #[test]
    fn square_and_landscape_frame_sizes() {
        for (format, expected) in [
            (FormatMode::Square, (1080, 1080)),
            (FormatMode::Landscape, (1920, 1080)),
        ] {
            let options = ClipOptions {
                format,
                ..face_options()
            };
            let document = build(
                &fake_segments(),
                &[moment(0.0, 10.0, "Ukuran")],
                &[],
                &options,
                &[],
            );
            let sequence = document.sequences.iter().next().expect("sequence").1;
            assert_eq!(
                (sequence.frame.width.get(), sequence.frame.height.get()),
                expected,
                "{format:?}"
            );
        }
    }

    #[test]
    fn cursor_format_follows_the_cursor_and_falls_back_to_centre() {
        let samples: Vec<TrackSample> = (0..20)
            .map(|index| {
                sample(
                    index as f32 * 0.5,
                    Vec::new(),
                    Some((200.0 + index as f32 * 80.0, 500.0)),
                    0.9,
                )
            })
            .collect();
        let options = ClipOptions {
            format: FormatMode::Cursor,
            ..face_options()
        };
        let document = build(
            &fake_segments(),
            &[moment(0.0, 10.0, "Kursor")],
            &[],
            &options,
            &samples,
        );
        let video = media_clips(&document);
        assert_eq!(video.len(), 1);
        let keys = &video[0].picture.offset_x.keys;
        assert!(keys.len() > 5, "cursor keyframes: {}", keys.len());
        assert!(
            keys.last().expect("key").value < keys.first().expect("key").value,
            "cursor moving right moves the picture left"
        );
        // No samples, no keyframes: centred.
        let centred = build(
            &fake_segments(),
            &[moment(0.0, 10.0, "Kursor")],
            &[],
            &options,
            &[],
        );
        assert_eq!(media_clips(&centred)[0].picture.offset_x.value, 0.0);
    }

    #[test]
    fn auto_switches_from_talking_head_to_tutorial_with_overlay() {
        // 0-5s big face (talking), 5-10s small face + cursor (tutorial).
        let samples: Vec<TrackSample> = (0..20)
            .map(|index| {
                let t = index as f32 * 0.5;
                if t < 5.0 {
                    sample(t, vec![face_at(700.0, 200.0, 520.0)], None, 0.1)
                } else {
                    sample(
                        t,
                        vec![face_at(60.0, 700.0, 200.0)],
                        Some((900.0, 400.0)),
                        0.95,
                    )
                }
            })
            .collect();
        let options = ClipOptions {
            format: FormatMode::Auto,
            ..face_options()
        };
        let document = build(
            &fake_segments(),
            &[moment(0.0, 10.0, "Auto")],
            &[],
            &options,
            &samples,
        );
        let video = media_clips(&document);
        let screen = video
            .iter()
            .find(|clip| clip.name.contains("layar"))
            .expect("tutorial screen item");
        let overlay = video
            .iter()
            .find(|clip| clip.name.contains("overlay"))
            .expect("person overlay item");
        assert!(overlay.sound.muted);
        assert!(!screen.sound.muted);
        // The screen zooms toward the cursor: scale keys above cover.
        let cover = cover_scale(1920, 1080, PROJECT_WIDTH, PROJECT_HEIGHT);
        assert!(
            screen
                .picture
                .scale
                .keys
                .iter()
                .any(|key| key.value > cover * 1.2),
            "dynamic cursor-focus zoom"
        );
        // The talking stretch is a plain face item before the switch.
        assert!(
            video.iter().any(|clip| clip.name == "Auto"),
            "talking-head item: {:?}",
            video.iter().map(|clip| &clip.name).collect::<Vec<_>>()
        );
        assert!(
            seconds(screen.start) > 3.0,
            "switch happens inside the clip"
        );
    }

    #[test]
    fn hook_front_prepends_the_strongest_moment_and_title_shows() {
        let mut moments = fake_moments();
        moments[0].score = 0.4;
        moments[1].score = 0.95;
        let options = ClipOptions {
            hook_front: true,
            hook_title: true,
            compilation: false,
            ..face_options()
        };
        let document = build(&fake_segments(), &moments, &[], &options, &[]);
        assert_eq!(document.sequences.len(), 2);
        let video = media_clips(&document);
        // Each sequence: hook (strongest moment 6-9, 3s) then its clip.
        let hooks: Vec<&&Item> = video
            .iter()
            .filter(|clip| seconds(clip.offset) == 6.0 && seconds(clip.start) == 0.0)
            .collect();
        assert_eq!(hooks.len(), 2, "hook at the front of each clip");
        assert!(hooks.iter().all(|clip| seconds_len(clip.len) == 3.0));
        // Hook titles: one per sequence, 3s, moment title text.
        let titles: Vec<&Item> = title_clips(&document)
            .into_iter()
            .filter(|clip| clip.name == "Judul hook")
            .collect();
        assert_eq!(titles.len(), 2);
        assert!(titles.iter().all(|clip| seconds_len(clip.len) == 3.0));
        let mut texts: Vec<&str> = titles.iter().map(|clip| caption_text(clip)).collect();
        texts.sort();
        assert_eq!(texts, vec!["First", "Second"]);
    }

    #[test]
    fn captions_off_means_no_caption_lane_or_items() {
        let options = ClipOptions {
            captions: CaptionOptions {
                enabled: false,
                ..CaptionOptions::default()
            },
            ..face_options()
        };
        let document = build(&fake_segments(), &fake_moments(), &[], &options, &[]);
        assert!(caption_lanes(&document).is_empty());
        assert!(title_clips(&document).is_empty());
    }

    #[test]
    fn caption_presets_land_in_lane_look_and_items() {
        // Kotak Hitam: black plate in the lane look and every item.
        let options = ClipOptions {
            captions: CaptionOptions::preset(CaptionPreset::KotakHitam),
            ..face_options()
        };
        let document = build(&fake_segments(), &fake_moments(), &[], &options, &[]);
        let lanes = caption_lanes(&document);
        assert_eq!(lanes.len(), 1);
        let look = lanes[0].captions.as_ref().expect("look");
        assert_eq!(look.title.plate, Some(Color::BLACK));
        assert_eq!(look.title.stroke_width, 0.0);
        for caption in title_clips(&document) {
            let Content::Title(title) = &caption.content else {
                panic!("title")
            };
            assert_eq!(title.plate, Some(Color::BLACK));
            assert_eq!(caption.picture.offset_y.value, look.offset_y);
        }

        // Anton Hijau: Anton font, uppercase, green active word.
        let options = ClipOptions {
            captions: CaptionOptions::preset(CaptionPreset::AntonHijau),
            ..face_options()
        };
        let document = build(&fake_segments(), &fake_moments(), &[], &options, &[]);
        let caption = title_clips(&document)[0];
        let Content::Title(title) = &caption.content else {
            panic!("title")
        };
        assert_eq!(title.font_family, "Anton");
        assert_eq!(title.case, TextCase::Upper);
        assert_eq!(title.runs[0].color, Some(Color::rgb(0x22, 0xc5, 0x5e)));
        assert!(title.stroke_width < 0.02, "stroke in model units");
    }

    #[test]
    fn satu_kata_is_one_word_per_item_and_karaoke_has_two_lanes() {
        let segments = vec![segment(0.0, 3.0, "satu dua tiga")];
        let moments = vec![moment(0.0, 3.0, "Kata")];
        let options = ClipOptions {
            captions: CaptionOptions::preset(CaptionPreset::SatuKata),
            ..face_options()
        };
        let document = build(&segments, &moments, &[], &options, &[]);
        let captions = title_clips(&document);
        assert_eq!(captions.len(), 3);
        assert_eq!(caption_text(captions[0]), "satu");
        assert_eq!(caption_text(captions[2]), "tiga");

        let options = ClipOptions {
            captions: CaptionOptions::preset(CaptionPreset::KaraokeDuaLapis),
            ..face_options()
        };
        let document = build(&segments, &moments, &[], &options, &[]);
        assert_eq!(caption_lanes(&document).len(), 2, "two caption lanes");
        let captions = title_clips(&document);
        // 3 big words + 3 small-line items.
        assert_eq!(captions.len(), 6);
        assert!(
            captions
                .iter()
                .any(|caption| caption_text(caption) == "satu dua tiga"),
            "small karaoke line present"
        );
        assert!(
            captions
                .iter()
                .any(|caption| caption_text(caption) == "dua"),
            "big word present"
        );
    }

    #[test]
    fn word_timings_from_the_recogniser_are_used_when_present() {
        let mut with_words = segment(0.0, 4.0, "halo dunia");
        with_words.words = vec![
            clipcut_speech::words::Word {
                start: 0.5,
                end: 1.0,
                text: "halo".to_string(),
                confidence: 0.9,
            },
            clipcut_speech::words::Word {
                start: 2.0,
                end: 2.5,
                text: "dunia".to_string(),
                confidence: 0.9,
            },
        ];
        let document = build(
            &[with_words],
            &[moment(0.0, 4.0, "Kata")],
            &[],
            &face_options(),
            &[],
        );
        let captions = title_clips(&document);
        assert_eq!(captions.len(), 2);
        assert_eq!(seconds(captions[0].start), 0.5);
        assert_eq!(seconds(captions[1].start), 2.0);
    }

    #[test]
    fn band_placement_fills_its_rect() {
        // Gaming facecam geometry on its own: the cropped window,
        // scaled, is exactly the band height, centred on the band.
        let options = face_options();
        let segments = fake_segments();
        let keyframes = fake_keyframes();
        let doc = Document::<Model>::new();
        let mut draft = doc.begin("geometry", Origin(0));
        let media_id: MediaId = draft.mint().expect("mint");
        let builder = Builder {
            draft,
            media_id,
            options: &options,
            segments: &segments,
            keyframes: &keyframes,
            samples: &[],
            duration: 10.0,
            source_w: 1920,
            source_h: 1080,
            frame_w: PROJECT_WIDTH,
            frame_h: PROJECT_HEIGHT,
            lanes: Vec::new(),
            occupied: Vec::new(),
        };
        let placement =
            builder.band_placement((0.0, 0.0, 1.0, 0.4), (0.15, 0.2), &[], 0.55, 0.0, 10.0);
        let crop = placement.crop.expect("crop");
        assert!((crop.top + crop.bottom + 0.55 - 1.0).abs() < 1e-9);
        assert!((placement.offset_y.value + 0.3).abs() < 0.05);
        assert!(placement.scale.value > 0.0);
    }
}
