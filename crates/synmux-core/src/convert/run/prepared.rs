// AI models prepared for the graphics card with TensorRT, where it is installed: made once, kept in the install's
// models folder, and used in a conversion only when they gave the same picture as DirectML, and faster.
use super::*;
use crate::media::model::Row;
use crate::tools::engine::hold;
use crate::tools::tensorrt::{self, TensorRt};

const STAGE: &str = "Preparing the model for this card";
/// What a prepared model depends on besides the answer to `tensorrt=key`. Raise it when filter.py or half.py
/// prepares models in another way.
const PREP_REV: u32 = 1;
const LIMIT: Duration = Duration::from_secs(15 * 60);
/// What the prepared models of an install may take on disk.
const CACHE: u64 = 2 << 30;
const MIN_PSNR: f64 = 35.0;
const MIN_GAIN: f64 = 1.2;

/// The models not to be tried again until the app starts anew, by their files, and why.
static REFUSED: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

/// As after a new start of the app. For the tests.
#[doc(hidden)]
pub fn forget_refused() {
    lock(&REFUSED).clear();
}

/// A prepared model that this conversion uses: while it lives, neither the file nor the install can be removed.
pub(super) struct Prepared {
    /// Whose model it is.
    row: Row,
    engine: PathBuf,
    device: u32,
    _file: std::fs::File,
    _install: TensorRt,
}

impl Prepared {
    /// Makes a run of filter.py use it.
    pub(super) fn apply(&self, cmd: &mut Command) {
        cmd.arg(model_trt(self.row.key(), &self.engine, self.device));
        tensorrt::plain_devices(cmd);
    }

    /// Its process failed: not again until the app starts anew, and then only after another trial.
    pub(super) fn refuse(self, why: &str) {
        let _ = std::fs::remove_file(self.engine.with_extension("ok"));
        lock(&REFUSED).push((self.engine, why.to_string()));
    }
}

fn model_trt(key: &str, engine: &Path, device: u32) -> String {
    format!("{key}_trt={}:{device}", engine.display())
}

const NOTE: &str = "TensorRT could not be used with this model: ";

pub(super) fn note(why: &str) -> String {
    let why = why.strip_prefix("Filters: ").unwrap_or(why);
    format!("{NOTE}{}. DirectML was used.", why.strip_prefix("AI model: ").unwrap_or(why).trim_end_matches('.'))
}

/// The filters ran on the processor after the card failed in them.
pub(super) const CARD_NOTE: &str = "The graphics card failed in the filters. The processor was used.";

/// Whether a note is about how the filters ran, which the quality samples keep.
pub(super) fn is_note(s: &str) -> bool {
    s.starts_with(NOTE) || s == CARD_NOTE
}

/// Why a model is not used: `Always` is kept beside the prepared models, `Now` until the app ends, `Once` (ffmpeg or
/// DirectML failed) not at all. `Broken`, like `Now`: TensorRT's trial did not run.
#[derive(Debug, PartialEq)]
enum No {
    Always(String),
    Now(String),
    Once(String),
    Broken(String),
}

/// `db`: how close TensorRT's picture is to DirectML's; then the pictures a second of each.
fn judge(db: f64, directml: f64, tensorrt: f64) -> Result<(), No> {
    if db < MIN_PSNR {
        return Err(No::Always(format!("its picture differs from DirectML's ({db:.0} dB)")));
    }
    if tensorrt < directml * MIN_GAIN {
        return Err(No::Now("it is hardly faster than DirectML".into()));
    }
    Ok(())
}

/// `f` again for as long as a pause fell into it: what it timed says nothing.
fn unpaused<T>(ctl: &Control, mut f: impl FnMut() -> R<T>) -> R<T> {
    loop {
        ctl.wait_unpaused();
        let before = ctl.lost();
        let out = f();
        if matches!(out, Err(Fail::Cancelled)) || (!ctl.paused() && ctl.lost() == before) {
            return out;
        }
    }
}

/// Whether the filter process, by its exit code, failed by itself: not for the encoder (1) or the input (3).
pub(super) fn own_failure(code: Option<i32>) -> bool {
    !matches!(code, Some(0 | 1 | 3))
}

