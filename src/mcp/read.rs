use super::compat::{Bounded, Size, Target, yes};
use crate::{
    domain::{FolderName, Keyword, Uid, Uids},
    error::{Error, Result, check, line},
    mail::{Direction, Filters, Format, Order, Render, Search},
    service::{Operation, Request, Selector},
};
use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::Deserialize;

/// List or search mail. Returns header-only summaries, newest first by default.
/// For recent arrivals in one folder use latest=true with a limit and no filters.
/// For filtered counts use countOnly=true. Use orderBy="uid" for efficient filtered pages.
/// In one folder add includePreview for excerpts or includeAttachments="metadata" for file details
/// without file contents. Use searchAllFolders for summaries or counts across folders.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SearchEmails {
    #[serde(flatten)]
    details: Details,
    #[serde(flatten)]
    filters: Filters,
    /// Count all matches without fetching headers or bodies. Omit latest, ordering and message details.
    #[serde(default)]
    count_only: bool,
    /// Page one folder. "uid" works without SORT. Other keys require SORT. "date" uses the sender's date.
    order_by: Option<Order>,
    /// Ordering for a paged search. Requires orderBy and defaults to desc.
    direction: Option<Direction>,
    /// Continue with nextCursor and the same account, folder, filters and ordering.
    #[schemars(length(min = 1, max = 32768))]
    cursor: Option<String>,
    #[serde(flatten)]
    account: Selector,
    /// Folder to search. Ignored when searchAllFolders=true.
    #[serde(default)]
    folder: FolderName,
    /// Search across folders when the location is unknown. Skips Trash, Spam and Drafts by default.
    /// Check foldersErrored for gaps. Omit latest, uidRange, paging, includeBody, includePreview
    /// and includeAttachments. Group results by folder before retrieving more detail.
    #[serde(default)]
    search_all_folders: bool,
    /// Also search trash folders. Only works with searchAllFolders=true.
    #[serde(default)]
    include_trash: bool,
    /// Also search spam folders. Only works with searchAllFolders=true.
    #[serde(default)]
    include_spam: bool,
    /// Also search drafts folders. Only works with searchAllFolders=true.
    #[serde(default)]
    include_drafts: bool,
    /// Search by sender
    from: Option<String>,
    /// Search by recipient
    to: Option<String>,
    /// Search by subject
    subject: Option<String>,
    /// Search in body text
    body: Option<String>,
    /// Inclusive arrival day (YYYY-MM-DD) in the mail server's time zone, which can differ from the
    /// user's. For an exact local day, search one day wider and compare date (UTC). Use sentSince for
    /// the sender's date.
    #[schemars(with = "Option<String>")]
    since: Option<NaiveDate>,
    /// Exclusive arrival day (YYYY-MM-DD) in the mail server's time zone, like since. Use sentBefore
    /// for the sender's date.
    #[schemars(with = "Option<String>")]
    before: Option<NaiveDate>,
    /// Set false for unread messages or true for read messages. Omit latest when filtering.
    seen: Option<bool>,
    /// Filter on the Flagged system flag. Some providers use custom keywords for stars.
    flagged: Option<bool>,
    /// Search the Message-ID header for a bracketed identifier. Supply the ID with or without brackets.
    message_id: Option<String>,
    /// Match any listed custom keyword from the folder's customKeywords. Use seen and flagged for system flags.
    #[serde(default)]
    keywords: Bounded<Keyword, 64>,
    /// Skip messages that carry any of these custom keywords.
    #[serde(default)]
    un_keywords: Bounded<Keyword, 256>,
    /// Fetch just the last arrivals by sequence number. Omit filters, searchAllFolders, countOnly and orderBy.
    #[serde(default)]
    latest: bool,
    /// Return 1 to 1000 results. Defaults to 50 or 10 for latest. Ordinary searches may scan
    /// all matching headers before applying this limit.
    limit: Option<Size<1, 1000>>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
