//! docs/rpc.json (OpenRPC) describes exactly the methods the server serves. Regenerate it with
//! `python3 tools/gen_openrpc.py` after changing crates/dex-rpc/src/api.rs.

use std::collections::BTreeSet;
use std::sync::Arc;

use dex_node::{Node, NodeSettings};
use dex_store::Store;
use dex_wallet::{KdfParams, Keystore};
use serde_json::{Value, json};

const DOC: &str = include_str!("../../../docs/rpc.json");

#[tokio::test(flavor = "multi_thread")]
async fn the_openrpc_document_lists_exactly_the_served_methods() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(&dir.path().join("dexd.redb")).unwrap());
    let keystore = Keystore::new(dir.path().join("wallet.dexw"), KdfParams::insecure_for_tests());
    let node = Node::new(NodeSettings { data_dir: dir.path().into(), rpc_listen: "127.0.0.1:0".into(), network: dex_types::Network::Regtest }, keystore, store);
    let (_handle, addr) = dex_rpc::serve(node, "127.0.0.1:0".parse().unwrap(), "t".into()).await.unwrap();
    let served: Value = tokio::task::spawn_blocking(move || dex_rpc::client::call(addr, "t", "node.methods", json!({})).unwrap()).await.unwrap();
    let served: BTreeSet<String> = served.as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();

    let doc: Value = serde_json::from_str(DOC).expect("docs/rpc.json is valid JSON");
    assert_eq!(doc["openrpc"], "1.3.2");
    let documented: BTreeSet<String> = doc["methods"].as_array().unwrap().iter().map(|m| m["name"].as_str().unwrap().to_owned()).collect();
    let missing: Vec<_> = served.difference(&documented).collect();
    let extra: Vec<_> = documented.difference(&served).collect();
    assert!(missing.is_empty() && extra.is_empty(), "docs/rpc.json is out of date (run tools/gen_openrpc.py). Served but not documented: {missing:?}. Documented but not served: {extra:?}");

    // every reference points at a schema that exists, and every method has a summary and a result
    let schemas = doc["components"]["schemas"].as_object().unwrap();
    let text = DOC.to_string();
    for part in text.split("#/components/schemas/").skip(1) {
        let name: String = part.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        assert!(schemas.contains_key(&name), "dangling schema reference {name}");
    }
    for m in doc["methods"].as_array().unwrap() {
        assert!(!m["summary"].as_str().unwrap_or_default().is_empty() && m.get("result").is_some(), "{m}");
    }
    // the error codes in the document are the ones the code defines
    let codes: BTreeSet<i64> = doc["components"]["errors"].as_object().unwrap().values().map(|e| e["code"].as_i64().unwrap()).collect();
    for c in [1000, 1003, 1202, 1300, 1304, 1305, 1500] {
        assert!(codes.contains(&c), "error code {c} missing from the document");
    }
}
