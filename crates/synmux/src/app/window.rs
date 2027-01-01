// The window: the list of sources and what happens to it (adding, probing, the queue of jobs),
// the actions, and run(). What it draws is in view.rs, the texts in text.rs.
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui::{
    actions, px, size, App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable, KeyBinding, ScrollHandle, Subscription, Task, TitlebarOptions,
    Window, WindowBounds, WindowHandle, WindowOptions,
};
use gpui_platform::application;
use synmux_core::batch::profiles::{self, Profiles};
use synmux_core::batch::watch::{Ready, Watch};
use synmux_core::batch::select::Selection;
use synmux_core::batch::pairs::{self, How, Pair, Problem, Unused};
use synmux_core::batch::{queue, saved, settings};
use synmux_core::batch::saved::Saver;
use synmux_core::media::files;
use synmux_core::media::model::{AudioCodec, AudioPick, Job, Kind, Mode, Options, Row, State, Track, VideoCodec};
use synmux_core::media::probe;
use synmux_core::convert::run::{self, Control, Kept, NotReady, Temp};
use synmux_core::convert::trim;
use synmux_core::tools::Tools;
use synmux_core::tools::updates::{cpu, Cpu};

use crate::app::theme::{self, Theme};
use crate::app::widgets::{self, TextBox, TextBoxEvent};
use ending::Ending;
use filters::Filters;
use joining::Joining;
use matching::{judge, Matching};
use saving::Saving;
use watching::Watching;
use worker::{shutdown, work};

mod code;
mod ending;
mod filters;
mod joining;
mod matching;
mod power;
mod preview;
mod saving;
mod text;
mod view;
mod watching;
mod worker;

actions!(synmux, [Tab, TabPrev]);

/// Set when the window could not be opened: the process then exits non-zero.
static FAILED: AtomicBool = AtomicBool::new(false);

/// How many probes run at once.
const PROBES: usize = 2;

/// One source of the list. The window and the worker thread share the list; neither holds the
/// lock while it does anything slow.
struct Entry {
    id: u64,
    path: PathBuf,
    job: Option<Job>,      // None: still being read, or it could not be
    error: Option<String>, // why it could not be read
    state: State,
    queued: bool, // the worker still has to take it
    in_run: bool, // part of the current or the last run: what the footer counts
    read: Control, // cancelled when the source leaves the list: a script's reading ends with it
    trim: [String; 2], // the typed start and end of the kept part; the job's trim comes from them
    watched: Option<Ready>, // added by the live watch: its files as it found them
    options: Options,         // its own; `auto_update` in them means nothing
    edited: Option<Instant>,  // changed with a run live: the worker leaves it alone for a moment
    saved: Option<Arc<serde_json::Value>>, // its saved row, until the job is read again
    later: bool,                           // a saved script, not asked to be read yet
    stamp: Option<saved::Stamp>,           // the file's length and time when it was read
    note: Option<&'static str>,            // said on the row
    profile: Option<String>,               // the last chosen for it, or the one shown when it was added
    pairs: Vec<Pair>,                      // how its external tracks got there
    lacks: Vec<Problem>,                   // missing files accepted by hand; not kept over a restart
    held: bool,                            // the worker leaves it: an extra file is on its way, or may yet be
}

impl Entry {
    /// The state a run goes by; none for one that cannot be in it. A saved script not read yet can.
    fn runs(&self) -> Option<&State> {
        (self.job.is_some() || self.later).then_some(&self.state)
    }

    /// The saved record it still stands for: no job yet, and nothing in it unknown here.
    fn saved_row(&self) -> Option<&Arc<serde_json::Value>> {
        self.saved.as_ref().filter(|_| self.job.is_none() && self.error.as_deref() != Some(saving::UNKNOWN))
    }

    /// Whether it has that external file, as a track or in its saved record.
    fn has(&self, file: &Path) -> bool {
        self.job.iter().flat_map(|j| &j.media.tracks).any(|t| t.file.as_deref() == Some(file))
            || self.saved_row().into_iter().flat_map(|r| saved::externals(r)).any(|v| v["path"].as_str().is_some_and(|p| Path::new(p) == file))
    }
}

/// The key pictures a copied, trimmed source is cut at.
struct Real {
    /// What was asked: the file, the trim, the video track.
    of: (PathBuf, (f64, f64), u32, Option<PathBuf>),
    control: Control,
    found: Option<Result<(f64, f64), String>>,
}

type List = Arc<Mutex<Vec<Entry>>>;

/// What the window keeps of a run to stop it: the worker sets `finished` as its last act.
#[derive(Clone)]
struct RunHandle {
    control: Control,
    finished: Arc<AtomicBool>,
}

/// What a Linux desktop knows the windows by, for their icon and name.
const APP_ID: &str = "synmux";

/// The run that is live or was the last one: the window, the logoff hook and the code after run() share it.
type Slot = Arc<Mutex<Option<RunHandle>>>;

/// Sets a worker's `finished` on any exit, a panic included.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Something to read in the background; it waits its turn in `MainWindow::work`.
enum Work {
    Video { id: u64, path: PathBuf },
    /// An audio or subtitle file; it waits until its source is read.
    Extra { to: To, extra: saved::Extra },
    /// A source the watch found, with its extra files.
    Watched { id: u64 },
    /// A source of the saved list.
    Saved { id: u64 },
}

/// The sources an extra file is for.
#[derive(Clone, PartialEq)]
enum To {
    One(u64),       // chosen with "Add track"
    Every(PathBuf), // matched by its name: every source of this video
}

impl To {
    fn takes(&self, e: &Entry) -> bool {
        match self {
            To::One(id) => e.id == *id,
            To::Every(video) => e.path == *video,
        }
    }
}

#[derive(Clone, Copy)]
enum Dialog {
    Files,
    Folder,
    Output,
    Track(u64),
    Attach(u64),
    Chapters(u64),
    Watch,
    Join,
    /// Whose model is asked for.
    Model(Row),
    /// The iTunes installer, for qaac.
    ITunes,
}

/// The tabs under the list, in their order.
#[derive(Clone, Copy, PartialEq)]
enum Pane {
    Output,
    Tracks,
    Filters,
}

/// The rows a change of the options is for, noted when it is asked for.
struct Asked {
    shown: Option<u64>, // whose options the tabs had
    base: Options,      // those options
    ids: Vec<u64>,
}

/// The row under the top row, about the profiles.
#[derive(Clone)]
enum ProfileRow {
    Save,
    Delete(String),
}

/// `Tools::missing` without SVT-AV1 where this processor, without AVX2, cannot use it.
fn lacked(tools: &Tools) -> Vec<String> {
    let unfit = tools.svtav1.file_name().filter(|_| cpu() != Cpu::Avx2);
    tools.missing().into_iter().filter(|name| !unfit.is_some_and(|u| u == name.as_str())).collect()
}

struct MainWindow {
    tools: Tools,
    missing: Vec<String>,
    /// ffmpeg, mkvmerge or mkvextract is absent: Start stays off.
    blocked: bool,
    hardware: Vec<VideoCodec>, // the hardware encoders that work here
    hardware_found: bool,      // they have been looked for
    software: Vec<VideoCodec>, // the software encoders that are installed
    audio_formats: Vec<AudioCodec>, // the audio formats whose encoder is installed
    finding: Option<Task<()>>, // the look for them; a newer one replaces it
    shown: Options,        // what the tabs show: the main source's, or what the next sources get
    opts_for: Option<u64>, // the source they were brought from
    list: List,
    next_id: u64,
    sel: Selection,
    problem: Option<Arc<OnceLock<String>>>, // what the worker found first that stops a source
    drained: Arc<AtomicBool>,               // the run's worker ran out of sources: it was not cancelled
    ran: Arc<AtomicBool>,                   // and the run gave one at least to be converted
    ending: Ending,
    work: Vec<Work>,
    reading: Vec<(To, saved::Extra)>,   // extra files being read
    unused: Vec<Unused>,                // extra files no video took
    borrowed: Vec<Unused>,              // taken from `unused`, on their way to a row
    reseason: bool,                     // videos were added: a pair may be of another season
    given: HashSet<(u64, PathBuf)>,     // copies of a finished row's files, so that one removed stays so
    collapsed: HashSet<Option<String>>, // the profiles whose rows are hidden
    probing: usize,                     // reads in flight
    adding: usize,  // folders being walked
    browsing: bool, // a file dialog is open
    message: String,
    slot: Slot,
    running: bool,
    resuming: bool,             // a resume waits for the preview to end
    watching: Option<Watching>, // the live run is a watch
    joining: Option<Joining>,   // the join page is shown; a live run is then its join
    join_note: Option<String>,  // what the last join noted about its result
    matching: Option<Matching>, // the match page is shown
    replacing: Vec<(u64, PathBuf, PathBuf)>, // a row, a file being read for it, the one whose place it takes
    filters: Filters,
    tab: Pane,          // of the panel under the list
    settings: bool,     // the settings page is shown
    more: bool,         // the Output tab's less used options
    trim_open: bool,    // the Tracks tab's trim rows
    start_when_read: bool, // Start was pressed while files were still read
    tool_items: Option<Vec<synmux_core::tools::updates::Item>>, // what those rows show
    listing: u32,       // the last read of them
    preview: Option<WindowHandle<preview::PreviewWindow>>,
    preview_opening: bool,
    preview_slot: Slot, // the preview's worker
    code: Option<WindowHandle<code::CodeWindow>>,
    code_opening: bool,
    code_run: u64, // the code window's last Run
    code_said: Option<(u64, Option<u64>, PathBuf, Option<String>)>, // how the preview's request for it ended
    removed: Vec<(Vec<u64>, PathBuf)>, // scripts removed from rows, which Edit code... offers again
    kept: Kept, // its filter process
    sig: u64, // what the list looked like when the window last changed because of the worker
    poll: Option<Task<()>>, // dropping it stops the polling
    focus: FocusHandle,
    list_focus: FocusHandle,
    out_box: Entity<TextBox>,
    extra_box: Entity<TextBox>,
    opus_box: Entity<TextBox>,
    qaac_box: Entity<TextBox>,
    trim_boxes: [Entity<TextBox>; 2], // the selected source's start and end
    boxes_for: Option<u64>,           // the source they were filled for
    boxes_held: [String; 2],          // the texts they were last filled with or typed to
    real: Option<Real>,
    track_open: Option<OpenTrack>,    // the track whose edit line shows
    track_back: Option<FocusHandle>,  // what had the focus when it opened
    track_scroll: ScrollHandle,
    title_box: Entity<TextBox>,
    title_for: Option<OpenTrack>,    // the track it was filled for
    title_held: String,              // the text it was last filled with or typed to
    profiles: Profiles,
    profiles_path: Option<PathBuf>, // none: profiles are off
    profile: Option<String>,        // the chosen one's name
    profile_row: Option<ProfileRow>,
    profile_error: Option<String>, // why the row's change was not written
    profile_refused: Option<Instant>, // when a save last found the name taken
    profiles_off: Option<String>,     // why the profiles could not be read
    settings_path: Option<PathBuf>,   // none when there is nowhere to save, or the file cannot be read
    settings_off: Option<String>,     // why the settings could not be read
    name_box: Entity<TextBox>,
    delete_cancel: FocusHandle,
    saving: Saving,
    _appearance: Subscription,
    _activation: Subscription,
    _focus_lost: Subscription,
    _boxes: Vec<Subscription>,
}

/// A finished source goes back to waiting when it is changed. With a run live, it and a failed one are
/// queued again, and the worker leaves the source alone for a moment.
fn stale(e: &mut Entry, live: bool) {
    // a source the watch added is never queued again by a change: the watch gave it once
    if live && e.watched.is_none() {
        if matches!(e.state, State::Done { .. } | State::Failed { .. }) {
            e.state = State::Waiting;
            e.queued = true;
            e.in_run = true;
        }
        e.edited = Some(Instant::now());
    } else if matches!(e.state, State::Done { .. }) {
        e.state = State::Waiting;
        e.in_run = false;
    }
}

fn running(e: &Entry) -> bool {
    matches!(e.state, State::Running { .. })
}

/// Puts the rows of each profile together; the running one and the watch's own stay where they are.
fn regroup(l: &mut Vec<Entry>) {
    queue::regroup(l, |e| e.profile.clone(), |e| running(e) || e.watched.is_some());
}

