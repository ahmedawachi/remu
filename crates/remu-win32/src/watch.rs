//! Seeing the mouse and the keyboard being used.
//!
//! The mouse is seen through a low-level hook, because that is the one place
//! Windows documents a mark on an event another program made up
//! (`LLMHF_INJECTED`). Raw input has no such mark for the mouse: it leaves the
//! device out, and it leaves it out for a laptop's precision touchpad too.
//!
//! The keyboard is seen through raw input and deliberately not through the
//! matching hook. A `WH_KEYBOARD_LL` hook is how a keylogger is written, so
//! virus scanners hold one against a program; it would also put this thread in
//! the way of every key typed. Raw input only passes a copy along, keyboards
//! always name their device in it, and what is read here is that a key moved
//! and whose it was. Which key is never looked at.
//!
//! Both live on a thread of their own, which does nothing else: Windows calls
//! the hook on the thread that set it and holds the pointer still until it
//! returns.

use std::cell::RefCell;
use std::io;
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::Input::{
    GetRawInputData, RegisterRawInputDevices, HRAWINPUT, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RIDEV_INPUTSINK, RIDEV_REMOVE, RID_INPUT, RIM_TYPEKEYBOARD,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW,
    PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HC_ACTION, HHOOK, HWND_MESSAGE,
    LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED, MSG, MSLLHOOKSTRUCT, WH_MOUSE_LL, WINDOW_EX_STYLE,
    WINDOW_STYLE, WM_INPUT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use crate::dpi::PerMonitorAware;

/// What the mouse did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseKind {
    Move,
    Down,
    Up,
    Wheel,
}

/// One mouse event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mouse {
    pub kind: MouseKind,
    /// Where the pointer goes with it, which can be past the edge of the
    /// desktop: the system clips it afterwards.
    pub x: i32,
    pub y: i32,
    /// A program made it, and not a device.
    pub injected: bool,
    /// What the program that made it put on it.
    pub extra: usize,
}

/// One key going down or up. Not which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    /// It names the keyboard it came from. One a program made has none.
    pub from_device: bool,
    /// What the program that made it put on it.
    pub extra: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seen {
    Mouse(Mouse),
    Key(Key),
}

type Callback = Box<dyn FnMut(Seen) + Send>;

thread_local! {
    /// The hook is a bare function, so this is how it finds its callback.
    /// Only the watching thread ever fills it.
    static CALLBACK: RefCell<Option<Callback>> = const { RefCell::new(None) };
}

fn tell(seen: Seen) {
    // Never a panic: this runs inside a call from the system, which a panic
    // would end the process in.
    let _ = CALLBACK.try_with(|callback| {
        if let Ok(mut callback) = callback.try_borrow_mut() {
            if let Some(callback) = callback.as_mut() {
                callback(seen);
            }
        }
    });
}

/// Watching, until dropped.
#[derive(Debug)]
pub struct Watch {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Watch {
    /// Starts watching. `on_seen` is called on the watching thread with every
    /// event there is, and has to be quick: the pointer waits for it.
    pub fn start(on_seen: Callback) -> io::Result<Self> {
        let (ready, started) = mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("remu-watch".into())
            .spawn(move || watch(on_seen, &ready))?;
        match started.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => Err(io::Error::other("the watching thread ended at once")),
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: a message with no pointers in it, to a thread that made its
        // queue before it reported its id.
        let posted =
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok();
        if let Some(thread) = self.thread.take() {
            // Joined only if it was told to stop, or is stopping already.
            if posted || thread.is_finished() {
                let _ = thread.join();
            }
        }
    }
}

fn watch(on_seen: Callback, ready: &mpsc::SyncSender<io::Result<u32>>) {
    // The positions the hook reports are in the awareness of this thread.
    let _aware = PerMonitorAware::enter();
    CALLBACK.with(|callback| *callback.borrow_mut() = Some(on_seen));
    match Sources::open() {
        Ok(sources) => {
            // SAFETY: the pseudo handle of this very thread. The person's own
            // pointer waits on it, while the encoder may have every core busy.
            let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
            // SAFETY: returns this thread's id and touches nothing.
            let id = unsafe { GetCurrentThreadId() };
            if ready.send(Ok(id)).is_ok() {
                pump();
            }
            drop(sources);
        }
        Err(error) => {
            let _ = ready.send(Err(error.into()));
        }
    }
    CALLBACK.with(|callback| callback.borrow_mut().take());
}

/// Handles messages until told to quit. The hook is called from inside
/// `GetMessageW`; keys arrive as messages.
fn pump() {
    let mut message = MSG::default();
    // SAFETY: `message` is a live MSG. Zero is WM_QUIT and minus one an error,
    // and both end the loop.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        if message.message == WM_INPUT {
            if let Some(key) = key_in(message.lParam) {
                tell(Seen::Key(key));
            }
        }
        // SAFETY: the message just received. The window's own procedure ends
        // in DefWindowProc, which is what frees the raw input.
        unsafe { DispatchMessageW(&message) };
    }
}

