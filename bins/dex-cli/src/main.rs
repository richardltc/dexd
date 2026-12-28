//! dex-cli: calls dexd's JSON-RPC methods from the command line.
//!
//! Examples:
//!   dex-cli wallet.create            (asks for a password)
//!   dex-cli wallet.unlock timeout_secs=600
//!   dex-cli node.methods             (lists every method)

mod check;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;
use dex_rpc::client::{self, ClientError};
use serde_json::{Map, Value};
use zeroize::Zeroize;

/// Command-line client for dexd.
#[derive(Parser, Debug)]
#[command(
    name = "dex-cli",
    version,
    about,
    after_help = "Parameters are name=value pairs; values are read as JSON when they parse, otherwise as text.\n\
                  Run `dex-cli node.methods` to list every method. Passwords are asked for when not given."
)]
struct Args {
    /// dexd's data folder, where rpc.cookie is (default: ~/.dexd).
    #[arg(long, value_name = "DIR")]
    datadir: Option<PathBuf>,
    /// The network dexd runs on: mainnet, testnet or regtest (finds the right rpc.cookie).
    #[arg(long, value_name = "NET", default_value_t = dex_types::Network::Mainnet)]
    network: dex_types::Network,
    /// dexd's RPC address.
    #[arg(long, value_name = "ADDR", default_value_t = SocketAddr::from(([127, 0, 0, 1], dex_types::DEFAULT_RPC_PORT)))]
    rpc: SocketAddr,
    /// Print the raw JSON answer instead of the short readable form (for scripts).
    #[arg(long)]
    json: bool,
    /// Method to call, e.g. wallet.status. Or a shortcut: `quote 1.5 LTC RDD`, `swap 1.5 LTC RDD`, `balance`, `receive LTC`, `pair [view|full]`, `devices`, `unpair <id>`, `update`, `check` (a self-test for support).
    method: String,
    /// Parameters, as name=value.
    params: Vec<String>,
}

fn main() -> ExitCode {
    match run(Args::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("{msg}");
            }
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), String> {
    let datadir = args
        .datadir
        .clone()
        .or_else(dex_types::default_datadir)
        .ok_or("cannot find a home folder; pass --datadir")?;
    if args.method == "check" {
        let (text, ok) = check::run(&datadir, args.network, args.rpc);
        println!("{text}");
        return if ok { Ok(()) } else { Err(String::new()) };
    }
    let cookie = dex_types::network_dir(&datadir, args.network).join("rpc.cookie");
    let token = std::fs::read_to_string(&cookie)
        .map_err(|_| format!("dexd does not seem to be running on {} ({} not found). Start it with: dexd --network {}", args.network, cookie.display(), args.network))?;

    if let Some(done) = shortcut(&args, token.trim())? {
        return done;
    }
    let mut params = Map::new();
    for p in &args.params {
        let (k, v) = p.split_once('=').ok_or_else(|| format!("parameter `{p}` must look like name=value"))?;
        // Amounts, addresses and secrets are text: `amount=1.5` must never become a floating-point number.
        let text_only = matches!(k, "amount" | "fee_per_kb" | "address" | "coin" | "password" | "words" | "name" | "code" | "backup");
        let value = if text_only { Value::String(v.to_owned()) } else { serde_json::from_str(v).unwrap_or_else(|_| Value::String(v.to_owned())) };
        params.insert(k.to_owned(), value);
    }
    prompt_for_secrets(&args.method, &mut params)?;

    let result = client::call(args.rpc, token.trim(), &args.method, Value::Object(params.clone()));
    // Wipe secrets typed at prompts.
    for key in ["password", "words"] {
        if let Some(Value::String(s)) = params.get_mut(key) {
            s.zeroize();
        }
    }
    match result {
        Ok(v) => {
            println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
            Ok(())
        }
        Err(ClientError::Connect(e)) => Err(format!("cannot connect to dexd at {}: {e}. Is it running?", args.rpc)),
        Err(e) => Err(e.to_string()),
    }
}

