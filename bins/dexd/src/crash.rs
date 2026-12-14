//! A crash note: if dexd panics, say what and where in `crash.log` in the data folder.
//!
//! Release builds abort on a panic, so without this a crash leaves nothing behind but a stopped service. The note
//! holds the time, the version, the thread, the source line and the panic message (cut to 1000 characters), and
//! nothing else: no backtrace (the binary is stripped), no data from the wallet or the swaps. Messages come from our
//! own code and from libraries; none of them is written to carry a secret, and the file is owner-only.
//! A write that fails is ignored: the panic goes on exactly as it would have.

use std::fs::OpenOptions;
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};

pub const CRASH_FILE: &str = "crash.log";
/// When the file grows past this, the old notes are dropped: a crash loop must not fill the disk.
const MAX_BYTES: u64 = 64 * 1024;
const MAX_MESSAGE: usize = 1000;

/// Writes a note for every panic from now on, then lets the normal panic handling go on.
pub fn install(datadir: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = write_note(&datadir.join(CRASH_FILE), &note(info, now_secs()));
        previous(info);
    }));
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn note(info: &PanicHookInfo<'_>, at: u64) -> String {
    let message = match info.payload().downcast_ref::<&str>() {
        Some(s) => (*s).to_string(),
        None => info.payload().downcast_ref::<String>().cloned().unwrap_or_else(|| "(no message)".into()),
    };
    let message: String = message.chars().take(MAX_MESSAGE).collect::<String>().replace('\n', " ");
    let place = info.location().map_or("unknown place".to_string(), |l| format!("{}:{}", l.file(), l.line()));
    let thread = std::thread::current();
    format!("unix time {at}, dexd {}, thread {}, at {place}: {message}\n", dex_types::VERSION, thread.name().unwrap_or("unnamed"))
}

fn write_note(path: &Path, line: &str) -> std::io::Result<()> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    if std::fs::metadata(path).map_or(false, |m| m.len() > MAX_BYTES) {
        opts = OpenOptions::new();
        opts.create(true).write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(line.as_bytes())?;
    f.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_leaves_a_note_and_the_file_stays_small_and_private() {
        let dir = std::env::temp_dir().join(format!("dexd-crash-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(CRASH_FILE);
        install(dir.clone());
        let long = "x".repeat(5000);
        let result = std::panic::catch_unwind(|| panic!("first\nline {long}"));
        assert!(result.is_err());
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("dexd "), "{text}");
        assert!(text.contains("crash.rs"), "{text}");
        assert!(text.contains("first line"), "{text}");
        assert_eq!(text.lines().count(), 1, "newlines in the message must not split the note");
        assert!(text.len() < 1500, "message must be cut: {}", text.len());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Over the size limit the old notes are dropped.
        std::fs::write(&file, vec![b'a'; (MAX_BYTES + 1) as usize]).unwrap();
        let _ = std::panic::catch_unwind(|| panic!("second"));
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("second") && text.len() < 1000, "{}", text.len());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
