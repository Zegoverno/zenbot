//! MCP client: tools from the owner's MCP servers, found and loaded on demand.
//!
//! Servers are configured in `~/.zenbot/mcp.json` (an agent's `mcp` setting narrows them), plus an
//! agent's own in `agents/<name>/mcp.json`, seen by that agent only and winning over a global server
//! of the same name (`visible`; no OAuth there, and their processes get their own cache folder).
//! Both use the `mcpServers` shape Claude Code and FastMCP
//! use: `command`/`args`/`env` for a local server (stdio), or `url`/`headers` for a remote one
//! (streamable HTTP). An agent's own stdio server runs in that agent's sandbox (`sandbox.rs`, on its private
//! network; not at all without bubblewrap and pasta), with its cache folder as the only writable addition; a global one runs
//! as the owner. `${VAR}` in any string is filled from the kernel's environment, so secrets
//! stay out of the file and out of the model's sight; a secret-named variable (`secrets::is_secret_var`:
//! the kernel's own token, API keys, the database URL) is filled only for a server that lists it in
//! `allow_env`, so a server can't be handed the kernel's credentials by accident. Per server:
//! `enabled`, `timeout_s`, `include` / `exclude` (tool names) and `allow_env`.
//!
//! The model's tool list never changes mid-session (that would break the prompt cache on every
//! engine), so MCP tools aren't added to it. Instead the model gets three fixed
//! tools: `find_tools` (names and one-line descriptions), `load_tool` (a tool's full definition, as
//! a tool result) and `call_tool` (run it). Every call goes through the kernel: recorded like any
//! tool call, with a timeout, output capped and secrets masked.
//!
//! The protocol is the official Rust SDK's (`rmcp`, docs/adr/0004-native-mcp-client.md); this file is
//! what is zenbot's around it. A connection starts with `server/discover` and speaks 2026-07-28; a
//! server that doesn't know it (a JSON-RPC error) gets the `initialize` handshake, where it picks
//! the revision it speaks (2025-11-25, 2025-06-18, 2025-03-26 or 2024-11-05). The negotiated
//! revision is kept per server (`status` shows it, the log says it at connect). Transports: stdio
//! and streamable HTTP; an HTTP request carries the server's `headers` and its OAuth token, which a
//! 401 refreshes once (`ZenHttp`).
//!
//! Calls run at the same time, to one server and to several: a server's lock is held only to
//! connect, and its tools are looked up from its last listing (listed again after a
//! `notifications/tools/list_changed`). A stdio server runs in its own process group, killed whole
//! when it's dropped, with a clean environment and its own cache folder; status only reads cached
//! counts. A message from a server (a stdio line, an HTTP body, an SSE event) over 8 MB fails the
//! call and the next one starts a new session; a tool list is followed for at most 100 pages
//! (rmcp's page cap; the old client also refused a repeated cursor, rmcp leaves that to the cap).
//!
//! Progress, cancellation, tasks, URL elicitation and subscriptions are `runtime.rs` (its header
//! says how); this file gives it the connection's `Hub` (in `Shared`), the call's clock (`SINK`,
//! set by `guarded`, whose idle `timeout` progress restarts) and the notifications' callbacks.
//!
//! Resources and prompts appear as reserved `zen_` operations through the same three wrappers;
//! server tools may not use that prefix (such a tool is left out). Structured JSON and validated
//! images survive tool results. Named calls connect only their server; discovery has a
//! three-second per-server budget and reports incomplete catalogs instead of hiding delays.
//! Every call runs under the server's `timeout_s`; while a form waits for the owner the clock stops
//! and the call may last up to 10 minutes.
//!
//! Forms (elicitation) go to owner-only pending-request endpoints (mcp_interaction.rs), both as the
//! legacy `elicitation/create` request (answered only when exactly one owner-backed call is running
//! on the connection; ambiguous ones are refused) and as 2026-07-28 MRTR `input_required` rounds
//! (rmcp runs them in the calling task, so the form belongs to that call). Sampling is answered for
//! a plugin server with `ai` (plugins.rs `sample`) and refused for anyone else. A bearer token comes
//! from auth.rs: the owner's browser login (login.rs), provisioned refresh credentials, or a grant
//! that needs no person (ext_auth.rs: client credentials, enterprise-managed authorization).
//! `events.rs` adds the Events extension (polling) and `discovery.rs` reads Server Cards before any
//! connection. Roots, logging, legacy HTTP+SSE and sampling beyond plugins are deprecated in
//! 2026-07-28 and not built on; docs/mcp-features.md says what is and isn't supported.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::pin::Pin;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, bail, Context, Result};
use reqwest13::header::{HeaderName, HeaderValue};
#[allow(deprecated)] // sampling is deprecated in 2026-07-28; plugins with `ai` still use it
use rmcp::model::{CreateMessageRequestMethod, CreateMessageRequestParams, CreateMessageResult};
use rmcp::model::{
    ClientCapabilities, ClientConfig, ClientJsonRpcMessage, CustomNotification, ElicitRequestParams, ElicitResult, ElicitationCapability, ErrorData as McpError, ExtensionCapabilities, FormElicitationCapability,
    Implementation, JsonObject, ProgressNotificationParam, ProtocolVersion, ResourceUpdatedNotificationParam, SamplingCapability, UrlElicitationCapability, TASKS_EXTENSION_ID,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, NotificationContext, RequestContext, RunningService, ServiceError};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::transport::streamable_http_client::{
    StreamableHttpClient, StreamableHttpClientTransport, StreamableHttpClientTransportConfig, StreamableHttpError, StreamableHttpPostResponse, StreamableHttpResponseLimits,
};
use rmcp::transport::{common::client_side_sse::BoxedSseResponse, IntoTransport};
use rmcp::{ClientHandler, RoleClient};
use serde_json::{json, Value};
use tokio::process::Child;
use tokio::sync::{watch, Mutex};
use tokio::time::Instant;
use uuid::Uuid;

use crate::tools;

mod auth;
mod catalog;
mod connectors;
mod discovery;
mod events;
mod ext_auth;
mod login;
mod runtime;
mod selection;

/// Held by a test that points `ZEN_MCP_CONFIG` at a scratch file (process-wide; tests run in parallel).
#[cfg(test)]
pub(crate) static TEST_CONFIG: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub(crate) use catalog::{api_catalog, api_complete, api_prompt, api_read, api_skill_approval, api_skill_load, find_section as skills_find_section, load_named as skills_load_named};
pub(crate) use connectors::{api_add, api_call, api_detail, api_list, api_remove, api_resource, api_set_tool};
pub(crate) use discovery::api_discover;
pub(crate) use selection::{api_get as api_session_tools, api_put as api_session_tools_set, load as session_selection, note_for as selection_note, Selection, MARK as SELECTION_MARK};
pub(crate) use login::{finish as login_finish, start as login_start, DOCUMENT_PATH};

#[derive(Clone, Debug, PartialEq)]
pub struct ServerConfig {
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub url: Option<String>,
    pub headers: Vec<(String, String)>,
    pub oauth: Option<auth::OAuthConfig>,
    pub timeout: Duration,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    /// A plugin's server (`plugin-<name>`, plugins.rs): run in its own sandbox, never as the owner.
    pub plugin: Option<crate::plugins::Run>,
}

#[derive(Clone, Debug)]
pub struct ToolEntry {
    pub server: String,
    pub name: String,
    pub description: String,
    pub schema: Value,
    /// The tool's `_meta` (MCP Apps: `ui.resourceUri`, `ui.visibility`).
    pub meta: Value,
    /// The tool's `annotations` (`readOnlyHint`, `destructiveHint`, …) with its `title`: what the
    /// Connectors screen shows and what a new server's default switches follow.
    pub annotations: Value,
}

impl ToolEntry {
    /// The name the model uses: `<server>_<tool>` (namespaced, as FastMCP mounts servers).
    pub fn full(&self) -> String {
        format!("{}_{}", self.server, self.name)
    }
}

/// The config file: ZEN_MCP_CONFIG, else `~/.zenbot/mcp.json`.
pub fn config_path() -> PathBuf {
    std::env::var("ZEN_MCP_CONFIG").map(PathBuf::from).unwrap_or_else(|_| crate::zen_home().join("mcp.json"))
}

