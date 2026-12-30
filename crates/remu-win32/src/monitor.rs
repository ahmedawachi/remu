//! Where a monitor is.

use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITORINFO};

use crate::dpi::PerMonitorAware;
use crate::Rect;

/// Where the monitor with this handle is on the virtual desktop now, or `None`
/// if there is no such monitor any more.
///
/// The handle is the low half of an `HMONITOR`, which is all of it that means
/// anything: Windows keeps handles to 32 bits so that 32-bit and 64-bit
/// processes can share them, and documents extending the sign as the way back.
pub fn monitor_rect(handle: u32) -> Option<Rect> {
    let monitor = HMONITOR(handle as i32 as isize as *mut core::ffi::c_void);
    let mut info = MONITORINFO {
        cbSize: u32::try_from(size_of::<MONITORINFO>()).ok()?,
        ..Default::default()
    };
    let _aware = PerMonitorAware::enter();
    // SAFETY: `info` is a live MONITORINFO whose cbSize says which one it is,
    // and a handle that names no monitor is an error, not undefined.
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return None;
    }
    let area = info.rcMonitor;
    Some(Rect {
        x: area.left,
        y: area.top,
        width: u32::try_from(area.right.checked_sub(area.left)?).ok()?,
        height: u32::try_from(area.bottom.checked_sub(area.top)?).ok()?,
    })
}
