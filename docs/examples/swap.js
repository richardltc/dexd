// Check status -> quote -> start -> follow with live WebSocket notifications. Node 22+ (global fetch and WebSocket).
//
//   node swap.js "1.5 LTC" "RDD"
//
// DEXD_DATADIR / DEXD_NETWORK / DEXD_RPC change where dexd is looked for.
import { readFileSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

const network = process.env.DEXD_NETWORK ?? "mainnet";
const datadir = process.env.DEXD_DATADIR ?? join(homedir(), ".dexd");
const host = process.env.DEXD_RPC ?? "127.0.0.1:7650";
const token = readFileSync(join(datadir, network, "rpc.cookie"), "utf8").trim();

async function rpc(method, params = {}) {
  const res = await fetch(`http://${host}`, {
    method: "POST",
    headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
  });
  if (!res.ok) throw new Error(`dexd refused the request: ${(await res.text()).trim()}`);
  const reply = await res.json();
  if (reply.error) throw new Error(`error ${reply.error.code}: ${reply.error.message}\n  hint: ${reply.error.data?.hint ?? ""}`);
  return reply.result;
}

const [give, get] = process.argv.slice(2);
if (!give || !get) throw new Error('usage: node swap.js "1.5 LTC" "RDD"');

const wallet = await rpc("wallet.status");
console.log("wallet:", wallet.next_step);
if (!(wallet.exists && wallet.unlocked && wallet.backup_confirmed)) throw new Error("Set up and unlock the wallet first.");

const quote = await rpc("swap.quote", { give, get });
console.log(`You give ${quote.give} and get ${quote.get} (price ${quote.price})`);
quote.warnings.forEach((w) => console.log("warning:", w));

// Listen BEFORE starting, so no step is missed. A browser page served by dexd would use
// new WebSocket(url, ["dex.token." + token]) instead of the header (browsers cannot set headers).
const ws = new WebSocket(`ws://${host}`, { headers: { Authorization: `Bearer ${token}` } });
await new Promise((ok, fail) => { ws.onopen = ok; ws.onerror = () => fail(new Error("cannot open the WebSocket")); });
ws.send(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "swaps.subscribe", params: {} }));

const started = await rpc("swap.start", { quote_id: quote.quote_id });
started.warnings.forEach((w) => console.log("warning:", w));
const open = new Set(started.swaps.map((s) => s.swap_id));

await new Promise((done) => {
  ws.onmessage = (m) => {
    const msg = JSON.parse(m.data);
    const n = msg.params?.result; // subscription notifications: {method: "swaps.notification", params: {subscription, result}}
    if (!n || !open.has(n.swap_id ?? "")) return;
    if (n.kind === "warning") console.log("!!", n.message);
    if (n.kind === "event") console.log(`[${n.swap_id.slice(0, 8)}] ${n.info.status} (${n.info.progress_percent}%)`);
    if (n.info?.finished) open.delete(n.swap_id);
    if (open.size === 0) done();
  };
});
ws.close();
console.log("Finished.");
