//! What the media, notes, privacy and system parts share: WinRT waits, JSON strings, idle time, apartments.
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

thread_local! {
    // A thread that already has another apartment answers RPC_E_CHANGED_MODE; the calls still work there.
    static APARTMENT: () = {
        let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
    };
}

/// Puts the calling thread in the multithreaded apartment for COM and WinRT. Call it first on every thread that uses them.
pub fn init_thread() {
    APARTMENT.with(|_| ());
}

/// Waits for a WinRT async operation and returns its result, as the helper's W did: polls every 5 ms, cancels after 5 s.
/// A macro because the operation's type lives in windows-future, which this crate doesn't depend on.
macro_rules! wait {
    ($op:expr) => {{
        let op = $op;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let waited: windows_core::Result<()> = loop {
            match op.Status() {
                Ok(s) if s.0 == 0 => {} // 0 is Started
                Ok(_) => break Ok(()),
                Err(e) => break Err(e),
            }
            if std::time::Instant::now() > until {
                let _ = op.Cancel();
                break Err(windows_core::Error::from_hresult(windows_core::HRESULT::from_win32(1460))); // ERROR_TIMEOUT
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        waited.and_then(|()| op.GetResults())
    }};
}

/// A JSON string, or null when there is none.
pub fn json_str(s: Option<&str>) -> String {
    match s {
        Some(s) => serde_json::Value::String(s.to_owned()).to_string(),
        None => "null".to_owned(),
    }
}

/// Milliseconds since the last key press or mouse move anywhere.
pub fn idle_ms() -> u32 {
    let mut info = LASTINPUTINFO { cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        unsafe { GetTickCount() }.wrapping_sub(info.dwTime)
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_strings_escape_like_the_helper() {
        assert_eq!(json_str(Some("a\"b\\c")), r#""a\"b\\c""#);
        assert_eq!(json_str(Some("x\u{1}y")), r#""x\u0001y""#);
        assert_eq!(json_str(Some("é")), "\"é\"");
        assert_eq!(json_str(None), "null");
    }
}
