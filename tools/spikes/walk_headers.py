#!/usr/bin/env python3
"""Collect older checkpoint candidates (height, hash) for BTC, LTC, RDD or DIVI over the P2P network.

Walks the header chain from the genesis block with `getheaders` (2,000 headers a time) from one peer, keeps the hash at
every multiple of SPACING, then asks other peers, one per /16 netgroup, whether they know each hash (getheaders with
the hash as the locator must return headers that build on it). Only hashes that at least MIN_AGREE peers in distinct
netgroups know are written. Handshake and header requests only; sends no transactions.

RDD peers older than 4.22.9.6 follow the chain with the bad block 6,728,799, so they are skipped.

Usage: walk_headers.py COIN [--spacing N] [--agree N]       Output: results/<coin>-old-checkpoints.json
"""

import argparse
import json
import os
import random
import socket
import struct
import sys
import time

import fetch_checkpoints as F
import probe_peers as P

GENESIS = {
    "btc": "000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f",
    "ltc": "12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2",
    "rdd": "b868e0d95a3c3c0e0dadc67ee587aaf9dc8acbf99e3b4b3110fad4eb74c1decc",
    "divi": "00000e258596876664989374c7ee36445cf5f4f80889af415cc32478214394ea",
}
# about three months of blocks
SPACING = {"btc": 12_960, "ltc": 51_840, "rdd": 129_600, "divi": 129_600}
UA = []
_orig_pv = P.parse_version


def _pv(p):
    r = _orig_pv(p)
    UA.append(r["user_agent"])
    return r


P.parse_version = _pv


def new_peer(coin, addrs, avoid=()):
    while True:
        a = random.choice(addrs)
        if F.netgroup(a) in avoid:
            continue
        n = len(UA)
        try:
            p = F.Peer(coin, a)
        except (OSError, ConnectionError, struct.error, IndexError):
            continue
        p.ua = UA[-1] if len(UA) > n else "?"
        if coin == "rdd":
            try:
                parts = [int(x) for x in p.ua.strip("/").split(":")[1].split(".")]
            except (IndexError, ValueError):
                p.close()
                continue
            if parts + [0] * (4 - len(parts)) < [4, 22, 9, 6]:
                p.close()
                continue
        return p


