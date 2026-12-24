use super::FolderError;
use crate::{
    error::{Error, Result},
    mail::{
        Body, Render, Summary,
        parts::{Part, Sections},
    },
};
use serde::Serialize;
use std::collections::BTreeSet;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hit {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) preview: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) attachments: Option<Vec<Part>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) has_attachments: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) parent_uid: Option<u32>,
    #[serde(flatten)]
    pub(super) summary: Summary,
    #[serde(flatten)]
    pub(super) body: Option<Body>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) body_error: Option<&'static str>,
}
impl From<Summary> for Hit {
    fn from(summary: Summary) -> Self {
        Self {
            summary,
            preview: None,
            attachments: None,
            has_attachments: None,
            parent_uid: None,
            body: None,
            body_error: None,
        }
    }
}
#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
pub enum SearchResult {
    Count {
        count: usize,
        #[serde(skip_serializing_if = "Option::is_none")]
        folders_searched: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        folders_errored: Vec<FolderError>,
    },
    Messages {
        #[serde(flatten)]
        page: Option<Page>,
        returned: usize,
        messages: Vec<Hit>,
        #[serde(skip_serializing_if = "Option::is_none")]
        total_found: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        folders_searched: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        folders_errored: Vec<FolderError>,
    },
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub(super) success: bool,
    pub(super) source_folder: String,
    pub(super) search_folder: String,
    pub(super) source_message_id_count: usize,
    pub(super) thread_message_count: usize,
    pub(super) uids: BTreeSet<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) uid_validity: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) messages: Vec<Hit>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Location {
    pub(super) found: bool,
    #[serde(flatten)]
    pub(super) message: Option<Summary>,
    pub(super) folders_searched: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) folders_errored: Option<Vec<String>>,
}
impl Hit {
    pub(super) fn with_details(
        summary: Summary,
        item: Option<Sections>,
        opts: &Render,
    ) -> Result<Self> {
        let mut hit = Self::from(summary);
        let Some(item) = item else {
            hit.body_error = Some("Message or MIME structure unavailable");
            return Ok(hit);
        };
        if opts.include_body {
            match item.render(opts, false) {
                Ok(body) => hit.body = Some(body),
                Err(_) => hit.body_error = Some("Cannot render message within limits"),
            }
        }
        if let Some(limit) = opts.preview {
            hit.preview = match item.preview_part() {
                Some(part) => {
                    Some(part.preview(item.data.get(&part.part).ok_or(Error::Imap)?, limit)?)
                }
                None => Some(String::new()),
            };
        }
        if opts.metadata {
            let parts: Vec<_> = item.parts.into_iter().filter(|p| p.attachment).collect();
            hit.has_attachments = Some(!parts.is_empty());
            hit.attachments = Some(parts);
        }
        Ok(hit)
    }
    pub(super) fn retained_bytes(&self) -> usize {
        let mut size = self
            .body
            .as_ref()
            .map_or(0, Body::retained_bytes)
            .saturating_add(self.preview.as_ref().map_or(0, String::len));
        for part in self.attachments.iter().flatten() {
            size = size
                .saturating_add(512)
                .saturating_add(part.filename.as_ref().map_or(0, String::len))
                .saturating_add(part.content_id.as_ref().map_or(0, String::len))
                .saturating_add(part.charset.len());
        }
        size.saturating_add(self.summary.retained_bytes())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page {
    pub(super) has_more: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) next_cursor: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Batch {
    pub(super) returned: usize,
    pub(super) messages: Vec<Hit>,
    pub(super) missing_uids: Vec<u32>,
}
