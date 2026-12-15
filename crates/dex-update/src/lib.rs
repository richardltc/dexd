//! Finding and installing a newer dexd.
//!
//! The rule that matters: **nothing is installed unless a signature checks out.** A release carries a `SHA256SUMS`
//! file (the hash of every program in it) and `SHA256SUMS.sig`, a signature of that file made with the project's
//! release key. dexd has the matching public key built in (`key.rs`). So a faked GitHub page, a hijacked download or
//! a stolen account cannot get a program onto this computer: whoever does that still lacks the signing key. Only a
//! version strictly newer than the running one is accepted, so an old signed release cannot be replayed as an
//! "update". The new program is run once with `--version` before it replaces the old one, and the old one is kept.
//!
//! Nothing here restarts dexd: a running swap is never interrupted, and the new program starts the next time dexd
//! does. The caller (dex-node) refuses to install while a swap is running.

mod http;
mod key;

use std::fmt;
use std::path::{Path, PathBuf};

use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};

pub use http::Https;
pub use key::release_keys;

/// Where releases are published.
pub const REPO: &str = "richardltc/dexd";

const MAX_API: usize = 1024 * 1024;
const MAX_SMALL: usize = 64 * 1024;
const MAX_PROGRAM: usize = 80 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// Could not reach or read GitHub. Nothing was changed.
    Network(String),
    /// Reached it, but the release is not acceptable (no signature, wrong hash, not newer, ...). Nothing was changed.
    Rejected(String),
    /// Could not write the new program next to the old one. Nothing was changed.
    Io(String),
    /// This build has no release key, or no program for this platform, so it cannot install updates.
    Unsupported(String),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UpdateError::Network(s) | UpdateError::Rejected(s) | UpdateError::Io(s) | UpdateError::Unsupported(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for UpdateError {}

/// Something that can fetch an address. The real one is [`Https`]; tests use a fake.
pub trait Fetch {
    fn get(&self, url: &str, max: usize, accept: &str) -> impl std::future::Future<Output = Result<Vec<u8>, UpdateError>> + Send;
}

/// A published release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Like `0.1.25` (no leading v).
    pub version: String,
    /// The page people can read, with the release notes.
    pub page: String,
}

/// `0.1.25` or `v0.1.25` as numbers. Anything else (a pre-release suffix, extra parts) is refused.
pub fn parse_version(s: &str) -> Option<[u64; 3]> {
    let s = s.strip_prefix('v').unwrap_or(s);
    let mut it = s.split('.');
    let mut out = [0u64; 3];
    for slot in &mut out {
        let p = it.next()?;
        if p.is_empty() || p.len() > 9 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    it.next().is_none().then_some(out)
}

/// True when `candidate` is strictly newer than `current`. Anything unreadable is not newer.
pub fn is_newer(current: &str, candidate: &str) -> bool {
    match (parse_version(current), parse_version(candidate)) {
        (Some(a), Some(b)) => b > a,
        _ => false,
    }
}

/// Reads GitHub's "latest release" answer. Drafts and pre-releases are refused.
pub fn parse_latest(json: &[u8]) -> Result<Release, UpdateError> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|_| UpdateError::Rejected("the release information is not readable".into()))?;
    if v["draft"].as_bool() != Some(false) || v["prerelease"].as_bool() != Some(false) {
        return Err(UpdateError::Rejected("the latest release is a draft or a pre-release".into()));
    }
    let tag = v["tag_name"].as_str().unwrap_or("");
    parse_version(tag).ok_or_else(|| UpdateError::Rejected(format!("the release tag '{tag}' is not a version")))?;
    let version = tag.strip_prefix('v').unwrap_or(tag).to_string();
    Ok(Release { page: format!("https://github.com/{REPO}/releases/tag/v{version}"), version })
}

/// What the program is called in a release for the system dexd runs on, or `None` where there is no build.
pub fn asset_name(program: &str, version: &str) -> Option<String> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(format!("{program}-{version}-linux-x86_64"))
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        Some(format!("{program}-{version}-windows-x86_64.exe"))
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(format!("{program}-{version}-macos-aarch64"))
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some(format!("{program}-{version}-macos-x86_64"))
    } else {
        None
    }
}

