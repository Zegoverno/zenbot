//! Connectors: the owner's remote MCP servers, managed from the web app (Settings → Connectors) and
//! the apps they draw (docs/adr/0004-native-mcp-client.md, steps 2 and 3).
//!
//! - **Servers** are the global entries of `mcp.json` (never a plugin's `plugin-…` server, never an
//!   agent's own). The web app adds one by URL and removes one; both rewrite `mcp.json` (atomically)
//!   and, on removal, forget the server's sign-in. A stdio command is added by hand in `mcp.json`,
//!   never from the browser: it would be a way to run a program as the owner.
//! - **Tool switches** live beside it in `mcp-tools.json`: `{ "<server>": { "managed": bool,
//!   "tools": { "<tool>": bool } } }`. A server added from the web app is *managed*: its tools that
//!   don't declare `readOnlyHint` start off, until the owner turns them on. A server written by hand
//!   keeps every tool on. A switch applies to agents and to apps alike (`Server::ensure` filters),
//!   so an off tool can't be found, loaded or called by anyone. A damaged `mcp-tools.json` fails
//!   closed: only read-only tools stay on.
//! - **Apps** (MCP Apps, SEP-1865): a tool that declares `_meta.ui.resourceUri` opens that `ui://`
//!   resource. `api_resource` reads only a `ui://` URI that one of the server's *on* tools declares,
//!   as `text/html`; `api_call` runs only a tool that is on and visible to apps
//!   (`_meta.ui.visibility`), on that server alone, masked and recorded like a plugin UI's call
//!   (`plugin_calls`, as `mcp:<server>`). The frame's own rules (opaque origin, the resource's CSP)
//!   are the web app's (`PluginFrame.svelte`).
//!
//! Every route is the owner's (the API's token).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use uuid::Uuid;

use super::{auth, config_path, ToolEntry, Server, REGISTRY};
use crate::api::{ApiError, ApiResult};
use crate::AppState;

/// One writer at a time for `mcp.json` and `mcp-tools.json`.
static WRITE: StdMutex<()> = StdMutex::new(());

const MAX_RESOURCE: usize = 8 * 1024 * 1024;

pub(super) fn switches_path() -> PathBuf {
    config_path().with_file_name("mcp-tools.json")
}

/// A tool's `annotations` with its `title` (the protocol has it on the tool and in the annotations).
pub(super) fn annotations(tool: &Value) -> Value {
    let mut a = tool["annotations"].as_object().cloned().unwrap_or_default();
    if let Some(title) = tool["title"].as_str() {
        a.entry("title").or_insert(json!(title));
    }
    Value::Object(a)
}

fn read_only(t: &ToolEntry) -> bool {
    t.annotations["readOnlyHint"] == true
}

#[derive(Default, Clone)]
struct ServerSwitches {
    managed: bool,
    tools: HashMap<String, bool>,
}

#[derive(Default)]
pub(super) struct Switches {
    /// The file is there but isn't what it should be.
    broken: bool,
    servers: HashMap<String, ServerSwitches>,
}

pub(super) fn read_switches() -> Switches {
    let text = match std::fs::read_to_string(switches_path()) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Switches::default(),
        Err(_) => return Switches { broken: true, ..Default::default() },
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else { return Switches { broken: true, ..Default::default() } };
    let servers = map
        .iter()
        .map(|(name, v)| {
            let tools = v["tools"].as_object().into_iter().flatten().filter_map(|(k, b)| b.as_bool().map(|b| (k.clone(), b))).collect();
            (name.clone(), ServerSwitches { managed: v["managed"] == true, tools })
        })
        .collect();
    Switches { broken: false, servers }
}

fn write_switches(sw: &Switches) -> Result<()> {
    let mut out = Map::new();
    let mut names: Vec<_> = sw.servers.keys().collect();
    names.sort();
    for name in names {
        let s = &sw.servers[name];
        let tools: Map<String, Value> = { let mut t: Vec<_> = s.tools.iter().collect(); t.sort(); t.into_iter().map(|(k, v)| (k.clone(), json!(v))).collect() };
        out.insert(name.clone(), json!({ "managed": s.managed, "tools": tools }));
    }
    write_atomic(&switches_path(), &serde_json::to_string_pretty(&Value::Object(out))?)
}