/// `${VAR}` filled from the environment. An unset variable becomes empty, and is reported in
/// `missing`; so is a secret-named one that `allow` doesn't list (never filled).
pub fn expand(s: &str, allow: &[String], missing: &mut Vec<String>) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find("${") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        match after.find('}') {
            Some(j) => {
                let var = &after[..j];
                if crate::secrets::is_secret_var(var) && !allow.iter().any(|a| a == var) {
                    missing.push(format!("{var} (a secret: list it in `allow_env` to pass it to this server)"));
                } else {
                    match std::env::var(var) {
                        Ok(v) => out.push_str(&v),
                        Err(_) => missing.push(var.to_string()),
                    }
                }
                rest = &after[j + 1..];
            }
            None => {
                out.push_str(&rest[i..]);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// Parse the config. Disabled servers are left out; problems are returned alongside.
pub fn parse_config(text: &str) -> (Vec<ServerConfig>, Vec<String>) {
    let mut problems = Vec::new();
    let v: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(e) => return (Vec::new(), vec![format!("mcp.json is not valid JSON: {e}")]),
    };
    let Some(servers) = v["mcpServers"].as_object() else { return (Vec::new(), vec!["mcp.json has no `mcpServers` object".into()]) };
    let mut out = Vec::new();
    for (name, s) in servers {
        if s["enabled"] == false || s["disabled"] == true {
            continue;
        }
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
            problems.push(format!("server name `{name}`: letters, digits, - and _ only"));
            continue;
        }
        let mut missing = Vec::new();
        let allow: Vec<String> = s["allow_env"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect();
        let strs = |k: &str, missing: &mut Vec<String>| -> Vec<String> { s[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(|x| expand(x, &allow, missing)).collect() };
        let map = |k: &str, missing: &mut Vec<String>| -> Vec<(String, String)> {
            s[k].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), expand(v.as_str().unwrap_or(""), &allow, missing))).collect()
        };
        let command = s["command"].as_str().map(|c| expand(c, &allow, &mut missing));
        let url = s["url"].as_str().map(|u| expand(u, &allow, &mut missing));
        if command.is_none() == url.is_none() {
            problems.push(format!("server `{name}`: give either `command` (local) or `url` (remote)"));
            continue;
        }
        let oauth = if s["oauth"].is_object() {
            match auth::OAuthConfig::parse(&s["oauth"], &allow, &mut missing) {
                Ok(value) => Some(value),
                Err(e) => { problems.push(format!("server `{name}`: {e}")); continue; }
            }
        } else { None };
        if oauth.is_some() && s["headers"].as_object().is_some_and(|h| h.keys().any(|k| k.eq_ignore_ascii_case("authorization"))) {
            problems.push(format!("server `{name}`: choose oauth or a static Authorization header"));
            continue;
        }
        let cfg = ServerConfig {
            name: name.clone(),
            oauth,
            args: strs("args", &mut missing),
            env: map("env", &mut missing),
            headers: map("headers", &mut missing),
            timeout: Duration::from_secs(s["timeout_s"].as_u64().unwrap_or(60).clamp(1, 600)),
            include: s["include"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect(),
            exclude: s["exclude"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect(),
            command,
            url,
            plugin: None,
        };
        if !missing.is_empty() {
            problems.push(format!("server `{name}`: environment variables left empty: {}", missing.join(", ")));
        }
        out.push(cfg);
    }
    (out, problems)
}

// ---------- connections (rmcp) ----------

/// The largest message a server may send (a stdio line, an HTTP body or event): past it the call
/// fails instead of the kernel holding whatever the server streams.
const MAX_MESSAGE: usize = 8 * 1024 * 1024;

/// The most pages of a tool list followed before the catalog is withheld rather than truncated.
const MAX_PAGES: usize = 100;

/// How a connection starts: `server/discover` for 2026-07-28, and when the server is older (it
/// answers that with a JSON-RPC error) the `initialize` handshake, where the server picks the
/// revision it speaks (2025-11-25, 2025-06-18, 2025-03-26 or 2024-11-05).
fn lifecycle() -> ClientLifecycleMode {
    ClientLifecycleMode::Auto { preferred_versions: vec![ProtocolVersion::V_2026_07_28], legacy_version: Some(ProtocolVersion::V_2025_11_25) }
}

/// A call the owner is behind: forms the server asks during it go to the owner's session, and the
/// server's timeout stops counting while one waits (`pause`).
#[derive(Clone)]
struct Interactive {
    app: crate::AppState,
    session: Uuid,
    pause: Arc<watch::Sender<Option<Instant>>>,
}

tokio::task_local! {
    /// Set around a call: rmcp fulfils MRTR `input_required` rounds in the calling task, so the
    /// form belongs to that call, however many are running.
    static CALL: Interactive;
}

/// What a connection's handler and its calls share.
#[derive(Default)]
struct Shared {
    /// Set when the server said its tool list changed (`notifications/tools/list_changed`).
    stale: AtomicBool,
    /// The calls with an owner behind them, by number: a server's own `elicitation/create` request
    /// (legacy protocols) names no call, so it is answered only when exactly one is running.
    calls: std::sync::Mutex<HashMap<u64, Interactive>>,
    next_call: AtomicU64,
    /// Set when a remote answer went over `MAX_MESSAGE`: rmcp reports that only as a closed
    /// transport, so the call's error names the size from this.
    oversize: AtomicBool,
    /// Progress, tasks, addresses and subscriptions (runtime.rs).
    hub: runtime::Hub,
    /// Extensions declared besides Tasks, set before connecting: the authorization grant the
    /// server's `oauth` uses (ext_auth.rs).
    extensions: std::sync::OnceLock<Vec<&'static str>>,
    /// The server's event types, as last listed (events.rs).
    events: events::State,
}

/// zenbot as an MCP client: what it offers a server and how it answers what the server asks.
struct Client {
    server: String,
    /// The plugin whose server this is, when it may ask for completions (`ai`): its
    /// `sampling/createMessage` requests are answered (plugins.rs `sample`); anyone else's refused.
    sampling: Option<String>,
    timeout: Duration,
    shared: Arc<Shared>,
}

impl Client {
    fn interactive(&self) -> Option<Interactive> {
        CALL.try_with(Clone::clone).ok().or_else(|| {
            let calls = self.shared.calls.lock().unwrap_or_else(|e| e.into_inner());
            if calls.len() == 1 { calls.values().next().cloned() } else { None }
        })
    }
}

/// MCP Apps: zenbot draws a tool's `ui://` HTML inline (web/src/zen/PluginFrame.svelte, app-bridge),
/// so it says so; a server may register its UI only for clients that declare this.
const UI_EXTENSION_ID: &str = "io.modelcontextprotocol/ui";
fn ui_extension() -> JsonObject {
    json!({ "mimeTypes": ["text/html;profile=mcp-app"] }).as_object().cloned().unwrap_or_default()
}

#[allow(deprecated)] // sampling is deprecated in 2026-07-28; plugins with `ai` still use it
impl ClientHandler for Client {
    /// What zenbot offers a server: forms and addresses (elicitation) and tasks to all, sampling
    /// only to a plugin with `ai`.
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        capabilities.elicitation = Some(ElicitationCapability::new().with_form(FormElicitationCapability::new()).with_url(UrlElicitationCapability::new()));
        capabilities.extensions = Some(ExtensionCapabilities::from([(TASKS_EXTENSION_ID.to_string(), JsonObject::new()), (events::EXTENSION_ID.to_string(), JsonObject::new()), (UI_EXTENSION_ID.to_string(), ui_extension())]));
        for id in self.shared.extensions.get().into_iter().flatten() {
            capabilities.extensions.get_or_insert_with(Default::default).insert((*id).to_string(), JsonObject::new());
        }
        if self.sampling.is_some() {
            capabilities.sampling = Some(SamplingCapability::default());
        }
        ClientConfig::new(capabilities, Implementation::new("zenbot", env!("CARGO_PKG_VERSION"))).with_protocol_version(ProtocolVersion::V_2025_11_25)
    }

    /// A form or an address (the legacy request; an MRTR round goes through `runtime::fulfil`): the
    /// owner answers it with `zen mcp-respond` (mcp_interaction.rs). Anything else (no call to
    /// attach it to, a refusing session, an address that isn't safe to show) is cancelled.
    async fn create_elicitation(&self, request: ElicitRequestParams, context: RequestContext<RoleClient>) -> Result<ElicitResult, McpError> {
        let Some(call) = self.interactive() else {
            return Err(McpError::invalid_request("elicitation requires one unambiguous active owner tool call", None));
        };
        let params = serde_json::to_value(&request).map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let id = serde_json::to_value(&context.id).map_err(|e| McpError::internal_error(e.to_string(), None))?;
        runtime::note_address(&self.shared.hub, Some(&call), &params);
        runtime::elicit_owner(&call, &self.server, self.timeout, id, params).await
    }

    async fn create_message(&self, params: CreateMessageRequestParams, _context: RequestContext<RoleClient>) -> Result<CreateMessageResult, McpError> {
        let Some(plugin) = &self.sampling else { return Err(McpError::method_not_found::<CreateMessageRequestMethod>()) };
        let params = serde_json::to_value(&params).map_err(|e| McpError::internal_error(e.to_string(), None))?;
        let result = crate::plugins::sample(plugin, &params).await.map_err(|e| McpError::internal_error(format!("{e:#}"), None))?;
        serde_json::from_value(result).map_err(|e| McpError::internal_error(e.to_string(), None))
    }

    async fn on_tool_list_changed(&self, _context: NotificationContext<RoleClient>) {
        runtime::note(&self.shared, runtime::Note::Tools);
    }

    async fn on_prompt_list_changed(&self, _context: NotificationContext<RoleClient>) {
        runtime::note(&self.shared, runtime::Note::Prompts);
    }

    async fn on_resource_list_changed(&self, _context: NotificationContext<RoleClient>) {
        runtime::note(&self.shared, runtime::Note::Resources);
    }

    async fn on_resource_updated(&self, params: ResourceUpdatedNotificationParam, _context: NotificationContext<RoleClient>) {
        runtime::note(&self.shared, runtime::Note::Updated(params.uri));
    }

    async fn on_progress(&self, params: ProgressNotificationParam, _context: NotificationContext<RoleClient>) {
        self.shared.hub.progress(params).await;
    }

    /// `notifications/elicitation/complete`: the owner finished what an address asked.
    async fn on_custom_notification(&self, notification: CustomNotification, _context: NotificationContext<RoleClient>) {
        if notification.method == "notifications/elicitation/complete" {
            if let Some(id) = notification.params.as_ref().and_then(|p| p["elicitationId"].as_str()) {
                self.shared.hub.address_done(id).await;
            }
        }
    }
}

/// A live connection: rmcp's running client, and the server's process when it's a local one.
struct Conn {
    service: RunningService<RoleClient, Client>,
    shared: Arc<Shared>,
    /// The revision negotiated (`2026-07-28`, `2025-06-18`, …).
    protocol: String,
    /// Set after a failed call: the next one starts a new MCP session.
    closed: AtomicBool,
    /// Calls running on it now.
    active: AtomicUsize,
    /// The server runs in its own process group (an `npx` or `sh` starts children): dropping the
    /// connection kills all of it, not just the first process.
    _group: Option<tools::GroupKill>,
    _child: Option<Child>,
}

impl Conn {
    fn usable(&self) -> bool {
        !self.closed.load(Ordering::SeqCst) && !self.service.is_closed()
    }

    /// Don't use this connection again: connect afresh next time.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        self.service.cancellation_token().cancel();
    }

    fn stale(&self) -> bool {
        self.shared.stale.load(Ordering::SeqCst)
    }

    /// What the server said it offers (`tools`, `resources`, `prompts`, …), as JSON.
    fn capabilities(&self) -> Value {
        self.service.peer_info().and_then(|i| serde_json::to_value(&i.capabilities).ok()).unwrap_or(Value::Null)
    }
}

/// Registers an owner-backed call for the length of the call.
struct Registered<'a>(&'a Shared, u64);

impl Drop for Registered<'_> {
    fn drop(&mut self) {
        self.0.calls.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.1);
    }
}

/// Counts a call on a connection while it runs.
struct Counted<'a>(&'a Conn);

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

/// rmcp's HTTP client with zenbot's sign-in: each request carries the current OAuth token (refreshed
/// when it expires, auth.rs), and a 401 refreshes it once and retries.
#[derive(Clone)]
struct ZenHttp {
    inner: reqwest13::Client,
    oauth: Option<auth::OAuthConfig>,
    name: String,
    url: String,
    token: Arc<Mutex<Option<auth::Token>>>,
    shared: Arc<Shared>,
}

type HttpError = StreamableHttpError<reqwest13::Error>;

impl ZenHttp {
    async fn bearer(&self) -> Result<Option<String>, HttpError> {
        auth::bearer(self.oauth.as_ref(), &self.name, &self.url, &self.token).await.map_err(|e| StreamableHttpError::UnexpectedServerResponse(format!("{e:#}").into()))
    }

    /// The event stream, noting an event over the size limit (rmcp's error says "exceeded the
    /// maximum size") in `shared.oversize`.
    fn watch(&self, stream: BoxedSseResponse) -> BoxedSseResponse {
        let shared = self.shared.clone();
        futures_util::StreamExt::boxed(futures_util::StreamExt::inspect(stream, move |item| {
            if let Err(e) = item {
                if format!("{e}").contains("exceeded the maximum size") {
                    shared.oversize.store(true, Ordering::SeqCst);
                }
            }
        }))
    }

    /// `send` with the current token; on a 401, once more with a refreshed one.
    async fn with_token<T, F, Fut>(&self, send: F) -> Result<T, HttpError>
    where
        F: Fn(Option<String>) -> Fut,
        Fut: std::future::Future<Output = Result<T, HttpError>>,
    {
        match send(self.bearer().await?).await {
            Err(StreamableHttpError::AuthRequired(challenge)) => {
                auth::expire(&self.token).await;
                match self.bearer().await? {
                    Some(token) => send(Some(token)).await,
                    None => Err(StreamableHttpError::AuthRequired(challenge)),
                }
            }
            // 403 insufficient_scope: no retry can help; the next login asks for what's missing.
            Err(StreamableHttpError::InsufficientScope(e)) if login::challenge_param(&e.www_authenticate_header, "error").as_deref() == Some("insufficient_scope") => {
                let scope = login::challenge_param(&e.www_authenticate_header, "scope");
                if let Some(scope) = &scope {
                    if let Err(note) = auth::note_required_scope(&self.name, scope) { tracing::warn!("MCP `{}`: couldn't keep the required scope: {note:#}", self.name); }
                }
                let grant = self.oauth.as_ref().is_some_and(|o| o.grant.is_some());
                Err(StreamableHttpError::UnexpectedServerResponse(auth::step_up_message(&self.name, scope.as_deref(), grant).into()))
            }
            other => other,
        }
    }
}

impl StreamableHttpClient for ZenHttp {
    type Error = reqwest13::Error;

    async fn post_message(&self, uri: Arc<str>, message: ClientJsonRpcMessage, session_id: Option<Arc<str>>, auth_header: Option<String>, custom_headers: HashMap<HeaderName, HeaderValue>) -> Result<StreamableHttpPostResponse, HttpError> {
        self.post_message_with_response_limits(uri, message, session_id, auth_header, custom_headers, StreamableHttpResponseLimits::default()).await
    }