/// The hash listed for `name` in a `sha256sum` file (`<64 hex>  <name>` per line).
pub fn sum_for(sums: &str, name: &str) -> Option<[u8; 32]> {
    for line in sums.lines() {
        let Some((hash, file)) = line.split_once(' ') else { continue };
        if file.trim_start_matches([' ', '*']) == name && hash.len() == 64 {
            return hex::decode(hash).ok()?.try_into().ok();
        }
    }
    None
}

/// Checks that `sig` (64 bytes) is a valid signature of `sums` by one of `keys`.
pub fn verify_sums(sums: &[u8], sig: &[u8], keys: &[[u8; 32]]) -> Result<(), UpdateError> {
    if keys.is_empty() {
        return Err(UpdateError::Unsupported("this dexd has no release key built in, so it cannot tell a real release from a fake one".into()));
    }
    let sig: [u8; 64] = sig.try_into().map_err(|_| UpdateError::Rejected("the release signature is not 64 bytes".into()))?;
    let sig = Signature::from_bytes(&sig);
    for k in keys {
        if let Ok(vk) = VerifyingKey::from_bytes(k)
            && vk.verify_strict(sums, &sig).is_ok()
        {
            return Ok(());
        }
    }
    Err(UpdateError::Rejected("the release signature does not match the project's release key: it was NOT installed".into()))
}

/// Asks GitHub for the latest release.
pub async fn latest<F: Fetch>(f: &F) -> Result<Release, UpdateError> {
    let body = f.get(&format!("https://api.github.com/repos/{REPO}/releases/latest"), MAX_API, "application/vnd.github+json").await?;
    parse_latest(&body)
}

/// What an install did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub version: String,
    /// Where the program that was replaced was kept, so it can be put back by hand.
    pub previous: PathBuf,
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

async fn fetch_program<F: Fetch>(f: &F, base: &str, program: &str, version: &str, sums: &str) -> Result<Vec<u8>, UpdateError> {
    let name = asset_name(program, version).ok_or_else(|| UpdateError::Unsupported("there is no build of dexd for this system in the release".into()))?;
    let want = sum_for(sums, &name).ok_or_else(|| UpdateError::Rejected(format!("{name} is not listed in the signed release checksums")))?;
    let data = f.get(&format!("{base}{name}"), MAX_PROGRAM, "application/octet-stream").await?;
    if sha256(&data) != want {
        return Err(UpdateError::Rejected(format!("{name} does not match its signed checksum: it was NOT installed")));
    }
    Ok(data)
}

fn stage(dir: &Path, name: &str, data: &[u8]) -> Result<PathBuf, UpdateError> {
    let io = |e: std::io::Error| UpdateError::Io(format!("cannot write to {}: {e}", dir.display()));
    let path = dir.join(name);
    std::fs::write(&path, data).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).map_err(io)?;
    }
    Ok(path)
}

/// Runs the new program with `--version` and checks it says the version it should: catches a program for the wrong
/// system or a damaged one before it replaces a good one.
fn check_runs(path: &Path, version: &str) -> Result<(), UpdateError> {
    let out = std::process::Command::new(path).arg("--version").output().map_err(|e| UpdateError::Rejected(format!("the new program does not start: {e}")))?;
    let text = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && text.split_whitespace().nth(1) == Some(version) {
        Ok(())
    } else {
        Err(UpdateError::Rejected(format!("the new program does not report version {version}")))
    }
}

/// Puts `new` in place of `target`, keeping the old one as `<name>.previous`. On Windows a running program cannot be
/// overwritten but it can be renamed, so the old one is moved aside first.
fn replace(target: &Path, new: &Path) -> Result<PathBuf, UpdateError> {
    let io = |e: std::io::Error| UpdateError::Io(format!("cannot replace {}: {e}", target.display()));
    let mut name = target.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".previous");
    let previous = target.with_file_name(name);
    let _ = std::fs::remove_file(&previous);
    #[cfg(windows)]
    {
        std::fs::rename(target, &previous).map_err(io)?;
        if let Err(e) = std::fs::rename(new, target) {
            let _ = std::fs::rename(&previous, target);
            return Err(io(e));
        }
    }
    #[cfg(not(windows))]
    {
        std::fs::copy(target, &previous).map_err(io)?;
        std::fs::rename(new, target).map_err(io)?;
    }
    Ok(previous)
}