/// Reads whose key a `WM_INPUT` reports, and nothing about which key it was.
fn key_in(lparam: LPARAM) -> Option<Key> {
    let mut input = RAWINPUT::default();
    let mut size = u32::try_from(size_of::<RAWINPUT>()).ok()?;
    let header = u32::try_from(size_of::<RAWINPUTHEADER>()).ok()?;
    // SAFETY: `input` is `size` bytes, aligned as the type asks, and the
    // handle is the one this WM_INPUT carries. A record too large to fit is
    // refused, which is the error below.
    let read = unsafe {
        GetRawInputData(
            HRAWINPUT(lparam.0 as *mut core::ffi::c_void),
            RID_INPUT,
            Some((&raw mut input).cast()),
            &mut size,
            header,
        )
    };
    if read == u32::MAX || read < header || input.header.dwType != RIM_TYPEKEYBOARD.0 {
        return None;
    }
    Some(Key {
        from_device: !input.header.hDevice.0.is_null(),
        // SAFETY: the header says this record is a keyboard's, and all of the
        // union was zeroed first, so it holds one either way.
        extra: unsafe { input.data.keyboard.ExtraInformation },
    })
}

/// The hook and the raw input registration, undone when dropped.
struct Sources {
    hook: HHOOK,
    window: Option<HWND>,
    keyboards: bool,
}

impl Sources {
    fn open() -> windows::core::Result<Self> {
        // SAFETY: no name asks for this program's own module, which outlives
        // every hook in it.
        let module = unsafe { GetModuleHandleW(None) }?;
        // SAFETY: `mouse_event` is a hook procedure and stays in memory; it is
        // called on this thread, from the message loop.
        let hook =
            unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_event), Some(module.into()), 0) }?;
        let mut sources = Self {
            hook,
            window: None,
            keyboards: false,
        };
        // A window of a class the system has already, that is never shown and
        // has no place on screen. It is only somewhere for keys to be sent.
        //
        // SAFETY: constant strings and no parent, menu or parameter to get
        // wrong; the window belongs to this thread, which destroys it.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("remu-watch"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(module.into()),
                None,
            )
        }?;
        sources.window = Some(window);
        // The sink flag is what brings keys typed into other programs.
        register_keyboards(RIDEV_INPUTSINK, window)?;
        sources.keyboards = true;
        Ok(sources)
    }
}

impl Drop for Sources {
    fn drop(&mut self) {
        if self.keyboards {
            // Removing asks for no window. A process has one registration per
            // kind of device, so this one took the window toolkit's place and
            // leaves nothing in it; the toolkit only made it for device events
            // that this application does not listen to.
            let _ = register_keyboards(RIDEV_REMOVE, HWND::default());
        }
        if let Some(window) = self.window {
            // SAFETY: made by this thread, which is the one dropping it.
            let _ = unsafe { DestroyWindow(window) };
        }
        // SAFETY: the hook this value set, unset once.
        let _ = unsafe { UnhookWindowsHookEx(self.hook) };
    }
}

fn register_keyboards(
    flags: windows::Win32::UI::Input::RAWINPUTDEVICE_FLAGS,
    window: HWND,
) -> windows::core::Result<()> {
    // Generic desktop, keyboard: the HID usage of every keyboard there is.
    let keyboards = RAWINPUTDEVICE {
        usUsagePage: 1,
        usUsage: 6,
        dwFlags: flags,
        hwndTarget: window,
    };
    let size = size_of::<RAWINPUTDEVICE>() as u32;
    // SAFETY: one initialised record, with its own size.
    unsafe { RegisterRawInputDevices(&[keyboards], size) }
}

/// The hook. It looks, and always passes the event on.
unsafe extern "system" fn mouse_event(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let kind = match wparam.0 as u32 {
            WM_MOUSEMOVE => Some(MouseKind::Move),
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN => {
                Some(MouseKind::Down)
            }
            WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_XBUTTONUP => Some(MouseKind::Up),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => Some(MouseKind::Wheel),
            _ => None,
        };
        if let Some(kind) = kind {
            // SAFETY: with HC_ACTION, a WH_MOUSE_LL hook is given a pointer to
            // an MSLLHOOKSTRUCT that is good until the hook returns.
            let event = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            tell(Seen::Mouse(Mouse {
                kind,
                x: event.pt.x,
                y: event.pt.y,
                injected: event.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0,
                extra: event.dwExtraInfo,
            }));
        }
    }
    // SAFETY: hands on exactly what it was given, as a hook must.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
