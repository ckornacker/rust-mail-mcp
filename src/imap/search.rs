mod conversation;
mod pages;
mod results;
#[cfg(test)]
mod tests;
pub use results::*;

use super::{
    Imap, fetched_uid, flag_names, folders::FolderError, internal_date, parts::FetchKind, uid_set,
};
use crate::{
    domain::{FolderName, MessageRef},
    error::{Error, Result, check},
    mail::{self, Render, Search, Summary, bare},
};
use chrono::{DateTime, Utc};
use imap_proto::{AttributeValue as Attr, MailboxDatum, MessageSection, Response, SectionPath};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};

const MAX_RESULTS: usize = 1_000_000;
const MAX_DATA: usize = 32 * 1024 * 1024;

#[rustfmt::skip]
fn summary_fields(include_size: bool) -> &'static str {
    if include_size {
        "UID FLAGS INTERNALDATE RFC822.SIZE BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT MESSAGE-ID IN-REPLY-TO)]"
    } else {
        "UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT MESSAGE-ID IN-REPLY-TO)]"
    }
}

struct Row<'a> {
    uid: u32,
    flags: Vec<String>,
    size: Option<u32>,
    date: Option<DateTime<Utc>>,
    day: Option<chrono::NaiveDate>,
    data: &'a [u8],
}

#[derive(Default)]
struct Matches {
    messages: Vec<Summary>,
    total: usize,
    bytes: usize,
}
impl Matches {
    fn add(&mut self, m: Summary, limit: usize) -> Result<()> {
        self.bytes = self.bytes.saturating_add(m.retained_bytes());
        if self.bytes > MAX_DATA {
            return Err(Error::Limit);
        }
        self.total = self.total.saturating_add(1);
        self.messages.push(m);
        if self.messages.len() >= limit.saturating_mul(2) {
            self.sort(limit);
        }
        Ok(())
    }
    fn sort(&mut self, limit: usize) {
        self.messages
            .sort_unstable_by_key(|m| std::cmp::Reverse((m.date, m.uid)));
        self.messages.truncate(limit);
        self.bytes = self
            .messages
            .iter()
            .map(Summary::retained_bytes)
            .fold(0, usize::saturating_add);
    }
}

