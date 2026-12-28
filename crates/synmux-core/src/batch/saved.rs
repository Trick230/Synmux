// The saved list (queue.json beside settings.txt): its format, the lock that gives it one owner, the thread that
// writes it, how a row is built again, and the temporary folders a dead run left. No GUI code.
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Map, Value};

use super::pairs::{self, How, Pair, Unused};
use super::queue::{keys, Key};
use super::settings;
use crate::convert::run::{move_noreplace, Control, Temp, MARKER};
use crate::media::model::{AudioCodec, AudioPick, Job, Kind, Options, RateMode, Track};
use crate::media::probe;
use crate::tools::Tools;

const VERSION: u64 = 1;

/// How many notes of temporary folders are kept at most, the newest.
const NOTES: usize = 32;

const KINDS: [(Kind, &str); 3] = [(Kind::Video, "video"), (Kind::Audio, "audio"), (Kind::Subtitle, "subtitle")];
const CODECS: [(AudioCodec, &str); 4] = [(AudioCodec::Copy, "copy"), (AudioCodec::Opus, "opus"), (AudioCodec::Aac, "aac"), (AudioCodec::Flac, "flac")];
const RATES: [(RateMode, &str); 4] = [(RateMode::Vbr, "vbr"), (RateMode::Cvbr, "cvbr"), (RateMode::Abr, "abr"), (RateMode::Cbr, "cbr")];
const HOWS: [(How, &str); 6] =
    [(How::Name, "name"), (How::Episode, "episode"), (How::Doubtful, "doubtful"), (How::Only, "only"), (How::Hand, "hand"), (How::Order, "order")];