/// Whether a tool is on: the owner's switch, else on for a hand-written server and, for a managed
/// one (and for a damaged file), on only when the tool says it is read-only.
fn is_on(sw: &Switches, server: &str, t: &ToolEntry) -> bool {
    match sw.servers.get(server) {
        Some(s) => s.tools.get(&t.name).copied().unwrap_or_else(|| !s.managed || read_only(t)),
        None => !sw.broken || read_only(t),
    }
}

/// `Server::ensure`'s filter: the switches govern a global server only (a plugin's tools are the
/// plugin's, an agent's own servers are its own).
pub(super) fn switched(server: &Server, tools: Vec<ToolEntry>) -> Vec<ToolEntry> {
    if server.agent.is_some() || server.cfg.plugin.is_some() {
        return tools;
    }
    let sw = read_switches();
    tools.into_iter().filter(|t| is_on(&sw, &server.cfg.name, t)).collect()
}

/// Whether the owner left the tool on in Settings (the same rule `switched` applies): what a
/// session's own selection can only narrow (selection.rs).
pub(super) fn is_global_on(server: &Server, sw: &Switches, t: &ToolEntry) -> bool {
    server.agent.is_some() || server.cfg.plugin.is_some() || is_on(sw, &server.cfg.name, t)
}

/// Write a file the owner alone reads, through a temporary file in the same folder.
pub(super) fn write_atomic(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().context("no folder")?;
    std::fs::create_dir_all(dir)?;
    let mode = std::fs::metadata(path).map(|m| std::os::unix::fs::PermissionsExt::mode(&m.permissions()) & 0o777).unwrap_or(0o600);
    let temporary = dir.join(format!(".{}.tmp", Uuid::new_v4()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode).open(&temporary)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&temporary, path)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&temporary);
    result
}

fn read_config() -> Result<Value> {
    match std::fs::read_to_string(config_path()) {
        Ok(text) => {
            let v: Value = serde_json::from_str(&text).context("mcp.json is not valid JSON; fix it by hand first")?;
            anyhow::ensure!(v["mcpServers"].is_object() || v.get("mcpServers").is_none(), "mcp.json's `mcpServers` isn't an object");
            Ok(v)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => bail!("cannot read mcp.json: {e}"),
    }
}

pub(super) fn err(status: StatusCode, why: impl Into<String>) -> ApiError {
    ApiError(status, why.into())
}
pub(super) fn bad(why: impl Into<String>) -> ApiError {
    err(StatusCode::BAD_REQUEST, why)
}

/// The global, non-plugin server `name` as the registry has it.
pub(super) async fn global(name: &str) -> ApiResult<Arc<Server>> {
    super::refresh().await;
    let server = REGISTRY.lock().await.servers.get(name).filter(|s| s.cfg.plugin.is_none() && s.agent.is_none()).cloned();
    server.ok_or_else(|| err(StatusCode::NOT_FOUND, format!("no connector `{name}` (a plugin's server is managed under Plugins)")))
}

/// The address as the screen may show it: no query, fragment or credentials (they can be secrets).
fn shown(url: &str) -> String {
    match reqwest::Url::parse(url) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
        }
        Err(_) => String::new(),
    }
}

/// `GET /api/mcp/servers`: the connectors, from what is cached (nothing connects).
pub(crate) async fn api_list() -> Json<Value> {
    super::refresh().await;
    let servers: Vec<Arc<Server>> = {
        let reg = REGISTRY.lock().await;
        let mut v: Vec<_> = reg.servers.values().filter(|s| s.cfg.plugin.is_none() && s.agent.is_none()).cloned().collect();
        v.sort_by(|a, b| a.cfg.name.cmp(&b.cfg.name));
        v
    };
    let sw = read_switches();
    let mut out = Vec::new();
    for s in servers {
        let name = &s.cfg.name;
        let (tools, error, protocol) = match s.state.try_lock() {
            // Tool counts are known once the server has connected (a list never connects).
            Ok(st) => (st.protocol.as_ref().map(|_| st.tools.iter().filter(|t| super::service_method(&t.name).is_none()).cloned().collect::<Vec<_>>()), st.error.clone(), st.protocol.clone()),
            Err(_) => (None, None, None),
        };
        out.push(json!({
            "name": name,
            "kind": if s.cfg.url.is_some() { "url" } else { "command" },
            "url": s.cfg.url.as_deref().map(shown),
            "managed": sw.servers.get(name).is_some_and(|x| x.managed),
            "login": s.cfg.url.as_deref().and_then(|u| auth::login_state(name, u)),
            "protocol": protocol,
            "tools": tools.as_ref().map(|t| t.len()),
            "tools_on": tools.as_ref().map(|t| t.iter().filter(|t| is_on(&sw, name, t)).count()),
            "error": error,
        }));
    }
    Json(json!({ "servers": out, "switches_damaged": sw.broken }))
}

