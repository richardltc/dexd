"""Helpers for the M0 HTLC spikes. SPIKE CODE ONLY: slow, unaudited, never used for real funds.

Contains a pure-Python secp256k1 ECDSA signer (RFC 6979, low-S), base58check, script and
transaction building for the legacy and BIP143 sighash algorithms, and a regtest daemon driver.
The keys it makes are throwaway regtest keys.
"""

import base64
import hashlib
import hmac
import json
import os
import shutil
import subprocess
import time
import urllib.request

# ---------------------------------------------------------------- hashes


def sha256(b):
    return hashlib.sha256(b).digest()


def sha256d(b):
    return sha256(sha256(b))


def hash160(b):
    return hashlib.new("ripemd160", sha256(b)).digest()


# ---------------------------------------------------------------- secp256k1

P = 2**256 - 2**32 - 977
N = 0xFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFEBAAEDCE6AF48A03BBFD25E8CD0364141
G = (
    0x79BE667EF9DCBBAC55A06295CE870B07029BFCDB2DCE28D959F2815B16F81798,
    0x483ADA7726A3C4655DA4FBFC0E1108A8FD17B448A68554199C47D08FFB10D4B8,
)


def _add(a, b):
    if a is None:
        return b
    if b is None:
        return a
    if a[0] == b[0] and (a[1] + b[1]) % P == 0:
        return None
    if a == b:
        m = 3 * a[0] * a[0] * pow(2 * a[1], -1, P) % P
    else:
        m = (b[1] - a[1]) * pow(b[0] - a[0], -1, P) % P
    x = (m * m - a[0] - b[0]) % P
    return (x, (m * (a[0] - x) - a[1]) % P)


def point_mul(k, pt=G):
    r = None
    while k:
        if k & 1:
            r = _add(r, pt)
        pt = _add(pt, pt)
        k >>= 1
    return r


def pubkey(priv):
    x, y = point_mul(priv)
    return bytes([2 + (y & 1)]) + x.to_bytes(32, "big")


