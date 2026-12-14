#!/usr/bin/env python3
"""Find a checkpoint candidate (height, hash, time) for LTC, RDD or DIVI over the P2P network, with no explorer.

1. Connect to a few peers and collect the block hashes they announce (their tip).
2. Take the tip announced by most peers, then walk back DEPTH blocks with getdata (one peer).
3. Read the block's height from the coinbase (BIP34) and its time from the header.
4. Ask other peers, from distinct /16 netgroups, whether they know the block: getheaders with the hash as the
   locator must return headers whose first entry builds on it. That is the agreement a checkpoint needs.

Handshake and block reads only; sends no transactions. Output: results/<coin>-checkpoints.json

Usage: fetch_checkpoints.py COIN [--depth N] [--peers N]
"""

import argparse
import json
import os
import random
import socket
import struct
import time

import probe_peers as P

TX_INV_BLOCK = 2
COIN = None


def msg(magic, cmd, payload=b""):
    return P.message(magic, cmd.encode(), payload)


class Peer:
    def __init__(self, coin, addr):
        self.coin, self.addr = coin, addr
        self.c = P.COINS[coin]
        self.s = socket.create_connection(addr, timeout=6)
        self.s.settimeout(8)
        self.s.sendall(msg(self.c["magic"], "version", P.version_payload(self.c["version"], addr)))
        got_version = got_verack = False
        self.start_height = None
        end = time.time() + 12
        while time.time() < end and not (got_version and got_verack):
            cmd, payload = self.read()
            if cmd == "version":
                self.start_height = P.parse_version(payload)["start_height"]
                got_version = True
                self.s.sendall(msg(self.c["magic"], "verack"))
            elif cmd == "verack":
                got_verack = True
        if not (got_version and got_verack):
            raise ConnectionError("handshake incomplete")

    def read(self):
        header = P.read_exact(self.s, 24)
        if header[:4] != self.c["magic"]:
            raise ConnectionError("wrong magic")
        cmd = header[4:16].rstrip(b"\x00").decode(errors="replace")
        length = struct.unpack("<I", header[16:20])[0]
        if length > 8_000_000:
            raise ConnectionError("oversized")
        return cmd, P.read_exact(self.s, length)

    def send(self, cmd, payload=b""):
        self.s.sendall(msg(self.c["magic"], cmd, payload))

    def announced_blocks(self, seconds):
        """Hashes of blocks this peer announces (inv or headers) within the time."""
        out, end = [], time.time() + seconds
        self.s.settimeout(2)
        while time.time() < end:
            try:
                cmd, payload = self.read()
            except socket.timeout:
                continue
            if cmd == "ping":
                self.send("pong", payload)
            elif cmd == "inv":
                n, off = varint(payload, 0)
                for _ in range(n):
                    t, h = struct.unpack_from("<I32s", payload, off)
                    off += 36
                    if t & 0x3FFFFFFF == TX_INV_BLOCK:
                        out.append(h)
            elif cmd == "headers":
                n, off = varint(payload, 0)
                for _ in range(n):
                    out.append(P.sha256d(payload[off:off + 80]))
                    off += 80
                    _, off = varint(payload, off)  # tx count (0)
        self.s.settimeout(8)
        return out

    def block(self, h):
        self.send("getdata", b"\x01" + struct.pack("<I", TX_INV_BLOCK) + h)
        end = time.time() + 20
        while time.time() < end:
            cmd, payload = self.read()
            if cmd == "block":
                return payload
            if cmd == "ping":
                self.send("pong", payload)
            if cmd == "notfound":
                raise LookupError("peer does not have the block")
        raise TimeoutError("no block")

    def successor_of(self, h):
        """The first block hash this peer lists after h (getblocks with locator [h]), or None."""
        self.send("getblocks", struct.pack("<i", self.c["version"]) + b"\x01" + h + b"\x00" * 32)
        end = time.time() + 15
        while time.time() < end:
            cmd, p = self.read()
            if cmd == "ping":
                self.send("pong", p)
            elif cmd == "inv":
                n, off = varint(p, 0)
                if n < 50:  # a one-entry inv is a new-block announcement, not the answer to getblocks
                    continue
                t, x = struct.unpack_from("<I32s", p, off)
                if t & 0x3FFFFFFF == TX_INV_BLOCK:
                    return x
        return None

    def close(self):
        try:
            self.s.close()
        except OSError:
            pass


def varint(b, off):
    v = b[off]
    if v < 0xFD:
        return v, off + 1
    if v == 0xFD:
        return struct.unpack_from("<H", b, off + 1)[0], off + 3
    if v == 0xFE:
        return struct.unpack_from("<I", b, off + 1)[0], off + 5
    return struct.unpack_from("<Q", b, off + 1)[0], off + 9


