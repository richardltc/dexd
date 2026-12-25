//! Errors with stable numeric codes, a plain-English message and a suggested fix.
//!
//! Front ends may rely on the numeric codes: they never change meaning once released.

use serde::Serialize;

/// Stable error codes. Values are part of the public RPC API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[repr(i32)]
pub enum ErrorCode {
    InvalidParams = 1000,
    WalletExists = 1001,
    WalletNotFound = 1002,
    WalletLocked = 1003,
    WrongPassword = 1004,
    InvalidRecoveryWords = 1005,
    WeakPassword = 1006,
    BackupMismatch = 1007,
    NoBackupChallenge = 1008,
    WalletFileCorrupt = 1009,
    AutoUnlockUnavailable = 1010,
    Storage = 1100,
    CoinNotSupported = 1200,
    InvalidAddress = 1201,
    InsufficientFunds = 1202,
    FeeTooHigh = 1203,
    InvalidAmount = 1204,
    InvalidTransaction = 1205,
    ChainUnavailable = 1206,
    WalletScanning = 1207,
    TradeTooSmall = 1208,
    SwapsActive = 1300,
    SwapNotFound = 1301,
    InvalidSwapMessage = 1302,
    SwapNotPossible = 1303,
    QuoteExpired = 1304,
    NotEnoughLiquidity = 1305,
    NotAllowed = 1400,
    PairingFailed = 1401,
    Internal = 1500,
    ClockWrong = 1600,
    UpdateFailed = 1700,
    UpdateUnavailable = 1701,
    UpdateBlocked = 1702,
}

impl ErrorCode {
    pub fn code(self) -> i32 {
        self as i32
    }

    /// What the user can do about it, in plain English.
    pub fn hint(self) -> &'static str {
        match self {
            ErrorCode::InvalidParams => "Check the request's parameters against the RPC documentation.",
            ErrorCode::WalletExists => {
                "A wallet already exists. Unlock it with wallet.unlock; dexd never overwrites a wallet."
            }
            ErrorCode::WalletNotFound => "Create a wallet with wallet.create, or restore one with wallet.restore.",
            ErrorCode::WalletLocked => "Unlock the wallet with wallet.unlock first.",
            ErrorCode::WrongPassword => "Check the password and try again.",
            ErrorCode::InvalidRecoveryWords => {
                "Check every recovery word's spelling and order. Only English BIP39 words of 12 or 24 words are accepted."
            }
            ErrorCode::WeakPassword => "Choose a password of at least 8 characters.",
            ErrorCode::BackupMismatch => {
                "The words did not match. Check your written copy, then ask for a new challenge with wallet.backup_challenge."
            }
            ErrorCode::NoBackupChallenge => "Ask for a challenge with wallet.backup_challenge first.",
            ErrorCode::WalletFileCorrupt => {
                "The wallet file is damaged or not a dexd wallet. Your coins are safe if you have the recovery words: move the file aside and use wallet.restore."
            }
            ErrorCode::Storage => "Check that the data folder is writable and the disk is not full.",
            ErrorCode::CoinNotSupported => "Use one of the supported coins: BTC, DIVI, LTC, PEC or RDD (see node.info for the ones enabled).",
            ErrorCode::InvalidAddress => "Check the address for typos, and that it is for this coin and this network.",
            ErrorCode::InsufficientFunds => "Your spendable balance is too low for the amount plus the network fee. Wait for pending coins to confirm, or send less.",
            ErrorCode::FeeTooHigh => "The fee would be more than 10% of the amount. Send a larger amount, or lower the fee rate.",
            ErrorCode::InvalidAmount => "Write the amount as a plain decimal number, such as 1.5, with no more decimal places than the coin has.",
            ErrorCode::InvalidTransaction => "The transaction data is damaged or not for this coin. Check that it came from the right chain.",
            ErrorCode::ChainUnavailable => "dexd cannot reach this coin's network right now. Check your internet connection; dexd keeps retrying by itself.",
            ErrorCode::WalletScanning => "dexd is still reading the blockchain for this wallet's coins, so the balance is not complete yet. Wait until wallet.balance shows scanning: false (the message says how far it is), then try again.",
            ErrorCode::TradeTooSmall => "Network fees would take more than a tenth of this trade. Make the amount larger (the message says how much is the least), or trade a coin with lower fees.",
            ErrorCode::SwapsActive => "A swap is still running, and dexd needs the wallet to finish it safely. Wait until swaps.list shows it as finished (or refunded), then lock the wallet.",
            ErrorCode::SwapNotFound => "Check the swap id against swaps.list.",
            ErrorCode::InvalidSwapMessage => "The swap message is damaged or not for this dexd. Ask the other side to send it again.",
            ErrorCode::SwapNotPossible => "This swap cannot be started or continued right now. The message says why; fix that and try again.",
            ErrorCode::QuoteExpired => "A quote is valid for 60 seconds, and only once. Ask for a fresh one with swap.quote.",
            ErrorCode::NotEnoughLiquidity => "No orders can fill this right now. Try a smaller amount, the other direction, or wait for more orders (book.get shows what is on offer).",
            ErrorCode::NotAllowed => "This device is not allowed to do that. Use the computer dexd runs on, or pair this device again with a role that allows it (view or full).",
            ErrorCode::PairingFailed => "The pairing code is wrong, used or expired, or the owner declined. Ask for a new code with pair.start on the computer dexd runs on, and try again within two minutes.",
            ErrorCode::ClockWrong => "This computer's clock is several minutes out, so other people would not see your offers. Turn on automatic time in your system settings (or set the clock right), then try again.",
            ErrorCode::UpdateFailed => "The update could not be checked or installed, and nothing was changed. The message says why (no internet, the download did not match its signature, or dexd's folder is not writable). Try again later, or download the release by hand from its page.",
            ErrorCode::UpdateUnavailable => "There is nothing to install: no newer release is known (ask with update.check), it is already installed (restart dexd to use it), or this build cannot install updates by itself (the message says which).",
            ErrorCode::UpdateBlocked => "A swap is still running. dexd never updates while one is, so that it cannot be interrupted. Wait until swaps.list shows every swap as finished, then try again.",
            ErrorCode::AutoUnlockUnavailable => "dexd only does this when it can keep the key in the system's password store (Windows and macOS have one; on Linux it is GNOME Keyring or KWallet, with the program secret-tool). The message says what is missing. Your wallet works as before: unlock it by hand after a start.",
            ErrorCode::Internal => "This is a bug in dexd. Please report it, with the log.",
        }
    }
}

/// An error returned to users and front ends.
#[derive(Debug, Clone, thiserror::Error, Serialize)]
#[error("{message}")]
pub struct DexError {
    pub code: ErrorCode,
    pub message: String,
}

impl DexError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, message)
    }

    pub fn hint(&self) -> &'static str {
        self.code.hint()
    }
}