/// Asks for passwords and recovery words without echoing them, so they never land in shell history.
fn prompt_for_secrets(method: &str, params: &mut Map<String, Value>) -> Result<(), String> {
    let ask = |prompt: &str| rpassword::prompt_password(prompt).map_err(|e| format!("cannot read from terminal: {e}"));
    let needs_password = matches!(method, "wallet.create" | "wallet.restore" | "wallet.unlock" | "wallet.auto_unlock_on" | "people.id_backup" | "people.id_restore");
    if method == "wallet.restore" && !params.contains_key("words") {
        params.insert("words".into(), Value::String(ask("Recovery words (hidden, separated by spaces): ")?));
    }
    if needs_password && !params.contains_key("password") {
        let password = ask(if method.starts_with("people.") { "Password of the ID backup: " } else { "Wallet password: " })?;
        if !matches!(method, "wallet.unlock" | "people.id_restore") {
            let mut again = ask("Repeat the password: ")?;
            let same = again == password;
            again.zeroize();
            if !same {
                return Err("The passwords do not match. Nothing was changed.".into());
            }
        }
        params.insert("password".into(), Value::String(password));
    }
    Ok(())
}

fn call(args: &Args, token: &str, method: &str, params: Value) -> Result<Value, String> {
    client::call(args.rpc, token, method, params).map_err(|e| match e {
        ClientError::Connect(e) => format!("cannot connect to dexd at {}: {e}. Is it running?", args.rpc),
        e => e.to_string(),
    })
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn looks_like_amount(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '.') && s.chars().any(|c| c.is_ascii_digit())
}

/// `quote 1.5 LTC RDD` or `quote LTC 200 RDD`: what to give and what to get, as the RPC wants them.
fn give_get(words: &[String]) -> Result<(String, String), String> {
    match words {
        [a, c1, c2] if looks_like_amount(a) => Ok((format!("{a} {c1}"), c2.clone())),
        [c1, a, c2] if looks_like_amount(a) => Ok((c1.clone(), format!("{a} {c2}"))),
        _ => Err("write it as: quote 1.5 LTC RDD (give 1.5 LTC, get RDD) or quote LTC 200 RDD (give LTC, get 200 RDD)".into()),
    }
}

fn print_quote(q: &Value) {
    let pair = text(q, "pair");
    let (base, quote) = pair.split_once('-').unwrap_or(("", ""));
    println!("You give:   {}", text(q, "give"));
    println!("You get:    {}", text(q, "get"));
    println!("Arrives:    {} in your wallet, after the network fee", text(q, "receive"));
    println!("Price:      {} {quote} per {base}", text(q, "price"));
    if let Some(fees) = q.get("fees").and_then(Value::as_array) {
        let list: Vec<String> = fees.iter().map(|f| text(f, "text")).collect();
        println!("Fees:       {} (estimates)", list.join(", "));
    }
    let mins = q.get("estimated_duration_secs").and_then(Value::as_u64).unwrap_or(0) / 60;
    println!("Takes:      about {mins} minutes (dexd must stay running until it is done)");
    if let Some(fills) = q.get("fills").and_then(Value::as_array)
        && fills.len() > 1
    {
        println!("Orders:     {} orders are used", fills.len());
    }
    for w in q.get("warnings").and_then(Value::as_array).into_iter().flatten() {
        println!("Warning:    {}", w.as_str().unwrap_or_default());
    }
}

