//! Fetch MIME inventories and selected parts. Paths are generated solely by
//! walking the server's parsed tree. No caller-supplied section syntax.
use super::{Imap, fetched_uid, flag_names, internal_date, uid_set};
use crate::{
    domain::MessageRef,
    error::{Error, Result},
    mail::{
        self, Render,
        parts::{Part, Sections},
    },
};
use imap_proto::{
    AttributeValue as Attr, BodyParams, BodyStructure, ContentEncoding, MessageSection, Response,
    SectionPath,
};
use mail_parser::Encoding;
use std::collections::{BTreeMap, HashMap};

const MAX_BYTES: usize = 32 * 1024 * 1024;
const MAX_PARTS: usize = 512;
const PREVIEW_BYTES: usize = 8192;
// Newsletters can begin with many kilobytes of CSS. The largest search returns
// 1,000 messages, which at this size still fit in MAX_BYTES.
const HTML_BYTES: usize = 32 * 1024;

fn parameter<'a>(params: &'a BodyParams<'_>, name: &str) -> Option<&'a str> {
    params
        .as_ref()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_ref())
}

// MIME filenames may have RFC 2231 continuations or encoded words. Let
// mail-parser handle them, quoting values only in this local header.
fn filename(params: &BodyParams<'_>, key: &str) -> Result<Option<String>> {
    let Some(params) = params else {
        return Ok(None);
    };
    let mut field = String::from("Content-Disposition: attachment");
    for (name, value) in params {
        let (base, suffix) = name.split_at_checked(key.len()).unwrap_or_default();
        if !base.eq_ignore_ascii_case(key)
            || !suffix.bytes().all(|c| c == b'*' || c.is_ascii_digit())
        {
            continue;
        }
        if suffix.len() > 12
            || value.contains(['\r', '\n', '\0'])
            || value.len() > 4096
            || field.len() > 8192
        {
            return Err(Error::Mime);
        }
        field.push_str(&format!(
            "; filename{suffix}=\"{}\"",
            value.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    if !field.contains(';') {
        return Ok(None);
    }
    field.push_str("\r\n\r\n");
    let parsed = mail::parser()
        .parse_headers(field.as_bytes())
        .ok_or(Error::Mime)?;
    let name = parsed.attachment_name().filter(|s| !s.is_empty());
    if name.is_some_and(|s| s.len() > 4096 || s.chars().any(char::is_control)) {
        return Err(Error::Mime);
    }
    Ok(name.map(str::to_owned))
}

fn path(numbers: &[u32]) -> String {
    numbers
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(".")
}
fn collect(
    tree: &BodyStructure<'_>,
    prefix: &mut Vec<u32>,
    out: &mut Vec<Part>,
    inherited: bool,
) -> Result<()> {
    if prefix.len() > 20 || out.len() >= MAX_PARTS {
        return Err(Error::Limit);
    }
    let (common, other) = match tree {
        BodyStructure::Multipart { common, bodies, .. } => {
            let attached = inherited
                || common
                    .disposition
                    .as_ref()
                    .is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"));
            for (i, child) in bodies.iter().enumerate() {
                prefix.push(u32::try_from(i.saturating_add(1)).map_err(|_| Error::Limit)?);
                collect(child, prefix, out, attached)?;
                prefix.pop();
            }
            return Ok(());
        }
        BodyStructure::Basic { common, other, .. }
        | BodyStructure::Text { common, other, .. }
        | BodyStructure::Message { common, other, .. } => (common, other),
    };
    let disp = common.disposition.as_ref();
    let mut name = None;
    if let Some(d) = disp {
        name = filename(&d.params, "filename")?;
    }
    if name.is_none() {
        name = filename(&common.ty.params, "name")?;
    }
    let charset = parameter(&common.ty.params, "charset").unwrap_or("utf-8");
    if charset.len() > 128
        || other
            .id
            .as_deref()
            .is_some_and(|s| s.len() > 4096 || s.chars().any(char::is_control))
    {
        return Err(Error::Mime);
    }
    let mime = format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase();
    if mime.len() > 255 || mime.chars().any(char::is_control) {
        return Err(Error::Mime);
    }
    let inline = disp.is_some_and(|d| d.ty.eq_ignore_ascii_case("inline"));
    let attachment = inherited
        || !matches!(mime.as_str(), "text/plain" | "text/html")
        || name.is_some()
        || disp.is_some_and(|d| !d.ty.eq_ignore_ascii_case("inline"));
    let encoding = match &other.transfer_encoding {
        ContentEncoding::Base64 => Some(Encoding::Base64),
        ContentEncoding::QuotedPrintable => Some(Encoding::QuotedPrintable),
        ContentEncoding::Other(_) => None,
        _ => Some(Encoding::None),
    };
    out.push(Part {
        part: if prefix.is_empty() {
            "1".into()
        } else {
            path(prefix)
        },
        content_type: mime,
        attachment,
        inline,
        encoding,
        charset: charset.into(),
        content_id: other
            .id
            .as_deref()
            .map(|id| format!("<{}>", mail::bare(id))),
        filename: name,
        encoded_size: other.octets,
    });
    Ok(())
}

pub(super) enum FetchKind<'a> {
    Preview,
    Body(&'a Render),
    Match,
    Attachment(&'a str),
}
impl FetchKind<'_> {
    fn plan(&self, item: &mut Sections) -> Result<BTreeMap<String, usize>> {
        let mut plan = BTreeMap::new();
        let limit = match self {
            Self::Preview => {
                if let Some(part) = item.preview_part() {
                    let limit = if part.content_type == "text/html" {
                        HTML_BYTES
                    } else {
                        PREVIEW_BYTES
                    };
                    plan.insert(part.part.clone(), limit);
                }
                return Ok(plan);
            }
            Self::Attachment(name) => {
                let mut candidates = item.parts.iter().filter(|p| p.matches(name));
                let part = candidates.next().ok_or(Error::Invalid(
                    "Attachment not found. Use its exact filename or Content-ID",
                ))?;
                if candidates.next().is_some() {
                    return Err(Error::Invalid(
                        "Ambiguous attachment name. Supply a unique Content-ID",
                    ));
                }
                let bytes = usize::try_from(part.encoded_size).map_err(|_| Error::Limit)?;
                if bytes > MAX_BYTES {
                    return Err(Error::Limit);
                }
                plan.insert(part.part.clone(), bytes.max(1));
                return Ok(plan);
            }
            Self::Body(opts) => opts.body_limit(),
            Self::Match => MAX_BYTES,
        };
        // Leave room for markup, multibyte characters and transfer encoding.
        let mut remaining = limit.saturating_mul(12).clamp(HTML_BYTES, MAX_BYTES);
        let plain_only = matches!(self, Self::Body(o) if o.body_format == mail::Format::Text)
            && item
                .preview_part()
                .is_some_and(|p| p.content_type == "text/plain");
        for part in &item.parts {
            if plain_only && !part.attachment && part.content_type == "text/html" {
                continue;
            }
            let bytes = usize::try_from(part.encoded_size).map_err(|_| Error::Limit)?;
            let n = if part.attachment {
                if !matches!(self, Self::Body(o) if o.attachment_text.is_some())
                    || !part.text_attachment()
                {
                    continue;
                }
                bytes
            } else {
                let n = bytes.min(remaining);
                if n < bytes {
                    if matches!(self, Self::Match) {
                        return Err(Error::Limit);
                    }
                    item.truncated = true;
                }
                remaining = remaining.saturating_sub(n);
                n
            };
            if n > 0 {
                plan.insert(part.part.clone(), n);
            }
        }
        Ok(plan)
    }
}

impl Imap {
    pub(super) async fn inventories(
        &mut self,
        ids: &[u32],
        headers: bool,
    ) -> Result<HashMap<u32, Sections>> {
        let mut items = HashMap::new();
        let mut size = 0usize;
        let extra = if headers {
            " FLAGS INTERNALDATE BODY.PEEK[HEADER]"
        } else {
            ""
        };
        self.command(
            &format!("UID FETCH {} (UID BODYSTRUCTURE{extra})", uid_set(ids)?),
            |r| {
                let Response::Fetch(_, attrs) = r else {
                    return Ok(());
                };
                let Some(id) = fetched_uid(attrs)?.filter(|id| ids.contains(id)) else {
                    return Ok(());
                };
                let mut item = Sections::default();
                for a in attrs {
                    match a {
                        Attr::BodyStructure(tree) => {
                            if !item.parts.is_empty() {
                                return Err(Error::Imap);
                            }
                            collect(tree, &mut Vec::new(), &mut item.parts, false)?;
                            for p in &item.parts {
                                size = size
                                    .saturating_add(p.filename.as_ref().map_or(0, String::len))
                                    .saturating_add(p.charset.len())
                                    .saturating_add(p.content_id.as_ref().map_or(0, String::len))
                                    .saturating_add(512);
                            }
                        }
                        Attr::BodySection {
                            section: Some(SectionPath::Full(MessageSection::Header)),
                            data: Some(data),
                            index: None,
                        } if headers => {
                            if data.len() > 256 * 1024 || !item.headers.is_empty() {
                                return Err(Error::Limit);
                            }
                            item.headers = data.to_vec();
                        }
                        Attr::Flags(f) if headers => {
                            item.flags = flag_names(f)?;
                        }
                        Attr::InternalDate(s) if headers => {
                            item.received = internal_date(s).map(|d| d.to_utc());
                        }
                        _ => {}
                    }
                }
                if size > MAX_BYTES {
                    return Err(Error::Limit);
                }
                if !item.parts.is_empty()
                    && ((headers && item.headers.is_empty()) || items.insert(id, item).is_some())
                {
                    return Err(Error::Imap);
                }
                Ok(())
            },
        )
        .await?;
        Ok(items)
    }

    pub(super) async fn fetch_parts(
        &mut self,
        items: &mut HashMap<u32, Sections>,
        kind: FetchKind<'_>,
    ) -> Result<()> {
        // Batch identical section requests without ever requesting a part from
        // another message just because it has the same numeric path.
        // Whole parts of different lengths share the largest requested cap.
        // Partial transfers keep their exact cap so a sibling cannot raise it.
        let mut groups = BTreeMap::<(String, Option<usize>), (usize, Vec<u32>)>::new();
        let mut budget = MAX_BYTES;
        for (&id, item) in items.iter_mut() {
            for (part, limit) in kind.plan(item)? {
                budget = budget.checked_sub(limit).ok_or(Error::Limit)?;
                let size = item.encoded_size(&part)?;
                let cap = (size > limit).then_some(limit);
                let (max, ids) = groups.entry((part, cap)).or_default();
                *max = (*max).max(limit);
                ids.push(id);
            }
        }
        for ((section, _), (limit, mut ids)) in groups {
            ids.sort_unstable();
            self.command(
                &format!(
                    "UID FETCH {} (UID BODY.PEEK[{section}]<0.{limit}>)",
                    uid_set(&ids)?
                ),
                |r| {
                    let Response::Fetch(_, attrs) = r else {
                        return Ok(());
                    };
                    let Some(id) = fetched_uid(attrs)?.filter(|id| ids.contains(id)) else {
                        return Ok(());
                    };
                    let item = items.get_mut(&id).ok_or(Error::Imap)?;
                    for a in attrs {
                        if let Attr::BodySection {
                            section: Some(SectionPath::Part(p, None)),
                            index: Some(0) | None,
                            data: Some(data),
                        } = a
                        {
                            if path(p) != section
                                || data.len() != limit.min(item.encoded_size(&section)?)
                                || item.data.insert(section.clone(), data.to_vec()).is_some()
                            {
                                return Err(Error::Imap);
                            }
                        } else if matches!(a, Attr::BodySection { .. }) {
                            return Err(Error::Imap);
                        }
                    }
                    Ok(())
                },
            )
            .await?;
            let complete = ids.iter().all(|id| {
                items
                    .get(id)
                    .is_some_and(|item| item.data.contains_key(&section))
            });
            if !complete {
                return Err(Error::Imap);
            }
        }
        Ok(())
    }

    pub async fn read_parts(
        &mut self,
        reference: &MessageRef,
        opts: &Render,
    ) -> Result<mail::Email> {
        let selected = self.select_target(&reference.mailbox).await?;
        let id = reference.uid.get();
        let mut messages = self.inventories(&[id], true).await?;
        self.fetch_parts(&mut messages, FetchKind::Body(opts))
            .await?;
        let item = messages
            .remove(&id)
            .ok_or(Error::Invalid("Message or MIME structure unavailable"))?;
        let opts = opts.clone();
        self.cpu
            .run(move || item.email(id, selected.validity, &opts))
            .await
    }

    pub async fn download(&mut self, reference: &MessageRef, name: &str) -> Result<mail::Download> {
        self.select_target(&reference.mailbox).await?;
        let id = reference.uid.get();
        let mut messages = self.inventories(&[id], false).await?;
        self.fetch_parts(&mut messages, FetchKind::Attachment(name))
            .await?;
        let mut item = messages
            .remove(&id)
            .ok_or(Error::Invalid("Message or MIME structure unavailable"))?;
        let part = item
            .parts
            .into_iter()
            .find(|p| p.matches(name))
            .ok_or(Error::Imap)?;
        let data = item.data.remove(&part.part).ok_or(Error::Imap)?;
        self.cpu.run(move || part.download(data)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mime_names_decode_extended_parameters_and_reject_header_injection() {
        let params = Some(vec![
            ("FILENAME*0*".into(), "utf-8''r%C3%A4".into()),
            ("filename*1*".into(), "tsel.txt".into()),
        ]);
        assert_eq!(
            filename(&params, "filename").unwrap().as_deref(),
            Some("rätsel.txt")
        );
        let bad = Some(vec![("NAME".into(), "foo\r\nX: bar".into())]);
        assert!(filename(&bad, "name").is_err());
    }
    #[test]
    fn duplicate_names_require_unique_content_ids() {
        let wire = b"* 1 FETCH (UID 1 BODYSTRUCTURE ((\"IMAGE\" \"PNG\" (\"NAME\" \"x.png\") \"<a>\" NIL \"BASE64\" 4)(\"IMAGE\" \"PNG\" (\"NAME\" \"x.png\") \"<b>\" NIL \"BASE64\" 8) \"MIXED\"))\r\n";
        let (_, Response::Fetch(_, attrs)) = Response::parse(wire).unwrap() else {
            panic!()
        };
        let mut item = Sections::default();
        for attr in attrs {
            if let Attr::BodyStructure(tree) = attr {
                collect(&tree, &mut Vec::new(), &mut item.parts, false).unwrap();
            }
        }
        assert!(FetchKind::Attachment("x.png").plan(&mut item).is_err());
        assert_eq!(
            FetchKind::Attachment("<b>").plan(&mut item).unwrap(),
            BTreeMap::from([("2".into(), 8)])
        );
        assert!(FetchKind::Preview.plan(&mut item).unwrap().is_empty());
    }
}
