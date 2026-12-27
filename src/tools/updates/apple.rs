// Apple's files for qaac, out of an iTunes installer that the user downloaded: an exe with a cabinet at its end, in it
// an .msi (a database of files), and in that the cabinet with the files. Nothing of it is run.
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use super::*;

/// What qaac64 loads.
const FILES: [&str; 8] =
    ["ASL.dll", "CoreAudioToolbox.dll", "CoreFoundation.dll", "icudt62.dll", "libdispatch.dll", "libicuin.dll", "libicuuc.dll", "objc.dll"];
/// Older installers have the files in a package of their own.
const PACKAGES: [&str; 2] = ["AppleApplicationSupport64.msi", "iTunes64.msi"];
/// The cabinet starts within this much of the exe.
const HEAD: u64 = 16 << 20;
const NOT_ITUNES: &str = "This is not the 64-bit iTunes installer from apple.com (iTunes64Setup.exe)";

/// A file from `at` on.
struct From {
    file: File,
    at: u64,
}

impl Read for From {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

impl Seek for From {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let to = match to {
            SeekFrom::Start(n) => SeekFrom::Start(n.saturating_add(self.at)),
            other => other,
        };
        self.file.seek(to)?.checked_sub(self.at).ok_or_else(|| io::ErrorKind::InvalidInput.into())
    }
}

/// The cabinet in the exe that holds one of PACKAGES, and which.
fn cabinet(installer: &Path, cancelled: &dyn Fn() -> Result<(), Error>) -> Result<Option<(cab::Cabinet<From>, &'static str)>, Error> {
    let bad = |e: io::Error| cannot("read the iTunes installer", e);
    let mut head = Vec::new();
    File::open(installer).and_then(|f| f.take(HEAD).read_to_end(&mut head)).map_err(bad)?;
    // the letters may stand elsewhere in the exe too
    for at in head.windows(4).enumerate().filter(|(_, w)| *w == b"MSCF").map(|(at, _)| at as u64).take(100) {
        cancelled()?;
        let mut from = From { file: File::open(installer).map_err(bad)?, at };
        from.seek(SeekFrom::Start(0)).map_err(bad)?;
        let Ok(cabinet) = cab::Cabinet::new(from) else { continue };
        if let Some(name) = PACKAGES.into_iter().find(|p| cabinet.get_file_entry(p).is_some()) {
            return Ok(Some((cabinet, name)));
        }
    }
    Ok(None)
}

/// Writes FILES out of the .msi into `to`; false when it does not have them all.
fn unpack(msi: &Path, to: &Path, cancelled: &dyn Fn() -> Result<(), Error>) -> Result<bool, Error> {
    let bad = |e: io::Error| cannot("read the iTunes installer", e);
    let mut package = msi::open(msi).map_err(bad)?;
    let text = |row: &msi::Row, column: &str| row[column].as_str().unwrap_or_default().to_string();
    // the cabinet's names are the table's keys, and the real names are "short|long"
    let rows = package.select_rows(msi::Select::table("File")).map_err(bad)?;
    let files: Vec<(String, String)> = rows.map(|r| (text(&r, "File"), text(&r, "FileName"))).collect();
    let rows = package.select_rows(msi::Select::table("Media")).map_err(bad)?;
    // "#" stands for one inside the .msi
    let cabinets: Vec<String> = rows.filter_map(|r| text(&r, "Cabinet").strip_prefix('#').map(str::to_string)).collect();
    let mut found = 0;
    for name in cabinets {
        let mut cabinet = cab::Cabinet::new(package.read_stream(&name).map_err(bad)?).map_err(bad)?;
        for file in FILES {
            cancelled()?;
            let named = |f: &&(String, String)| f.1.rsplit('|').next().is_some_and(|long| long.eq_ignore_ascii_case(file));
            let Some((key, _)) = files.iter().filter(named).find(|(key, _)| cabinet.get_file_entry(key).is_some()) else { continue };
            let mut data = Vec::new();
            cabinet.read_file(key).and_then(|mut f| f.read_to_end(&mut data)).map_err(bad)?;
            if !x64(&data) {
                return Ok(false);
            }
            let written = File::create_new(to.join(file)).and_then(|mut f| f.write_all(&data).and_then(|()| f.sync_all()));
            written.map_err(|e| cannot("write Apple's files", e))?;
            found += 1;
        }
    }
    Ok(found == FILES.len())
}

/// A Windows program or library for x64.
fn x64(data: &[u8]) -> bool {
    let at = data.get(60..64).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    data.starts_with(b"MZ") && at.and_then(|at| data.get(at..)?.get(..6)) == Some(b"PE\0\0\x64\x86")
}

