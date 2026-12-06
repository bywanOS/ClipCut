// SPDX-License-Identifier: AGPL-3.0-or-later
// SPDX-FileCopyrightText: 2026 Jareer Abdullah

//! Command line driver for the ClipCut engine.
//!
//! This exists so the engine can be exercised end to end without a UI. The
//! `render` command is the vertical slice: probe, build a timeline, plan every
//! frame, decode, composite, encode. The `api` command is the ClipCut API's
//! first transport: JSON-RPC requests in, responses and events out, one per
//! line, so a script in any language edits and exports a project; `serve`
//! is the same API on a socket, for callers that are other processes.
//! `preview` draws one effect's card the way the window draws the
//! catalogue's: a still through the package's own shader on the GPU. `check` is what an author runs on
//! an effect package before sharing it: the same load the window does, its
//! fixtures, and its probes on the GPU, with every fault named. `mix`
//! mixes a voiceover, music and placed sound effects into one audio file;
//! `render` on a project folder exports it headlessly, no window opened.
//! The `clipcut` window binary runs this same code for `mix` and `render`,
//! so a script names the app it already has.

mod mix;

use std::error::Error;
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::{Parser, Subcommand};
use clipcut_api::rpc::{Call, Message};
use clipcut_core::time::{FrameRate, Rational};
use clipcut_core::timeline::{Clip, MediaRef, Timeline, Track, TrackKind};
use clipcut_media::{EncodeOptions, Encoder, FrameSink, ReaderPool};
use clipcut_render::{Compositor, WgpuCompositor, plan_frame};