/// The commands that wrap the high-level calls. Returns `None` when `method` is an ordinary RPC method.
fn shortcut(args: &Args, token: &str) -> Result<Option<Result<(), String>>, String> {
    let show = |v: &Value| println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    match args.method.as_str() {
        "quote" | "swap" => {
            let (give, get) = give_get(&args.params)?;
            let q = call(args, token, "swap.quote", serde_json::json!({"give": give, "get": get}))?;
            if args.json && args.method == "quote" {
                show(&q);
                return Ok(Some(Ok(())));
            }
            print_quote(&q);
            if args.method == "quote" {
                return Ok(Some(Ok(())));
            }
            eprint!("\nStart this swap? [y/N] ");
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer).map_err(|e| format!("cannot read your answer: {e}"))?;
            if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                println!("Nothing was started.");
                return Ok(Some(Ok(())));
            }
            let started = call(args, token, "swap.start", serde_json::json!({"quote_id": text(&q, "quote_id")}))?;
            let swaps = started.get("swaps").and_then(Value::as_array).cloned().unwrap_or_default();
            for w in started.get("warnings").and_then(Value::as_array).into_iter().flatten() {
                println!("Warning: {}", w.as_str().unwrap_or_default());
            }
            follow(args, token, &swaps)?;
            Ok(Some(Ok(())))
        }
        "balance" => {
            let v = call(args, token, "wallet.balance", serde_json::json!({}))?;
            if args.json {
                show(&v);
            } else {
                for b in v.as_array().into_iter().flatten() {
                    let mut extra = Vec::new();
                    for (key, what) in [("in_offers", "of it in your offers"), ("for_swaps", "of it set aside for swaps"), ("unconfirmed", "unconfirmed"), ("immature", "not yet spendable"), ("locked_in_swaps", "more locked in swaps")] {
                        let t = text(b, key);
                        if !t.is_empty() && t != "0" && t != "0.0" {
                            extra.push(format!("{t} {what}"));
                        }
                    }
                    let more = if extra.is_empty() { String::new() } else { format!("  ({})", extra.join(", ")) };
                    let scanning = if b.get("scanning").and_then(Value::as_bool).unwrap_or(false) { "  [still reading the chain]" } else { "" };
                    println!("{:<5} {} spendable{more}{scanning}", text(b, "coin"), text(b, "confirmed"));
                }
            }
            Ok(Some(Ok(())))
        }
        "receive" => {
            let coin = args.params.first().ok_or("say which coin: dex-cli receive LTC")?;
            let v = call(args, token, "wallet.new_address", serde_json::json!({"coin": coin}))?;
            if args.json {
                show(&v);
            } else {
                println!("{}", text(&v, "address"));
            }
            Ok(Some(Ok(())))
        }
        "pair" => {
            let role = args.params.first().map_or("view", String::as_str);
            let offer = call(args, token, "pair.start", serde_json::json!({"role": role}))?;
            let secs = offer.get("expires_in_secs").and_then(Value::as_u64).unwrap_or(120);
            let url = offer.get("url").and_then(Value::as_str);
            if let Some(url) = url {
                println!("Scan this with the phone's camera (or open the address), within {secs} seconds. The phone will warn that the certificate is not known: that is expected, because dexd made it itself.\n");
                println!("{}", qr_text(url));
                println!("  {url}\n\nCertificate fingerprint (SHA-256), to compare if you want to be sure:\n  {}\n\nThe device may be given the role \"{}\". After it asks, approve it here.\nWaiting for the device...", offer.get("fingerprint").and_then(Value::as_str).unwrap_or(""), text(&offer, "role"));
            } else {
                println!("Pairing code (works once, for {secs} seconds):\n\n  {}\n\nThe device may be given the role \"{}\". Send the code and a name for the device to http://{}/pair, then approve it here.\n(To pair a phone over your network, turn on [remote] in dexd.toml and restart dexd.)\nWaiting for the device...", text(&offer, "code"), text(&offer, "role"), args.rpc);
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs + 5);
            while std::time::Instant::now() < deadline {
                let pending = call(args, token, "pair.pending", serde_json::json!({}))?;
                if let Some(p) = pending.as_array().and_then(|a| a.first()) {
                    print!("\nA device named \"{}\" wants to pair with the role \"{}\". Is that your device? Approve? [y/N] ", text(p, "name"), text(p, "role"));
                    std::io::Write::flush(&mut std::io::stdout()).ok();
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer).map_err(|e| e.to_string())?;
                    let id = text(p, "id");
                    if answer.trim().eq_ignore_ascii_case("y") {
                        let d = call(args, token, "pair.approve", serde_json::json!({"id": id}))?;
                        println!("Paired \"{}\" ({}). Remove it any time with: dex-cli unpair {}", text(&d, "name"), text(&d, "role"), text(&d, "id"));
                    } else {
                        call(args, token, "pair.reject", serde_json::json!({"id": id}))?;
                        println!("Turned the device away.");
                    }
                    return Ok(Some(Ok(())));
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            println!("\nNo device paired in time. The code has expired; run dex-cli pair again.");
            Ok(Some(Ok(())))
        }
        "devices" => {
            let v = call(args, token, "devices.list", serde_json::json!({}))?;
            if args.json {
                show(&v);
            } else if v.as_array().is_none_or(Vec::is_empty) {
                println!("No devices are paired. Pair one with: dex-cli pair");
            } else {
                for d in v.as_array().into_iter().flatten() {
                    let seen = d.get("last_seen").and_then(Value::as_u64).unwrap_or(0);
                    println!("{}  {:<8} {:<24} last seen {}", text(d, "id"), text(d, "role"), text(d, "name"), ago(seen));
                }
            }
            Ok(Some(Ok(())))
        }
        "unpair" => {
            let id = args.params.first().ok_or("say which device: dex-cli unpair <id> (dex-cli devices lists them)")?;
            let done = call(args, token, "devices.revoke", serde_json::json!({"id": id}))?;
            println!("{}", if done.as_bool().unwrap_or(false) { "The device has been removed; its login stops working at once." } else { "There is no such device." });
            Ok(Some(Ok(())))
        }
        "update" => {
            let st = call(args, token, "update.check", serde_json::json!({}))?;
            if args.json {
                show(&st);
                return Ok(Some(Ok(())));
            }
            let (cur, latest) = (text(&st, "current"), text(&st, "latest"));
            if let Some(v) = st.get("installed").and_then(Value::as_str) {
                println!("dexd {v} is already installed. Restart dexd to use it (`dex-cli update.restart`; you will need to unlock your wallet again).");
            } else if !st.get("available").and_then(Value::as_bool).unwrap_or(false) {
                println!("dexd {cur} is the newest version.");
            } else {
                println!("A newer dexd is available: {latest} (you have {cur}).\nNotes: {}", text(&st, "page"));
                if let Some(n) = st.get("note").and_then(Value::as_str) {
                    println!("{n}");
                }
                if st.get("can_install").and_then(Value::as_bool).unwrap_or(false) {
                    println!("\nInstalling checks the download against the project's release signature first, keeps your current program as dexd.previous, and does not restart dexd or touch a running swap.");
                    eprint!("Download and install {latest} now? [y/N] ");
                    let mut answer = String::new();
                    std::io::stdin().read_line(&mut answer).map_err(|e| format!("cannot read your answer: {e}"))?;
                    if matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                        let done = call(args, token, "update.install", serde_json::json!({}))?;
                        println!("{}", text(&done, "note"));
                        eprint!("Restart dexd now, so that it uses {latest}? (swaps must be finished; you will unlock the wallet again) [y/N] ");
                        let mut again = String::new();
                        std::io::stdin().read_line(&mut again).map_err(|e| format!("cannot read your answer: {e}"))?;
                        if matches!(again.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                            let msg = call(args, token, "update.restart", serde_json::json!({}))?;
                            println!("{}", msg.as_str().unwrap_or("dexd is restarting."));
                        }
                    } else {
                        println!("Nothing was installed.");
                    }
                }
            }
            Ok(Some(Ok(())))
        }
        "ui" => {
            // the token goes in the URL fragment, which browsers never send over the network
            let url = format!("http://{}/ui/#token={token}", args.rpc);
            println!("Opening dexd in your browser. If nothing opens, copy this address into a browser on this computer:\n\n  {url}\n\nIt contains dexd's access token: do not share it.");
            if !open_in_browser(&url) {
                println!("\n(Could not start a browser automatically.)");
            }
            Ok(Some(Ok(())))
        }
        _ => Ok(None),
    }
}

