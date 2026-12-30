//! What monitors are called.

use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_DEVICE_INFO_TYPE, DISPLAYCONFIG_MODE_INFO,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
    DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS, DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
    DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
    QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID};

/// How often to start over because a monitor came or went in between.
const TRIES: usize = 3;

/// A monitor in use, and what it is plugged into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Named {
    /// The device name of the output, like `\\.\DISPLAY1`: what `szDevice`
    /// says of the monitor's handle.
    pub output: String,
    /// The name the monitor gives itself, which is empty for many a laptop's
    /// own screen and for the screen of a virtual machine.
    pub monitor: String,
    /// It is part of the computer.
    pub built_in: bool,
}

/// Every monitor in use. An output that several show the same picture of is in
/// it once for each. Empty where Windows will not say, as it does not to a
/// program that is not on the console's desktop.
///
/// `windows_capture::monitor::Monitor::name` is no use for this: 1.4.4
/// compares the monitor's own device name with itself, and so gives every
/// monitor the name of the first.
pub fn monitor_names() -> Vec<Named> {
    let paths = active_paths().unwrap_or_default();
    paths.iter().filter_map(named).collect()
}

fn active_paths() -> Option<Vec<DISPLAYCONFIG_PATH_INFO>> {
    for _ in 0..TRIES {
        let (mut path_count, mut mode_count) = (0u32, 0u32);
        // SAFETY: both are live u32 for the whole call.
        let sized = unsafe {
            GetDisplayConfigBufferSizes(
                QDC_ONLY_ACTIVE_PATHS,
                &raw mut path_count,
                &raw mut mode_count,
            )
        };
        if sized != ERROR_SUCCESS {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        // SAFETY: each count is the length of the buffer passed with it, both
        // buffers outlive the call, and Windows writes no more than that many.
        let asked = unsafe {
            QueryDisplayConfig(
                QDC_ONLY_ACTIVE_PATHS,
                &raw mut path_count,
                paths.as_mut_ptr(),
                &raw mut mode_count,
                modes.as_mut_ptr(),
                None,
            )
        };
        match asked {
            ERROR_SUCCESS => {
                paths.truncate(path_count as usize);
                return Some(paths);
            }
            ERROR_INSUFFICIENT_BUFFER => {}
            _ => return None,
        }
    }
    None
}

fn named(path: &DISPLAYCONFIG_PATH_INFO) -> Option<Named> {
    let from = path.sourceInfo;
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
            from.adapterId,
            from.id,
        )?,
        ..Default::default()
    };
    // SAFETY: the header is the first field of a live struct of the kind and
    // size it says, and the pointer is to all of it.
    if unsafe { DisplayConfigGetDeviceInfo((&raw mut source).cast()) } != 0 {
        return None;
    }
    let to = path.targetInfo;
    let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
        header: header::<DISPLAYCONFIG_TARGET_DEVICE_NAME>(
            DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
            to.adapterId,
            to.id,
        )?,
        ..Default::default()
    };
    // SAFETY: as above.
    if unsafe { DisplayConfigGetDeviceInfo((&raw mut target).cast()) } != 0 {
        return None;
    }
    Some(Named {
        output: text(&source.viewGdiDeviceName),
        monitor: text(&target.monitorFriendlyDeviceName),
        built_in: [
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_INTERNAL,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_DISPLAYPORT_EMBEDDED,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_UDI_EMBEDDED,
            DISPLAYCONFIG_OUTPUT_TECHNOLOGY_LVDS,
        ]
        .contains(&target.outputTechnology),
    })
}

fn header<T>(
    kind: DISPLAYCONFIG_DEVICE_INFO_TYPE,
    adapter: LUID,
    id: u32,
) -> Option<DISPLAYCONFIG_DEVICE_INFO_HEADER> {
    Some(DISPLAYCONFIG_DEVICE_INFO_HEADER {
        r#type: kind,
        size: u32::try_from(size_of::<T>()).ok()?,
        adapterId: adapter,
        id,
    })
}

/// Up to the zero that ends it.
fn text(wide: &[u16]) -> String {
    let end = wide.iter().position(|c| *c == 0).unwrap_or(wide.len());
    String::from_utf16_lossy(&wide[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_ends_at_its_zero_or_with_its_buffer() {
        let wide: Vec<u16> = "DELL U2720Q\0left over".encode_utf16().collect();
        assert_eq!(text(&wide), "DELL U2720Q");
        assert_eq!(text(&wide[..4]), "DELL");
        assert_eq!(text(&[]), "");
    }

    #[test]
    #[ignore = "needs a desktop session with a monitor; run with --ignored"]
    fn every_monitor_in_use_is_named_by_its_output() {
        let names = monitor_names();
        assert!(!names.is_empty());
        for name in names {
            assert!(name.output.starts_with(r"\\.\DISPLAY"), "{name:?}");
        }
    }
}
