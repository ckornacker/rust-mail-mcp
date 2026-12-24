use super::parser;
use crate::error::{Error, Result, check, line};
use io_smtp::rfc5321::SmtpMailbox;
use mail_builder::headers::address::Address;
use mail_parser::AddressList;
#[derive(Clone)]
pub(super) struct Person {
    name: Option<String>,
    pub(super) email: String,
}
impl Person {
    fn new(name: Option<&str>, email: &str) -> Result<Self> {
        validate_email(email)?;
        Ok(Self {
            // Encoded words can decode to control characters. Only the address
            // matters for delivery.
            name: name.filter(|s| line(s).is_ok()).map(str::to_owned),
            email: email.to_owned(),
        })
    }
    pub(super) fn header(&self) -> Address<'_> {
        Address::new_address(self.name.as_deref(), self.email.as_str())
    }
    pub(super) fn key(&self) -> String {
        self.email.to_ascii_lowercase()
    }
}
pub fn validate_email(email: &str) -> Result<()> {
    check(
        line(email)?.len() <= 254 && SmtpMailbox::try_from(email).is_ok(),
        "Expected one valid bare email address",
    )
}
pub(super) fn parse_from(input: &str) -> Result<Person> {
    let s = line(input)?.trim();
    if let Some((display, addr)) = s.split_once('<') {
        let addr = addr
            .strip_suffix('>')
            .ok_or(Error::Invalid("Invalid sender"))?;
        let display = display.trim();
        let quoted = display.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
        check(
            quoted.is_some_and(|s| !s.contains('"'))
                || !display.contains(['@', '<', '>', ';', ':', '"']),
            "Use exactly one sender address",
        )?;
        let display = quoted.unwrap_or(display);
        Person::new((!display.is_empty()).then_some(display), addr)
    } else {
        Person::new(None, s)
    }
}
pub(super) fn people(list: Option<AddressList<'_>>) -> Result<Vec<Person>> {
    list.into_iter()
        .flat_map(|l| l.mailboxes())
        .map(|m| {
            Person::new(
                m.name(),
                m.address()
                    .ok_or(Error::Invalid("Missing recipient address"))?,
            )
        })
        .collect()
}
// The MIME parser recovers malformed input. Reject mismatched delimiters
// and multiple addresses that it would silently merge. Quoted punctuation
// belongs to a display name or local part.
fn mailbox_count(s: &str) -> Option<usize> {
    let (mut quote, mut escape, mut angle, mut count) = (false, false, false, 0usize);
    for c in s.chars() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' if quote => escape = true,
            '"' => quote = !quote,
            _ if quote => {}
            '<' if !angle => angle = true,
            '>' if angle => angle = false,
            '<' | '>' => return None,
            '@' => count = count.checked_add(1)?,
            _ => {}
        }
    }
    (!quote && !escape && !angle).then_some(count)
}
pub(super) fn recipients(values: &[String]) -> Result<Vec<Person>> {
    let mut result = vec![];
    for value in values {
        let raw = format!("To: {}\r\n\r\n", line(value)?);
        let m = parser()
            .parse_headers(raw.as_bytes())
            .ok_or(Error::Invalid("Invalid recipient list"))?;
        let addrs = people(m.to())?;
        check(
            !addrs.is_empty()
                && !m.to().is_some_and(|a| a.has_groups())
                && mailbox_count(value) == Some(addrs.len())
                && !value.trim().starts_with(',')
                && !value.trim().ends_with(','),
            "Supply individual recipient addresses",
        )?;
        result.extend(addrs);
        if result.len() > 500 {
            return Err(Error::Limit);
        }
    }
    Ok(result)
}
