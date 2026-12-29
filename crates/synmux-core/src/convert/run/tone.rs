// HDR made SDR in the drawing step: when, and on what.
use super::*;
use crate::convert::burned;

const CPU_NOTE: &str = "HDR to SDR: made by the processor (the graphics card could not be used)";

pub(super) struct Tone {
    pub(super) filters: String,
    /// What comes out; the pictures always go in with 10 bits.
    pub(super) ten_bit: bool,
}

/// Whether the graphics card makes a small picture of `color` SDR.
fn card_works(tools: &Tools, color: &Color, ctl: &Control) -> bool {
    const LIMIT: Duration = Duration::from_secs(60);
    let mut c = tools::command(&tools.ffmpeg);
    c.args(["-hide_banner", "-loglevel", "error", "-nostdin", "-f", "lavfi", "-i", "color=black:s=256x256,format=yuv420p10le"]);
    c.args(["-vf", &encode::tone_filters(true, color, true), "-frames:v", "1", "-f", "null", "-"]);
    capture_within(ctl, c, LIMIT, false).is_ok_and(|r| r.code == 0)
}

impl Runner<'_> {
    /// Whether pictures of `v` are to be made SDR: they are then read with 10 bits. The filters leave the transfer as it is.
    pub(super) fn tones(&self, v: &VideoInfo) -> bool {
        self.o.filters.sdr && burned::is_hdr(encode::effective_color(v).transfer)
    }

    /// Chooses how the track is made SDR, from what comes out of the filters; `ten_bit`: what the encoder gets.
    pub(super) fn find_tone(&mut self, out: &VideoInfo, ten_bit: bool) -> R<()> {
        self.tone = None;
        if !self.tones(out) {
            if self.o.filters.sdr {
                self.note("HDR to SDR not used: the video is not HDR".into());
            }
            return Ok(());
        }
        let color = encode::effective_color(out);
        // on Linux an AI model has the card for itself
        let shared = cfg!(target_os = "linux") && (self.o.filters.model.is_some() || self.o.filters.model2.is_some());
        let card = match self.card {
            _ if shared => false,
            Some(works) => works,
            None => {
                let works = card_works(&self.tools, &color, self.ctl);
                self.check()?;
                *self.card.insert(works)
            }
        };
        if !card && !shared {
            self.note(CPU_NOTE.into());
        }
        self.tone = Some(Tone { filters: encode::tone_filters(card, &color, ten_bit), ten_bit });
        Ok(())
    }

    /// The same for the preview, which does not try the card again once it worked.
    pub(super) fn find_tone_kept(&mut self, out: &VideoInfo, ten_bit: bool) -> R<()> {
        static CARD: Mutex<Option<PathBuf>> = Mutex::new(None);
        self.card = lock(&CARD).as_ref().filter(|p| **p == self.tools.ffmpeg).map(|_| true);
        self.find_tone(out, ten_bit)?;
        if self.card == Some(true) {
            *lock(&CARD) = Some(self.tools.ffmpeg.clone());
        }
        Ok(())
    }

    /// `v` as it leaves the drawing step.
    pub(super) fn toned(&self, v: &VideoInfo) -> VideoInfo {
        let mut v = v.clone();
        if self.tone.is_some() {
            v.color = encode::sdr_color();
        }
        v
    }

    /// The depth after the drawing step.
    pub(super) fn depth(&self, ten_bit: bool) -> bool {
        self.tone.as_ref().map_or(ten_bit, |t| t.ten_bit)
    }

    /// The matrix after the drawing step, `own` before it.
    pub(super) fn matrix(&self, own: u8) -> u8 {
        if self.tone.is_some() { 1 } else { own }
    }

    /// The drawing step's name, and what it is called when it lost pictures.
    pub(super) fn drawer(&self) -> (&'static str, &'static str) {
        if self.tone.is_some() && self.burn.is_none() { ("HDR to SDR", "HDR to SDR") } else { ("Subtitles", "subtitles'") }
    }
}
