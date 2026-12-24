use crate::{
    domain::{Destination, Flag, FolderName, MailboxTarget, MessageRef, Selection, Uids},
    mail::{Compose, Render, Search},
};

#[derive(Default, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Selector {
    /// Configured account ID. Optional for one account or when using accountName.
    pub account_id: Option<String>,
    /// Account name. If both selectors are present they must identify the same account.
    pub account_name: Option<String>,
}

pub enum Request {
    Accounts,
    Account(Selector, Action),
}

impl Request {
    pub fn mailbox(selector: Selector, op: Operation) -> Self {
        Self::Account(selector, Action::Mailbox(Box::new(op)))
    }
    pub fn outbound(selector: Selector, mode: Delivery, compose: Compose) -> Self {
        Self::Account(selector, Action::Outbound(mode, Box::new(compose)))
    }
}
pub enum Action {
    PreviewDelete(MailboxTarget, Uids),
    Outbound(Delivery, Box<Compose>),
    Mailbox(Box<Operation>),
}
pub enum Operation {
    Batch(MailboxTarget, Uids, Render),
    Conversation(MessageRef, Render),
    Features(Option<FolderName>),
    Changes(MailboxTarget, Option<String>),
    Folders,
    Status(FolderName),
    Unread(Option<Vec<FolderName>>),
    Create(FolderName),
    Search(FolderName, Box<Search>, Render),
    Thread {
        source: FolderName,
        target: FolderName,
        references: bool,
        render: Render,
    },
    Locate {
        id: String,
        folders: Vec<FolderName>,
    },
    Read(MessageRef, Render),
    Download(MessageRef, String),
    Change(MailboxTarget, Selection, Flag, bool),
    Transfer(MailboxTarget, Selection, Destination),
}

pub enum Delivery {
    Draft(Option<FolderName>),
    Preview,
    Submit(Option<Original>),
}
pub enum Original {
    Reply(MessageRef),
    Forward(MessageRef),
}