/// Marks the rows the worker is to leave for now: `pending`, the extra files waiting to be read or being
/// read, go to them or may yet be matched to them.
fn hold(l: &mut [Entry], pending: &[(&To, How)]) {
    let pending: Vec<_> = pending.iter().filter(|(to, _)| l.iter().any(|e| to.takes(e))).collect();
    // one paired for want of a better video may move to any row
    let loose = pending.iter().any(|(to, how)| matches!(to, To::Every(_)) && pairs::retried(*how, false));
    // and a row's own such pair may move to a video still being read
    let reading = l.iter().any(|e| e.job.is_none() && e.error.is_none() && !e.later && e.watched.is_none());
    for e in l.iter_mut() {
        let taken = pending.iter().any(|(to, _)| to.takes(e));
        let unsettled = reading && e.pairs.iter().any(|p| pairs::retried(p.how, p.fine));
        e.held = e.watched.is_none() && (taken || loose || unsettled);
    }
}

/// A file taken for its episode alone is to be checked once the list has another season of its title.
fn doubt_seasons(l: &mut [Entry], open: impl Fn(&Entry) -> bool) {
    let mut videos: Vec<PathBuf> = l.iter().map(|e| e.path.clone()).collect();
    let mut seen = HashSet::new();
    videos.retain(|p| seen.insert(p.clone()));
    let videos = pairs::Videos::new(&videos);
    for e in l.iter_mut().filter(|e| open(e)) {
        for p in e.pairs.iter_mut().filter(|p| p.how == How::Episode && !p.fine) {
            if videos.season_unsure(&e.path, &p.path) {
                p.how = How::Doubtful;
            }
        }
    }
}

/// Whether the list shows a header before the rows of each profile.
fn grouped(l: &[Entry]) -> bool {
    l.len() > 1 && l.iter().any(|e| e.profile.is_some())
}

/// `f` on the job of the source `id`; what it changed goes to the matching tracks of `others` too.
fn change_tracks(l: &mut [Entry], id: u64, others: &[u64], live: bool, f: impl FnOnce(&mut Job)) {
    let Some(main) = l.iter_mut().find(|e| e.id == id && !running(e)) else { return };
    let Some(job) = &mut main.job else { return };
    let before = job.clone();
    f(job);
    if *job == before {
        return;
    }
    let after = job.clone();
    stale(main, live);
    let others: HashSet<u64> = others.iter().copied().collect();
    for e in l.iter_mut().filter(|e| e.id != id && others.contains(&e.id) && !running(e)) {
        let Some(job) = &mut e.job else { continue };
        let old = job.clone();
        queue::apply_changes(&before, &after, job);
        if *job != old {
            stale(e, live);
        }
    }
}

/// A track of a source, by its place and by what it is: places move when tracks come and go.
#[derive(Clone, PartialEq)]
struct OpenTrack {
    id: u64,
    at: usize,
    file: Option<PathBuf>,
    index: u32,
}

impl OpenTrack {
    fn of(job: &Job, id: u64, at: usize) -> Option<Self> {
        let t = job.media.tracks.get(at)?;
        Some(Self { id, at, file: t.file.clone(), index: t.index })
    }

    /// Its place in `job` still has it.
    fn holds(&self, job: &Job) -> bool {
        Self::of(job, self.id, self.at).as_ref() == Some(self)
    }
}

/// The first few KB of a text file say it lists chapters.
fn has_chapters(path: &Path) -> bool {
    let mut head = vec![];
    let read = std::fs::File::open(path).and_then(|f| std::io::Read::read_to_end(&mut std::io::Read::take(f, 8192), &mut head));
    read.is_ok() && text::is_chapters(&head)
}

/// One place up or down in the output's order.
fn step_track(job: &mut Job, track: usize, up: bool) {
    let Some(at) = job.track_order().iter().position(|&i| i == track) else { return };
    if let Some(to) = if up { at.checked_sub(1) } else { Some(at + 1) } {
        job.move_track(track, to);
    }
}

/// Gives those rows that are not running what `new` makes of their options and, when one is named, that
/// profile: rows whose profile changed join its group.
fn change_in(l: &mut Vec<Entry>, ids: &[u64], new: impl Fn(&Options) -> Options, profile: Option<&Option<String>>, live: bool) {
    let ids: HashSet<u64> = ids.iter().copied().collect();
    // rows mostly have the same options: those are worked out once
    let mut last: Option<(Options, Options, bool)> = None;
    let mut moved = false;
    for e in l.iter_mut().filter(|e| ids.contains(&e.id) && !running(e)) {
        let (_, o, differs) = match last.take().filter(|(from, ..)| *from == e.options) {
            Some(known) => last.insert(known),
            None => {
                let o = new(&e.options);
                let differs = !settings::same_result(&o, &e.options);
                last.insert((e.options.clone(), o, differs))
            }
        };
        e.options.clone_from(o);
        if *differs {
            stale(e, live);
        }
        if let Some(p) = profile.filter(|&p| *p != e.profile) {
            e.profile.clone_from(p);
            e.lacks.clear();
            moved = true;
        }
    }
    if moved {
        regroup(l);
    }
}

