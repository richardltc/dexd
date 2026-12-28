//! Maps RPC methods onto `dex-node` and converts its errors to JSON-RPC errors.

use std::sync::{Arc, OnceLock};

use dex_node::Node;

use crate::devices::{Caller, Devices, PairError, Role};
use dex_types::DexError;
use jsonrpsee::core::{RpcResult, async_trait};
use jsonrpsee::types::ErrorObjectOwned;

use crate::api::{IdBackup, PeopleRpcServer, PeopleView, Person, UpdateRpcServer, UpdateStatus, PricesRpcServer, PricesView, TradesRpcServer, TradesView, DeviceInfo, DevicesRpcServer, PairOffer, PairRpcServer, PendingPair, EventsRpcServer, BookPair, BookRpcServer, BookView, OrderInfo, OrdersRpcServer, ProposalInfo, NetInfoDto, NetRpcServer, OutMessage, ReceiveResult, Quote, StartResult, SwapEvents, SwapInfo, SwapRpcServer, SwapsRpcServer, BackupChallenge, CoinBalance, CoinStatus, NewAddress, SendResult, WalletTx, CoinsRpcServer, CreatedWallet, NodeInfo, NodeRpcServer, WalletRpcServer, WalletStatus, WatchRpcServer, WatchStatus};

/// What the RPC methods run against: the node plus the list of method names (for `node.methods`).
pub struct RpcApi {
    pub(crate) node: Arc<Node>,
    pub(crate) devices: Arc<Devices>,
    methods: OnceLock<Vec<String>>,
}

impl RpcApi {
    pub(crate) fn new(node: Arc<Node>, devices: Arc<Devices>) -> Arc<Self> {
        Arc::new(Self { node, devices, methods: OnceLock::new() })
    }

    /// Resolves when the paired device behind `ext` is removed. Never for a program on this computer.
    fn until_revoked(&self, ext: &jsonrpsee::Extensions) -> impl std::future::Future<Output = ()> + Send + 'static {
        let device = match ext.get::<Caller>() {
            Some(Caller::Device { id, .. }) => Some((id.clone(), self.devices.clone())),
            _ => None,
        };
        async move {
            match device {
                None => std::future::pending::<()>().await,
                Some((id, devices)) => {
                    while devices.is_active(&id) {
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
            }
        }
    }

    pub(crate) fn set_method_names(&self, names: Vec<String>) {
        let _ = self.methods.set(names);
    }

    pub(crate) fn method_names(&self) -> Vec<String> {
        self.methods.get().cloned().unwrap_or_default()
    }
}

/// Converts a dexd error to a JSON-RPC error: stable code, message, and `data.hint`.
fn rpc_err(e: DexError) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(e.code.code(), e.message.clone(), Some(serde_json::json!({ "hint": e.hint() })))
}

#[async_trait]
impl WalletRpcServer for Arc<RpcApi> {
    async fn status(&self) -> RpcResult<WalletStatus> {
        self.node.wallet_status().await.map_err(rpc_err)
    }

    async fn create(&self, password: String, word_count: Option<usize>) -> RpcResult<CreatedWallet> {
        self.node.wallet_create(password, word_count).await.map_err(rpc_err)
    }

    async fn rescan(&self, coin: Option<String>, since: Option<String>) -> RpcResult<String> {
        let coin = coin.map(|c| parse_coin(&c)).transpose()?;
        self.node.wallet_rescan_since(coin, since).await.map_err(rpc_err)
    }

    async fn restore(&self, password: String, words: String, since: Option<String>) -> RpcResult<WalletStatus> {
        self.node.wallet_restore_since(password, words, since).await.map_err(rpc_err)
    }

    async fn unlock(&self, password: String, timeout_secs: Option<u64>) -> RpcResult<WalletStatus> {
        self.node.wallet_unlock(password, timeout_secs).await.map_err(rpc_err)
    }

    async fn lock(&self) -> RpcResult<WalletStatus> {
        self.node.wallet_lock().await.map_err(rpc_err)
    }

    async fn auto_unlock_on(&self, password: String) -> RpcResult<String> {
        self.node.auto_unlock_on(password).await.map_err(rpc_err)
    }

    async fn auto_unlock_off(&self) -> RpcResult<String> {
        self.node.auto_unlock_off().await.map_err(rpc_err)
    }