#[derive(Parser)]
#[command(name = "clipcut-cli", version, about = "ClipCut engine command line")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Report what is inside a media file.
    Probe {
        /// The file to inspect.
        path: PathBuf,
    },

    /// Render headlessly, no window: a project folder (or its
    /// `project.concat` / `concat.json`) exports through the same
    /// pipeline as the window's Export sheet; a video file is decoded,
    /// composited and re-encoded - the end-to-end slice.
    Render {
        /// A project folder, its `project.concat`, or a source video.
        input: PathBuf,
        /// Where to write the MP4. A project without one writes
        /// `<project folder>.mp4` beside the folder.
        output: Option<PathBuf>,
        /// The same, as a flag: `-o out.mp4`.
        #[arg(short, long = "output", conflicts_with = "output")]
        output_flag: Option<PathBuf>,
        /// Video only: how many frames to render.
        #[arg(long, default_value_t = 90)]
        frames: u64,
        /// Video only: fade up from black over this many frames. Zero
        /// disables the fade.
        #[arg(long, default_value_t = 15)]
        fade: u64,
        /// Project only: constant rate factor; lower is better and
        /// bigger. The Export sheet's 20 when absent.
        #[arg(long)]
        crf: Option<u8>,
        /// Project only: the encoder preset name, e.g. `veryfast`.
        #[arg(long)]
        preset: Option<String>,
        /// Project only: output width; the timeline's when absent.
        #[arg(long)]
        width: Option<u32>,
        /// Project only: output height; the timeline's when absent.
        #[arg(long)]
        height: Option<u32>,
    },

    /// Mix audio: a voiceover, background music under it, sound effects
    /// at timestamps, loudness-normalized. The mix is as long as the
    /// voiceover. Example: `clipcut mix voice.wav --bgm music.mp3
    /// --bgm-volume 0.12 --sfx whoosh.wav@7.47 -o mix.mp3`.
    Mix {
        /// The voiceover track; the mix takes its length.
        voice: PathBuf,
        /// Background music, padded or cut to the voiceover's length.
        #[arg(long)]
        bgm: Option<PathBuf>,
        /// Music volume, 0 to 1 and beyond; 0.12 sits under a voice.
        #[arg(long, default_value_t = 0.12)]
        bgm_volume: f64,
        /// Voiceover volume.
        #[arg(long, default_value_t = 1.0)]
        voice_volume: f64,
        /// A sound effect at a time, `file@seconds`. Repeatable.
        #[arg(long = "sfx", value_parser = mix::sfx)]
        sfx: Vec<mix::Sfx>,
        /// Sound-effect volume.
        #[arg(long, default_value_t = 1.0)]
        sfx_volume: f64,
        /// Where to write the mix; the extension picks the format
        /// (`.wav`, `.mp3`, `.m4a`).
        #[arg(short, long)]
        output: PathBuf,
        /// Loudness target in LUFS (EBU R128). -16 suits online video.
        #[arg(long, default_value_t = -16.0, conflicts_with = "no_normalize")]
        loudness: f64,
        /// Write the raw sum, without loudness normalization.
        #[arg(long)]
        no_normalize: bool,
    },

    /// Speak the ClipCut API: a JSON-RPC request per line on stdin, a
    /// response per line on stdout, with events from running jobs as they
    /// happen. A bare `{"method": ..., ...}` without the envelope works too.
    Api {
        /// One request to run instead of reading stdin.
        request: Option<String>,
    },

    /// Serve the ClipCut API on a socket until the process is stopped:
    /// JSON-RPC lines over TCP or a Unix socket. With no address given,
    /// JSON-RPC on 127.0.0.1:7420. Every
    /// connection presents a token first; with none given, one is minted
    /// and printed with the addresses.
    Serve {
        /// The TCP address for JSON-RPC lines, e.g. 127.0.0.1:7420.
        #[arg(long)]
        json: Option<SocketAddr>,
        /// A Unix socket path for JSON-RPC lines.
        #[arg(long)]
        socket: Option<PathBuf>,
        /// The token every connection presents first. Minted when not
        /// given, and printed either way.
        #[arg(long, env = "CLIPCUT_API_TOKEN")]
        token: Option<String>,
        /// A folder the API may write under: created projects, exports,
        /// preview files. Repeatable. Your home when none is given; `/`
        /// for anywhere.
        #[arg(long = "root", value_name = "DIR")]
        roots: Vec<PathBuf>,
    },

    /// Draw one effect's card - a still through the package's own shader
    /// on the GPU, at its defaults or its manifest's `[card]` settings,
    /// the way the window draws the catalogue's - and write it as a JPEG:
    /// `clipcut-cli preview still.jpg out.jpg --effect concat.vignette`.
    Preview {
        /// A still, or the first frame of a video.
        input: PathBuf,
        /// Where to write the JPEG.
        output: PathBuf,
        /// The package's catalogue id or alias, e.g. `concat.vignette`.
        #[arg(long)]
        effect: String,
        /// Card width in pixels; the picture is scaled before the effect
        /// runs, so pixel-sized effects look as they will on the card.
        #[arg(long, default_value_t = clipcut_host::cards::WIDTH)]
        width: u32,
        /// Card height in pixels.
        #[arg(long, default_value_t = clipcut_host::cards::HEIGHT)]
        height: u32,
        /// For a transition: how far through the cut to draw, `0..=1`, in
        /// place of the card's own moment - to look at a cut frame by frame.
        #[arg(long)]
        progress: Option<f64>,
        /// For an effect: the seconds into its clip to draw, in place of the
        /// card's own moment - to look at a moving effect instant by instant.
        #[arg(long)]
        moment: Option<f64>,
        /// A knob set over the card's own, as `key=value`, e.g.
        /// `--set direction=2`: to look at each of a package's choices.
        /// Repeatable.
        #[arg(long = "set", value_parser = knob)]
        set: Vec<(String, f64)>,
    },

    /// Check effect packages before sharing them: load each folder the way
    /// the window does, hold its id against the built-ins, run its
    /// fixtures and its probes, and name every fault. `path` is one package folder - the
    /// one with `effect.toml` in it - or a folder of them, such as the
    /// app's own effects folder. Exits non-zero when any package fails.
    Check {
        /// A package folder, or a folder of package folders.
        path: PathBuf,
    },
}

/// Run the command line over `args` (without the program name) and
/// answer with the process exit code: 0 done, 1 failed, 2 misused.
/// Both binaries come through here: `clipcut-cli` with everything, the
/// `clipcut` window with `mix` and `render`.
pub fn run(args: Vec<OsString>) -> i32 {
    match run_inner(args) {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("clipcut: {error}");
            1
        }
    }
}