def get_headers(p, coin, locator):
    """Hashes (internal byte order) of up to 2000 headers that follow `locator`, in order."""
    if coin == "divi":
        # Divi peers ignore getheaders (docs/chains/divi.md): getblocks answers with an inv of up to 500 block hashes
        p.send("getblocks", struct.pack("<i", p.c["version"]) + b"\x01" + locator + b"\x00" * 32)
        end, prev = time.time() + 20, locator
        while time.time() < end:
            try:
                cmd, payload = p.read()
            except socket.timeout:
                continue
            if cmd == "ping":
                p.send("pong", payload)
            elif cmd == "inv":
                n, off = F.varint(payload, 0)
                if n < 50:
                    continue
                out = []
                for _ in range(n):
                    t, h = struct.unpack_from("<I32s", payload, off)
                    off += 36
                    if t & 0x3FFFFFFF == 2:
                        out.append((h, prev))
                        prev = h
                return out
        return []
    p.send("getheaders", struct.pack("<i", p.c["version"]) + b"\x01" + locator + b"\x00" * 32)
    end = time.time() + 30
    while time.time() < end:
        cmd, payload = p.read()
        if cmd == "ping":
            p.send("pong", payload)
        elif cmd == "headers":
            n, off = F.varint(payload, 0)
            out = []
            for _ in range(n):
                size = 112 if coin == "divi" and struct.unpack_from("<i", payload, off)[0] > 3 else 80
                hdr = payload[off:off + size]
                out.append((P.sha256d(hdr), hdr[4:36]))
                off += size
                _, off = F.varint(payload, off)
                if coin == "rdd" and struct.unpack_from("<i", hdr, 0)[0] > 2:
                    _, off = F.varint(payload, off)  # proof-of-stake headers carry a (zero) block signature length too
            return out
    raise TimeoutError("no headers")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("coin", choices=sorted(GENESIS))
    ap.add_argument("--spacing", type=int, default=None)
    ap.add_argument("--agree", type=int, default=5)
    args = ap.parse_args()
    coin = args.coin
    F.COIN = coin
    spacing = args.spacing or SPACING[coin]
    addrs = P.resolve(coin, 80)
    out_dir = os.path.join(os.path.dirname(os.path.abspath(__file__)), "results")
    os.makedirs(out_dir, exist_ok=True)
    prog = os.path.join(out_dir, f"{coin}-walk-progress.json")
    height, last, cps = 0, bytes.fromhex(GENESIS[coin])[::-1], {}
    if os.path.exists(prog):
        s = json.load(open(prog))
        if s["spacing"] == spacing:
            height, last, cps = s["height"], bytes.fromhex(s["last"]), {int(k): v for k, v in s["cps"].items()}
            print(f"resuming at {height}", flush=True)
    peer, t0, fails = new_peer(coin, addrs), time.time(), 0
    while True:
        try:
            batch = get_headers(peer, coin, last)
        except (OSError, ConnectionError, TimeoutError, struct.error, IndexError) as e:
            print(f"{coin}: {peer.ua} failed at {height}: {type(e).__name__}", flush=True)
            peer.close()
            fails += 1
            if fails > 200:
                raise SystemExit("too many peer failures")
            peer = new_peer(coin, addrs)
            continue
        if not batch:
            break
        if batch[0][1] != last:
            # the peer's list does not continue our chain: try another peer
            print(f"{coin}: {peer.ua} does not continue our chain at {height}; trying another", flush=True)
            peer.close()
            peer = new_peer(coin, addrs)
            continue
        for h, prev in batch:
            height += 1
            last = h
            if height % spacing == 0:
                cps[height] = h[::-1].hex()
        if height % 40_000 < 2000:
            json.dump({"spacing": spacing, "height": height, "last": last.hex(), "cps": cps}, open(prog, "w"))
            print(f"{coin}: height {height} ({time.time() - t0:.0f}s) via {peer.ua}", flush=True)
        if len(batch) < (500 if coin == "divi" else 2000):
            break
    print(f"{coin}: reached height {height} (tip), {len(cps)} candidates", flush=True)

    # agreement from peers in distinct netgroups, other than the walker
    voters, groups = [], set()
    while len(voters) < 12:
        try:
            q = new_peer(coin, addrs, avoid=groups)
        except Exception:
            break
        voters.append(q)
        groups.add(F.netgroup(q.addr))
        if len(groups) >= 14 or len(voters) > 40:
            break
    result = {}
    for h, hx in sorted(cps.items()):
        known = 0
        for q in voters:
            try:
                b = get_headers(q, coin, bytes.fromhex(hx)[::-1])
                if b and b[0][1] == bytes.fromhex(hx)[::-1]:
                    known += 1
            except (OSError, ConnectionError, TimeoutError, struct.error, IndexError):
                pass
        result[h] = {"hash": hx, "peers_confirming": known, "peers_asked": len(voters)}
        print(f"  {h}: {known}/{len(voters)}", flush=True)
    good = {h: v for h, v in result.items() if v["peers_confirming"] >= args.agree}
    json.dump({"coin": coin, "tip_height_walked": height, "spacing": spacing, "date": time.strftime("%Y-%m-%d", time.gmtime()),
               "netgroups": len(groups), "checkpoints": good, "rejected": {h: v for h, v in result.items() if h not in good}},
              open(os.path.join(out_dir, f"{coin}-old-checkpoints.json"), "w"), indent=1)
    print(f"{coin}: {len(good)} of {len(result)} candidates confirmed by at least {args.agree} peers in {len(groups)} netgroups")


if __name__ == "__main__":
    main()
