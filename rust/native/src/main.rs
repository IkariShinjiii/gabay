//! Gabay's native helper: a small process that speaks lines on stdin and stdout (the same ones the C# helper did).
//! In: "<id> <command>[ <argument>]". Out: "r <id> <json>" for each, and events such as "fs 0" or "media {...}".
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
use std::io::BufRead;
use std::panic::catch_unwind;
use std::sync::atomic::Ordering::Relaxed;
use std::thread;

type Run = fn(&str, &str) -> Option<String>;
const RUN: [Run; 6] = [audio::run, media::run, winlist::run, band::run, traybar::run, files::run];

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [flag, app, helper] = args.as_slice() {
        if flag == "--watch" {
            if let (Ok(app), Ok(helper)) = (app.parse(), helper.parse()) {
                traybar::watch(app, helper);
            }
            return;
        }
    }
    unsafe {
        use windows::Win32::UI::HiDpi::{SetProcessDpiAwareness, PROCESS_SYSTEM_DPI_AWARE};
        let _ = SetProcessDpiAwareness(PROCESS_SYSTEM_DPI_AWARE); // as the C# helper: the commands' pixels assume it
    }
    common::SELF_PID.store(args.first().and_then(|a| a.parse().ok()).unwrap_or(0), Relaxed);
    for start in [audio::start, media::start, winlist::start, band::start, traybar::start, files::start] {
        start();
    }
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let mut parts = line.splitn(3, ' ');
        let (Some(id), Some(cmd)) = (parts.next(), parts.next()) else { continue };
        let (id, cmd, arg) = (id.to_owned(), cmd.to_owned(), parts.next().unwrap_or("").to_owned());
        // Each request on its own thread: a slow one (a Bluetooth scan) must not hold up a window switch.
        // Out of memory for a thread: this request goes unanswered, but the helper lives on.
        let _ = thread::Builder::new().spawn(move || {
            let reply = catch_unwind(|| RUN.iter().find_map(|run| run(&cmd, &arg))).ok().flatten();
            common::send(&format!("r {id} {}", reply.as_deref().unwrap_or("null")));
        });
    }
    // Gabay closed our stdin: it is gone. Give everything back before leaving, whatever one of them does.
    for stop in [band::stop, traybar::stop, winlist::stop, media::stop, audio::stop, files::stop] {
        let _ = catch_unwind(stop);
    }
    std::process::exit(0);
}
