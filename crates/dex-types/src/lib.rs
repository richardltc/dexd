//! Types shared by every dexd crate and by RPC clients.
//!
//! Amounts are always integers in the coin's smallest unit (never floats).

pub mod amount;
pub mod coin;
pub mod error;

pub use amount::{Amount, AmountError, Price, Rounding};
pub use coin::{CoinId, Network, UnknownCoin, UnknownNetwork, pair_name};

pub use error::{DexError, ErrorCode};

/// Default TCP port for the localhost JSON-RPC interface.
pub const DEFAULT_RPC_PORT: u16 = 7650;
/// Default port for the dexd peer-to-peer network.
pub const DEFAULT_P2P_PORT: u16 = 7651;
/// dexd's version, reported over RPC.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Name of the data folder inside the user's home folder.
pub const DATA_DIR_NAME: &str = ".dexd";

/// The default data folder: `~/.dexd`. `None` if the home folder cannot be found.
pub fn default_datadir() -> Option<std::path::PathBuf> {
    std::env::home_dir().filter(|h| !h.as_os_str().is_empty()).map(|h| h.join(DATA_DIR_NAME))
}

/// The data folder for a network: the base folder itself for mainnet, a subfolder (`testnet`, `regtest`) otherwise.
/// Each network has its own wallet, database, RPC cookie and (later) peer identity.
pub fn network_dir(base: &std::path::Path, network: Network) -> std::path::PathBuf {
    match network.subdir() {
        Some(sub) => base.join(sub),
        None => base.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn network_folders() {
        let base = Path::new("/home/u/.dexd");
        assert_eq!(network_dir(base, Network::Mainnet), base);
        assert_eq!(network_dir(base, Network::Testnet), base.join("testnet"));
        assert_eq!(network_dir(base, Network::Regtest), base.join("regtest"));
    }
}

/// A number with thousands separators for people to read, such as `4,340,412`.
pub fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod thousands_tests {
    use super::thousands;

    #[test]
    fn groups_digits_in_threes() {
        assert_eq!(thousands(0), "0");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
        assert_eq!(thousands(4_340_412), "4,340,412");
        assert_eq!(thousands(u64::MAX), "18,446,744,073,709,551,615");
    }
}
