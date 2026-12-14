# Proposal: pairing a phone with a dexd running elsewhere

Status: **proposal; the user answered the first four questions on 2026-12-11 (see decisions.md, "pairing choices"); nothing built.** Answers: transport = pinned HTTPS only (VPN set aside); Full control allowed; password on every remote send; no spending until a limit is set. Follows the decision of 2026-12-11 in `docs/decisions.md` (phones control a dexd that runs elsewhere). Questions for the user are marked **[ask]**. Per CLAUDE.md, answers get recorded in `docs/decisions.md` before any code is written.

## 1. What exists today (checked in the code)

- One secret, the **master token**: a fresh random value written to `rpc.cookie` at every dexd start (`crates/dex-rpc/src/auth.rs`). Every request needs `Authorization: Bearer <token>`. It gives full control. It changes on each restart, so it cannot serve as a long-lived phone login.
- RPC listens on `127.0.0.1:7650`. Other addresses are refused unless `allow_remote = true` (decisions.md, line 18).
- The web UI takes the token from the URL fragment, keeps it in `sessionStorage` (gone when the tab closes), and opens its WebSocket as `ws://host` with the sub-protocol `dex.token.<token>`. Browser connections are accepted only when `Origin` matches `Host`, and the Host check allows only loopback names (a test rejects `192.168.1.5:7650`).
- Sending needs the wallet to be unlocked, which needs its password. The unlock state is global to dexd: if the desktop user has unlocked it, a client holding a token can send.
- There is **no HTTPS**, no per-device identity, and no way to limit what a token may do.

## 2. Goals and non-goals

Goals: a phone (browser or later an app) can view and, if allowed, act on a dexd that runs elsewhere; each phone has its own login that can be seen and revoked; a stolen phone or a leaked token does the least possible damage; a first pairing takes about a minute and needs no typing of long secrets.

Non-goals for this stage: running dexd on the phone; access from the open internet; multiple users or accounts; push notifications.

## 3. Threats this has to survive

| Threat | Answer |
|---|---|
| Someone on the same Wi-Fi reads traffic | Encrypted transport only (section 5) |
| Someone on the network guesses or replays a pairing code | One-time, short-lived, rate-limited, single use (section 4) |
| Phone is lost or stolen | Revoke it from the desktop; limits keep what it can do small; sends need the password (section 6) |
| A malicious web page on the phone calls dexd | Keep the Origin check; tokens never go in URLs after pairing |
| dexd exposed to the internet by mistake | Refuse to listen on a public address unless explicitly configured; show a warning |
| Token stored on the phone is copied | Device tokens are stored only as hashes in dexd; each has an expiry and limits |

## 4. Pairing flow (proposed)

1. On the desktop, the user runs `dex-cli pair` (or presses "Pair a phone" in the UI). dexd makes a **one-time code** (at least 128 bits, shown as a QR code and as text) valid for 2 minutes and for one use. The QR holds the address dexd can be reached at, the code, and dexd's certificate fingerprint (section 5), so the phone can check it is talking to the right dexd.
2. The phone scans the QR, or opens the link. It sends the code and a name it chooses ("Alice's iPhone") to a pairing endpoint.
3. dexd checks the code, then **asks the desktop user to approve** ("Pair 'Alice's iPhone'? Code shown on the phone: 4 digits"). Approval on the desktop stops a stolen QR image from being enough on its own.
4. dexd returns a **device token** (random, 256 bits) once. It stores only a hash, with the name, created time, last-seen time, role and limits. The phone keeps the token (browser: `localStorage` in the installed PWA; app: the secure store).
5. `dex-cli devices` and a Settings screen list paired devices with last-seen times; `dex-cli devices.revoke` removes one at once, and its open connections are closed.

New RPC methods, all documented in `docs/rpc.md` when built: `pair.start`, `pair.complete`, `pair.approve`, `devices.list`, `devices.revoke`. New error codes are added, never renumbered.

Unlike the master token, device tokens **survive restarts**. The master token stays as it is, for local use only; it is never accepted over a remote connection.

## 5. Transport: options **[ask]**

| Option | What it is | Good | Bad |
|---|---|---|---|
| A. VPN only (WireGuard or Tailscale) | dexd listens on the VPN address; the VPN encrypts | No certificate work; works away from home; very little new code | The user must set up a VPN; browsers still call plain `http://` insecure, which blocks the camera and PWA install on some phones |
| B. dexd's own HTTPS with a self-signed certificate pinned at pairing | The QR carries the certificate fingerprint | Works on a home network with no VPN or domain; strong against eavesdropping | Browsers show a certificate warning on first visit and may not let a PWA install; a native app can pin properly |
| C. SSH tunnel | As described earlier | Nothing to build | Not pairing; awkward on a phone |

**Recommendation:** support A and B. A is the secure default for use away from home; B covers the same network. dexd refuses to serve a non-loopback address over plain HTTP, with a plain-English error that says which of the two to use. The page must switch from `ws://` to `wss://` when served over HTTPS (it is hard-coded to `ws://` today).

