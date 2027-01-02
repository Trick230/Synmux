// The filter script that stays between two previews with the same filters: loading it takes longer than a picture
// (filter.py, keep=1). Whatever goes wrong with it ends it, and the picture is made the one-shot way.
use std::io::BufRead;
use std::process::{ChildStdin, ChildStdout};
use std::sync::mpsc::{self, RecvTimeoutError};

use super::*;

/// Between the numbers of two windows: a number never comes back in one process, some filters keep results by it.
/// A multiple of 5, for the inverse telecine.
const STEP: u64 = 1000;
/// Before the end of filter.py's clip (LENGTH).
const LAST: u64 = 120_000_000;
/// How long a cancelled picture may take to end by itself.
const PATIENCE: Duration = Duration::from_secs(5);
/// The same for the first one of a process: the filters are still being loaded, and the next picture wants them.
const LOADING: Duration = Duration::from_secs(30);

/// Linux: why the process ended, when its model must not be tried again. It may not be reaped yet when its pipe closes.
fn ran_short(ctl: &Control, child: &mut Child, model: bool) -> Option<String> {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        match ctl.try_wait(child) {
            Ok(Some(s)) if s.code() == Some(4) => return Some(NO_ROOM.into()),
            Ok(Some(s)) => return signal(s).filter(|_| model && !ctl.cancelled()).map(signalled),
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(3)),
            _ => return None,
        }
    }
}

/// The preview's filter process; clones share it. Dropping the last one ends it, and waits for that.
#[derive(Clone, Default)]
pub struct Kept(Arc<Inner>);

#[derive(Default)]
struct Inner {
    live: Mutex<Option<Live>>,
    /// The live process's own, for `end` while a picture is being made.
    ctl: Mutex<Option<Control>>,
}

struct Live {
    ctl: Control,
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    dir: PathBuf,
    engine: Engine,
    args: Vec<String>,
    /// The first line of the decoder's pictures.
    head: Vec<u8>,
    base: u64,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.ctl.cancel();
        self.ctl.kill_wait(&mut self.child);
        remove_tmp(&self.dir);
    }
}