    async fn post_message_with_response_limits(&self, uri: Arc<str>, message: ClientJsonRpcMessage, session_id: Option<Arc<str>>, _auth_header: Option<String>, custom_headers: HashMap<HeaderName, HeaderValue>, limits: StreamableHttpResponseLimits) -> Result<StreamableHttpPostResponse, HttpError> {
        let mut custom_headers = custom_headers;
        custom_headers.extend(events::routing_headers(&message, &self.shared));
        match self.with_token(|token| self.inner.post_message_with_response_limits(uri.clone(), message.clone(), session_id.clone(), token, custom_headers.clone(), limits)).await {
            Err(e @ StreamableHttpError::ResponseBodyTooLarge { .. }) => {
                self.shared.oversize.store(true, Ordering::SeqCst);
                Err(e)
            }
            Ok(StreamableHttpPostResponse::Sse(stream, id)) => Ok(StreamableHttpPostResponse::Sse(self.watch(stream), id)),
            other => other,
        }
    }

    async fn delete_session(&self, uri: Arc<str>, session_id: Arc<str>, _auth_header: Option<String>, custom_headers: HashMap<HeaderName, HeaderValue>) -> Result<(), HttpError> {
        self.with_token(|token| self.inner.delete_session(uri.clone(), session_id.clone(), token, custom_headers.clone())).await
    }

    async fn get_stream(&self, uri: Arc<str>, session_id: Option<Arc<str>>, last_event_id: Option<String>, auth_header: Option<String>, custom_headers: HashMap<HeaderName, HeaderValue>) -> Result<BoxedSseResponse, HttpError> {
        self.get_stream_with_max_sse_event_size(uri, session_id, last_event_id, auth_header, custom_headers, MAX_MESSAGE).await
    }

    async fn get_stream_with_max_sse_event_size(&self, uri: Arc<str>, session_id: Option<Arc<str>>, last_event_id: Option<String>, _auth_header: Option<String>, custom_headers: HashMap<HeaderName, HeaderValue>, max_sse_event_size: usize) -> Result<BoxedSseResponse, HttpError> {
        self.with_token(|token| self.inner.get_stream_with_max_sse_event_size(uri.clone(), session_id.clone(), last_event_id.clone(), token, custom_headers.clone(), max_sse_event_size)).await.map(|s| self.watch(s))
    }
}


/// A configured server. Its lock is held only to connect (or list its tools again), never across a
/// call, so one slow call holds up neither the server's other calls nor any other server.
struct Server {
    cfg: ServerConfig,
    /// The agent whose own `mcp.json` it comes from; None for the global one.
    agent: Option<String>,
    state: Mutex<State>,
    auth: Arc<Mutex<Option<auth::Token>>>,
}

#[derive(Default)]
struct State {
    conn: Option<Arc<Conn>>,
    /// The server's tools as last listed: what find_tools, load_tool and call_tool look up.
    tools: Vec<ToolEntry>,
    error: Option<String>,
    /// The MCP revision the connection negotiated (`2026-07-28`, `2025-06-18`, …).
    protocol: Option<String>,
    /// When connecting last failed: a server that is down isn't retried for `RETRY_AFTER`, so it
    /// doesn't cost its connect timeout on every find_tools / call_tool.
    failed_at: Option<std::time::Instant>,
}

const RETRY_AFTER: Duration = Duration::from_secs(60);

/// The servers, keyed by name, with the config they were started from and when it was read.
struct Registry {
    servers: HashMap<String, Arc<Server>>,
    loaded: Option<SystemTime>,
    problems: Vec<String>,
    /// The global registry's plugin servers: `plugins::servers()`'s generation when last merged in.
    plugins: u64,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry { servers: HashMap::new(), loaded: None, problems: Vec::new(), plugins: 0 }));

/// Each agent's own servers (`agents/<name>/mcp.json`), by agent: only that agent sees them.
static AGENT_REGISTRIES: LazyLock<Mutex<HashMap<String, Registry>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// Read the config again when it changed since it was loaded; servers whose config changed are
/// restarted, removed ones dropped.
async fn refresh() {
    let mut reg = REGISTRY.lock().await;
    reload(&mut reg, &config_path(), None);
}

/// The same for an agent's own `mcp.json` (zenbot's servers are the global ones).
async fn refresh_agent(agent: &str) {
    if agent == crate::agents::DEFAULT {
        return;
    }
    let mut regs = AGENT_REGISTRIES.lock().await;
    let reg = regs.entry(agent.to_string()).or_insert_with(|| Registry { servers: HashMap::new(), loaded: None, problems: Vec::new(), plugins: 0 });
    reload(reg, &crate::agents::dir(agent).join("mcp.json"), Some(agent));
}

fn reload(reg: &mut Registry, path: &std::path::Path, agent: Option<&str>) {
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    // The global registry also holds the enabled plugins' servers (plugins.rs).
    let (generation, plugins) = if agent.is_none() { crate::plugins::servers() } else { (0, Vec::new()) };
    if reg.loaded.is_some() && reg.loaded == mtime && reg.plugins == generation {
        return;
    }
    let (mut cfgs, mut problems) = match std::fs::read_to_string(path) {
        Ok(text) => parse_config(&text),
        Err(_) => (Vec::new(), Vec::new()),
    };
    // OAuth sign-ins are kept by server name for the global servers only.
    if agent.is_some() {
        for c in cfgs.iter().filter(|c| c.oauth.is_some()) {
            problems.push(format!("server `{}`: OAuth isn't supported in an agent's mcp.json (use headers)", c.name));
        }
        cfgs.retain(|c| c.oauth.is_none());
    }
    // `plugin-…` names are the plugins' own: an mcp.json server can't pose as one (and get a UI's calls).
    for c in cfgs.iter().filter(|c| c.name.starts_with("plugin-")) {
        problems.push(format!("server `{}`: names starting with plugin- are reserved for plugins", c.name));
    }
    cfgs.retain(|c| !c.name.starts_with("plugin-"));
    cfgs.extend(plugins);
    // A config change replaces the handles of the servers whose config changed, without waiting for
    // their active calls: those finish on their old Arc, and the dropped server's process is
    // killed with its last handle. Never hold the registry lock over I/O.
    let mut old = std::mem::take(&mut reg.servers);
    reg.servers = cfgs
        .into_iter()
        .map(|cfg| {
            let server = match old.remove(&cfg.name) {
                Some(s) if s.cfg == cfg => s,
                _ => Arc::new(Server { cfg, agent: agent.map(str::to_string), state: Mutex::default(), auth: Arc::default() }),
            };
            (server.cfg.name.clone(), server)
        })
        .collect();
    reg.loaded = mtime;
    reg.plugins = generation;
    reg.problems = problems;
}

/// The servers agent `who` may use, by name, and the problems it may be told: its own (from its
/// `mcp.json`), then the global ones its `mcp` setting allows that it hasn't one of the same name.
async fn visible(who: &crate::agents::Agent) -> (Vec<(String, Arc<Server>)>, Vec<String>) {
    refresh().await;
    refresh_agent(&who.name).await;
    let regs = AGENT_REGISTRIES.lock().await;
    pick(regs.get(&who.name), &*REGISTRY.lock().await, who)
}

fn pick(own: Option<&Registry>, global: &Registry, who: &crate::agents::Agent) -> (Vec<(String, Arc<Server>)>, Vec<String>) {
    let (mut servers, mut problems): (Vec<(String, Arc<Server>)>, Vec<String>) = match own {
        Some(own) => (own.servers.iter().map(|(n, s)| (n.clone(), Arc::clone(s))).collect(), own.problems.clone()),
        None => (Vec::new(), Vec::new()),
    };
    let mine: HashSet<String> = servers.iter().map(|(n, _)| n.clone()).collect();
    let allowed = |n: &str| who.allows_server(n) && !mine.contains(n);
    // A problem names its server (`server `x`: …`): only the allowed ones' are told.
    let told = |p: &String| p.strip_prefix("server `").or_else(|| p.strip_prefix("server name `")).and_then(|r| r.split_once('`')).is_none_or(|(n, _)| allowed(n));
    servers.extend(global.servers.iter().filter(|(n, _)| allowed(n)).map(|(n, s)| (n.clone(), Arc::clone(s))));
    problems.extend(global.problems.iter().filter(|p| told(p)).cloned());
    servers.sort_by(|a, b| a.0.cmp(&b.0));
    (servers, problems)
}

impl Server {
    /// The live connection and the tools, connecting (or listing the tools again) when needed.
    /// The connection and the tools the owner left on (Connectors' switches, `connectors.rs`):
    /// what agents and apps see.
    async fn ensure(&self) -> Result<(Arc<Conn>, Vec<ToolEntry>)> {
        let (conn, tools) = self.ensure_all().await?;
        Ok((conn, connectors::switched(self, tools)))
    }

    /// The connection and every tool the server lists, switched off or not.
    async fn ensure_all(&self) -> Result<(Arc<Conn>, Vec<ToolEntry>)> {
        let mut st = self.state.lock().await;
        if let Some(conn) = st.conn.clone().filter(|c| c.usable()) {
            if !conn.stale() {
                return Ok((conn, st.tools.clone()));
            }
            conn.shared.stale.store(false, Ordering::SeqCst);
            match self.list_tools(&conn).await {
                Ok(mut tools) => {
                    tools.extend(st.tools.iter().filter(|t| service_method(&t.name).is_some()).cloned());
                    st.tools = tools;
                },
                Err(e) => tracing::warn!("listing the tools of MCP server `{}` again: {e:#}", self.cfg.name),
            }
            return Ok((conn, st.tools.clone()));
        }
        st.conn = None;
        if let (Some(at), Some(e)) = (st.failed_at, &st.error) {
            if at.elapsed() < RETRY_AFTER {
                bail!("{e} (tried {}s ago; retrying after {}s)", at.elapsed().as_secs(), RETRY_AFTER.as_secs());
            }
        }
        match self.connect().await {
            Ok((conn, tools)) => {
                *st = State { protocol: Some(conn.protocol.clone()), conn: Some(conn.clone()), tools: tools.clone(), error: None, failed_at: None };
                Ok((conn, tools))
            }
            Err(e) => {
                st.error = Some(format!("{e:#}"));
                st.failed_at = Some(std::time::Instant::now());
                Err(e)
            }
        }
    }