    async fn backup_challenge(&self) -> RpcResult<BackupChallenge> {
        self.node.backup_challenge().await.map_err(rpc_err)
    }

    async fn confirm_backup(&self, words: Vec<String>) -> RpcResult<WalletStatus> {
        self.node.confirm_backup(words).await.map_err(rpc_err)
    }

    async fn new_address(&self, coin: String) -> RpcResult<NewAddress> {
        let mut a = self.node.wallet_new_address(parse_coin(&coin)?).await.map_err(rpc_err)?;
        // The plain address, with medium error correction: any wallet app reads it, and a scuffed screen still scans.
        a.qr = qr_rows(&a.address, qrcode::EcLevel::M);
        Ok(a)
    }

    async fn send(&self, ext: &jsonrpsee::Extensions, coin: String, address: String, amount: String, fee_per_kb: Option<String>, dry_run: Option<bool>, password: Option<String>) -> RpcResult<SendResult> {
        // A paired device proves it knows the wallet password for every real send, even when the wallet is unlocked
        // already: a lost phone must not be able to empty a wallet that is open on the desktop.
        if !dry_run.unwrap_or(false) && matches!(ext.get::<Caller>(), Some(Caller::Device { .. })) {
            let Some(password) = password else {
                return Err(rpc_err(DexError::new(dex_types::ErrorCode::WrongPassword, "a paired device must give the wallet password (password) to send")));
            };
            self.node.wallet_verify_password(password).await.map_err(rpc_err)?;
        }
        self.node.wallet_send(parse_coin(&coin)?, address, amount, fee_per_kb, dry_run.unwrap_or(false)).await.map_err(rpc_err)
    }

    async fn transactions(&self, coin: String, limit: Option<usize>, before: Option<u32>) -> RpcResult<Vec<WalletTx>> {
        self.node.wallet_transactions(parse_coin(&coin)?, limit, before).map_err(rpc_err)
    }

    async fn balance(&self, coin: Option<String>) -> RpcResult<Vec<CoinBalance>> {
        let coin = coin.map(|c| parse_coin(&c)).transpose()?;
        self.node.wallet_balance(coin).map_err(rpc_err)
    }
}

#[async_trait]
impl NodeRpcServer for Arc<RpcApi> {
    async fn info(&self) -> RpcResult<NodeInfo> {
        Ok(self.node.info())
    }

    async fn stop(&self) -> RpcResult<String> {
        self.node.stop();
        Ok("dexd is shutting down.".into())
    }

    async fn restart(&self) -> RpcResult<String> {
        self.node.restart_now().map_err(rpc_err)?;
        Ok("dexd is restarting. If your wallet is unlocked now, it stays unlocked.".into())
    }

    async fn start_at_login(&self, on: bool) -> RpcResult<String> {
        self.node.start_at_login(on).map_err(rpc_err)
    }
}

#[async_trait]
impl CoinsRpcServer for Arc<RpcApi> {
    async fn list(&self) -> RpcResult<Vec<CoinStatus>> {
        Ok(self.node.coins_list())
    }
}

#[async_trait]
impl SwapsRpcServer for Arc<RpcApi> {
    async fn propose(&self, coin_a: String, coin_b: String, amount_a: String, amount_b: String, peer: Option<String>) -> RpcResult<SwapInfo> {
        self.node.swaps_propose(parse_coin(&coin_a)?, parse_coin(&coin_b)?, amount_a, amount_b, peer).await.map_err(rpc_err)
    }

    async fn receive(&self, message: String) -> RpcResult<ReceiveResult> {
        self.node.swaps_receive(message).await.map_err(rpc_err)
    }

    async fn proposals(&self) -> RpcResult<Vec<ProposalInfo>> {
        Ok(self.node.swaps_proposals())
    }

    async fn accept(&self, swap_id: String) -> RpcResult<SwapInfo> {
        self.node.swaps_accept(swap_id).await.map_err(rpc_err)
    }

    async fn reject(&self, swap_id: String) -> RpcResult<String> {
        self.node.swaps_reject(swap_id).await.map_err(rpc_err)?;
        Ok("The proposal was declined.".into())
    }

    async fn list(&self) -> RpcResult<Vec<SwapInfo>> {
        self.node.swaps_list().map_err(rpc_err)
    }

