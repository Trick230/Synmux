// Sleep and shut down. The real calls exist only in a normal build: drive builds and tests get a
// fake that writes a line to a file.
use super::ending::Then;

/// What can be chosen; empty where neither can be done.
#[cfg(all(windows, not(any(feature = "drive", test))))]
pub(super) fn choices() -> Vec<Then> {
    // false on a PC without the S1 to S3 sleep states
    let sleeps = unsafe { windows_sys::Win32::System::Power::IsPwrSuspendAllowed() };
    let mut c = vec![Then::Nothing];
    c.extend(sleeps.then_some(Then::Sleep));
    c.push(Then::ShutDown);
    c
}

/// Never forced: a program with unsaved work may stop a shutdown.
#[cfg(all(windows, not(any(feature = "drive", test))))]
pub(super) fn run(then: Then) -> Result<(), String> {
    use windows_sys::Win32::System::Power::SetSuspendState;
    use windows_sys::Win32::System::Shutdown::{ExitWindowsEx, EWX_POWEROFF, SHTDN_REASON_FLAG_PLANNED, SHTDN_REASON_MAJOR_APPLICATION};

    privilege()?;
    let done = match then {
        Then::Nothing => true,
        // sleep, not hibernate; returns after the PC wakes
        Then::Sleep => unsafe { SetSuspendState(false, false, false) },
        Then::ShutDown => unsafe { ExitWindowsEx(EWX_POWEROFF, SHTDN_REASON_MAJOR_APPLICATION | SHTDN_REASON_FLAG_PLANNED) != 0 },
    };
    if done {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error().to_string())
    }
}

/// Both need SeShutdownPrivilege, which a process holds but has off.
#[cfg(all(windows, not(any(feature = "drive", test))))]
fn privilege() -> Result<(), String> {
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID};
    use windows_sys::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, SE_SHUTDOWN_NAME, TOKEN_ADJUST_PRIVILEGES,
        TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    let failed = |code: u32| std::io::Error::from_raw_os_error(code as i32).to_string();
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token) == 0 {
            return Err(failed(GetLastError()));
        }
        let luid = LUID { LowPart: 0, HighPart: 0 };
        let mut asked = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
        let done = LookupPrivilegeValueW(std::ptr::null(), SE_SHUTDOWN_NAME, &mut asked.Privileges[0].Luid) != 0
            && AdjustTokenPrivileges(token, 0, &asked, 0, std::ptr::null_mut(), std::ptr::null_mut()) != 0;
        // success does not mean the privilege was given
        let code = GetLastError();
        CloseHandle(token);
        if !done || code == ERROR_NOT_ALL_ASSIGNED {
            return Err(failed(code));
        }
    }
    Ok(())
}

/// Shutting down is not offered: nothing would ask the other programs first.
#[cfg(all(target_os = "macos", not(any(feature = "drive", test))))]
pub(super) fn choices() -> Vec<Then> {
    vec![Then::Nothing, Then::Sleep]
}

#[cfg(all(target_os = "macos", not(any(feature = "drive", test))))]
pub(super) fn run(then: Then) -> Result<(), String> {
    match then {
        Then::Nothing => Ok(()),
        Then::Sleep => said("pmset", &["sleepnow"]).map(drop),
        Then::ShutDown => Err("not available on macOS".into()),
    }
}

#[cfg(any(feature = "drive", test))]
pub(super) fn choices() -> Vec<Then> {
    vec![Then::Nothing, Then::Sleep, Then::ShutDown]
}

/// The fake: a line in SYNMUX_DRIVE_DIR/power.txt.
#[cfg(any(feature = "drive", test))]
pub(super) fn run(then: Then) -> Result<(), String> {
    use std::io::Write;
    let Some(dir) = std::env::var_os("SYNMUX_DRIVE_DIR") else { return Ok(()) };
    let file = std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&dir).join("power.txt"));
    file.and_then(|mut f| writeln!(f, "{then:?}")).map_err(|e| e.to_string())
}

/// What asks the programs before the session ends.
#[cfg(all(target_os = "linux", not(any(feature = "drive", test))))]
#[derive(Clone, Copy)]
enum Session {
    Plasma,
    /// and those that come from it, such as Cinnamon and MATE
    Gnome,
    Xfce,
}

