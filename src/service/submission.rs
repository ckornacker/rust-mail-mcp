use super::{Delivery, Original, Service};
use crate::{
    account::Account,
    error::{Error, Result},
    imap::{Imap, Pool},
    mail::{
        Compose,
        compose::{AttachmentInfo, Purpose, compose},
    },
    net::timed,
    smtp,
};
use std::time::Duration;
use tokio::time::Instant;

pub struct Submission {
    pub attachments: Vec<AttachmentInfo>,
    pub status: Status,
}
pub enum Status {
    Preview,
    Draft(String),
    Submitted { id: String, sent: Sent },
}
pub enum Sent {
    Disabled,
    Saved(String),
    Failed {
        folder: Option<String>,
        error: Error,
    },
}

impl Service {
    pub(super) async fn outbound(
        &self,
        pool: &Pool,
        account: Account,
        delivery: Delivery,
        c: Compose,
        started: Instant,
    ) -> Result<Submission> {
        let net = &self.net;
        let purpose = match &delivery {
            Delivery::Draft(_) => Purpose::Draft,
            Delivery::Preview => Purpose::New,
            Delivery::Submit(original) => {
                account.submission()?;
                if let Some(original) = original {
                    let mut lease = pool
                        .acquire(async || Imap::open(net, &account).await)
                        .await?;
                    let purpose = match original {
                        Original::Reply(reference) => {
                            Purpose::Reply(lease.client.source(reference, true).await?)
                        }
                        Original::Forward(reference) => {
                            Purpose::Forward(lease.client.source(reference, false).await?)
                        }
                    };
                    lease.recycle();
                    purpose
                } else {
                    Purpose::New
                }
            }
        };
        let (account, mut msg) = net
            .cpu
            .run(move || compose(&account, purpose, c).map(|m| (account, m)))
            .await?;
        let status = match delivery {
            Delivery::Preview => Status::Preview,
            Delivery::Draft(folder) => {
                let mut lease = pool
                    .acquire(async || Imap::open(net, &account).await)
                    .await?;
                let folder = lease
                    .client
                    .target(folder.as_ref().map(|f| f.as_str()), "\\Drafts")
                    .await?;
                lease.client.append(&folder, &msg.raw, true).await?;
                lease.recycle();
                Status::Draft(folder)
            }
            Delivery::Submit(_) => {
                // Leave time inside the outer deadline for a definitive
                // submission result if the separate Sent append stalls.
                let budget = Duration::from_secs(90).saturating_sub(started.elapsed());
                if budget.is_zero() {
                    return Err(Error::Timeout);
                }
                tokio::time::timeout(budget, smtp::submit(net, &account, Some(&mut msg)))
                    .await
                    .map_err(|_| Error::DeliveryUncertain)??;
                let sent = if account.save_to_sent {
                    self.file_sent(pool, &account, &msg.raw).await
                } else {
                    Sent::Disabled
                };
                Status::Submitted { id: msg.id, sent }
            }
        };
        Ok(Submission {
            status,
            attachments: msg.diagnostics,
        })
    }
    // A filing error after DATA acceptance cannot invalidate submission.
    async fn file_sent(&self, pool: &Pool, account: &Account, raw: &[u8]) -> Sent {
        let mut folder = None;
        let saved = timed(Some(25000), async {
            let mut lease = pool
                .acquire(async || Imap::open(&self.net, account).await)
                .await?;
            let target = lease
                .client
                .target(account.sent_folder.as_deref(), "\\Sent")
                .await?;
            folder = Some(target.clone());
            lease.client.append(&target, raw, false).await?;
            lease.recycle();
            Ok(target)
        })
        .await;
        match saved {
            Ok(name) => Sent::Saved(name),
            Err(error) => Sent::Failed { folder, error },
        }
    }
}
