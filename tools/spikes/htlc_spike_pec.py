#!/usr/bin/env python3
"""M0 HTLC spike for PEC (Pectara). Runs its own isolated regtest pecd (no seeds, no listening, scratch datadir).

PEC differences from the other spikes: native SegWit addresses (Bech32, HRP rpec), BIP143 signing, no nTime,
cookie authentication, mining through `setmining`, no setmocktime (the test waits in real time).
Also tests whether a legacy P2SH output is accepted at all (docs/chains/pec.md says it is not).

Usage: htlc_spike_pec.py --binary PATH_TO_pecd --workdir DIR [--out vectors.json]
"""

import argparse
import base64
import json
import os
import subprocess
import sys
import time
import urllib.request

import htlc_spike as H
import spikelib as L

RPC_PORT, P2P_PORT = 28140, 28141
HRP = "rpec"
CHARSET = "qpzry9x8gf2tvdw0s3jn54khce6mua7l"
FEE = 5_000  # base units (PEC has 6 decimals: 1 PEC = 1,000,000 base units); floor is 1 per vbyte


def bech32_polymod(values):
    gen = [0x3B6A57B2, 0x26508E6D, 0x1EA119FA, 0x3D4233DD, 0x2A1462B3]
    chk = 1
    for v in values:
        b = chk >> 25
        chk = (chk & 0x1FFFFFF) << 5 ^ v
        for i in range(5):
            chk ^= gen[i] if (b >> i) & 1 else 0
    return chk


def segwit_address(version, program):
    """Bech32 (version 0 only: that is all this spike needs)."""
    assert version == 0
    acc, bits, data = 0, 0, [0]
    for byte in program:
        acc = (acc << 8) | byte
        bits += 8
        while bits >= 5:
            bits -= 5
            data.append((acc >> bits) & 31)
    if bits:
        data.append((acc << (5 - bits)) & 31)
    hrp_exp = [ord(c) >> 5 for c in HRP] + [0] + [ord(c) & 31 for c in HRP]
    mod = bech32_polymod(hrp_exp + data + [0] * 6) ^ 1
    data += [(mod >> 5 * (5 - i)) & 31 for i in range(6)]
    return HRP + "1" + "".join(CHARSET[d] for d in data)