fn tool_view(sw: &Switches, server: &str, t: &ToolEntry) -> Value {
    let on = is_on(sw, server, t);
    let ui = t.meta["ui"]["resourceUri"].as_str().or_else(|| t.meta["ui/resourceUri"].as_str());
    json!({
        "name": t.name,
        "title": t.annotations["title"],
        "description": t.description,
        "read_only": read_only(t),
        "destructive": t.annotations["destructiveHint"] == true,
        "on": on,
        "set": sw.servers.get(server).is_some_and(|s| s.tools.contains_key(&t.name)),
        "app": ui,
        "app_only": t.meta["ui"]["visibility"].as_array().is_some_and(|v| !v.iter().any(|x| x == "model")),
    })
}

/// `GET /api/mcp/servers/{name}`: connects, and lists the server's tools with their switches and its
/// prompts and resources. A server that can't be reached still answers, with `error`.
pub(crate) async fn api_detail(UrlPath(name): UrlPath<String>) -> ApiResult<Json<Value>> {
    let server = global(&name).await?;
    let sw = read_switches();
    match server.ensure_all().await {
        Ok((conn, all)) => {
            let caps = conn.capabilities();
            let tools: Vec<Value> = all.iter().filter(|t| super::service_method(&t.name).is_none()).map(|t| tool_view(&sw, &name, t)).collect();
            Ok(Json(json!({
                "name": name, "tools": tools, "protocol": conn.protocol,
                "prompts": caps.get("prompts").is_some(), "resources": caps.get("resources").is_some(),
                "login": server.cfg.url.as_deref().and_then(|u| auth::login_state(&name, u)),
                "error": null,
            })))
        }
        Err(e) => Ok(Json(json!({
            "name": name, "tools": [], "error": crate::secrets::mask(&format!("{e:#}")),
            "login": server.cfg.url.as_deref().and_then(|u| auth::login_state(&name, u)),
        }))),
    }
}

#[derive(Deserialize)]
pub(crate) struct SwitchBody {
    on: bool,
}

/// `PUT /api/mcp/servers/{name}/tools/{tool}` `{ on }`.
pub(crate) async fn api_set_tool(UrlPath((name, tool)): UrlPath<(String, String)>, Json(b): Json<SwitchBody>) -> ApiResult<Json<Value>> {
    let server = global(&name).await?;
    if tool.is_empty() || tool.len() > 200 || tool.starts_with("zen_") {
        return Err(bad("not a tool name"));
    }
    // The tool must be one the server lists (a stale name would sit in the file forever).
    let known = server.state.lock().await.tools.iter().any(|t| t.name == tool);
    if !known {
        return Err(err(StatusCode::NOT_FOUND, format!("`{name}` has no tool `{tool}` (open the connector first, so it is listed)")));
    }
    let _w = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut sw = read_switches();
    if sw.broken {
        return Err(err(StatusCode::CONFLICT, "mcp-tools.json is damaged; fix or remove it first"));
    }
    sw.servers.entry(name.clone()).or_default().tools.insert(tool.clone(), b.on);
    write_switches(&sw).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(Json(json!({ "server": name, "tool": tool, "on": b.on })))
}

#[derive(Deserialize)]
pub(crate) struct AddBody {
    url: String,
    name: Option<String>,
}

/// A server name from its host: `mcp.example.com` → `mcp-example-com`.
fn name_from(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("server");
    let name: String = host.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' }).collect();
    name.trim_matches('-').chars().take(40).collect()
}

