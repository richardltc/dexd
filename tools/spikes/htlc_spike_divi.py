#!/usr/bin/env python3
"""M0 HTLC spike for Divi. Same checks as htlc_spike.py, adapted to Divi's older RPC set:

- no generatetoaddress: `setgenerate N` mines to the node wallet, which then sends coins to our key;
- no setmocktime: the test waits in real time (locktime = now + 40 s);
- consensus check through Divi's own `generateblock {"extratx": [...], "ignoreMempool": true}`.

Usage: htlc_spike_divi.py --binary PATH --workdir DIR [--out vectors.json]
"""

import argparse
import json
import os
import sys
import time

import htlc_spike as H
import spikelib as L

PORTS = (28130, 28131)
P2PKH_REGTEST = 139  # docs/chains/divi.md (testnet-style addresses start with 'x'/'y')
FEE = 100_000  # sats (0.001 DIVI); relay fee is 0.0001 DIVI/kB


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--binary", required=True)
    ap.add_argument("--workdir", required=True)
    ap.add_argument("--out")
    ap.add_argument("--wait", type=int, default=40, help="seconds between funding and the locktime")
    args = ap.parse_args()
    check, expect_reject = H.check, H.expect_reject

    node = L.Node(args.binary, os.path.join(args.workdir, "divi"), PORTS[0], PORTS[1], ["-txindex=1"])
    vectors = {"coin": "divi", "network": "regtest"}
    try:
        node.start()
        vectors["daemon"] = node.rpc("getinfo")["version"]
        print("daemon: Divi", vectors["daemon"], "chain:", node.rpc("getblockchaininfo")["chain"])

        k_fund, k_recv, k_refund = 0x1111, 0x2222, 0x3333
        pk_fund, pk_recv, pk_refund = L.pubkey(k_fund), L.pubkey(k_recv), L.pubkey(k_refund)
        fund_spk = L.p2pkh_script(L.hash160(pk_fund))
        fund_addr = L.b58check(P2PKH_REGTEST, L.hash160(pk_fund))

        node.rpc("setgenerate", 30)  # PoW only to block 100; maturity is 20, so 10 coinbases are spendable
        names = ["claim", "refund", "badsize", "mall"]
        secrets = {"claim": os.urandom(32), "refund": os.urandom(32), "badsize": os.urandom(31), "mall": os.urandom(32)}
        sent = {}
        for name in names:
            sent[name] = node.rpc("sendtoaddress", fund_addr, 1000)
        node.rpc("setgenerate", 1)
        utxo = {}
        for name, txid in sent.items():
            raw = node.rpc("getrawtransaction", txid, 1)
            for v in raw["vout"]:
                if bytes.fromhex(v["scriptPubKey"]["hex"]) == fund_spk:
                    utxo[name] = (txid, v["n"], v["valueSat"])
        check("node wallet sent 4 coins to our P2PKH key (confirmed)", len(utxo) == 4, f"{[u[2] for u in utxo.values()]} sats")

        now = int(time.time())
        locktime = now + args.wait
        amount = 10_000_000_000  # 100 DIVI
        htlcs, fund_txs = {}, {}
        for name in names:
            redeem = L.htlc_script(L.sha256(secrets[name]), pk_recv, pk_refund, locktime)
            txid, vout, value = utxo[name]
            tx = L.Tx(version=1)
            tx.inputs = [L.tx_input(txid, vout)]
            tx.outputs = [(amount, L.p2sh_script(redeem)), (value - amount - FEE, fund_spk)]
            tx.inputs[0]["script_sig"] = L.push(L.sign(k_fund, tx.legacy_sighash(0, fund_spk)) + b"\x01") + L.push(pk_fund)
            htlcs[name] = dict(redeem=redeem)
            fund_txs[name] = tx
        for name, tx in fund_txs.items():
            try:
                node.rpc("sendrawtransaction", tx.serialize().hex())
                check(f"funding tx for '{name}' HTLC (P2SH, standard) accepted", True, tx.txid())
            except L.RpcError as e:
                check(f"funding tx for '{name}' HTLC (P2SH, standard) accepted", False, e.message)
                raise SystemExit(1)
        node.rpc("setgenerate", 1)
        vectors.update(redeem_script_hex=htlcs["claim"]["redeem"].hex(), redeem_script_len=len(htlcs["claim"]["redeem"]),
                       locktime=locktime, keys={"funding": hex(k_fund), "recipient": hex(k_recv), "refund": hex(k_refund)},
                       funding={n: {"hex": t.serialize().hex(), "txid": t.txid()} for n, t in fund_txs.items()})

        def spend(name, claim, secret=None, lock=0, seq=None):
            tx = L.Tx(version=1, locktime=lock)
            tx.inputs = [L.tx_input(fund_txs[name].txid(), 0, seq if seq is not None else (0xFFFFFFFF if claim else 0xFFFFFFFE))]
            tx.outputs = [(amount - FEE, fund_spk)]
            sig = L.sign(k_recv if claim else k_refund, tx.legacy_sighash(0, htlcs[name]["redeem"])) + b"\x01"
            tx.inputs[0]["script_sig"] = (L.push(sig) + L.push(secret) + bytes([L.OP_1]) + L.push(htlcs[name]["redeem"])
                                          if claim else L.push(sig) + bytes([L.OP_0]) + L.push(htlcs[name]["redeem"]))
            return tx

        expect_reject(node, spend("claim", True, os.urandom(32)).serialize().hex(), "claim with a WRONG secret is rejected")
        expect_reject(node, spend("badsize", True, secrets["badsize"]).serialize().hex(),
                      "claim with a 31-byte secret whose hash matches is rejected (OP_SIZE 32 works)")
        good = spend("claim", True, secrets["claim"])
        try:
            txid = node.rpc("sendrawtransaction", good.serialize().hex())
            check("claim with the right secret is accepted (standard, mempool)", True, txid)
        except L.RpcError as e:
            check("claim with the right secret is accepted (standard, mempool)", False, e.message)
            raise SystemExit(1)
        node.rpc("setgenerate", 1)
        mined = node.rpc("getrawtransaction", good.txid(), 1)
        check("claim transaction is confirmed", mined.get("confirmations", 0) >= 1, good.txid())
        check("the secret is readable from the on-chain scriptSig", secrets["claim"].hex() in mined["vin"][0]["scriptSig"]["hex"])
        vectors["claim"] = {"hex": good.serialize().hex(), "txid": good.txid(), "secret": secrets["claim"].hex()}

        expect_reject(node, spend("refund", False, lock=locktime).serialize().hex(), "refund BEFORE the locktime is rejected")

        while time.time() < locktime + 3:
            time.sleep(1)
        node.rpc("setgenerate", 12)
        tip = node.rpc("getblock", node.rpc("getblockhash", node.rpc("getinfo")["blocks"]))
        check("chain time is past the locktime after waiting and mining 12 blocks", tip["time"] > locktime, f"tip time {tip['time']} > {locktime}")

        expect_reject(node, spend("refund", False, lock=locktime - 1).serialize().hex(),
                      "refund with nLockTime below the script's locktime is rejected (CLTV)")
        expect_reject(node, spend("refund", False, lock=locktime, seq=0xFFFFFFFF).serialize().hex(),
                      "refund with a final nSequence (0xffffffff) is rejected (CLTV)")

        def block_result(tx):
            try:
                r = node.rpc("generateblock", {"extratx": [tx.serialize().hex()], "ignoreMempool": True})
                return True, str(r)
            except L.RpcError as e:
                return False, e.message

        for label, tx in (("nLockTime below the script's locktime", spend("badsize", False, lock=locktime - 1)),
                          ("a final nSequence (0xffffffff)", spend("badsize", False, lock=locktime, seq=0xFFFFFFFF))):
            ok, msg = block_result(tx)
            check(f"CONSENSUS: a BLOCK containing a refund with {label} is refused", not ok,
                  msg + "  (control below shows the same path accepts the correct refund)")
        ok, msg = block_result(spend("badsize", False, lock=locktime))
        check("CONSENSUS: a block containing the correct refund (control) is accepted", ok, msg)

        late = spend("refund", False, lock=locktime)
        try:
            txid = node.rpc("sendrawtransaction", late.serialize().hex())
            check("refund AFTER the locktime is accepted", True, txid)
            node.rpc("setgenerate", 1)
            check("refund transaction is confirmed", node.rpc("getrawtransaction", late.txid(), 1).get("confirmations", 0) >= 1, late.txid())
        except L.RpcError as e:
            check("refund AFTER the locktime is accepted", False, e.message)
        vectors["refund"] = {"hex": late.serialize().hex(), "txid": late.txid(), "locktime": locktime}
        vectors["height_at_test"] = node.rpc("getinfo")["blocks"]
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
