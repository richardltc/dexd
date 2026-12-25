//! Starting dexd when the user logs in, and telling them when it needs them, on Linux, macOS and Windows.

use dex_types::{DexError, ErrorCode};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

#[derive(Clone, Copy, PartialEq)]
enum Os {
    Linux,
    Mac,
    Windows,
}

const OS: Os = if cfg!(windows) { Os::Windows } else if cfg!(target_os = "macos") { Os::Mac } else { Os::Linux };

/// The file that makes the system start dexd at login.
fn entry_path() -> Option<PathBuf> {
    let home = std::env::home_dir()?;
    Some(match OS {
        Os::Linux => std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".config")).join("autostart/dexd.desktop"),
        Os::Mac => home.join("Library/LaunchAgents/org.dexd.dexd.plist"),
        Os::Windows => PathBuf::from(std::env::var_os("APPDATA")?).join(r"Microsoft\Windows\Start Menu\Programs\Startup\dexd.cmd"),
    })
}

/// One argument for a Linux `Exec=` line, quoted as the desktop entry specification says.
fn quote_linux(arg: &str) -> String {
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            // escaped once for the quotes and once more for the file
            '"' | '`' | '$' => out.extend(["\\\\", &c.to_string()]),
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

fn xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The contents of that file: `exe` with `args`, in the folder `dir`. `None` if something in them cannot be written safely.
fn entry(os: Os, exe: &str, args: &[String], dir: &str) -> Option<String> {
    // nobody asked for the page at every login; if the wallet needs unlocking a notification says so
    let words: Vec<&str> = [exe].into_iter().chain(args.iter().map(String::as_str).filter(|a| *a != "--no-browser")).chain(["--no-browser"]).collect();
    if words.iter().chain([&dir]).any(|w| w.chars().any(char::is_control)) {
        return None;
    }
    Some(match os {
        Os::Linux => {
            let exec = words.iter().map(|w| quote_linux(w)).collect::<Vec<_>>().join(" ");
            format!("[Desktop Entry]\nType=Application\nName=dexd\nComment=Keeps your dexd offers open\nExec={exec}\nPath={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n", dir.replace('\\', "\\\\"))
        }
        Os::Mac => {
            let list = words.iter().map(|w| format!("    <string>{}</string>\n", xml(w))).collect::<String>();
            format!(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n  <key>Label</key>\n  <string>org.dexd.dexd</string>\n  <key>ProgramArguments</key>\n  <array>\n{list}  </array>\n  <key>WorkingDirectory</key>\n  <string>{}</string>\n  <key>RunAtLoad</key>\n  <true/>\n</dict>\n</plist>\n",
                xml(dir)
            )
        }
        Os::Windows => {
            // a quote cannot be in a Windows path, and there is no safe way to write one here
            if words.iter().chain([&dir]).any(|w| w.contains('"')) {
                return None;
            }
            // a backslash before the closing quote would hide it from the program
            let quoted = |w: &str| format!("\"{}{}\"", w.replace('%', "%%"), if w.ends_with('\\') { "\\" } else { "" });
            let line = words.iter().map(|w| quoted(w)).collect::<Vec<_>>().join(" ");
            format!("@echo off\r\nchcp 65001 >nul\r\ncd /d {}\r\nstart \"dexd\" /min {line}\r\n", format_args!("\"{}\"", dir.replace('%', "%%")))
        }
    })
}

/// Whether dexd starts at login, or `None` where it cannot be arranged.
pub fn starts_at_login() -> Option<bool> {
    entry_path().map(|p| p.exists())
}

pub fn start_at_login(on: bool, exe: Option<&Path>, args: &[String]) -> Result<(), DexError> {
    let path = entry_path().ok_or_else(|| DexError::new(ErrorCode::Storage, "cannot find your home folder"))?;
    let failed = |e: std::io::Error| DexError::new(ErrorCode::Storage, format!("cannot change {}: {e}", path.display()));
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(failed(e)),
            _ => Ok(()),
        };
    }
    let dir = std::env::current_dir().map_err(failed)?;
    let text = exe.and_then(Path::to_str).zip(dir.to_str()).and_then(|(e, d)| entry(OS, e, args, d));
    let text = text.ok_or_else(|| DexError::new(ErrorCode::Storage, "the path or the arguments dexd was started with cannot be used for this"))?;
    std::fs::create_dir_all(path.parent().expect("has a folder")).map_err(failed)?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &path)).map_err(failed)
}

/// Shows a desktop notification with the system's own program for it, if there is a desktop. `title` and `text` are
/// dexd's own words, without quotes.
pub fn notify(title: &str, text: &str) {
    debug_assert!(!format!("{title}{text}").contains(['"', '\'', '\\']));
    let mut cmd = match OS {
        Os::Linux => {
            if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
                return;
            }
            let mut c = Command::new("notify-send");
            c.args(["--app-name=dexd", title, text]);
            c
        }
        Os::Mac => {
            let mut c = Command::new("/usr/bin/osascript");
            c.args(["-e", &format!("display notification \"{text}\" with title \"{title}\"")]);
            c
        }
        Os::Windows => {
            let script = format!(
                "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; $n = New-Object System.Windows.Forms.NotifyIcon; $n.Icon = [System.Drawing.SystemIcons]::Information; $n.Visible = $true; $n.ShowBalloonTip(15000, '{title}', '{text}', 'Info'); Start-Sleep 16; $n.Dispose()"
            );
            let mut c = Command::new("powershell");
            c.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
            c
        }
    };
    if let Ok(mut child) = cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        // collected when it ends, so it does not stay behind as a zombie
        let _ = std::thread::Builder::new().name("notify".into()).spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_start_entry_keeps_the_arguments_on_every_system() {
        let e = entry(Os::Linux, "/opt/my apps/dexd", &args(&["--no-browser", "--datadir", "/d/50% \"x\" $HOME"]), "/home/me").unwrap();
        assert!(e.contains("\nExec=\"/opt/my apps/dexd\" \"--datadir\" \"/d/50%% \\\\\"x\\\\\" \\\\$HOME\" \"--no-browser\"\nPath=/home/me\n"), "{e}");

        let e = entry(Os::Mac, "/Applications/dexd", &args(&["--datadir", "/a & <b>"]), "/Users/me").unwrap();
        assert!(e.contains("<string>/Applications/dexd</string>\n    <string>--datadir</string>\n    <string>/a &amp; &lt;b&gt;</string>\n    <string>--no-browser</string>\n"), "{e}");

        let e = entry(Os::Windows, r"C:\Program Files\dexd.exe", &args(&["--datadir", r"D:\100%\"]), r"C:\Users\Zoë").unwrap();
        assert!(e.ends_with("cd /d \"C:\\Users\\Zoë\"\r\nstart \"dexd\" /min \"C:\\Program Files\\dexd.exe\" \"--datadir\" \"D:\\100%%\\\\\" \"--no-browser\"\r\n"), "{e}");
    }

    #[test]
    fn nothing_can_break_out_of_the_start_entry() {
        for os in [Os::Linux, Os::Mac, Os::Windows] {
            assert!(entry(os, "dexd", &args(&["a\nExec=evil"]), "/").is_none());
            assert!(entry(os, "dexd", &[], "/a\r\nb").is_none());
        }
        assert!(entry(Os::Windows, "dexd", &args(&["\" & evil & \""]), "/").is_none());
    }
}