fn run_inner(args: Vec<OsString>) -> Result<(), Box<dyn Error>> {
    // A crash names the module it happened in on standard error, as the
    // window's does; see clipcut-host's crash.rs.
    clipcut_host::crash::catch();
    // The engine's log on standard error, as the MCP server's: standard
    // output stays the commands' answers, and a script's run says what the
    // engine did - an export resumed, an encoder refused - where it used to
    // say nothing. No file, so scripted runs never push the window's own
    // logs out of the folder.
    let _ = clipcut_host::logs::open_console(None);
    // An export of its own API's, in a process of its own: started as
    // `clipcut-cli --worker export` by the `api` and `serve` commands below,
    // so a crash in the render is an `export.failed` for their caller and
    // not their process gone (#762).
    let mut args = args.into_iter();
    let first = args.next();
    if first.as_deref() == Some(std::ffi::OsStr::new(clipcut_worker::FLAG)) {
        let job = args
            .next()
            .map(|job| job.to_string_lossy().into_owned())
            .unwrap_or_default();
        let table = [clipcut_worker::entry::<clipcut_host::export_apart::Export>()];
        let status = clipcut_worker::serve(&table, &job);
        // Its last lines, out to its caller before the process goes: the
        // console writes them from a thread of its own.
        log::logger().flush();
        std::process::exit(status);
    }
    // clap reads CLIPCUT_API_TOKEN itself; adopt the old CONCAT_ spelling
    // first so setups from before the rename keep working.
    clipcut_log::env::adopt_legacy("CLIPCUT_API_TOKEN");
    let argv: Vec<OsString> = std::iter::once(OsString::from("clipcut"))
        .chain(first)
        .chain(args)
        .collect();
    let command = match Cli::try_parse_from(argv) {
        Ok(cli) => cli.command,
        // Help and version are answers, printed whole; misuse is exit 2
        // with clap's own words, which name the fix.
        Err(error) => {
            let _ = error.print();
            std::process::exit(error.exit_code());
        }
    };
    if matches!(
        command,
        Command::Api { .. } | Command::Serve { .. } | Command::Render { .. }
    ) && let Ok(program) = std::env::current_exe()
    {
        clipcut_host::export_apart::serve_from(program);
    }
    // The imported effects and looks, for the commands that draw an edit
    // through the API: without them an edit that uses one exported without
    // it. Without the window's shader trial, which needs its device.
    if matches!(
        command,
        Command::Api { .. } | Command::Serve { .. } | Command::Render { .. }
    ) && let Ok(dirs) = clipcut_host::AppDirs::locate()
    {
        for error in clipcut_effects::Catalogue::install(&dirs.effects()) {
            log::warn!("effects: an imported package was not loaded: {error}");
        }
    }
    let ran = match command {
        Command::Probe { path } => probe(&path),
        Command::Render {
            input,
            output,
            output_flag,
            frames,
            fade,
            crf,
            preset,
            width,
            height,
        } => render_any(
            &input,
            output.as_deref().or(output_flag.as_deref()),
            frames,
            fade,
            ProjectRender {
                crf,
                preset,
                width,
                height,
            },
        ),
        Command::Mix {
            voice,
            bgm,
            bgm_volume,
            voice_volume,
            sfx,
            sfx_volume,
            output,
            loudness,
            no_normalize,
        } => mix::run(&mix::Mix {
            voice,
            voice_volume,
            bgm,
            bgm_volume,
            sfx,
            sfx_volume,
            output,
            loudness: (!no_normalize).then_some(loudness),
        }),
        Command::Api { request } => api(request),
        Command::Serve {
            json,
            socket,
            token,
            roots,
        } => serve(json, socket, token, roots),
        Command::Preview {
            input,
            output,
            effect,
            width,
            height,
            progress,
            moment,
            set,
        } => preview(
            &input,
            &output,
            &effect,
            (width, height),
            progress,
            moment,
            &set,
        ),
        Command::Check { path } => check(&path),
    };
    log::logger().flush();
    ran
}