def _rfc6979(priv, h):
    x = priv.to_bytes(32, "big")
    v, k = b"\x01" * 32, b"\x00" * 32
    k = hmac.new(k, v + b"\x00" + x + h, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    k = hmac.new(k, v + b"\x01" + x + h, hashlib.sha256).digest()
    v = hmac.new(k, v, hashlib.sha256).digest()
    while True:
        v = hmac.new(k, v, hashlib.sha256).digest()
        c = int.from_bytes(v, "big")
        if 1 <= c < N:
            return c
        k = hmac.new(k, v + b"\x00", hashlib.sha256).digest()
        v = hmac.new(k, v, hashlib.sha256).digest()


def _der_int(i):
    b = i.to_bytes((i.bit_length() + 8) // 8, "big")
    return b"\x02" + bytes([len(b)]) + b


def sign(priv, digest32):
    """DER ECDSA signature, low-S."""
    k = _rfc6979(priv, digest32)
    r = point_mul(k)[0] % N
    s = pow(k, -1, N) * (int.from_bytes(digest32, "big") + r * priv) % N
    if s > N // 2:
        s = N - s
    body = _der_int(r) + _der_int(s)
    return b"\x30" + bytes([len(body)]) + body


# ---------------------------------------------------------------- base58 / bech32

B58 = "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz"


def b58check(version, payload):
    data = bytes([version]) + payload
    data += sha256d(data)[:4]
    n = int.from_bytes(data, "big")
    out = ""
    while n:
        n, r = divmod(n, 58)
        out = B58[r] + out
    return "1" * (len(data) - len(data.lstrip(b"\x00"))) + out


# ---------------------------------------------------------------- script

OP_0, OP_1, OP_IF, OP_ELSE, OP_ENDIF = 0x00, 0x51, 0x63, 0x67, 0x68
OP_DROP, OP_SIZE, OP_EQUAL, OP_EQUALVERIFY = 0x75, 0x82, 0x87, 0x88
OP_SHA256, OP_HASH160, OP_CHECKSIG, OP_CLTV, OP_DUP = 0xA8, 0xA9, 0xAC, 0xB1, 0x76


def push(data):
    n = len(data)
    if n < 0x4C:
        return bytes([n]) + data
    if n <= 0xFF:
        return b"\x4c" + bytes([n]) + data
    return b"\x4d" + n.to_bytes(2, "little") + data


def scriptnum(n):
    """Minimal CScriptNum encoding (positive numbers only)."""
    out = bytearray()
    while n:
        out.append(n & 0xFF)
        n >>= 8
    if out and out[-1] & 0x80:
        out.append(0)
    return bytes(out)


def htlc_script(secret_hash, recipient_pk, refund_pk, locktime):
    """The redeem script of docs/spec/shared.md, byte for byte."""
    return (
        bytes([OP_IF, OP_SIZE])
        + push(b"\x20")
        + bytes([OP_EQUALVERIFY, OP_SHA256])
        + push(secret_hash)
        + bytes([OP_EQUALVERIFY])
        + push(recipient_pk)
        + bytes([OP_ELSE])
        + push(scriptnum(locktime))
        + bytes([OP_CLTV, OP_DROP])
        + push(refund_pk)
        + bytes([OP_ENDIF, OP_CHECKSIG])
    )


def p2pkh_script(h160):
    return bytes([OP_DUP, OP_HASH160]) + push(h160) + bytes([OP_EQUALVERIFY, OP_CHECKSIG])


def p2sh_script(script):
    return bytes([OP_HASH160]) + push(hash160(script)) + bytes([OP_EQUAL])


def p2wsh_script(script):
    return bytes([OP_0]) + push(sha256(script))


# ---------------------------------------------------------------- transactions


def varint(n):
    if n < 0xFD:
        return bytes([n])
    if n <= 0xFFFF:
        return b"\xfd" + n.to_bytes(2, "little")
    return b"\xfe" + n.to_bytes(4, "little")


class Tx:
    """inputs: list of dicts {txid(hex, display order), vout, script_sig(bytes), sequence, witness(list)}
    outputs: list of (value_sats, script_pubkey). `ntime` is serialised after nLockTime when not None."""

    def __init__(self, version=2, inputs=None, outputs=None, locktime=0, ntime=None):
        self.version, self.inputs, self.outputs = version, inputs or [], outputs or []
        self.locktime, self.ntime = locktime, ntime

    def _body(self, script_sigs=None, with_ntime=True):
        o = self.version.to_bytes(4, "little", signed=True) + varint(len(self.inputs))
        for i, inp in enumerate(self.inputs):
            ss = inp["script_sig"] if script_sigs is None else script_sigs[i]
            o += bytes.fromhex(inp["txid"])[::-1] + inp["vout"].to_bytes(4, "little") + varint(len(ss)) + ss
            o += inp["sequence"].to_bytes(4, "little")
        o += varint(len(self.outputs))
        for v, spk in self.outputs:
            o += v.to_bytes(8, "little") + varint(len(spk)) + spk
        return o

    def serialize(self, witness=True):
        has_wit = witness and any(i.get("witness") for i in self.inputs)
        head = self.version.to_bytes(4, "little", signed=True)
        body = self._body()[4:]
        tail = self.locktime.to_bytes(4, "little")
        if self.ntime is not None:
            tail += self.ntime.to_bytes(4, "little")
        if not has_wit:
            return head + body + tail
        wit = b""
        for inp in self.inputs:
            st = inp.get("witness") or []
            wit += varint(len(st)) + b"".join(varint(len(x)) + x for x in st)
        return head + b"\x00\x01" + body + wit + tail

    def txid(self):
        """Hash of the serialisation without witness data (includes nTime if present)."""
        return sha256d(self.serialize(witness=False))[::-1].hex()

    def legacy_sighash(self, idx, script_code, hashtype=1):
        """Bitcoin's original algorithm. nTime is NOT part of it (checked in reddcoin's interpreter.cpp)."""
        sigs = [script_code if i == idx else b"" for i in range(len(self.inputs))]
        data = self._body(sigs) + self.locktime.to_bytes(4, "little") + hashtype.to_bytes(4, "little")
        return sha256d(data)

    def bip143_sighash(self, idx, script_code, amount, hashtype=1):
        ins = self.inputs
        hash_prevouts = sha256d(b"".join(bytes.fromhex(i["txid"])[::-1] + i["vout"].to_bytes(4, "little") for i in ins))
        hash_seq = sha256d(b"".join(i["sequence"].to_bytes(4, "little") for i in ins))
        hash_outs = sha256d(b"".join(v.to_bytes(8, "little") + varint(len(s)) + s for v, s in self.outputs))
        i = ins[idx]
        data = (
            self.version.to_bytes(4, "little", signed=True)
            + hash_prevouts
            + hash_seq
            + bytes.fromhex(i["txid"])[::-1]
            + i["vout"].to_bytes(4, "little")
            + varint(len(script_code))
            + script_code
            + amount.to_bytes(8, "little")
            + i["sequence"].to_bytes(4, "little")
            + hash_outs
            + self.locktime.to_bytes(4, "little")
            + hashtype.to_bytes(4, "little")
        )
        return sha256d(data)


def tx_input(txid, vout, sequence=0xFFFFFFFF):
    return {"txid": txid, "vout": vout, "script_sig": b"", "sequence": sequence, "witness": []}


# ---------------------------------------------------------------- daemon driver


class RpcError(Exception):
    def __init__(self, code, message):
        super().__init__(f"{code}: {message}")
        self.code, self.message = code, message


class Node:
    def __init__(self, binary, datadir, rpc_port, p2p_port, extra_args=(), network_args=("-regtest",)):
        self.binary, self.datadir = binary, datadir
        self.rpc_port, self.p2p_port = rpc_port, p2p_port
        self.extra, self.network_args = list(extra_args), list(network_args)
        self.auth = base64.b64encode(b"spike:spikepass").decode()
        self.proc = None

    def start(self, wait=60):
        if os.path.exists(self.datadir):
            shutil.rmtree(self.datadir)
        os.makedirs(self.datadir)
        args = [self.binary, *self.network_args, f"-datadir={self.datadir}", f"-port={self.p2p_port}",
                f"-rpcport={self.rpc_port}", "-rpcuser=spike", "-rpcpassword=spikepass", "-rpcbind=127.0.0.1",
                "-rpcallowip=127.0.0.1", "-listen=0", "-dnsseed=0", "-discover=0", "-server=1", "-printtoconsole=0",
                "-acceptnonstdtxn=0", *self.extra]
        self.log = open(os.path.join(self.datadir, "spike-stdout.log"), "w")
        self.proc = subprocess.Popen(args, stdout=self.log, stderr=subprocess.STDOUT)
        deadline = time.time() + wait
        while time.time() < deadline:
            if self.proc.poll() is not None:
                raise RuntimeError(f"daemon exited early with code {self.proc.returncode}; see {self.datadir}")
            try:
                self.rpc("getblockcount")
                return
            except (RpcError, OSError):
                time.sleep(0.5)
        raise RuntimeError("daemon did not become ready")

    def rpc(self, method, *params):
        body = json.dumps({"jsonrpc": "1.0", "id": "spike", "method": method, "params": list(params)}).encode()
        req = urllib.request.Request(f"http://127.0.0.1:{self.rpc_port}/", body,
                                     {"Content-Type": "application/json", "Authorization": "Basic " + self.auth})
        try:
            with urllib.request.urlopen(req, timeout=120) as r:
                d = json.loads(r.read())
        except urllib.error.HTTPError as e:
            d = json.loads(e.read() or b"{}")
        if d.get("error"):
            raise RpcError(d["error"].get("code"), d["error"].get("message"))
        return d["result"]

    def stop(self):
        if self.proc and self.proc.poll() is None:
            try:
                self.rpc("stop")
                self.proc.wait(timeout=60)
            except Exception:
                self.proc.kill()
        if getattr(self, "log", None):
            self.log.close()