/// `POST /api/mcp/servers` `{ url, name? }`: adds a remote server, managed (see the module note).
pub(crate) async fn api_add(Json(b): Json<AddBody>) -> ApiResult<Json<Value>> {
    let url = auth::checked_url(b.url.trim(), "the server's url").map_err(|e| bad(format!("{e:#}")))?;
    // Not the cloud's metadata endpoint or any other link-local address.
    let link_local = match url.host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<std::net::IpAddr>().ok()) {
        Some(std::net::IpAddr::V4(ip)) => ip.is_link_local(),
        Some(std::net::IpAddr::V6(ip)) => (ip.segments()[0] & 0xffc0) == 0xfe80,
        None => false,
    };
    if link_local {
        return Err(bad("a link-local address can't be a connector"));
    }
    let name = b.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(|| name_from(&url));
    if name.is_empty() || name.len() > 40 || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(bad("a name is letters, digits, - and _ (40 at most)"));
    }
    if name.starts_with("plugin-") {
        return Err(bad("names starting with plugin- are the plugins' own"));
    }
    let _w = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut config = read_config().map_err(|e| err(StatusCode::CONFLICT, format!("{e:#}")))?;
    let servers = config.as_object_mut().expect("an object").entry("mcpServers").or_insert_with(|| json!({}));
    let servers = servers.as_object_mut().expect("an object");
    if servers.contains_key(&name) {
        return Err(err(StatusCode::CONFLICT, format!("a server named `{name}` is already configured")));
    }
    if servers.values().any(|s| s["url"].as_str() == Some(url.as_str())) {
        return Err(err(StatusCode::CONFLICT, "that address is already a connector"));
    }
    let mut sw = read_switches();
    if sw.broken {
        return Err(err(StatusCode::CONFLICT, "mcp-tools.json is damaged; fix or remove it first"));
    }
    servers.insert(name.clone(), json!({ "url": url.as_str() }));
    // The switches first: a server must never exist unmanaged for a moment.
    sw.servers.insert(name.clone(), ServerSwitches { managed: true, tools: HashMap::new() });
    let text = serde_json::to_string_pretty(&config).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    write_switches(&sw).and_then(|_| write_atomic(&config_path(), &text)).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    Ok(Json(json!({ "name": name, "url": shown(url.as_str()), "managed": true })))
}

/// `DELETE /api/mcp/servers/{name}`: out of `mcp.json`, its switches and its sign-in gone.
pub(crate) async fn api_remove(UrlPath(name): UrlPath<String>) -> ApiResult<Json<Value>> {
    global(&name).await?;
    let _w = WRITE.lock().unwrap_or_else(|e| e.into_inner());
    let mut config = read_config().map_err(|e| err(StatusCode::CONFLICT, format!("{e:#}")))?;
    let removed = config["mcpServers"].as_object_mut().and_then(|s| s.remove(&name));
    if removed.is_none() {
        return Err(err(StatusCode::NOT_FOUND, format!("`{name}` isn't in mcp.json")));
    }
    let text = serde_json::to_string_pretty(&config).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    write_atomic(&config_path(), &text).map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    let mut sw = read_switches();
    if !sw.broken && sw.servers.remove(&name).is_some() {
        let _ = write_switches(&sw);
    }
    // `name` passed the registry (letters, digits, - and _), so it can't leave the folder.
    let _ = std::fs::remove_file(auth::directory().join(format!("{name}.json")));
    // A removed server's skill approvals go with it: a new server of that name starts unapproved.
    super::catalog::forget(&name);
    Ok(Json(json!({ "removed": name })))
}

#[derive(Deserialize)]
pub(crate) struct ResourceQuery {
    uri: String,
}

/// The `ui://` resources the server's tools that are on declare.
fn declared(tools: &[ToolEntry]) -> Vec<String> {
    tools.iter().filter_map(|t| t.meta["ui"]["resourceUri"].as_str().or_else(|| t.meta["ui/resourceUri"].as_str()).map(String::from)).collect()
}

