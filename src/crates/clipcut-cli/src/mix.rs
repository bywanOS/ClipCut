// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! `clipcut mix`: scriptable audio mixing.
//!
//! A voiceover, background music under it at a set volume, sound effects
//! placed at timestamps, and loudness normalization, in one ffmpeg run:
//!
//! ```text
//! clipcut mix voice.wav --bgm music.mp3 --bgm-volume 0.12 \
//!     --sfx whoosh.wav@7.47 --sfx whoosh.wav@40.45 -o mix.mp3
//! ```
//!
//! The mix is as long as the voiceover: music is padded or cut to fit,
//! effects past the end are cut with it. Normalization is ffmpeg's
//! `loudnorm` (EBU R128) at -16 LUFS unless told otherwise; `--no-normalize`
//! writes the raw sum, limited only by the encoder.
//!
//! ffmpeg is the external tool the rest of ClipCut already shells out to
//! (Auto Clip's trim, previews). `CLIPCUT_FFMPEG` names a specific binary
//! when PATH's is not the one to use; the old `CONCAT_FFMPEG` spelling is
//! read as a fallback, as everywhere.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

/// One sound effect and where it lands, in seconds from the start.
#[derive(Debug, Clone, PartialEq)]
pub struct Sfx {
    pub path: PathBuf,
    pub at: f64,
}

/// A `--sfx` argument, `file@seconds`. The `@` split is the last one, so a
/// path may contain `@` itself.
pub fn sfx(text: &str) -> Result<Sfx, String> {
    let (path, at) = text
        .rsplit_once('@')
        .ok_or_else(|| format!("{text}: a sound effect is given as file@seconds"))?;
    if path.is_empty() {
        return Err(format!("{text}: a sound effect needs its file"));
    }
    let at = at
        .trim()
        .parse::<f64>()
        .map_err(|error| format!("{text}: {error}"))?;
    if !at.is_finite() || at < 0.0 {
        return Err(format!(
            "{text}: the time is seconds from the start, 0 or more"
        ));
    }
    Ok(Sfx {
        path: PathBuf::from(path),
        at,
    })
}

/// What one `mix` run was asked for.
#[derive(Debug, Clone)]
pub struct Mix {
    pub voice: PathBuf,
    pub voice_volume: f64,
    pub bgm: Option<PathBuf>,
    pub bgm_volume: f64,
    pub sfx: Vec<Sfx>,
    pub sfx_volume: f64,
    pub output: PathBuf,
    /// Integrated loudness target in LUFS; `None` skips normalization.
    pub loudness: Option<f64>,
}

impl Mix {
    /// Every input in ffmpeg order: voice, music, effects. Filter labels
    /// are these indexes.
    fn inputs(&self) -> Vec<&Path> {
        let mut inputs = vec![self.voice.as_path()];
        if let Some(bgm) = &self.bgm {
            inputs.push(bgm.as_path());
        }
        inputs.extend(self.sfx.iter().map(|effect| effect.path.as_path()));
        inputs
    }

    /// The `-filter_complex` graph. Pure, so the tests hold it still.
    fn filter(&self) -> String {
        let mut parts = vec![format!(
            "[0:a]aresample=48000,volume={:.4}[voice]",
            self.voice_volume
        )];
        let mut labels = vec!["[voice]".to_owned()];
        let mut next = 1;
        if self.bgm.is_some() {
            // Padded, so short music does not end the mix early; the
            // `duration=first` below cuts long music at the voice's end.
            parts.push(format!(
                "[{next}:a]aresample=48000,volume={:.4},apad[bgm]",
                self.bgm_volume
            ));
            labels.push("[bgm]".to_owned());
            next += 1;
        }
        for (index, effect) in self.sfx.iter().enumerate() {
            let delay = (effect.at * 1000.0).round() as i64;
            parts.push(format!(
                "[{next}:a]aresample=48000,volume={:.4},adelay={delay}|{delay}[sfx{index}]",
                self.sfx_volume
            ));
            labels.push(format!("[sfx{index}]"));
            next += 1;
        }
        let count = labels.len();
        // normalize=0: amix would otherwise divide every input by the
        // count and the volumes asked for would not be the volumes heard.
        parts.push(format!(
            "{}amix=inputs={count}:duration=first:dropout_transition=0:normalize=0[mixed]",
            labels.join("")
        ));
        match self.loudness {
            Some(lufs) => parts.push(format!("[mixed]loudnorm=I={lufs:.1}:TP=-1.5:LRA=11[out]")),
            None => parts.push("[mixed]anull[out]".to_owned()),
        }
        parts.join(";")
    }
}

