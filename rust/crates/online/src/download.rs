//! Port of electron/download.ts: reads a body to the end while saying how far it has got.
//! The body is read on a worker thread, so a stall is seen by a timeout on the channel.
use reqwest::blocking::Client;
use std::io::Read;
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

pub(crate) struct Opts {
    /// Expected size in bytes, 0 if unknown. The response's own Content-Length wins when it has one.
    pub size: u64,
    /// Gives up once more than this has come in.
    pub max_bytes: u64,
    /// Gives up when no data has arrived for this long.
    pub stall: Duration,
    /// Gives up after this long in all.
    pub total: Duration,
}

enum Msg {
    Head(u64),
    Chunk(Vec<u8>),
    End,
    Failed,
}

/// The whole body, or None if the request failed, stalled, ran too long or grew too big. `progress` gets
/// (received, total) at most about four times a second, and once at the end.
pub(crate) fn download(client: &Client, url: &str, o: &Opts, progress: &dyn Fn(u64, u64)) -> Option<Vec<u8>> {
    let (tx, rx) = mpsc::channel();
    let (c, u, total) = (client.clone(), url.to_string(), o.total);
    std::thread::spawn(move || read_body(&c, &u, total, &tx));
    let mut data = Vec::new();
    let mut expected = 0u64;
    let mut received = 0u64;
    let mut told = Instant::now();
    loop {
        match rx.recv_timeout(o.stall) {
            Ok(Msg::Head(len)) => {
                expected = if len > 0 { len } else { o.size };
                if expected > o.max_bytes {
                    return None;
                }
                progress(0, expected);
            }
            Ok(Msg::Chunk(bytes)) => {
                received += bytes.len() as u64;
                if received > o.max_bytes {
                    return None;
                }
                data.extend_from_slice(&bytes);
                if told.elapsed() >= Duration::from_millis(250) {
                    told = Instant::now();
                    progress(received, expected);
                }
            }
            Ok(Msg::End) => {
                progress(received, expected);
                return Some(data);
            }
            // Failed, or no data for the stall time. The worker stops at its next send, or at the total time.
            Ok(Msg::Failed) | Err(_) => return None,
        }
    }
}

fn read_body(client: &Client, url: &str, total: Duration, tx: &Sender<Msg>) {
    let Ok(mut res) = client.get(url).timeout(total).send() else {
        let _ = tx.send(Msg::Failed);
        return;
    };
    if !res.status().is_success() {
        let _ = tx.send(Msg::Failed);
        return;
    }
    if tx.send(Msg::Head(res.content_length().unwrap_or(0))).is_err() {
        return;
    }
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match res.read(&mut buf) {
            Ok(0) => {
                let _ = tx.send(Msg::End);
                return;
            }
            Ok(n) => {
                if tx.send(Msg::Chunk(buf[..n].to_vec())).is_err() {
                    return;
                }
            }
            Err(_) => {
                let _ = tx.send(Msg::Failed);
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::TcpListener;

    /// Serves one fixed body on 127.0.0.1, then closes. Returns the URL.
    fn serve(body: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("loopback bind");
        let addr = listener.local_addr().expect("local addr");
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut req = [0u8; 1024];
                let _ = std::io::Read::read(&mut s, &mut req);
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = s.write_all(head.as_bytes());
                let _ = s.write_all(body);
            }
        });
        format!("http://{addr}/file")
    }

    fn opts(max: u64) -> Opts {
        Opts { size: 0, max_bytes: max, stall: Duration::from_secs(5), total: Duration::from_secs(10) }
    }

    fn client() -> Client {
        Client::builder().build().expect("client")
    }

    #[test]
    fn reads_the_whole_body_and_reports_progress() {
        static BODY: [u8; 3000] = [7u8; 3000];
        let url = serve(&BODY);
        let last = std::cell::Cell::new(0u64);
        let got = download(&client(), &url, &opts(10_000), &|r, _| last.set(r)).expect("body");
        assert_eq!(got.len(), 3000);
        assert_eq!(last.get(), 3000);
    }

    #[test]
    fn gives_up_when_the_body_is_too_big() {
        static BODY: [u8; 3000] = [1u8; 3000];
        let url = serve(&BODY);
        assert!(download(&client(), &url, &opts(1000), &|_, _| {}).is_none());
    }
}