    async fn get(&self, swap_id: String) -> RpcResult<SwapInfo> {
        self.node.swaps_get(swap_id).map_err(rpc_err)
    }

    async fn abort(&self, swap_id: String) -> RpcResult<SwapInfo> {
        self.node.swaps_abort(swap_id).await.map_err(rpc_err)
    }

    async fn refund_now(&self, swap_id: String) -> RpcResult<SwapInfo> {
        self.node.swaps_refund_now(swap_id).await.map_err(rpc_err)
    }

    async fn subscribe(&self, pending: jsonrpsee::PendingSubscriptionSink, ext: &jsonrpsee::Extensions, swap_id: Option<String>) -> jsonrpsee::core::SubscriptionResult {
        use jsonrpsee::SubscriptionMessage;
        use tokio::sync::broadcast::error::RecvError;
        // an id that cannot be one of ours is refused at once, not by silence
        let wanted = match swap_id {
            Some(id) if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) => {
                pending.reject(ErrorObjectOwned::owned(1000, "swap_id must be 64 hex characters", None::<()>)).await;
                return Ok(());
            }
            other => other.map(|s| s.to_ascii_lowercase()),
        };
        let mut rx = self.node.swap_pushes();
        let sink = pending.accept().await?;
        let revoked = self.until_revoked(ext);
        tokio::pin!(revoked);
        loop {
            tokio::select! {
                _ = sink.closed() => break,
                _ = &mut revoked => break,
                got = rx.recv() => match got {
                    Ok(push) => {
                        if wanted.as_ref().is_some_and(|w| *w != push.swap_id) {
                            continue;
                        }
                        if sink.send(SubscriptionMessage::from(serde_json::value::to_raw_value(&push)?)).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        let note = serde_json::json!({"kind": "missed", "message": format!("{n} notifications were missed because this connection was too slow; read swaps.events to catch up")});
                        if sink.send(SubscriptionMessage::from(serde_json::value::to_raw_value(&note)?)).await.is_err() {
                            break;
                        }
                    }
                    Err(RecvError::Closed) => break,
                },
            }
        }
        Ok(())
    }

    async fn export(&self, swap_id: String) -> RpcResult<serde_json::Value> {
        self.node.swaps_export(swap_id).map_err(rpc_err)
    }

    async fn events(&self, swap_id: String, after: Option<u64>) -> RpcResult<SwapEvents> {
        self.node.swaps_events(swap_id, after).map_err(rpc_err)
    }

    async fn take(&self, order_id: String, amount: String, lock_first: Option<bool>) -> RpcResult<SwapInfo> {
        self.node.swaps_take_as(order_id, amount, lock_first.unwrap_or(false)).await.map_err(rpc_err)
    }

    async fn outbox(&self) -> RpcResult<Vec<OutMessage>> {
        Ok(self.node.swaps_outbox())
    }
}

#[async_trait]
impl NetRpcServer for Arc<RpcApi> {
    async fn info(&self) -> RpcResult<NetInfoDto> {
        self.node.net_info().await.map_err(rpc_err)
    }

    async fn connect(&self, address: String) -> RpcResult<String> {
        self.node.net_connect(address).await.map_err(rpc_err)
    }

    async fn ban(&self, peer_id: String, seconds: Option<u64>) -> RpcResult<String> {
        self.node.net_ban(peer_id, seconds).await.map_err(rpc_err)
    }

    async fn unban(&self, peer_id: String) -> RpcResult<String> {
        self.node.net_unban(peer_id).await.map_err(rpc_err)
    }
}

#[async_trait]
impl PeopleRpcServer for Arc<RpcApi> {
    async fn list(&self) -> RpcResult<PeopleView> {
        self.node.people_list().map_err(rpc_err)
    }

    async fn save(&self, code: String, name: String) -> RpcResult<Person> {
        self.node.people_save(&code, &name).map_err(rpc_err)
    }

    async fn remove(&self, code: String) -> RpcResult<bool> {
        self.node.people_remove(&code).map_err(rpc_err)
    }

    async fn only_saved(&self, enabled: bool) -> RpcResult<PeopleView> {
        self.node.people_only_saved(enabled).map_err(rpc_err)
    }

    async fn id_backup(&self, password: String) -> RpcResult<IdBackup> {
        self.node.id_backup(password).await.map_err(rpc_err)
    }

