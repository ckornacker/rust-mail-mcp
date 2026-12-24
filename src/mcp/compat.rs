//! Compatibility at the wire boundary only. Some clients stringify numbers
//! and lists. Never interpret a UID string as IMAP syntax.
use crate::{
    domain::{FolderName, MailboxTarget, MessageRef, Selection, Uid, Uids},
    error::line,
};
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Deserializer, de::Error as _};
use std::{borrow::Cow, num::NonZeroU32};

fn decimal(s: &str) -> Option<u32> {
    // Rust also accepts a leading plus sign.
    s.bytes()
        .all(|c| c.is_ascii_digit())
        .then(|| s.parse().ok())
        .flatten()
}
fn uid(s: &str) -> Option<Uid> {
    decimal(s).and_then(NonZeroU32::new).map(Uid)
}
fn number<'de, D: Deserializer<'de>>(d: D) -> Result<u32, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Int(u32),
        String(String),
    }
    match Number::deserialize(d)? {
        Number::Int(n) => Ok(n),
        Number::String(s) => decimal(&s).ok_or_else(|| D::Error::custom("expected a number")),
    }
}

impl<'de> Deserialize<'de> for Uid {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        NonZeroU32::new(number(d)?)
            .map(Self)
            .ok_or_else(|| D::Error::custom("expected a positive UID"))
    }
}
impl JsonSchema for Uid {
    fn schema_name() -> Cow<'static, str> {
        "Uid".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"type":"integer","exclusiveMinimum":0,"maximum":u32::MAX})
    }
}

impl<'de> Deserialize<'de> for Selection {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            One(Uid),
            Many(Uids),
            Encoded(String),
        }
        let encoded = match Wire::deserialize(d)? {
            Wire::One(uid) => return Ok(Self::One(uid)),
            Wire::Many(uids) => return Ok(Self::Many(uids)),
            Wire::Encoded(s) => s,
        };
        if let Ok(uids) = serde_json::from_str(&encoded) {
            return Ok(Self::Many(uids));
        }
        // Compatibility for clients emitting [1, '2']. Never interpret
        // ranges, wildcards, fractional or empty fields.
        bracketed(&encoded)
            .and_then(|list| {
                list.split(',')
                    .take(5001)
                    .map(|item| uid(unquote(item)))
                    .collect::<Option<Vec<_>>>()
            })
            .ok_or_else(|| D::Error::custom("expected a UID list"))?
            .try_into()
            .map(Self::Many)
            .map_err(D::Error::custom)
    }
}
impl JsonSchema for Selection {
    fn schema_name() -> Cow<'static, str> {
        "Selection".into()
    }
    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({"anyOf":[
            generator.subschema_for::<Uid>(),
            generator.subschema_for::<Uids>()
        ]})
    }
}

fn bracketed(s: &str) -> Option<&str> {
    s.trim().strip_prefix('[')?.strip_suffix(']')
}
fn unquote(s: &str) -> &str {
    let s = s.trim();
    ['\'', '"']
        .into_iter()
        .find_map(|quote| s.strip_prefix(quote)?.strip_suffix(quote))
        .unwrap_or(s)
        .trim()
}

/// Up to 500 lines, supplied as a list, a list encoded as a string or one bare string.
#[derive(Default)]
pub(super) struct Strings(pub Vec<String>);
impl<'de> Deserialize<'de> for Strings {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Single(String),
            Many(Vec<String>),
        }
        let list = match Wire::deserialize(d)? {
            Wire::Many(items) => items,
            Wire::Single(s) => match bracketed(&s) {
                None => vec![s],
                // Only fall back to loose, comma-separated syntax when the
                // string isn't a JSON array containing non-string elements.
                Some(inner) => match serde_json::from_str(&s) {
                    Ok(items) => items,
                    Err(e) if e.is_data() => return Err(D::Error::custom("expected strings")),
                    Err(_) => inner
                        .split(',')
                        .take(501)
                        .map(|s| unquote(s).to_owned())
                        .collect(),
                },
            },
        };
        if list.len() > 500 || list.iter().any(|s| line(s).is_err()) {
            return Err(D::Error::custom("invalid list"));
        }
        Ok(Self(list))
    }
}
impl JsonSchema for Strings {
    fn schema_name() -> Cow<'static, str> {
        "Strings".into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({"anyOf":[
            {"type":"string"},
            {"type":"array","items":{"type":"string"},"maxItems":500}
        ]})
    }
}

/// A list whose published length limit is also enforced.
pub(super) struct Bounded<T, const MAX: usize>(pub Vec<T>);
impl<T, const MAX: usize> Default for Bounded<T, MAX> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<'de, T: Deserialize<'de>, const MAX: usize> Deserialize<'de> for Bounded<T, MAX> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let list = Vec::deserialize(d)?;
        if list.len() > MAX {
            return Err(D::Error::custom("too many items"));
        }
        Ok(Self(list))
    }
}
impl<T: JsonSchema, const MAX: usize> JsonSchema for Bounded<T, MAX> {
    fn schema_name() -> Cow<'static, str> {
        format!("Up_to_{MAX}_{}", T::schema_name()).into()
    }
    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        json_schema!({"type":"array","items":generator.subschema_for::<T>(),"maxItems":MAX})
    }
}

/// A number whose published range is also enforced.
#[derive(Clone, Copy)]
pub(super) struct Size<const MIN: u32, const MAX: u32>(u32);
impl<const MIN: u32, const MAX: u32> Size<MIN, MAX> {
    pub fn get(self) -> usize {
        usize::try_from(self.0).unwrap_or(usize::MAX)
    }
}
impl<'de, const MIN: u32, const MAX: u32> Deserialize<'de> for Size<MIN, MAX> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let n = number(d)?;
        if !(MIN..=MAX).contains(&n) {
            return Err(D::Error::custom("invalid size"));
        }
        Ok(Self(n))
    }
}
impl<const MIN: u32, const MAX: u32> JsonSchema for Size<MIN, MAX> {
    fn schema_name() -> Cow<'static, str> {
        format!("Size_{MIN}_{MAX}").into()
    }
    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        if MIN == 1 {
            json_schema!({"type":"integer","exclusiveMinimum":0,"maximum":MAX})
        } else {
            json_schema!({"type":"integer","minimum":MIN,"maximum":MAX})
        }
    }
}

pub(super) fn yes() -> bool {
    true
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub(super) struct Target {
    /// Exact source folder. Defaults to INBOX.
    #[serde(default)]
    folder: FolderName,
    /// Pass the original uidValidity. Refresh stale selections on mismatch.
    #[schemars(with = "Option<Uid>")]
    uid_validity: Option<NonZeroU32>,
}

impl From<Target> for MailboxTarget {
    fn from(t: Target) -> Self {
        Self {
            folder: t.folder,
            validity: t.uid_validity,
        }
    }
}

impl Target {
    pub fn message(self, uid: Uid) -> MessageRef {
        MessageRef {
            mailbox: self.into(),
            uid,
        }
    }
}
