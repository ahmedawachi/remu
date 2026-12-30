//! The host's sound: one Opus track on the connection the picture uses.
//!
//! A track and not a data channel, because both of those are ordered and
//! reliable: one lost datagram would hold back all the sound behind it, and
//! then release it in a burst nobody wants to hear any more.
//!
//! The controller always offers a place for sound and the host answers with a
//! track whatever its setting says, so switching sound on in the middle of a
//! session never needs a second negotiation. A desk older than sound offers no
//! such place, or refuses the one it is offered, and the session is then what
//! it always was.

use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use parking_lot::Mutex;
use remu_proto::SessionDescription;

use rtc::media_stream::MediaStreamTrack;
use rtc::peer_connection::configuration::media_engine::MIME_TYPE_OPUS;
use rtc::rtp;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RtpCodecKind,
};
use rtc::rtp_transceiver::{PayloadType, SSRC};
use webrtc::media_stream::track_local::static_rtp::TrackLocalStaticRTP;
use webrtc::media_stream::track_local::TrackLocal;
use webrtc::peer_connection::PeerConnection;
use webrtc::rtp_transceiver::RtpSender;

use crate::error::SessionError;

/// The number every WebRTC stack offers Opus under. Read back from the answer
/// before sending, like the picture's.
const OPUS_PAYLOAD_TYPE: PayloadType = 111;

/// The largest packet Opus can make (RFC 6716, section 3.4).
pub const MAX_SOUND_PACKET: usize = 1275;

pub(crate) fn opus_codec() -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        rtp_codec: opus_rtp_codec(),
        payload_type: OPUS_PAYLOAD_TYPE,
    }
}

fn opus_rtp_codec() -> RTCRtpCodec {
    RTCRtpCodec {
        mime_type: MIME_TYPE_OPUS.to_owned(),
        clock_rate: 48_000,
        channels: 2,
        // What browsers and this stack write, and what they match on. Lost
        // packets are concealed by the decoder and never asked for again, so
        // there is no feedback.
        sdp_fmtp_line: "minptime=10;useinbandfec=1".to_owned(),
        rtcp_feedback: Vec::new(),
    }
}

/// Whether the controller that made `offer` can play sound. One older than sound
/// cannot, and is not to be told that it will hear any.
pub fn offers_sound(offer: &SessionDescription) -> bool {
    has_sound(&offer.sdp, false)
}

/// Whether the desk that wrote `sdp` has a section for sound in it that it
/// will use to `send`, or with `send` false, to receive.
pub(crate) fn has_sound(sdp: &str, send: bool) -> bool {
    let mut lines = sdp.lines().map(str::trim_end);
    let Some(section) = lines.find_map(|line| line.strip_prefix("m=audio ")) else {
        return false;
    };
    // Port 0 is how a section is refused.
    if section.split(' ').next().is_none_or(|port| port == "0") {
        return false;
    }
    let refused = if send {
        ["a=recvonly", "a=inactive"]
    } else {
        ["a=sendonly", "a=inactive"]
    };
    !lines
        .take_while(|line| !line.starts_with("m="))
        .any(|line| refused.contains(&line))
}

/// The host's outgoing sound.
pub(crate) struct SoundTrack {
    track: Arc<TrackLocalStaticRTP>,
    sender: Arc<dyn RtpSender>,
    ssrc: SSRC,
    /// Resolved from the answer on first write, then cached.
    payload_type: Mutex<Option<PayloadType>>,
    sequence: AtomicU16,
}

impl std::fmt::Debug for SoundTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SoundTrack")
            .field("ssrc", &self.ssrc)
            .field("payload_type", &*self.payload_type.lock())
            .finish_non_exhaustive()
    }
}

impl SoundTrack {
    pub(crate) async fn add(pc: &Arc<dyn PeerConnection>) -> Result<Self, SessionError> {
        let ssrc: SSRC = rand::random();
        let track = Arc::new(TrackLocalStaticRTP::new(MediaStreamTrack::new(
            "remu-sound".to_owned(),
            "remu-sound-audio".to_owned(),
            "Remote sound".to_owned(),
            RtpCodecKind::Audio,
            vec![RTCRtpEncodingParameters {
                rtp_coding_parameters: RTCRtpCodingParameters {
                    ssrc: Some(ssrc),
                    ..Default::default()
                },
                active: true,
                codec: opus_rtp_codec(),
                ..Default::default()
            }],
        )));
        let sender = pc
            .add_track(Arc::clone(&track) as Arc<dyn TrackLocal>)
            .await?;
        Ok(Self {
            track,
            sender,
            ssrc,
            payload_type: Mutex::new(None),
            sequence: AtomicU16::new(rand::random()),
        })
    }

    pub(crate) fn forget_payload_type(&self) {
        *self.payload_type.lock() = None;
    }

    /// Sends one Opus packet.
    ///
    /// The timestamp is the caller's own rather than counted here from
    /// durations: a pause has to move it on while the sequence numbers stay
    /// consecutive, or the far side takes the silence for loss.
    pub(crate) async fn write(
        &self,
        payload: Bytes,
        timestamp: u32,
        marker: bool,
    ) -> Result<(), SessionError> {
        let cached = *self.payload_type.lock();
        let payload_type = match cached {
            Some(payload_type) => payload_type,
            None => {
                let negotiated = self
                    .sender
                    .get_parameters()
                    .await?
                    .rtp_parameters
                    .codecs
                    .first()
                    .map(|codec| codec.payload_type)
                    .ok_or(SessionError::SoundNotNegotiated)?;
                *self.payload_type.lock() = Some(negotiated);
                negotiated
            }
        };
        let header = rtp::Header {
            version: 2,
            marker,
            payload_type,
            sequence_number: self.sequence.fetch_add(1, Ordering::Relaxed),
            timestamp,
            ssrc: self.ssrc,
            ..Default::default()
        };
        self.track
            .write_rtp(rtp::Packet { header, payload })
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFFER: &str = "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=mid:0\r\na=recvonly\r\n\
        m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:1\r\na=recvonly\r\n\
        a=rtpmap:111 opus/48000/2\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\n";

    #[test]
    fn a_place_for_sound_is_told_from_one_that_was_refused() {
        assert!(has_sound(OFFER, false), "the controller will receive it");
        assert!(!has_sound(OFFER, true), "and not send any");
        let answer = OFFER.replace("a=recvonly", "a=sendonly");
        assert!(has_sound(&answer, true));
        let refused = answer.replace("m=audio 9", "m=audio 0");
        assert!(!has_sound(&refused, true));
        let inactive = answer.replace("a=sendonly", "a=inactive");
        assert!(!has_sound(&inactive, true));
    }

    #[test]
    fn a_direction_in_another_section_says_nothing_about_sound() {
        let answer = "v=0\r\na=recvonly\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\n\
            m=video 9 UDP/TLS/RTP/SAVPF 102\r\na=recvonly\r\n";
        assert!(has_sound(answer, true));
    }

    #[test]
    fn a_description_that_predates_sound_or_is_nonsense_has_none() {
        for sdp in [
            "",
            "m=audio",
            "m=audio ",
            "m=audio 0",
            "v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 102\r\na=sendonly\r\n",
        ] {
            assert!(!has_sound(sdp, true), "{sdp:?}");
            assert!(!has_sound(sdp, false), "{sdp:?}");
        }
    }
}