/// Whether `p` is a file of this kind that was made here: named by a key.
fn ours(p: &Path, kind: &str) -> bool {
    p.extension().is_some_and(|x| x == kind) && p.file_stem().and_then(|s| s.to_str()).is_some_and(engine::hex64)
}

/// Removes what an interrupted preparation left.
fn sweep(models: &Path) -> std::io::Result<()> {
    for old in std::fs::read_dir(models)?.flatten().map(|f| f.path()).filter(|p| ours(p, "tmp")) {
        let _ = std::fs::remove_file(old);
    }
    Ok(())
}

/// Removes the models used longest ago until the rest take at most `limit`; one that is in use, or `keep`, stays.
fn trim(models: &Path, keep: &Path, limit: u64) {
    let used = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    let mut found: Vec<_> = std::fs::read_dir(models)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| ours(p, "engine"))
        .map(|p| (used(&p.with_extension("ok")).or_else(|| used(&p)), std::fs::metadata(&p).map_or(0, |m| m.len()), p))
        .collect();
    found.sort();
    let mut total: u64 = found.iter().map(|f| f.1).sum();
    for (_, size, path) in found {
        if total <= limit {
            break;
        }
        // a file that is held cannot be removed
        if path != keep && engine::removable(&path).is_some_and(|_free| std::fs::remove_file(&path).is_ok()) {
            let _ = std::fs::remove_file(path.with_extension("ok"));
            total -= size;
        }
    }
}

/// The model's file while it may be used at once; its last use is the time of the verdict's file.
fn ready(engine: &Path) -> Option<std::fs::File> {
    let file = hold(engine).ok()?;
    let ok = std::fs::File::options().write(true).open(engine.with_extension("ok")).ok()?;
    let _ = ok.set_modified(std::time::SystemTime::now());
    Some(file)
}

/// What a run of filter.py says instead of its answer.
fn failure(code: Option<i32>, said: Option<String>) -> String {
    match code {
        Some(2..=5) => said.unwrap_or_default(),
        code => format!("it crashed with exit code {}", code.unwrap_or(-1)),
    }
}

/// What filter.py is asked about the model of `row`, the `at`th of the plan's to run, and on what size of picture: as
/// the only model of a run.
fn model_args(plan: &filter::Plan, at: usize, row: Row) -> Vec<String> {
    let own = |a: &String| a.strip_prefix(row.key()).filter(|r| r.starts_with('=') || r.starts_with("_run=")).map(|r| format!("model{r}"));
    let mut args: Vec<String> = plan.args.iter().filter_map(own).collect();
    args.push(format!("fit={}x{}", plan.model_inputs[at].0, plan.model_inputs[at].1));
    args
}

impl<'a> Runner<'a> {
    /// The plan's AI models as TensorRT runs them; DirectML runs one that is not here, and a note says why, except where
    /// TensorRT is not installed or not usable here (another card, an old driver).
    pub(super) fn tensorrt(&mut self, e: &Engine, plan: &filter::Plan, s: &Source, dur: f64) -> R<Vec<Prepared>> {
        let o = self.o;
        let models = o.filters.models();
        if models.is_empty() || processor_run(&plan.args) {
            return Ok(Vec::new());
        }
        let found = tensorrt::find(&self.tools, self.ctl);
        self.check()?;
        let Some(install) = found else { return Ok(Vec::new()) };
        // the ones prepared are held: preparing the next cannot trim them away
        let mut used = Vec::new();
        for (at, (row, model)) in models.into_iter().enumerate() {
            let why = match self.prepared(e, row, model, &model_args(plan, at, row), s, dur, install.clone()) {
                Ok(Ok(p)) => {
                    used.push(p);
                    continue;
                }
                Err(e @ (Fail::Cancelled | Fail::Memory(_))) => return Err(e),
                Ok(Err(why)) | Err(Fail::Msg(why)) => why,
            };
            self.check()?;
            let why = note(&why);
            if !self.notes.contains(&why) {
                self.notes.push(why);
            }
        }
        Ok(used)
    }

