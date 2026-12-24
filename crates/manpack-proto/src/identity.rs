use crate::{Hello, VoiceKey};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

const HELLO_CONTEXT: &[u8] = b"manpack hello v2";
const UPDATE_CONTEXT: &[u8] = b"manpack update v1";
const PASSWORD_CONTEXT: &[u8] = b"manpack password v1";

/// A user's key pair. The public half is who they are on every server; there are no accounts.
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
    pub fn hello(&self, name: &str, password: &str, binding: &[u8; 32], voice_key: VoiceKey) -> Hello {
        Hello {
            name: name.to_owned(),
            public_key: self.public_key(),
            signature: self.sign(&[HELLO_CONTEXT, binding]),
            password_proof: password_proof(password, binding),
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
    let bytes: Option<Vec<u8>> = signature
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect();
    bytes.is_some_and(|b| verify(public_key, &[UPDATE_CONTEXT, list], &b))
}

pub(crate) fn verify(public_key: &[u8; 32], parts: &[&[u8]], signature: &[u8]) -> bool {
    let (Ok(key), Ok(signature)) = (VerifyingKey::from_bytes(public_key), Signature::from_slice(signature)) else {
        return false;
    };
    key.verify_strict(&parts.concat(), &signature).is_ok()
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

/// Proves knowledge of a password without sending it. None for an empty password.
pub fn password_proof(password: &str, binding: &[u8; 32]) -> Option<[u8; 32]> {
    if password.is_empty() {
        return None;
    }
    let mut hash = Sha256::new();
    hash.update(PASSWORD_CONTEXT);
    hash.update(binding);
    hash.update(password.as_bytes());
    Some(hash.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::VoiceKeyPair;

    #[test]
    fn hello_is_bound_to_key_and_session() {
        let id = Identity::generate();
        let voice_key = |id: &Identity| VoiceKeyPair::generate(id).unwrap().public().clone();
        let hello = id.hello("a", "", &[1; 32], voice_key(&id));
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
    fn password_proof_depends_on_session() {
        assert_eq!(password_proof("", &[1; 32]), None);
        assert_eq!(password_proof("x", &[1; 32]), password_proof("x", &[1; 32]));
        assert_ne!(password_proof("x", &[1; 32]), password_proof("x", &[2; 32]));
        assert_ne!(password_proof("x", &[1; 32]), password_proof("y", &[1; 32]));
    }
}