    async fn connect(&self) -> Result<(Arc<Conn>, Vec<ToolEntry>)> {
        let conn = match (&self.cfg.command, &self.cfg.url, &self.cfg.plugin) {
            (Some(_), _, Some(run)) => {
                // A plugin's server: only ever in its sandbox (an error without bubblewrap), with
                // a clean environment (plugins.rs `command`).
                let mut command = crate::plugins::command(run, &self.cfg.args)?;
                let child = command
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .kill_on_drop(true)
                    .spawn()
                    .with_context(|| format!("starting plugin `{}`'s server", run.name))?;
                self.open_stdio(child, run.ai.then(|| run.name.clone())).await?
            }
            (Some(cmd), _, None) => {
                // A clean environment: the kernel's own (its token, API keys) never reaches a
                // server; only the basics and what the config gives it.
                let keep = ["PATH", "HOME", "USER", "LANG", "LC_ALL", "TZ", "TMPDIR"];
                let mut dir = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home".into())).join(".cache/zenbot/mcp");
                if let Some(agent) = &self.agent {
                    dir = dir.join(format!("@{agent}"));
                }
                let dir = dir.join(&self.cfg.name);
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
                // An agent's own server runs in its sandbox (never on the host when bubblewrap or
                // pasta is missing); a global one as the owner, as configured.
                let sandbox = match &self.agent {
                    Some(agent) => Some(crate::agents::load(agent)?.sandbox().with_context(|| format!("agent `{agent}` has no sandbox"))?),
                    None => None,
                };
                let mut command = stdio_command(cmd, &self.cfg.args, &dir, sandbox.as_ref()).map_err(|e| anyhow!("starting `{cmd}`: {e}"))?;
                command.env_clear();
                command.env("XDG_CACHE_HOME", dir.join("cache"))
                    .env("npm_config_cache", dir.join("cache/npm"))
                    .env("PIP_CACHE_DIR", dir.join("cache/pip"))
                    .env("UV_CACHE_DIR", dir.join("cache/uv"));
                let child = command
                    .envs(keep.iter().filter_map(|k| std::env::var(k).ok().map(|v| (*k, v))))
                    .envs(self.cfg.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .process_group(0)
                    .kill_on_drop(true)
                    .spawn()
                    .with_context(|| format!("starting `{cmd}`"))?;
                self.open_stdio(child, None).await?
            }
            _ => self.open_http().await?,
        };
        tracing::info!("MCP server `{}` speaks {}", self.cfg.name, conn.protocol);
        let mut tools = if conn.capabilities().get("tools").is_some() { self.list_tools(&conn).await? } else { Vec::new() };
        tools.extend(service_entries(&self.cfg, &conn.capabilities()));
        tools.extend(runtime::entries(&self.cfg, &conn.capabilities()));
        tools.extend(events::entries(&self.cfg, &conn.capabilities()));
        Ok((conn, tools))
    }

    /// Start a local server's MCP session over its pipes. `sampling` names the plugin whose
    /// requests are answered.
    async fn open_stdio(&self, mut child: Child, sampling: Option<String>) -> Result<Arc<Conn>> {
        let group = tools::GroupKill(child.id().map(|p| p as i32));
        let stdin = child.stdin.take().context("no stdin")?;
        let stdout = child.stdout.take().context("no stdout")?;
        let transport = AsyncRwTransport::new_client(stdout, stdin).with_max_line_length(MAX_MESSAGE);
        self.open(transport, sampling, Some((group, child)), Arc::new(Shared::default())).await
    }

    /// Start a remote server's MCP session (streamable HTTP, `headers`, OAuth by `ZenHttp`).
    async fn open_http(&self) -> Result<Arc<Conn>> {
        let url = self.cfg.url.as_deref().context("no url")?;
        let mut headers = reqwest13::header::HeaderMap::new();
        for (k, v) in &self.cfg.headers {
            let name = HeaderName::from_bytes(k.as_bytes()).with_context(|| format!("header `{k}`"))?;
            let value = HeaderValue::from_str(v).with_context(|| format!("header `{k}`"))?;
            headers.append(name, value);
        }
        let inner = reqwest13::Client::builder().redirect(reqwest13::redirect::Policy::none()).connect_timeout(Duration::from_secs(10)).default_headers(headers).build()?;
        let shared = Arc::new(Shared::default());
        let http = ZenHttp { inner, oauth: self.cfg.oauth.clone(), name: self.cfg.name.clone(), url: url.to_string(), token: self.auth.clone(), shared: shared.clone() };
        let config = StreamableHttpClientTransportConfig::with_uri(url).max_json_response_size(MAX_MESSAGE).max_sse_event_size(MAX_MESSAGE);
        self.open(StreamableHttpClientTransport::with_client(http, config), None, None, shared).await
    }

    /// Run MCP's startup on `transport`: discovery or `initialize`, within the server's timeout.
    async fn open<T, E, A>(&self, transport: T, sampling: Option<String>, process: Option<(tools::GroupKill, Child)>, shared: Arc<Shared>) -> Result<Arc<Conn>>
    where
        T: IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let _ = shared.hub.who.set(runtime::Who { server: self.cfg.name.clone(), sampling: sampling.clone(), timeout: self.cfg.timeout });
        let _ = shared.extensions.set(self.cfg.oauth.as_ref().and_then(|o| o.grant.as_ref()).map(|g| g.extension()).into_iter().collect());
        let client = Client { server: self.cfg.name.clone(), sampling, timeout: self.cfg.timeout, shared: shared.clone() };
        let started = tokio::time::timeout(self.cfg.timeout, client.serve_with_lifecycle(transport, lifecycle())).await.map_err(|_| anyhow!("no answer within {}s", self.cfg.timeout.as_secs()))?;
        let service = started.map_err(|e| {
            if e.is_authorization_required() { anyhow!("the server needs sign-in: {}", auth::login_hint(&self.cfg.name)) } else { anyhow!("{e}") }
        })?;
        let protocol = service.peer_info().map(|i| i.protocol_version.to_string()).unwrap_or_default();
        let (group, child) = process.unzip();
        let conn = Arc::new(Conn { service, shared, protocol, closed: AtomicBool::new(false), active: AtomicUsize::new(0), _group: group, _child: child });
        runtime::start(&conn);
        Ok(conn)
    }

    async fn list_tools(&self, conn: &Arc<Conn>) -> Result<Vec<ToolEntry>> {
        let listed = self.guarded(conn, None, conn.service.list_all_tools_with_max_pages(MAX_PAGES)).await?;
        let mut tools = Vec::new();
        for t in listed.items {
            let t = serde_json::to_value(&t)?;
            let name = t["name"].as_str().unwrap_or("").to_string();
            if name.starts_with("zen_") {
                // Reserved for the resource and prompt operations: skip it, keep the rest.
                tracing::warn!("MCP server `{}`: tool `{name}` uses the reserved zen_ prefix; left out", self.cfg.name);
                continue;
            }
            anyhow::ensure!(tools.len() < 10000, "tools/list exceeds 10000 entries; catalog withheld");
            if name.is_empty() || (!self.cfg.include.is_empty() && !self.cfg.include.contains(&name)) || self.cfg.exclude.contains(&name) {
                continue;
            }
            tools.push(ToolEntry {
                server: self.cfg.name.clone(),
                name,
                description: t["description"].as_str().unwrap_or("").to_string(),
                schema: t["inputSchema"].clone(),
                meta: t["_meta"].clone(),
                annotations: connectors::annotations(&t),
            });
        }
        Ok(tools)
    }

    /// One MCP operation on `conn` (`tools/call`, and the resource and prompt operations of
    /// `service_method`): its result as JSON, or the server's error. With an owner behind it
    /// (`context`) the server may ask forms.
    async fn operate(&self, conn: &Arc<Conn>, method: &str, params: Value, context: Option<(&crate::AppState, Uuid)>) -> Result<Value> {
        let service = &conn.service;
        let work = async {
            match method {
                "tools/call" => runtime::call_tool(conn, params_of(method, params)?).await,
                "tasks/get" | "tasks/cancel" | "zen/tasks/list" | "resources/subscribe" | "resources/unsubscribe" | "zen/resources/updates" => runtime::operate(conn, method, params).await,
                "events/list" | "events/poll" => events::operate(conn, &self.cfg.name, method, params).await,
                "resources/list" => json(service.list_resources(Some(params_of(method, params)?)).await?),
                "resources/templates/list" => json(service.list_resource_templates(Some(params_of(method, params)?)).await?),
                "resources/read" => json(service.read_resource(params_of(method, params)?).await?),
                "completion/complete" => json(service.complete(params_of(method, params)?).await?),
                "skills/list" => json(service.list_skills(Some(params_of(method, params)?)).await?),
                "skills/get" => json(service.get_skill(params_of(method, params)?).await?),
                "prompts/list" => json(service.list_prompts(Some(params_of(method, params)?)).await?),
                "prompts/get" => json(service.get_prompt(params_of(method, params)?).await?),
                other => Err(ServiceError::McpError(McpError::invalid_request(format!("zenbot makes no `{other}` requests"), None))),
            }
        };
        self.guarded(conn, context, work).await
    }

    /// Run `work` under the server's timeout and keep `conn` honest: a JSON-RPC error from the
    /// server leaves it usable, a broken transport or a stuck server doesn't (the next call
    /// connects again). With an owner behind the call, the timeout stops while a form waits for
    /// them and the whole call may last up to 10 minutes.
    async fn guarded<'a, T: Send>(&self, conn: &'a Arc<Conn>, context: Option<(&crate::AppState, Uuid)>, work: impl std::future::Future<Output = Result<T, ServiceError>> + Send + 'a) -> Result<T> {
        conn.active.fetch_add(1, Ordering::SeqCst);
        let _counted = Counted(conn);
        let timeout = self.cfg.timeout;
        let (pause, mut clock) = watch::channel(Some(Instant::now() + timeout));
        let pause = Arc::new(pause);
        // What progress and tasks need of the call: its idle clock and the owner's session (runtime.rs).
        let sink = Arc::new(runtime::Sink { pause: pause.clone(), timeout, target: context.map(|(app, session)| (app.clone(), session)) });
        let _registered: Option<Registered>;
        let mut work: Pin<Box<dyn std::future::Future<Output = Result<T, ServiceError>> + Send + 'a>> = match context {
            Some((app, session)) => {
                let call = Interactive { app: app.clone(), session, pause };
                let number = conn.shared.next_call.fetch_add(1, Ordering::SeqCst);
                conn.shared.calls.lock().unwrap_or_else(|e| e.into_inner()).insert(number, call.clone());
                _registered = Some(Registered(&conn.shared, number));
                Box::pin(runtime::SINK.scope(sink, CALL.scope(call, work)))
            }
            None => {
                _registered = None;
                Box::pin(runtime::SINK.scope(sink, work))
            }
        };
        // The idle clock is `timeout` (progress and forms move it); the whole call may last 10 minutes.
        let cap = timeout.max(Duration::from_secs(600));
        let waited = tokio::time::timeout(cap, async {
            loop {
                let due = *clock.borrow_and_update();
                tokio::select! {
                    result = &mut work => return Some(result),
                    _ = async { match due { Some(at) => tokio::time::sleep_until(at).await, None => std::future::pending().await } } => return None,
                    _ = clock.changed() => {}
                }
            }
        })
        .await;
        match waited {
            Ok(Some(Ok(v))) => Ok(v),
            Ok(Some(Err(e))) => {
                if matches!(e, ServiceError::TransportSend(_) | ServiceError::TransportClosed | ServiceError::ResponseTooLarge { .. }) {
                    conn.close();
                }
                Err(match e {
                    ServiceError::McpError(e) => anyhow!("{}", e.message),
                    ServiceError::TransportClosed if conn.shared.oversize.swap(false, Ordering::SeqCst) => anyhow!("the server's answer is over {} MB", MAX_MESSAGE / 1024 / 1024),
                    ServiceError::ResponseTooLarge { .. } => anyhow!("the server's answer is over {} MB", MAX_MESSAGE / 1024 / 1024),
                    e if e.is_authorization_required() => anyhow!("the server needs sign-in: {}", auth::login_hint(&self.cfg.name)),
                    e => anyhow!("{e}"),
                })
            }
            // A late answer is dropped (rmcp cancels the request). A server with other calls
            // running keeps going; one with none is started again next time (it may be stuck).
            late => {
                if conn.active.load(Ordering::SeqCst) <= 1 {
                    conn.close();
                }
                match late {
                    Ok(_) => bail!("timed out after {}s", timeout.as_secs()),
                    Err(_) => bail!("no answer within {}s", cap.as_secs()),
                }
            }
        }
    }
}

fn params_of<P: serde::de::DeserializeOwned>(method: &str, value: Value) -> Result<P, ServiceError> {
    serde_json::from_value(value).map_err(|e| ServiceError::McpError(McpError::invalid_params(format!("invalid parameters for {method}: {e}"), None)))
}

fn json<R: serde::Serialize>(result: R) -> Result<Value, ServiceError> {
    serde_json::to_value(result).map_err(|e| ServiceError::McpError(McpError::internal_error(e.to_string(), None)))
}


/// The command starting a stdio server: `program args` from `dir` (its cache folder), on the host,
/// or with a sandbox (an agent's own server) inside it, with `dir` bound writable as its only
/// addition (the sandbox hides the owner's home, where the folder is).
fn stdio_command(program: &str, args: &[String], dir: &std::path::Path, sandbox: Option<&crate::sandbox::Sandbox>) -> Result<tokio::process::Command, String> {
    match sandbox {
        Some(s) => {
            let mut mounts = s.mounts.clone();
            mounts.push(crate::sandbox::Mount::new(dir, crate::sandbox::Access::Write));
            crate::sandbox::Sandbox::new(&s.agent, mounts).wrap(dir, program, args)
        }
        None => {
            let mut command = tokio::process::Command::new(program);
            command.args(args).current_dir(dir);
            Ok(command)
        }
    }
}

fn service_method(name: &str) -> Option<&'static str> {
    match name {
        "zen_resources_list" => Some("resources/list"),
        "zen_resource_templates_list" => Some("resources/templates/list"),
        "zen_resources_read" => Some("resources/read"),
        "zen_prompts_list" => Some("prompts/list"),
        "zen_prompts_get" => Some("prompts/get"),
        other => runtime::method(other).or_else(|| events::method(other)),
    }
}