/// The stdin transport. Every line in is one call; every line out is one
/// JSON object, a response or an event, written whole under stdout's lock
/// and flushed, so a caller reading a pipe sees progress as it happens and
/// never half a line. A line that is not a call gets an error response and
/// the loop goes on. At the end of input the jobs still running - an export
/// begun on the last line - are waited for, so their events are written
/// before the process exits.
fn api(single: Option<String>) -> Result<(), Box<dyn Error>> {
    let mut api = clipcut_api::Api::new(Arc::new(|event| emit(&Message::Event(event))))?;
    let mut serve = |line: &str| {
        let (id, response) = match Call::parse(line) {
            Ok(call) => (call.id, api.dispatch(call.request)),
            Err((id, error)) => (id, clipcut_api::Response::Error(error)),
        };
        emit(&Message::Reply { id, response });
    };
    match single {
        Some(line) => serve(&line),
        None => {
            for line in std::io::stdin().lock().lines() {
                let line = line?;
                if line.trim().is_empty() {
                    continue;
                }
                serve(&line);
            }
        }
    }
    api.finish();
    Ok(())
}

/// One line to stdout. A line that cannot be written is a caller that
/// went away, and the loop learns that from stdin's end.
fn emit(message: &Message) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{}", message.to_json());
    let _ = out.flush();
}

