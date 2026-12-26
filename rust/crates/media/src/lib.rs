//! The helper's now-playing, notification, camera and microphone, Do not disturb, network, hardware and Bluetooth
//! parts, ported from electron/nativeSource.ts. Pushes go out as lines; the commands answer with JSON.
#[macro_use]
mod util;
mod media;
mod notes;
mod privacy;
mod system;

/// Starts the loops that push now-playing, notification and camera/microphone lines.
pub fn start() {
    std::thread::spawn(media::run_loop);
    std::thread::spawn(notes::run_loop);
    std::thread::spawn(privacy::run_loop);
}

/// Answers one helper command with its JSON reply, or None when the command isn't one of this crate's.
pub fn run(cmd: &str, arg: &str) -> Option<String> {
    if !matches!(cmd, "media" | "seek" | "notes" | "notedismiss" | "noteopen" | "dnd" | "net" | "hw" | "bt") {
        return None;
    }
    util::init_thread();
    // A failure the helper answered with "null" (its command threw) is answered the same way here.
    let reply = match cmd {
        "media" => flag_or_null(media::command(arg)),
        "seek" => match arg.trim().parse::<f64>() {
            Ok(seconds) if seconds.is_finite() => flag_or_null(media::seek(seconds)),
            _ => "null".to_owned(),
        },
        "notes" => {
            notes::set_on(arg == "on");
            "true".to_owned()
        }
        "notedismiss" => match arg.trim().parse::<u32>() {
            Ok(id) => notes::dismiss(id).to_string(),
            Err(_) => "false".to_owned(),
        },
        "noteopen" => match arg.trim().parse::<u32>() {
            Ok(id) => notes::open(id).to_string(),
            Err(_) => "null".to_owned(),
        },
        "dnd" => system::dnd().to_string(),
        "net" => util::json_str(Some(system::net())),
        "hw" => system::hardware(),
        "bt" => system::bluetooth(),
        _ => return None,
    };
    Some(reply)
}

fn flag_or_null(r: windows_core::Result<bool>) -> String {
    match r {
        Ok(b) => b.to_string(),
        Err(_) => "null".to_owned(),
    }
}

/// Gabay is gone or quitting: put back whatever this crate changed in Windows.
pub fn stop() {
    // Nothing here changes Windows: the loops and the camera monitor end with the process.
}
