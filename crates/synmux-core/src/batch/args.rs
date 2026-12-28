// The command line of synmux-cli. Pure: nothing is looked up.
use std::ffi::{OsStr, OsString};

#[derive(Debug, Default, PartialEq)]
pub struct Args {
    pub profile: Option<String>,
    pub out: Option<OsString>,
    pub skip_existing: bool,
    pub dry_run: bool,
    pub profiles: bool,
    pub quiet: bool,
    pub watch: Option<OsString>,
    pub join: bool,
    pub paths: Vec<OsString>,
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Args),
    Help,
    Version,
}

/// `--name=value` -> (`--name`, `value`). The value may be any file name.
fn split(arg: &OsStr) -> (&OsStr, Option<&OsStr>) {
    let bytes = arg.as_encoded_bytes();
    match bytes.iter().position(|&b| b == b'=') {
        // SAFETY: cut right before and after an ASCII character, which the encoding allows
        Some(i) if bytes.starts_with(b"--") => unsafe {
            (OsStr::from_encoded_bytes_unchecked(&bytes[..i]), Some(OsStr::from_encoded_bytes_unchecked(&bytes[i + 1..])))
        },
        _ => (arg, None),
    }
}

/// The arguments after the program's name.
pub fn parse(args: impl IntoIterator<Item = OsString>) -> Result<Parsed, String> {
    let mut a = Args::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--" {
            a.paths.extend(args.by_ref());
            break;
        }
        if arg.len() < 2 || !arg.as_encoded_bytes().starts_with(b"-") {
            a.paths.push(arg);
            continue;
        }
        let (name, joined) = split(&arg);
        let name = match name.to_str() {
            Some("-p") => "--profile",
            Some("-o") => "--out",
            Some("-q") => "--quiet",
            Some("-h") => "--help",
            Some("-V") => "--version",
            Some(n) if n.starts_with("--") => n,
            _ => return Err(format!("unknown option {}", arg.to_string_lossy())),
        };
        let twice = || format!("{name} is given twice");
        if matches!(name, "--profile" | "--out" | "--watch") {
            let value = match joined {
                Some(v) => v.to_os_string(),
                // another option is not a value
                None => args
                    .next()
                    .filter(|v| v.len() < 2 || !v.as_encoded_bytes().starts_with(b"-"))
                    .ok_or_else(|| format!("{name} needs a value"))?,
            };
            let taken = if name == "--out" {
                a.out.replace(value).is_some()
            } else if name == "--watch" {
                a.watch.replace(value).is_some()
            } else {
                a.profile.replace(value.into_string().map_err(|_| "the profile's name is not valid text".to_string())?).is_some()
            };
            if taken {
                return Err(twice());
            }
            continue;
        }
        let flag = match name {
            "--skip-existing" => &mut a.skip_existing,
            "--dry-run" => &mut a.dry_run,
            "--profiles" => &mut a.profiles,
            "--join" => &mut a.join,
            "--quiet" => &mut a.quiet,
            "--help" if joined.is_none() => return Ok(Parsed::Help),
            "--version" if joined.is_none() => return Ok(Parsed::Version),
            _ => return Err(format!("unknown option {}", arg.to_string_lossy())),
        };
        if joined.is_some() {
            return Err(format!("{name} takes no value"));
        }
        if std::mem::replace(flag, true) {
            return Err(twice());
        }
    }
    if a.profiles && !a.paths.is_empty() {
        return Err("--profiles takes no files".into());
    }
    if a.join {
        let others = [(a.profiles, "--profiles"), (a.watch.is_some(), "--watch"), (a.profile.is_some(), "--profile"), (a.skip_existing, "--skip-existing"), (a.dry_run, "--dry-run")];
        if let Some((_, other)) = others.iter().find(|o| o.0) {
            return Err(format!("--join cannot be used with {other}"));
        }
        if a.paths.len() < 2 {
            return Err("--join needs at least 2 files".into());
        }
        let Some(out) = &a.out else { return Err("--join needs -o RESULT.mkv".into()) };
        if !std::path::Path::new(out).extension().is_some_and(|e| e.eq_ignore_ascii_case("mkv")) {
            return Err("with --join, -o is a file ending in .mkv".into());
        }
    } else if a.watch.is_some() {
        let wrong = if a.profiles {
            Some("--profiles and --watch cannot be used together")
        } else if a.dry_run {
            Some("--watch cannot be used with --dry-run")
        } else {
            (!a.paths.is_empty()).then_some("--watch takes no files or other folders")
        };
        if let Some(wrong) = wrong {
            return Err(wrong.into());
        }
    } else if !a.profiles && a.paths.is_empty() {
        return Err("give a file or a folder".into());
    }
    Ok(Parsed::Run(a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(args: &[&str]) -> Result<Parsed, String> {
        parse(args.iter().map(OsString::from))
    }

    fn run(args: &[&str]) -> Args {
        match p(args) {
            Ok(Parsed::Run(a)) => a,
            other => panic!("{args:?}: {other:?}"),
        }
    }

    #[test]
    fn every_option_in_both_forms() {
        let full = Args {
            profile: Some("My = one".into()),
            out: Some("D:\\a=b".into()),
            skip_existing: true,
            dry_run: true,
            quiet: true,
            profiles: false,
            watch: None,
            join: false,
            paths: vec!["a.mkv".into(), "-".into(), "b=c.mkv".into()],
        };
        assert_eq!(run(&["-p", "My = one", "a.mkv", "-o", "D:\\a=b", "--skip-existing", "--dry-run", "-q", "-", "b=c.mkv"]), full);
        assert_eq!(run(&["--profile=My = one", "--out=D:\\a=b", "--skip-existing", "--dry-run", "--quiet", "a.mkv", "-", "b=c.mkv"]), full);
        assert_eq!(run(&["--profile", "My = one", "--out", "D:\\a=b", "--skip-existing", "--dry-run", "-q", "a.mkv", "-", "b=c.mkv"]), full);
        assert_eq!(run(&["--out=", "a"]).out, Some("".into()));
        assert!(run(&["--profiles"]).profiles);
        for args in [&["--watch", "in", "-o", "out", "--skip-existing"][..], &["--watch=in", "--out=out", "--skip-existing"]] {
            let a = run(args);
            assert_eq!((a.watch, a.paths.len(), a.skip_existing), (Some("in".into()), 0, true));
        }
        for (args, is) in [(["-h"], Parsed::Help), (["--help"], Parsed::Help), (["-V"], Parsed::Version), (["--version"], Parsed::Version)] {
            assert_eq!(p(&args), Ok(is));
        }
    }

    #[test]
    fn after_two_dashes_all_are_paths() {
        assert_eq!(run(&["-q", "--", "--dry-run", "-o", "--"]).paths, ["--dry-run", "-o", "--"]);
    }

    #[test]
    fn a_join_takes_two_files_or_more_and_a_result() {
        let a = run(&["--join", "-o", "r.MKV", "b.mkv", "a.mkv", "-q"]);
        assert_eq!((a.join, a.out, a.paths), (true, Some("r.MKV".into()), vec!["b.mkv".into(), "a.mkv".into()]));
        for (args, says) in [
            (vec!["--join", "-o", "r.mkv", "a"], "--join needs at least 2 files"),
            (vec!["--join", "a", "b"], "--join needs -o RESULT.mkv"),
            (vec!["--join", "-o", "folder", "a", "b"], "with --join, -o is a file ending in .mkv"),
            (vec!["--join", "--watch", "in"], "--join cannot be used with --watch"),
            (vec!["--join", "-p", "x", "a", "b"], "--join cannot be used with --profile"),
            (vec!["--join", "--skip-existing", "a", "b"], "--join cannot be used with --skip-existing"),
            (vec!["--join", "--dry-run", "a", "b"], "--join cannot be used with --dry-run"),
        ] {
            assert_eq!(p(&args), Err(says.to_string()), "{args:?}");
        }
    }

    #[test]
    fn what_is_wrong_is_said() {
        for (args, says) in [
            (vec!["--nope", "a"], "unknown option --nope"),
            (vec!["-x", "a"], "unknown option -x"),
            (vec!["-pName", "a"], "unknown option -pName"),
            (vec!["-q", "--quiet", "a"], "--quiet is given twice"),
            (vec!["-o", "x", "--out=y", "a"], "--out is given twice"),
            (vec!["-p", "x", "-p", "x", "a"], "--profile is given twice"),
            (vec!["a", "-o"], "--out needs a value"),
            (vec!["--profile", "--dry-run", "a"], "--profile needs a value"),
            (vec!["--dry-run=yes", "a"], "--dry-run takes no value"),
            (vec!["--help=x"], "unknown option --help=x"),
            (vec!["--profiles", "a"], "--profiles takes no files"),
            (vec!["-q"], "give a file or a folder"),
            (vec![], "give a file or a folder"),
            (vec!["--watch"], "--watch needs a value"),
            (vec!["--watch", "a", "--watch=b"], "--watch is given twice"),
            (vec!["--watch", "a", "b"], "--watch takes no files or other folders"),
            (vec!["--watch", "a", "--", "b"], "--watch takes no files or other folders"),
            (vec!["--watch", "a", "--dry-run"], "--watch cannot be used with --dry-run"),
            (vec!["--watch", "a", "--profiles"], "--profiles and --watch cannot be used together"),
        ] {
            assert_eq!(p(&args), Err(says.to_string()), "{args:?}");
        }
    }
}