/// The socket transports, until the process is stopped. Where they listen
/// is printed, one line each, and then the token they take, so a script
/// that started this knows where to connect and what to present.
fn serve(
    json: Option<SocketAddr>,
    socket: Option<PathBuf>,
    token: Option<String>,
    roots: Vec<PathBuf>,
) -> Result<(), Box<dyn Error>> {
    let nothing_asked = json.is_none() && socket.is_none();
    let config = clipcut_server::Config {
        json: json.or_else(|| nothing_asked.then(|| DEFAULT_JSON.parse().expect("an address"))),
        socket,
        token,
        roots,
        // The listing is the window's: a server in a terminal prints its
        // address and token for whoever started it.
        discovery: None,
    };
    let server = clipcut_server::Server::start(config, clipcut_api::Api::new)?;
    if let Some(address) = server.json_addr() {
        println!(
            "ClipCut API {}: JSON-RPC on {address}",
            clipcut_api::API_VERSION
        );
    }
    if let Some(path) = server.socket_path() {
        println!(
            "ClipCut API {}: JSON-RPC on {}",
            clipcut_api::API_VERSION,
            path.display()
        );
    }
    println!(
        "ClipCut API {}: token {}",
        clipcut_api::API_VERSION,
        server.token()
    );
    let roots = server.roots();
    println!(
        "ClipCut API {}: writes under {}",
        clipcut_api::API_VERSION,
        if roots.is_empty() {
            "anywhere".to_owned()
        } else {
            roots
                .iter()
                .map(|root| root.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        }
    );
    loop {
        std::thread::park();
    }
}

/// Where `serve` listens when not told: loopback, on a port nothing else
/// is known to use.
const DEFAULT_JSON: &str = "127.0.0.1:7420";

/// `effect`'s card drawn from `input`, scaled to `width` by `height`, as
/// a JPEG at `output`.
fn preview(
    input: &Path,
    output: &Path,
    effect: &str,
    (width, height): (u32, u32),
    progress: Option<f64>,
    moment: Option<f64>,
    set: &[(String, f64)],
) -> Result<(), Box<dyn Error>> {
    let catalogue = clipcut_effects::Catalogue::builtin();
    let mut package = catalogue
        .get(effect)
        .ok_or_else(|| format!("no package answers to {effect}"))?
        .clone();
    let mut card = package.manifest.card.clone().unwrap_or_default();
    if let Some(progress) = progress {
        if package.transition().is_none() {
            return Err(
                format!("{effect} is not a transition; --progress is a point in a cut").into(),
            );
        }
        card.progress = Some(progress.clamp(0.0, 1.0));
    }
    if let Some(moment) = moment {
        if package.transition().is_some() {
            return Err(format!("{effect} is a transition; give --progress, not --moment").into());
        }
        card.moment = Some(moment.max(0.0));
    }
    for (key, value) in set {
        if package.manifest.owner(key).is_none() {
            return Err(format!("{effect} has no knob {key}").into());
        }
        card.params.insert(key.clone(), *value);
    }
    package.manifest.card = Some(card);
    let card = clipcut_host::cards::Card::of(catalogue, &package, Path::new(""))
        .ok_or_else(|| format!("{effect} draws no picture to make a card of"))?;
    let compositor =
        WgpuCompositor::new().ok_or("no GPU or software renderer is available to draw with")?;
    let mut painter = clipcut_host::cards::Painter::new(compositor, input, width, height)?;
    painter.draw_to(&card, output)?;
    println!("{} -> {}", package.id(), output.display());
    Ok(())
}

/// A `--set` argument, `key=value`.
fn knob(text: &str) -> Result<(String, f64), String> {
    let (key, value) = text
        .split_once('=')
        .ok_or_else(|| format!("{text}: a knob is set as key=value"))?;
    let value = value
        .trim()
        .parse::<f64>()
        .map_err(|error| format!("{text}: {error}"))?;
    Ok((key.trim().to_owned(), value))
}

/// Every package at `path` through the loader and its fixtures, one line
/// per package and one per fault. The built-ins are what the ids are held
/// against: a user package cannot take a name the window already knows.
fn check(path: &Path) -> Result<(), Box<dyn Error>> {
    let folders = if path.join("effect.toml").is_file() {
        vec![path.to_path_buf()]
    } else {
        let folders = clipcut_effects::package_folders(path)?;
        if folders.is_empty() {
            return Err(format!(
                "{}: no package here - a package is a folder with an effect.toml in it",
                path.display()
            )
            .into());
        }
        folders
    };
    let taken = clipcut_effects::Catalogue::builtin();
    let mut failed = 0;
    let mut gpu = None;
    for folder in &folders {
        let mut problems = clipcut_effects::Package::check_folder(folder, taken);
        if problems.is_empty() {
            problems = check_probes(folder, &mut gpu);
        }
        if problems.is_empty() {
            println!("ok    {}", folder.display());
        } else {
            failed += 1;
            println!("FAIL  {}", folder.display());
            for problem in problems {
                for line in problem.lines() {
                    println!("      {line}");
                }
            }
        }
    }
    if failed > 0 {
        return Err(format!("{failed} of {} package(s) failed", folders.len()).into());
    }
    println!("{} package(s) checked", folders.len());
    Ok(())
}

/// The probes of the package in `folder`, each run on the GPU, one line
/// per probe that does not hold. The compositor is made on the first
/// package that has any, and a machine that cannot make one says so as a
/// fault: a probe that did not run has not passed.
fn check_probes(folder: &Path, gpu: &mut Option<WgpuCompositor>) -> Vec<String> {
    // A folder that does not load was reported by `check_folder`.
    let Ok(package) = clipcut_effects::Package::from_folder(folder) else {
        return Vec::new();
    };
    if package.probes.is_empty() {
        return Vec::new();
    }
    if gpu.is_none() {
        *gpu = WgpuCompositor::new();
    }
    let Some(gpu) = gpu.as_mut() else {
        return vec![format!(
            "{}: no GPU or software renderer is available to run its probes on",
            package.id()
        )];
    };
    let mut problems = Vec::new();
    for (n, probe) in package.probes.iter().enumerate() {
        let label = probe.label(n);
        let got = match (package.probe_pass(probe), package.probe_transition(probe)) {
            (Some(pass), _) => gpu.probe(&[pass], probe.input, 8, 0.0),
            (None, Some(cut)) => {
                gpu.probe_transition(&cut, probe.input, probe.to.unwrap_or_default(), 8, 0.0)
            }
            (None, None) => continue,
        };
        match got {
            Some(got) => {
                if let Err(error) = probe.check(got) {
                    problems.push(format!("{}: {label}\n  {error}", package.id()));
                }
            }
            None => problems.push(format!("{}: {label}: the GPU did not answer", package.id())),
        }
    }
    problems
}

fn probe(path: &PathBuf) -> Result<(), Box<dyn Error>> {
    let info = clipcut_media::probe(path)?;

    println!("{}", info.path.display());
    match info.duration {
        Some(duration) => println!("  duration  {:.3}s ({duration})", duration.as_f64()),
        None => println!("  duration  unknown"),
    }

    match &info.video {
        Some(video) => println!(
            "  video     #{} {} {}x{} @ {} ({})",
            video.index,
            video.codec,
            video.width,
            video.height,
            video.frame_rate,
            video.frame_rate.fps()
        ),
        None => println!("  video     none"),
    }

    // Every audio stream, the default first: a recording with its tracks
    // apart lists them all, and a clip may play any one.
    if info.audio_streams.is_empty() {
        println!("  audio     none");
    }
    for audio in &info.audio_streams {
        let name = match (audio.title.is_empty(), audio.language.is_empty()) {
            (true, true) => String::new(),
            (false, true) => format!(" \"{}\"", audio.title),
            (true, false) => format!(" [{}]", audio.language),
            (false, false) => format!(" \"{}\" [{}]", audio.title, audio.language),
        };
        println!(
            "  audio     #{} {} {} Hz, {} channels{name}",
            audio.index, audio.codec, audio.sample_rate, audio.channels
        );
    }

    Ok(())
}

/// The project half of `render`'s options.
struct ProjectRender {
    crf: Option<u8>,
    preset: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
}

/// `render` on whatever it was given: a project exports headlessly, a
/// video file is the slice below. A project is a folder holding
/// `concat.json`, or that file - or Auto Clip's `project.concat` -
/// named directly.
fn render_any(
    input: &Path,
    output: Option<&Path>,
    frames: u64,
    fade: u64,
    project: ProjectRender,
) -> Result<(), Box<dyn Error>> {
    match project_folder(input) {
        Some(folder) => render_project(&folder, output, &project),
        None => {
            let output = output.ok_or_else(|| {
                format!("{}: a video render needs its output file", input.display())
            })?;
            render(&input.to_path_buf(), &output.to_path_buf(), frames, fade)
        }
    }
}

/// The project folder `input` names, if it names one.
fn project_folder(input: &Path) -> Option<PathBuf> {
    if input.is_dir() {
        return input
            .join("concat.json")
            .is_file()
            .then(|| input.to_path_buf());
    }
    let name = input.file_name()?.to_str()?;
    if matches!(name, "concat.json" | "project.concat") {
        return input.parent().map(Path::to_path_buf);
    }
    None
}

/// Export a project to MP4 with no window: the API's own open and
/// export, waited for, progress on standard error so standard output
/// stays the one line a script reads. Failure is the export's own
/// reason, and a non-zero exit through `run`.
fn render_project(
    folder: &Path,
    output: Option<&Path>,
    options: &ProjectRender,
) -> Result<(), Box<dyn Error>> {
    let output = match output {
        Some(output) => output.to_path_buf(),
        None => folder.with_extension("mp4"),
    };
    let output = absolute(&output)?;
    let folder = absolute(folder)?;
    let path = folder.to_string_lossy().into_owned();

    // The export reports through events from its own thread; the last
    // word - done or failed - is kept for the exit.
    let outcome = Arc::new(std::sync::Mutex::new(None::<Result<String, String>>));
    let sink = {
        let outcome = Arc::clone(&outcome);
        Arc::new(move |event: clipcut_api::Event| match event {
            clipcut_api::Event::ExportProgress {
                frame,
                total,
                stage,
                ..
            } => {
                if total > 0 {
                    eprint!("\r{stage}: {frame}/{total} frames");
                    let _ = std::io::stderr().flush();
                }
            }
            clipcut_api::Event::ExportDone { output, .. } => {
                *outcome.lock().expect("the outcome lock") = Some(Ok(output));
            }
            clipcut_api::Event::ExportFailed { error, .. } => {
                *outcome.lock().expect("the outcome lock") = Some(Err(error.to_string()));
            }
            _ => {}
        })
    };
    let mut api = clipcut_api::Api::new(sink)?;
    api.open(&path)?;
    let spec = clipcut_api::ExportSpec {
        output: output.to_string_lossy().into_owned(),
        crf: options.crf,
        preset: options.preset.clone(),
        width: options.width,
        height: options.height,
        rate_num: None,
        rate_den: None,
        codec: None,
        ten_bit: None,
        hdr: None,
        color_range: None,
    };
    api.export(&path, &spec)?;
    api.finish();
    eprintln!();
    match outcome.lock().expect("the outcome lock").take() {
        Some(Ok(written)) => {
            println!("wrote {written}");
            Ok(())
        }
        Some(Err(reason)) => Err(format!("export failed: {reason}").into()),
        None => Err("export ended without reporting".into()),
    }
}

/// `path` made absolute against the working folder, for the API, which
/// names projects and outputs absolutely.
fn absolute(path: &Path) -> Result<PathBuf, Box<dyn Error>> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    Ok(std::env::current_dir()?.join(path))
}

