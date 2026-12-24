use super::compat::{Bounded, Strings, Target, yes};
use crate::{
    domain::{FolderName, Uid},
    mail::{Attachment, Compose},
    service::{Delivery, Original, Request, Selector},
};
use schemars::JsonSchema;
use serde::Deserialize;

/// Send a new standalone email by SMTP, including configured defaultBcc recipients.
/// Use dryRun=true to validate composition locally without sending or saving anything.
/// A Sent copy is saved unless disabled. A filing failure does not undo submission.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SendEmail {
    #[serde(flatten)]
    account: Selector,
    /// Address to send from. Allowed are the account's own address, its email login and configured
    /// aliases.
    from: Option<String>,
    /// Who receives the message, as a list or one string separated by commas. Names are allowed, as
    /// in "Ann <ann@example.org>".
    to: Strings,
    /// Email subject
    subject: String,
    /// Plain text content
    text: Option<String>,
    /// HTML content
    html: Option<String>,
    /// Recipients of a visible copy, as a list or one string separated by commas.
    #[serde(default)]
    cc: Strings,
    /// Recipients of a hidden copy, as a list or one string separated by commas. The account's
    /// default BCC addresses are added.
    #[serde(default)]
    bcc: Strings,
    /// Reply-to address
    reply_to: Option<String>,
    /// Up to 256 attachments using base64 bytes. Paths and URLs are forbidden. Inline disposition requires
    /// a cid.
    #[serde(default)]
    attachments: Bounded<Attachment, 256>,
    /// Build and check the message with its attachments, but send and save nothing.
    #[serde(default)]
    dry_run: bool,
}

impl From<SendEmail> for Request {
    fn from(i: SendEmail) -> Self {
        let mode = if i.dry_run {
            Delivery::Preview
        } else {
            Delivery::Submit(None)
        };
        let c = Compose {
            from: i.from,
            to: i.to.0,
            cc: i.cc.0,
            bcc: i.bcc.0,
            reply_to: i.reply_to,
            subject: Some(i.subject),
            text: i.text,
            html: i.html,
            attachments: i.attachments.0,
            ..Default::default()
        };
        Self::outbound(i.account, mode, c)
    }
}

/// Save a new draft for review without sending it. Includes configured defaultBcc recipients.
/// Each call appends another draft, even with identical content.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SaveDraft {
    #[serde(flatten)]
    account: Selector,
    /// Address to send from. Allowed are the account's own address, its email login and configured
    /// aliases.
    from: Option<String>,
    /// Who receives the message, as a list or one string separated by commas.
    #[serde(default)]
    to: Strings,
    /// Email subject
    subject: Option<String>,
    /// Plain text content
    text: Option<String>,
    /// HTML content
    html: Option<String>,
    /// Recipients of a visible copy, as a list or one string separated by commas.
    #[serde(default)]
    cc: Strings,
    /// Recipients of a hidden copy, as a list or one string separated by commas. The account's
    /// default BCC addresses are added.
    #[serde(default)]
    bcc: Strings,
    /// Reply-to address
    reply_to: Option<String>,
    /// Message-Id being replied to
    in_reply_to: Option<String>,
    /// References header value(s)
    #[serde(default)]
    references: Strings,
    /// Up to 256 attachments using base64 bytes. Paths and URLs are forbidden. Inline disposition requires
    /// a cid.
    #[serde(default)]
    attachments: Bounded<Attachment, 256>,
    /// Folder for the draft. Omit to use the account's Drafts folder.
    folder: Option<FolderName>,
}

impl From<SaveDraft> for Request {
    fn from(i: SaveDraft) -> Self {
        let c = Compose {
            from: i.from,
            to: i.to.0,
            cc: i.cc.0,
            bcc: i.bcc.0,
            reply_to: i.reply_to,
            subject: i.subject,
            text: i.text,
            html: i.html,
            attachments: i.attachments.0,
            in_reply_to: i.in_reply_to,
            references: i.references.0,
            ..Default::default()
        };
        Self::outbound(i.account, Delivery::Draft(i.folder), c)
    }
}

/// Send a threaded reply to a specific message by folder and UID. Check the original Reply-To
/// (preferred over From) before sending. Set replyAll=true only to include other original To and Cc
/// recipients. Includes configured defaultBcc recipients.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ReplyToEmail {
    #[serde(flatten)]
    account: Selector,
    /// Address to send from. Allowed are the account's own address, its email login and configured
    /// aliases.
    from: Option<String>,
    #[serde(flatten)]
    source: Target,
    /// Email UID in the source folder.
    uid: Uid,
    /// Plain text reply content
    text: Option<String>,
    /// HTML reply content
    html: Option<String>,
    /// Reply to all recipients
    #[serde(default)]
    reply_all: bool,
    /// Recipients of a hidden copy, as a list or one string separated by commas. The account's
    /// default BCC addresses are added.
    #[serde(default)]
    bcc: Strings,
    /// Up to 256 attachments using base64 bytes. Paths and URLs are forbidden. Inline disposition requires
    /// a cid.
    #[serde(default)]
    attachments: Bounded<Attachment, 256>,
}

impl From<ReplyToEmail> for Request {
    fn from(i: ReplyToEmail) -> Self {
        let source = i.source.message(i.uid);
        let c = Compose {
            from: i.from,
            bcc: i.bcc.0,
            reply_all: i.reply_all,
            text: i.text,
            html: i.html,
            attachments: i.attachments.0,
            ..Default::default()
        };
        Self::outbound(
            i.account,
            Delivery::Submit(Some(Original::Reply(source))),
            c,
        )
    }
}

/// Forward one message, with its text and headers quoted. Verify that sharing the attachments and
/// inline images is intended. Set includeAttachments=false to omit them. Includes configured
/// defaultBcc recipients.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ForwardEmail {
    #[serde(flatten)]
    account: Selector,
    /// Address to send from. Allowed are the account's own address, its email login and configured
    /// aliases.
    from: Option<String>,
    #[serde(flatten)]
    source: Target,
    /// Email UID in the source folder.
    uid: Uid,
    /// Who receives the forwarded message, as a list or one string separated by commas.
    to: Strings,
    /// Additional text to include
    text: Option<String>,
    /// Recipients of a hidden copy, as a list or one string separated by commas. The account's
    /// default BCC addresses are added.
    #[serde(default)]
    bcc: Strings,
    /// Include original attachments
    #[serde(default = "yes")]
    include_attachments: bool,
}

impl From<ForwardEmail> for Request {
    fn from(i: ForwardEmail) -> Self {
        let source = i.source.message(i.uid);
        let c = Compose {
            from: i.from,
            to: i.to.0,
            bcc: i.bcc.0,
            text: i.text,
            include_attachments: Some(i.include_attachments),
            ..Default::default()
        };
        Self::outbound(
            i.account,
            Delivery::Submit(Some(Original::Forward(source))),
            c,
        )
    }
}
