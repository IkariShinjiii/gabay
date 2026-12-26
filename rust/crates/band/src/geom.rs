//! The band's decisions, with no Win32 calls: geometry, which windows count, argument parsing and the back-off.
use std::str::FromStr;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

/// A window must reach at least this far below the band's edge to be moved (physical pixels).
pub const ROOM: i32 = 120;

const WS_CHILD: u32 = 0x4000_0000;
const WS_CAPTION: u32 = 0x00C0_0000;
const WS_THICKFRAME: u32 = 0x0004_0000;
const WS_EX_TOPMOST: u32 = 0x8;
const WS_EX_TOOLWINDOW: u32 = 0x80;
const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
/// Topmost, tool and no-activate windows are overlays, never app windows.
const OVERLAY_EX: u32 = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

/// The frame covers the whole monitor.
pub fn covers(f: Rect, mon: Rect) -> bool {
    f.l <= mon.l && f.t <= mon.t && f.r >= mon.r && f.b >= mon.b
}

/// A window whose top is under the band, with room below it, starts below the band instead.
/// A maximized window covers the whole screen when the taskbar auto-hides; that is not a full-screen app.
pub fn should_fit_below(frame: Rect, mon: Rect, band_bottom: i32, zoomed: bool) -> bool {
    if !zoomed && covers(frame, mon) {
        return false;
    }
    !(frame.t < mon.t - 2 || frame.t >= band_bottom || frame.b < band_bottom + ROOM)
}

/// Moving the top edge to y and keeping the bottom edge: x, y, width, height.
pub fn top_moved(win: Rect, frame_top: i32, y: i32) -> (i32, i32, i32, i32) {
    let dy = y - frame_top;
    (win.l, win.t + dy, win.r - win.l, (win.b - win.t) - dy)
}

/// A window that starts exactly where the band ended goes back up when it is gone.
pub fn is_up_candidate(frame: Rect, band_bottom: i32) -> bool {
    (frame.t - band_bottom).abs() <= 1 && frame.b >= band_bottom + ROOM
}

/// The usable area after the band has gone: its top back to where the band started, if Explorer still keeps exactly that.
pub fn give_back(work: Rect, mon: Rect, was: Rect) -> Option<Rect> {
    (work.t == was.b && was.t >= mon.t).then_some(Rect { t: was.t, ..work })
}

/// The band still lies on its screen (a screen that just changed is placed again first).
pub fn sits_on(placed: Rect, mon: Rect, work: Rect) -> bool {
    !(placed.l < mon.l || placed.r > mon.r || placed.t < mon.t || placed.b >= work.b)
}

/// Windows that have a title bar or a sizing border, are not child, overlay windows.
pub fn style_ok(style: u32, ex: u32) -> bool {
    if style & WS_CHILD != 0 || ex & OVERLAY_EX != 0 {
        return false;
    }
    // Neither a title bar nor a sizing border: a borderless window stays where it is.
    (style & WS_CAPTION) == WS_CAPTION || style & WS_THICKFRAME != 0
}

/// Shell windows and the desktop never move.
pub fn class_ok(class: &str) -> bool {
    !matches!(class, "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd")
}

/// Gabay's own windows (the app and this helper) are never moved.
pub fn pid_ok(pid: u32, skip1: u32, skip2: u32) -> bool {
    pid != skip1 && pid != skip2
}

/// A window that just appeared is looked at only if it is not a child or an overlay.
pub fn arrival_ok(style: u32, ex: u32) -> bool {
    style & WS_CHILD == 0 && ex & OVERLAY_EX == 0
}

/// Pause length after the n-th pause: 30 s, then doubling, capped at 10 minutes.
pub fn pause_secs(pauses: u32) -> u64 {
    (30u64 << pauses.min(5)).min(600)
}

const STRIKE_WINDOW: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Still paused: leave the usable area alone.
    Wait,
    /// Something keeps setting the usable area: pause now.
    Pause,
    /// Put the usable area right.
    Fix,
}

/// Counts fixes undone again within seconds; after three, pauses for a while, longer each time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Backoff {
    strikes: u32,
    last_fix: Option<Instant>,
    pauses: u32,
    pause_until: Option<Instant>,
}

impl Backoff {
    /// A band that moved or changed starts counting again (the last fix time is kept).
    pub fn reset(self) -> Self {
        Self { strikes: 0, pauses: 0, pause_until: None, ..self }
    }

