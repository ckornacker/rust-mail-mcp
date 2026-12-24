mod address;
pub mod compose;
mod filters;
mod html;
mod options;
pub mod parts;
pub use filters::*;
pub use options::*;

use crate::error::Result;
use chrono::{DateTime, Utc};
use mail_parser::{AddressList, Message, MessageParser, MessagePart, PartKind, TextList};
use serde::Serialize;
use std::collections::BTreeMap;

pub fn parser() -> MessageParser {
    MessageParser::new()
        .max_depth(20)
        .max_parts(512)
        .max_headers(512)
        .max_header_size(256 * 1024)
        .max_header_values(1024)
}
pub fn bare(s: &str) -> &str {
    s.trim().trim_matches(['<', '>']).trim()
}
/// Flags without the leading backslash reserved for system flags.
pub fn custom_keywords(flags: &[String]) -> Vec<String> {
    flags
        .iter()
        .filter(|s| !s.starts_with('\\'))
        .cloned()
        .collect()
}
pub fn filename(s: &str) -> &str {
    s.rsplit(['/', '\\']).next().unwrap_or("").trim()
}

pub fn addresses(values: Option<AddressList<'_>>) -> Vec<String> {
    values
        .into_iter()
        .flat_map(|list| list.mailboxes())
        .filter_map(|m| {
            let address = m.address()?;
            Some(match m.name() {
                Some(name) if !name.is_empty() => format!("{name} <{address}>"),
                _ => address.to_owned(),
            })
        })
        .collect()
}
pub fn ids(values: Option<TextList<'_>>) -> Vec<String> {
    values
        .into_iter()
        .flat_map(|l| l.iter())
        .map(|id| format!("<{}>", bare(id)))
        .collect()
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub uid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uid_validity: Option<u32>,
    /// Arrival time, or the sender's date if the server reports none.
    pub date: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent_date: Option<DateTime<Utc>>,
    #[serde(skip)]
    pub internal_day: Option<chrono::NaiveDate>,
    pub from: String,
    pub to: Vec<String>,
    pub subject: String,
    pub message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    pub flags: Vec<String>,
    pub custom_keywords: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}
impl Summary {
    // IMAP SINCE and BEFORE compare calendar days without timezone conversion.
    pub fn local_date(&self) -> chrono::NaiveDate {
        self.internal_day.unwrap_or_else(|| self.date.date_naive())
    }

    /// Estimate retained heap bytes for the bounded search window, including
    /// duplicated keywords and per-element storage for lists of small values.
    pub fn retained_bytes(&self) -> usize {
        let scalar = [&self.from, &self.subject, &self.message_id]
            .into_iter()
            .chain(&self.in_reply_to)
            .chain(&self.folder)
            .fold(0usize, |n, s| n.saturating_add(s.capacity()));
        [&self.to, &self.flags, &self.custom_keywords]
            .into_iter()
            .fold(scalar, |n, list| {
                let storage = list.capacity().saturating_mul(size_of::<String>());
                list.iter().fold(n.saturating_add(storage), |n, s| {
                    n.saturating_add(s.capacity())
                })
            })
    }