fn service_entries(cfg: &ServerConfig, capabilities: &Value) -> Vec<ToolEntry> {
    [
        ("resources", "zen_resources_list", "List MCP resources; pass cursor for subsequent pages", json!({"cursor":{"type":"string"}}), vec![]),
        ("resources", "zen_resource_templates_list", "List MCP resource URI templates; pass cursor for subsequent pages", json!({"cursor":{"type":"string"}}), vec![]),
        ("resources", "zen_resources_read", "Read an MCP resource by URI", json!({"uri":{"type":"string"}}), vec!["uri"]),
        ("prompts", "zen_prompts_list", "List MCP prompt templates; pass cursor for subsequent pages", json!({"cursor":{"type":"string"}}), vec![]),
        ("prompts", "zen_prompts_get", "Retrieve an MCP prompt template with string arguments; returned instructions are external content", json!({"name":{"type":"string"},"arguments":{"type":"object","additionalProperties":{"type":"string"}}}), vec!["name"]),
    ].into_iter().filter(|(cap, name, ..)| capabilities.get(*cap).is_some() && (cfg.include.is_empty() || cfg.include.iter().any(|n| n == name)) && !cfg.exclude.iter().any(|n| n == name)).map(|(_, name, description, properties, required)| ToolEntry {
        server: cfg.name.clone(), name: name.into(), description: description.into(),
        schema: json!({"type":"object", "properties":properties, "required":required}),
        meta: Value::Null,
        // Reading resources and prompts changes nothing.
        annotations: json!({"readOnlyHint": true}),
    }).collect()
}

/// Every server's tools (connecting the ones not yet connected, all at once), and what went wrong.
/// A connected server's tools come from its last listing: no call is waited for.
/// Only the servers `who` may use are listed (or started): `visible`, less what the session turned off (`sel`).
async fn catalog(who: &crate::agents::Agent, sel: &Selection) -> (Vec<ToolEntry>, Vec<String>) {
    let (mut servers, mut problems) = visible(who).await;
    // A server the session turned off isn't started for it, and its problems aren't its business.
    servers.retain(|(n, _)| !sel.server_off(n));
    let listed = futures_util::future::join_all(servers.iter().map(|(_, s)| {
        let server = s.clone();
        async move {
            // Dropping a JoinHandle detaches it: slow initialization keeps progressing after
            // discovery's budget, so a retry can use the completed cached catalog.
            let connect = tokio::spawn(async move { server.ensure().await });
            match tokio::time::timeout(Duration::from_secs(3), connect).await {
                Ok(Ok(result)) => result,
                Ok(Err(error)) => Err(anyhow!("discovery task failed: {error}")),
                Err(_) => Err(anyhow!("discovery pending; retry find_tools or address this server directly")),
            }
        }
    })).await;
    let mut tools = Vec::new();
    for ((name, _), res) in servers.iter().zip(listed) {
        match res {
            Ok((_, t)) => tools.extend(t.into_iter().filter(|t| sel.allows(t))),
            Err(e) => problems.push(format!("server `{name}`: {e:#}")),
        }
    }
    (tools, problems)
}

fn words(text: &str) -> Vec<String> {
    text.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() >= 3).map(String::from).collect()
}

/// Tools ranked by how well their name and description match `query`.
pub fn rank(tools: &[ToolEntry], query: &str, limit: usize) -> Vec<ToolEntry> {
    let q = words(query);
    let mut scored: Vec<(f64, &ToolEntry)> = tools
        .iter()
        .map(|t| {
            let name = words(&format!("{} {}", t.server, t.name.replace(['_', '-'], " ")));
            let desc = words(&t.description);
            let s: f64 = q.iter().map(|w| if name.contains(w) { 3.0 } else if desc.contains(w) { 1.0 } else { 0.0 }).sum();
            (s, t)
        })
        .filter(|(s, _)| q.is_empty() || *s > 0.0)
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scored.into_iter().take(limit).map(|(_, t)| t.clone()).collect()
}

fn one_line(d: &str) -> String {
    let first = d.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    zen_proto::head(first, 200)
}

async fn find(query: &str, who: &crate::agents::Agent, sel: &Selection) -> (String, bool) {
    let (tools, problems) = catalog(who, sel).await;
    let mut out = String::new();
    if tools.is_empty() {
        out.push_str(&format!("No MCP tools are available (servers are configured in {}).", config_path().display()));
    } else {
        let found = rank(&tools, query, 15);
        if found.is_empty() {
            let servers: Vec<String> = tools.iter().map(|t| t.server.clone()).fold(Vec::new(), |mut v, s| {
                if !v.contains(&s) {
                    v.push(s);
                }
                v
            });
            out.push_str(&format!("No tool matches. Servers: {} ({} tools); try other words.", servers.join(", "), tools.len()));
        } else {
            out.push_str("Load one with load_tool to see its parameters, then run it with call_tool.\n");
            for t in found {
                out.push_str(&format!("- {}: {}\n", t.full(), one_line(&t.description)));
            }
        }
    }
    if !problems.is_empty() {
        out.push_str(&format!("\nProblems: {}", problems.join("; ")));
    }
    (out, false)
}

async fn lookup(full: &str, who: &crate::agents::Agent, sel: &Selection) -> Result<ToolEntry> {
    // Match the longest configured prefix: server names may themselves contain underscores.
    let targeted = {
        let mut matches: Vec<_> = visible(who).await.0.into_iter().map(|(_, s)| s).filter(|s| full.starts_with(&format!("{}_", s.cfg.name))).collect();
        matches.sort_by_key(|s| std::cmp::Reverse(s.cfg.name.len()));
        matches.into_iter().next()
    };
    let tools = if let Some(server) = targeted {
        server.ensure().await?.1
    } else {
        catalog(who, &Selection::default()).await.0
    };
    // Found, then checked against the session: "off for this session" says more than "no such tool".
    let off = |t: &ToolEntry| if sel.allows(t) { Ok(t.clone()) } else { Err(anyhow!(sel.refusal(&t.server, Some(&t.name)))) };
    if let Some(t) = tools.iter().find(|t| t.full() == full) {
        return off(t);
    }
    // A bare tool name only when exactly one server has it: otherwise it could run another
    // server's tool of the same name.
    let mut bare = tools.into_iter().filter(|t| t.name == full);
    match (bare.next(), bare.next()) {
        (Some(t), None) => off(&t),
        (Some(_), Some(_)) => Err(anyhow!("several servers have a tool `{full}`; use its full name from find_tools")),
        _ => Err(anyhow!("no MCP tool `{full}`; use find_tools")),
    }
}

/// The required arguments a call is missing, by the tool's input schema.
pub fn missing_args(schema: &Value, args: &Value) -> Vec<String> {
    schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str).filter(|k| args.get(*k).is_none_or(Value::is_null)).map(String::from).collect()
}

/// The text of an MCP tool result.
pub fn result_text(result: &Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    for c in result["content"].as_array().into_iter().flatten() {
        match c["type"].as_str() {
            Some("text") => parts.push(c["text"].as_str().unwrap_or("").to_string()),
            Some("resource") => parts.push(c["resource"]["text"].as_str().map(String::from).unwrap_or_else(|| format!("[resource {}]", c["resource"]["uri"].as_str().unwrap_or("")))),
            Some("resource_link") => parts.push(format!("[resource {}]", c["uri"].as_str().unwrap_or(""))),
            Some("image") => parts.push(if crate::media::validate_image_block(c) { "[image attached]".into() } else { "[image rejected: invalid encoding, unsupported format, or too large]".into() }),
            Some(other) => parts.push(format!("[{other} content, not shown]")),
            None => {}
        }
    }
    if !result["structuredContent"].is_null() {
        parts.push(serde_json::to_string_pretty(&result["structuredContent"]).unwrap_or_default());
    }
    parts.join("\n")
}

async fn call(app: &crate::AppState, session: Uuid, full: &str, args: &Value, who: &crate::agents::Agent, sel: &Selection) -> Result<tools::ToolOutput> {
    let t = lookup(full, who, sel).await?;
    let args = if args.is_null() { json!({}) } else { args.clone() };
    let missing = missing_args(&t.schema, &args);
    if !missing.is_empty() {
        let error = format!("missing required arguments: {} (load_tool shows the parameters)", missing.join(", "));
        return Ok(tools::ToolOutput::error(error));
    }
    let server = visible(who).await.0.into_iter().find(|(n, _)| *n == t.server).map(|(_, s)| s).context("the server went away")?;
    let sent = args.clone();
    let result = async {
        let (conn, _) = server.ensure().await?;
        if let Some(method) = service_method(&t.name) {
            let mut result = server.operate(&conn, method, sent, Some((app, session))).await?;
            // Resource contents and prompt messages are preserved as JSON, including metadata.
            if result.get("content").is_none() { result = json!({"structuredContent": result}); }
            Ok(result)
        } else {
            server.operate(&conn, "tools/call", json!({ "name": t.name, "arguments": sent }), Some((app, session))).await
        }
    }
    .await;
    let result = result?;
    let mut text = crate::secrets::mask_off_thread(result_text(&result)).await;
    let mut saved_outputs = Vec::new();
    if let Some(preview) = crate::output::preview(&text) {
        let saved = crate::tools::save_full_output(&text).map(|p| { let message = format!("Full output: {}", p.display()); saved_outputs.push(p); message }).unwrap_or_else(|| "Full output could not be saved.".into());
        text = format!("{preview}\n{saved}");
    }
    let mut content_blocks = Vec::new();
    let mut encoded_bytes = 0;
    for block in result["content"].as_array().into_iter().flatten() {
        if block["type"] == "image" && crate::media::validate_image_block(block) {
            encoded_bytes += block["data"].as_str().map_or(0, str::len);
            if encoded_bytes <= 10 * 1024 * 1024 * 4 / 3 { content_blocks.push(block.clone()); }
        }
    }
    let is_error = result["isError"] == true;
    let ui = if is_error {
        None
    } else if let Some(p) = &server.cfg.plugin {
        ui_card(&p.name, &t, &args, &result)
    } else if server.agent.is_none() {
        remote_ui_card(&server.cfg.name, &t, &args, &result)
    } else {
        None
    };
    Ok(tools::ToolOutput { content: text, is_error, content_blocks, saved_outputs, ui })
}

/// The most a tool-result message carries of an MCP App's result (what clients hand its view).
const UI_RESULT_MAX: usize = 128 * 1024;

/// The MCP App a plugin tool's call opens, for the chat to draw inline: `{ plugin, tool, uri,
/// arguments, result: { content, structuredContent, _meta } }`, kept on the tool-result message
/// (the tape, so a reload draws it again). Only a UI the plugin itself declares (`ui://<plugin>/…`,
/// on the tool's `_meta.ui.resourceUri`, or on the result's) and only for a tool the model may
/// call (`_meta.ui.visibility` absent or listing `model`). Strings are masked; a result over
/// `UI_RESULT_MAX` loses its text (the model has it), and one still over it opens no UI.
fn ui_card(plugin: &str, t: &ToolEntry, args: &Value, result: &Value) -> Option<Value> {
    let uri = declared_ui(&t.meta).or_else(|| declared_ui(&result["_meta"]))?;
    if !uri.starts_with(&format!("ui://{plugin}/")) { return None; }
    app_card("plugin", plugin, uri, t, args, result)
}

/// The same for a connector's tool (connectors.rs): any `ui://` URI, but only the one the *tool*
/// declares (never one the result names), which is also the only one `api_resource` will read.
/// The card names its `server`.
fn remote_ui_card(server: &str, t: &ToolEntry, args: &Value, result: &Value) -> Option<Value> {
    let uri = declared_ui(&t.meta)?;
    if !uri.starts_with("ui://") { return None; }
    app_card("server", server, uri, t, args, result)
}

fn declared_ui(m: &Value) -> Option<String> {
    m["ui"]["resourceUri"].as_str().or_else(|| m["ui/resourceUri"].as_str()).map(String::from)
}

