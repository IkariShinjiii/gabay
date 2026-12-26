//! The Windows taskbar (its auto-hide, and hiding it outright) and Gabay as the notification area (the tray icons).
mod parse;
mod taskbar;
mod tray;

use std::sync::atomic::{AtomicI32, Ordering::Relaxed};

/// The taskbar's auto-hide setting from before Gabay changed it: put back when Gabay goes (-1: nothing to put back).
static TB_RESTORE: AtomicI32 = AtomicI32::new(-1);

pub fn start() {
    let _ = common::TRAY_ASIDE.set(tray::aside);
    let _ = common::TRAY_BACK.set(tray::back);
}

/// Answers one helper command with its JSON reply, or None when the command isn't one of this crate's.
pub fn run(cmd: &str, arg: &str) -> Option<String> {
    let yes = |b: bool| if b { "true" } else { "false" }.to_owned();
    Some(match cmd {
        "tbget" => yes(taskbar::auto_hide()),
        "tbset" => {
            // tbset <0|1> [restore 0|1]: the restore value is put back if Gabay goes away without saying so.
            let a: Vec<&str> = arg.split(' ').collect();
            TB_RESTORE.store(a.get(1).map_or(-1, |r| i32::from(*r == "1")), Relaxed);
            taskbar::set_auto_hide(a[0] == "1");
            "true".to_owned()
        }
        "tbhide" => {
            taskbar::hide(arg == "1");
            "true".to_owned()
        }
        "tray" => match tray::command(arg) {
            Some(()) => "true".to_owned(),
            None => "null".to_owned(),
        },
        "trayclick" => yes(tray::click(arg)),
        "traywait" => match tray::wait(arg) {
            Some(open) => yes(open),
            None => "null".to_owned(),
        },
        "startmenu" => yes(taskbar::start_menu()),
        "desktop" => yes(taskbar::show_desktop()),
        _ => return None,
    })
}

/// Gabay is gone or quitting: put back whatever this crate changed in Windows.
pub fn stop() {
    tray::stop();
    taskbar::hide(false);
    let restore = TB_RESTORE.load(Relaxed);
    if restore >= 0 {
        taskbar::set_auto_hide(restore == 1);
    }
}

/// The separate `--watch` process: waits for Gabay or its helper to end without cleaning up, then restores the taskbar.
pub fn watch(app: u32, helper: u32) {
    taskbar::watch(app, helper);
}
