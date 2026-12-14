//! `dex-cli check`: a self-test that prints what is wrong in plain words, so a tester can paste the output into a
//! message. It works without dexd running (it then checks the folder and says dexd is not running). It never prints
//! the access token, recovery words or any key.

use dex_rpc::client::{self, ClientError};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::Path;

struct Report {
    lines: Vec<String>,
    problems: u32,
}

impl Report {
    fn ok(&mut self, s: impl AsRef<str>) {
        self.lines.push(format!("ok    {}", s.as_ref()));
    }
    fn info(&mut self, s: impl AsRef<str>) {
        self.lines.push(format!("      {}", s.as_ref()));
    }
    fn bad(&mut self, s: impl AsRef<str>) {
        self.problems += 1;
        self.lines.push(format!("FAIL  {}", s.as_ref()));
    }
}

/// Groups that must not be able to open the data folder (Windows names, as `icacls` prints them).
#[cfg(any(windows, test))]
const BROAD: [&str; 4] = ["Everyone", "BUILTIN\\Users", "NT AUTHORITY\\Authenticated Users", "Users"];

/// The names `icacls` lists in its answer (`path NAME:(perm)` first line, then `     NAME:(perm)` lines).
#[cfg(any(windows, test))]
fn principals(icacls_output: &str, path: &str) -> Vec<String> {
    icacls_output
        .lines()
        .filter_map(|l| {
            let l = l.strip_prefix(path).unwrap_or(l).trim();
            let (name, perms) = l.split_once(":(")?;
            (!name.is_empty() && perms.contains(')')).then(|| name.trim().to_string())
        })
        .collect()
}

#[cfg(any(windows, test))]
fn broad_among(names: &[String]) -> Vec<String> {
    names.iter().filter(|n| BROAD.iter().any(|b| n.eq_ignore_ascii_case(b))).cloned().collect()
}

