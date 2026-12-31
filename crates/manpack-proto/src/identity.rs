// SPDX-License-Identifier: MPL-2.0
use crate::{Hello, VoiceKey};
use argon2::{Algorithm, Argon2, Params, Version};
use aws_lc_rs::hmac;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use precis_profiles::OpaqueString;
use precis_profiles::precis_core::profile::PrecisFastInvocation;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const HELLO_CONTEXT: &[u8] = b"manpack hello v3";
const UPDATE_CONTEXT: &[u8] = b"manpack update v1";
const PASSWORD_CONTEXT: &[u8] = b"manpack password v2";

/// A user's Ed25519 key pair (RFC 8032). The public half is who they are on every server; there are no accounts.
pub struct Identity(SigningKey);

impl Identity {
    pub fn generate() -> Self {
        Self(SigningKey::from_bytes(&rand::random::<[u8; 32]>()))
    }

    pub fn from_secret(secret: [u8; 32]) -> Self {
        Self(SigningKey::from_bytes(&secret))
    }

    pub fn secret(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    pub fn uid(&self) -> String {
        uid(&self.0.verifying_key().to_bytes())
    }

    pub fn public_key(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    /// The first part must be a constant that says what is signed, so that no signature serves two purposes.
    pub(crate) fn sign(&self, parts: &[&[u8]]) -> Vec<u8> {
        self.0.sign(&parts.concat()).to_bytes().to_vec()
    }

    /// Signs this TLS session, so a Hello cannot be replayed on, or relayed to, another connection.
    pub fn hello(&self, name: &str, password: Option<&PasswordKey>, binding: &[u8; 32], voice_key: VoiceKey) -> Hello {
        Hello {
            name: name.to_owned(),
            public_key: self.public_key(),
            signature: self.sign(&[HELLO_CONTEXT, binding]),
            password_proof: password.map(|key| key.prove(binding)),
            voice_key,
        }
    }
}

impl Identity {
    /// For releases of the app. The signature is text.
    pub fn sign_update(&self, list: &[u8]) -> String {
        crate::tls::hex(&self.sign(&[UPDATE_CONTEXT, list]))
    }
}

pub fn verify_update(public_key: &[u8; 32], list: &[u8], signature: &str) -> bool {
    crate::tls::unhex(signature).is_some_and(|b| verify(public_key, &[UPDATE_CONTEXT, list], &b))
}

pub(crate) fn verify(public_key: &[u8; 32], parts: &[&[u8]], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (VerifyingKey::from_bytes(public_key), Signature::from_slice(signature)) else {
        return false;
    };
    key.verify_strict(&parts.concat(), &signature).is_ok()
}

/// A key that nobody can guess, as text
pub fn random_key() -> String {
    crate::tls::hex(&rand::random::<[u8; 16]>())
}

/// The hash of a public key: who somebody is.
pub fn uid(public_key: &[u8; 32]) -> String {
    crate::tls::hex(&Sha256::digest(public_key))
}

/// Returns the client's UID if it holds the key it claims.
pub fn verify_hello(hello: &Hello, binding: &[u8; 32]) -> Option<String> {
    let genuine = verify(&hello.public_key, &[HELLO_CONTEXT, binding], &hello.signature)
        && hello.voice_key.is_from(&hello.public_key);
    genuine.then(|| uid(&hello.public_key))
}

/// What a password becomes on one server. The password itself never leaves the PC it was typed on. Whoever gets hold
/// of a proof, for example by posing as a server on the first visit, still has to spend a tenth of a second and 64 MB
/// on every guess.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct PasswordKey([u8; 32]);

impl PasswordKey {
    /// Slow on purpose. `server` is the server's certificate fingerprint. None if there is no password. Fails if the
    /// computer has no memory left for it, which must never be taken for "no password".
    pub fn new(password: &str, server: &str) -> Result<Option<Self>, String> {
        if password.is_empty() {
            return Ok(None);
        }
        // The same password typed on another keyboard may come in other bytes (RFC 8265). Those that the standard does
        // not allow are used as they are, so that no password is taken for none.
        let password = OpaqueString::enforce(password).unwrap_or(password.into());
        // The second recommended option of RFC 9106: 64 MiB, three passes, four lanes
        let params = Params::new(64 * 1024, 3, 4, Some(32)).expect("the standard's own parameters");
        let mut key = [0; 32];
        Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
            .hash_password_into(password.as_bytes(), &Sha256::digest(server), &mut key)
            .map_err(|e| format!("could not work on the password, which takes 64 MB of memory: {e}"))?;
        Ok(Some(Self(key)))
    }

    /// For files. Whoever has it can log in with it, like with the password.
    pub fn to_hex(&self) -> String {
        crate::tls::hex(&self.0)
    }

    pub fn from_hex(text: &str) -> Option<Self> {
        crate::tls::unhex(text)?.try_into().ok().map(Self)
    }

    /// Shows on this one TLS session that we know the password (HMAC, RFC 2104).
    pub fn prove(&self, binding: &[u8; 32]) -> [u8; 32] {
        let tag = hmac::sign(&self.mac(), &[PASSWORD_CONTEXT, binding].concat());
        tag.as_ref().try_into().expect("SHA-256 makes 32 bytes")
    }

    /// Takes the same time for every wrong proof.
    pub fn accepts(&self, proof: &[u8; 32], binding: &[u8; 32]) -> bool {
        hmac::verify(&self.mac(), &[PASSWORD_CONTEXT, binding].concat(), proof).is_ok()
    }

    fn mac(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VoiceKeyPair;

    #[test]
    fn hello_is_bound_to_key_and_session() {
        let id = Identity::generate();
        let voice_key = |id: &Identity| VoiceKeyPair::generate(id).unwrap().public().clone();
        let hello = id.hello("a", None, &[1; 32], voice_key(&id));
        assert_eq!(verify_hello(&hello, &[1; 32]), Some(id.uid()));
        assert_eq!(verify_hello(&hello, &[2; 32]), None);
        let mut forged = hello.clone();
        forged.public_key = Identity::generate().public_key();
        assert_eq!(verify_hello(&forged, &[1; 32]), None);
        let mut forged = hello.clone();
        forged.voice_key = voice_key(&Identity::generate());
        assert_eq!(verify_hello(&forged, &[1; 32]), None);
        assert_eq!(Identity::from_secret(id.secret()).uid(), id.uid());
    }

    #[test]
    fn password_proofs_depend_on_password_server_and_session() {
        let key = |password: &str, server: &str| PasswordKey::new(password, server).unwrap().unwrap();
        assert_eq!(PasswordKey::new("", "s"), Ok(None));
        let ours = key("pässword", "s");
        let proof = ours.prove(&[1; 32]);
        assert!(ours.accepts(&proof, &[1; 32]) && !ours.accepts(&proof, &[2; 32]));
        assert_eq!(PasswordKey::from_hex(&ours.to_hex()), Some(ours));
        let hex = "0b".repeat(32);
        assert!(PasswordKey::from_hex(&hex).is_some());
        for damaged in
            [&format!("{hex}0"), &hex[1..], &hex[2..], &hex.replacen("0b", "+b", 1), &hex.replacen("0b", "0x", 1)]
        {
            assert_eq!(PasswordKey::from_hex(damaged), None, "{damaged}");
        }
        // Written with a separate accent
        assert_eq!(key("pa\u{308}ssword", "s"), ours);
        for other in [key("Pässword", "s"), key("pässword", "t"), key("\u{200b}", "s")] {
            assert!(!other.accepts(&proof, &[1; 32]));
        }
    }
}
