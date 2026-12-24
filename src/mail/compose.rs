use super::{Attachment, Compose, Disposition};
use super::{bare, bodies, content_type, filename, ids, parser};
use crate::{
    account::Account,
    error::{Error, Result, check, line},
};
use base64::{Engine, engine::general_purpose::STANDARD};

use mail_builder::{
    MessageBuilder,
    headers::{address::Address, content_type::ContentType, message_id::MessageId},
    mime::MimePart,
};
use mail_parser::Message;
use serde::Serialize;
use std::collections::HashSet;

pub struct Outgoing {
    pub raw: Vec<u8>,
    pub id: String,
    pub sender: String,
    pub recipients: Vec<String>,
    pub diagnostics: Vec<AttachmentInfo>,
}

pub use super::address::validate_email;
use super::address::{Person, parse_from, people, recipients};
fn header(list: &[Person]) -> Address<'_> {
    Address::new_list(list.iter().map(Person::header).collect())
}
fn reply(
    msg: &Message<'_>,
    own: &HashSet<String>,
    all: bool,
) -> Result<(Vec<Person>, Vec<Person>)> {
    let primary = people(msg.reply_to().or_else(|| msg.from()))?;
    if !all {
        return Ok((primary, vec![]));
    }
    let mut seen = own.clone();
    let mut to = primary.clone();
    to.extend(people(msg.to())?);
    to.retain(|p| seen.insert(p.key()));
    let mut cc = people(msg.cc())?;
    cc.retain(|p| seen.insert(p.key()));
    if to.is_empty() {
        std::mem::swap(&mut to, &mut cc);
    }
    if to.is_empty() {
        to = primary;
    }
    Ok((to, cc))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentInfo {
    index: usize,
    filename: String,
    content_type: String,
    size: usize,
    source: &'static str,
    content_disposition: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cid: Option<String>,
}

struct Part {
    name: String,
    mime: String,
    inline: bool,
    cid: Option<String>,
    bytes: Vec<u8>,
}
impl Part {
    fn decode(a: Attachment) -> Result<Self> {
        let name = filename(line(&a.filename)?).to_owned();
        let mime = a.content_type.unwrap_or_else(|| {
            mime_guess::from_path(&name)
                .first_or_octet_stream()
                .to_string()
        });
        let inline = matches!(a.content_disposition, Some(Disposition::Inline));
        check(
            !inline || a.cid.is_some(),
            "Inline attachments require a cid",
        )?;
        let data = a.content.replace(char::is_whitespace, "");
        check(
            !data.is_empty(),
            "Supply nonempty base64 attachment content",
        )?;
        let bytes = STANDARD
            .decode(data)
            .map_err(|_| Error::Invalid("Invalid base64 attachment content"))?;
        Ok(Self {
            name,
            mime,
            inline,
            cid: a
                .cid
                .map(|s| line(&s).map(|id| id.trim().to_owned()))
                .transpose()?,
            bytes,
        })
    }
    fn diagnostic(&self, index: usize) -> AttachmentInfo {
        AttachmentInfo {
            index,
            filename: self.name.clone(),
            content_type: self.mime.clone(),
            size: self.bytes.len(),
            source: "content",
            content_disposition: if self.inline { "inline" } else { "attachment" },
            cid: self.cid.clone(),
        }
    }
    fn build(self) -> Result<MimePart<'static>> {
        let name = line(&self.name)?;
        check(
            name.len() <= 512 && !name.contains(['"', '\\']),
            "Invalid attachment filename",
        )?;
        check(
            self.mime.split_once('/').is_some_and(|(a, b)| {
                [a, b].iter().all(|v| {
                    !v.is_empty()
                        && v.len() <= 127
                        && v.bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"!#$&^_.+-".contains(&c))
                })
            }),
            "Invalid attachment MIME type",
        )?;
        let mut part = MimePart::new(self.mime, self.bytes);
        if self.inline {
            part = part.header(
                "Content-Disposition",
                ContentType::new("inline").attribute("filename", self.name),
            );
        } else {
            part = part.attachment(self.name);
        }
        if let Some(id) = self.cid {
            part = part.cid(valid_id(&id)?.to_owned());
        }
        Ok(part)
    }
}
fn valid_id(id: &str) -> Result<&str> {
    let id = line(bare(id))?;
    check(
        id.len() <= 900 && !id.contains(['<', '>', ' ', '"']),
        "Invalid message or content ID",
    )?;
    Ok(id)
}
/// An identifier from received mail, which can be malformed.
fn usable_id(id: &str) -> Option<String> {
    valid_id(id).ok().map(str::to_owned)
}
fn forwarded_name(name: Option<&str>) -> String {
    let name =
        filename(name.unwrap_or_default()).replace(|c: char| c == '"' || c.is_control(), "_");
    if name.is_empty() {
        "attachment".to_owned()
    } else {
        name
    }
}
fn lines(s: &str) -> String {
    s.replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n")
}
fn prefix(subject: &str, tag: &str) -> String {
    // Encoded words can decode to control characters.
    let subject = subject.replace(char::is_control, " ");
    if subject
        .to_ascii_lowercase()
        .starts_with(&tag.to_ascii_lowercase())
    {
        subject
    } else {
        format!("{tag} {subject}")
    }
}
fn forward(msg: &Message<'_>, c: &mut Compose, parts: &mut Vec<Part>) {
    let (text, html) = bodies(msg);
    let subject = msg.subject().unwrap_or_default();
    let intro = format!(
        "{}\n\n---------- Forwarded message ----------\nFrom: {}\nDate: {}\nSubject: {subject}\nTo: {}\n\n",
        c.text.as_deref().unwrap_or_default(),
        super::addresses(msg.from()).join(", "),
        msg.date().map(|d| d.to_rfc3339()).unwrap_or_default(),
        super::addresses(msg.to()).join(", ")
    );
    c.text = Some(format!("{intro}{text}"));
    if !html.is_empty() {
        let escaped = intro
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        c.html = Some(format!("<pre>{escaped}</pre>{html}"));
    }
    c.subject = Some(prefix(subject, "Fwd:"));
    if c.include_attachments.unwrap_or(true) {
        for p in super::attachments(msg) {
            parts.push(Part {
                name: forwarded_name(p.attachment_name()),
                mime: content_type(&p),
                inline: p.content_disposition().is_some_and(|d| d.is_inline()) || p.is_inline(),
                cid: p.content_id().and_then(usable_id),
                bytes: p.decoded().into_owned(),
            });
        }
    }
}

