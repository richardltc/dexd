// dexd's web interface. Plain JavaScript, no build step, no external resources.
//
// Rules this file keeps (the page is served with a strict Content-Security-Policy):
//  - no inline scripts or styles, no innerHTML: every element is built with createElement and textContent, because
//    some text (a swap's reason, order summaries) comes from other peers;
//  - the master RPC token (dex-cli ui, on the computer dexd runs on) lives only in sessionStorage; it arrives in the URL
//    fragment, which is removed at once. A paired phone's own token, which the owner can revoke, lives in localStorage;
//  - passwords and recovery words are never stored, and the fields are cleared as soon as they are used.

const DECIMALS = { BTC: 8, LTC: 8, RDD: 8, DIVI: 8, PEC: 6 };
const app = document.getElementById("app");
const live = document.getElementById("live");

// ---------------------------------------------------------------- the token

let token = null;
/** True when the token is a paired device's own (a phone), not the master token of the computer dexd runs on. */
let isDevice = false;
/** A pairing code from the link that was scanned, waiting for the person to confirm the name. */
let pairCode = null;
const WS = location.protocol === "https:" ? "wss" : "ws";
/** Picks the token or a pairing code out of the URL fragment (and removes it from the address bar), or from storage. */
function readToken() {
  const m = location.hash.match(/token=([0-9a-fA-F]+)/);
  const p = location.hash.match(/pair=([0-9a-fA-F]{32})/);
  if (m) sessionStorage.setItem("dexd.token", m[1]);
  if (p) pairCode = p[1];
  if (m || p) history.replaceState(null, "", location.pathname + location.search);
  token = sessionStorage.getItem("dexd.token");
  isDevice = false;
  if (!token) {
    token = localStorage.getItem("dexd.device");
    isDevice = !!token;
  }
}

// ---------------------------------------------------------------- small helpers

// A small round badge per coin so coins are easy to tell apart at a glance: the coin's logo where dexd has the file
// (ui/coins/), otherwise a simple mark drawn here (colour and first letter). The ticker is always written next to it, so
// the picture is never the only clue.
const COIN_MARK = { BTC: ["#f7931a", "#2a1700", "B"], LTC: ["#345d9d", "#ffffff", "L"], RDD: ["#d6202c", "#ffffff", "R"], DIVI: ["#6d3fc9", "#ffffff", "D"], PEC: ["#14877a", "#ffffff", "P"] };

// Coins with a real logo file served by dexd (ui/coins/); the others get the drawn badge.
const COIN_LOGO = { BTC: "svg", LTC: "svg", RDD: "svg", DIVI: "png" };

function coinIcon(sym, size = 20) {
  if (COIN_LOGO[sym]) return h("img", { src: `/ui/coins/${sym.toLowerCase()}.${COIN_LOGO[sym]}`, width: size, height: size, alt: "", class: "coinicon" });
  const [fill, ink, letter] = COIN_MARK[sym] ?? ["#5a6270", "#ffffff", (sym || "?")[0]];
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  for (const [k, v] of Object.entries({ viewBox: "0 0 32 32", width: size, height: size, "aria-hidden": "true", focusable: "false", class: "coinicon" })) svg.setAttribute(k, v);
  const c = document.createElementNS(ns, "circle");
  for (const [k, v] of Object.entries({ cx: 16, cy: 16, r: 16, fill })) c.setAttribute(k, v);
  const t = document.createElementNS(ns, "text");
  for (const [k, v] of Object.entries({ x: 16, y: 16, "text-anchor": "middle", "dominant-baseline": "central", "font-size": 18, "font-weight": 700, "font-family": "system-ui, sans-serif", fill: ink })) t.setAttribute(k, v);
  t.textContent = letter;
  svg.append(c, t);
  return svg;
}

/** The badge and the ticker, together. */
function coinLabel(sym) {
  return h("span", { class: "coinlabel" }, coinIcon(sym), sym);
}

// replaceChildren would print "null" and "[object ...]" for empty slots and lists: accept both, like h() does.
const nativeReplace = Element.prototype.replaceChildren;
Element.prototype.replaceChildren = function (...kids) {
  nativeReplace.apply(this, kids.flat(Infinity).filter((k) => k != null && k !== false));
};

/** Builds an element: h("button", {class: "x", onclick: fn}, "text", child, ...). */
function h(tag, attrs = {}, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(attrs)) {
    if (v === false || v == null) continue;
    if (k === "class") el.className = v;
    else if (k.startsWith("on")) el.addEventListener(k.slice(2), v);
    else if (v === true) el.setAttribute(k, "");
    else el.setAttribute(k, v);
  }
  for (const kid of kids.flat(Infinity)) {
    if (kid == null || kid === false) continue;
    el.append(kid instanceof Node ? kid : document.createTextNode(String(kid)));
  }
  return el;
}

function say(text) {
  live.textContent = "";
  setTimeout(() => (live.textContent = text), 50);
}

class RpcError extends Error {
  constructor(code, message, hint) {
    super(message);
    this.code = code;
    this.hint = hint;
  }
}

async function rpc(method, params = {}) {
  let res;
  try {
    res = await fetch("/", {
      method: "POST",
      headers: { Authorization: `Bearer ${token}`, "Content-Type": "application/json" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
    });
  } catch {
    throw new RpcError(0, "Cannot reach dexd. Is it still running?", "Start it again, then reload this page.");
  }
  if (res.status === 401) {
    if (isDevice) throw new RpcError(401, "This device is no longer paired with dexd.", "On the computer run: dex-cli pair, then scan the new code with this device.");
    throw new RpcError(401, "dexd did not accept this page's access token.", "Open the page again with: dex-cli ui (dexd makes a new token every time it starts).");
  }
  const reply = await res.json();
  if (reply.error) throw new RpcError(reply.error.code, reply.error.message, reply.error.data?.hint);
  return reply.result;
}

function fmtUnits(units, coin) {
  const d = DECIMALS[coin] ?? 8;
  const s = BigInt(units).toString().padStart(d + 1, "0");
  const frac = s.slice(-d).replace(/0+$/, "");
  return frac ? `${s.slice(0, -d)}.${frac}` : s.slice(0, -d);
}

/** Display only: "1970000.5 RDD" becomes "1,970,000.5 RDD". Only the whole-number part of a number is grouped, and only from
 *  four digits up; the text is otherwise untouched. Never use it for a value that goes into an input or to dexd. */
function groupText(text) {
  return String(text).replace(/\d+/g, (d, at, whole) => (whole[at - 1] === "." || d.length < 4 ? d : d.replace(/\B(?=(\d{3})+$)/g, ",")));
}

// ---- approximate values (only when outside prices are switched on in Settings; display only, never used in a swap)

/** The prices as dexd sent them: dollars per whole coin times 10^18, as BigInt. Empty while the services are off. */
function readPrices(v) {
  const by = {};
  for (const p of v?.prices ?? []) by[p.coin] = { usd: BigInt(p.usd_e18), rough: p.rough };
  return { enabled: !!v?.enabled, asOf: v?.as_of ?? null, by };
}

/** "$4.20", "$1,250" or "less than $0.01" for dollars times 10^18. */
function fmtUsd(e18) {
  const cents = e18 / 10000000000000000n;
  if (cents <= 0n) return "less than $0.01";
  if (cents < 10000n) return `$${cents / 100n}.${String(cents % 100n).padStart(2, "0")}`;
  return `$${(cents / 100n).toLocaleString("en-US")}`;
}

/** What `units` of `coin` are roughly worth: {text, title}, or null when there is no price to say it with. */
function worth(units, coin) {
  const P = S.prices;
  const p = P?.by[coin];
  if (!p) return null;
  const d = BigInt(DECIMALS[coin] ?? 8);
  const usd = (BigInt(units) * p.usd) / 10n ** d;
  if (usd <= 0n) return null;
  const parts = [fmtUsd(usd)];
  let rough = p.rough;
  const btc = P.by.BTC;
  if (btc && coin !== "BTC") {
    const sats = (usd * 100000000n) / btc.usd;
    if (sats > 0n) parts.push(`${fmtScaled(sats)} BTC`);
    rough = rough || btc.rough;
  }
  const mins = P.asOf ? Math.max(0, Math.round((Date.now() / 1000 - P.asOf) / 60)) : null;
  const title = `An estimate from outside price services${mins == null ? "" : `, ${mins} min old`}${rough ? ". Only one service had a price for this coin, so it is rough" : ""}. Not used for any swap.`;
  return { text: `${parts[0].startsWith("less") ? "" : "about "}${parts.join(" · ")}${rough ? " (rough)" : ""}`, title };
}

/** A small grey line with the value, or nothing. */
function worthEl(units, coin) {
  const w = worth(units, coin);
  return w ? h("span", { class: "worth num", title: w.title }, w.text) : null;
}

function when(unix) {
  const d = new Date(unix * 1000);
  const secs = Math.round((unix * 1000 - Date.now()) / 1000);
  const abs = Math.abs(secs);
  const span = abs < 90 ? `${abs} seconds` : abs < 5400 ? `${Math.round(abs / 60)} minutes` : abs < 129600 ? `${Math.round(abs / 3600)} hours` : `${Math.round(abs / 86400)} days`;
  return `${d.toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" })} (${secs >= 0 ? "in " + span : span + " ago"})`;
}

/** The badge for a swap: users see three states, not the internal step names (the status sentence says the rest). */
/** One swap as a list entry that opens its progress page: the amounts, whether it is still going, and what it is waiting for. */
function swapItem(s) {
  return h("li", {},
    h("a", { class: "swapitem", href: `#/swap/${s.swap_id}` },
      h("span", { class: "swaphead" },
        h("span", { class: "swappair" }, h("span", { class: "amt" }, h("span", { class: "num" }, fmtUnits(s.amount_a_units, s.coin_a)), coinLabel(s.coin_a)), h("span", { class: "arrows", "aria-label": "for" }, "⇄"), h("span", { class: "amt" }, h("span", { class: "num" }, fmtUnits(s.amount_b_units, s.coin_b)), coinLabel(s.coin_b))),
        stateTag(s)),
      h("span", { class: "swapstatus" }, s.role === "maker" ? `${s.person?.name ?? "Someone"} took your offer. ` : `You took ${s.person?.name ? `an offer from ${s.person.name}` : "an offer"}. `, s.status),
    ));
}

/** Who an offer or a swap is with: the name you gave them, or the code of their dexd. Never a name they chose. */
function who(p) {
  if (!p) return null;
  const done = p.swaps_done ? ` · ${p.swaps_done} ${p.swaps_done === 1 ? "swap" : "swaps"} with you` : "";
  return h("span", { class: "who" }, p.name
    ? h("strong", { title: `You saved this person. Their code is ${p.code}` }, p.name, h("span", { class: "known", "aria-hidden": "true" }, " ✓"), h("span", { class: "sr-only" }, " (saved)"))
    : h("code", {}, p.code), done);
}

/** Asks for a name for the dexd with this code, and saves it. The person as saved, or null. */
function askName(code, name = "") {
  return new Promise((done) => {
    const error = h("div");
    const input = h("input", { id: "who-name", autocomplete: "off", maxlength: "40", required: true, value: name });
    const save = h("button", { type: "submit" }, "Save");
    const no = h("button", { type: "button", class: "secondary" }, "Cancel");
    const form = h("form", { autocomplete: "off" },
      h("h2", { id: "who-title" }, name ? `Rename ${name}` : "Save this person"),
      h("p", {}, "Their code is ", h("code", {}, code), ". ", name ? "" : "Save it only if they gave you this code themselves, so that you know it is really them."),
      h("label", { for: "who-name" }, "Name ", h("span", { class: "hint" }, "(only you see it)")), input, error,
      h("div", { class: "actions" }, save, no));
    const dlg = h("dialog", { class: "modal", "aria-labelledby": "who-title" }, form);
    let saved = null;
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      saved = await guarded(error, save, () => rpc("people.save", { code, name: input.value })) ?? null;
      if (saved) { say(`${saved.name} is saved.`); dlg.close(); }
    });
    no.addEventListener("click", () => dlg.close());
    dlg.addEventListener("click", (e) => { if (e.target === dlg) dlg.close(); });
    dlg.addEventListener("close", () => { dlg.remove(); done(saved); });
    document.body.append(dlg);
    dlg.showModal();
    input.select();
  });
}

/** Copies text, or selects it in `el` where the browser does not allow that. */
async function copyText(text, el, button) {
  try {
    await navigator.clipboard.writeText(text);
    say("Copied.");
    button.textContent = "Copied";
  } catch {
    const range = document.createRange();
    range.selectNodeContents(el);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
    button.textContent = "Press Ctrl+C";
  }
}

function stateTag(info) {
  if (!info.finished) return h("span", { class: "tag" }, "In progress");
  return info.state === "completed" ? h("span", { class: "tag ok" }, "Completed") : h("span", { class: "tag warn" }, "Ended without a trade");
}

/** The stages of a swap as circles: a green tick when done, a blue ring for the one in progress, grey for those to come. */
function stepList(steps) {
  return h("ol", { class: "steps", "aria-label": "Swap steps" }, steps.map((st, i) => h("li", { class: `step ${st.state}`, "aria-current": st.state === "current" ? "step" : null },
    h("span", { class: "dot", "aria-hidden": "true" }, st.state === "done" ? "✓" : String(i + 1)),
    h("span", { class: "steptext" }, st.text, h("span", { class: "sr" }, st.state === "done" ? " (done)" : st.state === "current" ? " (now)" : " (next)"), confirmRow(st)),
  )));
}

/** One small dot per confirmation, filled as they arrive, with the count beside it. Nothing until the lock is on the chain. */
function confirmRow(st) {
  if (st.confirmations == null || !st.required) return null;
  const have = Math.min(st.confirmations, st.required);
  const text = have >= st.required ? `${st.required} of ${st.required} confirmations` : st.confirmations === 0 ? "Waiting for the first confirmation" : `${have} of ${st.required} confirmations`;
  return h("span", { class: "confs" },
    st.required <= 24 ? h("span", { class: "cdots", "aria-hidden": "true" }, Array.from({ length: st.required }, (_, i) => h("span", { class: i < have ? "cdot on" : "cdot" }))) : null,
    h("span", { class: "ctext" }, text));
}

/** One coin's lock on its chain: who puts it in, and how far its confirmations are. */
function sideCard(sd, compact, reading) {
  const mine = sd.locked_by === "you";
  const who = mine ? "You lock" : "The other side locks";
  const amount = h("div", { class: "side-amount" }, h("span", { class: "num" }, fmtUnits(sd.amount_units, sd.coin)), coinLabel(sd.coin));
  let line, value = null, max = 1;
  if (sd.state === "waiting") {
    line = reading?.has(sd.coin)
      ? `Not seen yet: dexd is still reading the ${sd.coin} blocks, so this may be out of date. It corrects itself when that is done.`
      : mine ? "Not locked yet." : "Waiting for it to appear on the chain.";
  } else if (sd.state === "spent") {
    line = "Claimed or returned. This lock is finished.";
  } else if (sd.required > 0 && sd.confirmations < sd.required) {
    line = sd.confirmations === 0 ? "Locked. Waiting for the first confirmation." : `${sd.confirmations} of ${sd.required} confirmations.`;
    value = sd.confirmations; max = sd.required;
  } else {
    line = sd.required > 0 ? `Locked and confirmed (${sd.confirmations} confirmations).` : "Locked.";
    value = 1; max = 1;
  }
  return h("div", { class: "side" },
    h("div", { class: "muted" }, who),
    amount,
    value === null || compact ? null : h("progress", { max, value, "aria-label": `${sd.coin} confirmations` }),
    compact && value !== null ? null : h("p", { class: "muted" }, line),
    sd.txid ? h("p", { class: "muted" }, "Transaction ", h("code", {}, `${sd.txid.slice(0, 10)}…${sd.txid.slice(-6)}`)) : null,
  );
}

function errorBox(e) {
  return h("div", { class: "alert bad", role: "alert" }, e.message, e.hint ? h("span", { class: "fix" }, e.hint) : null);
}

/** Runs `fn`, showing an error in `slot` (and disabling `button` meanwhile). */
async function guarded(slot, button, fn) {
  slot.replaceChildren();
  if (button) button.disabled = true;
  try {
    return await fn();
  } catch (e) {
    slot.replaceChildren(errorBox(e instanceof RpcError ? e : new RpcError(0, String(e.message ?? e))));
  } finally {
    if (button) button.disabled = false;
  }
}

function field(id, label, attrs = {}, hint) {
  return h("div", {}, h("label", { for: id }, label, hint ? h("span", { class: "hint" }, " ", hint) : null), h("input", { id, name: id, ...attrs }));
}

// ---------------------------------------------------------------- timers and live updates (cleared on every page change)

let timers = [];
let socket = null;
function every(ms, fn) {
  timers.push(setInterval(fn, ms));
}
function stopAll() {
  timers.forEach(clearInterval);
  timers = [];
  feed.handlers = feed.handlers.filter((x) => x.keep);
  if (socket) {
    socket.onclose = null;
    socket.close();
    socket = null;
  }
}

// ---- feed events: ONE socket for the whole page, kept open while the page is, whatever view is showing.
// dexd says which topics changed (wallet, coins, network, history, swaps, trades); a view that shows one of them asks again
// for exactly that. Notices carry no data, so there is nothing to get out of step. Views still poll, slowly, so a
// missing socket costs speed and nothing else; the first notice after (re)connecting names every topic.

const feed = { socket: null, connected: false, handlers: [], delay: 1000, retry: null };

/** Calls `fn` when any of `topics` changes. Cleared on every page change, unless `keep`. */
function onChange(topics, fn, keep = false) {
  feed.handlers.push({ topics, fn, keep });
}

function liveConnect() {
  if (feed.socket || !token) return;
  let s;
  try {
    s = new WebSocket(`${WS}://${location.host}`, ["dex.token." + token]);
  } catch {
    return liveRetry();
  }
  feed.socket = s;
  s.onopen = () => s.send(JSON.stringify({ jsonrpc: "2.0", id: 1, method: "events.subscribe", params: [] }));
  s.onmessage = (m) => {
    let n;
    try {
      n = JSON.parse(m.data).params?.result;
    } catch {
      return;
    }
    if (!n || !Array.isArray(n.topics)) return;
    feed.connected = true;
    feed.delay = 1000;
    for (const x of feed.handlers.slice()) {
      if (x.topics.some((t) => n.topics.includes(t))) {
        try {
          x.fn();
        } catch {
          /* one view failing must not stop the others */
        }
      }
    }
  };
  s.onclose = () => {
    feed.socket = null;
    feed.connected = false;
    liveRetry();
  };
  s.onerror = () => s.close();
}

function liveRetry() {
  clearTimeout(feed.retry);
  feed.retry = setTimeout(liveConnect, feed.delay);
  feed.delay = Math.min(feed.delay * 2, 10000);
}

/** Runs `fn` one at a time; a call that arrives while it runs makes it run once more afterwards, so no change is missed. */
function serial(fn) {
  let busy = false;
  let again = false;
  return async function run() {
    if (busy) {
      again = true;
      return;
    }
    busy = true;
    try {
      await fn();
    } finally {
      busy = false;
      if (again) {
        again = false;
        run().catch(() => {});
      }
    }
  };
}

/** Is it time to look again by the clock? After `ms` normally; only every 30 s as a safety net while the feed socket is up. */
function due(lastMs, ms) {
  return Date.now() - lastMs >= (feed.connected ? 30000 : ms);
}

/** Live news over a WebSocket. The page also polls, so a missing socket costs nothing but speed. */
function listen(method, params, onNews) {
  try {
    socket = new WebSocket(`${WS}://${location.host}`, ["dex.token." + token]);
    socket.onopen = () => socket.send(JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }));
    socket.onmessage = (m) => {
      const n = JSON.parse(m.data).params?.result;
      if (n) onNews(n);
    };
  } catch {
    socket = null;
  }
}

function watchSwaps(swapId, onInfo) {
  listen("swaps.subscribe", swapId ? { swap_id: swapId } : {}, (n) => {
    if (n.kind === "warning") say(n.message);
    if (n.info) onInfo(n.info, n);
  });
}

// ---------------------------------------------------------------- shared state

const S = { wallet: null, coins: [], info: null, showingWords: false, prices: readPrices(null) };

async function refresh() {
  const [wallet, coins] = await Promise.all([rpc("wallet.status"), rpc("coins.list")]);
  S.wallet = wallet;
  S.coins = coins.filter((c) => c.enabled);
  const firstTime = !S.info;
  S.info = await rpc("node.info"); // also carries the clock check, so it is read each time
  document.getElementById("ver").textContent = S.info.version || "";
  S.prices = readPrices(await rpc("prices.get").catch(() => null));
  S.update = await rpc("update.status").catch(() => null);
  if (firstTime) {
    const net = document.getElementById("net");
    if (S.info.network !== "mainnet") {
      net.textContent = `${S.info.network} (test coins)`;
      net.hidden = false;
    }
  }
  drawHeader();
}

/** Opens or closes the menu on a phone (on a wide screen the menu is always showing and the button is not). */
function setMenu(open) {
  document.querySelector("header.top").classList.toggle("menu-open", open);
  document.getElementById("menubtn").setAttribute("aria-expanded", String(open));
}
document.getElementById("menubtn").addEventListener("click", () => setMenu(document.getElementById("menubtn").getAttribute("aria-expanded") !== "true"));
// choosing a page (or pressing Escape) folds it away again
document.getElementById("nav").addEventListener("click", (e) => { if (e.target.closest("a")) setMenu(false); });
addEventListener("keydown", (e) => {
  if (e.key === "Escape" && document.getElementById("menubtn").getAttribute("aria-expanded") === "true") { setMenu(false); document.getElementById("menubtn").focus(); }
});

/** Asks before locking, because that takes the user's offers away from others. True: lock. */
function sureToLock(n) {
  return new Promise((done) => {
    const yes = h("button", { type: "button", class: "secondary" }, "Lock anyway");
    const no = h("button", { type: "button" }, "Keep it unlocked");
    const dlg = h("dialog", { class: "modal", "aria-labelledby": "lock-title" },
      h("h2", { id: "lock-title" }, n === 1 ? "Your offer will be hidden" : `Your ${n} offers will be hidden`),
      h("p", {}, `While your wallet is locked nobody can swap with you. ${n === 1 ? "Your offer leaves" : "Your offers leave"} other people's lists within ten minutes, and ${n === 1 ? "comes" : "come"} back when you unlock.`),
      h("div", { class: "actions" }, no, yes));
    let lock = false;
    yes.addEventListener("click", () => { lock = true; dlg.close(); });
    no.addEventListener("click", () => dlg.close());
    dlg.addEventListener("click", (e) => { if (e.target === dlg) dlg.close(); });
    dlg.addEventListener("close", () => { dlg.remove(); done(lock); });
    document.body.append(dlg);
    dlg.showModal();
    no.focus();
  });
}

function drawHeader() {
  const nav = document.getElementById("nav");
  const state = document.getElementById("lockstate");
  const ready = S.wallet?.exists && S.wallet?.unlocked;
  nav.hidden = !S.wallet?.exists || S.showingWords;
  const here = location.hash.split("/")[1] || "";
  for (const a of nav.querySelectorAll("a")) {
    const on = a.dataset.route === (here || "home") || (here === "swap" && a.dataset.route === "markets");
    if (on) a.setAttribute("aria-current", "page");
    else a.removeAttribute("aria-current");
  }
  state.hidden = !S.wallet?.exists || S.showingWords;
  // phones: the menu folds away behind a button, whose dot shows the wallet state
  const menubtn = document.getElementById("menubtn");
  menubtn.hidden = nav.hidden;
  menubtn.querySelector(".dot").classList.toggle("on", Boolean(ready));
  if (nav.hidden) setMenu(false);
  state.replaceChildren();
  if (ready) {
    const lockButton = h("button", { class: "secondary", type: "button" }, "Lock wallet");
    lockButton.addEventListener("click", async () => {
      const n = await rpc("orders.list").then((all) => all.filter((o) => o.own && o.until_cancelled).length).catch(() => 0);
      if (n > 0 && !(await sureToLock(n))) return;
      try {
        await rpc("wallet.lock");
        await refresh();
        route();
      } catch (e) {
        say(e.message);
        alert(`${e.message}\n\n${e.hint ?? ""}`);
      }
    });
    state.append(h("span", { class: "tag ok" }, "Wallet unlocked"), lockButton);
  } else {
    const n = S.wallet?.offers_hidden ?? 0;
    state.append(h("span", { class: "tag warn" }, n ? `Wallet locked: ${n === 1 ? "1 offer" : `${n} offers`} hidden` : "Wallet locked"));
  }
}

// ---------------------------------------------------------------- pages

