//! Build an editable ClipCut project from the `clip.auto` outputs.
//!
//! Klipku auto-cut step 5 (project builder). The `clip.auto` pipeline so far
//! produces a downloaded segment, an SRT transcript, Gemini moments and face
//! tracking crop keyframes. This module turns those outputs into a ClipCut
//! project the user can still fix in the timeline: a 1080x1920 (9:16)
//! sequence with one video track and one caption track, one video clip per
//! moment (trimmed to the moment's range) carrying the crop keyframes that
//! fall inside its range, and caption clips from the transcript segments
//! overlapping each moment. If there are no moments, a single clip of the
//! whole segment is built instead.
//!
//! The project is a ClipCut project folder, written with the same code the
//! editor uses: `clipcut_host::projects::create` writes the `concat.json`
//! manifest, and `clipcut_doc::save::save_document` writes the document as
//! `project.concat` inside it (the filename the host session uses as
//! `clipcut_host::session::DOCUMENT`). No new project format is invented;
//! opening the project in the editor is a later step, not this one.
//!
//! Keyframe placement: the face tracking keyframes are keyed by content
//! time. That is what the model uses for a clip's animated picture values:
//! `clipcut_export::flatten::value_at` evaluates a key through
//! `share_of(item, key.at)`, which is `(key.at - item.offset) / item.len`,
//! so a key's `at` tick is an absolute time in the source file, and the
//! clip's `offset` (the moment's start) is subtracted by the engine. The
//! builder therefore stores each keyframe at its absolute source time and
//! never offsets it to clip-local time.
//!
//! The 9:16 crop is expressed as the clip's picture: the picture is scaled
//! by the cover factor over its fitted size so the source fills the
//! 1080x1920 frame, and `picture.offset_x` (across from centred, as a share
//! of the frame's width) moves it so the tracked crop window is centred.
//! For a landscape source the crop window is the full source height wide
//! `height * 9 / 16`; its centre in the source is `crop_x + window / 2`, and
//! the picture must shift by that centre's distance from the source centre,
//! in displayed pixels, divided by the frame width (negated, because moving
//! the picture right shows the left of the source). A centred crop therefore
//! has `offset_x == 0`.
//!
//! Times in the document use `clipcut_doc` ticks (`Tick::new(seconds *
//! TICKS_PER_SECOND)`), never `f64`, once they enter the timeline, as the
//! rest of this crate does.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use clipcut_doc::model::{
    Animated, CaptionLook, Color, ColorSpace, Content, Frame, Item, ItemId, Key, Lane, LaneId,
    Media, MediaCut, MediaId, MediaKind, Model, OrderKey, Sequence, SequenceId, Size, SoundStream,
    Title,
};
use clipcut_doc::{Document, Origin, Rate, Tick, TickDur, TickLen, TICKS_PER_SECOND};
use clipcut_speech::transcribe::Segment;

use crate::face::CropKeyframe;
use crate::moments::Moment;

/// Width of the project timeline, in pixels (9:16 portrait).
pub const PROJECT_WIDTH: u32 = 1080;
/// Height of the project timeline, in pixels (9:16 portrait).
pub const PROJECT_HEIGHT: u32 = 1920;
/// Timeline frame rate, frames per second.
pub const PROJECT_RATE_NUM: i64 = 30;
/// Timeline frame rate denominator.
pub const PROJECT_RATE_DEN: i64 = 1;

/// Inputs for [`build_project`].
///
/// Groups the project inputs into one value so the builder takes a single
/// argument instead of one per input.
#[derive(Debug, Clone, Copy)]
pub struct BuildProjectParams<'a> {
    /// The downloaded segment file. Only its path and name are stored.
    pub segment: &'a Path,
    /// The Whisper transcript.
    pub segments: &'a [Segment],
    /// The Gemini moments.
    pub moments: &'a [Moment],
    /// The face tracking crop keyframes.
    pub keyframes: &'a [CropKeyframe],
    /// The segment's length, in seconds.
    pub duration_seconds: f64,
    /// The segment video's frame width, as probed by the path stage.
    pub source_width: u32,
    /// The segment video's frame height, as probed by the path stage.
    pub source_height: u32,
    /// The uploader channel name, stored in the manifest when non-blank.
    pub channel_name: Option<&'a str>,
}

