//! Обработчик MCP-сервера `rmcp` без привязки к транспорту.

use std::io::Write;
use std::path::Path;
use std::sync::{Arc, RwLock};

use regru_api::RegRuClient;
use regru_api::spec::AccessLevel;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities,
    ServerConfig, SubscriptionFilter, Tool,
};
use rmcp::service::{RequestContext, SubscriptionContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};
use serde_json::Value;

use crate::ServerOptions;
use crate::api_request;
use crate::api_search;
use crate::dynamic_toolsets;
use crate::error::{ToolError, describe_regru_error_for};
use crate::files::FilePolicy;
use crate::jq::{JqFilter, JqRunner, take_jq};
use crate::presence::Presence;
use crate::redact::{redact_json, redact_message};
use crate::registry::{SETTINGS_PLACE, ToolKind, ToolRegistry, access_name, settings_change};
use crate::request::{Prepared, build_call, take_save_to};

pub const SERVER_NAME: &str = "regru-mcp";

#[derive(Clone)]
pub struct RegRuServer {
    inner: Arc<Inner>,
    session: Arc<Session>,
}

impl std::fmt::Debug for RegRuServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegRuServer")
            .field("profile", &self.inner.client.profile())
            .field("options", &self.inner.options)
            .finish_non_exhaustive()
    }
}

struct Inner {
    client: RegRuClient,
    options: ServerOptions,
    files: FilePolicy,
    presence: Arc<dyn Presence>,
    instructions: String,
}

#[derive(Debug)]
struct Session {
    registry: RwLock<Arc<ToolRegistry>>,
    changes: tokio::sync::watch::Sender<u64>,
}

impl Session {
    fn new(registry: Arc<ToolRegistry>) -> Self {
        Self {
            registry: RwLock::new(registry),
            changes: tokio::sync::watch::Sender::new(0),
        }
    }

    fn registry(&self) -> Arc<ToolRegistry> {
        self.registry
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn generation(&self) -> u64 {
        *self.changes.borrow()
    }
}

impl RegRuServer {
    pub fn new(
        client: RegRuClient,
        options: ServerOptions,
        files: FilePolicy,
        presence: Arc<dyn Presence>,
    ) -> Result<Self, String> {
        let registry = Arc::new(ToolRegistry::new(&options)?);
        let instructions = server_instructions(&options, &registry, &files);
        Ok(Self {
            session: Arc::new(Session::new(registry)),
            inner: Arc::new(Inner {
                client,
                options,
                files,
                presence,
                instructions,
            }),
        })
    }

    pub fn registry(&self) -> Arc<ToolRegistry> {
        self.session.registry()
    }

    pub fn instructions(&self) -> &str {
        &self.inner.instructions
    }

    pub fn options(&self) -> &ServerOptions {
        &self.inner.options
    }

    pub async fn call(&self, name: &str, args: JsonObject) -> Result<CallToolResult, ErrorData> {
        let registry = self.registry();
        let Some(tool) = registry.get(name) else {
            return match registry.unavailable_reason(name) {
                Some(reason) => Ok(failure(&ToolError::new(reason))),
                None => Err(ErrorData::invalid_params(
                    format!("unknown tool `{name}`"),
                    None,
                )),
            };
        };

        let result = match tool.kind {
            ToolKind::ApiSearch => api_search::search(&args, &registry),
            ToolKind::ListToolsets => dynamic_toolsets::list(&args, &registry),
            ToolKind::EnableToolset => self.toggle_toolsets(&args, true),
            ToolKind::DisableToolset => self.toggle_toolsets(&args, false),
            ToolKind::Operation(op) => self.run(args, |a| build_call(op, a)).await,
            ToolKind::ApiRequest => {
                let max = registry.max_access();
                self.run(args, |a| api_request::build(a, max)).await
            }
        };

        let client = &self.inner.client;
        Ok(match result {
            Ok(text) => success(client.scrub(text)),
            Err(err) => {
                let err = ToolError::new(redact_message(&client.scrub(err.message().to_owned())));
                tracing::debug!(tool = name, error = %err, "инструмент завершился ошибкой");
                failure(&err)
            }
        })
    }

    async fn run(
        &self,
        mut args: JsonObject,
        build: impl FnOnce(&JsonObject) -> Result<Prepared, ToolError>,
    ) -> Result<String, ToolError> {
        let jq = take_jq(&mut args)?;
        let save_to = take_save_to(&mut args, &self.inner.files)?;
        let prepared = build(&args)?;
        execute(
            &self.inner.client,
            &self.inner.presence,
            &prepared,
            jq.as_ref(),
            save_to.as_deref(),
            &self.inner.options.jq,
        )
        .await
    }

