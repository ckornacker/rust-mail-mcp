use super::{Imap, fetched_uid, mailbox, uid_set};
use crate::{
    domain::{Destination, Flag, MailboxTarget, Selection},
    error::{Error, Result, check},
};
use imap_proto::{AttributeValue, Response, ResponseCode, rfc4315::UidSetMember};
use std::collections::{BTreeMap, HashSet};

fn expand(set: &[UidSetMember], limit: usize) -> Result<Vec<u32>> {
    let mut ids = Vec::new();
    for member in set {
        let range = match member {
            UidSetMember::Uid(n) => *n..=*n,
            UidSetMember::UidRange(range) => range.clone(),
        };
        if range.is_empty() {
            return Err(Error::CopyConfirmation);
        }
        for uid in range {
            if uid == 0 || ids.len() >= limit {
                return Err(Error::CopyConfirmation);
            }
            ids.push(uid);
        }
    }
    Ok(ids)
}
impl Imap {
    async fn flags_for(&mut self, ids: &[u32], flag: Option<(&str, bool)>) -> Result<HashSet<u32>> {
        let mut found = HashSet::new();
        let wanted: HashSet<_> = ids.iter().copied().collect();
        let cmd = format!("UID FETCH {} (UID FLAGS)", uid_set(ids)?);
        self.command(&cmd, |r| {
            let Response::Fetch(_, attrs) = r else {
                return Ok(());
            };
            let Some(uid) = fetched_uid(attrs)?.filter(|uid| wanted.contains(uid)) else {
                return Ok(());
            };
            let mut sets = attrs.iter().filter_map(|attr| match attr {
                AttributeValue::Flags(flags) => Some(flags),
                _ => None,
            });
            let Some(flags) = sets.next() else {
                return Ok(());
            };
            // Separate FETCH updates can supersede each other, but two FLAGS
            // in one response cannot safely confirm a change before EXPUNGE.
            if sets.next().is_some() {
                return Err(Error::Imap);
            }
            if flag.is_none_or(|(name, enabled)| {
                flags.iter().any(|f| f.eq_ignore_ascii_case(name)) == enabled
            }) {
                found.insert(uid);
            } else {
                found.remove(&uid);
            }
            Ok(())
        })
        .await?;
        Ok(found)
    }
    async fn store(&mut self, ids: &[u32], flag: &str, enabled: bool) -> Result<HashSet<u32>> {
        let op = if enabled { "+" } else { "-" };
        let cmd = format!("UID STORE {} {op}FLAGS.SILENT ({flag})", uid_set(ids)?);
        self.command(&cmd, |_| Ok(())).await?;
        self.flags_for(ids, Some((flag, enabled))).await
    }
    pub async fn change(
        &mut self,
        target: &MailboxTarget,
        selection: &Selection,
        flag: &Flag,
        state: bool,
    ) -> Result<HashSet<u32>> {
        let name = match flag {
            Flag::Read => "\\Seen",
            Flag::Starred => "\\Flagged",
            Flag::Keyword(s) => s.as_str(),
        };
        self.select_target(target).await?;
        let mut changed = HashSet::new();
        for group in selection.ids().chunks(500) {
            let ids: Vec<_> = group.iter().map(|n| n.get()).collect();
            match self.store(&ids, name, state).await {
                Ok(found) => changed.extend(found),
                Err(Error::Refused) if matches!(flag, Flag::Read) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(changed)
    }
    async fn transfer(&mut self, ids: &[u32], dest: Option<&str>) -> Result<BTreeMap<u32, u32>> {
        let caps = self.extensions().await?;
        let can_move = dest.is_some() && caps.iter().any(|s| s == "MOVE" || s == "IMAP4REV2");
        check(
            can_move || caps.iter().any(|s| s == "UIDPLUS" || s == "IMAP4REV2"),
            "Server lacks MOVE or UIDPLUS. Refusing unsafe expunge",
        )?;
        let set = uid_set(ids)?;
        let mut map = BTreeMap::new();
        if let Some(target) = dest {
            let command = if can_move { "MOVE" } else { "COPY" };
            self.command(&format!("UID {command} {set} {}", mailbox(target)?), |r| {
                let outcome = match r {
                    Response::Done { outcome, .. } | Response::Data { outcome, .. } => outcome,
                    _ => return Ok(()),
                };
                // Some UIDPLUS destinations legitimately omit COPYUID. A supplied
                // mapping, however, must confirm the complete, one-to-one copy.
                // imap-proto can expose an invalid response code as plain text.
                if outcome.information.as_deref().is_some_and(|s| {
                    s.trim_start()
                        .get(..8)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("[COPYUID"))
                }) {
                    return Err(Error::CopyConfirmation);
                }
                if let Some(ResponseCode::CopyUid(validity, src, dst)) = &outcome.code {
                    let from = expand(src, ids.len())?;
                    let to = expand(dst, ids.len())?;
                    if *validity == 0
                        || !map.is_empty()
                        || !matches!(
                            r,
                            Response::Done { .. }
                                | Response::Data {
                                    status: imap_proto::Status::Ok,
                                    ..
                                }
                        )
                        || from.len() != ids.len()
                        || to.len() != ids.len()
                        || to.iter().collect::<HashSet<_>>().len() != ids.len()
                    {
                        return Err(Error::CopyConfirmation);
                    }
                    map.extend(from.into_iter().zip(to));
                    if !ids.iter().all(|n| map.contains_key(n)) {
                        return Err(Error::CopyConfirmation);
                    }
                }
                Ok(())
            })
            .await?;
        }
        if !can_move {
            // Never use EXPUNGE or CLOSE. Other clients can have pending deletions.
            let marked = self.store(ids, "\\Deleted", true).await?;
            check(
                marked.len() == ids.len(),
                "Could not verify deletion flags. Check source and destination before retrying",
            )?;
            self.command(&format!("UID EXPUNGE {set}"), |_| Ok(()))
                .await?;
        }
        Ok(map)
    }
    pub async fn move_or_delete(
        &mut self,
        source: &MailboxTarget,
        selection: &Selection,
        dest: Destination,
    ) -> Result<Transfer> {
        let folder = source.folder.as_str();
        let (target, create, chunk_size, delete) = match dest {
            Destination::Folder { name, create } => {
                let name = name.into_string();
                check(
                    name != folder
                        && !(name.eq_ignore_ascii_case("INBOX")
                            && folder.eq_ignore_ascii_case("INBOX")),
                    "Choose a different destination folder",
                )?;
                (name, create, 500, false)
            }
            Destination::Trash { chunk_size } => {
                let name = self.target(None, "\\Trash").await?;
                (name, false, chunk_size.get().min(500), true)
            }
        };
        // Check the source generation before *any* side effect, even CREATE.
        self.select_target(source).await?;
        let created = create && self.create(&target).await?;
        let mut results = Vec::with_capacity(selection.ids().len());
        for group in selection.ids().chunks(chunk_size) {
            let chunk: Vec<_> = group.iter().map(|n| n.get()).collect();
            let found = self.flags_for(&chunk, None).await?;
            let ids: Vec<_> = chunk
                .iter()
                .copied()
                .filter(|n| found.contains(n))
                .collect();
            let mapping = if ids.is_empty() {
                Some(BTreeMap::new())
            } else {
                match self
                    .transfer(&ids, (folder != target).then_some(target.as_str()))
                    .await
                {
                    Ok(map) => Some(map),
                    Err(Error::Refused) => None,
                    Err(e) => return Err(e),
                }
            };
            for uid in chunk {
                let outcome = match &mapping {
                    _ if !found.contains(&uid) => Err(Failure::Missing),
                    None => Err(Failure::Refused),
                    Some(map) => Ok(map.get(&uid).copied()),
                };
                results.push((uid, outcome));
            }
        }
        Ok(Transfer {
            target,
            created,
            delete,
            results,
        })
    }
}
pub enum Failure {
    Missing,
    Refused,
}
pub struct Transfer {
    pub target: String,
    pub created: bool,
    pub delete: bool,
    pub results: Vec<(u32, std::result::Result<Option<u32>, Failure>)>,
}
