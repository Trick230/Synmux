use std::process::Command;
use std::sync::Mutex;

use synmux_core::media::model::*;
use synmux_core::filters::preview::{Before, Picture, Request};
use synmux_core::convert::run::{preview, Control, Kept};

use crate::support::*;

/// The folder of the one filter process that stays: the same folder is the same process.
fn kept_folder() -> String {
    let mut all = temp_folders();
    assert_eq!(all.len(), 1, "{all:?}");
    all.remove(0)
}

#[test]
fn a_preview_without_filters_shows_the_same_twice() {
    let Some(c) = ctx("preview_plain", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    // the first picture, one in the middle and the last
    for frame in [0, 30, 47] {
        let s = shown(&c, &request(&c, &src, Filters::default(), frame));
        let before = s.before.unwrap();
        assert_eq!((before.width, before.height, before.bgra.len()), (320, 180, 320 * 180 * 4));
        assert_eq!((s.after.width, s.after.height, s.kept), (320, 180, [0; 4]));
        assert!(before.bgra == s.after.bgra, "picture {frame} differs");
    }
    let mut r = request(&c, &src, Filters::default(), 30);
    let one = shown(&c, &r).after.bgra;
    r.frame = 31;
    r.before = false;
    let next = shown(&c, &r);
    assert!(next.before.is_none() && next.after.bgra != one);
}

#[test]
fn a_preview_of_a_late_video_shows_the_same_twice() {
    let Some(c) = ctx("preview_late", &[]) else { return };
    let video = filter_clip(&c, PREVIEW_CLIP, &["-qp", "0"]);
    let src = c.dir.join("late.mkv");
    // the audio starts the file, the video half a picture later; only a stream copy keeps that offset
    ff(&c.t, &[&"-itsoffset", &"0.021", &"-i", &video, &"-f", &"lavfi", &"-i", &"sine=duration=2", &"-map", &"0:v", &"-map", &"1:a",
        &"-c:v", &"copy", &"-c:a", &"flac", &src]);
    let s = shown(&c, &request(&c, &src, Filters::default(), 30));
    assert!(s.before.unwrap().bgra == s.after.bgra, "before and after are different pictures");
}

#[test]
fn a_preview_past_the_end_says_so() {
    let Some(c) = ctx("preview_end", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let none = synmux_core::filters::preview::Error::Failed("No picture at this position".into());
    let mut r = request(&c, &src, Filters::default(), 48);
    assert_eq!(previewed(&c, &r, &Control::new()).err(), Some(none));
    // a length that promises more than the track holds
    r.duration = 10.0;
    for frame in [50, 100] {
        r.frame = frame;
        let e = previewed(&c, &r, &Control::new()).err();
        assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("No picture at this position".into())), "{frame}");
    }
}

#[test]
fn a_filtered_preview_past_the_end_says_so() {
    let Some(c) = filter_ctx("preview_end_filtered") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let mut r = request(&c, &src, Filters { crop: Crop::Custom, crop_px: [2, 2, 2, 2], ..Filters::default() }, 100);
    r.duration = 10.0;
    let e = previewed(&c, &r, &Control::new()).err();
    assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("No picture at this position".into())));
}

#[test]
fn a_cancelled_preview_is_not_a_failure() {
    let Some(c) = ctx("preview_cancel", &[]) else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let ctl = Control::new();
    ctl.cancel();
    let e = previewed(&c, &request(&c, &src, Filters::default(), 10), &ctl).err();
    assert_eq!(e, Some(synmux_core::filters::preview::Error::Cancelled));
}

#[test]
fn a_preview_shows_what_the_filters_do() {
    let Some(c) = filter_ctx("preview_filters") else { return };
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let crop = Filters { crop: Crop::Custom, crop_px: [2, 10, 4, 20], ..Default::default() };
    let s = shown(&c, &request(&c, &src, crop, 20));
    assert_eq!((s.after.width, s.after.height, s.kept), (314, 150, [2, 10, 4, 20]));
    let denoise = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    for frame in [20, 47] {
        let s = shown(&c, &request(&c, &src, denoise.clone(), frame));
        assert_eq!((s.after.width, s.after.height), (320, 180));
        assert!(s.after.bgra != s.before.unwrap().bgra, "picture {frame} is not denoised");
    }
}