    fn toggle_toolsets(&self, args: &JsonObject, enable: bool) -> Result<String, ToolError> {
        let mut guard = self
            .session
            .registry
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let toggled = dynamic_toolsets::toggle(&guard, args, enable)?;
        if let Some(next) = toggled.registry {
            *guard = Arc::new(next);
            self.session.changes.send_modify(|v| *v += 1);
        }
        Ok(toggled.text)
    }
}

async fn execute(
    client: &RegRuClient,
    presence: &Arc<dyn Presence>,
    prepared: &Prepared,
    jq: Option<&JqFilter>,
    save_to: Option<&Path>,
    jq_runner: &JqRunner,
) -> Result<String, ToolError> {
    if let Prepared::RegRu2 {
        requires_presence: true,
        presence_reason,
        ..
    } = prepared
    {
        let reason = presence_reason
            .clone()
            .unwrap_or_else(|| "execute REG.API v2 write operation".to_owned());
        let guard = Arc::clone(presence);
        let outcome = tokio::task::spawn_blocking(move || guard.confirm(&reason))
            .await
            .map_err(|err| ToolError::new(format!("owner confirmation failed: {err}")))?;
        outcome.map_err(|err| ToolError::new(err.to_string()))?;
    }

    let access = prepared.access();
    let raw = match prepared {
        Prepared::CloudVps {
            method,
            path,
            query,
            body,
            ..
        } => client
            .cloudvps_call(*method, path, query, body.as_ref())
            .await
            .map_err(|err| ToolError::new(describe_regru_error_for(&err, access)))?,
        Prepared::RegRu2 { path, params, .. } => client
            .regru2_call(path, params)
            .await
            .map_err(|err| ToolError::new(describe_regru_error_for(&err, access)))?,
    };

    let mut json_val = raw;
    scrub_json(client, &mut json_val);
    let redactions = redact_json(&mut json_val);

    let limit = client.max_response_bytes();
    let mut rendered = if let Some(filter) = jq {
        let out = jq_runner
            .run(filter, json_val, limit)
            .await
            .map_err(|err| ToolError::new(format!("jq filter failed: {err}")))?;
        if out.truncated {
            return Err(ToolError::new(format!(
                "filtered response exceeds {limit} bytes; narrow the `jq` filter or pass `save_to`"
            )));
        }
        out.text
    } else {
        let text = serde_json::to_string_pretty(&json_val)
            .map_err(|err| ToolError::new(format!("cannot format response: {err}")))?;
        if text.len() > limit {
            return Err(ToolError::new(format!(
                "response is {} bytes (limit {limit}); narrow with `jq` or pass `save_to`",
                text.len()
            )));
        }
        text
    };

    if let Some(target) = save_to {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .map_err(|err| {
                ToolError::new(format!("cannot create `{}`: {err}", target.display()))
            })?;
        file.write_all(rendered.as_bytes())
            .map_err(|err| ToolError::new(format!("cannot write `{}`: {err}", target.display())))?;
        rendered = format!("Saved {} bytes to `{}`.", rendered.len(), target.display());
    }

    if let Some(note) = redactions.note() {
        rendered.push_str("\n\n");
        rendered.push_str(&note);
    }

    Ok(rendered)
}

fn scrub_json(client: &RegRuClient, value: &mut Value) {
    match value {
        Value::String(text) => {
            let scrubbed = client.scrub(std::mem::take(text));
            *text = scrubbed;
        }
        Value::Array(items) => items.iter_mut().for_each(|item| scrub_json(client, item)),
        Value::Object(map) => {
            let entries = std::mem::take(map);
            for (key, mut item) in entries {
                scrub_json(client, &mut item);
                map.insert(client.scrub(key), item);
            }
        }
        _ => {}
    }
}

fn success(text: String) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

fn failure(err: &ToolError) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(err.message().to_owned())])
}