/** A warning at the top of every page when other computers say this computer's clock is wrong. */
/** Says a newer dexd exists, with an Install button on the computer dexd runs on. Installing does not restart dexd by itself; a Restart button does. */
function updateBanner() {
  const u = S.update;
  if (!u || (!u.available && !u.installed)) return null;
  const box = h("div", { class: "alert update", role: "status" });
  const error = h("div");
  function show(u) {
    if (u.installed) {
      const restart = h("button", { type: "button" }, "Restart dexd now");
      restart.addEventListener("click", async () => {
        restart.textContent = "Restarting…";
        const msg = await guarded(error, restart, () => rpc("update.restart"));
        if (msg) {
          restart.remove();
          box.replaceChildren(h("strong", {}, "dexd is restarting. "), "It makes a new access token each time it starts, so this page will stop working. If dexd was started from a terminal on this computer a new page opens by itself; otherwise run ", h("code", {}, "dex-cli ui"), ". If your wallet was unlocked, it still is.");
        } else restart.textContent = "Restart dexd now";
      });
      box.replaceChildren(h("strong", {}, `dexd ${u.installed} is installed. `), "Restart dexd to start using it. If your wallet is unlocked it stays unlocked, so your offers stay open. ", isDevice ? h("span", { class: "muted" }, "Restart it from the computer dexd runs on.") : restart, error);
      return;
    }
    const install = h("button", { type: "button" }, `Install ${u.latest}`);
    install.addEventListener("click", async () => {
      install.textContent = "Downloading and checking…";
      const done = await guarded(error, install, () => rpc("update.install"));
      if (done) { S.update = done; say("Update installed. Restart dexd to use it."); show(done); } else install.textContent = `Install ${u.latest}`;
    });
    box.replaceChildren(
      h("strong", {}, `dexd ${u.latest} is available `), h("span", { class: "muted" }, `(you have ${u.current}). `),
      u.page ? h("a", { href: u.page, target: "_blank", rel: "noopener noreferrer" }, "What's new") : null, " ",
      u.can_install && !isDevice ? [install, h("span", { class: "hint" }, " It is checked against the project's signature first, and dexd is not restarted until you say so.")] : h("span", { class: "muted" }, isDevice ? "Install it from the computer dexd runs on." : u.note || ""),
      error);
  }
  show(u);
  return box;
}

function clockBanner() {
  const w = S.info?.clock_warning;
  return w ? h("div", { class: "alert warn", role: "alert" }, "Clock problem. ", w) : null;
}

function page(title, ...content) {
  S.title = title;
  setTitle();
  app.replaceChildren(clockBanner(), updateBanner(), ...content.flat(Infinity).filter((c) => c != null && c !== false));
  app.focus({ preventScroll: true });
  window.scrollTo(0, 0);
}

function connectHelp(e) {
  page(
    "Connect",
    h("h1", {}, "Open this page with dex-cli"),
    h("p", { class: "lead" }, "dexd protects its interface with a secret token that changes every time it starts. The easiest way to get in is:"),
    h("div", { class: "card" }, h("p", {}, h("code", {}, "dex-cli ui")), h("p", { class: "muted" }, "It opens this page with the token attached. Nothing is sent over the internet; dexd only listens on this computer.")),
    e ? errorBox(e) : null,
  );
}

// ---- pairing a phone

/** A name to suggest for this device, from what the browser says it is. */
function guessDeviceName() {
  const ua = navigator.userAgent || "";
  if (/iPhone/.test(ua)) return "iPhone";
  if (/iPad/.test(ua)) return "iPad";
  if (/Android/.test(ua)) return "Android phone";
  return "My device";
}

/** Shown when the page was opened from a pairing link or QR code. */
function viewPair() {
  const error = h("div");
  const name = h("input", { id: "pair-name", maxlength: "40", autocomplete: "off", value: guessDeviceName(), required: true });
  const go = h("button", { type: "submit" }, "Pair this device");
  const form = h(
    "form",
    { class: "card", autocomplete: "off" },
    h("h2", {}, "Pair this device with dexd"),
    h("p", { class: "muted" }, "This asks the computer that runs dexd to let this device in. You will have to approve it there. The device then stays signed in until you remove it with ", h("code", {}, "dex-cli unpair"), "."),
    h("label", { for: "pair-name" }, "Name for this device"),
    name,
    error,
    h("div", { class: "actions" }, go),
  );
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const code = pairCode;
    go.disabled = true;
    error.replaceChildren(h("div", { class: "notice" }, "Waiting for you to approve this device on the computer… (about two minutes at most)"));
    try {
      const res = await fetch("/pair", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ code, name: name.value.trim() }) });
      const reply = await res.json();
      if (!res.ok || !reply.token) throw new RpcError(res.status, reply.error || "dexd did not let this device in.", "Run dex-cli pair on the computer and scan the new code.");
      localStorage.setItem("dexd.device", reply.token);
      localStorage.setItem("dexd.role", reply.role || "");
      sessionStorage.removeItem("dexd.token");
      pairCode = null;
      location.hash = "#/wallet";
      route();
    } catch (e) {
      go.disabled = false;
      error.replaceChildren(errorBox(e instanceof RpcError ? e : new RpcError(0, "Cannot reach dexd.", "Check that this device is on the same network as the computer, then scan again.")));
    }
  });
  page("Pair", h("h1", {}, "Pair this device"), form);
}

/** A paired device cannot create a wallet: the words must never travel to a phone. */
function viewNoWalletHere() {
  page("Wallet", h("h1", {}, "No wallet yet"), h("div", { class: "alert warn" }, "Create or restore the wallet on the computer that runs dexd (a paired device cannot do that). Then reload this page."));
}

// ---- first run: create or restore

function viewSetup() {
  const createError = h("div");
  const restoreError = h("div");
  const create = h(
    "form",
    { class: "card", autocomplete: "off" },
    h("h2", {}, "Create a new wallet"),
    h("p", { class: "muted" }, "dexd makes a wallet for you. You will get recovery words: they are the only way to get your coins back if this computer is lost."),
    field("new-pw", "Password", { type: "password", required: true, minlength: 8, autocomplete: "new-password" }, "(at least 8 characters)"),
    field("new-pw2", "Repeat the password", { type: "password", required: true, autocomplete: "new-password" }),
    h("label", { for: "words" }, "Recovery words"),
    h("select", { id: "words" }, h("option", { value: "24" }, "24 words (recommended)"), h("option", { value: "12" }, "12 words")),
    createError,
    h("div", { class: "actions" }, h("button", { type: "submit" }, "Create wallet")),
  );
  create.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const pw = create.querySelector("#new-pw"), pw2 = create.querySelector("#new-pw2");
    if (pw.value !== pw2.value) {
      createError.replaceChildren(errorBox(new RpcError(0, "The two passwords are not the same.", "Type the same password twice.")));
      return;
    }
    const made = await guarded(createError, create.querySelector("button"), () => rpc("wallet.create", { password: pw.value, word_count: Number(create.querySelector("#words").value) }));
    pw.value = pw2.value = "";
    if (made) {
      await refresh();
      viewWords(made.words);
    }
  });

  const restore = h(
    "form",
    { class: "card", autocomplete: "off" },
    h("h2", {}, "Restore a wallet"),
    h("p", { class: "muted" }, "Type the 12 or 24 recovery words of a wallet you made before."),
    h("label", { for: "restore-words" }, "Recovery words ", h("span", { class: "hint" }, "(separated by spaces)")),
    h("textarea", { id: "restore-words", spellcheck: "false", autocomplete: "off", autocapitalize: "none", required: true }),
    field("restore-pw", "New password for this computer", { type: "password", required: true, minlength: 8, autocomplete: "new-password" }),
    field("restore-since", "The day you first used this wallet", { type: "text", placeholder: "2024-05-01", autocomplete: "off", spellcheck: "false", inputmode: "numeric", maxlength: 10 }, "(optional, YYYY-MM-DD)"),
    h("p", { class: "muted" }, "dexd counts coins received since that day. Leave it empty for a quick start that only counts recent coins; you can rescan from an earlier day later. Type all to read the whole chain, which can take many hours."),
    restoreError,
    h("div", { class: "actions" }, h("button", { type: "submit", class: "secondary" }, "Restore wallet")),
  );
  restore.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const words = restore.querySelector("#restore-words"), pw = restore.querySelector("#restore-pw"), since = restore.querySelector("#restore-since");
    const ok = await guarded(restoreError, restore.querySelector("button"), () => rpc("wallet.restore", { words: words.value.trim().toLowerCase().replace(/\s+/g, " "), password: pw.value, ...(since.value.trim() ? { since: since.value.trim() } : {}) }));
    words.value = pw.value = "";
    if (ok) {
      await refresh();
      location.hash = "#/wallet";
      route();
    }
  });

  page("Welcome", h("h1", {}, "Welcome to dexd"), h("p", { class: "lead" }, "Swap coins directly with other people, with no exchange in the middle. First you need a wallet."), h("div", { class: "grid" }, create, restore));
}

/** The recovery words, shown once. They are kept only in this closure, and dropped when the user moves on. */
function viewWords(words) {
  S.showingWords = true;
  drawHeader();
  const sure = h("input", { type: "checkbox", id: "wrote" });
  const next = h("button", { type: "button", disabled: true }, "Continue");
  sure.addEventListener("change", () => (next.disabled = !sure.checked));
  next.addEventListener("click", () => {
    words.length = 0;
    S.showingWords = false;
    drawHeader();
    viewBackup();
  });
  page(
    "Your recovery words",
    h("h1", {}, "Write these words down"),
    h("p", { class: "lead" }, "On paper, in this order. Anyone with these words can take your coins, and without them nobody can bring your coins back. dexd shows them only this once and cannot recover them."),
    h("ol", { class: "words", "aria-label": "Recovery words" }, words.map((w) => h("li", {}, w))),
    h("div", { class: "alert warn" }, "Do not take a photo or save them on this computer. Keep the paper somewhere safe."),
    h("label", { for: "wrote", class: "check" }, sure, "I have written all the words down, in order."),
    h("div", { class: "actions" }, next),
  );
}

async function viewBackup(failure) {
  const slot = h("div");
  const form = h("form", { class: "card", autocomplete: "off" }, slot);
  page("Check your backup", h("h1", {}, "Check your backup"), h("p", { class: "lead" }, "To be sure you wrote the words down correctly, type a few of them back from your paper."), form);
  const challenge = await guarded(slot, null, () => rpc("wallet.backup_challenge"));
  if (!challenge) return;
  const boxes = challenge.positions.map((p) => h("input", { id: `bk-${p}`, required: true, spellcheck: "false", autocomplete: "off", autocapitalize: "none" }));
  const error = h("div");
  form.replaceChildren(
    failure ? errorBox(failure) : null,
    ...challenge.positions.map((p, i) => h("div", {}, h("label", { for: `bk-${p}` }, `Word number ${p}`), boxes[i])),
    error,
    h("div", { class: "actions" }, h("button", { type: "submit" }, "Check")),
  );
  boxes[0].focus();
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    let failed = null;
    const ok = await guarded(error, form.querySelector("button"), async () => {
      try {
        return await rpc("wallet.confirm_backup", { words: boxes.map((b) => b.value.trim().toLowerCase()) });
      } catch (e) {
        failed = e;
        throw e;
      }
    });
    boxes.forEach((b) => (b.value = ""));
    if (ok) {
      await refresh();
      say("Backup confirmed.");
      location.hash = "#/wallet";
      route();
    } else if (failed?.code !== 0) {
      // the server allows one attempt per challenge: ask for new words, keeping the message on screen
      viewBackup(new RpcError(failed.code, failed.message, "You get new word numbers to try again. Check them carefully against your paper."));
    }
  });
}

// ---- unlock

function viewUnlock() {
  const error = h("div");
  const form = h(
    "form",
    { class: "card", autocomplete: "off" },
    field("pw", "Wallet password", { type: "password", required: true, autocomplete: "current-password" }),
    h("label", { for: "auto" }, "Lock again after"),
    h("select", { id: "auto" }, h("option", { value: "0" }, "I lock it myself"), h("option", { value: "1800" }, "30 minutes"), h("option", { value: "14400" }, "4 hours")),
    error,
    h("div", { class: "actions" }, h("button", { type: "submit" }, "Unlock")),
  );
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const pw = form.querySelector("#pw");
    const secs = Number(form.querySelector("#auto").value);
    const ok = await guarded(error, form.querySelector("button"), () => rpc("wallet.unlock", secs ? { password: pw.value, timeout_secs: secs } : { password: pw.value }));
    pw.value = "";
    if (ok) {
      await refresh();
      route();
    }
  });
  page("Unlock", h("h1", {}, "Unlock your wallet"), h("p", { class: "lead" }, "dexd needs the password to sign swaps and payments. The keys stay in memory only while the wallet is unlocked. Running swaps keep going while it is locked if their claim and refund were signed ahead."), form);
  form.querySelector("#pw").focus();
  const n = S.wallet?.offers_hidden ?? 0;
  const missed = S.wallet?.missed_takes ?? 0;
  if (missed > 0) form.before(h("div", { class: "alert warn", role: "status" }, h("strong", {}, "Someone tried to swap with you. "), `${missed === 1 ? "An offer of yours was" : `Your offers were`} asked for ${missed === 1 ? "once" : `${missed} times`} while your wallet was locked. No coins moved.`));
  if (n > 0) form.before(h("div", { class: "alert warn", role: "status" }, h("strong", {}, n === 1 ? "Your offer is hidden. " : `Your ${n} offers are hidden. `), `Nobody can take ${n === 1 ? "it" : "them"} until you unlock your wallet. `, isDevice ? null : "In Settings you can have dexd unlock it by itself when it starts."));
}

function backupBanner() {
  if (!S.wallet?.exists || S.wallet.backup_confirmed) return null;
  return h("div", { class: "alert warn" }, "You have not confirmed your recovery words yet. Do it before you swap. ", h("a", { href: "#/backup" }, "Check my backup"));
}

// ---- swap

function coinNames() {
  return S.coins.map((c) => c.coin);
}

// ---- one swap's progress

/** Who holds your refund when you lock first: if this computer is lost during the swap, that is what brings the coins back. */
function refundNote(info) {
  if (info.finished || info.state === "accepted") return null;
  const n = info.watchers;
  if (n >= 2) return h("p", { class: "muted" }, `${n} other dexds hold your signed refund. If this computer breaks or is lost, you still get your ${info.coin_a} back, or the ${info.coin_b} if the swap was already finishing. Your recovery words are enough to reach the coins. They hold no key and can only pay you.`);
  if (n == null) return h("p", { class: "muted" }, "Asking two other dexds to hold your signed refund. This takes up to three minutes.");
  return h("div", { class: "alert warn", role: "status" }, h("strong", {}, n === 1 ? "Only one other dexd holds your refund. " : "No other dexd holds your refund. "), `If this computer breaks or is lost before the swap ends, ${n === 1 ? `getting your ${info.coin_a} back depends on that one` : `your ${info.coin_a} could be lost`}. Keep dexd running until it is done; it keeps looking for more.`);
}

async function viewProgress(id) {
  const box = h("div");
  const errorSlot = h("div");
  const events = h("details", {}, h("summary", {}, "Step by step"), h("ol", { id: "ev" }));
  page("Swap", h("h1", {}, "Your swap"), backupBanner(), errorSlot, box, events);
  const notes = JSON.parse(sessionStorage.getItem("dexd.notes") || "[]");
  sessionStorage.removeItem("dexd.notes");
  let last = "";
  let reading = new Set(); // coins whose wallet is still reading blocks (after a start or a restore), so what it shows may lag
  const saveBtn = (code) => {
    const b = h("button", { type: "button", class: "secondary small" }, "Save this person");
    b.addEventListener("click", async () => { if (await askName(code)) await poll(); });
    return b;
  };
  function draw(info) {
    const sig = info.status + info.progress_percent + info.state + (info.user_action ?? "");
    if (sig !== last) {
      if (last) say(info.status);
      last = sig;
    }
    box.replaceChildren(
      ...notes.map((n) => h("div", { class: "alert warn" }, n)),
      h("div", { class: "card" },
        h("div", { class: "coin" }, h("span", { class: "name swappair" }, h("span", { class: "amt" }, h("span", { class: "num" }, fmtUnits(info.amount_a_units, info.coin_a)), coinLabel(info.coin_a)), h("span", { class: "arrows", "aria-label": "for" }, "⇄"), h("span", { class: "amt" }, h("span", { class: "num" }, fmtUnits(info.amount_b_units, info.coin_b)), coinLabel(info.coin_b))), stateTag(info)),
        h("p", { class: "status-line" }, info.status),
        info.steps?.length ? stepList(info.steps) : h("progress", { max: 100, value: info.progress_percent, "aria-label": "Progress" }),
        info.person ? h("p", { class: "status-line" }, "With ", who(info.person), " ", info.person.name ? null : saveBtn(info.person.code)) : null,
        h("p", { class: "muted" }, info.steps?.length ? `You are the ${info.role === "taker" ? "one who asked for the swap" : "one who made the offer"}.` : `${info.progress_percent}% · you are the ${info.role === "taker" ? "one who asked for the swap" : "one who made the offer"}`),
        info.sides?.length ? h("div", { class: "sides" }, info.sides.map((sd) => sideCard(sd, Boolean(info.steps?.length), reading))) : null,
        info.user_action ? h("div", { class: "alert warn", role: "alert" }, info.user_action) : null,
        info.deadline && !info.finished ? h("div", { class: "notice" }, `Keep dexd running until the swap is done. That is normally well before ${when(info.deadline)}, the latest your coins could stay locked: if the other side disappears, dexd needs to be running until then to give your coins back.`) : null,
        info.locks_first ? refundNote(info) : !info.finished && info.watchers != null ? h("p", { class: "muted" }, info.watchers > 0
          ? `${info.watchers === 1 ? "One other dexd is" : `${info.watchers} other dexds are`} watching this swap for you, ready to finish it if yours is off. They hold no key and can only pay you.`
          : "No other dexd is watching this swap, so keep yours running until it is done.") : null,
        info.finished && info.state === "completed" ? h("div", { class: "alert ok" }, "Done. The coins you got are in your wallet.") : null,
        info.finished && info.state !== "completed" ? h("div", { class: "alert warn" }, info.reason ?? "The swap ended without a trade. Nothing is lost.") : null,
        info.reason && !info.finished ? h("p", { class: "muted" }, info.reason) : null,
        h("p", { class: "muted" }, "Swap number ", h("code", {}, info.swap_id.slice(0, 16))),
      ),
    );
  }
  async function poll() {
    try {
      reading = await rpc("wallet.balance").then((bs) => new Set(bs.filter((x) => x.scanning).map((x) => x.coin))).catch(() => new Set());
      draw(await rpc("swap.status", { swap_id: id }));
      const ev = await rpc("swaps.events", { swap_id: id });
      document.getElementById("ev")?.replaceChildren(...ev.events.map((e) => h("li", {}, e.entry)));
    } catch (e) {
      errorSlot.replaceChildren(errorBox(e));
    }
  }
  await poll();
  every(5000, poll);
  watchSwaps(id, (info) => draw(info));
}

// ---- wallet

async function viewWallet() {
  const slot = h("div", { class: "grid" });
  const errorSlot = h("div");
  const panelSlot = h("div", { class: "panelslot" }); // Receive and Send open here, full width under the cards
  const catchup = h("p", { class: "notice catchup", hidden: true }, "Your wallet is catching up with each coin's network. Balances can read too low until it has finished, and sending is switched off until then.");
  page("Wallet", h("h1", {}, "Wallet"), h("p", { class: "lead" }, "Your coins. They stay on this computer, under your control."), backupBanner(), errorSlot, catchup, slot, panelSlot);
  const cards = new Map(); // coin -> {el, update}: a refresh changes the numbers only, never what the user is typing or reading
  let opener = null;
  const panel = {
    /** Shows `body` under the cards with a heading and a Close button; focus goes to `focusOn` (or the heading). */
    open(coin, title, body, button, focusOn) {
      panel.close(false);
      opener = button;
      const heading = h("h2", { id: "panel-title", tabindex: "-1" }, title);
      const close = h("button", { type: "button", class: "secondary" }, "Close");
      close.addEventListener("click", () => panel.close(true));
      const el = h("section", { class: "card panel", "aria-labelledby": "panel-title" }, h("div", { class: "panelhead" }, heading, close), body);
      el.addEventListener("keydown", (e) => { if (e.key === "Escape") { e.stopPropagation(); panel.close(true); } });
      panelSlot.replaceChildren(el);
      cards.forEach((c, k) => c.mark(k === coin ? button : null));
      el.scrollIntoView({ block: "nearest", behavior: matchMedia("(prefers-reduced-motion: reduce)").matches ? "auto" : "smooth" });
      ((focusOn && el.querySelector(focusOn)) || heading).focus({ preventScroll: true });
    },
    close(returnFocus) {
      panelSlot.replaceChildren();
      cards.forEach((c) => c.mark(null));
      if (returnFocus && opener) opener.focus();
      opener = null;
    },
  };
  let lastDraw = 0;
  let quick = false; // without the live socket: look every 2 s while a coin is syncing or the wallet is being read, else every 10 s
  const draw = serial(async () => {
    try {
      await drawOnce();
    } finally {
      lastDraw = Date.now();
    }
  });
  async function drawOnce() {
    const [balances, coins] = await Promise.all([rpc("wallet.balance"), rpc("coins.list")]);
    quick = balances.some((b) => b.scanning) || coins.some((c) => !c.synced);
    const sync = Object.fromEntries(coins.map((c) => [c.coin, c]));
    for (const b of balances) {
      if (!cards.has(b.coin)) {
        const card = coinCard(b.coin, () => draw().catch(() => {}), panel);
        cards.set(b.coin, card);
        slot.append(card.el);
      }
      cards.get(b.coin).update(b, sync[b.coin]);
    }
    catchup.hidden = balances.every((b) => coinState(sync[b.coin], b).ok);
    errorSlot.replaceChildren();
  }
  try {
    await draw();
    const wanted = walletReceive;
    walletReceive = null;
    cards.get(wanted)?.el.querySelector(":scope > .actions button").click(); // the card's first button is Receive
  } catch (e) {
    errorSlot.replaceChildren(errorBox(e));
  }
  onChange(["wallet", "coins"], () => draw().catch((e) => errorSlot.replaceChildren(errorBox(e))));
  every(2000, () => {
    if ((!feed.connected && quick) || due(lastDraw, 10000)) draw().catch((e) => errorSlot.replaceChildren(errorBox(e)));
  });
}

function coinCard(coin, redraw, panel) {
  const head = h("div", { class: "coin" });
  const numbers = h("div");
  const receive = h("button", { type: "button" }, "Receive");
  receive.addEventListener("click", async () => {
    const area = h("div"); // the address: never rebuilt by a refresh
    const a = await guarded(area, receive, () => rpc("wallet.new_address", { coin }));
    if (!a) {
      panel.open(coin, `Receive ${coin}`, area, receive);
      return;
    }
    const copy = h("button", { type: "button", class: "secondary" }, "Copy");
    const addr = h("div", { class: "addr", id: `addr-${coin}` }, a.address);
    copy.addEventListener("click", () => copyText(a.address, addr, copy));
    const qr = a.qr ? h("div", { class: "addr-qr" }, qrSvg(a.qr, `QR code for the ${coin} address`, 200)) : null;
    area.replaceChildren(
      h("p", {}, `Send only ${coin} to this address:`),
      ...(qr ? [qr] : []),
      addr,
      h("div", { class: "actions" }, copy),
      h("p", { class: "muted" }, "Each time you press Receive you get a fresh address. The earlier ones still belong to you."),
    );
    panel.open(coin, `Receive ${coin}`, area, receive, "button");
  });
  const send = h("button", { type: "button", class: "secondary" }, "Send");
  send.addEventListener("click", () => {
    const form = sendForm(coin, redraw);
    panel.open(coin, `Send ${coin}`, form, send, "input");
  });
  // the way out of "older coins are not counted": built once and only shown or hidden, so typing in it survives a redraw
  const rescan = rescanBox(coin);
  rescan.hidden = true;
  const el = h("section", { class: "card", "aria-label": coin }, head, numbers, rescan, h("div", { class: "actions" }, receive, send));
  function mark(active) {
    el.classList.toggle("active", Boolean(active));
    receive.setAttribute("aria-expanded", String(active === receive));
    send.setAttribute("aria-expanded", String(active === send));
  }
  mark(null);
  let lastBadge = null;
  function update(b, status) {
    const extra = [];
    if (b.unconfirmed_units > 0) extra.push(`${b.unconfirmed} waiting for confirmations`);
    if (b.immature_units > 0) extra.push(`${b.immature} not spendable yet`);
    if (b.locked_in_swaps_units > 0) extra.push(`${b.locked_in_swaps} more locked in a running swap`);
    const claimed = balanceParts(b);
    rescan.hidden = b.history_complete !== false;
    const state = coinState(status, b);
    // no payments until the coin is up to date and the wallet has been read: the balance is incomplete before that
    // (dexd refuses them while it reads the wallet too)
    send.disabled = !state.ok;
    send.title = state.ok ? "" : "Sending is switched off while dexd is still catching up with this coin. It comes back by itself.";
    // the pill is only replaced when it says something different: a redraw with the same words must not blink or replay
    // the little pop; the pop is for the moment a coin turns from busy to done
    const key = `${state.ok}|${state.text}`;
    if (key !== lastBadge) {
      head.replaceChildren(h("span", { class: "name" }, coinLabel(coin)), stateBadge(state, state.ok && lastBadge !== null && lastBadge.startsWith("false")));
      lastBadge = key;
    }
    // a number that is not final must not look final: a zero while catching up is "checking", not "empty"
    const empty = /^0(\.0+)?$/.test(b.confirmed);
    numbers.replaceChildren(
      state.ok || !empty
        ? h("div", { class: state.ok ? "big num" : "big num pending" }, empty ? "0" : groupText(b.confirmed), h("span", { class: "unit" }, ` ${coin}`))
        : h("div", { class: "big checking" }, "Checking your coins…"),
      state.ok ? worthEl(b.confirmed_units, coin) : null,
      state.ok && claimed ? claimed : h("div", { class: "muted" }, state.ok ? "ready to use" : empty ? "Balance not final yet" : "found so far, not final yet"),
      extra.map((t) => h("div", { class: "muted num" }, groupText(t))),
      // while the wallet is being read the pill says so (with a hover note that the balance may be incomplete)
      b.warnings.filter((w) => !(b.scanning && w.startsWith("Still reading blocks"))).map((w) => h("div", { class: "alert warn" }, w)),
    );
  }
  return { el, update, mark };
}

