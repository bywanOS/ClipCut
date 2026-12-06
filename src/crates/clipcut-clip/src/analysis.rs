//! Auto layout analysis: is this stretch a talking head, or a
//! tutorial/screen recording?
//!
//! Each tracking sample carries a screen score (see [`screen_score`])
//! built from what the tracker saw: a big face filling the frame is a
//! talking head; a cursor, dense text edges and a small or absent face
//! is a screen. [`layout_spans`] smooths the scores and cuts them into
//! spans with hysteresis, so the layout switches inside a clip only
//! when the content really changes, not on one noisy sample.

use crate::face::TrackSample;

/// Which layout a stretch of video gets in Auto mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutKind {
    /// Person filling the frame: the Face 9:16 layout.
    TalkingHead,
    /// Screen/tutorial: screen dominant with dynamic cursor focus,
    /// the person as a small overlay.
    Tutorial,
}

/// One stretch of source time with one layout. Spans from
/// [`layout_spans`] cover the whole duration back to back.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutSpan {
    /// Start in source seconds.
    pub start: f64,
    /// End in source seconds.
    pub end: f64,
    /// The layout for this stretch.
    pub kind: LayoutKind,
}

/// The screen score of one sample, 0 (clearly a talking head) to 1
/// (clearly a screen recording).
///
/// - `largest_face_share`: the biggest face's area as a share of the
///   frame (0 when no face was found). A face over ~10% of the frame
///   is a person talking to camera; a facecam inset is 1-4%.
/// - `cursor_present`: the arrow cursor was detected.
/// - `edge_density`: share of sharp luma edges (see
///   [`crate::cursor::edge_density`]); text and UI are dense, camera
///   pictures are smooth.
pub fn screen_score(largest_face_share: f32, cursor_present: bool, edge_density: f32) -> f32 {
    let edges = (edge_density / 0.18).clamp(0.0, 1.0);
    // 1 with no/small face, 0 once a face fills a tenth of the frame.
    let small_face = if largest_face_share <= 0.01 {
        1.0
    } else if largest_face_share >= 0.10 {
        0.0
    } else {
        1.0 - (largest_face_share - 0.01) / 0.09
    };
    let mut score = 0.42 * edges + 0.30 * small_face;
    if cursor_present {
        score += 0.38;
    }
    // A big face with no cursor is a talking head even against a busy
    // background (a poster wall is edge-dense too).
    if largest_face_share >= 0.15 && !cursor_present {
        score = score.min(0.25);
    }
    score.clamp(0.0, 1.0)
}

/// Score at/above which a stretch becomes Tutorial.
pub const TUTORIAL_ENTER: f32 = 0.58;
/// Score at/below which a Tutorial stretch falls back to TalkingHead.
/// The gap between enter and exit is the hysteresis band.
pub const TUTORIAL_EXIT: f32 = 0.42;
/// Spans shorter than this are merged into a neighbour: a layout that
/// flips for a second reads as a glitch, not a switch.
pub const MIN_SPAN_SECONDS: f64 = 2.5;

/// Cut tracking samples into layout spans covering `[0, duration]`.
///
/// Scores are EMA-smoothed, then classified with hysteresis
/// ([`TUTORIAL_ENTER`]/[`TUTORIAL_EXIT`]); short spans are merged
/// away. With no samples the whole duration is one TalkingHead span
/// (the pre-Auto behaviour).
pub fn layout_spans(samples: &[TrackSample], duration: f64) -> Vec<LayoutSpan> {
    if duration <= 0.0 || !duration.is_finite() {
        return Vec::new();
    }
    if samples.is_empty() {
        return vec![LayoutSpan {
            start: 0.0,
            end: duration,
            kind: LayoutKind::TalkingHead,
        }];
    }
    let mut spans: Vec<LayoutSpan> = Vec::new();
    let mut kind = LayoutKind::TalkingHead;
    let mut span_start = 0.0;
    let mut smoothed: Option<f32> = None;
    for sample in samples {
        let score = match smoothed {
            None => sample.screen_score,
            Some(previous) => 0.35 * sample.screen_score + 0.65 * previous,
        };
        smoothed = Some(score);
        let next = match kind {
            LayoutKind::TalkingHead if score >= TUTORIAL_ENTER => LayoutKind::Tutorial,
            LayoutKind::Tutorial if score <= TUTORIAL_EXIT => LayoutKind::TalkingHead,
            current => current,
        };
        if next != kind {
            let at = f64::from(sample.t).clamp(0.0, duration);
            if at > span_start {
                spans.push(LayoutSpan {
                    start: span_start,
                    end: at,
                    kind,
                });
                span_start = at;
            }
            kind = next;
        }
    }
    spans.push(LayoutSpan {
        start: span_start,
        end: duration,
        kind,
    });
    merge_short_spans(spans)
}

