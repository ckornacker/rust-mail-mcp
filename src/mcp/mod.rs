mod catalog;
mod changes;
mod compat;
mod folders;
mod inbox;
mod outbound;
mod read;
mod responses;

use crate::{
    account::Account,
    error::{Error, Result},
    net::{Network, timed},
    service::{Outcome, Service},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};

use catalog::Entry;
use serde_json::json;
use std::sync::Arc;

struct Handler {
    tools: Vec<Entry>,
    mail: Service,
    cpu: crate::cpu::Cpu,
    slots: tokio::sync::Semaphore,
    listeners: tokio::sync::Semaphore,
}
#[derive(Clone)]
pub struct Server(Arc<Handler>);
impl Server {
    pub fn new(
        accounts: Vec<Account>,
        net: Network,
        setting: Option<&str>,
        read_only: bool,
    ) -> Result<Self> {
        let tools = catalog::enabled(setting, read_only)?;
        Ok(Self(Arc::new(Handler {
            tools,
            slots: tokio::sync::Semaphore::new(8),
            listeners: tokio::sync::Semaphore::new(8),
            cpu: net.cpu.clone(),
            mail: Service::new(accounts, net)?,
        })))
    }
    async fn execute(&self, request: CallToolRequestParams) -> Result<CallToolResult> {
        let entry = self
            .0
            .tools
            .iter()
            .find(|t| t.tool.name == request.name)
            .ok_or(Error::Invalid("Tool not enabled"))?;
        // Include decoding and presentation in the budget. A large result
        // waiting for CPU time still occupies memory and a request slot.
        let _slot = self.0.slots.try_acquire().map_err(|_| Error::Busy)?;
        let command = (entry.decode)(request.arguments.unwrap_or_default())?;
        let result = self.0.mail.execute(command).await?;
        match result {
            Outcome::Created(..) | Outcome::Submission(_) => responses::present(result),
            other => self.0.cpu.run(move || responses::present(other)).await,
        }
    }
}
#[cfg(test)]
pub(crate) fn parse(name: &str, args: serde_json::Value) -> Result<crate::service::Request> {
    // A typo in the fixture must not make an invalid-input test pass.
    let entries = catalog::enabled(Some(name), false).expect("unknown test tool");
    let [entry] = entries.as_slice() else {
        panic!("expected exactly one tool for {name}");
    };
    let serde_json::Value::Object(args) = args else {
        panic!("test arguments must be an object");
    };
    (entry.decode)(args)
}
impl ServerHandler for Server {
    async fn initialize(
        &self,
        request: rmcp::model::InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<rmcp::model::InitializeResult, ErrorData> {
        // Only legacy clients use initialize. They can read resources but
        // cannot open subscriptions/listen, which uses server/discover.
        context.peer.set_peer_info(request.clone());
        let mut info = self.negotiate_initialize(&request)?;
        if let Some(resources) = &mut info.capabilities.resources {
            resources.subscribe = None;
        }
        Ok(info)
    }

    fn get_info(&self) -> ServerConfig {
        let builder = ServerCapabilities::builder().enable_tools();
        let caps = if self.inboxes_enabled() {
            builder
                .enable_resources()
                .enable_resources_subscribe()
                .build()
        } else {
            builder.build()
        };
        ServerConfig::new(caps)
            .with_server_info(Implementation::new(
                env!("CARGO_PKG_NAME"),
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(catalog::instructions(&self.0.tools))
    }
    async fn list_resources(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<rmcp::model::ListResourcesResult, ErrorData> {
        Ok(rmcp::model::ListResourcesResult::with_all_items(
            self.inboxes(),
        ))
    }
    async fn read_resource(
        &self,
        request: rmcp::model::ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<rmcp::model::ReadResourceResponse, ErrorData> {
        self.inbox_status(request.uri, context).await
    }
    fn accepted_subscription_filter(
        &self,
        requested: &rmcp::model::SubscriptionFilter,
    ) -> Option<rmcp::model::SubscriptionFilter> {
        self.inbox_filter(requested)
    }
    async fn listen(
        &self,
        context: rmcp::service::SubscriptionContext,
    ) -> std::result::Result<(), ErrorData> {
        self.listen_inbox(context).await
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.0
            .tools
            .iter()
            .find(|t| t.tool.name == name)
            .map(|t| t.tool.clone())
    }
    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(
            self.0.tools.iter().map(|t| t.tool.clone()).collect(),
        ))
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, ErrorData> {
        let result = tokio::select! {
            biased;
            _=context.ct.cancelled()=>Err(Error::Cancelled),
            r=timed(Some(120000),self.execute(request))=>r
        };
        Ok(match result {
            Ok(result) => result,
            Err(e) => CallToolResult::error(vec![ContentBlock::text(
                json!({"success":false,"error":e.to_string(),"code":e.code()}).to_string(),
            )]),
        }
        .into())
    }
}
