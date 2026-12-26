//! What other programs send to the tray (WM_COPYDATA with dwData 1), and the JSON Gabay writes back. No windows here.

/// The signature the shell puts first in each tray message.
pub const SIG: u32 = 0x3475_3423;
/// The whole message (the C# struct's size): anything longer is cut to this.
pub const FULL: usize = 964;
/// Signature, message and the start of the icon data: a shorter message is not read at all.
pub const HEAD: usize = 32;

/// The fields of one tray message, read at fixed offsets. Handles are 32 bits in the message.
pub struct TrayData {
    pub msg: u32,
    pub hwnd: u32,
    pub uid: u32,
    pub uflags: u32,
    pub cb_msg: u32,
    pub hicon: u32,
    pub tip: String,
    pub state: u32,
    pub state_mask: u32,
    pub version: u32,
    pub guid: [u8; 16],
}

/// Reads a message as the C# did: a short one reads as zeros past its end, a long one is cut to FULL bytes.
/// None when it is shorter than HEAD or its signature is wrong.
pub fn parse(bytes: &[u8]) -> Option<TrayData> {
    if bytes.len() < HEAD {
        return None;
    }
    let mut buf = [0u8; FULL];
    let n = bytes.len().min(FULL);
    buf[..n].copy_from_slice(&bytes[..n]);
    let u32_at = |at: usize| u32::from_le_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]);
    if u32_at(0) != SIG {
        return None;
    }
    // szTip: 128 UTF-16 units, read up to the first zero
    let tip: Vec<u16> = buf[32..288]
        .as_chunks::<2>().0.iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&c| c != 0)
        .collect();
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&buf[944..960]);
    Some(TrayData {
        msg: u32_at(4),
        hwnd: u32_at(12),
        uid: u32_at(16),
        uflags: u32_at(20),
        cb_msg: u32_at(24),
        hicon: u32_at(28),
        tip: String::from_utf16_lossy(&tip),
        state: u32_at(288),
        state_mask: u32_at(292),
        version: u32_at(808),
        guid,
    })
}

/// A guid as .NET's ToString("N") writes it: lower-case hex, the first three fields little-endian.
pub fn guid_n(g: &[u8; 16]) -> String {
    let d1 = u32::from_le_bytes([g[0], g[1], g[2], g[3]]);
    let d2 = u16::from_le_bytes([g[4], g[5]]);
    let d3 = u16::from_le_bytes([g[6], g[7]]);
    let rest: String = g[8..].iter().map(|b| format!("{b:02x}")).collect();
    format!("{d1:08x}{d2:04x}{d3:04x}{rest}")
}

/// The item key: the guid when the message names one, else the window (sign-extended, as the C# made it) and the id.
pub fn item_key(d: &TrayData) -> String {
    if d.uflags & 0x20 != 0 && d.guid != [0; 16] {
        return guid_n(&d.guid);
    }
    format!("{}-{}", d.hwnd as i32 as i64, d.uid)
}

