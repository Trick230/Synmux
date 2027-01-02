# Synmux guide

The full reference behind the [README](../README.md): adding files, every option, how each
encoder is driven, the notes a job can show, and the test suite.

- [Adding files](#adding-files)
- [Tracks](#tracks)
- [Convert](#convert)
- [Trim](#trim)
- [Profiles](#profiles)
- [Extract](#extract)
- [Command line](#command-line)
- [Joining files](#joining-files)
- [Watch folder](#watch-folder)
- [Video options](#video-options)
- [Auto quality](#auto-quality)
- [Parallel chunks](#parallel-chunks)
- [Audio](#audio)
- [Burned-in subtitles](#burned-in-subtitles)
- [Frame rate](#frame-rate)
- [MKV and MP4](#mkv-and-mp4)
- [Notes and errors](#notes-and-errors)
- [Keyboard](#keyboard)
- [Video filters](#video-filters)
- [Preview](#preview)
- [Filter engine](#filter-engine)
- [Tool updates](#tool-updates)
- [Settings and environment](#settings-and-environment)
- [Testing](#testing)
- [Source layout](#source-layout)

## Adding files

Use **Add files** (or click the empty list), or drop files and folders on the list. The arrow beside
**Add files** has **Folder...**, [Watch folder](#watch-folder) and [Join files](#joining-files). A folder
is read one level deep, in natural order (`ep2` before `ep10`). **Start** can be pressed while files are
still being read: the run starts once they are, unless a file is to check, and **Cancel** takes it back.
With files to check, the button beside **Start** says **Check 1 file** (or how many) and shows them.

| Kind | Extensions |
| --- | --- |
| Sources | mkv, mp4, m4v, mov, webm, avi, ts, m2ts, mts, mpg, mpeg, vob, wmv, flv, ogv |
| Scripts | vpy, avs |
| External tracks | mka, m4a, aac, ac3, eac3, dts, thd, flac, opus, ogg, mp3, wav, srt, ass, ssa, sup, vtt, idx |

An external file goes to a source by itself when its name is the source's name, alone or
followed by `.`, `-`, `_`, a space, `[` or `(`: `Show 01.eng.srt` goes with `Show 01.mkv`, and
`Show 010.srt` does not. The language comes from the rest of the name, as a code or an English
word (`en`, `eng`, `English`, `pt-BR`), and can be changed in the list. **Add track** adds one
by hand; Extract does not have it.

One source in the list is a single job; several are a batch, done one after the other.

### Scripts as sources

A VapourSynth (`.vpy`) or AviSynth (`.avs`) script can be a source like any video: it is converted,
filtered and shown in **Preview...** the same way.

**A script is a program.** It runs with your permissions and is not sandboxed, and it runs as soon as you
add it, to read its size and length: only add ones you trust. That is why adding a folder leaves scripts
out, with a note; add them as files or drop them on the list.

| | `.vpy` | `.avs` |
| --- | --- | --- |
| Needs | The filter engine (**Install** in Settings) | AviSynth+ (**Install** in Settings) and, on Windows, an FFmpeg that is one file, without DLLs beside it |
| Gives | Video, from output 0 | Video and audio |
| Opens videos with | `vs.core.bs.VideoSource("ep1.mkv", cachemode=0)` | `BSVideoSource("ep1.mkv", cachemode=0)`, with BestSource (**Install** in Settings; on Linux it comes with the filter engine) |

- The script's folder is the current folder, so names beside it need no path. `cachemode=0` leaves no
  index file beside the video.
- Its picture must keep one size and format, and have a constant frame rate.
- Its video cannot be copied: choose a video codec. Subtitles, or the audio of a `.vpy`, come from
  **Add track**.
- Edited it? Remove it and add it again: a script that changed since it was added is refused.
- An error part way fails the job and shows the script's message. AviSynth+ draws the errors of its
  runtime filters (`ConditionalFilter`, `ScriptClip`) on the picture instead, so those are not noticed.
- On Windows, `.avs` scripts need short names when the tools folder has accents in its path, and BestSource
  is not installed without them. The app says so when they are missing.

## Tracks

The **Tracks** tab shows the selected source. Each track, the chapters and the attachments have
a checkbox. An audio track can also have its own format and that format's options; without them it
follows the **Output** tab.

**Apply to all** copies these choices to the matching tracks of the other sources, and this source's
options (the **Output** and **Filters** tabs) to all of them. The source being converted is left as it
is, and during a watch no options are copied. Their external files are left alone.

## Convert

Encodes what the **Output** tab says and muxes everything into one file. With Video and Audio
both on Copy, nothing is encoded and the job is a remux.

Each source has its own **Output** and **Filters** options. A new one gets what the tabs show. Click
selects a source, Ctrl+click adds or removes one, Shift+click takes a range and Ctrl+A takes all;
sources added together start selected together. The tabs show the source clicked last, and a change
goes to every selected source that is not running: only what you changed, the rest of each one stays.

**Duplicate** converts one file in more than one way: the button on a row (shown under the pointer and on
the one selected row), or Ctrl+D for the selected sources. The copy goes right below, with the same options, tracks and trim, and is then the selected
one. An audio or subtitle file that matches the video goes to every copy. A source that is still being
read or could not be read cannot be copied, and nothing can be while a folder is watched. Copies made
during a run join it, and like any changed source are not started for 5 seconds.

Under each name, the file's details are followed by what the job will do, such as
`HEVC (x265), CRF 18, 2 filters, Opus 160` or `Copy video`.

- The result is `<source name>.mkv` or `.mp4`, next to the source or in the chosen folder. A
  taken name becomes `name (2).mkv`; an existing file is never replaced.
- Work happens in a temporary folder next to the output, removed at the end, also after a cancel
  or an error.
- The muxed MKV is read back before it gets its name: every track must be there, and the video
  must have every frame that was sent to the encoder.
- A running row shows its stage, how much of the job is done, the frame rate and the time left
  ("estimating time left" until there is a speed to go by). With more files waiting, the footer adds
  the time left for all of them; it is approximate, since a waiting file may be harder to encode. No
  total is shown when a waiting file's mode, encoder, preset or filters match nothing run yet.
- While files are converted, the others can still be changed. A changed source that was done or had
  failed is queued again, and a changed one is not started until 5 seconds after its last change.
- A source whose options cannot run, such as a script that is gone, fails on its own, and the others
  go on. The footer names the first problem.

**Order:** the files are converted from the top of the list down. Drag a row up or down, or press
Alt+Up and Alt+Down to move the selected rows. The row being converted keeps its place, and a move
during a run changes what comes next.

**While a run is live** the footer has these, beside **Cancel**:

- **Pause** stops the encoders where they are, and **Resume** lets them go on. Paused time does not
  count in the times shown, nor towards any time limit. The preview can be opened while paused.
- **Queue** > **Skip this one** cancels the current file, removes its temporary files and goes on.
- **Queue** > **Stop after this one** ends the run once the current file is done; the others stay
  waiting. **Go on after this one** takes it back.

A join has only **Cancel**. **Retry failed**, at the top of the list when a file has failed, queues
every failed file: with no run it starts just those, and during a run they join it.

On Linux the queue or watch also stops when an AI model runs out of memory, crashes or takes too long
on one piece; on Windows without a DirectX 12 card, when it runs out of memory or takes too long. The other
files stay waiting, and nothing is tried again until you start it.

**When done**: **Queue**, beside **Start** and also there during a run, offers **When done:
nothing**, **sleep** or **shut down**. It is off at every launch and is never saved. While it is not
nothing, a line under the top row says so, with **Do nothing** to drop it.
On Linux it needs systemd, and **shut down** is offered only on Plasma, on XFCE, and on GNOME and the desktops
that come from it, where other programs can stop it.

- It happens only when the queue ends by itself with at least one file converted or attempted. Failed
  files do not stop it. After **Cancel**, **Stop after this one**, a stop because of
  the AI model, a join or a watched folder it does not.
- Nothing is counted down if files are left to do and the list cannot keep them: a second Synmux, a saved
  list that is unreadable or from a newer version, or a source whose path is not Unicode.
- The list is saved, then a 60 second countdown starts. **Cancel** or Escape stops it, and so does
  **Start**, adding files, a change to the list or to a file's options, closing the window, or a list
  that cannot be saved, an install you start, or the PC going to sleep meanwhile. The choice then goes
  back to nothing, as it does once carried out. Choosing the other action starts the 60 seconds again.
- At zero it waits for an install or update, a file being read, code being written, an open file dialog
  or a preview to be over.
- A shutdown ends every other program too, another Synmux or a command line conversion included.
- A shutdown is never forced: a program with unsaved work may stop it. Sleep is offered only on a PC
  that has a sleep state Windows can ask for this way. If Windows refuses, the window says why.

## Trim

In Convert, **Trim** at the bottom of the **Tracks** tab opens **Start** and **End**, which keep only that
part of the selected source; **Whole file** empties both. An empty box means the file's own start or end. A time is typed as `83.4`, `1:23` or
`0:01:23.456`, and at least 1 second must be kept. In the [Preview](#preview), **Set** puts the
picture on screen in either box: as the first one kept or the last one kept. The source file is never
changed. The times belong to one source: **Apply to all** does not copy them, they are not saved in the
settings or profiles, and Extract ignores them.

- **Encoded video** starts and ends on the exact picture. Encoded audio is cut to match.
- **Copied video** can only be cut at key pictures: it starts at the one at or before the start, and
  ends at the one at or after the end. The tab shows the real times ("Starts at ... (key pictures)"),
  and the other tracks follow them.
- **Copied audio** is cut at whole packets.
- **Text subtitles and chapters** are cut and moved with the video.
- **HDR10+ and Dolby Vision** data is cut with the video.

What to expect from some files:

- Copied H.264 that refreshes its picture gradually, without key pictures, is refused in some
  containers, such as TS. Re-encode it.
- Copied H.264 in an MPG file may keep much more than asked, up to the whole file; a note says so.
- Copied TTA audio can run up to about 0.4 s past the end.
- A second video track can start one picture off.
- H.264 with B pictures in a WMV file has no picture times. At a constant frame rate Synmux works them out,
  and the video can be copied and trimmed; the real times of a copied trim are only known once it is converted.
  At a variable rate the video has to be re-encoded, and a trim loses the pictures before the sound when the
  sound starts later.

## Profiles

The **Profiles** menu is in Convert mode, beside **Add files**. It is off while the source shown is being
converted, while a watch is on, and when profiles are off (see below).

- Choosing a name applies that profile to the options of the selected sources.
- **Save as new...** asks for a name of up to 40 characters, without `[`, `]` or control characters.
  A name that exists (letters case aside) turns the button into **Replace**.
- **(changed)** after the name means the options no longer match the profile; then **Update** saves
  them to it.
- **Delete...** asks first.

A profile holds the chosen encoder with its options, the content, Auto quality, audio, container and
filters, including a script's path. It does not hold the output folder, Convert or Extract, automatic
updates, the other encoders' options or per-track choices.

Profiles are kept in `profiles.txt` beside the settings file (also with `SYNMUX_SETTINGS`), as a
`[Name]` line followed by its `key=value` lines. A missing key means the default. A file that cannot
be read or is not UTF-8 turns profiles off, with a message, and the file is never overwritten.

## Extract

Writes each kept track to its own file, without encoding.

| Output | Name |
| --- | --- |
| Track | `<source>.track<N>.<language>.<ext>`, for example `ep1.track2.eng.srt` |
| Chapters | `<source>.chapters.xml` (Matroska chapter XML) |
| Attachments | `<source> attachments/`, with their own names, cleaned of paths and refused characters |

- Chapters and attachments can be extracted alone, with no track selected.
- Cover art of an MP4 or a WMV counts as an attachment.
- The extension follows the codec: `264`, `265`, `ivf` (AV1), `aac`, `ac3`, `eac3`, `dts`, `thd`,
  `flac`, `opus`, `ogg`, `mp3`, `wav`, `srt`, `ass`, `vtt`, `sup`, `idx` with its `sub`. Any other
  codec gets `bin`.
- MP4 timed text is written as SRT.

## Command line

`synmux-cli.exe` (`synmux-cli` on Linux) runs the window's conversions from a terminal, a script or the Task Scheduler, with no
window. It sits beside `synmux.exe` and uses the same tools, settings and profiles, so a copy of it
belongs in the same folder. It never writes the settings or profiles, and downloads, updates and installs
nothing: set up the tools and profiles in the window first.

```pwsh
# one file with a saved profile, the result in D:\Done
./synmux-cli.exe --profile "Anime AV1" --out D:\Done D:\Video\ep1.mkv

# a folder; what D:\Done already has is left out, so the same command can be run again
./synmux-cli.exe -p "Anime AV1" -o D:\Done --skip-existing D:\Video

# the finished results, read from stdout
[Console]::OutputEncoding = [Text.UTF8Encoding]::new()
$done = ./synmux-cli.exe -p "Anime AV1" -o D:\Done D:\Video\ep1.mkv
```

| Option | Effect |
| --- | --- |
| `-p`, `--profile NAME` | Use a saved profile (letter case aside) |
| `-o`, `--out FOLDER` | Where the results go; made if missing |
| `--skip-existing` | Leave out a source whose result is already there |
| `--dry-run` | Say what would be done: no source is read or converted, nothing is made |
| `--watch FOLDER` | Convert the videos that appear in the folder, until Ctrl+C: [Watch folder](#watch-folder) |
| `--profiles` | List the saved profiles |
| `--join` | Join matching files into one MKV without re-encoding: [Joining files](#joining-files) |
| `-q`, `--quiet` | No progress and no line per source; notes, failures and the totals are still said |
| `-h`, `--help`, `-V`, `--version` | Help, version |

`--` ends the options. A value that starts with `-` needs the `--profile=value`, `--out=value` or `--watch=value`
form.

**Options used**

- Without `--profile`: what the window last saved, including Convert or Extract and the output folder;
  `--out` wins over that folder. Changes in an open window count only once saved, which happens when a
  profile is chosen or the window closes.
- With `--profile`: the profile alone, on top of the defaults. It always converts, and the results go
  beside each source unless `--out` says otherwise.
- There is no option for a single setting, trim or track choice: each source gets what the window gives
  it when added.

**Sources**

- A folder is read one level deep, as in [Adding files](#adding-files), and its scripts are left out,
  with a warning. A folder argument needs an output folder other than itself.
- Wildcards are not expanded: give the folder.
- External audio and subtitle files are matched by name as in the window, but a video in the file's own
  folder wins, and no choice is made between equal matches. A file named on the command line that matches
  nothing goes to the video when there is only one. One that cannot be placed starts nothing when it was
  named, and is left out with a warning when it came from a folder. One that cannot be read fails its
  source.

**Running**

- Sources are converted one at a time. One that fails, or that another program still has open for
  writing, counts as failed, and the rest go on.
- An existing file is never replaced, so running the same command twice makes everything twice.
  `--skip-existing` leaves out a source when `<source name>.mkv` (`.mp4` for MP4) is already in the
  output folder; contents are not compared. It is refused with Extract, when the results would go into a
  source's own folder, and when two sources give the same result name.
- stdout has only the finished results, one path per line (for Extract, the folder written to), in UTF-8
  when piped. Everything else goes to stderr.
- Ctrl+C or Ctrl+Break cancels: the encoders are stopped and the temporary folder removed. Closing the
  console, logging off or shutting down also cancels, but the cleanup may not finish in time.
- A run writes the same caches as the window: converted [PyTorch models](#pytorch-models), prepared
  TensorRT models and, while it reads an `.avs` script, `scripts/` in the tools folder. A dry run opens
  no source, so it writes none.

Exit code: 0 all done, skipped or nothing to convert; 1 at least one source failed; 2 nothing was started
(wrong use, a path that does not exist, unreadable settings or profile, FFmpeg or MKVToolNix missing,
filters that cannot run); 130 cancelled.

## Joining files

Two or more files are put into one MKV without re-encoding.

- The files must match: the same number, kind and order of tracks; video codec, profile, pixel format,
  size, aspect, frame rate, scan type, rotation and colours; sound codec, rate and channels; the same
  languages where both say one; identical ASS or VobSub styles and sound headers (Opus aside). Files without video and FLAC sound cannot be joined.
- Chapters are kept at their new times. The title is the first file's. HDR figures that differ are
  noted, and the first file's are used.
- Every join is checked by decoding the pictures around it, so parts that only look alike are refused.
  A file that ends more than 1 s before its stated length is refused too. Nothing is kept unless every
  check passes. A file whose header says more pictures than it has is joined, with a note that it may be
  damaged or cut.

**In the window:** the arrow beside **Add files** > **Join files...** and choose them. The parts are listed in natural order of
their names, where you can move or remove them. The result is `NAME (joined).mkv`, after the first part's
name, in the output folder if one is set and beside the first part otherwise; a taken name gets ` (2)`.
**Join** starts, **Cancel** stops it, and the finished file is added to the list.

**Command line:** `--join` takes the files in the order given:

```pwsh
./synmux-cli.exe --join -o D:\Done\film.mkv D:\Video\part1.mkv D:\Video\part2.mkv
```

- `-o` is the result file and ends in `.mkv`; a taken name gets ` (2)`. Only `-q` can be added.

Exit code: 0 done, 1 the join failed, 2 nothing was started, 130 cancelled.

## Watch folder

Converts the videos that appear in a folder, one at a time, until you stop it. The videos already there
are converted too, unless they have their result. It only converts, and needs an output folder other than
the watched one.

**In the window:** the arrow beside **Add files** > **Watch folder...**. The watch keeps the options it was started with, and they
cannot be changed while it is on. A row shows what the watch is doing, and **Cancel** stops
the current source and the watch. **Pause** and **Skip this one** work on the current source, a
skipped one is not converted again by this watch, and **Stop after this one** ends the watch after it.
Files added by hand meanwhile join the run, and sources already waiting, failed or cancelled in the list
are converted too. It is not turned on again at the next start.

**Command line:**

```pwsh
./synmux-cli.exe -p "Anime AV1" -o D:\Done --watch D:\In
```

It takes no files or other folders and no `--dry-run`; `--skip-existing` is implied. Lines are
numbered `[1]`, `[2]`..., with no totals in advance. Ctrl+C ends it with exit code 130, also when
sources failed; 2 means it was not started, and 1 that an AI model stopped it (Linux). `--quiet`
also leaves out what the watch is doing, but not that a folder cannot be read.

**What is converted**

- Videos directly in the folder, not in subfolders. Scripts are left out.
- A video is converted once its size and time have stayed the same for 10 seconds and no program has it
  open for writing. The folder is looked at every 5 seconds; `synmux-cli` does not look while it converts.
- External audio and subtitle files whose names match go with the video. They must be there by the time
  the video is ready: one still being written is waited for, one that comes later is not added.
- The options are those in force when the watch was turned on.
- A video whose result (`<source name>.mkv`, or `.mp4`) is in the output folder is not converted again. Of
  two videos with the same result name, only one is converted, and the other is named in a note.
- A new file under the name of one already converted in this watch is ignored, without a note.
- A source that fails is tried again when its files change, or at the next watch. One that changed while it
  was converted counts as failed: check its result. The next try makes a `(2)` beside it. If you stop the watch
  before that try, delete the bad result, or the next watch takes the video as done.
- A folder that cannot be read (a drive or network gone) is tried again; the watch stays on.
- Originals are never moved, changed or deleted.

**Limits**

- The window refuses to start the watch while the list has sources of that folder that are not done, and
  while watching, videos of that folder cannot be added by hand.
- A watch is a run: tool installs and updates and the preview wait until it ends.
- A download that stops with its file closed and under its final name looks finished: use the program's
  folder or ending for incomplete files.
- Results moved away are converted again at the next watch.
- Two copies of Synmux watching one folder can convert a video twice.
- With a full disk the sources fail one after the other, and are not tried again until the next watch.
- A sleeping PC pauses the watch.
- Off Windows nothing tells whether a file is open for writing; only the 10 seconds protect it.

## Video options

The video codec list holds Copy and the encoders that are installed and can run here (SVT-AV1 needs a
processor with AVX2). A chosen one that is not there stays in the list, marked "missing".

| Encoder | Quality scale | Start value | Presets | Start preset | 10-bit |
| --- | --- | --- | --- | --- | --- |
| H.264 (x264) | 1 to 51 | 15 | ultrafast to placebo | veryslow | off |
| HEVC (x265) | 1 to 51 | 13 | ultrafast to placebo | slower | on |
| AV1 (SVT-AV1) | 1 to 70 | 18 | 0 to 13 | 2 | on |
| H.264 (NVENC) | 1 to 51 | 24 | P1 to P7 | P7 | not available |
| HEVC (NVENC) | 1 to 51 | 24 | P1 to P7 | P7 | on |
| AV1 (NVENC) | 1 to 63 | 24 | P1 to P7 | P7 | on |
| H.264 (AMD) | 1 to 51 | 22 | speed to quality | quality | not available |
| HEVC (AMD) | 1 to 51 | 22 | speed to quality | quality | on |
| AV1 (AMD) | 1 to 51 | 22 | speed to high_quality | high_quality | on |
| H.264 (Intel) | 1 to 51 | 22 | veryfast to veryslow | veryslow | not available |
| HEVC, AV1 (Intel) | 1 to 51 | 22 | veryfast to veryslow | veryslow | on |

Lower quality numbers are better. Each encoder keeps its own choices when you switch. The quality
number is shown when **Auto** is off; it is also used when Auto quality cannot be.

With SVT-AV1 4.3, presets 6 and up can report a rate control error: the video is complete but its quality may differ, and
the result says so.

**Advanced** opens the content, the preset, 10-bit and the extra encoder arguments. While it is
closed, what is set there is listed beside it.

**Content** (Anime, Film, Grain) sets the encoder's fine tuning and the range Auto quality may
choose from. With x264 and x265, a `--tune` in the extra arguments replaces most of that tuning.

**Extra arguments** go to the encoder as typed. Spaces separate, single and double quotes group,
and a backslash is plain, so Windows paths work.

HDR10 mastering and light-level data are passed on to x265, SVT-AV1 and the HEVC and AV1 hardware
encoders. With [HDR to SDR](#hdr-to-sdr) on, the video is SDR, so this data and the HDR10+ and Dolby
Vision data are not kept; a note says the dynamic data was dropped.

### HDR10+ and Dolby Vision

Re-encoding an HEVC source to 10-bit HEVC or AV1 keeps its HDR10+ and Dolby Vision data. It needs
hdr10plus_tool and dovi_tool, installed from Settings. The data is read before the encode. x265 and
the HEVC hardware encoders get it put into the finished video; SVT-AV1 and NVENC AV1 get it as they
encode, and SVT-AV1 then encodes the file in one piece.

- Dolby Vision profile 7 becomes 8.1. Profiles 8.1 and 8.4 stay, and are 10.1 and 10.4 in AV1. The
  output must still be PQ for 8.1 and HLG for 8.4. Profile 5 is refused.
- After a crop, a resize, borders or a turn, Dolby Vision no longer describes black borders.
- Turning profile 7 into 8.1 is not tested on real files yet, nor is keeping the data with Intel's HEVC
  encoder. With AMD's it is tested only on Linux, with a made-up video.

The data is dropped, and a note says why, when the output is not 10-bit HEVC or AV1, the source is not
HEVC, a script is used, the extra arguments change the size, crop or colours or give this data
themselves, the output is AV1 from an AMD or Intel encoder, the frame rate changes, a tool is missing,
or the data does not match the pictures. A failure while reading or writing it keeps the encode.
Previews, comparisons and Auto quality samples never carry it.

### Hardware encoders

NVENC runs through NVEncC, AMD (AMF) through VCEEncC and Intel (Quick Sync) through QSVEncC; none of
them through FFmpeg. **Install tools** installs the program of each card the PC has, and each also has
its own **Install** in Settings. Extra arguments go to it as typed, also those with one dash (its short
options). If it is not installed, the file fails with "VCEEncC not found: install it in Settings" (or
"QSVEncC not found: install it in Settings"); if it cannot encode what was asked, the file fails with
its reason. The card and its driver decide which formats work: AV1 needs a recent card, for NVIDIA an
RTX 40 or newer. When it starts, the app asks NVEncC which formats each NVIDIA card has, has VCEEncC
and QSVEncC encode a few pictures in each format, and lists only what works. So the AMD and Intel
encoders are listed once their program is installed. 10-bit is not checked: if HEVC is listed but fails on an older card, turn 10-bit
off. If the chosen encoder is gone, the file fails and says so. A bitrate of your own (`--vbr 5000`)
replaces the quality number.

FFmpeg-style arguments saved for AMD or Intel by an older version must be replaced: `-b:v 5M` is now
`--vbr 5000`.

Of the AMD and Intel encoders, only H.264 and HEVC on one AMD card, on Linux, have been run on real
hardware so far. AV1 on AMD and all of Intel have not. A Mac has none of these encoders.

On Linux, VCEEncC 9.26 keeps the whole encoded video in memory until it ends. So a long H.264 or HEVC
video is encoded in parts of about 512 MB, one after the other, joined without re-encoding; the filters
run once, over the whole video. AV1, and extra arguments that need the whole video (`--seek`, for
example), are encoded in one piece, with a note: VCEEncC may then need as much memory as the finished
video is large. With a bitrate of your own, each part starts its rate control anew.

On a Mac there are Apple's H.264 and HEVC encoders (VideoToolbox), through FFmpeg; there is no AV1.
Each is listed when it works. They have two presets, speed and quality, and the quality number is
turned into Apple's own (`-q:v`); a bitrate of your own replaces it. They have not been measured on
real hardware yet.

## Auto quality

It starts off. When on, short samples are encoded and compared with the source by VMAF; the highest
number whose samples all stay within 1 point of the source's score against itself is used, or the
lowest of the range when none does.

| Encoder | Anime | Film | Grain |
| --- | --- | --- | --- |
| x264 | 12 to 17 | 12 to 18 | 12 to 16 |
| x265 | 11 to 15 | 11 to 16 | 11 to 14 |
| SVT-AV1 | 12 to 22 | 12 to 23 | 12 to 21 |
| NVENC AV1, HEVC | 20 to 27 | 20 to 28 | 20 to 26 |
| NVENC H.264 | 21 to 28 | 21 to 29 | 21 to 27 |
| AMD, Intel | 16 to 28 | 16 to 29 | 16 to 27 |

It is skipped, with a note saying why, for HDR (not with [HDR to SDR](#hdr-to-sdr) on, as the samples are SDR then), an unknown length, files under 10 seconds, and
extra arguments that set the rate (`--crf`, `--qp`, `--bitrate`, `--vbr` and similar).

**x264, x265, SVT-AV1, AMD and Intel** use five samples of 3 seconds spread over the file. There is no
size limit. AMD and Intel, like NVENC, are also checked for banding (CAMBI, at most 0.5 above the
source).

**NVENC** takes up to five samples: the three heaviest places of the source and two usual ones. The
track is then encoded once, with two limits:

- **Average:** 3900 kb/s at 1920x1080, scaled with the picture size and never above the source
  video's own average (not the last when an [AI model](#ai-model) makes the picture bigger than the
  source's). It also applies when the samples are skipped. It does not apply with Auto
  quality off or with a rate in the extra arguments.
- **Peak:** 40 Mb/s up to 1920x1200, 60 Mb/s above. `--max-bitrate` in the extra arguments
  replaces it.

A note says so when the new video is at least 85% of the source's size.

## Parallel chunks

x264, x265 and SVT-AV1 encode tracks longer than 30 seconds in pieces of about 10 to 40 seconds, cut at
scene changes. Up to three encoders run at once at 1920x1200 or below, two up to 2560x1440 and one
above that; fewer when free memory is short (about 2.5 GB each at 1080p, with 2 GB left free).

Every piece's pictures are compared, by checksum, with a scan of the source. If they do not match
or the pieces cannot be joined, the track is encoded whole and a note says why. Interlaced video,
and extra arguments that only make sense for the whole file (`--pass`, `--zones`, `--bitrate`,
an endless `--keyint`), are always encoded whole. So is video for the hardware encoders, except long
AMD videos on Linux: see [Hardware encoders](#hardware-encoders).

## Audio

Opus uses opusenc, AAC uses qaac (on Linux [in Wine](#tool-updates)) and FLAC uses FFmpeg. A track already in the chosen format is
copied, unless Channels or Volume change its sound or a FLAC has another bit depth than the one asked for.
Copy never touches the audio.

The format lists hold Copy and the formats whose encoder is installed (qaac also needs Wine on Linux, and is not offered on macOS). Once
Settings has read the tools, AAC is left out while qaac lacks Apple's files or Wine. A chosen format that is not there
stays in the list, marked "missing".

| Format | Rate modes | Default |
| --- | --- | --- |
| Opus | VBR, Constrained VBR, CBR | VBR |
| AAC | VBR, Constrained VBR, ABR, CBR | VBR |
| FLAC | None: it has a bit depth and a compression instead | |

AAC in VBR keeps a constant quality, so its bitrates are approximate, for stereo, and the
real one depends on the sound and the channels. They stand for qaac's levels:

| Shown | 128 | 144 | 160 | 192 (default) | 224 | 256 | 288 | 320 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| qaac `-V` | 63 | 73 | 82 | 91 | 100 | 109 | 118 | 127 |

Everything else takes a bitrate (96, 128, 160, 192, 256 or 320 kb/s). It is the one for stereo, and
scales with the channels:

| Channels | Factor | At 160 kb/s |
| --- | --- | --- |
| 1 | 0.6 | 96 |
| 2 | 1 | 160 |
| 3 or 4 | 1.75 | 280 |
| 5 or 6 | 2.5 | 400 |
| 7 or 8 | 3.25 | 520 |

FLAC loses nothing at any compression; more of it takes longer and saves a little space:

| Option | Choices |
| --- | --- |
| Bit depth | Same as source (default) keeps 16 and 24-bit sound exactly; anything else, or sound that Channels or Volume change, becomes 24-bit. 16-bit makes all of it 16-bit, with dither where needed, for a much smaller file. 24-bit makes all of it 24-bit, which adds nothing to 16-bit sound |
| Compression | Fast, Normal (default) or Maximum: FFmpeg's levels 5, 8 and 10 |

In Tracks, a track can have its own format, with its own options.

These are in **Advanced** and apply to every track that is encoded:

- **Channels**: Stereo mixes tracks with more than two channels down, at a level that cannot clip.
- **Volume**: Normalize measures the track first, then moves all of it by the same amount so that its
  peak is at -1 dB; a track that is practically silent stays as it is. A gain goes from -6 to +12 dB,
  and raising the volume limits the peaks to -1 dB.
- **Extra arguments**, one box for opusenc and one for qaac. They go after Synmux's own. A rate mode
  given to qaac here (such as `-V 91`) replaces the chosen one. qaac's ALAC and HE-AAC are not supported.

Audio that starts late is padded with silence, so it stays in sync. A track that changes its channels
midway keeps the channels it starts with. Audio with more than 8 channels
can only be encoded with Channels on Stereo.

## Burned-in subtitles

In **Convert**, each subtitle row of the **Tracks** tab has a list: **Copy** (the default) or **Burn in**.
Burn in draws the subtitles on the picture for good, and that track is then not also copied. One track
per source: choosing another puts the first back to Copy. The list needs a video encoder: with **Video**
on Copy it is off and the track is copied, with a note. **Apply to all** copies the choice; it is not
saved in the settings or in profiles.

What can be burned: SRT, ASS, SSA, WebVTT, MP4 timed text, PGS, VobSub and DVB, from the source's own
tracks or from external files.

The subtitles are drawn after the video filters, at the output size, so they stay sharp after a resize.
With a crop, picture subtitles keep their place on the full picture, but are moved inside the kept part
if they were in the bars; text is handled the same way.

- SRT and the like are drawn with FFmpeg's plain style, with no options.
- ASS keeps its styles, and the fonts attached to the MKV. A font not found is replaced by Arial, with a note.
- HDR: the subtitles are drawn with white at 203 nits, so they are not blinding.
- Works with chunks, Auto quality, Trim, and the Preview's "after" picture.

Limits:

- Styled ASS is stretched with video whose pixels are not square.
- Attached fonts are found only as `.ttf`, `.otf` or `.ttc` files.
- The Preview does not show a line that began more than 60 s earlier; the encode does.

## Frame rate

In Convert mode, the **Output** tab has a **Frame rate** row: **Keep** (the default), **Convert**
or **Change speed**. With either of the last two, **New rate** picks 23.976, 24, 25, 29.97, 30, 50,
59.94 or 60 fps. The rates are exact fractions, so 23.976 is 24000/1001.

**Convert** keeps the same length and sound: pictures are repeated or dropped, never blended. It
needs an encoder: with Video on Copy nothing changes, and a note says so. It runs before the filters,
after BWDIF. The video is encoded in one piece, and HDR10+ and Dolby Vision data are not kept. With
Inverse telecine in use the rate is not converted, since that sets it.

**Change speed** plays the same pictures at new times, so the result gets longer or shorter; the list
shows the new length. Subtitles and chapters move with it. Video on Copy works too, in MKV and MP4,
and is not encoded again. The rate is taken from the first kept video track; other
video tracks change by the same ratio. The job stops with an error when that rate is unknown. With
Inverse telecine the starting rate is the one after it.

With Change speed, the sound has its own choice: **Follows the speed** (the default; the pitch
changes with it, as in PAL speed-up) or **Keeps its pitch**. The sound is always encoded, even if it
is already in the chosen codec, unless Audio is Copy. Then only its packets get new times, and it may
click or drift; a note says so.

Trim times are those of the source, before the speed change. The preview shows the source's rate.

Limit: with Change speed, H.264 and HEVC, copied or encoded, may still state the old rate inside the
stream; players use the file's times.

## MKV and MP4

An MP4 is made from a finished MKV, by FFmpeg, without encoding again.

| In MP4 | Accepted |
| --- | --- |
| Copied video | H.264, HEVC, AV1, VP9, MPEG-4, MPEG-2 |
| Copied audio | AAC, AC-3, E-AC-3, MP3, MP2, Opus, FLAC, ALAC, DTS |
| Subtitles | SRT, ASS, SSA and WebVTT, turned into MP4 timed text (ASS styling is lost) |

Picture subtitles are left out, with a note, unless one is burned in. Attachments are left out, with
a note. Any other copied video or audio codec stops the job with an error.

In an MKV, video made by SVT-AV1 or by an NVIDIA, AMD or Intel encoder carries the encoder's name
and version and the settings used, which MediaInfo shows as "Writing library" and "Encoding
settings". Options that name a file are left out. x264 and x265 write their own into the video; MP4
does not carry these two lines.

## Notes and errors

A finished job can carry a note about what was changed or left out.

| Note | Meaning |
| --- | --- |
| Auto quality: ... | The number that was chosen |
| Auto quality not used (...) | The reason, and the number used instead |
| Encoded in one piece (...) | Chunks were not possible for this track |
| Track ...: cut at ... s, the nearest key picture found | The trim of a copied video is further from the asked time than usual |
| Track ... left out: it has no lines in the range | A subtitle track with nothing in the trimmed part |
| Source damaged or incomplete | The source could not be read in full; check the result |
| Frame rate converted: ... | Variable frame rate made constant; frames repeated and dropped |
| Frame rate unknown, 25 fps assumed | The source does not say its rate |
| Frame rate not converted: the video is copied | Convert was asked, but the video is copied, so its rate is kept |
| Frame rate not converted: inverse telecine sets it | Convert was asked, but inverse telecine sets the rate |
| Speed not changed: no video track is kept | Change speed was asked, but no video track is in the output |
| Change speed: the video's frame rate is unknown | The job stops with this error; the rate is needed to change the speed |
| Copied sound was not resampled: it may click or drift at the new speed | Change speed with Audio on Copy; only the packets got new times |
| Dolby Vision kept (profile ...), HDR10+ kept | The output carries the source's data |
| HDR10+ kept (the source lacks it on some pictures; hdr10plus_tool filled them in) | Those pictures carry data the tool made up from their neighbours |
| Dolby Vision dropped: ..., HDR10+ dropped: ... | The video was re-encoded without it, for the reason given |
| The colours could not be written into the video itself, only into the file | AMD on Linux: some players may show the colours wrong or miss Dolby Vision |
| HDR to SDR: made by the processor (the graphics card could not be used) | [HDR to SDR](#hdr-to-sdr) ran on the processor, which is slower |
| HDR to SDR not used: the video is not HDR | HDR to SDR is on, but this video is not PQ or HLG; nothing was changed |
| Font ... not found, Arial used | A font the burned-in subtitles ask for is not found; Arial is drawn instead |
| Subtitles copied, not burned in: the video is copied | The track was set to Burn in, but the video is copied, so it is copied too |
| Track ... not burned in: it has no lines (in the range) | Nothing to draw, or nothing in the trimmed part |
| The script changed the picture's shape: the burned-in subtitles are fitted to the new one | A script of your own changed the shape of the picture |
| N subtitle lines were lost changing their colour for HDR | Lines that could not be rewritten for HDR are not drawn |

## Keyboard

| Where | Keys |
| --- | --- |
| Anywhere | Tab and Shift+Tab move the focus |
| Main page, Match files | Ctrl+O adds files, Ctrl+Enter is **Start** (it never cancels) |
| Source list | Up and Down select, Shift+Up and Shift+Down extend, Ctrl+A selects all, Ctrl+D duplicates the selected sources, Alt+Up and Alt+Down move them, Delete removes them |
| Buttons, checkboxes | Space (buttons also Enter) |
| Dropdowns | Enter, Space or Down open; Up and Down choose; Escape closes |
| Number fields, Convert / Extract, tabs | Arrow keys |
| Settings page | Escape goes back |
| Preview | See [Preview](#preview), **Position** |

## Video filters

The **Filters** tab of Convert mode works with any video encoder but Copy. **Add filter** adds a row
for a filter, with its choices; the × at the end of the row takes it out. The tab shows how many are in
use. None is by default: interlaced video is left as it is unless you add Deinterlace.
The list is grouped (Picture, Repair, Enhance, Color) and holds only what can be added with what is installed.
The source list says "Interlaced" after the size of such a video.
Left interlaced, x264 marks its video as interlaced, unless it is turned, its height is not divisible by 4 or a
filter that needs the engine is on. The other encoders keep the lines but never the mark, so a player may not
deinterlace it by itself. Add Deinterlace before you resize interlaced video or use other filters that change the picture.

The filters run in this order: deinterlace, deblock, crop, rotate, denoise, dehalo, anti-aliasing, AI model,
AI model 2, resize, sharpen, color, deband, grain. Deinterlace, deblock, crop and rotate always run first, color,
deband and grain after. FFmpeg decodes the source, the VapourSynth script (`crates/synmux-core/src/filters/filter.py`) filters the pictures at 16
bits, and the encoder gets the result. [HDR to SDR](#hdr-to-sdr) runs after them, before the burned-in subtitles are drawn.

With two or more of denoise, dehalo, anti-aliasing, AI model, AI model 2, resize and sharpen in use, each of their
rows in the **Filters** tab starts with a grip (six dots). Drag it onto another row, or focus it and
press Up or Down, to change the order; these rows are shown in the order they run. **Reset order**,
beside **Add filter**, brings the default back. The order is kept in the settings and in profiles, and
the preview and the code that **Edit code...** starts from follow it. A script of your own replaces those rows, so there is no
order to change.

Resize before the AI model makes the picture smaller before the model, which then enlarges that: a 1080p
source with Resize 540p and a x2 model gives 1080p, with much less work for the model but some source
detail lost. The final height is then the Resize height times the model's factor, so it can exceed the
chosen height. A Resize that is not smaller than the source does nothing. Denoise after the AI model
works on the enlarged picture: slower, and it uses more memory.

Resize after a model that enlarges gives the chosen height, and shrinks or enlarges the model's picture
to get it: a 480p source with a x2 model and Resize 1080p gives 1080p. With no model, or a model of
factor 1, Resize is a maximum height ("at most"). With a crop, the height is that of the picture before the
crop, so the result is lower.

The choices that need VapourSynth are offered only when the [filter engine](#filter-engine) is
installed. Without it, only Rotate, BWDIF deinterlacing, HDR to SDR and a script of your own are offered. If the settings still
ask for an engine choice, **Start** does not run.

| Filter | Choices | Notes |
| --- | --- | --- |
| Deinterlace | BWDIF, QTGMC, Inverse telecine | For interlaced video. BWDIF is FFmpeg's and works without the engine. QTGMC keeps the frame rate. |
| Field order | Automatic, top first, bottom first | Only for QTGMC and inverse telecine |
| Crop | Automatic, Custom | Custom takes left, top, right and bottom in pixels: even numbers, up to 2000. Type them, step them with the arrows, or move the edges in the preview |
| Rotate | 90 right, 180, 90 left, Flip horizontally, Flip vertically | 90 right is clockwise. Works without the engine |
| Deblock | Deblock QED | For old or heavily compressed videos with visible squares. Strength below |
| Denoise | DFTTest, NLMeans, BM3D, SMDegrain | SMDegrain cleans using neighbouring pictures: best for real footage with grain, and slow. Strength below |
| Dehalo | FineDehalo | Strength below |
| Anti-aliasing | NNEDI3, EEDI3 | Works on the luma only, along the edges |
| AI model | An `.onnx`, `.pth`, `.pt` or `.safetensors` file of your own, or two | Enlarges or restores the picture. See [AI model](#ai-model) |
| Resize | A height of 2160, 1440, 1080, 900, 720, 576, 540 or 480 | Enlarges only after an AI model that enlarges; else the height is a maximum. Pixels become square. Kernel: Neutral (Spline36), Soft (Hermite) or Sharp (Lanczos). Before an AI model the final height can exceed the choice (see the order above) |
| Sharpen | FineSharp | Makes edges and detail crisper; high values make coloured specks. Strength below |
| Deband | f3kdb | Strength below |
| Grain | Gaussian | Strength below |
| Color | Nine sliders from -100 to 100 | Brightness, contrast and color by hand. SDR only. See [Color](#color) |
| HDR to SDR | No settings | Off by default. See [HDR to SDR](#hdr-to-sdr). Works without the engine |

- **Automatic crop** looks at nine places over the video and crops only the border that all of them
  share. Black pictures are ignored. It is skipped, with a note, when the length is unknown. A result
  that leaves less than 64 pixels in width or height is not used.
- **Rotate** works on the cropped picture. 90 right and 90 left swap width and height, so **Resize**
  applies to the height of the rotated picture. A video with a rotation flag is made upright first, and the
  turn is added to that.
- **Inverse telecine** works on sources at 29.97 fps (29.9 to 30.1 accepted): 29.97 becomes 23.976
  and 30 becomes 24. Other rates are skipped, with a note. Interlaced video put over the film, such as
  rolling credits, is deinterlaced where stripes would stay; it moves at the film's rate, in steps as
  even as that allows.
- **Strength:** deblock, denoise, dehalo, anti-aliasing, sharpen, deband and grain each offer Light, Medium, Strong, or
  Custom with a free number from 1 to the maximum below. A filter that is switched on starts at
  Medium.

| Strength | Light | Medium | Strong | Custom range |
| --- | --- | --- | --- | --- |
| Deblock | 24 | 32 | 42 | 1 to 58 |
| Denoise, DFTTest | 20 | 60 | 150 | 1 to 500 |
| Denoise, NLMeans | 8 | 20 | 35 | 1 to 100 |
| Denoise, BM3D | 20 | 40 | 80 | 1 to 200 |
| Denoise, SMDegrain | 200 | 400 | 800 | 1 to 1000 |
| Dehalo | 50 | 80 | 100 | 1 to 100 |
| Anti-aliasing | 35 | 65 | 100 | 1 to 100 |
| Sharpen | 5 | 10 | 20 | 1 to 20 |
| Deband | 160 | 255 | 400 | 1 to 512 |
| Grain | 5 | 10 | 20 | 1 to 100 |

**Auto quality** on a filtered video encodes its samples through the filters and compares them with
the filtered picture, not with the source. A video that uses the engine is encoded in one piece; see
[Parallel chunks](#parallel-chunks).

Filters help sources with noise, banding or halos, and may take detail from clean ones. They can make
a conversion much slower: BM3D and SMDegrain are the slowest, and several filters together add up.

### Color

**Color** corrects the picture by hand, with nine sliders: **Temperature** and **Tint** (positive is warmer and
more magenta), **Shadow temperature** and **Shadow tint** (the same, mostly in the dark parts), **Blacks**,
**Whites**, **Gamma**, **Contrast** and **Saturation**. Each goes from -100 to 100, and 0 changes nothing.
Drag a slider, or focus it and press the arrow keys (with Shift by 10); a double click or Home sets 0.
**Reset** sets all of them to 0.

**Pick neutral**, in the [Preview](#preview), corrects a color cast: click a spot that should have no color,
and temperature and tint (shadow temperature and shadow tint for a dark spot) are set so that it comes out
grey; a cast too strong for the sliders is only reduced. The preview's notes say when the settings lose detail in the blacks or the whites.

**Match picture...**, in the [Preview](#preview), goes from the colors you have to the ones you want: choose a
picture, such as the same scene from another release, and the sliders are set so that the video gets its colors.
**Match strength** then takes as much of it as you like, from 0 to 100%, and the sliders can still be moved by
hand. It compares how the colors are spread over the whole picture, so the two should show the same scene; the size
and dark borders do not matter. With different scenes it is only a starting point.

Color is for SDR video; an HDR video is converted without it, with a note. There is one setting for the whole
video. A 10-bit output is advised, so that smooth gradients do not show steps.

### HDR to SDR

**Add filter**, **HDR to SDR** turns PQ (HDR10, HDR10+, Dolby Vision with an HDR10 base) and HLG video into
BT.709 SDR, with reference white at 203 nits. It has no settings; **Remove** takes it out. It runs after the
other filters and before the burned-in subtitles are drawn, and it can be used beside a script of your own.

It runs on the graphics card, or on the processor when the card cannot be used, which is slower; a note says
so. The two give close, not identical, results: the card follows the brightness of the picture, while the
processor clips what is brighter than 1000 nits.

With it on, HDR10, HDR10+ and Dolby Vision data are not kept. On video that is not HDR nothing changes, and a
note says so. The video is encoded again, so with **Copy** it has no effect.

### AI model

**Add filter**, **AI model** asks for an `.onnx`, `.pth`, `.pt` or `.safetensors` file and adds its row once one
is picked; **Choose...** picks another. **AI model** is listed only when the filter engine can run models. No model comes with Synmux, and no other format is taken. The last
three need [PyTorch models](#pytorch-models), which are for Windows and Linux x64.

With one model in use, **Add filter** also offers **AI model 2**, which runs after it. Two models can restore
a picture at its size and then enlarge it, or enlarge it twice. Put **Resize** between them to shrink the
first one's picture before the second enlarges it. Both must fit in the graphics card's memory at the same
time. When they do not, Synmux cuts the pictures into smaller pieces, and warns when even that is not
enough. Removing the first leaves the second as the only model, in its own place in the order.

**Only use models you trust.** The model runs in a separate process, which does not protect you from a
malicious file.

- Windows, macOS on Apple silicon, and Linux with the limits [below](#ai-models-on-linux).
- Needs the [filter engine](#filter-engine) with its ONNX plugin (an engine installed before it: **Update**
  it in Settings).
- On Windows it runs on a DirectX 12 graphics card; a PC without one runs it on the
  [processor](#ai-models-on-windows-without-a-directx-12-card). Of several cards, the one with the most memory
  of its own is used. Tested only on an NVIDIA RTX 4060, not on AMD or Intel.
- On macOS it runs through Core ML, on the Neural Engine, the graphics or the processor as macOS chooses. What
  Core ML lacks runs on the processor, slowly. Every model is compared with the processor before it is used, and
  refused if the two pictures differ. Not tested on a real Mac's hardware.
- The model takes 3 colour channels and gives 3, and enlarges by a whole factor (1 keeps the size). A model
  made for one fixed square size runs in overlapping tiles. The file is at most 1 GB and keeps all its
  data in itself.
- A model can read several pictures for each one it gives: an odd number, 3 to 15, stacked as channels
  (`1, 3 x pictures, height, width`) or in a dimension of their own (`1, pictures, 3, height, width`). It must
  give the middle one; another is refused, since it would move the video in time. At the ends of the video and
  at a change of scene the nearest picture of the same scene is given again. Only `.onnx` files: the
  conversion of `.pth` files does not know these architectures.
- When a picture does not fit the graphics card's memory, Synmux cuts it into overlapping pieces, as
  large as fit (at most 1024, 768, 512 or 256 pixels a side; on Linux, and on the processor in Windows, always at
  most 256). Small ones are slower.
  The pieces fade into each other, so no line shows between them, but a model that sets the brightness from what it
  sees may still leave slight differences in tone from one to the next.
- A picture that is exactly the one before it is not enlarged again, which helps with screen recordings and
  a variable frame rate. After lossy compression held drawings are rarely exactly equal.
  A model that reads several pictures runs for every picture.
- With a model, **Resize** comes after it by default. After a model that enlarges it gives the chosen height,
  shrinking or enlarging the model's picture. After a model of factor 1 it is "at most", as without a model.
  Moved before the model, it shrinks the source first and the model enlarges that.
  Without **Resize** the picture is the model's size.
- With two models, the height is exact when a model before **Resize** enlarges; else it is "at most". The
  models after **Resize** enlarge what it gives.
- H.264 on a graphics card takes at most 4096 pixels on a side, HEVC and AV1 on a card 8192: a bigger
  picture fails the job.
- Most models are made for SDR video; an HDR source gets a note.
- Slow. One measured example, the model alone on the RTX 4060 with DirectML: a light x2 model ran at about 7 fps from
  1080p to 4K.

#### AI models on Windows without a DirectX 12 card

- Only a PC with no DirectX 12 graphics card, or whose card cannot run DirectX 12, uses the processor. Any other
  failure of a card stays an error.
- A model runs with OpenVINO, or else with ONNX Runtime, slowly, with a note. OpenVINO's picture of the model is
  compared with ONNX Runtime's first, as on Linux. The filter engine installs OpenVINO only on such a PC (an
  engine installed before: **Update** it in Settings).
- Pictures are cut into overlapping pieces of at most 256 pixels a side, or the model's own fixed square.
- A model needs 4 GB of free memory to start, and its process ends by itself when less than 1.5 GB is left. When
  memory runs out, or the try of one piece takes too long, the job stops and the queue or watch stops too.
- Not tested on a PC without a card.

#### AI models on Linux

- Models run on a graphics card with Vulkan, through ncnn: a dedicated card if there is one, else the integrated
  one. It runs `.onnx` files, and on x64 [PyTorch models](#pytorch-models) converted to ONNX.
- Before a model is used, its picture on the card is compared with the processor's. A model that ncnn cannot load or
  draws wrong runs on the processor, as all do without such a card: slowly, with a note.
- On the processor a model runs with OpenVINO, which is faster, or else with ONNX Runtime. OpenVINO's picture of
  the model is compared with ONNX Runtime's first, and ONNX Runtime is used when it differs or fails, and on a
  processor OpenVINO does not run on. OpenVINO takes more memory: when the try of one piece does not have enough
  with it, the model is tried again with ONNX Runtime.
- Tested only on one integrated AMD card (Ryzen 7 7730U), in runs of up to five and a half minutes, with
  steady memory. There a light x2 model ran at about 1.6 fps from 720p (1.5 fps with the encoding) and 0.8 fps from
  1080p, and heavier ones at 0.5 and 0.3 fps from 720p: practical only for short clips. Two models in a row work too.
- Three real models that read 5 pictures were tried there, on short clips. All three ran on the processor: two at 0.5
  and 0.3 fps from 640x480, a heavier one at about 0.08 fps from 320x240.
- Denoise and anti-aliasing run on the processor with a model on the card, and [HDR to SDR](#hdr-to-sdr)
  with any model chosen in **AI model**.
- Pictures are cut into overlapping pieces of at most 256 pixels a side, or the model's own fixed square.
- A model needs 4 GB of free memory to start. Its process ends by itself when less than 1.5 GB is left. On the card it
  also needs 1 GB of the card's memory free (1.25 GB on a dedicated card), and ends above 85 % of it, where the driver tells how much is in use.
- One model process runs at a time for each user, also with two Synmux windows. Another waits up to 30 seconds
  and then fails with a message.
- When memory runs out or the model crashes, the job stops, is not tried again, and the queue or watch stops too.
  So it does when the try of one piece before a conversion takes too long; with a script there is no such try.
- A `.vpy` source that loads an AI model by itself (it names ort, onnx, mlrt, ncnn, vsscale, vsmlrt, DPIR or
  ArtCNN) gets the same memory limits and the wait, but not the limit on the pieces: a large picture may not fit.
  The same goes for a filter script that calls `core.ort` itself instead of `ai_model`. A model loaded by another
  module that the script imports may not be recognised.
- Scripts cannot load the ncnn plugin themselves.

#### PyTorch models

**PyTorch models** in Settings, optional, installs PyTorch (for the processor), spandrel, ONNX and what they need
from PyPI into `<tools folder>/pytorch`: 170 MB downloaded, about 500 MB on disk. On Linux x64, PyTorch comes from
pytorch.org and the rest from PyPI: 263 MB downloaded, about 710 MB on disk. It needs the filter engine, and is not
there on macOS.

- A `.pth`, `.pt` or `.safetensors` model is converted to ONNX once, when first used (**Start**, the preview or
  **Edit code...**), on the processor. The file is at most 1 GB. The conversion uses at most half of the
  computer's memory (at least 4, at most 8 GB) and 10 minutes. On Linux it also leaves 3 GB of the system's memory
  free: it does not start, or ends, when it cannot.
- Files are opened as weights only: one that carries code, and a TorchScript file, are refused. spandrel must
  recognise the model's architecture.
- The converted model is used only if the graphics card gives about the same picture as PyTorch. Some
  architectures are drawn wrong by DirectML, and are refused. On Linux, a model that the card cannot load or draws
  wrong runs on the processor, slowly, with a note; it is refused only when the processor's picture is not PyTorch's
  either.
- Converted models are kept in the `models` folder beside the tools folder. It can be deleted: they are made
  again when needed. Code written from the rows uses the files in it, and stops working without them.

**TensorRT (optional, NVIDIA)**

**TensorRT** in Settings installs NVIDIA's own engine for AI models, under
[NVIDIA's licence](https://docs.nvidia.com/deeplearning/tensorrt/latest/reference/sla.html). Conversions then use
it where it is faster; the preview and code written from the rows stay on DirectML. It is Windows only.

- Needs a GeForce GTX 16 or RTX card, or a professional one of the same age or newer, a recent driver, and
  4.5 GB of free space. The download is about 2 GB.
- The first conversion with a model prepares it for the card and the picture size, which takes from one to a few
  minutes. That is kept, up to 2 GB in all, and done again after a driver update.
- A prepared model is tried on a picture of the video. It is used only when its picture is about the same as
  DirectML's and it is at least 1.2 times as fast. Otherwise, or when TensorRT fails, DirectML does the job and
  a note says why.
- Whole conversions measured on the RTX 4060, with HEVC on the card: a light x2 model from 1080p to 4K went from
  6.4 to 10.7 fps, a heavy one from 1024x576 from 0.34 to 0.48 fps. With x265 the encoder is often the limit, and
  the light one gained almost nothing.

### Your own script

**Edit code...**, there once the filter engine is installed, opens the code window, where a VapourSynth script of your
own takes the place of the filters from Denoise to Grain. Deinterlace, Deblock, Crop and Rotate still run before it; the
window names those that do. It starts from the selected videos' script, or from their rows written as code. Once a
script is used, the replaced rows are hidden and keep their values.

| In the code window | What it does |
| --- | --- |
| Run (Ctrl+Enter; Cmd+Enter on macOS) | Gives the code to the selected videos and shows its picture in the preview. With none selected, new videos get it |
| Open... | Loads a `.vpy` into the window |
| Save as... | Writes the text to a `.vpy` of your choice, outside the `scripts` folder |
| Back to the rows | Goes back to the rows and closes the window |

Ctrl+F (Cmd+F on macOS) finds text: Enter and Shift+Enter go to the next and previous match, Escape closes. An error in
the script is shown under the code, with its line marked. Running, finished and removed videos keep their code: a
finished one can take new code once the queue is over.

Each **Run** writes a code file in the `scripts` folder beside `settings.txt`, and the app never deletes those. A `.vpy`
of yours is run from where it is while its text is unchanged; once edited, a copy is run and your file stays as it is.
Only **Save as...** writes to it. Text not yet run is kept as a draft in the same folder. Closing the window with
changes asks whether to run, discard or keep editing, and a draft left behind is offered with **Restore** and
**Discard** the next time.

On the **Filters** tab, the script's row shows **Your code**, or the name of your file, with **Edit code...** and ×, which
goes back to the rows.

**A script is a program.** It runs with your permissions and is not sandboxed: only use ones you trust.
It runs after **Start**, and while the preview window is open. Opening or typing it runs nothing by
itself.

The script finds these names ready:

| Name | Meaning |
| --- | --- |
| `clip` | The video: YUV 4:2:0 at 16 bits, after deinterlace, deblock, crop and rotate |
| `vs`, `core` | VapourSynth |
| `gpu` | True with a usable NVIDIA GPU (CUDA) |
| `vulkan` | The filters that are faster with Vulkan than with CUDA, or than on the processor without an NVIDIA GPU: a set of `"bm3d"`, `"nnedi3"` and `"qtgmc"`, or empty |
| `cpu` | The filters that are faster on the processor than with CUDA: a set of `"dfttest"`, or empty |
| `full_height` | The height before the crop, once rotated |
| `par` | The pixel aspect, a `Fraction`; assign it if the script changes the shape of the pixels |
| `__file__` | The script's own path. Its folder is the current folder, so it can import modules beside it |
| `ai_model(clip, path, factor, half, tile, matrix)` | Runs an ONNX model; **Edit code...** fills it in, with `'model2'` last for a second model |
| `matrix`, `transfer` | The video's colour matrix, for `ai_model`, and its transfer (16 and 18 are HDR) |

`factor` is how many times the model enlarges; `half` is half precision (on Linux only on the card); `tile` is the largest
side of a piece, 0 for the whole picture (on Linux still at most 256). For example:
`clip = ai_model(clip, "/path/model.onnx", 2, False, 0, matrix)`.

The result is output 0 (`clip.set_output()`), or the `clip` variable without one. For example:

```python
clip = core.std.Crop(clip, top=2, bottom=2)
clip.set_output()
```

- The script must work on `clip`: audio, subtitles and chapters come from the source as always.
- The result must be YUV with a constant format, size and frame rate, even sizes of at least 64x64, the
  same colour space and range, and the same duration. The frame rate may change if the duration stays.
- With a new size and no `par`, square pixels are assumed, with a note.
- The text is read once at **Start** and used for every file of the queue. In the preview, **Reload**
  reads it again.
- An error in the script fails the job and is shown with its line.

**Limits**

- On Linux `ai_model` runs on the processor, with OpenVINO with `on='ov'` last, or on the graphics card with
  `on='card'` last: see [AI models on Linux](#ai-models-on-linux). In a script neither picture is compared with
  ONNX Runtime's on the processor, and without a usable card or OpenVINO the model runs there with no note.
- On Windows `ai_model` runs on the graphics card; with `on='ov'` last it runs on the processor, with OpenVINO,
  or with ONNX Runtime where the filter engine has no OpenVINO.
- Encoded video is always 4:2:0. The colour of 4:2:2 and 4:4:4 sources is reduced after deinterlacing and before
  the other filters. In interlaced video that is not deinterlaced and whose height is not divisible by 4 this can
  blur colour between the fields.

**Filter messages**

| Message | Meaning |
| --- | --- |
| The filters need VapourSynth: install it in Settings | A choice that needs the engine is set and the engine is not installed. Install it, or turn those filters off |
| The crop leaves no picture | A custom crop leaves less than 64 pixels in width or height. Make it smaller |
| The filters lost pictures (N of M) | The script gave N pictures where M were expected. The job fails |
| Filters: input: the decoder gives WxH instead of WxH | The decoder's picture size is not the probed one. The job fails |
| Automatic crop skipped: the length is unknown | No crop detection; the picture is not cropped |
| Inverse telecine skipped: the source is not 29.97 fps | The deinterlacing is left out for this source |
| The script is gone: NAME | The chosen script is not there any more. Use **Open...** in the code window to take another, or remove it |
| The model is gone: NAME | The chosen model is not there any more. Choose another or remove it |
| Update the filter engine in Settings | The engine was installed without the ONNX plugin |
| Install PyTorch models in Settings to use NAME | A `.pth`, `.pt` or `.safetensors` model needs [PyTorch models](#pytorch-models) |
| PyTorch models can only be used on Windows and Linux for now | On macOS, use an `.onnx` model |
| NAME carries code or is damaged and was not opened | The file is not only weights, or cannot be read |
| NAME is a TorchScript file, which is not supported | Use a file with the weights only |
| NAME is not a model Synmux knows. If its author has an .onnx file of it, choose that one | Not a picture model that spandrel recognises. Those that read several pictures are among them |
| NAME needs picture sizes Synmux does not give | The architecture needs square, larger or other multiple picture sizes |
| NAME needs too much memory to convert | The conversion reached its memory limit |
| NAME is over 1 GB once converted | Its weights, or the ONNX file made of them, are over 1 GB |
| NAME could not be converted | The conversion failed or took over 10 minutes |
| NAME changed during the conversion | Off Windows the file can be written while it is read: nothing is kept. Try again |
| NAME is over 1 GB | The model file is too large |
| There is not enough free disk space to convert NAME | It needs three times the file's size and 200 MB more |
| Filters: AI model: The model does not give the middle one of the pictures it reads | It would move the video in time: the model is refused |
| AI model: reads N pictures for each one | The model also looks at the pictures around the one it gives |
| Filters: AI model: The graphics card draws this model wrong | The card's picture is not PyTorch's: the converted model is not used. On macOS, Core ML's picture is not the processor's: the model is not used |
| Filters: AI model: The graphics card cannot run this model | The card cannot load or run the converted model |
| Filters: AI model: The converted model gives a wrong picture | On Linux, and on Windows without a DirectX 12 card, the processor's picture is not PyTorch's: the converted model is not used |
| Filters: AI model: The converted model cannot be run | On Linux, and on Windows without a DirectX 12 card, the processor cannot load or run the converted model |
| Filters: AI model: The converted model is damaged. Delete the models folder beside the tools folder | A kept file is not whole |
| AI model: runs on the processor, slowly | On Linux there is no card with Vulkan that can run this model, or the filter engine needs an **Update** in Settings; on Windows there is no DirectX 12 card: the processor runs it. Only short clips are practical. The job goes on |
| Filters: AI model: Not enough free memory for this model | On Linux, and on Windows without a DirectX 12 card, close other programs or use a lighter model. The queue stops |
| Filters: AI model: The graphics card cannot be used | On Linux, the card was there when the model was chosen but not when it ran. The queue stops |
| Filters: AI model: The graphics card failed: REASON | On Linux, the driver reported an error while the model ran. The queue stops |
| Filters: AI model: The model's engine crashed (signal N) | On Linux, the model's process was ended by a signal. The queue stops |
| Filters: AI model: The model took longer than N s for one piece | On Linux, and on Windows without a DirectX 12 card, one piece took longer than N seconds. The queue stops and nothing is tried again |
| Another AI model is already running in Synmux | On Linux, another model's process holds the lock. Wait for it to finish, then start again. The job fails |
| Scripts can use the graphics card for AI models only through ai_model() | On Linux, a script loaded the ncnn plugin itself, which is refused. Use `ai_model()` in the script |
| The graphics card failed in the filters. The processor was used. | The filters failed on the card and were run again on the processor. The job goes on, only slower |
| TensorRT could not be used with this model: REASON. DirectML was used. | See [AI model](#ai-model). The job goes on, only slower |
| The picture after the AI model would be over 16384 pixels a side. Put Resize before the model or choose one that enlarges less. | A model would give a picture that large. The job or preview fails |
| The enlarged picture is too big for this encoder. Choose a smaller Resize after the AI model or another encoder. | Over the graphics card encoder's limit |
| No filters on: both are the same | No filter is on, so the before and after pictures are identical (preview status line) |
| No picture at this position | The position is past the last picture, or the decoder gave none there (preview) |

## Preview

In the **Filters** tab, with a video encoder other than Copy, **Preview...** opens a
second window with one picture of the selected source, before and after the filters. It is disabled
while a job runs. Without a selected video that is re-encoded, the window says so. Dolby Vision
profile 5 is refused, as in a conversion. The "after" picture also shows [HDR to SDR](#hdr-to-sdr) and the burned-in subtitles.

The window follows the options of the main window: after a change, the picture is made again 0.25 s
after the last change. A move to another position starts at once, and the source's picture shows
first. The filter engine stays loaded between pictures, so the first one after a filter change takes
longer. On an RTX 4060 with a 1080p HEVC source, a move takes about 0.3 s with DFTTest and 0.6 s with
QTGMC. A script of your own is started again for each picture. This is not real-time playback.

- **Views:** Split (a draggable divider, before on the left), Before or After.
- **Crop:** shows the source with the four edges of the crop and what goes in the dark. The arrow keys
  move the white edge by 2 pixels, with Shift by 20; an arrow across it picks the edge on that side.
  Edges can also be dragged. Moving one sets the crop to Custom. It needs the filter engine and is
  not available with a script of your own.
- **Pick neutral:** click a spot of the picture that should have no color; [Color](#color) is set to match,
  and added if it is not in use. Escape cancels. It needs an up-to-date filtered picture and the filter engine,
  and is not available with a script of your own, a copied video or an HDR video.
- **Match picture...:** choose a picture whose colors the video should get; [Color](#color) is set to match,
  and **Match strength** shows until the color settings are changed in another way or the preview is closed. With the
  keyboard, Up, Down and Home move it outside the Crop view. It needs what Pick neutral needs, except that the filtered
  picture is not waited for.
- **Zoom:** Fit, 100% or 200%; drag to pan. At 100% each row of the after picture takes one screen
  pixel row, and with a resize the before picture is scaled to match.
- **Position:** the seek bar, **-1 s**, **<**, **>** and **+1 s**. Left and Right move one picture (outside the Crop view),
  Shift+Left and Shift+Right one second, Space swaps before and after. I and O set the [Trim](#trim) **Start** and
  **End** at the picture shown. After Tab, Space presses the focused button.
- **Reload** (with a script of your own): reads the script again after an edit made in another program.
- **While converting:** the window says "Paused while converting". While the run itself is paused the
  preview works, without TensorRT, and **Resume** ends a picture in progress. **Start** cancels a preview in
  progress and unloads its filter engine. An update started in Settings does the same ("Paused while
  updating").
- **Scope:** it shows the effect of the filters only, not the encoder's loss. Grain is
  random, so its exact pattern differs from the conversion. BM3D can differ by about 1
  level in 1023. With inverse telecine, the after picture is the one nearest in time.
- **Files:** temporary files go to the system temp folder and are removed, at the latest when the
  window closes; nothing is written next to the source.

## Filter engine

**Filter engine** in Settings (the gear) installs an isolated Python 3.14 with
VapourSynth, filter plugins and the ONNX plugin for AI models into `<tools folder>/filters`; on Linux also the ncnn
plugin, which runs them on the graphics card, and the OpenVINO plugin, which runs them on the processor (on Windows
only on a PC without a DirectX 12 card, a 78 MB download), each at a fixed version and SHA-256. Nothing is installed in or changed on the system. Only the
video filters that need VapourSynth use it; see [Video filters](#video-filters).

**Requirements**

- Windows x64, or Linux x64 with glibc 2.35 (Ubuntu 22.04) and `curl`, `tar` and `gzip`, or macOS on Apple silicon.
- On Windows and Linux, a processor with SSE4.2 and POPCNT (Intel since 2008, AMD since 2011). Without them the engine's row says
  so, with no **Install**, and nothing installs or updates it by itself. With AVX2 the filters are faster.
- FFmpeg in the tools folder: the self-test uses it.
- About 440 MB downloaded and 1 GB on disk on Windows. On Linux 490 MB and 1.15 GB with an NVIDIA driver, and
  250 MB and 750 MB without one, as the CUDA plugins are left out. With 3 GB free on the drive of the engine folder.
- On Windows, a tools folder path of at most 100 characters.

**Install**

Nothing is downloaded until **Install** is clicked. Then:

- Python comes from python.org, as the embeddable amd64 zip. On Linux it is the newest build of
  [python-build-standalone](https://github.com/astral-sh/python-build-standalone) on GitHub.
- pip and the packages come from PyPI. Packages are resolved with a dry run, and only those
  published at least 3 days earlier are used. They are installed with the SHA-256 hashes PyPI lists.
- On Windows, Microsoft's Visual C++ files come from PyPI too (`msvc-runtime`, a fixed version). They must match
  their SHA-256 and be signed by Microsoft, and they stay inside the engine's folder. SVT-AV1 and
  AviSynth+ get their own copy (see [Tool updates](#tool-updates)).
- `vapoursynth-vszip` is held below version 25 until vsjetpack supports it.
- Every download is checked against its published SHA-256 before it is used.
- The engine is built in a new folder and must pass a self-test. Only then does it become the
  engine in use. Only that one is kept: the old one is removed right after an update you clicked, and
  after an automatic one at the end of a run or the next start. A copy still in use is removed later.

**Vulkan**

With Vulkan, NNEDI3 (the anti-aliasing row and the one inside QTGMC) and BM3D need a 1.4 loader and driver; without
them BM3D uses CUDA or the processor, and NNEDI3 the processor. The rest of QTGMC always runs on the processor.

Without a usable NVIDIA GPU, the install also times BM3D, NNEDI3 and QTGMC with Vulkan against the processor. Those
at least 1.2 times as fast, with about the same picture, run with Vulkan, and the engine's row then says
**(Vulkan)**. With one, it times BM3D with Vulkan and DFTTest on the processor against CUDA, and QTGMC with Vulkan
against the processor, by the same rule, and the row still says **(GPU)**. If Vulkan fails at the first picture, BM3D
runs with CUDA instead and QTGMC on the processor; without an NVIDIA GPU, the rows' filters run on the processor. An
engine installed before this test, or with an older one, gets it at the next update check.

When the filters fail while they use the graphics card, at any picture, they start once more on the processor, with a
note. A script of your own does so only when its text has the word `gpu` or `vulkan` outside comments, or when QTGMC
uses the card: it then runs with `gpu` False and `vulkan` empty. An AI model alone has no processor fallback.

**Updates**

With **Update automatically** on (the default, setting `auto_update=1`), Synmux looks for updates
at start and when a run ends, at most once a day, and never during a run. An automatic check never
does the first install, and **Start** cancels a check that is running.

- On Linux, a new build of the same Python version alone is not an update.
- The engine's row says **Up to date** (with the days since the last check, after the first day),
  **Newer version skipped** or **Not checked yet**.
- **Update** installs the newest engine at once. It is hidden while the engine is up to date, was
  checked in the last day and **Update automatically** is on. It also retries a version that an automatic check skipped.
- A failed update leaves the current engine in place. Automatic attempts then wait 7 days.
- A version whose self-test failed is not retried by the automatic check.

To stop the automatic check, clear **Update automatically** in Settings, or set
`auto_update=0` in the settings file. The same switch covers the tool updates.

**Network**

The engine contacts python.org (on Linux and macOS GitHub) and PyPI only, with the system's `curl` and with pip. Behind a
proxy set `HTTPS_PROXY`. No video or file name is sent. The tools are updated from other sites:
see [Tool updates](#tool-updates).

**Messages**

| Message | Meaning |
| --- | --- |
| The filter engine needs 3 GB of free disk space | Free space on the drive of the engine folder is short |
| The Microsoft Visual C++ x64 runtime is needed | A program of the engine did not find a DLL: install the runtime, then try again |
| The tools folder path is longer than 100 characters | Move the tools folder to a shorter path |
| ffmpeg not found: it is needed to test the engine | Put FFmpeg in the tools folder |
| Behind a proxy, set HTTPS_PROXY | Added to a failed download message; set the variable and try again |

## Tool updates

**Tools** in Settings (the gear) keeps the command-line tools current. It has
**Update automatically** (on by default, setting `auto_update=1`) and **Update all**, which updates
every installed tool now and installs none. Beside them a
summary says whether everything is up to date, how many updates are available or skipped, or how
many tools were not checked yet. After an update, its result takes the place of the summary.
A dot shows on the gear when an update is available, in the warning colour when x265 is for another
processor, which the summary then says.

Each tool has a line with its version and, when there is something to say, its state: a version
**available**, a version **skipped**, **For another processor** (see below), or **Not checked yet**. A tool
that is up to date shows only its version: the line above the list says so. A line has **Update** only when there is something to
do, or **Install** when the tool is missing.

Covered: FFmpeg, MKVToolNix, x264, x265, SVT-AV1, NVEncC, VCEEncC, QSVEncC, qaac, opusenc, dovi_tool,
hdr10plus_tool, and AviSynth+ and BestSource for `.avs` scripts.

Sources: FFmpeg from [FFmpeg-Builds](https://github.com/FFmpeg-Builds/FFmpeg-Builds) releases, x264 and x265
from Patman86's builds, SVT-AV1 from 5fish, NVEncC, VCEEncC and QSVEncC from rigaya, qaac from nu774,
dovi_tool and hdr10plus_tool from quietvoid,
and AviSynth+ and BestSource from their projects, all on GitHub.
MKVToolNix comes from [mkvtoolnix.download](https://mkvtoolnix.download). opusenc comes from
[synmux-tools](https://github.com/Trick230/synmux-tools), built and tested there from the official code of each
libopus release, for Windows and Linux. Its version is that of its libopus.

On Linux, x264, x265, SVT-AV1 and AviSynth+ come from synmux-tools too: the same projects' releases, built and tested there because they publish nothing for Linux, or only
for the newest systems. One x265 serves every processor. MKVToolNix is the project's own AppImage, unpacked: it needs
no FUSE. BestSource comes with the filter engine. qaac is the Windows program, run in Wine. On Linux its **Install**
also fetches a portable Wine, the 11.23 build of [Kron4ek/Wine-Builds](https://github.com/Kron4ek/Wine-Builds) (about
100 MB, checked against a SHA-256 that Synmux holds), into `tools/qaac/wine-11.23` with a Wine folder of its own
(about 800 MB together). It needs no `wine` or `unzip` from the package manager and does not update itself: a newer
Wine comes with a newer Synmux. If it cannot be set up, a `wine` that is installed is used. A qaac that already runs in
the system's Wine keeps doing so. Synmux uses its own
tools. Only with less than 1 GB free on the drive of the tools folder, too little to install them, is a tool the
system has (except SVT-AV1) used until **Install Synmux's** is clicked. On macOS the system's
(except SVT-AV1 and AviSynth+) are used, whatever the free space, for the tools that are not in the folder.

On macOS there is no qaac and no NVEncC, VCEEncC or QSVEncC, and BestSource comes with the filter engine. FFmpeg, x264,
x265, opusenc and AviSynth+ are to come from synmux-tools, which has not published them for the Mac yet: until then
their **Install** finds nothing, and the ones installed with Homebrew are used, except AviSynth+: `.avs` scripts do not open there yet. The others come
from their own projects.

**Processor**

- x265 is fetched for the processor: the AVX2 clang build (with BMI2 and FMA), else the AVX clang build,
  else the plain x64 gcc build.
- SVT-AV1 needs AVX2. Without it nothing is fetched, its line says so when it is missing, and the Output
  page warns when it is chosen.
- One tools folder is meant for one kind of processor. Moved to another, the x265 that Synmux installed
  follows it (your own file is never touched):
  - On a processor that cannot run it, its line says **For another processor**. **Update automatically**
    replaces it at once, with the same or another version, and **Update** does it by hand. Offline, the
    old one stays and Synmux tries again. A conversion with it stops before any work when the build it was
    fetched for is recorded.
  - On a processor that could run a faster build, the daily check fetches that one as any update (at most
    every 7 days), never an older version.
  - An x265 installed by an older Synmux has no build recorded: without AVX2 it is fetched again once.

**Checks**

- At most once a day (except for an x265 that cannot run here), when the app opens or a run ends, and
  never during a conversion.
- FFmpeg is updated at most every 30 days, the others every 7.
- The automatic check uses a version only 3 days after it was published. A click takes the newest at once;
  if it cannot be downloaded whole or does not pass its self-test, the newest that is 3 days old is tried, when
  that is newer than the one installed.

**Installing**

- Each download's SHA-256 is checked against the published one. MKVToolNix's signature is checked too.
  Its Linux build has neither: it is checked against the SHA-1 its site publishes.
- SVT-AV1, AviSynth+, dovi_tool and hdr10plus_tool need Microsoft's Visual C++ files, so they bring them in their own folder: the
  same ones the filter engine uses, signed by Microsoft. An older install gets them on a PC without the
  Visual C++ runtime. If they cannot be fetched and Windows has that runtime, the tool is installed without them.
- The archive is unpacked into a new folder inside the tool's folder, and must pass a self-test with the
  app's own arguments. Then it is used. qaac without Apple's files skips the conversion test.
- If the self-test fails, the version in use stays. The automatic check waits 7 days and does not
  try that version again. With no SVT-AV1 at all, the newest of the previous series (2.3 before 4.3) is tried instead.
- **Update all** leaves a skipped version out too. The tool's own **Update** tries it again.
- When a tool cannot be found at its source, Settings says so instead of the summary.
- Only the version in use is kept. The old copy is removed right after an update you clicked, and
  after an automatic one at the end of a run or the next start. A copy still in use is removed later.
  While your own file is in use, updates already installed stay. An old qaac also stays while its
  `QTfiles64` holds files that the shared folder lacks.

**Your files**

- Your own files are never changed or deleted. Updates live beside your own file, in the tool's folder.
  The older layout, with an `updates` folder, still works.
- An FFmpeg of your own must be version 7.1 or newer: encoding audio needs it.
- A file you put in the tools folder by hand is used, unless it is an x265 that this processor cannot
  run and an update is installed. If it reports an older version than the update, the next check puts
  the update back.

**Missing tools**

- While FFmpeg or MKVToolNix is missing, or an encoder, dovi_tool or hdr10plus_tool is and no file is in
  the list, the main page shows **Install tools** in place of **Start**: it does what **Update all** does,
  and installs the missing tools (except qaac, AviSynth+ and BestSource), with NVEncC, VCEEncC and
  QSVEncC for the graphics the PC has. One of these three that fails its test (driver, too old a card) is
  reported, and the others are still installed. They do not by themselves bring the button up. Without
  dovi_tool or hdr10plus_tool a conversion still runs, without that data, and a note says so.
- A missing tool shows **Install**. qaac also needs Apple's DLLs, which Synmux does not bring: its line
  says **Needs Apple's files**. **Get iTunes** downloads Apple's installer in the browser, **Choose installer...**
  takes the files out of it without installing it (it needs 1 GB of free space for a moment), and **Open folder**
  opens `tools/qaac/QTfiles64`, where they go (see [README](../README.md#apples-files-for-aac)). When Downloads
  holds an `iTunes64Setup*.exe` over 50 MB, **Use the one in Downloads** takes the newest one; nothing is read from it
  before the click, and it is never run. On Windows it must be signed by Apple; elsewhere nothing checks that, so
  the line shows its path, size and date.
- On Linux, a qaac with no Wine to run in says **Needs Wine**, and its **Update** fetches it.
- VCEEncC and QSVEncC show **Install** only with the graphics they are for; without them, their line
  says what is needed. **Install tools** and their own **Install** add them. After that they are updated
  like the rest.
- AviSynth+ and BestSource are optional: only their own **Install** adds them, AviSynth+ first. After that
  they are updated like the rest.
- qaac is optional in the same way: only its own **Install** adds it.
- An `opusenc.exe` you put in the `opus` folder by hand is used like any other file of your own.
- Install and updates need 1 GB free on the drive of the tools folder; setting up Wine on Linux needs 1.5 GB.

**Network**

Downloads go to GitHub (its API and its release downloads) and to mkvtoolnix.download
(and to PyPI for the Visual C++ files), through the system's `curl.exe`. Behind a proxy set `HTTPS_PROXY`. No video or file name is sent.

To be fully offline, clear **Update automatically** and do not click **Update** or **Install**.

## Settings and environment

The options are saved when the window closes, as a `key=value` text file. Unknown keys and invalid
values fall back to the defaults.

The file is `settings.txt` beside `synmux.exe`, with the profiles' `profiles.txt` next to it, so
copying the folder takes both along. To move to a new version, replace `synmux.exe` and `synmux-cli.exe`
in the same folder, or copy `settings.txt`, `profiles.txt` and the `scripts` folder to the new one. That folder,
beside `settings.txt`, holds the code files of [your own script](#your-own-script) and the drafts of code not run. The
app never deletes a code file.

When there is no `settings.txt` beside the exe, one is made there, and the files in
`%APPDATA%\Synmux` (else `$XDG_CONFIG_HOME/synmux` or `~/.config/synmux`) are copied with it; those
stay as they were. That older place is used instead when the files cannot be copied beside the exe
(a folder that cannot be written) and when the exe runs from the temporary folder, as from inside a
zip or an AppImage. A Synmux installed on Linux (under `/usr`, `/opt` or `/nix`) uses it too, unless there is
a `settings.txt` beside the program. Once `settings.txt` is beside the exe, that place is used even if the folder cannot be written,
and changes are then not saved. A settings file that cannot be read is left as it is, with a
message, and nothing is saved over it.

| Variable | Effect |
| --- | --- |
| `SYNMUX_TOOLS` | Folder with the tools; wins over every other place |
| `SYNMUX_SETTINGS` | Settings file to use, instead of the one above; nothing is copied |
| `SYNMUX_SCHEME` | `light` or `dark`; otherwise the system's theme |
| `SYNMUX_TOOLCHAIN` | Build only: the toolchain folder used by `build.ps1` |
| `HTTPS_PROXY` | Read by `curl.exe` and pip, for the filter engine's and the tool updates' downloads behind a proxy |

### The saved list

The list of sources is kept in `queue.json` beside the settings file, so it is back after the window is
closed, a crash or a power cut. It is saved a second after a change and whenever a source changes state:
each source with its options, tracks, external files, trim, order and state. Finished sources and the
ones a watched folder added are not saved.

On the next start nothing is selected and nothing starts by itself. A source that was being converted is
waiting again, from the beginning. A source that cannot be found (also on a drive that is not plugged in)
stays in the list and says so, as does one with a missing external file. If a source file changed, its
options are kept, its tracks and trim go back to the defaults and the row says so. A script source is
only run when you click it or press Start.

A damaged `queue.json` is renamed to `queue.json.bad` (then `.bad2`, and so on). One written by a newer
version, or one that cannot be read, is left as it is and the list is not saved. A second Synmux open at
the same time neither loads nor saves the list, and says so.

A conversion works in a `.synmux-...` folder inside the output folder. If Synmux was killed, the next
start removes that folder, but only when it is the one noted in the list and its `synmux-owner` file
shows it is Synmux's own and no longer in use. Any other folder is left alone.

### Tools layout

Synmux looks for the tools in the first of these: `$SYNMUX_TOOLS`, a `tools` folder next to the exe,
or `runtime/tools` in any parent folder of the exe. On Linux, a Synmux that is installed (under `/usr`, `/opt`
or `/nix`) or in an AppImage uses `$XDG_DATA_HOME/synmux/tools` or `~/.local/share/synmux/tools` instead of the
last, and so does one in a folder that cannot be written when there is none of these.

```text
tools/
├── ffmpeg/ffmpeg.exe
├── mkvtoolnix/mkvmerge.exe, mkvextract.exe
├── x264/x264.exe
├── x265/x265.exe
├── svtav1/SvtAv1EncApp.exe
├── nvencc/NVEncC64.exe          for NVIDIA graphics
├── vceencc/VCEEncC64.exe        for AMD graphics
├── qsvencc/QSVEncC64.exe        for Intel graphics
├── qaac/qaac64.exe, QTfiles64/  QTfiles64 holds Apple's files
├── opus/opusenc.exe
├── dovi_tool/dovi_tool.exe      to keep Dolby Vision
├── hdr10plus_tool/hdr10plus_tool.exe  to keep HDR10+
├── avisynth/AviSynth.dll        optional, for .avs scripts
├── bestsource/BestSource.dll    optional, so that .avs scripts can open videos
├── scripts/                 made by the app while it reads a .avs script
└── filters/                 the optional filter engine, installed from Settings
```

On Linux the names have no `.exe`, the encoders for graphics cards are `nvencc`, `vceencc` and `qsvencc`, and
AviSynth+ is `libavisynth.so`. Only qaac keeps `qaac64.exe`, which runs in Wine, and BestSource is the filter engine's.

The older layout (`mkvtools`, `Video`, `Audio`, `updates`) still works.

## Testing

```pwsh
./build.ps1 test                        # everything
./build.ps1 test --test pipeline        # end to end, with the real tools
./build.ps1 test --test pipeline -- --ignored --nocapture   # GPU and speed measurements
./build.ps1 test --test engine          # filter engine, with fake tools and no network
./build.ps1 test --test updates         # tool updates, with fake downloads
./build.ps1 test --test cli             # the command line, with the real tools
./build.ps1 test --test tensorrt        # the TensorRT install, with fake tools
./build.ps1 test --test pytorch         # the PyTorch models install, with fake tools
./build.ps1 test --test engine -- --ignored --nocapture     # real install, about 440 MB download
```

On Linux, `cargo test` takes the same arguments; `--test updates_linux` has the tool updates of its own there.

The pipeline tests generate their own clips with FFmpeg and need the tools in place. A test whose
tool or GPU is missing is skipped.

`packaging/linux/build.sh` makes the Linux packages in `build/package/linux/out`: `.deb`, `.rpm`, pacman, AppImage,
`tar.gz` and the `PKGBUILD` for the AUR. The Flatpak in `packaging/flatpak` packs the same programs. The workflow
`linux.yml` runs both and tests every package in clean containers; it publishes nothing. `packaging/macos/build.sh` makes
the macOS app, which `macos.yml` builds and tests. In the AppImage, `--cli` as
the first argument runs `synmux-cli`. The Flatpak has no **When done** choices to sleep or shut down, as its sandbox
has not the system's services. AAC has not been tested in the Flatpak.

The `drive` cargo feature, off in normal builds, plays a script of input into the window for
automated interface checks; `crates/synmux/src/app/drive.rs` lists its steps.

## Source layout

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
