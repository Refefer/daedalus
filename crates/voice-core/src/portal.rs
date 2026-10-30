//! Pieces of the first-run Wi-Fi setup hotspot that parse input from untrusted clients: the
//! captive-portal DNS responder, the setup form, and the QR code payload that joins the hotspot.
//! Each is bounded and allocation-light, and none of them interprets more than it must.

/// Largest DNS message we read or write (classic UDP limit).
pub const DNS_MAX: usize = 512;

const TYPE_A: u16 = 1;
const CLASS_IN: u16 = 1;

/// Answers a DNS query with `ip` for every name, which is how phones discover a captive portal.
///
/// Only standard queries with exactly one question are answered; anything else (responses,
/// other opcodes, compressed or malformed names, truncated packets) gets `None` and is dropped.
/// A queries get one answer; other types get an empty answer (NOERROR, no data).
pub fn dns_answer(query: &[u8], ip: [u8; 4]) -> Option<Vec<u8>> {
    if query.len() < 12 || query.len() > DNS_MAX {
        return None;
    }
    let flags = u16::from_be_bytes([query[2], query[3]]);
    let is_response = flags & 0x8000 != 0;
    let opcode = (flags >> 11) & 0xf;
    let questions = u16::from_be_bytes([query[4], query[5]]);
    let answers = u16::from_be_bytes([query[6], query[7]]);
    if is_response || opcode != 0 || questions != 1 || answers != 0 {
        return None;
    }
    // The question name: length-prefixed labels, no compression pointers.
    let mut at = 12;
    let mut name_len = 0;
    loop {
        let len = usize::from(*query.get(at)?);
        at += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None; // a compression pointer or reserved label type
        }
        name_len += len + 1;
        if name_len > 255 {
            return None;
        }
        at += len;
    }
    let qtype = u16::from_be_bytes([*query.get(at)?, *query.get(at + 1)?]);
    let qclass = u16::from_be_bytes([*query.get(at + 2)?, *query.get(at + 3)?]);
    let question_end = at + 4;
    if qclass != CLASS_IN {
        return None;
    }
    let answer = qtype == TYPE_A;

    let mut out = Vec::with_capacity(question_end + 16);
    out.extend_from_slice(&query[0..2]); // id
    // QR, opcode 0, AA, RD copied from the query; RA clear; RCODE 0.
    let rd = flags & 0x0100;
    out.extend_from_slice(&(0x8400 | rd).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes()); // questions
    out.extend_from_slice(&u16::from(answer).to_be_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]); // authority, additional
    out.extend_from_slice(&query[12..question_end]);
    if answer {
        out.extend_from_slice(&[0xc0, 0x0c]); // pointer to the question name
        out.extend_from_slice(&TYPE_A.to_be_bytes());
        out.extend_from_slice(&CLASS_IN.to_be_bytes());
        out.extend_from_slice(&60u32.to_be_bytes()); // TTL
        out.extend_from_slice(&4u16.to_be_bytes());
        out.extend_from_slice(&ip);
    }
    Some(out)
}

/// Limits for [`parse_form`].
pub const FORM_MAX_BYTES: usize = 1024;
pub const FORM_MAX_FIELDS: usize = 8;

/// Parses an `application/x-www-form-urlencoded` body of at most [`FORM_MAX_BYTES`] and
/// [`FORM_MAX_FIELDS`] fields. Names and values must decode to UTF-8.
pub fn parse_form(body: &[u8]) -> Result<Vec<(String, String)>, String> {
    if body.len() > FORM_MAX_BYTES {
        return Err("form too large".into());
    }
    let body = std::str::from_utf8(body).map_err(|_| "form is not UTF-8".to_string())?;
    let mut fields = Vec::new();
    for pair in body.split('&').filter(|p| !p.is_empty()) {
        if fields.len() == FORM_MAX_FIELDS {
            return Err("too many form fields".into());
        }
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        fields.push((percent_decode(name)?, percent_decode(value)?));
    }
    Ok(fields)
}