#[test]
fn a_preview_jump_in_the_kept_process_changes_nothing() {
    let Some(c) = filter_ctx("preview_kept") else { return };
    let film = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let tape = c.dir.join("tape.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"testsrc2=size=320x240:rate=24000/1001:duration=4,noise=alls=4:allf=t,telecine", &"-c:v", &"libx264", &"-crf", &"12",
        &"-flags", &"+ilme+ildct", &"-pix_fmt", &"yuv420p", &tape]);
    let dfttest = Filters { denoise: Denoise::Dfttest, denoise_strength: 80, ..Default::default() };
    let nlmeans = Filters { denoise: Denoise::Nlmeans, denoise_strength: 20, ..Default::default() };
    let sized = Filters { crop: Crop::Custom, crop_px: [2, 10, 4, 20], height: 120, ..dfttest.clone() };
    let ivtc = Filters { deint: Deint::Ivtc, ..Default::default() };
    let kept = Kept::default();
    let mut folders = Vec::new();
    for (src, f) in [(&film, dfttest), (&film, nlmeans), (&film, sized), (&tape, ivtc)] {
        let single = one_shot(&c, &f);
        let mut same = Vec::new();
        for frame in [36, 12, 36, 47] {
            let got = with(&c, &request(&c, src, f.clone(), frame), &kept, &Control::new()).unwrap();
            same.push(kept_folder());
            let want = shown_beside(&c, &request(&c, src, single.clone(), frame));
            assert!(got.after.bgra == want.after.bgra, "{f:?}: picture {frame} differs");
            assert!(got.before.unwrap().bgra == want.before.unwrap().bgra);
        }
        same.dedup();
        assert_eq!(same.len(), 1, "a jump started another process");
        folders.append(&mut same);
    }
    folders.dedup();
    assert_eq!(folders.len(), 4, "other filters need another process");
    drop(kept);
    assert_eq!(temp_folders(), [""; 0]);
    assert_eq!(processes_naming(&folders[3]), "");
}

/// A preview while another one's process stays.
fn shown_beside(c: &Ctx, r: &Request) -> Both {
    with(c, r, &Kept::default(), &Control::new()).unwrap_or_else(|e| panic!("preview: {e:?}"))
}

#[test]
fn the_kept_process_outlives_a_cancel_and_the_end_and_is_replaced_when_it_breaks() {
    let Some(c) = filter_ctx("preview_kept_ends") else { return };
    let src = filter_clip(&c, &format!("{PREVIEW_CLIP},noise=alls=4:allf=t"), &[]);
    let f = Filters { denoise: Denoise::Dfttest, denoise_strength: 80, ..Default::default() };
    let mut r = request(&c, &src, f, 30);
    let want = shown(&c, &r).after.bgra;
    let kept = Kept::default();
    let right = |r: &Request| with(&c, r, &kept, &Control::new()).unwrap().after.bgra == want;
    assert!(right(&r));
    let first = kept_folder();

    // cancelled once the source's picture is there, while the filtered one is made
    for frame in [10, 20, 40] {
        let ctl = Control::new();
        let there = Request { frame, ..r.clone() };
        let e = preview(&c.t, &there, &kept, &|_| ctl.cancel(), &ctl).err();
        assert_eq!(e, Some(synmux_core::filters::preview::Error::Cancelled));
        assert!(right(&r), "the picture after a cancel is wrong");
    }
    assert_eq!(kept_folder(), first, "a cancel ended the process");
    // ended under a picture that nobody cancelled: it is made the one-shot way, or by a new process
    assert!(preview(&c.t, &r, &kept, &|_| kept.end(), &Control::new()).unwrap().after.bgra == want);
    assert!(right(&r));
    let first = kept_folder();
    r.duration = 10.0;
    for before in [true, false] {
        let e = with(&c, &Request { frame: 100, before, ..r.clone() }, &kept, &Control::new()).err();
        assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("No picture at this position".into())));
        assert!(right(&r), "the picture after the end is wrong");
    }
    assert_eq!(kept_folder(), first, "the process did not stay");

    #[cfg(not(windows))]
    for (id, _) in ids_naming(&first).iter().filter(|(_, name)| name == "python.exe") {
        assert!(Command::new("kill").arg("-9").arg(id.to_string()).status().unwrap().success());
    }
    #[cfg(windows)]
    let kill = format!("Get-CimInstance Win32_Process | Where-Object {{ $_.Name -eq 'python.exe' -and $_.CommandLine -like '*{first}*' }} | ForEach-Object {{ Stop-Process -Force -Id $_.ProcessId }}");
    #[cfg(windows)]
    assert!(Command::new("powershell").args(["-NoProfile", "-Command", &kill]).status().unwrap().success());
    assert!(right(&r), "no picture after the process broke");
    assert_ne!(kept_folder(), first);
    kept.end();
    assert_eq!(temp_folders(), [""; 0]);
}