/// `GET /api/mcp/servers/{name}/resource?uri=ui://…` → `{ uri, mimeType, text, _meta }`: an app's
/// HTML, only when a tool that is on declares that very URI.
pub(crate) async fn api_resource(UrlPath(name): UrlPath<String>, Query(q): Query<ResourceQuery>) -> ApiResult<Json<Value>> {
    let server = global(&name).await?;
    if !q.uri.starts_with("ui://") || q.uri.len() > 512 {
        return Err(err(StatusCode::FORBIDDEN, "an app reads only ui:// resources"));
    }
    let (conn, tools) = server.ensure().await.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    if !declared(&tools).contains(&q.uri) {
        return Err(err(StatusCode::FORBIDDEN, format!("no tool of `{name}` that is on declares {}", q.uri)));
    }
    let r = server.operate(&conn, "resources/read", json!({ "uri": q.uri }), None).await.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    let contents = r["contents"].as_array().cloned().unwrap_or_default();
    let Some(c) = contents.iter().find(|c| c["uri"] == q.uri.as_str()) else {
        return Err(err(StatusCode::NOT_FOUND, format!("{} has no contents", q.uri)));
    };
    if !c["mimeType"].as_str().is_some_and(|m| m.to_ascii_lowercase().starts_with("text/html")) {
        return Err(err(StatusCode::BAD_GATEWAY, "an app's resource is text/html"));
    }
    let text = match (c["text"].as_str(), c["blob"].as_str()) {
        (Some(t), _) => t.to_string(),
        (None, Some(b)) => {
            use base64::Engine;
            let bytes = base64::engine::general_purpose::STANDARD.decode(b).map_err(|_| err(StatusCode::BAD_GATEWAY, "the resource's blob isn't base64"))?;
            String::from_utf8(bytes).map_err(|_| err(StatusCode::BAD_GATEWAY, "the resource isn't text"))?
        }
        _ => return Err(err(StatusCode::BAD_GATEWAY, "the resource has neither text nor blob")),
    };
    if text.len() > MAX_RESOURCE {
        return Err(err(StatusCode::BAD_GATEWAY, "the app is over 8 MB"));
    }
    Ok(Json(json!({ "uri": q.uri, "mimeType": c["mimeType"], "text": text, "_meta": c["_meta"] })))
}

#[derive(Deserialize)]
pub(crate) struct CallBody {
    tool: String,
    #[serde(default)]
    arguments: Value,
    session: Option<String>,
}