/** What of a balance is available and what offers and swaps have a claim on, or null when all of it is available. */
function balanceParts(b) {
  if (!(b.in_offers_units > 0 || b.for_swaps_units > 0)) return null;
  const row = (label, amount, strong) => h("div", { class: strong ? "bal-part strong" : "bal-part" }, h("dt", {}, label), h("dd", { class: "num" }, groupText(amount)));
  return h("dl", { class: "bal-parts" },
    row("Available", b.available, true),
    b.in_offers_units > 0 ? row(h("a", { href: "#/offers" }, "In your offers"), b.in_offers) : null,
    b.for_swaps_units > 0 ? row("Set aside for a swap", b.for_swaps) : null);
}

/** Reads one coin's chain again from the day the wallet was first used, so coins received before dexd's usual starting
 *  point are counted. Shown under the "older coins are not counted" warning. */
function rescanBox(coin) {
  const out = h("div", { "aria-live": "polite" });
  const input = h("input", { id: `rescan-since-${coin}`, type: "text", placeholder: "2024-05-01", autocomplete: "off", spellcheck: "false", inputmode: "numeric", maxlength: 10 });
  const go = h("button", { type: "submit", class: "secondary" }, "Rescan");
  const form = h("form", { class: "rescan" },
    h("label", { for: input.id }, "The day you first used this wallet ", h("span", { class: "hint" }, "(YYYY-MM-DD, or type all)")),
    h("div", { class: "row" }, input, go),
    h("p", { class: "muted" }, "Not sure? Pick a day a little before you think. Reading further back is slower, and `all` reads the whole chain, which can take many hours. Your coins are safe meanwhile."),
    out,
  );
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const since = input.value.trim();
    if (!since) {
      out.replaceChildren(h("div", { class: "alert warn" }, "Type the day first, for example 2024-05-01, or all."));
      return;
    }
    const msg = await guarded(out, go, () => rpc("wallet.rescan", { coin, since }));
    if (msg) out.replaceChildren(h("div", { class: "notice" }, msg));
  });
  return form;
}

/** How far the wallet scan (whole blocks, looking for the wallet's coins) has come. Separate from the header sync. */
function scanProgress(b) {
  const total = Math.max(0, b.verified_height + 1 - b.scan_from);
  const done = b.scanned_height == null ? 0 : Math.min(total, Math.max(0, b.scanned_height + 1 - b.scan_from));
  return { done, total, percent: total < 1 ? 0 : Math.floor((done * 100) / total) };
}

/** The one word-or-two state of a coin: "up to date" only when the headers are current AND the wallet has been read. */
function coinState(status, balance) {
  if (status && !status.synced) return { text: `${status.state === "syncing" ? "syncing" : status.state} ${Math.round(status.progress * 100)}%`, ok: false, fraction: status.progress };
  if (balance && balance.scanning) return { text: `reading blocks ${scanProgress(balance).percent}%`, ok: false, fraction: scanProgress(balance).percent / 100, note: `Read ${scanProgress(balance).done.toLocaleString("en-US")} of ${scanProgress(balance).total.toLocaleString("en-US")} blocks. The balance may be incomplete until the wallet has been read.` };
  return { text: "up to date", ok: true, fraction: 1 };
}

/** A small progress ring: amber and filling while something is syncing (turning slowly while there is nothing to measure yet),
 *  green, full, with a tick once it is done. Decoration only: the words next to it say the same. */
function ring(fraction, done, pop = false) {
  const NS = "http://www.w3.org/2000/svg";
  const mk = (tag, attrs) => {
    const e = document.createElementNS(NS, tag);
    for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, String(v));
    return e;
  };
  const r = 7;
  const circumference = 2 * Math.PI * r;
  const f = Math.max(0, Math.min(1, Number.isFinite(fraction) ? fraction : 0));
  const svg = mk("svg", { viewBox: "0 0 20 20", width: 16, height: 16, "aria-hidden": "true", focusable: "false", class: done ? (pop ? "ring done pop" : "ring done") : f > 0 ? "ring busy" : "ring busy wait" });
  svg.append(mk("circle", { class: "ring-track", cx: 10, cy: 10, r, fill: "none", "stroke-width": 3 }));
  if (done) {
    svg.append(mk("circle", { class: "ring-arc", cx: 10, cy: 10, r, fill: "none", "stroke-width": 3 }));
    svg.append(mk("path", { class: "ring-tick", d: "M6.5 10.3 L9 12.8 L13.6 7.6", fill: "none", "stroke-width": 2 }));
  } else {
    const shown = f > 0 ? f : 0.25; // nothing to measure yet: a quarter arc that turns
    svg.append(mk("circle", { class: "ring-arc", cx: 10, cy: 10, r, fill: "none", "stroke-width": 3, "stroke-dasharray": `${(circumference * shown).toFixed(2)} ${circumference.toFixed(2)}`, transform: "rotate(-90 10 10)" }));
  }
  return svg;
}

/** The coin's state as a pill: ring and words. */
function stateBadge(state, pop = false) {
  return h("span", { class: `tag ${state.ok ? "ok" : "warn"} withring`, title: state.note }, ring(state.fraction, state.ok, pop), state.text);
}

function sendForm(coin, redraw) {
  const error = h("div");
  const result = h("div");
  const form = h(
    "form",
    { autocomplete: "off" },
    field(`to-${coin}`, "To address", { required: true, spellcheck: "false", autocomplete: "off" }),
    field(`amt-${coin}`, "Amount", { required: true, inputmode: "decimal", autocomplete: "off" }),
    isDevice ? field(`pw-${coin}`, "Wallet password", { type: "password", required: true, autocomplete: "current-password" }, "(needed to send from a paired device)") : null,
    error,
    h("div", { class: "actions" }, h("button", { type: "submit" }, "Review payment")),
    result,
  );
  form.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const params = { coin, address: form.querySelector(`#to-${coin}`).value.trim(), amount: form.querySelector(`#amt-${coin}`).value.trim() };
    result.replaceChildren();
    const preview = await guarded(error, form.querySelector("button"), () => rpc("wallet.send", { ...params, dry_run: true }));
    if (!preview) return;
    const confirm = h("button", { type: "button" }, "Send it");
    confirm.addEventListener("click", async () => {
      const pw = isDevice ? form.querySelector(`#pw-${coin}`) : null;
      const sent = await guarded(error, confirm, () => rpc("wallet.send", { ...params, dry_run: false, ...(pw ? { password: pw.value } : {}) }));
      if (pw) pw.value = "";
      if (sent) {
        result.replaceChildren(h("div", { class: "alert ok" }, sent.summary, h("span", { class: "fix" }, `Transaction ${sent.txid}`)));
        say("Sent.");
        redraw();
      }
    });
    if (preview.warnings.length) confirm.textContent = "Send anyway";
    result.replaceChildren(h("div", { class: "notice" }, preview.summary), ...preview.warnings.map((w) => h("div", { class: "alert warn", role: "alert" }, w)), h("div", { class: "actions" }, confirm));
  });
  return form;
}

// ---- history and settings

async function viewHistory() {
  const slot = h("div");
  const slotNet = h("section", { class: "nettrades" });
  page("History", h("h1", {}, "History"), h("p", { class: "lead" }, "Every swap you have made or started, newest first."), slot, slotNet);
  let lastDraw = Date.now();
  async function draw() {
    lastDraw = Date.now();
    const list = await rpc("swaps.list");
    if (!list.length) {
      slot.replaceChildren(h("div", { class: "card muted" }, "No swaps yet."));
      return;
    }
    slot.replaceChildren(
      h("ul", { class: "swaplist" }, list.map((s) => swapItem(s))),
    );
  }
  try {
    await draw();
  } catch (e) {
    slot.replaceChildren(errorBox(e));
  }
  const redraw = serial(draw);
  onChange(["swaps", "history"], () => redraw().catch(() => {}));
  every(2000, () => { if (due(lastDraw, 8000)) redraw().catch(() => {}); });
  networkTrades(slotNet);
}

/** "5 minutes ago" style text for a unix time. */
function agoText(t) {
  const s = Math.max(0, Math.floor(Date.now() / 1000 - t));
  if (s < 90) return "just now";
  if (s < 5400) return `${Math.round(s / 60)} minutes ago`;
  if (s < 129600) return `${Math.round(s / 3600)} hours ago`;
  return `${Math.round(s / 86400)} days ago`;
}

/**
 * Swaps that finished on the network. dexd checked each one against both blockchains itself: the pair, amounts and time
 * are read from the chains, never taken from whoever announced it. The same list a front end gets from `trades.recent`.
 */
function networkTrades(box) {
  const list = h("div");
  const note = h("div");
  const announce = h("input", { type: "checkbox", id: "announce" });
  const label = h("label", { for: "announce", class: "check" }, " Let others see my finished swaps in this list");
  const error = h("div");
  box.replaceChildren(
    h("h2", {}, "Recent swaps on the network"),
    h("p", { class: "muted" }, "Swaps other people completed. Each one was checked on both blockchains by this computer, so it really happened. Only the coins, the amounts and the time are shown."),
    list, error, h("div", { class: "announcerow" }, announce, label), note);
  let lastDraw = 0;
  async function draw() {
    lastDraw = Date.now();
    const v = await rpc("trades.recent", { limit: 30 });
    announce.checked = v.announcing;
    if (!v.trades.length) {
      list.replaceChildren(h("div", { class: "card muted" }, "None seen yet. When anyone's swap finishes and this computer has checked it, it appears here. This can take a few minutes after a swap."));
      return;
    }
    list.replaceChildren(h("ul", { class: "swaplist" }, v.trades.map((t) => h("li", { class: "card" },
      h("span", { class: "swaphead" },
        h("span", { class: "swappair" }, h("span", { class: "amt" }, h("span", { class: "num" }, t.base_amount), coinLabel(t.base)), h("span", { class: "arrows", "aria-label": "for" }, "⇄"), h("span", { class: "amt" }, h("span", { class: "num" }, t.quote_amount), coinLabel(t.quote))),
        h("span", { class: "muted", title: new Date(t.time * 1000).toLocaleString() }, agoText(t.time))),
      h("span", { class: "muted" }, "Checked on both blockchains"),
      worthEl(toScaled(t.base_amount) ?? 0n, t.base)))));
  }
  const redraw = serial(draw);
  redraw().catch((e) => list.replaceChildren(errorBox(e)));
  onChange(["trades"], () => redraw().catch(() => {}));
  every(30000, () => { if (due(lastDraw, 25000)) redraw().catch(() => {}); });
  announce.addEventListener("change", async () => {
    const want = announce.checked;
    const ok = await guarded(error, announce, () => rpc("trades.announce", { enabled: want }));
    if (!ok) announce.checked = !want;
    else say(want ? "Your finished swaps will be shown to others." : "Your finished swaps are no longer announced.");
  });
}

/** A QR code drawn as an SVG from the rows dexd sends ("1" dark, "0" light). */
function qrSvg(rows, label = "QR code with the pairing link", px = 240) {
  const ns = "http://www.w3.org/2000/svg";
  const q = 2, n = rows.length, size = n + 2 * q;
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", `0 0 ${size} ${size}`);
  svg.setAttribute("role", "img");
  svg.setAttribute("aria-label", label);
  svg.setAttribute("shape-rendering", "crispEdges");
  svg.setAttribute("width", String(px));
  svg.setAttribute("height", String(px));
  const bg = document.createElementNS(ns, "rect");
  for (const [k, v] of Object.entries({ width: size, height: size, fill: "#fff" })) bg.setAttribute(k, v);
  svg.append(bg);
  const path = document.createElementNS(ns, "path");
  let d = "";
  rows.forEach((row, y) => { for (let x = 0; x < row.length; x++) if (row[x] === "1") d += `M${x + q} ${y + q}h1v1h-1z`; });
  path.setAttribute("d", d);
  path.setAttribute("fill", "#000");
  svg.append(path);
  return svg;
}

/** Settings on the computer: pair a phone (QR code, then approve here) and list or remove paired devices. */
function devicesCard() {
  const box = h("div");
  const list = h("div");
  const error = h("div");
  let timer = null;
  const stop = () => { clearInterval(timer); timer = null; };
  const role = h("select", { id: "pair-role" }, h("option", { value: "full" }, "Full control (can send coins, with the password)"), h("option", { value: "view" }, "View only"));
  const start = h("button", { type: "button" }, "Pair a phone");

  async function drawList() {
    let devices;
    try { devices = await rpc("devices.list"); } catch { return; }
    list.replaceChildren(devices.length === 0 ? h("p", { class: "muted" }, "No devices are paired.") : h("table", {},
      h("thead", {}, h("tr", {}, ["Name", "Role", "Last seen", ""].map((t) => h("th", { scope: "col" }, t)))),
      h("tbody", {}, devices.map((d) => {
        const rm = h("button", { type: "button", class: "danger" }, "Remove");
        rm.addEventListener("click", async () => { rm.disabled = true; await guarded(error, rm, () => rpc("devices.revoke", { id: d.id })); drawList(); });
        return h("tr", {}, h("td", {}, d.name), h("td", {}, d.role), h("td", {}, d.last_seen ? new Date(d.last_seen * 1000).toLocaleString() : "never"), h("td", {}, rm));
      }))));
  }

  start.addEventListener("click", async () => {
    stop();
    const offer = await guarded(error, start, () => rpc("pair.start", { role: role.value }));
    if (!offer) return;
    if (!offer.qr) {
      box.replaceChildren(h("div", { class: "alert warn" }, "Phones cannot reach dexd yet.", h("span", { class: "fix" }, "Add this to dexd.toml, then restart dexd: [remote] with enabled = true.")));
      return;
    }
    const answer = h("div");
    const cancel = h("button", { type: "button", class: "secondary" }, "Cancel");
    cancel.addEventListener("click", () => { stop(); box.replaceChildren(); });
    const deadline = Date.now() + offer.expires_in_secs * 1000;
    box.replaceChildren(h("div", { class: "notice" },
      h("p", {}, "Scan this with the phone's camera. The phone will warn that the certificate is not known: that is expected, dexd made it itself. The code works once and for two minutes."),
      h("div", {}, qrSvg(offer.qr)),
      h("p", { class: "muted" }, "Or open this address on the phone: ", h("code", {}, offer.url)),
      h("p", { class: "muted" }, "Certificate fingerprint (SHA-256): ", h("code", {}, offer.fingerprint)),
      answer, h("div", { class: "actions" }, cancel)));
    say("Pairing code ready. Waiting for the phone.");
    timer = setInterval(async () => {
      if (Date.now() > deadline) { stop(); box.replaceChildren(h("div", { class: "alert warn" }, "The code ran out. Press Pair a phone for a new one.")); return; }
      let pending;
      try { pending = await rpc("pair.pending"); } catch { return; }
      if (!pending.length) return;
      stop();
      const p = pending[0];
      const yes = h("button", { type: "button" }, "Yes, pair it");
      const no = h("button", { type: "button", class: "danger" }, "No");
      yes.addEventListener("click", async () => { const ok = await guarded(error, yes, () => rpc("pair.approve", { id: p.id })); if (ok) { box.replaceChildren(h("div", { class: "alert ok" }, `${ok.name} is paired.`)); say("Device paired."); drawList(); } });
      no.addEventListener("click", async () => { await guarded(error, no, () => rpc("pair.reject", { id: p.id })); box.replaceChildren(); });
      box.replaceChildren(h("div", { class: "alert warn" }, `A device called "${p.name}" asks to be paired with the role "${p.role}". Is that your phone?`, h("div", { class: "actions" }, yes, no)));
      say("A device asks to be paired. Check the name, then approve.");
    }, 1500);
  });
  // stop polling when the page is left
  addEventListener("hashchange", stop, { once: true });
  drawList();
  return h("div", { class: "card" }, h("h2", {}, "Paired devices"),
    h("p", { class: "muted" }, "Control dexd from your phone while it is on the same network. Needs [remote] enabled in dexd.toml."),
    h("label", { for: "pair-role" }, "What the device may do"), role,
    h("div", { class: "actions" }, start), error, box, list);
}

/** Shown in Settings on a paired device: what it is, and a way to drop its login. */
function deviceCard() {
  const role = localStorage.getItem("dexd.role") || "";
  const forget = h("button", { type: "button", class: "danger" }, "Forget this device");
  forget.addEventListener("click", () => {
    localStorage.removeItem("dexd.device");
    localStorage.removeItem("dexd.role");
    token = null;
    location.reload();
  });
  return h("div", { class: "card" }, h("h2", {}, "This device"),
    h("p", {}, role ? `Paired with dexd with the role "${role}".` : "Paired with dexd."),
    h("p", { class: "muted" }, "Forgetting deletes the login from this device only. To remove the device for good, run ", h("code", {}, "dex-cli devices"), " and ", h("code", {}, "dex-cli unpair <id>"), " on the computer."),
    h("div", { class: "actions" }, forget));
}

/** Settings: whether a newer dexd exists, and a button to look now. Looking is `[update] check` in dexd.toml. */
function updatesCard() {
  const status = h("p", {});
  const error = h("div");
  const check = h("button", { type: "button", class: "secondary" }, "Check now");
  function show() {
    const u = S.update;
    if (!u) { status.textContent = "Not available from this dexd."; return; }
    const when = u.checked_at ? ` Last looked ${Math.max(0, Math.round((Date.now() / 1000 - u.checked_at) / 60))} minutes ago.` : "";
    status.textContent = u.installed ? `dexd ${u.installed} is installed: restart dexd to use it (the Restart button is at the top of the page).`
      : u.available ? `dexd ${u.latest} is available (you have ${u.current}).${when}`
      : u.latest ? `dexd ${u.current} is the newest version.${when}`
      : `dexd ${u.current}. ${u.enabled ? "It has not looked for a newer version yet." : "It does not look for updates by itself (turned off, or not on mainnet)."}${u.error ? ` Last problem: ${u.error}` : ""}`;
  }
  check.addEventListener("click", async () => {
    const v = await guarded(error, check, () => rpc("update.check"));
    if (v) { S.update = v; show(); say(v.available ? "A newer version is available." : "dexd is up to date."); }
  });
  show();
  return h("div", { class: "card" }, h("h2", {}, "Updates"), status,
    h("p", { class: "muted" }, "dexd looks on GitHub for a newer version when it starts and every 12 hours (GitHub sees this computer's internet address); turn that off with ", h("code", {}, "[update] check = false"), " in dexd.toml. Nothing is installed without your say-so, and an update is only accepted if it carries the project's signature."),
    isDevice ? null : h("div", { class: "actions" }, check), error);
}

/** Settings: switch the outside price services on or off. Off by default, because they see this computer's address. */
function pricesCard() {
  if (localStorage.getItem("dexd.role") === "view") return null; // a view-only device cannot change settings
  const box = h("input", { type: "checkbox", id: "prices-on" });
  const status = h("p", { class: "muted" });
  const error = h("div");
  let poll = null;
  const stop = () => { clearInterval(poll); poll = null; };
  function show() {
    box.checked = S.prices.enabled;
    status.textContent = !S.prices.enabled ? "Off: no values are shown, and dexd talks to no price service."
      : !Object.keys(S.prices.by).length ? "On. Asking for prices… this takes a few seconds."
      : `On. Prices read ${Math.max(0, Math.round((Date.now() / 1000 - S.prices.asOf) / 60))} minutes ago, and read again every 10 minutes.`;
  }
  async function load() {
    S.prices = readPrices(await rpc("prices.get"));
    show();
  }
  box.addEventListener("change", async () => {
    stop();
    const want = box.checked;
    const v = await guarded(error, box, () => rpc("prices.enable", { enabled: want }));
    if (!v) { box.checked = !want; return; }
    S.prices = readPrices(v);
    show();
    say(want ? "Values are switched on." : "Values are switched off.");
    if (want) {
      let tries = 0;
      poll = setInterval(async () => {
        if (++tries > 15 || Object.keys(S.prices.by).length) return stop();
        await load().catch(() => {});
      }, 3000);
    }
  });
  addEventListener("hashchange", stop, { once: true });
  show();
  return h("div", { class: "card" }, h("h2", {}, "Approximate values"),
    h("p", {}, "Show roughly what amounts are worth in US dollars and in BTC, next to your balances, offers and the order book."),
    h("div", { class: "announcerow" }, box, h("label", { for: "prices-on", class: "check" }, " Show approximate values")),
    h("p", { class: "muted" }, "When on, dexd asks two public sites (api.coingecko.com and api.coinpaprika.com) for prices every 10 minutes. They can see this computer's internet address and the names of the coins dexd follows; they learn nothing about your wallet, offers or amounts. The values are only a guide for you: they are never used to make an offer, accept one or run a swap. Small coins trade very little, so treat them as rough."),
    status, error);
}

/** Keeping offers open across a restart: unlock at the start, and start at login. Both are off until chosen. */
function stayOpenCard() {
  const card = h("div", { class: "card" });
  const error = h("div");
  const body = h("div");
  card.append(h("h2", {}, "Keep my offers open"), h("p", { class: "muted" }, "People can only take your offers while dexd runs and your wallet is unlocked. These help after a restart or a power cut."), body, error);
  async function draw() {
    const [w, info] = await Promise.all([rpc("wallet.status"), rpc("node.info")]);
    const auto = h("input", { type: "checkbox", id: "autounlock" });
    auto.checked = w.auto_unlock;
    const ask = h("form", { hidden: true, autocomplete: "off" },
      h("div", { class: "alert warn" }, "Anyone who can use this computer while you are logged in could then spend your coins, without your password. Use it only on a computer that is yours alone."),
      field("autopw", "Wallet password", { type: "password", required: true, autocomplete: "current-password" }),
      h("div", { class: "actions" }, h("button", { type: "submit" }, "Unlock it by itself from now on")));
    auto.addEventListener("change", async () => {
      error.replaceChildren();
      if (auto.checked && !w.auto_unlock) {
        ask.hidden = false;
        ask.querySelector("#autopw").focus();
        return;
      }
      ask.hidden = true;
      if (w.auto_unlock) {
        const msg = await guarded(error, auto, () => rpc("wallet.auto_unlock_off"));
        if (msg) say(msg);
        await draw();
      }
    });
    ask.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const pw = ask.querySelector("#autopw");
      const msg = await guarded(error, ask.querySelector("button"), () => rpc("wallet.auto_unlock_on", { password: pw.value }));
      pw.value = "";
      if (msg) { say(msg); await draw(); }
    });
    const login = h("input", { type: "checkbox", id: "atlogin" });
    login.checked = Boolean(info.starts_at_login);
    login.addEventListener("change", async () => {
      const msg = await guarded(error, login, () => rpc("node.start_at_login", { on: login.checked }));
      if (msg) say(msg);
      await draw();
    });
    body.replaceChildren(
      w.exists ? h("label", { class: "check", for: "autounlock" }, auto, " Unlock my wallet when dexd starts") : "",
      ask,
      info.starts_at_login === null ? "" : h("label", { class: "check", for: "atlogin" }, login, " Start dexd when I log in to this computer"));
  }
  draw().catch((e) => error.replaceChildren(errorBox(e)));
  return card;
}

/** Why others cannot connect directly and what to do. The page is redrawn every few seconds, so it remembers being open. */
let reachOpen = false;
function reachHelp(reach) {
  if (!reach.reason) return null;
  const box = h("details", {}, h("summary", {}, "How to be reached directly"), h("p", {}, reach.reason), reach.steps.length ? h("ol", {}, reach.steps.map((s) => h("li", {}, s))) : null);
  box.open = reachOpen;
  box.addEventListener("toggle", () => { reachOpen = box.open; });
  return box;
}

