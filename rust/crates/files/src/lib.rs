//! The helper's "files" and "appicon" commands, and the shell's picture for a path.
use std::sync::mpsc;
use std::time::Duration;

use base64::Engine;
use common as _;

mod icon;
mod search;

/// The helper gave up on an icon after this long; the shell is then asked no more.
const ICON_WAIT: Duration = Duration::from_secs(6);

pub fn start() {}

/// Answers one helper command with its JSON reply, or None when the command isn't one of this crate's.
pub fn run(cmd: &str, arg: &str) -> Option<String> {
    match cmd {
        "files" => Some(search::files(&decode(arg).unwrap_or_default())),
        "appicon" => Some(match decode(arg).and_then(|path| shell_icon(&path, 48)) {
            Some(png) => format!("\"{}\"", base64::engine::general_purpose::STANDARD.encode(png)),
            None => "null".into(),
        }),
        _ => None,
    }
}

/// Gabay is gone or quitting: put back whatever this crate changed in Windows.
pub fn stop() {}

/// The picture the shell shows for a file, program or "shell:AppsFolder\\..." item, as PNG bytes, `px` square.
pub fn shell_icon(path: &str, px: i32) -> Option<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let path = path.to_owned();
    // Detached on timeout, as the helper's thread was: the shell call can't be cancelled.
    std::thread::spawn(move || {
        let _ = tx.send(icon::render(&path, px));
    });
    rx.recv_timeout(ICON_WAIT).ok().flatten()
}

/// The argument is base64 of UTF-8 text.
fn decode(arg: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(arg).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// COM for this thread; uninitialised on drop only when this call initialised it.
pub(crate) struct Com(bool);

impl Com {
    pub(crate) fn new() -> Com {
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        // S_OK and S_FALSE both need a CoUninitialize; RPC_E_CHANGED_MODE does not.
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}
