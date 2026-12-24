//! Decode isolated MIME sections with the same codecs as full messages.
use super::{
    AttachmentPreview, Body, Download, Email, Render, Summary, addresses, bare, capped, filename,
    headers, html, ids, parser, render_text,
};
use crate::error::{Error, Result};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use mail_parser::{Encoding, decoders::charsets};
use serde::Serialize;
use unicode_normalization::UnicodeNormalization;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub part: String,
    pub content_type: String,
    pub encoded_size: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_id: Option<String>,
    pub inline: bool,
    #[serde(skip)]
    pub attachment: bool,
    #[serde(skip)]
    pub charset: String,
    #[serde(skip)]
    pub encoding: Option<Encoding>,
}

impl Part {
    pub fn matches(&self, name: &str) -> bool {
        self.attachment
            && (self
                .filename
                .as_deref()
                .is_some_and(|s| s.nfc().eq(name.nfc()))
                || self
                    .content_id
                    .as_deref()
                    .is_some_and(|s| bare(s) == bare(name)))
    }
    pub fn text_attachment(&self) -> bool {
        let ext = self
            .filename
            .as_deref()
            .and_then(|s| s.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase());
        self.attachment
            && self.encoded_size <= 256 * 1024
            && (self.content_type.starts_with("text/")
                || matches!(
                    self.content_type.as_str(),
                    "application/json"
                        | "application/xml"
                        | "application/xhtml+xml"
                        | "application/yaml"
                        | "application/x-yaml"
                )
                || matches!(
                    ext.as_deref(),
                    Some(
                        "txt" | "md" | "markdown" | "csv" | "log" | "json" | "xml" | "yml" | "yaml"
                    )
                ))
    }
    fn text(&self, bytes: &[u8]) -> Result<String> {
        let decoded = self.encoding.ok_or(Error::Mime)?.decode(bytes);
        Ok(charsets::decode(self.charset.as_bytes(), &decoded).into_owned())
    }
    pub fn preview(&self, bytes: &[u8], limit: usize) -> Result<String> {
        let source = self.text(bytes)?;
        let clean = if self.content_type == "text/html" {
            html::excerpt(&source)?
        } else {
            html::clean(&source)
        };
        // Tracking links can fill an excerpt. Keep them only if nothing else is left.
        let words = || clean.split_whitespace();
        let mut text = words().filter(|w| !w.contains("://")).collect::<Vec<_>>();
        if text.is_empty() {
            text = words().collect();
        }
        Ok(text.join(" ").chars().take(limit).collect())
    }
    pub fn download(self, bytes: Vec<u8>) -> Result<Download> {
        let (data, malformed) = self.encoding.ok_or(Error::Mime)?.decode_checked(&bytes);
        if malformed {
            return Err(Error::Mime);
        }
        Ok(Download {
            name: filename(self.filename.as_deref().unwrap_or("attachment")).to_owned(),
            mime: self.content_type,
            size: data.len(),
            content: STANDARD.encode(&data),
        })
    }
}

#[derive(Default)]
pub struct Sections {
    pub parts: Vec<Part>,
    pub data: std::collections::BTreeMap<String, Vec<u8>>,
    pub headers: Vec<u8>,
    pub flags: Vec<String>,
    pub received: Option<DateTime<Utc>>,
    pub truncated: bool,
}

impl Sections {
    pub fn encoded_size(&self, section: &str) -> Result<usize> {
        let part = self
            .parts
            .iter()
            .find(|p| p.part == section)
            .ok_or(Error::Imap)?;
        usize::try_from(part.encoded_size).map_err(|_| Error::Limit)
    }

    /// The best single source of readable text, normally the plain text part.
    pub fn preview_part(&self) -> Option<&Part> {
        let find = |plain: bool| {
            self.parts.iter().find(|p| {
                !p.attachment && p.encoded_size > 0 && (p.content_type == "text/plain") == plain
            })
        };
        match (find(true), find(false)) {
            // Some senders pair a long HTML part with a blank or token plain one.
            (Some(plain), Some(html)) if plain.encoded_size < 100 && html.encoded_size > 1000 => {
                Some(html)
            }
            (plain, html) => plain.or(html),
        }
    }
    fn bodies(&self) -> Result<(String, String)> {
        let mut text = String::new();
        let mut html = String::new();
        for part in self.parts.iter().filter(|p| !p.attachment) {
            if let Some(data) = self.data.get(&part.part) {
                let out = if part.content_type == "text/plain" {
                    &mut text
                } else {
                    &mut html
                };
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&part.text(data)?);
            }
        }
        Ok((text, html))
    }
    pub fn contains(&self, needle: &str) -> Result<bool> {
        let (text, html) = self.bodies()?;
        let needle = needle.to_lowercase();
        Ok(text.to_lowercase().contains(&needle)
            || (!html.is_empty() && html::markdown(&html)?.to_lowercase().contains(&needle)))
    }
    pub fn render(&self, opts: &Render, report_truncation: bool) -> Result<Body> {
        let (text, html) = self.bodies()?;
        let mut body = render_text(
            &text,
            &html,
            opts.body_format,
            opts.body_limit(),
            report_truncation,
        )?;
        if self.truncated {
            body.content_truncated.insert("transfer", true);
            if body.body_warning.is_some() {
                body.body_warning =
                    Some("Only the start of the HTML was read. Raise the length limit");
            }
        }
        Ok(body)
    }
    pub fn email(&self, uid: u32, validity: Option<u32>, opts: &Render) -> Result<Email> {
        let msg = parser().parse_headers(&self.headers).ok_or(Error::Mime)?;
        let mut summary = Summary::new(&msg, uid, self.flags.clone(), self.received);
        summary.uid_validity = validity;
        let mut attachments = Vec::new();
        for part in self.parts.iter().filter(|p| p.attachment) {
            let mut item = AttachmentPreview {
                filename: part.filename.clone().unwrap_or_else(|| "unknown".into()),
                size: (part.encoding == Some(Encoding::None))
                    .then(|| usize::try_from(part.encoded_size).ok())
                    .flatten(),
                encoded_size: part.encoded_size,
                content_type: part.content_type.clone(),
                content_id: part.content_id.clone(),
                text_content: None,
                text_content_truncated: false,
            };
            if let Some(limit) = opts.attachment_text
                && let Some(data) = self.data.get(&part.part)
            {
                let value = part.text(data)?;
                let (preview, truncated) = capped(&value, limit);
                item.text_content = Some(preview.to_owned());
                item.text_content_truncated = truncated;
                item.size = Some(part.encoding.ok_or(Error::Mime)?.decoded_len(data));
            }
            attachments.push(item);
        }
        Ok(Email {
            summary,
            cc: addresses(msg.cc()),
            reply_to: addresses(msg.reply_to()),
            references: ids(msg.references()),
            attachments,
            headers: opts.include_headers.then(|| headers(&msg)),
            body: self.render(opts, true)?,
        })
    }
}
