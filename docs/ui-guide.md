# Using the dexd web page

The page is built into dexd and is served only to your own computer. Written 2026-12-11 from the page's code (0.1.11); I have not walked through it in a real browser, so tell me where it differs.

## Opening it
1. Start dexd (`dexd`, leave the window open). When you start it by hand from a terminal on a desktop, it opens the page in your browser by itself, with the access token attached, and then the page removes the token from the address bar. The token changes every time dexd starts, so a page left open from before a restart needs reopening.
2. If no browser opens, or you closed the page, run `dex-cli ui` in another window. It does the same thing.
3. If the page says dexd did not accept its token, run `dex-cli ui` again. Do not copy the address between computers: it works only on the computer dexd runs on.

dexd does not open a browser when it runs without a terminal (a service, a startup script), over ssh, with no desktop, or when it listens beyond this computer. To stop it for one start use `dexd --no-browser`; to stop it for good put `open_browser = false` under `[ui]` in `dexd.toml`.

Each coin has a small round picture beside its ticker, so coins are easy to tell apart: the logo for BTC, LTC and RDD, and a purple "D" badge for DIVI (no logo file yet). The ticker is always written too.

The menu has five places: **Markets**, **My Offers**, **Wallet**, **History**, **Settings**. It appears once a wallet exists.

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
- While a coin is catching up its balance is not final: a zero reads "Checking your coins…", a found amount is dimmed and reads "found so far, not final yet", a note above the cards says so, and Send for that coin is switched off. Once the coin is green it reads "ready to use".

## Wallet
One card per coin with your balance, **Receive** and **Send**.
- **Receive** shows an address to give to somebody, with a QR code a phone wallet can scan. **Copy** puts it on the clipboard. Each press can give a fresh address.
- **Send:** enter the address and the amount, press *Review payment*. dexd shows what will leave your wallet, the fee and where the rest goes. Press *Send it* to send. Nothing leaves until then.
- Coins marked **immature** (new mining or staking rewards) or **unconfirmed** cannot be spent yet. Coins **locked in swaps** are in a swap that is running.

## Markets (look, buy, sell and make offers on one page)
1. **Trading pairs** at the top: choose a coin, then one of its pairs (for example DIVI, then DIVI / RDD). Pairs with no offers at all are greyed with a dashed outline, and a pair with offers shows how many there are; a coin is greyed when none of its pairs has an offer. Greyed ones can still be pressed, for when you want to make the first offer. dexd remembers your choice in this browser.
2. The header shows the best buy and best sell price on that pair, the spread between them (as a percentage of the sell price) and how many offers are open.
3. The two tables list other people's offers. When you ask for a swap whose network fees would be more than 5% of it, the quote shows a yellow note with the percentage. **Sell DIVI (you buy)** are offers to sell, with a *Buy* button; **Buy DIVI (you sell)** are offers to buy, with a *Sell* button. Press one and a pop-up opens with everything filled in: the amount (change it to take a smaller part when the offer allows it), what you give and what you receive. *Start swap* opens the swap's progress page. Your own offers have a *yours* tag and no button. After a restart dexd shows the offers it had a moment ago at once, with a *saved* tag until a peer has confirmed them.
4. **Make an offer** (on the right): Buy or Sell, the amount, your price and optionally the smallest part someone may take, then *Publish offer*. Your coins are not locked while the offer is open; they are locked only when somebody takes it and a swap starts. When someone takes it and it matches your offer exactly, dexd accepts for you. dexd renews it every few minutes while it runs and your wallet is unlocked; if dexd stops, others stop seeing it within ten minutes. Every swap costs a fixed amount in network fees, whatever its size, so very small offers are not allowed: the smallest part of an offer must be big enough that fees stay under a tenth of it (about 0.0023 BTC, 0.0012 LTC, 0.0115 RDD or 0.0012 DIVI at the usual fee rates). The form shows the least amount under the price box, worked out at your price, and turns it into a warning if your amount (or smallest part) is below it.
- **Suggested price:** the price box is filled in with a starting price, tidied to be easy to read (100 or more is a whole number, 1 to 100 has two decimals, below 1 keeps four significant digits), and says where it came from. Prices in the order book and your offers are never rounded; only trailing zeros are dropped. With other people's offers on the pair it is halfway between the best buying and best selling offer. With none, it is empty, unless you turned on `[prices] enabled = true` in `dexd.toml`: then dexd uses CoinGecko and CoinPaprika (they see your internet address). Those prices are rough for small coins. It is only a suggestion, and you get a warning if your price is more than 10% away from it.
5. **Markets overview** at the bottom lists every pair with its best buy, best sell, spread and number of offers. *Trade* jumps to that pair.
6. The swap page follows each swap: a plain-English status, a progress bar, the **deadline** (keep dexd running until then) and what you must do, if anything.

The **price chart** next to the book plots the price (second coin per first coin) of the swaps that finished on that pair, one dot per swap, for 24 hours, 7 days, 30 days or all of what dexd has (`trades.recent`: up to 1,000 swaps from the last 90 days, each checked by dexd against both chains). Hover a dot for its amount and time. Few swaps happen on small pairs, so the chart may be empty or have only a few dots. There is no depth view yet.

## My Offers
What you have published, one row per offer: what you give, what you get, the price with its coins ("114 RDD per DIVI") and its status (*Open until you cancel*, *Open until* a time, or *Paused*). Press *Cancel*, read the note (it removes the offer, your coins stay in your wallet and a swap that has already started carries on), then press *Yes, cancel it* within eight seconds. An offer that someone has taken part of says so under its name (*4 of 10 DIVI taken*); the amounts in its row are what is left. Below that are the swaps in progress, including ones that started because someone took your offer. An offer shows *Paused* while it is hidden from other people (dexd was off for a while); it comes back by itself, and a yellow note above the list says so.

## Updates
When a newer dexd has been published, a blue bar appears at the top of every page: *dexd 0.1.26 is available*, with *What's new* and *Install*. Installing downloads the new program, checks it against the project's signature, keeps your current one as `dexd.previous` and does **not** restart dexd or touch a swap that is running (it is refused while a swap runs). Restart dexd when you like to start using it; you will unlock the wallet again then. Settings has an **Updates** card with *Check now*. dexd looks when it starts and every 12 hours; `[update] check = false` in dexd.toml turns that off. From a paired phone the bar only tells you; install from the computer. `dex-cli update` does the same on the command line.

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