/// A QR code as text: black and white blocks (explicit colours, so it scans on any terminal theme), two rows of
/// modules per line of text.
fn qr_text(data: &str) -> String {
    use qrcode::{Color, EcLevel, QrCode};
    let Ok(code) = QrCode::with_error_correction_level(data.as_bytes(), EcLevel::L) else { return String::new() };
    let w = code.width() as i32;
    let colors = code.to_colors();
    let dark = |x: i32, y: i32| x >= 0 && y >= 0 && x < w && y < w && colors[(y * w + x) as usize] == Color::Dark;
    let quiet = 2;
    let mut out = String::new();
    let mut y = -quiet;
    while y < w + quiet {
        out.push_str("  ");
        for x in -quiet..w + quiet {
            // foreground colour is the upper module, background the lower one
            let (top, bottom) = (dark(x, y), dark(x, y + 1));
            out.push_str(&format!("\x1b[{};{}m\u{2580}", if top { 30 } else { 97 }, if bottom { 40 } else { 107 }));
        }
        out.push_str("\x1b[0m\n");
        y += 2;
    }
    out
}

/// "5 minutes ago", for a Unix time.
fn ago(then: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let s = now.saturating_sub(then);
    match s {
        0..=89 => "just now".into(),
        90..=5399 => format!("{} minutes ago", s / 60),
        5400..=129_599 => format!("{} hours ago", s / 3600),
        _ => format!("{} days ago", s / 86_400),
    }
}