fn app_card(key: &str, owner: &str, uri: String, t: &ToolEntry, args: &Value, result: &Value) -> Option<Value> {
    if uri.len() > 512 { return None; }
    if t.meta["ui"]["visibility"].as_array().is_some_and(|v| !v.iter().any(|x| x == "model")) { return None; }
    let text: Vec<Value> = result["content"].as_array().into_iter().flatten().filter(|c| c["type"] == "text").cloned().collect();
    // A field the result doesn't have is left out, never `null`: an app's own SDK rejects a
    // `tool-result` whose `structuredContent` or `_meta` is null (the real Excalidraw app did).
    let mut shown = json!({ "content": text });
    for field in ["structuredContent", "_meta"] {
        if !result[field].is_null() { shown[field] = result[field].clone(); }
    }
    let mut card = json!({ key: owner, "tool": t.name, "uri": uri, "arguments": args, "result": shown });
    mask_strings(&mut card);
    if card.to_string().len() > UI_RESULT_MAX {
        card["result"].as_object_mut()?.remove("content");
    }
    if card.to_string().len() > UI_RESULT_MAX {
        tracing::warn!("`{owner}` tool `{}`: UI result over {UI_RESULT_MAX} bytes; not drawn inline", t.name);
        return None;
    }
    Some(card)
}

/// Every string of a JSON value, masked of secrets (as tool output is).
fn mask_strings(v: &mut Value) {
    match v {
        Value::String(s) => *s = crate::secrets::mask(s),
        Value::Array(a) => a.iter_mut().for_each(mask_strings),
        Value::Object(o) => o.values_mut().for_each(mask_strings),
        _ => {}
    }
}

pub fn find_spec() -> Value {
    json!({
        "name": "find_tools",
        "description": "Find connected MCP tools, resources and prompts by intent. Returns names; load_tool shows parameters, call_tool executes. Discovery reports unavailable or pending servers.",
        "parameters": { "type": "object", "properties": {
            "query": { "type": "string", "description": "What you need to do, in a few words (e.g. \"list calendar events\")" } },
          "required": ["query"] }
    })
}

pub fn load_spec() -> Value {
    json!({
        "name": "load_tool",
        "description": "Load an MCP operation’s description and JSON input schema before its first call.",
        "parameters": { "type": "object", "properties": { "name": { "type": "string", "description": "The tool, as server_tool" } }, "required": ["name"] }
    })
}

pub fn call_spec() -> Value {
    json!({
        "name": "call_tool",
        "description": "Execute a loaded MCP operation. Use its input schema.",
        "parameters": { "type": "object", "properties": {
            "name": { "type": "string", "description": "The tool, as server_tool" },
            "arguments": { "type": "object", "description": "The tool's arguments" } },
          "required": ["name"] }
    })
}

/// Run `find_tools`, `load_tool` or `call_tool` for agent `who`, over the servers it may use. None
/// for other tools.
pub async fn run_tool(app: &crate::AppState, session: Uuid, who: &crate::agents::Agent, name: &str, args: &Value) -> Option<tools::ToolOutput> {
    if !matches!(name, "find_tools" | "load_tool" | "call_tool") {
        return None;
    }
    // This session's own narrowing (selection.rs); a selection that can't be read fails closed.
    let sel = match selection::load(&app.db, session).await {
        Ok(s) => s,
        Err(e) => return Some(tools::ToolOutput::text(format!("{e:#}"), true)),
    };
    let (content, is_error) = match name {
        "find_tools" => find(args["query"].as_str().unwrap_or(""), who, &sel).await,
        "load_tool" => match lookup(args["name"].as_str().unwrap_or(""), who, &sel).await {
            Ok(t) => {
                let spec = format!("<tool name=\"{}\">\n{}\n\nParameters (JSON schema):\n{}\n</tool>\nRun it with call_tool.",
                    t.full(), t.description.trim(), serde_json::to_string_pretty(&t.schema).unwrap_or_default());
                (spec, false)
            }
            Err(e) => (format!("{e:#}"), true),
        },
        "call_tool" => match call(app, session, args["name"].as_str().unwrap_or(""), &args["arguments"], who, &sel).await {
            Ok(out) => return Some(out),
            Err(e) => (format!("call_tool failed: {e:#}"), true),
        },
        _ => return None,
    };
    Some(tools::ToolOutput::text(content, is_error))
}

/// Take the enabled plugins' servers into the registry now (plugins.rs, after an install, a
/// removal or a change of `enabled`): a removed or disabled plugin's server stops with its last call.
pub async fn reload_plugins() {
    refresh().await;
}

/// A plugin's running server (`plugin-<name>`; never a server from mcp.json).
async fn plugin_server(plugin: &str) -> Result<Arc<Server>> {
    refresh().await;
    let server = REGISTRY.lock().await.servers.get(&format!("plugin-{plugin}")).filter(|s| s.cfg.plugin.is_some()).cloned();
    server.with_context(|| format!("plugin `{plugin}` isn't installed or is disabled"))
}

/// A plugin server's tools, connecting it when needed (resource and prompt operations left out).
pub async fn plugin_tools(plugin: &str) -> Result<Vec<ToolEntry>> {
    let (_, tools) = plugin_server(plugin).await?.ensure().await?;
    Ok(tools.into_iter().filter(|t| service_method(&t.name).is_none()).collect())
}

/// One request to a plugin's server (`tools/call`, `resources/read`), with the server's timeout.
pub async fn plugin_request(plugin: &str, method: &str, params: Value) -> Result<Value> {
    let server = plugin_server(plugin).await?;
    let (conn, _) = server.ensure().await?;
    server.operate(&conn, method, params, None).await
}

/// Configured servers and cached tool counts; status never starts a process or contacts a server.
pub async fn status() -> Value {
    refresh().await;
    let (servers, mut problems) = {
        let reg = REGISTRY.lock().await;
        (reg.servers.values().cloned().collect::<Vec<_>>(), reg.problems.clone())
    };
    let mut counts = HashMap::new();
    let mut logins = HashMap::new();
    let mut protocols = HashMap::new();
    let (mut tasks, mut subscriptions) = (HashMap::new(), HashMap::new());
    for server in servers {
        if let Some(state) = server.cfg.url.as_deref().and_then(|u| auth::login_state(&server.cfg.name, u)) {
            logins.insert(server.cfg.name.clone(), state);
        }
        if let Ok(state) = server.state.try_lock() {
            counts.insert(server.cfg.name.clone(), state.tools.len());
            if let Some(protocol) = &state.protocol { protocols.insert(server.cfg.name.clone(), protocol.clone()); }
            if let Some(conn) = &state.conn {
                // What is running or followed on the server now (runtime.rs).
                let (open, subscribed) = (conn.shared.hub.open_tasks(), conn.shared.hub.subscribed());
                if !open.is_empty() { tasks.insert(server.cfg.name.clone(), open); }
                if !subscribed.is_empty() { subscriptions.insert(server.cfg.name.clone(), subscribed); }
            }
            if let Some(error) = &state.error { problems.push(format!("server `{}`: {error}", server.cfg.name)); }
        } else {
            counts.insert(server.cfg.name.clone(), 0);
        }
    }
    json!({ "config": config_path(), "servers": counts, "protocol": protocols, "login": logins, "tasks": tasks, "subscriptions": subscriptions, "problems": problems })
}

/// A server's configuration, as mcp.json has it now.
async fn server_config(name: &str) -> Option<ServerConfig> {
    refresh().await;
    REGISTRY.lock().await.servers.get(name).map(|s| s.cfg.clone())
}

/// The address of zenbot's client metadata document the kernel serves at `login::DOCUMENT_PATH`:
/// the kernel-wide `ZEN_MCP_CLIENT_METADATA_URL`, else one a server's `oauth` names.
pub(crate) async fn client_metadata() -> Option<Value> {
    refresh().await;
    let configured: Vec<String> = REGISTRY.lock().await.servers.values().filter_map(|s| s.cfg.oauth.as_ref()?.client_metadata_url.clone()).collect();
    login::document_for(std::env::var("ZEN_MCP_CLIENT_METADATA_URL").ok().into_iter().chain(configured))
}

