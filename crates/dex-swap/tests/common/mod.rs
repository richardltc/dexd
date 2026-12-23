// A simulated world for the swap machine (shared by the scenario and property tests).
#![allow(dead_code)]
use bitcoin::hashes::{Hash, sha256};
use dex_swap::*;
use dex_types::CoinId;

pub const T0: u32 = 1_700_000_000;
pub const SECRET: [u8; 32] = [7; 32];
const G: [u8; 33] = [0x02, 0x79, 0xBE, 0x66, 0x7E, 0xF9, 0xDC, 0xBB, 0xAC, 0x55, 0xA0, 0x62, 0x95, 0xCE, 0x87, 0x0B, 0x07, 0x02, 0x9B, 0xFC, 0xDB, 0x2D, 0xCE, 0x28, 0xD9, 0x59, 0xF2, 0x81, 0x5B, 0x16, 0xF8, 0x17, 0x98];
const G2: [u8; 33] = [0x02, 0xC6, 0x04, 0x7F, 0x94, 0x41, 0xED, 0x7D, 0x6D, 0x30, 0x45, 0x40, 0x6E, 0x95, 0xC0, 0x7C, 0xD8, 0x5C, 0x77, 0x8E, 0x4B, 0x8C, 0xEF, 0x3C, 0xA7, 0xAB, 0xAC, 0x09, 0xB9, 0x5C, 0x70, 0x9E, 0xE5];
const G3: [u8; 33] = [0x02, 0xF9, 0x30, 0x8A, 0x01, 0x92, 0x58, 0xC3, 0x10, 0x49, 0x34, 0x4F, 0x85, 0xF8, 0x9D, 0x52, 0x29, 0xB5, 0x31, 0xC8, 0x45, 0x83, 0x6F, 0x99, 0xB0, 0x86, 0x01, 0xF1, 0x13, 0xBC, 0xE0, 0x36, 0xF9];
const G4: [u8; 33] = [0x02, 0xE4, 0x93, 0xDB, 0xF1, 0xC1, 0x0D, 0x80, 0xF3, 0x58, 0x1E, 0x49, 0x04, 0x93, 0x0B, 0x14, 0x04, 0xCC, 0x6C, 0x13, 0x90, 0x0E, 0xE0, 0x75, 0x84, 0x74, 0xFA, 0x94, 0xAB, 0xE8, 0xC4, 0xCD, 0x13];

pub fn secret_hash() -> [u8; 32] {
    sha256::Hash::hash(&SECRET).to_byte_array()
}

pub fn proposal() -> Proposal {
    Proposal { swap_id: [1; 32], order_id: [2; 32], coin_a: CoinId::Ltc, coin_b: CoinId::Rdd, amount_a: 1_000, amount_b: 5_000, taker_recipient_pk_a: Key33(G), taker_refund_pk_b: Key33(G2) }
}

pub fn side_ctx_defaults() -> (SideCtx, SideCtx) {
    // LTC: 6 confirmations x 150 s; RDD: 30 x 60 s
    (SideCtx { chain_time: T0, min_conf: 6, target_secs: 150, paused: false, caught_up: true }, SideCtx { chain_time: T0, min_conf: 30, target_secs: 60, paused: false, caught_up: true })
}

pub fn make_terms() -> Terms {
    let (a, b) = side_ctx_defaults();
    let (t1, t2) = propose_timelocks(T0, a.min_conf * a.target_secs, b.min_conf * b.target_secs);
    Terms { secret_hash: secret_hash(), maker_refund_pk_a: Key33(G3), maker_recipient_pk_b: Key33(G4), t1, t2, n_a: 6, n_b: 30 }
}

#[derive(Clone, Debug)]
pub struct Spend {
    pub secret: Option<[u8; 32]>,
    pub conf: u32,
}

#[derive(Clone, Debug)]
pub struct Htlc {
    pub value: u64,
    pub conf: u32,
    pub spend: Option<Spend>,
}

#[derive(Clone, Debug)]
pub struct Chain {
    pub time: u32,
    pub target: u32,
    acc: u32,
    pub htlc: Option<Htlc>,
    pub locktime: u32,
    /// Raw transactions waiting for the next block.
    queued: Vec<Vec<u8>>,
    /// Coins each party holds on this chain, in the simplified accounting of the test.
    pub taker_gets: u64,
    pub maker_gets: u64,
    pub refunded_to_funder: u64,
}

