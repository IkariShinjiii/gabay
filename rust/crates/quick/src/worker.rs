//! The worker thread: one COM apartment, a request queue, and the state that lives between requests.
//! It exits after IDLE without a request, so nothing stays open while the Controls tab is not in use.
use crate::sys;
use base64::Engine;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;
use windows::core::Result as WinResult;

const IDLE: Duration = Duration::from_secs(30);

pub enum Req {
    Get,
    /// A validated 0 to 100 level: written and then read back as a full snapshot.
    Vol(u8),
    /// Slider drag: written and acknowledged, no snapshot.
    Svol(u8),
    Mute,
    Bright(u8),
    Sbright(u8),
    Radio(Radio, bool),
    Airplane,
    Dark(bool),
    Media(MediaCmd),
}

#[derive(Clone, Copy)]
pub enum Radio {
    Wifi,
    Bluetooth,
}

#[derive(Clone, Copy)]
pub enum MediaCmd {
    Toggle,
    Next,
    Prev,
}

pub struct Job {
    pub req: Req,
    pub reply: Sender<Reply>,
}

pub enum Reply {
    Snap(Box<Snap>),
    Ack,
    Failed,
}

/// Every part is optional: a part that fails reads as null, the rest still reads.
#[derive(Default)]
pub struct Snap {
    pub volume: Option<f64>,
    pub muted: bool,
    pub brightness: Option<u8>,
    pub layout: String,
    pub wifi: Option<bool>,
    pub bluetooth: Option<bool>,
    pub airplane: Option<bool>,
    pub audio_name: Option<String>,
    pub dark: Option<bool>,
    pub media: Option<Media>,
}

pub struct Media {
    pub title: String,
    pub artist: String,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
    pub updated: i64,
    /// A data URL, or None.
    pub art: Option<String>,
}

/// Starts a worker; None if the thread cannot be made.
pub fn spawn() -> Option<Sender<Job>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new().name("quick".into()).spawn(move || serve(rx)).ok()?;
    Some(tx)
}

fn serve(rx: Receiver<Job>) {
    let _apartments = sys::Apartments::enter();
    let mut worker = Worker::default();
    while let Ok(job) = rx.recv_timeout(IDLE) {
        let reply = worker.handle(job.req);
        // The caller may have given up (timeout); its answer is then dropped.
        let _ = job.reply.send(reply);
    }
}

#[derive(Default)]
struct Worker {
    media: Option<sys::SessionManager>,
    /// The track the art belongs to: art is read only when the track changes.
    art_key: String,
    art: Option<String>,
}

impl Worker {
    fn handle(&mut self, req: Req) -> Reply {
        let ack = matches!(req, Req::Svol(_) | Req::Sbright(_));
        if self.act(&req).is_err() {
            return Reply::Failed;
        }
        if ack {
            Reply::Ack
        } else {
            Reply::Snap(Box::new(self.snapshot()))
        }
    }

    fn act(&mut self, req: &Req) -> WinResult<()> {
        match *req {
            Req::Get => Ok(()),
            Req::Vol(v) | Req::Svol(v) => sys::set_volume(f32::from(v) / 100.0),
            Req::Mute => sys::set_mute(!sys::get_mute()?),
            Req::Bright(v) | Req::Sbright(v) => sys::set_brightness(v),
            Req::Radio(which, on) => sys::set_radio(which, on),
            Req::Airplane => sys::set_airplane(!sys::get_airplane()?),
            Req::Dark(on) => sys::set_dark(on),
            Req::Media(cmd) => {
                self.ensure_manager();
                let Some(mgr) = self.media.as_ref() else { return Ok(()) };
                if let Some(session) = sys::current_session(mgr)? {
                    sys::media_command(&session, cmd)?;
                    // Let the player publish its new state before the snapshot reads it back.
                    std::thread::sleep(Duration::from_millis(250));
                }
                Ok(())
            }
        }
    }

    fn snapshot(&mut self) -> Snap {
        // Read in the old script's order; each part fails on its own.
        let audio_name = sys::audio_name().ok();
        let dark = sys::dark().ok();
        let media = self.media().ok().flatten();
        let airplane = sys::get_airplane().ok();
        // The volume is kept even when the mute read fails, as the old script did.
        let (volume, muted) = match sys::get_volume() {
            Ok(v) => (Some((f64::from(v) * 1000.0).round_ties_even() / 1000.0), sys::get_mute().unwrap_or(false)),
            Err(_) => (None, false),
        };
        let layout = sys::layout().unwrap_or_default();
        let brightness = sys::brightness().ok().flatten();
        let (mut wifi, mut bluetooth) = (None, None);
        for (which, on) in sys::radios().unwrap_or_default() {
            match which {
                Radio::Wifi => wifi = Some(on),
                Radio::Bluetooth => bluetooth = Some(on),
            }
        }
        Snap { volume, muted, brightness, layout, wifi, bluetooth, airplane, audio_name, dark, media }
    }

    fn ensure_manager(&mut self) {
        if self.media.is_none() {
            self.media = sys::session_manager().ok();
        }
    }

    fn media(&mut self) -> WinResult<Option<Media>> {
        self.ensure_manager();
        let Some(mgr) = self.media.as_ref() else { return Ok(None) };
        let Some(session) = sys::current_session(mgr)? else {
            self.art_key.clear();
            self.art = None;
            return Ok(None);
        };
        let t = sys::track(&session)?;
        if t.title.is_empty() && t.artist.is_empty() {
            return Ok(None);
        }
        let key = format!("{}|{}", t.title, t.artist);
        if key != self.art_key {
            self.art_key = key;
            self.art = t
                .thumb
                .as_ref()
                .and_then(|th| sys::thumbnail(th).ok().flatten())
                .and_then(|bytes| data_url(&bytes));
        }
        Ok(Some(Media {
            title: t.title,
            artist: t.artist,
            playing: t.playing,
            position: finite(t.position),
            duration: finite(t.duration),
            updated: t.updated,
            art: self.art.clone(),
        }))
    }
}

fn finite(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

/// The image as a data URL. Windows often leaves the type empty, so it is read from the first base64 characters.
fn data_url(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    let mime = if b64.starts_with("iVBOR") { "image/png" } else { "image/jpeg" };
    Some(format!("data:{mime};base64,{b64}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_url_sniffs_jpeg_png_and_defaults_to_jpeg() {
        assert_eq!(data_url(&[0xFF, 0xD8, 0xFF]).as_deref(), Some("data:image/jpeg;base64,/9j/"));
        assert!(data_url(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]).unwrap_or_default().starts_with("data:image/png;base64,iVBOR"));
        assert!(data_url(&[1, 2, 3]).unwrap_or_default().starts_with("data:image/jpeg;base64,"));
        assert_eq!(data_url(&[]), None);
    }

    #[test]
    fn non_finite_positions_read_as_zero() {
        assert_eq!(finite(f64::NAN), 0.0);
        assert_eq!(finite(12.5), 12.5);
    }
}
