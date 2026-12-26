// SPDX-License-Identifier: MPL-2.0
//! Keeps passwords in the settings file unreadable to anybody but this Windows user on this PC. Elsewhere only the
//! file's rights protect them, as is usual there for keys.

use manpack_proto::{hex, unhex};
use serde::{Deserialize, Deserializer, Serializer};

const PREFIX: &str = "protected:";

pub fn serialize<S: Serializer>(password: &str, serializer: S) -> Result<S::Ok, S::Error> {
    if password.is_empty() {
        return serializer.serialize_str("");
    }
    let sealed = protect(password.as_bytes()).ok_or_else(|| serde::ser::Error::custom("cannot protect a password"))?;
    serializer.serialize_str(&format!("{PREFIX}{}", hex(&sealed)))
}

/// Also takes a plain password, from older settings or typed in by hand. One that this user cannot read, for example
/// from another PC, is forgotten.
pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let text = String::deserialize(deserializer)?;
    let Some(sealed) = text.strip_prefix(PREFIX) else { return Ok(text) };
    let password = unhex(sealed).and_then(|s| unprotect(&s)).and_then(|p| String::from_utf8(p).ok());
    Ok(password.unwrap_or_default())
}

#[cfg(windows)]
fn protect(data: &[u8]) -> Option<Vec<u8>> {
    dpapi(data, true)
}

#[cfg(windows)]
fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    dpapi(data, false)
}

#[cfg(windows)]
fn dpapi(data: &[u8], protect: bool) -> Option<Vec<u8>> {
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB { cbData: data.len().try_into().ok()?, pbData: data.as_ptr().cast_mut() };
    let mut output = CRYPT_INTEGER_BLOB { cbData: 0, pbData: null_mut() };
    // SAFETY: the input outlives the call, which only reads it. On success the output is a block of cbData bytes
    // that is ours to free.
    unsafe {
        let done = if protect {
            CryptProtectData(
                &raw const input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        } else {
            CryptUnprotectData(
                &raw const input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output,
            )
        };
        if done == 0 || output.pbData.is_null() {
            return None;
        }
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Some(result)
    }
}

/// Elsewhere the file's permissions must do.
#[cfg(not(windows))]
#[expect(clippy::unnecessary_wraps, reason = "it may fail on Windows")]
fn protect(data: &[u8]) -> Option<Vec<u8>> {
    Some(data.to_vec())
}

#[cfg(not(windows))]
#[expect(clippy::unnecessary_wraps, reason = "it may fail on Windows")]
fn unprotect(data: &[u8]) -> Option<Vec<u8>> {
    Some(data.to_vec())
}
