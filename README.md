<div align="center">

# Synmux

**Converts and remuxes video into MKV or MP4 by driving proven command-line encoders.**

![Platform](https://img.shields.io/badge/platform-Windows-0078d4)

</div>

<p align="center">
  <img src="docs/assets/hero.png" alt="Synmux window with two test clips">
</p>

<sub>The window with two synthetic test clips: the first is selected, the target is x265 10-bit and the audio is Opus.</sub>

Synmux is a small desktop app, written in Rust with GPUI, for people who want to convert one file or a whole batch without writing command lines. It does not encode anything itself: it runs FFmpeg, MKVToolNix, x264, x265, SVT-AV1, NVEncC, qaac and the Opus tools, and checks the result.

> [!IMPORTANT]
> Synmux does not include the encoders or muxers. You bring them; see [Tools layout](#tools-layout). Only FFmpeg, mkvmerge and mkvextract are required.

## Highlights

- **One file or a batch.** Add sources to a list, set the options once and apply them to all.
- **Convert or Extract.** Encode and mux into one file, or write each kept track to its own file, with chapters XML and attachments.
- **Safe output.** Never overwrites: a taken name becomes `name (2).mkv`. Work happens in a temporary folder that is always removed.
- **Checked results.** The output is verified after muxing (tracks present, frame count), so a damaged source is not reported as done.
- **HDR10 kept.** Mastering and light-level metadata go to x265, SVT-AV1 and NVENC. Dolby Vision profile 5 is refused, since re-encoding it gives wrong colours.

## Status

Windows is the tested platform. The Linux code paths exist but have never been built (see [Limitations](#limitations)).

| Case | Result |
| --- | --- |
| NVENC AV1, 1500-frame 1080p test pattern, RTX 4060, 24 threads | ~400 fps end to end (decode alone ~2390 fps); measured at 36a5baa with the older, lighter settings, not re-measured with the average cap |
| A/V onset of a test beep, Opus and AAC, MKV and MP4, audio starting 0.5 s late | within 0.1 ms of the source (measured at 36a5baa) |
| Tests passing | lib 59, bin 41; pipeline 56 passed (plus `nvenc_auto_quality_is_capped`, run by hand: NVENC, synthetic clip) |

Method: the NVENC job is the ignored `nvenc_throughput_over_the_pipe` test in `tests/pipeline.rs`, two interleaved runs; the onset cases are the `late_audio_*` tests, using generated clips with a 1 kHz beep.

Content profiles, automatic quality and chunked encoding have not yet been validated on real video; no speed, size or quality gain is claimed for them.

## Installation

Building needs PowerShell 7 and a prepared toolchain folder, named by `SYNMUX_TOOLCHAIN`. That folder holds a Rust GNU toolchain (`rust/rustup/toolchains/stable-x86_64-pc-windows-gnu`), LLVM tools (`mingw64/bin`: `lld-link`, `clang-cl`, `llvm-lib`), the MSVC CRT and SDK from xwin (`xwin/`) and `fxc.exe` (`bin/`).

```pwsh
$env:SYNMUX_TOOLCHAIN = 'C:\path\to\toolchain'
./build.ps1                       # release build, offline, into build/cargo
# the exe is copied to build/app/synmux.exe
```

### Tools layout

Synmux looks for the tools in the first of these: `$SYNMUX_TOOLS`, a `tools` folder next to the exe, or `runtime/tools` in any parent folder of the exe.

```text
tools/
├── ffmpeg/ffmpeg.exe
├── mkvtools/mkvmerge.exe, mkvextract.exe
├── Video/x264/x264.exe
├── Video/x265/x265.exe
├── Video/Av1/SvtAv1EncApp.exe
├── Video/NVEncC/NVEncC64.exe
├── Audio/qaac/qaac64.exe
└── Audio/opus/opusenc.exe
```

An encoder that is missing only disables its own choice. ffprobe is not needed.

## Usage

Start the app with `build/app/synmux.exe`, add sources, choose the options, and start the batch. Cancel stops every child process.

| Option | Default | Description |
| --- | --- | --- |
| Mode | Convert | Convert encodes and muxes (Copy and Copy only remuxes); Extract writes each kept track to its own file |
| Video | Copy | Copy, H.264 (x264), HEVC (x265), AV1 (SVT-AV1), AV1 (NVENC, NVIDIA GPU) |
| Quality | per encoder | Lower is better; the start values are 15 (x264), 13 (x265), 18 (SVT-AV1), 24 (NVENC), used when Auto quality is off or not possible |
| Content | Anime | Anime, Film or Grain: sets the encoder profile and the range the automatic quality searches |
| Auto quality | on | Short samples are encoded and compared with the source by VMAF to choose the number. For NVENC AV1 the samples are also checked for banding (CAMBI), and the whole track is then encoded once with an average bitrate cap: 3900 kb/s at 1080p, scaled with the picture size and never above the source video's own average. The cap also applies when the search is skipped (HDR, short file); with Auto quality off, or a rate set in the extra arguments, there is no cap. Its peak bitrate is capped at 40 Mb/s up to 1920x1200 and 60 Mb/s above; `--max-bitrate` in the extra arguments overrides the peak, not the average cap (which stays below it). A note is shown when the new video is at least 85% of the source's size. Skipped for HDR, unknown length, files under 10 s, or extra arguments that set the rate (a note says why) |
| 10-bit | on for x265, SVT-AV1, NVENC | Encode at 10 bits |
| Audio | Copy | Copy, Opus (opusenc), AAC (qaac); a source already in the target codec is copied |
| Bitrate | 160 kb/s | Stereo rate, 96 to 320 kb/s, scaled by channel count. In the Tracks list each audio track can have its own format and bitrate (default: as set here); Apply to all copies them to the matching tracks of the other sources, not to external files |
| Container | MKV | MKV or MP4 |

Each source can pick its tracks, chapters and attachments. External audio and subtitle files whose names match the source are attached automatically, with the language taken from the file name.

The settings are kept in `%APPDATA%\Synmux\settings.txt` (else `$XDG_CONFIG_HOME/synmux` or `~/.config/synmux`). `SYNMUX_SETTINGS` names another file, and `SYNMUX_SCHEME=light` or `dark` forces the theme.

## How it works

1. **Probe:** the source is read with mkvmerge -J and FFmpeg, for tracks, chapters, attachments and HDR side data.
2. **Plan:** each track is copied or encoded, and the job is written to a temporary folder next to the output.
3. **Encode:** the encoders run as child processes inside a Windows Job Object, so cancel or a crash ends them all. x264, x265 and SVT-AV1 encode longer tracks in parallel chunks (not NVENC, which is always encoded whole and, with Auto quality on, takes its samples first and then encodes the whole track once with the average cap); each chunk's pictures are checked against a scan of the source, and if they do not match, the track is encoded whole and a note says why.
4. **Mux:** mkvmerge assembles the result; tracks it cannot read go through FFmpeg first.
5. **Verify:** the output is checked for its tracks and frame count before it is moved to its final name.

## Security and data

- Nothing is sent over the network by the app: its dependencies have no HTTP client, and every encoder runs locally.
- Tools are never bundled: the user supplies them, and the app runs only the files it finds in the lookup order above.
- `build/` (build output) and `runtime/` (your tools) are git-ignored and are never committed.

## Development

```pwsh
./build.ps1 check                       # cargo check
./build.ps1 test                        # all tests (lib, bin, pipeline)
./build.ps1 test --test pipeline        # the pipeline tests, with the real tools
```

| Path | Contents |
| --- | --- |
| `src/model.rs`, `probe.rs`, `encode.rs`, `run.rs`, `files.rs`, `tools.rs` | Engine (library): options, probing, encoder arguments, the job runner, file naming, tool lookup |
| `src/main.rs`, `window.rs`, `window/`, `widgets/`, `editor.rs`, `queue.rs`, `theme.rs`, `settings.rs` | Window: the GPUI front end, lists, widgets, themes, settings file |
| `tests/pipeline.rs` | End-to-end tests with the real tools on generated clips |

## Limitations

- Linux is untested: the code is there, but it has never been built or run.
- Extracting only chapters or attachments from a non-Matroska source is not supported.
- Picture subtitles (PGS, VobSub, DVB) and attachments are dropped for MP4.
- There is no detailed media info view (the equivalent of ffprobe output).

## Acknowledgements

- [GPUI](https://www.gpui.rs) for the UI framework
- [FFmpeg](https://ffmpeg.org) for decoding and FFmpeg-based muxing
- [MKVToolNix](https://mkvtoolnix.download) for mkvmerge and mkvextract
- [x264](https://www.videolan.org/developers/x264.html) and [x265](https://www.x265.org) for H.264 and HEVC
- [SVT-AV1](https://gitlab.com/AOMediaCodec/SVT-AV1) for AV1
- [NVEncC](https://github.com/rigaya/NVEnc) for NVENC AV1
- [qaac](https://github.com/nu774/qaac) for AAC
- [Opus tools](https://opus-codec.org) for Opus
