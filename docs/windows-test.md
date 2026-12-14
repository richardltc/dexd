# Testing dexd on Windows

Thank you for helping. This takes about 15 minutes. **Nothing here uses real money**: the wallet you create is a new, empty one that you delete afterwards, and the checks below only read, never send coins. The programs are not signed yet, so Windows may show a "Windows protected your PC" (SmartScreen) message: choose **More info**, then **Run anyway**.

You need these two files from the release folder (version 0.1.8 or newer; older ones have no `check` command): `dexd-<version>-windows-x86_64.exe` and `dex-cli-<version>-windows-x86_64.exe`. Check the download first: in PowerShell run `Get-FileHash <file> -Algorithm SHA256` and compare with `SHA256SUMS` (it has to match exactly).

Put both files in one folder, for example `C:\dextest`, and rename them to `dexd.exe` and `dex-cli.exe` to keep the commands short. Use a **PowerShell** window opened in that folder.

## 1. Start dexd
Use a throw-away data folder so that nothing of yours is touched:

```
.\dexd.exe --datadir C:\dextest\data
```

Leave this window open (dexd logs here). Open a **second** PowerShell window in the same folder for the rest.

## 2. Run the self-test
```
.\dex-cli.exe --datadir C:\dextest\data check
```
Wait a minute if it says "not connected to any peer", then run it again. Expected:
- `ok    only one account can open the folder: <your account>` (this checks that the data folder is private to you)
- `ok    dexd 0.1.x answers ...`
- `ok    connected to 1 peer(s)` or more (the project's server is the first one)
- `reachability: unknown` at first, then `private` after about half a minute if you are behind a home router (that is normal and fine).

Copy the whole output of `check` into your message.

## 3. Wallet (new, empty, deleted afterwards)
```
.\dex-cli.exe --datadir C:\dextest\data wallet.create
```
It asks for a password twice (type something simple; nothing is shown while you type) and shows 12 recovery words. **Do not use these words anywhere else.** Then:
```
.\dex-cli.exe --datadir C:\dextest\data wallet.status
.\dex-cli.exe --datadir C:\dextest\data receive LTC
```
`receive` prints a Litecoin address; do **not** send anything to it.

## 4. Optional: the web page
dexd also has a small web page, served only on your own computer. You can skip this step if you are short of time.
```
.\dex-cli.exe --datadir C:\dextest\data ui
```
This should open your browser. If it does not, the command prints an address: copy it into a browser on **the same computer**. **That address contains dexd's access token: do not paste it into your message, and do not share a screenshot that shows it.** (The page removes the token from the address bar as soon as it loads.)

What to expect and check, in order:
1. The page loads with a "dexd" heading and a menu: Swap, Offers, Wallet, History, Settings. Does it look right (readable, nothing cut off or overlapping)?
2. It asks for your wallet password (or to confirm the recovery words you were shown): use the password from step 3. If it asks for the words, you may skip the check; just tell us it asked.
3. **Wallet**: BTC, LTC, RDD and DIVI are listed, all at 0, and none says an error. A coin may say it is still reading the chain for a minute.
4. **Settings**: opens without an error. It shows "mainnet (real coins)" (the wallet is empty, so nothing is at risk), the data folder `C:\dextest\data\...`, a table with the four coins and "up to date" next to each once synced, and a "Peer network" box that says you are connected to at least one other dexd.
5. Open each of the five menu items once. Note any that stay empty, show a red error, or never finish loading.
6. If you can, press Tab a few times: a visible outline should move between links and buttons.

Do not try to swap anything; there are no coins, and nothing here should send any.

## 5. Reply with
1. The `check` output (step 2), and a second run after step 3.
2. Whether the SmartScreen warning appeared, and anything that looked wrong or confusing.
3. Anything printed in the dexd window that starts with `WARN` or `ERROR`.
4. The output of `icacls C:\dextest\data` (it lists who can open the folder; it should show only your account).
5. If you did step 4: which items worked, and what you saw for any that did not (a screenshot is fine as long as the address bar is not in it).

## 6. Clean up
Press Ctrl+C in the dexd window, then delete the `C:\dextest` folder.

## What this is checking
That the programs start on Windows, that the data folder is made private to your account, that dexd reaches the project's server and other peers, and that creating a wallet works, and (optionally) that the web page opens and shows the wallet. It does not test swaps.