impl Chain {
    fn new(target: u32, locktime: u32) -> Chain {
        Chain { time: T0, target, acc: 0, htlc: None, locktime, queued: vec![], taker_gets: 0, maker_gets: 0, refunded_to_funder: 0 }
    }

    fn obs(&self) -> Option<HtlcObs> {
        self.htlc.as_ref().map(|h| HtlcObs { txid: [9; 32], vout: 0, value: h.value, confirmations: h.conf, spend: h.spend.as_ref().map(|s| SpendObs { confirmations: s.conf, secret: s.secret }) })
    }

    /// A transaction reaches the mempool (and is visible with 0 confirmations).
    fn broadcast(&mut self, raw: &[u8]) {
        match raw[0] {
            0 if self.htlc.is_none() => {
                let value = u64::from_le_bytes(raw[1..9].try_into().unwrap());
                self.htlc = Some(Htlc { value, conf: 0, spend: None });
            }
            1 => {
                if let Some(h) = self.htlc.as_mut().filter(|h| h.spend.is_none()) {
                    let secret: [u8; 32] = raw[1..33].try_into().unwrap();
                    h.spend = Some(Spend { secret: Some(secret), conf: 0 });
                }
            }
            2 => {
                // a refund before the locktime is not accepted by any node
                if self.time >= self.locktime
                    && let Some(h) = self.htlc.as_mut().filter(|h| h.spend.is_none())
                {
                    h.spend = Some(Spend { secret: None, conf: 0 });
                }
            }
            _ => {}
        }
    }

    fn advance(&mut self, dt: u32) {
        self.time += dt;
        self.acc += dt;
        while self.acc >= self.target {
            self.acc -= self.target;
            if let Some(h) = self.htlc.as_mut() {
                h.conf += 1;
                if let Some(s) = h.spend.as_mut() {
                    s.conf += 1;
                }
            }
        }
    }

    /// Settles who ends up holding what, once a spend has confirmed.
    fn settle(&mut self) {
        if let Some(h) = &self.htlc
            && let Some(s) = &h.spend
            && s.conf >= 1
        {
            let _ = (self.taker_gets, self.maker_gets);
        }
    }
}

/// Does what a party sends to a chain get there?
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Signal {
    Good,
    /// No connection: it keeps running, sees nothing new, and knows that nothing was sent.
    None,
    /// Killed in the middle of its next send, which gets out or not. It is off from then on.
    KilledSending { got_out: bool },
}

pub struct Party {
    pub state: SwapState,
    pub online: bool,
    pub signal: Signal,
    /// What it last saw of the chains.
    seen: [Option<HtlcObs>; 2],
    seen_times: [u32; 2],
    inbox: Vec<SwapMessage>,
    pending: Vec<Event>,
    pub secret: Option<[u8; 32]>,
    pub broadcasts: Vec<(Side, Vec<u8>)>,
    /// (side, raw kind, local time, chain time of that side) for every broadcast.
    pub log: Vec<(Side, u8, u32, u32)>,
}

pub struct World {
    pub now: u32,
    pub chains: [Chain; 2],
    pub maker: Party,
    pub taker: Party,
    pub paused: [bool; 2],
    /// When set, messages between the parties are lost.
    pub drop_messages: bool,
}

impl World {
    pub fn new() -> World {
        let terms = make_terms();
        let (maker, taker_init) = {
            let (m, _acts) = SwapState::new_maker(proposal(), terms.clone(), T0);
            let (t, _tacts) = SwapState::new_taker(proposal(), T0);
            (m, t)
        };
        let mut w = World {
            now: T0,
            chains: [Chain::new(150, terms.t1), Chain::new(60, terms.t2)],
            maker: Party { state: maker, online: true, signal: Signal::Good, seen: [None, None], seen_times: [T0; 2], inbox: vec![], pending: vec![], secret: Some(SECRET), broadcasts: vec![], log: vec![] },
            taker: Party { state: taker_init, online: true, signal: Signal::Good, seen: [None, None], seen_times: [T0; 2], inbox: vec![], pending: vec![], secret: None, broadcasts: vec![], log: vec![] },
            paused: [false, false],
            drop_messages: false,
        };
        // the opening messages: the taker's Propose reaches the maker, who accepted it above and sent Accept
        w.taker.inbox.push(SwapMessage::Accept { swap_id: proposal().swap_id, terms });
        w
    }