/// Merge spans shorter than [`MIN_SPAN_SECONDS`] into the previous
/// span (or the next, for a short first span), then join neighbours
/// of the same kind. A single span is always kept.
fn merge_short_spans(mut spans: Vec<LayoutSpan>) -> Vec<LayoutSpan> {
    loop {
        if spans.len() <= 1 {
            return spans;
        }
        let Some(index) = spans
            .iter()
            .position(|span| span.end - span.start < MIN_SPAN_SECONDS)
        else {
            break;
        };
        let short = spans.remove(index);
        if index == 0 {
            spans[0].start = short.start;
        } else {
            spans[index - 1].end = short.end;
        }
        // Join same-kind neighbours the merge may have created.
        let mut joined: Vec<LayoutSpan> = Vec::with_capacity(spans.len());
        for span in spans {
            match joined.last_mut() {
                Some(last) if last.kind == span.kind => last.end = span.end,
                _ => joined.push(span),
            }
        }
        spans = joined;
    }
    spans
}

/// The layout kind at a source time, from spans built by
/// [`layout_spans`]. Outside the spans it is TalkingHead.
pub fn kind_at(spans: &[LayoutSpan], t: f64) -> LayoutKind {
    spans
        .iter()
        .find(|span| t >= span.start && t < span.end)
        .map(|span| span.kind)
        .unwrap_or(LayoutKind::TalkingHead)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::face::FaceBox;

    fn sample(t: f32, screen_score: f32) -> TrackSample {
        TrackSample {
            t,
            faces: Vec::new(),
            cursor: None,
            screen_score,
        }
    }

    fn samples(scores: &[f32]) -> Vec<TrackSample> {
        scores
            .iter()
            .enumerate()
            .map(|(index, score)| sample(index as f32 * 0.5, *score))
            .collect()
    }

    #[test]
    fn screen_score_separates_talking_head_from_tutorial() {
        // Big face, no cursor, smooth background.
        assert!(screen_score(0.25, false, 0.03) < 0.3);
        // No face, cursor, dense text.
        assert!(screen_score(0.0, true, 0.20) > 0.85);
        // Small facecam inset + cursor + UI edges: tutorial.
        assert!(screen_score(0.03, true, 0.15) > TUTORIAL_ENTER);
        // Big face against a busy wall, no cursor: still talking head.
        assert!(screen_score(0.20, false, 0.30) <= 0.25);
        // Facecam-sized face, no cursor yet, some edges: undecided band.
        let middle = screen_score(0.03, false, 0.12);
        assert!(
            (TUTORIAL_EXIT..TUTORIAL_ENTER).contains(&middle),
            "{middle}"
        );
    }

    #[test]
    fn spans_switch_with_hysteresis_and_cover_the_duration() {
        // 4s talking, 6s tutorial, 4s talking (samples every 0.5s).
        let mut scores = vec![0.1; 8];
        scores.extend(vec![0.95; 12]);
        scores.extend(vec![0.1; 8]);
        let spans = layout_spans(&samples(&scores), 14.0);
        assert_eq!(spans.len(), 3, "{spans:?}");
        assert_eq!(spans[0].kind, LayoutKind::TalkingHead);
        assert_eq!(spans[1].kind, LayoutKind::Tutorial);
        assert_eq!(spans[2].kind, LayoutKind::TalkingHead);
        assert_eq!(spans[0].start, 0.0);
        assert_eq!(spans[2].end, 14.0);
        for pair in spans.windows(2) {
            assert_eq!(pair[0].end, pair[1].start, "spans are contiguous");
        }
        // The switch lags the raw change a little (smoothing), but the
        // tutorial span still covers most of the tutorial stretch.
        assert!(spans[1].start < 6.0 && spans[1].end > 9.0, "{spans:?}");
    }

    #[test]
    fn a_brief_blip_does_not_flip_the_layout() {
        let mut scores = vec![0.1; 20];
        scores[10] = 1.0;
        scores[11] = 1.0;
        let spans = layout_spans(&samples(&scores), 10.0);
        assert_eq!(spans.len(), 1, "{spans:?}");
        assert_eq!(spans[0].kind, LayoutKind::TalkingHead);
    }

    #[test]
    fn no_samples_is_one_talking_head_span() {
        let spans = layout_spans(&[], 30.0);
        assert_eq!(
            spans,
            vec![LayoutSpan {
                start: 0.0,
                end: 30.0,
                kind: LayoutKind::TalkingHead
            }]
        );
        assert!(layout_spans(&[], 0.0).is_empty());
        assert_eq!(kind_at(&spans, 5.0), LayoutKind::TalkingHead);
        assert_eq!(kind_at(&spans, 99.0), LayoutKind::TalkingHead);
    }

    #[test]
    fn face_share_feeds_the_score() {
        let face = FaceBox {
            x: 0.0,
            y: 0.0,
            w: 480.0,
            h: 480.0,
            score: 0.9,
        };
        let share = face.area_share(1920, 1080);
        assert!((share - 0.111).abs() < 0.01, "{share}");
    }
}
