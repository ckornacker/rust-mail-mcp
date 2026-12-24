//! IMAP4rev1 modified UTF-7. Only the shifted portions use UTF-16BE.
use crate::error::{Error, Result, check};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};

pub fn encode(s: &str) -> String {
    let mut out = String::new();
    let mut buf = Vec::new();
    let flush = |out: &mut String, bytes: &mut Vec<u8>| {
        if !bytes.is_empty() {
            out.push('&');
            out.push_str(&STANDARD_NO_PAD.encode(&*bytes).replace('/', ","));
            out.push('-');
            bytes.clear();
        }
    };
    for ch in s.chars() {
        if ch.is_ascii() {
            flush(&mut out, &mut buf);
            out.push(ch);
            if ch == '&' {
                out.push('-');
            }
        } else {
            for unit in ch.encode_utf16(&mut [0; 2]) {
                buf.extend(unit.to_be_bytes());
            }
        }
    }
    flush(&mut out, &mut buf);
    out
}
pub fn decode(mut s: &str) -> Result<String> {
    let mut out = String::new();
    while let Some((before, rest)) = s.split_once('&') {
        out.push_str(before);
        let (shift, tail) = rest.split_once('-').ok_or(Error::Imap)?;
        if shift.is_empty() {
            out.push('&');
        } else {
            let bytes = STANDARD_NO_PAD
                .decode(shift.replace(',', "/"))
                .map_err(|_| Error::Imap)?;
            let (pairs, remainder) = bytes.as_chunks::<2>();
            check(remainder.is_empty(), "Invalid IMAP folder encoding")?;
            out.push_str(
                &String::from_utf16(
                    &pairs
                        .iter()
                        .copied()
                        .map(u16::from_be_bytes)
                        .collect::<Vec<_>>(),
                )
                .map_err(|_| Error::Imap)?,
            );
        }
        s = tail;
    }
    out.push_str(s);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn modified_utf7_matches_wire_encoding_and_round_trips_mixed_shifts() {
        // A round trip alone would miss matching mistakes in both directions.
        for (name, wire) in [
            ("~peter/mail/台北/日本語", "~peter/mail/&U,BTFw-/&ZeVnLIqe-"),
            ("A&B", "A&-B"),
            ("🔥", "&2D3dJQ-"),
        ] {
            assert_eq!(encode(name), wire);
            assert_eq!(decode(wire).unwrap(), name);
        }
        let alphabet = [
            "&", "-", "&-", "a", "A", "/", "é", "界", "🙂", "\u{308}", " ",
        ];
        for a in alphabet {
            for b in alphabet {
                for c in alphabet {
                    let s = format!("{a}{b}{c}");
                    assert_eq!(decode(&encode(&s)).unwrap(), s);
                }
            }
        }
        for bad in ["&abc", "&!-", "&YQ-", "&2AA-"] {
            assert!(decode(bad).is_err());
        }
    }
}
