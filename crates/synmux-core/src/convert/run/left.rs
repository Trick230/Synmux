// The time a job still needs, from how fast its current stage has been going.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The start of a stage says nothing: the decoder fills its buffers in a burst.
const BURST: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_secs(1);
const WINDOW: Duration = Duration::from_secs(60);
/// The least time the samples cover before they give a speed.
const SPAN: Duration = Duration::from_secs(5);
/// Up to this weight a stage is light: its time goes with the source's length, not with the encode's speed.
const LIGHT: f32 = 3.0;

/// The current stage among the job's.
pub(super) struct Stage<'a> {
    pub weights: &'a [f32],
    pub idx: usize,
    /// It encodes the video: its speed tells what a later encode takes.
    pub video: bool,
    pub hold: bool,
    /// The source's length (s), 0 when unknown.
    pub duration: f64,
}

/// Made anew for each stage, and when one starts over.
#[derive(Default)]
pub(super) struct Left {
    since: Option<Instant>,
    frac: f32,
    /// (when, the stage's fraction)
    samples: VecDeque<(Instant, f32)>,
    /// The last estimate (s) and when it was made.
    value: Option<(Instant, f32)>,
}

impl Left {
    /// Seconds until the whole job ends, at `now` with `frac` of the stage done; None: not known yet.
    pub fn left(&mut self, now: Instant, frac: f32, s: &Stage) -> Option<f32> {
        let since = *self.since.get_or_insert(now);
        if frac < self.frac {
            self.samples.clear();
            self.value = None;
        }
        self.frac = frac;
        let new = now - since >= BURST && self.samples.back().is_none_or(|&(t, _)| now - t >= EVERY);
        if new {
            // no progress since the first sample: a stall (a model loading) is not part of the speed
            if self.samples.front().is_some_and(|s| s.1 == frac) {
                self.samples.clear();
            }
            self.samples.push_back((now, frac));
            while self.samples.front().is_some_and(|&(t, _)| now - t > WINDOW) {
                self.samples.pop_front();
            }
        }
        let w = s.weights.get(s.idx).copied().unwrap_or(0.0);
        let later = s.weights.get(s.idx + 1..).unwrap_or_default();
        let heavy = later.iter().any(|&x| x > LIGHT);
        if s.hold || w <= 0.0 || (heavy && !s.video) {
            return None;
        }
        // a light stage's length by the source's, when that is known
        let by_length = |x: f32| (s.duration > 0.0).then(|| x * s.duration as f32 / 300.0);
        if let (true, Some(full)) = (new, self.full()) {
            let after: f32 = later
                .iter()
                .map(|&x| {
                    let same = x / w * full;
                    if x <= LIGHT { by_length(x).map_or(same, |t| t.min(same)) } else { same }
                })
                .sum();
            let fresh = (1.0 - frac) * full + after;
            let v = match self.value {
                Some((t, v)) => {
                    let due = v - (now - t).as_secs_f32();
                    due + 0.1 * (fresh - due)
                }
                None => fresh,
            };
            self.value = Some((now, v.max(0.0)));
        }
        match self.value {
            Some((t, v)) => Some((v - (now - t).as_secs_f32()).max(0.0)),
            // the last steps are short: the time does not vanish while their speed is not known
            // it counts down, for a stage that reports no progress
            None if s.idx > 0 && w <= LIGHT && !heavy => {
                let rest: f32 = later.iter().sum();
                by_length(w * (1.0 - frac) + rest).zip(by_length(rest)).map(|(all, floor)| (all - (now - since).as_secs_f32()).max(floor))
            }
            None => None,
        }
    }

    /// How long the whole stage takes at the speed of the samples.
    fn full(&self) -> Option<f32> {
        let (&(t0, f0), &(t1, f1)) = (self.samples.front()?, self.samples.back()?);
        (t1 - t0 >= SPAN && f1 > f0).then(|| (t1 - t0).as_secs_f32() / (f1 - f0))
    }
}

#[cfg(test)]
mod tests {
    use super::super::Stages;
    use super::*;