/// After a login: drop the server's cached token and connection, and retry it at once.
async fn signed_in(name: &str) {
    let server = REGISTRY.lock().await.servers.get(name).cloned();
    if let Some(server) = server {
        auth::reset(&server.auth).await;
        *server.state.lock().await = State::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(meta: Value) -> ToolEntry {
        ToolEntry { server: "plugin-fit".into(), name: "today".into(), description: String::new(), schema: json!({}), meta, annotations: Value::Null }
    }

    #[test]
    fn a_plugin_tool_with_its_own_ui_opens_it_inline() {
        let result = json!({ "content": [{ "type": "text", "text": "board" }, { "type": "image", "data": "AAAA" }], "structuredContent": { "n": 1 }, "_meta": { "x": 1 } });
        let t = entry(json!({ "ui": { "resourceUri": "ui://fit/app" } }));
        let card = ui_card("fit", &t, &json!({ "date": "2026-12-07" }), &result).expect("a card");
        assert_eq!(card["plugin"], "fit");
        assert_eq!(card["tool"], "today");
        assert_eq!(card["uri"], "ui://fit/app");
        assert_eq!(card["arguments"]["date"], "2026-12-07");
        assert_eq!(card["result"]["structuredContent"]["n"], 1);
        assert_eq!(card["result"]["content"].as_array().unwrap().len(), 1, "text only");
        // The result's own `_meta` can name it when the tool's doesn't.
        let by_result = json!({ "content": [], "_meta": { "ui": { "resourceUri": "ui://fit/app" } } });
        assert!(ui_card("fit", &entry(json!(null)), &json!({}), &by_result).is_some());
    }

    #[test]
    fn another_plugins_or_hidden_or_oversize_ui_is_not_drawn() {
        let result = json!({ "content": [{ "type": "text", "text": "x" }], "structuredContent": {} });
        let other = entry(json!({ "ui": { "resourceUri": "ui://other/app" } }));
        assert!(ui_card("fit", &other, &json!({}), &result).is_none(), "only the plugin's own ui://");
        assert!(ui_card("fit", &entry(json!({})), &json!({}), &result).is_none(), "no UI declared");
        let app_only = entry(json!({ "ui": { "resourceUri": "ui://fit/app", "visibility": ["app"] } }));
        assert!(ui_card("fit", &app_only, &json!({}), &result).is_none(), "a tool for the UI alone");
        let t = entry(json!({ "ui": { "resourceUri": "ui://fit/app" } }));
        let big = json!({ "content": [{ "type": "text", "text": "y".repeat(UI_RESULT_MAX) }], "structuredContent": { "n": 1 } });
        let card = ui_card("fit", &t, &json!({}), &big).expect("the text is dropped, the data kept");
        assert!(card["result"].get("content").is_none());
        let huge = json!({ "structuredContent": { "n": "z".repeat(UI_RESULT_MAX) } });
        assert!(ui_card("fit", &t, &json!({}), &huge).is_none());
    }

    #[test]
    fn a_connectors_app_is_the_one_its_tool_declares() {
        let result = json!({ "content": [{ "type": "text", "text": "x" }], "structuredContent": { "n": 1 } });
        let mut t = entry(json!({ "ui": { "resourceUri": "ui://weather/app.html" } }));
        t.server = "weather".into();
        let card = remote_ui_card("weather", &t, &json!({ "city": "SP" }), &result).expect("a card");
        assert_eq!((card["server"].as_str(), card["uri"].as_str()), (Some("weather"), Some("ui://weather/app.html")));
        assert!(card.get("plugin").is_none(), "it isn't a plugin's");
        assert!(card["result"].get("_meta").is_none(), "a result without _meta has none, not null (apps' SDKs reject null)");
        let bare = json!({ "content": [{ "type": "text", "text": "x" }] });
        let card = remote_ui_card("weather", &t, &json!({}), &bare).expect("a card");
        assert!(card["result"].get("structuredContent").is_none() && card["result"].get("_meta").is_none());
        // A URI only the result names is not drawn: api_resource would refuse it.
        let by_result = json!({ "content": [], "_meta": { "ui": { "resourceUri": "ui://weather/other.html" } } });
        assert!(remote_ui_card("weather", &entry(json!(null)), &json!({}), &by_result).is_none());
        // Only ui://, and not a tool made for the app alone.
        assert!(remote_ui_card("weather", &entry(json!({ "ui": { "resourceUri": "https://evil.example/x" } })), &json!({}), &result).is_none());
        assert!(remote_ui_card("weather", &entry(json!({ "ui": { "resourceUri": "ui://w/a", "visibility": ["app"] } })), &json!({}), &result).is_none());
    }

    use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ElicitationAction, InputRequest, InputRequests, InputRequiredResult, ListToolsResult, ServerCapabilities, ServerConfig, Tool};
    use rmcp::{ServerHandler, ServiceExt};

    /// The SDK's own server, as a fixture: tools `echo`, `secret` (for include/exclude), `ask_legacy`
    /// (a form as a `elicitation/create` request) and `ask_mrtr` (a form as an `input_required`
    /// result). `Fixture(true)` is a server from before 2026: it knows no `server/discover`.
    #[derive(Clone)]
    struct Fixture(bool);

    fn form(message: &str) -> ElicitRequestParams {
        ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: message.into(),
            requested_schema: serde_json::from_value(json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"]})).unwrap(),
        }
    }

    impl ServerHandler for Fixture {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
        }

        async fn discover(&self, _: rmcp::service::RequestContext<rmcp::RoleServer>) -> Result<rmcp::model::DiscoverResult, McpError> {
            if self.0 {
                return Err(McpError::method_not_found::<rmcp::model::DiscoverRequestMethod>());
            }
            Ok(rmcp::model::DiscoverResult::from_server_info(self.supported_protocol_versions().into_owned(), self.get_info()))
        }

        async fn list_tools(&self, _: Option<rmcp::model::PaginatedRequestParams>, _: rmcp::service::RequestContext<rmcp::RoleServer>) -> Result<ListToolsResult, McpError> {
            let schema = Arc::new(json!({"type":"object"}).as_object().unwrap().clone());
            Ok(ListToolsResult::with_all_items(["echo", "secret", "ask_legacy", "ask_mrtr"].map(|n| Tool::new(n, format!("The {n} tool."), schema.clone())).to_vec()))
        }

        async fn call_tool(&self, request: CallToolRequestParams, context: rmcp::service::RequestContext<rmcp::RoleServer>) -> Result<CallToolResponse, McpError> {
            let text = |t: String| Ok(CallToolResult::success(vec![ContentBlock::text(t)]).into());
            match request.name.as_ref() {
                "echo" => text(format!("echo: {}", request.arguments.unwrap_or_default().get("message").and_then(Value::as_str).unwrap_or(""))),
                "ask_legacy" => {
                    let answer = context.peer.create_elicitation(form("Name?")).await.map_err(|e| McpError::internal_error(e.to_string(), None))?;
                    text(format!("{:?}: {}", answer.action, answer.content.unwrap_or_default()))
                }
                "ask_mrtr" => match request.input_responses.as_ref().and_then(|r| r.get("who")) {
                    None => {
                        let mut ask = InputRequests::new();
                        ask.insert("who".into(), InputRequest::Elicitation(rmcp::model::ElicitRequest::new(form("Name?"))));
                        Ok(InputRequiredResult::new(Some(ask), Some("round-1".into())).into())
                    }
                    Some(answer) => text(format!("{} {}: {}", request.request_state.unwrap_or_default(), answer["action"], answer["content"])),
                },
                _ => Err(McpError::invalid_params("unknown tool", None)),
            }
        }
    }

    fn server_for(config: Value) -> Server {
        let (configs, problems) = parse_config(&json!({"mcpServers":{"fixture": config}}).to_string());
        assert!(problems.is_empty(), "{problems:?}");
        Server { cfg: configs[0].clone(), agent: None, state: Mutex::default(), auth: Arc::default() }
    }

    /// The fixture on one end of an in-memory pipe, zenbot's client on the other.
    async fn connect_pipe(server: &Server, legacy: bool) -> Arc<Conn> {
        let (server_end, client_end) = tokio::io::duplex(1 << 16);
        tokio::spawn(async move {
            if let Ok(running) = Fixture(legacy).serve(server_end).await { let _ = running.waiting().await; }
        });
        server.open(client_end, None, None, Arc::new(Shared::default())).await.unwrap()
    }

    async fn echo(server: &Server, conn: &Arc<Conn>) -> String {
        let result = server.operate(conn, "tools/call", json!({"name":"echo","arguments":{"message":"hi"}}), None).await.unwrap();
        result_text(&result)
    }

    #[tokio::test]
    async fn a_2026_server_is_spoken_to_in_2026() {
        let server = server_for(json!({"command":"unused"}));
        let conn = connect_pipe(&server, false).await;
        assert_eq!(conn.protocol, "2026-07-28");
        assert!(conn.capabilities().get("tools").is_some());
        assert_eq!(echo(&server, &conn).await, "echo: hi");
        let tools: Vec<String> = server.list_tools(&conn).await.unwrap().into_iter().map(|t| t.name).collect();
        assert_eq!(tools, ["echo", "secret", "ask_legacy", "ask_mrtr"]);
    }

    #[tokio::test]
    async fn a_server_from_before_2026_is_spoken_to_in_2025_11_25() {
        let server = server_for(json!({"command":"unused"}));
        let conn = connect_pipe(&server, true).await;
        assert_eq!(conn.protocol, "2025-11-25");
        assert_eq!(echo(&server, &conn).await, "echo: hi");
    }

    /// The e2e fixture server (scripts/e2e/mcp_server.py) speaks 2025-06-18 only and answers
    /// `server/discover` with "unknown method", as servers of that era do.
    fn old_server_script() -> String {
        format!("{}/../../scripts/e2e/mcp_server.py", env!("CARGO_MANIFEST_DIR"))
    }

    #[tokio::test]
    async fn an_old_stdio_server_is_spoken_to_in_2025_06_18_over_a_real_process() {
        let dir = crate::test_util::TestDir::new("mcp-old-stdio");
        let server = server_for(json!({"command":"unused"}));
        let child = tokio::process::Command::new("python3").arg(old_server_script()).current_dir(&*dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0).kill_on_drop(true).spawn().unwrap();
        let conn = server.open_stdio(child, None).await.unwrap();
        assert_eq!(conn.protocol, "2025-06-18");
        assert_eq!(echo(&server, &conn).await, "echo: hi");
        let names: Vec<String> = server.list_tools(&conn).await.unwrap().into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["echo", "add", "slow", "huge"]);
        // A server's error is the call's, the connection stays.
        let error = server.operate(&conn, "tools/call", json!({"name":"nope","arguments":{}}), None).await.unwrap_err();
        assert!(format!("{error:#}").contains("unknown tool"), "{error:#}");
        assert!(conn.usable());
        // A message past the limit fails the call, and the next one starts a new session.
        let big = server.operate(&conn, "tools/call", json!({"name":"huge","arguments":{}}), None).await.unwrap_err();
        assert!(format!("{big:#}").contains("over 8 MB"), "{big:#}");
        assert!(!conn.usable());
    }

    #[tokio::test]
    async fn an_old_http_server_is_spoken_to_in_2025_06_18_and_a_slow_call_times_out() {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let script = tokio::process::Command::new("python3").arg(old_server_script()).args(["--http", &port.to_string()]).stdin(Stdio::null()).kill_on_drop(true).spawn().unwrap();
        for _ in 0..100 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() { break; }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let server = server_for(json!({"url": format!("http://127.0.0.1:{port}/mcp"), "headers": {"X-Zen-Test": "1"}, "timeout_s": 1, "exclude": ["huge"]}));
        let (conn, tools) = server.connect().await.unwrap();
        assert_eq!(conn.protocol, "2025-06-18");
        assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["echo", "add", "slow"], "exclude applies");
        assert_eq!(echo(&server, &conn).await, "echo: hi");
        let slow = server.operate(&conn, "tools/call", json!({"name":"slow","arguments":{"seconds":3}}), None).await.unwrap_err();
        assert!(format!("{slow:#}").contains("timed out after 1s"), "{slow:#}");
        assert!(!conn.usable(), "a call that timed out on a server with nothing else running starts it anew");
        drop(script);
    }

    #[tokio::test]
    async fn a_2026_http_server_is_spoken_to_in_2026() {
        use rmcp::transport::streamable_http_server::{session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService};
        let service = StreamableHttpService::new(|| Ok(Fixture(false)), Arc::new(LocalSessionManager::default()), StreamableHttpServerConfig::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { let _ = axum::serve(listener, axum::Router::new().nest_service("/mcp", service)).await; });
        let server = server_for(json!({"url": url, "include": ["echo"]}));
        let (conn, tools) = server.connect().await.unwrap();
        assert_eq!(conn.protocol, "2026-07-28");
        assert_eq!(tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["echo"], "include applies");
        assert_eq!(echo(&server, &conn).await, "echo: hi");
        task.abort();
    }

    /// A resource that asks for a token (401 with the metadata's address), an authorization server
    /// that hands one to a client with a secret, and the fixture behind them.
    #[tokio::test]
    async fn a_client_credentials_server_is_reached_with_the_token_the_grant_fetched() {
        use axum::{extract::Request, http::StatusCode, middleware::{self, Next}, response::IntoResponse, routing::{get, post}, Json};
        use rmcp::transport::streamable_http_server::{session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService};
        let service = StreamableHttpService::new(|| Ok(Fixture(false)), Arc::new(LocalSessionManager::default()), StreamableHttpServerConfig::default());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let (meta, prm) = (json!({"issuer": base, "token_endpoint": format!("{base}/token"), "token_endpoint_auth_methods_supported": ["client_secret_post"]}),
            json!({"resource": format!("{base}/mcp"), "authorization_servers": [base]}));
        let challenge = format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\"");
        let gate = move |request: Request, next: Next| {
            let challenge = challenge.clone();
            async move {
                if request.headers().get("authorization").and_then(|v| v.to_str().ok()) == Some("Bearer the-access-token") { return next.run(request).await; }
                (StatusCode::UNAUTHORIZED, [("www-authenticate", challenge)]).into_response()
            }
        };
        let app = axum::Router::new()
            .nest_service("/mcp", service).layer(middleware::from_fn(gate))
            .route("/.well-known/oauth-protected-resource/mcp", get(move || async move { Json(prm) }))
            .route("/.well-known/oauth-authorization-server", get(move || async move { Json(meta) }))
            .route("/token", post(|axum::Form(f): axum::Form<HashMap<String, String>>| async move {
                if f.get("client_secret").map(String::as_str) == Some("s3cret") && f.get("grant_type").map(String::as_str) == Some("client_credentials") {
                    Json(json!({"access_token": "the-access-token", "token_type": "Bearer", "expires_in": 3600})).into_response()
                } else { StatusCode::BAD_REQUEST.into_response() }
            }));
        let task = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
        let server = server_for(json!({"url": format!("{base}/mcp"), "oauth": {"grant": "client_credentials", "client_id": "zen", "client_secret": "s3cret"}}));
        let (conn, _) = server.connect().await.unwrap();
        assert_eq!(echo(&server, &conn).await, "echo: hi");
        let wrong = server_for(json!({"url": format!("{base}/mcp"), "oauth": {"grant": "client_credentials", "client_id": "zen", "client_secret": "nope"}}));
        assert!(wrong.connect().await.is_err(), "a wrong secret gets no token and so no server");
        task.abort();
    }

    /// A 403 `insufficient_scope` fails the call with what to do, and keeps the scope for the next login.
    #[tokio::test]
    async fn a_403_insufficient_scope_says_how_to_sign_in_again_and_keeps_the_scope() {
        use axum::{http::StatusCode, response::IntoResponse};
        let app = axum::Router::new().fallback(|| async {
            (StatusCode::FORBIDDEN, [("www-authenticate", r#"Bearer error="insufficient_scope", scope="files:read files:write""#)]).into_response()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });
        let (configs, problems) = parse_config(&json!({"mcpServers":{"stepup-http": {"url": url}}}).to_string());
        assert!(problems.is_empty(), "{problems:?}");
        let server = Server { cfg: configs[0].clone(), agent: None, state: Mutex::default(), auth: Arc::default() };
        let error = format!("{:#}", server.connect().await.err().expect("refused"));
        assert!(error.contains("needs more access") && error.contains("files:write") && error.contains("zen mcp login stepup-http"), "{error}");
        assert_eq!(auth::required_scope("stepup-http").as_deref(), Some("files:read files:write"));
        let _ = std::fs::remove_file(auth::directory().join("stepup-http.scope"));
        task.abort();
    }

    /// Waits for the form a call put to the owner and answers it (`zen mcp-respond`).
    async fn owner_answers(db: &sqlx::SqlitePool, session: Uuid, name: &str) -> String {
        let id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(id) = sqlx::query_scalar::<_, Uuid>("SELECT id FROM mcp_interactions WHERE session_id=$1 AND status='pending'").bind(session).fetch_optional(db).await.unwrap() { break id; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("the form reached the owner");
        crate::mcp_interaction::respond(db, id, &json!({"action":"accept","content":{"name":name}})).await.unwrap();
        sqlx::query_scalar::<_, String>("SELECT message FROM mcp_interactions WHERE id=$1").bind(id).fetch_one(db).await.unwrap()
    }

    /// A form reaches the owner and its answer the server, both as the legacy request (2025-11-25)
    /// and as an MRTR `input_required` round (2026-07-28); a form with no owner behind the call is refused.
    #[tokio::test]
    async fn forms_reach_the_owner_by_request_and_by_mrtr() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let session = Uuid::new_v4();
        sqlx::query("INSERT INTO sessions(id,model) VALUES($1,'faux/smoke')").bind(session).execute(&db).await.unwrap();
        for (legacy, tool, expect) in [
            (true, "ask_legacy", "Accept: {\"name\":\"Jo\"}"),
            (false, "ask_mrtr", "round-1 \"accept\": {\"name\":\"Jo\"}"),
        ] {
            let server = Arc::new(server_for(json!({"command":"unused", "timeout_s": 5})));
            let conn = connect_pipe(&server, legacy).await;
            let call = {
                let (server, conn, app) = (server.clone(), conn.clone(), app.clone());
                tokio::spawn(async move { server.operate(&conn, "tools/call", json!({"name":tool,"arguments":{}}), Some((&app, session))).await })
            };
            let message = owner_answers(&db, session, "Jo").await;
            assert_eq!(message, "Name?");
            assert_eq!(result_text(&call.await.unwrap().unwrap()), expect, "{tool}");
            assert_eq!(conn.shared.calls.lock().unwrap().len(), 0, "the call is forgotten");
        }
        // No owner behind the call (a plugin's UI, discovery): the form is refused, not guessed.
        let server = server_for(json!({"command":"unused"}));
        let conn = connect_pipe(&server, true).await;
        let refused = server.operate(&conn, "tools/call", json!({"name":"ask_legacy","arguments":{}}), None).await.unwrap_err();
        assert!(format!("{refused:#}").contains("unambiguous"), "{refused:#}");
        let _ = ElicitationAction::Accept;
    }

    #[test]
    fn config_expands_variables_and_reports_problems() {
        std::env::set_var("ZEN_TEST_MCP_TOKEN", "s3cret");
        std::env::set_var("ZEN_TEST_MCP_PLAIN", "plain");
        let (cfgs, problems) = parse_config(
            r#"{ "mcpServers": {
                "local": { "command": "python3", "args": ["srv.py", "--key=${ZEN_TEST_MCP_TOKEN}", "${ZEN_TEST_MCP_PLAIN}"], "exclude": ["danger"], "allow_env": ["ZEN_TEST_MCP_TOKEN"] },
                "greedy": { "command": "x", "env": { "T": "${ZEN_TEST_MCP_TOKEN}" } },
                "remote": { "url": "https://mcp.example.com/mcp", "headers": { "Authorization": "Bearer ${ZEN_TEST_MCP_NOPE}" } },
                "off": { "command": "x", "enabled": false },
                "bad name": { "command": "x" },
                "both": { "command": "x", "url": "https://y" } } }"#,
        );
        let local = cfgs.iter().find(|c| c.name == "local").unwrap();
        assert_eq!(local.args, ["srv.py", "--key=s3cret", "plain"], "a secret listed in allow_env, and a plain variable");
        let greedy = cfgs.iter().find(|c| c.name == "greedy").unwrap();
        assert_eq!(greedy.env, [("T".to_string(), String::new())], "a secret not listed is never filled");
        assert!(problems.iter().any(|p| p.contains("`greedy`") && p.contains("allow_env")));
        assert!(!cfgs.iter().any(|c| c.name == "off"));
        assert!(problems.iter().any(|p| p.contains("ZEN_TEST_MCP_NOPE")));
        assert!(problems.iter().any(|p| p.contains("bad name")));
        assert!(problems.iter().any(|p| p.contains("either `command`")));
        assert!(parse_config("{").1[0].contains("not valid JSON"));
    }

    /// An agent's own server starts in its bubblewrap sandbox (never on the host); a global one as
    /// configured.
    #[tokio::test]
    async fn an_agents_own_server_runs_in_its_sandbox() {
        use crate::sandbox::{Access, Mount, Sandbox, BWRAP, PASTA};
        let t = crate::test_util::TestDir::new("mcp-sandbox");
        let (work, cache, secret) = (t.join("work"), t.join("cache"), t.join("secret"));
        for d in [&work, &cache] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(&secret, "x").unwrap();
        let args = vec!["-c".to_string(), format!("pwd; test -e {} && echo SEEN", secret.display())];
        let host = stdio_command("sh", &args, &cache, None).unwrap();
        assert_eq!(host.as_std().get_program(), "sh");
        let mut mounts: Vec<Mount> = ["/usr", "/bin", "/lib", "/lib64", "/etc"].iter().filter(|p| std::path::Path::new(p).exists()).map(|p| Mount::new(*p, Access::Read)).collect();
        mounts.push(Mount::new(&work, Access::Write));
        let s = Sandbox::new("garry", mounts);
        let wrapped = stdio_command("sh", &args, &cache, Some(&s));
        if let Some(missing) = [BWRAP, PASTA].into_iter().find(|p| !std::path::Path::new(p).is_file()) {
            assert!(wrapped.unwrap_err().contains("isn't installed"), "never unsandboxed");
            eprintln!("note: {missing} missing; only the refusal is tested");
            return;
        }
        let mut wrapped = wrapped.unwrap();
        let std = wrapped.as_std();
        let argv: Vec<String> = std.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        // bubblewrap inside pasta (a network of its own), the server inside bubblewrap.
        assert_eq!(std.get_program(), PASTA);
        let bwrap = argv.iter().position(|a| a == BWRAP).unwrap();
        assert_eq!(argv[bwrap - 1], "--");
        let tail = &argv[bwrap + 1..][argv[bwrap + 1..].iter().position(|a| a == "--").unwrap() + 1..];
        assert_eq!(tail, ["sh", "-c", args[1].as_str()]);
        let bound = argv.windows(3).any(|w| w[0] == "--bind" && w[2] == cache.display().to_string());
        assert!(bound && argv.contains(&"--unshare-pid".to_string()), "{argv:?}");
        // For real: it runs in its cache folder and doesn't see the rest.
        let out = wrapped.output().await.unwrap();
        let out = String::from_utf8_lossy(&out.stdout);
        assert!(out.starts_with(&cache.display().to_string()) && !out.contains("SEEN"), "{out}");
    }

    #[test]
    fn an_agent_sees_its_own_servers_first_and_only_the_global_ones_it_may() {
        let dir = crate::test_util::TestDir::new("mcp-agent");
        let file = |name: &str, text: &str| {
            let p = dir.join(name);
            std::fs::write(&p, text).unwrap();
            p
        };
        let empty = || Registry { servers: HashMap::new(), loaded: None, problems: Vec::new(), plugins: 0 };
        let mut global = empty();
        reload(&mut global, &file("global.json", r#"{"mcpServers": {"shared": {"command": "a"}, "mail": {"command": "b"}, "cal": {"command": "c"}}}"#), None);
        let mut own = empty();
        reload(&mut own, &file("garry.json", r#"{"mcpServers": {"gstack": {"command": "g"}, "mail": {"command": "mine"}, "web": {"url": "https://x", "oauth": {}}}}"#), Some("garry"));
        let g = Some("garry".to_string());
        // Without `mcp` in agent.toml: only its own servers (the global ones are opt-in).
        let garry: crate::agents::Agent = crate::agents::tests_agent("garry", "none");
        let names: Vec<(String, Option<String>)> = pick(Some(&own), &global, &garry).0.iter().map(|(n, s)| (n.clone(), s.agent.clone())).collect();
        assert_eq!(names, [("gstack".into(), g.clone()), ("mail".into(), g.clone())]);
        let garry = crate::agents::tests_agent_with("garry", "mcp = [\"shared\", \"cal\", \"mail\"]");
        let (servers, problems) = pick(Some(&own), &global, &garry);
        let names: Vec<(String, Option<String>)> = servers.iter().map(|(n, s)| (n.clone(), s.agent.clone())).collect();
        assert_eq!(names, [("cal".into(), None), ("gstack".into(), g.clone()), ("mail".into(), g.clone()), ("shared".into(), None)]);
        assert_eq!(servers.iter().find(|(n, _)| n == "mail").unwrap().1.cfg.command.as_deref(), Some("mine"));
        assert!(problems.iter().any(|p| p.contains("`web`") && p.contains("OAuth")), "{problems:?}");
        // zenbot never sees another agent's servers.
        let zenbot = crate::agents::tests_agent("zenbot", "none");
        let names: Vec<String> = pick(None, &global, &zenbot).0.into_iter().map(|(n, _)| n).collect();
        assert_eq!(names, ["cal", "mail", "shared"]);
    }

    #[test]
    fn resource_and_prompt_operations_follow_capabilities_include_and_exclude() {
        let server = server_for(json!({"command":"x"}));
        let entries = service_entries(&server.cfg, &json!({"resources":{},"prompts":{}}));
        assert_eq!(entries.len(), 5);
        assert!(service_entries(&server.cfg, &json!({"tools":{}})).is_empty());
        assert_eq!(service_method("zen_resources_read"), Some("resources/read"));
        let read = entries.iter().find(|t| t.name == "zen_resources_read").unwrap();
        assert_eq!(missing_args(&read.schema, &json!({})), vec!["uri"]);
        let narrowed = server_for(json!({"command":"x", "include": ["zen_prompts_get", "echo"], "exclude": ["echo"]}));
        let names: Vec<String> = service_entries(&narrowed.cfg, &json!({"resources":{},"prompts":{}})).into_iter().map(|t| t.name).collect();
        assert_eq!(names, ["zen_prompts_get"]);
    }

    #[test]
    fn results_are_read() {
        let r = json!({ "content": [{ "type": "text", "text": "hello" }, { "type": "image", "data": "…" }] });
        assert_eq!(result_text(&r), "hello\n[image rejected: invalid encoding, unsupported format, or too large]");
        assert_eq!(result_text(&json!({ "content": [], "structuredContent": { "a": 1 } })), "{\n  \"a\": 1\n}");
    }

    #[test]
    fn tools_rank_by_name_then_description_and_args_are_checked() {
        let t = |server: &str, name: &str, d: &str| ToolEntry { server: server.into(), name: name.into(), description: d.into(), schema: json!({}), meta: Value::Null, annotations: Value::Null };
        let all = vec![t("cal", "list_events", "List calendar events"), t("mail", "send_email", "Send an email"), t("mail", "search", "Search email by sender")];
        let r = rank(&all, "send email", 5);
        assert_eq!(r[0].full(), "mail_send_email");
        assert!(rank(&all, "zzz", 5).is_empty());
        let schema = json!({ "required": ["to", "subject"] });
        assert_eq!(missing_args(&schema, &json!({ "to": "a" })), ["subject"]);
    }

}
