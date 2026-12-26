// Sleep and shut down. The real calls exist only in a normal Windows build: drive builds and tests get a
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

#[cfg(any(feature = "drive", test))]
pub(super) fn choices() -> Vec<Then> {
    if cfg!(windows) {
        vec![Then::Nothing, Then::Sleep, Then::ShutDown]
    } else {
        vec![]
    }
}

/// The fake: a line in SYNMUX_DRIVE_DIR/power.txt.
#[cfg(any(feature = "drive", test))]
pub(super) fn run(then: Then) -> Result<(), String> {
    use std::io::Write;
    let Some(dir) = std::env::var_os("SYNMUX_DRIVE_DIR") else { return Ok(()) };
    let file = std::fs::OpenOptions::new().create(true).append(true).open(std::path::Path::new(&dir).join("power.txt"));
    file.and_then(|mut f| writeln!(f, "{then:?}")).map_err(|e| e.to_string())
}

#[cfg(not(any(windows, feature = "drive", test)))]
pub(super) fn choices() -> Vec<Then> {
    vec![]
}

#[cfg(not(any(windows, feature = "drive", test)))]
pub(super) fn run(_: Then) -> Result<(), String> {
    Err("not supported on this system".into())
}
