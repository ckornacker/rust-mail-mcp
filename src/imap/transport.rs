use crate::net::Stream;
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncReadExt, AsyncWrite, BufReader, ReadBuf, Take};

pub(super) struct Transport(Take<BufReader<Stream>>, LiteralGuard);
impl std::fmt::Debug for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("IMAP transport")
    }
}
impl AsyncRead for Transport {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        std::task::ready!(Pin::new(&mut self.0).poll_read(cx, buf))?;
        let data = buf
            .filled()
            .get(before..)
            .ok_or(io::ErrorKind::InvalidData)?;
        let result = self.1.inspect(data);
        if result.is_err() {
            buf.set_filled(before);
        }
        Poll::Ready(result)
    }
}
impl AsyncWrite for Transport {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(self.0.get_mut()).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.0.get_mut()).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(self.0.get_mut()).poll_shutdown(cx)
    }
}
pub(super) const RESPONSE_BYTES: u64 = 32 * 1024 * 1024;

impl Transport {
    pub(super) fn new(stream: Stream) -> Self {
        Self(
            BufReader::new(stream).take(256 * 1024),
            LiteralGuard::default(),
        )
    }
    pub(super) fn set_limit(&mut self, max: u64) {
        self.0.set_limit(max);
    }
    pub(super) fn into_inner(self) -> Stream {
        self.0.into_inner().into_inner()
    }
    // A nonblocking look at the decrypted stream catches EOF and queued
    // notifications without losing a byte. A quiet hot connection needs
    // no extra round trip. A peer can still disconnect after this check.
    pub(super) async fn quiet(&mut self) -> bool {
        std::future::poll_fn(|cx| {
            let ready = Pin::new(self.0.get_mut()).poll_fill_buf(cx);
            Poll::Ready(ready.is_pending())
        })
        .await
    }
}

// async-imap reserves the literal size as soon as the CRLF arrives. A
// byte-limited stream alone cannot bound that reservation. Ask its parser
// whether a candidate actually needs literal bytes (a greeting can end in
// braces too). Keep only the framing, never copy or inspect opaque payloads.
// Earlier literals become empty strings for parsing the next marker.
#[derive(Default)]
struct LiteralGuard {
    framing: Vec<u8>,
    remaining: usize,
    payload: usize,
    literals: usize,
    long_search: bool,
    depth: usize,
    quoted: bool,
    escaped: bool,
    groups: usize,
}

