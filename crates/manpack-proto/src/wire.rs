// SPDX-License-Identifier: MPL-2.0
use serde::{Serialize, de::DeserializeOwned};

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error("connection lost: {0}")]
    Read(#[from] quinn::ReadExactError),
    #[error("connection lost: {0}")]
    Write(#[from] quinn::WriteError),
    #[error("malformed message")]
    Malformed(#[from] postcard::Error),
    #[error("message of {0} bytes is too large")]
    TooLarge(usize),
}

pub async fn send<T: Serialize>(stream: &mut quinn::SendStream, message: &T) -> Result<(), WireError> {
    let body = postcard::to_stdvec(message)?;
    let length = u32::try_from(body.len()).map_err(|_| WireError::TooLarge(body.len()))?;
    stream.write_all(&[&length.to_le_bytes()[..], &body].concat()).await?;
    Ok(())
}

/// Not cancel-safe: keep one task reading a stream.
pub async fn recv<T: DeserializeOwned>(stream: &mut quinn::RecvStream, max: usize) -> Result<T, WireError> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).await?;
    let length = u32::from_le_bytes(length) as usize;
    if length > max {
        return Err(WireError::TooLarge(length));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    Ok(postcard::from_bytes(&body)?)
}