async function viewSettings() {
  const slot = h("div");
  page("Settings", h("h1", {}, "Settings"), h("p", { class: "lead" }, "How dexd is running. Most things are changed in dexd.toml; prices can be switched here."), slot, isDevice ? null : stayOpenCard(), updatesCard(), pricesCard(), isDevice ? null : devicesCard());
  let lastDraw = Date.now();
  async function draw() {
    lastDraw = Date.now();
    const [info, coins, net, balances] = await Promise.all([rpc("node.info"), rpc("coins.list"), rpc("net.info").catch(() => null), rpc("wallet.balance").catch(() => [])]);
    const scanOf = Object.fromEntries(balances.map((b) => [b.coin, b]));
    slot.replaceChildren(
      isDevice ? deviceCard() : null,
      h("div", { class: "card" }, h("h2", {}, "dexd"), h("dl", { class: "kv" },
        h("dt", {}, "Version"), h("dd", {}, info.version),
        h("dt", {}, "Network"), h("dd", {}, info.network === "mainnet" ? "mainnet (real coins)" : `${info.network} (test coins)`),
        h("dt", {}, "Data folder"), h("dd", {}, h("code", {}, info.data_dir)),
        h("dt", {}, "Running for"), h("dd", {}, `${Math.floor(info.uptime_secs / 3600)} h ${Math.floor((info.uptime_secs % 3600) / 60)} min`),
        h("dt", {}, "This computer's clock"), h("dd", {}, info.clock_warning ? h("span", { class: "tag bad" }, "wrong") : info.clock_offset_secs == null ? "not checked yet (needs three coin peers)" : `in step with ${info.clock_peers} other computers`),
      )),
      h("div", { class: "card" }, h("h2", {}, "Coins"), h("table", {},
        h("thead", {}, h("tr", {}, ["Coin", "State", "Peers", "Height", "Notes"].map((t) => h("th", { scope: "col" }, t)))),
        h("tbody", {}, coins.filter((c) => c.enabled).map((c) => h("tr", {},
          h("td", {}, coinLabel(c.coin)),
          h("td", {}, stateBadge(coinState(c, scanOf[c.coin]))),
          h("td", { class: "num" }, String(c.peers)),
          h("td", { class: "num" }, `${c.verified_height} / ${c.peer_height}`),
          h("td", {}, c.swaps_paused ? h("span", { class: "tag bad" }, "swaps paused") : null, c.warnings.join(" ")),
        ))),
      )),
      net ? h("div", { class: "card" }, h("h2", {}, "Peer network"), h("dl", { class: "kv" },
        h("dt", {}, "Connected to"), h("dd", {}, `${net.peers.length} other dexd ${net.peers.length === 1 ? "instance" : "instances"}`),
        h("dt", {}, "Known peers"), h("dd", {}, String(net.known_peers)),
        h("dt", {}, "Direct connections"), h("dd", {}, h("span", { class: net.reach.state === "direct" ? "tag ok" : "tag" }, { direct: "yes", relay: "through a relay", none: "no", checking: "checking" }[net.reach.state] ?? net.reach.state)),
        h("dt", {}, "Your peer id"), h("dd", {}, h("code", {}, net.peer_id)),
      ), h("p", { class: "muted" }, net.reach.summary), reachHelp(net.reach)) : null,
    );
  }
  try {
    await draw();
  } catch (e) {
    slot.replaceChildren(errorBox(e));
  }
  const redraw = serial(draw);
  onChange(["coins", "network", "wallet"], () => redraw().catch(() => {}));
  every(2000, () => { if (due(lastDraw, 10000)) redraw().catch(() => {}); }); // "running for" counts minutes
}

// ---- people: who is behind an offer, and your own ID

async function viewPeople() {
  const mine = h("div", { class: "card" });
  const error = h("div");
  const list = h("div");
  const only = h("input", { type: "checkbox", id: "only-saved" });
  const add = h("form", { autocomplete: "off" },
    h("div", { class: "row" }, field("who-code", "Their code", { required: true, spellcheck: "false", placeholder: "K7QF-2M9X-4TRB-8WHC" }), field("who-new", "Name", { required: true, maxlength: "40" }, "(only you see it)")),
    h("div", { class: "actions" }, h("button", { type: "submit" }, "Save this person")));
  page("People", h("h1", {}, "People"),
    h("p", { class: "lead" }, "Every offer is signed by the dexd that made it. Save the codes of people you know, and you will see when an offer is theirs."),
    mine,
    h("div", { class: "card" }, h("h2", {}, "People you know"), list, h("h3", {}, "Save someone"),
      h("p", { class: "muted" }, "Ask for their code in a way you trust, such as a message from them. A name that someone gives themselves proves nothing, so dexd never shows you one."),
      add, error,
      h("label", { class: "check", for: "only-saved" }, only, h("span", {}, "Only show and use offers from people I saved")),
      h("p", { class: "muted" }, "Anyone can still take the offers you make. Your coins are protected in every swap, with a stranger or a friend.")),
    isDevice ? null : idCard());
  let view = null;
  function draw() {
    const copy = h("button", { type: "button", class: "secondary" }, "Copy");
    const code = h("div", { class: "addr mycode", id: "my-code" }, view.code ?? "");
    copy.addEventListener("click", () => copyText(view.code, code, copy));
    mine.replaceChildren(h("h2", {}, "Your code"), ...(view.code
      ? [code, h("div", { class: "actions" }, copy), h("p", { class: "muted" }, "Give it to people who swap with you. It says which offers are yours, and holds no secret. A dexd on another computer or phone has a code of its own.")]
      : [h("p", { class: "muted" }, "The peer network is switched off in dexd.toml, so this dexd has none.")]));
    only.checked = view.only_saved;
    list.replaceChildren(view.people.length === 0 ? h("p", { class: "muted" }, "You have not saved anyone yet.") : h("ul", { class: "hm-list" }, view.people.map((p) => {
      const name = h("button", { type: "button", class: "secondary small" }, p.name ? "Rename" : "Save");
      name.addEventListener("click", async () => { if (await askName(p.code, p.name ?? "")) await load(); });
      const rm = p.name ? h("button", { type: "button", class: "secondary small", "aria-label": `Remove ${p.name}` }, "Remove") : null;
      rm?.addEventListener("click", async () => { await guarded(error, rm, () => rpc("people.remove", { code: p.code })); await load(); });
      return h("li", { class: "hm-route" },
        h("span", { class: "hm-route-text" }, who(p), p.name ? h("small", { class: "muted" }, h("code", {}, p.code)) : h("small", { class: "muted" }, "Not saved")), h("span", { class: "pair" }, name, rm));
    })));
  }
  async function load() {
    try {
      view = await rpc("people.list");
      draw();
    } catch (e) {
      list.replaceChildren(errorBox(e));
    }
  }
  add.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const [code, name] = [add.querySelector("#who-code"), add.querySelector("#who-new")];
    const saved = await guarded(error, add.querySelector("button"), () => rpc("people.save", { code: code.value, name: name.value }));
    if (saved) { say(`${saved.name} is saved.`); code.value = name.value = ""; await load(); }
  });
  only.addEventListener("change", async () => { await guarded(error, only, () => rpc("people.only_saved", { enabled: only.checked })); await load(); });
  onChange(["swaps"], () => load());
  await load();
}

/** A backup of this dexd's ID, and taking one back. */
function idCard() {
  const error = h("div");
  const made = h("div");
  const save = h("form", { autocomplete: "off" },
    field("id-pw", "Password for the backup", { type: "password", required: true, minlength: "8", autocomplete: "new-password" }, "(at least 8 characters)"),
    field("id-pw2", "The same password again", { type: "password", required: true, autocomplete: "new-password" }),
    h("div", { class: "actions" }, h("button", { type: "submit" }, "Make the backup")));
  save.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const [a, b] = [save.querySelector("#id-pw"), save.querySelector("#id-pw2")];
    made.replaceChildren();
    if (a.value !== b.value) return error.replaceChildren(h("div", { class: "alert bad", role: "alert" }, "The two passwords are not the same."));
    const r = await guarded(error, save.querySelector("button"), () => rpc("people.id_backup", { password: a.value }));
    if (!r) return;
    a.value = b.value = "";
    const text = `The dexd ID ${r.code}, encrypted with the password you chose. This is not your wallet: keep your recovery words too.\n${r.backup}\n`;
    const link = h("a", { class: "button", href: URL.createObjectURL(new Blob([text], { type: "text/plain" })), download: `dexd-id-${r.code}.txt` }, "Save the file");
    const shown = h("div", { class: "addr" }, r.backup);
    const copy = h("button", { type: "button", class: "secondary" }, "Copy it instead");
    copy.addEventListener("click", () => copyText(r.backup, shown, copy));
    made.replaceChildren(h("div", { class: "alert ok" }, "Your backup is ready. Keep it, and its password, somewhere other than this computer."), shown, h("div", { class: "actions" }, link, copy));
    say("Your backup is ready.");
  });
  const error2 = h("div");
  const text = h("textarea", { id: "id-text", rows: "4", required: true, spellcheck: "false" });
  const file = h("input", { type: "file", id: "id-file", accept: ".txt,text/plain" });
  file.addEventListener("change", async () => { if (file.files[0] && file.files[0].size < 100000) text.value = await file.files[0].text(); });
  const back = h("form", { autocomplete: "off" },
    h("div", { class: "alert warn" }, "Never use one ID on two computers at the same time: other people would reach only one of them. dexd restarts, and the ID you have now is kept in its data folder."),
    h("label", { for: "id-file" }, "The file with the backup"), file,
    h("label", { for: "id-text" }, "Or paste it here"), text,
    field("id-back-pw", "The backup's password", { type: "password", required: true, autocomplete: "off" }), error2,
    h("div", { class: "actions" }, h("button", { type: "submit" }, "Use this ID and restart dexd")));
  const card = h("div", { class: "card" }, h("h2", {}, "Keep your ID"),
    h("p", { class: "muted" }, "Your recovery words bring back your coins, but not your ID. Without this backup you are a stranger to everyone after dexd is installed again. The backup holds no coins."),
    save, error, made,
    h("details", {}, h("summary", {}, "Use an ID from a backup"), back));
  back.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const pw = back.querySelector("#id-back-pw");
    const code = await guarded(error2, back.querySelector("button"), () => rpc("people.id_restore", { backup: text.value, password: pw.value }));
    pw.value = "";
    if (code) {
      card.replaceChildren(h("div", { class: "alert ok" }, h("strong", {}, `Your ID is ${code}. dexd is restarting. `), "This page stops working now. If dexd was started from a terminal on this computer a new page opens by itself; otherwise run ", h("code", {}, "dex-cli ui"), "."));
      say("Your ID was restored. dexd is restarting.");
    }
  });
  return card;
}

// ---- offers (the maker side)

/** Exact decimal text to scaled integer (8 decimals), or null if it is not a plain positive decimal. */
function toScaled(text) {
  const m = text.trim().match(/^(\d+)(?:\.(\d{1,8}))?$/);
  if (!m) return null;
  return BigInt(m[1]) * 100000000n + BigInt((m[2] ?? "").padEnd(8, "0"));
}

function fmtScaled(v) {
  const s = v.toString().padStart(9, "0");
  const frac = s.slice(-8).replace(/0+$/, "");
  return frac ? `${s.slice(0, -8)}.${frac}` : s.slice(0, -8);
}

/** A price written without trailing zeros: "116.82500000" becomes "116.825". Nothing is rounded, so it never hides a difference. */
function plainPrice(text) {
  const v = toScaled(text);
  return v == null ? text : fmtScaled(v);
}

/**
 * A price tidied for a SUGGESTION only (never for a price that is published or shown from the book): 100 or more
 * is a whole number, 1 to 100 has 2 decimals, below 1 keeps 4 significant digits (so a small price never becomes 0).
 */
function tidyPrice(text) {
  const v = toScaled(text);
  if (v == null || v <= 0n) return text;
  const ONE = 100000000n;
  let r;
  if (v >= 100n * ONE) r = ((v + ONE / 2n) / ONE) * ONE;
  else if (v >= ONE) r = ((v + 500000n) / 1000000n) * 1000000n;
  else {
    const digits = v.toString().length; // v has no leading zeros here
    const f = 10n ** BigInt(Math.max(0, digits - 4));
    r = ((v + f / 2n) / f) * f;
  }
  return r > 0n ? fmtScaled(r) : text;
}

function pairsOf(names) {
  const sorted = [...names].sort();
  const out = [];
  for (let i = 0; i < sorted.length; i++) for (let j = i + 1; j < sorted.length; j++) out.push(`${sorted[i]}-${sorted[j]}`);
  return out;
}

/** What an amount of the first coin comes to in the second coin at a price (both as display text), rounded down to 8 decimals. null if either is not a number. */
function quoteTotal(amountText, priceText) {
  const x = toScaled(amountText), y = toScaled(priceText);
  return x === null || y === null ? null : fmtScaled((x * y) / 100000000n);
}

/**
 * Cancelling needs a second press within eight seconds, so a stray tap does not remove an offer. The first press says what
 * a cancel does (and does not do), in a live region so a screen reader hears it too.
 */
function cancelButton(o, onCancel) {
  let timer = null, clear = null;
  const note = h("span", { class: "cancel-note", role: "status" });
  const b = h("button", { type: "button", class: "danger", "aria-label": `Cancel offer: ${o.summary}` }, "Cancel");
  const reset = (text) => {
    timer = null;
    b.textContent = "Cancel";
    b.setAttribute("aria-label", `Cancel offer: ${o.summary}`);
    note.textContent = text;
    clearTimeout(clear);
    if (text) clear = setTimeout(() => { note.textContent = ""; }, 3000);
  };
  b.addEventListener("click", () => {
    if (timer === null) {
      clearTimeout(clear);
      b.textContent = "Yes, cancel it";
      b.setAttribute("aria-label", `Confirm: cancel offer ${o.summary}`);
      note.textContent = "This removes the offer. Your coins stay in your wallet, and a swap that has already started carries on.";
      timer = setTimeout(() => reset("Not cancelled."), 8000);
      return;
    }
    clearTimeout(timer);
    timer = null;
    note.textContent = "Cancelling…";
    onCancel();
  });
  return h("div", { class: "cancelwrap" }, note, b);
}

function offerRow(o, onCancel) {
  const [base, quote] = o.pair.split("-");
  const amount = fmtUnits(o.base_amount_units, base);
  const total = quoteTotal(amount, o.price);
  const baseText = `${amount} ${base}`;
  const quoteText = total === null ? "" : `${total} ${quote}`;
  // selling gives the first coin and gets the second; buying is the other way round. Both amounts are shown, so the
  // row reads the same whichever way the offer goes.
  const [give, get] = o.side === "sell" ? [baseText, quoteText] : [quoteText, baseText];
  const cell = (label, content, cls) => h("td", { "data-label": label, class: cls || null }, content);
  // a part-filled offer says how much of it has gone: the amounts in the row are what is left
  const made = o.original_base_amount_units, left = o.base_amount_units;
  const taken = o.own && made > left
    ? h("span", { class: "sub" }, `${fmtUnits(made - left, base)} of ${fmtUnits(made, base)} ${base} taken. The amounts here are what is left.`)
    : null;
  const parts = o.own ? h("span", { class: "sub" }, o.min_base_amount_units < left ? `Can be taken in parts, from ${fmtUnits(o.min_base_amount_units, base)} ${base}.` : "Must be taken whole.") : null;
  const paused = o.own && o.until_cancelled && !o.live;
  const status = paused ? h("span", { class: "tag warn" }, "Paused")
    : o.own && o.until_cancelled ? "Open until you cancel" : `Open until ${when(o.expires_at)}`;
  return h("tr", {},
    cell("Offer", [h("strong", {}, `${o.side === "sell" ? "Selling" : "Buying"} ${base}`), h("span", { class: "muted" }, ` for ${quote}`), taken, parts], "kind"),
    cell("You give", groupText(give), "num"),
    cell("You get", groupText(get), "num"),
    cell("Price", groupText(`${plainPrice(o.price)} ${quote} per ${base}`), "num"),
    cell("Status", status),
    cell("", onCancel ? cancelButton(o, onCancel) : o.own ? h("span", { class: "tag" }, "yours") : null, "act"),
  );
}

// ---------------------------------------------------------------- markets (one page to look, buy, sell and offer)

// Hidden since 2026-12-22: Swap replaces it. To bring it back set this to true and remove `hidden` from its link in
// index.html.
const SHOW_MARKETS = false;
// what the Swap page should start with, set by a link or button that leads there
let swapStart = null;
// the coin whose receiving address the Wallet page should open on
let walletReceive = null;
// the coin whose offers Home shows under "Available now" (null: all of them)
let homeCoin = null;
/** A link to where offers are made and taken. `mode` is what the Swap page opens on. */
function tradeLink(label, cls, mode = "now") {
  return h("a", { class: cls, href: SHOW_MARKETS ? "#/markets" : "#/swap", onclick: () => { swapStart = SHOW_MARKETS ? null : { mode }; } }, label);
}

/** How many offers a book has on both sides, yours too: the full count from dexd, not just the rows it lists. */
const countOf = (v) => (v.ask_count ?? v.asks.length) + (v.bid_count ?? v.bids.length);

/** Display only: an amount cut short to read at a glance, never rounded up ("1,234,567.89" becomes "1,234,567"). */
function roughUnits(units, coin) {
  const [whole, frac = ""] = fmtUnits(units, coin).split(".");
  const keep = whole.length >= 4 ? 0 : whole !== "0" ? 2 : 6;
  const f = frac.slice(0, keep).replace(/0+$/, "");
  // below the shortened digits there is still something (a tiny amount): show it whole rather than as zero
  const rest = frac.replace(/0+$/, "");
  return groupText(f ? `${whole}.${f}` : whole === "0" && rest ? `0.${rest}` : whole);
}

const MARKET_KEY = "dexd.market";

/** The gap between the best sell price and the best buy price, as text like "5.56%", or null when it cannot be told. */
function spreadText(ask, bid) {
  const x = ask && toScaled(ask.price), y = bid && toScaled(bid.price);
  if (!x || !y || x <= 0n || x < y) return null;
  const hundredths = ((x - y) * 10000n) / x;
  return `${hundredths / 100n}.${String(hundredths % 100n).padStart(2, "0")}%`;
}

