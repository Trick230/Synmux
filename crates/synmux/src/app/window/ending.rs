// "When done": what the PC does once the queue has ended by itself, after a countdown.
use super::*;

const COUNTDOWN: Duration = Duration::from_secs(60);
// Instant counts the time asleep: ticks this far apart mean the countdown was not seen
const LAPSE: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(super) enum Then {
    #[default]
    Nothing,
    Sleep,
    // macOS offers no such choice
    #[cfg_attr(all(target_os = "macos", not(any(feature = "drive", test))), allow(dead_code))]
    ShutDown,
}

pub(super) struct Ending {
    pub(super) then: Then,          // never saved
    pub(super) left: Option<u64>,   // the seconds shown, while it counts down
    pub(super) held: Option<&'static str>, // the time is up: what it waits for
    pub(super) choices: Vec<Then>,  // empty where neither can be done
    end: Instant,                   // of the countdown that runs
    task: Option<Task<()>>,         // the countdown, from the save of the queue on: dropping it cancels
    _changes: Option<Subscription>, // an edit of the list cancels
    seen: u64,                      // the list as the countdown began
    length: Duration,
}

impl Default for Ending {
    fn default() -> Self {
        Ending { then: Then::Nothing, left: None, held: None, choices: if cfg!(any(windows, test, feature = "drive")) { power::choices() } else { vec![] }, end: Instant::now(), task: None, _changes: None, seen: 0, length: length() }
    }
}

fn length() -> Duration {
    // scripted UI runs can shorten it
    #[cfg(feature = "drive")]
    if let Some(s) = std::env::var("SYNMUX_COUNTDOWN").ok().and_then(|s| s.parse().ok()) {
        return Duration::from_secs(s);
    }
    COUNTDOWN
}

/// What is to be done after a run: only for a queue that ran out by itself (not cancelled, not told to
/// stop) with at least one job run.
fn wanted(then: Then, drained: bool, ran: bool, stopped: bool) -> Option<Then> {
    (then != Then::Nothing && drained && ran && !stopped).then_some(then)
}

/// The whole seconds still to show; none once the time is up.
fn seconds_left(end: Instant, now: Instant) -> Option<u64> {
    let left = end.saturating_duration_since(now);
    (!left.is_zero()).then(|| left.as_millis().div_ceil(1000) as u64)
}

/// One look at a countdown.
#[derive(PartialEq, Debug)]
enum Tick {
    Lapsed,
    Left(u64),
    Held(&'static str),
    Due,
}

fn tick(end: Instant, last: Instant, now: Instant, held: Option<&'static str>) -> Tick {
    if now.saturating_duration_since(last) > LAPSE {
        return Tick::Lapsed;
    }
    match (seconds_left(end, now), held) {
        (Some(left), _) => Tick::Left(left),
        (None, Some(held)) => Tick::Held(held),
        (None, None) => Tick::Due,
    }
}

/// What must be over before the PC is let go, as the row says it.
fn holding(updating: bool, script: bool, reading: bool, dialog: bool, preview: bool) -> Option<&'static str> {
    [
        (updating, "the install or update is done"),
        (script, "the code is written"),
        (reading, "the files are read"),
        (dialog, "the file dialog is closed"),
        (preview, "the preview is done"),
    ]
    .into_iter()
    .find_map(|(on, until)| on.then_some(until))
}

/// Why the rows left to do would be lost with the PC off; None: they are saved, or there are none.
pub(super) fn lost(saves: bool, left_out: bool, unfinished: bool) -> Option<&'static str> {
    match (unfinished, saves, left_out) {
        (true, false, _) => Some("the list is not saved"),
        (true, true, true) => Some("a path is not Unicode"),
        _ => None,
    }
}

/// What a choice does to the one made before.
#[derive(PartialEq, Debug)]
enum Change {
    Keep,
    Restart, // the countdown, for the other action
    Set,     // no countdown after it
}

fn change(counting: bool, was: Then, then: Then) -> Change {
    match (counting, then) {
        (true, _) if then == was => Change::Keep,
        (true, Then::Sleep | Then::ShutDown) => Change::Restart,
        _ => Change::Set,
    }
}

