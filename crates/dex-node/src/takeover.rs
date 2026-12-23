//! Taking over a wallet that something else has looked after until now: the phone app, whose own scan and payments were
//! kept apart from dexd's before they became one wallet. It also lets a wallet say from which day its chain is worth
//! reading, which a phone needs: a desktop dexd reads from a checkpoint, up to three months of blocks more.

use super::*;

/// The first block worth reading for this wallet, per coin.
const FLOOR: &str = "scan.floor.";
/// Nothing was paid to this wallet before this time (seconds since 1970), per coin: turned into `FLOOR` once the headers
/// have reached the present.
const SINCE: &str = "scan.since.";

/// What is already known about a wallet that is opened here for the first time. Safe to give every time.
#[derive(Clone, Debug, Default)]
pub struct Known {
    /// Receive addresses given out so far, per coin (the next index to give).
    pub given_out: HashMap<CoinId, u32>,
    /// When the wallet was first used, per coin. A coin that is left out is read from the newest checkpoint, and its
    /// balance says so.
    pub since: HashMap<CoinId, u64>,
}

impl Node {
    fn number<const N: usize>(&self, key: &str, coin: CoinId) -> Result<Option<[u8; N]>, DexError> {
        Ok(self.store.get_meta(&format!("{key}{}", coin.ticker()))?.and_then(|b| b.try_into().ok()))
    }

    /// The first block the scan may start from. While the date is known but not yet its block, nothing is read at all: the
    /// wallet is then "still being read", never empty.
    pub(crate) fn scan_floor_for(&self, coin: CoinId) -> u32 {
        match (self.number(FLOOR, coin), self.number::<8>(SINCE, coin)) {
            (Ok(Some(b)), _) => u32::from_le_bytes(b),
            (Ok(None), Ok(Some(_))) => u32::MAX,
            // when in doubt, read everything there is
            _ => 0,
        }
    }

    /// Was a date given for this coin (and not dropped for a rescan since)?
    pub(crate) fn start_known(&self, coin: CoinId) -> bool {
        self.scan_floor_for(coin) != 0
    }

    /// The scripts of the wallet's receive addresses, with the ones watched ahead: what a payment on its way could pay.
    pub async fn receive_scripts(&self, coin: CoinId) -> Result<Vec<ScriptBuf>, DexError> {
        let wallet = self.wallet.lock().await.wallet.clone().ok_or_else(locked)?;
        Ok(self.wallet_scripts(&wallet, self.handle(coin)?).into_iter().filter(|(_, change, _)| !change).map(|(s, _, _)| s).collect())
    }

    /// For a rescan the user asks for: from the checkpoint, whatever was noted before.
    pub(crate) fn forget_floor(&self, coin: CoinId) -> Result<(), DexError> {
        self.store.set_meta(&format!("{FLOOR}{}", coin.ticker()), &0u32.to_le_bytes())
    }

    /// Notes what is known, before the wallet is opened. Counters only ever move forwards.
    pub(crate) fn note_known(&self, known: &Known) -> Result<(), DexError> {
        let _one = self.addr_lock.lock().unwrap_or_else(|e| e.into_inner());
        for (&coin, &next) in &known.given_out {
            if next > self.next_index(coin)? {
                self.store.set_meta(&format!("addr.next.{}", coin.ticker()), &next.to_le_bytes())?;
            }
        }
        for (coin, since) in &known.since {
            if self.number::<4>(FLOOR, *coin)?.is_none() {
                self.store.set_meta(&format!("{SINCE}{}", coin.ticker()), &since.to_le_bytes())?;
            }
        }
        Ok(())
    }