async function viewMarkets() {
  const names = coinNames();
  const pairs = pairsOf(names);
  if (!pairs.length) {
    page("Markets", h("h1", {}, "Markets"), h("div", { class: "alert warn" }, "dexd follows fewer than two coins, so there is nothing to trade. Turn on more coins in Settings."));
    return;
  }
  const pairsFor = (c) => pairs.filter((p) => p.split("-").includes(c));
  let sel = { coin: names[0], pair: pairsFor(names[0])[0] };
  let chosen = false; // the person has picked a pair (now or on an earlier visit): leave it alone
  try {
    const m = JSON.parse(localStorage.getItem(MARKET_KEY) || "null");
    if (m && names.includes(m.coin) && pairsFor(m.coin).includes(m.pair)) { sel = { coin: m.coin, pair: m.pair }; chosen = true; }
  } catch {}
  // `get` is the coin the person is after ("Get X"): the other coin of the pair is then the one they give.
  const choose = (coin, pair, get) => {
    chosen = true;
    const mine = pairsFor(coin);
    // with no pair asked for, prefer the one that holds the coin being given (Sell RDD, then LTC: LTC / RDD)
    const wanted = pair && mine.includes(pair) ? pair : (give && give !== coin && mine.find((p) => p.split("-").includes(give))) || mine[0];
    sel = { coin, pair: wanted };
    if (get) { const [a, b] = wanted.split("-"); give = get === a ? b : a; }
    applyGive();
    try { localStorage.setItem(MARKET_KEY, JSON.stringify(sel)); } catch {}
    typedPrice = false; price.value = ""; suggested = null;
    offerError.replaceChildren();
    drawAll();
    loadSuggestion();
  };

  const books = new Map(); // pair -> its book, as last read
  let mineList = []; // the person's own offers, as last read
  let peerCount = null; // other dexds this one is connected to (null: not known)
  const held = {}; // coin -> spendable balance text
  let suggested = null; // { pair, price, basis }
  let least = null; // { pair, base, quote }: the least a trade of each coin may be, in smallest units (0: no limit)
  let typedPrice = false;
  let side = "sell";
  let give = null; // the coin the person gives: kept when the pair changes, so the side follows it (not the other way round)
  // Puts the side on whichever side of the pair gives `give` (when the pair has it).
  function applyGive() {
    if (!give) return;
    const [a, b] = sel.pair.split("-");
    if (give === a) side = "sell";
    else if (give === b) side = "buy";
  }

  // ---- the make-an-offer panel
  const offerError = h("div");
  const preview = h("div", { "aria-live": "polite" });
  const suggestion = h("div", { "aria-live": "polite" });
  const amount = h("input", { id: "of-amount", inputmode: "decimal", autocomplete: "off", placeholder: "0.0", required: true });
  const price = h("input", { id: "of-price", inputmode: "decimal", autocomplete: "off", placeholder: "0.0", required: true });
  const leastNote = h("div", { class: "least", "aria-live": "polite" });
  const sideNote = h("p", { class: "muted sidenote", "aria-live": "polite" });
  const minimum = h("input", { id: "of-min", inputmode: "decimal", autocomplete: "off", placeholder: "all of it" });
  const amountLabel = h("label", { for: "of-amount" });
  const priceLabel = h("label", { for: "of-price" });
  const sellBtn = h("button", { type: "button", class: "seg sell", onclick: () => { side = "sell"; give = sel.pair.split("-")[0]; offerError.replaceChildren(); offerWords(); } });
  const buyBtn = h("button", { type: "button", class: "seg buy", onclick: () => { side = "buy"; give = sel.pair.split("-")[1]; offerError.replaceChildren(); offerWords(); } });
  const publish = h("button", { type: "submit" }, "Publish offer");
  try {
    const last = JSON.parse(localStorage.getItem("dexd.lastoffer") || "null");
    if (last && (last.side === "sell" || last.side === "buy")) {
      side = last.side;
      const lp = typeof last.pair === "string" ? last.pair.split("-") : [];
      give = lp.length === 2 ? lp[last.side === "sell" ? 0 : 1] : null;
    }
  } catch {}
  applyGive(); // the pair on screen may not be the one the last offer was on

  // ---- how much to offer: 25 / 50 / 75 / 100 % of what can be given, and a slider
  let offerable = null; // { pair, base, quote }: the most of each coin a new offer may give, scaled by 10^8 (null: not known)
  let fromSlider = false;
  const pctButtons = [25, 50, 75, 100].map((p) => h("button", { type: "button", class: "secondary small", onclick: () => setShare(p, false) }, `${p}%`));
  const slider = h("input", { type: "range", min: "0", max: "100", step: "1", value: "0", "aria-label": "How much of your coins to offer, in percent" });
  const shareNote = h("div", { class: "muted shares-note", "aria-live": "polite" });
  const shares = h("div", { class: "shares" }, h("div", { class: "pcts", role: "group", "aria-label": "Offer a share of your coins" }, pctButtons), slider, shareNote);
  const scaleUnits = (units, coin) => units * 10n ** BigInt(8 - (DECIMALS[coin] ?? 8));
  /** The most of the coin being given that a new offer may give, scaled by 10^8 (null: not known). */
  function giveMax() {
    if (!offerable || offerable.pair !== sel.pair) return null;
    return side === "sell" ? offerable.base : offerable.quote;
  }
  /** What the base-coin amount costs of the coin given, scaled (null without a price when buying). */
  function costOf(x) {
    if (side === "sell") return x;
    const y = toScaled(price.value);
    return y ? (x * y + 99999999n) / 100000000n : null;
  }
  /** Puts `p` percent of the most that can be given into the amount field. */
  function setShare(p, viaSlider) {
    const max = giveMax();
    if (max === null) return;
    const [a] = sel.pair.split("-");
    let x;
    if (side === "sell") x = (max * BigInt(p)) / 100n;
    else {
      const y = toScaled(price.value);
      if (!y) return;
      x = (((max * BigInt(p)) / 100n) * 100000000n) / y;
    }
    const step = 10n ** BigInt(8 - (DECIMALS[a] ?? 8)); // not finer than the coin has
    x -= x % step;
    amount.value = x > 0n ? fmtScaled(x) : "";
    offerError.replaceChildren();
    fromSlider = viaSlider; // while the slider is being dragged it is left where the hand put it
    offerWords();
    fromSlider = false;
  }
  slider.addEventListener("input", () => setShare(Number(slider.value), true));
  /** Brings the buttons, slider and note in line with the amount typed and what can be given. */
  function showShares() {
    const [a, b] = sel.pair.split("-");
    const give = side === "sell" ? a : b;
    const max = giveMax();
    shares.dataset.side = side;
    const x = toScaled(amount.value);
    const cost = x ? costOf(x) : null;
    const usable = max !== null && max > 0n && (side === "sell" || toScaled(price.value));
    for (const el of [...pctButtons, slider]) el.disabled = !usable;
    let pct = null;
    if (usable && cost !== null) pct = cost >= max ? 100 : Number((cost * 200n + max) / (2n * max));
    if (!fromSlider) slider.value = String(pct ?? 0);
    const within = cost !== null && max !== null && cost <= max; // an amount over the most is not "100%"
    pctButtons.forEach((el, i) => el.setAttribute("aria-pressed", String(within && pct === [25, 50, 75, 100][i])));
    if (max === null) shareNote.replaceChildren("Unlock your wallet to choose a share of your coins.");
    else if (max === 0n) shareNote.replaceChildren(`No ${give} is free to offer: your other offers and the network fee take what the wallet holds.`);
    else if (!usable) shareNote.replaceChildren("Fill in a price first: the amount is worked out from it.");
    else {
      const whole = `${groupText(fmtScaled(max))} ${give}`;
      if (cost === null || cost === 0n) shareNote.replaceChildren(`100% is ${whole}: all of your free ${give} except the network fee of locking it.`);
      else {
        const shown = pct === 0 ? "less than 1%" : `${pct}%`;
        const about = side === "sell" ? "" : "about ";
        if (cost > max) shareNote.replaceChildren(h("strong", {}, `${about}${groupText(fmtScaled(cost))} ${give}`), ` is more than the ${whole} you can offer.`);
        else shareNote.replaceChildren(h("strong", {}, `${about}${groupText(fmtScaled(cost))} ${give}`), ` is ${shown} of the ${whole} you can offer (your free ${give}, less the network fee of locking it).`);
      }
    }
  }
  async function loadOfferable() {
    const pair = sel.pair;
    try {
      const view = await rpc("book.get", { pair, depth: 1 });
      if (pair !== sel.pair) return;
      const [a, b] = pair.split("-");
      const one = (u, c) => (u === null || u === undefined ? null : scaleUnits(BigInt(u), c));
      offerable = { pair, base: one(view.offerable_base_units, a), quote: one(view.offerable_quote_units, b) };
    } catch {
      offerable = null;
    }
    offerWords();
  }

  // What the person holds of the coin they give (whichever side they are on). Offers do not lock coins, but dexd refuses
  // offers that together give more than the wallet holds: say what is free.
  function haveNote(a) {
    if (held[a] === undefined) return null;
    const total = toScaled(held[a]);
    if (total === null) return null;
    let promised = 0n;
    for (const o of mineList) {
      const [base, quote] = o.pair.split("-");
      const amt = toScaled(fmtUnits(o.base_amount_units, base));
      if (amt === null) continue;
      if (o.side === "sell" && base === a) promised += amt;
      else if (o.side === "buy" && quote === a) {
        const y = toScaled(String(o.price));
        if (y !== null) promised += (amt * y + 99999999n) / 100000000n;
      }
    }
    const free = total > promised ? total - promised : 0n;
    return ` You have ${groupText(held[a])} ${a}` + (promised > 0n ? ` (${groupText(fmtScaled(promised))} already offered, ${groupText(fmtScaled(free))} free).` : ".");
  }
  function offerWords() {
    const [a, b] = sel.pair.split("-");
    sellBtn.textContent = `Sell ${a}`;
    buyBtn.textContent = `Buy ${a}`;
    const give = side === "sell" ? a : b;
    sideNote.replaceChildren("You give ", h("strong", {}, give), " and get ", h("strong", {}, side === "sell" ? b : a), ".", haveNote(give));
    sellBtn.setAttribute("aria-pressed", String(side === "sell"));
    buyBtn.setAttribute("aria-pressed", String(side === "buy"));
    sellBtn.classList.toggle("on", side === "sell");
    buyBtn.classList.toggle("on", side === "buy");
    amountLabel.replaceChildren("Amount (", coinLabel(a), ")");
    priceLabel.replaceChildren("Price (", coinLabel(b), " per ", coinLabel(a), ")");
    const x = toScaled(amount.value), y = toScaled(price.value);
    if (x && y) {
      const t = (x * y) / 100000000n;
      const give = side === "sell" ? `${amount.value.trim()} ${a}` : `about ${fmtScaled(t)} ${b}`;
      const get = side === "sell" ? `about ${fmtScaled(t)} ${b}` : `${amount.value.trim()} ${a}`;
      preview.replaceChildren(h("div", { class: "notice" }, "If someone takes all of it: you give ", h("strong", {}, give), " and receive ", h("strong", {}, get), ", less the network fee for collecting it.", h("div", { class: "worthline" }, worthEl(side === "sell" ? t : x, side === "sell" ? b : a))));
    } else {
      preview.replaceChildren();
    }
    showLeast();
    showShares();
  }
  /** How little an offer may be, so that network fees (the same whatever the size) stay under a tenth of it. */
  function showLeast() {
    if (!least || least.pair !== sel.pair || (least.base === 0n && least.quote === 0n)) {
      leastNote.replaceChildren();
      return;
    }
    const [a, b] = sel.pair.split("-");
    const scale = (units, coin) => units * 10n ** BigInt(8 - (DECIMALS[coin] ?? 8));
    const lb = scale(least.base, a), lq = scale(least.quote, b);
    const y = toScaled(price.value);
    // the second coin's own least, at this price, in the first coin (rounded up)
    const fromQuote = y ? (lq * 100000000n + y - 1n) / y : 0n;
    const need = lb > fromQuote ? lb : fromQuote;
    const mine = toScaled(minimum.value.trim() || amount.value.trim());
    const short = mine !== null && mine > 0n && mine < need;
    const why = "Network fees are the same whatever the size of a swap, so anything smaller would lose more than a tenth of itself to them.";
    const leastText = h("strong", {}, `${groupText(fmtScaled(need))} ${a}`);
    // the explanation is only in the way when it is needed: as a warning when the offer is too small, otherwise behind "Why?"
    leastNote.replaceChildren(short
      ? h("div", { class: "alert warn" }, `Too small. The least an offer (or its smallest part) may be is ${y ? "" : "at least "}`, leastText, `. ${why}`)
      : h("div", { class: "muted" }, `Smallest an offer (or its smallest part) may be: ${y ? "" : "at least "}`, leastText, ". ", h("details", { class: "why" }, h("summary", {}, "Why?"), h("p", {}, why))));
  }
  function showSuggestion() {
    const [a, b] = sel.pair.split("-");
    if (!suggested || suggested.pair !== sel.pair) {
      suggestion.replaceChildren(h("p", { class: "muted" }, "Nobody else has offered on this pair yet, so there is no price to suggest. Check a price on an exchange or a price site first."));
      return;
    }
    const mid = toScaled(suggested.price), mine = toScaled(price.value);
    const warn = [];
    if (mid && mine && mid > 0n) {
      const diff = mine > mid ? mine - mid : mid - mine;
      if (diff * 10n > mid) {
        const pct = (diff * 100n) / mid;
        warn.push(h("div", { class: "alert warn" }, `Your price is ${pct >= 1000n ? "more than 10 times" : `about ${pct}%`} ${mine > mid ? "above" : "below"} the suggested one.`, h("span", { class: "fix" }, mine > mid ? `People can buy ${a} more cheaply elsewhere, so this offer may not be taken.` : `You may be selling ${a} for less than it is offered for. Check the price before you publish.`)));
      }
    }
    const use = h("button", { type: "button", class: "secondary small" }, "Use this price");
    use.addEventListener("click", () => { price.value = suggested.price; typedPrice = false; offerWords(); showSuggestion(); });
    const filled = !typedPrice && price.value.trim() === suggested.price;
    suggestion.replaceChildren(
      h("p", { class: "muted" }, `Suggested: ${groupText(suggested.price)} ${b} per ${a}. `, filled ? "Filled in for you; change it if you like. " : null),
      price.value.trim() === suggested.price ? null : use,
      h("details", { class: "why" }, h("summary", {}, "Where this price comes from"), h("p", { class: "muted" }, "How it was worked out: ", suggested.basis, ". Only a starting point, not advice. ", suggested.source === "outside" ? "Small coins trade very little, so check it." : null)),
      warn);
  }
  async function loadSuggestion() {
    const pair = sel.pair;
    try {
      const view = await rpc("book.get", { pair, depth: 1 });
      if (pair !== sel.pair) return;
      suggested = view.suggested_price ? { pair, price: tidyPrice(view.suggested_price), basis: view.suggested_basis, source: view.suggested_source } : null;
      least = { pair, base: BigInt(view.least_base_units ?? 0), quote: BigInt(view.least_quote_units ?? 0) };
    } catch {
      suggested = null;
      least = null;
    }
    if (suggested && !typedPrice) price.value = suggested.price;
    offerWords();
    showSuggestion();
    loadOfferable();
  }
  price.addEventListener("input", () => { typedPrice = true; showSuggestion(); });
  for (const el of [amount, price, minimum]) el.addEventListener("input", () => { offerError.replaceChildren(); offerWords(); });
  const offerForm = h("form", { class: "card mk-offer", autocomplete: "off" },
    h("h2", {}, "Make an offer"),
    h("div", { class: "segs", role: "group", "aria-label": "I want to" }, buyBtn, sellBtn),
    sideNote,
    amountLabel, amount, shares, priceLabel, price, suggestion,
    h("label", { for: "of-min" }, "Minimum amount ", h("span", { class: "hint" }, "(optional)")), minimum, leastNote,
    preview,
    offerError,
    // the reassurance sits right above the button that commits, in normal text
    h("p", { class: "assure" }, "Your coins stay in your wallet until someone takes the offer. It stays open while dexd runs and your wallet is unlocked."),
    h("div", { class: "actions publish" }, publish));
  offerForm.addEventListener("submit", async (ev) => {
    ev.preventDefault();
    const params = { pair: sel.pair, side, amount: amount.value.trim(), price: price.value.trim() };
    if (minimum.value.trim()) params.min_amount = minimum.value.trim();
    const made = await guarded(offerError, publish, () => rpc("orders.create", params));
    if (made) {
      say("Offer published.");
      try { localStorage.setItem("dexd.lastoffer", JSON.stringify({ pair: sel.pair, side })); } catch {}
      offerError.replaceChildren(h("div", { class: "alert ok" }, made.summary, " ", h("a", { href: "#/offers" }, "See my offers")));
      amount.value = minimum.value = "";
      offerWords();
      rpc("orders.list").then((l) => { mineList = l; offerWords(); }).catch(() => {});
      loadOfferable();
      drawBooks();
    }
  });

  // ---- taking one offer from the book, in a pop-up with everything filled in
  function openTake(o, base, quote) {
    const sells = o.side === "sell"; // the maker sells the first coin: the person buys it
    const err = h("div");
    const amt = h("input", { id: "take-amt", inputmode: "decimal", autocomplete: "off", value: fmtUnits(o.base_amount_units, base) });
    const sum = h("div", { class: "notice", "aria-live": "polite" });
    const minTxt = fmtUnits(o.min_base_amount_units, base), maxTxt = fmtUnits(o.base_amount_units, base);
    const go = h("button", { type: "submit" }, "Start swap");
    const no = h("button", { type: "button", class: "secondary" }, "Not now");
    const words = () => {
      const x = toScaled(amt.value);
      const total = x && x > 0n ? quoteTotal(amt.value.trim(), o.price) : null;
      if (total === null) { sum.replaceChildren("Type how much you want."); return; }
      const give = sells ? `about ${groupText(total)} ${quote}` : `${groupText(amt.value.trim())} ${base}`;
      const get = sells ? `${groupText(amt.value.trim())} ${base}` : `about ${groupText(total)} ${quote}`;
      sum.replaceChildren("You give ", h("strong", {}, give), " and you receive ", h("strong", {}, get), " at ", h("strong", {}, groupText(plainPrice(o.price))), ` ${quote} for each ${base}. The network fee for sending comes on top of what you give, and the fee for collecting comes out of what you receive.`);
    };
    amt.addEventListener("input", words);
    words();
    const dlg = h("dialog", { class: "modal", "aria-labelledby": "take-title" },
      h("form", { autocomplete: "off" },
        h("h2", { id: "take-title" }, coinIcon(base, 26), " ", sells ? `Buy ${base} with ${quote}` : `Sell ${base} for ${quote}`),
        h("label", { for: "take-amt" }, "How much ", coinLabel(base), h("span", { class: "hint" }, minTxt === maxTxt ? ` (this offer is for ${groupText(maxTxt)} only)` : ` (from ${groupText(minTxt)} to ${groupText(maxTxt)})`)),
        amt, sum,
        h("div", { class: "notice" }, "dexd must stay running until the swap is done. If something goes wrong, your coins come back to you automatically."),
        err,
        h("div", { class: "actions" }, go, no)));
    const form = dlg.querySelector("form");
    no.addEventListener("click", () => dlg.close());
    dlg.addEventListener("click", (e) => { if (e.target === dlg) dlg.close(); });
    dlg.addEventListener("close", () => dlg.remove());
    form.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      const swap = await guarded(err, go, () => rpc("swaps.take", { order_id: o.order_id, amount: amt.value.trim() }));
      if (swap) { say("Swap started."); dlg.close(); location.hash = `#/swap/${swap.swap_id}`; }
    });
    document.body.append(dlg);
    dlg.showModal();
    amt.select();
  }


  // ---- the price chart, drawn from the verified trades dexd has heard of (trades.recent): one point per finished swap
  const RANGES = [["24H", 86400], ["7D", 7 * 86400], ["30D", 30 * 86400], ["All", 0]];
  let range = "7D";
  try { const r = localStorage.getItem("dexd.chartrange"); if (RANGES.some((x) => x[0] === r)) range = r; } catch {}
  let trades = [];
  const chartBox = h("div", { class: "card mk-chart" });
  /** [{t, price (Number, only for drawing), priceText, amount}] for this pair, oldest first, within the chosen range. */
  function chartPoints() {
    const [a] = sel.pair.split("-");
    const span = RANGES.find((x) => x[0] === range)[1];
    const from = span ? Date.now() / 1000 - span : 0;
    return trades.filter((x) => x.pair === sel.pair && x.base === a && x.time >= from).map((x) => {
      const bs = toScaled(x.base_amount), qs = toScaled(x.quote_amount);
      if (!bs || !qs || bs <= 0n) return null;
      const p = (qs * 100000000n) / bs;
      return { t: x.time, price: Number(p) / 1e8, priceText: groupText(tidyPrice(fmtScaled(p))), amount: x.base_amount };
    }).filter(Boolean).sort((x, y) => x.t - y.t);
  }
  function drawChart() {
    const [a, b] = sel.pair.split("-");
    const pts = chartPoints();
    const tabs = h("div", { class: "segs small", role: "group", "aria-label": "Time range" }, RANGES.map(([name]) => h("button", { type: "button", class: `seg${name === range ? " on" : ""}`, "aria-pressed": String(name === range), onclick: () => { range = name; try { localStorage.setItem("dexd.chartrange", name); } catch {} drawChart(); } }, name)));
    const title = h("div", { class: "row between" }, h("h3", {}, "Price of ", coinLabel(a), " in ", coinLabel(b)), tabs);
    if (!pts.length) {
      chartBox.replaceChildren(title, h("p", { class: "muted" }, trades.some((x) => x.pair === sel.pair) ? "No finished swaps in this time range. Try a longer one." : "No finished swaps on this pair have been reported yet. The chart fills in as swaps finish on the network."));
      return;
    }
    const W = 640, H = 280, L = 62, R = 14, T = 12, B = 30;
    const now = Date.now() / 1000;
    const spanSecs = RANGES.find((x) => x[0] === range)[1];
    const t0 = spanSecs ? now - spanSecs : pts[0].t, t1 = Math.max(now, pts[pts.length - 1].t);
    let lo = Math.min(...pts.map((x) => x.price)), hi = Math.max(...pts.map((x) => x.price));
    if (hi - lo < hi * 0.02) { lo = hi * 0.99; hi = hi * 1.01 || 1; }
    const pad = (hi - lo) * 0.1; lo = Math.max(0, lo - pad); hi += pad;
    const X = (t) => L + ((t - t0) / Math.max(1, t1 - t0)) * (W - L - R);
    const Y = (v) => T + (1 - (v - lo) / (hi - lo)) * (H - T - B);
    const ns = "http://www.w3.org/2000/svg";
    const el = (name, attrs, text) => { const e = document.createElementNS(ns, name); for (const [k, v] of Object.entries(attrs)) e.setAttribute(k, v); if (text != null) e.textContent = text; return e; };
    const svg = el("svg", { viewBox: `0 0 ${W} ${H}`, class: "chart", role: "img", "aria-label": `Price of ${a} in ${b}: ${pts.length} finished swaps, the last at ${pts[pts.length - 1].priceText} ${b}` });
    for (let i = 0; i <= 4; i++) {
      const v = lo + ((hi - lo) * i) / 4, y = Y(v);
      svg.append(el("line", { x1: L, x2: W - R, y1: y, y2: y, class: "ch-grid" }), el("text", { x: L - 8, y: y + 4, "text-anchor": "end", class: "ch-text" }, groupText(tidyPrice(fmtScaled(BigInt(Math.round(v * 1e8)))))));
    }
    const long = t1 - t0 > 2 * 86400;
    for (let i = 0; i <= 4; i++) {
      const t = t0 + ((t1 - t0) * i) / 4, d = new Date(t * 1000);
      svg.append(el("text", { x: X(t), y: H - 8, "text-anchor": i === 0 ? "start" : i === 4 ? "end" : "middle", class: "ch-text" }, long ? d.toLocaleDateString([], { day: "numeric", month: "short" }) : d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })));
    }
    svg.append(el("polyline", { points: pts.map((x) => `${X(x.t).toFixed(1)},${Y(x.price).toFixed(1)}`).join(" "), class: "ch-line" }));
    for (const x of pts) {
      const dot = el("circle", { cx: X(x.t).toFixed(1), cy: Y(x.price).toFixed(1), r: 4, class: "ch-dot" });
      dot.append(el("title", {}, `${x.priceText} ${b} per ${a}: ${groupText(x.amount)} ${a}, ${new Date(x.t * 1000).toLocaleString()}`));
      svg.append(dot);
    }
    const last = pts[pts.length - 1];
    chartBox.replaceChildren(title, svg, h("p", { class: "muted" }, "Last swap: ", h("strong", { class: "num" }, `${last.priceText} ${b}`), ` per ${a}, ${new Date(last.t * 1000).toLocaleString()}. ${pts.length === 1 ? "One swap so far." : `${pts.length} swaps shown.`} Each dot is a finished swap, checked by dexd on the chains.`));
  }
  const loadTrades = () => rpc("trades.recent", { limit: 1000 }).then((r) => { trades = r.trades || []; drawChart(); }).catch(() => {});

  // ---- the page
  const coinRow = h("div", { class: "mk-row", role: "group", "aria-label": "Coins" });
  const pairRow = h("div", { class: "mk-row small", role: "group", "aria-label": "Pairs" });
  const head = h("div", { class: "mk-head" });
  const bookBox = h("div", { class: "mk-books" });
  const overview = h("div", { class: "card mk-overview" });
  const coinsBox = h("div", { class: "card mk-coins" });
  const pairLabel = (p) => p.replace("-", " / ");
  /** How many offers are on a pair right now (yours too), or null while they are still being loaded. */
  const offersOn = (p) => { const v = books.get(p); return v ? countOf(v) : null; };
  /** What other people offer of `c` in all their offers on every pair, in its smallest units (BigInt), or null while loading. */
  const offeredOf = (c) => {
    let t = 0n;
    for (const p of pairsFor(c)) {
      const v = books.get(p);
      if (!v) return null;
      t += BigInt((p.split("-")[0] === c ? v.offered_base_units : v.offered_quote_units) ?? 0);
    }
    return t;
  };
  function drawPicker() {
    // a coin or pair nobody has offered on is greyed (still pressable: you may want to be the first to offer)
    const coinQuiet = (c) => pairsFor(c).every((p) => offersOn(p) === 0);
    coinRow.replaceChildren(...names.map((c) => {
      const t = offeredOf(c);
      return h("button", { type: "button", class: `mk-btn${coinQuiet(c) ? " quiet" : ""}`, "aria-pressed": String(c === sel.coin), onclick: () => choose(c) }, coinIcon(c, 24), " ", c,
        t ? h("span", { class: "mk-amt num", title: `${groupText(fmtUnits(t, c))} ${c} offered by other people` }, roughUnits(t, c), h("span", { class: "sr" }, ` ${c} available`)) : null,
        coinQuiet(c) ? h("span", { class: "sr" }, " (no offers)") : null);
    }));
    pairRow.replaceChildren(...pairsFor(sel.coin).map((p) => {
      const [a] = p.split("-");
      const n = offersOn(p);
      return h("button", { type: "button", class: `mk-btn${n === 0 ? " quiet" : ""}`, title: n === 0 ? "Nobody has offered on this pair yet" : null, "aria-pressed": String(p === sel.pair), onclick: () => choose(sel.coin, p) },
        coinIcon(a, 18), " ", pairLabel(p),
        n ? [h("span", { class: "mk-count", "aria-hidden": "true" }, String(n)), h("span", { class: "sr" }, ` (${n} ${n === 1 ? "offer" : "offers"})`)] : null,
        n === 0 ? h("span", { class: "sr" }, " (no offers)") : null);
    }));
    // on a phone each row scrolls sideways: bring the chosen button into view (nothing happens where the row fits)
    for (const row of [coinRow, pairRow]) {
      const on = row.querySelector('[aria-pressed="true"]');
      if (on && row.scrollWidth > row.clientWidth) row.scrollLeft += on.getBoundingClientRect().left - row.getBoundingClientRect().left - 16;
    }
  }
  function drawHead() {
    const [a, b] = sel.pair.split("-");
    const v = books.get(sel.pair);
    const ask = v?.asks[0], bid = v?.bids[0];
    const stat = (label, value, cls) => h("div", { class: "stat" }, h("span", { class: "muted" }, label), h("strong", { class: `${/\d/.test(value) ? "num" : ""} ${cls || ""}` }, value));
    head.replaceChildren(
      h("h2", { class: "mk-pair" }, coinIcon(a, 34), " ", pairLabel(sel.pair)),
      h("div", { class: "stats" },
        stat(`Buy ${a} from`, ask ? `${groupText(plainPrice(ask.price))} ${b}` : "no offers"),
        stat(`Sell ${a} for up to`, bid ? `${groupText(plainPrice(bid.price))} ${b}` : "no offers"),
        stat("Gap between them", spreadText(ask, bid) ?? "–"),
        stat(`${a} available`, v ? `${groupText(fmtUnits(v.offered_base_units ?? 0, a))} ${a}` : "–"),
        stat("Active offers", String(v ? countOf(v) : 0))));
  }
  function bookCard(kind, rows, base, quote, empty) {
    const buying = kind === "ask"; // the maker sells: the person buys
    return h("div", { class: `card mk-book ${buying ? "sells" : "buys"}` },
      h("h3", {}, buying ? ["Buy ", coinLabel(base), h("span", { class: "muted" }, " from people selling")] : ["Sell ", coinLabel(base), h("span", { class: "muted" }, " to people buying")]),
      rows.length ? h("table", {}, h("thead", {}, h("tr", {}, [`Amount (${base})`, `Price (${quote})`, `Total (${quote})`, ""].map((t) => h("th", { scope: "col", class: t ? "num" : "" }, t)))),
        h("tbody", {}, rows.map((o) => h("tr", {},
          h("td", { class: "num" }, groupText(fmtUnits(o.base_amount_units, base))),
          h("td", { class: "num" }, h("strong", {}, groupText(plainPrice(o.price)))),
          h("td", { class: "num" }, groupText(quoteTotal(fmtUnits(o.base_amount_units, base), o.price) ?? "")),
          h("td", { class: "act" }, o.own ? h("span", { class: "tag" }, "yours") : [
            o.unconfirmed ? h("span", { class: "tag warn", title: "dexd remembered this offer from before it restarted and no peer has confirmed it yet. It may already be taken or cancelled." }, "saved") : null, " ",
            h("button", { type: "button", class: `small ${buying ? "buy" : "sell"}`, "aria-label": `${buying ? "Buy" : "Sell"} ${base} from this offer`, onclick: () => openTake(o, base, quote) }, buying ? "Buy" : "Sell")])))))
        : h("p", { class: "muted" }, empty));
  }
  function drawBook() {
    const [a, b] = sel.pair.split("-");
    const v = books.get(sel.pair);
    // an empty table says so and offers the way to be the first: someone who wants to buy makes the offer that fills the "selling" gap
    const none = (what, mySide, label) => h("div", {},
      h("p", { class: "muted" }, peerCount === 0 ? "dexd is not connected to any other dexd yet. Offers appear once it finds peers." : `Nobody is ${what} right now.`),
      h("button", { type: "button", class: "secondary small", onclick: () => { side = mySide; offerWords(); amount.focus(); } }, label));
    bookBox.replaceChildren(v ? [bookCard("ask", v.asks, a, b, none("selling", "buy", `Offer to buy ${a}`)), bookCard("bid", v.bids, a, b, none("buying", "sell", `Offer to sell ${a}`))] : h("p", { class: "muted" }, "Loading offers…"));
  }
  function drawOverview() {
    overview.replaceChildren(h("h2", {}, "Markets overview"), h("table", {},
      h("thead", {}, h("tr", {}, ["Pair", "Buy from", "Sell for up to", "Gap", "Offers", ""].map((t) => h("th", { scope: "col", class: `${t === "Pair" || !t ? "" : "num"} ${t === "Gap" || t === "Offers" ? "hide-s" : ""}` }, t)))),
      h("tbody", {}, pairs.map((p) => {
        const [a, b] = p.split("-");
        const v = books.get(p);
        const ask = v?.asks[0], bid = v?.bids[0];
        const cellp = (o, cls) => h("td", { class: `num ${cls}` }, o ? `${groupText(plainPrice(o.price))} ${b}` : "–");
        return h("tr", { class: p === sel.pair ? "on" : "" },
          h("td", {}, h("span", { class: "coinlabel" }, coinIcon(a, 20), pairLabel(p))), cellp(ask, ""), cellp(bid, ""),
          h("td", { class: "num hide-s" }, spreadText(ask, bid) ?? "–"), h("td", { class: "num hide-s" }, String(v ? countOf(v) : 0)),
          h("td", { class: "act" }, h("button", { type: "button", class: "secondary small", "aria-label": `Trade ${pairLabel(p)}`, onclick: () => { choose(a, p); window.scrollTo(0, 0); } }, "Trade")));
      }))));
  }
  function drawCoins() {
    const rows = names.map((c) => ({ c, t: offeredOf(c) }));
    if (rows.some((r) => r.t === null)) { coinsBox.replaceChildren(h("h2", {}, "Coins available"), h("p", { class: "muted" }, "Loading offers…")); return; }
    const showWorth = rows.some((r) => r.t > 0n && worth(r.t, r.c));
    coinsBox.replaceChildren(h("h2", {}, "Coins available"),
      h("p", { class: "muted" }, "How much of each coin other people are offering right now, added up over all their offers on every pair. Your own offers are not counted."),
      h("table", {},
        h("thead", {}, h("tr", {}, ["Coin", "Available", showWorth ? "About" : null, ""].filter((t) => t !== null).map((t) => h("th", { scope: "col", class: t === "Coin" || !t ? "" : "num" }, t)))),
        h("tbody", {}, rows.map(({ c, t }) => {
          // the pair where most of this coin is on offer: that is where buying it is easiest
          const best = pairsFor(c).reduce((b, p) => { const v = books.get(p); const n = BigInt((p.split("-")[0] === c ? v.offered_base_units : v.offered_quote_units) ?? 0); return n > b.n ? { p, n } : b; }, { p: null, n: 0n });
          const w = t > 0n ? worth(t, c) : null;
          return h("tr", { class: c === sel.coin ? "on" : "" },
            h("td", {}, coinLabel(c)),
            h("td", { class: `num${t > 0n ? "" : " muted"}` }, t > 0n ? `${groupText(fmtUnits(t, c))} ${c}` : "none"),
            showWorth ? h("td", { class: "num muted" }, w ? w.text : "") : null,
            h("td", { class: "act" }, best.p ? h("button", { type: "button", class: "secondary small", "aria-label": `Get ${c} on ${pairLabel(best.p)}`, onclick: () => { choose(c, best.p, c); window.scrollTo(0, 0); } }, `Get ${c}`) : null));
        }))));
  }
  function drawAll() { drawPicker(); drawHead(); drawChart(); drawBook(); drawCoins(); drawOverview(); offerWords(); }
  const redraw = serial(async () => drawAll());
  async function drawBooks() {
    try {
      peerCount = await rpc("net.info").then((n) => (n.peers || []).length).catch(() => null);
      await Promise.all(pairs.map(async (p) => {
        await rpc("book.watch", { pair: p }).catch(() => {}); // starts listening for this pair's offers
        books.set(p, await rpc("book.get", { pair: p }));
      }));
      drawAll();
    } catch (e) {
      bookBox.replaceChildren(errorBox(e));
    }
  }

  page("Markets", backupBanner(), h("h1", { class: "sr-only" }, "Markets"),
    h("div", { class: "mk-pick" }, h("h2", {}, "Trading pairs"), coinRow, pairRow),
    head,
    h("div", { class: "mk-layout" }, chartBox, bookBox, offerForm, coinsBox, overview));
  drawAll();
  loadSuggestion();
  rpc("wallet.balance").then((bs) => { for (const x of bs) held[x.coin] = x.confirmed; offerWords(); }).catch(() => {});
  rpc("orders.list").then((l) => { mineList = l; offerWords(); }).catch(() => {});
  loadTrades();
  onChange(["trades"], () => loadTrades());
  await drawBooks();
  // nobody has picked a pair yet: open on the one with the most offers, not on whichever comes first (often an empty one)
  if (!chosen) {
    const busiest = pairs.reduce((best, p) => ((offersOn(p) ?? 0) > (offersOn(best) ?? 0) ? p : best), sel.pair);
    if (busiest !== sel.pair && (offersOn(busiest) ?? 0) > 0) {
      sel = { coin: busiest.split("-")[0], pair: busiest };
      typedPrice = false; price.value = ""; suggested = null;
      drawAll();
      loadSuggestion();
    }
  }
  every(15000, () => { drawBooks(); });
  listen("book.subscribe", {}, (n) => {
    if (n.kind === "own") { mineList = n.own; offerWords(); drawBooks(); }
    else if (n.kind === "book") { books.set(n.pair, n.book); redraw().catch(() => {}); }
    else if (n.kind === "missed") drawBooks();
  });
}