    fn stage(weights: &[f32], idx: usize, video: bool) -> Stage<'_> {
        Stage { weights, idx, video, hold: false, duration: 1200.0 }
    }

    /// Calls every half second up to `to` seconds; the last answer.
    fn feed(l: &mut Left, start: Instant, s: &Stage, to: u32, frac: impl Fn(f32) -> f32) -> Option<f32> {
        (0..=to * 2).map(|i| l.left(start + Duration::from_millis(500) * i, frac(i as f32 * 0.5), s)).last().unwrap()
    }

    fn near(got: Option<f32>, want: f32, by: f32) {
        assert!(got.is_some_and(|g| (g - want).abs() <= by), "{got:?}, not {want}");
    }

    #[test]
    fn a_steady_speed() {
        let (s, now) = (stage(&[90.0], 0, true), Instant::now());
        assert_eq!(feed(&mut Left::default(), now, &s, 7, |t| t / 100.0), None);
        near(feed(&mut Left::default(), now, &s, 30, |t| t / 100.0), 70.0, 0.5);
    }

    #[test]
    fn a_stall_at_the_start_is_not_part_of_the_speed() {
        let s = stage(&[90.0], 0, true);
        let frac = |t: f32| (t - 20.0).max(0.0) * 5.0 / 172_800.0;
        near(feed(&mut Left::default(), Instant::now(), &s, 30, frac), 34_550.0, 700.0);
    }

    #[test]
    fn progress_in_whole_percents_still_gives_a_time() {
        let s = stage(&[90.0], 0, true);
        near(feed(&mut Left::default(), Instant::now(), &s, 60, |t| (t / 8.0).floor() / 100.0), 740.0, 150.0);
    }

    #[test]
    fn a_stage_without_progress_counts_down_to_the_later_ones() {
        let (s, now) = (stage(&[90.0, 3.0, 2.0], 1, false), Instant::now());
        near(feed(&mut Left::default(), now, &s, 5, |_| 0.0), 15.0, 0.01);
        near(feed(&mut Left::default(), now, &s, 100, |_| 0.0), 8.0, 0.01);
    }

    #[test]
    fn a_slow_start_then_faster() {
        let s = stage(&[90.0], 0, true);
        let frac = |t: f32| if t < 20.0 { t * 0.002 } else { 0.04 + (t - 20.0) * 0.005 };
        near(feed(&mut Left::default(), Instant::now(), &s, 150, frac), (1.0 - frac(150.0)) / 0.005, 5.0);
    }

    #[test]
    fn a_change_of_speed_is_followed() {
        let s = stage(&[90.0], 0, true);
        let frac = |t: f32| if t < 30.0 { t * 0.01 } else { 0.3 + (t - 30.0) * 0.005 };
        near(feed(&mut Left::default(), Instant::now(), &s, 130, frac), 40.0, 4.0);
    }

    #[test]
    fn a_stage_that_starts_over_is_measured_again() {
        let mut s = Stages::new(vec![90.0]);
        (s.idx, s.name) = (0, "Video".into());
        let now = Instant::now();
        let at = |t| now + Duration::from_secs(t);
        for t in 0..=30 {
            s.left(at(t), t as f32 / 100.0, 1200.0);
        }
        assert!(s.left(at(31), 0.31, 1200.0).is_some());
        s.restart();
        assert_eq!(s.left(at(32), 0.32, 1200.0), None);
    }

    #[test]
    fn a_held_step_says_nothing() {
        let s = Stage { hold: true, ..stage(&[90.0, 3.0], 1, false) };
        assert_eq!(feed(&mut Left::default(), Instant::now(), &s, 30, |t| t / 100.0), None);
    }

    #[test]
    fn a_quality_search_before_the_video_says_nothing() {
        let (w, now) = ([10.0, 80.0], Instant::now());
        assert_eq!(feed(&mut Left::default(), now, &stage(&w, 0, false), 30, |t| t / 100.0), None);
        near(feed(&mut Left::default(), now, &stage(&w, 1, true), 30, |t| t / 100.0), 70.0, 0.5);
    }

    #[test]
    fn muxing_at_the_end_has_a_time_at_once() {
        let s = stage(&[90.0, 3.0], 1, false);
        near(Left::default().left(Instant::now(), 0.0, &s), 12.0, 0.01);
    }

    #[test]
    fn a_second_video_stage_is_counted() {
        let s = stage(&[45.0, 45.0, 3.0], 0, true);
        near(feed(&mut Left::default(), Instant::now(), &s, 30, |t| t / 100.0), 70.0 + 100.0 + 100.0 / 15.0, 0.5);
    }

    #[test]
    fn an_unknown_length() {
        let now = Instant::now();
        let mux = Stage { duration: 0.0, ..stage(&[90.0, 3.0], 1, false) };
        assert_eq!(Left::default().left(now, 0.0, &mux), None);
        let video = Stage { duration: 0.0, ..stage(&[90.0, 3.0], 0, true) };
        near(feed(&mut Left::default(), now, &video, 30, |t| t / 100.0), 70.0 + 100.0 / 30.0, 0.5);
    }
}