    pub fn step(&mut self, now: Instant) -> Verdict {
        if self.pause_until.is_some_and(|until| now < until) {
            return Verdict::Wait;
        }
        let recent = self.last_fix.is_some_and(|f| now.saturating_duration_since(f) < STRIKE_WINDOW);
        self.strikes = if recent { self.strikes + 1 } else { 0 };
        if self.strikes >= 3 {
            self.strikes = 0;
            self.pause_until = Some(now + Duration::from_secs(pause_secs(self.pauses)));
            self.pauses += 1;
            return Verdict::Pause;
        }
        self.last_fix = Some(now);
        Verdict::Fix
    }
}

/// One screen's band: l t r b h, and the notch window handle (0 for none).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Group {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
    pub h: i32,
    pub notch: isize,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Args {
    /// The command replies false.
    Refused,
    /// The old code threw on a number it could not read: the reply is null.
    Bad,
    Groups(Vec<Group>),
}

const MAX_GROUPS: usize = 8;

/// C# int.Parse / long.Parse: whitespace at the ends is fine, a sign is fine.
fn number<T: FromStr>(s: &str) -> Option<T> {
    s.trim_matches(|c: char| matches!(c, ' ' | '\t' | '\n' | '\u{b}' | '\u{c}' | '\r')).parse().ok()
}

