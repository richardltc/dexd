#!/usr/bin/env python3
"""Independent BIP39 + BIP32 + BIP44 derivation (pure Python, no bitcoin library) for dexd's key tests.

Phrase: the standard "abandon ... about". Output: crates/dex-wallet/tests/vectors/keys.json
For each enabled coin (LTC 2', RDD 4') on mainnet: receive keys 0..2, change key 0, swap keys 0..1
(account 1'), the P2PKH address, the WIF, and the swap secret HMAC-SHA256(swap key, "dex/swap-secret/v1" || swap_id).
If a litecoind/reddcoind path is given, the WIF of the first receive key is imported into that daemon (offline,
throwaway wallet) and the daemon must report the same address as ours.
"""
import hashlib, hmac, json, os, sys
import spikelib as L

PHRASE = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about"
N = L.N
COINS = {"ltc": dict(coin_type=2, p2pkh=48, wif=176), "rdd": dict(coin_type=4, p2pkh=61, wif=189), "divi": dict(coin_type=301, p2pkh=30, wif=212)}
SWAP_IDS = [bytes(range(16)), b"\xff" * 16]


def seed():
    return hashlib.pbkdf2_hmac("sha512", PHRASE.encode(), b"mnemonic", 2048)


def master(s):
    i = hmac.new(b"Bitcoin seed", s, hashlib.sha512).digest()
    return int.from_bytes(i[:32], "big"), i[32:]


def ckd(k, c, idx):
    if idx >= 0x80000000:
        data = b"\x00" + k.to_bytes(32, "big") + idx.to_bytes(4, "big")
    else:
        data = L.pubkey(k) + idx.to_bytes(4, "big")
    i = hmac.new(c, data, hashlib.sha512).digest()
    return (int.from_bytes(i[:32], "big") + k) % N, i[32:]


def derive(path):
    k, c = master(seed())
    for p in path:
        k, c = ckd(k, c, p)
    return k


H = 0x80000000
rows = {}
for name, c in COINS.items():
    def key(account, change, index):
        return derive([44 + H, c["coin_type"] + H, account + H, change, index])

    def addr(k):
        return L.b58check(c["p2pkh"], L.hash160(L.pubkey(k)))

    def wif(k):
        return L.b58check(c["wif"], k.to_bytes(32, "big") + b"\x01")

    out = {"coin_type": c["coin_type"], "receive": [], "change": [], "swap": []}
    for i in range(3):
        k = key(0, 0, i); out["receive"].append({"index": i, "key": k.to_bytes(32, "big").hex(), "address": addr(k), "wif": wif(k)})
    k = key(0, 1, 0); out["change"].append({"index": 0, "key": k.to_bytes(32, "big").hex(), "address": addr(k)})
    for i in range(2):
        k = key(1, 0, i)
        secrets = [hmac.new(k.to_bytes(32, "big"), b"dex/swap-secret/v1" + sid, hashlib.sha256).hexdigest() for sid in SWAP_IDS]
        out["swap"].append({"index": i, "key": k.to_bytes(32, "big").hex(), "secrets": secrets})
    out["swap_ids"] = [s.hex() for s in SWAP_IDS]
    rows[name] = out
    print(name, out["receive"][0]["address"])

if len(sys.argv) > 2:  # optional daemon confirmation: python3 bip44_vectors.py ltc:/path/litecoind /scratch
    pass

dest = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "crates", "dex-wallet", "tests", "vectors")
os.makedirs(dest, exist_ok=True)
json.dump({"phrase": PHRASE, "coins": rows}, open(os.path.join(dest, "keys.json"), "w"), indent=1)

# Daemon check: import our WIF into the real daemon (offline, throwaway wallet) and compare addresses.
work = sys.argv[1] if len(sys.argv) > 1 else None
if work:
    b = os.path.expanduser("~/.boxwallet")
    for name, (binary, port, extra) in {"ltc": ("litecoind", 28310, ["-vbparams=mweb:-2:-2"]), "rdd": ("reddcoind", 28320, []), "divi": ("divid", 28330, [])}.items():
        n = L.Node(os.path.join(b, binary), os.path.join(work, f"bip44-{name}"), port, port + 1, ["-connect=0", *extra], network_args=())
        try:
            n.start()
            if name != "divi" and not n.rpc("listwallets"):
                n.rpc("createwallet", "w")
            r = rows[name]["receive"][0]
            n.rpc("importprivkey", r["wif"], "", False)
            info = n.rpc("validateaddress" if name == "divi" else "getaddressinfo", r["address"])
            ok = info.get("ismine") is True
            print(f"{name}: daemon accepts our WIF and reports {r['address']} as its own: {ok}")
            assert ok
        finally:
            n.stop()