impl MainWindow {
    fn new(
        loaded: settings::Loaded,
        tools: Tools,
        slot: Slot,
        engine_slot: Slot,
        preview_slot: Slot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings::Loaded { options, save_to: settings_path, off: settings_off } = loaded;
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let list_focus = cx.focus_handle().tab_stop(true);
        // gpui resets the title bar's scheme when the system's changes: apply ours again after it
        let _appearance = cx.observe_window_appearance(window, |_, window, cx| {
            Theme::system_changed(window, cx);
            window.defer(cx, |window, cx| theme::apply_caption(window, cx));
            cx.notify();
        });
        // Apple's files may have been added meanwhile
        let _activation = cx.observe_window_activation(window, |this, window, cx| {
            let needs = this.tool_items.iter().flatten().any(|i| i.needs_files);
            if window.is_window_active() && this.settings && needs && !this.running && this.filters.op().is_none() {
                this.read_tools(cx);
            }
        });
        let out_box = cx.new(|cx| TextBox::new(window, cx));
        out_box.update(cx, |t, cx| t.set_text(&options.out_dir, window, cx));
        let extra_box = cx.new(|cx| TextBox::new(window, cx));
        extra_box.update(cx, |t, cx| t.set_text(&options.vo().extra, window, cx));
        let opus_box = cx.new(|cx| TextBox::new(window, cx));
        opus_box.update(cx, |t, cx| t.set_text(&options.opus_extra, window, cx));
        let qaac_box = cx.new(|cx| TextBox::new(window, cx));
        qaac_box.update(cx, |t, cx| t.set_text(&options.qaac_extra, window, cx));
        let name_box = cx.new(|cx| TextBox::new(window, cx));
        let trim_boxes: [Entity<TextBox>; 2] = [(); 2].map(|_| cx.new(|cx| TextBox::new(window, cx)));
        let title_box = cx.new(|cx| TextBox::new(window, cx));
        let mut _boxes = vec![
            cx.subscribe_in(&title_box, window, |this, b, ev: &TextBoxEvent, _, cx| {
                // to the track the box was filled for
                if let (TextBoxEvent::Changed, Some(open)) = (ev, this.title_for.clone()) {
                    this.title_held = b.read(cx).text().to_string();
                    let title = this.title_held.clone();
                    this.edit_tracks(open.id, |j| {
                        if open.holds(j) {
                            j.set_title(open.at, &title);
                        }
                    });
                    cx.notify();
                }
            }),
            cx.subscribe_in(&out_box, window, |this, b, ev: &TextBoxEvent, _, cx| {
                if matches!(ev, TextBoxEvent::Changed) {
                    let text = b.read(cx).text().to_string();
                    this.edit_options(|o| o.out_dir = text);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&extra_box, window, |this, b, ev: &TextBoxEvent, _, cx| {
                if matches!(ev, TextBoxEvent::Changed) {
                    let text = b.read(cx).text().to_string();
                    this.edit_options(|o| o.vo_mut().extra = text);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&opus_box, window, |this, b, ev: &TextBoxEvent, _, cx| {
                if matches!(ev, TextBoxEvent::Changed) {
                    let text = b.read(cx).text().to_string();
                    this.edit_options(|o| o.opus_extra = text);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&qaac_box, window, |this, b, ev: &TextBoxEvent, _, cx| {
                if matches!(ev, TextBoxEvent::Changed) {
                    let text = b.read(cx).text().to_string();
                    this.edit_options(|o| o.qaac_extra = text);
                    cx.notify();
                }
            }),
            cx.subscribe_in(&name_box, window, |this, _, ev: &TextBoxEvent, _, cx| {
                if matches!(ev, TextBoxEvent::Changed) {
                    this.profile_error = None;
                    cx.notify();
                }
            }),
        ];
        for (side, b) in trim_boxes.iter().enumerate() {
            _boxes.push(cx.subscribe_in(b, window, move |this, b, ev: &TextBoxEvent, _, cx| {
                // to the source the box was filled for, which need not be the selected one any more
                if let (TextBoxEvent::Changed, Some(id)) = (ev, this.boxes_for) {
                    this.boxes_held[side] = b.read(cx).text().to_string();
                    // rows open only for a bad trim stay while it is typed right
                    this.trim_open = true;
                    this.set_trim(id, side, this.boxes_held[side].clone());
                    cx.notify();
                }
            }));
        }
        // a focused button that goes away (its row turned into a progress line) would leave the keys with nobody
        let _focus_lost = cx.on_focus_lost(window, |t, window, cx| window.focus(&t.focus, cx));
        let filters = Filters::new(&tools, engine_slot);
        let (mut profiles_path, mut profiles_off) = (settings::profiles_path(), None);
        let profiles = match profiles_path.as_deref().map(Profiles::load) {
            Some(Ok(p)) => p,
            Some(Err(e)) => {
                profiles_off = Some(format!("Profiles are off: {e}"));
                profiles_path = None;
                Profiles::default()
            }
            None => Profiles::default(),
        };
        // the one that gives the saved options is shown as chosen
        let profile = profiles
            .names()
            .into_iter()
            .find(|n| profiles.get(n).is_some_and(|(_, text)| settings::matches_profile(text, &options)))
            .map(String::from);
        let mut this = MainWindow {
            filters,
            tab: Pane::Output,
            settings: false,
            more: false,
            trim_open: false,
            start_when_read: false,
            tool_items: None,
            listing: 0,
            preview: None,
            preview_opening: false,
            preview_slot,
            code: None,
            code_opening: false,
            code_run: 0,
            code_said: None,
            removed: Vec::new(),
            kept: Kept::default(),
            missing: lacked(&tools),
            software: VideoCodec::software(&tools, cpu()),
            audio_formats: AudioCodec::installed(&tools),
            blocked: !tools.missing_required().is_empty(),
            tools,
            hardware: vec![],
            hardware_found: false,
            finding: None,
            shown: options,
            opts_for: None,
            list: Arc::default(),
            next_id: 0,
            sel: Selection::default(),
            problem: None,
            drained: Arc::default(),
            ran: Arc::default(),
            ending: Ending::default(),
            work: vec![],
            reading: vec![],
            unused: vec![],
            collapsed: HashSet::new(),
            borrowed: vec![],
            reseason: false,
            given: HashSet::new(),
            probing: 0,
            adding: 0,
            browsing: false,
            message: String::new(),
            slot,
            running: false,
            resuming: false,
            watching: None,
            joining: None,
            join_note: None,
            matching: None,
            replacing: vec![],
            sig: 0,
            poll: None,
            focus,
            list_focus,
            out_box,
            extra_box,
            opus_box,
            qaac_box,
            trim_boxes,
            boxes_for: None,
            boxes_held: Default::default(),
            real: None,
            track_open: None,
            track_back: None,
            track_scroll: ScrollHandle::new(),
            title_box,
            title_for: None,
            title_held: String::new(),
            profiles,
            profiles_path,
            profile,
            profile_row: None,
            profile_error: None,
            profile_refused: None,
            profiles_off,
            settings_path,
            settings_off,
            name_box,
            delete_cancel: cx.focus_handle().tab_stop(true),
            saving: Saving::default(),
            _appearance,
            _activation,
            _focus_lost,
            _boxes,
        };
        this.check_script(cx);
        this.check_model_file(cx);
        this.find_hardware(cx);
        this.load_list(cx);
        // all that is read says so: the one place that sees the last of it
        cx.observe_self(|this, cx| this.start_if_read(cx)).detach();
        this
    }

    /// Looks for hardware encoders, off the UI thread: it runs programs.
    fn find_hardware(&mut self, cx: &mut Context<Self>) {
        let tools = self.tools.clone();
        self.finding = Some(cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move {
                let mut found = run::hardware_encoders(&tools, &Control::new());
                // the driver alone tells of these: NVEncC runs them
                found.retain(|c| !c.nvenc() || tools.nvencc.is_file());
                found
            }).await;
            this.update(cx, |t, cx| {
                t.hardware = found;
                t.hardware_found = true;
                cx.notify();
            })
            .ok();
        }));
    }

    fn save(&self) -> std::io::Result<()> {
        self.settings_path.as_deref().map_or(Ok(()), |p| settings::save(p, &self.shown))
    }

    /// For a window that is going away: there is no footer left to say it in.
    fn save_at_exit(&self) {
        if let Err(e) = self.save() {
            eprintln!("cannot save the settings: {e}");
        }
    }

    /// The window is about to close.
    fn leave(&mut self, cx: &mut Context<Self>) {
        self.start_when_read = false;
        self.save_at_exit();
        self.close_list();
        self.cancel();
        self.cancel_reads();
        self.filters.closing = true;
        self.filters.cancel();
        self.close_preview(cx);
        self.close_code(cx);
    }

    /// The extra-arguments box shows the chosen encoder's own.
    fn sync_extra(&mut self, window: &Window, cx: &mut Context<Self>) {
        let text = self.shown.vo().extra.clone();
        self.extra_box.update(cx, |t, cx| t.set_text(&text, window, cx));
    }

    /// Anything still being read or walked: Start waits for it.
    fn busy(&self) -> bool {
        self.probing > 0 || self.adding > 0 || !self.work.is_empty()
    }

    /// The sources a Start would run now.
    fn todo(&self) -> usize {
        let l = self.list.lock().unwrap();
        let states: Vec<Option<&State>> = l.iter().map(Entry::runs).collect();
        queue::runnable(&states).len()
    }

    fn can_start(&self) -> bool {
        !self.running && self.joining.is_none() && !self.blocked && !self.busy() && !self.filters.clicked() && self.todo() > 0 && !self.bad_trims(queue::runnable)
    }

    /// Nothing but the files still being read is in the way of a Start.
    fn waits_for_read(&self) -> bool {
        self.busy() && !self.running && self.joining.is_none() && !self.blocked && !self.filters.clicked() && !self.bad_trims(queue::runnable)
    }

    /// The files are read: a Start pressed meanwhile is carried out, or says why not.
    fn start_if_read(&mut self, cx: &mut Context<Self>) {
        if !self.start_when_read || self.busy() {
            return;
        }
        self.start_when_read = false;
        // start() emptied it: what is there now is news from the wait, and stops the run
        if !self.message.is_empty() {
            cx.notify();
            return;
        }
        let held = self.running || self.joining.is_some() || self.blocked || self.filters.clicked();
        let away = self.browsing || self.settings || self.profile_row.is_some();
        let to_check = judge(&self.list.lock().unwrap(), true).iter().filter(|found| !found.is_empty()).count();
        match text::deferred_start(held, away, to_check, self.can_start(), self.todo()) {
            text::Deferred::Start => self.start(cx),
            text::Deferred::Again => self.message = "Not started: press Start again".into(),
            text::Deferred::Check(n) => self.message = format!("Not started: {} to check", text::count_files(n)),
            text::Deferred::Nothing => self.message = "Not started: nothing to run".into(),
            text::Deferred::Drop => {}
        }
        cx.notify();
    }

    /// A source a run would take has a trim it cannot run with.
    fn bad_trims(&self, pick: fn(&[Option<&State>]) -> Vec<usize>) -> bool {
        let l = self.list.lock().unwrap();
        let states: Vec<Option<&State>> = l.iter().map(Entry::runs).collect();
        pick(&states).into_iter().any(|i| l[i].job.as_ref().is_some_and(|j| text::bad_trim(j, l[i].options.mode).is_some()))
    }

    // ---- the options of the sources

    /// A run with a worker is live: a source that changes is queued with it.
    fn live(&self) -> bool {
        self.running && self.joining.is_none()
    }

    /// The tabs only show: a watch keeps its options, and a running source's cannot change any more.
    fn locked(&self) -> bool {
        self.watching.is_some() || self.opts_for.is_some_and(|id| self.list.lock().unwrap().iter().any(|e| e.id == id && running(e)))
    }

    /// The options of the main source; with nothing selected, what the tabs show.
    fn main_options(&self) -> Options {
        let l = self.list.lock().unwrap();
        self.sel.main().and_then(|id| l.iter().find(|e| e.id == id)).map_or_else(|| self.shown.clone(), |e| e.options.clone())
    }

    /// A change made now: for the source the tabs show, and the others selected with it while it is the main one.
    fn asked(&self) -> Asked {
        let ids = match self.opts_for {
            Some(id) if self.sel.main() == Some(id) => self.sel.ids().to_vec(),
            id => id.into_iter().collect(),
        };
        Asked { shown: self.opts_for, base: self.shown.clone(), ids }
    }

    /// Every change of an option made in the tabs goes through here.
    fn edit_options(&mut self, f: impl FnOnce(&mut Options)) {
        if !self.locked() {
            let asked = self.asked();
            self.answer(&asked, f);
        }
    }

    /// Gives the change to the rows it was asked for, field by field, and to the tabs when they show one of them.
    fn answer(&mut self, asked: &Asked, f: impl FnOnce(&mut Options)) {
        if self.watching.is_some() {
            return;
        }
        let mut after = asked.base.clone();
        f(&mut after);
        let change = settings::change(&asked.base, &after);
        self.change_rows(&asked.ids, |o| change.apply(o));
        if !self.locked() && (self.opts_for == asked.shown || self.opts_for.is_some_and(|id| asked.ids.contains(&id))) {
            self.shown = change.apply(&self.shown);
        }
    }

    /// Gives those rows that are not running what `new` makes of their options.
    fn change_rows(&mut self, ids: &[u64], new: impl Fn(&Options) -> Options) {
        let live = self.live();
        change_in(&mut self.list.lock().unwrap(), ids, new, None, live);
    }

    /// The tabs and their boxes show the main source's options: brought over here, before the window is drawn.
    fn sync_options(&mut self, window: &Window, cx: &mut Context<Self>) {
        let main = self.sel.main();
        if std::mem::replace(&mut self.opts_for, main) == main {
            return;
        }
        let found = main.and_then(|id| self.list.lock().unwrap().iter().find(|e| e.id == id).map(|e| (e.options.clone(), e.profile.clone())));
        let Some((mut options, profile)) = found else { return };
        // the row's own profile is the one named, changed since or not
        let own = profile.and_then(|n| self.profiles.get(&n).map(|(n, _)| n.to_string()));
        if own.is_some() {
            self.profile.clone_from(&own);
        }
        options.auto_update = self.shown.auto_update;
        let differs = options != self.shown;
        self.shown = options;
        let o = &self.shown;
        let texts = [
            (&self.out_box, o.out_dir.clone()),
            (&self.extra_box, o.vo().extra.clone()),
            (&self.opus_box, o.opus_extra.clone()),
            (&self.qaac_box, o.qaac_extra.clone()),
        ];
        // another source's box must not undo back to this one's
        for (b, text) in texts {
            b.update(cx, |b, cx| b.reset_text(&text, window, cx));
        }
        if differs {
            self.filters.script_error = None;
            self.forget_script_gone();
            self.forget_model_gone();
            self.check_script(cx);
            self.check_model_file(cx);
            let fits = |n: &str| self.profiles.get(n).is_some_and(|(_, text)| settings::matches_profile(text, &self.shown));
            if own.is_none() && !self.profile.as_deref().is_some_and(fits) {
                self.profile = self.profiles.names().into_iter().find(|n| fits(n)).map(String::from);
            }
        }
    }

    // ---- adding and reading

    fn cancel_reads(&self) {
        self.list.lock().unwrap().iter().for_each(|e| e.read.cancel());
        if let Some(r) = &self.real {
            r.control.cancel();
        }
        if let Some(j) = &self.joining {
            j.cancel_reads();
        }
    }

    fn add_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        self.message.clear();
        self.cancel_ending();
        self.adding += 1;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let found = cx.background_executor().spawn(async move { files::expand(&paths) }).await;
            this.update(cx, |t, cx| {
                t.adding -= 1;
                t.added(found.0, found.1, cx);
                match found.2 {
                    0 => {}
                    1 => t.message = "1 script in the folder left out: add it directly".into(),
                    n => t.message = format!("{n} scripts in the folder left out: add them directly"),
                }
            })
            .ok();
        })
        .detach();
    }