#[test]
fn the_picture_before_the_filters_does_not_need_them() {
    let Some(c) = filter_ctx("preview_early") else { return };
    let src = filter_clip(&c, PREVIEW_CLIP, &[]);
    let want = shown(&c, &request(&c, &src, Filters::default(), 30)).after.bgra;
    let early = Mutex::new(None);
    let f = Filters { crop: Crop::Custom, crop_px: [0, 80, 0, 80], ..Default::default() };
    let e = preview(&c.t, &request(&c, &src, f, 30), &Kept::default(), &|b: Before| *early.lock().unwrap() = Some(b.picture.bgra), &Control::new()).err();
    assert_eq!(e, Some(synmux_core::filters::preview::Error::Failed("The crop leaves no picture".into())));
    assert!(early.into_inner().unwrap() == Some(want));
}

/// Whether the picture has something bright, as `bright` has it.
fn white(p: &Picture) -> bool {
    p.bgra.chunks(4).any(|x| x[..3].iter().all(|&v| v > 160))
}

#[test]
fn a_preview_draws_the_burned_subtitles() {
    let Some(c) = ctx("preview_burn", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let srt = c.dir.join("a.srt");
    std::fs::write(&srt, "1\n00:00:02,000 --> 00:00:04,000\nHHHH\n").unwrap();
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&video, &srt])));
    for (frame, on) in [(47, false), (48, true), (95, true), (96, false)] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        let plain = shown(&c, &request(&c, &j.media.path, Filters::default(), frame));
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert!(got.before.unwrap().bgra == plain.before.unwrap().bgra, "{frame}: drawn before");
        assert_eq!(white(&got.after), on, "{frame}");
        let differ: Vec<usize> = got.after.bgra.chunks(4).zip(plain.after.bgra.chunks(4)).enumerate().filter(|(_, (a, b))| a != b).map(|(n, _)| n).collect();
        assert_eq!(!differ.is_empty(), on, "{frame}");
        // only the text at the bottom
        assert!(differ.iter().all(|&n| n / 320 > 120), "{frame}");
    }
    // a failure leaves the picture, with its reason
    let mut bad = j.clone();
    bad.media.tracks[1].codec = "eia_608".into();
    let mut gone = with_external(&c, &video, &srt);
    gone.media.tracks[1].file = Some(c.dir.join("gone.srt"));
    for (job, why) in [(bad, "Track 2 cannot be burned in: eia_608"), (gone, "Track 2 cannot be burned in: ")] {
        let (got, notes) = drawn(&c, &burn_request(&c, &job, Filters::default(), 60), &Kept::default());
        assert!(!white(&got.after));
        assert!(notes.iter().any(|n| n.starts_with(why)), "{notes:?}");
    }
    assert!(temp_folders().is_empty());
}

#[test]
fn a_preview_draws_burned_picture_subtitles() {
    let Some(c) = ctx("preview_burn_pgs", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 40.0);
    // the line ends long after what is read for the picture
    let j = burning(job(&c, &pictured(&c, &video, "long", &pgs(&[(2.0, 30.0)]), "copy")));
    for (frame, on) in [(47, false), (48, true), (600, true), (730, false)] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert_eq!(white(&got.after), on, "{frame}");
    }
}

#[test]
fn a_preview_draws_the_burned_subtitles_of_a_source_that_starts_late() {
    let Some(c) = ctx("preview_burn_start", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 90.0);
    let src = muxed(&c, "src.mkv", &[&video, &ass_file(&c, "a.ass", "Arial", &[(75.0, 77.0, BOX)])]);
    let late = c.dir.join("late.mkv");
    ff(&c.t, &[&"-i", &src, &"-map", &"0", &"-c", &"copy", &"-output_ts_offset", &"100", &late]);
    let j = burning(job(&c, &late));
    assert!(j.media.start > 99.0, "{}", j.media.start);
    for (frame, on) in [(120, false), (1799, false), (1800, true), (1847, true), (1848, false)] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert_eq!(white(&got.after), on, "{frame}");
    }
}