/// Downloads release `rel`, checks everything, and replaces the program at `exe` (and `dex-cli` beside it, if there is
/// one). `current` is the running version. Nothing is touched unless every check passed.
pub async fn install<F: Fetch>(f: &F, rel: &Release, current: &str, keys: &[[u8; 32]], exe: &Path) -> Result<Installed, UpdateError> {
    if !is_newer(current, &rel.version) {
        return Err(UpdateError::Rejected(format!("{} is not newer than the running version {current}", rel.version)));
    }
    if keys.is_empty() {
        return Err(UpdateError::Unsupported("this dexd has no release key built in, so it cannot tell a real release from a fake one".into()));
    }
    let dir = exe.parent().ok_or_else(|| UpdateError::Io("cannot tell where dexd is installed".into()))?;
    let base = format!("https://github.com/{REPO}/releases/download/v{}/", rel.version);
    let sums_bytes = f.get(&format!("{base}SHA256SUMS"), MAX_SMALL, "application/octet-stream").await?;
    let sig = f.get(&format!("{base}SHA256SUMS.sig"), 1024, "application/octet-stream").await?;
    verify_sums(&sums_bytes, &sig, keys)?;
    let sums = String::from_utf8(sums_bytes).map_err(|_| UpdateError::Rejected("the checksum list is not text".into()))?;

    let dexd = fetch_program(f, &base, "dexd", &rel.version, &sums).await?;
    // dex-cli is replaced too when it sits next to dexd
    let cli_target = exe.with_file_name(if cfg!(windows) { "dex-cli.exe" } else { "dex-cli" });
    let cli = if cli_target.is_file() { Some(fetch_program(f, &base, "dex-cli", &rel.version, &sums).await?) } else { None };

    let staged_dexd = stage(dir, &format!(".dexd-update-{}", rel.version), &dexd)?;
    let staged_cli = match &cli {
        Some(data) => Some(stage(dir, &format!(".dex-cli-update-{}", rel.version), data)?),
        None => None,
    };
    let clean = |paths: &[Option<&Path>]| paths.iter().flatten().for_each(|p| {
        let _ = std::fs::remove_file(p);
    });
    let checked = check_runs(&staged_dexd, &rel.version).and_then(|()| staged_cli.as_deref().map_or(Ok(()), |p| check_runs(p, &rel.version)));
    if let Err(e) = checked {
        clean(&[Some(&staged_dexd), staged_cli.as_deref()]);
        return Err(e);
    }
    let previous = match replace(exe, &staged_dexd) {
        Ok(p) => p,
        Err(e) => {
            clean(&[Some(&staged_dexd), staged_cli.as_deref()]);
            return Err(e);
        }
    };
    if let Some(p) = staged_cli
        && let Err(e) = replace(&cli_target, &p)
    {
        // dexd is already new; say so rather than pretend nothing happened
        let _ = std::fs::remove_file(&p);
        tracing::warn!("dexd was updated but dex-cli could not be: {e}");
    }
    Ok(Installed { version: rel.version.clone(), previous })
}

