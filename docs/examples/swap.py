#!/usr/bin/env python3
"""Check status -> quote -> start -> follow, using only the Python standard library.

    python3 swap.py "1.5 LTC" "RDD"            # shows the quote, asks before starting
    python3 swap.py --yes "LTC" "200 RDD"      # starts without asking

Needs a running dexd (default network mainnet; use DEXD_DATADIR / DEXD_NETWORK / DEXD_RPC to change).
"""
import json, os, sys, time, urllib.request

network = os.environ.get("DEXD_NETWORK", "mainnet")
datadir = os.environ.get("DEXD_DATADIR", os.path.expanduser("~/.dexd"))
rpc_url = "http://" + os.environ.get("DEXD_RPC", "127.0.0.1:7650")
token = open(os.path.join(datadir, network, "rpc.cookie")).read().strip()


def rpc(method, **params):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    req = urllib.request.Request(rpc_url, body, {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
    try:
        reply = json.load(urllib.request.urlopen(req))
    except urllib.error.HTTPError as e:  # a wrong token is an HTTP 401 with a text body
        sys.exit(f"dexd refused the request: {e.read().decode().strip()}")
    if "error" in reply:
        err = reply["error"]
        sys.exit(f"error {err['code']}: {err['message']}\n  hint: {(err.get('data') or {}).get('hint', '')}")
    return reply["result"]


args = [a for a in sys.argv[1:] if a != "--yes"]
if len(args) != 2:
    sys.exit(__doc__)
give, get = args

# 1. is the wallet ready?
wallet = rpc("wallet.status")
print("wallet:", wallet["next_step"])
if not (wallet["exists"] and wallet["unlocked"] and wallet["backup_confirmed"]):
    sys.exit("Set up and unlock the wallet first (wallet.create / wallet.unlock / wallet.confirm_backup).")

# 2. quote
q = rpc("swap.quote", give=give, get=get)
print(f"You give {q['give']} and get {q['get']} (price {q['price']}), fees {[f['text'] for f in q['fees']]}")
for w in q["warnings"]:
    print("warning:", w)
if "--yes" not in sys.argv and input("Start? [y/N] ").strip().lower() not in ("y", "yes"):
    sys.exit("Nothing was started.")

# 3. start
started = rpc("swap.start", quote_id=q["quote_id"])
for w in started["warnings"]:
    print("warning:", w)
ids = [s["swap_id"] for s in started["swaps"]]

# 4. follow (polling; swaps.subscribe gives the same news over a WebSocket, see swap.js)
seen = {}
while True:
    done = True
    for i in ids:
        s = rpc("swap.status", swap_id=i)
        if seen.get(i) != s["status"]:
            seen[i] = s["status"]
            print(f"[{i[:8]}] {s['status']} ({s['progress_percent']}%)")
            if s["user_action"]:
                print("   ->", s["user_action"])
        done = done and s["finished"]
    if done:
        break
    time.sleep(5)
print("Finished.")
