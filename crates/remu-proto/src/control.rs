//! Messages carried on the peer-to-peer control channel.
//!
//! Remu opens two data channels rather than one:
//!
//! - [`CONTROL_CHANNEL`] — small, latency-critical JSON: input, chat, clipboard.
//! - [`BULK_CHANNEL`] — file bytes, framed binary (see [`crate::bulk`]).
//!
//! Both are reliable and ordered, but they are *separate SCTP streams*, and
//! that separation is the point. The Electron original multiplexed files and
//! input onto one channel, so sending a large file head-of-line blocked every
//! mouse move behind it and the remote cursor visibly froze. Splitting them
//! means a file transfer can saturate the link without the session feeling dead.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::clipboard::{ClipboardOffer, ClipboardRefusal};
use crate::input::InputEvent;
use crate::name::BIDI_CONTROLS;

/// Label of the ordered, reliable channel carrying [`ControlMessage`] as JSON.
pub const CONTROL_CHANNEL: &str = "remu.ctrl";
/// Label of the ordered, reliable channel carrying framed file chunks.
pub const BULK_CHANNEL: &str = "remu.bulk";

/// Largest control message, serialized, that the channel will carry.
///
/// The SCTP association's default message cap: webrtc-rs negotiates 64 KiB
/// unless both ends raise it, and a message over the negotiated size fails at
/// the transport rather than arriving short. It is the serialized JSON that
/// counts, not the payload inside it — escaping inflates text, a control
/// character to six bytes — so a check against the raw text passes messages
/// the channel then refuses.
pub const MAX_CONTROL_MESSAGE_BYTES: usize = 64 * 1024;

/// A display the host can share.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayInfo {
    /// Opaque, host-assigned. Only the host interprets it.
    pub id: String,
    pub name: String,
    /// The size frames of this display are streamed at, which may be smaller
    /// than the display itself when the host scales it down to fit the
    /// encoder. `0` when the host cannot know until it starts capturing.
    pub width: u32,
    pub height: u32,
    /// True for the host's primary display.
    #[serde(default)]
    pub primary: bool,
    /// Whether the host can place input on this display while it is shared.
    /// Where it cannot, the display can be watched but not controlled. Hosts
    /// that predate the field only ever injected onto their primary display
    /// and never offered another, so an absent field means yes.
    #[serde(default = "yes")]
    pub accepts_input: bool,
    /// Why not, when it does not accept input. A host from before the field
    /// says nothing, and so does one that does accept it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_block: Option<WatchOnly>,
    /// Where it is on the host's desktop, so a picker can lay the displays out
    /// the way they stand. Absent when the host does not know, and from every
    /// host that predates the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<DisplayBounds>,
}

/// Why a display can be watched and not controlled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WatchOnly {
    /// The host's system does not say where on its desktop the display is, so
    /// there is nowhere to put a click meant for it.
    PlaceUnknown,
    /// More than one of the host's screens could be the one shown, and its
    /// system does not say which it is.
    TwoAlike,
    /// What is shown is a window, or part of a screen, and not a whole one.
    NotAScreen,
    /// A reason from a newer host that this build does not know.
    #[serde(other)]
    Other,
}

/// A display's rectangle on the host's desktop, in the desktop's own units.
/// Only how the displays of one list relate to each other means anything: the
/// units are not the pixels a display is streamed at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayBounds {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

fn yes() -> bool {
    true
}

/// What the host is willing to let the controller do.
///
/// Sent by the host as soon as the channel opens and again whenever the user
/// changes a toggle, so the controller can grey out what will not work instead
/// of silently dropping the controller's input on the floor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostPermissions {
    pub input: bool,
    pub files: bool,
    pub clipboard: bool,
    /// Whether the controller may move the session to another of the host's
    /// displays. Absent from hosts that predate it, which ignored the request.
    #[serde(default = "yes")]
    pub display_switch: bool,
    /// Whether the controller hears what this computer plays. Absent from
    /// hosts that predate it, which had no sound to send.
    #[serde(default)]
    pub sound: bool,
}

impl Default for HostPermissions {
    fn default() -> Self {
        Self {
            input: true,
            files: true,
            clipboard: true,
            display_switch: true,
            sound: true,
        }
    }
}

/// Whether the host's sound is on its way to the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SoundState {
    /// Captured and sent. A host with nothing playing sends nothing, and is
    /// still on.
    On,
    /// The host's user switched it off.
    Off,
    /// Allowed, but the host cannot capture it now. It keeps trying, and says
    /// [`On`](Self::On) when that works.
    Failed,
    /// A state from a newer host that this build does not know.
    #[serde(other)]
    Other,
}