impl ServerHandler for RegRuServer {
    fn get_info(&self) -> ServerConfig {
        let capabilities = if self.inner.options.dynamic_toolsets {
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tool_list_changed()
                .build()
        } else {
            ServerCapabilities::builder().enable_tools().build()
        };
        ServerConfig::new(capabilities)
            .with_server_info(
                Implementation::new(SERVER_NAME, env!("CARGO_PKG_VERSION"))
                    .with_title("REG.RU MCP Server"),
            )
            .with_instructions(self.inner.instructions.clone())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.registry().tools()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let before = self.session.generation();
        let args = request.arguments.unwrap_or_default();
        let result = self.call(&request.name, args).await?;
        if self.inner.options.dynamic_toolsets
            && self.session.generation() != before
            && uses_legacy_session(&context)
            && let Err(err) = context.peer.notify_tool_list_changed().await
        {
            tracing::debug!(error = %err, "не удалось отправить уведомление tools/list_changed");
        }
        Ok(result.into())
    }

    fn accepted_subscription_filter(
        &self,
        requested: &SubscriptionFilter,
    ) -> Option<SubscriptionFilter> {
        self.inner
            .options
            .dynamic_toolsets
            .then(|| requested.supported_by(&self.get_info().capabilities))
    }

    async fn listen(&self, context: SubscriptionContext) -> Result<(), ErrorData> {
        if context.accepted().tools_list_changed != Some(true) {
            context.cancelled().await;
            return Ok(());
        }
        let mut changes = self.session.changes.subscribe();
        changes.mark_unchanged();
        loop {
            tokio::select! {
                () = context.cancelled() => return Ok(()),
                changed = changes.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                    changes.mark_unchanged();
                    if let Err(err) = context.sink().notify_tool_list_changed().await {
                        tracing::debug!(error = %err, "подписка на tools/list_changed закрыта");
                        return Ok(());
                    }
                }
            }
        }
    }

    fn get_tool(&self, _name: &str) -> Option<Tool> {
        None
    }
}

fn uses_legacy_session(context: &RequestContext<RoleServer>) -> bool {
    context
        .protocol_version()
        .is_none_or(|version| version.as_str() < ProtocolVersion::V_2026_07_28.as_str())
}

pub fn server_instructions(
    options: &ServerOptions,
    registry: &ToolRegistry,
    files: &FilePolicy,
) -> String {
    let change = settings_change();
    let access = match options.max_access {
        AccessLevel::Read => format!(
            "This server is read-only: only read tools are registered. Write and destructive \
             operations require higher access approved by the user {change}."
        ),
        AccessLevel::Write => format!(
            "This server can read and perform write operations, while destructive operations \
             (server/IP/snapshot/SSH-key/VPC deletion, OS rebuild/restore, DNS record deletion, \
             zone wipe, NS update) require `destructive` access {change}."
        ),
        AccessLevel::Destructive => "This server allows read, write and destructive operations. \
            Destructive tools require `confirm: true`: ask the user before calling them."
            .to_owned(),
    };
    let profile = options.profile.as_deref().unwrap_or("<profile>");
    let enabled = registry.enabled_toolsets();
    let toolsets = if registry.is_dynamic() {
        format!(
            "Toolsets load on demand; enabled at start: {}.",
            if enabled.is_empty() {
                "none".to_owned()
            } else {
                enabled.join(", ")
            }
        )
    } else {
        format!("Enabled toolsets: {}.", enabled.join(", "))
    };
    format!(
        "REG.RU MCP server ({level} access) supporting two independent contours:\n\
         1. CloudVPS (`cloudvps_*`, `api.cloudvps.reg.ru`): virtual servers, plans, images, \
         snapshots, SSH keys, additional IPs/PTR, VPCs, and CloudVPS balance.\n\
         2. REG.API v2 (`regru_*` / `domain_*` / `zone_*` / `bill_*` / `service_*`, `api.reg.ru`): \
         main cabinet balance (separate from CloudVPS balance!), domains, DNS zones, services, and invoices.\n\
         {toolsets}\n\n\
         - Access: {access}\n\
         - Out-of-agent owner confirmation: ANY write or destructive call to `regru2` (`api.reg.ru`), \
         including via `api_request`, triggers an out-of-agent Touch ID / macOS password prompt \
         and waits for owner approval before sending the HTTP request. Do not bypass or repeat it \
         if denied.\n\
         - Credentials: stored in the system keychain per profile (CloudVPS token and/or REG.API v2 \
         login+password). Never ask the user to paste secrets in chat; direct them to \
         `regru-mcp auth login --profile {profile}`.\n\
         - Filtering & files: `jq` filters responses before size limits; `save_to` writes new files \
         inside allowed directories: {roots}. Settings live {SETTINGS_PLACE}.",
        level = access_name(options.max_access),
        roots = files.describe_roots(),
    )
}