// Build the ClipCut project for a finished `clip.auto` run and save it
/// next to the segment.
///
/// `segments` is the Whisper transcript, `moments` the Gemini moments,
/// `keyframes` the face tracking crop keyframes, `duration_seconds` the
/// segment's length, and `source_width` / `source_height` the segment
/// video's frame size (as probed by the track stage). The segment file
/// itself is never read: only its path and name are stored in the project,
/// so building from fake inputs needs no real video file.
///
/// Returns the path of the saved project file
/// (`<segment-stem>/project.concat`).
pub fn build_project(params: BuildProjectParams<'_>) -> Result<PathBuf, String> {
    let BuildProjectParams {
        segment,
        segments,
        moments,
        keyframes,
        duration_seconds,
        source_width,
        source_height,
        channel_name,
    } = params;
    if duration_seconds <= 0.0 || !duration_seconds.is_finite() {
        return Err(format!(
            "cannot build a project for a segment of {duration_seconds} seconds"
        ));
    }
    if source_width == 0 || source_height == 0 {
        return Err(format!(
            "cannot build a project for a {source_width}x{source_height} source"
        ));
    }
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
        // A project this pipeline built before: a re-run replaces its own
        // output, like the .moments.json and .keyframes.json beside it.
        std::fs::remove_dir_all(&root)
            .map_err(|error| format!("could not replace {}: {error}", root.display()))?;
    } else if root.exists() {
        return Err(format!(
            "{} already exists and is not a ClipCut project",
            root.display()
        ));
    }
    // The manifest (concat.json) is written by the host's own project
    // creation; the document itself is written below.
    let channel_name = channel_name.map(str::trim).filter(|name| !name.is_empty());
    let info = clipcut_host::projects::create_with_channel(
        &parent_str,
        &name,
        PROJECT_WIDTH,
        PROJECT_HEIGHT,
        PROJECT_RATE_NUM,
        PROJECT_RATE_DEN,
        [0, 0, 0, 255],
        channel_name,
    )
    .map_err(|error| format!("could not create the project folder: {error}"))?;
    let document = build_document(
        segment,
        &name,
        segments,
        moments,
        keyframes,
        duration_seconds,
        source_width,
        source_height,
    )?;
    let project_path = Path::new(&info.path).join(clipcut_host::session::DOCUMENT);
    clipcut_doc::save::save_document(&project_path, &document)
        .map_err(|error| format!("could not save {}: {error}", project_path.display()))?;
    Ok(project_path)
}