impl Imap {
    async fn fetch(
        &mut self,
        set: &str,
        by_uid: bool,
        fields: &str,
        mut visit: impl FnMut(Row<'_>) -> Result<()>,
    ) -> Result<()> {
        let prefix = if by_uid { "UID " } else { "" };
        self.command(&format!("{prefix}FETCH {set} ({fields})"), |response| {
            if let Response::Fetch(_, attrs) = response {
                let (mut date, mut day, mut data, mut size) = (None, None, None, None);
                let mut flags = Vec::new();
                for a in attrs {
                    match a {
                        Attr::Rfc822Size(n) => size = Some(*n),
                        Attr::Flags(f) => flags = flag_names(f)?,
                        Attr::InternalDate(s) => {
                            let stamp = internal_date(s);
                            day = stamp.map(|x| x.date_naive());
                            date = stamp.map(|x| x.to_utc());
                        }
                        Attr::BodySection {
                            section,
                            index: None,
                            data: Some(b),
                        } => {
                            let expected = fields
                                .contains("HEADER")
                                .then_some(SectionPath::Full(MessageSection::Header));
                            if *section != expected || data.replace(b.as_ref()).is_some() {
                                return Err(Error::Imap);
                            }
                        }
                        Attr::BodySection { .. } | Attr::Rfc822(_) | Attr::Rfc822Header(_) => {
                            return Err(Error::Imap);
                        }
                        _ => {}
                    }
                }
                // Ignore unsolicited FLAGS updates interleaved with our FETCH.
                if let (Some(uid), Some(data)) = (fetched_uid(attrs)?, data) {
                    let limit = if fields.contains("HEADER") {
                        256 * 1024
                    } else {
                        MAX_DATA
                    };
                    if data.len() > limit {
                        return Err(Error::Limit);
                    }
                    visit(Row {
                        uid,
                        flags,
                        size,
                        date,
                        day,
                        data,
                    })?;
                }
            }
            Ok(())
        })
        .await
    }
    pub async fn source(&mut self, source: &MessageRef, headers_only: bool) -> Result<Vec<u8>> {
        self.select_target(&source.mailbox).await?;
        let uid = source.uid.get();
        let mut raw = None;
        self.fetch(
            &uid.to_string(),
            true,
            if headers_only {
                "UID FLAGS BODY.PEEK[HEADER]"
            } else {
                "UID FLAGS BODY.PEEK[]"
            },
            |r| {
                if r.uid == uid && !r.data.is_empty() && raw.replace(r.data.to_vec()).is_some() {
                    return Err(Error::Imap);
                }
                Ok(())
            },
        )
        .await?;
        raw.ok_or(Error::Invalid(
            "Message not found. Check the folder and UID",
        ))
    }
    async fn search_uids(&mut self, query: &str) -> Result<Vec<u32>> {
        let mut ids = vec![];
        let mut received = false;
        self.command(&format!("UID SEARCH {query}"), |r| {
            if let Response::MailboxData(MailboxDatum::Search(found)) = r {
                received = true;
                if ids.len().saturating_add(found.len()) > MAX_RESULTS || found.contains(&0) {
                    return Err(Error::Limit);
                }
                ids.extend_from_slice(found);
            }
            Ok(())
        })
        .await?;
        if !received {
            return Err(Error::Refused);
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }
    /// `None` means SEARCH does not work in this folder. Some servers refuse it.
    /// Strato can return an empty result for every query, including ALL.
    async fn working_search(&mut self, query: &str, nonempty: bool) -> Result<Option<Vec<u32>>> {
        let uids = match self.search_uids(query).await {
            Err(Error::Refused) => return Ok(None),
            result => result?,
        };
        if !uids.is_empty() || !nonempty {
            return Ok(Some(uids));
        }
        // The first sequence number has to match in a nonempty folder.
        let works = query != "ALL"
            && match self.search_uids("1").await {
                Err(Error::Refused) => false,
                result => !result?.is_empty(),
            };
        Ok(works.then_some(uids))
    }
    async fn scan(
        &mut self,
        folder: &str,
        q: &Search,
        query: &str,
        limit: usize,
        exact: bool,
    ) -> Result<Matches> {
        let selected = self.select(folder).await?;
        let mut result = Matches::default();
        if selected.count == Some(0) {
            return Ok(result);
        }
        if q.count_only
            && query == "ALL"
            && let Some(n) = selected.count
        {
            result.total = usize::try_from(n).map_err(|_| Error::Limit)?;
            return Ok(result);
        }
        let mut local = false;
        let mut uids = vec![];
        let sequence = if q.latest
            && let Some(n) = selected.count
        {
            let start = n
                .saturating_sub(u32::try_from(limit).map_err(|_| Error::Limit)?)
                .saturating_add(1);
            Some(format!("{start}:*"))
        } else if query == "ALL" && !q.latest && !q.count_only {
            // An unfiltered search needs every header for the final date
            // ordering. Avoid collecting and retransmitting every UID.
            Some("1:*".to_owned())
        } else if let Some(found) = self.working_search(query, selected.count.is_some()).await? {
            if q.count_only {
                result.total = found.len();
                return Ok(result);
            }
            uids = found;
            if q.latest {
                uids.drain(..uids.len().saturating_sub(limit));
            }
            None
        } else {
            if q.count_only || !q.filters.keys()?.is_empty() {
                return Err(Error::Unsupported(
                    "Server search failed. Cannot evaluate this query safely with headers alone",
                ));
            }
            local = true;
            Some("1:*".to_owned())
        };
        // Keep only the current command string, even with a million hits.
        let sets = sequence.into_iter().map(|set| Ok((set, None))).chain(
            uids.chunks(500)
                .map(|part| uid_set(part).map(|set| (set, Some(part)))),
        );
        let fields = summary_fields(q.include_size);
        let parser = mail::parser();
        // Headers that match locally but still need their body checked.
        let mut unverified = vec![];
        let mut unverified_bytes = 0usize;
        for set in sets {
            let (set, chunk) = set?;
            self.fetch(&set, chunk.is_some(), fields, |r| {
                if chunk.is_some_and(|uids| uids.binary_search(&r.uid).is_err()) {
                    return Ok(());
                }
                let Some(msg) = parser.parse_headers(r.data) else {
                    return Ok(());
                };
                let mut m = Summary::new(&msg, r.uid, r.flags, r.date);
                m.internal_day = r.day;
                m.uid_validity = selected.validity;
                if q.include_size {
                    m.size = Some(r.size.ok_or(Error::Imap)?);
                }
                let same_id = |id: &String| bare(&m.message_id).eq_ignore_ascii_case(bare(id));
                if (local && !q.matches(&m))
                    || (exact && !q.message_id.as_ref().is_some_and(same_id))
                {
                    return Ok(());
                }
                if q.search_all_folders {
                    m.folder = Some(folder.to_owned());
                }
                if !local || q.body.is_none() {
                    return result.add(m, limit);
                }
                unverified_bytes = unverified_bytes.saturating_add(m.retained_bytes());
                check(
                    unverified.len() < 2000 && unverified_bytes <= MAX_DATA,
                    "Broken server SEARCH. Narrow body search to 2000 candidates or fewer",
                )?;
                unverified.push(m);
                Ok(())
            })
            .await?;
        }
        if let Some(needle) = &q.body {
            for m in self.match_bodies(unverified, needle).await? {
                result.add(m, limit)?;
            }
        }
        result.sort(limit);
        Ok(result)
    }
    async fn match_bodies(&mut self, messages: Vec<Summary>, needle: &str) -> Result<Vec<Summary>> {
        let mut matched = Vec::new();
        let mut messages = messages.into_iter();
        loop {
            let batch: Vec<_> = messages.by_ref().take(8).collect();
            if batch.is_empty() {
                return Ok(matched);
            }
            let uids: Vec<_> = batch.iter().map(|m| m.uid).collect();
            let mut sections = self.inventories(&uids, false).await?;
            self.fetch_parts(&mut sections, FetchKind::Match).await?;
            let needle = needle.to_owned();
            let found = self
                .cpu
                .run(move || {
                    let mut found = Vec::new();
                    for m in batch {
                        let message = sections.get(&m.uid).ok_or(Error::Imap)?;
                        if message.contains(&needle)? {
                            found.push(m);
                        }
                    }
                    Ok(found)
                })
                .await?;
            matched.extend(found);
        }
    }
    async fn render_matches(
        &mut self,
        messages: Vec<Summary>,
        options: &Render,
    ) -> Result<Vec<Hit>> {
        if !options.include_body && options.preview.is_none() && !options.metadata {
            return Ok(messages.into_iter().map(Hit::from).collect());
        }
        let mut output = Vec::with_capacity(messages.len());
        let mut budget = MAX_DATA;
        let mut messages = messages.into_iter();
        loop {
            let chunk: Vec<_> = messages.by_ref().take(8).collect();
            if chunk.is_empty() {
                break;
            }
            let ids = chunk.iter().map(|m| m.uid).collect::<Vec<_>>();
            let mut items = self.inventories(&ids, false).await?;
            if options.include_body {
                self.fetch_parts(&mut items, FetchKind::Body(options))
                    .await?;
            } else if options.preview.is_some() {
                self.fetch_parts(&mut items, FetchKind::Preview).await?;
            }
            let opts = options.clone();
            let hits = self
                .cpu
                .run(move || {
                    chunk
                        .into_iter()
                        .map(|m| {
                            let item = items.remove(&m.uid);
                            Hit::with_details(m, item, &opts)
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .await?;
            for hit in hits {
                budget = budget
                    .checked_sub(hit.retained_bytes())
                    .ok_or(Error::Limit)?;
                output.push(hit);
            }
        }
        Ok(output)
    }
    pub async fn search(
        &mut self,
        tokens: &crate::store::Vault,
        folder: &str,
        q: &Search,
        render: &Render,
    ) -> Result<SearchResult> {
        if let Some(order) = q.order {
            return self.page(folder, q, order, render, tokens).await;
        }
        let query = q.query()?;
        let limit = q.limit.unwrap_or(if q.latest { 10 } else { 50 });
        if !q.search_all_folders {
            let found = self.scan(folder, q, &query, limit, false).await?;
            if q.count_only {
                return Ok(SearchResult::Count {
                    count: found.total,
                    folders_searched: None,
                    folders_errored: vec![],
                });
            }
            let messages = self.render_matches(found.messages, render).await?;
            return Ok(SearchResult::Messages {
                page: None,
                returned: messages.len(),
                messages,
                total_found: (!q.latest).then_some(found.total),
                folders_searched: None,
                folders_errored: vec![],
            });
        }
        let mut found = Matches::default();
        let mut searched = vec![];
        let mut errors = vec![];
        for f in self
            .visible_folders()
            .await?
            .into_iter()
            .filter(|f| f.searchable(q))
        {
            match self.scan(&f.name, q, &query, limit, false).await {
                Ok(mut part) => {
                    searched.push(f.name);
                    found.total = found.total.saturating_add(part.total);
                    found.messages.append(&mut part.messages);
                    found.sort(limit);
                    if found.bytes > MAX_DATA {
                        return Err(Error::Limit);
                    }
                }
                Err(Error::Refused) => errors.push(FolderError {
                    folder: f.name,
                    error: "Folder or search refused",
                }),
                Err(e) => return Err(e),
            }
        }
        if q.count_only {
            return Ok(SearchResult::Count {
                count: found.total,
                folders_searched: Some(searched),
                folders_errored: errors,
            });
        }
        Ok(SearchResult::Messages {
            page: None,
            returned: found.messages.len(),
            messages: found.messages.into_iter().map(Hit::from).collect(),
            total_found: Some(found.total),
            folders_searched: Some(searched),
            folders_errored: errors,
        })
    }
    pub async fn locate(&mut self, id: String, folders: Vec<FolderName>) -> Result<Location> {
        let mut order: Vec<_> = folders.into_iter().map(FolderName::into_string).collect();
        if order.is_empty() {
            let mut folders = self.visible_folders().await?;
            let all = folders.iter().any(|f| f.has("\\All"));
            folders.retain(|f| {
                f.selectable() && (!all || f.has("\\All") || f.has("\\Trash") || f.has("\\Junk"))
            });
            folders.sort_by_key(|f| {
                if f.has("\\All") || f.name.eq_ignore_ascii_case("INBOX") {
                    0
                } else if f.has("\\Archive") || f.has("\\Trash") {
                    1
                } else if f.has("\\Sent") {
                    2
                } else {
                    3
                }
            });
            order = folders.into_iter().map(|f| f.name).collect();
        }
        let q = Search {
            message_id: Some(id),
            ..Default::default()
        };
        let query = q.query()?;
        let mut searched = vec![];
        let mut errors = vec![];
        for folder in order.into_iter().take(25) {
            searched.push(folder.clone());
            match self.scan(&folder, &q, &query, 1, true).await {
                Ok(result) => {
                    if let Some(mut message) = result.messages.into_iter().next() {
                        message.folder = Some(folder);
                        return Ok(Location {
                            found: true,
                            message: Some(message),
                            folders_searched: searched,
                            folders_errored: None,
                        });
                    }
                }
                Err(Error::Refused) => errors.push(folder),
                Err(e) => return Err(e),
            }
        }
        Ok(Location {
            found: false,
            message: None,
            folders_searched: searched,
            folders_errored: Some(errors),
        })
    }
    pub async fn thread(
        &mut self,
        source: FolderName,
        target: FolderName,
        include_refs: bool,
        render: &Render,
    ) -> Result<Thread> {
        let parser = mail::parser();
        let mut wanted = HashSet::new();
        let mut uids = BTreeSet::new();
        let mut size = 0usize;
        // Two header streams replace O(threads) round trips and also work
        // when SEARCH lies. Match whole tokens, not arbitrary substrings.
        if self.select(source.as_str()).await?.count != Some(0) {
            self.fetch(
                "1:*",
                false,
                "UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID)]",
                |r| {
                    if let Some(m) = parser.parse_headers(r.data)
                        && let Some(id) = m.message_id()
                    {
                        size = size.saturating_add(id.len());
                        if size > MAX_DATA || wanted.len() >= MAX_RESULTS {
                            return Err(Error::Limit);
                        }
                        wanted.insert(bare(id).to_ascii_lowercase());
                    }
                    Ok(())
                },
            )
            .await?;
        }
        let mut messages = vec![];
        let selected = if wanted.is_empty() {
            None
        } else {
            Some(self.select(target.as_str()).await?)
        };
        let uid_validity = selected.as_ref().and_then(|s| s.validity);
        if selected.is_some_and(|s| s.count != Some(0)) {
            let fields = if render.include_body {
                "UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS (DATE FROM TO SUBJECT MESSAGE-ID IN-REPLY-TO REFERENCES)]"
            } else {
                "UID BODY.PEEK[HEADER.FIELDS (IN-REPLY-TO REFERENCES)]"
            };
            self.fetch("1:*", false, fields, |r| {
                if let Some(m) = parser.parse_headers(r.data) {
                    let mut ids = mail::ids(m.in_reply_to());
                    if include_refs {
                        ids.extend(mail::ids(m.references()));
                    }
                    if ids
                        .iter()
                        .any(|id| wanted.contains(&bare(id).to_ascii_lowercase()))
                        && uids.insert(r.uid)
                    {
                        if uids.len() > MAX_RESULTS {
                            return Err(Error::Limit);
                        }
                        if render.include_body {
                            if messages.len() >= 1000 {
                                return Err(Error::Limit);
                            }
                            let mut message = Summary::new(&m, r.uid, r.flags, r.date);
                            message.uid_validity = uid_validity;
                            size = size.saturating_add(message.retained_bytes());
                            if size > MAX_DATA {
                                return Err(Error::Limit);
                            }
                            messages.push(message);
                        }
                    }
                }
                Ok(())
            })
            .await?;
        }
        let messages = self.render_matches(messages, render).await?;
        Ok(Thread {
            success: true,
            source_folder: source.into_string(),
            search_folder: target.into_string(),
            source_message_id_count: wanted.len(),
            thread_message_count: uids.len(),
            uids,
            uid_validity,
            messages,
        })
    }
}