fn name<T: PartialEq>(all: &[(T, &'static str)], v: T) -> &'static str {
    all.iter().find(|(x, _)| *x == v).map_or("", |(_, k)| *k)
}

fn named<T: Copy>(all: &[(T, &str)], v: &Value) -> Option<T> {
    v.as_str().and_then(|v| all.iter().find(|(_, k)| *k == v)).map(|(x, _)| *x)
}

/// A source file's length and time, to tell whether it changed.
pub type Stamp = (u64, u64);

pub fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let time = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((m.len(), time.as_nanos() as u64))
}

/// A row's state as it is saved; a running one is saved as waiting.
#[derive(Clone, Debug, PartialEq)]
pub enum Saved {
    Waiting,
    Cancelled,
    Failed(String),
}

/// A row of which the window knows the job, or never did.
#[derive(Clone)]
pub struct Built {
    pub path: PathBuf,
    pub stamp: Option<Stamp>,
    pub options: Options,
    pub trim: [String; 2],
    pub state: Saved,
    pub job: Option<Job>,
    pub profile: Option<String>,
    pub pairs: Vec<Pair>,  // of the job's external tracks
    pub extras: Vec<Extra>, // still to be read into the job
}

/// An extra file on its way to a row.
#[derive(Clone, Debug, PartialEq)]
pub struct Extra {
    pub path: PathBuf,
    pub how: How,
    pub lang: String,
}

impl Extra {
    fn record(&self) -> Value {
        json!({"path": self.path.to_string_lossy(), "how": name(&HOWS, self.how), "lang": self.lang})
    }
}

impl Built {
    /// Whether every path of it can be written down as it is.
    pub fn savable(&self) -> bool {
        let tracks = self.job.iter().flat_map(|j| j.media.tracks.iter().filter_map(|t| t.file.as_deref()));
        let o = &self.options.filters;
        let used = [o.model.as_deref(), o.model2.as_deref(), o.script.as_deref()];
        let added = self.job.iter().flat_map(|j| j.edits.attach.iter().chain(&j.edits.chapters).map(PathBuf::as_path));
        std::iter::once(self.path.as_path()).chain(tracks).chain(added).chain(self.extras.iter().map(|x| x.path.as_path())).chain(used.into_iter().flatten()).all(|p| p.to_str().is_some())
    }
}

#[derive(Clone)]
pub enum Row {
    /// Read from the file and not built again since: written back as it was.
    Raw(Arc<Value>),
    /// The same, with what could change meanwhile: the options, the trim and files added.
    Edited(Arc<Value>, Box<Built>),
    Built(Box<Built>),
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub rows: Vec<Row>,
    pub temps: Vec<Temp>,
    pub unused: Vec<Unused>,
}

/// The options without what belongs to the app.
fn options_text(o: &Options) -> String {
    settings::render(o).split_inclusive('\n').filter(|l| !l.starts_with("auto_update=")).collect()
}

fn choices(t: &Track) -> Map<String, Value> {
    let audio = t.audio.map(|a| json!({"codec": name(&CODECS, a.codec), "rate": a.rate.map(|r| name(&RATES, r)), "number": a.number, "bits": a.bits}));
    let mut m = Map::new();
    m.insert("keep".into(), t.keep.into());
    m.insert("audio".into(), audio.into());
    m.insert("burn".into(), t.burn.into());
    m
}

fn built(b: &Built) -> Value {
    let (state, error) = match &b.state {
        Saved::Waiting => ("waiting", None),
        Saved::Cancelled => ("cancelled", None),
        Saved::Failed(e) => ("failed", Some(e)),
    };
    let mut row = json!({
        "path": b.path.to_string_lossy(),
        "size": b.stamp.map(|s| s.0),
        "modified": b.stamp.map(|s| s.1),
        "options": options_text(&b.options),
        "trim": b.trim,
        "state": state,
    });
    if let Some(e) = error {
        row["error"] = e.as_str().into();
    }
    if let Some(p) = &b.profile {
        row["profile"] = p.as_str().into();
    }
    let mut external = vec![];
    if let Some(job) = &b.job {
        let mut own = vec![];
        for (i, (key, t)) in keys(&job.media.tracks).into_iter().zip(&job.media.tracks).enumerate() {
            let mut m = choices(t);
            // only where they differ from what the file says
            if let Some((title, default, forced)) = job.edits.was.get(&i) {
                if &t.title != title {
                    m.insert("title".into(), t.title.clone().into());
                }
                if t.default != *default {
                    m.insert("default".into(), t.default.into());
                }
                if t.forced != *forced {
                    m.insert("forced".into(), t.forced.into());
                }
            }
            match (key, &t.file) {
                (Some((kind, lang, n)), _) => {
                    m.insert("kind".into(), name(&KINDS, kind).into());
                    m.insert("lang".into(), lang.into());
                    m.insert("n".into(), n.into());
                    own.push(Value::Object(m));
                }
                (None, Some(file)) => {
                    m.insert("path".into(), file.to_string_lossy().into_owned().into());
                    m.insert("lang".into(), t.lang.clone().into());
                    if let Some(p) = b.pairs.iter().find(|p| &p.path == file) {
                        m.insert("how".into(), name(&HOWS, p.how).into());
                        if p.fine {
                            m.insert("fine".into(), true.into());
                        }
                    }
                    external.push(Value::Object(m));
                }
                (None, None) => {}
            }
        }
        row["tracks"] = own.into();
        row["chapters"] = job.keep_chapters.into();
        row["attachments"] = job.keep_attachments.into();
        let e = &job.edits;
        if !e.order.is_empty() {
            row["order"] = e.order.clone().into();
        }
        if !e.attach.is_empty() {
            row["attach"] = e.attach.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>().into();
        }
        if let Some(p) = &e.chapters {
            row["chapters_file"] = p.to_string_lossy().into_owned().into();
        }
    }
    external.extend(b.extras.iter().map(Extra::record));
    row["external"] = external.into();
    row
}

/// A record as read, with the options, the trim and the profile of now and the files added since.
pub fn edited(raw: &Value, options: &Options, trim: &[String; 2], profile: Option<&str>, extras: &[Extra]) -> Value {
    let mut row = raw.clone();
    row["options"] = options_text(options).into();
    row["trim"] = json!(trim);
    if let Some(p) = profile {
        row["profile"] = p.into();
    } else if let Some(row) = row.as_object_mut() {
        row.remove("profile");
    }
    let mut external: Vec<Value> = externals(raw).cloned().collect();
    for x in extras {
        let p = x.path.to_string_lossy();
        if !external.iter().any(|v| v["path"].as_str() == Some(&*p)) {
            external.push(x.record());
        }
    }
    row["external"] = external.into();
    row
}

/// The file's text.
pub fn render(s: &Snapshot) -> String {
    let sources: Vec<Value> = s.rows.iter().map(|r| match r {
        Row::Raw(v) => Value::clone(v),
        Row::Edited(v, b) => edited(v, &b.options, &b.trim, b.profile.as_deref(), &b.extras),
        Row::Built(b) => built(b),
    })
    .collect();
    let newest = &s.temps[s.temps.len().saturating_sub(NOTES)..];
    let temps: Vec<Value> = newest.iter().map(|t| json!({"dir": t.dir.to_str(), "path": t.path.to_str(), "token": t.token})).collect();
    let unused = |hand| -> Vec<Option<&str>> { s.unused.iter().filter(|u| u.hand == hand).map(|u| u.path.to_str()).collect() };
    json!({"version": VERSION, "temp": temps, "sources": sources, "unused": unused(false), "unused_hand": unused(true)}).to_string()
}

/// A row as read.
pub struct Loaded {
    pub raw: Arc<Value>,
    pub path: PathBuf,
    pub options: Options,
    pub trim: [String; 2],
    pub state: Saved,
    pub profile: Option<String>,
    /// Something in it is not known here: it stays as it is.
    pub unknown: bool,
}

#[derive(Default)]
pub struct Read {
    pub rows: Vec<Loaded>,
    pub temps: Vec<Temp>,
    pub unused: Vec<Unused>,
}

#[derive(Debug, PartialEq)]
pub enum Bad {
    Newer,
    Broken,
}

/// What a track keeps, when every value of it is known.
fn choice(v: &Value) -> Option<(bool, Option<AudioPick>, bool)> {
    let audio = match &v["audio"] {
        Value::Null => None,
        a => Some(AudioPick {
            codec: named(&CODECS, &a["codec"])?,
            rate: if a["rate"].is_null() { None } else { Some(named(&RATES, &a["rate"])?) },
            number: u32::try_from(a["number"].as_u64()?).ok()?,
            bits: u32::try_from(a["bits"].as_u64()?).ok()?,
        }),
    };
    Some((v["keep"].as_bool()?, audio, v["burn"].as_bool()?))
}

fn own_key(v: &Value) -> Option<Key> {
    Some((named(&KINDS, &v["kind"])?, v["lang"].as_str()?.to_string(), usize::try_from(v["n"].as_u64()?).ok()?))
}

fn list(v: &Value) -> Option<&[Value]> {
    match v {
        Value::Null => Some(&[]),
        v => v.as_array().map(Vec::as_slice),
    }
}

/// A track order as saved: a permutation of the first tracks.
fn order_of(v: &Value) -> Option<Vec<usize>> {
    let all: Vec<usize> = v.as_array()?.iter().map(|v| usize::try_from(v.as_u64()?).ok()).collect::<Option<_>>()?;
    let mut sorted = all.clone();
    sorted.sort_unstable();
    sorted.iter().enumerate().all(|(k, &i)| k == i).then_some(all)
}

fn text_or_none(v: &Value) -> bool {
    v.is_null() || v.is_string()
}

/// Whether a track's name and flags, where saved, are of their types.
fn known_names(t: &Value) -> bool {
    let flag = |v: &Value| v.is_null() || v.is_boolean();
    text_or_none(&t["title"]) && flag(&t["default"]) && flag(&t["forced"])
}

fn row(v: &Value) -> Option<Loaded> {
    let path = PathBuf::from(v.as_object()?.get("path")?.as_str()?);
    let text = v["options"].as_str();
    let options = settings::parse(text.unwrap_or(""));
    // a value this version does not know does not come out as it went in
    let back = options_text(&options);
    let known_options = text.is_some_and(|t| t.lines().all(|l| back.lines().any(|b| b == l)));
    let trim = match &v["trim"] {
        Value::Null => Some(Default::default()),
        t => t.as_array().filter(|t| t.len() == 2).and_then(|t| Some([t[0].as_str()?.to_string(), t[1].as_str()?.to_string()])),
    };
    let state = match (&v["state"], v["state"].as_str()) {
        (Value::Null, _) | (_, Some("waiting")) => Some(Saved::Waiting),
        (_, Some("cancelled")) => Some(Saved::Cancelled),
        (_, Some("failed")) => Some(Saved::Failed(v["error"].as_str().unwrap_or("").to_string())),
        _ => None,
    };
    let known_tracks = list(&v["tracks"]).is_some_and(|l| l.iter().all(|t| own_key(t).is_some() && choice(t).is_some() && known_names(t)));
    // an external file still to be read has only its path
    let known_external = list(&v["external"]).is_some_and(|l| l.iter().all(|t| t["path"].is_string() && (t["keep"].is_null() || choice(t).is_some()) && known_names(t)));
    let known_edits = (v["order"].is_null() || order_of(&v["order"]).is_some())
        && list(&v["attach"]).is_some_and(|l| l.iter().all(Value::is_string))
        && text_or_none(&v["chapters_file"]);
    let unknown = !(known_options && known_tracks && known_external && known_edits && trim.is_some() && state.is_some());
    let profile = v["profile"].as_str().map(String::from);
    Some(Loaded { raw: Arc::new(v.clone()), path, options, trim: trim.unwrap_or_default(), state: state.unwrap_or(Saved::Waiting), profile, unknown })
}

pub fn parse(text: &str) -> Result<Read, Bad> {
    let v: Value = serde_json::from_str(text).map_err(|_| Bad::Broken)?;
    match v["version"].as_u64() {
        Some(VERSION) => {}
        Some(n) if n > VERSION => return Err(Bad::Newer),
        _ => return Err(Bad::Broken),
    }
    let rows = v["sources"].as_array().ok_or(Bad::Broken)?.iter().map(row).collect::<Option<Vec<_>>>().ok_or(Bad::Broken)?;
    let temps = list(&v["temp"]).ok_or(Bad::Broken)?;
    let temp = |t: &Value| Some(Temp { dir: t["dir"].as_str()?.into(), path: t["path"].as_str()?.into(), token: t["token"].as_str()?.to_string() });
    let unused = |key: &str, hand| {
        v[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(move |p| Unused { path: p.into(), hand })
    };
    let unused = unused("unused", false).chain(unused("unused_hand", true)).collect();
    Ok(Read { rows, temps: temps.iter().filter_map(temp).collect(), unused })
}

/// The files an entry's row asks for besides its video.
pub fn externals(raw: &Value) -> impl Iterator<Item = &Value> {
    list(&raw["external"]).unwrap_or_default().iter()
}

/// Puts a row's choices on a job just read, its external files already added to it in the row's order.
/// `changed`: the file is not the one they were made on, so its tracks stay as they are.
pub fn apply(raw: &Value, job: &mut Job, changed: bool) {
    if changed {
        return;
    }
    let saved: Vec<(Key, &Value)> = list(&raw["tracks"]).unwrap_or_default().iter().filter_map(|t| Some((own_key(t)?, t))).collect();
    let own = keys(&job.media.tracks);
    let mut extra = externals(raw);
    let mut names = vec![];
    for (i, (key, t)) in own.into_iter().zip(&mut job.media.tracks).enumerate() {
        let found = match key {
            Some(k) => saved.iter().find(|s| s.0 == k).map(|s| s.1),
            None => {
                let found = extra.next();
                if let Some(lang) = found.and_then(|v| v["lang"].as_str()) {
                    t.lang = lang.to_string();
                }
                found
            }
        };
        if let Some((keep, audio, burn)) = found.and_then(choice) {
            (t.keep, t.audio, t.burn) = (keep, audio, burn);
        }
        names.extend(found.map(|v| (i, v)));
    }
    for (i, v) in names {
        job.change(i, |t| {
            if let Some(title) = v["title"].as_str() {
                t.title = title.to_string();
            }
            t.default = v["default"].as_bool().unwrap_or(t.default);
            t.forced = v["forced"].as_bool().unwrap_or(t.forced);
        });
    }
    job.edits.order = order_of(&raw["order"]).unwrap_or_default();
    job.edits.attach = list(&raw["attach"]).unwrap_or_default().iter().filter_map(Value::as_str).map(PathBuf::from).collect();
    job.edits.chapters = raw["chapters_file"].as_str().map(PathBuf::from);
    job.keep_chapters = raw["chapters"].as_bool().unwrap_or(job.keep_chapters);
    job.keep_attachments = raw["attachments"].as_bool().unwrap_or(job.keep_attachments);
}

pub const MISSING: &str = "The file is missing";

pub struct Rebuilt {
    pub job: Job,
    pub pairs: Vec<Pair>,
    pub stamp: Option<Stamp>,
    /// The file is not the one the row was saved for.
    pub changed: bool,
}

/// Reads a row's files again and puts its choices on them. It blocks: not for the UI thread.
pub fn rebuild(tools: &Tools, raw: &Value, control: &Control) -> Result<Rebuilt, String> {
    let path = PathBuf::from(raw["path"].as_str().unwrap_or_default());
    // an absent drive is a missing file too, not a changed one
    let now = stamp(&path).ok_or(MISSING)?;
    let was = raw["size"].as_u64().zip(raw["modified"].as_u64());
    let changed = was.is_some_and(|was| was != now);
    let media = probe::probe_with(tools, &path, control)?;
    let mut job = Job { media, keep_chapters: true, keep_attachments: true, trim: None, edits: Default::default() };
    let mut found = vec![];
    for v in externals(raw) {
        let file = PathBuf::from(v["path"].as_str().unwrap_or_default());
        let called = file.file_name().unwrap_or_default().to_string_lossy().into_owned();
        if !file.is_file() {
            return Err(format!("{called} is missing"));
        }
        let how = named(&HOWS, &v["how"]).unwrap_or_else(|| pairs::unsaid(&path, &file));
        // one still to be read has no choices: its language is kept; a track's own comes back in apply()
        let lang = v["lang"].as_str().filter(|_| v["keep"].is_null());
        let lang = lang.map_or_else(|| pairs::lang(&path, &file, how), String::from);
        let (mut track, length) = probe::probe_external_timed(tools, &file, lang).map_err(|e| format!("{called}: {e}"))?;
        found.push(Pair { path: file.clone(), how, length, fine: v["fine"].as_bool().unwrap_or(false) });
        track.file = Some(file);
        track.keep = true;
        job.media.tracks.push(track);
    }
    apply(raw, &mut job, changed);
    Ok(Rebuilt { job, pairs: found, stamp: Some(now), changed })
}

// ---------- the file ----------

fn suffixed(path: &Path, end: &str) -> PathBuf {
    let mut p = path.as_os_str().to_owned();
    p.push(end);
    p.into()
}

/// Written beside it, on the disk, and renamed over it: a failure leaves the old file.
pub fn write(path: &Path, text: &str) -> io::Result<()> {
    let tmp = suffixed(path, ".new");
    File::create(&tmp)
        // the file is closed at the end of this, before the rename
        .and_then(|mut f| f.write_all(text.as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

/// Renames a damaged file to the first free .bad name.
fn set_aside(path: &Path) -> io::Result<PathBuf> {
    for n in 1..100 {
        let to = suffixed(path, &if n == 1 { ".bad".to_string() } else { format!(".bad{n}") });
        match move_noreplace(path, &to) {
            Ok(()) => return Ok(to),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

pub struct Opened {
    pub read: Read,
    /// None: this run neither saved nor will save the list.
    pub saver: Option<Saver>,
    /// The lock, to be held for as long as the list may be saved.
    pub lock: Option<File>,
    pub message: Option<String>,
}

/// Takes the lock beside `path` and reads the list. Without the lock nothing is read; a file that is newer or
/// cannot be read is left as it is, a damaged one is kept aside.
pub fn open(path: &Path) -> Opened {
    let off = |message: String| Opened { read: Read::default(), saver: None, lock: None, message: Some(message) };
    let lock = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| OpenOptions::new().create(true).write(true).truncate(false).open(path.with_extension("lock")));
    let lock = match lock.map(|f| (f.try_lock(), f)) {
        Ok((Ok(()), f)) => f,
        Ok((Err(std::fs::TryLockError::WouldBlock), _)) => return off("Another Synmux is open: this list is not saved".into()),
        Ok((Err(std::fs::TryLockError::Error(e)), _)) | Err(e) => return off(format!("This list is not saved: {e}")),
    };
    let mut message = None;
    let read = match std::fs::read(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Read::default(),
        Err(e) => return off(format!("Cannot read the saved list, so this one is not saved: {e}")),
        Ok(bytes) => match std::str::from_utf8(&bytes).map_err(|_| Bad::Broken).and_then(parse) {
            Ok(read) => read,
            Err(Bad::Newer) => return off("The saved list is from a newer Synmux: it is kept, and this one is not saved".into()),
            Err(Bad::Broken) => match set_aside(path) {
                Ok(to) => {
                    message = Some(format!("The saved list was damaged: it is kept as {}", to.file_name().unwrap_or_default().to_string_lossy()));
                    Read::default()
                }
                Err(e) => return off(format!("The saved list is damaged and cannot be set aside, so this one is not saved: {e}")),
            },
        },
    };
    Opened { read, saver: Some(Saver::new(path.to_path_buf())), lock: Some(lock), message }
}

/// The one thread that writes the list.
pub struct Saver {
    tx: mpsc::Sender<(Snapshot, mpsc::Sender<()>)>,
    error: Arc<Mutex<Option<String>>>, // of the last write
}

impl Saver {
    fn new(path: PathBuf) -> Saver {
        let (tx, rx) = mpsc::channel::<(Snapshot, mpsc::Sender<()>)>();
        let error: Arc<Mutex<Option<String>>> = Arc::default();
        let said = error.clone();
        std::thread::spawn(move || {
            let mut written = None;
            while let Ok((mut snapshot, ack)) = rx.recv() {
                let mut acks = vec![ack];
                // only the newest is worth writing
                while let Ok((newer, ack)) = rx.try_recv() {
                    snapshot = newer;
                    acks.push(ack);
                }
                let text = render(&snapshot);
                if written.as_ref() != Some(&text) {
                    let done = write(&path, &text);
                    *said.lock().unwrap() = done.as_ref().err().map(|e| e.to_string());
                    written = done.is_ok().then_some(text);
                }
                for ack in acks {
                    let _ = ack.send(());
                }
            }
        });
        Saver { tx, error }
    }

    /// What it gives back gets a word once this list, or a newer one, has been tried: `error` then tells how.
    pub fn save(&self, s: Snapshot) -> mpsc::Receiver<()> {
        let (ack, done) = mpsc::channel();
        let _ = self.tx.send((s, ack));
        done
    }

    /// The last one, for a window that is going away: waits for it, and nothing is written after it.
    pub fn finish(self, s: Snapshot) -> Option<String> {
        let _ = self.save(s).recv_timeout(Duration::from_secs(5));
        self.error()
    }

    pub fn error(&self) -> Option<String> {
        self.error.lock().unwrap().clone()
    }
}

// ---------- the temporary folders of dead runs ----------

/// A link or a junction: never followed.
fn is_link(m: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT
        m.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    m.file_type().is_symlink()
}

/// A temporary folder's name: .synmux-PID-N.
fn our_name(p: &Path) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let rest = p.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(".synmux-"));
    rest.and_then(|r| r.split_once('-')).is_some_and(|(pid, n)| number(pid) && number(n))
}

/// Removes everything in `dir` but the marker; a link goes as a link, what it points at stays.
fn empty(dir: &Path) -> io::Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_name() == MARKER {
            continue;
        }
        let (path, kind) = (e.path(), e.file_type()?);
        if kind.is_symlink() {
            // a junction or a link to a folder is removed as a folder
            std::fs::remove_dir(&path).or_else(|_| std::fs::remove_file(&path))?;
        } else if kind.is_dir() {
            std::fs::remove_dir_all(&path)?;
        } else {
            std::fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Removes the folder of a note when it is surely ours and its job is dead. True: the note is to be kept.
fn clean_one(t: &Temp) -> bool {
    if !our_name(&t.path) || t.path.parent() != Some(t.dir.as_path()) {
        return false;
    }
    match std::fs::symlink_metadata(&t.path) {
        Ok(m) if m.is_dir() && !is_link(&m) => {}
        Ok(_) => return false,
        // an absent drive: it may come back
        Err(e) => return e.kind() != io::ErrorKind::NotFound || !t.dir.is_dir(),
    }
    let marker = t.path.join(MARKER);
    match std::fs::symlink_metadata(&marker) {
        Ok(m) if m.is_file() && !is_link(&m) => {}
        Ok(_) => return false,
        Err(e) => return e.kind() != io::ErrorKind::NotFound,
    }
    let Ok(mut f) = OpenOptions::new().read(true).write(true).open(&marker) else { return true };
    // held by the job that made it
    if f.try_lock().is_err() {
        return true;
    }
    let mut token = String::new();
    if f.read_to_string(&mut token).is_err() || token != t.token {
        return false;
    }
    let parent = std::fs::canonicalize(&t.path).ok().and_then(|p| p.parent().map(Path::to_path_buf));
    if parent.is_none() || parent != std::fs::canonicalize(&t.dir).ok() {
        return false;
    }
    if empty(&t.path).is_err() {
        return true;
    }
    drop(f);
    std::fs::remove_file(&marker).and_then(|()| std::fs::remove_dir(&t.path)).is_err()
}

/// Removes the folders dead runs left, as noted; gives back the notes still to be kept.
pub fn clean(temps: Vec<Temp>) -> Vec<Temp> {
    temps.into_iter().filter(clean_one).collect()
}

#[cfg(test)]
mod tests;
