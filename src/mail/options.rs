use super::{Direction, Filters, Order};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
#[derive(
    Clone, Copy, Debug, schemars::JsonSchema, Deserialize, Serialize, PartialEq, Eq, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[default]
    Markdown,
    Text,
    Html,
    Auto,
}
#[derive(Clone, Default)]
pub struct Search {
    pub filters: Filters,
    pub count_only: bool,
    pub order: Option<Order>,
    pub direction: Direction,
    pub cursor: Option<String>,
    pub include_size: bool,
    pub search_all_folders: bool,
    pub include_trash: bool,
    pub include_spam: bool,
    pub include_drafts: bool,
    pub latest: bool,
    pub limit: Option<usize>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub subject: Option<String>,
    pub body: Option<String>,
    pub message_id: Option<String>,
    pub seen: Option<bool>,
    pub flagged: Option<bool>,
    pub since: Option<NaiveDate>,
    pub before: Option<NaiveDate>,
    pub keywords: Vec<crate::domain::Keyword>,
    pub un_keywords: Vec<crate::domain::Keyword>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Attachment {
    /// Attachment filename
    pub filename: String,
    /// Base64 encoded attachment bytes.
    pub content: String,
    /// MIME type, such as application/pdf. Leave it out to derive the type from the filename, or
    /// application/octet-stream if that fails.
    pub content_type: Option<String>,
    /// "inline" shows an image inside the HTML body, for example a logo. "attachment" (default)
    /// adds a file to download.
    pub content_disposition: Option<Disposition>,
    /// Required for inline attachments. For <img src="cid:logo"> in the HTML, enter logo without the
    /// cid: prefix.
    pub cid: Option<String>,
}

#[derive(Default)]
pub struct Compose {
    pub from: Option<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Option<String>,
    pub in_reply_to: Option<String>,
    pub references: Vec<String>,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub reply_all: bool,
    pub include_attachments: Option<bool>,
    pub attachments: Vec<Attachment>,
}

#[derive(Clone, Default)]
pub struct Render {
    pub include_size: bool,
    pub metadata: bool,
    pub preview: Option<usize>,
    pub body_format: Format,
    pub include_body: bool,
    pub body_limit: Option<usize>,
    pub include_headers: bool,
    /// Characters to return from each text attachment, if any.
    pub attachment_text: Option<usize>,
}
impl Render {
    /// Characters to return from each body field.
    pub fn body_limit(&self) -> usize {
        self.body_limit.unwrap_or(10_000)
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    Attachment,
    Inline,
}
