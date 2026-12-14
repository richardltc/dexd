#!/usr/bin/env python3
"""Survey which light-client services live peers of a coin advertise.

Handshake only: it sends one `version` message, reads the peer's `version`, then closes
the connection. It relays and requests nothing else. It sends a generic user agent and no
personal information.

Usage: probe_peers.py COIN [--max-peers N] [--out FILE]      (COIN: ltc, rdd, divi)
Results are printed and, with --out, written as JSON (used in docs/chains/<coin>.md).
"""

import argparse
import concurrent.futures
import hashlib
import json
import random
import socket
import struct
import sys
import time

# Values from docs/chains/<coin>.md (each cites its source in the coin's repository).
COINS = {
    "btc": {
        "magic": bytes.fromhex("f9beb4d9"),
        "port": 8333,
        "version": 70016,
        "seeds": [
            "seed.bitcoin.sipa.be",
            "dnsseed.bluematt.me",
            "dnsseed.bitcoin.dashjr-list-of-p2p-nodes.us",
            "seed.bitcoin.jonasschnelli.ch",
            "seed.btc.petertodd.net",
            "seed.bitcoin.sprovoost.nl",
            "dnsseed.emzy.de",
            "seed.bitcoin.wiz.biz",
        ],
    },
    "ltc": {
        "magic": bytes.fromhex("fbc0b6db"),
        "port": 9333,
        "version": 70017,
        "seeds": [
            "seed-a.litecoin.loshan.co.uk",
            "dnsseed.thrasher.io",
            "dnsseed.litecointools.com",
            "dnsseed.ltcpool.org",
            "dnsseed.koin-project.com",
        ],
    },
    "rdd": {
        "magic": bytes.fromhex("fbc0b6db"),
        "port": 45444,
        "version": 80016,
        "seeds": [
            "seed.reddcoin.net",
            "reddcoin.com",
            "dnsseed01.redd.ink",
            "dnsseed02.redd.ink",
            "dnsseed03.redd.ink",
        ],
    },
    "divi": {
        "magic": bytes.fromhex("dfa08d8f"),
        "port": 51472,
        "version": 70915,
        "seeds": ["autoseeds.diviseed.diviproject.org", "178.62.195.16", "178.62.221.33", "178.128.251.20"],
    },
}

FLAGS = {
    "NODE_NETWORK": 1 << 0,
    "NODE_BLOOM": 1 << 2,
    "NODE_WITNESS": 1 << 3,
    "NODE_COMPACT_FILTERS": 1 << 6,
    "NODE_NETWORK_LIMITED": 1 << 10,
    "NODE_MWEB": 1 << 24,
    "NODE_MWEB_LIGHT_CLIENT": 1 << 23,
}


def sha256d(b):
    return hashlib.sha256(hashlib.sha256(b).digest()).digest()


def varstr(s):
    b = s.encode()
    return bytes([len(b)]) + b


def netaddr(ip_port=("0.0.0.0", 0)):
    return struct.pack("<Q", 0) + b"\x00" * 10 + b"\xff\xff" + socket.inet_aton(ip_port[0]) + struct.pack(">H", ip_port[1])


def message(magic, command, payload):
    return magic + command.ljust(12, b"\x00") + struct.pack("<I", len(payload)) + sha256d(payload)[:4] + payload


def version_payload(version, peer):
    return (
        struct.pack("<iQq", version, 0, int(time.time()))
        + netaddr(peer)
        + netaddr()
        + struct.pack("<Q", random.getrandbits(64))
        + varstr("/dex-survey:0.1/")
        + struct.pack("<i", 0)
        + b"\x00"  # relay = false: ask for no transactions
    )


def read_exact(sock, n):
    data = b""
    while len(data) < n:
        chunk = sock.recv(n - len(data))
        if not chunk:
            raise ConnectionError("closed")
        data += chunk
    return data


def parse_version(p):
    version, services, _ts = struct.unpack_from("<iQq", p, 0)
    off = 80  # skip addr_recv (26) and addr_from (26) and nonce (8) after the 20 header bytes
    ua_len = p[off]
    ua = p[off + 1 : off + 1 + ua_len].decode(errors="replace")
    height = struct.unpack_from("<i", p, off + 1 + ua_len)[0]
    return {"protocol": version, "services": services, "user_agent": ua, "start_height": height}


def probe(coin, addr):
    c = COINS[coin]
    try:
        with socket.create_connection(addr, timeout=5) as s:
            s.settimeout(6)
            s.sendall(message(c["magic"], b"version", version_payload(c["version"], addr)))
            deadline = time.time() + 8
            while time.time() < deadline:
                header = read_exact(s, 24)
                if header[:4] != c["magic"]:
                    return {"addr": "%s:%d" % addr, "error": "wrong magic"}
                cmd = header[4:16].rstrip(b"\x00")
                length = struct.unpack("<I", header[16:20])[0]
                if length > 1_000_000:
                    return {"addr": "%s:%d" % addr, "error": "oversized message"}
                payload = read_exact(s, length)
                if cmd == b"version":
                    return {"addr": "%s:%d" % addr, **parse_version(payload)}
            return {"addr": "%s:%d" % addr, "error": "no version message"}
    except (OSError, ConnectionError, struct.error, IndexError) as e:
        return {"addr": "%s:%d" % addr, "error": type(e).__name__}


def resolve(coin, limit):
    port = COINS[coin]["port"]
    found = set()
    for seed in COINS[coin]["seeds"]:
        try:
            for info in socket.getaddrinfo(seed, port, socket.AF_INET, socket.SOCK_STREAM):
                found.add((info[4][0], port))
        except OSError:
            pass
    found = list(found)
    random.shuffle(found)
    return found[:limit]


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("coin", choices=sorted(COINS))
    ap.add_argument("--max-peers", type=int, default=30)
    ap.add_argument("--out")
    args = ap.parse_args()

    addrs = resolve(args.coin, args.max_peers)
    print(f"{args.coin}: probing {len(addrs)} peers from DNS seeds", file=sys.stderr)
    with concurrent.futures.ThreadPoolExecutor(max_workers=10) as ex:
        results = list(ex.map(lambda a: probe(args.coin, a), addrs))

    ok = [r for r in results if "services" in r]
    summary = {"coin": args.coin, "probed": len(results), "answered": len(ok), "date": time.strftime("%Y-%m-%d"), "flags": {}}
    for name, bit in FLAGS.items():
        summary["flags"][name] = sum(1 for r in ok if r["services"] & bit)
    summary["protocol_versions"] = sorted({r["protocol"] for r in ok})
    summary["user_agents"] = sorted({r["user_agent"] for r in ok})
    summary["peers"] = results
    print(json.dumps({k: v for k, v in summary.items() if k != "peers"}, indent=2))
    if args.out:
        with open(args.out, "w") as f:
            json.dump(summary, f, indent=2)


if __name__ == "__main__":
    main()
