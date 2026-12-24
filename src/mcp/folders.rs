use super::compat::{Bounded, Target};
use crate::{
    domain::FolderName,
    error::{Error, Result, check},
    service::{Operation, Request, Selector},
};
use schemars::JsonSchema;
use serde::Deserialize;

/// List configured accounts locally with their IDs, names, usernames and IMAP endpoints.
/// Use id as accountId when the account is ambiguous.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ListAccounts {}

impl From<ListAccounts> for Request {
    fn from(_: ListAccounts) -> Self {
        Self::Accounts
    }
}

/// Discover exact folder names, delimiters and attributes. Use specialUse to identify localized
/// folders such as Sent, Drafts, Trash, Junk and Archive without guessing their names.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ListFolders {
    #[serde(flatten)]
    account: Selector,
}

impl From<ListFolders> for Request {
    fn from(i: ListFolders) -> Self {
        Self::mailbox(i.account, Operation::Folders)
    }
}

/// Inspect one folder's counts, flags, customKeywords and UID generation without reading messages.
/// Pass the returned uidValidity along with UIDs from this folder.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FolderStatus {
    #[serde(flatten)]
    account: Selector,
    /// Folder name
    folder: FolderName,
}

impl From<FolderStatus> for Request {
    fn from(i: FolderStatus) -> Self {
        Self::mailbox(i.account, Operation::Status(i.folder))
    }
}

/// Count unread mail per folder and in total without listing messages. Defaults to all selectable
/// folders. Set folders=["INBOX"] for just the inbox. Check foldersErrored for incomplete totals.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GetUnreadCount {
    #[serde(flatten)]
    account: Selector,
    /// Folders to count. Omit to count every selectable folder.
    folders: Option<Bounded<FolderName, 256>>,
}

impl From<GetUnreadCount> for Request {
    fn from(i: GetUnreadCount) -> Self {
        Self::mailbox(i.account, Operation::Unread(i.folders.map(|f| f.0)))
    }
}

/// Create a folder using the provider's exact hierarchy delimiter. Returns alreadyExisted=true
/// if the folder is present. Some providers also create missing parent folders.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CreateFolder {
    #[serde(flatten)]
    account: Selector,
    /// Complete name of the new folder, using this account's folder delimiter, such as
    /// "Projects/2026" or "Projects.2026".
    folder: FolderName,
}

impl From<CreateFolder> for Request {
    fn from(i: CreateFolder) -> Self {
        Self::mailbox(i.account, Operation::Create(i.folder))
    }
}

/// Check server support for SORT, change tracking, IDLE and quota. Supply quotaFolder for
/// usage and limits when QUOTA is supported. STORAGE is measured in KiB.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Capabilities {
    #[serde(flatten)]
    account: Selector,
    /// Optional exact folder name for a GETQUOTAROOT query.
    quota_folder: Option<FolderName>,
}
impl From<Capabilities> for Request {
    fn from(i: Capabilities) -> Self {
        Self::mailbox(i.account, Operation::Features(i.quota_folder))
    }
}

/// Track changes since a previous check. The first call sets a baseline from now and omits
/// existing mail. Pass the last nextState as sinceState after notifications or when polling.
/// Returns new UIDs, flag changes with CONDSTORE and removals with QRESYNC. Absent arrays mean
/// unsupported tracking. Tokens are scoped to one account, folder and process. After a restart
/// or stale token, take a fresh baseline and reconcile with current mail.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct GetChanges {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// Prior nextState token. Omit only to start a new baseline from now.
    #[schemars(length(min = 1, max = 32768))]
    since_state: Option<String>,
}
impl TryFrom<GetChanges> for Request {
    type Error = Error;
    fn try_from(i: GetChanges) -> Result<Self> {
        check(
            i.since_state
                .as_ref()
                .is_none_or(|s| (1..=32768).contains(&s.len())),
            "Invalid state token",
        )?;
        Ok(Self::mailbox(
            i.account,
            Operation::Changes(i.source.into(), i.since_state),
        ))
    }
}
