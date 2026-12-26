//! Finding and starting things: Start menu apps, pins, recent files, power, display mode, downloads and system stats.
//! Functions block; the app calls them off its main thread.
use std::path::PathBuf;
use std::sync::OnceLock;

pub mod apps;
pub mod downloads;
pub mod recent;
pub mod system;

mod lnk;
mod startapps;

static DIR: OnceLock<PathBuf> = OnceLock::new();
/// The data folder (launcher.json).
pub fn init(dir: PathBuf) {
    let _ = DIR.set(dir);
}
#[allow(dead_code)] // apps uses it
pub(crate) fn file(name: &str) -> PathBuf {
    DIR.get().expect("launcher::init first").join(name)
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

/// A path under %SystemRoot% (the fixed tools Gabay runs), never from the search path.
pub(crate) fn system_path(rel: &str) -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    PathBuf::from(root).join(rel)
}

/// `%NAME%` parts replaced from the environment; unknown names stay as they are.
pub(crate) fn expand_env(s: &str) -> String {
    use std::sync::OnceLock;
    static VAR: OnceLock<regex::Regex> = OnceLock::new();
    let re = VAR.get_or_init(|| regex::Regex::new(r"%([^%]+)%").expect("static regex"));
    re.replace_all(s, |c: &regex::Captures| std::env::var(&c[1]).unwrap_or_else(|_| c[0].to_string()))
        .into_owned()
}
