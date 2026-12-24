//! Build the connected component of a message using only threading headers.
//! Subject equality alone is never sufficient evidence of a shared thread.
use super::*;
use std::collections::VecDeque;

#[derive(Default)]
struct Links {
    ids: HashMap<u32, Vec<String>>,
    by_id: HashMap<String, Vec<u32>>,
    owners: HashMap<String, u32>,
    bytes: usize,
}
impl Links {
    fn insert(&mut self, uid: u32, msg: &mail_parser::Message<'_>) -> Result<()> {
        let own = msg
            .message_id()
            .map(|id| bare(id).to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let parents = mail::ids(msg.in_reply_to())
            .into_iter()
            .chain(mail::ids(msg.references()).into_iter().rev())
            .map(|s| bare(&s).to_ascii_lowercase())
            .filter(|s| !s.is_empty() && Some(s) != own.as_ref())
            .collect::<Vec<_>>();
        let mut keys = parents;
        if let Some(id) = own {
            self.owners.entry(id.clone()).or_insert(uid);
            keys.push(id);
        }
        self.bytes = self.bytes.saturating_add(128);
        for id in &keys {
            self.bytes = self
                .bytes
                .saturating_add(id.len().saturating_mul(3))
                .saturating_add(144);
            if self.bytes > MAX_DATA {
                return Err(Error::Limit);
            }
            self.by_id.entry(id.clone()).or_default().push(uid);
        }
        if self.bytes > MAX_DATA || self.ids.insert(uid, keys).is_some() {
            return Err(Error::Limit);
        }
        Ok(())
    }
    fn members(&mut self, seed: u32) -> Result<BTreeSet<u32>> {
        check(self.ids.contains_key(&seed), "Conversation message missing")?;
        let mut queue = VecDeque::from([seed]);
        let mut found = BTreeSet::from([seed]);
        while let Some(uid) = queue.pop_front() {
            for name in self.ids.get(&uid).into_iter().flatten() {
                for next in self.by_id.remove(name).into_iter().flatten() {
                    if found.insert(next) {
                        if found.len() > 1000 {
                            return Err(Error::Limit);
                        }
                        queue.push_back(next);
                    }
                }
            }
        }
        Ok(found)
    }
}
impl Imap {
    pub async fn conversation(&mut self, reference: &MessageRef, opts: &Render) -> Result<Batch> {
        let selected = self.select_target(&reference.mailbox).await?;
        check(selected.count != Some(0), "Conversation message missing")?;
        let mut links = Links::default();
        let parser = mail::parser();
        self.fetch(
            "1:*",
            false,
            "UID BODY.PEEK[HEADER.FIELDS (MESSAGE-ID IN-REPLY-TO REFERENCES)]",
            |r| {
                if let Some(msg) = parser.parse_headers(r.data) {
                    links.insert(r.uid, &msg)?;
                }
                Ok(())
            },
        )
        .await?;
        let ids = links
            .members(reference.uid.get())?
            .into_iter()
            .collect::<Vec<_>>();
        let mut rows = self
            .summaries(&ids, selected.validity, opts.include_size)
            .await?;
        rows.sort_unstable_by_key(|r| (r.date, r.uid));
        let present = rows.iter().map(|m| m.uid).collect::<HashSet<_>>();
        let missing_uids = ids.into_iter().filter(|n| !present.contains(n)).collect();
        let mut messages = self.render_matches(rows, opts).await?;
        for m in &mut messages {
            let uid = m.summary.uid;
            m.parent_uid = links
                .ids
                .get(&uid)
                .into_iter()
                .flatten()
                .filter_map(|s| links.owners.get(s))
                .copied()
                .find(|id| *id != uid && present.contains(id));
        }
        Ok(Batch {
            returned: messages.len(),
            messages,
            missing_uids,
        })
    }
}
