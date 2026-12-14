//! Coins and networks (docs/spec/shared.md).

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// A supported coin. Declaration order is alphabetical by ticker.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CoinId {
    Btc,
    Divi,
    Ltc,
    Pec,
    Rdd,
}

impl CoinId {
    pub const ALL: [CoinId; 5] = [CoinId::Btc, CoinId::Divi, CoinId::Ltc, CoinId::Pec, CoinId::Rdd];

    /// Upper-case ticker used in RPC and on the wire.
    pub fn ticker(self) -> &'static str {
        match self {
            CoinId::Btc => "BTC",
            CoinId::Divi => "DIVI",
            CoinId::Ltc => "LTC",
            CoinId::Pec => "PEC",
            CoinId::Rdd => "RDD",
        }
    }

    /// Plain-English name for messages.
    pub fn name(self) -> &'static str {
        match self {
            CoinId::Btc => "Bitcoin",
            CoinId::Divi => "Divi",
            CoinId::Ltc => "Litecoin",
            CoinId::Pec => "Pectara",
            CoinId::Rdd => "ReddCoin",
        }
    }

    /// Number of decimal places. BTC, LTC, RDD and DIVI have 8; PEC has 6 (docs/chains/*.md).
    pub fn decimals(self) -> u8 {
        match self {
            CoinId::Pec => 6,
            _ => 8,
        }
    }
}

impl fmt::Display for CoinId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.ticker())
    }
}

/// Error for an unknown ticker.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown coin '{0}': supported coins are BTC, DIVI, LTC, PEC and RDD")]
pub struct UnknownCoin(pub String);

impl FromStr for CoinId {
    type Err = UnknownCoin;
    /// Case-insensitive.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        CoinId::ALL.into_iter().find(|c| c.ticker().eq_ignore_ascii_case(s.trim())).ok_or_else(|| UnknownCoin(s.to_string()))
    }
}

/// Which chain set dexd runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
    #[default]
    Mainnet,
    Testnet,
    Regtest,
}

impl Network {
    pub fn name(self) -> &'static str {
        match self {
            Network::Mainnet => "mainnet",
            Network::Testnet => "testnet",
            Network::Regtest => "regtest",
        }
    }

    /// Subfolder of the data folder: none for mainnet.
    pub fn subdir(self) -> Option<&'static str> {
        match self {
            Network::Mainnet => None,
            n => Some(n.name()),
        }
    }
}

impl fmt::Display for Network {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown network '{0}': use mainnet, testnet or regtest")]
pub struct UnknownNetwork(pub String);

impl FromStr for Network {
    type Err = UnknownNetwork;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "mainnet" | "main" => Ok(Network::Mainnet),
            "testnet" | "test" => Ok(Network::Testnet),
            "regtest" => Ok(Network::Regtest),
            _ => Err(UnknownNetwork(s.to_string())),
        }
    }
}

/// The canonical pair name: the two tickers in alphabetical order, `BASE-QUOTE` (e.g. `LTC-RDD`).
/// `None` if both coins are the same.
pub fn pair_name(a: CoinId, b: CoinId) -> Option<String> {
    if a == b {
        return None;
    }
    let (x, y) = if a < b { (a, b) } else { (b, a) };
    Some(format!("{}-{}", x.ticker(), y.ticker()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tickers_parse_case_insensitively() {
        assert_eq!("ltc".parse::<CoinId>().unwrap(), CoinId::Ltc);
        assert_eq!(" Rdd ".parse::<CoinId>().unwrap(), CoinId::Rdd);
        assert_eq!("btc".parse::<CoinId>().unwrap(), CoinId::Btc);
        assert!("XYZ".parse::<CoinId>().is_err());
        assert!("".parse::<CoinId>().is_err());
    }

    #[test]
    fn declaration_order_is_alphabetical() {
        let mut t: Vec<_> = CoinId::ALL.iter().map(|c| c.ticker()).collect();
        let sorted = {
            let mut s = t.clone();
            s.sort();
            s
        };
        assert_eq!(t, sorted);
        t.dedup();
        assert_eq!(t.len(), 5);
    }

    #[test]
    fn pec_has_six_decimals_others_eight() {
        assert_eq!(CoinId::Pec.decimals(), 6);
        for c in [CoinId::Btc, CoinId::Ltc, CoinId::Rdd, CoinId::Divi] {
            assert_eq!(c.decimals(), 8);
        }
    }

    #[test]
    fn pair_is_canonical() {
        assert_eq!(pair_name(CoinId::Rdd, CoinId::Ltc).as_deref(), Some("LTC-RDD"));
        assert_eq!(pair_name(CoinId::Ltc, CoinId::Rdd).as_deref(), Some("LTC-RDD"));
        assert_eq!(pair_name(CoinId::Ltc, CoinId::Ltc), None);
        assert_eq!(pair_name(CoinId::Ltc, CoinId::Btc).as_deref(), Some("BTC-LTC"));
    }

    #[test]
    fn networks_parse_and_default_to_mainnet() {
        assert_eq!(Network::default(), Network::Mainnet);
        assert_eq!("Regtest".parse::<Network>().unwrap(), Network::Regtest);
        assert!("devnet".parse::<Network>().is_err());
        assert_eq!(Network::Mainnet.subdir(), None);
        assert_eq!(Network::Testnet.subdir(), Some("testnet"));
    }
}
