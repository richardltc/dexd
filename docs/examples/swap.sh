#!/bin/sh
# The same flow with curl (and jq for reading the answers).
#   ./swap.sh "1.5 LTC" "RDD"
set -eu
NETWORK=${DEXD_NETWORK:-mainnet}
DATADIR=${DEXD_DATADIR:-$HOME/.dexd}
RPC=${DEXD_RPC:-127.0.0.1:7650}
TOKEN=$(cat "$DATADIR/$NETWORK/rpc.cookie")

rpc() { # method, params as a JSON object
  curl -sS -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
    -d "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"$1\",\"params\":${2:-{\}}}" "http://$RPC"
}

rpc wallet.status | jq -r '.result.next_step // .error.message'
QUOTE=$(rpc swap.quote "{\"give\":\"$1\",\"get\":\"$2\"}")
echo "$QUOTE" | jq -r 'if .error then "error \(.error.code): \(.error.message)" else "You give \(.result.give), you get \(.result.get), price \(.result.price)" end'
ID=$(echo "$QUOTE" | jq -r '.result.quote_id // empty')
[ -n "$ID" ] || exit 1
printf 'Start? [y/N] '; read -r ANSWER
[ "$ANSWER" = y ] || { echo "Nothing was started."; exit 0; }
SWAP=$(rpc swap.start "{\"quote_id\":\"$ID\"}" | jq -r '.result.swaps[0].swap_id')
while :; do
  S=$(rpc swap.status "{\"swap_id\":\"$SWAP\"}")
  echo "$S" | jq -r '.result | "\(.status) (\(.progress_percent)%)"'
  [ "$(echo "$S" | jq -r '.result.finished')" = true ] && break
  sleep 5
done
