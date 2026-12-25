// The named profiles: profiles.txt beside the settings, a `[Name]` line before each one's own
// `key=value` lines. It holds the user's work: a file that cannot be read is never written over.
use std::io::Write;
use std::path::{Path, PathBuf};

/// The longest name that can be typed.
const NAME_MAX: usize = 40;

/// The file as it is: each profile's text is kept raw, so saving one leaves the others as they were.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profiles {
    head: String, // what is before the first header
    items: Vec<(String, String)>,
}

/// A typed name as it is saved, when it can be one.
pub fn valid_name(typed: &str) -> Option<&str> {
    let name = typed.trim();
    let ok = (1..=NAME_MAX).contains(&name.chars().count()) && !name.chars().any(|c| c.is_control() || c == '[' || c == ']');
    ok.then_some(name)
}

fn same(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn parse(text: &str) -> Profiles {
    let mut p = Profiles::default();
    for line in text.strip_prefix('\u{feff}').unwrap_or(text).lines() {
        if let Some(name) = line.trim().strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            p.items.push((name.to_string(), String::new()));
            continue;
        }
        let to = match p.items.last_mut() {
            Some((_, text)) => text,
            None => &mut p.head,
        };
        to.push_str(line);
        to.push('\n');
    }
    p
}

/// Whether the text is one of the errors of a change that was not written.
pub fn is_error(text: &str) -> bool {
    ["Cannot save the profiles", "Cannot read profiles.txt", "profiles.txt is not"].iter().any(|p| text.starts_with(p))
}

/// None: there is no file. Any other failure to read it is an error, so that it is not written over.
fn read(path: &Path) -> Result<Option<Profiles>, String> {
    match std::fs::read(path) {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Ok(Some(parse(&text))),
            Err(_) => Err("profiles.txt is not UTF-8 text".into()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Cannot read profiles.txt: {e}")),
    }
}

/// Written beside it and renamed over it: a failure leaves the old file.
fn write(path: &Path, p: &Profiles) -> Result<(), String> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".new");
    let tmp = PathBuf::from(tmp);
    path.parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::File::create(&tmp))
        // the file is closed at the end of this, before the rename
        .and_then(|mut f| f.write_all(p.render().as_bytes()).and_then(|()| f.sync_all()))
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Cannot save the profiles: {e}")
        })
}

impl Profiles {
    pub fn load(path: &Path) -> Result<Profiles, String> {
        Ok(read(path)?.unwrap_or_default())
    }

    fn render(&self) -> String {
        self.items.iter().fold(self.head.clone(), |s, (name, text)| s + "[" + name + "]\n" + text)
    }

