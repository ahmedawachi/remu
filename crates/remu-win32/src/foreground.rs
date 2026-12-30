//! Whose window is in front, and with what rights its program runs.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::core::Owned;
use windows::Win32::Foundation::{E_ACCESSDENIED, HANDLE};
use windows::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TokenIntegrityLevel,
    TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// What could be found out about the program whose window is in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InFront {
    /// Its integrity level. 0x2000 is an ordinary program, 0x3000 one that
    /// runs as administrator, 0x4000 a system service.
    Level(u32),
    /// Windows would not even let it be looked at, which it only refuses for
    /// one with more rights.
    Refused,
    /// Nobody is in front, or it is gone again.
    Nobody,
}

/// The integrity level this program runs at, if Windows says.
pub fn own_level() -> Option<u32> {
    // It cannot change while the program runs.
    static OURS: OnceLock<Option<u32>> = OnceLock::new();
    *OURS.get_or_init(|| {
        // SAFETY: takes nothing, and returns a constant that stands for this
        // process and needs no closing.
        let this = unsafe { GetCurrentProcess() };
        level(this).ok().flatten()
    })
}

/// Asks about the window in front now.
pub fn in_front() -> InFront {
    // SAFETY: takes nothing; no window in front is a null handle, which
    // the next call answers with 0.
    let window = unsafe { GetForegroundWindow() };
    let mut process = 0u32;
    // SAFETY: `process` is a live u32 for the whole call, and a window
    // that has closed since is an error, not undefined.
    let thread = unsafe { GetWindowThreadProcessId(window, Some(&raw mut process)) };
    if thread == 0 || process == 0 {
        return InFront::Nobody;
    }
    // SAFETY: plain values; on success the handle is ours to close, which
    // `Owned` does.
    let opened = unsafe {
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process)
            .map(|handle| Owned::new(handle))
    };
    match opened.and_then(|process| level(*process)) {
        Ok(Some(level)) => InFront::Level(level),
        Err(err) if err.code() == E_ACCESSDENIED => InFront::Refused,
        Ok(None) | Err(_) => InFront::Nobody,
    }
}

/// The integrity level a process runs at. `process` has to be open for
/// querying, or stand for this one.
fn level(process: HANDLE) -> windows::core::Result<Option<u32>> {
    let mut token = HANDLE::default();
    // SAFETY: `token` is a live HANDLE for the whole call.
    unsafe { OpenProcessToken(process, TOKEN_QUERY, &raw mut token)? };
    // SAFETY: the call above succeeded, so the handle is open and nobody
    // else closes it.
    let token = unsafe { Owned::new(token) };

    // The label is a pointer and a word, and the SID it points to follows
    // it in the same buffer. u64s, for the pointer's alignment; an
    // integrity SID takes 12 bytes of the 112 left.
    let mut buffer = [0u64; 16];
    let mut used = 0u32;
    // SAFETY: the buffer is writable for the length given, and that length
    // is its own.
    unsafe {
        GetTokenInformation(
            *token,
            TokenIntegrityLevel,
            Some(buffer.as_mut_ptr().cast::<c_void>()),
            size_of_val(&buffer) as u32,
            &raw mut used,
        )?;
    }
    // SAFETY: the call filled the buffer with a TOKEN_MANDATORY_LABEL,
    // which fits and is no more strictly aligned than u64.
    let label = unsafe { buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>().read() };
    let sid = label.Label.Sid;
    // SAFETY: `sid` points into `buffer`, which is still alive, at a valid
    // SID the system wrote. The last of its parts is asked for by an index
    // below their count, so both pointers returned are inside it.
    let level = unsafe {
        let parts = GetSidSubAuthorityCount(sid).read();
        parts
            .checked_sub(1)
            .map(|last| GetSidSubAuthority(sid, u32::from(last)).read())
    };
    Ok(level)
}
