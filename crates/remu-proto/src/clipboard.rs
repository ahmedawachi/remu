//! Clipboard contents too large, or of the wrong kind, for one control
//! message.
//!
//! Short text travels whole in [`ControlMessage::Clipboard`]. A picture, a
//! long text or a set of files is announced with
//! [`ControlMessage::ClipboardOffer`], asked for with `ClipboardFetch`, and
//! sent on the bulk channel under the offer's id, so nothing crosses that the
//! other side has not said it wants.
//!
//! [`ControlMessage::Clipboard`]: crate::ControlMessage::Clipboard
//! [`ControlMessage::ClipboardOffer`]: crate::ControlMessage::ClipboardOffer

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Longest text taken from the other side, in bytes.
pub const MAX_CLIPBOARD_TEXT_BYTES: u64 = 16 * 1024 * 1024;
/// Largest picture taken from the other side, as a PNG file, in bytes.
pub const MAX_CLIPBOARD_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
/// Largest set of files taken through the clipboard, in bytes. Anything over
/// it is a file transfer, which has no limit and says where the file went.
pub const MAX_CLIPBOARD_FILES_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Most files and folders in one set.
pub const MAX_CLIPBOARD_ITEMS: u32 = 10_000;
/// Longest name an offer may carry for people to read, in characters.
const MAX_LABEL_CHARS: usize = 120;

/// What kind of thing an offer is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ClipboardKind {
    /// UTF-8 text.
    Text,
    /// A PNG file.
    Image,
    /// Files and folders, packed as described in PROTOCOL.md.
    Files,
    /// A kind from a newer peer that this build does not know.
    #[serde(other)]
    Other,
}

impl ClipboardKind {
    /// The most bytes of this kind anyone sends or takes. Zero for a kind
    /// this build does not know, which is how it is refused.
    pub fn max_bytes(self) -> u64 {
        match self {
            ClipboardKind::Text => MAX_CLIPBOARD_TEXT_BYTES,
            ClipboardKind::Image => MAX_CLIPBOARD_IMAGE_BYTES,
            ClipboardKind::Files => MAX_CLIPBOARD_FILES_BYTES,
            ClipboardKind::Other => 0,
        }
    }
}

/// Contents one side has on its clipboard and will send if asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClipboardOffer {
    /// Names this offer in every later message, and its bytes on the bulk
    /// channel. A newer offer replaces an older one.
    pub id: Uuid,
    pub content: ClipboardKind,
    /// Exactly how many bytes will follow on the bulk channel.
    pub size: u64,
    /// Files: how many things were copied, counting a folder as one.
    #[serde(default)]
    pub items: u32,
    /// Files: how much there is to read about in them, for people. `size`
    /// also counts the names and lengths packed between them.
    #[serde(default)]
    pub label: String,
}

impl ClipboardOffer {
    /// The offer as a receiver may show it: the label is a single short line
    /// with nothing in it that could make it read as something else.
    pub fn sanitized(self) -> Self {
        let label = if self.label.trim().is_empty() {
            String::new()
        } else {
            crate::control::sanitize_filename(&self.label)
                .chars()
                .take(MAX_LABEL_CHARS)
                .collect()
        };
        Self { label, ..self }
    }
}

