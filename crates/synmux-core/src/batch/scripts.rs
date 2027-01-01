// The code window's files, in `scripts` beside the settings: each Run's text under the name of its content, and
// the drafts of code not run. A copy is never changed or removed: rows and profiles point at it. No GUI code.
use std::fs::{File, OpenOptions};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use super::{saved, settings};
use crate::convert::run::move_noreplace;
use crate::tools::engine::sha256_hex;

/// How a copy's last line names the outside file its text came from.
const TRAILER: &str = "# synmux-file: ";

/// The scripts folder; none as for the profiles.
pub fn folder() -> Option<PathBuf> {
    settings::scripts_path()
}

/// A path a line can hold as it is.
fn plain(path: &Path) -> Option<&str> {
    path.to_str().filter(|s| path.is_absolute() && !s.chars().any(char::is_control))
}

/// Whether the file has a copy's name: code-<16 hex>[-n].vpy.
pub fn is_copy(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str());
    let Some(rest) = name.and_then(|n| n.strip_prefix("code-")?.strip_suffix(".vpy")) else { return false };
    let (hash, n) = rest.split_once('-').map_or((rest, None), |(h, n)| (h, Some(n)));
    let number = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && n.is_none_or(number)
}

fn temp(folder: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    static N: AtomicU32 = AtomicU32::new(0);
    let path = folder.join(format!(".new-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    File::create(&path)
        // the file is closed at the end of this, before the rename
        .and_then(|mut f| f.write_all(bytes).and_then(|()| f.sync_all()))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&path);
        })?;
    Ok(path)
}

/// The copy of `text` in `folder`, written when it is not there; `origin` is named in its last line.
pub fn store(folder: &Path, text: &str, origin: Option<&Path>) -> Result<PathBuf, String> {
    let failed = |e: io::Error| format!("Cannot save the code: {e}");
    // a last line, so that the error lines of the text do not move
    let content = match origin.and_then(plain) {
        Some(origin) => format!("{text}\n{TRAILER}{origin}"),
        None => text.to_string(),
    };
    let hash = sha256_hex(content.as_bytes());
    let hash = hash.get(..16).ok_or("Cannot save the code: it cannot be named")?;
    let folder = std::path::absolute(folder).map_err(failed)?;
    std::fs::create_dir_all(&folder).map_err(failed)?;
    for n in 1..100 {
        let to = folder.join(if n == 1 { format!("code-{hash}.vpy") } else { format!("code-{hash}-{n}.vpy") });
        if matches!(to.try_exists(), Ok(false)) {
            let from = temp(&folder, content.as_bytes()).map_err(failed)?;
            let moved = move_noreplace(&from, &to);
            if moved.is_err() {
                let _ = std::fs::remove_file(&from);
            }
            match moved {
                Ok(()) => return Ok(to),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(failed(e)),
            }
        }
        // the same bytes are used as they are; other ones are never replaced
        if std::fs::read(&to).map_err(failed)? == content.as_bytes() {
            return Ok(to);
        }
    }
    Err("Cannot save the code: too many files have its name".into())
}

/// The text without a copy's last line, and the outside file that line names.
pub fn split<'a>(path: &Path, text: &'a str) -> (&'a str, Option<PathBuf>) {
    if !is_copy(path) {
        return (text, None);
    }
    let body = text.strip_suffix('\n').unwrap_or(text);
    let body = body.strip_suffix('\r').unwrap_or(body);
    let (before, last) = body.rfind('\n').map_or(("", body), |i| (&body[..i], &body[i + 1..]));
    match last.strip_prefix(TRAILER).map(PathBuf::from).filter(|p| plain(p).is_some()) {
        Some(origin) => (before, Some(origin)),
        None => (text, None),
    }
}

fn resolve(path: &Path, folder: Option<&Path>) -> PathBuf {
    let moved = (is_copy(path) && matches!(path.try_exists(), Ok(false))).then(|| Some(folder?.join(path.file_name()?))).flatten();
    moved.filter(|p| p.is_file()).unwrap_or_else(|| path.to_path_buf())
}

/// Where a row's script is: a copy that is gone is looked for in the present scripts folder (it may have moved).
pub fn script_file(path: &Path) -> PathBuf {
    resolve(path, folder().as_deref())
}

/// What filter.py calls the script: a copy's outside file while its folder is there, else the file itself.
pub fn script_name(path: &Path) -> PathBuf {
    let file = script_file(path);
    let text = is_copy(&file).then(|| std::fs::read_to_string(&file).ok()).flatten();
    let origin = text.and_then(|t| split(&file, &t).1);
    origin.filter(|o| o.parent().is_some_and(Path::is_dir)).unwrap_or(file)
}

