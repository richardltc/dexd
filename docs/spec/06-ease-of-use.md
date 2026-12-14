# M6 Ease-of-use layer and web UI

**Prerequisites:** M4 and M5.
**Goal:** a person with no technical knowledge can go from downloading the binary to completing a swap with only a few simple steps, and a front-end developer can build a client from the documentation alone.

## High-level swap RPC

| Method | Params | Result |
|---|---|---|
| `swap.quote` | `give: "1.5 LTC"` **or** `get: "200 RDD"`, plus the other coin (`get: "RDD"` or `give: "LTC"`) | `{quote_id, give, get, price, fees: {network_fees_estimate per coin}, orders_used[], estimated_duration_secs, expires_at, warnings[]}` |
| `swap.start` | `quote_id` | the swap (or several swaps, if the quote spans several orders), with a status |
| `swap.status` | `swap_id` | the status object below |

- A quote fills from the best-priced orders, up to **[default]** 3 orders, and rounds in the user's favour (the user never gets less than quoted). It is valid for 60 s. `swap.start` re-checks that the orders still exist; if the price got worse, it fails with a plain error and a fresh quote.
- **Fees shown honestly:** the network fees for funding and claiming on both chains, as estimates, in each coin.
- Checks before starting, each with a plain-English error: the wallet is unlocked and its backup confirmed (**[default]** required before the first swap); the user has enough spendable balance, including fees; both coins are synced, with no light-client warnings; the clock is OK.

## Swap status (returned everywhere a swap appears)
```json
{
  "swap_id": "...", "state": "waiting_for_counterparty_lock",
  "step_text": "Waiting for the other side to lock their RDD (2 of 6 confirmations).",
  "progress_percent": 45,
  "user_action": null,
  "deadline": {"at": 1765400000, "text": "Keep dexd running until 14:00 UTC (in 5 hours) so it can finish the swap or refund you."},
  "outcome": null
}
```
- Write a `step_text` for every state in M4, for both roles, covering normal progress, waiting, refund pending ("Your 1.5 LTC will be refunded automatically after 09:00 UTC tomorrow; keep dexd running then"), completed and refunded. Put the strings in one module so they are easy to review and later translate.
- `user_action` is set only when the user must do something, e.g. "Unlock the wallet: swap X needs to sign its refund before 09:00 UTC".
- Warnings are pushed over `swaps.events` at T−2 h and T−30 min before any deadline that needs dexd online. If the user's dexd is not running, it obviously can't push them; the UI shows deadlines prominently so users can plan.

## API for front-end developers
- `docs/rpc.json`: an **OpenRPC 1.3** document describing every method, its parameters, results and error codes. A test starts the server and checks that the set of registered methods equals the set in `rpc.json`, so the two cannot drift.
- Examples in `docs/examples/`: `curl`, Python (standard library only) and JavaScript (`fetch` and `WebSocket` subscriptions). Each completes "check status → quote → start → follow events" against a regtest dexd. The examples run in CI as ignored tests.
- WebSocket subscriptions work with the same bearer token. Browsers can't set headers on WebSocket connections, so also accept the token as a `Sec-WebSocket-Protocol` value `dex.token.<token>`, for same-origin (UI) use only.

## Embedded web UI (cargo feature `web-ui`, on by default)
- Static files (HTML, CSS and plain JS; no build step needed to run, and no external resources or CDNs) are embedded in the binary with `include_bytes!`. They are served from `GET /ui/` on the RPC port, by an HTTP middleware in front of jsonrpsee.
- **Security:**
  - Serve only to loopback clients.
  - Check the `Host` header (`localhost` or `127.0.0.1` on the configured port) against DNS rebinding, using jsonrpsee's `HostFilterLayer`.
  - A strict CSP: `default-src 'self'`; no inline scripts.
  - The UI gets the token through `dex-cli ui`, which prints and opens `http://127.0.0.1:7650/ui/#token=<token>`. The page moves the token into `sessionStorage` and clears the fragment. With no token, the page explains in plain words how to open it.
- **Screens:**
  1. First run: create or restore a wallet, show the words, then the backup check.
  2. Balances and receive addresses.
  3. Swap: "I give / I get", with a live quote, fees and timing.
  4. Swap progress, using the status object.
  5. Swap history.
  6. Settings (read-only view of the network and connection state).
- Accessibility: keyboard-navigable, with labelled inputs, sufficient contrast, and plain language throughout.
- Report the size the UI adds to the binary. **[default]** budget: < 300 KB.

## CLI conveniences
- `dex-cli ui`: opens the UI in the default browser (prints the URL if it can't).
- Shortcuts that wrap the high-level RPC: `dex-cli quote 1.5 LTC RDD`, `dex-cli swap 1.5 LTC RDD` (shows the quote and asks for confirmation), `dex-cli balance`, `dex-cli receive LTC`.
- Human-friendly output by default; `--json` for scripts.

## Tests (acceptance)
- [ ] Unit: quote calculation (rounding, multi-order fills, insufficient liquidity), and that every state has `step_text` for both roles.
- [ ] The `rpc.json` coverage test.
- [ ] The UI's static files are served only on loopback; a request with a non-matching `Host` header is rejected; the CSP header is present.
- [ ] Ignored end-to-end test: a fresh regtest dexd pair, wallet created via RPC, funded by mining, then `swap.quote` → `swap.start` → completed, using only high-level methods.
- [ ] A manual run of the UI walkthrough, documented with screenshots in the final report.
