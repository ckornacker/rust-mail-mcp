use super::{Imap, mailbox, utf7};
use crate::{
    domain::FolderName,
    error::{Error, Result, check, line},
    mail::{Search, custom_keywords},
};
use imap_proto::{MailboxDatum, NameAttribute, Response, StatusAttribute};
use serde::Serialize;
use std::collections::BTreeMap;

const SENT: &[&str] = &[
    "Sent Messages",
    "Sent",
    "INBOX.Sent",
    "Sent Items",
    "Sent Mail",
    "[Gmail]/Sent Mail",
    "Éléments envoyés",
    "Eléments envoyés",
    "Messages envoyés",
    "Gesendet",
    "Gesendete Elemente",
    "Gesendete Objekte",
    "[Gmail]/Gesendet",
    "Enviados",
    "Elementos enviados",
    "Itens Enviados",
    "Inviati",
    "Posta inviata",
    "Verzonden",
    "Verzonden items",
];
const DRAFTS: &[&str] = &[
    "Drafts",
    "Draft",
    "INBOX.Drafts",
    "INBOX.Draft",
    "[Gmail]/Drafts",
    "Brouillons",
    "Entwürfe",
    "Borradores",
    "Rascunhos",
    "Bozze",
    "Concepten",
];
const TRASH: &[&str] = &[
    "Trash",
    "[Gmail]/Trash",
    "Deleted Items",
    "Deleted Messages",
    "Éléments supprimés",
    "Eléments supprimés",
    "Elementos eliminados",
    "Gelöschte Elemente",
    "Elementi eliminati",
    "Papierkorb",
    "Papelera",
    "Corbeille",
    "INBOX.Trash",
    "Bin",
    "Deleted",
];
const JUNK: &[&str] = &["spam", "junk", "junk email", "junk e-mail", "bulk mail"];
const SPECIAL_USE: &[&str] = &[
    "\\Sent",
    "\\Trash",
    "\\All",
    "\\Drafts",
    "\\Archive",
    "\\Junk",
    "\\Flagged",
];

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub name: String,
    delimiter: Option<String>,
    attributes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    special_use: Option<String>,
    has_children: bool,
}
impl Folder {
    pub fn has(&self, flag: &str) -> bool {
        self.attributes.iter().any(|a| a.eq_ignore_ascii_case(flag))
    }
    pub fn selectable(&self) -> bool {
        !self.has("\\Noselect") && !self.has("\\NonExistent")
    }
    pub(super) fn searchable(&self, q: &Search) -> bool {
        let leaf = self
            .name
            .rsplit(
                self.delimiter
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("/"),
            )
            .next()
            .unwrap_or(&self.name);
        let matches = |role: &str, names: &[&str]| {
            self.has(role)
                || names
                    .iter()
                    .any(|n| n.eq_ignore_ascii_case(leaf) || n.eq_ignore_ascii_case(&self.name))
        };
        self.selectable()
            && !leaf.eq_ignore_ascii_case("blocked")
            && (q.include_trash || !matches("\\Trash", TRASH))
            && (q.include_spam || !matches("\\Junk", JUNK))
            && (q.include_drafts || !matches("\\Drafts", DRAFTS))
    }
}
pub(super) fn special(folders: &[Folder], role: &str) -> Option<String> {
    let names = match role {
        "\\Sent" => SENT,
        "\\Drafts" => DRAFTS,
        "\\Trash" => TRASH,
        _ => &[],
    };
    folders
        .iter()
        .find(|f| f.selectable() && f.has(role))
        .or_else(|| {
            names.iter().find_map(|n| {
                folders
                    .iter()
                    .find(|f| f.selectable() && n.to_lowercase() == f.name.to_lowercase())
            })
        })
        .map(|f| f.name.clone())
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderStatus {
    folder: String,
    messages: Messages,
    uid_validity: Option<u32>,
    uid_next: Option<u32>,
    flags: Vec<String>,
    permanent_flags: Vec<String>,
    custom_keywords: Vec<String>,
}
#[derive(Serialize)]
struct Messages {
    total: Option<u32>,
    new: Option<u32>,
    unseen: Option<u32>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Unread {
    by_folder: BTreeMap<String, u32>,
    total_unread: u64,
    folders_errored: Vec<FolderError>,
}
#[derive(Serialize)]
pub struct FolderError {
    pub(super) folder: String,
    pub(super) error: &'static str,
}
#[derive(Default)]
struct Counts {
    total: Option<u32>,
    recent: Option<u32>,
    unseen: Option<u32>,
    validity: Option<u32>,
    next: Option<u32>,
}

impl Imap {
    pub async fn folders(&mut self) -> Result<Vec<Folder>> {
        Ok(self.list(r#"LIST "" "*""#).await?.0)
    }
    /// The folders to report or search without the caller naming them.
    pub async fn visible_folders(&mut self) -> Result<Vec<Folder>> {
        let mut folders = self.folders().await?;
        folders.retain(|f| self.visible(&f.name));
        Ok(folders)
    }
    fn visible(&self, folder: &str) -> bool {
        // INBOX is the only name which IMAP compares without regard to case.
        !self.hidden_folders.iter().any(|hidden| {
            hidden == folder
                || (hidden.eq_ignore_ascii_case("INBOX") && folder.eq_ignore_ascii_case("INBOX"))
        })
    }
    /// List folders with the unread counts of those the server reports in the same reply.
    async fn folders_with_unread(&mut self) -> Result<(Vec<Folder>, BTreeMap<String, u32>)> {
        if self.features(None).await?.list_status {
            let listed = self.list(r#"LIST "" "*" RETURN (STATUS (UNSEEN))"#).await;
            if !matches!(listed, Err(Error::Refused)) {
                return listed;
            }
        }
        Ok((self.folders().await?, BTreeMap::new()))
    }
    async fn list(&mut self, command: &str) -> Result<(Vec<Folder>, BTreeMap<String, u32>)> {
        let mut folders = vec![];
        let mut unread = BTreeMap::new();
        let mut size = 0usize;
        self.command(command, |r| {
            match r {
                Response::MailboxData(MailboxDatum::Status { mailbox, status }) => {
                    let name = utf7::decode(mailbox)?;
                    size = size.saturating_add(line(&name)?.len());
                    for attribute in status {
                        if let StatusAttribute::Unseen(n) = attribute {
                            unread.insert(name.clone(), *n);
                        }
                    }
                }
                Response::MailboxData(MailboxDatum::List(data)) => {
                    let name = utf7::decode(&data.name)?;
                    let attributes: Vec<String> = data
                        .name_attributes
                        .iter()
                        .map(|a| match a {
                            NameAttribute::Extension(v) => v.to_string(),
                            // Every other variant is named after its attribute.
                            known => format!("\\{known:?}"),
                        })
                        .collect();
                    size = attributes
                        .iter()
                        .map(String::len)
                        .fold(size, usize::saturating_add)
                        .saturating_add(line(&name)?.len());
                    folders.push(Folder {
                        name,
                        delimiter: data.delimiter.as_deref().map(str::to_owned),
                        special_use: attributes
                            .iter()
                            .find(|a| SPECIAL_USE.contains(&a.as_str()))
                            .cloned(),
                        has_children: attributes
                            .iter()
                            .any(|a| a.eq_ignore_ascii_case("\\HasChildren")),
                        attributes,
                    });
                }
                _ => {}
            }
            if size > 2_000_000 || folders.len() > 10_000 || unread.len() > 10_000 {
                return Err(Error::Limit);
            }
            Ok(())
        })
        .await?;
        Ok((folders, unread))
    }
    async fn counts(&mut self, folder: &str, fields: &str) -> Result<Counts> {
        let mut result = Counts::default();
        self.command(&format!("STATUS {} ({fields})", mailbox(folder)?), |r| {
            if let Response::MailboxData(MailboxDatum::Status { status, .. }) = r {
                for attr in status {
                    match attr {
                        StatusAttribute::Messages(n) => result.total = Some(*n),
                        StatusAttribute::Recent(n) => result.recent = Some(*n),
                        StatusAttribute::Unseen(n) => result.unseen = Some(*n),
                        StatusAttribute::UidValidity(n) => result.validity = Some(*n),
                        StatusAttribute::UidNext(n) => result.next = Some(*n),
                        _ => {}
                    }
                }
            }
            Ok(())
        })
        .await?;
        Ok(result)
    }
    pub async fn status(&mut self, folder: &str) -> Result<FolderStatus> {
        let c = self
            .counts(folder, "MESSAGES RECENT UNSEEN UIDVALIDITY UIDNEXT")
            .await?;
        let selected = self.select(folder).await?;
        if let (Some(a), Some(b)) = (c.validity, selected.validity)
            && a != b
        {
            return Err(Error::StaleMailbox);
        }
        Ok(FolderStatus {
            folder: folder.to_owned(),
            messages: Messages {
                total: c.total,
                new: c.recent,
                unseen: c.unseen,
            },
            uid_validity: selected.validity.or(c.validity),
            uid_next: c.next,
            custom_keywords: custom_keywords(&selected.flags),
            flags: selected.flags,
            permanent_flags: selected.permanent_flags,
        })
    }
    pub async fn unread(&mut self, folders: Option<Vec<FolderName>>) -> Result<Unread> {
        let (names, known): (Vec<_>, _) = match folders {
            Some(names) => (
                names.into_iter().map(FolderName::into_string).collect(),
                BTreeMap::new(),
            ),
            None => {
                let (folders, unread) = self.folders_with_unread().await?;
                let counted = folders
                    .into_iter()
                    .filter(|f| f.selectable() && self.visible(&f.name));
                (counted.map(|f| f.name).collect(), unread)
            }
        };
        let mut by_folder = BTreeMap::new();
        let mut folders_errored = vec![];
        for name in names {
            if by_folder.contains_key(&name) {
                continue;
            }
            let count = match known.get(&name) {
                Some(n) => Some(*n),
                None => match self.counts(&name, "UNSEEN").await {
                    Ok(counts) => counts.unseen,
                    Err(Error::Refused) => None,
                    Err(e) => return Err(e),
                },
            };
            if count.is_none() {
                folders_errored.push(FolderError {
                    folder: name.clone(),
                    error: "UNSEEN unavailable",
                });
            }
            by_folder.insert(name, count.unwrap_or(0));
        }
        Ok(Unread {
            total_unread: by_folder.values().copied().map(u64::from).sum(),
            by_folder,
            folders_errored,
        })
    }
    pub async fn create(&mut self, folder: &str) -> Result<bool> {
        let cmd = format!("CREATE {}", mailbox(folder)?);
        if self.folders().await?.iter().any(|f| f.name == folder) {
            return Ok(false);
        }
        match self.session.run_command_and_check_ok(cmd).await {
            Ok(()) => Ok(true),
            Err(async_imap::error::Error::No(msg))
                if ["alreadyexists", "already exists"]
                    .iter()
                    .any(|s| msg.to_lowercase().contains(s)) =>
            {
                Ok(false)
            }
            Err(e) => Err(e.into()),
        }
    }
    pub async fn target(&mut self, folder: Option<&str>, role: &str) -> Result<String> {
        if let Some(name) = folder {
            return Ok(line(name)?.to_owned());
        }
        special(&self.folders().await?, role).ok_or(Error::Invalid(
            "No matching special-use folder. Check imap_list_folders and configure an override",
        ))
    }
    pub async fn append(&mut self, folder: &str, raw: &[u8], draft: bool) -> Result<()> {
        check(!raw.is_empty(), "Cannot append an empty message")?;
        self.session.get_mut().set_limit(256 * 1024);
        self.session
            .append(
                utf7::encode(line(folder)?),
                Some(if draft {
                    "(\\Draft \\Seen)"
                } else {
                    "(\\Seen)"
                }),
                None,
                raw,
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sent_prefers_special_use_then_localized_names() {
        let mut folders = vec![
            Folder {
                name: "Sent".to_owned(),
                ..Default::default()
            },
            Folder {
                name: "Envoyés".to_owned(),
                attributes: vec!["\\sEnT".to_owned()],
                ..Default::default()
            },
        ];
        assert_eq!(special(&folders, "\\Sent").unwrap(), "Envoyés");
        folders[1].attributes.clear();
        folders[0].name = "Gesendete Objekte".into();
        assert_eq!(special(&folders, "\\Sent").unwrap(), "Gesendete Objekte");
    }

    #[test]
    fn cross_folder_search_recognizes_nested_drafts_and_always_skips_blocked() {
        let mut f = Folder {
            name: "Projects.Drafts".into(),
            delimiter: Some(".".into()),
            ..Default::default()
        };
        assert!(!f.searchable(&Search::default()));
        let q = Search {
            include_drafts: true,
            include_spam: true,
            include_trash: true,
            ..Default::default()
        };
        assert!(f.searchable(&q));
        f.name = "Projects.Blocked".into();
        assert!(!f.searchable(&q));
    }
}
