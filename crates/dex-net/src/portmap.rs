//! Asks the home router to open our port, with NAT-PMP (RFC 6886) and its successor PCP (RFC 6887): a few small UDP
//! packets. It works next to UPnP, which many routers have switched off, and whose search a firewall on this computer
//! often blocks. It also learns why a port cannot be opened, so dexd can tell the user what to do.
//!
//! What a router says is only a hint: other peers check the address (AutoNAT) before anybody is told about it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::time::Duration;
use tokio::net::UdpSocket;

const PORT: u16 = 5351;
/// How long the router is asked to keep the port open. If dexd stops, the router closes it after this time.
const LIFETIME: u32 = 3600;
/// How often to ask again: keeps the port open and notices a restarted router or a new public address.
const RENEW: Duration = Duration::from_secs(600);
/// How often to try again when it did not work (another network, or a changed setting).
const RETRY: Duration = Duration::from_secs(900);
/// How long to wait for an answer, then ask again.
const WAITS: [u64; 4] = [250, 500, 1000, 2000];

/// What came of asking the router.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Router {
    /// Not asked: switched off, or no port to open.
    Off,
    /// No answer yet.
    Asking,
    /// The port is open at this address, says the router.
    Opened(SocketAddrV4),
    /// It answers none of the ways to ask, or there is no router.
    NoAnswer,
    /// It answers, but does not allow ports to be opened.
    Refused,
    /// It has no public address itself: it is behind another router, or the provider shares one address between
    /// customers. The address it has, if it said.
    NotPublic(Option<Ipv4Addr>),
}

/// The router and this computer's address towards it, once known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RouterInfo {
    pub state: Router,
    pub gateway: Option<Ipv4Addr>,
    pub local: Option<Ipv4Addr>,
}

impl RouterInfo {
    pub fn new(state: Router) -> RouterInfo {
        RouterInfo { state, gateway: None, local: None }
    }
}

/// Keeps `port` open until nobody listens to `news`, which gets every change.
pub async fn run(port: u16, news: tokio::sync::mpsc::UnboundedSender<RouterInfo>) {
    let nonce = nonce();
    let mut last = RouterInfo::new(Router::Asking);
    loop {
        let now = match tokio::task::spawn_blocking(gateway).await.ok().flatten() {
            Some(g) => ask(SocketAddrV4::new(g, PORT), port, nonce).await,
            None => RouterInfo::new(Router::NoAnswer),
        };
        if now != last && news.send(now).is_err() {
            return;
        }
        last = now;
        let wait = if matches!(now.state, Router::Opened(_)) { RENEW } else { RETRY };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = news.closed() => return,
        }
    }
}

/// PCP ties a mapping to this value; it only has to differ between programs.
fn nonce() -> [u8; 12] {
    use std::hash::{BuildHasher, Hasher};
    let mut n = [0; 12];
    for part in n.chunks_mut(8) {
        let r = std::collections::hash_map::RandomState::new().build_hasher().finish().to_le_bytes();
        part.copy_from_slice(&r[..part.len()]);
    }
    n
}

async fn ask(router: SocketAddrV4, port: u16, nonce: [u8; 12]) -> RouterInfo {
    let mut info = RouterInfo { gateway: Some(*router.ip()), ..RouterInfo::new(Router::NoAnswer) };
    let Ok(sock) = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await else { return info };
    // connected: packets from anyone but the router are dropped by the system
    if sock.connect(router).await.is_err() {
        return info;
    }
    if let Ok(SocketAddr::V4(a)) = sock.local_addr() {
        info.local = Some(*a.ip());
        info.state = open(&sock, *a.ip(), port, nonce).await;
    }
    info
}

async fn open(sock: &UdpSocket, me: Ipv4Addr, port: u16, nonce: [u8; 12]) -> Router {
    // NAT-PMP: which public address do you have?
    let Some(r) = exchange(sock, &[0, 0], |r| r.len() >= 4 && (r[0] != 0 || r[1] == 128)).await else { return Router::NoAnswer };
    if r[0] != 0 || result(&r) == 1 {
        return open_pcp(sock, me, port, nonce).await;
    }
    let ip = match result(&r) {
        0 if r.len() >= 12 => Ipv4Addr::new(r[8], r[9], r[10], r[11]),
        3 => return Router::NotPublic(None),
        _ => return Router::Refused,
    };
    if !public(ip) {
        return Router::NotPublic(Some(ip).filter(|i| !i.is_unspecified()));
    }
    let mut q = vec![0, 2, 0, 0];
    q.extend(port.to_be_bytes());
    q.extend(port.to_be_bytes());
    q.extend(LIFETIME.to_be_bytes());
    match exchange(sock, &q, |r| r.len() >= 4 && r[0] == 0 && r[1] == 130 && (r.len() < 10 || r[8..10] == port.to_be_bytes())).await {
        None => Router::NoAnswer,
        Some(r) if r.len() >= 16 && result(&r) == 0 => opened(ip, u16::from_be_bytes([r[10], r[11]])),
        Some(_) => Router::Refused,
    }
}

