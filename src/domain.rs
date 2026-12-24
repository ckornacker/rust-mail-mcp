//! Validated mailbox targets. A selection cannot be empty or contain duplicate UIDs.
use crate::error::{Error, Result, check, line};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    num::{NonZeroU32, NonZeroUsize},
};

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String")]
pub struct FolderName(String);
impl TryFrom<String> for FolderName {
    type Error = Error;
    fn try_from(s: String) -> Result<Self> {
        line(&s)?;
        Ok(Self(s))
    }
}
impl Default for FolderName {
    fn default() -> Self {
        Self("INBOX".to_owned())
    }
}
impl FolderName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
    pub fn into_string(self) -> String {
        self.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct Uid(pub NonZeroU32);

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "Vec<Uid>")]
#[schemars(extend("minItems" = 1, "maxItems" = 5000, "uniqueItems" = true))]
pub struct Uids(Vec<Uid>);
impl TryFrom<Vec<Uid>> for Uids {
    type Error = Error;
    fn try_from(ids: Vec<Uid>) -> Result<Self> {
        check(
            (1..=5000).contains(&ids.len()),
            "Supply 1 to 5000 explicit UIDs",
        )?;
        let mut unique = HashSet::with_capacity(ids.len());
        check(ids.iter().all(|n| unique.insert(*n)), "UIDs must be unique")?;
        Ok(Self(ids))
    }
}
impl Uids {
    pub fn numbers(&self) -> Vec<u32> {
        self.0.iter().map(|n| n.get()).collect()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
}
impl Uid {
    pub fn get(self) -> u32 {
        self.0.get()
    }
}

pub enum Selection {
    One(Uid),
    Many(Uids),
}
impl Selection {
    pub fn ids(&self) -> &[Uid] {
        match self {
            Self::One(uid) => std::slice::from_ref(uid),
            Self::Many(ids) => &ids.0,
        }
    }
    pub fn is_batch(&self) -> bool {
        matches!(self, Self::Many(_))
    }
}

pub struct MailboxTarget {
    pub folder: FolderName,
    pub validity: Option<NonZeroU32>,
}

pub struct MessageRef {
    pub mailbox: MailboxTarget,
    pub uid: Uid,
}

// An IMAP atom that cannot be mistaken for a system flag.
#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String")]
pub struct Keyword(String);
impl TryFrom<String> for Keyword {
    type Error = Error;
    fn try_from(value: String) -> Result<Self> {
        check(
            value.len() <= 128
                && !value.is_empty()
                && value
                    .bytes()
                    .all(|c| c.is_ascii_graphic() && !b"\\(){%*\"]".contains(&c)),
            "Use one custom keyword, never a system flag",
        )?;
        Ok(Self(value))
    }
}
impl Keyword {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

pub enum Flag {
    Read,
    Starred,
    Keyword(Keyword),
}

pub enum Destination {
    Folder { name: FolderName, create: bool },
    Trash { chunk_size: NonZeroUsize },
}
