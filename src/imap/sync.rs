//! Per-folder change watermarks. Each state token belongs to one account and
//! process and carries only UIDVALIDITY, UIDNEXT and an optional MODSEQ.
use super::{Imap, fetched_uid, flag_names, mailbox};
use crate::{
    domain::MailboxTarget,
    error::{Error, Result, check},
    store::Vault,
};
use imap_proto::{AttributeValue as Attr, Capability, Response, rfc2087::QuotaResourceName};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Features {
    sort: bool,
    pub(super) list_status: bool,
    pub(super) idle: bool,
    quota: bool,
    condstore: bool,
    qresync: bool,
    preview: &'static str,
    threading: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    quotas: Option<Vec<Usage>>,
}
#[derive(Serialize)]
struct Usage {
    resource: String,
    usage: u64,
    limit: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct State {
    folder: String,
    validity: u32,
    next: u32,
    highest: Option<u64>,
    qresync: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Delta {
    baseline: bool,
    uid_validity: u32,
    new_messages: Vec<Update>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changed_messages: Option<Vec<Update>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    removed_uids: Option<BTreeSet<u32>>,
    next_state: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Update {
    uid: u32,
    flags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mod_seq: Option<String>,
}
const MAX_CHANGES: usize = 5000;

impl Imap {
    pub async fn features(&mut self, quota_folder: Option<&str>) -> Result<Features> {
        let caps = self.extensions().await?;
        let has = |name| caps.iter().any(|c| c == name);
        let mut features = Features {
            sort: has("SORT"),
            list_status: has("LIST-STATUS") || has("IMAP4REV2"),
            idle: has("IDLE") || has("IMAP4REV2"),
            quota: has("QUOTA"),
            condstore: has("CONDSTORE") || has("QRESYNC"),
            qresync: has("QRESYNC"),
            preview: "partialText",
            threading: "messageIdHeaders",
            quotas: None,
        };
        if let Some(folder) = quota_folder {
            if !features.quota {
                return Err(Error::Unsupported("QUOTA unavailable. Omit quotaFolder"));
            }
            let mut rows = Vec::new();
            self.command(&format!("GETQUOTAROOT {}", mailbox(folder)?), |r| {
                if let Response::Quota(quota) = r {
                    for resource in &quota.resources {
                        if rows.len() >= 256 {
                            return Err(Error::Limit);
                        }
                        let name = match &resource.name {
                            QuotaResourceName::Message => "MESSAGE",
                            QuotaResourceName::Storage => "STORAGE",
                            QuotaResourceName::Atom(s) => s.as_ref(),
                        };
                        if name.len() > 128 {
                            return Err(Error::Limit);
                        }
                        rows.push(Usage {
                            resource: name.into(),
                            usage: resource.usage,
                            limit: resource.limit,
                        });
                    }
                }
                Ok(())
            })
            .await?;
            features.quotas = Some(rows);
        }
        Ok(features)
    }

    pub async fn changes(
        &mut self,
        target: &MailboxTarget,
        token: Option<&str>,
        vault: &Vault,
    ) -> Result<Delta> {
        let folder = target.folder.as_str();
        let previous: Option<State> = token.map(|t| vault.decode(t)).transpose()?;
        check(
            previous.as_ref().is_none_or(|s| s.folder == folder),
            "Change token belongs to a different folder",
        )?;
        let features = self.features(None).await?;
        // ENABLE is only valid before selecting. This session is dedicated
        // to change requests so its selected state never affects other tools.
        if features.qresync && !self.qresync {
            let mut confirmed = false;
            self.command("ENABLE QRESYNC", |r| {
                if let Response::Capabilities(caps) = r {
                    confirmed |= caps.iter().any(
                        |c| matches!(c,Capability::Atom(s) if s.eq_ignore_ascii_case("QRESYNC")),
                    );
                }
                Ok(())
            })
            .await?;
            if !confirmed {
                return Err(Error::Unsupported("Server did not enable QRESYNC"));
            }
            self.qresync = true;
        }
        let selected = self
            .select_mode(folder, features.condstore && !self.qresync)
            .await?;
        let validity = selected.validity.ok_or(Error::StaleMailbox)?;
        let next = selected
            .next
            .filter(|n| *n > 0)
            .ok_or(Error::Unsupported("UIDNEXT unavailable for this folder"))?;
        if target.validity.is_some_and(|n| n.get() != validity) {
            return Err(Error::StaleMailbox);
        }
        let highest = selected.highest.filter(|n| *n > 0 && features.condstore);
        let state = State {
            folder: folder.into(),
            validity,
            next,
            highest,
            qresync: self.qresync && highest.is_some(),
        };
        let mut delta = Delta {
            baseline: previous.is_none(),
            uid_validity: validity,
            new_messages: vec![],
            changed_messages: highest.map(|_| vec![]),
            removed_uids: state.qresync.then(BTreeSet::new),
            next_state: vault.token(&state)?,
        };
        let Some(old) = previous else {
            return Ok(delta);
        };
        if old.validity != validity
            || old.next > next
            || old.highest > highest
            || old.highest.is_some() != highest.is_some()
            || old.qresync != state.qresync
        {
            return Err(Error::StaleMailbox);
        }
        let cmd = if let Some(seq) = old.highest {
            if Some(seq) == highest && old.next == next {
                return Ok(delta);
            }
            let vanish = if state.qresync { " VANISHED" } else { "" };
            // '*' would exclude expunged UIDs above the last live message.
            format!("UID FETCH 1:4294967295 (UID FLAGS MODSEQ) (CHANGEDSINCE {seq}{vanish})")
        } else if old.next < next {
            format!(
                "UID FETCH {}:{} (UID FLAGS)",
                old.next,
                next.saturating_sub(1)
            )
        } else {
            return Ok(delta);
        };
        let mut updates = BTreeMap::new();
        let mut budget = 8usize * 1024 * 1024;
        self.command(&cmd, |r| {
            match r {
                Response::Vanished { uids, .. } => {
                    let removed = delta.removed_uids.as_mut().ok_or(Error::Imap)?;
                    for range in uids {
                        let from = (*range.start()).min(*range.end());
                        let end = (*range.start()).max(*range.end());
                        if from == 0
                            || usize::try_from(end.saturating_sub(from))
                                .map_err(|_| Error::Limit)?
                                >= MAX_CHANGES
                        {
                            return Err(Error::Limit);
                        }
                        for uid in from..=end {
                            budget = budget.checked_sub(32).ok_or(Error::Limit)?;
                            if uid < next {
                                removed.insert(uid);
                            }
                            if removed.len() > MAX_CHANGES {
                                return Err(Error::Limit);
                            }
                        }
                    }
                }
                Response::Fetch(_, attrs) => {
                    let (mut seq, mut flags) = (None, None);
                    for a in attrs {
                        match a {
                            Attr::ModSeq(n) => {
                                if *n == 0 || seq.replace(*n).is_some() {
                                    return Err(Error::Imap);
                                }
                            }
                            Attr::Flags(f) => {
                                let names = flag_names(f)?;
                                for name in &names {
                                    budget = budget
                                        .checked_sub(name.len().saturating_add(32))
                                        .ok_or(Error::Limit)?;
                                }
                                if flags.replace(names).is_some() {
                                    return Err(Error::Imap);
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(uid) = fetched_uid(attrs)?
                        && uid < next
                        && (uid >= old.next || old.highest.is_some())
                    {
                        if highest.is_some() && seq.is_none() {
                            return Err(Error::Imap);
                        }
                        // A UID can vanish while this command is in flight.
                        // A removal always wins over a stale flags response.
                        updates.insert(
                            uid,
                            Update {
                                uid,
                                flags: flags.ok_or(Error::Imap)?,
                                mod_seq: seq.map(|n| n.to_string()),
                            },
                        );
                        if updates.len() > MAX_CHANGES {
                            return Err(Error::Limit);
                        }
                    }
                }
                _ => {}
            }
            Ok(())
        })
        .await?;
        for (uid, update) in updates {
            if delta
                .removed_uids
                .as_ref()
                .is_some_and(|s| s.contains(&uid))
            {
                continue;
            }
            if uid >= old.next {
                delta.new_messages.push(update);
            } else if let Some(changed) = &mut delta.changed_messages {
                changed.push(update);
            }
        }
        // An arrival already removed before this poll was never observable
        // in the previous state. Omit it from both lists.
        if let Some(removed) = &mut delta.removed_uids {
            removed.retain(|uid| *uid < old.next);
        }
        Ok(delta)
    }
}
