//! Moving the pointer anywhere on the desktop.

use std::io;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::dpi::PerMonitorAware;
use crate::Rect;

/// The rectangle that holds every monitor, or `None` if the system will not
/// say.
pub fn virtual_desk() -> Option<Rect> {
    let _aware = PerMonitorAware::enter();
    // SAFETY: four reads of system metrics, which take and return integers.
    let [x, y, width, height] = unsafe {
        [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ]
    };
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    (width > 0 && height > 0).then_some(Rect {
        x,
        y,
        width,
        height,
    })
}

/// Moves the pointer to `at`, in 65536ths of the virtual desktop, as a mouse
/// would: through the input queue. `extra` travels with the event and tells
/// whoever watches the queue whose it is.
///
/// `SetCursorPos` would be simpler and takes pixels, but it only sets where
/// the pointer is. No mouse event goes with it, so an application that reads
/// the mouse itself rather than waiting for `WM_MOUSEMOVE` — a game, a drawing
/// program, anything on raw input — never sees a drag move.
pub fn place_pointer(at: (i32, i32), extra: usize) -> io::Result<()> {
    let _aware = PerMonitorAware::enter();
    let input = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: at.0,
                dy: at.1,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                // Zero is "now". Anything else is taken at its word and can
                // send the screen saver's clock astray.
                time: 0,
                dwExtraInfo: extra,
            },
        },
    };
    let size = i32::try_from(size_of::<INPUT>()).unwrap_or_default();
    // SAFETY: one fully initialised INPUT, with its own size.
    let sent = unsafe { SendInput(&[input], size) };
    if sent == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
