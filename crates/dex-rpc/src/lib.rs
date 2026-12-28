//! dexd's JSON-RPC 2.0 interface.
//!
//! Method names are `namespace.method` (e.g. `wallet.create`). Parameters may be given by
//! position or by name. Every error carries a stable numeric `code`, a plain-English
//! `message`, and `data.hint`, a suggested fix. See `docs/rpc.md`.

pub mod api;
pub mod auth;
pub mod client;
pub mod devices;
pub mod guard;
pub mod pair;
pub mod remote;
pub mod tls;
mod node;
pub mod ui;

use std::net::SocketAddr;
use std::sync::Arc;

use jsonrpsee::RpcModule;
use jsonrpsee::server::{Server, ServerHandle};

pub use dex_node::{LoginStart, Node, NodeSettings, PAIRS, WatchSettings};

use api::{PeopleRpcServer, UpdateRpcServer, PricesRpcServer, TradesRpcServer, DevicesRpcServer, PairRpcServer, EventsRpcServer, BookRpcServer, OrdersRpcServer, NetRpcServer, SwapsRpcServer, SwapRpcServer, CoinsRpcServer, NodeRpcServer, WalletRpcServer, WatchRpcServer};

/// Starts the RPC server on `addr`. Every request must carry `Authorization: Bearer <token>`: the master token, or the
/// token of a paired device (which may call only what its role allows).
pub async fn serve(node: Arc<Node>, addr: SocketAddr, token: String) -> std::io::Result<(ServerHandle, SocketAddr)> {
    let devices = devices::Devices::open(node.store().clone());
    serve_with(node, addr, Some(token), devices).await
}

/// Like `serve`, with the paired devices given, and with no master token when `token` is `None` (a listener that other
/// computers can reach must never accept it).
pub async fn serve_with(node: Arc<Node>, addr: SocketAddr, token: Option<String>, devices: Arc<devices::Devices>) -> std::io::Result<(ServerHandle, SocketAddr)> {
    // the pairing request and the UI files come first, without a token; everything else needs one
    let middleware = tower::ServiceBuilder::new().layer(pair::PairLayer::new(devices.clone())).layer(ui::UiLayer::default()).layer(auth::AuthLayer::new(token, devices.clone()));
    let server = Server::builder().set_http_middleware(middleware).set_rpc_middleware(guard::GuardLayer::builder(devices.clone())).build(addr).await?;
    let local = server.local_addr()?;
    let (module, _api) = build_module(node, devices)?;
    Ok((server.start(module), local))
}

/// Every method, wired to the node.
pub(crate) fn build_module(node: Arc<Node>, devices: Arc<devices::Devices>) -> std::io::Result<(RpcModule<Arc<node::RpcApi>>, Arc<node::RpcApi>)> {
    let api = node::RpcApi::new(node, devices);
    let mut module = RpcModule::new(api.clone());
    module.merge(WalletRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(NodeRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(CoinsRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(SwapsRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(SwapRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(EventsRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(NetRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(PeopleRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(WatchRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(TradesRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(PricesRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(UpdateRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(OrdersRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(BookRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(PairRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module.merge(DevicesRpcServer::into_rpc(api.clone())).map_err(std::io::Error::other)?;
    module
        .register_method("node.methods", |_, api, _| api.method_names())
        .map_err(std::io::Error::other)?;
    let mut names: Vec<String> = module.method_names().map(str::to_owned).collect();
    names.sort();
    api.set_method_names(names);
    Ok((module, api))
}