impl MainWindow {
    /// Off Windows the choices take a few programs to know.
    pub(super) fn read_choices(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let choices = cx.background_executor().spawn(async { power::choices() }).await;
            this.update(cx, |t, cx| {
                t.ending.choices = choices;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn choose_then(&mut self, then: Then, cx: &mut Context<Self>) {
        match change(self.counting(), self.ending.then, then) {
            Change::Keep => return,
            Change::Restart => {
                self.ending.end = Instant::now() + self.ending.length;
                // not shown yet while the list is being saved
                if self.ending.left.is_some() || self.ending.held.is_some() {
                    (self.ending.left, self.ending.held) = (Some(self.ending.length.as_secs()), None);
                }
            }
            Change::Set => {
                self.cancel_ending();
            }
        }
        self.ending.then = then;
        cx.notify();
    }

    /// Stops a countdown, if there is one, and the choice goes back to Nothing.
    pub(super) fn cancel_ending(&mut self) -> bool {
        let counting = self.ending.task.take().is_some();
        if counting {
            (self.ending.then, self.ending.left, self.ending.held, self.ending._changes) = (Then::Nothing, None, None, None);
        }
        counting
    }

    pub(super) fn counting(&self) -> bool {
        self.ending.task.is_some()
    }

    /// The run is over: with something to do, the queue is saved and the countdown starts.
    pub(super) fn run_ended(&mut self, stopped: bool, cx: &mut Context<Self>) {
        let drained = self.drained.load(Ordering::SeqCst);
        if wanted(self.ending.then, drained, self.ran.load(Ordering::SeqCst), stopped).is_none() {
            return;
        }
        if let Some(why) = self.not_kept() {
            let what = if self.ending.then == Then::Sleep { "going to sleep" } else { "shutting down" };
            self.message = format!("Not {what}: {why}");
            self.ending.then = Then::Nothing;
            return;
        }
        let written = self.save_now();
        self.ending.seen = self.list_print();
        self.ending._changes = Some(cx.observe_self(|t, cx| {
            if t.counting() && t.list_print() != t.ending.seen {
                t.cancel_ending();
                cx.notify();
            }
        }));
        let length = self.ending.length;
        self.ending.task = Some(cx.spawn(async move |this, cx| {
            if let Some(written) = written {
                let tried = cx.background_executor().spawn(async move { written.recv().is_ok() }).await;
                let saved = this.update(cx, |t, cx| {
                    let error = t.save_error().or_else(|| (!tried).then(|| "the writer stopped".into()));
                    let Some(error) = error else { return true };
                    t.message = format!("Cannot save the list: {error}");
                    t.cancel_ending();
                    cx.notify();
                    false
                });
                if !matches!(saved, Ok(true)) {
                    return;
                }
            }
            if this.update(cx, |t, _| t.ending.end = Instant::now() + length).is_err() {
                return;
            }
            let mut last = Instant::now();
            while let Ok(Some(at)) = this.update(cx, |t, cx| t.count_down(last, cx)) {
                last = at;
                cx.background_executor().timer(Duration::from_millis(200)).await;
            }
        }));
    }

    /// One look at the clock: when it was taken. None: it is over.
    fn count_down(&mut self, last: Instant, cx: &mut Context<Self>) -> Option<Instant> {
        let now = Instant::now();
        let reading = self.busy() || self.joining.as_ref().is_some_and(|j| j.reading());
        let preview = self.preview_slot.lock().unwrap().as_ref().is_some_and(|r| !r.finished.load(Ordering::SeqCst));
        let held = holding(self.filters.op().is_some(), self.filters.script_saving, reading, self.browsing, preview);
        let shown = match tick(self.ending.end, last, now, held) {
            Tick::Lapsed => {
                self.cancel_ending();
                self.message = "Countdown cancelled: the PC was asleep".into();
                cx.notify();
                return None;
            }
            Tick::Left(left) => Some((Some(left), None)),
            Tick::Held(until) => Some((None, Some(until))),
            Tick::Due => None,
        };
        if let Some(shown) = shown {
            if (self.ending.left, self.ending.held) != shown {
                (self.ending.left, self.ending.held) = shown;
                // nothing of the list changed
                self.saving.quiet = true;
                cx.notify();
            }
            return Some(now);
        }
        let then = self.ending.then;
        self.cancel_ending();
        cx.notify();
        // off the UI thread: the window must answer Windows while this goes on
        cx.spawn(async move |this, cx| {
            if let Err(e) = cx.background_executor().spawn(async move { power::run(then) }).await {
                this.update(cx, |t, cx| {
                    let what = if then == Then::Sleep { "sleep" } else { "shut down" };
                    t.message = format!("Cannot {what}: {e}");
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        None
    }

    /// What can be edited in the list, as one number.
    fn list_print(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for e in self.list.lock().unwrap().iter() {
            format!("{:?}", (e.id, &e.options, &e.trim, &e.job)).hash(&mut h);
        }
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_queue_that_ran_out_with_a_job_run_is_followed() {
        assert_eq!(wanted(Then::ShutDown, true, true, false), Some(Then::ShutDown));
        assert_eq!(wanted(Then::Sleep, true, true, false), Some(Then::Sleep));
        assert_eq!(wanted(Then::Nothing, true, true, false), None);
        // a cancel, a watch, a join or a panic never drains
        assert_eq!(wanted(Then::ShutDown, false, true, false), None);
        // nothing ran
        assert_eq!(wanted(Then::ShutDown, true, false, false), None);
        // cancelled or told to stop after the worker ended
        assert_eq!(wanted(Then::ShutDown, true, true, true), None);
    }

    #[test]
    fn the_countdown_shows_whole_seconds_until_the_time_is_up() {
        let now = Instant::now();
        let end = now + Duration::from_millis(1500);
        assert_eq!(seconds_left(end, now), Some(2));
        assert_eq!(seconds_left(end, now + Duration::from_millis(500)), Some(1));
        assert_eq!(seconds_left(end, now + Duration::from_millis(1499)), Some(1));
        assert_eq!(seconds_left(end, end), None);
    }

    #[test]
    fn a_late_tick_cancels_instead_of_firing() {
        let now = Instant::now();
        let end = now + Duration::from_secs(30);
        let later = end + Duration::from_secs(600);
        assert_eq!(tick(end, now, later, None), Tick::Lapsed);
        // before the time is up too, and while something holds it
        assert_eq!(tick(end, now, now + Duration::from_secs(6), None), Tick::Lapsed);
        assert_eq!(tick(end, end, later, Some("the files are read")), Tick::Lapsed);
        assert_eq!(tick(end, now, now + LAPSE, None), Tick::Left(25));
        assert_eq!(tick(end, end - Duration::from_millis(200), end, None), Tick::Due);
    }

    #[test]
    fn at_zero_it_waits_for_what_is_in_progress() {
        let end = Instant::now();
        assert_eq!(holding(false, false, false, false, false), None);
        for held in [
            holding(true, false, false, false, false),
            holding(false, true, false, false, false),
            holding(false, false, true, false, false),
            holding(false, false, false, true, false),
            holding(false, false, false, false, true),
        ] {
            assert_eq!(tick(end, end, end, held), Tick::Held(held.unwrap()));
        }
    }

    #[test]
    fn rows_left_to_do_are_not_given_up_with_a_list_that_is_not_saved() {
        assert!(lost(false, false, true).is_some());
        assert!(lost(true, true, true).is_some());
        assert_eq!(lost(true, false, true), None);
        assert_eq!(lost(false, false, false), None);
    }

    #[test]
    fn changing_the_action_starts_the_countdown_again() {
        assert_eq!(change(true, Then::Sleep, Then::ShutDown), Change::Restart);
        assert_eq!(change(true, Then::ShutDown, Then::Sleep), Change::Restart);
        assert_eq!(change(true, Then::Sleep, Then::Sleep), Change::Keep);
        assert_eq!(change(true, Then::Sleep, Then::Nothing), Change::Set);
        assert_eq!(change(false, Then::Nothing, Then::Sleep), Change::Set);
    }
}
