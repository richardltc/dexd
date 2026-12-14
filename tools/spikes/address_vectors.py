#!/usr/bin/env python3
"""Generate address test vectors from the real daemons: addresses and their scriptPubKeys, per coin and network.

Each daemon runs offline (-connect=0, no listening, scratch datadir, throwaway wallet); nothing is sent anywhere.
Output: crates/dex-chain/tests/vectors/addresses.json  {coin: {network: [{address, script_pubkey, kind}]}}
"""
import json, os, sys
import spikelib as L

BIN = os.path.expanduser("~/.boxwallet")
WORK = sys.argv[1]
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "crates", "dex-chain", "tests", "vectors", "addresses.json")
COINS = {"ltc": ("litecoind", 28210, ["-vbparams=mweb:-2:-2"]), "rdd": ("reddcoind", 28230, []), "divi": ("divid", 28250, [])}
ONLY = sys.argv[2] if len(sys.argv) > 2 else None  # regenerate just one coin and merge into the existing file
NETS = {"mainnet": (), "testnet": ("-testnet",), "regtest": ("-regtest",)}

result = json.load(open(OUT)) if ONLY and os.path.exists(OUT) else {}
for coin, (binary, port, extra) in COINS.items():
    if ONLY and coin != ONLY:
        continue
    result[coin] = {}
    for i, (net, flags) in enumerate(NETS.items()):
        n = L.Node(os.path.join(BIN, binary), os.path.join(WORK, f"addr-{coin}-{net}"), port + 2 * i, port + 2 * i + 1,
                   ["-connect=0", *extra], network_args=flags)
        try:
            n.start()
            if coin != "divi" and not n.rpc("listwallets"):
                n.rpc("createwallet", "w")
            newaddr = (lambda: n.rpc("getnewaddress")) if coin == "divi" else (lambda: n.rpc("getnewaddress", "", "legacy"))
            info = (lambda a: n.rpc("validateaddress", a)) if coin == "divi" else (lambda a: n.rpc("getaddressinfo", a))
            rows = []
            for kind in ("legacy", "legacy", "legacy"):
                a = newaddr()
                rows.append({"address": a, "script_pubkey": info(a)["scriptPubKey"], "kind": "p2pkh"})
            for _ in range(3):
                pk = info(newaddr())["pubkey"]
                ms = n.rpc("createmultisig", 1, [pk])
                rows.append({"address": ms["address"], "script_pubkey": n.rpc("validateaddress", ms["address"])["scriptPubKey"], "kind": "p2sh"})
            if coin == "ltc" and net != "regtest":
                for _ in range(3):
                    a = n.rpc("getnewaddress", "", "bech32")
                    rows.append({"address": a, "script_pubkey": n.rpc("getaddressinfo", a)["scriptPubKey"], "kind": "p2wpkh"})
            result[coin][net] = rows
            print(coin, net, [r["address"] for r in rows][:2], "...")
        finally:
            n.stop()
os.makedirs(os.path.dirname(OUT), exist_ok=True)
json.dump(result, open(OUT, "w"), indent=1)
print("wrote", os.path.abspath(OUT))