/// A JSON string as the C# J() wrote it: only quotes, backslashes and control characters are escaped.
pub fn json_str(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One tray item as the JSON array element `tray` events carry.
pub fn item_json(key: &str, tip: &str, icon: &str) -> String {
    format!("{{\"id\":{},\"tip\":{},\"icon\":{}}}", json_str(key), json_str(tip), json_str(icon))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A message with the given fields set; everything else is zero.
    fn msg(len: usize, f: impl FnOnce(&mut [u8])) -> Vec<u8> {
        let mut b = vec![0u8; len];
        if len >= 4 {
            b[..4].copy_from_slice(&SIG.to_le_bytes());
        }
        f(&mut b);
        b
    }

    fn put(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    #[test]
    fn short_messages_are_refused() {
        for len in [0, 1, 4, 31] {
            assert!(parse(&msg(len, |_| {})).is_none(), "len {len}");
        }
    }

    #[test]
    fn head_only_reads_zeros_past_its_end() {
        let d = parse(&msg(HEAD, |b| put(b, 16, 7))).expect("head is enough");
        assert_eq!((d.uid, d.tip.as_str(), d.state_mask, d.version), (7, "", 0, 0));
    }

    #[test]
    fn partial_message_fields_inside_reach() {
        // 152 bytes: the tip starts at 32 and is cut short, the state fields are past the end
        let b = msg(152, |b| {
            put(b, 4, 1);
            b[32..36].copy_from_slice(&[b'a', 0, b'b', 0]);
        });
        let d = parse(&b).expect("parses");
        assert_eq!(d.msg, 1);
        assert_eq!(d.tip, "ab");
        assert_eq!(d.state, 0);
    }

    #[test]
    fn just_under_full_size_reads_the_last_field() {
        let d = parse(&msg(963, |b| put(b, 808, 4))).expect("parses");
        assert_eq!(d.version, 4);
        assert_eq!(d.hicon, 0);
    }

    #[test]
    fn oversized_is_cut_and_still_reads() {
        let b = msg(10_000, |b| {
            put(b, 4, 2);
            put(b, 808, 4);
        });
        let d = parse(&b).expect("parses");
        assert_eq!((d.msg, d.version), (2, 4));
    }

    #[test]
    fn bad_signature_is_refused() {
        let mut b = msg(FULL, |_| {});
        b[0] ^= 1;
        assert!(parse(&b).is_none());
    }

    #[test]
    fn unterminated_tip_is_128_units() {
        let d = parse(&msg(FULL, |b| b[32..288].fill(b'x'))).expect("parses");
        assert_eq!(d.tip.chars().count(), 128);
    }

    #[test]
    fn lone_surrogate_becomes_replacement_character() {
        let d = parse(&msg(FULL, |b| b[32..34].copy_from_slice(&[0x00, 0xd8]))).expect("parses");
        assert_eq!(d.tip, "\u{fffd}");
    }

    #[test]
    fn garbage_never_panics() {
        // a fixed pseudo-random sequence, so the test is the same every run
        let mut seed: u32 = 0x1234_5678;
        for round in 0..400 {
            let len = (round * 37) % (FULL + 300);
            let mut b = Vec::with_capacity(len);
            for _ in 0..len {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                b.push((seed >> 16) as u8);
            }
            if round % 2 == 0 && len >= 4 {
                b[..4].copy_from_slice(&SIG.to_le_bytes());
            }
            let _ = parse(&b);
        }
    }

    #[test]
    fn high_bit_window_handle_is_sign_extended_in_the_key() {
        let d = parse(&msg(FULL, |b| {
            put(b, 12, 0xFFFF_FFFF);
            put(b, 16, 9);
        }))
        .expect("parses");
        assert_eq!(item_key(&d), "-1-9");
        let d = parse(&msg(FULL, |b| put(b, 12, 0x8000_0001))).expect("parses");
        assert_eq!(item_key(&d), "-2147483647-0");
    }

    #[test]
    fn guid_key_uses_little_endian_fields() {
        let d = parse(&msg(FULL, |b| {
            put(b, 20, 0x20);
            b[944..960].copy_from_slice(&[
                0x78, 0x56, 0x34, 0x12, 0xbc, 0x9a, 0xf0, 0xde, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08,
            ]);
        }))
        .expect("parses");
        assert_eq!(item_key(&d), "123456789abcdef00102030405060708");
    }

    #[test]
    fn zero_guid_falls_back_to_window_key() {
        let d = parse(&msg(FULL, |b| {
            put(b, 20, 0x20);
            put(b, 16, 3);
        }))
        .expect("parses");
        assert_eq!(item_key(&d), "0-3");
    }

    #[test]
    fn json_escapes_like_the_old_helper() {
        assert_eq!(json_str("a\"b\\c\n\u{1}é"), "\"a\\\"b\\\\c\\u000a\\u0001é\"");
        assert_eq!(json_str(""), "\"\"");
    }

    #[test]
    fn item_json_has_the_three_fields() {
        assert_eq!(item_json("k", "t", "i"), "{\"id\":\"k\",\"tip\":\"t\",\"icon\":\"i\"}");
    }
}
