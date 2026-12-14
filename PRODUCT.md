# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Users
Everyday coin holders, not necessarily technical, who want to swap coins (BTC, LTC, RDD, DIVI so far) directly with other people. They use the interface served by dexd on the computer that runs it, and on a phone over the home network (paired device). They must never feel at risk of losing funds, so they need plain English and clear next steps.

## Product Purpose
dexd is a peer-to-peer decentralized exchange daemon. Instances find each other with no central servers, share an order book and swap coins with HTLC atomic swaps. Everything is driven through a JSON-RPC interface (`docs/rpc.md`); the web UI embedded in the binary is the reference front end. Success: a person completes a swap, understands where their coins are at each step, and never loses coins.

## Positioning
No middleman and no lost coins: peer-to-peer atomic swaps from one small binary with its own wallet and light client. Either both sides are paid or each side gets its own coins back.

## Operating Context
Runs as one static binary per platform (Linux first, Windows built). Wallet created or restored from recovery words in the UI; a swap involves waiting for block confirmations on both chains, so the UI shows progress per side (steps and confirmation dots). The UI is protected by an RPC token (`dex-cli ui`) or a paired-device token; phones reach it over HTTPS on the home LAN.

## Capabilities and Constraints
- Amounts are integers in the smallest unit; the UI formats them, never floats.
- Errors carry a stable code, a plain-English message and a suggested fix.
- Strict CSP: plain JavaScript, no build step, no external resources; assets are compiled into the binary.
- Must work on desktop and mobile widths, light and dark.
- Terminology: "offer", "swap", "pair", "wallet scan" (reading blocks for the wallet), chain "sync" are distinct and not interchangeable.

## Brand Commitments
The name is written lowercase: `dexd`. The running version appears in small monospace next to it. No logo terms beyond the coin badges are settled.

## Evidence on Hand
Real mainnet DIVI↔RDD swap completed with another user. Source: `crates/dex-rpc/ui/` (index.html, app.js, style.css, coins/). No user research, testimonials or metrics exist; do not invent them.

## Product Principles
1. Funds safety is visible: show where each side's coins are, and refuse rather than guess.
2. Plain English over jargon; say what happens next and what, if anything, the person must do.
3. Show real state honestly (syncing vs. reading wallet vs. waiting for confirmations) rather than a vague spinner.
4. Zero setup and safe defaults; advanced detail is available but never in the way.
5. Small and fast: no heavy dependencies or external resources.

## Accessibility & Inclusion
No formal standard was required beyond what the UI already does (aria-live regions, labelled controls, light and dark themes). Not recorded as a WCAG target.
