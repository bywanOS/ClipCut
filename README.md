# ClipCut

### The free, open-source, cross-platform video editor.

Forked from [jub0t/Concat](https://github.com/jub0t/concat) — renamed to ClipCut by [bywanOS](https://github.com/bywanOS).

ClipCut is a free, open-source video editor for macOS, Windows, Linux and Android. It covers what most edits need: auto-captions, voice isolation, text-to-speech, background removal, animations and keyframes, effects and titles, multi-track cutting, 4K export. With none of the catches: no watermark, no account, no subscription, no upload.

Everything runs on your machine. Install it, drop in footage, cut. The AI models for captions, voices and cutout download once from Settings and work offline after that. Your footage never leaves your disk.

**Good for:** TikTok, Reels and Shorts, YouTube videos, tutorials and screen recordings, podcast clips, memes.

**Also for machines:** a built-in MCP server for AI agents (`clipcut --mcp`) and a JSON-RPC API for scripts, so they can cut video with it too.

## ClipCut additions

- **Auto Clip (clipcut-clip):** paste a YouTube URL, ClipCut downloads the segment with yt-dlp, transcribes it with Whisper, and reframes it to 9:16 with Smart POV face tracking (YuNet). The result opens as an editable ClipCut project, not just a finished MP4. See `src/crates/clipcut-clip/` and `config/models.toml`.

## Highlights

- 🚫 **No watermarks. No account. No paywall.** Ever.
- 🔒 **100% local.** Nothing uploads, the AI included. Works offline.
- 💬 **Auto-captions.** In the language you speak, made on your machine, styled and on the timeline.
- 🎤 **Voice isolation.** Pull a voice out of its music or its noise.
- 🗣️ **Text-to-speech + voice cloning.** A free local voice, or any voice from a few seconds of a recording.
- 🧍 **Background removal, chroma key and masks.**
- 🎞️ **Keyframes.** Position, scale, size, rotation, opacity, volume, effect parameters.
- 📤 **Export.** H.264, HEVC, AV1. Up to 4K 60, 10-bit colour.
- 🤖 **Scriptable.** MCP server built in, and a JSON-RPC API for scripts.
- 🖥️ **macOS, Windows, Linux, Android.**

## Build from source

You need Rust 1.93 or newer, the FFmpeg 7+ development libraries, cmake and a C++ compiler.

- **Windows:** from FFmpeg's Windows downloads, take BtbN's `win64-gpl-shared` build, unpack it and point `FFMPEG_DIR` at it
- **macOS:** `brew install ffmpeg`
- **Linux:** use your distro's FFmpeg if it is version 7 or newer

Then:

```
cd src
cargo run -p clipcut          # the editor window
```

Other useful commands:

```
cargo build --profile app -p clipcut   # the shipping binary
cargo test                             # run the test suite
```

Full details live in `CONTRIBUTING.md`.

## Licence

ClipCut is free software under [AGPL-3.0-or-later](LICENSE) — same licence as upstream Concat. A commercial licence for closed-source use is available from upstream; see `LICENSING.md`.

Upstream: Concat by jub0t, https://github.com/jub0t/concat
