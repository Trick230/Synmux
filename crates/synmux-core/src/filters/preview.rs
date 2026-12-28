// The before/after preview of one picture: what is asked for, what comes back and the numbers between.
// Pure logic: no process is started here (run::preview does that).
use std::ffi::OsString;
use std::path::PathBuf;

use crate::convert::encode;
use crate::media::model::{Filters, Media, VideoInfo};

/// Why there is no picture for a position the source does not have.
pub const NO_PICTURE: &str = "No picture at this position";

pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub path: PathBuf,
    pub index: u32,
    pub video: VideoInfo,
    pub duration: f64,
    pub filters: Filters,
    pub ten_bit: bool,
    /// In source pictures.
    pub frame: u64,
    /// What an automatic crop found before; None: not looked for yet.
    pub crop: Option<Option<[u32; 4]>>,
    /// False: the caller still has it.
    pub before: bool,
    /// The source as listed, when one of its subtitle tracks is burned in (`Track::burn`).
    pub burn: Option<Media>,
    /// The job's added files, for the fonts among them.
    pub fonts: Vec<PathBuf>,
}

/// The picture before the filters, which is ready first.
pub struct Before {
    pub picture: Picture,
    /// The source's display aspect; None: square pixels.
    pub dar: Option<(u32, u32)>,
}

pub struct Shown {
    pub after: Picture,
    /// Left, top, right, bottom taken off by the crop, in pixels of the turned source.
    pub kept: [u32; 4],
    /// To pass back next time.
    pub crop: Option<Option<[u32; 4]>>,
    pub notes: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    Cancelled,
    Failed(String),
}

/// How many pictures there are on each side of the wanted one, for the filters that look around.
const LEAD: u64 = 8;

/// The source pictures to run through the filters for `frame`: the first, how many, and where the wanted
/// picture is in what comes out.
/// `ratio`: filtered pictures per source picture, in lowest terms.
pub fn window(frame: u64, ratio: (u32, u32)) -> (u64, u64, u64) {
    // a rate change works on groups (inverse telecine: of five); one too long to read is ignored
    let group = if ratio.1 > 60 { 1 } else { ratio.1 as u64 };
    let lead = LEAD.next_multiple_of(group);
    let first = frame.saturating_sub(lead) / group * group;
    let count = frame - first + lead + 1;
    // `first` may lie between two filtered pictures when the group is ignored
    let (n, d) = (ratio.0 as u64, ratio.1 as u64);
    let (from, to) = ((first * n).div_ceil(d), ((first + count) * n).div_ceil(d));
    (first, count, (frame * n / d).saturating_sub(from).min((to - from).saturating_sub(1)))
}

/// How many pictures there are (at least 1).
pub fn frames(duration: f64, fps: f64) -> u64 {
    ((duration * fps).round() as u64).max(1)
}

/// The matrix the source's pictures are turned into RGB with.
pub fn matrix(v: &VideoInfo) -> u8 {
    encode::effective_color(v).matrix.filter(|n| *n != 0 && *n != 2).unwrap_or(if v.height > 576 || v.width > 1024 { 1 } else { 6 })
}

/// ffmpeg's arguments that keep picture `offset` of the y4m on stdin, dithered to 8-bit BGRA, in `out`.
pub fn bgra_args(offset: u64, matrix: u8, out: &str) -> Vec<OsString> {
    let vf = format!(
        "select=eq(n\\,{offset}),zscale=matrixin={matrix}:rangein=limited:matrix=gbr:range=full:dither=error_diffusion,\
         format=gbrp,format=bgra"
    );
    // without passthrough the raw output repeats the picture to fill the time before it
    ["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "yuv4mpegpipe", "-i", "pipe:0", "-vf", &vf, "-fps_mode", "passthrough", "-f", "rawvideo", out]
        .iter()
        .map(OsString::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::model::Color;

    #[test]
    fn the_window_has_pictures_on_both_sides() {
        for (frame, plain, ivtc) in [
            (0, (0, 9, 0), (0, 11, 0)),
            (3, (0, 12, 3), (0, 14, 2)),
            (60, (52, 17, 8), (50, 21, 8)),
            (63, (55, 17, 8), (50, 24, 10)),
            (67, (59, 17, 8), (55, 23, 9)),
        ] {
            assert_eq!(window(frame, (1, 1)), plain, "{frame}");
            assert_eq!(window(frame, (4, 5)), ivtc, "{frame} ivtc");
        }
    }

    #[test]
    fn a_very_long_group_is_not_read() {
        assert_eq!(window(5000, (1000, 1001)), (4992, 17, 7));
        assert_eq!(window(5000, (59, 60)), (4920, 141, 78));
    }

    #[test]
    fn there_is_always_a_picture() {
        assert_eq!(frames(0.0, 25.0), 1);
        assert_eq!(frames(2.002, 24000.0 / 1001.0), 48);
        assert_eq!(frames(10.0, 25.0), 250);
    }

    #[test]
    fn the_matrix_is_the_sources_or_follows_the_size() {
        let v = |width, height, matrix| VideoInfo { width, height, color: Color { matrix, ..Default::default() }, ..Default::default() };
        assert_eq!(matrix(&v(1920, 1080, None)), 1);
        assert_eq!(matrix(&v(720, 576, None)), 6);
        assert_eq!(matrix(&v(720, 576, Some(2))), 6);
        assert_eq!(matrix(&v(1280, 544, Some(0))), 1);
        assert_eq!(matrix(&v(720, 480, Some(1))), 1);
        assert_eq!(matrix(&v(3840, 2160, Some(9))), 9);
        let mut rgb = v(320, 180, Some(0));
        rgb.color.rgb = true;
        assert_eq!(matrix(&rgb), 1);
    }

    #[test]
    fn the_arguments_keep_one_dithered_picture() {
        let a: Vec<String> = bgra_args(8, 6, "after.raw").iter().map(|s| s.to_string_lossy().into_owned()).collect();
        assert_eq!(
            a.join(" "),
            "-hide_banner -loglevel error -nostdin -f yuv4mpegpipe -i pipe:0 -vf select=eq(n\\,8),zscale=matrixin=6:rangein=limited:\
             matrix=gbr:range=full:dither=error_diffusion,format=gbrp,format=bgra -fps_mode passthrough -f rawvideo after.raw"
        );
    }
}