    async fn id_restore(&self, backup: String, password: String) -> RpcResult<String> {
        let code = self.node.id_restore(backup, password).await.map_err(rpc_err)?;
        self.node.restart_now().map_err(rpc_err)?;
        Ok(code)
    }
}

#[async_trait]
impl WatchRpcServer for Arc<RpcApi> {
    async fn status(&self) -> RpcResult<WatchStatus> {
        Ok(self.node.watch_status())
    }
}

fn parse_coin(s: &str) -> Result<dex_types::CoinId, ErrorObjectOwned> {
    s.parse().map_err(|_| rpc_err(DexError::new(dex_types::ErrorCode::CoinNotSupported, format!("unknown coin '{s}'"))))
}

#[async_trait]
impl OrdersRpcServer for Arc<RpcApi> {
    async fn create(&self, pair: String, side: String, amount: String, price: String, min_amount: Option<String>, expires_in: Option<u64>) -> RpcResult<OrderInfo> {
        self.node.orders_create(pair, side, amount, price, min_amount, expires_in).await.map_err(rpc_err)
    }

    async fn cancel(&self, order_id: String) -> RpcResult<String> {
        self.node.orders_cancel(order_id).await.map_err(rpc_err)
    }

    async fn list(&self) -> RpcResult<Vec<OrderInfo>> {
        Ok(self.node.orders_list())
    }
}