async fn open_pcp(sock: &UdpSocket, me: Ipv4Addr, port: u16, nonce: [u8; 12]) -> Router {
    let mut q = vec![2, 1, 0, 0];
    q.extend(LIFETIME.to_be_bytes());
    q.extend(me.to_ipv6_mapped().octets());
    q.extend(nonce);
    q.extend([6, 0, 0, 0]); // TCP
    q.extend(port.to_be_bytes());
    q.extend(port.to_be_bytes());
    q.extend(Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
    let mine = |r: &[u8]| r.len() >= 4 && r[0] == 2 && r[1] == 129 && (r.len() < 36 || r[24..36] == nonce);
    let Some(r) = exchange(sock, &q, mine).await else { return Router::NoAnswer };
    match r[3] {
        0 if r.len() >= 60 => {
            let ip: [u8; 16] = r[44..60].try_into().expect("16 bytes");
            match IpAddr::from(ip).to_canonical() {
                IpAddr::V4(ip) if public(ip) => opened(ip, u16::from_be_bytes([r[42], r[43]])),
                IpAddr::V4(ip) => Router::NotPublic(Some(ip).filter(|i| !i.is_unspecified())),
                IpAddr::V6(_) => Router::Refused,
            }
        }
        // the router's own connection is down, or the request came through another router
        7 | 12 => Router::NotPublic(None),
        _ => Router::Refused,
    }
}

fn opened(ip: Ipv4Addr, port: u16) -> Router {
    if port == 0 { Router::Refused } else { Router::Opened(SocketAddrV4::new(ip, port)) }
}

fn result(r: &[u8]) -> u16 {
    u16::from_be_bytes([r[2], r[3]])
}

fn public(ip: Ipv4Addr) -> bool {
    crate::node::usable(&libp2p::Multiaddr::from(ip), false)
}

/// Sends `q` until an answer comes that `fits`.
async fn exchange(sock: &UdpSocket, q: &[u8], fits: impl Fn(&[u8]) -> bool) -> Option<Vec<u8>> {
    let mut buf = [0u8; 1100];
    for wait in WAITS {
        sock.send(q).await.ok()?;
        let answer = async {
            loop {
                // an error here means the router has nothing on this port
                let n = sock.recv(&mut buf).await.ok()?;
                if fits(&buf[..n]) {
                    return Some(buf[..n].to_vec());
                }
            }
        };
        if let Ok(r) = tokio::time::timeout(Duration::from_millis(wait), answer).await {
            return r;
        }
    }
    None
}

/// The router this computer sends its internet traffic to.
fn gateway() -> Option<Ipv4Addr> {
    let run = |program: &str, args: &[&str]| {
        let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null()).output().ok()?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    };
    if cfg!(windows) {
        from_windows(&run("route", &["print", "-4", "0.0.0.0"])?)
    } else if cfg!(target_os = "macos") {
        from_mac(&run("/sbin/route", &["-n", "get", "default"])?)
    } else {
        from_linux(&std::fs::read_to_string("/proc/net/route").ok()?)
    }
}