Check needed before building: does a self-signed pinned certificate work with iOS Safari and Android Chrome as a PWA? I do not know yet; this is the biggest unknown for the browser route, and I would test it first.

## 6. What a device may do: roles and limits **[ask]**

Proposed roles, chosen at pairing and changeable later:

- **View:** balances, history, swaps, offers, network. Cannot spend, place or take offers, or change settings. This is the safe default.
- **Trade:** view, plus placing and taking offers and starting swaps, within a **per-day limit** per coin. Cannot send to outside addresses or touch settings.
- **Full:** everything except changing paired devices and exporting recovery words.

Never available to a remote device whatever its role: `wallet.create`, `wallet.restore`, showing recovery words, creating or revoking devices (this stays on the desktop), `shutdown`.

Questions:
1. Is **View** the right default? **[ask]**
2. Should **sends from a remote device always need the wallet password**, even if the wallet is already unlocked on the desktop? My recommendation is yes: the password is typed on the phone and sent once over the encrypted link, never stored. Without it, a stolen unlocked phone can empty the wallet up to its limit. **[ask]**
3. Daily spend limits: a fixed default (say, nothing until the user sets one) or none? Recommendation: **no spending by default**; the user must set a limit for Trade. **[ask]**
4. Should a large send also need approval on the desktop? Recommendation: optional, off by default.

Swaps matter here: a swap that was started stays safe, because dexd on the desktop completes or refunds it on its own whatever the phone does. A revoked phone cannot cancel it either way.

## 7. Phone-friendly web UI (second step)

Works only after pairing exists. Layout for small screens (the current layout has not been seen on a phone), larger touch targets, a pairing screen, a web app manifest so it installs to the home screen, a service worker kept minimal (cache the static UI, never cache RPC answers), and no reliance on hover (the badge notes are hover-only today). Cameras need HTTPS, which is why the transport choice comes first.

## 8. Tests and checks

- Unit tests: code is one-use, expires, is rate-limited, and is unguessable by length; a revoked token is refused at once, including on an open WebSocket; role and limit checks refuse each forbidden method (a test that lists every RPC method and the role needed, which fails if a new method has no role assigned, so a new method cannot silently become reachable by View).
- Mutation checks as for the scan work (remove each check, a test must fail).
- Real-dexd tests: pair over a loopback TLS connection, revoke, restart (device token survives, master token does not work remotely).
- Manual: iOS Safari and Android Chrome on a real phone, over a VPN and over the pinned-certificate route. I cannot do this here, so I would ask you or another tester to.

## 9. Order of work if approved

1. Decide section 5 (transport) and section 6 (roles, password, limits).
2. Build device tokens, roles and revoke in dexd, with tests (no network change yet).
3. Add HTTPS and the pairing endpoint, test over loopback.
4. Test the browser route on a real phone and settle whether a PWA works with a pinned certificate.
5. Phone layout for the web UI.
6. Flutter app only if step 4 shows the browser route is not good enough.

## 10. Risks I want you to know about

- A remote control to a wallet is a larger attack surface than anything built so far. Every new method must have an explicit role; the "list every method" test is there for that reason.
- I cannot test on phones from this machine, so the browser route (certificate warnings, camera, PWA install) is unverified until you or another tester try it.
- The recommendation to require the password on every remote send makes the phone less convenient. That is a trade the user should choose knowingly.

## 11. Draft role table (for review; 49 methods in `docs/rpc.json`)

V = View, T = Trade (limits apply), F = Full. "Local" = never over a remote connection, desktop only.

| Role needed | Methods |
|---|---|
| **View** | `book.get book.pairs book.subscribe book.unsubscribe book.unwatch book.watch coins.list events.subscribe events.unsubscribe net.info node.info node.methods orders.list swap.quote swap.status swaps.events swaps.export swaps.get swaps.list swaps.outbox swaps.proposals swaps.subscribe swaps.unsubscribe wallet.balance wallet.new_address wallet.status wallet.transactions` |
| **Trade** | `orders.create orders.cancel swap.start swaps.take swaps.accept swaps.reject swaps.propose swaps.receive swaps.abort` (each checked against the daily limit; those that commit coins need the password) |
| **Full** | `wallet.send` (password on every call), `wallet.unlock wallet.lock wallet.rescan swaps.refund_now net.connect net.ban net.unban` |
| **Local only** | `wallet.create wallet.restore wallet.backup_challenge wallet.confirm_backup node.stop` and all device and pairing management |

Open points in this draft: `wallet.new_address` is View because it only reveals a receiving address (it does grow the scanned address set, so a hostile View device could slow scanning; consider Trade). `swaps.export`: checked 2026-12-11 in `export_json` (`crates/dex-swap/src/exec.rs`): it holds the secret *hash*, scripts, funding outputs, a signed refund transaction (which can only pay back to the owner) and a yes/no for "claim signed ahead"; no secret, key or signed claim, so View is fine. `wallet.unlock` from a remote device means typing the password on the phone; confirm that is wanted.
