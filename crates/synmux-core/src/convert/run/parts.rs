// Linux: VCEEncC keeps all it wrote in memory until it ends. A long video is given to one after the other, by a thread
// between the encoder and what makes the pictures; the parts are joined.
use std::io::{PipeReader, Seek, SeekFrom};
use std::process::ChildStdin;
use std::sync::mpsc::{self, Receiver, Sender};

use super::search::head_of;
use super::*;

/// The pictures between two looks at the size of a part.
const EVERY: u64 = 24;
/// No line of the stream is longer.
const LINE: usize = 1024;
const DIFFER: &str = "VCEEncC: the parts' stream headers differ";

/// The size in bytes above which a part ends.
pub(super) fn limit() -> u64 {
    // smaller ones for tests
    std::env::var("SYNMUX_PART_MB").ok().and_then(|v| v.parse::<u64>().ok()).unwrap_or(512).saturating_mul(1 << 20)
}

/// An encode in parts. Dropped after the programs: its thread ends once they do.
pub(super) struct Parts {
    exe: PathBuf,
    /// Those of every part after the first, which the encoder writes to `part`; the first is `out` itself.
    args: Vec<OsString>,
    out: PathBuf,
    part: PathBuf,
    codec: VideoCodec,
    /// The first part's stream headers, once it is done.
    head: Option<Vec<u8>>,
    /// The thread closed the encoder's input and waits for the next one's.
    turning: Arc<AtomicBool>,
    next: Option<Sender<ChildStdin>>,
    relay: Option<JoinHandle<std::io::Result<Option<u64>>>>,
}

impl Drop for Parts {
    fn drop(&mut self) {
        self.next = None;
        if let Some(h) = self.relay.take() {
            let _ = h.join();
        }
        // left by a failure: the next try starts anew
        let _ = std::fs::remove_file(&self.part);
    }
}

impl Parts {
    /// Starts to pass on what comes `from` the last program before `enc`, which was started with `args` and writes `out`.
    pub(super) fn new(tmp: &Path, exe: &Path, mut args: Vec<OsString>, out: &str, codec: VideoCodec, limit: u64, from: PipeReader, enc: &mut Proc) -> Parts {
        // VCEEncC goes by the extension
        let name = format!("part-{out}");
        let (out, part) = (tmp.join(out), tmp.join(&name));
        if let Some(last) = args.last_mut() {
            *last = name.into();
        }
        let turning = Arc::new(AtomicBool::new(false));
        let (next, inputs) = mpsc::channel();
        let relay = enc.child.stdin.take().map(|to| {
            let (files, turning) = ([out.clone(), part.clone()], turning.clone());
            std::thread::spawn(move || relay(from, to, limit, &files, &turning, &inputs))
        });
        // chunk::headers knows the two formats by these
        let codec = if codec == VideoCodec::AmfH264 { VideoCodec::X264 } else { VideoCodec::X265 };
        Parts { exe: exe.to_path_buf(), args, out, part, codec, head: None, turning, next: Some(next), relay }
    }

    /// The pictures passed on, once all programs ended; None: they could not be counted.
    pub(super) fn sent(&mut self) -> std::io::Result<Option<u64>> {
        match self.relay.take().map(JoinHandle::join) {
            Some(Ok(sent)) => sent,
            _ => Err(std::io::ErrorKind::Other.into()),
        }
    }
}