fn real(ip: Ipv4Addr) -> Option<Ipv4Addr> {
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// `/proc/net/route`: destination, gateway and mask as hexadecimal numbers in the computer's own byte order.
fn from_linux(text: &str) -> Option<Ipv4Addr> {
    let routes = text.lines().skip(1).filter_map(|l| {
        let c: Vec<&str> = l.split_whitespace().collect();
        let gateway = u32::from_str_radix(c.get(2)?, 16).ok()?;
        (c[1] == "00000000" && *c.get(7)? == "00000000").then_some(())?;
        Some((c[6].parse::<u32>().ok()?, real(Ipv4Addr::from(gateway.to_ne_bytes()))?))
    });
    routes.min().map(|(_, g)| g)
}

/// `route -n get default`: a line `gateway: 192.168.1.1`.
fn from_mac(text: &str) -> Option<Ipv4Addr> {
    text.lines().find_map(|l| real(l.trim().strip_prefix("gateway:")?.trim().parse().ok()?))
}

/// `route print`: rows of destination, mask, gateway, our address and metric. The headings are in the user's language,
/// the numbers are not.
fn from_windows(text: &str) -> Option<Ipv4Addr> {
    let routes = text.lines().filter_map(|l| {
        let c: Vec<&str> = l.split_whitespace().collect();
        (c.len() == 5 && c[0] == "0.0.0.0" && c[1] == "0.0.0.0").then_some(())?;
        Some((c[4].parse::<u32>().ok()?, real(c[2].parse().ok()?)?))
    });
    routes.min().map(|(_, g)| g)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONCE: [u8; 12] = [7; 12];

    /// A router that answers each request with what `f` makes of it.
    async fn asked(f: impl Fn(&[u8]) -> Vec<Vec<u8>> + Send + 'static) -> Router {
        let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let SocketAddr::V4(at) = s.local_addr().unwrap() else { panic!() };
        let t = tokio::spawn(async move {
            let mut b = [0; 1100];
            while let Ok((n, from)) = s.recv_from(&mut b).await {
                for r in f(&b[..n]) {
                    s.send_to(&r, from).await.unwrap();
                }
            }
        });
        let r = ask(at, 7651, NONCE).await;
        t.abort();
        assert_eq!((r.gateway, r.local), (Some(Ipv4Addr::LOCALHOST), Some(Ipv4Addr::LOCALHOST)));
        r.state
    }

    fn address(ip: [u8; 4]) -> Vec<u8> {
        [&[0, 128, 0, 0, 0, 0, 0, 9][..], &ip].concat()
    }

    #[tokio::test]
    async fn nat_pmp_opens_the_port() {
        let got = asked(|q| match q {
            [0, 0] => vec![vec![0], address([8, 8, 4, 4])], // the first is damaged and passed over
            _ => {
                assert_eq!(q, [0, 2, 0, 0, 0x1d, 0xe3, 0x1d, 0xe3, 0, 0, 0x0e, 0x10]);
                vec![vec![0, 130, 0, 0, 0, 0, 0, 9, 0x1d, 0xe3, 0x20, 0, 0, 0, 0x0e, 0x10]]
            }
        });
        assert_eq!(got.await, Router::Opened("8.8.4.4:8192".parse().unwrap()), "the port the router chose");
    }

    #[tokio::test]
    async fn what_a_router_refuses_is_told_apart() {
        // what the router of the first user answered: it is behind another one
        assert_eq!(asked(|_| vec![vec![0, 128, 0, 3, 0, 0x3b, 0x1c, 0x23, 0, 0, 0, 0]]).await, Router::NotPublic(None));
        for ip in [[192, 168, 1, 7], [100, 70, 1, 1]] {
            assert_eq!(asked(move |_| vec![address(ip)]).await, Router::NotPublic(Some(ip.into())));
        }
        assert_eq!(asked(|_| vec![vec![0, 128, 0, 2]]).await, Router::Refused);
        assert_eq!(asked(|q| vec![if q == [0, 0] { address([8, 8, 4, 4]) } else { vec![0, 130, 0, 2, 0, 0, 0, 9] }]).await, Router::Refused);
        assert_eq!(asked(|_| vec![]).await, Router::NoAnswer);
    }

    #[tokio::test]
    async fn a_router_that_only_speaks_pcp_is_asked_that_way() {
        let router = |code: u8, ip: [u8; 4], nonce: [u8; 12]| {
            move |q: &[u8]| {
                if q[0] == 0 {
                    return vec![vec![2, 128, 0, 1]]; // "I speak version 2"
                }
                assert_eq!((q.len(), &q[..2], &q[20..24], q[36]), (60, &[2, 1][..], &[127, 0, 0, 1][..], 6));
                let mut r = vec![2, 129, 0, code, 0, 0, 0x0e, 0x10];
                r.extend([0; 16]);
                r.extend(nonce);
                r.extend([6, 0, 0, 0, 0x1d, 0xe3, 0x1d, 0xe3]);
                r.extend(Ipv4Addr::from(ip).to_ipv6_mapped().octets());
                vec![r]
            }
        };
        assert_eq!(asked(router(0, [8, 8, 4, 4], NONCE)).await, Router::Opened("8.8.4.4:7651".parse().unwrap()));
        assert_eq!(asked(router(0, [10, 0, 0, 2], NONCE)).await, Router::NotPublic(Some([10, 0, 0, 2].into())));
        assert_eq!(asked(router(2, [0; 4], NONCE)).await, Router::Refused);
        assert_eq!(asked(router(0, [8, 8, 4, 4], [1; 12])).await, Router::NoAnswer, "an answer to someone else");
    }

    #[test]
    fn the_router_is_found_on_every_system() {
        let home = Some(Ipv4Addr::new(192, 168, 68, 1));
        let line = |iface: &str, dest: u32, gw: [u8; 4], metric: u32| format!("{iface}\t{dest:08X}\t{:08X}\t0003\t0\t0\t{metric}\t{:08X}\t0\t0\t0\n", u32::from_ne_bytes(gw), if dest == 0 { 0 } else { 0xffff });
        let text = format!("Iface\tDestination\tGateway\tFlags\n{}{}{}", line("wlan0", 0, [10, 0, 0, 1], 600), line("eth0", 0, [192, 168, 68, 1], 100), line("docker0", 0x11AC, [0; 4], 0));
        assert_eq!(from_linux(&text), home);
        assert_eq!(from_linux("Iface\n"), None);
        assert_eq!(from_mac("   route to: default\ndestination: default\n    gateway: 192.168.68.1\n  interface: en0\n"), home);
        assert_eq!(from_mac("    gateway: fe80::1%en0\n"), None);
        assert_eq!(from_windows("Aktive Routen:\r\n     Netzwerkziel    Netzwerkmaske          Gateway    Schnittstelle Metrik\r\n          0.0.0.0          0.0.0.0      10.8.0.1       10.8.0.2    300\r\n          0.0.0.0          0.0.0.0     192.168.68.1    192.168.68.64     25\r\n        127.0.0.0        255.0.0.0   Auf Verbindung         127.0.0.1    331\r\n"), home);
    }
}
