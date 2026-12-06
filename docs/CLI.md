# ClipCut from the command line

The app binary is also a command line tool. Two commands work without
opening the window, so a script can mix audio and render projects:

```sh
clipcut mix voice.wav --bgm music.mp3 --bgm-volume 0.12 \
    --sfx whoosh.wav@7.47 --sfx whoosh.wav@40.45 -o mix.mp3

clipcut render path/to/project -o out.mp4
```

`clipcut mix --help` and `clipcut render --help` list every option.
Exit codes: `0` done, `1` failed (the reason on standard error), `2`
misused.

## `clipcut mix`

Mixes a voiceover, background music under it, and sound effects placed
at timestamps, then loudness-normalizes the result (EBU R128,
-16 LUFS by default; `--loudness` changes the target,
`--no-normalize` skips it). The mix is as long as the voiceover: music
is padded or cut to fit.

| Option | Meaning |
| --- | --- |
| `--bgm <file>` | Background music |
| `--bgm-volume <n>` | Music volume (default `0.12`) |
| `--voice-volume <n>` | Voiceover volume (default `1`) |
| `--sfx <file@seconds>` | A sound effect at a time; repeatable |
| `--sfx-volume <n>` | Sound-effect volume (default `1`) |
| `-o, --output <file>` | Output file; the extension picks the format (`.wav`, `.mp3`, `.m4a`) |

Mixing runs through ffmpeg, the external tool ClipCut already uses.
Set `CLIPCUT_FFMPEG` to a specific ffmpeg binary when the one on
`PATH` is not the one to use.

## `clipcut render`

Renders a project headlessly through the same export pipeline as the
window's Export sheet. The project is its folder, or the
`project.concat` / `concat.json` inside it:

```sh
clipcut render path/to/project            # writes path/to/project.mp4
clipcut render path/to/project -o out.mp4 --crf 18 --preset veryfast
```

`--crf`, `--preset`, `--width` and `--height` match the Export sheet;
absent, the timeline's own size and the sheet's defaults are used.
Progress goes to standard error; the written file's path is the one
line on standard output.
