# Running the master node (a seed)

The master node is an ordinary dexd on a machine with a fixed public IP address. It is only a way in: new peers dial it first, it tells them about other peers, and it can relay for peers that cannot be reached directly. dexd never depends on it once a peer has met others (the address book `peers.txt`, peer exchange, the DHT and mDNS take over), and it holds no funds, orders or state that others need.

## Set it up
1. Open TCP port 7651 (or your choice) to the machine.
2. `dexd.toml`:
   ```toml
   [p2p]
   listen = ["/ip4/0.0.0.0/tcp/7651"]
   external = ["/ip4/<PUBLIC IP>/tcp/7651"]   # lets it act as a relay for peers behind NAT
   upnp = false
   mdns = false
   target_peers = 32
   default_seeds = false
   ```
   It needs no wallet and no coin daemons; it can run with `[coins] enabled = []`.
3. Keep `<datadir>/p2p.key` safe and backed up: it is the master node's identity. If it is lost, the peer id changes and any address pinned with `/p2p/<peer id>` stops working.
4. Read its full address with `dex-cli net.info` (the entry ending in `/p2p/<peer id>`).

## Hand the address to users
- Everyone: add `bootstrap = ["<PUBLIC IP>:7651"]` to the `[p2p]` section of `dexd.toml`. A plain `ip:port` is enough; dexd learns the peer id when it connects.
- Built in: put the address in `default_seeds()` in `crates/dex-net/src/node.rs` (for mainnet and testnet), so every release carries it. Use the full form `/ip4/<PUBLIC IP>/tcp/7651/p2p/<peer id>` there: a pinned peer id means dexd checks who answers, so a different machine on that address cannot pose as the master node.

## Limits to know
- Inbound connections are capped at 128 (3 per peer, 32 pending). That is plenty to start; a busy master node would need the cap made configurable.
- A seed introduces peers: a hostile seed could introduce only hostile peers. dexd limits the harm by keeping several sources (the address book, mDNS, peer exchange, the DHT) and by never letting any peer touch funds: swaps are checked against the chains, not against peers.
