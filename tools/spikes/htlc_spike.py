#!/usr/bin/env python3
"""M0 HTLC spike: prove on regtest that the HTLC of docs/spec/shared.md can be funded, claimed and refunded.

Everything is built and signed here (spikelib.py), not by the daemon's wallet, because dexd will sign
without a node wallet. The daemon runs on regtest in a scratch folder with its own ports and never
touches any real wallet or data folder.

Usage: htlc_spike.py COIN --binary PATH --workdir DIR [--out vectors.json]     (COIN: ltc, rdd, divi)
"""

import argparse
import json
import os
import sys
import time

import spikelib as L

COINS = {
    # p2pkh/p2sh prefixes are the REGTEST ones from docs/chains/<coin>.md
    "ltc": dict(p2pkh=111, p2sh=196, ports=(28110, 28111), version=2, ntime=False, fee=20_000, extra=["-disablewallet", "-txindex=1", "-vbparams=mweb:-2:-2"]),
    # RDD regtest is proof-of-work only up to block 89 and has coinbase maturity 60, so the whole test must fit in 89 blocks;
    # CLTV (a BIP9 deployment there) is forced active from block 0 with -vbparams.
    "rdd": dict(p2pkh=122, p2sh=5, ports=(28120, 28121), version=2, ntime=True, fee=2_000_000, premine=0, maturity=61,
                extra=["-disablewallet", "-txindex=1", "-vbparams=cltv:-1:-1"]),
    "divi": dict(p2pkh=139, p2sh=19, ports=(28130, 28131), version=1, ntime=False, fee=2_000_000, extra=["-txindex=1"]),
}

results = []


def check(name, ok, detail=""):
    results.append({"check": name, "ok": bool(ok), "detail": str(detail)})
    print(("PASS " if ok else "FAIL ") + name + (f"   [{detail}]" if detail else ""))
    return ok


