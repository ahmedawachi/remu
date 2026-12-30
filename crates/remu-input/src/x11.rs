//! What an X11 desktop says about its monitors.

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;

use crate::ScreenGeometry;

/// Whether this is a Wayland session, where the X server there is belongs to
/// the compatibility layer: it knows only what X11 programs do.
pub(crate) fn on_wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some_and(|name| !name.is_empty())
        || std::env::var_os("XDG_SESSION_TYPE").is_some_and(|kind| kind == "wayland")
}

/// Every monitor in use, the primary first. `None` without an X server that
/// answers, or with nothing plugged in.
pub(crate) fn monitors() -> Option<Vec<ScreenGeometry>> {
    if on_wayland() {
        return None;
    }
    match ask() {
        Ok(monitors) => (!monitors.is_empty()).then_some(monitors),
        Err(error) => {
            tracing::debug!(%error, "the X server did not list its monitors");
            None
        }
    }
}

fn ask() -> Result<Vec<ScreenGeometry>, Box<dyn std::error::Error>> {
    let (connection, screen) = x11rb::connect(None)?;
    let root = connection
        .setup()
        .roots
        .get(screen)
        .ok_or("the X server has no such screen")?
        .root;
    // Asking for the monitors is RandR 1.5; a server from before it refuses
    // the request, which is an error here like any other.
    connection.randr_query_version(1, 5)?.reply()?;
    let mut monitors = connection.randr_get_monitors(root, true)?.reply()?.monitors;
    monitors.sort_by_key(|monitor| !monitor.primary);
    Ok(monitors
        .iter()
        .filter(|monitor| monitor.width > 0 && monitor.height > 0)
        .map(|monitor| ScreenGeometry {
            width: u32::from(monitor.width),
            height: u32::from(monitor.height),
            origin_x: i32::from(monitor.x),
            origin_y: i32::from(monitor.y),
        })
        .collect())
}
