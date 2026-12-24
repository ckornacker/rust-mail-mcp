use super::compat::{Size, Target};
use crate::{
    domain::{Destination, Flag, FolderName, Keyword, Selection, Uid, Uids},
    error::{Error, Result},
    service::{Action, Operation, Request, Selector},
};
use schemars::JsonSchema;
use serde::Deserialize;
use std::num::NonZeroUsize;

/// Set or clear the IMAP Flagged system flag for one message. Provider-specific star labels
/// may use custom keywords instead.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SetFlag {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// Email UID in the source folder.
    uid: Uid,
    /// True to flag the message, false to clear its flag.
    flagged: bool,
}

impl From<SetFlag> for Request {
    fn from(i: SetFlag) -> Self {
        Self::mailbox(
            i.account,
            Operation::Change(
                i.source.into(),
                Selection::One(i.uid),
                Flag::Starred,
                i.flagged,
            ),
        )
    }
}

/// Add or remove one custom IMAP keyword without replacing other labels. System flags are forbidden.
/// Check the folder's customKeywords for provider-specific labels.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SetKeywords {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// Email UID in the source folder.
    uid: Uid,
    /// One custom keyword such as $cl_3 or $MailFlagBit0.
    #[schemars(length(min = 1), extend("pattern"=r#"^[^\s\\(){%*"\]]+$"#))]
    keyword: Keyword,
    /// True to add this keyword, false to remove it.
    enabled: bool,
}

impl From<SetKeywords> for Request {
    fn from(i: SetKeywords) -> Self {
        Self::mailbox(
            i.account,
            Operation::Change(
                i.source.into(),
                Selection::One(i.uid),
                Flag::Keyword(i.keyword),
                i.enabled,
            ),
        )
    }
}

/// Set the read state of one or more messages in a single folder. Reports marked and failed UIDs.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SetRead {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// One UID or a list of UIDs from the same folder.
    uids: Selection,
    /// True to mark as read, false to mark as unread.
    read: bool,
}

impl From<SetRead> for Request {
    fn from(i: SetRead) -> Self {
        Self::mailbox(
            i.account,
            Operation::Change(i.source.into(), i.uids, Flag::Read, i.read),
        )
    }
}

/// Delete one specific message. Confirm its account, folder and UID with the user.
/// Moves to Trash or permanently expunges a message already in Trash.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct DeleteEmail {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// Email UID in the source folder.
    uid: Uid,
}

impl From<DeleteEmail> for Request {
    fn from(i: DeleteEmail) -> Self {
        Self::mailbox(
            i.account,
            Operation::Transfer(
                i.source.into(),
                Selection::One(i.uid),
                Destination::Trash {
                    chunk_size: NonZeroUsize::MIN,
                },
            ),
        )
    }
}

/// Move explicit UIDs from one folder to another. Check each result for partial failures.
/// Use the destination uidMap if available or locate messages again by Message-ID.
/// Never reuse source UIDs in the destination.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct MoveEmail {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// One UID or a list of UIDs from the same folder. Combine all messages for the same destination
    /// in one call.
    uids: Selection,
    /// Destination folder name
    target_folder: FolderName,
    /// Create the destination folder if it is missing.
    #[serde(default)]
    create_destination_if_missing: bool,
}

impl From<MoveEmail> for Request {
    fn from(i: MoveEmail) -> Self {
        Self::mailbox(
            i.account,
            Operation::Transfer(
                i.source.into(),
                i.uids,
                Destination::Folder {
                    name: i.target_folder,
                    create: i.create_destination_if_missing,
                },
            ),
        )
    }
}

/// Delete only the listed UIDs in one folder. Preview with dryRun=true, verify the selection and
/// get user approval before deleting. Deleting from Trash is permanent. Check for partial failures.
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BulkDelete {
    #[serde(flatten)]
    account: Selector,
    #[serde(flatten)]
    source: Target,
    /// Explicit UIDs from the same folder to delete.
    uids: Uids,
    /// Echo the requested UIDs locally without checking their existence or UIDVALIDITY. Defaults to false.
    #[serde(default)]
    dry_run: bool,
    /// Requested batch size. Default 50. Large batches are split into at most 500 UIDs per command.
    #[schemars(extend("default"=50))]
    chunk_size: Option<Size<1, 5000>>,
}

impl TryFrom<BulkDelete> for Request {
    type Error = Error;
    fn try_from(i: BulkDelete) -> Result<Self> {
        let source = i.source.into();
        let chunk_size =
            NonZeroUsize::new(i.chunk_size.map_or(50, Size::get)).ok_or(Error::Limit)?;
        if i.dry_run {
            return Ok(Self::Account(
                i.account,
                Action::PreviewDelete(source, i.uids),
            ));
        }
        let action = Operation::Transfer(
            source,
            Selection::Many(i.uids),
            Destination::Trash { chunk_size },
        );
        Ok(Self::mailbox(i.account, action))
    }
}
