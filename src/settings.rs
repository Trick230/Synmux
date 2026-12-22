// The options as a `key=value` text file: %APPDATA%\Synmux\settings.txt, else
// $XDG_CONFIG_HOME/synmux or ~/.config/synmux; $SYNMUX_SETTINGS names the file itself.
// Unknown keys and invalid values fall back to the defaults; presets are saved by name.
use std::path::PathBuf;

use synmux::model::{AudioCodec, Container, Content, Mode, Options, VideoCodec, BITRATES};

const CODECS: [(VideoCodec, &str); 5] = [
    (VideoCodec::Copy, "copy"),
    (VideoCodec::X264, "x264"),
    (VideoCodec::X265, "x265"),
    (VideoCodec::SvtAv1, "svtav1"),
    (VideoCodec::NvencAv1, "nvencav1"),
];

const CONTENTS: [(Content, &str); 3] = [(Content::Anime, "anime"), (Content::Film, "film"), (Content::Grain, "grain")];

fn path() -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(p) = var("SYNMUX_SETTINGS") {
        return Some(p);
    }
    if let Some(d) = var("APPDATA") {
        return Some(d.join("Synmux").join("settings.txt"));
    }
    let dir = var("XDG_CONFIG_HOME").or_else(|| var("HOME").or_else(|| var("USERPROFILE")).map(|h| h.join(".config")))?;
    Some(dir.join("synmux").join("settings.txt"))
}

pub fn load() -> Options {
    path().and_then(|p| std::fs::read_to_string(p).ok()).map(|t| parse(&t)).unwrap_or_default()
}

pub fn save(o: &Options) {
    let Some(p) = path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Err(e) = std::fs::write(&p, render(o)) {
        eprintln!("cannot save the settings: {e}");
    }
}

fn codec_key(c: VideoCodec) -> &'static str {
    CODECS.iter().find(|(v, _)| *v == c).map_or("copy", |(_, k)| *k)
}

pub fn render(o: &Options) -> String {
    let mut s = String::new();
    let mut put = |k: &str, v: &str| s.push_str(&format!("{k}={v}\n"));
    put("mode", if o.mode == Mode::Extract { "extract" } else { "convert" });
    put("video", codec_key(o.video));
    put("audio", match o.audio {
        AudioCodec::Copy => "copy",
        AudioCodec::Opus => "opus",
        AudioCodec::Aac => "aac",
    });
    put("bitrate", &o.bitrate.to_string());
    put("container", if o.container == Container::Mp4 { "mp4" } else { "mkv" });
    put("out_dir", &o.out_dir);
    put("content", CONTENTS.iter().find(|(c, _)| *c == o.content).map_or("anime", |(_, k)| *k));
    put("auto_quality", if o.auto_quality { "1" } else { "0" });
    put("auto_update", if o.auto_update { "1" } else { "0" });
    for (c, key) in CODECS.iter().filter(|(c, _)| *c != VideoCodec::Copy) {
        let i = VideoCodec::ALL.iter().position(|v| v == c).unwrap_or(0);
        let v = &o.video_options[i];
        put(&format!("{key}.quality"), &v.quality.to_string());
        put(&format!("{key}.preset"), c.presets().get(v.preset).copied().unwrap_or(""));
        put(&format!("{key}.ten_bit"), if v.ten_bit { "1" } else { "0" });
        put(&format!("{key}.extra"), &v.extra);
    }
    s
}

