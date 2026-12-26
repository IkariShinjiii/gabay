//! Reads a shortcut's target and icon, as Electron's shell.readShortcutLink did. Nothing is resolved, so no dialogs open.
use windows::core::{HSTRING, Interface};
use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

use crate::Com;

/// (target, icon location); either may be empty. None when the file isn't a readable shortcut.
pub(crate) fn read(path: &str) -> Option<(String, String)> {
    let _com = Com::new();
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path), STGM_READ).ok()?;
        let mut target = [0u16; 1024];
        link.GetPath(&mut target, std::ptr::null_mut(), 0).ok()?;
        let mut icon = [0u16; 1024];
        let mut index = 0;
        let _ = link.GetIconLocation(&mut icon, &mut index);
        Some((until_nul(&target), until_nul(&icon)))
    }
}

fn until_nul(buf: &[u16]) -> String {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..n])
}