    /// The names to list, in the file's order; of those equal without case only the first.
    pub fn names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = vec![];
        for (name, _) in &self.items {
            if !names.iter().any(|n| same(n, name)) {
                names.push(name);
            }
        }
        names
    }

    /// The name as listed, and the text.
    pub fn get(&self, name: &str) -> Option<(&str, &str)> {
        self.items.iter().find(|(n, _)| same(n, name)).map(|(n, t)| (n.as_str(), t.as_str()))
    }

    /// What a change starts from: the file as it is now, as another window may have written it.
    fn base(&self, path: &Path) -> Result<Profiles, String> {
        Ok(read(path)?.unwrap_or_else(|| self.clone()))
    }

    fn put(&mut self, name: &str, text: &str, retitle: bool) {
        match self.items.iter_mut().find(|(n, _)| same(n, name)) {
            Some(item) => {
                if retitle {
                    item.0 = name.to_string();
                }
                item.1 = text.to_string();
            }
            None => self.items.push((name.to_string(), text.to_string())),
        }
    }

    fn commit(&mut self, path: &Path, new: Profiles) -> Result<(), String> {
        write(path, &new)?;
        *self = new;
        Ok(())
    }

    /// Adds a profile or replaces the one of that name. False: the name is in the file but was not
    /// listed, so nothing was written and the list is the file's now, for the user to see.
    pub fn save(&mut self, path: &Path, name: &str, text: &str) -> Result<bool, String> {
        let mut new = self.base(path)?;
        if new.get(name).is_some() && self.get(name).is_none() {
            *self = new;
            return Ok(false);
        }
        new.put(name, text, true);
        self.commit(path, new)?;
        Ok(true)
    }

    /// New options under a listed name; one that is gone from the file is added again.
    pub fn update(&mut self, path: &Path, name: &str, text: &str) -> Result<(), String> {
        let mut new = self.base(path)?;
        new.put(name, text, false);
        self.commit(path, new)
    }

    pub fn delete(&mut self, path: &Path, name: &str) -> Result<(), String> {
        let mut new = self.base(path)?;
        new.items.retain(|(n, _)| !same(n, name));
        self.commit(path, new)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for one test, removed at its end.
    struct Dir(PathBuf);

    impl Dir {
        fn new(test: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("synmux-profiles-{}-{test}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("profiles.txt")
        }

        fn text(&self) -> String {
            std::fs::read_to_string(self.file()).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn names_that_can_be_typed() {
        assert_eq!(valid_name("  Anime 1080p "), Some("Anime 1080p"));
        assert_eq!(valid_name(&"é".repeat(40)).map(|n| n.chars().count()), Some(40));
        for bad in ["", "   ", "a[b", "a]", "a\tb", "a\nb"] {
            assert_eq!(valid_name(bad), None, "{bad:?}");
        }
        assert_eq!(valid_name(&"a".repeat(41)), None);
    }

    #[test]
    fn profiles_are_added_replaced_and_deleted() {
        let d = Dir::new("crud");
        let path = d.0.join("new folder").join("profiles.txt");
        let mut p = Profiles::load(&path).unwrap();
        assert!(p.names().is_empty());
        assert_eq!(p.save(&path, "Anime", "video=x264\n"), Ok(true));
        assert_eq!(p.save(&path, "Film", "video=x265\n"), Ok(true));
        assert_eq!(p.save(&path, "ANIME", "video=svtav1\n"), Ok(true));
        assert_eq!(p.names(), ["ANIME", "Film"]);
        p.update(&path, "anime", "video=copy\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[ANIME]\nvideo=copy\n[Film]\nvideo=x265\n");
        assert_eq!(Profiles::load(&path).unwrap(), p);
        p.delete(&path, "anime").unwrap();
        assert_eq!(p.names(), ["Film"]);
        p.delete(&path, "Film").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
        assert!(!d.0.join("new folder").join("profiles.txt.new").exists());
    }

    #[test]
    fn what_is_not_known_survives_a_save() {
        let d = Dir::new("keep");
        std::fs::write(d.file(), "\u{feff}; mine\r\n[Old]\r\nfuture.key=1\r\nvideo=x264\r\n[Other]\r\nx=y").unwrap();
        let mut p = Profiles::load(&d.file()).unwrap();
        assert_eq!(p.names(), ["Old", "Other"]);
        assert_eq!(p.get("old"), Some(("Old", "future.key=1\nvideo=x264\n")));
        assert_eq!(p.save(&d.file(), "New", "video=copy\n"), Ok(true));
        assert_eq!(d.text(), "; mine\n[Old]\nfuture.key=1\nvideo=x264\n[Other]\nx=y\n[New]\nvideo=copy\n");
    }

    #[test]
    fn of_names_equal_but_for_case_the_first_wins() {
        let d = Dir::new("case");
        std::fs::write(d.file(), "[A]\nbitrate=96\n[b]\n[a]\nbitrate=128\n").unwrap();
        let mut p = Profiles::load(&d.file()).unwrap();
        assert_eq!(p.names(), ["A", "b"]);
        assert_eq!(p.get("a"), Some(("A", "bitrate=96\n")));
        p.update(&d.file(), "a", "bitrate=160\n").unwrap();
        assert_eq!(d.text(), "[A]\nbitrate=160\n[b]\n[a]\nbitrate=128\n");
        p.delete(&d.file(), "A").unwrap();
        assert_eq!(d.text(), "[b]\n");
    }

    #[test]
    fn another_window_does_not_lose_its_profiles() {
        let d = Dir::new("two");
        let mut a = Profiles::load(&d.file()).unwrap();
        let mut b = a.clone();
        assert_eq!(a.save(&d.file(), "X", "bitrate=96\n"), Ok(true));
        assert_eq!(b.save(&d.file(), "x", "bitrate=128\n"), Ok(false));
        assert_eq!((b.names(), d.text()), (vec!["X"], "[X]\nbitrate=96\n".to_string()));
        assert_eq!(b.save(&d.file(), "x", "bitrate=128\n"), Ok(true));
        assert_eq!(a.save(&d.file(), "Y", ""), Ok(true));
        assert_eq!(d.text(), "[x]\nbitrate=128\n[Y]\n");
        // gone meanwhile: an update adds it again
        b.delete(&d.file(), "x").unwrap();
        a.update(&d.file(), "x", "bitrate=160\n").unwrap();
        assert_eq!(d.text(), "[Y]\n[x]\nbitrate=160\n");
    }

    #[test]
    fn a_file_that_is_gone_is_written_from_the_list() {
        let d = Dir::new("gone");
        let mut p = Profiles::default();
        p.save(&d.file(), "A", "").unwrap();
        std::fs::remove_file(d.file()).unwrap();
        p.save(&d.file(), "B", "").unwrap();
        assert_eq!(d.text(), "[A]\n[B]\n");
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_written() {
        let d = Dir::new("bad");
        let mut p = Profiles::default();
        p.save(&d.file(), "A", "").unwrap();
        let bytes = b"[A]\n\xff\n";
        std::fs::write(d.file(), bytes).unwrap();
        assert!(Profiles::load(&d.file()).is_err());
        assert!(p.save(&d.file(), "B", "").is_err());
        assert!(p.update(&d.file(), "A", "x=1\n").is_err());
        assert!(p.delete(&d.file(), "A").is_err());
        assert_eq!(std::fs::read(d.file()).unwrap(), bytes);
        assert_eq!(p.names(), ["A"]);
        // there, but not a file
        assert!(Profiles::load(&d.0).is_err());
    }

    #[test]
    fn a_failed_write_keeps_the_old_file() {
        let d = Dir::new("fail");
        let mut p = Profiles::default();
        p.save(&d.file(), "A", "").unwrap();
        // the new file cannot be made
        let new = d.0.join("profiles.txt.new");
        std::fs::create_dir(&new).unwrap();
        assert!(p.save(&d.file(), "B", "").is_err());
        assert_eq!((d.text(), p.names()), ("[A]\n".to_string(), vec!["A"]));
        std::fs::remove_dir(&new).unwrap();
        // it is made but cannot be renamed over a folder with something in it
        let at = d.0.join("taken");
        std::fs::create_dir_all(at.join("inside")).unwrap();
        assert!(write(&at, &p).is_err());
        assert!(!d.0.join("taken.new").exists());
    }
}