pub fn parse(text: &str) -> Options {
    let mut o = Options::default();
    for line in text.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim_end_matches('\r');
        match k.trim() {
            "mode" => match v {
                "convert" => o.mode = Mode::Convert,
                "extract" => o.mode = Mode::Extract,
                _ => {}
            },
            "video" => {
                if let Some((c, _)) = CODECS.iter().find(|(_, k)| *k == v) {
                    o.video = *c;
                }
            }
            "audio" => match v {
                "copy" => o.audio = AudioCodec::Copy,
                "opus" => o.audio = AudioCodec::Opus,
                "aac" => o.audio = AudioCodec::Aac,
                _ => {}
            },
            "bitrate" => {
                if let Some(b) = v.parse().ok().filter(|b| BITRATES.contains(b)) {
                    o.bitrate = b;
                }
            }
            "container" => match v {
                "mkv" => o.container = Container::Mkv,
                "mp4" => o.container = Container::Mp4,
                _ => {}
            },
            "out_dir" => o.out_dir = v.to_string(),
            "content" => {
                if let Some((c, _)) = CONTENTS.iter().find(|(_, k)| *k == v) {
                    o.content = *c;
                }
            }
            "auto_quality" => match v {
                "1" => o.auto_quality = true,
                "0" => o.auto_quality = false,
                _ => {}
            },
            "auto_update" => match v {
                "1" => o.auto_update = true,
                "0" => o.auto_update = false,
                _ => {}
            },
            key => {
                let Some((name, field)) = key.split_once('.') else { continue };
                let Some((c, _)) = CODECS.iter().find(|(c, n)| *n == name && *c != VideoCodec::Copy) else { continue };
                let i = VideoCodec::ALL.iter().position(|x| x == c).unwrap_or(0);
                let vo = &mut o.video_options[i];
                match field {
                    "quality" => {
                        let (lo, hi) = c.quality_range();
                        if let Some(q) = v.parse().ok().filter(|q| (lo..=hi).contains(q)) {
                            vo.quality = q;
                        }
                    }
                    "preset" => {
                        if let Some(p) = c.presets().iter().position(|p| *p == v) {
                            vo.preset = p;
                        }
                    }
                    "ten_bit" => match v {
                        "1" => vo.ten_bit = true,
                        "0" => vo.ten_bit = false,
                        _ => {}
                    },
                    "extra" => vo.extra = v.to_string(),
                    _ => {}
                }
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_options_survive_a_round_trip() {
        let mut o = Options { mode: Mode::Extract, video: VideoCodec::X265, audio: AudioCodec::Opus, ..Options::default() };
        o.bitrate = 256;
        o.container = Container::Mp4;
        o.out_dir = "D:\\Out dir".into();
        o.content = Content::Grain;
        o.auto_quality = false;
        o.auto_update = false;
        o.vo_mut().quality = 17;
        o.vo_mut().preset = 8;
        o.vo_mut().ten_bit = false;
        o.vo_mut().extra = "--aq-mode 3 --x=y".into();
        assert_eq!(parse(&render(&o)), o);
    }

    #[test]
    fn presets_are_saved_by_name() {
        let mut o = Options { video: VideoCodec::X265, ..Options::default() };
        o.vo_mut().preset = 7;
        assert!(render(&o).contains("x265.preset=slower\n"));
        let p = parse("x265.preset=veryslow\nsvtav1.preset=9\nnvencav1.preset=P1");
        assert_eq!(p.video_options[2].preset, 8);
        assert_eq!(p.video_options[3].preset, 9);
        assert_eq!(p.video_options[4].preset, 0);
    }

    #[test]
    fn unknown_or_invalid_values_fall_back_to_the_defaults() {
        let text = "mode=sideways\nvideo=vp9\nbitrate=161\ncontainer=avi\ncontent=cartoon\nauto_quality=maybe\nauto_update=maybe\nx264.quality=99\nx264.preset=nope\nx264.ten_bit=maybe\n\
                    bogus=1\nno equals sign\nx265.nothing=3\ncopy.quality=3\n";
        assert_eq!(parse(text), Options::default());
        assert_eq!(parse(""), Options::default());
    }

    #[test]
    fn old_files_keep_their_values_and_get_the_new_defaults() {
        let p = parse("video=x264\nx264.quality=18\nx264.preset=slow\n");
        assert_eq!((p.vo().quality, p.vo().preset), (18, 6));
        assert_eq!((p.content, p.auto_quality), (Content::Anime, true));
        assert_eq!(parse("content=film\nauto_quality=0").content, Content::Film);
        assert!(p.auto_update);
        assert!(!parse("auto_update=0").auto_update);
    }

    #[test]
    fn a_valid_value_next_to_invalid_ones_is_kept() {
        let p = parse("video=svtav1\nbitrate=x\nsvtav1.quality=33\r\n");
        assert_eq!(p.video, VideoCodec::SvtAv1);
        assert_eq!(p.bitrate, Options::default().bitrate);
        assert_eq!(p.vo().quality, 33);
    }
}
