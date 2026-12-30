//! The key a desk's ID belongs to.
//!
//! A nine-digit ID is only a number: whoever the relay hands it to is reached
//! by everyone who dials it. So each desk makes an Ed25519 key once, the relay
//! remembers which key an ID was given to, and the ID is handed out again only
//! to a desk that signs a fresh challenge with that key.
//!
//! What is signed says what it is for. [`register_message`] starts with a label
//! no other message in this protocol starts with, so the signature can never be
//! replayed as consent to something else; it carries the relay's nonce, so it
//! is good for one connection; and it names the relay the desk dialled, so one
//! relay cannot collect it and spend it at another. Any later use of the desk
//! key must sign under a label of its own.

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rand::RngCore;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

/// Opens what a desk signs to register. The trailing zero byte ends the label,
/// so no label can be a prefix of another.
const REGISTER_LABEL: &[u8] = b"remu/register/v1\0";

/// Opens what [`DeskKey::fingerprint`] hashes.
const FINGERPRINT_LABEL: &[u8] = b"remu/key-fp/v1\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("that is not a valid desk key")]
    BadKey,
    #[error("the signature does not verify")]
    BadSignature,
}

/// Fixed-length bytes as lowercase hex, and nothing else: one value has one
/// spelling, so two texts are the same key exactly when they are equal.
macro_rules! hex_bytes {
    ($name:ident, $len:literal, $what:literal) => {
        impl $name {
            pub const fn from_bytes(bytes: [u8; $len]) -> Self {
                Self(bytes)
            }

            pub const fn as_bytes(&self) -> &[u8; $len] {
                &self.0
            }

            /// Reads the wire form; `None` for anything but exactly the
            /// lowercase hex this type writes.
            pub fn from_hex(text: &str) -> Option<Self> {
                if text.len() != $len * 2 || text.bytes().any(|b| b.is_ascii_uppercase()) {
                    return None;
                }
                let mut bytes = [0u8; $len];
                hex::decode_to_slice(text, &mut bytes).ok()?;
                Some(Self(bytes))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&hex::encode(self.0))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!(stringify!($name), "({})"), self)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                s.serialize_str(&hex::encode(self.0))
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let text = String::deserialize(d)?;
                Self::from_hex(&text).ok_or_else(|| serde::de::Error::custom($what))
            }
        }
    };
}

/// The public half of a desk's key: what an ID is bound to.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct DeskKey([u8; 32]);
hex_bytes!(DeskKey, 32, "a desk key is 64 lowercase hex characters");

/// A signature made with a desk's key.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Sig([u8; 64]);
hex_bytes!(Sig, 64, "a signature is 128 lowercase hex characters");

/// The relay's challenge to one registering connection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct RegisterNonce([u8; 32]);
hex_bytes!(
    RegisterNonce,
    32,
    "a register nonce is 64 lowercase hex characters"
);

impl RegisterNonce {
    pub fn random() -> Self {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }
}

impl DeskKey {
    /// Checks a signature over `message`.
    ///
    /// Strict verification: a small-order key, for which one signature can fit
    /// many messages, is refused along with every non-canonical encoding.
    pub fn verify(&self, message: &[u8], signature: &Sig) -> Result<(), IdentityError> {
        let key = VerifyingKey::from_bytes(&self.0).map_err(|_| IdentityError::BadKey)?;
        key.verify_strict(message, &Signature::from_bytes(&signature.0))
            .map_err(|_| IdentityError::BadSignature)
    }

    /// Twenty hex characters in five groups, short enough to read out over the
    /// phone and long enough (80 bits) that nobody can make another key that
    /// reads the same.
    pub fn fingerprint(&self) -> String {
        let mut hash = Sha256::new();
        hash.update(FINGERPRINT_LABEL);
        hash.update(self.0);
        let digest = hash.finalize();
        digest[..10]
            .chunks(2)
            .map(hex::encode_upper)
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A desk's private key.
///
/// Neither `Serialize` nor a revealing `Debug`: the only way out is
/// [`DeskSecret::to_hex`], which exists for the secret store.
#[derive(Clone)]
pub struct DeskSecret(SigningKey);

impl DeskSecret {
    pub fn generate() -> Self {
        let mut seed = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut seed);
        Self(SigningKey::from_bytes(&seed))
    }

    /// Reads what [`to_hex`](Self::to_hex) wrote. The error carries no part of
    /// the text, which is a damaged private key.
    pub fn from_hex(text: &str) -> Result<Self, IdentityError> {
        let mut seed = [0u8; 32];
        hex::decode_to_slice(text.trim(), &mut seed).map_err(|_| IdentityError::BadKey)?;
        Ok(Self(SigningKey::from_bytes(&seed)))
    }

    /// The private key itself, for the secret store and nowhere else.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0.to_bytes())
    }

    pub fn public(&self) -> DeskKey {
        DeskKey(self.0.verifying_key().to_bytes())
    }

    pub fn sign(&self, message: &[u8]) -> Sig {
        Sig(self.0.sign(message).to_bytes())
    }

    /// Answers a relay's register challenge.
    pub fn sign_register(&self, nonce: &RegisterNonce, audience: &str) -> Sig {
        self.sign(&register_message(nonce, &self.public(), audience))
    }
}

impl fmt::Debug for DeskSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeskSecret(public {})", self.public())
    }
}

/// The bytes a desk signs to register: the label, the relay's nonce, the
/// desk's own key, and the relay the desk dialled.
///
/// Everything before the audience has a fixed length, so no two different
/// inputs produce the same bytes.
pub fn register_message(nonce: &RegisterNonce, key: &DeskKey, audience: &str) -> Vec<u8> {
    let mut message = Vec::with_capacity(REGISTER_LABEL.len() + 64 + audience.len());
    message.extend_from_slice(REGISTER_LABEL);
    message.extend_from_slice(&nonce.0);
    message.extend_from_slice(&key.0);
    message.extend_from_slice(audience.as_bytes());
    message
}