fn percent_decode(s: &str) -> Result<String, String> {
    let mut bytes = Vec::with_capacity(s.len());
    let mut iter = s.bytes();
    while let Some(b) = iter.next() {
        bytes.push(match b {
            b'+' => b' ',
            b'%' => {
                let hex = |c: Option<u8>| c.and_then(|c| (c as char).to_digit(16));
                match (hex(iter.next()), hex(iter.next())) {
                    (Some(hi), Some(lo)) => (hi * 16 + lo) as u8,
                    _ => return Err("bad %-escape in form".into()),
                }
            }
            b => b,
        });
    }
    String::from_utf8(bytes).map_err(|_| "form field is not UTF-8".into())
}

/// The payload of a QR code that joins a WPA2 network (the de-facto `WIFI:` scheme phones
/// understand), with `\ ; , : "` escaped.
pub fn wifi_qr_payload(ssid: &str, password: &str) -> String {
    fn escape(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for c in s.chars() {
            if matches!(c, '\\' | ';' | ',' | ':' | '"') {
                out.push('\\');
            }
            out.push(c);
        }
        out
    }
    if password.is_empty() {
        format!("WIFI:T:nopass;S:{};;", escape(ssid))
    } else {
        format!("WIFI:T:WPA;S:{};P:{};;", escape(ssid), escape(password))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A query for `example.com` of type `qtype`, as a phone would send it.
    fn query(qtype: u16) -> Vec<u8> {
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        q.extend_from_slice(b"\x07example\x03com\x00");
        q.extend_from_slice(&qtype.to_be_bytes());
        q.extend_from_slice(&1u16.to_be_bytes());
        q
    }

    #[test]
    fn answers_a_queries() {
        let q = query(TYPE_A);
        let r = dns_answer(&q, [192, 168, 4, 1]).unwrap();
        assert_eq!(&r[0..2], &[0x12, 0x34]);
        assert_eq!(&r[2..4], &[0x85, 0x00]); // response, authoritative, recursion desired
        assert_eq!(&r[4..8], &[0, 1, 0, 1]);
        assert_eq!(&r[12..q.len()], &q[12..]);
        assert_eq!(
            &r[q.len()..],
            &[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 192, 168, 4, 1]
        );
    }

    #[test]
    fn other_types_get_no_data() {
        let q = query(28); // AAAA
        let r = dns_answer(&q, [192, 168, 4, 1]).unwrap();
        assert_eq!(&r[6..8], &[0, 0]);
        assert_eq!(r.len(), q.len());
    }

    #[test]
    fn drops_malformed_queries() {
        let ip = [10, 0, 0, 1];
        assert!(dns_answer(&[0; 11], ip).is_none());
        assert!(
            dns_answer(&query(TYPE_A)[..20], ip).is_none(),
            "truncated name"
        );
        let mut response = query(TYPE_A);
        response[2] |= 0x80;
        assert!(dns_answer(&response, ip).is_none());
        let mut two_questions = query(TYPE_A);
        two_questions[5] = 2;
        assert!(dns_answer(&two_questions, ip).is_none());
        let mut pointer = query(TYPE_A);
        pointer[12] = 0xc0;
        assert!(dns_answer(&pointer, ip).is_none());
        let mut long = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        for _ in 0..5 {
            long.push(63);
            long.extend_from_slice(&[b'a'; 63]);
        }
        long.extend_from_slice(&[0, 0, 1, 0, 1]);
        assert!(dns_answer(&long, ip).is_none(), "name over 255 bytes");
        assert!(dns_answer(&[0; 600], ip).is_none());
    }

    #[test]
    fn parses_forms() {
        let fields = parse_form(b"ssid=My+Net%21&password=p%26ss%3Dword&empty=").unwrap();
        assert_eq!(
            fields,
            vec![
                ("ssid".into(), "My Net!".into()),
                ("password".into(), "p&ss=word".into()),
                ("empty".into(), "".into())
            ]
        );
        assert!(parse_form(b"a=%zz").is_err());
        assert!(parse_form(b"a=%c3").is_err(), "invalid UTF-8");
        assert!(parse_form(&[b'a'; 1025]).is_err());
        assert!(parse_form(b"a&b&c&d&e&f&g&h&i").is_err());
    }

    #[test]
    fn escapes_qr_payloads() {
        assert_eq!(
            wifi_qr_payload("W7C-AB12", "abc;def"),
            "WIFI:T:WPA;S:W7C-AB12;P:abc\\;def;;"
        );
        assert_eq!(wifi_qr_payload("a:b", ""), "WIFI:T:nopass;S:a\\:b;;");
    }
}