impl LiteralGuard {
    fn inspect(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let invalid = io::ErrorKind::InvalidData;
        while !bytes.is_empty() {
            if self.remaining != 0 {
                let skip = self.remaining.min(bytes.len());
                self.remaining = self.remaining.saturating_sub(skip);
                bytes = bytes.get(skip..).ok_or(invalid)?;
                continue;
            }
            let n = bytes
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |i| i.saturating_add(1));
            let (line, rest) = bytes.split_at_checked(n).ok_or(invalid)?;
            bytes = rest;

            // Large SEARCH responses can contain a million numeric UIDs,
            // but no literals. Bound storage for all other control data.
            if !self.long_search && self.framing.len().saturating_add(line.len()) > 256 * 1024 {
                let missing = 9usize.saturating_sub(self.framing.len());
                self.framing
                    .extend_from_slice(line.get(..missing).ok_or(invalid)?);
                let prefix = self.framing.get(..9).ok_or(invalid)?;
                if !(prefix.eq_ignore_ascii_case(b"* SEARCH ")
                    || prefix
                        .get(..7)
                        .is_some_and(|s| s.eq_ignore_ascii_case(b"* SORT ")))
                    || self.framing.contains(&b'{')
                {
                    return Err(invalid.into());
                }
                self.long_search = true;
                self.framing.clear();
            }
            if self.long_search {
                if line.contains(&b'{') {
                    return Err(invalid.into());
                }
                self.long_search = !line.ends_with(b"\n");
                continue;
            }
            // imap-proto parses BODYSTRUCTURE recursively. Bound list depth and
            // breadth before even an incomplete response reaches the parser.
            // Literal payloads are skipped above. Quoted parameters can contain
            // arbitrary parentheses and escaped quotes.
            for b in line {
                match b {
                    _ if self.escaped => self.escaped = false,
                    b'\\' if self.quoted => self.escaped = true,
                    b'"' => self.quoted = !self.quoted,
                    b'(' if !self.quoted => {
                        self.depth = self.depth.saturating_add(1);
                        self.groups = self.groups.saturating_add(1);
                        if self.depth > 24 || self.groups > 4096 {
                            return Err(invalid.into());
                        }
                    }
                    b')' if !self.quoted => self.depth = self.depth.saturating_sub(1),
                    _ => {}
                }
            }
            self.framing.extend_from_slice(line);
            if line.ends_with(b"\n") && !self.starts_literal()? {
                self.framing.clear();
                self.depth = 0;
                self.groups = 0;
                self.quoted = false;
                self.escaped = false;
                self.literals = 0;
                self.payload = 0;
            }
        }
        Ok(())
    }

    fn starts_literal(&mut self) -> io::Result<bool> {
        let invalid = io::ErrorKind::InvalidData;
        let Some(prefix) = self.framing.strip_suffix(b"}\r\n") else {
            return Ok(false);
        };
        let Some(start) = prefix.iter().rposition(|&b| b == b'{') else {
            return Ok(false);
        };
        let digits = prefix.get(start.saturating_add(1)..).ok_or(invalid)?;
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
            return Ok(false);
        }
        let length = std::str::from_utf8(digits)
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or(invalid)?;
        if self.literals >= 32 {
            return Err(invalid.into());
        }
        match imap_proto::Response::parse(&self.framing) {
            Ok(([], _)) => return Ok(false),
            Err(nom::Err::Incomplete(nom::Needed::Size(n))) if n.get() == length => {}
            Err(nom::Err::Incomplete(_)) if length == 0 => {}
            _ => return Err(invalid.into()),
        }
        let extra_digits = digits.len().saturating_sub(1);
        self.payload = self.payload.saturating_add(length);
        let total = self.payload.saturating_add(self.framing.len());
        if u64::try_from(total).map_err(|_| invalid)? > RESPONSE_BYTES {
            return Err(invalid.into());
        }
        // Account for digits dropped when normalizing this marker.
        self.payload = self.payload.saturating_add(extra_digits);
        self.literals = self.literals.saturating_add(1);
        self.remaining = length;
        self.framing.truncate(start);
        self.framing.extend_from_slice(b"{0}\r\n");
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn every_split(wire: &[u8], valid: bool) {
        for split in 0..=wire.len() {
            let mut guard = LiteralGuard::default();
            let (a, b) = wire.split_at(split);
            assert_eq!(
                guard.inspect(a).and_then(|_| guard.inspect(b)).is_ok(),
                valid,
                "at {split}"
            );
        }
        let mut guard = LiteralGuard::default();
        assert_eq!(
            wire.chunks(1).try_for_each(|b| guard.inspect(b)).is_ok(),
            valid
        );
    }
    #[test]
    fn oversized_literal_is_rejected_before_parser_reservation() {
        every_split(b"* 4 FETCH (BODY[] {400000000}\r\n", false);
        every_split(
            b"* OK deceptive {12345}\r\n* 4 FETCH (BODY[] {400000000}\r\n",
            false,
        );
        every_split(
            b"* 4 FETCH (BODY[] {1}\r\nx BODY[TEXT] {400000000}\r\n",
            false,
        );
        every_split(b"* 4 FETCH (BODY[] {9999999999999999999999999}\r\n", false);
        every_split(b"* 4 FETCH (BODY[] {33554000}\r\n", true);
    }
    #[test]
    fn opaque_message_literals_do_not_change_framing() {
        let body = "From: test\r\n\r\n* 4 FETCH (BODY[] {400000000}\r\n";
        let wire = format!(
            "* 1 FETCH (BODY[HEADER] {{{0}}}\r\n{body} BODY[TEXT] {{{0}}}\r\n{body})\r\nA1 OK done\r\n",
            body.len()
        );
        every_split(wire.as_bytes(), true);
        every_split(
            format!("{wire}* 1 FETCH (BODY[] {{400000000}}\r\n").as_bytes(),
            false,
        );
        every_split(b"* 2 FETCH (BODY[] {0}\r\n)\r\n", true);
        every_split(b"* LIST () \"/\" {4}\r\ntest\r\n", true);
    }
    #[test]
    fn structure_depth_excludes_quotes_and_literal_payloads() {
        let nesting = "(".repeat(32);
        every_split(
            format!("* 1 FETCH (BODYSTRUCTURE {nesting}").as_bytes(),
            false,
        );
        let quoted = format!(
            "* 1 FETCH (BODYSTRUCTURE (\"text\" \"plain\" (\"name\" \"a\\\"{nesting}\")))\r\n"
        );
        every_split(quoted.as_bytes(), true);
        let prefix = format!("* 1 FETCH (BODY[HEADER] {{32}}\r\n{nesting} BODYSTRUCTURE ");
        every_split(format!("{prefix}{nesting}").as_bytes(), false);
        every_split(
            format!("{prefix}(\"text\" \"plain\" NIL NIL NIL \"7BIT\" 0 0))\r\n").as_bytes(),
            true,
        );
    }
    #[test]
    fn long_search_and_sort_allow_uid_lists_but_not_oversized_literals() {
        for kind in ["SEARCH", "SORT"] {
            let mut guard = LiteralGuard::default();
            let data = format!("* {kind} {}\r\n", "42 ".repeat(120_000));
            for part in data.as_bytes().chunks(4096) {
                guard.inspect(part).unwrap();
            }
            assert!(guard.inspect(b"* 4 FETCH (BODY[] {400000000}\r\n").is_err());
        }
    }
}