    pub fn new(
        msg: &Message<'_>,
        uid: u32,
        flags: Vec<String>,
        date: Option<DateTime<Utc>>,
    ) -> Self {
        let sent_date = msg
            .date()
            .and_then(|d| DateTime::from_timestamp(d.to_timestamp(), 0));
        Self {
            uid,
            size: None,
            uid_validity: None,
            internal_day: None,
            date: date.or(sent_date).unwrap_or_default(),
            sent_date,
            from: addresses(msg.from()).join(", "),
            to: addresses(msg.to()),
            subject: msg.subject().unwrap_or_default().into(),
            message_id: msg
                .message_id()
                .map(|id| format!("<{}>", bare(id)))
                .unwrap_or_default(),
            in_reply_to: ids(msg.in_reply_to()).into_iter().next(),
            custom_keywords: custom_keywords(&flags),
            flags,
            folder: None,
        }
    }
}
pub fn bodies(msg: &Message<'_>) -> (String, String) {
    let text = msg
        .text_body()
        .filter(|p| matches!(p.kind(), PartKind::Text))
        .filter_map(|p| p.text())
        .collect::<Vec<_>>()
        .join("\n");
    let html = msg
        .html_body()
        .filter(|p| matches!(p.kind(), PartKind::Html))
        .filter_map(|p| p.text())
        .collect::<Vec<_>>()
        .join("\n");
    (text, html)
}
fn capped(s: &str, n: usize) -> (&str, bool) {
    if let Some((pos, _)) = s.char_indices().nth(n)
        && let Some(v) = s.get(..pos)
    {
        (v, true)
    } else {
        (s, false)
    }
}
pub fn content_type(p: &MessagePart<'_>) -> String {
    p.content_type()
        .and_then(|t| Some(format!("{}/{}", t.ctype(), t.subtype()?)))
        .unwrap_or_else(|| "application/octet-stream".into())
}
// RFC 8621 can classify a CID image as body media only. Include it once
// in the attachment API so it can also be downloaded and forwarded.
pub(crate) fn attachments<'a>(msg: &'a Message<'_>) -> impl Iterator<Item = MessagePart<'a>> {
    msg.root().parts().filter(|p| {
        p.is_attachment()
            || (!p.is_multipart()
                && p.is_inline()
                && (p.content_id().is_some()
                    || p.attachment_name().is_some()
                    || matches!(p.kind(), PartKind::InlineBinary)))
    })
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AttachmentPreview {
    filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<usize>,
    encoded_size: u32,
    content_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_content: Option<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    text_content_truncated: bool,
}
#[derive(Serialize)]
#[serde(untagged)]
enum HeaderValue {
    Single(String),
    Repeated(Vec<String>),
}

fn headers(msg: &Message<'_>) -> BTreeMap<String, HeaderValue> {
    let mut headers = BTreeMap::<String, Vec<String>>::new();
    for h in msg.headers().iter() {
        let value = String::from_utf8_lossy(h.raw_value())
            .lines()
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(" ");
        headers
            .entry(h.raw_name().to_ascii_lowercase())
            .or_default()
            .push(value);
    }
    headers
        .into_iter()
        .map(|(key, mut values)| {
            let field = if values.len() == 1
                && let Some(s) = values.pop()
            {
                HeaderValue::Single(s)
            } else {
                HeaderValue::Repeated(values)
            };
            (key, field)
        })
        .collect()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Email {
    #[serde(flatten)]
    summary: Summary,
    cc: Vec<String>,
    reply_to: Vec<String>,
    references: Vec<String>,
    attachments: Vec<AttachmentPreview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    headers: Option<BTreeMap<String, HeaderValue>>,
    #[serde(flatten)]
    pub body: Body,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Body {
    body_format: Format,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub markdown_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub html_content: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    content_truncated: BTreeMap<&'static str, bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_warning: Option<&'static str>,
}

impl Body {
    pub fn retained_bytes(&self) -> usize {
        [
            &self.markdown_content,
            &self.text_content,
            &self.html_content,
        ]
        .into_iter()
        .flatten()
        .map(String::capacity)
        .fold(0, usize::saturating_add)
    }
}

fn render_text(
    text: &str,
    html: &str,
    format: Format,
    limit: usize,
    report_truncation: bool,
) -> Result<Body> {
    let mut result = Body {
        body_format: format,
        ..Default::default()
    };
    let mut field = |key, s: &str| {
        if s.is_empty() {
            return None;
        }
        let (part, truncated) = capped(s, limit);
        if truncated && report_truncation {
            result.content_truncated.insert(key, true);
        }
        Some(part.to_owned())
    };
    match format {
        Format::Html => {
            result.html_content = field("html", html);
            result.text_content = field("text", text);
        }
        Format::Text => {
            let plain = if text.trim().is_empty() {
                html::markdown(html)?
            } else {
                html::clean(text)
            };
            result.text_content = field("text", &plain);
        }
        Format::Markdown | Format::Auto => {
            let clean = html::clean(text);
            let markdown = if !html.is_empty() && clean.chars().take(200).count() < 200 {
                html::markdown(html)?
            } else {
                clean
            };
            result.markdown_content = field("markdown", &markdown);
            result.text_content = field("text", text);
        }
    }
    // Say so when a message has HTML but nothing readable came out of it.
    let readable = [&result.markdown_content, &result.text_content]
        .into_iter()
        .flatten()
        .any(|s| !s.trim().is_empty());
    if limit > 0 && format != Format::Html && !readable && !html.is_empty() {
        result.body_warning = Some("No visible text found in the HTML. Use bodyFormat=html");
    }
    Ok(result)
}
pub struct Download {
    pub name: String,
    pub mime: String,
    pub size: usize,
    pub content: String,
}