    #[allow(clippy::too_many_arguments)]
    fn prepared(&mut self, e: &Engine, row: Row, model: &Path, args: &[String], s: &Source, dur: f64, install: TensorRt) -> R<Result<Prepared, String>> {
        let started = self.ctl.now();
        let line = match self.ask(e, "key", args, PROBE_LIMIT, None)? {
            (Some(0), line, _) => line,
            (code, _, said) => return Ok(Err(failure(code, said))),
        };
        let line = line.trim();
        let key = engine::sha256_hex(format!("{line} {} {} {PREP_REV}", tensorrt::VERSION, install.cc).as_bytes());
        let sha256 = line.split(' ').next().unwrap_or_default();
        if key.is_empty() || !engine::hex64(sha256) {
            return Ok(Err(format!("unexpected answer {line}")));
        }
        let models = install.dir.join("models");
        let path = models.join(format!("{key}.engine"));
        let bad = path.with_extension("bad");
        let device = install.device;
        if let Some((_, why)) = lock(&REFUSED).iter().find(|r| r.0 == path) {
            return Ok(Err(why.clone()));
        }
        let mut lease = None;
        let file = loop {
            if let Ok(why) = std::fs::read_to_string(&bad) {
                return Ok(Err(why));
            }
            if let Some(file) = ready(&path) {
                break file;
            }
            if lease.is_some() {
                match self.make(e, model, args, sha256, &path, device, s, dur, started)? {
                    Ok(file) => break file,
                    Err(No::Once(why)) => return Ok(Err(why)),
                    Err(No::Now(why) | No::Broken(why)) => {
                        lock(&REFUSED).push((path, why.clone()));
                        return Ok(Err(why));
                    }
                    Err(No::Always(why)) => {
                        let _ = engine::write_synced(&bad, &why);
                        let _ = std::fs::remove_file(&path);
                        return Ok(Err(why));
                    }
                }
            }
            // another window may prepare the same one: looked at again under the lock
            lease = install.busy().map_err(|e| Fail::Msg(e.to_string()))?;
            if lease.is_none() {
                self.check()?;
                if self.ctl.now().duration_since(started) >= LIMIT {
                    return Ok(Err("another window is preparing one".into()));
                }
                self.elapsed(started);
                std::thread::sleep(Duration::from_millis(250));
            }
        };
        Ok(Ok(Prepared { row, engine: path, device, _file: file, _install: install }))
    }

    /// Under the install's lock: compiles the model, unless that was done, and tries it.
    #[allow(clippy::too_many_arguments)]
    fn make(&mut self, e: &Engine, model: &Path, args: &[String], sha256: &str, path: &Path, device: u32, s: &Source, dur: f64, started: Instant) -> R<Result<std::fs::File, No>> {
        self.elapsed(started);
        let models = path.parent().unwrap_or(path);
        let failed = |e: std::io::Error| Fail::msg(format!("Cannot write the prepared model: {e}"));
        std::fs::create_dir_all(models).map_err(failed)?;
        sweep(models).map_err(failed)?;
        let there = path.is_file();
        if !there {
            let size = std::fs::metadata(model).map_or(0, |m| m.len());
            if engine::free_space(models).is_some_and(|n| n < (2 * size).max(1 << 30) + (256 << 20)) {
                return Err(Fail::msg("there is not enough free disk space for it"));
            }
            let tmp = path.with_extension("tmp");
            std::fs::write(self.tmp.join("half.py"), include_str!("../../filters/half.py")).map_err(failed)?;
            let mut args = args.to_vec();
            args.extend([format!("sha256={sha256}"), model_trt("model", &tmp, device)]);
            match self.ask(e, "prepare", &args, LIMIT, Some(started)) {
                Ok((Some(0), ..)) => std::fs::rename(&tmp, path).map_err(failed)?,
                other => {
                    let _ = std::fs::remove_file(&tmp);
                    return match other {
                        Ok((Some(5), _, said)) => Ok(Err(No::Always(failure(Some(5), said)))),
                        Ok((code, _, said)) => Ok(Err(No::Now(failure(code, said)))),
                        Err(Fail::Msg(why)) => Ok(Err(No::Now(why))),
                        Err(e) => Err(e),
                    };
                }
            }
        }
        let file = hold(path).map_err(failed)?;
        let no = match self.verdict(e, args, path, device, s, dur, started) {
            Ok(Ok(())) => {
                engine::write_synced(&path.with_extension("ok"), "").map_err(failed)?;
                trim(models, path, CACHE);
                return Ok(Ok(file));
            }
            Ok(Err(no)) => no,
            Err(Fail::Msg(why)) => No::Once(why),
            Err(e) => return Err(e),
        };
        // an engine from before may be damaged: compiled again next time
        if there && matches!(no, No::Broken(_)) {
            drop(file);
            if let Some(_free) = engine::removable(path) {
                let _ = std::fs::remove_file(path);
            }
        }
        Ok(Err(no))
    }