/// The vertical slice.
///
/// Frames come from the reader pool by (media, source time), which is what
/// makes this loop correct for *any* plan - overlapping clips, gaps, jumps -
/// not just one clip played start to finish. The shortcut this function
/// carried for its whole early life is gone; the pool it was waiting for
/// exists (`clipcut_media::pool`).
fn render(input: &PathBuf, output: &PathBuf, frames: u64, fade: u64) -> Result<(), Box<dyn Error>> {
    let info = clipcut_media::probe(input)?;
    let video = info.require_video()?;
    let (width, height) = (video.width, video.height);
    let rate = video.frame_rate;

    let timeline = single_clip_timeline(input, width, height, rate, frames);

    let pool = ReaderPool::with_defaults();
    let mut encoder = Encoder::create(output, width, height, rate, &EncodeOptions::default())?;
    // The GPU, or the software adapter where the machine has none.
    let mut compositor =
        WgpuCompositor::new().ok_or("no GPU or software renderer is available to draw with")?;

    println!("rendering {frames} frames at {width}x{height} {rate}");

    for index in 0..frames {
        let mut plan = plan_frame(&timeline, rate.time_of_frame(index as i64));
        // The plan says what is on screen; the pool fills in the pictures.
        // A gap in the timeline is a plan with no layers, and black.
        for layer in &mut plan.layers {
            let frame = pool.frame_at(
                &layer.media,
                layer.source_time,
                width,
                height,
                false,
                None,
                None,
                None,
                // Straight to the GPU compositor: deep for an HDR source.
                true,
            )?;
            layer.source = Some(frame);
            layer.opacity *= fade_in(index, fade);
        }
        let composed = compositor.render(&plan);

        encoder.write_frame(&composed)?;
    }

    encoder.finish()?;
    println!("wrote {} frames to {}", encoder.written(), output.display());
    Ok(())
}

