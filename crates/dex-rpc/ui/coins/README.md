# Coin logos

`btc.svg` and `ltc.svg` come from the `cryptocurrency-icons` collection
(https://github.com/spothq/cryptocurrency-icons, `svg/color/`), which is released under CC0 1.0 (public domain
dedication). They were downloaded on 2026-12-12 and read in full: plain shapes only, no scripts or links.

`rdd.svg` is ReddCoin's official pinwheel (`ReddCoin-Pinwheel-CLR-256.svg`) from https://brand.reddcoin.com/ (downloaded
2026-12-12, read in full: eight paths, no scripts or links). The ReddCoin brand site gives the community permission to use
the official logo responsibly, as long as nothing is presented as officially produced or endorsed by ReddCoin. dexd shows
it only to identify the coin and says nothing about endorsement. (The collection's earlier RDD icon was wrong and was
replaced.)

The names and logos of the coins themselves belong to their projects; they are shown only to identify each coin.

`divi.png` is the Divi "D" mark from diviproject.org (its 256-pixel favicon, resized to 64 pixels, downloaded 2026-12-12).
The site offers no SVG logo and I found no brand-use page, so its terms of use are not confirmed. It is shown only to
identify the coin.

PEC has no file here: the page draws a simple coloured badge instead (see `coinIcon` in `app.js`). To add a logo, put a
file here as `<ticker lower case>.svg` (or `.png`), add it to `ASSETS` in `src/ui.rs` and to `COIN_LOGO` in `app.js`.