pub enum Purpose {
    New,
    Draft,
    Reply(Vec<u8>),
    Forward(Vec<u8>),
}
pub fn compose(account: &Account, purpose: Purpose, mut c: Compose) -> Result<Outgoing> {
    let own: HashSet<_> = [&account.email, &account.user]
        .into_iter()
        .chain(&account.allowed_from)
        .filter_map(|s| parse_from(s).ok())
        .map(|p| p.key())
        .collect();
    let sender = parse_from(
        c.from
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&account.email),
    )?;
    check(
        own.contains(&sender.key()),
        "Sender not allowed. Check the email and configured aliases",
    )?;
    let mut to = recipients(&c.to)?;
    let mut cc = recipients(&c.cc)?;
    let mut bcc = recipients(&c.bcc)?;
    bcc.extend(recipients(&account.default_bcc)?);
    let mut seen = HashSet::new();
    bcc.retain(|p| seen.insert(p.key()));
    let reply_to = c.reply_to.as_deref().map(parse_from).transpose()?;
    let mut parts = std::mem::take(&mut c.attachments)
        .into_iter()
        .map(Part::decode)
        .collect::<Result<Vec<_>>>()?;
    if let Purpose::Reply(raw) | Purpose::Forward(raw) = &purpose {
        let msg = parser().parse(raw).ok_or(Error::Mime)?;
        if matches!(purpose, Purpose::Reply(_)) {
            (to, cc) = reply(&msg, &own, c.reply_all)?;
            c.subject = Some(prefix(msg.subject().unwrap_or_default(), "Re:"));
            c.in_reply_to = msg.message_id().and_then(usable_id);
            c.references = ids(msg.references().or_else(|| msg.in_reply_to()))
                .iter()
                .filter_map(|id| usable_id(id))
                .collect();
        } else {
            forward(&msg, &mut c, &mut parts);
        }
        if let Some(id) = msg.message_id().and_then(usable_id)
            && !c.references.contains(&id)
        {
            c.references.push(id);
        }
    }
    check(
        !to.is_empty() || matches!(purpose, Purpose::Draft),
        "Specify at least one To recipient",
    )?;
    let domain = sender
        .email
        .rsplit_once('@')
        .map(|(_, d)| d)
        .ok_or(Error::Invalid("Invalid sender"))?;
    let id = format!("{}@{domain}", crate::random::id()?);
    let subject = c.subject.unwrap_or_default();
    check(
        subject.len() <= 4096 && !subject.chars().any(char::is_control),
        "Invalid subject",
    )?;
    let mut b = MessageBuilder::new()
        .from(sender.header())
        .subject(subject)
        .message_id(id.as_str());
    if !to.is_empty() {
        b = b.to(header(&to));
    }
    if !cc.is_empty() {
        b = b.cc(header(&cc));
    }
    if !bcc.is_empty() {
        b = b.bcc(header(&bcc));
    }
    if let Some(p) = &reply_to {
        b = b.reply_to(p.header());
    }
    if let Some(parent) = &c.in_reply_to {
        b = b.in_reply_to(valid_id(parent)?);
    }
    let refs = c
        .references
        .iter()
        .flat_map(|r| r.split_whitespace())
        .map(valid_id)
        .collect::<Result<Vec<_>>>()?;
    if !refs.is_empty() {
        b = b.references(MessageId::new_list(refs.into_iter()));
    }
    if c.text.is_some() || c.html.is_none() {
        b = b.text_body(lines(c.text.as_deref().unwrap_or("")));
    }
    if let Some(html) = &c.html {
        b = b.html_body(lines(html));
    }
    let mut diagnostics = Vec::new();
    for (index, p) in parts.into_iter().enumerate() {
        diagnostics.push(p.diagnostic(index));
        b.attachments.get_or_insert_with(Vec::new).push(p.build()?);
    }
    let raw = b.write_to_vec().map_err(|_| Error::Mime)?;
    if raw.len() > 32 * 1024 * 1024 {
        return Err(Error::Limit);
    }
    let mut seen = HashSet::new();
    let recipients = to
        .into_iter()
        .chain(cc)
        .chain(bcc)
        .filter(|p| seen.insert(p.key()))
        .map(|p| p.email)
        .collect();
    Ok(Outgoing {
        raw,
        sender: sender.email,
        recipients,
        id: format!("<{id}>"),
        diagnostics,
    })
}