/// Removes what an earlier update left aside on Windows (`*.previous` stays on purpose as the way back).
pub fn clean_leftovers(exe: &Path) {
    if let Some(dir) = exe.parent()
        && let Ok(rd) = std::fs::read_dir(dir)
    {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(".dexd-update-") || n.starts_with(".dex-cli-update-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn versions_compare_as_numbers_and_junk_is_not_newer() {
        assert!(is_newer("0.1.24", "0.1.25"));
        assert!(is_newer("0.1.9", "0.1.10"), "numbers, not text");
        assert!(is_newer("0.1.24", "v0.2.0"));
        assert!(!is_newer("0.1.24", "0.1.24"));
        assert!(!is_newer("0.1.24", "0.1.23"), "an old release is never an update");
        for junk in ["", "0.1", "0.1.25.1", "0.1.x", "0.1.25-beta", "-1.0.0", "0.1.99999999999"] {
            assert!(!is_newer("0.1.24", junk), "{junk}");
        }
    }

    #[test]
    fn the_latest_release_answer_is_read_strictly() {
        let ok = br#"{"tag_name":"v0.1.25","draft":false,"prerelease":false,"body":"x"}"#;
        assert_eq!(parse_latest(ok).unwrap().version, "0.1.25");
        assert!(parse_latest(br#"{"tag_name":"v0.1.25","draft":true,"prerelease":false}"#).is_err());
        assert!(parse_latest(br#"{"tag_name":"v0.1.25","draft":false,"prerelease":true}"#).is_err());
        assert!(parse_latest(br#"{"tag_name":"nightly","draft":false,"prerelease":false}"#).is_err());
        assert!(parse_latest(br#"{"tag_name":"v0.1.25"}"#).is_err(), "unknown draft status is not trusted");
        assert!(parse_latest(b"<html>").is_err());
    }

    #[test]
    fn checksum_lines_are_found_by_exact_name() {
        let h = "ab".repeat(32);
        let sums = format!("{h}  dexd-0.1.25-linux-x86_64\n{}  dexd-0.1.25-linux-x86_64.sig\n", "cd".repeat(32));
        assert_eq!(sum_for(&sums, "dexd-0.1.25-linux-x86_64"), Some([0xab; 32]));
        assert_eq!(sum_for(&sums, "dexd-0.1.25"), None);
        assert_eq!(sum_for("zz  dexd\n", "dexd"), None);
    }

    // ---- a whole install against a fake GitHub

    use ed25519_dalek::{Signer, SigningKey};

    struct Fake(HashMap<String, Vec<u8>>);
    impl Fetch for Fake {
        async fn get(&self, url: &str, _max: usize, _accept: &str) -> Result<Vec<u8>, UpdateError> {
            self.0.get(url).cloned().ok_or_else(|| UpdateError::Network(format!("404 {url}")))
        }
    }

    /// A program that is a shell script printing its version: real enough for `--version`.
    fn script(version: &str) -> Vec<u8> {
        format!("#!/bin/sh\necho \"dexd {version}\"\n").into_bytes()
    }

    struct World {
        fake: Fake,
        key: [u8; 32],
        rel: Release,
    }
    fn world(version: &str, program: Vec<u8>, cli: Vec<u8>, sign_with: u8) -> World {
        let sk = SigningKey::from_bytes(&[sign_with; 32]);
        let real = SigningKey::from_bytes(&[7; 32]);
        let (d, c) = (asset_name("dexd", version).unwrap(), asset_name("dex-cli", version).unwrap());
        let sums = format!("{}  {d}\n{}  {c}\n", hex::encode(sha256(&program)), hex::encode(sha256(&cli)));
        let base = format!("https://github.com/{REPO}/releases/download/v{version}/");
        let mut m = HashMap::new();
        m.insert(format!("{base}SHA256SUMS.sig"), sk.sign(sums.as_bytes()).to_bytes().to_vec());
        m.insert(format!("{base}SHA256SUMS"), sums.into_bytes());
        m.insert(format!("{base}{d}"), program);
        m.insert(format!("{base}{c}"), cli);
        World { fake: Fake(m), key: real.verifying_key().to_bytes(), rel: Release { version: version.into(), page: String::new() } }
    }

    fn installed_dir() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("dexd");
        std::fs::write(&exe, script("0.1.24")).unwrap();
        std::fs::write(dir.path().join("dex-cli"), script("0.1.24")).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for n in ["dexd", "dex-cli"] {
                std::fs::set_permissions(dir.path().join(n), std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        (dir, exe)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_signed_newer_release_is_installed_and_the_old_program_is_kept() {
        let w = world("0.1.25", script("0.1.25"), script("0.1.25"), 7);
        let (dir, exe) = installed_dir();
        let done = install(&w.fake, &w.rel, "0.1.24", &[w.key], &exe).await.unwrap();
        assert_eq!(done.version, "0.1.25");
        assert_eq!(std::fs::read(&exe).unwrap(), script("0.1.25"));
        assert_eq!(std::fs::read(dir.path().join("dex-cli")).unwrap(), script("0.1.25"));
        assert_eq!(std::fs::read(&done.previous).unwrap(), script("0.1.24"), "the way back");
        assert!(!std::fs::read_dir(dir.path()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".dexd-update")), "no stray files");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn nothing_changes_unless_everything_checks_out() {
        let (dir, exe) = installed_dir();
        let untouched = || std::fs::read(&exe).unwrap() == script("0.1.24") && std::fs::read(dir.path().join("dex-cli")).unwrap() == script("0.1.24");
        // signed by somebody else
        let w = world("0.1.25", script("0.1.25"), script("0.1.25"), 9);
        assert!(matches!(install(&w.fake, &w.rel, "0.1.24", &[w.key], &exe).await, Err(UpdateError::Rejected(_))));
        assert!(untouched());
        // a program swapped after signing
        let mut w = world("0.1.25", script("0.1.25"), script("0.1.25"), 7);
        let d = format!("https://github.com/{REPO}/releases/download/v0.1.25/{}", asset_name("dexd", "0.1.25").unwrap());
        w.fake.0.insert(d, b"#!/bin/sh\necho evil\n".to_vec());
        assert!(matches!(install(&w.fake, &w.rel, "0.1.24", &[w.key], &exe).await, Err(UpdateError::Rejected(_))));
        assert!(untouched());
        // a signed program that does not say the right version
        let w = world("0.1.25", script("0.1.99"), script("0.1.25"), 7);
        assert!(matches!(install(&w.fake, &w.rel, "0.1.24", &[w.key], &exe).await, Err(UpdateError::Rejected(_))));
        assert!(untouched());
        // not newer (a replayed old release), and no key built in
        let w = world("0.1.24", script("0.1.24"), script("0.1.24"), 7);
        assert!(install(&w.fake, &w.rel, "0.1.24", &[w.key], &exe).await.is_err());
        let w = world("0.1.25", script("0.1.25"), script("0.1.25"), 7);
        assert!(matches!(install(&w.fake, &w.rel, "0.1.24", &[], &exe).await, Err(UpdateError::Unsupported(_))));
        // the download is missing
        let mut w = world("0.1.25", script("0.1.25"), script("0.1.25"), 7);
        w.fake.0.retain(|k, _| !k.ends_with("SHA256SUMS.sig"));
        assert!(matches!(install(&w.fake, &w.rel, "0.1.24", &[w.key], &exe).await, Err(UpdateError::Network(_))));
        assert!(untouched());
        assert!(!std::fs::read_dir(dir.path()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".dexd-update")), "no stray files");
    }

    #[test]
    fn a_signature_of_the_wrong_length_or_a_wrong_key_is_refused() {
        let sk = SigningKey::from_bytes(&[7; 32]);
        let key = sk.verifying_key().to_bytes();
        let sig = sk.sign(b"sums").to_bytes();
        assert!(verify_sums(b"sums", &sig, &[key]).is_ok());
        assert!(verify_sums(b"sums!", &sig, &[key]).is_err(), "text changed after signing");
        assert!(verify_sums(b"sums", &sig[..63], &[key]).is_err());
        assert!(verify_sums(b"sums", &sig, &[SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes()]).is_err());
        assert!(matches!(verify_sums(b"sums", &sig, &[]), Err(UpdateError::Unsupported(_))));
    }

    /// A signature made by the very command `build.sh` uses (`openssl pkeyutl -sign -rawin`, ed25519) with a throwaway
    /// key, checked by the code dexd uses: the two sides agree on the format.
    #[test]
    fn a_signature_made_by_build_sh_verifies() {
        let key: [u8; 32] = hex::decode("ac1758977d8b095005fdc4f50d55b7eb692954c42c18f8d30e75f77efb23efd0").unwrap().try_into().unwrap();
        let sig = hex::decode("51795b8c65fdfcfa77bcc89cbf50e16c023f0b3e4b34e0bae16d75c090bbbaf37ab017883a25b11fd86da854b604ca08bf6fbfece06d780f2ad77eb0a13cf10c").unwrap();
        let sums = b"abc  dexd-0.1.25-linux-x86_64\n";
        assert!(verify_sums(sums, &sig, &[key]).is_ok());
        assert!(verify_sums(b"abd  dexd-0.1.25-linux-x86_64\n", &sig, &[key]).is_err());
    }
}