    /// A picture from the middle of the track, enlarged by DirectML and then by the prepared model.
    #[allow(clippy::too_many_arguments)]
    fn verdict(&mut self, e: &Engine, args: &[String], path: &Path, device: u32, s: &Source, dur: f64, started: Instant) -> R<Result<(), No>> {
        let picture = self.tmp.join("trial.y4m");
        let result = self.tmp.join("trial.npy");
        let file = std::fs::File::create(&picture).map_err(|e| Fail::msg(format!("Cannot write the trial picture: {e}")))?;
        let ff = self.tools.ffmpeg.clone();
        let mut p = self.start("ffmpeg", &ff, &s.sample_args((dur > 0.0).then_some(dur / 2.0), 1), Flavor::Ffmpeg, Stdio::null(), Some(file.into()))?;
        self.wait(&mut [&mut p], 0, 0.0)?;
        if !p.ok() {
            return Err(self.failed(&p));
        }
        let mut args = args.to_vec();
        args.extend([format!("picture={}", picture.display()), format!("result={}", result.display())]);
        let run = |r: &mut Self, args: &[String]| -> R<Result<Vec<f64>, No>> {
            let ctl = r.ctl;
            Ok(match unpaused(ctl, || r.ask(e, "trial", args, PROBE_LIMIT, Some(started)))? {
                (Some(0), line, _) => Ok(line.split_whitespace().filter_map(|n| n.parse().ok()).collect()),
                (code, _, said) => Err(No::Now(failure(code, said))),
            })
        };
        let directml = match run(self, &args)? {
            Err(No::Now(why)) => Err(No::Once(why)),
            r => r,
        };
        args.push(model_trt("model", path, device));
        let tensorrt = match directml {
            Ok(_) => match run(self, &args) {
                Ok(Err(No::Now(why))) | Err(Fail::Msg(why)) => Err(No::Broken(why)),
                r => r?,
            },
            Err(_) => Ok(Vec::new()),
        };
        let _ = std::fs::remove_file(&picture);
        let _ = std::fs::remove_file(&result);
        Ok(match (directml, tensorrt) {
            (Err(no), _) | (_, Err(no)) => Err(no),
            (Ok(a), Ok(b)) => match (&a[..], &b[..]) {
                (&[directml], &[tensorrt, db]) => judge(db, directml, tensorrt),
                _ => Err(No::Now("the trial gave no answer".into())),
            },
        })
    }

    /// One of filter.py's TensorRT tasks; `started`: since when the stage's elapsed time counts.
    fn ask(&mut self, e: &Engine, what: &str, args: &[String], limit: Duration, started: Option<Instant>) -> R<(Option<i32>, String, Option<String>)> {
        let mut cmd = engine::engine_command(&e.dir, &e.python);
        cmd.arg(self.tmp.join(SCRIPT)).arg(format!("tensorrt={what}")).args(args);
        tensorrt::plain_devices(&mut cmd);
        let (ctl, answer) = (self.ctl, self.tmp.join("tensorrt.txt"));
        run_task_with(ctl, cmd, &answer, limit, &mut || {
            if let Some(t) = started {
                self.elapsed(t);
            }
        })
        .map_err(|e| match e {
            // run_task speaks of a script
            Fail::Msg(m) if m.contains("took longer than") => Fail::msg(format!("it took longer than {} s", limit.as_secs())),
            e => e,
        })
    }

