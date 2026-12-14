# Using the dexd web page

The page is built into dexd and is served only to your own computer. Written 2026-12-11 from the page's code (0.1.11); I have not walked through it in a real browser, so tell me where it differs.

## Opening it
1. Start dexd (`dexd`, leave the window open).
2. In another window run `dex-cli ui`. It opens your browser at the page with the access token attached, then removes the token from the address bar. The token changes every time dexd starts, so run the command again after a restart.
3. If the page says dexd did not accept its token, run `dex-cli ui` again. Do not copy the address between computers: it works only on the computer dexd runs on.

Each coin has a small round picture beside its ticker, so coins are easy to tell apart: the logo for BTC, LTC and RDD, and a purple "D" badge for DIVI (no logo file yet). The ticker is always written too.

The menu has five places: **Swap**, **Offers**, **Wallet**, **History**, **Settings**. It appears once a wallet exists.

## First time: create or restore a wallet
- **Create a new wallet:** choose a password (at least 8 characters, typed twice) and 24 words (recommended) or 12, then *Create wallet*. dexd shows your **recovery words once**. Write them on paper, in order. Anyone with them can take your coins; without them nobody can bring your coins back.
- **Restore a wallet:** type the 12 or 24 words separated by spaces, choose a new password for this computer, then *Restore wallet*. Older coins can take a while to appear while dexd reads the chains.
- A banner reminds you to **check your backup** until you have done it (*Check my backup*: dexd asks for three of your words). Swapping needs it.

## Unlocking
dexd needs your password to sign swaps and payments. The page asks when needed (*Unlock your wallet*), and shows "Wallet unlocked" with a lock button at the top. Swaps already running carry on while the wallet is locked.

## Reading the coin badges
Each coin has a badge with a ring.
- **Amber, filling:** still catching up. The ring shows the percentage; hover over the badge for the numbers.
- **Green, full, with a tick:** "up to date": the chain and your wallet have both been read.
- While amber, **Send is switched off, and offers and swaps that use that coin are refused** ("still reading blocks for your wallet"). Wait for green. It comes back by itself.
- The balance reads "found so far" while a coin is catching up and "ready to use" once it is green.

## Wallet
One card per coin with your balance, **Receive** and **Send**.
- **Receive** shows an address to give to somebody, with a QR code a phone wallet can scan. **Copy** puts it on the clipboard. Each press can give a fresh address.
- **Send:** enter the address and the amount, press *Check*. dexd shows what will leave your wallet, the fee and where the rest goes. Press *Send it* to send. Nothing leaves until then.
- Coins marked **immature** (new mining or staking rewards) or **unconfirmed** cannot be spent yet. Coins **locked in swaps** are in a swap that is running.

## Swap (the quickest way to trade)
1. Choose what you give and what you get, and type an amount in **one** of the two boxes: either "give 4 RDD" or "get 5 DIVI". The **⇄** button swaps the two coins around.
2. dexd looks through other people's offers and shows **Your swap**: what you give, what you get, the price, the fees, the orders used and how long it should take. Nothing is locked yet. You can look at prices without unlocking.
3. If it looks right, press **Start swap** (the wallet must be unlocked and the backup confirmed).
4. The page follows the swap: a plain-English status, a progress bar, the **deadline** (keep dexd running until then) and what you must do, if anything. Leave dexd running and online until it says it is done.

## Offers (trade at your own price)
- **Suggested price:** the price box is filled in with a starting price, tidied to be easy to read (100 or more is a whole number, 1 to 100 has two decimals, below 1 keeps four significant digits), and says where it came from. Prices in the order book and your offers are never rounded; only trailing zeros are dropped. With other people's offers on the pair it is halfway between the best buying and best selling offer. With none, it is empty, unless you turned on `[prices] enabled = true` in `dexd.toml`: then dexd uses CoinGecko and CoinPaprika (they see your internet address). Those prices are rough for small coins. It is only a suggestion, and you get a warning if your price is more than 10% away from it.
- **Nobody offering your swap?** On the Swap page, *Make an offer instead* lets you type both amounts and takes you to the Offers form with them filled in.
- **Make an offer:** choose the pair first (for example DIVI / RDD), then Sell or Buy, the amount and your price, and optionally the smallest part someone may take. *Publish offer*. The offer stays open until you cancel it (dexd renews it every few minutes while it runs and your wallet is unlocked). If dexd stops or the wallet stays locked, other people stop seeing it within ten minutes, and it comes back by itself once dexd runs again and the wallet is unlocked. Your coins are not locked while the offer is open; they are locked only when somebody takes it and a swap starts. When someone takes it and it matches your offer exactly, dexd accepts for you.
- **Your offers** lists what you have published, with a *Cancel* button (press it, then *Yes, cancel it* within five seconds). An offer lasts **one hour** by default (the longest possible is 24 hours; the page has no box for this, so use `dex-cli orders.create ... expires_in=<seconds>` for a longer one), or until it is used up. Publish it again when it ends.
- **Everyone's offers** shows the order book for the pair you choose (it follows the pair in the form above; choose *All pairs* to see every pair that has offers, and the page remembers that choice in this browser). Press *Buy* or *Sell* on someone else's offer to swap with it directly: a panel shows what you give and receive, lets you take a smaller part when the offer allows it, and *Start swap* opens the swap's progress page. Your own offers have no button. If dexd is not connected to any peer, the tables say so. After a restart dexd shows the offers it had a moment ago at once, with a *saved* tag until a peer has confirmed them.
- dexd must be running for your offer to be seen: when dexd stops, others can no longer take it.

## History
Every swap you started or took, newest first, with its state. Open one to see its steps, progress and what happened. Finished swaps show *completed*, *refunded* (you got your own coins back) or *aborted*.

## Settings
Shows how dexd is running: the coins it follows (with the same badges), network peers and whether other computers can reach you. It only shows things; change them in `dexd.toml` in the data folder, then restart dexd.

## When something looks wrong
- A red message gives a code, what happened and what to try. Codes are listed in `docs/rpc.md`.
- **1207 "still reading blocks for your wallet":** wait for the coin's badge to turn green.
- The page updates by itself. If it seems frozen, reload it; if it says the token was not accepted, run `dex-cli ui` again.
- `dex-cli check` tests that everything works and gives you something to send me.

Amounts, balances and prices are shown in a fixed-width font with thousands separators (1,970,000.5). The separators are only for reading: dexd never receives them, and amount fields you type into take plain numbers.
