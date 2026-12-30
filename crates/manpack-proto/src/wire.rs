// SPDX-License-Identifier: MPL-2.0
use crate::{MAX_CLIENT_MESSAGE, Message, Version};
use serde::Serialize;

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

/// None for a kind of message that only newer programs know. Not cancel-safe: keep one task reading a stream.
pub async fn recv<T: Message>(stream: &mut quinn::RecvStream, max: usize) -> Result<Option<T>, WireError> {
    Ok(decode(&body(stream, max).await?)?)
}

/// The first message of an app, whatever its version
pub async fn recv_version(stream: &mut quinn::RecvStream) -> Result<Version, WireError> {
    Ok(decode_version(&body(stream, MAX_CLIENT_MESSAGE).await?)?)
}

fn decode<T: Message>(body: &[u8]) -> postcard::Result<Option<T>> {
    let (kind, _) = postcard::take_from_bytes::<u32>(body)?;
    if kind < T::KINDS { postcard::from_bytes(body).map(Some) } else { Ok(None) }
}

fn decode_version(body: &[u8]) -> postcard::Result<Version> {
    let ((kind, major), rest) = postcard::take_from_bytes::<(u32, u16)>(body)?;
    if kind != 0 {
        return Err(postcard::Error::DeserializeBadEnum);
    }
    // Missing before 5.1, and nobody knows what other major versions put there
    Ok(Version { major, minor: postcard::from_bytes(rest).unwrap_or(0) })
}

async fn body(stream: &mut quinn::RecvStream, max: usize) -> Result<Vec<u8>, WireError> {
    let mut length = [0; 4];
    stream.read_exact(&mut length).await?;
    let length = u32::from_le_bytes(length) as usize;
    if length > max {
        return Err(WireError::TooLarge(length));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await?;
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientMessage, PROTOCOL, ServerMessage};

    #[test]
    fn versions_understand_each_other() {
        // What 0.3 reads and writes
        #[derive(Debug, PartialEq, Serialize, serde::Deserialize)]
        enum Old {
            Version(u16),
        }
        let bytes = postcard::to_stdvec(&ClientMessage::Version(PROTOCOL)).unwrap();
        assert_eq!(postcard::from_bytes::<Old>(&bytes), Ok(Old::Version(PROTOCOL.major)));
        assert_eq!(decode_version(&bytes), Ok(PROTOCOL));
        let old = postcard::to_stdvec(&Old::Version(5)).unwrap();
        assert_eq!(decode_version(&old), Ok(Version { major: 5, minor: 0 }));
        // Another major version may go on in any way
        assert_eq!(decode_version(&[0, 6, 0xff]).map(|v| v.major), Ok(6));
        for bad in [&[][..], &[0], &[1, 5], &[0, 0xff]] {
            assert!(decode_version(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_messages_of_an_unknown_kind_are_skipped() {
        fn check<T: Message + std::fmt::Debug>() {
            let mut bytes = postcard::to_stdvec(&T::KINDS).unwrap();
            bytes.extend([0xff; 9]);
            assert!(decode::<T>(&bytes).unwrap().is_none());
            // The last kind that there is
            let last = postcard::to_stdvec(&(T::KINDS - 1)).unwrap();
            assert!(!matches!(decode::<T>(&[&last[..], &[0; 50]].concat()), Ok(None)));
            // Not even a number
            assert!(decode::<T>(&[]).is_err() && decode::<T>(&[0xff; 6]).is_err());
        }
        check::<ClientMessage>();
        check::<ServerMessage>();
        // More at the end of a message does no harm
        assert_eq!(decode(&[1, 0xff]).ok().flatten(), None::<ClientMessage>);
        let moved = ServerMessage::ClientMoved { client: 1, channel: 2 };
        let longer = [&postcard::to_stdvec(&moved).unwrap()[..], &[1, 2, 3]].concat();
        assert_eq!(decode(&longer), Ok(Some(moved)));
    }
}