/// The relay a desk dialled, in the one spelling both ends use: the host in
/// lower case, and the port only when it is not the scheme's own.
///
/// `host` is without the brackets of an IPv6 literal.
pub fn relay_audience(host: &str, port: u16, tls: bool) -> String {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host
    };
    let usual = if tls { 443 } else { 80 };
    if port == usual {
        host
    } else {
        format!("{host}:{port}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nonce(byte: u8) -> RegisterNonce {
        RegisterNonce::from_bytes([byte; 32])
    }

    fn secret(byte: u8) -> DeskSecret {
        DeskSecret::from_hex(&hex::encode([byte; 32])).unwrap()
    }

    #[test]
    fn a_register_signature_verifies_for_exactly_what_was_signed() {
        let desk = secret(7);
        let sig = desk.sign_register(&nonce(1), "remu.guardyn.dev");
        let key = desk.public();
        let check = |n: &RegisterNonce, k: &DeskKey, audience: &str| {
            k.verify(&register_message(n, k, audience), &sig)
        };
        assert_eq!(check(&nonce(1), &key, "remu.guardyn.dev"), Ok(()));
        assert_eq!(
            check(&nonce(2), &key, "remu.guardyn.dev"),
            Err(IdentityError::BadSignature),
            "another connection's nonce"
        );
        assert_eq!(
            check(&nonce(1), &key, "relay.example.com"),
            Err(IdentityError::BadSignature),
            "another relay"
        );
        assert_eq!(
            check(&nonce(1), &secret(8).public(), "remu.guardyn.dev"),
            Err(IdentityError::BadSignature),
            "another desk"
        );
    }

    #[test]
    fn a_signature_over_the_bare_nonce_is_not_a_registration() {
        // What a relay could trick a desk into signing if the label were not
        // part of the message.
        let desk = secret(7);
        let bare = desk.sign(nonce(1).as_bytes());
        let message = register_message(&nonce(1), &desk.public(), "a");
        assert_eq!(
            desk.public().verify(&message, &bare),
            Err(IdentityError::BadSignature)
        );
    }

    #[test]
    fn the_signed_bytes_are_the_documented_ones() {
        // Written out, so another implementation can be checked against them.
        let key = DeskKey::from_bytes([0xab; 32]);
        let mut want = b"remu/register/v1\0".to_vec();
        want.extend([0x11; 32]);
        want.extend([0xab; 32]);
        want.extend(b"remu.guardyn.dev");
        assert_eq!(
            register_message(&nonce(0x11), &key, "remu.guardyn.dev"),
            want
        );
    }

    #[test]
    fn matches_the_first_rfc_8032_test_vector() {
        let desk = DeskSecret::from_hex(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        )
        .unwrap();
        assert_eq!(
            desk.public().to_string(),
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
        );
        assert_eq!(
            desk.sign(b"").to_string(),
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555\
             fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
        );
    }

    #[test]
    fn a_small_order_key_never_verifies() {
        // The identity point: under lax rules an all-zero S with R equal to it
        // verifies for any message at all, which would make one "signature"
        // register from anywhere.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        let mut forged = [0u8; 64];
        forged[0] = 1;
        assert!(DeskKey::from_bytes(identity)
            .verify(b"anything", &Sig::from_bytes(forged))
            .is_err());
    }

    #[test]
    fn a_key_that_is_not_64_lowercase_hex_characters_is_refused() {
        let good = secret(7).public();
        let json = serde_json::to_string(&good).unwrap();
        assert_eq!(serde_json::from_str::<DeskKey>(&json).unwrap(), good);
        for bad in [
            String::new(),
            "ab".repeat(31),
            "ab".repeat(33),
            "AB".repeat(32),
            "zz".repeat(32),
            "é".repeat(32),
        ] {
            assert!(DeskKey::from_hex(&bad).is_none(), "accepted {bad:?}");
            assert!(serde_json::from_value::<DeskKey>(bad.into()).is_err());
        }
    }

    #[test]
    fn the_private_key_survives_the_store_and_stays_out_of_debug() {
        let desk = DeskSecret::generate();
        let text = desk.to_hex();
        assert_eq!(DeskSecret::from_hex(&text).unwrap().public(), desk.public());
        assert!(!format!("{desk:?}").contains(&text));
        assert!(DeskSecret::from_hex("not a key").is_err());
    }

    #[test]
    fn a_fingerprint_is_five_groups_of_four_and_differs_between_keys() {
        let text = secret(7).public().fingerprint();
        let groups: Vec<_> = text.split(' ').collect();
        assert_eq!(groups.len(), 5, "{text}");
        assert!(groups.iter().all(|g| g.len() == 4), "{text}");
        assert_ne!(text, secret(8).public().fingerprint());
    }

    #[test]
    fn one_relay_has_one_audience_however_its_address_is_typed() {
        assert_eq!(
            relay_audience("Remu.Guardyn.DEV.", 443, true),
            "remu.guardyn.dev"
        );
        assert_eq!(relay_audience("relay.lan", 80, false), "relay.lan");
        assert_eq!(relay_audience("relay.lan", 8765, false), "relay.lan:8765");
        assert_eq!(relay_audience("::1", 8765, false), "[::1]:8765");
        // A plain connection to 443 is not the encrypted default.
        assert_eq!(relay_audience("relay.lan", 443, false), "relay.lan:443");
    }
}
