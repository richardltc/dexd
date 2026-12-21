# Deploying `dex-gateway`

`dex-gateway` is a public, non-custodial edge server for `dex` mobile clients ([spec](spec/08-mobile-gateway.md)). It holds no user private keys and requires no Electrum server or coin daemon.

You can run it either **behind Caddy** (recommended for automatic Let's Encrypt HTTPS) or **standalone**.

---

## Option 1: Behind Caddy (Recommended — Automatic HTTPS)

1. Build `dex-gateway`:
   ```bash
   cargo build --release -p dex-gateway
   ```

2. Run `dex-gateway` bound to loopback only:
   ```bash
   ./target/release/dex-gateway \
     --network mainnet \
     --listen 127.0.0.1:7660 \
     --datadir /var/lib/dex-gateway \
     --peer LTC=127.0.0.1:9333 \
     --peer RDD=127.0.0.1:45444
   ```

3. Point a domain (e.g. `gateway.example.com`) at your server's IP and copy [Caddyfile.example](../bins/dex-gateway/Caddyfile.example) to `/etc/caddy/Caddyfile`, replacing the domain name:
   ```caddyfile
   gateway.example.com {
       reverse_proxy 127.0.0.1:7660
   }
   ```

4. Reload Caddy (`sudo systemctl reload caddy`). Caddy automatically obtains and renews Let's Encrypt certificates and proxies both HTTP JSON-RPC and WebSocket subscriptions (`market.subscribe`).

---

## Option 2: Standalone (No Proxy)

Run `dex-gateway` directly on a network interface:

```bash
./target/release/dex-gateway \
  --network mainnet \
  --listen 0.0.0.0:7660 \
  --datadir /var/lib/dex-gateway
```

**The mobile app only connects over `https://`** (plain `http://` only to the phone itself, 2026-12-21), so a gateway a phone uses needs TLS in front of it with a certificate the phone trusts.

Use standalone mode for:
- **Regtest and development** with clients other than the phone app.
- **Behind a VPN** (Tailscale can issue the HTTPS certificate with `tailscale serve`).
- **Your own reverse proxy** (nginx, Traefik, HAProxy) terminating TLS in front of `127.0.0.1:7660`.

> **Note on public internet traffic:** Always terminate HTTPS in front of `dex-gateway` on public networks. Built-in ACME (e.g. via `rustls-acme`) can be added later as an opt-in Cargo feature if you want single-binary Let's Encrypt without Caddy.

---

## Standalone with HTTPS by IP address (no domain, no proxy)

Add `--tls` (needs `--datadir`):

```bash
./target/release/dex-gateway --network mainnet --listen 0.0.0.0:7660 --datadir /var/lib/dex-gateway --tls
```

On first start the gateway makes its own certificate (`gateway-cert.der`, `gateway-key.der`, the key owner-only) and logs its SHA-256 fingerprint at every start. In the app enter `https://<ip>:7660` and that fingerprint. The app then trusts that certificate only.

Copy the fingerprint from the server's own log, over SSH or another channel you trust, not from what a browser shows. The gateway never replaces the certificate by itself: keep the two files with your backups, or every app has to be given the new fingerprint.

## Quick health check

With `--tls`, use `curl -k https://…`.

```bash
curl -s http://127.0.0.1:7660/ \
  -H 'Content-Type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"gateway.info","params":{}}'
```

## Running as a systemd service

A hardened example unit is at [dex-gateway.service.example](../bins/dex-gateway/dex-gateway.service.example). Install the binary and enable it with:

```bash
sudo install -m 0755 target/release/dex-gateway /usr/local/bin/dex-gateway
sudo useradd --system --home-dir /var/lib/dex-gateway --shell /usr/sbin/nologin dex-gateway || true
sudo cp bins/dex-gateway/dex-gateway.service.example /etc/systemd/system/dex-gateway.service
sudo systemctl daemon-reload
sudo systemctl enable --now dex-gateway
sudo systemctl status dex-gateway
```

Add `--peer LTC=HOST:9333 --peer RDD=HOST:45444` to `ExecStart` to sync live coin blocks over P2P.
