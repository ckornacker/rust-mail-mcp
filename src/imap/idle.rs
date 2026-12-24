//! An IDLE connection is never returned to the mailbox pool. Cancelling the
//! subscription at any await drops the socket, including during a partial read.
use super::{Imap, MailboxDatum, Response, Status};
use crate::{
    error::{Error, Result},
    net::timed,
};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

impl Imap {
    pub async fn watch_inbox<F: Future<Output = Result<()>> + Send>(
        &mut self,
        mut notify: impl FnMut() -> F + Send,
    ) -> Result<()> {
        let mut count = timed(Some(30000), async {
            if !self.features(None).await?.idle {
                return Err(Error::Unsupported("IMAP IDLE unavailable"));
            }
            self.select("INBOX").await?.count.ok_or(Error::Imap)
        })
        .await?;
        // Use the SDK's tagged command and parsed response APIs. Its consuming
        // IDLE helper can discard EXISTS received before the continuation.
        loop {
            let tag = timed(Some(10000), async {
                Ok(self.session.run_command("IDLE").await?)
            })
            .await?;
            let mut active = false;
            let mut ending = false;
            let mut deadline = Instant::now()
                .checked_add(Duration::from_secs(10))
                .ok_or(Error::Timeout)?;
            loop {
                self.session.get_mut().set_limit(256 * 1024);
                let read = timeout_at(deadline, self.session.read_response()).await;
                let response = match read {
                    Err(_) if active && !ending => {
                        timed(Some(10000), async {
                            Ok(self.session.run_command_untagged("DONE").await?)
                        })
                        .await?;
                        ending = true;
                        deadline = Instant::now()
                            .checked_add(Duration::from_secs(10))
                            .ok_or(Error::Timeout)?;
                        continue;
                    }
                    Err(_) => return Err(Error::Timeout),
                    Ok(Ok(Some(response))) => response,
                    _ => return Err(Error::Imap),
                };
                match response.parsed() {
                    Response::Continue(_) if !active => {
                        active = true;
                        deadline = Instant::now()
                            .checked_add(Duration::from_secs(25 * 60))
                            .ok_or(Error::Timeout)?;
                    }
                    Response::Done {
                        tag: t,
                        status: Status::Ok,
                        ..
                    } if ending && *t == tag => break,
                    Response::Data {
                        status: Status::Bye,
                        ..
                    }
                    | Response::Done { .. }
                    | Response::Continue(_) => return Err(Error::Imap),
                    Response::Expunge(_) => count = count.saturating_sub(1),
                    Response::MailboxData(MailboxDatum::Exists(n)) => {
                        if *n > count {
                            timed(Some(10000), notify()).await?;
                        }
                        count = *n;
                    }
                    _ => {}
                }
            }
        }
    }
}