fn single_clip_timeline(
    input: &PathBuf,
    width: u32,
    height: u32,
    rate: FrameRate,
    frames: u64,
) -> Timeline {
    let mut timeline = Timeline::new(width, height, rate);
    let track = timeline.add_track(Track::new("V1", TrackKind::Video));
    let duration = rate.time_of_frame(frames as i64);
    timeline
        .add_clip(
            track,
            Clip::new(MediaRef::new(input), Rational::ZERO, duration),
        )
        .expect("the track was just added");
    timeline
}

/// Ramps from 0.0 to 1.0 over the first `fade` frames.
fn fade_in(index: u64, fade: u64) -> f32 {
    if fade == 0 || index >= fade {
        1.0
    } else {
        index as f32 / fade as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_fade_ramps_then_holds() {
        assert_eq!(fade_in(0, 10), 0.0);
        assert_eq!(fade_in(5, 10), 0.5);
        assert_eq!(fade_in(10, 10), 1.0);
        assert_eq!(fade_in(99, 10), 1.0);
    }

    #[test]
    fn a_zero_length_fade_is_fully_opaque_immediately() {
        assert_eq!(fade_in(0, 0), 1.0);
    }

    #[test]
    fn the_timeline_covers_exactly_the_requested_frames() {
        let timeline =
            single_clip_timeline(&PathBuf::from("a.mp4"), 1920, 1080, FrameRate::NTSC_30, 90);
        assert_eq!(timeline.frame_count(), 90);
        assert_eq!(timeline.clip_count(), 1);
    }
}
