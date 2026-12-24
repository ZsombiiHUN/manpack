use crate::Hello;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};

const HELLO_CONTEXT: &[u8] = b"manpack hello v1";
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

    /// Signs this TLS session, so a Hello cannot be replayed on, or relayed to, another connection.
    pub fn hello(&self, name: &str, password: &str, binding: &[u8; 32]) -> Hello {
        Hello {
            name: name.to_owned(),
            public_key: self.0.verifying_key().to_bytes(),
            signature: self.0.sign(&signed_bytes(binding)).to_bytes().to_vec(),
            password_proof: password_proof(password, binding),
        }
    }
}

fn signed_bytes(binding: &[u8; 32]) -> Vec<u8> {
    [HELLO_CONTEXT, binding].concat()
}

fn uid(public_key: &[u8; 32]) -> String {
    crate::tls::hex(&Sha256::digest(public_key))
}

/// Returns the client's UID if it holds the key it claims.
pub fn verify_hello(hello: &Hello, binding: &[u8; 32]) -> Option<String> {
    let key = VerifyingKey::from_bytes(&hello.public_key).ok()?;
    let signature = Signature::from_slice(&hello.signature).ok()?;
    key.verify_strict(&signed_bytes(binding), &signature).ok()?;
    Some(uid(&hello.public_key))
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

    #[test]
    fn hello_is_bound_to_key_and_session() {
        let id = Identity::generate();
        let hello = id.hello("a", "", &[1; 32]);
        assert_eq!(verify_hello(&hello, &[1; 32]), Some(id.uid()));
        assert_eq!(verify_hello(&hello, &[2; 32]), None);
        let mut forged = hello.clone();
        forged.public_key = Identity::generate().hello("a", "", &[1; 32]).public_key;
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