class Pecd:
    def __init__(self, binary, datadir):
        self.binary, self.datadir, self.proc = binary, datadir, None

    def start(self):
        os.makedirs(self.datadir, exist_ok=True)
        with open(os.path.join(self.datadir, "pecd.toml"), "w") as f:  # isolated: no seeds, no listening, no NAT mapping
            f.write('[network]\nnetwork = "regtest"\nlisten = false\nport_mapping = false\n[peers]\nseeds = []\nconnect = ["127.0.0.1:28199"]\n'
                    'max_outbound = 1\n[rpc]\nrpc = true\n[wallet]\nwallet = true\n[mining]\nmine = false\n[staking]\nstake = false\n'
                    '[update]\nauto_update = false\n')
        log = open(os.path.join(self.datadir, "spike-stdout.log"), "wb")
        self.proc = subprocess.Popen([self.binary, "--datadir", self.datadir, "--network", "regtest", "--listen", "no",
                                      "--port", str(P2P_PORT), "--rpc-port", str(RPC_PORT), "--max-outbound", "1"],
                                     stdout=log, stderr=log)
        cookie = os.path.join(self.datadir, "regtest", ".cookie")
        for _ in range(100):
            if os.path.exists(cookie):
                try:
                    self.rpc("getblockcount")
                    return
                except Exception:
                    pass
            if self.proc.poll() is not None:
                raise RuntimeError("pecd exited early; see " + self.datadir)
            time.sleep(0.3)
        raise RuntimeError("pecd did not start")

    def rpc(self, method, *params):
        with open(os.path.join(self.datadir, "regtest", ".cookie")) as f:
            auth = base64.b64encode(f.read().strip().encode()).decode()
        req = urllib.request.Request(f"http://127.0.0.1:{RPC_PORT}/", json.dumps(
            {"jsonrpc": "1.0", "id": 1, "method": method, "params": list(params)}).encode(),
            {"Authorization": "Basic " + auth, "Content-Type": "application/json"})
        try:
            d = json.load(urllib.request.urlopen(req, timeout=60))
        except urllib.error.HTTPError as e:
            d = json.load(e)
        if d.get("error"):
            err = d["error"]
            raise L.RpcError(err.get("code") if isinstance(err, dict) else None, err.get("message") if isinstance(err, dict) else str(err))
        return d["result"]

    def mine(self, n):
        target = self.rpc("getblockcount") + n
        self.rpc("setmining", "on", 2)
        while self.rpc("getblockcount") < target:
            time.sleep(0.1)
        self.rpc("setmining", "off")
        time.sleep(0.5)

    def stop(self):
        if self.proc and self.proc.poll() is None:
            try:
                self.rpc("setmining", "off")
            except Exception:
                pass
            self.proc.terminate()
            try:
                self.proc.wait(20)
            except subprocess.TimeoutExpired:
                self.proc.kill()


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", required=True)
    ap.add_argument("--workdir", required=True)
    ap.add_argument("--out")
    ap.add_argument("--wait", type=int, default=40)
    args = ap.parse_args()
    check, expect_reject = H.check, H.expect_reject

    node = Pecd(args.binary, os.path.join(args.workdir, "pec"))
    vectors = {"coin": "pec", "network": "regtest"}
    try:
        node.start()
        info = node.rpc("getinfo")
        vectors["daemon"] = info.get("version") if isinstance(info, dict) else str(info)
        print("daemon:", vectors["daemon"], "chain:", node.rpc("getblockchaininfo")["chain"])
        node.rpc("createwallet")
        node.mine(110)

        k_fund, k_recv, k_refund = 0x1111, 0x2222, 0x3333
        pk_fund, pk_recv, pk_refund = L.pubkey(k_fund), L.pubkey(k_recv), L.pubkey(k_refund)
        fund_h160 = L.hash160(pk_fund)
        fund_addr = segwit_address(0, fund_h160)
        fund_spk = bytes([0, 20]) + fund_h160
        script_code = L.p2pkh_script(fund_h160)  # BIP143 scriptCode of a P2WPKH input

        v = node.rpc("validateaddress", fund_addr)
        check("our Bech32 encoder produces an address the node accepts (rpec1q..., witness v0)",
              v.get("isvalid") and v.get("scriptPubKey") == fund_spk.hex(), fund_addr)

        r = node.rpc("send", fund_addr, "100", True)
        txid_in = r["txid"] if isinstance(r, dict) else r
        node.mine(1)
        raw = node.rpc("getrawtransaction", txid_in, 1)
        vout_n = next(o["n"] for o in raw["vout"] if o["scriptPubKey"]["hex"] == fund_spk.hex())
        value = round(float(raw["vout"][vout_n]["value"]) * 1e6) if "value" in raw["vout"][vout_n] else None
        print("input:", txid_in, vout_n, "value(sats)", value)
        check("wallet paid 100 PEC to our P2WPKH key (confirmed)", value is not None and value > 0, f"{value} base units")

        locktime = int(time.time()) + args.wait
        names = ["claim", "refund", "badsize", "mall"]
        secrets = {"claim": os.urandom(32), "refund": os.urandom(32), "badsize": os.urandom(31), "mall": os.urandom(32)}
        redeems = {n: L.htlc_script(L.sha256(secrets[n]), pk_recv, pk_refund, locktime) for n in names}
        amount = (value - FEE) // 5

        def signed_p2wpkh(tx):
            sig = L.sign(k_fund, tx.bip143_sighash(0, script_code, value)) + b"\x01"
            tx.inputs[0]["witness"] = [sig, pk_fund]
            return tx

        # 1. a legacy P2SH output: expected to be refused by PEC (native SegWit only)
        t = L.Tx(version=2)
        t.inputs = [L.tx_input(txid_in, vout_n)]
        t.outputs = [(amount, L.p2sh_script(redeems["claim"])), (value - amount - FEE, fund_spk)]
        signed_p2wpkh(t)
        try:
            node.rpc("sendrawtransaction", t.serialize().hex())
            p2sh_ok = True
            msg = "accepted"
        except L.RpcError as e:
            p2sh_ok, msg = False, e.message
        vectors["p2sh_output_accepted"] = p2sh_ok
        print(("INFO  P2SH output ACCEPTED" if p2sh_ok else "INFO  P2SH output refused: " + msg))
        if p2sh_ok:
            node.mine(1)
            conf = node.rpc("getrawtransaction", t.txid(), 1).get("confirmations", 0)
            check("FINDING: a legacy P2SH output is accepted by PEC's mempool AND mined into a block (not native-SegWit-only)",
                  conf >= 1, f"txid {t.txid()}, {conf} confirmation(s)")
            vectors["p2sh_output_confirmed"] = conf >= 1
            # that transaction spent our input: get a fresh one for the P2WSH run below
            r = node.rpc("send", fund_addr, "100", True)
            txid_in = r["txid"] if isinstance(r, dict) else r
            node.mine(1)
            raw = node.rpc("getrawtransaction", txid_in, 1)
            vout_n = next(o["n"] for o in raw["vout"] if o["scriptPubKey"]["hex"] == fund_spk.hex())

        # 2. the real funding transaction: four P2WSH HTLC outputs
        ft = L.Tx(version=2)
        ft.inputs = [L.tx_input(txid_in, vout_n)]
        ft.outputs = [(amount, L.p2wsh_script(redeems[n])) for n in names] + [(value - 4 * amount - FEE, fund_spk)]
        signed_p2wpkh(ft)
        try:
            ft_id = node.rpc("sendrawtransaction", ft.serialize().hex())
            check("funding tx (4 x P2WSH HTLC outputs) accepted", True, ft_id)
        except L.RpcError as e:
            check("funding tx (4 x P2WSH HTLC outputs) accepted", False, e.message)
            raise SystemExit(1)
        check("txid does not depend on the witness (stable)", ft_id == ft.txid(), ft.txid())
        node.mine(1)
        vectors.update(redeem_script_hex=redeems["claim"].hex(), redeem_script_len=len(redeems["claim"]), locktime=locktime,
                       keys={"funding": hex(k_fund), "recipient": hex(k_recv), "refund": hex(k_refund)},
                       funding={"hex": ft.serialize().hex(), "txid": ft.txid()})
        check("P2WSH funding output confirmed", node.rpc("getrawtransaction", ft.txid(), 1).get("confirmations", 0) >= 1)

        def spend(name, claim, secret=None, lock=0, seq=None):
            i = names.index(name)
            tx = L.Tx(version=2, locktime=lock)
            tx.inputs = [L.tx_input(ft.txid(), i, seq if seq is not None else (0xFFFFFFFF if claim else 0xFFFFFFFE))]
            tx.outputs = [(amount - FEE, fund_spk)]
            sig = L.sign(k_recv if claim else k_refund, tx.bip143_sighash(0, redeems[name], amount)) + b"\x01"
            tx.inputs[0]["witness"] = [sig, secret, b"\x01", redeems[name]] if claim else [sig, b"", redeems[name]]
            return tx

        expect_reject(node, spend("claim", True, os.urandom(32)).serialize().hex(), "claim with a WRONG secret is rejected")
        expect_reject(node, spend("badsize", True, secrets["badsize"]).serialize().hex(),
                      "claim with a 31-byte secret whose hash matches is rejected (OP_SIZE 32 works)")
        good = spend("claim", True, secrets["claim"])
        try:
            txid = node.rpc("sendrawtransaction", good.serialize().hex())
            check("claim with the right secret is accepted (mempool)", True, txid)
        except L.RpcError as e:
            check("claim with the right secret is accepted (mempool)", False, e.message)
            raise SystemExit(1)
        node.mine(1)
        mined = node.rpc("getrawtransaction", good.txid(), 1)
        check("claim transaction is confirmed", mined.get("confirmations", 0) >= 1, good.txid())
        wit = mined["vin"][0].get("txinwitness", [])
        check("the secret is readable from the on-chain witness", secrets["claim"].hex() in wit, f"{len(wit)} witness items")
        vectors["claim"] = {"hex": good.serialize().hex(), "txid": good.txid(), "secret": secrets["claim"].hex()}

        expect_reject(node, spend("refund", False, lock=locktime).serialize().hex(), "refund BEFORE the locktime is rejected")

        while time.time() < locktime + 3:
            time.sleep(1)
        node.mine(12)
        tip_mtp = node.rpc("getblockchaininfo")["mediantime"]
        check("median time past has passed the locktime after waiting and mining 12 blocks", tip_mtp > locktime, f"mtp {tip_mtp} > {locktime}")

        expect_reject(node, spend("refund", False, lock=locktime - 1).serialize().hex(),
                      "refund with nLockTime below the script's locktime is rejected (CLTV)")
        expect_reject(node, spend("refund", False, lock=locktime, seq=0xFFFFFFFF).serialize().hex(),
                      "refund with a final nSequence (0xffffffff) is rejected (CLTV)")
        # witness variants: MINIMALIF means a non-minimal selector must fail
        bad_sel = spend("mall", False, lock=locktime)
        bad_sel.inputs[0]["witness"][1] = b"\x02"
        expect_reject(node, bad_sel.serialize().hex(), "non-minimal OP_IF selector (0x02) is rejected (MINIMALIF)")

        late = spend("refund", False, lock=locktime)
        try:
            txid = node.rpc("sendrawtransaction", late.serialize().hex())
            check("refund AFTER the locktime is accepted", True, txid)
            node.mine(1)
            check("refund transaction is confirmed", node.rpc("getrawtransaction", late.txid(), 1).get("confirmations", 0) >= 1, late.txid())
        except L.RpcError as e:
            check("refund AFTER the locktime is accepted", False, e.message)
        vectors["refund"] = {"hex": late.serialize().hex(), "txid": late.txid(), "locktime": locktime}
        vectors["height_at_test"] = node.rpc("getblockcount")
        vectors["consensus_block_level_check"] = "not run: PEC has no generateblock; relying on spec.md:122 (script flags are consensus)"
    finally:
        node.stop()
        vectors["checks"] = H.results
        if args.out:
            os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
            with open(args.out, "w") as f:
                json.dump(vectors, f, indent=2)
    failed = [r for r in H.results if not r["ok"]]
    print(f"\n{len(H.results) - len(failed)} passed, {len(failed)} failed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
