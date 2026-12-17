#!/usr/bin/env python3
"""Put the older checkpoints found by walk_headers.py into crates/dex-chain/src/params.rs, before the newest one.

Usage: apply_old_checkpoints.py COIN        (reads results/<coin>-old-checkpoints.json; run from the repository root)
Only the mainnet block of the coin is changed; the existing (newest) checkpoint stays last.
"""
import json
import re
import sys

coin = sys.argv[1]
name = {"btc": "BTC_MAIN", "ltc": "LTC_MAIN", "rdd": "RDD_MAIN", "divi": "DIVI_MAIN"}[coin]
data = json.load(open(f"tools/spikes/results/{coin}-old-checkpoints.json"))
path = "crates/dex-chain/src/params.rs"
src = open(path).read()
start = src.index(f"static {name}: ChainParams")
end = src.index("\n};\n", start)
block = src[start:end]
m = re.search(r"    checkpoints: &\[\((\d[\d_]*), hash32\(\"([0-9a-f]{64})\"\)\)\],(.*)\n", block)
assert m, "the coin must have exactly one checkpoint now"
newest_h = int(m.group(1).replace("_", ""))
rows = sorted((int(h), v["hash"]) for h, v in data["checkpoints"].items() if int(h) < newest_h)  # newer ones are not older checkpoints
fmt = lambda h: f"{h:,}".replace(",", "_")
lines = [f"        ({fmt(h)}, hash32(\"{x}\"))," for h, x in rows]
lines.append(f"        ({m.group(1)}, hash32(\"{m.group(2)}\")),{m.group(3)}")
new = (
    f"    // about every three months back to the first block, found over P2P on {data['date']} (tools/spikes/walk_headers.py): each hash\n"
    f"    // is known to at least 5 peers in distinct /16 networks. They only let a wallet be read from an earlier date;\n"
    f"    // the last one is where dexd starts when nothing else is asked.\n"
    f"    checkpoints: &[\n" + "\n".join(lines) + "\n    ],\n"
)
block2 = block.replace(m.group(0), new)
open(path, "w").write(src[:start] + block2 + src[end:])
print(coin, len(rows) + 1, "checkpoints")