/// Puts the files qaac needs from `installer` where the qaac in use looks for them. Whole or not at all.
pub fn apple_files(tools: &Tools, installer: &Path, control: &Control, progress: &mut dyn FnMut(String, f32)) -> Result<Report, Error> {
    let op = op(&Real, tools, control);
    let Some(_lock) = busy(&op.root)? else { return Ok(Report { busy: true, tools: Vec::new() }) };
    // an older Synmux, which may be running too, locks only the one in updates
    let older = op.root.join("updates");
    let _older = match older.is_dir() {
        true => match busy(&older)? {
            Some(lock) => Some(lock),
            None => return Ok(Report { busy: true, tools: Vec::new() }),
        },
        false => None,
    };
    let qaac = overlay(op.originals.clone()).qaac;
    progress("Reading the iTunes installer".into(), 0.05);
    if free_space(&op.root).is_some_and(|n| n < 1 << 30) {
        return Err(Error::Failed("Reading the iTunes installer needs 1 GB of free disk space".into()));
    }
    // qaac looks beside its exe before the PATH
    let beside = qaac.with_file_name("QTfiles64");
    let to = if beside.is_dir() { beside } else { tools::apple_dir(&qaac) };
    let aside = to.with_extension("new");
    let msi = op.tmp()?.join("itunes.msi");
    // the readers can panic on a damaged file
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some((mut cabinet, name)) = cabinet(installer, &|| op.check_cancel())? else {
            return Err(Error::Failed(NOT_ITUNES.into()));
        };
        let _ = std::fs::remove_dir_all(&aside); // from one that was cut short
        std::fs::create_dir_all(&aside).map_err(|e| cannot("create the folder for Apple's files", e))?;
        let size = cabinet.get_file_entry(name).map_or(1, |f| f.uncompressed_size()).max(1);
        let failed = |e| cannot("unpack the iTunes installer", e);
        let mut from = cabinet.read_file(name).map_err(failed)?;
        let mut out = File::create(&msi).map_err(failed)?;
        let mut copied = 0;
        loop {
            op.check_cancel()?;
            let n = io::copy(&mut from.by_ref().take(4 << 20), &mut out).map_err(failed)?;
            if n == 0 {
                break;
            }
            copied += n;
            progress("Unpacking the iTunes installer".into(), 0.05 + 0.75 * copied as f32 / size as f32);
        }
        drop(out);
        progress("Unpacking Apple's files".into(), 0.8);
        if !unpack(&msi, &aside, &|| op.check_cancel())? {
            return Err(Error::Failed(format!("{name} in this installer does not hold the files qaac needs")));
        }
        put_in_place(&aside, &to).map_err(|e| cannot("put Apple's files in place", e))
    }));
    let _ = std::fs::remove_file(&msi);
    let _ = std::fs::remove_dir_all(&aside);
    done.unwrap_or_else(|_| Err(Error::Failed("The iTunes installer is damaged: download it again".into())))?;
    progress("Trying qaac".into(), 0.95);
    if needs_files(&Real, &qaac, &op.tmp()?, control)? {
        return Err(Error::Failed("qaac does not find what it needs in the files of this installer".into()));
    }
    Ok(Report::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dll(machine: u16) -> Vec<u8> {
        let mut d = vec![0; 200];
        d[..2].copy_from_slice(b"MZ");
        d[60] = 100;
        d[100..104].copy_from_slice(b"PE\0\0");
        d[104..106].copy_from_slice(&machine.to_le_bytes());
        d
    }

    fn cab_of(files: &[(String, Vec<u8>)]) -> Vec<u8> {
        let mut b = cab::CabinetBuilder::new();
        let folder = b.add_folder(cab::CompressionType::MsZip);
        for (name, _) in files {
            folder.add_file(name.as_str());
        }
        let mut w = b.build(io::Cursor::new(Vec::new())).unwrap();
        let mut left = files.iter();
        while let Some(mut f) = w.next_file().unwrap() {
            f.write_all(&left.next().unwrap().1).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    /// An installer like Apple's, with `names` in it.
    fn installer(names: &[&str], machine: u16) -> Vec<u8> {
        let mut p = msi::Package::create(msi::PackageType::Installer, io::Cursor::new(Vec::new())).unwrap();
        let text = |n: &str| msi::Column::build(n).nullable().string(255);
        p.create_table("File", vec![msi::Column::build("File").primary_key().string(72), text("FileName")]).unwrap();
        p.create_table("Media", vec![msi::Column::build("DiskId").primary_key().int16(), text("Cabinet")]).unwrap();
        let key = |i: usize| format!("fil{i}");
        let rows = names.iter().enumerate().map(|(i, n)| vec![msi::Value::from(key(i)), msi::Value::from(format!("ab~{i}.dll|{n}"))]).collect();
        p.insert_rows(msi::Insert::into("File").rows(rows)).unwrap();
        p.insert_rows(msi::Insert::into("Media").row(vec![msi::Value::from(1), msi::Value::from("#files.cab")])).unwrap();
        let inner: Vec<_> = (0..names.len()).map(|i| (key(i), dll(machine))).collect();
        p.write_stream("files.cab").unwrap().write_all(&cab_of(&inner)).unwrap();
        let msi = p.into_inner().unwrap().into_inner();
        let mut exe = b"MZ a program that names MSCF itself, and so on, before what it carries".to_vec();
        exe.extend(cab_of(&[("other.msi".into(), vec![1; 9]), ("iTunes64.msi".into(), msi)]));
        exe
    }

    #[test]
    fn the_files_come_out_of_an_installer() {
        let dir = std::env::temp_dir().join(format!("synmux-apple-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let take = |n: &str, exe: &[u8]| {
            let at = dir.join(n);
            std::fs::create_dir_all(at.join("out")).unwrap();
            std::fs::write(at.join("setup.exe"), exe).unwrap();
            let (mut c, name) = cabinet(&at.join("setup.exe"), &|| Ok(())).unwrap()?;
            io::copy(&mut c.read_file(name).unwrap(), &mut File::create(at.join("x.msi")).unwrap()).unwrap();
            Some((unpack(&at.join("x.msi"), &at.join("out"), &|| Ok(())).unwrap(), std::fs::read_dir(at.join("out")).unwrap().count()))
        };
        let mut names = vec!["iTunes.dll"];
        names.extend(FILES);
        assert_eq!(take("good", &installer(&names, 0x8664)), Some((true, 8)));
        assert_eq!(std::fs::read(dir.join("good/out/objc.dll")).unwrap(), dll(0x8664));
        // one short, for 32 bits, and no installer at all
        assert_eq!(take("short", &installer(&names[..8], 0x8664)), Some((false, 7)));
        assert_eq!(take("x86", &installer(&names, 0x14c)), Some((false, 0)));
        assert_eq!(take("other", b"MZ MSCF"), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
