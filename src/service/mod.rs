//! Account resolution, per-account admission and workflows shared by both transports.
mod request;
mod submission;
pub use request::*;
pub use submission::{Sent, Status, Submission};

use crate::{
    account::{Account, Security},
    domain::{Flag, FolderName, MailboxTarget, Selection, Uids},
    error::{Error, Result, check},
    imap::{
        Imap, Pool,
        changes::Transfer,
        folders::{Folder, FolderStatus, Unread},
        search::{Location, SearchResult, Thread},
    },
    mail::{Download, Email},
    net::Network,
    store::Vault,
};
use serde::Serialize;
use std::collections::HashSet;
use tokio::sync::Semaphore;

#[derive(Clone, Serialize)]
pub struct AccountInfo {
    id: String,
    name: String,
    host: String,
    port: u16,
    tls: bool,
    user: String,
    #[serde(rename = "allowStartTLS", skip_serializing_if = "Option::is_none")]
    allow_start_tls: Option<bool>,
}
struct Mailbox {
    info: AccountInfo,
    encrypted: Vec<u8>,
    pool: Pool,
    sync_pool: Pool,
    watch: Semaphore,
    tokens: Vault,
    admission: Semaphore,
}
pub struct Service {
    accounts: Vec<Mailbox>,
    vault: Vault,
    net: Network,
}

pub enum Outcome {
    Accounts(Vec<AccountInfo>),
    Batch(crate::imap::search::Batch),
    Features(crate::imap::sync::Features),
    Changes(crate::imap::sync::Delta),
    Folders(Vec<Folder>),
    Status(FolderStatus),
    Unread(Unread),
    Created(FolderName, bool),
    Search(SearchResult),
    Thread(Thread),
    Location(Location),
    Email(Box<Email>),
    Download(Download),
    Changed {
        selection: Selection,
        flag: Flag,
        state: bool,
        changed: HashSet<u32>,
    },
    Transfer(Transfer, bool),
    PreviewDelete {
        account_id: String,
        source: MailboxTarget,
        uids: Uids,
    },
    Submission(Submission),
}

impl Service {
    pub fn new(accounts: Vec<Account>, net: Network) -> Result<Self> {
        let vault = Vault::ephemeral()?;
        let mut mailboxes = Vec::with_capacity(accounts.len());
        for a in accounts {
            mailboxes.push(Mailbox {
                encrypted: vault.seal(&a)?,
                info: AccountInfo {
                    id: a.id,
                    name: a.name,
                    host: a.host,
                    port: a.port,
                    user: a.user,
                    tls: a.security == Security::Tls,
                    allow_start_tls: (a.security == Security::Plain).then_some(false),
                },
                pool: Pool::default(),
                sync_pool: Pool::default(),
                watch: Semaphore::new(1),
                tokens: Vault::ephemeral()?,
                // Three ordinary or sync requests including waiters. IDLE has
                // its own permit and never ties up a request slot.
                admission: Semaphore::new(3),
            });
        }
        Ok(Self {
            accounts: mailboxes,
            vault,
            net,
        })
    }
    pub fn account_ids(&self) -> impl Iterator<Item = &str> {
        self.accounts.iter().map(|m| m.info.id.as_str())
    }
    pub async fn watch_inbox<F: Future<Output = Result<()>> + Send>(
        &self,
        id: &str,
        notify: impl FnMut() -> F + Send,
    ) -> Result<()> {
        let m = self
            .accounts
            .iter()
            .find(|m| m.info.id == id)
            .ok_or(Error::Invalid("Unknown account"))?;
        let _slot = m.watch.try_acquire().map_err(|_| Error::Busy)?;
        let mut imap = Imap::open(&self.net, &self.vault.open(&m.encrypted)?).await?;
        imap.watch_inbox(notify).await
    }
    fn account(&self, selector: &Selector) -> Result<&Mailbox> {
        let id = selector.account_id.as_deref();
        let name = selector.account_name.as_deref();
        check(
            id.is_some() || name.is_some() || self.accounts.len() == 1,
            "Specify a configured accountId or accountName from imap_list_accounts",
        )?;
        self.accounts
            .iter()
            .find(|m| id.is_none_or(|v| v == m.info.id) && name.is_none_or(|v| v == m.info.name))
            .ok_or(Error::Invalid(
                "Account not found or conflicting selectors. Check imap_list_accounts",
            ))
    }
    pub async fn execute(&self, request: Request) -> Result<Outcome> {
        let started = tokio::time::Instant::now();
        let Request::Account(selector, action) = request else {
            return Ok(Outcome::Accounts(
                self.accounts.iter().map(|m| m.info.clone()).collect(),
            ));
        };
        let m = self.account(&selector)?;
        let _admission = m.admission.try_acquire().map_err(|_| Error::Busy)?;
        match action {
            Action::PreviewDelete(source, uids) => Ok(Outcome::PreviewDelete {
                account_id: m.info.id.clone(),
                source,
                uids,
            }),
            Action::Outbound(mode, compose) => {
                let account = self.vault.open(&m.encrypted)?;
                self.outbound(&m.pool, account, mode, *compose, started)
                    .await
                    .map(Outcome::Submission)
            }
            Action::Mailbox(op) => self.mailbox(m, *op).await,
        }
    }