    /// Shows how long preparing takes, once a second.
    fn elapsed(&mut self, started: Instant) {
        let s = self.ctl.now().duration_since(started).as_secs();
        let name = format!("{STAGE} ({}:{:02})", s / 60, s % 60);
        if self.stages.name != name {
            self.begin_hold(&name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::media::model::Row;

    #[test]
    fn the_model_is_prepared_for_what_an_early_resize_gives_it() {
        let v = VideoInfo { width: 1920, height: 1080, ..Default::default() };
        let m = filter::parse_model("2 1 0", "1:1").unwrap();
        let mut f = Filters { model: Some("m.onnx".into()), height: 540, ..Default::default() };
        f.move_row(Row::Resize, Row::Model);
        let plan = filter::plan(&v, (24, 1), &f, None, true, std::slice::from_ref(&m), None, &mut Vec::new()).unwrap();
        assert_eq!(model_args(&plan, 0, Row::Model), ["model=m.onnx", "model_run=2:1:0", "fit=960x540"]);
        // the second model is asked about as the only one, on what the first gives it
        f.model2 = Some("n.onnx".into());
        let plan = filter::plan(&v, (24, 1), &f, None, true, &[m.clone(), m], None, &mut Vec::new()).unwrap();
        assert_eq!(model_args(&plan, 1, Row::Model2), ["model=n.onnx", "model_run=2:1:0", "fit=1920x1080"]);
    }

    #[test]
    fn a_trial_a_pause_fell_into_is_run_again() {
        let ctl = Control::new();
        let mut runs = 0;
        let got = unpaused(&ctl, || {
            runs += 1;
            // the first is paused and resumed, the second still paused when it ends
            if runs < 3 {
                ctl.pause().unwrap();
                std::thread::sleep(Duration::from_millis(20));
            }
            if runs == 1 {
                ctl.resume();
            }
            if runs == 2 {
                let other = ctl.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    other.resume();
                });
            }
            Ok(runs)
        });
        assert!(matches!(got, Ok(3)) && !ctl.paused());
        let cancelled: R<()> = unpaused(&ctl, || {
            ctl.cancel();
            Err(Fail::Cancelled)
        });
        assert!(matches!(cancelled, Err(Fail::Cancelled)));
    }

    #[test]
    fn only_a_good_and_faster_model_is_used() {
        assert_eq!(judge(35.0, 10.0, 12.0), Ok(()));
        assert!(matches!(judge(34.9, 10.0, 50.0), Err(No::Always(_))));
        assert!(matches!(judge(0.0, 10.0, 1.0), Err(No::Always(_))));
        assert!(matches!(judge(60.0, 10.0, 11.9), Err(No::Now(_))));
    }

    #[test]
    fn only_the_filters_own_failure_is_run_again() {
        for code in [0, 1, 3] {
            assert!(!own_failure(Some(code)));
        }
        for code in [Some(2), Some(4), Some(-1073741819), None] {
            assert!(own_failure(code));
        }
    }

    #[test]
    fn a_note_says_the_reason_once() {
        let n = note("Filters: AI model: it broke.");
        assert_eq!(n, "TensorRT could not be used with this model: it broke. DirectML was used.");
        assert!(is_note(&n) && !is_note("Auto quality: CRF 20"));
    }

    #[test]
    fn the_models_used_longest_ago_go_first_but_not_one_in_use() {
        let dir = make_tmp(&std::env::temp_dir()).unwrap();
        let at = |name: &str| dir.join(format!("{}.engine", engine::sha256_hex(name.as_bytes())));
        let foreign = ["mine.engine", "mine.tmp"].map(|n| dir.join(n));
        foreign.iter().for_each(|p| std::fs::write(p, [0u8; 100]).unwrap());
        for (i, name) in ["held", "old", "new", "current"].into_iter().enumerate() {
            std::fs::write(at(name), [0u8; 100]).unwrap();
            let ok = std::fs::File::create(at(name).with_extension("ok")).unwrap();
            ok.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_000_000 + i as u64)).unwrap();
        }
        let held = ready(&at("held")).unwrap();
        // the use just now does not save it: the lock on the file does
        std::fs::File::options().write(true).open(at("held").with_extension("ok")).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
        trim(&dir, &at("current"), 400);
        assert!(at("old").exists(), "within the limit");
        trim(&dir, &at("current"), 300);
        assert!(!at("old").exists() && !at("old").with_extension("ok").exists() && at("new").exists());
        trim(&dir, &at("current"), 0);
        assert!(!at("new").exists() && at("current").exists());
        assert!(at("held").exists());
        let left = at("current").with_extension("tmp");
        std::fs::write(&left, "").unwrap();
        sweep(&dir).unwrap();
        assert!(!left.exists() && at("current").exists());
        assert!(foreign.iter().all(|p| p.exists()));
        drop(held);
        remove_tmp(&dir);
    }
}
