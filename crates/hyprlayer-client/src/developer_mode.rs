#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    TurnedOn,
    Declined,
    Failed(String),
}

pub const REG_COMMAND: &str = "reg add HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock /v AllowDevelopmentWithoutDevLicense /t REG_DWORD /d 1 /f";

#[cfg(not(windows))]
pub fn turn_on() -> Outcome {
    Outcome::Failed("Developer Mode is only available on Windows.".into())
}

#[cfg(windows)]
fn system_reg_path() -> Option<Vec<u16>> {
    use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;

    let mut buf = vec![0u16; 260];
    loop {
        // SAFETY: `buf` is a valid writable buffer of `buf.len()` UTF-16 code units.
        let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if len == 0 {
            return None;
        }
        if len < buf.len() {
            buf.truncate(len);
            if buf.last().copied() != Some(b'\\' as u16) {
                buf.push(b'\\' as u16);
            }
            buf.extend("reg.exe".encode_utf16());
            buf.push(0);
            return Some(buf);
        }
        buf.resize(len + 1, 0);
    }
}

#[cfg(windows)]
pub fn turn_on() -> Outcome {
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_CANCELLED, GetLastError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

    const WAIT_MS: u32 = 30_000;
    const PARAMS: &str = "add HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\AppModelUnlock /v AllowDevelopmentWithoutDevLicense /t REG_DWORD /d 1 /f";

    let Some(file) = system_reg_path() else {
        return Outcome::Failed("Windows couldn't locate reg.exe.".into());
    };
    let verb = wide("runas");
    let params = wide(PARAMS);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        hwnd: null_mut(),
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: params.as_ptr(),
        lpDirectory: null_mut(),
        nShow: SW_HIDE,
        hInstApp: null_mut(),
        lpIDList: null_mut(),
        lpClass: null_mut(),
        hkeyClass: null_mut(),
        dwHotKey: 0,
        Anonymous: unsafe { std::mem::zeroed() },
        hProcess: null_mut(),
    };

    // SAFETY: all wide strings are NUL-terminated and live until after `ShellExecuteExW` returns.
    let started = unsafe { ShellExecuteExW(&raw mut info) };
    if started == 0 {
        // SAFETY: `GetLastError` reads the calling thread's last-error value.
        let code = unsafe { GetLastError() };
        return if code == ERROR_CANCELLED {
            Outcome::Declined
        } else {
            Outcome::Failed(format!(
                "Windows couldn't start the elevation prompt (error {code})."
            ))
        };
    }

    if info.hProcess.is_null() {
        return Outcome::TurnedOn;
    }

    // SAFETY: `info.hProcess` is a valid handle returned by `ShellExecuteExW` and closed below.
    let waited = unsafe { WaitForSingleObject(info.hProcess, WAIT_MS) };
    let mut exit_code = 1u32;
    let got_exit = if waited == WAIT_OBJECT_0 {
        // SAFETY: `info.hProcess` is still open and `exit_code` is a valid out pointer.
        unsafe { GetExitCodeProcess(info.hProcess, &raw mut exit_code) != 0 }
    } else {
        false
    };
    // SAFETY: closing the handle once after waiting on it.
    unsafe { CloseHandle(info.hProcess) };

    if got_exit && exit_code == 0 {
        Outcome::TurnedOn
    } else {
        Outcome::Failed("Windows didn't turn on Developer Mode.".into())
    }
}

#[cfg(windows)]
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