enum Attachments {
    Metadata,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct Details {
    /// Include the complete message size in bytes.
    #[serde(default)]
    include_size: bool,
    /// Return attachment metadata from BODYSTRUCTURE without the file contents. encodedSize counts transfer-encoded bytes.
    include_attachments: Option<Attachments>,
    /// Read the start of one text part for an excerpt without link targets. Mutually exclusive with includeBody.
    #[serde(default)]
    include_preview: bool,
    /// Maximum characters in the preview, default 200.
    preview_max_length: Option<Size<1, 1000>>,
    /// Fetch text bodies in batches when needed. Omit includePreview. Check bodyError and
    /// contentTruncated.transfer on each result. The bodyMaxLength cap also applies.
    #[serde(default)]
    include_body: bool,
    /// With includeBody, "markdown" (default) and "auto" prefer substantial plain text, else Markdown.
    /// Use "text" for plain text or "html" for raw HTML.
    #[serde(default)]
    body_format: Format,
    /// Character limit per body field per message with includeBody. Defaults to 10000.
    #[schemars(extend("default"=10000))]
    body_max_length: Option<Size<0, 1000000>>,
}
impl TryFrom<Details> for Render {
    type Error = Error;
    fn try_from(i: Details) -> Result<Self> {
        check(
            !i.include_preview || !i.include_body,
            "Choose a preview or body",
        )?;
        check(
            i.include_preview || i.preview_max_length.is_none(),
            "Enable previews to specify a limit",
        )?;
        Ok(Self {
            include_size: i.include_size,
            metadata: i.include_attachments.is_some(),
            preview: i
                .include_preview
                .then(|| i.preview_max_length.map_or(200, Size::get)),
            include_body: i.include_body,
            body_format: i.body_format,
            body_limit: i.body_max_length.map(Size::get),
            ..Default::default()
        })
    }
}

/// Batch 1 to 100 known UIDs from one folder in a single call. Returns header summaries in input order
/// and missingUids for absent messages. Use includePreview for triage or includeBody=true to summarize
/// the selected messages in depth.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GetEmails {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    #[serde(flatten)]
    details: Details,
    /// Unique UIDs in the source folder.
    #[schemars(with = "Vec<std::num::NonZeroU32>", length(min = 1, max = 100))]
    uids: Uids,
}
impl TryFrom<GetEmails> for Request {
    type Error = Error;
    fn try_from(i: GetEmails) -> Result<Self> {
        check(i.uids.len() <= 100, "Supply at most 100 messages")?;
        Ok(Self::mailbox(
            i.account,
            Operation::Batch(i.source.into(), i.uids, i.details.try_into()?),
        ))
    }
}

/// Follow one conversation from a known UID within one folder. Scans threading headers for exact
/// Message-ID, References and In-Reply-To links. Returns chronological summaries with parentUid
/// when available. Set includeBody=true to read the conversation.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GetThread {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    #[serde(flatten)]
    details: Details,
    /// UID of any member of the conversation.
    uid: Uid,
}
impl TryFrom<GetThread> for Request {
    type Error = Error;
    fn try_from(i: GetThread) -> Result<Self> {
        Ok(Self::mailbox(
            i.account,
            Operation::Conversation(i.source.message(i.uid), i.details.try_into()?),
        ))
    }
}

impl TryFrom<SearchEmails> for Request {
    type Error = Error;
    fn try_from(i: SearchEmails) -> Result<Self> {
        for value in [&i.from, &i.to, &i.subject, &i.body, &i.message_id]
            .into_iter()
            .flatten()
        {
            line(value)?;
        }
        let render = Render::try_from(i.details)?;
        check(
            i.order_by.is_some() || (i.direction.is_none() && i.cursor.is_none()),
            "Specify orderBy",
        )?;
        check(
            !i.count_only
                || !(i.latest
                    || i.order_by.is_some()
                    || render.metadata
                    || render.include_body
                    || render.include_size
                    || render.preview.is_some()),
            "Count requests exclude page and message options",
        )?;
        check(
            !i.search_all_folders
                || (i.order_by.is_none()
                    && i.filters.uid_range.is_none()
                    && !render.metadata
                    && render.preview.is_none()),
            "Use one folder for paging, UIDs and previews",
        )?;
        check(
            i.cursor
                .as_ref()
                .is_none_or(|s| (1..=32768).contains(&s.len())),
            "Invalid cursor",
        )?;
        let search = Search {
            filters: i.filters,
            count_only: i.count_only,
            order: i.order_by,
            direction: i.direction.unwrap_or_default(),
            cursor: i.cursor,
            include_size: render.include_size,
            search_all_folders: i.search_all_folders,
            include_trash: i.include_trash,
            include_spam: i.include_spam,
            include_drafts: i.include_drafts,
            latest: i.latest,
            limit: i.limit.map(Size::get),
            from: i.from,
            to: i.to,
            subject: i.subject,
            body: i.body,
            message_id: i.message_id,
            seen: i.seen,
            flagged: i.flagged,
            since: i.since,
            before: i.before,
            keywords: i.keywords.0,
            un_keywords: i.un_keywords.0,
        };
        let query = search.query()?;
        check(
            query.len() <= 15000
                && (!search.latest
                    || (!search.search_all_folders && search.order.is_none() && query == "ALL")),
            "Invalid or oversized search",
        )?;
        Ok(Self::mailbox(
            i.account,
            Operation::Search(i.folder, Box::new(search), render),
        ))
    }
}