/// Why a host that shares its sound is not sending any.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "kebab-case")]
pub enum SoundError {
    #[error("the system has not allowed Remu to capture sound")]
    PermissionDenied,
    /// Linux without PulseAudio or PipeWire's stand-in for it.
    #[error("no sound server is running")]
    NoSoundServer,
    #[error("there is no sound output device")]
    NoDevice,
    #[error("the sound device uses a format Remu cannot read")]
    UnsupportedFormat,
    #[error("capturing the sound failed")]
    CaptureFailed,
    /// A reason from a newer host that this build does not know.
    #[error("the sound could not be shared")]
    #[serde(other)]
    Other,
}

/// Why the host did not switch to the display the controller asked for. The
/// display it was showing before is still the one shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "kebab-case")]
pub enum DisplaySwitchError {
    /// The host does not let the controller choose its display.
    #[error("the host does not let you choose its display")]
    NotPermitted,
    /// Not a display the host announced, or not one it has any more.
    #[error("that display is not available on the host")]
    NoSuchDisplay,
    /// A switch is already under way, or the last one was a moment ago.
    #[error("the host is still switching displays")]
    Busy,
    /// Too large to stream, and the host cannot scale it down.
    #[error("that display is too large for the host to stream")]
    TooLarge,
    /// The host tried and could not start sharing it.
    #[error("the host could not start sharing that display")]
    CaptureFailed,
    /// A reason from a newer host that this build does not know.
    #[error("the host could not switch displays")]
    #[serde(other)]
    Other,
}

/// The operating system a desk runs, as far as the other one needs to know it:
/// which shortcuts mean something there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DeskOs {
    Macos,
    Windows,
    Linux,
    /// A system this build has no name for, or a name from a newer build.
    #[serde(other)]
    Other,
}

impl DeskOs {
    /// The system this build runs on.
    pub fn current() -> Self {
        match std::env::consts::OS {
            "macos" => DeskOs::Macos,
            "windows" => DeskOs::Windows,
            "linux" => DeskOs::Linux,
            _ => DeskOs::Other,
        }
    }
}

/// What the person at the host is using.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputDevice {
    Mouse,
    Keyboard,
    /// Something a newer host tells apart and this build does not.
    #[serde(other)]
    Other,
}

/// Why nothing the controller presses or clicks has any effect on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum InputBlock {
    /// The host's system has not allowed Remu to use the keyboard and mouse:
    /// Accessibility on a Mac.
    NotAllowed,
    /// The window in front there runs with more rights than Remu, and Windows
    /// lets nothing Remu sends reach it.
    Elevated,
    /// The host's system gave no way in at all.
    Unavailable,
    /// A reason from a newer host that this build does not know.
    #[serde(other)]
    Other,
}

/// Periodic link telemetry, host to controller, for the session status line.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    pub fps: f32,
    pub bitrate_kbps: u32,
    pub rtt_ms: u32,
    /// Encoded frames the host dropped because the link could not take them.
    #[serde(default)]
    pub dropped_frames: u32,
}