def expect_reject(node, hexstr, name):
    try:
        txid = node.rpc("sendrawtransaction", hexstr)
        check(name, False, f"was accepted: {txid}")
        return None
    except L.RpcError as e:
        check(name, True, e.message)
        return e.message


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("coin", choices=sorted(COINS))
    ap.add_argument("--binary", required=True)
    ap.add_argument("--workdir", required=True)
    ap.add_argument("--out")
    ap.add_argument("--maturity", type=int, default=None, help="blocks to mine on top of the 3 funding coinbases")
    ap.add_argument("--premine", type=int, default=None, help="blocks to mine first, so BIP65 (CLTV) is consensus-active on regtest")
    args = ap.parse_args()
    c = COINS[args.coin]
    args.premine = c.get("premine", 1400) if args.premine is None else args.premine
    args.maturity = c.get("maturity", 101) if args.maturity is None else args.maturity

    node = L.Node(args.binary, os.path.join(args.workdir, args.coin), c["ports"][0], c["ports"][1], c["extra"])
    vectors = {"coin": args.coin, "network": "regtest"}
    try:
        node.start()
        info = node.rpc("getblockchaininfo")
        print("daemon:", node.rpc("getnetworkinfo").get("subversion", "?"), "chain:", info.get("chain"))
        vectors["daemon"] = node.rpc("getnetworkinfo").get("subversion", "?")

        # throwaway keys (regtest only)
        k_fund, k_recv, k_refund = 0x1111, 0x2222, 0x3333
        pk_fund, pk_recv, pk_refund = L.pubkey(k_fund), L.pubkey(k_recv), L.pubkey(k_refund)
        fund_spk = L.p2pkh_script(L.hash160(pk_fund))
        fund_addr = L.b58check(c["p2pkh"], L.hash160(pk_fund))

        # pass the regtest activation height of CLTV first, so a rejection below is a CONSENSUS rule, not just relay policy
        left = args.premine
        while left > 0:
            n = min(left, 500)
            node.rpc("generatetoaddress", n, fund_addr)
            left -= n
        # three coinbases to our key, then enough blocks to mature them
        hashes = node.rpc("generatetoaddress", 4, fund_addr)
        node.rpc("generatetoaddress", args.maturity, fund_addr)
        cbs = []
        for h in hashes:
            blk = node.rpc("getblock", h, 2)
            cb = blk["tx"][0]
            assert bytes.fromhex(cb["vout"][0]["scriptPubKey"]["hex"]) == fund_spk, "coinbase does not pay our key"
            cbs.append((cb["txid"], round(cb["vout"][0]["value"] * 1e8)))
        vectors["height_at_test"] = node.rpc("getblockcount")
        check("mined 4 mature coinbases paying our P2PKH key", True, f"values {[v for _, v in cbs]} sats")

        now = int(time.time())
        locktime = now + 3600
        fee = c["fee"]
        # regtest rewards halve quickly, so size the HTLC from what the coinbases hold
        amount = (min(v for _, v in cbs) - fee) // 2
        assert amount > 3 * fee, f"coinbase too small ({amount} sats) for fee {fee}; lower --premine"
        secrets = {"claim": os.urandom(32), "refund": os.urandom(32), "badsize": os.urandom(31), "mall": os.urandom(32)}
        htlcs = {}
        fund_txs = {}

        def make_tx():
            return L.Tx(version=c["version"], ntime=now if c["ntime"] else None)

        for idx, (name, secret) in enumerate(secrets.items()):
            redeem = L.htlc_script(L.sha256(secret), pk_recv, pk_refund, locktime)
            spk = L.p2sh_script(redeem)
            txid, value = cbs[idx]
            tx = make_tx()
            tx.inputs = [L.tx_input(txid, 0)]
            tx.outputs = [(amount, spk), (value - amount - fee, fund_spk)]
            sig = L.sign(k_fund, tx.legacy_sighash(0, fund_spk)) + b"\x01"
            tx.inputs[0]["script_sig"] = L.push(sig) + L.push(pk_fund)
            htlcs[name] = dict(redeem=redeem, spk=spk, secret=secret)
            fund_txs[name] = tx
        for name, tx in fund_txs.items():
            try:
                node.rpc("sendrawtransaction", tx.serialize().hex())
                ok, detail = True, tx.txid()
            except L.RpcError as e:
                ok, detail = False, e.message
            check(f"funding tx for '{name}' HTLC (P2SH, standard) accepted", ok, detail)
            if not ok:
                raise SystemExit(1)
        node.rpc("generatetoaddress", 1, fund_addr)
        redeem_example = htlcs["claim"]["redeem"]
        vectors["redeem_script_hex"] = redeem_example.hex()
        vectors["redeem_script_len"] = len(redeem_example)
        vectors["locktime"] = locktime
        vectors["keys"] = {"funding": hex(k_fund), "recipient": hex(k_recv), "refund": hex(k_refund)}
        vectors["funding"] = {n: {"hex": t.serialize().hex(), "txid": t.txid()} for n, t in fund_txs.items()}

        def spend(name, claim, secret=None, locktime_field=0, ntime=None):
            h = htlcs[name]
            ft = fund_txs[name]
            tx = L.Tx(version=c["version"], ntime=(ntime if c["ntime"] else None), locktime=locktime_field)
            tx.inputs = [L.tx_input(ft.txid(), 0, 0xFFFFFFFF if claim else 0xFFFFFFFE)]
            tx.outputs = [(amount - fee, fund_spk)]
            key = k_recv if claim else k_refund
            sig = L.sign(key, tx.legacy_sighash(0, h["redeem"])) + b"\x01"
            if claim:
                tx.inputs[0]["script_sig"] = L.push(sig) + L.push(secret) + bytes([L.OP_1]) + L.push(h["redeem"])
            else:
                tx.inputs[0]["script_sig"] = L.push(sig) + bytes([L.OP_0]) + L.push(h["redeem"])
            return tx

        # ---- claim paths
        expect_reject(node, spend("claim", True, os.urandom(32), ntime=now).serialize().hex(), "claim with a WRONG secret is rejected")
        expect_reject(node, spend("badsize", True, secrets["badsize"], ntime=now).serialize().hex(),
                      "claim with a 31-byte secret whose hash matches is rejected (OP_SIZE 32 works)")
        good = spend("claim", True, secrets["claim"], ntime=now)
        try:
            txid = node.rpc("sendrawtransaction", good.serialize().hex())
            check("claim with the right secret is accepted (standard, mempool)", True, txid)
        except L.RpcError as e:
            check("claim with the right secret is accepted (standard, mempool)", False, e.message)
            raise SystemExit(1)
        node.rpc("generatetoaddress", 1, fund_addr)
        mined = node.rpc("getrawtransaction", good.txid(), True)
        check("claim transaction is confirmed", mined.get("confirmations", 0) >= 1, f"txid {good.txid()}")
        script_sig_hex = mined["vin"][0]["scriptSig"]["hex"]
        check("the secret is readable from the on-chain scriptSig", secrets["claim"].hex() in script_sig_hex)
        vectors["claim"] = {"hex": good.serialize().hex(), "txid": good.txid(), "secret": secrets["claim"].hex()}

        # ---- refund paths
        early = spend("refund", False, locktime_field=locktime, ntime=now)
        expect_reject(node, early.serialize().hex(), "refund BEFORE the locktime is rejected")

        mock = locktime + 7200
        node.rpc("setmocktime", mock)
        node.rpc("generatetoaddress", 12, fund_addr)
        mtp = node.rpc("getblockchaininfo")["mediantime"]
        check("median time past has passed the locktime after mocking time and mining 12 blocks", mtp > locktime, f"mtp {mtp} > {locktime}")

        low = spend("refund", False, locktime_field=locktime - 1, ntime=mock)
        expect_reject(node, low.serialize().hex(), "refund with nLockTime below the script's locktime is rejected (CLTV)")
        final_seq = spend("refund", False, locktime_field=locktime, ntime=mock)
        final_seq.inputs[0]["sequence"] = 0xFFFFFFFF
        sig = L.sign(k_refund, final_seq.legacy_sighash(0, htlcs["refund"]["redeem"])) + b"\x01"
        final_seq.inputs[0]["script_sig"] = L.push(sig) + bytes([L.OP_0]) + L.push(htlcs["refund"]["redeem"])
        expect_reject(node, final_seq.serialize().hex(), "refund with a final nSequence (0xffffffff) is rejected (CLTV)")

        # ---- CONSENSUS check: build blocks directly (skips relay rules, runs the full block validity check)
        def block_result(tx):
            try:
                r = node.rpc("generateblock", fund_addr, [tx.serialize().hex()])
                return True, r.get("hash", "")
            except L.RpcError as e:
                return False, e.message

        def refund_variant(lock, seq):
            tx = spend("badsize", False, locktime_field=lock, ntime=mock)
            tx.inputs[0]["sequence"] = seq
            sig = L.sign(k_refund, tx.legacy_sighash(0, htlcs["badsize"]["redeem"])) + b"\x01"
            tx.inputs[0]["script_sig"] = L.push(sig) + bytes([L.OP_0]) + L.push(htlcs["badsize"]["redeem"])
            return tx

        for label, tx in (("nLockTime below the script's locktime", refund_variant(locktime - 1, 0xFFFFFFFE)),
                          ("a final nSequence (0xffffffff)", refund_variant(locktime, 0xFFFFFFFF))):
            ok, msg = block_result(tx)
            check(f"CONSENSUS: a BLOCK containing a refund with {label} is refused",
                  not ok, msg + "  (control below shows the same path accepts the correct refund)")
        ok, msg = block_result(refund_variant(locktime, 0xFFFFFFFE))
        check("CONSENSUS: a block containing the correct refund (control) is accepted", ok, msg)

        late = spend("refund", False, locktime_field=locktime, ntime=mock)
        try:
            txid = node.rpc("sendrawtransaction", late.serialize().hex())
            check("refund AFTER the locktime is accepted", True, txid)
            node.rpc("generatetoaddress", 1, fund_addr)
            conf = node.rpc("getrawtransaction", late.txid(), True).get("confirmations", 0)
            check("refund transaction is confirmed", conf >= 1, f"txid {late.txid()}")
        except L.RpcError as e:
            check("refund AFTER the locktime is accepted", False, e.message)
        vectors["refund"] = {"hex": late.serialize().hex(), "txid": late.txid(), "locktime": locktime}

        if c["ntime"]:
            # RDD: nTime is not covered by the signature. Test with the NODE (testmempoolaccept consumes nothing):
            # the same signed scriptSig with two different nTime values must both be valid, with different txids.
            v1 = spend("mall", False, locktime_field=locktime, ntime=mock)
            v2 = spend("mall", False, locktime_field=locktime, ntime=mock + 5)
            v2.inputs[0]["script_sig"] = v1.inputs[0]["script_sig"]  # signature made for v1, reused unchanged
            r1 = node.rpc("testmempoolaccept", [v1.serialize().hex()])[0]
            r2 = node.rpc("testmempoolaccept", [v2.serialize().hex()])[0]
            check("RDD: the node accepts the same signature with a DIFFERENT nTime, and the txid differs (txid malleability)",
                  r1["allowed"] and r2["allowed"] and v1.txid() != v2.txid(),
                  f"{v1.txid()[:12]} vs {v2.txid()[:12]}; reasons: {r1.get('reject-reason')}, {r2.get('reject-reason')}")
            vectors["ntime_malleability"] = {"v1": v1.serialize().hex(), "v2": v2.serialize().hex()}

    finally:
        node.stop()
        vectors["checks"] = results
        if args.out:
            os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
            with open(args.out, "w") as f:
                json.dump(vectors, f, indent=2)
    failed = [r for r in results if not r["ok"]]
    print(f"\n{len(results) - len(failed)} passed, {len(failed)} failed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
