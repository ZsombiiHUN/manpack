// SPDX-License-Identifier: MPL-2.0
//! QUIC over UDP, also where the system lacks the newer socket options.
//!
//! Quinn's own socket insists on options that Wine and Proton do not all have, and players on Linux run the Windows
//! version there, next to their game. For them there is a plain socket: no congestion marks (ECN), and packets stay at
//! the size that every network carries.

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, Endpoint, EndpointConfig, Runtime, ServerConfig, TokioRuntime, UdpPoller};
use quinn_proto::RandomConnectionIdGenerator;
use std::fmt;
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use tokio::io::ReadBuf;
use tokio::net::UdpSocket;

/// WSAEOPNOTSUPP: this Windows, or what stands in for it, does not know the option
const NOT_SUPPORTED: i32 = 10045;
/// WSAEMSGSIZE: a datagram was larger than the buffer. Elsewhere it is cut off without an error.
const TOO_LARGE: i32 = 10040;

fn lacks_options(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(NOT_SUPPORTED)
}

/// An endpoint that connects to servers. On an IPv6 address it reaches IPv4, too.
pub fn client_endpoint(address: SocketAddr) -> io::Result<Endpoint> {
    match Endpoint::client(address) {
        Err(e) if lacks_options(&e) => plain_client(address),
        result => result,
    }
}

/// Eight random bytes for the number by which a connection's packets are known.
///
/// Quinn's own numbers have only three, and it does not check whether the one for a client that has to prove its address
/// is taken. If it was, that client's packets went to somebody else's connection, and it never got an answer.
fn random_numbers() -> RandomConnectionIdGenerator {
    RandomConnectionIdGenerator::new(8)
}

fn endpoint_config() -> EndpointConfig {
    let mut config = EndpointConfig::default();
    config.cid_generator(|| Box::new(random_numbers()));
    config
}

/// An endpoint that waits for clients.
pub fn server_endpoint(config: ServerConfig, address: SocketAddr) -> io::Result<Endpoint> {
    let socket = std::net::UdpSocket::bind(address)?;
    match Endpoint::new(endpoint_config(), Some(config.clone()), socket, Arc::new(TokioRuntime)) {
        Err(e) if lacks_options(&e) => plain(Some(config), std::net::UdpSocket::bind(address)?),
        result => result,
    }
}

fn plain_client(address: SocketAddr) -> io::Result<Endpoint> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::for_address(address), Type::DGRAM, Some(Protocol::UDP))?;
    if address.is_ipv6() {
        // Then it reaches IPv6 only, which is better than nothing
        let _ = socket.set_only_v6(false);
    }
    socket.bind(&address.into())?;
    plain(None, socket.into())
}

fn plain(server: Option<ServerConfig>, socket: std::net::UdpSocket) -> io::Result<Endpoint> {
    socket.set_nonblocking(true)?;
    let socket = Arc::new(Plain(UdpSocket::from_std(socket)?));
    let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime);
    Endpoint::new_with_abstract_socket(endpoint_config(), server, socket, runtime)
}

#[derive(Debug)]
struct Plain(UdpSocket);

impl AsyncUdpSocket for Plain {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        Box::pin(Writable { socket: self, waiting: None })
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        match self.0.try_send_to(transmit.contents, transmit.destination) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(e),
            // As lost as any other packet; QUIC notices and copes
            _ => Ok(()),
        }
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        buffers: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let (Some(buffer), Some(meta)) = (buffers.first_mut(), meta.first_mut()) else { return Poll::Ready(Ok(0)) };
        loop {
            let mut buffer = ReadBuf::new(buffer);
            match ready!(self.0.poll_recv_from(cx, &mut buffer)) {
                Ok(addr) => {
                    let len = buffer.filled().len();
                    *meta = RecvMeta { len, stride: len, addr, ecn: None, dst_ip: None };
                    return Poll::Ready(Ok(1));
                }
                // Any stranger can cause these two, and Quinn would give up over the first
                Err(e) if e.raw_os_error() == Some(TOO_LARGE) => {}
                Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }

    /// Nothing here forbids routers to split packets, so Quinn must not try larger ones.
    fn may_fragment(&self) -> bool {
        true
    }
}

/// Each connection waits with one of its own; the socket itself would only remember the last to ask.
struct Writable {
    socket: Arc<Plain>,
    waiting: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>>,
}

impl fmt::Debug for Writable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Writable").finish_non_exhaustive()
    }
}

impl UdpPoller for Writable {
    fn poll_writable(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        let socket = self.socket.clone();
        let waiting = self.waiting.get_or_insert_with(|| Box::pin(async move { socket.0.writable().await }));
        let result = ready!(waiting.as_mut().poll(cx));
        self.waiting = None;
        Poll::Ready(result)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a test may fail loudly")]
mod tests {
    use super::*;
    use crate::{client_config, generate_certificate, server_config};
    use quinn::ConnectionIdGenerator;
    use std::collections::HashSet;
    use std::net::Ipv6Addr;

    #[test]
    fn connections_do_not_share_numbers() {
        // Of Quinn's own, about 300 would be there twice
        let mut numbers = random_numbers();
        let different: HashSet<_> = (0..100_000).map(|_| numbers.generate_cid().to_vec()).collect();
        assert_eq!(different.len(), 100_000);
    }

    #[tokio::test]
    async fn the_plain_socket_carries_quic_and_survives_strangers() {
        let (cert, key) = generate_certificate().unwrap();
        let listen = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let server = plain(Some(server_config(cert, key).unwrap()), listen).unwrap();
        let address = server.local_addr().unwrap();

        // Larger than any QUIC packet, and from somebody who is gone when the answer comes
        for size in [1, 1200, 9000, 60_000] {
            // Macs do not send such packets, unless their owner changes a setting
            if cfg!(target_os = "macos") && size > 9216 {
                continue;
            }
            let stranger = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            stranger.send_to(&vec![0xC5; size], address).unwrap();
        }

        let echo = tokio::spawn(async move {
            let connection = server.accept().await.unwrap().await.unwrap();
            let voice = connection.read_datagram().await.unwrap();
            connection.send_datagram(voice).unwrap();
            let (mut send, mut recv) = connection.accept_bi().await.unwrap();
            let data = recv.read_to_end(1 << 21).await.unwrap();
            send.write_all(&data).await.unwrap();
            send.finish().unwrap();
            connection.closed().await;
        });

        // An IPv6 socket to an IPv4 server, as the app does it
        let mut client = plain_client((Ipv6Addr::UNSPECIFIED, 0).into())
            .or_else(|_| plain_client("0.0.0.0:0".parse().unwrap()))
            .unwrap();
        client.set_default_client_config(client_config().unwrap());
        let connection = client.connect(address, "manpack").unwrap().await.unwrap();
        connection.send_datagram(vec![7; 1000].into()).unwrap();
        assert_eq!(connection.read_datagram().await.unwrap(), vec![7; 1000]);
        let (mut send, mut recv) = connection.open_bi().await.unwrap();
        let data: Vec<u8> = (0..1_000_000u32).map(|n| (n % 251) as u8).collect();
        send.write_all(&data).await.unwrap();
        send.finish().unwrap();
        assert!(recv.read_to_end(1 << 21).await.unwrap() == data);
        connection.close(0u32.into(), b"");
        echo.await.unwrap();
    }
}