#[test]
fn a_filtered_preview_draws_the_burned_subtitles_where_the_encode_does() {
    let Some(c) = filter_ctx("preview_burn_filtered") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let ass = ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)]);
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&video, &ass])));
    let crop = Filters { crop: Crop::Custom, crop_px: [0, 10, 0, 10], ..Default::default() };
    // inverse telecine: picture 48 of what comes out is the source's 60th
    let tape = c.dir.join("tape.mkv");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"color=c=0x303030:s=320x240:r=24000/1001:d=6,telecine=pattern=23", &"-c:v", &"libx264", &"-preset", &"ultrafast", &"-pix_fmt", &"yuv420p", &"-flags", &"+ilme+ildct", &"-x264-params", &"tff=1", &tape]);
    let taped = burning(job(&c, &muxed(&c, "tape-subs.mkv", &[&tape, &ass])));
    let ivtc = Filters { deint: Deint::Ivtc, ..Default::default() };
    let twice = own_script(&c, "twice.vpy", "clip = core.std.Interleave([clip, clip])\nclip.set_output()\n");
    let kept = Kept::default();
    for (j, f, frames) in [(&j, &crop, [47, 48]), (&taped, &ivtc, [59, 60]), (&j, &twice, [47, 48])] {
        for (frame, on) in frames.into_iter().zip([false, true]) {
            let (got, notes) = drawn(&c, &burn_request(&c, j, f.clone(), frame), &kept);
            assert!(notes.is_empty(), "{f:?} {frame}: {notes:?}");
            assert_eq!(white(&got.after), on, "{f:?} {frame}");
            if f.crop == Crop::Custom {
                assert_eq!((got.after.height, got.kept), (160, [0, 10, 0, 10]));
            }
        }
    }
}

#[test]
fn a_preview_draws_a_line_from_before_the_video_starts() {
    let Some(c) = ctx("preview_burn_video_late", &["x264"]) else { return };
    let video = dark(&c, "video.mkv", 12.0);
    let audio = c.dir.join("audio.mka");
    ff(&c.t, &[&"-f", &"lavfi", &"-i", &"anullsrc", &"-t", &"20", &"-c:a", &"flac", &audio]);
    let ass = ass_file(&c, "a.ass", "Arial", &[(3.0, 9.0, BOX)]);
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&"--sync", &"0:8000", &video, &audio, &ass])));
    let (out, _) = done(run(&c, &j, &x264_opts(&c.dir.join("out")), &[]));
    let encoded: Vec<u64> = bright(&c, &out).iter().map(|p| p.0).collect();
    assert!(encoded.contains(&144), "{encoded:?}");
    for frame in [48, 144] {
        let (got, notes) = drawn(&c, &burn_request(&c, &j, Filters::default(), frame), &Kept::default());
        assert!(notes.is_empty(), "{frame}: {notes:?}");
        assert_eq!(white(&got.after), encoded.contains(&frame), "{frame}");
    }
}

#[test]
fn a_turned_preview_places_the_burned_subtitles_as_the_encode_does() {
    let Some(c) = filter_ctx("preview_burn_turned") else { return };
    let video = dark(&c, "video.mkv", 6.0);
    let ass = ass_file(&c, "a.ass", "Arial", &[(2.0, 4.0, BOX)]);
    let j = burning(job(&c, &muxed(&c, "src.mkv", &[&video, &ass])));
    let turned = Filters { rotate: Rotate::Right, crop: Crop::Custom, crop_px: [40, 0, 0, 20], ..Default::default() };
    // a script that changes the shape has the lines fitted to what comes out of it
    let narrow = own_script(&c, "narrow.vpy", "clip = core.std.Crop(clip, left=120)\nclip.set_output()\n");
    for (dir, f, said) in [("turned", turned, ""), ("narrow", narrow, "changed the picture's shape")] {
        let (out, _) = done(run(&c, &j, &filter_opts(&c.dir.join(dir), f.clone()), &[]));
        let (got, notes) = drawn(&c, &burn_request(&c, &j, f, 60), &Kept::default());
        assert_eq!(notes.iter().any(|n| n.contains("changed the picture's shape")), !said.is_empty(), "{notes:?}");
        let p = got.after;
        let lit: Vec<(u32, u32)> = p.bgra.chunks(4).enumerate().filter(|(_, x)| x[..3].iter().all(|&v| v > 128)).map(|(n, _)| (n as u32 % p.width, n as u32 / p.width)).collect();
        let (xs, ys) = (lit.iter().map(|x| x.0), lit.iter().map(|x| x.1));
        let shown = [xs.clone().min(), ys.clone().min(), xs.max(), ys.max()].map(|v| v.expect("nothing drawn"));
        let encoded = box_of(&c, &out, 60);
        assert!(shown.iter().zip(encoded).all(|(&a, b)| a.abs_diff(b) <= 2), "{dir}: {shown:?} {encoded:?}");
    }
}