/// `POST /api/mcp/servers/{name}/call` `{ tool, arguments, session? }` → the tool's `CallToolResult`,
/// for an app's `tools/call`: that server's tools that are on and meant for apps.
pub(crate) async fn api_call(State(app): State<AppState>, UrlPath(name): UrlPath<String>, Json(b): Json<CallBody>) -> ApiResult<Json<Value>> {
    let server = global(&name).await?;
    let args = match b.arguments {
        Value::Null => json!({}),
        Value::Object(_) => b.arguments,
        _ => return Err(bad("arguments must be an object")),
    };
    let session = match b.session.as_deref() {
        None => None,
        Some(s) => {
            let id = Uuid::parse_str(s).map_err(|_| bad("session must be a session id"))?;
            let known: Option<i64> = sqlx::query_scalar("SELECT 1 FROM sessions WHERE id = $1").bind(id).fetch_optional(&app.db).await?;
            known.ok_or_else(crate::api::not_found)?;
            Some(id)
        }
    };
    // A tool the session turned off is refused here too: an app in the chat is part of the session.
    if let Some(id) = session {
        let selection = super::selection::load(&app.db, id).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
        if selection.tool_off(&name, &b.tool) {
            return Err(err(StatusCode::FORBIDDEN, selection.refusal(&name, Some(&b.tool))));
        }
    }
    let (conn, tools) = server.ensure().await.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("{e:#}")))?;
    let Some(tool) = tools.iter().find(|t| t.name == b.tool && super::service_method(&t.name).is_none()) else {
        return Err(err(StatusCode::NOT_FOUND, format!("`{name}` has no tool `{}` that is on", b.tool)));
    };
    if !crate::plugins::app_visible(&tool.meta) {
        return Err(err(StatusCode::FORBIDDEN, format!("`{}` isn't for apps (_meta.ui.visibility)", b.tool)));
    }
    let started = Instant::now();
    let result = server.operate(&conn, "tools/call", json!({ "name": b.tool, "arguments": args }), None).await;
    let ms = started.elapsed().as_millis() as i64;
    let (result, failed) = match result {
        Ok(r) => {
            let masked = crate::secrets::mask_off_thread(r.to_string()).await;
            (serde_json::from_str(&masked).unwrap_or_else(|_| json!({ "content": [{ "type": "text", "text": "(the result was withheld: masking secrets broke it)" }], "isError": true })), None)
        }
        Err(e) => (Value::Null, Some(crate::secrets::mask_off_thread(format!("{e:#}")).await)),
    };
    let text = result.to_string();
    let is_error = failed.is_some() || result["isError"] == true;
    let label = format!("mcp:{name}");
    let recorded = sqlx::query(
        "INSERT INTO plugin_calls (plugin, caller, tool, session_id, is_error, duration_ms, output_bytes, result_sha256) VALUES ($1, 'ui', $2, $3, $4, $5, $6, sha256_hex($7))",
    )
    .bind(&label)
    .bind(&b.tool)
    .bind(session)
    .bind(is_error)
    .bind(ms)
    .bind(text.len() as i64)
    .bind(&text)
    .execute(&app.db)
    .await;
    if let Err(e) = recorded {
        tracing::error!("recording connector `{name}`'s UI call: {e:#}");
    }
    if let Some(id) = session {
        let shown = crate::secrets::mask(&json!({ "name": format!("{name}_{}", b.tool), "arguments": args }).to_string());
        let recorded = sqlx::query(
            "INSERT INTO tool_calls (session_id, call_id, name, args, is_error, duration_ms, output_bytes, result_sha256, origin) VALUES ($1, $2, 'call_tool', $3, $4, $5, $6, sha256_hex($7), 'ui')",
        )
        .bind(id)
        .bind(format!("ui-{}", Uuid::new_v4()))
        .bind(shown)
        .bind(is_error)
        .bind(ms)
        .bind(text.len() as i64)
        .bind(&text)
        .execute(&app.db)
        .await;
        if let Err(e) = recorded {
            tracing::error!("recording connector `{name}`'s UI call in the session: {e:#}");
        }
    }
    match failed {
        Some(why) => Err(err(StatusCode::BAD_GATEWAY, why)),
        None => Ok(Json(result)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, read_only: Option<bool>) -> ToolEntry {
        ToolEntry {
            server: "s".into(), name: name.into(), description: String::new(), schema: json!({}), meta: Value::Null,
            annotations: read_only.map_or(Value::Null, |r| json!({"readOnlyHint": r})),
        }
    }

    #[test]
    fn a_managed_server_starts_with_its_write_tools_off() {
        let mut sw = Switches::default();
        let (read, write, unknown) = (tool("read", Some(true)), tool("write", Some(false)), tool("unknown", None));
        // A hand-written server (no entry): everything on.
        assert!([&read, &write, &unknown].iter().all(|t| is_on(&sw, "s", t)));
        sw.servers.insert("s".into(), ServerSwitches { managed: true, tools: HashMap::new() });
        assert!(is_on(&sw, "s", &read));
        assert!(!is_on(&sw, "s", &write) && !is_on(&sw, "s", &unknown), "no hint is not read-only");
        // The owner's switch wins either way.
        sw.servers.get_mut("s").unwrap().tools.extend([("write".to_string(), true), ("read".to_string(), false)]);
        assert!(is_on(&sw, "s", &write) && !is_on(&sw, "s", &read));
    }

    #[test]
    fn a_damaged_switch_file_fails_closed() {
        let sw = Switches { broken: true, servers: HashMap::new() };
        assert!(is_on(&sw, "s", &tool("read", Some(true))));
        assert!(!is_on(&sw, "s", &tool("write", None)));
    }

    #[test]
    fn addresses_are_shown_without_secrets_and_named_from_the_host() {
        assert_eq!(shown("https://user:pw@mcp.example.com/mcp?token=abc#x"), "https://mcp.example.com/mcp");
        assert_eq!(name_from(&reqwest::Url::parse("https://mcp.Example.com:8443/x").unwrap()), "mcp-example-com");
    }

    #[test]
    fn apps_are_the_uris_the_tools_declare() {
        let mut a = tool("a", None);
        a.meta = json!({"ui": {"resourceUri": "ui://x/a.html"}});
        let mut b = tool("b", None);
        b.meta = json!({"ui/resourceUri": "ui://x/b.html"});
        assert_eq!(declared(&[a, b, tool("c", None)]), ["ui://x/a.html", "ui://x/b.html"]);
    }

    #[test]
    fn titles_join_the_annotations() {
        assert_eq!(annotations(&json!({"title": "Hi", "annotations": {"readOnlyHint": true}})), json!({"title": "Hi", "readOnlyHint": true}));
        assert_eq!(annotations(&json!({"annotations": {"title": "Own", "idempotentHint": true}, "title": "Hi"}))["title"], "Own");
    }
}