    fn added(&mut self, videos: Vec<PathBuf>, extras: Vec<PathBuf>, cx: &mut Context<Self>) {
        let mut new = vec![];
        let mut fresh = vec![];
        for path in videos {
            if self.list.lock().unwrap().iter().any(|e| e.path == path) {
                // a saved one that could not be read is read again
                self.read_later(|e| e.path == path && e.error.is_some(), cx);
                continue;
            }
            if self.watching.as_ref().is_some_and(|w| queue::lies_in(&path, &w.dir)) {
                self.message = "The watch adds its own videos".into();
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            // a source added while a run is live joins it; a join has no worker that would take it
            let live = self.live();
            self.list.lock().unwrap().push(Entry {
                id,
                path: path.clone(),
                job: None,
                error: None,
                state: State::Waiting,
                queued: live,
                in_run: live,
                read: Control::new(),
                trim: Default::default(),
                watched: None,
                options: self.shown.clone(),
                edited: None,
                saved: None,
                later: false,
                stamp: None,
                note: None,
                profile: self.profile.clone(),
                pairs: vec![],
                lacks: vec![],
                held: false,
            });
            fresh.push(path.clone());
            self.work.push(Work::Video { id, path });
            new.push(id);
        }
        // added together, selected together
        if !new.is_empty() {
            self.collapsed.remove(&self.profile);
            regroup(&mut self.list.lock().unwrap());
            self.sel.set(new);
        }
        self.reseason |= !fresh.is_empty();
        self.pair_unused(&fresh, cx);
        self.attach(extras, cx);
        self.settle_only();
        self.pump(cx);
        cx.notify();
    }

    /// The files no video took are tried again with the videos just added.
    fn pair_unused(&mut self, added: &[PathBuf], cx: &mut Context<Self>) {
        if added.is_empty() || self.unused.is_empty() {
            return;
        }
        let videos = pairs::Videos::new(added);
        let mut found = vec![];
        let borrowed = &mut self.borrowed;
        self.unused.retain(|u| match (!u.hand).then(|| videos.find(&u.path, false)).flatten() {
            Some((i, how)) => {
                borrowed.push(Unused { path: u.path.clone(), hand: u.hand });
                found.push((added[i].clone(), u.path.clone(), how));
                false
            }
            None => true,
        });
        for (video, path, how) in found {
            self.queue_extra(video, path, how, cx);
        }
    }

    /// Queues each extra file for the listed video it goes with, and keeps the others as unused.
    fn attach(&mut self, extras: Vec<PathBuf>, cx: &mut Context<Self>) {
        if extras.is_empty() {
            return;
        }
        // a video listed more than once is still a single one
        let mut listed: Vec<PathBuf> = self.list.lock().unwrap().iter().map(|e| e.path.clone()).collect();
        let mut seen = HashSet::new();
        listed.retain(|p| seen.insert(p.clone()));
        let videos = pairs::Videos::new(&listed);
        for path in extras {
            if self.holds(&path) {
                continue;
            }
            match videos.find(&path, true) {
                Some((i, how)) => self.queue_extra(listed[i].clone(), path, how, cx),
                None => self.unused.push(Unused { path, hand: false }),
            }
        }
    }

    /// Whether that extra file is on a row, on its way to one, or unused.
    fn holds(&self, file: &Path) -> bool {
        let l = self.list.lock().unwrap();
        let taken = |to: &To| l.iter().any(|e| to.takes(e));
        l.iter().any(|e| e.has(file))
            || self.unused.iter().any(|u| u.path == file)
            || self.reading.iter().any(|(to, x)| x.path == file && taken(to))
            || self.work.iter().any(|w| matches!(w, Work::Extra { to, extra } if extra.path == file && taken(to)))
    }

    fn queue_extra(&mut self, video: PathBuf, path: PathBuf, how: How, cx: &mut Context<Self>) {
        let lang = pairs::lang(&video, &path, how);
        self.work.push(Work::Extra { to: To::Every(video.clone()), extra: saved::Extra { path, how, lang } });
        self.read_later(|e| e.path == video, cx);
    }

    /// The files chosen with "Add track" for one source, or put on it by the match page.
    fn add_tracks(&mut self, id: u64, picked: Vec<PathBuf>) {
        let video = self.list.lock().unwrap().iter().find(|e| e.id == id).map(|e| e.path.clone());
        let Some(video) = video else { return };
        for path in picked {
            if let Some(i) = self.unused.iter().position(|u| u.path == path) {
                self.borrowed.push(self.unused.remove(i));
            }
            let lang = pairs::lang(&video, &path, How::Hand);
            self.work.push(Work::Extra { to: To::One(id), extra: saved::Extra { path, how: How::Hand, lang } });
        }
    }

    /// A file paired for its video being the only one, or doubtfully, is matched again when there are more: it
    /// moves to the video it names, with its choices. A finished or running row keeps its own, and the other
    /// video gets a copy.
    fn settle_only(&mut self) {
        let open = |e: &Entry| !running(e) && e.watched.is_none() && !matches!(e.state, State::Done { .. });
        // once the files on their way are on their rows
        if self.reseason && self.reading.is_empty() && !self.work.iter().any(|w| matches!(w, Work::Extra { .. })) {
            self.reseason = false;
            doubt_seasons(&mut self.list.lock().unwrap(), open);
        }
        let loose = |p: &&Pair| pairs::retried(p.how, p.fine);
        let (videos, only) = {
            let l = self.list.lock().unwrap();
            let only: Vec<(PathBuf, PathBuf, How)> =
                l.iter().flat_map(|e| e.pairs.iter().filter(loose).map(|p| (e.path.clone(), p.path.clone(), p.how))).collect();
            if only.is_empty() {
                return;
            }
            let mut videos: Vec<PathBuf> = l.iter().map(|e| e.path.clone()).collect();
            let mut seen = HashSet::new();
            videos.retain(|p| seen.insert(p.clone()));
            (videos, only)
        };
        if videos.len() < 2 {
            return;
        }
        let known = pairs::Videos::new(&videos);
        let found: Vec<_> = only
            .iter()
            .filter_map(|(from, file, old)| {
                let (i, how) = known.find(file, false).filter(|f| pairs::moves(*old, f.1))?;
                Some((from, &videos[i], file, how))
            })
            .collect();
        if found.is_empty() {
            return;
        }
        let live = self.live();
        let mut l = self.list.lock().unwrap();
        for (from, to, file, how) in found {
            // not before the other video can take it
            if !l.iter().any(|e| e.path == *to && e.job.is_some() && open(e)) {
                continue;
            }
            let mut moved = None;
            let mut left = false;
            for e in l.iter_mut().filter(|e| e.path == *from) {
                let Some(k) = e.pairs.iter().position(|p| p.path == *file && loose(&p)) else { continue };
                let free = open(e);
                if from == to {
                    if free {
                        e.pairs[k].how = how;
                    }
                    continue;
                }
                let Some(job) = &mut e.job else { continue };
                let Some(t) = job.media.tracks.iter().position(|t| t.file.as_ref() == Some(file)) else { continue };
                if !free {
                    let Some(there) = job.taken(t) else { continue };
                    moved.get_or_insert_with(|| (there, e.pairs[k].clone()));
                    continue;
                }
                let Some(there) = job.remove_track(t) else { continue };
                let taken = (there, e.pairs.remove(k));
                moved.get_or_insert(taken);
                left = true;
                stale(e, live);
            }
            let Some((track, pair)) = moved else { continue };
            for e in l.iter_mut().filter(|e| e.path == *to && open(e)) {
                if e.has(file) || (!left && !self.given.insert((e.id, file.clone()))) {
                    continue;
                }
                let Some(job) = &mut e.job else { continue };
                let mut taken = track.clone();
                taken.track.burn &= !job.media.tracks.iter().any(|t| t.burn);
                if taken.track.lang == "und" {
                    taken.track.lang = pairs::lang(to, file, how);
                }
                job.add_track(taken);
                e.pairs.retain(|p| p.path != *file);
                e.pairs.push(Pair { how, ..pair.clone() });
                stale(e, live);
            }
        }
    }

    /// Marks again the rows the worker is to leave for now.
    fn hold_rows(&mut self) {
        let waiting = self.work.iter().filter_map(|w| match w {
            Work::Extra { to, extra } => Some((to, extra.how)),
            _ => None,
        });
        let pending: Vec<(&To, How)> = waiting.chain(self.reading.iter().map(|(to, extra)| (to, extra.how))).collect();
        hold(&mut self.list.lock().unwrap(), &pending);
    }

    /// Starts the reads that can start, at most PROBES at a time, in order.
    fn pump(&mut self, cx: &mut Context<Self>) {
        while self.probing < PROBES {
            let ready = |w: &Work| match w {
                Work::Video { .. } => true,
                // not before its video is read (or has gone, or cannot be read)
                Work::Extra { to, .. } => {
                    self.list.lock().unwrap().iter().filter(|e| to.takes(e)).all(|e| e.job.is_some() || e.error.is_some())
                }
                Work::Watched { .. } | Work::Saved { .. } => true,
            };
            let Some(at) = self.work.iter().position(ready) else { break };
            match self.work.remove(at) {
                Work::Video { id, path } => {
                    let read = self.list.lock().unwrap().iter().find(|e| e.id == id).map(|e| e.read.clone());
                    let Some(read) = read else { continue };
                    self.probing += 1;
                    let tools = self.tools.clone();
                    cx.spawn(async move |this, cx| {
                        let (stamp, found) =
                            cx.background_executor().spawn(async move { (saved::stamp(&path), probe::probe_with(&tools, &path, &read)) }).await;
                        this.update(cx, |t, cx| {
                            t.probing -= 1;
                            t.probed(id, stamp, found);
                            t.pump(cx);
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                }
                Work::Extra { to, extra } => {
                    {
                        let mut l = self.list.lock().unwrap();
                        // a saved source that could not be read keeps the file in its record
                        let mut kept = false;
                        for e in l.iter_mut().filter(|e| to.takes(e)) {
                            if let Some(raw) = e.saved_row() {
                                let profile = e.profile.as_deref();
                                e.saved = Some(Arc::new(saved::edited(raw, &e.options, &e.trim, profile, std::slice::from_ref(&extra))));
                                kept = true;
                            }
                        }
                        if !l.iter().any(|e| to.takes(e) && e.job.is_some()) {
                            // its video cannot be read: a file paired on its own waits for another
                            let back = self.borrowed.iter().position(|u| u.path == extra.path).map(|i| self.borrowed.remove(i));
                            self.replacing.retain(|r| !(to == To::One(r.0) && r.1 == extra.path));
                            if !kept && (back.is_some() || matches!(to, To::Every(_)) && l.iter().any(|e| to.takes(e))) {
                                self.unused.push(back.unwrap_or(Unused { path: extra.path, hand: false }));
                            }
                            continue;
                        }
                    }
                    self.probing += 1;
                    self.reading.push((to.clone(), extra.clone()));
                    let tools = self.tools.clone();
                    cx.spawn(async move |this, cx| {
                        let (file, lang) = (extra.path.clone(), extra.lang.clone());
                        let found = cx.background_executor().spawn(async move { probe::probe_external_timed(&tools, &file, lang) }).await;
                        this.update(cx, |t, cx| {
                            t.probing -= 1;
                            if let Some(i) = t.reading.iter().position(|r| r.0 == to && r.1 == extra) {
                                t.reading.remove(i);
                            }
                            t.extra_probed(&to, &extra, found);
                            t.pump(cx);
                            cx.notify();
                        })
                        .ok();
                    })
                    .detach();
                }
                Work::Watched { id } => self.read_watched(id, cx),
                Work::Saved { id } => self.read_saved(id, cx),
            }
        }
        self.hold_rows();
    }

    fn probed(&mut self, id: u64, stamp: Option<saved::Stamp>, found: Result<synmux_core::media::model::Media, String>) {
        let mut l = self.list.lock().unwrap();
        let Some(e) = l.iter_mut().find(|e| e.id == id) else { return };
        e.stamp = stamp;
        match found {
            // held until the files that may be its own are settled: `pump` follows
            Ok(media) => (e.job, e.held) = (Some(Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }), true),
            Err(error) => {
                e.error = Some(error);
                e.queued = false;
            }
        }
        drop(l);
        self.settle_only();
    }

    fn extra_probed(&mut self, to: &To, extra: &saved::Extra, found: Result<(Track, f64), String>) {
        let live = self.live();
        let path = extra.path.as_path();
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let mut l = self.list.lock().unwrap();
        // its video left while it was read and is listed again: it waits for that one
        if l.iter().any(|e| to.takes(e)) && !l.iter().any(|e| to.takes(e) && e.job.is_some()) {
            drop(l);
            self.work.push(Work::Extra { to: to.clone(), extra: extra.clone() });
            return;
        }
        // the file whose place this one takes, once it is read
        let old = self.replacing.iter().position(|r| *to == To::One(r.0) && r.1 == path).map(|i| self.replacing.remove(i).2);
        let mut replaced = false;
        // one that cannot be read, or whose video has gone, goes back to where it was
        let back = self.borrowed.iter().position(|u| u.path == path).map(|i| self.borrowed.remove(i));
        if found.is_err() || !l.iter().any(|e| to.takes(e)) {
            self.unused.extend(back);
        }
        for e in l.iter_mut().filter(|e| to.takes(e)) {
            match &found {
                Ok((track, length)) => {
                    let Some(job) = &mut e.job else { continue };
                    if job.media.tracks.iter().any(|t| t.file.as_deref() == Some(path)) {
                        continue;
                    }
                    let mut track = track.clone();
                    track.file = Some(path.to_path_buf());
                    track.keep = true;
                    let pair = Pair { path: path.to_path_buf(), how: extra.how, length: *length, fine: false };
                    let kind = track.kind;
                    replaced |= matching::attach(job, &mut e.pairs, old.as_deref(), track, pair);
                    e.lacks.retain(|p| !matches!(p, Problem::Missing(k, _) if *k == kind));
                    stale(e, live);
                }
                Err(error) => self.message = format!("{name}: {error}"),
            }
        }
        if let Some(path) = old.filter(|p| replaced && !l.iter().any(|e| e.has(p)) && !self.unused.iter().any(|u| u.path == *p)) {
            self.unused.push(Unused { path, hand: true });
        }
        drop(l);
        self.settle_only();
    }

    fn browse(&mut self, what: Dialog, window: &mut Window, cx: &mut Context<Self>) {
        if self.browsing {
            return;
        }
        let asked = self.asked();
        // the rows selected now are the ones the attachments are for
        let others = match what {
            Dialog::Attach(id) => self.others(id),
            _ => vec![],
        };
        // scripted UI runs answer the model, join, attachment and chapters dialogs themselves (`pick:PATH`)
        #[cfg(feature = "drive")]
        if matches!(what, Dialog::Watch | Dialog::Join | Dialog::Model(_) | Dialog::Attach(_) | Dialog::Chapters(_) | Dialog::ITunes) {
            if let Some(path) = crate::app::drive::PICK.lock().unwrap().take() {
                return match what {
                    Dialog::Watch => self.watch_folder(path, cx),
                    Dialog::Join => {
                        let paths = path.to_string_lossy().split('|').map(PathBuf::from).collect();
                        self.open_join(paths, window, cx)
                    }
                    Dialog::Model(row) => self.picked_model(&asked, row, path, cx),
                    Dialog::ITunes => self.picked_itunes(path, false, cx),
                    Dialog::Attach(id) => {
                        let paths = path.to_string_lossy().split('|').map(PathBuf::from).collect();
                        self.add_attachments(id, others, paths);
                        cx.notify();
                    }
                    Dialog::Chapters(id) => {
                        self.set_chapters_file(id, Some(path));
                        cx.notify();
                    }
                    _ => {}
                };
            }
        }
        self.browsing = true;
        let dialog = rfd::AsyncFileDialog::new().set_parent(&*window);
        cx.spawn_in(window, async move |this, cx| {
            let picked: Vec<PathBuf> = match what {
                Dialog::Files => {
                    let exts: Vec<&str> = files::VIDEO_EXT.iter().chain(files::EXTRA_EXT.iter()).chain(&["vpy", "avs"]).copied().collect();
                    dialog.add_filter("Video, audio and subtitles", &exts[..]).add_filter("All files", &["*"]).pick_files().await
                }
                Dialog::Track(_) => {
                    let exts: Vec<&str> = files::EXTRA_EXT.iter().copied().collect();
                    dialog.add_filter("Audio and subtitles", &exts[..]).add_filter("All files", &["*"]).pick_files().await
                }
                Dialog::Attach(_) => dialog.add_filter("All files", &["*"]).pick_files().await,
                Dialog::Chapters(_) => dialog.add_filter("Chapters", &["xml", "txt"]).add_filter("All files", &["*"]).pick_file().await.map(|f| vec![f]),
                Dialog::Folder | Dialog::Output | Dialog::Watch => dialog.pick_folder().await.map(|f| vec![f]),
                Dialog::Join => {
                    let exts: Vec<&str> = files::VIDEO_EXT.to_vec();
                    dialog.add_filter("Video", &exts[..]).add_filter("All files", &["*"]).pick_files().await
                }
                Dialog::ITunes => {
                    let dialog = dialog.set_title("Choose the iTunes installer (iTunes64Setup.exe)");
                    dialog.add_filter("iTunes installer", &["exe"]).pick_file().await.map(|f| vec![f])
                }
                Dialog::Model(_) => dialog
                    .set_title("Choose an AI model. Only use models you trust.")
                    .add_filter("AI model", if synmux_core::tools::pytorch::AVAILABLE { &["onnx", "pth", "pt", "safetensors"][..] } else { &["onnx"][..] })
                    .pick_file()
                    .await
                    .map(|f| vec![f]),
            }
            .map(|v| v.iter().map(|f| f.path().to_path_buf()).collect())
            .unwrap_or_default();
            this.update_in(cx, |t, window, cx| {
                t.browsing = false;
                match what {
                    Dialog::Files | Dialog::Folder => t.add_paths(picked, cx),
                    Dialog::Track(id) => {
                        t.add_tracks(id, picked);
                        t.pump(cx);
                    }
                    Dialog::Attach(id) => t.add_attachments(id, others, picked),
                    Dialog::Chapters(id) => {
                        if let Some(p) = picked.into_iter().next() {
                            t.set_chapters_file(id, Some(p));
                        }
                    }
                    Dialog::ITunes => {
                        if let Some(p) = picked.into_iter().next() {
                            t.picked_itunes(p, false, cx);
                        }
                    }
                    Dialog::Output => {
                        if let Some(p) = picked.first() {
                            let dir = p.to_string_lossy().into_owned();
                            t.answer(&asked, |o| o.out_dir = dir);
                            let text = t.shown.out_dir.clone();
                            t.out_box.update(cx, |b, cx| b.set_text(&text, window, cx));
                        }
                    }
                    Dialog::Watch => {
                        if let Some(p) = picked.into_iter().next() {
                            t.watch_folder(p, cx);
                        }
                    }
                    Dialog::Join => {
                        if !picked.is_empty() {
                            t.open_join(picked, window, cx);
                        }
                    }
                    Dialog::Model(row) => {
                        if let Some(p) = picked.into_iter().next() {
                            t.picked_model(&asked, row, p, cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The menu's "Join files...".
    fn ask_join(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.join_refused() {
            Some(why) => self.message = why.into(),
            None => self.browse(Dialog::Join, window, cx),
        }
    }

    /// To the settings page or back. The window takes the focus, as what had it is gone.
    fn show_settings(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = on;
        self.profile_row = None;
        if on {
            self.read_tools(cx);
            self.read_tensorrt(cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    // ---- the profiles

    fn choose_profile(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((name, text)) = self.profiles.get(name).map(|(n, t)| (n.to_string(), t.to_string())) else { return };
        if self.locked() {
            return;
        }
        self.filters.script_error = None;
        self.forget_script_gone();
        self.forget_model_gone();
        // whole, to each of them: not only what differs from what the tabs show
        let (ids, live) = (self.asked().ids, self.live());
        let chosen = Some(name.clone());
        change_in(&mut self.list.lock().unwrap(), &ids, |o| settings::apply_profile(&text, o), Some(&chosen), live);
        self.collapsed.remove(&chosen);
        self.shown = settings::apply_profile(&text, &self.shown);
        self.sync_extra(window, cx);
        let (opus, qaac) = (self.shown.opus_extra.clone(), self.shown.qaac_extra.clone());
        self.opus_box.update(cx, |t, cx| t.set_text(&opus, window, cx));
        self.qaac_box.update(cx, |t, cx| t.set_text(&qaac, window, cx));
        self.check_script(cx);
        self.check_model_file(cx);
        match self.save() {
            Ok(()) if self.message.starts_with("Cannot save the settings") => self.message.clear(),
            Ok(()) => {}
            Err(e) => self.message = format!("Cannot save the settings: {e}"),
        }
        self.profile = Some(name);
        self.profile_row = None;
    }

    /// Opens the row that saves the options as a new profile, on an empty name.
    fn ask_profile_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.profile_row = Some(ProfileRow::Save);
        self.profile_error = None;
        self.name_box.update(cx, |t, cx| t.set_text("", window, cx));
        let focus = self.name_box.focus_handle(cx);
        window.focus(&focus, cx);
    }

    fn ask_delete_profile(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        self.profile_row = Some(ProfileRow::Delete(name));
        self.profile_error = None;
        window.focus(&self.delete_cancel, cx);
    }

    fn close_profile_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.profile_row = None;
        window.focus(&self.focus, cx);
    }

    /// The row's Save or Replace, when the name can be one.
    fn save_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.profile_row, Some(ProfileRow::Save)) {
            return;
        }
        if self.profile_refused.is_some_and(|at| at.elapsed() < Duration::from_millis(500)) {
            return;
        }
        let Some(path) = self.profiles_path.clone() else { return };
        let typed = self.name_box.read(cx).text().to_string();
        let Some(name) = profiles::valid_name(&typed) else { return };
        match self.profiles.save(&path, name, &settings::render_profile(&self.shown)) {
            Ok(true) => {
                self.profile = Some(name.to_string());
                if !self.locked() {
                    let (ids, live) = (self.asked().ids, self.live());
                    change_in(&mut self.list.lock().unwrap(), &ids, Options::clone, Some(&self.profile), live);
                    self.collapsed.remove(&self.profile);
                }
                self.close_profile_row(window, cx);
            }
            // it turned up in the file: the list has it now and the button says Replace
            Ok(false) => {
                self.profile_error = Some(format!("{name} already exists"));
                self.profile_refused = Some(Instant::now());
            }
            Err(e) => self.profile_error = Some(e),
        }
        cx.notify();
    }

    fn update_profile(&mut self, name: &str) {
        let Some(path) = &self.profiles_path else { return };
        match self.profiles.update(path, name, &settings::render_profile(&self.shown)) {
            Ok(()) if profiles::is_error(&self.message) => self.message.clear(),
            Ok(()) => {}
            Err(e) => self.message = e,
        }
    }

    /// The options on screen stay as they are.
    fn delete_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ProfileRow::Delete(name)) = self.profile_row.clone() else { return };
        let Some(path) = &self.profiles_path else { return };
        match self.profiles.delete(path, &name) {
            Ok(()) => {
                let gone = |p: &Option<String>| p.as_deref().is_some_and(|p| p.to_lowercase() == name.to_lowercase());
                if gone(&self.profile) {
                    self.profile = None;
                }
                let mut l = self.list.lock().unwrap();
                let mut left = false;
                for e in l.iter_mut().filter(|e| gone(&e.profile)) {
                    e.profile = None;
                    left = true;
                }
                if left {
                    regroup(&mut l);
                    self.collapsed.remove(&None);
                }
                drop(l);
                self.close_profile_row(window, cx);
            }
            Err(e) => self.profile_error = Some(e),
        }
    }

    // ---- the list

    fn ids(&self) -> Vec<u64> {
        self.list.lock().unwrap().iter().map(|e| e.id).collect()
    }

    /// A click on a row; `toggle`: with Ctrl, `range`: with Shift.
    fn select(&mut self, id: u64, toggle: bool, range: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.ids();
        // the click on a row's remove button reaches the row too
        if !order.contains(&id) {
            return;
        }
        if range {
            self.sel.range(&order, id);
        } else if toggle {
            self.sel.toggle(id);
        } else {
            self.sel.click(id);
        }
        window.focus(&self.list_focus, cx);
        self.read_later(|e| e.id == id, cx);
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let order = self.ids();
        self.sel.all(&order);
        cx.notify();
    }

    /// A group's header: its rows are the selection.
    fn select_group(&mut self, ids: Vec<u64>, cx: &mut Context<Self>) {
        self.sel.set(ids);
        cx.notify();
    }

    /// Hides the rows of a profile's group, or shows them.
    fn collapse(&mut self, profile: &Option<String>, on: bool, cx: &mut Context<Self>) {
        if on {
            self.collapsed.insert(profile.clone());
        } else {
            self.collapsed.remove(profile);
        }
        cx.notify();
    }

    /// The rows' ids, and which of them a collapsed group hides.
    fn rows_hidden(&self, l: &[Entry]) -> (Vec<u64>, Vec<bool>) {
        let grouped = grouped(l);
        l.iter().map(|e| (e.id, grouped && self.collapsed.contains(&e.profile))).unzip()
    }

    fn step(&mut self, delta: isize, extend: bool, cx: &mut Context<Self>) {
        // the rows of a collapsed group are passed over
        let (order, hidden) = self.rows_hidden(&self.list.lock().unwrap());
        let shown = |i: &usize| !hidden[*i];
        let at = self.sel.main().and_then(|id| order.iter().position(|&i| i == id));
        let to = match at {
            Some(i) => {
                let n = delta.unsigned_abs();
                let found = if delta < 0 { (0..i).rev().filter(shown).take(n).last() } else { (i + 1..order.len()).filter(shown).take(n).last() };
                found.unwrap_or(i)
            }
            None => match (0..order.len()).find(shown) {
                Some(i) => i,
                None => return,
            },
        };
        if extend {
            self.sel.range(&order, order[to]);
        } else {
            self.sel.click(order[to]);
        }
        self.read_later(|e| e.id == order[to], cx);
        cx.notify();
    }

    /// Not one still being read or that could not be, nor the watch's own while it lives.
    fn can_copy(&self, e: &Entry) -> bool {
        // a copy would pass for the video the watch is about to give
        e.job.is_some() && self.watching.is_none()
    }

    /// Each of those sources that can be is copied right below itself: the same file, tracks, trim and
    /// options, waiting. The copies are then the selection.
    fn duplicate(&mut self, ids: &[u64], cx: &mut Context<Self>) {
        // with a run live the copies join it, after the moment a changed source is left alone
        let live = self.live();
        let mut copies = vec![];
        let mut l = self.list.lock().unwrap();
        let mut i = 0;
        while i < l.len() {
            let e = &l[i];
            if ids.contains(&e.id) && self.can_copy(e) {
                let copy = Entry {
                    id: self.next_id,
                    path: e.path.clone(),
                    job: e.job.clone(),
                    error: None,
                    state: State::Waiting,
                    queued: live,
                    in_run: live,
                    read: Control::new(),
                    trim: e.trim.clone(),
                    watched: None,
                    options: e.options.clone(),
                    edited: live.then(Instant::now),
                    saved: None,
                    later: false,
                    stamp: e.stamp,
                    note: e.note,
                    profile: e.profile.clone(),
                    pairs: e.pairs.clone(),
                    lacks: e.lacks.clone(),
                    held: e.held,
                };
                // the first becomes the main one: the copy of the main row
                let at = if self.sel.main() == Some(e.id) { 0 } else { copies.len() };
                copies.insert(at, self.next_id);
                self.next_id += 1;
                i += 1;
                l.insert(i, copy);
            }
            i += 1;
        }
        drop(l);
        if !copies.is_empty() {
            self.sel.set(copies);
            cx.notify();
        }
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        let mut l = self.list.lock().unwrap();
        let Some(i) = l.iter().position(|e| e.id == id) else { return };
        if running(&l[i]) {
            return;
        }
        l.remove(i).read.cancel();
        let (order, hidden) = self.rows_hidden(&l);
        self.sel.retain(&order, queue::next_shown(&hidden, i).map(|i| order[i]));
        drop(l);
        self.hold_rows();
        cx.notify();
    }

    fn remove_selected(&mut self, cx: &mut Context<Self>) {
        let mut l = self.list.lock().unwrap();
        let sel: HashSet<u64> = self.sel.ids().iter().copied().collect();
        let gone = |e: &Entry| sel.contains(&e.id) && !running(e);
        let Some(at) = l.iter().position(gone) else { return };
        l.retain(|e| {
            let gone = gone(e);
            if gone {
                e.read.cancel();
            }
            !gone
        });
        let (order, hidden) = self.rows_hidden(&l);
        self.sel.retain(&order, queue::next_shown(&hidden, at).map(|i| order[i]));
        drop(l);
        self.hold_rows();
        cx.notify();
    }

    /// Everything but the source that is running.
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.start_when_read = false;
        let mut l = self.list.lock().unwrap();
        l.iter().filter(|e| !running(e)).for_each(|e| e.read.cancel());
        l.retain(running);
        match l.first() {
            Some(e) => self.sel.click(e.id),
            None => self.sel = Selection::default(),
        }
        drop(l);
        self.unused.clear();
        self.borrowed.clear();
        self.replacing.clear();
        self.given.clear();
        self.collapsed.clear();
        self.hold_rows();
        self.message.clear();
        self.join_note = None;
        cx.notify();
    }

    // ---- the tracks of the selected source

    fn edit(&mut self, id: u64, f: impl FnOnce(&mut Job)) {
        let live = self.live();
        let mut l = self.list.lock().unwrap();
        let Some(e) = l.iter_mut().find(|e| e.id == id && !running(e)) else { return };
        if let Some(job) = &mut e.job {
            f(job);
            stale(e, live);
        }
    }

    /// The typed start (side 0) or end (1) of a source's kept part.
    fn set_trim(&mut self, id: u64, side: usize, typed: String) {
        let live = self.live();
        let mut l = self.list.lock().unwrap();
        let Some(e) = l.iter_mut().find(|e| e.id == id && !running(e)) else { return };
        let Some(job) = &mut e.job else { return };
        if e.trim[side] != typed {
            e.trim[side] = typed;
            job.trim = text::trim_of(&e.trim, job.media.duration);
            stale(e, live);
        }
    }

    /// The trim boxes show the selected source's texts: they are filled here and nowhere else, before the
    /// window is drawn.
    fn sync_trim(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (id, typed, duration, free) = {
            let l = self.list.lock().unwrap();
            match self.sel.main().and_then(|id| l.iter().find(|e| e.id == id)) {
                Some(e) => (Some(e.id), e.trim.clone(), e.job.as_ref().map_or(0., |j| j.media.duration), !running(e)),
                None => (None, Default::default(), 0., false),
            }
        };
        let switched = std::mem::replace(&mut self.boxes_for, id) != id;
        let hints = [("Start", text::time(0.)), ("End", text::time(duration))];
        // only what changed elsewhere is written: a draw can come between typing and its Changed event
        let new = [0, 1].map(|i| switched || self.boxes_held[i] != typed[i]);
        for (((b, typed), (label, hint)), new) in self.trim_boxes.iter().zip(&typed).zip(hints).zip(new) {
            b.update(cx, |b, cx| {
                // another source's box must not undo back to this one's
                if switched {
                    b.reset_text(typed, window, cx);
                } else if new {
                    b.set_text(typed, window, cx);
                }
                b.configure(label.into(), hint.into(), free);
            });
        }
        self.boxes_held = typed;
    }

    /// Looks for the key pictures the selected source would be cut at, when its video is copied: a moment after
    /// the last change, on a background thread.
    fn sync_real(&mut self, cx: &mut Context<Self>) {
        let wanted = {
            let l = self.list.lock().unwrap();
            let copies = self.shown.mode == Mode::Convert && self.shown.video == VideoCodec::Copy && !self.running;
            self.sel.main().filter(|_| copies).and_then(|id| l.iter().find(|e| e.id == id)).and_then(|e| {
                let job = e.job.as_ref()?;
                let asked = job.trim.filter(|&t| trim::check(t, job.media.duration).is_ok())?;
                let video = job.media.tracks.iter().find(|t| t.keep && t.kind == Kind::Video)?;
                Some(((e.path.clone(), asked, video.index, video.file.clone()), job.clone()))
            })
        };
        if self.real.as_ref().map(|r| &r.of) == wanted.as_ref().map(|w| &w.0) {
            return;
        }
        if let Some(old) = self.real.take() {
            old.control.cancel();
        }
        let Some((of, job)) = wanted else { return };
        let control = Control::new();
        self.real = Some(Real { of, control: control.clone(), found: None });
        let (tools, o) = (self.tools.clone(), self.shown.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            if control.cancelled() {
                return;
            }
            let c = control.clone();
            let found = cx.background_executor().spawn(async move { run::real_range(&tools, &job, &o, &c) }).await;
            this.update(cx, |t, cx| {
                // cancelled: something else is asked for by now
                if let Some(r) = t.real.as_mut().filter(|_| !control.cancelled()) {
                    r.found = Some(found);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// The others selected with `id`, while it is the main one.
    fn others(&self, id: u64) -> Vec<u64> {
        if self.watching.is_none() && self.sel.main() == Some(id) { self.sel.ids().to_vec() } else { vec![] }
    }

    /// A change of the tracks or attachments: for the others selected with `id` too.
    fn edit_tracks(&mut self, id: u64, f: impl FnOnce(&mut Job)) {
        let others = self.others(id);
        change_tracks(&mut self.list.lock().unwrap(), id, &others, self.live(), f);
    }

    /// Opens a track's edit line, `at`: its place in the list, or closes it.
    fn toggle_track(&mut self, id: u64, track: usize, at: usize, window: &Window, cx: &mut Context<Self>) {
        let l = self.list.lock().unwrap();
        let open = l.iter().find(|e| e.id == id).and_then(|e| OpenTrack::of(e.job.as_ref()?, id, track));
        drop(l);
        if self.track_open == open {
            self.track_open = None;
        } else {
            self.track_open = open;
            self.track_back = window.focused(cx);
            self.track_scroll.scroll_to_item(at);
        }
    }

    fn close_track(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.track_open = None;
        if let Some(back) = self.track_back.take() {
            window.focus(&back, cx);
        }
    }

    /// The name box shows the open track's: filled here, before the window is drawn.
    fn sync_title(&mut self, window: &Window, cx: &mut Context<Self>) {
        let main = self.sel.main();
        let found = self.track_open.as_ref().filter(|o| main == Some(o.id)).and_then(|o| {
            let l = self.list.lock().unwrap();
            let e = l.iter().find(|e| e.id == o.id)?;
            let job = e.job.as_ref().filter(|j| o.holds(j))?;
            Some((job.media.tracks[o.at].title.clone(), !running(e) && self.watching.is_none()))
        });
        if found.is_none() {
            self.track_open = None;
        }
        let switched = self.title_for != self.track_open;
        self.title_for = self.track_open.clone();
        let Some((title, free)) = found else { return };
        // only what changed elsewhere is written: a draw can come between typing and its Changed event
        let new = switched || self.title_held != title;
        self.title_box.update(cx, |b, cx| {
            if switched {
                b.reset_text(&title, window, cx);
            } else if new {
                b.set_text(&title, window, cx);
            }
            b.configure("Track name".into(), "".into(), free);
        });
        self.title_held = title;
    }

    fn set_default(&mut self, id: u64, track: usize, on: bool) {
        self.edit_tracks(id, |j| j.set_default(track, on));
    }

    fn set_forced(&mut self, id: u64, track: usize, on: bool) {
        self.edit_tracks(id, |j| j.set_forced(track, on));
    }

    /// Track `from` dragged onto the one at place `to`.
    fn move_track(&mut self, id: u64, from: usize, to: usize) {
        self.edit_tracks(id, |j| j.move_track(from, to));
    }

    fn step_track(&mut self, id: u64, track: usize, up: bool) {
        self.edit_tracks(id, |j| step_track(j, track, up));
        // it stays in sight
        let l = self.list.lock().unwrap();
        if let Some(at) = l.iter().find(|e| e.id == id).and_then(|e| e.job.as_ref()?.track_order().iter().position(|&i| i == track)) {
            self.track_scroll.scroll_to_item(at);
        }
    }

    fn add_attachments(&mut self, id: u64, others: Vec<u64>, picked: Vec<PathBuf>) {
        let live = self.live();
        change_tracks(&mut self.list.lock().unwrap(), id, &others, live, |j| {
            for p in picked {
                if !j.edits.attach.contains(&p) {
                    j.edits.attach.push(p);
                }
            }
        });
    }

    fn remove_attachment(&mut self, id: u64, file: &Path) {
        self.edit_tracks(id, |j| j.edits.attach.retain(|p| p != file));
    }

    /// The source `id` alone.
    fn set_chapters_file(&mut self, id: u64, file: Option<PathBuf>) {
        self.edit(id, |j| j.edits.chapters = file);
    }

    /// Files dropped on the Tracks tab: fonts are attached to `id`, a chapters file is its own; the rest are
    /// added as anywhere in the window.
    fn drop_on_tracks(&mut self, id: u64, paths: &[PathBuf], cx: &mut Context<Self>) {
        let (fonts, rest): (Vec<PathBuf>, Vec<PathBuf>) = paths.iter().cloned().partition(|p| text::dropped_on_tracks(p) == text::Dropped::Attach);
        if !fonts.is_empty() {
            self.add_attachments(id, self.others(id), fonts);
        }
        if !rest.iter().any(|p| text::dropped_on_tracks(p) == text::Dropped::Chapters) {
            return self.add_paths(rest, cx);
        }
        // only what it says makes a text file a chapters file
        cx.spawn(async move |this, cx| {
            let (mut chapters, rest) = cx
                .background_executor()
                .spawn(async move {
                    rest.into_iter().partition::<Vec<_>, _>(|p| text::dropped_on_tracks(p) == text::Dropped::Chapters && has_chapters(p))
                })
                .await;
            this.update(cx, |t, cx| {
                t.add_paths(rest, cx);
                if chapters.len() > 1 {
                    t.message = text::ONE_CHAPTERS_FILE.into();
                } else if let Some(file) = chapters.pop() {
                    t.set_chapters_file(id, Some(file));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_keep(&mut self, id: u64, track: usize, keep: bool) {
        self.edit_tracks(id, |j| {
            if let Some(t) = j.media.tracks.get_mut(track) {
                t.keep = keep;
            }
        });
    }

    fn set_lang(&mut self, id: u64, track: usize, lang: String) {
        self.edit_tracks(id, |j| {
            if let Some(t) = j.media.tracks.get_mut(track).filter(|t| t.file.is_some()) {
                t.lang = lang;
            }
        });
    }

    fn set_audio(&mut self, id: u64, track: usize, own: Option<AudioPick>) {
        self.edit_tracks(id, |j| {
            if let Some(t) = j.media.tracks.get_mut(track).filter(|t| t.kind == Kind::Audio) {
                t.audio = own;
            }
        });
    }

    /// One subtitle track of a source can be burned in: choosing one puts the others back.
    fn set_burn(&mut self, id: u64, track: usize, on: bool) {
        self.edit_tracks(id, |j| {
            if j.media.tracks.get(track).is_some_and(|t| t.kind == Kind::Subtitle) {
                for (i, t) in j.media.tracks.iter_mut().enumerate().filter(|(_, t)| t.kind == Kind::Subtitle) {
                    t.burn = if i == track { on } else { t.burn && !on };
                }
            }
        });
    }

    fn remove_track(&mut self, id: u64, track: usize) {
        // the indices after it move down
        self.track_open = self.track_open.take().filter(|o| o.id != id);
        self.edit(id, |j| {
            if j.media.tracks.get(track).is_some_and(|t| t.file.is_some()) {
                j.remove_track(track);
            }
        });
        if let Some(e) = self.list.lock().unwrap().iter_mut().find(|e| e.id == id) {
            let job = &e.job;
            e.pairs.retain(|p| job.iter().flat_map(|j| &j.media.tracks).any(|t| t.file.as_ref() == Some(&p.path)));
        }
    }

    /// The selected source's choices and options for every other source that is not running.
    fn apply_to_all(&mut self) {
        let Some(id) = self.sel.main() else { return };
        let live = self.live();
        let mut l = self.list.lock().unwrap();
        let found = l.iter().find(|e| e.id == id).and_then(|e| Some((e.job.clone()?, e.options.clone(), e.profile.clone())));
        let Some((from, options, profile)) = found else { return };
        for e in l.iter_mut().filter(|e| e.id != id && !running(e)) {
            let changed = match &mut e.job {
                Some(job) => {
                    let before = job.clone();
                    queue::apply_to_all(&from, job);
                    *job != before
                }
                None => false,
            };
            if changed {
                stale(e, live);
            }
        }
        if self.watching.is_none() {
            let others: Vec<u64> = l.iter().map(|e| e.id).filter(|&i| i != id).collect();
            change_in(&mut l, &others, |_| options.clone(), Some(&profile), live);
            self.collapsed.remove(&profile);
        }
    }

    // ---- running

    /// Start: the sources that are waiting, failed or cancelled (all, when everything is done),
    /// one at a time on a worker thread. Each has its own options, checked there.
    fn start(&mut self, cx: &mut Context<Self>) {
        if !self.can_start() {
            if self.waits_for_read() {
                self.start_when_read = true;
                self.message.clear();
                self.cancel_ending();
                cx.notify();
            }
            return;
        }
        self.profile_row = None;
        self.launch(None, queue::runnable, cx);
    }

    fn can_retry(&self) -> bool {
        self.live() || (!self.running && !self.blocked && !self.busy() && !self.filters.clicked() && !self.bad_trims(queue::failed))
    }

    /// Queues every failed source: in the live run, or in a run of their own.
    fn retry_failed(&mut self, cx: &mut Context<Self>) {
        if !self.can_retry() {
            return;
        }
        if !self.running {
            self.profile_row = None;
            self.launch(None, queue::failed, cx);
            return;
        }
        for e in self.list.lock().unwrap().iter_mut().filter(|e| matches!(e.runs(), Some(State::Failed { .. }))) {
            (e.state, e.queued, e.in_run, e.edited) = (State::Waiting, true, true, None);
        }
        self.read_later(|e| e.queued, cx);
    }

    /// Moves the selected sources one place up or down, inside their group; the running one stays.
    fn move_selected(&mut self, up: bool, cx: &mut Context<Self>) {
        queue::step_rows(&mut self.list.lock().unwrap(), |e| self.sel.contains(e.id), running, |a, b| a.profile == b.profile, up);
        cx.notify();
    }

    /// The source `from` was dragged onto `to`: the selected ones go with a selected one.
    /// Onto a row of another profile's group they take that profile, as when it is chosen.
    fn drop_source(&mut self, from: u64, to: u64) {
        let (live, watching) = (self.live(), self.watching.is_some());
        let mut l = self.list.lock().unwrap();
        let at = |id| l.iter().position(|e| e.id == id);
        let (Some(i), Some(j)) = (at(from), at(to)) else { return };
        let moved = if self.sel.contains(from) { self.sel.ids().to_vec() } else { vec![from] };
        let target = l[j].profile.clone();
        let others: Vec<u64> = l.iter().filter(|e| moved.contains(&e.id) && !running(e) && e.profile != target).map(|e| e.id).collect();
        let text = if others.is_empty() {
            None
        } else {
            let text = target.as_deref().and_then(|n| self.profiles.get(n)).map(|(_, t)| t.to_string());
            // a group without a profile takes none, and a watch keeps its options
            let Some(text) = text.filter(|_| !watching) else { return };
            Some(text)
        };
        queue::drop_rows(&mut l, |e| moved.contains(&e.id), running, i, j);
        if let Some(text) = text {
            change_in(&mut l, &others, |o| settings::apply_profile(&text, o), Some(&target), live);
            self.collapsed.remove(&target);
            // the tabs may show one of them
            self.opts_for = None;
        }
    }

    /// The options of this moment made ready for a watch; None: they cannot be, and the message says why.
    fn run_options(&mut self, cx: &mut Context<Self>) -> Option<Options> {
        // the script's text is read once, for the whole batch
        let mut options = self.shown.clone();
        let ready = run::make_ready(&self.tools, &mut options, self.filters.installed.as_ref().map(|e| e.ort));
        let converts = options.mode == Mode::Convert && options.video != VideoCodec::Copy;
        if converts && ready != Err(NotReady::Engine) && !options.filters.models().is_empty() {
            self.check_model_file(cx);
        }
        match ready {
            Ok(()) => {
                if converts && options.filters.script.is_some() {
                    self.filters.script_gone = false;
                }
            }
            Err(e) => {
                if matches!(e, NotReady::Script(_)) {
                    self.filters.script_gone = true;
                }
                self.message = e.message().into();
                return None;
            }
        }
        Some(options)
    }

    /// Queues the sources and starts the worker; with a watch, the looking at its folder too.
    fn launch(&mut self, watch: Option<(Watch, Options)>, pick: fn(&[Option<&State>]) -> Vec<usize>, cx: &mut Context<Self>) {
        {
            let mut l = self.list.lock().unwrap();
            let todo = {
                let states: Vec<Option<&State>> = l.iter().map(Entry::runs).collect();
                pick(&states)
            };
            for e in l.iter_mut() {
                e.queued = false;
                e.in_run = false;
                e.watched = None;
                e.edited = None;
            }
            for i in todo {
                l[i].state = State::Waiting;
                l[i].queued = true;
                l[i].in_run = true;
            }
        }
        let (control, finished) = self.new_run();
        self.ran = Arc::default();
        self.watching = watch.map(|(w, options)| Watching::new(w, options, control.clone(), cx));
        self.spawn_worker(control, finished, cx);
        self.read_later(|e| e.queued, cx);
    }

    /// Starts the worker on what is queued, and follows it.
    fn spawn_worker(&mut self, control: Control, finished: Arc<AtomicBool>, cx: &mut Context<Self>) {
        let (list, tools, kept) = (self.list.clone(), self.tools.clone(), self.kept.clone());
        let watch = self.watching.as_ref().map(|w| w.watch.clone());
        let (drained, ran) = (self.drained.clone(), self.ran.clone());
        let engine = self.filters.installed.as_ref().map(|e| e.ort);
        let problem: Arc<OnceLock<String>> = Arc::default();
        self.problem = Some(problem.clone());
        std::thread::spawn(move || {
            let _done = Done(finished);
            kept.end();
            if let Some(any) = work(&list, &tools, engine, &problem, &control, watch.as_deref()) {
                ran.fetch_or(any, Ordering::SeqCst);
                drained.store(true, Ordering::SeqCst);
            }
        });
        self.follow(cx);
    }

    /// Puts a new run's handle in the slot, for its thread to be started with.
    fn new_run(&mut self) -> (Control, Arc<AtomicBool>) {
        self.start_when_read = false;
        self.join_note = None;
        self.cancel_ending();
        // only an automatic check can be live here: it makes way, without being waited for
        self.filters.cancel();
        // the preview's worker too
        if let Some(r) = self.preview_slot.lock().unwrap().as_ref() {
            r.control.cancel();
        }
        self.message.clear();
        self.drained = Arc::default();
        let control = Control::new();
        let finished = Arc::new(AtomicBool::new(false));
        *self.slot.lock().unwrap() = Some(RunHandle { control: control.clone(), finished: finished.clone() });
        (control, finished)
    }

    /// Follows the run whose thread was started, until it is over.
    fn follow(&mut self, cx: &mut Context<Self>) {
        self.running = true;
        self.sig = self.signature();
        // only while a run is live
        self.poll = Some(cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            match this.update(cx, |t, cx| t.poll(cx)) {
                Ok(true) => {}
                _ => break,
            }
        }));
        cx.notify();
    }

    fn cancel(&self) {
        if let Some(r) = self.slot.lock().unwrap().as_ref() {
            r.control.cancel();
        }
    }

    /// The Control of the run that is live or was the last one.
    fn run_control(&self) -> Option<Control> {
        self.slot.lock().unwrap().as_ref().map(|r| r.control.clone())
    }

    fn paused(&self) -> bool {
        self.running && self.run_control().is_some_and(|c| c.paused())
    }

    /// Paused and not being resumed: the preview may run.
    fn holding(&self) -> bool {
        !self.resuming && self.paused()
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        let Some(control) = self.run_control().filter(|_| !self.resuming) else { return };
        self.message.clear();
        if !control.paused() {
            if let Err(e) = control.pause() {
                self.message = format!("Cannot pause: {e}");
            }
            return;
        }
        // the preview ends first
        self.resuming = true;
        preview::end_kept(&self.kept, &self.preview_slot);
        let slot = self.preview_slot.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().spawn(async move { shutdown(&slot, Duration::from_secs(10)) }).await;
            this.update(cx, |t, cx| {
                control.resume();
                t.resuming = false;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The job of source `id` is cancelled, if the run is still at it; the run goes on.
    fn skip(&self, id: u64) {
        if let Some(c) = self.run_control() {
            c.skip(id);
        }
    }

    fn toggle_stop_after(&self, id: u64) {
        if let Some(c) = self.run_control() {
            c.toggle_stop_after(id);
        }
    }

    /// What the worker did in the list, as one number: the window changes only when it changes.
    fn signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        let now = self.run_control().map_or_else(Instant::now, |c| c.now());
        for e in self.list.lock().unwrap().iter() {
            e.id.hash(&mut h);
            e.queued.hash(&mut h);
            match &e.state {
                State::Waiting => 0u8.hash(&mut h),
                State::Running { stage, progress, fps, left, started } => {
                    1u8.hash(&mut h);
                    stage.hash(&mut h);
                    ((progress * 1000.) as u32).hash(&mut h);
                    (*fps as u32).hash(&mut h);
                    left.map(|l| l.round() as u64).hash(&mut h);
                    // the total time left changes with the clock
                    now.duration_since(*started).as_secs().hash(&mut h);
                }
                State::Done { .. } => 2u8.hash(&mut h),
                State::Failed { .. } => 3u8.hash(&mut h),
                State::Cancelled => 4u8.hash(&mut h),
            }
        }
        if let Some((stage, progress)) = self.joining.as_ref().and_then(|j| j.live()) {
            stage.hash(&mut h);
            ((progress * 1000.) as u32).hash(&mut h);
        }
        h.finish()
    }

    /// What the 100 ms timer does. False: the run is over.
    fn poll(&mut self, cx: &mut Context<Self>) -> bool {
        let over = self.slot.lock().unwrap().as_ref().map_or(true, |r| r.finished.load(Ordering::SeqCst));
        let sig = self.signature();
        if let Some(message) = self.problem.as_ref().and_then(|p| p.get().cloned()) {
            self.problem = None;
            self.message = message;
            self.check_script(cx);
            self.check_model_file(cx);
            cx.notify();
        }
        if over {
            // cancelled, or told to stop, since the worker ended: no other one
            let old = self.run_control().filter(|c| !c.cancelled() && !c.stop_after());
            let stopped = old.is_none();
            let mut l = self.list.lock().unwrap();
            // changed or added after the worker had found nothing more to do: another takes it
            if let Some(old) = old.filter(|_| self.drained.load(Ordering::SeqCst) && l.iter().any(|e| e.queued)) {
                drop(l);
                let paused = old.paused() && !self.resuming;
                let message = std::mem::take(&mut self.message);
                let (control, finished) = self.new_run();
                self.message = message;
                if paused {
                    // nothing runs yet: it cannot fail
                    let _ = control.pause();
                }
                self.spawn_worker(control, finished, cx);
                return false;
            }
            l.iter_mut().for_each(|e| e.queued = false);
            drop(l);
            self.running = false;
            self.watching = None;
            self.join_ended(cx);
            if self.run_control().is_some_and(|c| c.memory_failed()) {
                self.message = "The queue stopped: the AI model failed, see the file's error".into();
            }
            // first: no update starts once the PC is to be let go
            self.run_ended(stopped, cx);
            self.auto_check(cx);
        }
        self.save_on_state(cx);
        if over || sig != self.sig {
            self.sig = sig;
            // progress is not saved; a change of state was, above
            self.saving.quiet = !over;
            // the watch's worker drops sources
            let l = self.list.lock().unwrap();
            let order: Vec<u64> = l.iter().map(|e| e.id).collect();
            self.sel.retain(&order, order.first().copied());
            cx.notify();
        }
        !over
    }

    /// The folder of the last finished output.
    fn last_output(&self) -> Option<PathBuf> {
        let l = self.list.lock().unwrap();
        l.iter().rev().find_map(|e| match &e.state {
            State::Done { output, .. } => output.parent().map(Path::to_path_buf),
            _ => None,
        })
    }

    /// Drive builds: starts once everything is read. True when it started or there is nothing to start.
    #[cfg(feature = "drive")]
    fn try_start(&mut self, cx: &mut Context<Self>) -> bool {
        if self.busy() {
            return false;
        }
        self.start(cx);
        true
    }
}

/// The system asked the program to end: the end of a session, off Windows.
#[cfg(not(windows))]
static ENDED: Mutex<(Option<Instant>, Option<std::task::Waker>)> = Mutex::new((None, None));

#[cfg(not(windows))]
fn on_signal() {
    let mut ended = ENDED.lock().unwrap();
    // a session's end sends two at once; asked again later, it is stuck: the encoders end with this process
    if ended.0.get_or_insert_with(Instant::now).elapsed() > Duration::from_secs(2) {
        std::process::exit(1);
    }
    if let Some(waker) = ended.1.take() {
        waker.wake();
    }
}

#[cfg(not(windows))]
async fn ended() {
    std::future::poll_fn(|t| {
        let mut ended = ENDED.lock().unwrap();
        ended.1 = Some(t.waker().clone());
        if ended.0.is_some() { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
    .await
}

/// The preview or the code window, for a scripted UI run.
#[cfg(feature = "drive")]
pub(crate) fn drive_window(name: &str, cx: &App) -> Option<gpui::AnyWindowHandle> {
    cx.windows().into_iter().find(|w| match name {
        "preview" => w.downcast::<preview::PreviewWindow>().is_some(),
        "code" => w.downcast::<code::CodeWindow>().is_some(),
        _ => false,
    })
}

pub fn run(hidden: bool) {
    // before any other thread starts
    #[cfg(not(windows))]
    run::on_end_signals(on_signal);
    let loaded = settings::load();
    let tools = Tools::find();
    let slot: Slot = Arc::default();
    let after = slot.clone();
    let engine_slot: Slot = Arc::default();
    let engine_after = engine_slot.clone();
    let preview_slot: Slot = Arc::default();
    let preview_after = preview_slot.clone();
    application().run(move |cx: &mut App| {
        cx.bind_keys([KeyBinding::new("tab", Tab, None), KeyBinding::new("shift-tab", TabPrev, None)]);
        widgets::bind_keys(cx);
        #[cfg(target_os = "macos")]
        crate::app::mac::install(cx);
        #[cfg(target_os = "linux")]
        crate::app::desktop::start(cx);
        // quitting saves and stops the run, as at logoff
        #[cfg(not(windows))]
        cx.spawn(async move |cx| {
            ended().await;
            cx.update(|cx| cx.quit());
        })
        .detach();
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(900.), px(620.)), cx);
        let open = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(720.), px(480.))),
                focus: !hidden,
                show: !hidden,
                titlebar: Some(TitlebarOptions { title: Some("Synmux".into()), ..Default::default() }),
                app_id: Some(APP_ID.into()),
                // no 30 fps in power saver
                #[cfg(target_os = "linux")]
                low_power_frame_interval: None,
                ..Default::default()
            },
            move |window, cx| {
                Theme::install(window, cx);
                #[cfg(target_os = "linux")]
                crate::app::frame::opening(window, bounds.size);
                // SYNMUX_HIDDEN: gpui refuses bounds outside the display, so the window is made
                // unseen, then shown away from every screen, without focus
                #[cfg(all(windows, feature = "drive"))]
                {
                    if hidden {
                        crate::app::winapi::show_off(window, bounds.size, cx);
                    }
                }
                let view =
                    cx.new(|cx| MainWindow::new(loaded, tools, slot.clone(), engine_slot.clone(), preview_slot.clone(), window, cx));
                view.update(cx, |t, cx| {
                    t.auto_check(cx);
                    t.clean_old(cx);
                    // for the gear's dot and the settings page
                    t.read_tools(cx);
                    if !cfg!(windows) {
                        t.read_choices(cx);
                    }
                });
                // the options are saved when the window is asked to close, and a live run is stopped
                // (the code after run() waits for it)
                let saved = view.clone();
                window.on_window_should_close(cx, move |_, cx| {
                    saved.update(cx, |t, cx| t.leave(cx));
                    true
                });
                // Runs on every quit. At logoff gpui exits the process right after it, so run() never
                // returns and the window still exists: save, stop the run and wait for its temp files to go.
                let (quit_view, quit_slot) = (view.clone(), slot);
                cx.on_app_quit(move |cx| {
                    if !cx.windows().is_empty() {
                        quit_view.read(cx).save_at_exit();
                        quit_view.update(cx, |t, cx| {
                            t.start_when_read = false;
                            t.close_list();
                            t.save_code(cx);
                        });
                        // cancelled first, so both stop at once
                        quit_view.read(cx).filters.cancel();
                        quit_view.read(cx).cancel_reads();
                        preview::end_kept(&quit_view.read(cx).kept, &preview_slot);
                        // on macOS the process ends after this: the longer waits after run() are not reached
                        let wait = Duration::from_secs(if cfg!(target_os = "macos") { 10 } else { 3 });
                        shutdown(&quit_slot, wait);
                        shutdown(&engine_slot, wait);
                        shutdown(&preview_slot, wait);
                    } else if cfg!(target_os = "macos") {
                        // terminate: ends the process here and run() never returns: its waits are made now
                        shutdown(&quit_slot, Duration::from_secs(10));
                        shutdown(&engine_slot, Duration::from_secs(10));
                        shutdown(&preview_slot, Duration::from_secs(10));
                    }
                    async {}
                })
                .detach();
                // automated checks (drive builds): SYNMUX_ADD adds `|`-separated paths, SYNMUX_AUTOSTART=1
                // starts once everything is read
                #[cfg(feature = "drive")]
                {
                    if let Some(paths) = std::env::var_os("SYNMUX_ADD") {
                        let paths: Vec<PathBuf> =
                            paths.to_string_lossy().split('|').filter(|p| !p.is_empty()).map(PathBuf::from).collect();
                        view.update(cx, |t, cx| t.add_paths(paths, cx));
                    }
                    if std::env::var_os("SYNMUX_AUTOSTART").is_some() {
                        let v = view.downgrade();
                        window
                            .spawn(cx, async move |cx| loop {
                                cx.background_executor().timer(Duration::from_millis(300)).await;
                                match cx.update(|_, cx| v.update(cx, |t, cx| t.try_start(cx))) {
                                    Ok(Ok(false)) => {}
                                    _ => break,
                                }
                            })
                            .detach();
                    }
                    crate::app::drive::start(window, cx);
                }
                // the window's own handle is made with it: set the title bar once it is there
                window.defer(cx, |window, cx| theme::apply_caption(window, cx));
                view
            },
        );
        cx.spawn(async move |cx| {
            if let Err(e) = open.await {
                eprintln!("cannot open the window: {e:#}");
                // on macOS quit() ends the process with 0, before run() can return
                if cfg!(target_os = "macos") {
                    std::process::exit(1);
                }
                FAILED.store(true, Ordering::Relaxed);
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        if !hidden {
            cx.activate(true);
        }
    });
    // closing the window while a run is live stops it too, and waits for its temp files to go
    shutdown(&after, Duration::from_secs(10));
    shutdown(&engine_after, Duration::from_secs(10));
    shutdown(&preview_after, Duration::from_secs(10));
    if FAILED.load(Ordering::Relaxed) {
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use synmux_core::media::model::Media;

    fn entry(id: u64) -> Entry {
        let track = |lang: &str| Track { kind: Kind::Audio, index: 0, mkv_id: None, file: None, codec: "aac".into(), lang: lang.into(), title: String::new(), channels: 2, hz: 0, bits16: false, default: false, forced: false, video: None, duration: 0.0, keep: true, audio: None, burn: false };
        let media = Media { path: "v.mkv".into(), matroska: true, duration: 1., start: 0., tracks: vec![track("jpn"), track("eng")], attachments: 0, chapters: 0 };
        Entry {
            id,
            path: "v.mkv".into(),
            job: Some(Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() }),
            error: None,
            state: State::Done { output: PathBuf::new(), seconds: 0, note: String::new() },
            queued: false,
            in_run: false,
            read: Control::new(),
            trim: Default::default(),
            watched: None,
            options: Options::default(),
            edited: None,
            saved: None,
            later: false,
            stamp: None,
            note: None,
            profile: None,
            pairs: vec![],
            lacks: vec![],
            held: false,
        }
    }

    #[test]
    fn code_goes_to_the_rows_that_can_take_it() {
        let mut l: Vec<Entry> = (0..3).map(entry).collect();
        l[1].state = State::Running { stage: String::new(), progress: 0., fps: 0., left: None, started: std::time::Instant::now() };
        l[2].state = State::Waiting;
        let (h1, h2) = (Some(PathBuf::from("h1.vpy")), Some(PathBuf::from("h2.vpy")));
        // a finished row while a batch is live, and a running one, keep theirs
        assert_eq!(code::script_rows(&mut l, &[0, 1, 2], &h1, true), [2]);
        assert_eq!(l.iter().map(|e| e.options.filters.script.clone()).collect::<Vec<_>>(), [None, None, h1.clone()]);
        assert!(matches!(l[0].state, State::Done { .. }));
        // no batch: the finished row takes it and waits again
        for to in [&h1, &h2, &h1, &None] {
            assert_eq!(code::script_rows(&mut l, &[0, 1, 2], to, false), [0, 2]);
            assert_eq!([&l[0].options.filters.script, &l[2].options.filters.script], [to, to]);
            assert_eq!(l[1].options.filters.script, None);
            assert!(matches!(l[0].state, State::Waiting));
        }
    }

    #[test]
    fn a_track_change_goes_to_the_selected_rows() {
        let mut l: Vec<Entry> = (0..4).map(entry).collect();
        l[2].held = true;
        change_tracks(&mut l, 0, &[0, 1, 2], false, |j| j.set_title(1, "Dub"));
        let titles: Vec<&str> = l.iter().map(|e| e.job.as_ref().unwrap().media.tracks[1].title.as_str()).collect();
        // a held row too: the note says all the selected
        assert_eq!(titles, ["Dub", "Dub", "Dub", ""]);
        let stale: Vec<bool> = l.iter().map(|e| matches!(e.state, State::Waiting)).collect();
        assert_eq!(stale, [true, true, true, false]);
        change_tracks(&mut l, 0, &[0, 1], false, |j| j.keep_chapters = false);
        assert_eq!(l.iter().map(|e| e.job.as_ref().unwrap().keep_chapters).collect::<Vec<_>>(), [false, false, true, true]);
        // an open edit line knows its track by more than its place
        let job = l[0].job.as_mut().unwrap();
        let open = OpenTrack::of(job, 0, 1).unwrap();
        job.media.tracks[1].file = Some("other.mka".into());
        assert!(!open.holds(job));
        // no change: nothing goes stale
        change_tracks(&mut l, 3, &[], false, |j| step_track(j, 0, true));
        assert!(matches!(l[3].state, State::Done { .. }));
        change_tracks(&mut l, 3, &[], false, |j| step_track(j, 0, false));
        assert_eq!(l[3].job.as_ref().unwrap().track_order(), [1, 0]);
    }
}
