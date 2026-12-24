use super::*;
use crate::{
    domain::MailboxTarget,
    imap::Selected,
    mail::{Direction, Order},
    store::Vault,
};
use aws_lc_rs::digest::{SHA256, digest};
use serde::Deserialize;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    folder: String,
    validity: u32,
    order: Order,
    direction: Direction,
    query_hash: Vec<u8>,
    last: u32,
}

impl Order {
    fn key(self) -> Option<&'static str> {
        match self {
            Self::Uid => None,
            Self::Arrival => Some("ARRIVAL"),
            Self::Date => Some("DATE"),
            Self::Size => Some("SIZE"),
            Self::From => Some("FROM"),
            Self::To => Some("TO"),
            Self::Cc => Some("CC"),
            Self::Subject => Some("SUBJECT"),
        }
    }
}

impl Imap {
    async fn sorted(&mut self, query: &str, key: &str, direction: Direction) -> Result<Vec<u32>> {
        if !self.extensions().await?.iter().any(|c| c == "SORT") {
            return Err(Error::Unsupported(
                "Server lacks SORT. Use orderBy uid or omit orderBy",
            ));
        }
        let query = query.strip_prefix("CHARSET UTF-8 ").unwrap_or(query);
        let prefix = if direction == Direction::Desc {
            "REVERSE "
        } else {
            ""
        };
        let mut result = None;
        self.command(&format!("UID SORT ({prefix}{key}) UTF-8 {query}"), |r| {
            if let Response::MailboxData(MailboxDatum::Sort(ids)) = r {
                if ids.len() > MAX_RESULTS {
                    return Err(Error::Limit);
                }
                if ids.contains(&0)
                    || result.is_some()
                    || ids.iter().copied().collect::<HashSet<_>>().len() != ids.len()
                {
                    return Err(Error::Imap);
                }
                result = Some(ids.clone());
            }
            Ok(())
        })
        .await?;
        result.ok_or(Error::Imap)
    }

    pub(super) async fn summaries(
        &mut self,
        ids: &[u32],
        validity: Option<u32>,
        include_size: bool,
    ) -> Result<Vec<Summary>> {
        let fields = summary_fields(include_size);
        let mut found = HashMap::new();
        let mut budget = MAX_DATA;
        let parser = mail::parser();
        for group in ids.chunks(500) {
            let wanted = group.iter().copied().collect::<HashSet<_>>();
            self.fetch(&uid_set(group)?, true, fields, |r| {
                if !wanted.contains(&r.uid) {
                    return Ok(());
                }
                let msg = parser.parse_headers(r.data).ok_or(Error::Mime)?;
                let mut m = Summary::new(&msg, r.uid, r.flags, r.date);
                m.uid_validity = validity;
                if include_size {
                    m.size = Some(r.size.ok_or(Error::Imap)?);
                }
                budget = budget.checked_sub(m.retained_bytes()).ok_or(Error::Limit)?;
                if found.insert(r.uid, m).is_some() {
                    return Err(Error::Imap);
                }
                Ok(())
            })
            .await?;
        }
        Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
    }

    // Probe a narrow UID interval first on large mailboxes. Widen it
    // geometrically for sparse UIDs or rare matches. Every interval is
    // exclusive of the previous anchor, even when the anchor was expunged.
    async fn uid_page(
        &mut self,
        query: &str,
        selected: &Selected,
        direction: Direction,
        anchor: Option<u32>,
        limit: usize,
    ) -> Result<Vec<u32>> {
        let descending = direction == Direction::Desc;
        let (charset, criteria) = match query.strip_prefix("CHARSET UTF-8 ") {
            Some(s) => ("CHARSET UTF-8 ", s),
            None => ("", query),
        };
        let mut low = 1u32;
        let mut high = selected.next.map_or(u32::MAX, |n| n.saturating_sub(1));
        if let Some(last) = anchor {
            if descending {
                high = high.min(last.saturating_sub(1));
            } else {
                low = last.checked_add(1).ok_or(Error::StaleMailbox)?;
            }
        }
        let windowed = selected.count.is_some_and(|n| n > 4096) && selected.next.is_some();
        let mut width = if windowed { 4096 } else { u32::MAX };
        let mut page = Vec::new();
        while low <= high {
            let span = width.saturating_sub(1);
            let (start, end) = if descending {
                (low.max(high.saturating_sub(span)), high)
            } else {
                (low, high.min(low.saturating_add(span)))
            };
            let search = if !windowed && anchor.is_none() {
                query.to_owned()
            } else {
                format!("{charset}UID {start}:{end} {criteria}")
            };
            let mut ids = self.search_uids(&search).await?;
            // Mail that arrived after SELECT belongs to a later page or search.
            ids.retain(|id| (start..=end).contains(id));
            if descending {
                ids.reverse();
            }
            page.extend(
                ids.into_iter()
                    .take(limit.saturating_add(1).saturating_sub(page.len())),
            );
            if page.len() > limit || (start == low && end == high) {
                break;
            }
            if descending {
                high = start.saturating_sub(1);
            } else {
                low = end.checked_add(1).ok_or(Error::Limit)?;
            }
            width = width.saturating_mul(16);
        }
        Ok(page)
    }