#[async_trait]
impl BookRpcServer for Arc<RpcApi> {
    async fn subscribe(&self, pending: jsonrpsee::PendingSubscriptionSink, ext: &jsonrpsee::Extensions, pair: Option<String>) -> jsonrpsee::core::SubscriptionResult {
        use jsonrpsee::SubscriptionMessage;
        use tokio::sync::broadcast::error::RecvError;
        let wanted = pair.map(|p| p.trim().to_string());
        let mut rx = self.node.book_pushes();
        let sink = pending.accept().await?;
        let revoked = self.until_revoked(ext);
        tokio::pin!(revoked);
        loop {
            tokio::select! {
                _ = sink.closed() => break,
                _ = &mut revoked => break,
                got = rx.recv() => {
                    let message = match got {
                        Ok(push) => {
                            if wanted.is_some() && push.kind == "book" && push.pair != wanted {
                                continue;
                            }
                            serde_json::value::to_raw_value(&push)?
                        }
                        Err(RecvError::Lagged(n)) => serde_json::value::to_raw_value(&serde_json::json!({"kind": "missed", "message": format!("{n} notifications were missed because this connection was too slow; call book.get and orders.list")}))?,
                        Err(RecvError::Closed) => break,
                    };
                    if sink.send(SubscriptionMessage::from(message)).await.is_err() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    async fn pairs(&self) -> RpcResult<Vec<BookPair>> {
        Ok(self.node.book_pairs())
    }

    async fn get(&self, pair: String, depth: Option<usize>) -> RpcResult<BookView> {
        self.node.book_get(pair, depth).map_err(rpc_err)
    }

    async fn watch(&self, pair: String) -> RpcResult<String> {
        self.node.book_watch(pair).await.map_err(rpc_err)
    }

    async fn unwatch(&self, pair: String) -> RpcResult<String> {
        self.node.book_unwatch(pair).await.map_err(rpc_err)
    }
}

#[async_trait]
impl SwapRpcServer for Arc<RpcApi> {
    async fn quote(&self, give: String, get: String, order_id: Option<String>) -> RpcResult<Quote> {
        self.node.swap_quote_as(give, get, order_id, false).await.map_err(rpc_err)
    }

    async fn start(&self, quote_id: String) -> RpcResult<StartResult> {
        self.node.swap_start(quote_id).await.map_err(rpc_err)
    }

    async fn status(&self, swap_id: String) -> RpcResult<SwapInfo> {
        self.node.swaps_get(swap_id).map_err(rpc_err)
    }
}

#[async_trait]
impl EventsRpcServer for Arc<RpcApi> {
    async fn subscribe(&self, pending: jsonrpsee::PendingSubscriptionSink, ext: &jsonrpsee::Extensions) -> jsonrpsee::core::SubscriptionResult {
        use jsonrpsee::SubscriptionMessage;
        let sink = pending.accept().await?;
        let revoked = self.until_revoked(ext);
        tokio::pin!(revoked);
        let mut tracker = dex_node::ChangeTracker::default();
        let mut tick = tokio::time::interval(std::time::Duration::from_millis(500));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = sink.closed() => break,
                _ = &mut revoked => break,
                _ = tick.tick() => {
                    if let Some(notice) = tracker.update(self.node.change_marks().await)
                        && sink.send(SubscriptionMessage::from(serde_json::value::to_raw_value(&notice)?)).await.is_err()
                    {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

fn pair_err(e: PairError) -> ErrorObjectOwned {
    let code = match e {
        PairError::Invalid(_) => dex_types::ErrorCode::InvalidParams,
        _ => dex_types::ErrorCode::PairingFailed,
    };
    rpc_err(DexError::new(code, e.to_string()))
}

/// A QR code as rows of "1" (dark) and "0" (light), or None if the text is too long for one.
fn qr_rows(text: &str, level: qrcode::EcLevel) -> Option<Vec<String>> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), level).ok()?;
    let w = code.width();
    Some(code.to_colors().chunks(w).map(|row| row.iter().map(|c| if *c == qrcode::Color::Dark { '1' } else { '0' }).collect()).collect())
}

#[async_trait]
impl PairRpcServer for Arc<RpcApi> {
    async fn start(&self, role: Option<String>) -> RpcResult<PairOffer> {
        let role = match role {
            None => Role::View,
            Some(r) => Role::parse(&r).ok_or_else(|| pair_err(PairError::Invalid("role must be view or full".into())))?,
        };
        let mut offer = self.devices.start(role).map_err(pair_err)?;
        offer.qr = offer.url.as_deref().and_then(|u| qr_rows(u, qrcode::EcLevel::L));
        Ok(offer)
    }

    async fn pending(&self) -> RpcResult<Vec<PendingPair>> {
        Ok(self.devices.pending())
    }

    async fn approve(&self, id: String) -> RpcResult<DeviceInfo> {
        self.devices.approve(id.trim()).map_err(pair_err)
    }

    async fn reject(&self, id: String) -> RpcResult<bool> {
        Ok(self.devices.reject(id.trim()).is_ok())
    }
}

#[async_trait]
impl DevicesRpcServer for Arc<RpcApi> {
    async fn list(&self) -> RpcResult<Vec<DeviceInfo>> {
        Ok(self.devices.list())
    }

    async fn revoke(&self, id: String) -> RpcResult<bool> {
        self.devices.revoke(id.trim()).map_err(rpc_err)
    }
}

#[async_trait]
impl TradesRpcServer for Arc<RpcApi> {
    async fn recent(&self, limit: Option<usize>) -> RpcResult<TradesView> {
        Ok(self.node.trades_recent(limit))
    }

    async fn announce(&self, enabled: bool) -> RpcResult<TradesView> {
        self.node.trades_set_announce(enabled).map_err(rpc_err)
    }
}

#[async_trait]
impl UpdateRpcServer for Arc<RpcApi> {
    async fn status(&self) -> RpcResult<UpdateStatus> {
        Ok(self.node.update_status())
    }

    async fn check(&self) -> RpcResult<UpdateStatus> {
        self.node.update_check().await.map_err(rpc_err)
    }

    async fn install(&self) -> RpcResult<UpdateStatus> {
        self.node.update_install().await.map_err(rpc_err)
    }

    async fn restart(&self) -> RpcResult<String> {
        self.node.update_restart().map_err(rpc_err)
    }
}

#[async_trait]
impl PricesRpcServer for Arc<RpcApi> {
    async fn get(&self) -> RpcResult<PricesView> {
        Ok(self.node.prices_get())
    }

    async fn enable(&self, enabled: bool) -> RpcResult<PricesView> {
        self.node.prices_enable(enabled).map_err(rpc_err)
    }
}

#[cfg(test)]
mod qr_tests {
    use super::qr_rows;

    #[test]
    fn an_address_makes_a_square_code() {
        let rows = qr_rows("ltc1qw508d6qejxtdg4y5r3zarvary0c5xw7kgmn4n9", qrcode::EcLevel::M).unwrap();
        assert!(rows.len() >= 21);
        assert!(rows.iter().all(|r| r.len() == rows.len() && r.chars().all(|c| c == '0' || c == '1')));
    }
}