    fn ctx(&self) -> StepContext {
        let (mut a, mut b) = side_ctx_defaults();
        a.chain_time = self.chains[0].time;
        b.chain_time = self.chains[1].time;
        a.paused = self.paused[0];
        b.paused = self.paused[1];
        StepContext { now: self.now, a, b, hold_lock: false }
    }

    fn chain_mut(&mut self, side: Side) -> &mut Chain {
        &mut self.chains[if side == Side::A { 0 } else { 1 }]
    }

    fn run_party(&mut self, is_maker: bool) {
        let mut ctx = self.ctx();
        let now_seen = [self.chains[0].obs(), self.chains[1].obs()];
        let times = [self.chains[0].time, self.chains[1].time];
        let party = if is_maker { &mut self.maker } else { &mut self.taker };
        if !party.online {
            return;
        }
        if party.signal != Signal::None {
            (party.seen, party.seen_times) = (now_seen, times);
        }
        (ctx.a.chain_time, ctx.b.chain_time) = (party.seen_times[0], party.seen_times[1]);
        let obs = Event::Observed { a: party.seen[0].clone(), b: party.seen[1].clone() };
        let mut events: Vec<Event> = party.inbox.drain(..).map(Event::Message).collect();
        events.append(&mut party.pending);
        events.push(obs);
        events.push(Event::Tick);
        let mut outgoing: Vec<SwapMessage> = Vec::new();
        let mut to_chain: Vec<(Side, Vec<u8>)> = Vec::new();
        let mut queue = std::collections::VecDeque::from(events);
        let mut guard = 0;
        while let Some(ev) = queue.pop_front() {
            guard += 1;
            assert!(guard < 200, "the machine keeps producing work");
            let (next, actions) = step(&party.state, &ev, &ctx);
            party.state = next; // "saved" before the actions run
            for act in actions {
                match act {
                    Action::Send(m) => outgoing.push(m),
                    Action::Watch { .. } => {}
                    Action::Build { purpose, attempt, secret } => {
                        let raw = match purpose {
                            BuildPurpose::FundA => [vec![0], party.state.proposal.amount_a.to_le_bytes().to_vec()].concat(),
                            BuildPurpose::FundB => [vec![0], party.state.proposal.amount_b.to_le_bytes().to_vec()].concat(),
                            BuildPurpose::ClaimA | BuildPurpose::ClaimB => {
                                let s = secret.or(party.secret).expect("the claimer knows the secret");
                                [vec![1], s.to_vec(), vec![attempt as u8]].concat()
                            }
                            BuildPurpose::RefundA | BuildPurpose::RefundB => vec![2, attempt as u8],
                        };
                        queue.push_back(Event::TxBuilt { purpose, raw });
                    }
                    Action::Broadcast { side, raw } => to_chain.push((side, raw)),
                }
            }
        }
        if party.signal == Signal::None {
            if !to_chain.is_empty() {
                party.state.note_send(Delivery::No);
            }
            return;
        }
        if let (Signal::KilledSending { got_out }, false) = (party.signal, to_chain.is_empty()) {
            // saved as about to be sent, and never told how it went
            party.state.after_load();
            party.online = false;
            if !got_out {
                return;
            }
        } else if !to_chain.is_empty() {
            party.state.note_send(Delivery::Yes);
        }
        for (side, raw) in &to_chain {
            party.broadcasts.push((*side, raw.clone()));
            let ct = if *side == Side::A { self.chains[0].time } else { self.chains[1].time };
            party.log.push((*side, raw[0], self.now, ct));
        }
        for (side, raw) in to_chain {
            self.chain_mut(side).broadcast(&raw);
        }
        if !self.drop_messages {
            let other = if is_maker { &mut self.taker } else { &mut self.maker };
            other.inbox.extend(outgoing);
        }
    }

    /// One simulated step of `dt` seconds: time and blocks move, then both online parties act.
    pub fn tick(&mut self, dt: u32) {
        self.now += dt;
        for c in self.chains.iter_mut() {
            c.advance(dt);
            c.settle();
        }
        self.run_party(true);
        self.run_party(false);
    }

    pub fn run(&mut self, seconds: u32, dt: u32) {
        let mut t = 0;
        while t < seconds {
            self.tick(dt);
            t += dt;
        }
    }

    pub fn both_final(&self) -> bool {
        self.maker.state.phase.is_final() && self.taker.state.phase.is_final()
    }
}

impl Default for World {
    fn default() -> Self {
        World::new()
    }
}

