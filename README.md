<div align="center">

# Synmux

**Converts and remuxes video into MKV or MP4 by driving proven command-line encoders.**

![Platform](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS%20(experimental)-0078d4)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

</div>

<p align="center">
  <img src="docs/assets/hero.png" alt="Synmux window with two test clips">
</p>

<sub>The window on Linux (GNOME) with two synthetic test clips: the first is selected, the video goes to AV1 with SVT-AV1 and Auto quality, the audio to Opus.</sub>

Synmux is a small desktop app, written in Rust with GPUI, for people who want to convert one file or a whole batch without writing command lines. It does not encode anything itself: it runs FFmpeg, MKVToolNix, x264, x265, SVT-AV1, NVEncC, VCEEncC, QSVEncC, qaac, the Opus tools, dovi_tool and hdr10plus_tool, and checks the result.

> [!IMPORTANT]
> Synmux does not include the encoders or muxers. Settings (the gear) installs FFmpeg, MKVToolNix, x264, x265, SVT-AV1, opusenc, qaac, dovi_tool and hdr10plus_tool, and for NVIDIA, AMD or Intel graphics NVEncC, VCEEncC or QSVEncC; qaac also needs [Apple's files for AAC](#apples-files-for-aac). **Install tools** gets all of these but qaac. Only FFmpeg, mkvmerge and mkvextract are required.

## Contents

- [Highlights](#highlights)
- [Status](#status)
- [Installation](#installation)
- [Usage](#usage)
- [How it works](#how-it-works)
- [Security and data](#security-and-data)
- [Development](#development)
- [Limitations](#limitations)
- [Acknowledgements](#acknowledgements)
- [License](#license)

## Highlights

- **One file or a batch.** Set the options once and apply them to all, save them as a named profile, give a source its own, or [watch a folder](docs/GUIDE.md#watch-folder) and convert the videos that appear in it.
- **Convert, extract or join.** Encode and mux into one file, write each kept track to its own file, or put matching parts into one MKV [without re-encoding](docs/GUIDE.md#joining-files).
- **Hardware encoding.** H.264, HEVC and AV1 on NVIDIA, AMD and Intel graphics, and H.264 and HEVC on Apple silicon, listed only when your computer has them. Of the AMD, Intel and Apple ones, only H.264 and HEVC on AMD have been tested on real hardware so far.
- **HDR kept.** HDR10 metadata goes to x265, SVT-AV1 and the HEVC and AV1 hardware encoders. HDR10+ and Dolby Vision of an HEVC source are kept in 10-bit HEVC or AV1, or dropped with a note saying why. Or turn HDR into SDR.
- **Video filters.** Deinterlace, crop, denoise, AI models, resize, deband and more, all off by default, or a VapourSynth script of your own. Subtitles can be [burned in](docs/GUIDE.md#burned-in-subtitles).
- **Trim and frame rate.** Keep only [a part of the video](docs/GUIDE.md#trim), convert to a fixed rate, or change the speed with sound, subtitles and chapters following it.
- **Checked results.** Tracks and frame count are verified after muxing, so a damaged source is not reported as done. Nothing is overwritten: a taken name becomes `name (2).mkv`.
- **Tools kept current.** FFmpeg, MKVToolNix and the encoders are updated from their sources, each new version tested before use. Your own files are never changed.
- **Command line.** `synmux-cli` runs the same conversions from a script or a scheduled task.

## Status

| Case | Result |
| --- | --- |
| NVENC AV1, 1500-frame 1080p test pattern, RTX 4060, 24 threads | ~400 fps end to end (decode alone ~2390 fps); measured at 36a5baa with the older, lighter settings, not re-measured with the average cap |
| A/V onset of a test beep, Opus and AAC, MKV and MP4, audio starting 0.5 s late | within 0.1 ms of the source (measured at 36a5baa) |
| Denoise (BM3D) at 1080p on an integrated AMD card (Ryzen 7 7730U, Linux) | 14.0 and 16.5 fps with Vulkan, 7.8 and 8.7 fps on the processor |

Method: the NVENC job is the ignored `nvenc_throughput_over_the_pipe` test in `crates/synmux-core/tests/pipeline/`, two interleaved runs; the onset cases are the `late_audio_*` tests, using generated clips with a 1 kHz beep; the denoise case is the filter alone on 24 pictures, two interleaved runs.

Content profiles, filter strengths, automatic quality and chunked encoding have not yet been validated on real video; no speed, size or quality gain is claimed for them.

## Installation

The portable build is a zip with one folder: extract it somewhere you can write to and open `synmux.exe`. It is made for an up-to-date 64-bit Windows 11; on Windows 10, which is not tested, the system `tar.exe` may be unable to unpack the tools. Then install the tools you want from Settings (the gear). There is no published download yet; `./build.ps1 package` makes the zip.

On Windows, building needs PowerShell 7 and a prepared toolchain folder, named by `SYNMUX_TOOLCHAIN`. That folder holds a Rust GNU toolchain (`rust/rustup/toolchains/stable-x86_64-pc-windows-gnu`), LLVM tools (`mingw64/bin`: `lld-link`, `clang-cl`, `llvm-lib`), the MSVC CRT and SDK from xwin (`xwin/`) and `fxc.exe` (`bin/`).

```pwsh
$env:SYNMUX_TOOLCHAIN = 'C:\path\to\toolchain'
./build.ps1                       # release build, offline, into build/cargo
# synmux.exe and synmux-cli.exe are copied to build/app
./build.ps1 package               # the same, plus the portable zip in build/package
```

On Linux (x64, glibc 2.35 or newer, as in Ubuntu 22.04) there is no release yet. It is built with Rust, a C compiler and the packages `libxkbcommon-dev` and `libxkbcommon-x11-dev`; the programs are `synmux` and `synmux-cli`, in `target/release`:

```sh
cargo build --release --locked
```

On macOS (Apple silicon, macOS 15 or newer) Synmux is experimental: it is built and tested only on GitHub's machines, not on a real Mac yet. `packaging/macos/build.sh` makes the app, which is not signed by an Apple account.

### Tools layout

Synmux looks for the tools in the first of these: `$SYNMUX_TOOLS`, a `tools` folder next to the exe, or `runtime/tools` in any parent folder of the exe. On Linux, a Synmux that is installed or in an AppImage uses `~/.local/share/synmux/tools` instead of the last. Tools installed from Settings go there too, beside your own files; the folder names are in the [guide](docs/GUIDE.md#tools-layout).

On macOS, Synmux also finds Homebrew's tools. Its FFmpeg should be `ffmpeg-full`: the plain `ffmpeg` lacks filters that previews, HDR to SDR and burned-in subtitles need.

An encoder that is missing only disables its own choice. ffprobe is not needed. AAC also needs [Apple's files](#apples-files-for-aac).

### Apple's files for AAC

qaac encodes with Apple's libraries. Synmux does not include or download them, since they are Apple's software.

1. In Settings (the gear), click **Install** on qaac, which is optional. On Linux it runs in Wine, and Synmux fetches a portable one with it (about 800 MB unpacked). It is not offered on macOS.
2. Click **Get iTunes** there, which downloads the installer from [apple.com](https://www.apple.com/itunes/download/win64) in the browser. The Microsoft Store version [does not work with qaac](https://github.com/nu774/qaac/wiki/Installation).
3. Click **Choose installer...** and pick the downloaded `iTunes64Setup.exe`. Synmux takes the files qaac needs out of it; iTunes is not installed, and the installer can be deleted afterwards. When the installer is in Downloads, **Use the one in Downloads** saves picking it.

To put them there by hand instead, **Open folder** opens `tools/qaac/QTfiles64`. It needs `ASL.dll`, `CoreAudioToolbox.dll`, `CoreFoundation.dll`, `icudt62.dll`, `libdispatch.dll`, `libicuin.dll`, `libicuuc.dll` and `objc.dll`, which an installed iTunes has in its folder (usually `C:\Program Files\iTunes`).

## Usage

Open Synmux (`build/app/synmux.exe` after a build on Windows), add sources, choose the options, and start the batch. Cancel stops every child process.

Scripts and scheduled tasks can run the same conversions with `synmux-cli`: [Command line](docs/GUIDE.md#command-line).

| Option | Default | Description |
| --- | --- | --- |
| Mode | Convert | Convert encodes and muxes (Copy and Copy only remuxes); Extract writes each kept track to its own file |
| Video | Copy | Copy, H.264 (x264), HEVC (x265), AV1 (SVT-AV1); and, when found, H.264, HEVC and AV1 on NVIDIA, AMD or Intel graphics, or H.264 and HEVC on Apple silicon |
| Quality | per encoder | Lower is better; used when Auto quality is off or not possible |
| Content | Anime | Anime, Film or Grain: the encoder's fine tuning and the range Auto quality searches |
| Auto quality | off | Encodes short samples and picks the number by VMAF. NVENC also gets an average bitrate cap (3900 kb/s at 1080p) |
| Audio | Copy | Copy, Opus (opusenc), AAC (qaac), FLAC; a source already in the target codec is copied unless its channels, volume or bit depth change |
| Bitrate | 160 kb/s (AAC: 192 kb/s) | Stereo rate, 96 to 320 kb/s, scaled by channel count, or an approximate one, 128 to 320 kb/s, for AAC in VBR; the rate mode (VBR, constrained VBR, ABR, CBR) depends on the encoder. Each track can have its own format, mode and bitrate, and its [channels and volume](docs/GUIDE.md#audio) changed |
| Container | MKV | MKV or MP4 |

Each source can pick its tracks, chapters and attachments. External audio and subtitle files whose names match the source are attached automatically, with the language taken from the file name. A subtitle track can also be burned into the picture: [Burned-in subtitles](docs/GUIDE.md#burned-in-subtitles).

In Convert, the **Tracks** tab also takes a **Start** and an **End** time for the selected source; the source file is not changed. Details: [Trim](docs/GUIDE.md#trim).

The **Filters** tab works with any video encoder but Copy: **Add filter** adds the ones you want. None is on by default, so interlaced video stays interlaced unless you add **Deinterlace**. Denoise, dehalo, anti-aliasing, AI model (up to two), resize and sharpen can be put in another order by dragging; the rest run in a fixed order. Most need the optional [filter engine](docs/GUIDE.md#filter-engine), which Settings installs apart from the rest of the system (1 GB on disk; on Linux without an NVIDIA card, 600 MB). **Load script...** runs your own VapourSynth script (`.vpy`) in place of the filters from denoise on: a script is a program, so only use ones you trust. **Preview...** shows one picture before and after the filters. Details: [Video filters](docs/GUIDE.md#video-filters) and [Preview](docs/GUIDE.md#preview).

The settings are kept in `settings.txt` beside the program, and the named profiles in `profiles.txt` beside it, so copying the folder takes them along (`%APPDATA%\Synmux`, or `~/.config/synmux` on Linux, if they cannot be put there in the first place or Synmux is installed). Everything else, with exact limits, file names and environment variables: **[docs/GUIDE.md](docs/GUIDE.md)**.

## How it works

1. **Probe:** the source is read with mkvmerge -J and FFmpeg, for tracks, chapters, attachments and HDR side data.
2. **Plan:** each track is copied or encoded, and the job is written to a temporary folder next to the output.
3. **Encode:** the encoders run as child processes that end with Synmux: in a Job Object on Windows, in process groups on Linux and macOS. x264, x265 and SVT-AV1 encode longer tracks in [parallel chunks](docs/GUIDE.md#parallel-chunks), each checked against the source; the hardware encoders take the track whole.
4. **Mux:** mkvmerge assembles the result; tracks it cannot read go through FFmpeg first.
5. **Verify:** the output is checked for its tracks and frame count before it is moved to its final name.

## Security and data

- The conversions make no network connection: every encoder runs locally.
- Tool updates contact GitHub and mkvtoolnix.download; the filter engine contacts python.org (on Linux and macOS GitHub) and PyPI, and on Windows the optional TensorRT install also pypi.nvidia.com; the optional PyTorch models install uses PyPI only. A tool or engine you do not have is installed only by a click; what is installed is updated automatically unless **Update automatically** in Settings is cleared (on by default). Behind a proxy, set `HTTPS_PROXY`. No video or file name is sent.
- Tools are never bundled: the app downloads them, checks each download against its published SHA-256 (MKVToolNix's signature too, and on Linux its SHA-1), and runs only the files it finds in the lookup order above. Filter engine packages are downloaded the same way.
- `build/` (build output) and `runtime/` (your tools) are git-ignored and are never committed.

## Development

```pwsh
./build.ps1 check                       # cargo check
./build.ps1 test                        # all tests
./build.ps1 test --test pipeline        # the pipeline tests, with the real tools
./build.ps1 test --test cli             # the command line, with the real tools
./build.ps1 test --test engine          # the filter engine, with fake tools
./build.ps1 test --test updates         # the tool updates, with fake downloads
```

| Path | Contents |
| --- | --- |
| `crates/synmux/src/` | Window: the GPUI front end, lists, widgets, themes, the preview window |
| `crates/synmux-cli/src/main.rs` | The command-line program: console output, Ctrl+C |
| `crates/synmux-core/src/batch/` | Batch (library): the settings file, named profiles, the list's rules, the command line's arguments and plan |
| `crates/synmux-core/src/media/` | Sources (library): options, probing, file naming; how an `.avs` is opened and a `.vpy` is read |
| `crates/synmux-core/src/convert/` | Conversion (library): the job runner, encoder arguments, chunked encoding, automatic quality, scenes |
| `crates/synmux-core/src/filters/` | Video filters (library): the plan and script arguments, crop detection, the VapourSynth script; the preview's one-picture request |
| `crates/synmux-core/src/tools/` | Tools (library): tool lookup; the filter engine's install, checks and self-test; tool updates |
| `packaging/` | The Linux packages (`.deb`, `.rpm`, pacman, AppImage, `tar.gz`, AUR, Flatpak), the macOS app, their tests, the Windows zip's README, and the list of licences |
| `crates/synmux-core/tests/pipeline/` | End-to-end tests with the real tools on generated clips |
| `crates/synmux-cli/tests/cli.rs` | `synmux-cli` itself on small generated clips, with the real tools |
| `crates/synmux-core/tests/engine.rs`, `updates.rs`, `updates_linux.rs` | Filter engine and tool update tests with fake tools and no network; the real installs are ignored by default |
| `crates/synmux-core/tests/pytorch.rs`, `tensorrt.rs` | The two optional installs for AI models, with fake tools |

## Limitations

- On Linux, the only hardware encoding tested is H.264 and HEVC on one integrated AMD card, and the filters have run on that card and on the processor. [AI models](docs/GUIDE.md#ai-models-on-linux) run through Vulkan there, tested only on one integrated AMD card, in runs of up to five and a half minutes. AAC runs the Windows qaac in Wine.
- On macOS, AI models run through Core ML and are not tested on a real Mac's hardware yet.
- At presets 6 and above, SVT-AV1 4.3 can report a rate control error: the quality may differ, and Synmux adds a note.
- Every source is decoded to 4:2:0 before the filters, so 4:2:2 colour is reduced first; in interlaced video whose height is not divisible by 4 this can blur colour between fields.
- A video that uses the engine is encoded in one piece, never in chunks.
- Copied video is trimmed only at key pictures, and a few files cannot be trimmed without re-encoding: see [Trim](docs/GUIDE.md#trim).
- H.264 with B pictures in a WMV file cannot be copied, only re-encoded.
- Attachments of a source that mkvmerge cannot read (WMV, for example) are left out, with a note.
- Picture subtitles (PGS, VobSub, DVB) and attachments are dropped for MP4; picture subtitles can be burned in instead.
- There is no detailed media info view (the equivalent of ffprobe output).

## Acknowledgements

- [GPUI](https://www.gpui.rs) for the UI framework
- [FFmpeg](https://ffmpeg.org) for decoding and FFmpeg-based muxing
- [MKVToolNix](https://mkvtoolnix.download) for mkvmerge and mkvextract
- [x264](https://www.videolan.org/developers/x264.html) and [x265](https://www.x265.org) for H.264 and HEVC
- [SVT-AV1](https://gitlab.com/AOMediaCodec/SVT-AV1) for AV1
- [NVEncC](https://github.com/rigaya/NVEnc), [VCEEncC](https://github.com/rigaya/VCEEnc) and [QSVEncC](https://github.com/rigaya/QSVEnc) for NVIDIA, AMD and Intel graphics
- [qaac](https://github.com/nu774/qaac) for AAC
- [VapourSynth](https://www.vapoursynth.com), [AviSynth+](https://github.com/AviSynth/AviSynthPlus) and [BestSource](https://github.com/vapoursynth/bestsource) for scripts
- [Opus tools](https://opus-codec.org) for Opus
- [PyTorch](https://pytorch.org), [spandrel](https://github.com/chaiNNer-org/spandrel) and [ONNX](https://onnx.ai) for PyTorch models: downloaded by a click, not bundled; the model architectures in spandrel have their own licences

## License

Released under the [MIT License](LICENSE). The portable zip carries the licences of the libraries inside the two programs, in `licenses`. The tools it runs have their own licenses.