/// Why clipboard contents did not cross, or will not.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[serde(rename_all = "kebab-case")]
pub enum ClipboardRefusal {
    /// Clipboard sharing is off there, or files are and this was files.
    #[error("it is switched off on the other desk")]
    NotPermitted,
    #[error("it is too large to share through the clipboard")]
    TooLarge,
    /// The clipboard holds something newer.
    #[error("something else was copied meanwhile")]
    Replaced,
    #[error("it was cancelled")]
    Cancelled,
    /// It could not be read, written or put on the clipboard.
    #[error("the other desk could not handle it")]
    Failed,
    /// A reason from a newer peer that this build does not know.
    #[error("the other desk did not take it")]
    #[serde(other)]
    Other,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ControlMessage, InputBlock};

    fn offer() -> ClipboardOffer {
        ClipboardOffer {
            id: Uuid::nil(),
            content: ClipboardKind::Files,
            size: 2048,
            items: 3,
            label: "report.pdf".into(),
        }
    }

    #[test]
    fn the_clipboard_messages_are_spelled_the_way_the_protocol_document_says() {
        let id = Uuid::nil();
        let spelled = [
            (
                ControlMessage::ClipboardOffer(offer()),
                r#"{"kind":"clipboard-offer","id":"00000000-0000-0000-0000-000000000000","content":"files","size":2048,"items":3,"label":"report.pdf"}"#,
            ),
            (
                ControlMessage::ClipboardFetch { id },
                r#"{"kind":"clipboard-fetch","id":"00000000-0000-0000-0000-000000000000"}"#,
            ),
            (
                ControlMessage::ClipboardEnd {
                    id,
                    sha256: "ab".into(),
                },
                r#"{"kind":"clipboard-end","id":"00000000-0000-0000-0000-000000000000","sha256":"ab"}"#,
            ),
            (
                ControlMessage::ClipboardReady { id },
                r#"{"kind":"clipboard-ready","id":"00000000-0000-0000-0000-000000000000"}"#,
            ),
            (
                ControlMessage::ClipboardDrop {
                    id,
                    reason: ClipboardRefusal::NotPermitted,
                },
                r#"{"kind":"clipboard-drop","id":"00000000-0000-0000-0000-000000000000","reason":"not-permitted"}"#,
            ),
            (
                ControlMessage::InputStatus {
                    blocked: Some(InputBlock::NotAllowed),
                },
                r#"{"kind":"input-status","blocked":"not-allowed"}"#,
            ),
            (
                ControlMessage::InputStatus { blocked: None },
                r#"{"kind":"input-status"}"#,
            ),
        ];
        for (message, json) in spelled {
            assert_eq!(serde_json::to_string(&message).unwrap(), json);
            assert_eq!(
                serde_json::from_str::<ControlMessage>(json).unwrap(),
                message
            );
        }
    }

    #[test]
    fn a_kind_or_reason_from_a_newer_peer_decodes_and_is_never_taken() {
        let json = r#"{"kind":"clipboard-offer","id":"00000000-0000-0000-0000-000000000000","content":"rich-text","size":9,"later":true}"#;
        let ControlMessage::ClipboardOffer(offer) = serde_json::from_str(json).unwrap() else {
            panic!("not an offer");
        };
        assert_eq!(offer.content, ClipboardKind::Other);
        assert_eq!(offer.content.max_bytes(), 0);
        assert_eq!((offer.items, offer.label.as_str()), (0, ""));

        let json = r#"{"kind":"clipboard-drop","id":"00000000-0000-0000-0000-000000000000","reason":"moon-phase"}"#;
        assert!(matches!(
            serde_json::from_str(json).unwrap(),
            ControlMessage::ClipboardDrop {
                reason: ClipboardRefusal::Other,
                ..
            }
        ));
        let json = r#"{"kind":"input-status","blocked":"curfew"}"#;
        assert!(matches!(
            serde_json::from_str(json).unwrap(),
            ControlMessage::InputStatus {
                blocked: Some(InputBlock::Other)
            }
        ));
    }

    #[test]
    fn an_offers_label_is_cut_down_to_one_short_honest_line() {
        let hostile = ClipboardOffer {
            label: format!("../../\u{202E}fdp.exe\n{}", "x".repeat(4000)),
            ..offer()
        };
        let label = hostile.sanitized().label;
        assert!(label.chars().count() <= MAX_LABEL_CHARS);
        assert!(!label.contains(['\u{202E}', '\n', '/']), "{label:?}");
        let blank = ClipboardOffer {
            label: "  ".into(),
            ..offer()
        };
        assert_eq!(blank.sanitized().label, "");
    }

    #[test]
    fn every_refusal_reads_as_the_end_of_a_sentence() {
        for reason in [
            ClipboardRefusal::NotPermitted,
            ClipboardRefusal::TooLarge,
            ClipboardRefusal::Replaced,
            ClipboardRefusal::Cancelled,
            ClipboardRefusal::Failed,
            ClipboardRefusal::Other,
        ] {
            let text = reason.to_string();
            assert!(text.starts_with(|c: char| c.is_lowercase()), "{text}");
            assert!(!text.ends_with('.'), "{text}");
        }
    }
}
