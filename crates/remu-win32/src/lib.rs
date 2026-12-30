//! The few Win32 calls Remu needs that no safe crate offers.
//!
//! Everything unsafe that Remu does on Windows is in here, so that the crates
//! deciding *what* to do — `remu-capture` and `remu-input` — can go on
//! forbidding unsafe code. Nothing here makes a decision: it reports what the
//! system says and does what it is told, and the rules live, tested, in those
//! two. On every other system the crate is empty.
//!
//! Coordinates are physical pixels of the virtual desktop, whatever the DPI
//! awareness of the process: each call puts its own thread in per-monitor
//! awareness first. A thread that is not aware is handed numbers scaled to
//! suit it, and those are wrong by the scale of whichever monitor they are on.

#![cfg(target_os = "windows")]
#![warn(missing_debug_implementations)]

mod dpi;
mod foreground;
mod monitor;
mod names;
mod pointer;
mod watch;

pub use foreground::{in_front, own_level, InFront};
pub use monitor::monitor_rect;
pub use names::{monitor_names, Named};
pub use pointer::{place_pointer, virtual_desk};
pub use watch::{Key, Mouse, MouseKind, Seen, Watch};

/// A rectangle on the virtual desktop, in physical pixels. The primary
/// monitor's top left corner is the origin, so a monitor to its left or above
/// it has a negative one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}
