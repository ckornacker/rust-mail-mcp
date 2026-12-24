//! Preserve the public JSON-text contract and image blocks in one place.
use crate::{
    domain::{Flag, Selection},
    error::{Error, Result},
    imap::changes::{Failure, Transfer},
    mail::compose::AttachmentInfo,
    service::{Outcome, Sent, Status, Submission},
};
use rmcp::model::{CallToolResult, ContentBlock};
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};

fn text(value: impl Serialize) -> Result<CallToolResult> {
    let s = serde_json::to_string(&value).map_err(|_| Error::Mime)?;
    Ok(CallToolResult::success(vec![ContentBlock::text(s)]))
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Envelope {
    Accounts(Vec<crate::service::AccountInfo>),
    Folders(Vec<crate::imap::folders::Folder>),
    Email(Box<crate::mail::Email>),
}

pub(super) fn present(result: Outcome) -> Result<CallToolResult> {
    match result {
        Outcome::Accounts(accounts) => text(Envelope::Accounts(accounts)),
        Outcome::Folders(folders) => text(Envelope::Folders(folders)),
        Outcome::Status(s) => text(s),
        Outcome::Unread(s) => text(s),
        Outcome::Created(folder, created) => text(json!({
            "success":true,"folder":folder,"created":created,"alreadyExisted":!created,
            "message":if created{"Folder created"}else{"Folder already existed"}
        })),
        Outcome::Batch(s) => text(s),
        Outcome::Features(s) => text(s),
        Outcome::Changes(s) => text(s),
        Outcome::Search(s) => text(s),
        Outcome::Thread(s) => text(s),
        Outcome::Location(s) => text(s),
        Outcome::Email(email) => text(Envelope::Email(email)),
        Outcome::Download(file) if file.mime.starts_with("image/") => {
            let label = format!(
                "Attachment: {} ({}, {} bytes)",
                file.name, file.mime, file.size
            );
            Ok(CallToolResult::success(vec![
                ContentBlock::text(label),
                ContentBlock::image(file.content, file.mime),
            ]))
        }
        Outcome::Download(file) => {
            #[derive(Serialize)]
            #[serde(rename_all = "camelCase")]
            struct File {
                saved: bool,
                filename: String,
                size: usize,
                content_type: String,
                content: String,
            }
            text(File {
                saved: false,
                filename: file.name,
                size: file.size,
                content_type: file.mime,
                content: file.content,
            })
        }
        Outcome::Changed {
            selection,
            flag,
            state,
            changed,
        } => change(selection, flag, state, changed),
        Outcome::Transfer(result, batch) => transfer(result, batch),
        Outcome::PreviewDelete {
            account_id,
            source,
            uids,
        } => text(json!({
            "success":true,"dryRun":true,"accountId":account_id,
            "folder":source.folder,"uids":uids,"totalRequested":uids.len(),"deleted":0
        })),
        Outcome::Submission(s) => submission(s),
    }
}

#[derive(Serialize)]
struct UidError {
    uid: u32,
    error: &'static str,
}
fn change(
    selection: Selection,
    flag: Flag,
    state: bool,
    changed: HashSet<u32>,
) -> Result<CallToolResult> {
    let uid = selection.ids().first().ok_or(Error::Imap)?;
    match flag {
        Flag::Starred => text(json!({"success":true,"uid":uid,"flagged":state})),
        Flag::Keyword(name) => {
            text(json!({"success":true,"uid":uid,"keyword":name,"enabled":state}))
        }
        Flag::Read => {
            #[derive(Serialize)]
            struct Read {
                success: bool,
                message: String,
                marked: Vec<u32>,
                failed: Vec<u32>,
                #[serde(skip_serializing_if = "std::ops::Not::not")]
                batch: bool,
                #[serde(skip_serializing_if = "Vec::is_empty")]
                errors: Vec<UidError>,
            }
            let (marked, failed): (Vec<_>, Vec<_>) = selection
                .ids()
                .iter()
                .map(|n| n.get())
                .partition(|n| changed.contains(n));
            let message = format!(
                "Updated {}/{} messages",
                marked.len(),
                selection.ids().len()
            );
            let errors = failed
                .iter()
                .map(|uid| UidError {
                    uid: *uid,
                    error: "UID missing or STORE refused",
                })
                .collect();
            text(Read {
                success: failed.is_empty(),
                message,
                marked,
                failed,
                batch: selection.is_batch(),
                errors,
            })
        }
    }
}

type UidMap = HashMap<u32, u32>;
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Item<'a> {
    uid: u32,
    destination: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    uid_map: Option<UidMap>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
}
#[derive(Serialize)]
struct TransferReport<'a> {
    success: bool,
    message: String,
    #[serde(flatten)]
    details: Details<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'static str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    errors: Vec<UidError>,
}
#[derive(Serialize)]
#[serde(untagged, rename_all_fields = "camelCase")]
enum Details<'a> {
    Deleted {},
    BulkDeleted {
        total_requested: usize,
        deleted: usize,
        failed: usize,
    },
    Moved {
        destination: &'a str,
        destination_created: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        uid_map: Option<UidMap>,
    },
    BatchMoved {
        destination: &'a str,
        destination_created: bool,
        batch: bool,
        moved_count: usize,
        failed_count: usize,
        results: Vec<Item<'a>>,
    },
}
fn transfer(out: Transfer, batch: bool) -> Result<CallToolResult> {
    let destination = out.target.as_str();
    let mut errors = vec![];
    let mut results: Vec<_> = out
        .results
        .into_iter()
        .map(|(uid, outcome)| {
            let (new_uid, error) = match outcome {
                Ok(new_uid) => (new_uid, None),
                Err(Failure::Missing) => (None, Some("Message not found")),
                Err(Failure::Refused) => (
                    None,
                    Some("Command refused. Check both folders before retrying"),
                ),
            };
            errors.extend(error.map(|error| UidError { uid, error }));
            Item {
                uid,
                destination,
                uid_map: new_uid.map(|new| UidMap::from([(uid, new)])),
                error,
            }
        })
        .collect();
    let total = results.len();
    let failed = errors.len();
    let count = total.saturating_sub(failed);
    let verb = if out.delete { "Deleted" } else { "Moved" };
    let details = match (out.delete, batch) {
        (true, false) => Details::Deleted {},
        (true, true) => Details::BulkDeleted {
            total_requested: total,
            deleted: count,
            failed,
        },
        (false, false) => Details::Moved {
            destination,
            destination_created: out.created,
            uid_map: results.pop().and_then(|item| item.uid_map),
        },
        (false, true) => Details::BatchMoved {
            destination,
            destination_created: out.created,
            batch,
            moved_count: count,
            failed_count: failed,
            results,
        },
    };
    text(TransferReport {
        success: errors.is_empty(),
        message: format!("{verb} {count}/{total} messages"),
        details,
        error: (failed > 0)
            .then_some("Some operations failed. Check affected UIDs before retrying"),
        errors,
    })
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Receipt {
    success: bool,
    message: &'static str,
    attachment_count: usize,
    attachment_diagnostics: Vec<AttachmentInfo>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sent_folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_to_sent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sent_save_error: Option<String>,
}
fn submission(s: Submission) -> Result<CallToolResult> {
    let mut receipt = Receipt {
        success: true,
        attachment_count: s.attachments.len(),
        attachment_diagnostics: s.attachments,
        ..Receipt::default()
    };
    match s.status {
        Status::Preview => {
            receipt.dry_run = true;
            receipt.message = "Dry run finished. Nothing was sent or saved";
        }
        Status::Draft(name) => {
            receipt.folder = Some(name);
            receipt.message = "Draft saved";
        }
        Status::Submitted { id, sent } => {
            receipt.message = "Email submitted successfully";
            receipt.message_id = Some(id);
            receipt.saved_to_sent = Some(matches!(sent, Sent::Saved(_)));
            match sent {
                Sent::Disabled => {}
                Sent::Saved(name) => receipt.sent_folder = Some(name),
                Sent::Failed { folder, error } => {
                    receipt.message =
                        "Email submitted. Check Sent before taking further action. Do not resend";
                    receipt.sent_folder = folder;
                    receipt.sent_save_error = Some(error.to_string());
                }
            }
        }
    }
    text(receipt)
}
