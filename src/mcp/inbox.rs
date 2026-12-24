//! Modern MCP resource subscriptions are hints. No mail content is sent
//! unsolicited. A consumer reconciles with get_changes after a gap.
use super::Server;
use crate::{
    error::Error,
    net::timed,
    service::{Operation, Outcome, Request, Selector},
};
use rmcp::{
    ErrorData, RoleServer,
    model::{
        ReadResourceResponse, ReadResourceResult, Resource, ResourceContents, SubscriptionFilter,
    },
    service::{RequestContext, SubscriptionContext},
};

const PREFIX: &str = "mailbox://inbox/";
fn failure(e: Error) -> ErrorData {
    ErrorData::internal_error(e.to_string(), None)
}

impl Server {
    pub(super) fn inboxes_enabled(&self) -> bool {
        [
            "imap_get_changes",
            "imap_list_accounts",
            "imap_folder_status",
        ]
        .iter()
        .all(|n| self.0.tools.iter().any(|e| e.tool.name == *n))
    }
    pub(super) fn inboxes(&self) -> Vec<Resource> {
        if !self.inboxes_enabled() {
            return vec![];
        }
        self.0
            .mail
            .account_ids()
            .map(|id| {
                Resource::new(format!("{PREFIX}{id}"), format!("INBOX {id}"))
                    .with_description(
                        "Inbox status. Subscribe for URI-only arrival updates via IMAP IDLE.",
                    )
                    .with_mime_type("application/json")
            })
            .collect()
    }
    fn inbox_id<'a>(&self, uri: &'a str) -> Option<&'a str> {
        let id = uri.strip_prefix(PREFIX)?;
        (self.inboxes_enabled() && self.0.mail.account_ids().any(|known| known == id)).then_some(id)
    }
    pub(super) fn inbox_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        if !self.inboxes_enabled() {
            return None;
        }
        let mut builder = SubscriptionFilter::builder();
        if let Some(uri) = requested
            .resource_subscriptions
            .iter()
            .flatten()
            .find(|s| self.inbox_id(s).is_some())
        {
            builder = builder.resource_subscription(uri.clone());
        }
        Some(builder.build())
    }
    pub(super) async fn inbox_status(
        &self,
        uri: String,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let id = self
            .inbox_id(&uri)
            .ok_or_else(|| ErrorData::resource_not_found("Unknown inbox", None))?;
        let _slot = self
            .0
            .slots
            .try_acquire()
            .map_err(|_| failure(Error::Busy))?;
        let req = Request::mailbox(
            Selector {
                account_id: Some(id.into()),
                account_name: None,
            },
            Operation::Status(Default::default()),
        );
        let result = tokio::select! {
            _ = context.ct.cancelled() => Err(Error::Cancelled),
            r = timed(Some(30000), self.0.mail.execute(req)) => r
        }
        .map_err(failure)?;
        let Outcome::Status(status) = result else {
            return Err(failure(Error::Imap));
        };
        let text = serde_json::to_string(&status).map_err(|_| failure(Error::Imap))?;
        Ok(ReadResourceResult::new(vec![
            ResourceContents::text(text, uri).with_mime_type("application/json"),
        ])
        .into())
    }
    pub(super) async fn listen_inbox(&self, ctx: SubscriptionContext) -> Result<(), ErrorData> {
        let Some(uri) = ctx
            .accepted()
            .resource_subscriptions
            .iter()
            .flatten()
            .next()
        else {
            return Ok(());
        };
        let id = self
            .inbox_id(uri)
            .ok_or_else(|| ErrorData::resource_not_found("Unknown inbox", None))?;
        let _permit = self
            .0
            .listeners
            .try_acquire()
            .map_err(|_| failure(Error::Busy))?;
        let watch = self.0.mail.watch_inbox(id, || async {
            ctx.sink()
                .notify_resource_updated(uri.clone())
                .await
                .map_err(|_| Error::Cancelled)
        });
        tokio::select! {
            _ = ctx.cancelled() => Ok(()),
            result = watch => result.map_err(failure)
        }
    }
}