// ---------- drafts ----------

/// Takes the lock beside a draft; None: another session holds it.
fn lock(draft: &Path) -> io::Result<Option<File>> {
    let f = OpenOptions::new().create(true).write(true).truncate(false).open(draft.with_extension("lock"))?;
    match f.try_lock() {
        Ok(()) => Ok(Some(f)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(e)) => Err(e),
    }
}

fn is_draft(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str());
    name.is_some_and(|n| n.starts_with("draft-") && n.ends_with(".txt"))
}

fn delete(draft: &Path) -> Result<(), String> {
    match std::fs::remove_file(draft) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(format!("Cannot remove the draft: {e}")),
        _ => Ok(()),
    }
}

/// The draft of one window session, its own while this lives. Writes and removals are numbered by the caller:
/// one that comes after a newer one does nothing.
pub struct Drafts {
    file: PathBuf,
    held: File,
    last: Mutex<u64>,
}

impl Drafts {
    pub fn open(folder: &Path) -> Result<Drafts, String> {
        static N: AtomicU32 = AtomicU32::new(0);
        let failed = |e: io::Error| format!("Cannot keep a draft: {e}");
        std::fs::create_dir_all(folder).map_err(failed)?;
        loop {
            let file = folder.join(format!("draft-{}-{}.txt", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            // a dead run with this process's number may have left one
            if let Some(held) = lock(&file).map_err(failed)? {
                if matches!(file.try_exists(), Ok(false)) {
                    return Ok(Drafts { file, held, last: Mutex::new(0) });
                }
            }
        }
    }

    fn in_turn(&self, seq: u64, f: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        // held through the write: two threads cannot cross
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if seq <= *last {
            return Ok(());
        }
        *last = seq;
        f()
    }

    /// `video`: its name; `origin`: the outside file the text came from.
    pub fn write(&self, seq: u64, video: &str, origin: Option<&Path>, text: &str) -> Result<(), String> {
        let video = video.replace(char::is_control, " ");
        let content = format!("{video}\n{}\n{text}", origin.and_then(plain).unwrap_or(""));
        self.in_turn(seq, || saved::write(&self.file, &content).map_err(|e| format!("Cannot save the draft: {e}")))
    }

    pub fn remove(&self, seq: u64) -> Result<(), String> {
        self.in_turn(seq, || delete(&self.file))
    }
}

impl Drop for Drafts {
    fn drop(&mut self) {
        // the lock file stays only beside a draft
        if matches!(self.file.try_exists(), Ok(false)) {
            let _ = std::fs::remove_file(self.file.with_extension("lock"));
        }
        let _ = self.held.unlock();
    }
}

/// A draft left by a session that is gone or has closed.
#[derive(Debug, PartialEq)]
pub struct Draft {
    pub file: PathBuf,
    pub video: String,
    pub origin: Option<PathBuf>,
    pub text: String,
}

fn parse(file: PathBuf, content: &str) -> Option<Draft> {
    let (video, rest) = content.split_once('\n')?;
    let (origin, text) = rest.split_once('\n')?;
    Some(Draft { file, video: video.into(), origin: (!origin.is_empty()).then(|| origin.into()), text: text.into() })
}

/// The drafts whose lock is free, the newest first.
pub fn drafts(folder: &Path) -> Vec<Draft> {
    let mut found = vec![];
    for file in std::fs::read_dir(folder).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| is_draft(p)) {
        let Ok(Some(_held)) = lock(&file) else { continue };
        let time = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
        if let Some(draft) = std::fs::read_to_string(&file).ok().and_then(|c| parse(file, &c)) {
            found.push((time, draft));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|f| f.1).collect()
}

/// Removes a listed draft, unless a session holds it by now.
pub fn discard(draft: &Path) -> Result<(), String> {
    let Ok(Some(held)) = lock(draft) else { return Ok(()) };
    delete(draft)?;
    let _ = std::fs::remove_file(draft.with_extension("lock"));
    drop(held);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::convert::run::read_script;

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let d = std::env::temp_dir().join(format!("synmux-scripts-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            std::fs::create_dir_all(&d).unwrap();
            Dir(d)
        }

        fn names(&self) -> Vec<String> {
            let mut n: Vec<String> = std::fs::read_dir(&self.0).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
            n.sort();
            n
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_copy_is_named_by_its_content_and_never_replaced() {
        let d = Dir::new("store");
        let one = store(&d.0, "a = 1\n", None).unwrap();
        assert!(is_copy(&one));
        assert_eq!(std::fs::read(&one).unwrap(), b"a = 1\n");
        let two = store(&d.0, "a = 2\n", None).unwrap();
        assert_ne!(one, two);
        assert_eq!(store(&d.0, "a = 1\n", None).unwrap(), one);
        assert_eq!(d.names().len(), 2, "no temporary file is left");
        std::fs::write(&one, "changed by hand").unwrap();
        let other = store(&d.0, "a = 1\n", None).unwrap();
        assert!(is_copy(&other) && other.file_name().unwrap().to_str().unwrap().ends_with("-2.vpy"), "{other:?}");
        assert_eq!(std::fs::read(&one).unwrap(), b"changed by hand");
        assert_eq!(store(&d.0, "a = 1\n", None).unwrap(), other);
    }

    #[test]
    fn the_last_line_names_the_outside_file() {
        let d = Dir::new("trailer");
        let mine = d.0.join("mine.vpy");
        std::fs::write(&mine, "clip\n").unwrap();
        for text in ["clip\n", "clip", "", "a\n\n"] {
            let copy = store(&d.0, text, Some(&mine)).unwrap();
            let written = std::fs::read_to_string(&copy).unwrap();
            assert_eq!(split(&copy, &written), (text, Some(mine.clone())));
            assert_eq!(split(&copy, &format!("{written}\r\n")), (text, Some(mine.clone())));
            assert_eq!(&read_script(&copy).unwrap()[..], text.as_bytes());
            assert_eq!(script_name(&copy), mine);
        }
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "clip\n");
        // only in a copy, and only as the last line
        let line = format!("x\n{TRAILER}{}", mine.display());
        assert_eq!(split(&mine, &line), (line.as_str(), None));
        let inside = format!("{line}\nx");
        assert_eq!(split(Path::new("code-0123456789abcdef.vpy"), &inside), (inside.as_str(), None));
        std::fs::write(&mine, &line).unwrap();
        assert_eq!(&read_script(&mine).unwrap()[..], line.as_bytes());
        assert_eq!(script_name(&mine), mine);
        // a path a line cannot hold gets none
        let copy = store(&d.0, "clip", Some(&d.0.join("two\nlines.vpy"))).unwrap();
        assert_eq!(std::fs::read(&copy).unwrap(), b"clip");
        // the outside folder is gone: the copy's own path
        let copy = store(&d.0, "clip", Some(&d.0.join("gone").join("a.vpy"))).unwrap();
        assert_eq!(script_name(&copy), copy);
    }

    #[test]
    fn a_copy_is_found_in_a_moved_folder() {
        let (old, new) = (Dir::new("moved-old"), Dir::new("moved-new"));
        let was = store(&old.0, "clip", None).unwrap();
        let now = store(&new.0, "clip", None).unwrap();
        assert_eq!(resolve(&was, Some(&new.0)), was);
        std::fs::remove_file(&was).unwrap();
        assert_eq!(resolve(&was, Some(&new.0)), now);
        let other = old.0.join("mine.vpy");
        std::fs::write(new.0.join("mine.vpy"), "x").unwrap();
        assert_eq!(resolve(&other, Some(&new.0)), other);
    }

    #[test]
    fn a_draft_is_offered_once_its_session_is_gone() {
        let d = Dir::new("drafts");
        let origin = d.0.join("mine.vpy");
        let (one, two) = (Drafts::open(&d.0).unwrap(), Drafts::open(&d.0).unwrap());
        one.write(2, "a\nb.mkv", Some(&origin), "new\ntext\n").unwrap();
        one.write(1, "a.mkv", None, "older").unwrap();
        two.write(1, "c.mkv", None, "second").unwrap();
        assert_eq!(drafts(&d.0), vec![]);
        discard(&one.file).unwrap();
        assert!(one.file.exists(), "held");
        let file = one.file.clone();
        drop(one);
        let found = drafts(&d.0);
        assert_eq!(found, vec![Draft { file: file.clone(), video: "a b.mkv".into(), origin: Some(origin), text: "new\ntext\n".into() }]);
        discard(&file).unwrap();
        assert_eq!(drafts(&d.0), vec![]);
        // a removal is not undone by an older write
        two.remove(3).unwrap();
        two.write(2, "c.mkv", None, "late").unwrap();
        drop(two);
        assert_eq!(d.names(), Vec::<String>::new());
    }
}