def coinbase_height(block):
    """BIP34 height from the first transaction's scriptSig, or None."""
    try:
        off = 112 if struct.unpack_from("<i", block, 0)[0] > 3 and COIN == "divi" else 80  # Divi adds a 32-byte accumulator checkpoint
        _, off = varint(block, off)  # tx count
        off += 4  # tx version
        if block[off] == 0:  # segwit marker and flag
            off += 2
        n_in, off = varint(block, off)
        off += 36
        slen, off = varint(block, off)
        script = block[off:off + slen]
        if n_in != 1 or not script:
            return None
        if 0x51 <= script[0] <= 0x60:  # OP_1..OP_16 (small heights)
            return script[0] - 0x50
        if not 1 <= script[0] <= 4:
            return None
        return int.from_bytes(script[1:1 + script[0]], "little")
    except (IndexError, struct.error):
        return None


def netgroup(addr):
    return ".".join(addr[0].split(".")[:2])


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("coin", choices=sorted(P.COINS))
    ap.add_argument("--depth", type=int, default=None, help="blocks below the tip (default 200 LTC, 1000 RDD/DIVI)")
    ap.add_argument("--peers", type=int, default=12)
    ap.add_argument("--wait", type=int, default=420, help="seconds to wait for a new block")
    args = ap.parse_args()
    global COIN
    COIN = args.coin
    depth = args.depth or (200 if args.coin == "ltc" else 1000)

    addrs = P.resolve(args.coin, 60)
    peers = []
    for a in addrs:
        if len(peers) >= args.peers:
            break
        if any(netgroup(a) == netgroup(p.addr) for p in peers):
            continue
        try:
            peers.append(Peer(args.coin, a))
        except (OSError, ConnectionError, struct.error, IndexError):
            pass
    print(f"{args.coin}: connected to {len(peers)} peers in {len({netgroup(p.addr) for p in peers})} netgroups")
    if len(peers) < 4:
        raise SystemExit("too few peers")
    print("start heights:", sorted(p.start_height for p in peers))

    import threading
    seen, lock = {}, threading.Lock()
    deadline = time.time() + args.wait

    def listen(p):
        while time.time() < deadline:
            with lock:
                if any(len(v) >= 3 for v in seen.values()):
                    return
            try:
                for h in set(p.announced_blocks(5)):
                    with lock:
                        seen.setdefault(h, set()).add(p.addr)
            except (OSError, ConnectionError, struct.error, IndexError):
                return

    print(f"waiting up to {args.wait}s for a new block announced by at least 3 peers...")
    threads = [threading.Thread(target=listen, args=(p,), daemon=True) for p in peers]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    if not seen:
        raise SystemExit("no block announcements seen: rerun (or wait longer)")
    tip, voters = max(seen.items(), key=lambda kv: len(kv[1]))
    print(f"tip candidate {tip[::-1].hex()} announced by {len(voters)} peer(s)")

    walker = next(p for p in peers if p.addr in voters)
    h, blk, child = tip, None, None
    for i in range(depth + 1):
        for attempt in range(3):
            try:
                blk = walker.block(h)
                break
            except (OSError, ConnectionError, LookupError, TimeoutError, struct.error):
                walker.close()
                walker = next(p for p in peers if p is not walker and p.addr in voters or True)
                try:
                    walker = Peer(args.coin, random.choice(addrs))
                except OSError:
                    pass
        else:
            raise SystemExit("could not fetch block at depth %d" % i)
        if i == 0:
            tip_height = coinbase_height(blk)
        if i < depth:
            child, h = h, blk[4:36]
    height = coinbase_height(blk)
    btime = struct.unpack_from("<I", blk, 68)[0]
    print(f"checkpoint block {h[::-1].hex()} height {height} (tip height by BIP34: {tip_height}) time {btime}")

    agree, groups = [], set()
    for p in peers:
        try:
            if p.successor_of(h) == child:
                agree.append(p.addr)
                groups.add(netgroup(p.addr))
        except (OSError, ConnectionError, struct.error, IndexError):
            pass
    print(f"{len(agree)} of {len(peers)} peers confirm it, in {len(groups)} netgroups")
    result = {
        "coin": args.coin, "height": height, "hash": h[::-1].hex(), "time": btime, "depth_below_tip": depth,
        "tip_height_bip34": tip_height, "peers_confirming": len(agree), "netgroups_confirming": len(groups),
        "peers_connected": len(peers), "peer_start_heights": sorted(p.start_height for p in peers),
        "date": time.strftime("%Y-%m-%d", time.gmtime()), "height_source": "BIP34 coinbase" if height else "unavailable",
    }
    os.makedirs(os.path.join(os.path.dirname(os.path.abspath(__file__)), "results"), exist_ok=True)
    with open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "results", f"{args.coin}-checkpoints.json"), "w") as f:
        json.dump(result, f, indent=2)
    print(json.dumps(result))


if __name__ == "__main__":
    main()
