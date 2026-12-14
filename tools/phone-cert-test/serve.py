#!/usr/bin/env python3
"""Throwaway test: serve a page over HTTPS with a self-signed certificate so a
phone can show what pinned-certificate pairing would look like.
Usage: python3 serve.py <this computer's LAN address> [port]   (default port 8443)
Nothing here is part of dexd."""
import http.server, ssl, subprocess, sys, os, json
host = sys.argv[1]; port = int(sys.argv[2]) if len(sys.argv) > 2 else 8443
here = os.path.dirname(os.path.abspath(__file__)); work = os.path.join(here, "out"); os.makedirs(work, exist_ok=True)
crt, key = os.path.join(work, "cert.pem"), os.path.join(work, "key.pem")
if not os.path.exists(crt):
    subprocess.check_call(["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes",
        "-keyout", key, "-out", crt, "-days", "30", "-subj", "/CN=dexd-test", "-addext", f"subjectAltName=IP:{host}"], stderr=subprocess.DEVNULL)
    os.chmod(key, 0o600)
fp = subprocess.check_output(["openssl", "x509", "-in", crt, "-noout", "-fingerprint", "-sha256"]).decode().strip()
print(fp)
FILES = {"/": ("index.html", "text/html"), "/manifest.json": ("manifest.json", "application/manifest+json"),
         "/sw.js": ("sw.js", "application/javascript"), "/icon.svg": ("icon.svg", "image/svg+xml")}
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        f = FILES.get(self.path.split("?")[0])
        if self.path.startswith("/ping"):
            body, ct = json.dumps({"ok": True}).encode(), "application/json"
        elif f:
            body, ct = open(os.path.join(here, f[0]), "rb").read(), f[1]
        else:
            self.send_error(404); return
        self.send_response(200); self.send_header("Content-Type", ct); self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store"); self.end_headers(); self.wfile.write(body)
    def log_message(self, fmt, *a): print(self.client_address[0], fmt % a)
s = http.server.ThreadingHTTPServer(("0.0.0.0", port), H)
c = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); c.load_cert_chain(crt, key); s.socket = c.wrap_socket(s.socket, server_side=True)
print(f"Open https://{host}:{port}/ on the phone (same Wi-Fi). Ctrl-C to stop.")
s.serve_forever()
