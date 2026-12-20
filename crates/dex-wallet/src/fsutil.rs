//! File helpers that never lose or overwrite data.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// Writes `bytes` to `path`, which must not exist yet.
///
/// The data goes to a temporary file in the same folder first and is synced to disk.
/// It is then hard-linked into place, which fails if `path` already exists, so an
/// existing file is never replaced, even by a racing writer. On Unix the file is
/// created with mode 0600 (owner read/write only).
pub fn write_new_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if path.exists() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "file already exists"));
    }
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut suffix = [0u8; 8];
    getrandom::fill(&mut suffix).map_err(|e| io::Error::other(e.to_string()))?;
    let name = path.file_name().ok_or_else(|| io::Error::other("path has no file name"))?;
    let tmp = dir.join(format!(".{}.{}.tmp", name.to_string_lossy(), hex_lower(&suffix)));

    let result = (|| {
        let mut file = open_owner_only(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        // Android's SELinux policy blocks link(2) for untrusted apps inside app data dirs;
        // rename(2) is atomic and allowed (we already checked `!path.exists()` above).
        #[cfg(target_os = "android")]
        fs::rename(&tmp, path)?;
        #[cfg(not(target_os = "android"))]
        fs::hard_link(&tmp, path)?;
        sync_dir(dir)
    })();
    let _ = fs::remove_file(&tmp);
    result
}

/// Creates `path` (it must not exist) readable and writable by the owner only.
pub fn open_owner_only(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Creates a folder (and its parents) readable by the owner only, if it does not exist.
///
/// On Unix the folder gets mode 0700. On Windows its access list is replaced so that only the
/// current user (and nobody else, not even the Users group) can open it; files made inside
/// inherit that. An existing folder is left as the user set it up.
pub fn create_private_dir(path: &Path) -> io::Result<()> {
    let existed = path.is_dir();
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)?;
    #[cfg(windows)]
    if !existed {
        windows_owner_only(path)?;
    }
    #[cfg(not(windows))]
    let _ = existed;
    Ok(())
}

/// Windows: remove inherited permissions and grant full control to the current user only.
/// Uses `icacls` and `whoami`, which are part of every Windows since Vista. If it fails the
/// folder is removed again and an error is returned, because a wallet must not sit in a
/// folder other users can read.
#[cfg(windows)]
fn windows_owner_only(path: &Path) -> io::Result<()> {
    use std::process::Command;
    let fail = |msg: String| {
        let _ = fs::remove_dir(path);
        io::Error::other(msg)
    };
    let who = Command::new("whoami")
        .args(["/user", "/fo", "csv", "/nh"])
        .output()
        .map_err(|e| fail(format!("cannot run whoami to find your user id: {e}")))?;
    // output: "DOMAIN\\user","S-1-5-21-..."
    let text = String::from_utf8_lossy(&who.stdout);
    let sid = text
        .trim()
        .rsplit(',')
        .next()
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| s.starts_with("S-1-") && s.chars().all(|c| c.is_ascii_digit() || c == 'S' || c == '-'))
        .ok_or_else(|| fail("cannot read your Windows user id".into()))?;
    let out = Command::new("icacls")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("*{sid}:(OI)(CI)F"))
        .output()
        .map_err(|e| fail(format!("cannot run icacls to make the folder private: {e}")))?;
    if !out.status.success() {
        return Err(fail(format!(
            "icacls could not make the folder private: {}",
            String::from_utf8_lossy(&out.stdout).trim()
        )));
    }
    Ok(())
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w");
        write_new_file(&path, b"first").unwrap();
        let err = write_new_file(&path, b"second").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"first");
        // No temporary files are left behind.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("w");
        write_new_file(&path, b"x").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