/// Asks the desktop to open `url`. True if a launcher started.
fn open_in_browser(url: &str) -> bool {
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

/// Prints each swap's plain-English status whenever it changes, until all have finished. The swaps keep running
/// inside dexd if this is interrupted.
fn follow(args: &Args, token: &str, swaps: &[Value]) -> Result<(), String> {
    let ids: Vec<String> = swaps.iter().map(|s| text(s, "swap_id")).collect();
    let mut last = vec![String::new(); ids.len()];
    println!("\nStarted. dexd keeps the swap going if you close this; follow it with: dex-cli swap.status swap_id=<id>");
    loop {
        let mut all_done = true;
        for (i, id) in ids.iter().enumerate() {
            let s = call(args, token, "swap.status", serde_json::json!({"swap_id": id}))?;
            let line = format!("{} ({}%)", text(&s, "status"), s.get("progress_percent").and_then(Value::as_u64).unwrap_or(0));
            if line != last[i] {
                println!("[{}] {line}", &id[..8.min(id.len())]);
                if let Some(a) = s.get("user_action").and_then(Value::as_str) {
                    println!("      -> {a}");
                }
                last[i] = line;
            }
            if !s.get("finished").and_then(Value::as_bool).unwrap_or(false) {
                all_done = false;
            }
        }
        if all_done {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(5));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn quote_words_become_give_and_get() {
        assert_eq!(give_get(&w(&["1.5", "LTC", "RDD"])).unwrap(), ("1.5 LTC".into(), "RDD".into()));
        assert_eq!(give_get(&w(&["LTC", "200", "RDD"])).unwrap(), ("LTC".into(), "200 RDD".into()));
        assert!(give_get(&w(&["LTC", "RDD"])).is_err());
        assert!(give_get(&w(&["LTC", "RDD", "DIVI"])).is_err());
        assert!(give_get(&w(&[])).is_err());
    }
}