    pub(super) async fn page(
        &mut self,
        folder: &str,
        q: &Search,
        order: Order,
        render: &Render,
        tokens: &Vault,
    ) -> Result<SearchResult> {
        let query = q.query()?;
        // A fixed-size fingerprint keeps cursors short even for long, escaped
        // search terms. The per-account vault authenticates the whole cursor.
        let query_hash = digest(&SHA256, query.as_bytes());

        let cursor: Option<Cursor> = q.cursor.as_deref().map(|s| tokens.decode(s)).transpose()?;
        if let Some(c) = &cursor {
            check(
                c.folder == folder
                    && c.query_hash == query_hash.as_ref()
                    && c.order == order
                    && c.direction == q.direction,
                "Cursor belongs to another folder, ordering or search",
            )?;
        }
        let selected = self.select(folder).await?;
        let validity = selected.validity.ok_or(Error::StaleMailbox)?;
        if cursor.as_ref().is_some_and(|c| c.validity != validity) {
            return Err(Error::StaleMailbox);
        }
        let limit = q.limit.unwrap_or(50);
        let mut ids = if selected.count == Some(0) {
            vec![]
        } else if let Some(key) = order.key() {
            self.sorted(&query, key, q.direction).await?
        } else {
            self.uid_page(
                &query,
                &selected,
                q.direction,
                cursor.as_ref().map(|c| c.last),
                limit,
            )
            .await?
        };
        if ids.is_empty()
            && selected.count.is_some_and(|n| n > 0)
            && self.search_uids("1").await?.is_empty()
        {
            return Err(Error::Unsupported(
                "Server returned inconsistent search results. Retry without ordering",
            ));
        }
        if order != Order::Uid
            && let Some(c) = cursor
        {
            let pos = ids.iter().position(|n| *n == c.last).ok_or(Error::Invalid(
                "Page anchor no longer matches. Restart search",
            ))?;
            ids.drain(..=pos);
        }
        let has_more = ids.len() > limit;
        ids.truncate(limit);
        let next_cursor = if has_more {
            Some(tokens.token(&Cursor {
                folder: folder.into(),
                validity,
                order,
                direction: q.direction,
                query_hash: query_hash.as_ref().to_vec(),
                last: *ids.last().ok_or(Error::Imap)?,
            })?)
        } else {
            None
        };
        let rows = self
            .summaries(&ids, Some(validity), render.include_size)
            .await?;
        let messages = self.render_matches(rows, render).await?;
        Ok(SearchResult::Messages {
            page: Some(Page {
                has_more,
                next_cursor,
            }),
            returned: messages.len(),
            messages,
            total_found: None,
            folders_searched: None,
            folders_errored: vec![],
        })
    }

    pub async fn batch(
        &mut self,
        target: &MailboxTarget,
        ids: &[u32],
        render: &Render,
    ) -> Result<Batch> {
        let selected = self.select_target(target).await?;
        let rows = self
            .summaries(ids, selected.validity, render.include_size)
            .await?;
        let present = rows.iter().map(|m| m.uid).collect::<HashSet<_>>();
        let missing_uids = ids
            .iter()
            .copied()
            .filter(|n| !present.contains(n))
            .collect();
        let messages = self.render_matches(rows, render).await?;
        Ok(Batch {
            returned: messages.len(),
            messages,
            missing_uids,
        })
    }
}