/// Find replies across folders after filing mail. Collects the Message-IDs in sourceFolder and
/// looks in searchFolder for messages that answer them. Returns UIDs in searchFolder. Set
/// includeBody=true to also retrieve the matching messages.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FindThreadMessages {
    #[serde(flatten)]
    account: Selector,
    /// Folder that already holds part of the thread.
    source_folder: FolderName,
    /// Folder in which to look for replies.
    #[serde(default)]
    search_folder: FolderName,
    /// Check the References header too, which finds replies deeper in a thread.
    #[serde(default = "yes")]
    search_references: bool,
    /// Include headers and text bodies in batches for matching replies.
    #[serde(default)]
    include_body: bool,
    /// With includeBody, "markdown" (default) and "auto" prefer substantial plain text, else Markdown.
    /// Use "text" for plain text or "html" for raw HTML.
    #[serde(default)]
    body_format: Format,
    /// Character limit per body field per message with includeBody. Defaults to 10000.
    #[schemars(extend("default"=10000))]
    body_max_length: Option<Size<0, 1000000>>,
}

impl TryFrom<FindThreadMessages> for Request {
    type Error = Error;
    fn try_from(i: FindThreadMessages) -> Result<Self> {
        let render = Render {
            include_body: i.include_body,
            body_format: i.body_format,
            body_limit: i.body_max_length.map(Size::get),
            ..Default::default()
        };
        Ok(Self::mailbox(
            i.account,
            Operation::Thread {
                source: i.source_folder,
                target: i.search_folder,
                references: i.search_references,
                render,
            },
        ))
    }
}

/// Locate a moved or archived message by exact Message-ID across up to 25 folders.
/// Use the returned folder, uid and uidValidity for subsequent calls. Supply folders in priority
/// order to narrow the search. Verify the match if multiple copies may exist.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FindEmailByMessageId {
    /// Account ID
    account_id: String,
    /// Message-ID to look up. Angle brackets are optional.
    message_id: String,
    /// Explicit folders to try in order. Supply at most 25 per lookup.
    #[serde(default)]
    folders: Bounded<FolderName, 25>,
}

impl TryFrom<FindEmailByMessageId> for Request {
    type Error = Error;
    fn try_from(i: FindEmailByMessageId) -> Result<Self> {
        line(&i.message_id)?;
        Ok(Self::mailbox(
            Selector {
                account_id: Some(i.account_id),
                account_name: None,
            },
            Operation::Locate {
                id: i.message_id,
                folders: i.folders.0,
            },
        ))
    }
}

/// Read one known UID with its body, participants, date and attachment list. Returns Markdown by
/// default. Set includeHeaders=true for raw headers or includeAttachmentText=false to skip text
/// attachment previews. Check contentTruncated before relying on a long message and bodyWarning when
/// no text is returned.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GetEmail {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// Email UID in the source folder.
    uid: Uid,
    /// Character limit for each returned body field.
    #[schemars(extend("default"=10000))]
    max_content_length: Option<Size<0, 1000000>>,
    /// "markdown" (default) and "auto" return cleaned text or converted HTML in markdownContent.
    /// Use "text" for textContent only or "html" for raw htmlContent.
    #[serde(default)]
    body_format: Format,
    /// Include plain text and other text-based attachment previews. Binary files such as PDFs are not
    /// parsed.
    #[serde(default = "yes")]
    include_attachment_text: bool,
    /// Character limit for each text attachment.
    #[schemars(extend("default"=100000))]
    max_attachment_text_chars: Option<Size<0, 1000000>>,
    /// Return all raw headers, for example to read List-Unsubscribe.
    #[serde(default)]
    include_headers: bool,
}

impl TryFrom<GetEmail> for Request {
    type Error = Error;
    fn try_from(i: GetEmail) -> Result<Self> {
        let render = Render {
            body_format: i.body_format,
            body_limit: i.max_content_length.map(Size::get),
            include_headers: i.include_headers,
            attachment_text: i
                .include_attachment_text
                .then(|| i.max_attachment_text_chars.map_or(100_000, Size::get)),
            ..Default::default()
        };
        Ok(Self::mailbox(
            i.account,
            Operation::Read(i.source.message(i.uid), render),
        ))
    }
}

/// Retrieve the bytes of one attachment by UID and unique filename or contentId. Use only when
/// metadata is insufficient. Returns inline images or base64 content, without saving files.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DownloadAttachment {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// Email UID in the source folder.
    uid: Uid,
    /// Filename or contentId from the message's attachment list. It must match exactly one
    /// attachment. Accented letters match in either Unicode form, and angle brackets around a
    /// contentId are optional.
    filename: String,
}

impl TryFrom<DownloadAttachment> for Request {
    type Error = Error;
    fn try_from(i: DownloadAttachment) -> Result<Self> {
        line(&i.filename)?;
        Ok(Self::mailbox(
            i.account,
            Operation::Download(i.source.message(i.uid), i.filename),
        ))
    }
}
