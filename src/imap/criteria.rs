use super::quoted;
use crate::{
    error::{Result, check},
    mail::{Condition, Filters, Search, Summary, bare},
};
use chrono::NaiveDate;

/// Search keys joined by an implicit AND.
#[derive(Default)]
struct Keys(Vec<String>);
impl Keys {
    fn text(&mut self, key: &str, value: Option<&str>) -> Result<()> {
        if let Some(v) = value {
            self.0.push(format!("{key} {}", quoted(v)?));
        }
        Ok(())
    }
    fn flag(&mut self, key: &str, value: Option<bool>) {
        if let Some(set) = value {
            self.0.push(format!("{}{key}", if set { "" } else { "UN" }));
        }
    }
    fn day(&mut self, key: &str, value: Option<NaiveDate>) {
        if let Some(day) = value {
            self.0.push(format!("{key} {}", day.format("%d-%b-%Y")));
        }
    }
    /// OR takes exactly two operands. Prefix all but one alternative.
    fn any(&mut self, alternatives: Vec<String>) {
        self.0
            .extend(alternatives.iter().skip(1).map(|_| "OR".to_owned()));
        self.0.extend(alternatives);
    }
}

impl Search {
    pub(crate) fn query(&self) -> Result<String> {
        let mut keys = Keys::default();
        keys.text("FROM", self.from.as_deref())?;
        keys.text("TO", self.to.as_deref())?;
        keys.text("SUBJECT", self.subject.as_deref())?;
        keys.text("BODY", self.body.as_deref())?;
        // Some providers (notably Apple) require the brackets on the wire.
        if let Some(id) = &self.message_id {
            let id = format!("<{}>", crate::error::line(bare(id))?);
            keys.text("HEADER Message-ID", Some(&id))?;
        }
        keys.flag("SEEN", self.seen);
        keys.flag("FLAGGED", self.flagged);
        keys.day("SINCE", self.since);
        keys.day("BEFORE", self.before);
        keys.any(
            self.keywords
                .iter()
                .map(|k| format!("KEYWORD {}", k.as_str()))
                .collect(),
        );
        for k in &self.un_keywords {
            keys.0.push(format!("UNKEYWORD {}", k.as_str()));
        }
        keys.0.extend(self.filters.keys()?);
        if keys.0.is_empty() {
            return Ok("ALL".into());
        }
        let query = keys.0.join(" ");
        Ok(if query.is_ascii() {
            query
        } else {
            format!("CHARSET UTF-8 {query}")
        })
    }
    /// Evaluate the basic filters on headers when the server cannot.
    pub(super) fn matches(&self, m: &Summary) -> bool {
        let has = |flag: &str| m.flags.iter().any(|f| f.eq_ignore_ascii_case(flag));
        let matches = |value: &str, needle: &Option<String>| {
            needle
                .as_ref()
                .is_none_or(|n| value.to_lowercase().contains(&n.to_lowercase()))
        };
        self.seen.is_none_or(|b| b == has("\\Seen"))
            && self.flagged.is_none_or(|b| b == has("\\Flagged"))
            && self.since.is_none_or(|d| m.local_date() >= d)
            && self.before.is_none_or(|d| m.local_date() < d)
            && (self.keywords.is_empty() || self.keywords.iter().any(|s| has(s.as_str())))
            && !self.un_keywords.iter().any(|s| has(s.as_str()))
            && matches(&m.from, &self.from)
            && matches(&m.subject, &self.subject)
            && (self.to.is_none() || matches(&m.to.join(", "), &self.to))
            && self.message_id.as_ref().is_none_or(|id| {
                bare(&m.message_id)
                    .to_lowercase()
                    .contains(&bare(id).to_lowercase())
            })
    }
}

impl Condition {
    fn group(&self) -> Result<String> {
        let mut keys = Keys::default();
        keys.text("FROM", self.from.as_deref())?;
        keys.text("TO", self.to.as_deref())?;
        keys.text("SUBJECT", self.subject.as_deref())?;
        keys.flag("SEEN", self.seen);
        keys.flag("FLAGGED", self.flagged);
        check(!keys.0.is_empty(), "Search groups cannot be empty")?;
        Ok(format!("({})", keys.0.join(" ")))
    }
}

impl Filters {
    pub(super) fn keys(&self) -> Result<Vec<String>> {
        let mut keys = Keys::default();
        if let Some(n) = self.larger_than {
            keys.0.push(format!("LARGER {n}"));
        }
        if let Some(n) = self.smaller_than {
            keys.0.push(format!("SMALLER {n}"));
        }
        keys.text("CC", self.cc.as_deref())?;
        keys.text("BCC", self.bcc.as_deref())?;
        keys.text("TEXT", self.text.as_deref())?;
        keys.flag("ANSWERED", self.answered);
        keys.flag("DELETED", self.deleted);
        keys.flag("DRAFT", self.draft);
        keys.day("SENTSINCE", self.sent_since);
        keys.day("SENTBEFORE", self.sent_before);
        if let Some(h) = &self.header {
            check(
                (1..=128).contains(&h.name.len())
                    && h.name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
                "Invalid header name",
            )?;
            keys.text(&format!("HEADER {}", h.name), Some(&h.value))?;
        }
        if let Some(range) = &self.uid_range {
            check(range.start <= range.end, "Invalid UID range")?;
            keys.0.push(format!("UID {}:{}", range.start, range.end));
        }
        keys.any(
            self.any_of
                .iter()
                .map(Condition::group)
                .collect::<Result<_>>()?,
        );
        if let Some(c) = &self.exclude {
            keys.0.push(format!("NOT {}", c.group()?));
        }
        Ok(keys.0)
    }
}