impl Live {
    fn start(engine: &Engine, args: Vec<String>, head: Vec<u8>, ctl: Control) -> R<Live> {
        let dir = make_tmp(&std::env::temp_dir()).map_err(|e| Fail::msg(format!("Cannot make a temporary folder: {e}")))?;
        let started = std::fs::write(dir.join(SCRIPT), crate::filters::filter::FILTER_PY).map_err(|e| Fail::msg(format!("Cannot write the filter script: {e}"))).and_then(|()| {
            let mut cmd = engine::engine_command(&engine.dir, &engine.python);
            // what it says is not read: the one-shot way tells why the filters fail
            cmd.arg(dir.join(SCRIPT)).args(&args).arg("keep=1").current_dir(&dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
            ctl.spawn(cmd, "Filters")
        });
        let mut child = match started {
            Ok(c) => c,
            Err(e) => {
                remove_tmp(&dir);
                return Err(e);
            }
        };
        let (input, output) = (child.stdin.take().expect("piped"), BufReader::new(child.stdout.take().expect("piped")));
        Ok(Live { ctl, child, input, output, dir, engine: engine.clone(), args, head, base: 0 })
    }

    fn fits(&mut self, engine: &Engine, args: &[String], head: &[u8]) -> bool {
        (&self.engine.dir, &self.engine.version, self.args.as_slice(), self.head.as_slice()) == (&engine.dir, &engine.version, args, head)
            && self.base + STEP < LAST
            && matches!(self.ctl.try_wait(&mut self.child), Ok(None))
    }
}

/// The bytes of one picture, from the first line of a y4m stream (4:2:0 or 4:2:2, 8 or 10 bits, even sizes).
fn picture_size(head: &[u8]) -> Option<usize> {
    let head = std::str::from_utf8(head).ok()?.strip_prefix("YUV4MPEG2 ")?;
    let tag = |c: char| head.split_whitespace().find_map(|t| t.strip_prefix(c));
    let (w, h) = (tag('W')?.parse::<usize>().ok()?, tag('H')?.parse::<usize>().ok()?);
    let chroma = tag('C').unwrap_or("420");
    let lines = if chroma.starts_with("422") { h } else { h / 2 };
    Some((w * h + w / 2 * lines * 2) * if chroma.get(3..6) == Some("p10") { 2 } else { 1 })
}

const FRAME: &[u8] = b"FRAME\n";

/// Reads one picture with its line. False: there is no whole one.
fn next(from: &mut impl Read, picture: &mut [u8]) -> bool {
    from.read_exact(picture).is_ok() && picture.starts_with(FRAME)
}

/// The answer to one window: a y4m stream of one picture. None: the source has none there.
fn answer(from: &mut impl BufRead) -> Option<Option<Vec<u8>>> {
    let mut y4m = Vec::new();
    from.read_until(b'\n', &mut y4m).ok()?;
    if y4m == b"NONE\n" {
        return Some(None);
    }
    let (at, size) = (y4m.len(), picture_size(&y4m)?);
    y4m.resize(at + FRAME.len() + size, 0);
    next(from, &mut y4m[at..]).then_some(Some(y4m))
}

impl Kept {
    /// Ends the process, also under a picture that is being made, and waits until it and its folder are gone.
    pub fn end(&self) {
        loop {
            // dropped under the lock: another call waits for it too
            match self.0.live.try_lock() {
                Ok(mut l) => return *l = None,
                Err(std::sync::TryLockError::Poisoned(e)) => return *e.into_inner() = None,
                Err(std::sync::TryLockError::WouldBlock) => {}
            }
            if let Some(c) = lock(&self.0.ctl).as_ref() {
                c.cancel();
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Picture `offset` of what the script makes of the decoder's, in BGRA, with `draw` (the drawing step's arguments
    /// for that one picture) before it. None: it has to be made the one-shot way.
    pub(super) fn picture(&self, r: &mut Runner, dec: &[OsString], script: &Script, (offset, matrix): (u64, u8), draw: Option<&[OsString]>, size: (u32, u32)) -> R<Option<Picture>> {
        let mut live = lock(&self.0.live);
        // after the lock: whoever ends the process cancels the pictures first
        r.check()?;
        let mut short = None;
        let made = self.filtered(r, &mut live, dec, script, offset, &mut short);
        if made.is_none() {
            *live = None;
        }
        drop(live);
        r.check()?;
        // its stderr is not read; no one-shot run after this
        if let Some(why) = short {
            return Err(Fail::Memory(why));
        }
        let Some(made) = made else { return Ok(None) };
        let y4m = made.ok_or_else(|| Fail::msg(preview::NO_PICTURE))?;
        let ff = &r.tools.ffmpeg.clone();
        let bgra = preview::bgra_args(0, r.matrix(matrix), "after.raw");
        let (mut p, mut drawp) = match draw {
            None => (r.start("ffmpeg", ff, &bgra, Flavor::Plain, Stdio::piped(), None)?, None),
            Some(args) => {
                let (from, to) = make_pipe().map_err(|e| Fail::msg(format!("Cannot make a pipe: {e}")))?;
                let p = r.start("ffmpeg", ff, &bgra, Flavor::Plain, from, None)?;
                (p, Some(r.start(r.drawer().0, ff, args, Flavor::Ffmpeg, Stdio::piped(), Some(to))?))
            }
        };
        // when ffmpeg leaves early its exit code tells
        let _ = drawp.as_mut().unwrap_or(&mut p).child.stdin.take().map(|mut i| i.write_all(&y4m));
        while !p.poll()? {
            std::thread::sleep(Duration::from_millis(3));
        }
        let mut undrawn = None;
        if let Some(d) = &mut drawp {
            while !d.poll()? {
                std::thread::sleep(Duration::from_millis(3));
            }
            undrawn = (!d.ok()).then(|| d.error_line());
            r.note_fonts(d);
        }
        r.check()?;
        if let Some(why) = undrawn {
            // not the filters' failure: the engine is not started again for it
            r.note(format!("{} not drawn: {why}", r.drawer().0));
            let bgra = preview::bgra_args(0, matrix, "after.raw");
            p = r.start("ffmpeg", ff, &bgra, Flavor::Plain, Stdio::piped(), None)?;
            let _ = p.child.stdin.take().map(|mut i| i.write_all(&y4m));
            while !p.poll()? {
                std::thread::sleep(Duration::from_millis(3));
            }
            r.check()?;
        }
        Ok(if p.ok() { r.written("after.raw", size).ok() } else { None })
    }

    /// The filtered picture as y4m; `Some(None)`: the source has none there. None: the process is not to be used again.
    fn filtered(&self, r: &Runner, live: &mut Option<Live>, dec: &[OsString], script: &Script, offset: u64, short: &mut Option<String>) -> Option<Option<Vec<u8>>> {
        let mut decp = match r.start("ffmpeg", &r.tools.ffmpeg, dec, Flavor::Ffmpeg, Stdio::null(), Some(Stdio::piped())) {
            Ok(p) => p,
            Err(e) => return matches!(e, Fail::Cancelled).then_some(None),
        };
        let mut from = BufReader::new(decp.child.stdout.take()?);
        let mut args = script.args.clone();
        args.extend(script.engine.faster_args());
        let mut head = Vec::new();
        let _ = from.read_until(b'\n', &mut head);
        let mut picture = vec![0; FRAME.len() + if head.is_empty() { 0 } else { picture_size(&head)? }];
        if head.is_empty() || !next(&mut from, &mut picture) {
            // nothing was sent: the process is as it was, unless the decoder failed
            return (decoded(&mut decp) || r.ctl.cancelled()).then_some(None);
        }
        if !live.as_mut().is_some_and(|l| l.fits(script.engine, &args, &head)) {
            // the old one goes first: two may not fit in the graphics card's memory
            *live = None;
            let ctl = Control::new();
            *lock(&self.0.ctl) = Some(ctl.clone());
            *live = Some(Live::start(script.engine, args, head, ctl).ok()?);
        }
        let l = live.as_mut()?;
        l.base += STEP;
        let model = has_model(&l.args, r.script_text(script).as_deref());
        // only a model in the PC's memory is waited for
        let shared = LINUX || processor_run(&l.args);
        let (ctl, input, output, head, base, child) = (&l.ctl, &mut l.input, &mut l.output, &l.head, l.base, &mut l.child);

        let patience = if base == STEP { LOADING } else { PATIENCE };
        let (enough, emptied) = (AtomicBool::new(false), AtomicBool::new(false));
        std::thread::scope(|s| {
            // whole pictures only, and always the END: the script is never left inside one
            let relay = s.spawn(|| -> std::io::Result<()> {
                input.write_all(format!("WINDOW {base} {offset}\n").as_bytes())?;
                input.write_all(head)?;
                input.write_all(&picture)?;
                while !enough.load(Ordering::SeqCst) {
                    if !next(&mut from, &mut picture) {
                        emptied.store(true, Ordering::SeqCst);
                        break;
                    }
                    input.write_all(&picture)?;
                }
                input.write_all(b"END\n")?;
                input.flush()
            });
            let (tx, rx) = mpsc::channel();
            s.spawn(move || tx.send(answer(output)));
            let mut since = None;
            let made = loop {
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(a) => break a,
                    Err(RecvTimeoutError::Disconnected) => break None,
                    // the cancel ended the decoder; the script gets its END and answers
                    Err(RecvTimeoutError::Timeout) => {
                        if r.ctl.cancelled() && since.get_or_insert_with(Instant::now).elapsed() > patience {
                            ctl.cancel();
                        }
                    }
                }
            };
            // before anything here kills it
            *short = (shared && made.is_none()).then(|| ran_short(ctl, child, model)).flatten();
            let sound = !emptied.load(Ordering::SeqCst) || r.ctl.cancelled() || decoded(&mut decp);
            enough.store(true, Ordering::SeqCst);
            decp.kill();
            let since = Instant::now();
            while !relay.is_finished() {
                if made.is_none() || since.elapsed() > PATIENCE {
                    ctl.cancel();
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            let sent = matches!(relay.join(), Ok(Ok(())));
            let made = made.filter(|_| sound && sent);
            // it can also end between its answer and the last picture given to it
            if shared && !sent && short.is_none() {
                *short = ran_short(ctl, child, model);
            }
            made
        })
    }
}

/// Whether a decoder whose pictures ended also ended well.
fn decoded(p: &mut Proc) -> bool {
    loop {
        match p.poll() {
            Ok(true) => return p.ok(),
            Ok(false) => std::thread::sleep(Duration::from_millis(3)),
            Err(_) => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_process_that_ran_short_of_memory_is_told_apart() {
        let ran = |script: &str, model: bool| {
            let ctl = Control::new();
            let mut cmd = std::process::Command::new("sh");
            cmd.args(["-c", script]);
            let mut child = ctl.spawn(cmd, "Filters").unwrap();
            ran_short(&ctl, &mut child, model)
        };
        assert_eq!(ran("exit 4", false).as_deref(), Some(NO_ROOM));
        assert_eq!(ran("kill -9 $$", true).as_deref(), Some(NO_ROOM));
        assert_eq!(ran("kill -SEGV $$", true), Some(signalled(11)));
        assert_eq!(ran("kill -9 $$", false), None);
        assert_eq!(ran("exit 2", true), None);
    }

    #[test]
    fn the_answer_is_one_picture_or_none() {
        assert_eq!(picture_size(b"YUV4MPEG2 W64 H36 F24:1 Ip A1:1 C420p10 XYSCSS=420P10\n"), Some(64 * 36 * 3));
        assert_eq!(picture_size(b"YUV4MPEG2 W64 H36 F24:1 Ip A1:1 C420mpeg2 XYSCSS=420MPEG2\n"), Some(64 * 36 * 3 / 2));
        assert_eq!(picture_size(b"YUV4MPEG2 W64 H38 F24:1 It A1:1 C422p10 XYSCSS=422P10\n"), Some(64 * 38 * 4));
        assert_eq!(picture_size(b"YUV4MPEG2 W64 H38 F24:1 It A1:1 C422 XYSCSS=422\n"), Some(64 * 38 * 2));
        assert_eq!(picture_size(b"FRAME\n"), None);
        assert_eq!(answer(&mut &b"NONE\n"[..]), Some(None));
        assert_eq!(answer(&mut &b""[..]), None);
        let one = b"YUV4MPEG2 W2 H2 F24:1 C420mpeg2\nFRAME\n123456";
        assert_eq!(answer(&mut &one[..]), Some(Some(one.to_vec())));
        assert_eq!(answer(&mut &one[..one.len() - 1]), None);
    }
}
