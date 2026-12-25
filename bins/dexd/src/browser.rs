//! Opens dexd's web page in the user's browser when dexd is started by hand on a desktop.

use std::io::IsTerminal;
use std::net::SocketAddr;

/// Opens `http://<rpc>/ui/#token=...` (the token in the fragment, which browsers never send over the network).
/// Does nothing unless dexd was started from a terminal on a desktop and listens only on this computer, so a service
/// or a server never tries it. The address is printed too, in case no browser starts.
/// `restarted`: dexd restarted itself, so its input is what the last one handed over, not the terminal.
pub fn open_ui(bound: SocketAddr, token: &str, restarted: bool) {
    if !bound.ip().is_loopback() || !(restarted || std::io::stdin().is_terminal()) || !std::io::stderr().is_terminal() || !has_desktop() {
        return;
    }
    let url = format!("http://{bound}/ui/#token={token}");
    if launch(&url) {
        eprintln!("dexd: opening its page in your browser. If it does not open, run `dex-cli ui`. (Turn this off with `dexd --no-browser`, or open_browser = false in dexd.toml.)");
    } else {
        eprintln!("dexd: could not start a browser. Open the page with `dex-cli ui`.");
    }
}

/// Whether there is a desktop to open a page on. Linux needs a display; macOS and Windows have one when a user is logged in.
fn has_desktop() -> bool {
    if cfg!(any(target_os = "macos", windows)) {
        return true;
    }
    // over ssh there is a terminal but the browser would open on the wrong machine, or not at all
    if std::env::var_os("SSH_CONNECTION").is_some() {
        return false;
    }
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

fn launch(url: &str) -> bool {
    let launchers: &[&str] = if cfg!(target_os = "macos") { &["open"] } else if cfg!(windows) { &[] } else { &["xdg-open", "gio open", "sensible-browser"] };
    for l in launchers {
        let mut parts = l.split(' ');
        let mut cmd = std::process::Command::new(parts.next().unwrap_or_default());
        cmd.args(parts).arg(url).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        if cmd.spawn().is_ok() {
            return true;
        }
    }
    #[cfg(windows)]
    {
        return std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn().is_ok();
    }
    #[allow(unreachable_code)]
    false
}