/// `appbar` argument: "off", or groups `L T R B H [notch]` separated by ';'. Same checks in the same order as before.
pub fn parse_appbar(arg: &str) -> Args {
    let mut groups = Vec::new();
    if arg != "off" {
        for g in arg.split(';') {
            let n: Vec<&str> = g.trim().split(' ').collect();
            if n.len() != 5 && n.len() != 6 {
                return Args::Refused;
            }
            let mut v = [0i32; 5];
            for (slot, text) in v.iter_mut().zip(&n) {
                match number::<i32>(text) {
                    Some(x) => *slot = x,
                    None => return Args::Bad,
                }
            }
            let notch = match n.get(5) {
                None => 0,
                Some(text) => match number::<i64>(text) {
                    Some(x) => x as isize,
                    None => return Args::Bad,
                },
            };
            groups.push(Group {
                l: v[0],
                t: v[1],
                r: v[2],
                b: v[3],
                h: v[4].clamp(1, 80),
                notch,
            });
        }
        if groups.len() > MAX_GROUPS {
            return Args::Refused;
        }
    }
    Args::Groups(groups)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rr: i32, b: i32) -> Rect {
        Rect { l, t, r: rr, b }
    }

    #[test]
    fn parses_off_and_groups() {
        assert_eq!(parse_appbar("off"), Args::Groups(vec![]));
        assert_eq!(
            parse_appbar("0 0 1920 1080 32"),
            Args::Groups(vec![Group { l: 0, t: 0, r: 1920, b: 1080, h: 32, notch: 0 }])
        );
        let two = parse_appbar(" 0 0 100 100 30 777 ; 1920 0 3840 100 40 ");
        assert_eq!(
            two,
            Args::Groups(vec![
                Group { l: 0, t: 0, r: 100, b: 100, h: 30, notch: 777 },
                Group { l: 1920, t: 0, r: 3840, b: 100, h: 40, notch: 0 },
            ])
        );
    }

    #[test]
    fn clamps_height_and_accepts_signs() {
        match parse_appbar("0 0 10 10 500;0 0 10 10 0") {
            Args::Groups(g) => assert_eq!((g[0].h, g[1].h), (80, 1)),
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(parse_appbar("+0 -0 10 10 5"), Args::Groups(_)));
    }

    #[test]
    fn wrong_field_count_is_refused_and_unreadable_number_is_bad() {
        assert_eq!(parse_appbar("0 0 10 10"), Args::Refused);
        assert_eq!(parse_appbar(""), Args::Refused);
        assert_eq!(parse_appbar("0 0 10 10 5 1 2"), Args::Refused);
        assert_eq!(parse_appbar("0 0 x 10 5"), Args::Bad);
        assert_eq!(parse_appbar("0 0 10 10 5 notch"), Args::Bad);
        assert_eq!(parse_appbar("0  0 10 10 5"), Args::Bad);
        assert_eq!(parse_appbar("0 0 99999999999 10 5"), Args::Bad);
    }

    #[test]
    fn length_is_checked_per_group_in_order() {
        // group 1 has a bad length before group 2's bad number is seen
        assert_eq!(parse_appbar("0 0 x 10 5;0 0 10 10"), Args::Bad);
        assert_eq!(parse_appbar("0 0 10 10 5;0 0 10"), Args::Refused);
    }

    #[test]
    fn more_than_eight_groups_is_refused() {
        let nine = ["0 0 10 10 5"; 9].join(";");
        assert_eq!(parse_appbar(&nine), Args::Refused);
        let eight = ["0 0 10 10 5"; 8].join(";");
        assert!(matches!(parse_appbar(&eight), Args::Groups(g) if g.len() == 8));
    }

    #[test]
    fn fit_below_band_only_for_windows_that_start_under_it() {
        let mon = r(0, 0, 1920, 1080);
        assert!(should_fit_below(r(100, 0, 900, 600), mon, 32, false));
        assert!(!should_fit_below(r(0, 0, 1920, 1080), mon, 32, false)); // full screen
        assert!(should_fit_below(r(0, 0, 1920, 1080), mon, 32, true)); // maximized
        assert!(!should_fit_below(r(0, 40, 900, 600), mon, 32, false)); // starts below the band
        assert!(!should_fit_below(r(0, -10, 900, 600), mon, 32, false)); // dragged above the screen
        assert!(!should_fit_below(r(0, 0, 900, 100), mon, 32, false)); // too little below the band
    }

    #[test]
    fn top_moves_keep_the_bottom_edge() {
        assert_eq!(top_moved(r(10, 0, 510, 400), 0, 32), (10, 32, 500, 368));
        assert!(is_up_candidate(r(0, 32, 0, 400), 32));
        assert!(!is_up_candidate(r(0, 35, 0, 400), 32));
        assert!(!is_up_candidate(r(0, 32, 0, 100), 32));
    }

    #[test]
    fn give_back_only_when_explorer_kept_exactly_the_band() {
        let mon = r(0, 0, 1920, 1080);
        let was = r(0, 0, 1920, 32);
        assert_eq!(give_back(r(0, 32, 1920, 1040), mon, was), Some(r(0, 0, 1920, 1040)));
        assert_eq!(give_back(r(0, 40, 1920, 1040), mon, was), None);
        assert!(sits_on(was, mon, r(0, 32, 1920, 1040)));
        assert!(!sits_on(r(0, 0, 1921, 32), mon, r(0, 32, 1920, 1040)));
    }

    #[test]
    fn window_eligibility() {
        const CAP: u32 = 0x00C0_0000;
        assert!(style_ok(CAP, 0));
        assert!(style_ok(0x0004_0000, 0)); // sizing border only
        assert!(!style_ok(0x0080_0000, 0)); // border, no title bar
        assert!(!style_ok(CAP | WS_CHILD, 0));
        assert!(!style_ok(CAP, WS_EX_TOOLWINDOW));
        assert!(!class_ok("Shell_TrayWnd"));
        assert!(class_ok("Notepad"));
        assert!(!pid_ok(5, 5, 9));
        assert!(!pid_ok(9, 5, 9));
        assert!(pid_ok(7, 5, 9));
        assert!(arrival_ok(CAP, 0));
        assert!(!arrival_ok(WS_CHILD, 0));
        assert!(!arrival_ok(CAP, WS_EX_NOACTIVATE));
    }

    #[test]
    fn pauses_double_to_ten_minutes() {
        let secs: Vec<u64> = (0..7).map(pause_secs).collect();
        assert_eq!(secs, vec![30, 60, 120, 240, 480, 600, 600]);
    }

    #[test]
    fn backoff_pauses_after_three_quick_fixes() {
        let t0 = Instant::now();
        let mut b = Backoff::default();
        assert_eq!(b.step(t0), Verdict::Fix);
        assert_eq!(b.step(t0 + Duration::from_secs(1)), Verdict::Fix);
        assert_eq!(b.step(t0 + Duration::from_secs(2)), Verdict::Fix);
        assert_eq!(b.step(t0 + Duration::from_secs(3)), Verdict::Pause);
        assert_eq!(b.step(t0 + Duration::from_secs(10)), Verdict::Wait);
        assert_eq!(b.step(t0 + Duration::from_secs(33)), Verdict::Fix);
    }

    #[test]
    fn backoff_fixes_spaced_apart_never_pause() {
        let t0 = Instant::now();
        let mut b = Backoff::default();
        for i in 0..6 {
            assert_eq!(b.step(t0 + Duration::from_secs(20 * i)), Verdict::Fix);
        }
    }

    #[test]
    fn backoff_reset_clears_pause_but_keeps_last_fix() {
        let t0 = Instant::now();
        let mut b = Backoff::default();
        for i in 0..4 {
            b.step(t0 + Duration::from_secs(i));
        }
        // the pause is gone; the last fix (t0+2) is still recent, so this is strike 1, not a pause
        let mut reset = b.reset();
        assert_eq!(reset.step(t0 + Duration::from_secs(4)), Verdict::Fix);
    }
}