impl Runner<'_> {
    /// Looks after the encoder `enc`: starts the next one when a part is done. Whether all of them are.
    pub(super) fn turn(&self, parts: &mut Parts, enc: &mut Proc) -> R<bool> {
        if enc.status.is_none() {
            return Ok(false);
        }
        // set before the input is closed: one that ended without it left by itself
        let turning = parts.turning.swap(false, Ordering::SeqCst);
        if let Some(next) = parts.next.take().filter(|_| turning && enc.ok()) {
            enc.join();
            self.append_part(parts)?;
            let mut p = self.start(&enc.name, &parts.exe, &parts.args, Flavor::Plain, Stdio::piped(), None)?;
            if let Some(to) = p.child.stdin.take() {
                let _ = next.send(to);
            }
            *enc = p;
            parts.next = Some(next);
            return Ok(false);
        }
        Ok(parts.relay.as_ref().is_none_or(JoinHandle::is_finished))
    }

    /// Puts the part that is done at the end of the ones before it.
    fn append_part(&self, parts: &mut Parts) -> R<()> {
        let io = |e: std::io::Error| Fail::msg(format!("Cannot join the parts: {e}"));
        let head = head_of(if parts.head.is_some() { &parts.part } else { &parts.out }).map(|b| chunk::headers(parts.codec, &b)).unwrap_or_default();
        let Some(first) = &parts.head else {
            parts.head = Some(head.clone());
            return if head.is_empty() { Err(Fail::msg(DIFFER)) } else { Ok(()) };
        };
        if head != *first {
            return Err(Fail::msg(DIFFER));
        }
        let mut from = std::fs::File::open(&parts.part).map_err(io)?;
        let mut to = std::fs::OpenOptions::new().write(true).open(&parts.out).map_err(io)?;
        to.seek(SeekFrom::End(0)).map_err(io)?;
        loop {
            self.check()?;
            if std::io::copy(&mut (&mut from).take(32 << 20), &mut to).map_err(io)? == 0 {
                break;
            }
        }
        std::fs::remove_file(&parts.part).map_err(io)
    }

    /// After all programs worked, with `frames` pictures: the last part, when there is more than one.
    pub(super) fn finish_parts(&self, parts: &mut Parts, enc: &str, frames: u64) -> R<()> {
        match parts.sent() {
            Err(_) => return Err(Fail::msg(format!("{enc}: ended before the video did"))),
            Ok(Some(n)) if n != frames => return Err(Fail::msg(format!("{enc} lost pictures ({n} of {frames})"))),
            Ok(_) => {}
        }
        if parts.head.is_some() {
            self.append_part(parts)?;
        }
        Ok(())
    }
}

/// The bytes of a picture, by the stream's first line; None: not a format known here.
fn picture_size(line: &[u8]) -> Option<u64> {
    let mut words = std::str::from_utf8(line).ok()?.strip_suffix('\n')?.split(' ');
    if words.next() != Some("YUV4MPEG2") {
        return None;
    }
    let (mut w, mut h, mut chroma) = (0u64, 0u64, "420");
    for word in words {
        match word.split_at_checked(1) {
            Some(("W", v)) => w = v.parse().ok()?,
            Some(("H", v)) => h = v.parse().ok()?,
            Some(("C", v)) => chroma = v,
            _ => {}
        }
    }
    let bytes = match chroma {
        "420" | "420jpeg" | "420mpeg2" | "420paldv" => 1,
        "420p10" => 2,
        _ => return None,
    };
    let sane = 1..=1 << 15;
    (sane.contains(&w) && sane.contains(&h)).then(|| (w * h + 2 * w.div_ceil(2) * h.div_ceil(2)) * bytes)
}

/// The next line with its end, or what there is before the input's; a byte at a time, so that nothing after it is taken.
fn line(from: &mut PipeReader) -> std::io::Result<Vec<u8>> {
    let mut l = Vec::new();
    for b in from.by_ref().bytes().take(LINE) {
        l.push(b?);
        if l.ends_with(b"\n") {
            break;
        }
    }
    Ok(l)
}