// ---------------------------------------------------------------- home (what is happening, and what is on offer)

const COIN_NAME = { BTC: "Bitcoin", LTC: "Litecoin", RDD: "ReddCoin", DIVI: "Divi", PEC: "Pectara" };

/** What a finished swap meant for the person, as {got, gave}: [coin, units] each, or null when the sides are not known. */
function swapGist(s) {
  const a = s.sides?.find((x) => x.coin === s.coin_a);
  if (!a) return null;
  return a.locked_by === "them" ? { got: [s.coin_a, s.amount_a_units], gave: [s.coin_b, s.amount_b_units] } : { got: [s.coin_b, s.amount_b_units], gave: [s.coin_a, s.amount_a_units] };
}

/** Why paused offers are not back yet, in the order dexd checks (orders.rs, renew_due): the wallet must be unlocked, each coin
 * the offers give must have been read, and the wallet must hold what they promise. dexd keeps up as many offers as the coins cover, the smallest first. */
function pausedWhy(paused, all, balances) {
  if (!S.wallet?.unlocked) return "Unlock your wallet and they come back by themselves.";
  const gives = [...new Set(paused.map((o) => { const [a, b] = o.pair.split("-"); return o.side === "sell" ? a : b; }))];
  const bal = (c) => (balances || []).find((x) => x.coin === c);
  const reading = gives.filter((c) => bal(c)?.scanning);
  if (reading.length) {
    const parts = reading.map((c) => `${c} (${scanProgress(bal(c)).percent}%)`);
    return `dexd is still reading ${parts.join(" and ")} blocks for your wallet, so it cannot yet check that you hold what they promise. They come back by themselves when that is done.`;
  }
  for (const c of gives) {
    const have = toScaled(bal(c)?.confirmed ?? "");
    if (have === null) continue;
    let promised = 0n;
    for (const o of all) {
      const [a, b] = o.pair.split("-");
      const amt = toScaled(fmtUnits(o.base_amount_units, a));
      if (amt === null) continue;
      if (o.side === "sell" && a === c) promised += amt;
      else if (o.side === "buy" && b === c) { const y = toScaled(String(o.price)); if (y !== null) promised += (amt * y + 99999999n) / 100000000n; }
    }
    if (have < promised) return `Your offers on ${c} promise ${groupText(fmtScaled(promised))} ${c}, but the wallet holds ${groupText(fmtScaled(have))} ${c} that can be spent. dexd shows as many of them as your coins cover. To get the rest back, cancel an offer or add ${c}.`;
  }
  return "dexd is signing them again. They should be back within a minute.";
}

