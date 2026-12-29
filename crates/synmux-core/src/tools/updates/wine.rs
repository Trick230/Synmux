// The Wine that Synmux fetches for qaac on Linux: one pinned build, in a folder of qaac's with its folder for Windows
// inside. Both are made aside and renamed into place, so what has that name is whole.
use super::*;
use crate::tools::WINE_DIR;
use std::os::fd::AsRawFd;

const URL: &str = "https://github.com/Kron4ek/Wine-Builds/releases/download/11.23/wine-11.23-amd64-wow64.tar.xz";
const SIZE: u64 = 98_499_932;
pub(crate) const SHA256: &str = "9f5cda8a0f5f8ca0e08337fd133952ae49f0eddf9f63a6879ccec47cdfcc294d";
/// The download, unpacked, and its folder for Windows.
const FREE_NEEDED: u64 = 3 << 29;

impl Op<'_> {
    /// Sets up our Wine in qaac's folder `dir` when it is wanted and not there. An `installed` qaac can do with the
    /// system's, which also stands in when the set-up fails.
    pub(super) fn ensure_wine(&self, dir: &Path, installed: bool, stage: &mut dyn FnMut(&str, f32)) -> Result<(), Error> {
        let system = || need(&["wine"]).is_ok();
        if dir.join(WINE_DIR).join("bin").join("wine").is_file() || installed && system() {
            return Ok(());
        }
        match self.make_wine(dir, stage) {
            Err(Error::Failed(_)) if system() => Ok(()),
            done => done,
        }
    }

    fn make_wine(&self, dir: &Path, stage: &mut dyn FnMut(&str, f32)) -> Result<(), Error> {
        let failed = |e| cannot("set up Wine", e);
        std::fs::create_dir_all(dir).map_err(failed)?;
        if !real_dir(dir) {
            return Err(Error::Failed(format!("{} is a link: Wine cannot be installed there", dir.display())));
        }
        // nothing but a folder may have the name: told before the download
        let at = dir.join(WINE_DIR);
        if std::fs::symlink_metadata(&at).is_ok_and(|m| !m.is_dir()) {
            return Err(Error::Failed(format!("{} is not a folder: Wine cannot be installed there", at.display())));
        }
        if self.steps.free_space(dir).is_some_and(|n| n < FREE_NEEDED) {
            return Err(Error::Failed("Setting up Wine for qaac needs 1.5 GB of free disk space".into()));
        }
        // removed when dropped, with whatever is left in it
        let new = new_dir(dir, MARKER, "tool")?;
        let tmp = new.0.join("tmp");
        let archive = tmp.join("archive");
        stage("Downloading Wine for", 0.02);
        self.fetch(URL, &tmp, &archive, SIZE, DOWNLOAD_TIME)?;
        let data = std::fs::read(&archive).map_err(|e| cannot("read the download", e))?;
        if sha256_hex(&data) != self.steps.wine_sha256() {
            return Err(Error::Failed("Wine: the download does not match its sha256".into()));
        }
        drop(data);
        stage("Setting up Wine for", 0.06);
        let wine = tmp.join("wine");
        std::fs::create_dir(&wine).map_err(failed)?;
        let mut tar = tools::system_command("tar");
        tar.args(["-xf", "../archive", "--strip-components=1", "--no-same-owner"]);
        // the 32-bit half, and what only building needs
        tar.args(["--exclude=*/lib/wine/i386-windows", "--exclude=*/include", "--exclude=*/share/man"]);
        self.ok(tar, &wine, "Unpacking Wine", UNPACK_TIME)?;
        let bin = wine.join("bin");
        if !bin.join("wine").is_file() {
            return Err(Error::Failed("The Wine archive holds no bin/wine".into()));
        }
        // the folder for Windows, then the wait for Wine to be done with it
        for (program, args) in [("wine", &["wineboot", "-i"][..]), ("wineserver", &["-w"][..])] {
            let mut c = tools::command(&bin.join(program));
            tools::wine_env(&mut c, &wine.join("prefix"));
            c.args(args);
            self.ok(c, &tmp, "Wine", WINE_TIME)?;
        }
        // on disk before it has the name: a power loss must not leave an empty bin/wine under it
        let written = std::fs::File::open(&new.0).map_err(failed)?;
        // SAFETY: the descriptor is open for as long as the call takes
        if unsafe { libc::syncfs(written.as_raw_fd()) } != 0 {
            return Err(failed(std::io::Error::last_os_error()));
        }
        self.check_cancel()?;
        // one that lost bin/wine goes aside, to be removed with the rest
        if real_dir(&at) && !at.join("bin").join("wine").is_file() {
            std::fs::rename(&at, new.0.join("broken")).map_err(failed)?;
        }
        std::fs::rename(&wine, &at).map_err(failed)
    }
}