#[cfg(all(target_os = "linux", not(any(feature = "drive", test))))]
fn session() -> Option<Session> {
    let all = [("org.kde.ksmserver", Session::Plasma), ("org.xfce.SessionManager", Session::Xfce), ("org.gnome.SessionManager", Session::Gnome)];
    let there = |name: &str| {
        let bus = ["--user", "call", "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", "s", name];
        asked(1, &bus).is_ok_and(|a| a == "b true")
    };
    all.into_iter().find(|(name, _)| there(name)).map(|(_, s)| s)
}

/// What systemd's login service lets this user do without a password. Shutting down only where something can ask the
/// other programs. It waits for other processes: off the UI thread.
#[cfg(all(target_os = "linux", not(any(feature = "drive", test))))]
pub(super) fn choices() -> Vec<Then> {
    let can = |what: &str| {
        let login = ["--system", "call", "org.freedesktop.login1", "/org/freedesktop/login1", "org.freedesktop.login1.Manager", what];
        asked(1, &login).is_ok_and(|a| a == "s \"yes\"")
    };
    let mut c = vec![Then::Nothing];
    c.extend(can("CanSuspend").then_some(Then::Sleep));
    c.extend((session().is_some() && can("CanPowerOff")).then_some(Then::ShutDown));
    if c.len() == 1 {
        c.clear();
    }
    c
}

/// What a D-Bus call answers within the seconds, such as `b true`.
#[cfg(all(target_os = "linux", not(any(feature = "drive", test))))]
fn asked(seconds: u32, args: &[&str]) -> Result<String, String> {
    let limit = format!("--timeout={seconds}");
    said("busctl", &[&[limit.as_str()], args].concat())
}

/// What a program writes, or why it failed.
#[cfg(not(any(windows, feature = "drive", test)))]
fn said(program: &str, args: &[&str]) -> Result<String, String> {
    let mut c = synmux_core::tools::command(std::path::Path::new(program));
    let o = c.args(args).stdin(std::process::Stdio::null()).output().map_err(|e| format!("{program}: {e}"))?;
    if o.status.success() {
        return Ok(String::from_utf8_lossy(&o.stdout).trim().to_string());
    }
    let error = String::from_utf8_lossy(&o.stderr);
    Err(error.lines().map(str::trim).find(|l| !l.is_empty()).map_or_else(|| format!("{program} failed"), String::from))
}

/// Never forced: a program that tells the session of its unsaved work stops a shutdown, and so does no answer.
#[cfg(all(target_os = "linux", not(any(feature = "drive", test))))]
pub(super) fn run(then: Then) -> Result<(), String> {
    const LIMIT: u32 = 20;
    match then {
        Then::Nothing => Ok(()),
        Then::Sleep => said("systemctl", &["suspend", "--check-inhibitors=yes"]).map(drop),
        Then::ShutDown => match session() {
            // these two ask the programs themselves
            Some(Session::Plasma) => {
                asked(LIMIT, &["--user", "call", "org.kde.Shutdown", "/Shutdown", "org.kde.Shutdown", "logoutAndShutdown"]).map(drop)
            }
            Some(Session::Xfce) => {
                let manager = ["org.xfce.SessionManager", "/org/xfce/SessionManager", "org.xfce.Session.Manager"];
                asked(LIMIT, &[&["--user", "call"][..], &manager, &["Shutdown", "b", "true"]].concat()).map(drop)
            }
            // its own shutdown waits for a click: its list of who is not to be ended is read instead (1: the session's end)
            Some(Session::Gnome) => {
                let manager = ["org.gnome.SessionManager", "/org/gnome/SessionManager", "org.gnome.SessionManager"];
                match asked(LIMIT, &[&["--user", "call"][..], &manager, &["IsInhibited", "u", "1"]].concat())?.as_str() {
                    "b false" => said("systemctl", &["poweroff", "--check-inhibitors=yes"]).map(drop),
                    _ => Err("unsaved work is open".into()),
                }
            }
            None => Err("the desktop does not answer".into()),
        },
    }
}