async function viewHome() {
  const names = coinNames();
  const pairs = pairsOf(names);
  const books = new Map(); // pair -> its book, as last read
  let mineList = [], swaps = [], balances = [], peerCount = null, peerVersions = null, trades = null; // trades: finished swaps seen on the network (null: not read yet)
  const head = h("div", { class: "hm-head" });
  const startBox = h("section", { class: "card hm-start" });
  const coinsBox = h("section", { class: "card hm-coins" });
  const availBox = h("section", { class: "card hm-avail" });
  const swapBox = h("section", { class: "card hm-swap" });
  const doneBox = h("section", { class: "card hm-done" });
  const offersBox = h("section", { class: "card hm-offers" });
  const netBox = h("section", { class: "card hm-net", "aria-label": "The network" });

  /** The swaps other people's offers make possible now: send `from`, get `to`. */
  function routes() {
    const out = [];
    for (const p of pairs) {
      const v = books.get(p);
      if (!v) continue;
      const [a, b] = p.split("-");
      // buying offers take the first coin and pay the second; selling offers the other way round
      for (const [from, to, rows, count, units] of [
        [a, b, v.bids, v.bid_count - v.yours_bid_count, v.offered_quote_units],
        [b, a, v.asks, v.ask_count - v.yours_ask_count, v.offered_base_units],
      ]) {
        if (count > 0) out.push({ from, to, units: BigInt(units ?? 0), rate: rows.find((o) => !o.own)?.price, base: a, quote: b });
      }
    }
    return out;
  }
  const held = (c) => BigInt(balances.find((b) => b.coin === c)?.confirmed_units ?? 0);
  function goSwap(from, to, mode) {
    swapStart = { from, to, mode };
    location.hash = "#/swap";
  }
  /** The Wallet page with this coin's receiving address already open. */
  function goReceive(c) {
    walletReceive = c;
    location.hash = "#/wallet";
  }
  const button = (label, secondary, onclick) => h("button", { type: "button", class: secondary ? "secondary small" : "small", onclick }, label);

  /** Three steps for someone who has never swapped. Gone after the first finished swap. */
  function drawStart() {
    startBox.hidden = swaps.some((x) => x.state === "completed");
    if (startBox.hidden) return;
    const funded = balances.some((b) => held(b.coin) > 0n);
    const swapping = swaps.some((x) => !x.finished);
    const step = (done, title, text) => h("li", { class: done ? "done" : null }, h("strong", {}, title, done ? h("span", { class: "tag ok" }, "Done") : null), h("span", { class: "muted" }, text));
    startBox.replaceChildren(h("h2", {}, "How to make your first swap"),
      h("ol", { class: "hm-steps" },
        step(funded, "Add coins", "Press Receive next to a coin below and send some to the address it shows. Network fees come out of it too."),
        step(swapping, "Swap", "Pick one under Available now, or use Set my rate and wait for someone to take it."),
        step(false, "Keep dexd running", "Until the swap finishes. If it cannot finish, your coins come back to you.")));
  }

  function drawCoins() {
    const all = routes();
    coinsBox.replaceChildren(h("h2", {}, "Your coins"), h("ul", { class: "hm-list" }, names.map((c) => {
      const bal = balances.find((b) => b.coin === c);
      const units = held(c);
      const to = all.filter((r) => r.from === c).map((r) => r.to);
      const coming = BigInt(bal?.unconfirmed_units ?? 0);
      const note = !bal ? "Loading…"
        : bal.scanning ? `Reading blocks: ${scanProgress(bal).percent}%. The balance may read low.`
        : coming > 0n ? `${roughUnits(coming, c)} ${c} on the way, waiting to confirm`
        : units === 0n ? "None yet. Receive some to swap it."
        : to.length ? `Can be swapped for ${to.join(" or ")} now`
        : "No one is offering a swap for it now";
      const price = S.prices?.by?.[c];
      return h("li", { class: "hm-coin" },
        coinIcon(c, 32),
        h("span", { class: "hm-coin-name" }, h("strong", {}, COIN_NAME[c] ?? c), h("small", { class: "muted" }, note)),
        h("span", { class: "hm-coin-bal" }, h("strong", { class: "num" }, bal ? `${roughUnits(units, c)} ${c}` : "…"),
          price && units > 0n ? h("small", { class: "muted num" }, fmtUsd((units * price.usd) / 10n ** BigInt(DECIMALS[c] ?? 8))) : null),
        h("span", { class: "hm-coin-go" },
          units === 0n ? null : to.length ? button("Swap", false, () => goSwap(c, to[0], "now")) : button("Set my rate", true, () => goSwap(c, undefined, "offer")),
          button("Receive", units > 0n, () => goReceive(c))));
    })));
  }

  function drawAvail() {
    const all = routes();
    const loading = pairs.some((p) => !books.has(p));
    const shown = homeCoin ? all.filter((r) => r.to === homeCoin) : all;
    // new offers redraw this at any time: a keyboard user keeps their place in the row of coins
    const focused = availBox.contains(document.activeElement) ? document.activeElement.dataset.coin : undefined;
    const coinButton = (c) => {
      const total = all.filter((r) => r.to === c).reduce((n, r) => n + r.units, 0n);
      const none = c && total === 0n;
      return h("button", { type: "button", class: `mk-btn${none ? " quiet" : ""}`, "data-coin": c ?? "", "aria-pressed": String(homeCoin === c), onclick: () => { homeCoin = c; drawAvail(); } },
        c ? [coinIcon(c, 18), " ", c, " ", h("span", { class: "mk-amt num", title: none ? null : `${groupText(fmtUnits(total, c))} ${c} offered by other people` }, !none ? roughUnits(total, c) : loading ? "…" : "none")] : "All");
    };
    availBox.replaceChildren(h("h2", {}, "Available now"),
      all.length ? [h("p", { class: "muted hm-pick-label", id: "hm-pick-label" }, "How much other people are offering. Pick the coin you want to get:"),
        h("div", { class: "hm-pick", role: "group", "aria-labelledby": "hm-pick-label" }, [null, ...names].map(coinButton))] : null,
      all.length && !shown.length ? h("p", { class: "muted" }, loading ? "Looking for offers…" : `Nobody else is offering ${homeCoin} right now. You can set your own rate and wait for someone to take it.`)
        : all.length ? h("ul", { class: "hm-list" }, shown.map((r) => h("li", { class: "hm-route" },
        h("span", { class: "hm-route-icons", "aria-hidden": "true" }, coinIcon(r.from, 24), "→", coinIcon(r.to, 24)),
        h("span", { class: "hm-route-text" }, h("strong", {}, `${r.from} → ${r.to}`),
          h("small", { class: "muted" }, `Up to ${roughUnits(r.units, r.to)} ${r.to}${r.rate ? ` · 1 ${r.base} = ${groupText(plainPrice(r.rate))} ${r.quote}` : ""}`)),
        held(r.from) > 0n ? button("Swap", false, () => goSwap(r.from, r.to, "now")) : button(`Get ${r.from} first`, true, () => goReceive(r.from)))))
        : h("p", { class: "muted" }, loading ? "Looking for offers…" : peerCount === 0 ? "Looking for other dexds. Their offers show here once dexd finds them." : "Nobody else is offering a swap right now. You can set your own rate and wait for someone to take it."),
      h("p", { class: "hm-more" }, "Not the swap you want? ", h("a", { href: "#/swap", onclick: () => { swapStart = { to: homeCoin ?? undefined, mode: "offer" }; } }, "Set my rate")));
    if (focused !== undefined) availBox.querySelector(`[data-coin="${focused}"]`)?.focus();
  }

  function drawHead() {
    const running = swaps.filter((x) => !x.finished);
    const hour = new Date().getHours();
    const hello = hour < 5 ? "Hello" : hour < 12 ? "Good morning" : hour < 18 ? "Good afternoon" : "Good evening";
    const state = running.length === 1 ? "One swap is running." : running.length ? `${running.length} swaps are running.` : "All quiet.";
    const pausedList = mineList.filter((o) => o.until_cancelled && !o.live);
    const paused = pausedList.length;
    const sub = running.length ? "Keep dexd running until it finishes. If anything stops, your coins come back to you."
      : paused ? `${paused === 1 ? "One of your offers is paused" : `${paused} of your offers are paused`}: other people cannot see ${paused === 1 ? "it" : "them"} right now. ${pausedWhy(pausedList, mineList, balances)}`
      : peerCount === 0 ? "dexd is not connected to any other dexd yet. Offers appear once it finds peers."
      : "Swap coins directly with other people. Your coins stay in your wallet until you do.";
    // a rough total, only when outside prices are switched on in Settings
    let usd = 0n;
    for (const b of balances) { const pr = S.prices?.by?.[b.coin]; if (pr) usd += (BigInt(b.confirmed_units ?? 0) * pr.usd) / 10n ** BigInt(DECIMALS[b.coin] ?? 8); }
    head.replaceChildren(
      h("div", {}, h("h1", {}, `${hello}. ${state}`), h("p", { class: "lead" }, sub)),
      usd > 0n ? h("div", { class: "hm-total" }, h("span", { class: "muted" }, "In your wallet, about"), h("strong", { class: "num" }, fmtUsd(usd)), h("a", { href: "#/wallet" }, "Wallet")) : h("div", { class: "hm-total" }, h("a", { href: "#/wallet" }, "Your wallet")));
  }

  function swapCard(s) {
    const pct = Math.max(0, Math.min(100, s.progress_percent ?? 0));
    const segs = Array.from({ length: 5 }, (_, i) => { const e = h("i"); e.style.setProperty("--f", `${Math.round(Math.max(0, Math.min(1, pct / 20 - i)) * 100)}%`); return e; });
    const amt = (u, c) => [h("strong", { class: "num" }, groupText(fmtUnits(u, c))), " ", coinLabel(c)];
    return h("div", { class: "hm-swapitem" },
      h("div", { class: "hm-pair" }, amt(s.amount_a_units, s.coin_a), h("span", { class: "arrows", "aria-label": "for" }, "⇄"), amt(s.amount_b_units, s.coin_b)),
      h("div", { class: "hm-prog", role: "progressbar", "aria-label": "Swap progress", "aria-valuemin": "0", "aria-valuemax": "100", "aria-valuenow": String(pct) }, segs),
      h("div", { class: "hm-wait" }, h("span", {}, s.status), h("a", { href: `#/swap/${s.swap_id}` }, "Open swap")));
  }
  function drawSwaps() {
    const running = swaps.filter((x) => !x.finished);
    swapBox.hidden = !running.length;
    if (!running.length) {
      return;
    }
    swapBox.replaceChildren(h("h2", {}, running.length === 1 ? "Swap in progress" : "Swaps in progress"), h("p", { class: "muted" }, "Open one to follow it step by step."), running.map(swapCard));
  }
  function drawDone() {
    const done = swaps.filter((x) => x.finished).slice(0, 3);
    doneBox.hidden = !done.length;
    if (!done.length) return;
    doneBox.replaceChildren(h("h2", {}, "Finished swaps"),
      h("ul", { class: "hm-list" }, done.map((s) => {
        const g = swapGist(s);
        const ok = s.state === "completed";
        return h("li", {}, h("a", { class: "hm-row", href: `#/swap/${s.swap_id}` },
          g && ok ? coinIcon(g.got[0], 22) : coinIcon(s.coin_a, 22),
          h("span", {}, h("strong", {}, g && ok ? `Got ${groupText(fmtUnits(g.got[1], g.got[0]))} ${g.got[0]}` : `${groupText(fmtUnits(s.amount_a_units, s.coin_a))} ${s.coin_a} ⇄ ${groupText(fmtUnits(s.amount_b_units, s.coin_b))} ${s.coin_b}`),
            h("small", { class: "muted" }, g && ok ? `for ${groupText(fmtUnits(g.gave[1], g.gave[0]))} ${g.gave[0]}` : s.status)),
          stateTag(s)));
      })),
      h("p", { class: "hm-more" }, h("a", { href: "#/history" }, "All history")));
  }
  function drawOffers() {
    const live = mineList.filter((o) => o.live).length;
    offersBox.hidden = !mineList.length;
    if (!mineList.length) return;
    offersBox.replaceChildren(
      h("h2", {}, "Waiting for someone to take ", h("span", { class: "tag ok" }, `${live} open`)),
      h("p", { class: "muted" }, "Your offers. Open while dexd runs and your wallet is unlocked."),
      h("ul", { class: "hm-list" }, mineList.slice(0, 4).map((o) => {
        const [base, quote] = o.pair.split("-");
        const amount = `${groupText(fmtUnits(o.base_amount_units, base))} ${base}`;
        const total = quoteTotal(fmtUnits(o.base_amount_units, base), o.price);
        const other = total === null ? quote : `${groupText(total)} ${quote}`;
        const [send, get] = o.side === "sell" ? [base, quote] : [quote, base];
        const [sends, gets] = o.side === "sell" ? [amount, other] : [other, amount];
        const paused = o.until_cancelled && !o.live;
        return h("li", {}, h("a", { class: "hm-row", href: "#/offers" },
          coinIcon(send, 22),
          h("span", {}, h("strong", {}, `${send} → ${get}`), h("small", { class: "muted" }, `You send ${sends}, you get ${gets}`)),
          paused ? h("span", { class: "tag warn" }, "Paused") : h("span", { class: "tag" }, "Waiting")));
      })),
      h("p", { class: "hm-more" }, h("a", { href: "#/offers" }, mineList.length > 4 ? `All ${mineList.length} offers` : "My Offers")));
  }
  /** The connected dexds count together with a small donut of which versions they run (the legend carries the numbers, so colours are never the only clue). */
  function peersSection() {
    const label = peerCount === 1 ? "Other dexd connected" : "Other dexds connected";
    const heading = h("h3", {}, h("span", { class: "sr-only" }, peerCount === null ? "" : `${peerCount} `), label);
    const ns = "http://www.w3.org/2000/svg";
    const hasPeers = peerVersions && peerVersions.length > 0;
    const svg = document.createElementNS(ns, "svg");
    let rows = [];
    let total = 0;
    const colours = ["#2f6fed", "#e8833a", "#2fa36b", "#9b59d0", "#d6477a", "#c9a227"];
    const colour = (i, name) => (name === null ? "#8a919e" : colours[i % colours.length]);

    if (hasPeers) {
      const countByVersion = new Map();
      for (const v of peerVersions) {
        const name = v ? v.replace(/^dexd\//, "") : null; // null: has not said yet
        countByVersion.set(name, (countByVersion.get(name) || 0) + 1);
      }
      const newest = (a, b) => (a === null) - (b === null) || b.localeCompare(a, undefined, { numeric: true });
      rows = [...countByVersion.entries()].sort((a, b) => newest(a[0], b[0]));
      total = peerVersions.length;
    }

    const aria = hasPeers
      ? `Versions of the ${total} connected dexds: ` + rows.map(([v, n]) => `${n} on ${v ?? "unknown"}`).join(", ")
      : peerCount === null ? "Connected dexds loading" : "No other dexds connected";
    for (const [k, v] of Object.entries({ viewBox: "-1 -1 2 2", width: 100, height: 100, role: "img", "aria-label": aria, class: "hm-pie" })) svg.setAttribute(k, v);

    if (hasPeers) {
      let a0 = -Math.PI / 2;
      rows.forEach(([name, n], i) => {
        const part = (n / total) * 2 * Math.PI;
        const el = document.createElementNS(ns, rows.length === 1 ? "circle" : "path");
        if (rows.length === 1) for (const [k, v] of Object.entries({ cx: 0, cy: 0, r: 1 })) el.setAttribute(k, v);
        else {
          const a1 = a0 + part;
          el.setAttribute("d", `M0 0 L${Math.cos(a0).toFixed(4)} ${Math.sin(a0).toFixed(4)} A1 1 0 ${part > Math.PI ? 1 : 0} 1 ${Math.cos(a1).toFixed(4)} ${Math.sin(a1).toFixed(4)} Z`);
          el.setAttribute("stroke", "var(--bg)");
          el.setAttribute("stroke-width", "0.04");
          a0 = a1;
        }
        el.setAttribute("fill", colour(i, name));
        svg.append(el);
      });
    } else {
      const track = document.createElementNS(ns, "circle");
      for (const [k, v] of Object.entries({ cx: 0, cy: 0, r: 1, fill: "var(--line)" })) track.setAttribute(k, v);
      svg.append(track);
    }
    const hole = document.createElementNS(ns, "circle");
    for (const [k, v] of Object.entries({ cx: 0, cy: 0, r: 0.64, fill: "var(--bg)" })) hole.setAttribute(k, v);
    svg.append(hole);

    const donut = h("div", { class: "hm-donut" },
      svg,
      h("strong", { class: "num hm-donut-val", "aria-hidden": "true" }, peerCount === null ? "…" : String(peerCount)));

    // drawn as SVG: the page's content security policy allows no inline style attributes
    const swatch = (fill) => {
      const s = document.createElementNS(ns, "svg");
      for (const [k, v] of Object.entries({ viewBox: "0 0 10 10", width: 11, height: 11, "aria-hidden": "true", class: "hm-swatch" })) s.setAttribute(k, v);
      const r = document.createElementNS(ns, "rect");
      for (const [k, v] of Object.entries({ width: 10, height: 10, rx: 3, fill })) r.setAttribute(k, v);
      s.append(r);
      return s;
    };

    const own = S.info?.version;
    const body = hasPeers
      ? h("ul", { class: "hm-legend" }, rows.map(([name, n], i) => h("li", {},
          swatch(colour(i, name)),
          h("span", { class: "hm-ver" }, h("strong", { class: "num" }, name ?? "unknown"), name && name === own ? h("span", { class: "tag" }, "you") : null),
          h("span", { class: "muted num hm-cnt" }, `${n} (${Math.round((n / total) * 100)}%)`))))
      : h("p", { class: "muted hm-empty" }, peerCount === null ? "Checking connected peers…" : "No other dexds connected yet.");

    return h("div", { class: "hm-versions" }, donut, h("div", { class: "hm-peers-info" }, heading, body));
  }
  /** How the network looks from here. Finished swaps are the only swaps dexd can know of (it checks each on both chains),
   * and only those whose people chose to share them, so the figures say "seen". */
  function drawNet() {
    const now = Date.now() / 1000;
    const since = (secs) => (trades ? trades.filter((t) => t.time >= now - secs).length : null);
    const offersOpen = pairs.every((p) => books.has(p)) ? pairs.reduce((n, p) => n + countOf(books.get(p)), 0) : null;
    const fig = (label, value, cls = "") => h("div", { class: `hm-fig${cls ? ` ${cls}` : ""}` }, h("strong", { class: "num" }, value === null ? "…" : String(value)), h("span", { class: "muted" }, label));
    netBox.replaceChildren(h("h2", {}, "The network"),
      h("div", { class: "hm-net-body" },
        peersSection(),
        h("div", { class: "hm-figs" },
          fig(offersOpen === 1 ? "offer open" : "offers open", offersOpen, "hm-fig-wide"),
          fig("swaps finished in the last 24 hours", since(86400)),
          fig("swaps finished in the last 7 days", since(7 * 86400)))),
      h("p", { class: "muted hm-note" }, "As seen by this dexd. Swaps in progress are private between the two people in them, so only finished swaps are counted, and only those their people chose to share. Each one is checked on both blockchains."));
  }
  function drawAll() { drawHead(); drawStart(); drawCoins(); drawAvail(); drawSwaps(); drawDone(); drawOffers(); drawNet(); }

  async function load() {
    const [bs, ml, sw, peers, tr] = await Promise.all([
      rpc("wallet.balance").catch(() => balances),
      rpc("orders.list").catch(() => mineList),
      rpc("swaps.list").catch(() => swaps),
      rpc("net.info").then((n) => n.peers || []).catch(() => null),
      rpc("trades.recent", { limit: 1000 }).then((r) => r.trades || []).catch(() => trades),
    ]);
    balances = bs; mineList = ml; swaps = sw; peerCount = peers ? peers.length : null; peerVersions = peers ? peers.map((x) => x.version ?? null) : null; trades = tr;
    drawAll();
    await Promise.all(pairs.map(async (p) => {
      await rpc("book.watch", { pair: p }).catch(() => {}); // starts listening for this pair's offers
      // deep enough to find a rate that is not your own
      try { books.set(p, await rpc("book.get", { pair: p, depth: 20 })); } catch {}
    }));
    drawAll();
  }

  page("Home", backupBanner(), head, startBox, swapBox, h("div", { class: "hm-grid" }, coinsBox, availBox), offersBox, doneBox, netBox);
  drawAll();
  await load().catch(() => {});
  every(15000, () => { load().catch(() => {}); });
  const redraw = serial(async () => load());
  onChange(["swaps", "wallet"], () => redraw().catch(() => {}));
  listen("book.subscribe", {}, (n) => {
    if (n.kind === "own") { mineList = n.own; drawAll(); load().catch(() => {}); }
    else if (n.kind === "book") { books.set(n.pair, n.book); drawAll(); }
    else if (n.kind === "missed") load().catch(() => {});
  });
}

// ---------------------------------------------------------------- my offers

async function viewMyOffers() {
  const err = h("div");
  const mine = h("div");
  const swapsBox = h("div");
  const pausedNote = h("div", { "aria-live": "polite" });
  async function drawSwaps() {
    const running = (await rpc("swaps.list")).filter((x) => !x.finished);
    swapsBox.replaceChildren(running.length === 0 ? "" : h("div", { class: "card" },
      h("h2", {}, running.length === 1 ? "Swap in progress" : "Swaps in progress"),
      h("p", { class: "muted" }, "Open one to follow it step by step. dexd keeps going if you close this page."),
      h("ul", { class: "swaplist" }, running.map((x) => swapItem(x)))));
  }
  function showMine(list, balances) {
    const pausedList = list.filter((o) => o.until_cancelled && !o.live);
    const paused = pausedList.length;
    pausedNote.replaceChildren(paused === 0 ? "" : h("div", { class: "alert warn" },
      paused === 1 ? "One of your offers is paused: other people cannot see it right now." : `${paused} of your offers are paused: other people cannot see them right now.`,
      h("span", { class: "fix" }, pausedWhy(pausedList, list, balances))));
    if (!list.length) {
      mine.replaceChildren(h("div", { class: "card muted" }, "You have no offers right now. ", tradeLink(SHOW_MARKETS ? "Make one on Markets" : "Make one on Swap", null, "offer"), "."));
      return;
    }
    mine.replaceChildren(h("div", { class: "card" }, h("table", { class: "offers", "aria-label": "Your offers" },
      h("thead", {}, h("tr", {}, ["Offer", "You give", "You get", "Price", "Status", "Cancel"].map((t, i) => h("th", { scope: "col", class: i === 5 ? "sr" : (i === 1 || i === 2 || i === 3 ? "num" : null) }, t)))),
      h("tbody", {}, list.map((o) => offerRow(o, async () => {
        try {
          await rpc("orders.cancel", { order_id: o.order_id });
          say("Offer cancelled.");
          drawMine();
        } catch (e) {
          err.replaceChildren(errorBox(e));
        }
      }))))));
  }
  async function drawMine() {
    const [list, balances] = await Promise.all([rpc("orders.list"), rpc("wallet.balance").catch(() => null)]);
    showMine(list, balances);
  }
  page("My Offers", h("h1", {}, "My Offers"), h("p", { class: "lead" }, "What you have offered to other people. To make a new offer or take someone else's, go to ", tradeLink(SHOW_MARKETS ? "Markets" : "Swap", null), "."), backupBanner(), err, pausedNote, swapsBox, mine);
  await Promise.all([drawMine().catch((e) => mine.replaceChildren(errorBox(e))), drawSwaps().catch(() => {})]);
  every(15000, () => { drawMine().catch(() => {}); drawSwaps().catch(() => {}); });
  const redrawSwaps = serial(drawSwaps);
  onChange(["swaps"], () => redrawSwaps().catch(() => {}));
  listen("book.subscribe", {}, (n) => {
    if (n.kind === "own") showMine(n.own);
    else if (n.kind === "missed") drawMine().catch(() => {});
  });
}

// ---------------------------------------------------------------- the swap bar: on every page while a swap is running

/** The tab's title, with how many swaps are running in front, so even a tab in the background says so. */
function setTitle() {
  const n = S.running?.length ?? 0;
  document.title = `${n ? `(${n} ${n === 1 ? "swap" : "swaps"}) ` : ""}${S.title ?? "dexd"} · dexd`;
}

/** A strip under the header while any swap is unfinished: whoever started it, dexd must stay running until it is done.
 * It turns into a warning in the last 2 hours before a deadline, and asks for the wallet when a swap needs it. */
async function drawSwapBar() {
  const bar = document.getElementById("swapbar");
  if (!bar || !token || !S.wallet?.exists) return;
  let running;
  try {
    running = (await rpc("swaps.list")).filter((x) => !x.finished);
  } catch {
    return; // keep what is shown: a failed look is not news
  }
  S.running = running;
  setTitle();
  const [, name, arg] = location.hash.split("/");
  // the swap's own page already says all of this
  // Home has a swap card of its own, so the strip would only say it twice
  if (!running.length || !name || name === "home" || (running.length === 1 && name === "swap" && arg === running[0].swap_id)) {
    bar.hidden = true;
    bar.replaceChildren();
    return;
  }
  const now = Date.now() / 1000;
  const soon = running.filter((x) => x.deadline && x.deadline - now < 2 * 3600).sort((x, y) => x.deadline - y.deadline)[0];
  const needsWallet = !S.wallet.unlocked && running.some((x) => /wallet unlocked/.test(x.user_action ?? ""));
  const one = running.length === 1 ? running[0] : null;
  const what = one
    ? ["A swap is in progress: ", h("strong", {}, `${fmtUnits(one.amount_a_units, one.coin_a)} ${one.coin_a} ⇄ ${fmtUnits(one.amount_b_units, one.coin_b)} ${one.coin_b}`), ". "]
    : [h("strong", {}, `${running.length} swaps are in progress. `)];
  const keep = soon
    ? `Keep dexd running: a swap needs it online until ${when(soon.deadline)} to finish or give your coins back.`
    : "Keep dexd running until it finishes; closing this page is fine.";
  bar.className = `swapbar ${soon || needsWallet ? "warn" : ""}`;
  bar.replaceChildren(
    h("span", {}, ...what, keep, needsWallet ? " Unlock your wallet so it can carry on." : ""),
    h("a", { href: one ? `#/swap/${one.swap_id}` : "#/offers" }, one ? "Open it" : "See them"));
  bar.hidden = false;
}

// ---------------------------------------------------------------- quick swap (mobile-inspired From -> To view)

/** Puts `kids` in a box only when they differ from what it shows, so a refresh neither takes the keyboard's place on a button
 * nor makes a screen reader say the same thing again. */
function redrawIn(box, kids) {
  const next = h("div", {}, kids);
  if (next.innerHTML !== box.innerHTML) box.replaceChildren(...next.childNodes);
}

/** A price (second coin per one of the first, scaled by 10^8) in words, turned round when that reads better: a price below 1
 * becomes "1 LTC = about 24,515.8 DIVI". `short` keeps six figures, for a rate that is only shown as a guide. */
function rateWords(price, base, quote, short = false) {
  if (!price || price <= 0n) return "";
  const six = (v) => {
    const step = 10n ** BigInt(Math.max(0, v.toString().length - 6));
    return groupText(fmtScaled(((v + step / 2n) / step) * step));
  };
  if (price >= 100000000n) return `1 ${base} = ${short ? six(price) : groupText(fmtScaled(price))} ${quote}`;
  return `1 ${quote} = about ${six(10n ** 16n / price)} ${base}`;
}

/** What `amount` (scaled) of one coin comes to in the other at a price, whichever side it is on. */
const atPrice = (amount, price, isBase) => (isBase ? (amount * price) / 100000000n : (amount * 100000000n) / price);

/** The price to publish for "send this, get that", to 8 decimals. What does not fit is rounded so that the person never gets
 * less for their coins than they typed. 0n when it is too small to write. */
function offerPrice(send, get, fromIsBase) {
  const ONE = 100000000n;
  return fromIsBase ? (get * ONE + send - 1n) / send : (send * ONE) / get;
}

/** The smallest part of an offer that someone may take, in the pair's first coin: a tenth of it, or more where network fees
 * would eat a smaller swap (the same least that dexd checks), and never more than the offer. Units and price to 8 decimals. */
function smallestPart(amount, price, leastBase, leastQuote) {
  const fromQuote = (leastQuote * 100000000n + price - 1n) / price;
  const least = leastBase > fromQuote ? leastBase : fromQuote;
  const tenth = amount / 10n;
  const part = tenth > least ? tenth : least;
  return part > 0n && part < amount ? part : amount;
}

async function viewQuickSwap() {
  const coins = (S.coins ?? []).map((c) => c.coin).filter(Boolean);
  if (coins.length < 2) coins.push("LTC", "RDD", "BTC", "DIVI");
  let mode = "now"; // "now" (taker via swap.quote) | "offer" (maker via orders.create)
  let fromCoin = coins.includes("LTC") ? "LTC" : coins[0];
  let toCoin = coins.includes("RDD") && fromCoin !== "RDD" ? "RDD" : coins.find((c) => c !== fromCoin) ?? coins[1];
  let balances = [];
  let book = null;
  let quote = null;
  const pairs = pairsOf(coins);
  const books = new Map(); // every pair's book, for what else can be swapped
  let peerCount = null; // other dexds connected (null: not known yet)
  let trades = []; // finished swaps seen on the network, newest first
  let asked = false; // other dexds have had a moment to answer with their offers
  // arriving from a Buy, Sell or "Make an offer" link
  if (swapStart) {
    const { from, to, mode: want } = swapStart;
    swapStart = null;
    if (want) mode = want;
    if (coins.includes(from)) fromCoin = from;
    if (coins.includes(to)) toCoin = to;
    if (fromCoin === toCoin) {
      const other = coins.find((c) => c !== fromCoin);
      if (from) toCoin = other;
      else fromCoin = other;
    }
  }

  const pairOf = (a, b) => [a, b].sort().join("-");
  const nowBtn = h("button", { type: "button", "aria-pressed": "true" }, "Swap now");
  const offerBtn = h("button", { type: "button", "aria-pressed": "false" }, "Set my rate");
  const fromIcon = h("span", { class: "qs-icon" });
  const toIcon = h("span", { class: "qs-icon" });
  const fromSel = h("select", { "aria-label": "Coin to send" }, coins.map((c) => h("option", { value: c, selected: c === fromCoin }, c)));
  const toSel = h("select", { "aria-label": "Coin to receive" }, coins.map((c) => h("option", { value: c, selected: c === toCoin }, c)));
  const fromAmt = h("input", { class: "qs-input num", type: "text", inputmode: "decimal", placeholder: "0.0", "aria-label": "Amount to send" });
  const toAmt = h("input", { class: "qs-input num", type: "text", inputmode: "decimal", placeholder: "Quoted automatically", "aria-label": "Amount to receive" });
  const fromMeta = h("p", { class: "qs-meta num" }, "Loading balance…");
  const fromLeast = h("p", { class: "qs-meta num", hidden: true }); // the least that can be sent, always in sight
  const toMeta = h("p", { class: "qs-meta num" }, "Loading available offers…");
  const fillNote = h("p", { class: "qs-meta", hidden: true }, "Filled in at the usual rate. Change it if you like.");
  const arrives = h("p", { class: "qs-meta num", hidden: true }); // what is left of "You get" after the network fee
  let feeAddedTo = null; // "You get" as "Add the fee" left it
  let getTyped = false; // "You get" was typed by the person, so it is theirs: nothing here changes it
  const dirText = h("strong", {}, `${fromCoin} → ${toCoin}`);
  const modeHint = h("span", { class: "muted" }, "Takes best available offers");
  const cta = h("button", { type: "button", class: "qs-cta" }, "Review swap");
  const hiddenBox = h("div", { role: "status" }); // offers left out because their makers are not saved
  const noneBox = h("div", { role: "status" }); // "nobody offers this right now", where it cannot be missed
  const optionsBox = h("section", { class: "card qs-more" }); // Swap now: what else can be had for the coin being sent
  const takeBox = h("section", { class: "card qs-more", hidden: true }); // Swap now: each offer for the coins chosen, to pick one
  let picked = null; // the offer picked there
  const rateBox = h("section", { class: "card qs-more" }); // Set my rate: the usual rate, and yours
  const partsOn = h("input", { type: "checkbox", id: "qs-parts", checked: true });
  const partsNote = h("p", { class: "muted qs-basis", "aria-live": "polite" });
  const partsBox = h("section", { class: "card qs-more" }, // Set my rate: whether the offer can be split
    h("label", { class: "check", for: "qs-parts" }, partsOn, h("span", {}, "Let people take part of this offer")), partsNote);
  const othersBox = h("section", { class: "card qs-more" }); // Set my rate: other people's offers on these coins
  const errorBoxSlot = h("div", {});
  const quoteSlot = h("div", { class: "qs-quote" });

  // how much to send: 25 / 50 / 75 / 100 % of what is free, and a slider, as on Markets
  let bookPair = null; // the pair `book` is for
  let fromSlider = false;
  const pctButtons = [25, 50, 75, 100].map((p) => h("button", { type: "button", class: "secondary small", onclick: () => setShare(p, false) }, `${p}%`));
  const slider = h("input", { type: "range", min: "0", max: "100", step: "1", value: "0", "aria-label": "How much of your coins to send, in percent" });
  const shareNote = h("div", { class: "muted shares-note", "aria-live": "polite" });
  const shares = h("div", { class: "shares" }, h("div", { class: "pcts", role: "group", "aria-label": "Send a share of your coins" }, pctButtons), slider, shareNote);
  /** The most of the coin being sent that is free: not promised to offers, less the fee of locking it (null: not known). */
  function sendMax() {
    const pair = pairOf(fromCoin, toCoin);
    if (!book || bookPair !== pair) return null;
    const units = pair.split("-")[0] === fromCoin ? book.offerable_base_units : book.offerable_quote_units;
    return units === null || units === undefined ? null : BigInt(units);
  }
  function setShare(p, viaSlider) {
    const max = sendMax();
    if (max === null) return;
    const x = (max * BigInt(p)) / 100n;
    fromAmt.value = x > 0n ? fmtUnits(x, fromCoin) : "";
    if (mode === "now") toAmt.value = ""; // the quote works it out
    fromSlider = viaSlider; // while the slider is being dragged it is left where the hand put it
    fillGet(true);
    amountChanged();
    fromSlider = false;
  }
  /** A changed amount makes the quote on screen out of date. */
  function amountChanged() {
    errorBoxSlot.replaceChildren();
    quote = null;
    drawQuote();
    fillGet(false);
    showShares();
    drawLeast();
    drawTake();
    drawRate();
    drawParts();
  }
  slider.addEventListener("input", () => setShare(Number(slider.value), true));
  /** The network fee for collecting the coin received, to 8 decimals (null: not known yet). */
  function claimFee() {
    const pair = pairOf(fromCoin, toCoin), v = books.get(pair);
    const units = v && (pair.split("-")[0] === toCoin ? v.claim_fee_base_units : v.claim_fee_quote_units);
    return units ? BigInt(units) * 10n ** BigInt(8 - (DECIMALS[toCoin] ?? 8)) : null;
  }
  /** Under "You get": what reaches the wallet, and a button that adds the fee so that the amount wanted arrives. */
  function drawArrives() {
    const get = toScaled(toAmt.value), fee = claimFee();
    arrives.hidden = !get || !fee || get <= fee;
    if (arrives.hidden) return;
    const net = h("strong", {}, `${groupText(fmtScaled(get - fee))} ${toCoin}`), cost = `${groupText(fmtScaled(fee))} ${toCoin}`;
    if (feeAddedTo === toAmt.value) return redrawIn(arrives, ["About ", net, ` arrives in your wallet, after the network fee of about ${cost}.`]);
    const add = h("button", { type: "button", class: "secondary small" }, "Add the fee");
    add.addEventListener("click", () => {
      toAmt.value = feeAddedTo = fmtScaled(get + fee);
      getTyped = true;
      amountChanged();
      toAmt.focus();
    });
    redrawIn(arrives, [`The network fee, about ${cost}, comes out of this: about `, net, " arrives in your wallet. ", add]);
  }
  fromAmt.addEventListener("input", () => { fillGet(true); amountChanged(); });
  toAmt.addEventListener("input", () => { getTyped = true; amountChanged(); });
  partsOn.addEventListener("change", () => drawParts());
  /** The offer as typed, in the pair's first coin, with its price and the smallest part (null: not two amounts yet). */
  function typedOffer() {
    const pair = pairOf(fromCoin, toCoin);
    const fromIsBase = fromCoin === pair.split("-")[0];
    const send = toScaled(fromAmt.value), get = toScaled(toAmt.value);
    if (!send || !get) return null;
    const price = offerPrice(send, get, fromIsBase), amount = fromIsBase ? send : get;
    if (price <= 0n) return { fromIsBase, amount, price, part: amount };
    const v = books.get(pair);
    const least = (units, coin) => BigInt(units ?? 0) * 10n ** BigInt(8 - (DECIMALS[coin] ?? 8));
    const [base, quoteCoin] = pair.split("-");
    const part = partsOn.checked ? smallestPart(amount, price, least(v?.least_base_units, base), least(v?.least_quote_units, quoteCoin)) : amount;
    return { fromIsBase, amount, price, part };
  }
  function drawParts() {
    partsBox.hidden = mode !== "offer";
    if (partsBox.hidden) return;
    const o = typedOffer();
    let text;
    if (!partsOn.checked) text = "Someone has to take all of it in one swap, so fewer people can.";
    else if (!o || o.price <= 0n) text = "The smallest part is a tenth of your offer. What is left stays on offer.";
    else if (o.part === o.amount) text = "This offer is too small to split: network fees would take too much of each part.";
    else {
      const other = (o.part * o.price) / 100000000n;
      const [gives, gets] = o.fromIsBase ? [o.part, other] : [other, o.part];
      text = `Someone can take as little as ${roughUnits(gives, fromCoin)} ${fromCoin} for ${roughUnits(gets, toCoin)} ${toCoin}. What is left stays on offer. You pay network fees for each part taken.`;
    }
    if (partsNote.textContent !== text) partsNote.textContent = text;
  }
  /** Brings the buttons, slider and note in line with the amount typed and what is free. */
  function showShares() {
    const max = sendMax();
    const x = toScaled(fromAmt.value);
    const step = 10n ** BigInt(8 - (DECIMALS[fromCoin] ?? 8));
    const cost = x ? x / step : null;
    const usable = max !== null && max > 0n;
    for (const el of [...pctButtons, slider]) el.disabled = !usable;
    let pct = null;
    if (usable && cost !== null) pct = cost >= max ? 100 : Number((cost * 200n + max) / (2n * max));
    if (!fromSlider) slider.value = String(pct ?? 0);
    const within = cost !== null && max !== null && cost <= max; // an amount over the most is not "100%"
    pctButtons.forEach((el, i) => el.setAttribute("aria-pressed", String(within && pct === [25, 50, 75, 100][i])));
    if (max === null) shareNote.replaceChildren("");
    else if (max === 0n) shareNote.replaceChildren(`No ${fromCoin} is free to send: your offers and the network fee take what the wallet holds.`);
    else {
      const whole = `${groupText(fmtUnits(max, fromCoin))} ${fromCoin}`;
      if (cost === null || cost === 0n) shareNote.replaceChildren(`100% is ${whole}: all of your free ${fromCoin} except the network fee of locking it.`);
      else if (cost > max) shareNote.replaceChildren(h("strong", {}, `${groupText(fmtUnits(cost, fromCoin))} ${fromCoin}`), ` is more than the ${whole} you can send.`);
      else shareNote.replaceChildren(h("strong", {}, `${groupText(fmtUnits(cost, fromCoin))} ${fromCoin}`), ` is ${pct === 0 ? "less than 1%" : `${pct}%`} of the ${whole} you can send.`);
    }
  }

  function syncIcons() {
    fromIcon.replaceChildren(coinIcon(fromCoin, 24));
    toIcon.replaceChildren(coinIcon(toCoin, 24));
    fromSel.value = fromCoin;
    toSel.value = toCoin;
    dirText.textContent = `${fromCoin} → ${toCoin}`;
    modeHint.textContent = mode === "offer" ? "Leaves an offer on the book" : nobody() ? "No offers to take" : "Takes best available offers";
    toAmt.placeholder = mode === "now" ? "Quoted automatically" : "0.0";
    cta.textContent = mode === "offer" ? "Create offer" : nobody() ? "Set my rate instead" : "Review swap";
    nowBtn.setAttribute("aria-pressed", String(mode === "now"));
    offerBtn.setAttribute("aria-pressed", String(mode === "offer"));
  }

  function drawMeta() {
    const b = balances.find((x) => x.coin === fromCoin);
    if (!b) {
      fromMeta.textContent = `Your balance: — ${fromCoin}`;
    } else if (BigInt(b.confirmed_units ?? 0) === 0n) {
      fromMeta.replaceChildren(`Your balance: 0 ${fromCoin} · Add ${fromCoin} to your wallet to start this swap. `, h("a", { href: "#/wallet" }, `Receive ${fromCoin}`));
    } else {
      fromMeta.textContent = `Your balance: ${fmtUnits(b.confirmed_units, fromCoin)} ${fromCoin}`;
    }
    if (!book) {
      toMeta.textContent = "Checking available offers…";
      return;
    }
    const pair = pairOf(fromCoin, toCoin);
    const [base] = pair.split("-");
    const fromIsBase = fromCoin === base;
    const availUnits = fromIsBase ? BigInt(book.offered_quote_units ?? 0) : BigInt(book.offered_base_units ?? 0);
    const yours = fromIsBase ? (book.yours_bid_count ?? 0) : (book.yours_ask_count ?? 0);
    const count = (fromIsBase ? (book.bid_count ?? 0) : (book.ask_count ?? 0)) - yours; // only other people's can be taken
    if (count > 0) toMeta.textContent = `Available: ${fmtUnits(availUnits, toCoin)} ${toCoin} (${count} ${count === 1 ? "offer" : "offers"})`;
    else if (mode === "now") toMeta.textContent = peerCount === 0 ? "Looking for other dexds…" : looking() ? "Looking for offers…" : `No ${toCoin} on offer for ${fromCoin} right now.`;
    else toMeta.textContent = yours ? `You have ${yours === 1 ? "an offer" : `${yours} offers`} for ${fromCoin} → ${toCoin} already. Your coins stay in your wallet until someone takes it.` : "Your coins stay in your wallet until someone takes your offer.";
    drawNone(yours);
  }

  // ---- what other people offer

  /** Other people's offers in one direction: they give `to` and want `from`. `rows` is best first. null while loading. */
  function offersFor(from, to) {
    const pair = pairOf(from, to);
    const v = books.get(pair);
    if (!v) return null;
    const [base, quoteCoin] = pair.split("-");
    const isBase = from === base;
    const yours = (isBase ? v.yours_bid_count : v.yours_ask_count) ?? 0;
    return {
      from, to, base, quoteCoin,
      rows: (isBase ? v.bids : v.asks).filter((o) => !o.own),
      count: ((isBase ? v.bid_count : v.ask_count) ?? 0) - yours,
      units: BigInt((isBase ? v.offered_quote_units : v.offered_base_units) ?? 0),
    };
  }
  /** What taking the offer `o` of `x` (from `offersFor`) means, in smallest units: `send` for `get` for all of it, `least` for
   * the smallest part. null when network fees would eat even the whole offer, so that it cannot be taken. */
  function terms(o, x) {
    const v = books.get(pairOf(x.from, x.to)), price = toScaled(o.price), ONE = 100000000n;
    const pow = (c) => 10n ** BigInt(8 - (DECIMALS[c] ?? 8));
    const all = BigInt(o.base_amount_units) * pow(x.base);
    if (!price || !all) return null;
    const max = (...n) => n.reduce((a, b) => (a > b ? a : b));
    const fromQuote = (BigInt(v?.least_quote_units ?? 0) * pow(x.quoteCoin) * ONE + price - 1n) / price;
    const small = max(BigInt(o.min_base_amount_units) * pow(x.base), BigInt(v?.least_base_units ?? 0) * pow(x.base), fromQuote);
    if (small > all) return null;
    const isBase = x.from === x.base;
    const cost = (b) => (isBase ? b : (b * price + ONE - 1n) / ONE), gain = (b) => (isBase ? (b * price) / ONE : b);
    return { id: o.order_id, send: cost(all), get: gain(all), least: cost(small), leastGet: gain(small), whole: small === all, price, person: o.person };
  }
  /** Other people's offers for the chosen swap that can be taken, best first. */
  function takeable() {
    const x = offersFor(fromCoin, toCoin);
    return x ? x.rows.map((o) => terms(o, x)).filter(Boolean) : [];
  }
  /** The least that can be sent: what the smallest offer takes and gives, or for an offer of one's own what network fees allow
   * at its rate (the usual one until both amounts are there), rounded up to four figures. null when not known. */
  function leastSend() {
    if (mode === "now") return takeable().reduce((a, t) => (!a || t.least < a.send ? { send: t.least, get: t.leastGet } : a), null);
    const pair = pairOf(fromCoin, toCoin), v = books.get(pair), isBase = pair.split("-")[0] === fromCoin;
    if (!v) return null;
    const scaled = (units, c) => BigInt(units ?? 0) * 10n ** BigInt(8 - (DECIMALS[c] ?? 8));
    const own = scaled(isBase ? v.least_base_units : v.least_quote_units, fromCoin), other = scaled(isBase ? v.least_quote_units : v.least_base_units, toCoin);
    const send = toScaled(fromAmt.value), get = toScaled(toAmt.value);
    const price = send && get ? offerPrice(send, get, isBase) : usualRate()?.price;
    if (!price || price <= 0n) return null;
    const ONE = 100000000n, needed = isBase ? (other * ONE + price - 1n) / price : (other * price + ONE - 1n) / ONE;
    const least = needed > own ? needed : own;
    if (least <= 0n) return null;
    const step = 10n ** BigInt(Math.max(0, least.toString().length - 4));
    return { send: ((least + step - 1n) / step) * step, get: null };
  }
  function drawLeast() {
    const m = leastSend(), send = toScaled(fromAmt.value);
    fromLeast.hidden = !m;
    if (!m) return;
    fromLeast.classList.toggle("low", Boolean(send && send < m.send));
    const text = `Minimum: ${groupText(fmtScaled(m.send))} ${fromCoin}${m.get ? ` (gets ${groupText(fmtScaled(m.get))} ${toCoin})` : ""}`;
    if (fromLeast.textContent !== text) fromLeast.textContent = text;
  }
  /** The offer picked from the list, if it is still there and the amount typed fits it. An offer that is renewed gets a new
   * id, so one with the same terms is the same offer. */
  function pickedOffer() {
    if (!picked || mode !== "now") return null;
    const all = takeable(), send = toScaled(fromAmt.value);
    const same = all.find((t) => t.id === picked.id) ?? all.find((t) => t.send === picked.send && t.get === picked.get && t.least === picked.least);
    return same && send && send >= same.least && send <= same.send ? same : null;
  }
  /** Picks one offer: fills in what it takes, unless what is typed fits it already. */
  function pick(t) {
    picked = t;
    if (!pickedOffer()) {
      fromAmt.value = fmtScaled(t.least);
      toAmt.value = "";
    }
    amountChanged();
    fromAmt.scrollIntoView({ block: "center" });
    fromAmt.focus();
  }
  function drawTake() {
    const all = mode === "now" ? takeable() : [];
    takeBox.hidden = !all.length;
    if (takeBox.hidden) return;
    const x = offersFor(fromCoin, toCoin), mine = pickedOffer();
    modeHint.textContent = mine ? "Takes the offer you picked" : "Takes best available offers";
    const amount = (n, c) => `${groupText(fmtScaled(n))} ${c}`;
    redrawIn(takeBox, [h("h2", {}, `${toCoin} you can get for ${fromCoin}`), h("ul", { class: "hm-list" }, all.slice(0, 8).map((t) => h("li", { class: "hm-route" },
      h("span", { class: "hm-route-text num" }, h("strong", {}, `${amount(t.get, toCoin)} for ${amount(t.send, fromCoin)}`),
        h("small", { class: "muted" }, `${rateWords(t.price, x.base, x.quoteCoin)} · ${t.whole ? "all of it, in one swap" : `or part of it, from ${amount(t.least, fromCoin)}`}`),
        t.person ? h("small", { class: "muted" }, "From ", who(t.person), " ", t.person.name ? null : h("button", { type: "button", class: "secondary small", "data-save": t.person.code }, "Save")) : null),
      mine?.id === t.id ? h("span", { class: "tag ok" }, "Picked")
        : h("button", { type: "button", class: "secondary small", "data-offer": t.id, "aria-label": `Pick ${amount(t.get, toCoin)} for ${amount(t.send, fromCoin)}` }, "Pick")))),
      all.length > 8 ? h("p", { class: "muted" }, `and ${all.length - 8} more`) : null].filter(Boolean));
  }
  // on the box, as redrawIn may keep the buttons that are there
  takeBox.addEventListener("click", (e) => {
    const code = e.target.dataset?.save;
    if (code) return void askName(code).then((saved) => saved && refreshData()).catch(() => {});
    const t = takeable().find((o) => o.id === e.target.dataset?.offer);
    if (t) pick(t);
  });

  /** Nobody else offers the chosen swap, and that is known (not still loading, and there are others to hear from). */
  function nobody() {
    return !looking() && peerCount !== 0 && offersFor(fromCoin, toCoin)?.count === 0;
  }
  /** Too soon to say that there are no offers: none has been heard at all, and it was only just asked. */
  function looking() {
    return !asked && ![...books.values()].some((v) => countOf(v) > 0);
  }
  function setMode(m) {
    if (m !== mode && (!getTyped || fromAmt.value.trim())) { toAmt.value = ""; getTyped = false; }
    mode = m;
    quote = null;
    errorBoxSlot.replaceChildren();
    drawQuote();
    drawAll();
  }
  function choose(from, to) {
    if (from !== fromCoin) fromAmt.value = "";
    toAmt.value = "";
    getTyped = false;
    fromCoin = from;
    toCoin = to;
    quote = null;
    errorBoxSlot.replaceChildren();
    drawQuote();
    refreshData().catch(() => {});
  }
  function drawHidden() {
    const n = books.get(pairOf(fromCoin, toCoin))?.hidden_count ?? 0;
    redrawIn(hiddenBox, n ? [h("div", { class: "notice" }, `${n === 1 ? "1 offer on these coins is" : `${n} offers on these coins are`} hidden, because you only want offers from people you saved. `,
      h("button", { type: "button", class: "secondary small" }, "Show everyone's"))] : []);
  }
  hiddenBox.addEventListener("click", async (e) => {
    if (e.target.tagName !== "BUTTON") return;
    if (await guarded(errorBoxSlot, e.target, () => rpc("people.only_saved", { enabled: false }))) await refreshData();
  });
  function drawNone(yours) {
    const show = mode === "now" && nobody();
    redrawIn(noneBox, show ? [h("div", { class: "alert warn" },
      h("strong", {}, `Nobody is offering ${toCoin} for ${fromCoin} right now.`),
      h("span", { class: "fix" }, yours ? [`The only ${yours === 1 ? "offer is" : "offers are"} yours: `, h("a", { href: "#/offers" }, "see My Offers"), ". "] : null,
        "Pick another swap below, or set your own rate and wait for someone to take it."))] : []);
  }

  /** One swap someone's offers make possible: what it costs, how much there is, and a button to pick it. */
  function optionRow(o) {
    const picked = o.from === fromCoin && o.to === toCoin;
    const best = o.rows[0];
    return h("li", { class: "hm-route" },
      h("span", { class: "hm-route-icons", "aria-hidden": "true" }, coinIcon(o.from, 24), "→", coinIcon(o.to, 24)),
      h("span", { class: "hm-route-text" }, h("strong", {}, `${o.from} → ${o.to}`),
        h("small", { class: "muted num" }, best ? `${rateWords(toScaled(best.price), o.base, o.quoteCoin)} at best · ` : "", `up to ${roughUnits(o.units, o.to)} ${o.to}`)),
      picked ? h("span", { class: "tag ok" }, "Chosen")
        : h("button", { type: "button", class: "secondary small", "aria-label": `Choose ${o.from} to ${o.to}`, onclick: () => choose(o.from, o.to) }, "Choose"));
  }
  function drawOptions() {
    optionsBox.hidden = mode !== "now";
    if (optionsBox.hidden) return;
    const find = (from, tos) => tos.map((to) => offersFor(from, to)).filter((o) => o?.count > 0);
    const here = find(fromCoin, coins.filter((c) => c !== fromCoin));
    const loading = looking() || pairs.some((p) => !books.has(p));
    const kids = [h("h2", {}, `What you can get for ${fromCoin} now`)];
    if (here.length) kids.push(h("ul", { class: "hm-list" }, here.map(optionRow)));
    else if (loading) kids.push(h("p", { class: "muted" }, "Looking for offers…"));
    else if (peerCount === 0) kids.push(h("p", { class: "muted" }, "Looking for other dexds. Their offers show here once dexd finds them."));
    else {
      const elsewhere = coins.filter((c) => c !== fromCoin).flatMap((c) => find(c, coins.filter((x) => x !== c)));
      kids.push(h("p", { class: "muted" }, `Nobody is offering anything for ${fromCoin} right now.`));
      if (elsewhere.length) kids.push(h("h3", {}, "Other swaps on offer"), h("ul", { class: "hm-list" }, elsewhere.map(optionRow)));
      else kids.push(h("p", { class: "muted" }, "There are no other offers either."));
    }
    redrawIn(optionsBox, kids);
  }

  // ---- setting your own rate

  /** The usual rate for the chosen swap, as the pair's price, and where it comes from. Never one that gives less than
   * someone already offers: a single odd offer could otherwise drag it down. null when none is known. */
  function usualRate() {
    const pair = pairOf(fromCoin, toCoin);
    const v = books.get(pair);
    const usual = v?.suggested_price ? toScaled(v.suggested_price) : null;
    if (!usual) return null;
    const isBase = fromCoin === pair.split("-")[0];
    const best = toScaled(offersFor(fromCoin, toCoin)?.rows[0]?.price ?? "");
    if (best && (isBase ? best > usual : best < usual)) return { price: best, basis: "the best offer you could take now", isBase };
    return { price: usual, basis: v.suggested_basis, isBase };
  }
  /** What `send` comes to at the usual rate, tidied for reading (null: no rate, or no amount yet). */
  function usualGet() {
    const send = toScaled(fromAmt.value), rate = usualRate();
    return send && rate ? toScaled(tidyPrice(fmtScaled(atPrice(send, rate.price, rate.isBase)))) : null;
  }
  /** "Set my rate": fills in "You get" as a starting point, until the person types their own. It is worked out again only
   * for another amount to send, never because the offers changed: a figure must not move just as it is agreed to. */
  function fillGet(sendChanged) {
    if (mode === "offer") {
      if (sendChanged && !toAmt.value.trim()) getTyped = false;
      if (!getTyped && (sendChanged || !toAmt.value.trim())) {
        const get = usualGet();
        toAmt.value = get ? fmtScaled(get) : "";
      }
    }
    fillNote.hidden = mode !== "offer" || getTyped || !toAmt.value;
    drawArrives();
  }

  function drawRate() {
    rateBox.hidden = mode !== "offer";
    if (rateBox.hidden) return;
    const pair = pairOf(fromCoin, toCoin);
    const [base, quoteCoin] = pair.split("-");
    const isBase = fromCoin === base;
    const v = books.get(pair);
    const rate = usualRate();
    const usual = rate?.price;
    const send = toScaled(fromAmt.value), get = toScaled(toAmt.value);
    const kids = [h("h2", {}, "The rate")];
    if (!v) kids.push(h("p", { class: "muted" }, "Looking for the usual rate…"));
    else if (!usual) {
      kids.push(h("p", { class: "muted" }, "No usual rate is known: nobody else has offered these coins for each other. ",
        S.prices?.enabled ? "The price sites have none either. Check an exchange before you set yours."
          : [isDevice ? "Check an exchange first." : ["You can ", h("a", { href: "#/settings" }, "switch on outside prices"), " to see one, or check an exchange first."]]));
    } else {
      kids.push(h("p", { class: "qs-rate num" }, "Usual rate: ", h("strong", {}, rateWords(usual, base, quoteCoin, true))));
      const suggested = usualGet();
      if (suggested) {
        const use = h("button", { type: "button", class: "secondary small" }, "Use this rate");
        use.addEventListener("click", () => { toAmt.value = fmtScaled(suggested); getTyped = false; amountChanged(); toAmt.focus(); });
        kids.push(h("p", { class: "qs-rate num" }, `${groupText(fmtScaled(send))} ${fromCoin} is about ${groupText(fmtScaled(suggested))} ${toCoin} `, get === suggested ? null : use));
      } else kids.push(h("p", { class: "muted" }, `Enter how much ${fromCoin} you send to see what it comes to.`));
      if (send && get && suggested) {
        const off = ((get > suggested ? get - suggested : suggested - get) * 100n) / suggested;
        if (off > 10n) kids.push(h("div", { class: "alert warn", role: "status" }, get > suggested
          ? `You ask ${off >= 1000n ? "more than 10 times" : `about ${off}% more than`} the usual rate, so nobody may take it.`
          : `You would get about ${off}% less than the usual rate. Check it before you create the offer.`));
      }
      kids.push(h("p", { class: "muted qs-basis" }, "This is ", rate.basis, ". A starting point, not advice."));
    }
    if (send && get) {
      const mine = offerPrice(send, get, isBase);
      if (mine > 0n) kids.push(h("p", { class: "qs-rate num" }, "Your rate: ", h("strong", {}, rateWords(mine, base, quoteCoin, true))));
    }
    const last = trades.find((t) => t.pair === pair);
    const b = last && toScaled(last.base_amount), q = last && toScaled(last.quote_amount);
    if (b && q) kids.push(h("p", { class: "muted num qs-basis" }, `Last swap seen: ${rateWords((q * 100000000n) / b, base, quoteCoin, true)}, ${when(last.time)}.`));
    redrawIn(rateBox, kids);
  }

  /** Other people's offers on these two coins: the ones competing with yours, and the ones you could take instead. */
  function drawOthers() {
    othersBox.hidden = mode !== "offer";
    if (othersBox.hidden) return;
    const same = offersFor(toCoin, fromCoin), take = offersFor(fromCoin, toCoin);
    if (!same || !take) return redrawIn(othersBox, [h("h2", {}, "Other people's offers"), h("p", { class: "muted" }, "Looking for offers…")]);
    // an offer gives its first coin when it is selling, the second when it is buying
    const gives = (o, coin, base) => (coin === base ? BigInt(o.base_amount_units) : (BigInt(o.base_amount_units) * toScaled(o.price)) / 100000000n);
    const rows = (x) => h("ul", { class: "qs-offers num" }, x.rows.slice(0, 5).map((o) => h("li", {},
      h("span", {}, rateWords(toScaled(o.price), x.base, x.quoteCoin)),
      h("span", { class: "muted" }, `${roughUnits(gives(o, x.to, x.base), x.to)} ${x.to}`))),
      x.count > 5 ? h("li", {}, h("span", { class: "muted" }, `and ${x.count - Math.min(5, x.rows.length)} more`)) : null);
    const kids = [h("h2", {}, "Other people's offers")];
    if (!same.count && !take.count) kids.push(h("p", { class: "muted" }, peerCount === 0 ? "Looking for other dexds. Their offers show here once dexd finds them." : looking() ? "Looking for offers…" : `None for ${fromCoin} and ${toCoin} right now: yours would be the first.`));
    if (same.count) kids.push(h("h3", {}, `Also offering ${fromCoin} for ${toCoin}`), rows(same));
    if (take.count) {
      const now = h("button", { type: "button", class: "secondary small", onclick: () => setMode("now") }, "Swap now instead");
      kids.push(h("h3", {}, `Offering ${toCoin} for your ${fromCoin}`), rows(take), h("p", { class: "qs-basis" }, "You could take one of these without waiting. ", now));
    }
    redrawIn(othersBox, kids);
  }

  function drawAll() {
    syncIcons();
    drawMeta();
    drawHidden();
    fillGet(false);
    showShares();
    drawLeast();
    drawTake();
    drawOptions();
    drawRate();
    drawParts();
    drawOthers();
  }

  function drawQuote() {
    if (!quote) { quoteSlot.replaceChildren(); return; }
    const startBtn = h("button", { type: "button", class: "qs-cta" }, "Start swap");
    startBtn.addEventListener("click", async () => {
      startBtn.disabled = true;
      errorBoxSlot.replaceChildren();
      try {
        const res = await rpc("swap.start", { quote_id: quote.quote_id });
        const first = res.swaps?.[0];
        if (first) {
          say("Swap started.");
          location.hash = `#/swap/${first.swap_id}`;
        }
      } catch (e) {
        errorBoxSlot.replaceChildren(errorBox(e));
        startBtn.disabled = false;
      }
    });
    quoteSlot.replaceChildren(h("div", { class: "card" },
      h("h3", {}, "Review quote"),
      h("dl", { class: "qs-quote-grid" },
        h("dt", {}, "You send"), h("dd", { class: "num" }, quote.give),
        h("dt", {}, "Network fee on top"), h("dd", { class: "num" }, quote.fees?.[0]?.text ?? "—"),
        h("dt", {}, "You get"), h("dd", { class: "num" }, quote.get),
        h("dt", {}, "Network fee out of it"), h("dd", { class: "num" }, quote.fees?.[1]?.text ?? "—"),
        h("dt", {}, "Arrives in your wallet"), h("dd", { class: "num qs-arrives" }, quote.receive),
        h("dt", {}, "Rate"), h("dd", { class: "num" }, quote.price),
        quote.fills?.some((f) => f.person) ? [h("dt", {}, "From"), h("dd", {}, [...new Map(quote.fills.filter((f) => f.person).map((f) => [f.person.code, f.person])).values()].map((p) => h("div", {}, who(p))))] : null),
      ...(quote.warnings ?? []).map((w) => h("div", { class: "alert warn" }, w)),
      startBtn));
  }

  async function refreshData() {
    syncIcons();
    const pair = pairOf(fromCoin, toCoin);
    if (bookPair !== pair) { book = books.get(pair) ?? null; bookPair = pair; }
    drawAll();
    const [bs, bk, peers] = await Promise.all([
      rpc("wallet.balance").catch(() => balances),
      rpc("book.get", { pair, depth: 20 }).catch(() => null),
      rpc("net.info").then((n) => (n.peers || []).length).catch(() => null),
    ]);
    balances = bs ?? [];
    peerCount = peers;
    if (bk) books.set(pair, bk);
    if (pair === pairOf(fromCoin, toCoin)) { // the coins may have been changed while this was being fetched
      book = bk;
      bookPair = pair;
    }
    drawAll();
    await Promise.all(pairs.filter((p) => p !== pair).map((p) => rpc("book.get", { pair: p, depth: 20 }).then((v) => books.set(p, v)).catch(() => {})));
    drawAll();
  }

  fromSel.addEventListener("change", () => {
    const next = fromSel.value;
    if (next === toCoin) toCoin = fromCoin;
    fromCoin = next;
    fromAmt.value = toAmt.value = ""; // an amount of one coin means nothing in another
    getTyped = false;
    quote = null;
    drawQuote();
    refreshData();
  });
  toSel.addEventListener("change", () => {
    const next = toSel.value;
    if (next === fromCoin) { fromCoin = toCoin; fromAmt.value = ""; }
    toCoin = next;
    toAmt.value = "";
    getTyped = false;
    quote = null;
    drawQuote();
    refreshData();
  });
  const flipBtn = h("button", { type: "button", class: "qs-flip", title: "Flip coins", "aria-label": "Flip coins" }, "⇅");
  flipBtn.addEventListener("click", () => {
    [fromCoin, toCoin] = [toCoin, fromCoin];
    [fromAmt.value, toAmt.value] = [toAmt.value, fromAmt.value];
    if (mode === "offer" && !getTyped) toAmt.value = ""; // worked out again for the other way round
    quote = null;
    drawQuote();
    refreshData();
  });
  nowBtn.addEventListener("click", () => setMode("now"));
  offerBtn.addEventListener("click", () => setMode("offer"));

  cta.addEventListener("click", async () => {
    if (mode === "now" && nobody()) return setMode("offer");
    errorBoxSlot.replaceChildren();
    quote = null;
    drawQuote();
    const send = fromAmt.value.trim();
    const get = toAmt.value.trim();
    if (mode === "now") {
      if (!send && !get) {
        errorBoxSlot.replaceChildren(h("div", { class: "alert warn" }, `Enter an amount of ${fromCoin} to send or ${toCoin} to receive.`));
        return;
      }
      cta.disabled = true;
      try {
        const params = send ? { give: `${send} ${fromCoin}`, get: toCoin } : { give: fromCoin, get: `${get} ${toCoin}` };
        const one = send ? pickedOffer() : null;
        quote = await rpc("swap.quote", one ? { ...params, order_id: one.id } : params);
        drawQuote();
      } catch (e) {
        errorBoxSlot.replaceChildren(errorBox(e));
      } finally {
        cta.disabled = false;
      }
    } else {
      if (!send || !get) {
        errorBoxSlot.replaceChildren(h("div", { class: "alert warn" }, `Enter both the ${fromCoin} you send and the ${toCoin} you want to get.`));
        return;
      }
      const pair = pairOf(fromCoin, toCoin);
      const [base] = pair.split("-");
      const fromIsBase = fromCoin === base;
      const side = fromIsBase ? "sell" : "buy";
      const amount = fromIsBase ? send : get;
      const sendUnits = toScaled(send), getUnits = toScaled(get);
      if (!sendUnits || !getUnits) {
        errorBoxSlot.replaceChildren(h("div", { class: "alert warn" }, "Enter both amounts as plain numbers above zero, with at most 8 decimals."));
        return;
      }
      const price = offerPrice(sendUnits, getUnits, fromIsBase);
      if (price <= 0n) {
        errorBoxSlot.replaceChildren(h("div", { class: "alert warn" }, "That rate is too small to offer. Check both amounts."));
        return;
      }
      cta.disabled = true;
      try {
        const params = { pair, side, amount, price: fmtScaled(price) };
        const { part, amount: all } = typedOffer();
        if (part < all) params.min_amount = fmtScaled(part);
        const made = await rpc("orders.create", params);
        errorBoxSlot.replaceChildren(h("div", { class: "alert ok" }, made.summary, " ", h("a", { href: "#/offers" }, "See my offers")));
      } catch (e) {
        errorBoxSlot.replaceChildren(errorBox(e));
      } finally {
        cta.disabled = false;
      }
    }
  });

  const body = h("div", { class: "qs-wrap" },
    h("div", { class: "qs-modes" }, nowBtn, offerBtn),
    h("div", { class: "qs-stack" },
      h("section", { class: "qs-card" },
        h("div", { class: "qs-card-label" }, "You send"),
        h("div", { class: "qs-row" }, h("div", { class: "qs-coin" }, fromIcon, fromSel), fromAmt),
        fromMeta,
        fromLeast,
        shares),
      flipBtn,
      h("section", { class: "qs-card" },
        h("div", { class: "qs-card-label" }, "You get"),
        h("div", { class: "qs-row" }, h("div", { class: "qs-coin" }, toIcon, toSel), toAmt),
        fillNote,
        arrives,
        toMeta)),
    hiddenBox,
    noneBox,
    rateBox,
    partsBox,
    h("div", { class: "qs-summary" },
      h("div", { class: "qs-summary-row" }, dirText, modeHint)),
    cta,
    errorBoxSlot,
    quoteSlot,
    takeBox,
    optionsBox,
    othersBox);

  drawAll();
  page("Swap", h("h1", {}, "Swap"), h("p", { class: "lead" }, "Pick what you send and what you get — no buy/sell pair math needed."), backupBanner(), body);
  await refreshData().catch(() => {});
  // ask to hear every pair's offers: Home does this too, but this may be the first page opened
  Promise.all(pairs.map((p) => rpc("book.watch", { pair: p }).catch(() => {}))).then(() => refreshData()).catch(() => {});
  setTimeout(() => { asked = true; drawAll(); }, 6000);
  rpc("trades.recent", { limit: 1000 }).then((r) => { trades = r.trades || []; drawRate(); }).catch(() => {});
  every(15000, () => refreshData().catch(() => {}));
  listen("book.subscribe", {}, (n) => {
    if (n.kind === "missed") return void refreshData().catch(() => {});
    if (n.kind !== "book") return;
    books.set(n.pair, n.book);
    if (n.pair === pairOf(fromCoin, toCoin)) { book = n.book; bookPair = n.pair; }
    drawAll();
  });
}

// ---------------------------------------------------------------- routing

async function route() {
  if (S.showingWords) return; // never replace the recovery words before the user has moved on
  stopAll();
  document.querySelectorAll("dialog.modal").forEach((d) => d.remove());
  readToken();
  if (pairCode) return viewPair();
  if (!token) return connectHelp();
  liveConnect();
  try {
    await refresh();
  } catch (e) {
    return connectHelp(e);
  }
  const [, name = "", arg] = location.hash.split("/");
  if (!S.wallet.exists) return isDevice ? viewNoWalletHere() : viewSetup();
  if (name === "backup" && S.wallet.unlocked) return viewBackup();
  if (name === "settings") return viewSettings();
  if (name === "people") return viewPeople();
  if (!S.wallet.unlocked) return viewUnlock();
  if (name === "wallet") return viewWallet();
  if (name === "history") return viewHistory();
  if (name === "offers") return viewMyOffers();
  if (name === "swap" && !arg) return viewQuickSwap();
  if (name === "swap" && arg) return viewProgress(arg);
  if (name === "" || name === "home") return viewHome();
  if (SHOW_MARKETS) return viewMarkets();
  // an old link or bookmark to Markets
  if (name === "markets") return location.replace("#/swap");
  return viewHome();
}
/** route(), then the swap bar for the page now showing. */
async function go() {
  await route();
  drawSwapBar().catch(() => {});
}

addEventListener("hashchange", go);
// the words exist only in this page: warn before leaving while they are showing
addEventListener("beforeunload", (e) => {
  if (S.showingWords) e.preventDefault();
});
// keep the header (lock state) current without redrawing the page the user is typing in
setInterval(() => token && refresh().catch(() => {}), 15000);
onChange(["wallet"], () => token && refresh().then(drawSwapBar).catch(() => {}), true);
onChange(["swaps"], () => drawSwapBar().catch(() => {}), true);
setInterval(() => drawSwapBar().catch(() => {}), 30000);
go();