/// Why a file transfer was refused or aborted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransferError {
    /// The receiving side has file transfer switched off.
    NotPermitted,
    /// The receiver declined this file: its user said no, or it already holds
    /// as many open offers as it will take (see PROTOCOL.md §6).
    Declined,
    /// The file exceeds the receiver's size limit.
    TooLarge,
    /// The receiver could not create or write the destination file.
    WriteFailed,
    /// Bytes received did not match the sender's digest.
    ChecksumMismatch,
    /// The bytes did not match their announcement in some other way: more or
    /// fewer than the declared size, or chunks out of sequence. Distinct from
    /// [`ChecksumMismatch`](Self::ChecksumMismatch), which means the right
    /// amount arrived and was wrong.
    ///
    /// Added without a protocol version bump: every build before it ignored
    /// file messages altogether, so no deployed peer can meet a value it does
    /// not know.
    Malformed,
    /// Either side abandoned the transfer.
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum ControlMessage {
    /// Controller to host. Ignored by a host with input disabled.
    Input {
        event: InputEvent,
    },
    #[serde(rename_all = "camelCase")]
    Chat {
        text: String,
        at: u64,
    },
    /// Clipboard text, either direction.
    Clipboard {
        text: String,
    },
    /// Host to controller: where the host's real cursor is, normalized, so the
    /// controller can draw it even when the captured frames omit the cursor.
    CursorPos {
        x: f32,
        y: f32,
    },
    /// Host to controller: the displays it has, and `active`, the one whose
    /// frames are on the video track now. Sent when the channels open, after
    /// every completed switch — for which it is the acknowledgement — when
    /// the shared display goes away and the host falls back to another, and
    /// when the shared display changes size.
    #[serde(rename_all = "camelCase")]
    DisplayList {
        displays: Vec<DisplayInfo>,
        active: String,
    },
    /// Controller to host: share a different display. `source_id` is an `id`
    /// from the last `DisplayList`.
    #[serde(rename_all = "camelCase")]
    SwitchDisplay {
        source_id: String,
    },
    /// Host to controller: the switch to `source_id` did not happen. The
    /// display in the last `DisplayList` is still the one shared.
    #[serde(rename_all = "camelCase")]
    DisplaySwitchFailed {
        source_id: String,
        reason: DisplaySwitchError,
    },
    /// Controller to host: make the next picture on the video track a
    /// keyframe, because the controller has none it can decode from. Sent
    /// until the first picture decodes, since the host's opening keyframe can
    /// be written before the media path is keyed and never leave the host, and
    /// after loss. A host answers within a frame or two, on a still screen by
    /// encoding its last picture again, and at most twice a second however
    /// often it is asked. Hosts that predate it drop it as an unknown kind.
    RequestKeyframe,
    /// Either direction, once, as soon as the channels open: what this desk
    /// is. A desk that never sends it predates it, and predates
    /// [`Goodbye`](Self::Goodbye) and [`LockScreen`](Self::LockScreen) too.
    #[serde(rename_all = "camelCase")]
    DeskInfo {
        os: DeskOs,
        /// Host only: this session began without anyone there being asked, so
        /// it can begin again the same way. A controller sends false.
        #[serde(default)]
        unattended: bool,
        /// This desk understands [`ClipboardOffer`](Self::ClipboardOffer) and
        /// the messages that follow it: pictures, long text and files. Absent
        /// from a desk that predates them, which shares short text only.
        #[serde(default)]
        clipboard_offers: bool,
        /// What the desk calls itself, for the other screen. A claim, to be
        /// put through [`claimed_name`](crate::name::claimed_name) before it
        /// is shown. Absent from a desk that has no name, or predates saying
        /// it. Sent again if the name changes while the session is up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// Controller to host: lock the host's screen. Its own message because the
    /// shortcut that does it cannot be injected on Windows. Ignored by a host
    /// with input disabled.
    LockScreen,
    /// Host to controller: the lock asked for did not happen.
    LockScreenFailed,
    /// Host to controller: the person at the host is using its mouse or
    /// keyboard, `by` which, so the controller's input is being dropped until
    /// they stop. Without `by` they have stopped, and it counts again.
    ///
    /// Only so that the controller can say so: the host enforces it either
    /// way, and a controller that predates it drops it as an unknown kind.
    InputHeld {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<InputDevice>,
    },
    /// Either direction: the user on this side ended the session. What tells
    /// a deliberate end from a desk that dropped off the network, for which
    /// the relay sends the same `bye`.
    Goodbye,
    /// Host to controller, whenever the host's toggles change.
    Permissions(HostPermissions),
    /// Host to controller: what became of the host's sound. `Permissions` says
    /// what the host is willing to do; this says whether it is happening. Sent
    /// once capturing has started or failed, and whenever that changes, and
    /// only in a session whose offer had a place for sound. Controllers that
    /// predate it drop it as an unknown kind, and never offered one.
    Sound {
        state: SoundState,
        /// Only with [`SoundState::Failed`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<SoundError>,
    },
    Stats(SessionStats),
    /// Announces an incoming file. The receiver answers `FileAccept` or `FileRefuse`.
    #[serde(rename_all = "camelCase")]
    FileMeta {
        transfer_id: Uuid,
        name: String,
        size: u64,
        mime: String,
    },
    #[serde(rename_all = "camelCase")]
    FileAccept {
        transfer_id: Uuid,
    },
    #[serde(rename_all = "camelCase")]
    FileRefuse {
        transfer_id: Uuid,
        reason: TransferError,
    },
    /// Sent after the final chunk. The digest lets the receiver prove the file
    /// arrived whole rather than trusting the byte count.
    #[serde(rename_all = "camelCase")]
    FileEnd {
        transfer_id: Uuid,
        sha256: String,
    },
    #[serde(rename_all = "camelCase")]
    FileCancel {
        transfer_id: Uuid,
        reason: TransferError,
    },
    /// Receiver to sender: the file is verified and in place. Sent only after
    /// `FileEnd`; a receiver that predates it says nothing, and the sender
    /// then knows only that every byte left.
    #[serde(rename_all = "camelCase")]
    FileSaved {
        transfer_id: Uuid,
        /// What it was saved as, which is another name than announced when
        /// that one was taken.
        name: String,
        /// The last part of the folder's path, never the whole of it.
        folder: String,
    },
    /// Either direction: this desk's clipboard holds something that does not
    /// fit in `Clipboard`. Only sent to a desk whose `DeskInfo` said it
    /// understands. Answered with `ClipboardFetch` or `ClipboardDrop`.
    ClipboardOffer(ClipboardOffer),
    /// Send what was offered, on the bulk channel, under the offer's id.
    ClipboardFetch {
        id: Uuid,
    },
    /// Sent after the final chunk, as `FileEnd` is.
    ClipboardEnd {
        id: Uuid,
        sha256: String,
    },
    /// Receiver to sender: it is on this desk's clipboard now, so a paste here
    /// finds it.
    ClipboardReady {
        id: Uuid,
    },
    /// Either side: this offer is over, and why.
    ClipboardDrop {
        id: Uuid,
        reason: ClipboardRefusal,
    },
    /// Host to controller: whether the host's system lets keys and clicks
    /// through. `None` once it does again. Sent when that changes, and only
    /// after it has been a problem.
    InputStatus {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blocked: Option<InputBlock>,
    },
}

/// Strips a filename down to something safe to create in a download directory.
///
/// A peer controls this string, so it is treated as hostile: path separators,
/// parent-directory hops, NUL bytes, Windows reserved device names and leading
/// dots are all removed. A name that reduces to nothing becomes `"download"`.
///
/// Bidirectional-text controls go too. They are not `char::is_control` — that
/// covers only category Cc — yet a right-to-left override lets
/// `invoice\u{202E}fdp.exe` read as `invoiceexe.pdf` in the prompt that asks
/// the user whether to accept it, which makes the displayed name a lie told
/// at exactly the moment it is being trusted.
pub fn sanitize_filename(raw: &str) -> String {
    const WINDOWS_RESERVED: &[&str] = &[
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];

    // Take only the final component, so "../../etc/passwd" and
    // "C:\\Windows\\system32\\x" both collapse to their last segment.
    let base = raw.rsplit(['/', '\\']).next().unwrap_or_default();

    let cleaned: String = base
        .chars()
        .filter(|c| {
            !c.is_control()
                && !BIDI_CONTROLS.contains(c)
                && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0')
        })
        .collect();

    // A name of only dots ("." / "..") is a directory reference, not a file.
    let trimmed = cleaned.trim().trim_start_matches('.').trim_end_matches('.');
    if trimmed.is_empty() {
        return "download".to_string();
    }

    let stem = trimmed.split('.').next().unwrap_or(trimmed);
    if WINDOWS_RESERVED
        .iter()
        .any(|r| r.eq_ignore_ascii_case(stem))
    {
        // Capped like every other path: a reserved stem followed by 400
        // emoji produced a 1605-byte name, straight past the limit
        // this function exists to enforce.
        return cap_length(&format!("_{trimmed}"));
    }

    cap_length(trimmed)
}

/// Longest name this function returns, in bytes.
///
/// Every mainstream filesystem — ext4, APFS, NTFS, XFS — caps one path
/// component at 255 *bytes*, not characters, and returns ENAMETOOLONG above
/// that. Counting characters instead let a peer send 200 emoji, 800 bytes, and
/// make the receiver's `create_new` fail after the whole file had been written.
/// The remaining bytes leave room for the " (1000)" the receiver appends when
/// the name is already taken.
const MAX_NAME_BYTES: usize = 248;

/// Longest name this function returns, in characters.
///
/// Independent of the byte cap and much stricter for ASCII: a name this long is
/// already unusable in a file dialog, whatever it encodes to.
const MAX_NAME_CHARS: usize = 200;

/// Longest tail after the last dot still treated as an extension worth keeping
/// when a name has to be shortened. A real extension is a handful of ASCII
/// characters; anything longer is just part of the name.
const MAX_EXTENSION_BYTES: usize = 16;

/// Shortens an over-long name to fit both caps, keeping the extension and
/// never splitting a UTF-8 character.
fn cap_length(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES && name.chars().count() <= MAX_NAME_CHARS {
        return name.to_string();
    }

    // The extension survives the cut when there is one: the receiver picks a
    // handler from it, and a name truncated mid-".pdf" opens in nothing.
    if let Some((stem, extension)) = name.rsplit_once('.') {
        if !stem.is_empty() && !extension.is_empty() && extension.len() <= MAX_EXTENSION_BYTES {
            let stem = take_within(
                stem,
                MAX_NAME_CHARS.saturating_sub(extension.chars().count() + 1),
                MAX_NAME_BYTES.saturating_sub(extension.len() + 1),
            );
            if !stem.is_empty() {
                return format!("{stem}.{extension}");
            }
        }
    }

    take_within(name, MAX_NAME_CHARS, MAX_NAME_BYTES)
}

/// The longest prefix of `s` within both budgets, cut on a character boundary.
///
/// Built character by character rather than by slicing: slicing a `&str` at a
/// byte offset that is not a boundary panics, and this runs on peer-supplied
/// text.
fn take_within(s: &str, max_chars: usize, max_bytes: usize) -> String {
    let mut out = String::with_capacity(max_bytes.min(s.len()));
    for c in s.chars().take(max_chars) {
        if out.len() + c.len_utf8() > max_bytes {
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_control_message_shape() {
        let id = Uuid::new_v4();
        let cases = vec![
            ControlMessage::Input {
                event: InputEvent::ReleaseAll,
            },
            ControlMessage::Chat {
                text: "hi".into(),
                at: 1_700_000_000_000,
            },
            ControlMessage::Clipboard {
                text: "copied".into(),
            },
            ControlMessage::CursorPos { x: 0.5, y: 0.5 },
            ControlMessage::DisplayList {
                displays: vec![
                    DisplayInfo {
                        id: "display:1".into(),
                        name: "Built-in Retina".into(),
                        width: 3456,
                        height: 2234,
                        primary: true,
                        accepts_input: true,
                        input_block: None,
                        bounds: Some(DisplayBounds {
                            x: 0,
                            y: 0,
                            width: 1728,
                            height: 1117,
                        }),
                    },
                    DisplayInfo {
                        id: "display:2".into(),
                        name: "DELL U2720Q".into(),
                        width: 3840,
                        height: 2160,
                        primary: false,
                        accepts_input: false,
                        input_block: Some(WatchOnly::TwoAlike),
                        bounds: None,
                    },
                ],
                active: "display:1".into(),
            },
            ControlMessage::SwitchDisplay {
                source_id: "display:2".into(),
            },
            ControlMessage::DisplaySwitchFailed {
                source_id: "display:2".into(),
                reason: DisplaySwitchError::TooLarge,
            },
            ControlMessage::RequestKeyframe,
            ControlMessage::DeskInfo {
                os: DeskOs::Windows,
                unattended: true,
                clipboard_offers: true,
                name: Some("IT-1.OFFICE".into()),
            },
            ControlMessage::FileSaved {
                transfer_id: id,
                name: "report (2).pdf".into(),
                folder: "Downloads".into(),
            },
            ControlMessage::LockScreen,
            ControlMessage::LockScreenFailed,
            ControlMessage::InputHeld {
                by: Some(InputDevice::Mouse),
            },
            ControlMessage::InputHeld { by: None },
            ControlMessage::Goodbye,
            ControlMessage::Permissions(HostPermissions::default()),
            ControlMessage::Permissions(HostPermissions {
                display_switch: false,
                sound: false,
                ..HostPermissions::default()
            }),
            ControlMessage::Sound {
                state: SoundState::On,
                reason: None,
            },
            ControlMessage::Sound {
                state: SoundState::Failed,
                reason: Some(SoundError::NoDevice),
            },
            ControlMessage::Stats(SessionStats {
                fps: 58.5,
                bitrate_kbps: 4200,
                rtt_ms: 18,
                dropped_frames: 3,
            }),
            ControlMessage::FileMeta {
                transfer_id: id,
                name: "report.pdf".into(),
                size: 91_233,
                mime: "application/pdf".into(),
            },
            ControlMessage::FileAccept { transfer_id: id },
            ControlMessage::FileRefuse {
                transfer_id: id,
                reason: TransferError::NotPermitted,
            },
            ControlMessage::FileEnd {
                transfer_id: id,
                sha256: "ab".repeat(32),
            },
            ControlMessage::FileCancel {
                transfer_id: id,
                reason: TransferError::Cancelled,
            },
        ];
        for case in cases {
            let json = serde_json::to_string(&case).unwrap();
            let back: ControlMessage = serde_json::from_str(&json).unwrap();
            assert_eq!(back, case, "round trip failed for {json}");
        }
    }

    #[test]
    fn tags_control_messages_in_kebab_case() {
        let json = serde_json::to_value(ControlMessage::SwitchDisplay {
            source_id: "screen:1".into(),
        })
        .unwrap();
        assert_eq!(json["kind"], "switch-display");
        assert_eq!(json["sourceId"], "screen:1");
    }

    #[test]
    fn tags_a_failed_display_switch_in_kebab_case() {
        let json = serde_json::to_value(ControlMessage::DisplaySwitchFailed {
            source_id: "display:2".into(),
            reason: DisplaySwitchError::TooLarge,
        })
        .unwrap();
        assert_eq!(json["kind"], "display-switch-failed");
        assert_eq!(json["sourceId"], "display:2");
        assert_eq!(json["reason"], "too-large");
    }

    #[test]
    fn every_switch_failure_reason_round_trips_and_reads_as_a_sentence() {
        for reason in [
            DisplaySwitchError::NotPermitted,
            DisplaySwitchError::NoSuchDisplay,
            DisplaySwitchError::Busy,
            DisplaySwitchError::TooLarge,
            DisplaySwitchError::CaptureFailed,
            DisplaySwitchError::Other,
        ] {
            let json = serde_json::to_string(&reason).unwrap();
            assert_eq!(
                serde_json::from_str::<DisplaySwitchError>(&json).unwrap(),
                reason
            );
            // Shown to the controller's user as the end of a sentence.
            let text = reason.to_string();
            assert!(text.starts_with(|c: char| c.is_lowercase()), "{text}");
            assert!(!text.contains(&format!("{reason:?}")), "{text}");
        }
    }

    #[test]
    fn a_switch_failure_reason_from_a_newer_host_decodes_as_other() {
        let json =
            r#"{"kind":"display-switch-failed","sourceId":"display:2","reason":"quota-exceeded"}"#;
        let message: ControlMessage = serde_json::from_str(json).unwrap();
        assert_eq!(
            message,
            ControlMessage::DisplaySwitchFailed {
                source_id: "display:2".into(),
                reason: DisplaySwitchError::Other,
            }
        );
    }

    #[test]
    fn a_keyframe_request_is_a_bare_kind_on_the_wire() {
        // Third-party hosts match on this exact text, and it carries nothing
        // a peer could use to make the host do more than one keyframe's work.
        assert_eq!(
            serde_json::to_string(&ControlMessage::RequestKeyframe).unwrap(),
            r#"{"kind":"request-keyframe"}"#
        );
        assert_eq!(
            serde_json::from_str::<ControlMessage>(r#"{"kind":"request-keyframe"}"#).unwrap(),
            ControlMessage::RequestKeyframe
        );
    }

    #[test]
    fn a_keyframe_request_with_fields_from_a_newer_peer_still_decodes() {
        // A later version may say which stream or why; this build still
        // answers with a keyframe rather than dropping the request.
        let json = r#"{"kind":"request-keyframe","reason":"loss","ssrc":1234}"#;
        assert_eq!(
            serde_json::from_str::<ControlMessage>(json).unwrap(),
            ControlMessage::RequestKeyframe
        );
    }

    #[test]
    fn desk_info_is_spelled_the_way_the_protocol_document_says() {
        let json = serde_json::to_string(&ControlMessage::DeskInfo {
            os: DeskOs::Macos,
            unattended: false,
            clipboard_offers: true,
            name: None,
        })
        .unwrap();
        assert_eq!(
            json,
            r#"{"kind":"desk-info","os":"macos","unattended":false,"clipboardOffers":true}"#
        );
        let named = serde_json::to_string(&ControlMessage::DeskInfo {
            os: DeskOs::Windows,
            unattended: true,
            clipboard_offers: true,
            name: Some("IT-1.OFFICE".into()),
        })
        .unwrap();
        assert_eq!(
            named,
            r#"{"kind":"desk-info","os":"windows","unattended":true,"clipboardOffers":true,"name":"IT-1.OFFICE"}"#
        );
    }

    #[test]
    fn a_system_this_build_does_not_know_decodes_as_other() {
        let json = r#"{"kind":"desk-info","os":"haiku","cores":8}"#;
        assert_eq!(
            serde_json::from_str::<ControlMessage>(json).unwrap(),
            ControlMessage::DeskInfo {
                os: DeskOs::Other,
                unattended: false,
                clipboard_offers: false,
                name: None,
            },
            "a desk that does not mention offers must not be sent any"
        );
    }

    #[test]
    fn a_display_list_from_an_older_host_still_accepts_input() {
        let json = r#"{"kind":"display-list","displays":[{"id":"display:1","name":"Main","width":1920,"height":1080,"primary":true}],"active":"display:1"}"#;
        match serde_json::from_str::<ControlMessage>(json).unwrap() {
            ControlMessage::DisplayList { displays, .. } => {
                assert!(displays[0].accepts_input);
                assert_eq!(displays[0].bounds, None);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn input_held_says_by_what_and_nothing_once_it_is_over() {
        let read = |json: &str| serde_json::from_str::<ControlMessage>(json).unwrap();
        for (json, by) in [
            (
                r#"{"kind":"input-held","by":"mouse"}"#,
                Some(InputDevice::Mouse),
            ),
            (
                r#"{"kind":"input-held","by":"keyboard"}"#,
                Some(InputDevice::Keyboard),
            ),
            (r#"{"kind":"input-held"}"#, None),
        ] {
            let message = ControlMessage::InputHeld { by };
            assert_eq!(read(json), message);
            assert_eq!(serde_json::to_string(&message).unwrap(), json);
        }
        assert_eq!(
            read(r#"{"kind":"input-held","by":"pen","pressure":3}"#),
            ControlMessage::InputHeld {
                by: Some(InputDevice::Other)
            },
            "held, whatever by"
        );
    }

    #[test]
    fn a_reason_a_display_takes_no_input_is_optional_and_a_new_one_is_not_an_error() {
        let json = |block: &str| {
            format!(
                r#"{{"id":"display:2","name":"","width":0,"height":0,"acceptsInput":false{block}}}"#
            )
        };
        let read = |block: &str| serde_json::from_str::<DisplayInfo>(&json(block)).unwrap();
        assert_eq!(read("").input_block, None);
        assert_eq!(
            read(r#","inputBlock":"place-unknown""#).input_block,
            Some(WatchOnly::PlaceUnknown)
        );
        assert_eq!(
            read(r#","inputBlock":"behind-a-curtain""#).input_block,
            Some(WatchOnly::Other)
        );
        // A display that takes input says nothing about it, as before.
        let mut plain = read("");
        plain.accepts_input = true;
        assert!(!serde_json::to_string(&plain)
            .unwrap()
            .contains("inputBlock"));
    }

    #[test]
    fn permissions_from_an_older_host_still_allow_choosing_a_display() {
        let json = r#"{"kind":"permissions","input":true,"files":false,"clipboard":true}"#;
        match serde_json::from_str::<ControlMessage>(json).unwrap() {
            ControlMessage::Permissions(p) => {
                assert!(p.display_switch);
                assert!(!p.files);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_host_that_predates_sound_is_not_taken_to_share_any() {
        let json = r#"{"kind":"permissions","input":true,"files":true,"clipboard":true,"displaySwitch":true}"#;
        match serde_json::from_str::<ControlMessage>(json).unwrap() {
            ControlMessage::Permissions(p) => assert!(!p.sound),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn the_sound_message_is_spelled_the_way_the_protocol_document_says() {
        let wire = |state, reason| {
            serde_json::to_string(&ControlMessage::Sound { state, reason }).unwrap()
        };
        assert_eq!(
            wire(SoundState::On, None),
            r#"{"kind":"sound","state":"on"}"#
        );
        assert_eq!(
            wire(SoundState::Off, None),
            r#"{"kind":"sound","state":"off"}"#
        );
        assert_eq!(
            wire(SoundState::Failed, Some(SoundError::NoSoundServer)),
            r#"{"kind":"sound","state":"failed","reason":"no-sound-server"}"#
        );
    }

    #[test]
    fn a_sound_state_or_reason_from_a_newer_host_still_decodes() {
        let json = r#"{"kind":"sound","state":"paused","reason":"device-in-use","since":4}"#;
        assert_eq!(
            serde_json::from_str::<ControlMessage>(json).unwrap(),
            ControlMessage::Sound {
                state: SoundState::Other,
                reason: Some(SoundError::Other),
            }
        );
    }

    #[test]
    fn every_reason_for_no_sound_round_trips_and_ends_a_sentence() {
        for reason in [
            SoundError::PermissionDenied,
            SoundError::NoSoundServer,
            SoundError::NoDevice,
            SoundError::UnsupportedFormat,
            SoundError::CaptureFailed,
            SoundError::Other,
        ] {
            let json = serde_json::to_string(&reason).unwrap();
            assert_eq!(serde_json::from_str::<SoundError>(&json).unwrap(), reason);
            let text = reason.to_string();
            assert!(text.starts_with(|c: char| c.is_lowercase()), "{text}");
            assert!(!text.ends_with('.'), "{text}");
        }
    }

    #[test]
    fn strips_directory_traversal_from_incoming_filenames() {
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("/etc/shadow"), "shadow");
        assert_eq!(
            sanitize_filename(r"C:\Windows\system32\evil.dll"),
            "evil.dll"
        );
        assert_eq!(sanitize_filename("a/b/c/report.pdf"), "report.pdf");
    }

    #[test]
    fn a_right_to_left_override_cannot_disguise_the_extension() {
        assert_eq!(
            sanitize_filename("invoice\u{202E}fdp.exe"),
            "invoicefdp.exe"
        );
        assert_eq!(
            sanitize_filename("\u{2067}report\u{2069}.pdf\u{200F}"),
            "report.pdf"
        );
        let only_controls: String = [
            '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}', '\u{202C}', '\u{202D}',
            '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ]
        .into_iter()
        .collect();
        assert_eq!(sanitize_filename(&only_controls), "download");
    }

    #[test]
    fn every_transfer_error_is_spelled_on_the_wire_in_kebab_case() {
        // Third-party clients match on these strings.
        let cases = [
            (TransferError::NotPermitted, "not-permitted"),
            (TransferError::Declined, "declined"),
            (TransferError::TooLarge, "too-large"),
            (TransferError::WriteFailed, "write-failed"),
            (TransferError::ChecksumMismatch, "checksum-mismatch"),
            (TransferError::Malformed, "malformed"),
            (TransferError::Cancelled, "cancelled"),
        ];
        for (reason, wire) in cases {
            assert_eq!(serde_json::to_value(reason).unwrap(), wire, "{reason:?}");
            let back: TransferError = serde_json::from_value(wire.into()).unwrap();
            assert_eq!(back, reason);
        }
    }

    #[test]
    fn replaces_names_that_reduce_to_nothing() {
        for bad in ["", ".", "..", "...", "   ", "/", r"\\", "/../"] {
            assert_eq!(sanitize_filename(bad), "download", "input {bad:?}");
        }
    }

    #[test]
    fn a_reserved_stem_is_still_length_capped() {
        // The reserved-name branch used to return early, straight past the
        // cap: "con." plus 400 emoji came back as 1605 bytes, which no
        // filesystem will accept and which is what let a peer make the
        // receiver fail after a file had been fully written.
        let hostile = format!("con.{}", "\u{1F600}".repeat(400));
        let safe = sanitize_filename(&hostile);
        assert!(safe.starts_with("_con"), "got {safe:?}");
        assert!(
            safe.len() <= 255,
            "reserved-name path returned {} bytes",
            safe.len()
        );
        // And it is still valid UTF-8 with no character split in half.
        assert!(std::str::from_utf8(safe.as_bytes()).is_ok());
    }

    #[test]
    fn defuses_windows_reserved_device_names() {
        assert_eq!(sanitize_filename("CON"), "_CON");
        assert_eq!(sanitize_filename("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_filename("COM1.log"), "_COM1.log");
        // Not reserved -- must be left alone.
        assert_eq!(sanitize_filename("CONTRACT.pdf"), "CONTRACT.pdf");
    }

    #[test]
    fn removes_control_characters_and_shell_hostile_punctuation() {
        assert_eq!(sanitize_filename("re\u{0}port\n.pdf"), "report.pdf");
        assert_eq!(sanitize_filename("a:b*c?d.txt"), "abcd.txt");
    }

    #[test]
    fn keeps_ordinary_names_including_unicode_intact() {
        assert_eq!(
            sanitize_filename("Q3 résumé (final).pdf"),
            "Q3 résumé (final).pdf"
        );
        assert_eq!(sanitize_filename("تقرير.pdf"), "تقرير.pdf");
    }

    #[test]
    fn bounds_absurdly_long_names() {
        let long = format!("{}.pdf", "a".repeat(5000));
        assert_eq!(sanitize_filename(&long).chars().count(), 200);
    }

    /// Filesystems count bytes. A name capped at 200 *characters* of emoji is
    /// 800 bytes, which no mainstream filesystem will create -- and the
    /// receiver only found out after writing the whole file to its temporary.
    #[test]
    fn bounds_long_names_by_bytes_as_well_as_characters() {
        for raw in [
            "\u{1f642}".repeat(300),
            format!("{}.pdf", "\u{1f642}".repeat(300)),
            format!("{}.pdf", "\u{062a}".repeat(400)),
            format!("{}.tar.gz", "e\u{301}".repeat(400)),
        ] {
            let out = sanitize_filename(&raw);
            assert!(
                out.len() <= 255,
                "{} bytes for input of {} bytes",
                out.len(),
                raw.len()
            );
            assert!(!out.is_empty());
            // Cut on a character boundary: the string is still valid UTF-8 and
            // its last character is whole.
            assert_eq!(out, out.chars().collect::<String>());
        }
    }

    /// Shortening must not cost the extension: the receiver picks a handler
    /// from it.
    #[test]
    fn a_shortened_name_keeps_its_extension() {
        let emoji = sanitize_filename(&format!("{}.pdf", "\u{1f642}".repeat(300)));
        assert!(emoji.ends_with(".pdf"), "{emoji}");
        let ascii = sanitize_filename(&format!("{}.tar.gz", "a".repeat(5000)));
        assert!(ascii.ends_with(".gz"), "{ascii}");
    }
}
