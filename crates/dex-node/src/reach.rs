//! Says in plain words whether other people can connect to this dexd directly, and if not, what to do about it.

use dex_net::{NetInfo, Router};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ReachDto {
    /// `direct`, `relay` (others reach this dexd through another one), `none` (only this dexd can start connections) or
    /// `checking`.
    pub state: String,
    /// One or two plain sentences.
    pub summary: String,
    /// Why it is not direct, as far as dexd can tell; `null` when it is, or while checking.
    pub reason: Option<String>,
    /// What the user can do to be reached directly, in order. Empty when there is nothing to do.
    pub steps: Vec<String>,
}

pub(crate) fn describe(i: &NetInfo) -> ReachDto {
    let (state, summary) = match i.nat.as_str() {
        "public" => ("direct", "Other people can connect to you directly."),
        "private" if !i.relays.is_empty() => ("relay", "Other people reach you through another dexd. Swaps work this way; a direct connection is faster and depends on nobody else."),
        "private" => ("none", "Other people cannot connect to you at the moment. You can still connect to them."),
        _ if i.peers.is_empty() => ("checking", "Not connected to anyone yet."),
        _ => ("checking", "Checking whether other people can connect to you directly."),
    };
    let (reason, steps) = if i.nat == "private" { advice(i) } else { (None, vec![]) };
    ReachDto { state: state.into(), summary: summary.into(), reason, steps }
}

fn port_of(i: &NetInfo) -> Option<u16> {
    i.listen_addrs.iter().find_map(|a| {
        let text = a.to_string();
        let mut parts = text.strip_prefix("/ip4/")?.split('/');
        let ip = parts.next()?;
        (!ip.starts_with("127.") && parts.next()? == "tcp" && !text.contains("p2p-circuit")).then_some(())?;
        parts.next()?.parse().ok()
    })
}

fn advice(i: &NetInfo) -> (Option<String>, Vec<String>) {
    let Some(port) = port_of(i) else { return (Some("This dexd is not set to listen for others.".into()), vec![]) };
    let r = &i.router;
    let page = r.gateway.map_or("your router's settings page".to_string(), |g| format!("your router's settings page (usually http://{g})"));
    let me = r.local.map_or("this computer".to_string(), |l| format!("this computer ({l})"));
    let forward = format!("Or forward TCP port {port} to {me} there. It is often called port forwarding or virtual server.");
    let firewall = format!("If this computer has a firewall, let it accept TCP port {port}.");
    let (reason, steps) = match r.state {
        // 100.64.0.0/10 is only ever used by providers
        Router::NotPublic(Some(ip)) if ip.octets()[0] == 100 => (
            "Your internet provider shares one public address between several customers, so no setting on your router can help.",
            vec!["Ask your internet provider for a public IPv4 address of your own. Some give one for free.".into()],
        ),
        Router::NotPublic(_) => (
            "Your router has no public address of its own. Most often it is connected to a second router, such as the box from your internet provider.",
            vec![
                format!("If you have two routers, open {page} and switch it to access point (or bridge) mode. Then only one router is left, and dexd can set it up by itself."),
                format!("Or forward TCP port {port} twice: on the provider's box to your own router, and on your own router to {me}."),
                "If you have only one router, your internet provider shares one address between customers. Ask for a public IPv4 address of your own.".into(),
            ],
        ),
        Router::Opened(_) => ("Your router says it opened the port, but others still cannot connect.", vec![firewall, "If that is not it, your internet provider may block incoming connections. Ask them.".into()]),
        Router::Refused => ("Your router does not let programs open ports.", vec![format!("Open {page} and switch on UPnP, NAT-PMP or PCP. dexd then does the rest."), forward, firewall]),
        Router::NoAnswer => ("Your router did not answer when dexd asked it to open a port.", vec![format!("Open {page} and switch on UPnP, NAT-PMP or PCP. dexd then does the rest."), forward, firewall]),
        Router::Off => ("dexd is not asking your router to open a port.", vec![format!("Set upnp = true under [p2p] in dexd.toml and restart dexd, or forward TCP port {port} to {me} on your router."), firewall]),
        Router::Asking => return (Some("dexd is asking your router to open a port.".into()), vec![]),
    };
    (Some(reason.into()), steps)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dex_net::RouterInfo;

    fn info(nat: &str, relays: usize, state: Router) -> NetInfo {
        let me = dex_net::PeerId::random();
        NetInfo {
            peer_id: me,
            listen_addrs: vec!["/ip4/127.0.0.1/tcp/7000".parse().unwrap(), "/ip4/192.168.68.64/tcp/7651".parse().unwrap()],
            peers: vec![],
            known: vec![],
            nat: nat.into(),
            external_addrs: vec![],
            relays: vec![me; relays],
            router: RouterInfo { state, gateway: Some([192, 168, 68, 1].into()), local: Some([192, 168, 68, 64].into()) },
            bans: vec![],
        }
    }

    #[test]
    fn each_case_says_what_to_do() {
        let d = describe(&info("public", 0, Router::NoAnswer));
        assert_eq!((d.state.as_str(), d.reason, d.steps.len()), ("direct", None, 0));
        assert_eq!(describe(&info("unknown", 0, Router::NoAnswer)).state, "checking");
        assert_eq!(describe(&info("private", 0, Router::NoAnswer)).state, "none");

        let d = describe(&info("private", 1, Router::NotPublic(None)));
        assert_eq!(d.state, "relay");
        assert!(d.reason.unwrap().contains("second router") && d.steps[0].contains("http://192.168.68.1") && d.steps[1].contains("7651") && d.steps[1].contains("192.168.68.64"));
        let d = describe(&info("private", 1, Router::NotPublic(Some([100, 70, 0, 1].into()))));
        assert!(d.reason.unwrap().contains("provider") && d.steps.len() == 1);
        for r in [Router::NoAnswer, Router::Refused, Router::Off, Router::Opened("8.8.8.8:7651".parse().unwrap())] {
            let d = describe(&info("private", 1, r));
            assert!(d.steps.iter().any(|s| s.contains("TCP port 7651")), "{r:?}");
        }
    }
}
