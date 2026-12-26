// SPDX-License-Identifier: MPL-2.0
//! Makes the server reachable from the internet: asks the router, over `UPnP`, to pass the server's port on to this PC, and
//! finds out under which address others can join.

use igd_next::aio::tokio::{Tokio, search_gateway};
use igd_next::{AddPortError, PortMappingProtocol, SearchOptions};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::time::Duration;
use tokio::sync::oneshot;

/// In seconds. The router closes the port by itself if the server crashes.
const LEASE: u32 = 3600;
/// A router forgets its ports when it restarts, so this is also how long players may be locked out after that.
const RENEW: Duration = Duration::from_secs(600);
/// For closing the port when the server stops
const CLOSE_TIME: Duration = Duration::from_secs(3);

type Gateway = igd_next::aio::Gateway<Tokio>;

/// How players on the internet reach the server
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reach {
    /// This machine has an internet address of its own.
    Direct(IpAddr),
    /// The router passes the port on. This is its internet address.
    Opened(IpAddr),
    /// The router did as asked, but is itself behind another one, whose address we do not know.
    BehindAnother(IpAddr),
    Failed(String),
}

/// Keeps the port open until `stop` is used or dropped, then closes it. Calls `report` at first and when something
/// changes. Returns at once if the server only listens for this PC.
pub async fn keep_open(listen: SocketAddr, mut stop: oneshot::Receiver<()>, report: impl Fn(&Reach)) {
    let Some(local) = local_address(listen) else { return };
    if is_public(*local.ip()) {
        report(&Reach::Direct(IpAddr::V4(*local.ip())));
        return;
    }
    let mut last = None;
    let mut opened = None;
    loop {
        // Asked anew each time, since the network may have changed
        let attempt = async {
            let Some(local) = local_address(listen) else { return Err("this PC has no network".to_owned()) };
            open(SearchOptions::default(), local).await
        };
        let reach = tokio::select! {
            result = attempt => match result {
                Ok((gateway, address)) => {
                    opened = Some(gateway);
                    match address {
                        IpAddr::V4(v4) if !is_public(v4) => Reach::BehindAnother(address),
                        _ => Reach::Opened(address),
                    }
                }
                Err(reason) => Reach::Failed(reason),
            },
            _ = &mut stop => break,
        };
        if last.as_ref() != Some(&reach) {
            report(&reach);
            last = Some(reach);
        }
        tokio::select! {
            () = tokio::time::sleep(RENEW) => {}
            _ = &mut stop => break,
        }
    }
    if let Some(gateway) = opened {
        let _ = tokio::time::timeout(CLOSE_TIME, gateway.remove_port(PortMappingProtocol::UDP, listen.port())).await;
    }
}

/// Opens the port, or renews it. Returns the router's internet address as well.
async fn open(mut options: SearchOptions, local: SocketAddrV4) -> Result<(Gateway, IpAddr), String> {
    // On a PC with a VPN the question could otherwise go out the wrong way
    options.bind_addr = SocketAddrV4::new(*local.ip(), 0).into();
    let gateway = search_gateway(options).await.map_err(|_| "no router answered that can open ports (UPnP)")?;
    let port = local.port();
    let add = |lease| gateway.add_port(PortMappingProtocol::UDP, port, local.into(), lease, "Manpack");
    let mut result = add(LEASE).await;
    if matches!(result, Err(AddPortError::OnlyPermanentLeasesSupported)) {
        result = add(0).await;
    }
    result.map_err(|e| match e {
        AddPortError::PortInUse => format!("the router already passes UDP {port} on to another device"),
        AddPortError::ActionNotAuthorized => "the router does not allow this PC to open ports".to_owned(),
        e => format!("the router refused: {e}"),
    })?;
    let address = gateway.get_external_ip().await.map_err(|e| format!("the router does not tell its address: {e}"))?;
    Ok((gateway, address))
}

/// Where the router should pass the port on to. None if nobody else can reach the server anyway.
fn local_address(listen: SocketAddr) -> Option<SocketAddrV4> {
    let ip = match listen.ip() {
        ip if ip.is_unspecified() => {
            // Sends nothing, only asks the system which way it would go to an address on the internet
            let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
            socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
            socket.local_addr().ok()?.ip()
        }
        ip => ip,
    };
    match ip {
        IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_unspecified() => Some(SocketAddrV4::new(v4, listen.port())),
        _ => None,
    }
}