fn check_folder(r: &mut Report, dir: &Path) {
    if !dir.is_dir() {
        r.info(format!("the data folder {} does not exist yet (dexd creates it on first start)", dir.display()));
        return;
    }
    r.ok(format!("data folder: {}", dir.display()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(dir) {
            Ok(m) if m.permissions().mode() & 0o077 == 0 => r.ok(format!("only you can open the folder (mode {:o})", m.permissions().mode() & 0o777)),
            Ok(m) => r.bad(format!("other users can open the data folder (mode {:o}); run: chmod 700 {}", m.permissions().mode() & 0o777, dir.display())),
            Err(e) => r.bad(format!("cannot read the folder's permissions: {e}")),
        }
    }
    #[cfg(windows)]
    {
        let shown = dir.display().to_string();
        match std::process::Command::new("icacls").arg(dir).output() {
            Ok(o) if o.status.success() => {
                let text = String::from_utf8_lossy(&o.stdout).into_owned();
                let names = principals(&text, &shown);
                let broad = broad_among(&names);
                if names.is_empty() {
                    r.bad("could not read the folder's access list from icacls");
                } else if broad.is_empty() && names.len() == 1 {
                    r.ok(format!("only one account can open the folder: {}", names[0]));
                } else if broad.is_empty() {
                    r.info(format!("these accounts can open the folder: {} (expected just you; SYSTEM and Administrators are normal on some setups)", names.join(", ")));
                } else {
                    r.bad(format!("these groups can open the data folder: {}. The wallet should be private to your account.", broad.join(", ")));
                }
                for l in text.lines().filter(|l| !l.trim().is_empty()) {
                    r.info(format!("icacls: {}", l.trim_end()));
                }
            }
            Ok(o) => r.bad(format!("icacls failed: {}", String::from_utf8_lossy(&o.stdout).trim())),
            Err(e) => r.bad(format!("cannot run icacls: {e}")),
        }
    }
}

fn fetch(rpc: SocketAddr, token: &str, method: &str) -> Result<Value, String> {
    client::call(rpc, token, method, json!({})).map_err(|e| match e {
        ClientError::Connect(e) => format!("cannot connect: {e}"),
        e => e.to_string(),
    })
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("?")
}

/// Runs every check; returns the text and whether all passed.
pub fn run(datadir: &Path, network: dex_types::Network, rpc: SocketAddr) -> (String, bool) {
    let mut r = Report { lines: vec![], problems: 0 };
    r.info(format!("dex-cli {} on {} {}, network {network}", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH));
    check_folder(&mut r, datadir);
    let net_dir = dex_types::network_dir(datadir, network);
    let cookie = net_dir.join("rpc.cookie");
    let token = match std::fs::read_to_string(&cookie) {
        Ok(t) => {
            r.ok("the access token file exists (its contents are never shown)");
            t.trim().to_string()
        }
        Err(_) => {
            r.bad(format!("dexd is not running on {network}: {} is missing. Start it with: dexd --network {network}", cookie.display()));
            return finish(r);
        }
    };
    match fetch(rpc, &token, "node.info") {
        Ok(v) => r.ok(format!("dexd {} answers on {rpc} (up {} s, network {})", s(&v, "version"), v.get("uptime_secs").and_then(Value::as_u64).unwrap_or(0), s(&v, "network"))),
        Err(e) => {
            r.bad(format!("dexd does not answer on {rpc}: {e}. Is it running?"));
            return finish(r);
        }
    }
    match fetch(rpc, &token, "wallet.status") {
        Ok(v) => {
            let exists = v.get("exists").and_then(Value::as_bool).unwrap_or(false);
            r.ok(format!("wallet: {}", if exists { "exists" } else { "none yet (create one with: dex-cli wallet.create)" }));
        }
        Err(e) => r.bad(format!("wallet.status failed: {e}")),
    }
    match fetch(rpc, &token, "net.info") {
        Ok(v) => {
            let peers = v.get("peers").and_then(Value::as_array).map_or(0, Vec::len);
            let reach = s(&v, "reachability");
            if peers > 0 {
                r.ok(format!("connected to {peers} peer(s)"));
            } else {
                r.bad("not connected to any peer yet (wait a minute, then run this again; check that outgoing connections to port 7651 are allowed)");
            }
            r.info(format!("reachability: {reach} (private means other peers reach you through a relay)"));
            let relays = v.get("relays").and_then(Value::as_array).map_or(0, Vec::len);
            if relays > 0 {
                r.info(format!("relays for you: {relays}"));
            }
            if let Some(a) = v.get("external_addrs").and_then(Value::as_array) {
                for a in a.iter().filter_map(Value::as_str).take(3) {
                    r.info(format!("reachable at: {a}"));
                }
            }
            r.info(format!("this dexd's peer id: {}", s(&v, "peer_id")));
        }
        Err(e) => r.bad(format!("net.info failed: {e}")),
    }
    match fetch(rpc, &token, "coins.list") {
        Ok(Value::Array(coins)) if coins.is_empty() => r.info("no coins are being followed"),
        Ok(Value::Array(coins)) => {
            for c in &coins {
                r.info(format!(
                    "{}: {}, {} peer(s), height {} of {}",
                    s(c, "coin"),
                    s(c, "state"),
                    c.get("peers").and_then(Value::as_u64).unwrap_or(0),
                    c.get("tip_height").and_then(Value::as_u64).unwrap_or(0),
                    c.get("peer_height").and_then(Value::as_u64).unwrap_or(0)
                ));
            }
        }
        Ok(_) => {}
        Err(e) => r.bad(format!("coins.list failed: {e}")),
    }
    finish(r)
}

fn finish(mut r: Report) -> (String, bool) {
    let verdict = if r.problems == 0 { "All checks passed.".to_string() } else { format!("{} problem(s) found; the FAIL lines say what to do.", r.problems) };
    r.lines.push(String::new());
    r.lines.push(verdict);
    (r.lines.join("\n"), r.problems == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICACLS: &str = "C:\\Users\\me\\.dexd NT AUTHORITY\\SYSTEM:(OI)(CI)(F)\n               BUILTIN\\Users:(OI)(CI)(RX)\n               DESKTOP\\me:(OI)(CI)(F)\n\nSuccessfully processed 1 files; Failed processing 0 files\n";

    #[test]
    fn icacls_output_is_read_and_broad_groups_are_found() {
        let names = principals(ICACLS, "C:\\Users\\me\\.dexd");
        assert_eq!(names, ["NT AUTHORITY\\SYSTEM", "BUILTIN\\Users", "DESKTOP\\me"]);
        assert_eq!(broad_among(&names), ["BUILTIN\\Users"]);
        let private = "C:\\x DESKTOP\\me:(OI)(CI)(F)\n\nSuccessfully processed 1 files; Failed processing 0 files\n";
        let n = principals(private, "C:\\x");
        assert_eq!(n, ["DESKTOP\\me"]);
        assert!(broad_among(&n).is_empty());
    }

    #[test]
    fn nothing_running_is_reported_without_a_panic() {
        let dir = std::env::temp_dir().join("dexcli-check-test-nonexistent");
        let (text, ok) = run(&dir, dex_types::Network::Regtest, "127.0.0.1:1".parse().unwrap());
        assert!(!ok && text.contains("is not running"), "{text}");
        assert!(!text.to_lowercase().contains("token:"));
    }
}