    /// Turns the noted dates into blocks, once each coin's headers have reached the present, and starts reading there.
    pub(crate) fn start_floors(self: &Arc<Self>) {
        for h in self.chains.get().map(|v| v.as_slice()).unwrap_or_default() {
            if self.scan_floor_for(h.params.coin) == u32::MAX {
                let (weak, h) = (Arc::downgrade(self), h.clone());
                tokio::spawn(async move {
                    while let Some(node) = weak.upgrade() {
                        match node.settle_floor(&h).await {
                            Ok(true) => return,
                            Ok(false) => {}
                            Err(e) => tracing::warn!("{}: cannot note where the wallet starts: {}", h.params.coin, e.message),
                        }
                        drop(node);
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                });
            }
        }
    }

    /// True when there is nothing (more) to do.
    async fn settle_floor(&self, h: &SyncHandle) -> Result<bool, DexError> {
        let coin = h.params.coin;
        let (None, Some(since)) = (self.number::<4>(FLOOR, coin)?, self.number(SINCE, coin)?.map(u64::from_le_bytes)) else { return Ok(true) };
        // locked: the next unlock starts this again
        let Some(wallet) = self.wallet.lock().await.wallet.clone() else { return Ok(true) };
        if h.status().state != "synced" {
            return Ok(false);
        }
        let guess = h.params.height_before_date(h.verified_tip().0, unix_now(), since);
        let from = surely_before(guess, h.base_height(), since, |height| h.header_at(height).map(|b| b.time.into()));
        if from < h.base_height() {
            self.store.set_meta(&format!("{SCAN_WANT}{}", coin.ticker()), &from.to_le_bytes())?;
            h.restart_from(Some(from));
            return Ok(false);
        }
        self.store.set_meta(&format!("{FLOOR}{}", coin.ticker()), &from.to_le_bytes())?;
        let scripts: Vec<_> = self.wallet_scripts(&wallet, h).into_iter().map(|(s, _, _)| s).collect();
        h.watch(&scripts, from, true);
        tracing::info!("{coin}: reading the wallet from block {}", dex_types::thousands(from.into()));
        Ok(true)
    }

    /// Adds signed payments that may have been sent but are not known to be in a block. Their coins are held back and they
    /// are sent again, like dexd's own. Giving the same ones again changes nothing.
    pub async fn adopt_payments(&self, coin: CoinId, txs: Vec<dex_chain::Tx>) -> Result<(), DexError> {
        let _one_at_a_time = self.send_lock.lock().await;
        let params = dex_chain::params(coin, self.settings.network).ok_or_else(|| DexError::new(ErrorCode::CoinNotSupported, "unsupported coin"))?;
        let mut pending = self.pending_txs(coin)?;
        let before = pending.len();
        for tx in txs {
            if !pending.iter().any(|t| t.txid(params) == tx.txid(params)) {
                pending.push(tx);
            }
        }
        if pending.len() > before {
            self.save_pending(coin, pending)?;
        }
        Ok(())
    }

    /// One coin's light client, for what only a front end in the same program needs.
    pub fn chain(&self, coin: CoinId) -> Option<SyncHandle> {
        self.handle(coin).ok().cloned()
    }
}

/// The guess assumes that blocks came as often as they should. Where they came faster it could be too late, and coins would
/// be missed for good, so the block's own time is looked at, and earlier blocks are tried until one is surely from before
/// `since` (block times may be off by two hours). Below `base`, where no headers are held, the answer asks for older ones.
fn surely_before(guess: u32, base: u32, since: u64, time_of: impl Fn(u32) -> Option<u64>) -> u32 {
    let (mut from, mut step) = (guess, 100);
    while from > 0 && from >= base {
        if time_of(from).is_some_and(|t| t + 2 * 3600 <= since) {
            break;
        }
        // the block at `base` itself is tried before asking for older headers
        from = if from == base { base.saturating_sub(1) } else { from.saturating_sub(step).max(base) };
        step = step.saturating_mul(2);
    }
    from
}

#[cfg(test)]
mod tests {
    use super::surely_before;

    #[test]
    fn a_chain_that_ran_fast_is_still_read_from_before_the_date() {
        // a block every 30 seconds
        let time = |h: u32| Some(u64::from(h) * 30);
        let since = 50_000 * 30;
        assert_eq!(surely_before(40_000, 0, since, time), 40_000, "early enough: kept");
        let from = surely_before(60_000, 0, since, time);
        assert!(from < 50_000 && from > 20_000, "{from}");
        // no headers that old: one below the first held is asked for, so an older checkpoint is used
        assert_eq!(surely_before(60_000, 55_000, since, time), 54_999);
        assert_eq!(surely_before(500, 1_000, since, time), 500);
        // nothing known about the times, or a date before the chain: everything is read
        assert_eq!(surely_before(60_000, 0, since, |_| None), 0);
        assert_eq!(surely_before(60_000, 0, 0, time), 0);
    }
}