/// Moves up to `n` bytes; returns how many there were. The pictures never come through this program's memory.
#[cfg(target_os = "linux")]
fn pass_on(from: &mut PipeReader, to: &mut ChildStdin, n: u64) -> std::io::Result<u64> {
    use std::os::fd::AsRawFd;
    let mut left = n;
    while left > 0 {
        let most = left.min(1 << 30) as usize;
        // SAFETY: a plain call on two pipes that are open here.
        match unsafe { libc::splice(from.as_raw_fd(), std::ptr::null_mut(), to.as_raw_fd(), std::ptr::null_mut(), most, libc::SPLICE_F_MOVE) } {
            0 => break,
            k if k > 0 => left -= k as u64,
            _ => {
                let e = std::io::Error::last_os_error();
                if e.kind() != std::io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
    Ok(n - left)
}

#[cfg(not(target_os = "linux"))]
fn pass_on(from: &mut PipeReader, to: &mut ChildStdin, n: u64) -> std::io::Result<u64> {
    std::io::copy(&mut from.take(n), to)
}

/// More room than the usual 64 KB: fewer turns between the programs. It works without, too.
#[cfg(target_os = "linux")]
fn widen(pipe: &impl std::os::fd::AsRawFd) {
    // SAFETY: a plain call on a pipe that is open here.
    unsafe {
        libc::fcntl(pipe.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20);
    }
}

#[cfg(not(target_os = "linux"))]
fn widen<T>(_: &T) {}

/// Passes the stream on unchanged, `to` one encoder after the other: once the current one's file (the first of `files`,
/// then the second) has `limit` bytes and there is one more picture, that one goes to the next of `inputs`. Returns the
/// pictures; None for a stream it does not know, which stays in one piece from there. An error: an encoder left.
fn relay(mut from: PipeReader, mut to: ChildStdin, limit: u64, files: &[PathBuf; 2], turning: &AtomicBool, inputs: &Receiver<ChildStdin>) -> std::io::Result<Option<u64>> {
    widen(&from);
    widen(&to);
    let head = line(&mut from)?;
    to.write_all(&head)?;
    let Some(size) = picture_size(&head) else {
        pass_on(&mut from, &mut to, u64::MAX)?;
        return Ok(None);
    };
    let (mut file, mut sent, mut here) = (&files[0], 0, 0);
    loop {
        let start = line(&mut from)?;
        if !start.starts_with(b"FRAME") || !start.ends_with(b"\n") {
            to.write_all(&start)?;
            pass_on(&mut from, &mut to, u64::MAX)?;
            return Ok(start.is_empty().then_some(sent));
        }
        if here > 0 && here % EVERY == 0 && std::fs::metadata(file).map_or(0, |m| m.len()) >= limit {
            turning.store(true, Ordering::SeqCst);
            drop(to);
            to = inputs.recv().map_err(|_| std::io::ErrorKind::BrokenPipe)?;
            widen(&to);
            to.write_all(&head)?;
            (file, here) = (&files[1], 0);
        }
        to.write_all(&start)?;
        if pass_on(&mut from, &mut to, size)? < size {
            return Ok(Some(sent));
        }
        (sent, here) = (sent + 1, here + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_size_of_a_picture() {
        let of = |line: &str| picture_size(line.as_bytes());
        assert_eq!(of("YUV4MPEG2 W1920 H1080 F24000:1001 Ip A1:1 C420mpeg2 XYSCSS=420MPEG2\n"), Some(3110400));
        assert_eq!(of("YUV4MPEG2 W1920 H1080 F24000:1001 Ip A1:1 C420p10 XYSCSS=420P10\n"), Some(6220800));
        assert_eq!(of("YUV4MPEG2 W5 H3 F25:1 Ip A0:0 C420jpeg\n"), Some(15 + 2 * 6));
        assert_eq!(of("YUV4MPEG2 H2 W4\n"), Some(12));
        for unknown in ["YUV4MPEG2 W4 H2 C444p10\n", "YUV4MPEG2 W4 C420\n", "YUV4MPEG2 W4 H2 C420", "YUV4MPEG2 Wx H2\n", "RIFF W4 H2\n", ""] {
            assert_eq!(of(unknown), None, "{unknown}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_stream_is_passed_on_unchanged() {
        let dir = std::env::temp_dir().join(format!("synmux-parts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let files = [dir.join("a"), dir.join("b")];
        let cat = |to: &Path| Command::new("cat").stdin(Stdio::piped()).stdout(std::fs::File::create(to).unwrap()).spawn().unwrap();
        // what came of `data`, and the two files
        let pass = |data: Vec<u8>| {
            let (from, mut w) = std::io::pipe().unwrap();
            let feed = std::thread::spawn(move || w.write_all(&data).unwrap());
            let (mut a, mut b) = (cat(&files[0]), cat(&files[1]));
            let (next, inputs) = mpsc::channel();
            next.send(b.stdin.take().unwrap()).unwrap();
            let sent = relay(from, a.stdin.take().unwrap(), 0, &files, &AtomicBool::new(false), &inputs).unwrap();
            drop((next, inputs));
            feed.join().unwrap();
            assert!(a.wait().unwrap().success() && b.wait().unwrap().success());
            (sent, std::fs::read(&files[0]).unwrap(), std::fs::read(&files[1]).unwrap())
        };
        let head = b"YUV4MPEG2 W4 H2 C420\n".to_vec();
        let picture = |k: u8| [if k % 2 == 0 { &b"FRAME\n"[..] } else { b"FRAME Ip\n" }, &[k; 12]].concat();
        let some = |r: std::ops::Range<u8>| [head.clone(), r.flat_map(picture).collect()].concat();
        assert_eq!(pass(some(0..24)), (Some(24), some(0..24), vec![]));
        assert_eq!(pass(some(0..30)), (Some(30), some(0..24), some(24..30)));
        let cut = [some(0..3), b"FRAME\nab".to_vec()].concat();
        assert_eq!(pass(cut.clone()), (Some(3), cut, vec![]));
        let other = [&b"YUV4MPEG2 W4 H2 C444\n"[..], &[7; 100_000]].concat();
        assert_eq!(pass(other.clone()), (None, other, vec![]));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