/// Build the document: one 1080x1920 sequence, a video lane and a caption
/// lane, the segment as media, one video clip per moment and caption clips
/// from the transcript segments overlapping each moment.
#[allow(clippy::too_many_arguments)]
fn build_document(
    segment: &Path,
    name: &str,
    segments: &[Segment],
    moments: &[Moment],
    keyframes: &[CropKeyframe],
    duration_seconds: f64,
    source_width: u32,
    source_height: u32,
) -> Result<Document<Model>, String> {
    let clips = moment_ranges(moments, duration_seconds, name);
    let doc = Document::<Model>::new();
    let mut draft = doc.begin("Build auto-cut project", Origin(0));
    let sequence: SequenceId = draft
        .mint()
        .map_err(|error| format!("could not mint a sequence id: {error:?}"))?;
    let video_lane: LaneId = draft
        .mint()
        .map_err(|error| format!("could not mint a video lane id: {error:?}"))?;
    let caption_lane: LaneId = draft
        .mint()
        .map_err(|error| format!("could not mint a caption lane id: {error:?}"))?;
    let media_id: MediaId = draft
        .mint()
        .map_err(|error| format!("could not mint a media id: {error:?}"))?;
    let frame = Frame {
        width: NonZeroU32::new(PROJECT_WIDTH).expect("project width above zero"),
        height: NonZeroU32::new(PROJECT_HEIGHT).expect("project height above zero"),
        rate: Rate::FPS_30,
        canvas: Color::BLACK,
        color: ColorSpace::Sdr,
    };
    draft
        .sequences
        .insert(sequence, Sequence::new(name, frame))
        .map_err(|error| format!("could not add the sequence: {error:?}"))?;
    draft.view.showing = Some(sequence);
    draft.view.tabs = vec![sequence];
    draft
        .lanes
        .insert(
            video_lane,
            Lane::new(
                sequence,
                OrderKey::parse("a").map_err(|error| format!("bad video lane order: {error:?}"))?,
            ),
        )
        .map_err(|error| format!("could not add the video lane: {error:?}"))?;
    let mut caption_lane_value = Lane::new(
        sequence,
        OrderKey::parse("m").map_err(|error| format!("bad caption lane order: {error:?}"))?,
    );
    caption_lane_value.captions = Some(CaptionLook::default());
    draft
        .lanes
        .insert(caption_lane, caption_lane_value)
        .map_err(|error| format!("could not add the caption lane: {error:?}"))?;
    draft
        .media
        .insert(
            media_id,
            Media {
                path: segment.to_string_lossy().into_owned(),
                name: name.to_string(),
                kind: MediaKind::Video,
                length: Some(tick_len(duration_seconds)),
                rate: None,
                size: Size::new(source_width, source_height),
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
    let scale = cover_scale(source_width, source_height);
    let mut timeline = 0.0;
    for (start, end, title) in &clips {
        let len = end - start;
        let mut item = Item::new(
            video_lane,
            tick(timeline),
            tick_len(len),
            Content::Media(MediaCut::whole(media_id)),
        );
        item.offset = tick(*start);
        item.name = title.clone();
        item.picture.scale = Animated::fixed(scale);
        item.picture.offset_x =
            offset_x_track(keyframes, *start, *end, source_width, source_height);
        let id: ItemId = draft
            .mint()
            .map_err(|error| format!("could not mint a clip id: {error:?}"))?;
        draft
            .items
            .insert(id, item)
            .map_err(|error| format!("could not add a video clip: {error:?}"))?;
        for caption_segment in segments {
            let caption_start = caption_segment.start.max(*start);
            let caption_end = caption_segment.end.min(*end);
            if caption_end - caption_start <= 0.0 {
                continue;
            }
            let text = caption_segment.text.trim();
            if text.is_empty() {
                continue;
            }
            let title = Title {
                content: text.to_string(),
                ..Default::default()
            };
            let caption = Item::new(
                caption_lane,
                tick(timeline + (caption_start - start)),
                tick_len(caption_end - caption_start),
                Content::Title(title),
            );
            let caption_id: ItemId = draft
                .mint()
                .map_err(|error| format!("could not mint a caption id: {error:?}"))?;
            draft
                .items
                .insert(caption_id, caption)
                .map_err(|error| format!("could not add a caption clip: {error:?}"))?;
        }
        timeline += len;
    }
    let commit = draft
        .commit()
        .map_err(|rejected| format!("the built project failed the document rules: {rejected:?}"))?;
    Ok(commit.into_document())
}

/// The moments as (start, end, title) ranges on the timeline, in order,
/// clamped to the segment and never overlapping, so the video clips placed
/// back to back on one lane never overlap (the model refuses overlapping
/// items on a lane). With no usable moments, a single whole-segment clip
/// is built instead, titled with the segment name.
fn moment_ranges(moments: &[Moment], duration_seconds: f64, name: &str) -> Vec<(f64, f64, String)> {
    if moments.is_empty() {
        return vec![(0.0, duration_seconds, name.to_string())];
    }
    let mut sorted: Vec<&Moment> = moments.iter().collect();
    sorted.sort_by(|a, b| {
        a.start
            .partial_cmp(&b.start)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut ranges: Vec<(f64, f64, String)> = Vec::new();
    let mut previous_end = 0.0;
    for moment in sorted {
        let start = moment.start.max(previous_end).max(0.0);
        let end = moment.end.min(duration_seconds);
        if end - start <= 0.0 {
            continue;
        }
        ranges.push((start, end, moment.title.clone()));
        previous_end = end;
    }
    if ranges.is_empty() {
        return vec![(0.0, duration_seconds, name.to_string())];
    }
    ranges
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

/// The picture scale, as a factor over its fitted size, that makes the
/// source cover the 1080x1920 frame.
fn cover_scale(source_width: u32, source_height: u32) -> f64 {
    let contain = (f64::from(PROJECT_WIDTH) / f64::from(source_width))
        .min(f64::from(PROJECT_HEIGHT) / f64::from(source_height));
    let cover = (f64::from(PROJECT_WIDTH) / f64::from(source_width))
        .max(f64::from(PROJECT_HEIGHT) / f64::from(source_height));
    cover / contain
}

/// The animated `picture.offset_x` for one video clip: one key per crop
/// keyframe inside the clip's range, keyed by absolute source time (see the
/// module docs), plus a key at the clip's start so the clip opens on the
/// crop at its first frame. With no keyframes the picture stays centred.
fn offset_x_track(
    keyframes: &[CropKeyframe],
    start: f64,
    end: f64,
    source_width: u32,
    source_height: u32,
) -> Animated<f64> {
    let mut sorted: Vec<CropKeyframe> = keyframes.to_vec();
    sorted.sort_by(|a, b| a.t.partial_cmp(&b.t).unwrap_or(std::cmp::Ordering::Equal));
    let first = crop_offset_at(&sorted, start, source_width, source_height);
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
            crop_offset(keyframe.crop_x, source_width, source_height),
        ));
    }
    Animated { value: first, keys }
}

/// `picture.offset_x` for one crop window: across from centred, as a share
/// of the frame's width. See the module docs for the derivation.
fn crop_offset(crop_x: u32, source_width: u32, source_height: u32) -> f64 {
    let cover = (f64::from(PROJECT_WIDTH) / f64::from(source_width))
        .max(f64::from(PROJECT_HEIGHT) / f64::from(source_height));
    let window = (f64::from(source_height) * f64::from(PROJECT_WIDTH) / f64::from(PROJECT_HEIGHT))
        .min(f64::from(source_width));
    let centre = f64::from(crop_x) + window / 2.0;
    -(centre - f64::from(source_width) / 2.0) * cover / f64::from(PROJECT_WIDTH)
}

/// The crop offset at a source time, linearly interpolated between the
/// keyframes around it, or the nearest keyframe when outside their range
/// (centred when there are none). `keyframes` must be sorted by time.
fn crop_offset_at(
    keyframes: &[CropKeyframe],
    t: f64,
    source_width: u32,
    source_height: u32,
) -> f64 {
    if keyframes.is_empty() {
        return 0.0;
    }
    let mut before: Option<&CropKeyframe> = None;
    let mut after: Option<&CropKeyframe> = None;
    for keyframe in keyframes {
        let key_time = f64::from(keyframe.t);
        if key_time <= t {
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
                return crop_offset(before.crop_x, source_width, source_height);
            }
            let share = (t - f64::from(before.t)) / span;
            let x = f64::from(before.crop_x)
                + share * (f64::from(after.crop_x) - f64::from(before.crop_x));
            crop_offset(x.round() as u32, source_width, source_height)
        }
        (Some(only), None) | (None, Some(only)) => {
            crop_offset(only.crop_x, source_width, source_height)
        }
        (None, None) => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    fn seconds(tick: Tick) -> f64 {
        tick.get() as f64 / TICKS_PER_SECOND as f64
    }

    fn seconds_len(len: TickLen) -> f64 {
        len.get() as f64 / TICKS_PER_SECOND as f64
    }

    fn video_clips(document: &Document<Model>) -> Vec<&Item> {
        let mut clips: Vec<&Item> = document
            .items
            .iter()
            .map(|(_, item)| item.as_ref())
            .filter(|item| matches!(item.content, Content::Media(_)))
            .collect();
        clips.sort_by_key(|item| item.start.get());
        clips
    }

    fn caption_clips(document: &Document<Model>) -> Vec<&Item> {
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
        // The saved file must reopen as a valid ClipCut document.
        let opened = clipcut_doc::save::open(&project).expect("reopen the saved project");
        let document = &opened.document;
        assert_eq!(document.sequences.len(), 1);
        let sequence = document.sequences.iter().next().expect("one sequence").1;
        assert_eq!(sequence.frame.width.get(), PROJECT_WIDTH);
        assert_eq!(sequence.frame.height.get(), PROJECT_HEIGHT);
        assert_eq!(sequence.frame.rate, Rate::FPS_30);
        assert_eq!(document.lanes.len(), 2);
        assert_eq!(document.media.values().count(), 1);
        let video = video_clips(document);
        assert_eq!(video.len(), 2, "one video clip per moment");
        assert_eq!(seconds(video[0].start), 0.0);
        assert_eq!(seconds_len(video[0].len), 4.0);
        assert_eq!(seconds(video[0].offset), 1.0, "trimmed to the moment");
        assert_eq!(video[0].name, "First");
        assert_eq!(seconds(video[1].start), 4.0);
        assert_eq!(seconds_len(video[1].len), 3.0);
        assert_eq!(seconds(video[1].offset), 6.0, "trimmed to the moment");
        assert_eq!(video[1].name, "Second");
        let captions = caption_clips(document);
        assert_eq!(captions.len(), 3, "one caption per overlapping segment");
        assert_eq!(caption_text(captions[0]), "Hello world");
        assert_eq!(seconds(captions[0].start), 0.0);
        assert_eq!(seconds_len(captions[0].len), 1.0);
        assert_eq!(caption_text(captions[1]), "Second line");
        assert_eq!(seconds(captions[1].start), 1.0);
        assert_eq!(seconds_len(captions[1].len), 2.0);
        assert_eq!(caption_text(captions[2]), "Later on");
        assert_eq!(seconds(captions[2].start), 4.0);
        assert_eq!(seconds_len(captions[2].len), 1.0);
    }

    #[test]
    fn build_project_stores_the_channel_name_in_the_manifest() {
        let dir = TempDir::new().expect("temporary folder");
        let segment = dir.path().join("segment.mp4");
        let project = build_project(BuildProjectParams {
            segment: &segment,
            segments: &fake_segments(),
            moments: &fake_moments(),
            keyframes: &fake_keyframes(),
            duration_seconds: 10.0,
            source_width: 1920,
            source_height: 1080,
            channel_name: Some("Example Channel"),
        })
        .expect("build the project");
        assert_eq!(project, dir.path().join("segment").join("project.concat"));
        let manifest = std::fs::read_to_string(dir.path().join("segment").join("concat.json"))
            .expect("read the manifest");
        let parsed: serde_json::Value =
            serde_json::from_str(&manifest).expect("parse the manifest");
        assert_eq!(parsed["channel"], "Example Channel");
        assert_eq!(parsed["name"], "segment");
        let rebuilt = build_project(BuildProjectParams {
            segment: &segment,
            segments: &fake_segments(),
            moments: &fake_moments(),
            keyframes: &fake_keyframes(),
            duration_seconds: 10.0,
            source_width: 1920,
            source_height: 1080,
            channel_name: Some("   "),
        })
        .expect("rebuild the project");
        assert_eq!(rebuilt, dir.path().join("segment").join("project.concat"));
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
        let document = build_document(
            std::path::Path::new("segment.mp4"),
            "segment",
            &fake_segments(),
            &[],
            &fake_keyframes(),
            10.0,
            1920,
            1080,
        )
        .expect("build the document");
        let video = video_clips(&document);
        assert_eq!(video.len(), 1, "one clip of the whole segment");
        assert_eq!(seconds(video[0].start), 0.0);
        assert_eq!(seconds_len(video[0].len), 10.0);
        assert_eq!(seconds(video[0].offset), 0.0);
        assert_eq!(video[0].name, "segment");
        let captions = caption_clips(&document);
        assert_eq!(captions.len(), 3, "all transcript segments are captioned");
        assert_eq!(caption_text(captions[0]), "Hello world");
        assert_eq!(seconds(captions[0].start), 0.0);
        assert_eq!(caption_text(captions[2]), "Later on");
        assert_eq!(seconds(captions[2].start), 5.0);
    }

    #[test]
    fn caption_overlap_is_clipped_to_the_moment() {
        let segments = vec![segment(4.0, 7.0, "Spanning")];
        let document = build_document(
            std::path::Path::new("segment.mp4"),
            "segment",
            &segments,
            &fake_moments(),
            &[],
            10.0,
            1920,
            1080,
        )
        .expect("build the document");
        let captions = caption_clips(&document);
        assert_eq!(
            captions.len(),
            2,
            "the segment appears once per moment it spans"
        );
        assert_eq!(caption_text(captions[0]), "Spanning");
        assert_eq!(seconds(captions[0].start), 3.0);
        assert_eq!(seconds_len(captions[0].len), 1.0);
        assert_eq!(caption_text(captions[1]), "Spanning");
        assert_eq!(seconds(captions[1].start), 4.0);
        assert_eq!(seconds_len(captions[1].len), 1.0);
    }

    #[test]
    fn keyframe_times_are_absolute_source_time() {
        let document = build_document(
            std::path::Path::new("segment.mp4"),
            "segment",
            &fake_segments(),
            &fake_moments(),
            &fake_keyframes(),
            10.0,
            1920,
            1080,
        )
        .expect("build the document");
        let video = video_clips(&document);
        assert_eq!(video.len(), 2);
        let first_times: Vec<f64> = video[0]
            .picture
            .offset_x
            .keys
            .iter()
            .map(|key| seconds(key.at))
            .collect();
        assert_eq!(
            first_times,
            vec![1.0, 2.0, 4.0],
            "keys are source times, not clip-local time"
        );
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
        assert!((cover_scale(1920, 1080) - 256.0 / 81.0).abs() < 1e-9);
        assert!((crop_offset(656, 1920, 1080)).abs() < 0.01);
        assert!(
            crop_offset(0, 1920, 1080) > 1.0,
            "left crop moves the picture right"
        );
        assert!(
            crop_offset(1312, 1920, 1080) < -1.0,
            "right crop moves the picture left"
        );
        assert_eq!(
            cover_scale(1080, 1920),
            1.0,
            "a vertical source needs no scale"
        );
        assert_eq!(crop_offset(0, 1080, 1920), 0.0);
    }

    #[test]
    fn overlapping_moments_are_clamped_so_clips_do_not_overlap() {
        let moments = vec![moment(1.0, 5.0, "A"), moment(4.0, 8.0, "B")];
        assert_eq!(
            moment_ranges(&moments, 10.0, "segment"),
            vec![(1.0, 5.0, "A".to_string()), (5.0, 8.0, "B".to_string()),]
        );
        assert_eq!(
            moment_ranges(&[], 10.0, "segment"),
            vec![(0.0, 10.0, "segment".to_string())]
        );
    }
}