/// Not one of the ranges for home networks, providers' shared addresses (RFC 6598) and the like
fn is_public(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    let shared = a == 100 && (64..128).contains(&b);
    !(ip.is_private() || ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || shared)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "a test may fail loudly")]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, UdpSocket};

    const SERVICE: &str = "urn:schemas-upnp-org:service:WANIPConnection:1";

    /// A router on this PC that answers as real ones do. `refuse` is the error code for ports with a time limit.
    async fn router(refuse: Option<u16>) -> (SearchOptions, Arc<Mutex<Vec<String>>>) {
        let web = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let search = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut options = SearchOptions::default();
        options.broadcast_address = search.local_addr().unwrap();
        options.timeout = Some(Duration::from_secs(5));
        // Normally not taken for a router
        options.allowed_gateway_ips = vec![Ipv4Addr::LOCALHOST.into()];
        let location = format!("http://{}/root.xml", web.local_addr().unwrap());
        tokio::spawn(async move {
            let mut question = [0; 1500];
            while let Ok((_, from)) = search.recv_from(&mut question).await {
                let answer = format!("HTTP/1.1 200 OK\r\nLOCATION: {location}\r\nST: {SERVICE}\r\n\r\n");
                let _ = search.send_to(answer.as_bytes(), from).await;
            }
        });
        let calls = Arc::new(Mutex::new(Vec::new()));
        let seen = calls.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = web.accept().await {
                let mut request = Vec::new();
                while !complete(&request) {
                    if stream.read_buf(&mut request).await.unwrap() == 0 {
                        break;
                    }
                }
                let request = String::from_utf8(request).unwrap();
                let (status, body) = answer(&request, refuse);
                if request.starts_with("POST") {
                    seen.lock().unwrap().push(request);
                }
                let head = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                stream.write_all((head + &body).as_bytes()).await.unwrap();
            }
        });
        (options, calls)
    }

    fn complete(request: &[u8]) -> bool {
        let text = String::from_utf8_lossy(request).to_lowercase();
        let Some((head, body)) = text.split_once("\r\n\r\n") else { return false };
        let length =
            head.lines().find_map(|l| l.strip_prefix("content-length:")).map_or(0, |l| l.trim().parse().unwrap());
        body.len() >= length
    }

    fn answer(request: &str, refuse: Option<u16>) -> (&'static str, String) {
        let reply = |name: &str, inside: &str| {
            let body = format!("<u:{name}Response xmlns:u=\"{SERVICE}\">{inside}</u:{name}Response>");
            ("200 OK", envelope(&body))
        };
        if request.starts_with("GET /root.xml") {
            let service = format!(
                "<service><serviceType>{SERVICE}</serviceType><controlURL>/control</controlURL>\
                 <SCPDURL>/schema.xml</SCPDURL></service>"
            );
            let device = |kind: &str, inside: &str| {
                format!("<device><deviceType>urn:schemas-upnp-org:device:{kind}:1</deviceType>{inside}</device>")
            };
            let wan = device("WANConnectionDevice", &format!("<serviceList>{service}</serviceList>"));
            let wan = device("WANDevice", &format!("<deviceList>{wan}</deviceList>"));
            let root = device("InternetGatewayDevice", &format!("<deviceList>{wan}</deviceList>"));
            ("200 OK", format!("<?xml version=\"1.0\"?><root xmlns=\"urn:schemas-upnp-org:device-1-0\">{root}</root>"))
        } else if request.starts_with("GET /schema.xml") {
            let action = |name: &str, arguments: &[&str]| {
                let arguments = arguments
                    .iter()
                    .map(|a| format!("<argument><name>New{a}</name><direction>in</direction></argument>"));
                format!(
                    "<action><name>{name}</name><argumentList>{}</argumentList></action>",
                    arguments.collect::<String>()
                )
            };
            let add = [
                "RemoteHost",
                "ExternalPort",
                "Protocol",
                "InternalPort",
                "InternalClient",
                "Enabled",
                "PortMappingDescription",
                "LeaseDuration",
            ];
            let actions = action("AddPortMapping", &add)
                + &action("DeletePortMapping", &["RemoteHost", "ExternalPort", "Protocol"])
                + &action("GetExternalIPAddress", &[]);
            let list = format!("<actionList>{actions}</actionList>");
            ("200 OK", format!("<scpd xmlns=\"urn:schemas-upnp-org:service-1-0\">{list}</scpd>"))
        } else if request.contains("GetExternalIPAddress") {
            reply("GetExternalIPAddress", "<NewExternalIPAddress>203.0.113.7</NewExternalIPAddress>")
        } else if request.contains("DeletePortMapping") {
            reply("DeletePortMapping", "")
        } else if let Some(code) = refuse
            && !request.contains("<NewLeaseDuration>0<")
        {
            let error = format!("<errorCode>{code}</errorCode><errorDescription>no</errorDescription>");
            let detail = format!("<UPnPError xmlns=\"urn:schemas-upnp-org:control-1-0\">{error}</UPnPError>");
            let fault =
                format!("<faultcode>s:Client</faultcode><faultstring>UPnPError</faultstring><detail>{detail}</detail>");
            ("500 Internal Server Error", envelope(&format!("<s:Fault>{fault}</s:Fault>")))
        } else {
            reply("AddPortMapping", "")
        }
    }

    fn envelope(body: &str) -> String {
        format!(
            "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\">\
             <s:Body>{body}</s:Body></s:Envelope>"
        )
    }

    #[tokio::test]
    async fn asks_the_router_for_the_port() {
        let (options, calls) = router(None).await;
        let (gateway, address) = open(options, "127.0.0.1:24800".parse().unwrap()).await.unwrap();
        assert_eq!(address, IpAddr::from([203, 0, 113, 7]));
        gateway.remove_port(PortMappingProtocol::UDP, 24800).await.unwrap();
        let calls = calls.lock().unwrap();
        let add = calls.iter().find(|c| c.contains("AddPortMapping")).unwrap();
        for part in [
            "<NewExternalPort>24800<",
            "<NewInternalPort>24800<",
            "<NewInternalClient>127.0.0.1<",
            "<NewProtocol>UDP<",
            "<NewLeaseDuration>3600<",
        ] {
            assert!(add.contains(part), "{part} is missing in {add}");
        }
        assert!(calls.last().unwrap().contains("DeletePortMapping"));
    }

    #[tokio::test]
    async fn some_routers_only_open_ports_for_good() {
        let (options, calls) = router(Some(725)).await;
        open(options, "127.0.0.1:24800".parse().unwrap()).await.unwrap();
        assert_eq!(calls.lock().unwrap().iter().filter(|c| c.contains("AddPortMapping")).count(), 2);
    }

    #[tokio::test]
    async fn says_why_the_port_stays_closed() {
        for (code, reason) in [(718, "another device"), (606, "does not allow")] {
            let (options, _) = router(Some(code)).await;
            let error = open(options, "127.0.0.1:24800".parse().unwrap()).await.err().unwrap();
            assert!(error.contains(reason), "{code}: {error}");
        }
        let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let mut options = SearchOptions::default();
        options.broadcast_address = silent.local_addr().unwrap();
        options.timeout = Some(Duration::from_millis(300));
        let error = open(options, "127.0.0.1:24800".parse().unwrap()).await.err().unwrap();
        assert!(error.contains("no router answered"), "{error}");
    }

    #[tokio::test]
    async fn a_server_for_this_pc_alone_stays_closed() {
        let (_stop, stopped) = oneshot::channel();
        keep_open("127.0.0.1:24800".parse().unwrap(), stopped, |reach| unreachable!("{reach:?}")).await;
    }

    #[test]
    fn knows_internet_addresses() {
        for (ip, public) in [
            ("8.8.8.8", true),
            ("100.63.255.255", true),
            ("100.64.0.1", false),
            ("100.127.255.255", false),
            ("192.168.0.1", false),
            ("10.0.0.1", false),
            ("172.16.0.1", false),
            ("169.254.1.1", false),
            ("0.0.0.0", false),
        ] {
            assert_eq!(is_public(ip.parse().unwrap()), public, "{ip}");
        }
    }
}