/// The ffmpeg to run: `CLIPCUT_FFMPEG` (or its old spelling), else PATH.
fn ffmpeg() -> PathBuf {
    clipcut_log::env::var_os("CLIPCUT_FFMPEG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ffmpeg"))
}

/// Run the mix. The output format follows the output file's extension
/// (`.wav`, `.mp3`, `.m4a`, ...), as ffmpeg infers it.
pub fn run(mix: &Mix) -> Result<(), Box<dyn Error>> {
    for input in mix.inputs() {
        if !input.is_file() {
            return Err(format!("{}: no such file", input.display()).into());
        }
    }
    if mix.output.extension().is_none() {
        return Err(format!(
            "{}: give the output an extension (.wav, .mp3) so its format is known",
            mix.output.display()
        )
        .into());
    }
    let mut command = Command::new(ffmpeg());
    command.args(["-y", "-v", "error"]);
    for input in mix.inputs() {
        command.arg("-i").arg(input);
    }
    command
        .arg("-filter_complex")
        .arg(mix.filter())
        .args(["-map", "[out]", "-ac", "2", "-ar", "48000"])
        .arg(&mix.output);
    // No console window flashing up on Windows, as Auto Clip's tools run.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().map_err(|error| {
        format!(
            "ffmpeg could not be run ({error}); install ffmpeg or set CLIPCUT_FFMPEG to its path"
        )
    })?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        let said = said.trim();
        return Err(if said.is_empty() {
            format!("ffmpeg failed ({})", output.status)
        } else {
            format!("ffmpeg failed: {said}")
        }
        .into());
    }
    println!("wrote {}", mix.output.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mix() -> Mix {
        Mix {
            voice: PathBuf::from("voice.wav"),
            voice_volume: 1.0,
            bgm: Some(PathBuf::from("music.mp3")),
            bgm_volume: 0.12,
            sfx: vec![
                sfx("whoosh.wav@7.47").unwrap(),
                sfx("whoosh.wav@40.45").unwrap(),
            ],
            sfx_volume: 1.0,
            output: PathBuf::from("mix.mp3"),
            loudness: Some(-16.0),
        }
    }

    #[test]
    fn an_sfx_is_file_at_seconds() {
        assert_eq!(
            sfx("whoosh.wav@7.47").unwrap(),
            Sfx {
                path: PathBuf::from("whoosh.wav"),
                at: 7.47
            }
        );
        // The last @ splits, so a path may hold one.
        assert_eq!(sfx("a@b.wav@1").unwrap().path, PathBuf::from("a@b.wav"));
        for bad in ["whoosh.wav", "@7.47", "whoosh.wav@soon", "whoosh.wav@-1"] {
            assert!(sfx(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_graph_places_everything_under_the_voice() {
        let graph = mix().filter();
        assert!(
            graph.contains("[0:a]aresample=48000,volume=1.0000[voice]"),
            "{graph}"
        );
        assert!(
            graph.contains("[1:a]aresample=48000,volume=0.1200,apad[bgm]"),
            "{graph}"
        );
        assert!(graph.contains("adelay=7470|7470[sfx0]"), "{graph}");
        assert!(graph.contains("adelay=40450|40450[sfx1]"), "{graph}");
        assert!(
            graph.contains("[voice][bgm][sfx0][sfx1]amix=inputs=4:duration=first"),
            "{graph}"
        );
        assert!(graph.contains("normalize=0[mixed]"), "{graph}");
        assert!(
            graph.contains("[mixed]loudnorm=I=-16.0:TP=-1.5:LRA=11[out]"),
            "{graph}"
        );
    }

    #[test]
    fn voice_alone_still_mixes_and_can_skip_normalization() {
        let mut only = mix();
        only.bgm = None;
        only.sfx.clear();
        only.loudness = None;
        let graph = only.filter();
        assert!(
            graph.contains("[voice]amix=inputs=1:duration=first"),
            "{graph}"
        );
        assert!(graph.contains("[mixed]anull[out]"), "{graph}");
        assert_eq!(only.inputs().len(), 1);
    }
}
