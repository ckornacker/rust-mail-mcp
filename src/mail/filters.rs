use chrono::NaiveDate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    Uid,
    Arrival,
    Date,
    Size,
    From,
    To,
    Cc,
    Subject,
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Asc,
    #[default]
    Desc,
}

#[derive(Clone, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Header {
    /// Header field name, e.g. List-Id. ASCII letters, digits and hyphens only.
    pub name: String,
    /// Substring to search for in that field.
    pub value: String,
}
#[derive(Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Range {
    /// First included positive UID.
    pub start: NonZeroU32,
    /// Last included positive UID.
    pub end: NonZeroU32,
}

/// A single conjunction, without nested operators or raw IMAP syntax.
#[derive(Clone, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Condition {
    /// Sender substring.
    pub from: Option<String>,
    /// Recipient substring.
    pub to: Option<String>,
    /// Subject substring.
    pub subject: Option<String>,
    /// Require the Seen flag to be set or clear.
    pub seen: Option<bool>,
    /// Require the Flagged flag to be set or clear.
    pub flagged: Option<bool>,
}

#[derive(Clone, Default, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Filters {
    /// Match messages strictly larger than this number of bytes.
    pub larger_than: Option<u32>,
    /// Match messages strictly smaller than this number of bytes.
    pub smaller_than: Option<u32>,
    /// Test the Answered flag. Clients do not always maintain this flag.
    pub answered: Option<bool>,
    /// Test the Draft flag.
    pub draft: Option<bool>,
    /// Test the Deleted flag without changing the mailbox.
    pub deleted: Option<bool>,
    /// Search Cc addresses.
    pub cc: Option<String>,
    /// Search stored Bcc addresses, if present.
    pub bcc: Option<String>,
    /// Search headers and body on the server.
    pub text: Option<String>,
    /// Inclusive Date header calendar day, YYYY-MM-DD.
    #[schemars(with = "Option<String>")]
    pub sent_since: Option<NaiveDate>,
    /// Exclusive Date header calendar day, YYYY-MM-DD.
    #[schemars(with = "Option<String>")]
    pub sent_before: Option<NaiveDate>,
    /// Search a specific header on the server.
    pub header: Option<Header>,
    /// Inclusive UID interval for a single folder.
    pub uid_range: Option<Range>,
    /// Match any of up to 16 nonempty groups. Within a group all fields must match.
    #[serde(default, deserialize_with = "alternatives")]
    #[schemars(length(min = 1, max = 16))]
    pub any_of: Vec<Condition>,
    /// Exclude messages matching every field in this group.
    pub exclude: Option<Condition>,
}

fn alternatives<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Condition>, D::Error> {
    let groups = Vec::<Condition>::deserialize(d)?;
    if !(1..=16).contains(&groups.len()) {
        return Err(serde::de::Error::custom("Expected 1 to 16 search groups"));
    }
    Ok(groups)
}