    async fn mailbox(&self, m: &Mailbox, operation: Operation) -> Result<Outcome> {
        // The connection factory opens credentials only on a pool miss,
        // never while waiting for the account lock or using a warm session.
        let pool = if matches!(operation, Operation::Changes(..)) {
            &m.sync_pool
        } else {
            &m.pool
        };
        let mut lease = pool
            .acquire(async || {
                let account = self.vault.open(&m.encrypted)?;
                Imap::open(&self.net, &account).await
            })
            .await?;
        let imap = &mut lease.client;
        let outcome = match operation {
            Operation::Batch(target, ids, opts) => {
                Outcome::Batch(imap.batch(&target, &ids.numbers(), &opts).await?)
            }
            Operation::Conversation(target, opts) => {
                Outcome::Batch(imap.conversation(&target, &opts).await?)
            }
            Operation::Features(folder) => Outcome::Features(
                imap.features(folder.as_ref().map(FolderName::as_str))
                    .await?,
            ),
            Operation::Changes(target, token) => {
                Outcome::Changes(imap.changes(&target, token.as_deref(), &m.tokens).await?)
            }
            Operation::Folders => Outcome::Folders(imap.visible_folders().await?),
            Operation::Status(folder) => Outcome::Status(imap.status(folder.as_str()).await?),
            Operation::Unread(folders) => Outcome::Unread(imap.unread(folders).await?),
            Operation::Create(folder) => {
                let created = imap.create(folder.as_str()).await?;
                Outcome::Created(folder, created)
            }
            Operation::Search(folder, q, render) => {
                Outcome::Search(imap.search(&m.tokens, folder.as_str(), &q, &render).await?)
            }
            Operation::Thread {
                source,
                target,
                references,
                render,
            } => Outcome::Thread(imap.thread(source, target, references, &render).await?),
            Operation::Locate { id, folders } => Outcome::Location(imap.locate(id, folders).await?),
            Operation::Read(reference, options) => {
                Outcome::Email(Box::new(imap.read_parts(&reference, &options).await?))
            }
            Operation::Download(reference, filename) => {
                Outcome::Download(imap.download(&reference, &filename).await?)
            }
            Operation::Change(target, selection, flag, state) => {
                let changed = imap.change(&target, &selection, &flag, state).await?;
                check(
                    matches!(flag, Flag::Read)
                        || selection.ids().iter().all(|n| changed.contains(&n.get())),
                    "Message missing or server ignored the flag change",
                )?;
                Outcome::Changed {
                    selection,
                    flag,
                    state,
                    changed,
                }
            }
            Operation::Transfer(source, selection, dest) => {
                let transfer = imap.move_or_delete(&source, &selection, dest).await?;
                Outcome::Transfer(transfer, selection.is_batch())
            }
        };
        lease.recycle();
        Ok(outcome)
    }
}
