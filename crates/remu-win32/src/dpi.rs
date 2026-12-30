//! Seeing the desktop in physical pixels, for the length of one call.

use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

/// Puts the calling thread in per-monitor awareness until dropped.
#[derive(Debug)]
pub(crate) struct PerMonitorAware(DPI_AWARENESS_CONTEXT);

impl PerMonitorAware {
    pub(crate) fn enter() -> Self {
        // SAFETY: takes a constant the system defines and changes nothing but
        // the calling thread's own mode.
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for PerMonitorAware {
    fn drop(&mut self) {
        // Null is how the call reports failure: nothing was changed then.
        if !self.0 .0.is_null() {
            // SAFETY: the value is the one the system returned for this
            // thread, which is the only thread this value can be dropped on:
            // a raw pointer inside makes it neither Send nor Sync.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}
