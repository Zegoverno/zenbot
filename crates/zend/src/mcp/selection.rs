//! A session's MCP selection: the servers and tools the owner turned off for this one session
//! (the composer's tools button, `zen tools`).
//!
//! - **Narrows only.** What is on globally (Settings → Connectors' per-tool switches, the agent's
//!   `mcp` setting, a server's `include` / `exclude`) stays on top: a session can turn off what is
//!   on, never turn on what is off there. A new session starts with everything that is globally on.
//!   Stored as `sessions.mcp_off` (migration 0016), only the *off* entries, so a tool that is added
//!   later is on.
//! - **Enforced where a session reaches MCP** (mcp.rs, catalog.rs, connectors.rs): `find_tools`
//!   doesn't list an off tool, `load_tool` and `call_tool` refuse it ("is off for this session"),
//!   and the reserved `zen_` operations (resources, prompts, tasks…) of an off server go with the
//!   server; the connectors' skills in `find_skills` / `load_skill`; an app's call, and the owner's
//!   prompts, resources and completion, when they carry the session. Built-in tools aren't part of
//!   this: only MCP.
//! - **The model's tool list never changes** (prompt cache). Instead the turn after a change gets
//!   one line in its `<turn_context>` (`note`, via `compile::turn_context`), and the refusal says
//!   why when the model calls an off tool anyway.
//! - **Routes:** `GET /api/sessions/{id}/mcp` lists every server the session's agent may use with
//!   its tools and their effective state; `PUT` changes one switch (`{ server, tool?, on }`) or
//!   resets (`{ reset: true }`), and answers like GET. Turning on a tool that is off globally is
//!   refused (409). Listing connects the servers (three seconds each, as `find_tools` does).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use uuid::Uuid;

use super::connectors::{bad, err, is_global_on, read_switches};
use super::{ToolEntry, Server};
use crate::api::ApiResult;
use crate::AppState;

/// What is off for one session.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Selection {
    pub servers: BTreeSet<String>,
    /// Server → its tools that are off (the tool's own name, not `<server>_<tool>`).
    pub tools: BTreeMap<String, BTreeSet<String>>,
}

impl Selection {
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty() && self.tools.is_empty()
    }

    pub fn server_off(&self, server: &str) -> bool {
        self.servers.contains(server)
    }

    /// Off by its own entry or because its server is.
    pub fn tool_off(&self, server: &str, tool: &str) -> bool {
        self.server_off(server) || self.tools.get(server).is_some_and(|t| t.contains(tool))
    }

    pub fn allows(&self, t: &ToolEntry) -> bool {
        !self.tool_off(&t.server, &t.name)
    }

    /// Why a call is refused, for the model or the owner.
    pub fn refusal(&self, server: &str, tool: Option<&str>) -> String {
        match tool {
            Some(t) if !self.server_off(server) => format!("`{server}_{t}` is off for this session (the owner turned it off; they can turn it on with the tools button or `/tools on {server}/{t}`)"),
            _ => format!("MCP server `{server}` is off for this session (the owner turned it off; they can turn it on with the tools button or `/tools on {server}`)"),
        }
    }

    /// The line the turn after a change carries: `MCP for this session: `x` off; `y_tool` off`.
    pub fn note(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let mut parts: Vec<String> = self.servers.iter().map(|s| format!("`{s}` off")).collect();
        for (server, tools) in &self.tools {
            if !self.server_off(server) {
                parts.extend(tools.iter().map(|t| format!("`{server}_{t}` off")));
            }
        }
        Some(format!("{MARK}{}", parts.join("; ")))
    }

    fn set(&mut self, server: &str, tool: Option<&str>, on: bool) {
        match tool {
            None if on => { self.servers.remove(server); }
            None => { self.servers.insert(server.to_string()); }
            Some(t) if on => {
                if let Some(set) = self.tools.get_mut(server) {
                    set.remove(t);
                    if set.is_empty() { self.tools.remove(server); }
                }
            }
            Some(t) => { self.tools.entry(server.to_string()).or_default().insert(t.to_string()); }
        }
    }

    fn to_text(&self) -> Option<String> {
        (!self.is_empty()).then(|| json!({ "servers": self.servers, "tools": self.tools }).to_string())
    }

    fn from_text(text: Option<&str>) -> Selection {
        let Some(Ok(v)) = text.map(serde_json::from_str::<Value>) else { return Selection::default() };
        Selection {
            servers: v["servers"].as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect(),
            tools: v["tools"].as_object().into_iter().flatten()
                .map(|(k, t)| (k.clone(), t.as_array().into_iter().flatten().filter_map(Value::as_str).map(String::from).collect::<BTreeSet<_>>()))
                .filter(|(_, t)| !t.is_empty())
                .collect(),
        }
    }
}

/// What the note starts with; also how a later turn knows an earlier one had a note to retract.
pub(crate) const MARK: &str = "MCP for this session: ";

/// The note for a session whose last context may have carried one: the current selection's, or
/// "everything on" when the selection was cleared after a note was given.
pub(crate) fn note_for(selection: &Selection, last_context: Option<&str>) -> Option<String> {
    selection.note().or_else(|| last_context.filter(|c| c.contains(MARK) && !c.contains(&format!("{MARK}everything on"))).map(|_| format!("{MARK}everything on")))
}

/// The session's selection. An error is not "everything on": the caller must fail closed.
pub(crate) async fn load(db: &SqlitePool, session: Uuid) -> Result<Selection> {
    let text: Option<Option<String>> = sqlx::query_scalar("SELECT mcp_off FROM sessions WHERE id = $1").bind(session).fetch_optional(db).await.context("reading this session's MCP selection")?;
    Ok(Selection::from_text(text.flatten().as_deref()))
}

async fn store(db: &SqlitePool, session: Uuid, selection: &Selection) -> Result<()> {
    sqlx::query("UPDATE sessions SET mcp_off = $2 WHERE id = $1").bind(session).bind(selection.to_text()).execute(db).await?;
    Ok(())
}

/// One writer at a time, so two quick switches don't overwrite each other.
static WRITE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A server's tools (connecting it, within a budget); Err is what to show instead.
async fn listing(server: &Arc<Server>) -> Result<Vec<ToolEntry>, String> {
    let s = server.clone();
    let task = tokio::spawn(async move { s.ensure_all().await });
    match tokio::time::timeout(Duration::from_secs(3), task).await {
        Ok(Ok(Ok((_, tools)))) => Ok(tools.into_iter().filter(|t| super::service_method(&t.name).is_none()).collect()),
        Ok(Ok(Err(e))) => Err(crate::secrets::mask(&format!("{e:#}"))),
        Ok(Err(e)) => Err(format!("listing failed: {e}")),
        Err(_) => Err("still connecting; try again in a moment".into()),
    }
}

/// The servers the session's agent may use, each with its tools and their effective state.
async fn view(app: &AppState, session: Uuid, selection: &Selection) -> ApiResult<Value> {
    let name = crate::agents::of_session(&app.db, session).await?;
    let who = crate::agents::load(&name).map_err(|e| bad(format!("{e:#}")))?;
    let (servers, _) = super::visible(&who).await;
    let sw = read_switches();
    let listed = futures_util::future::join_all(servers.iter().map(|(_, s)| listing(s))).await;
    let (mut on_total, mut total) = (0, 0);
    let mut out = Vec::new();
    for ((name, server), tools) in servers.iter().zip(listed) {
        let (tools, error) = match tools { Ok(t) => (t, None), Err(e) => (Vec::new(), Some(e)) };
        let server_on = !selection.server_off(name);
        let views: Vec<Value> = tools.iter().map(|t| {
            let global = is_global_on(server, &sw, t);
            let on = global && server_on && !selection.tool_off(name, &t.name);
            total += usize::from(global);
            on_total += usize::from(on);
            json!({ "name": t.name, "title": t.annotations["title"], "global": global, "on": global && !selection.tool_off(name, &t.name) })
        }).collect();
        let kind = if server.cfg.plugin.is_some() { "plugin" } else if server.agent.is_some() { "own" } else { "connector" };
        let tools_on = views.iter().filter(|t| t["on"] == true).count();
        out.push(json!({ "name": name, "kind": kind, "on": server_on, "error": error, "tools": views, "tools_on": if server_on { tools_on } else { 0 } }));
    }
    Ok(json!({
        "session": session,
        "servers": out,
        "off": { "servers": selection.servers, "tools": selection.tools },
        "tools_on": on_total,
        "tools_total": total,
    }))
}

/// The selection of the session an owner route names (`session` in its body or query), if any;
/// an unknown session is a 404 and a bad id a 400.
pub(super) async fn of(app: &AppState, session: Option<&str>) -> ApiResult<Selection> {
    let Some(session) = session else { return Ok(Selection::default()) };
    let id = Uuid::parse_str(session).map_err(|_| bad("session must be a session id"))?;
    known(app, id).await
}

/// Refuse the owner's request for a server the session turned off.
pub(super) async fn check(app: &AppState, session: Option<&str>, server: &str) -> ApiResult<()> {
    let selection = of(app, session).await?;
    if selection.server_off(server) {
        return Err(err(StatusCode::FORBIDDEN, selection.refusal(server, None)));
    }
    Ok(())
}

/// `GET /api/sessions/{id}/mcp`.
pub(crate) async fn api_get(State(app): State<AppState>, UrlPath(id): UrlPath<Uuid>) -> ApiResult<Json<Value>> {
    let selection = known(&app, id).await?;
    Ok(Json(view(&app, id, &selection).await?))
}

async fn known(app: &AppState, id: Uuid) -> ApiResult<Selection> {
    let present: Option<i64> = sqlx::query_scalar("SELECT 1 FROM sessions WHERE id = $1").bind(id).fetch_optional(&app.db).await?;
    present.ok_or_else(crate::api::not_found)?;
    load(&app.db, id).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))
}

#[derive(Deserialize)]
pub(crate) struct PutBody {
    #[serde(default)]
    reset: bool,
    server: Option<String>,
    tool: Option<String>,
    on: Option<bool>,
}

/// `PUT /api/sessions/{id}/mcp` `{ server, tool?, on }` or `{ reset: true }` → the same as GET.
pub(crate) async fn api_put(State(app): State<AppState>, UrlPath(id): UrlPath<Uuid>, Json(b): Json<PutBody>) -> ApiResult<Json<Value>> {
    let _w = WRITE.lock().await;
    let mut selection = known(&app, id).await?;
    if b.reset {
        selection = Selection::default();
    } else {
        let (Some(server), Some(on)) = (b.server.as_deref(), b.on) else { return Err(bad("give `server` and `on` (and `tool`), or `reset: true`")) };
        let who = crate::agents::load(&crate::agents::of_session(&app.db, id).await?).map_err(|e| bad(format!("{e:#}")))?;
        let Some((_, found)) = super::visible(&who).await.0.into_iter().find(|(n, _)| n == server) else {
            return Err(err(StatusCode::NOT_FOUND, format!("no MCP server `{server}` for this session's agent")));
        };
        if let Some(tool) = b.tool.as_deref() {
            let tools = listing(&found).await.map_err(|e| err(StatusCode::BAD_GATEWAY, format!("couldn't list `{server}`: {e}")))?;
            let Some(entry) = tools.iter().find(|t| t.name == tool) else {
                return Err(err(StatusCode::NOT_FOUND, format!("`{server}` has no tool `{tool}`")));
            };
            if !is_global_on(&found, &read_switches(), entry) {
                // A session only narrows: what is off in Settings stays off, and has nothing to switch.
                if on {
                    return Err(err(StatusCode::CONFLICT, format!("`{server}/{tool}` is off in Settings → Connectors; a session can only turn off what is on there")));
                }
                return Ok(Json(view(&app, id, &selection).await?));
            }
        }
        selection.set(server, b.tool.as_deref(), on);
    }
    store(&app.db, id, &selection).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}")))?;
    app.emit(id, json!({ "type": "mcp_tools" })).await;
    Ok(Json(view(&app, id, &selection).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn off(servers: &[&str], tools: &[(&str, &str)]) -> Selection {
        let mut s = Selection::default();
        servers.iter().for_each(|n| s.set(n, None, false));
        tools.iter().for_each(|(n, t)| s.set(n, Some(t), false));
        s
    }

    #[test]
    fn a_server_off_takes_its_tools_and_a_tool_off_only_itself() {
        let s = off(&["mail"], &[("cal", "delete_event")]);
        assert!(s.tool_off("mail", "anything") && s.server_off("mail"));
        assert!(s.tool_off("cal", "delete_event") && !s.tool_off("cal", "list_events") && !s.server_off("cal"));
        assert!(!s.tool_off("other", "x"));
        // The reserved operations of a server (resources, prompts, tasks…) go with the server.
        let op = |server: &str, name: &str| ToolEntry { server: server.into(), name: name.into(), description: String::new(), schema: json!({}), meta: Value::Null, annotations: Value::Null };
        assert!(!s.allows(&op("mail", "zen_resources_read")) && s.allows(&op("cal", "zen_resources_read")));
        assert!(s.refusal("cal", Some("delete_event")).contains("`cal_delete_event` is off for this session"));
        assert!(s.refusal("mail", Some("x")).contains("server `mail` is off for this session"));
    }

    #[test]
    fn it_round_trips_and_a_bad_or_empty_value_is_everything_on() {
        let s = off(&["a"], &[("b", "t1"), ("b", "t2")]);
        assert_eq!(Selection::from_text(s.to_text().as_deref()), s);
        assert_eq!(Selection::default().to_text(), None);
        assert_eq!(Selection::from_text(None), Selection::default());
        assert_eq!(Selection::from_text(Some("not json")), Selection::default());
        let mut s = s;
        s.set("b", Some("t1"), true);
        s.set("b", Some("t2"), true);
        s.set("a", None, true);
        assert!(s.is_empty());
    }

    #[test]
    fn the_note_names_the_servers_and_tools_off_and_is_retracted_once() {
        let s = off(&["x"], &[("y", "tool"), ("x", "hidden_by_its_server")]);
        assert_eq!(s.note().as_deref(), Some("MCP for this session: `x` off; `y_tool` off"));
        assert_eq!(Selection::default().note(), None);
        let given = format!("<turn_context>\nToday is d.\n{}\n</turn_context>", s.note().unwrap());
        // Cleared after a note was given: say so; never given a note: nothing.
        assert_eq!(note_for(&Selection::default(), Some(&given)).as_deref(), Some("MCP for this session: everything on"));
        assert_eq!(note_for(&Selection::default(), Some("<turn_context>\nToday is d.\n</turn_context>")), None);
        assert_eq!(note_for(&Selection::default(), None), None);
    }

    /// The e2e MCP server (tools `echo`, `add`, `slow`, `huge`) over HTTP on a free port.
    struct Python(std::process::Child);
    impl Drop for Python {
        fn drop(&mut self) { let _ = self.0.kill(); let _ = self.0.wait(); }
    }
    fn python_server() -> (Python, u16) {
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../scripts/e2e/mcp_server.py");
        let child = std::process::Command::new("python3").args([script, "--http", &port.to_string()]).stdin(std::process::Stdio::null()).spawn().expect("python3 runs the e2e MCP server");
        for _ in 0..100 {
            if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() { break; }
            std::thread::sleep(Duration::from_millis(50));
        }
        (Python(child), port)
    }

    async fn session(db: &SqlitePool) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO sessions(id, model) VALUES ($1, 'faux/smoke')").bind(id).execute(db).await.unwrap();
        id
    }

    async fn run(app: &AppState, who: &crate::agents::Agent, session: Uuid, tool: &str, args: Value) -> (String, bool) {
        let out = super::super::run_tool(app, session, who, tool, &args).await.expect("an MCP tool");
        (out.content, out.is_error)
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the config lock is held for the whole test, on purpose
    async fn what_a_session_turned_off_is_hidden_and_refused_there_and_only_there() {
        let _config = super::super::TEST_CONFIG.lock().unwrap_or_else(|e| e.into_inner());
        let (_server, port) = python_server();
        let home = crate::test_util::TestDir::new("mcp-selection");
        let url = format!("http://127.0.0.1:{port}/mcp");
        std::fs::write(home.join("mcp.json"), json!({ "mcpServers": { "alpha": { "url": url }, "beta": { "url": url } } }).to_string()).unwrap();
        // The owner's Settings: alpha's `slow` is off for everyone.
        std::fs::write(home.join("mcp-tools.json"), json!({ "alpha": { "managed": false, "tools": { "slow": false } } }).to_string()).unwrap();
        std::env::set_var("ZEN_MCP_CONFIG", home.join("mcp.json"));
        super::super::REGISTRY.lock().await.loaded = None;

        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let who = crate::agents::tests_agent("zenbot", "none");
        let (a, b) = (session(&db).await, session(&db).await);
        let put = |id: Uuid, body: Value| { let app = app.clone(); async move { api_put(State(app), UrlPath(id), Json(serde_json::from_value(body).unwrap())).await } };
        let say = json!({ "message": "hi" });

        // Everything that is on in Settings starts on, in every session.
        assert!(run(&app, &who, a, "find_tools", json!({ "query": "echo" })).await.0.contains("alpha_echo"));
        assert_eq!(run(&app, &who, a, "call_tool", json!({ "name": "alpha_echo", "arguments": say })).await, ("echo: hi".into(), false));
        let (listing, _) = run(&app, &who, a, "find_tools", json!({ "query": "slow wait" })).await;
        assert!(!listing.contains("alpha_slow") && listing.contains("beta_slow"), "off in Settings: {listing}");

        // alpha_echo off in A (one tool), beta off in A (a server).
        let view = put(a, json!({ "server": "alpha", "tool": "echo", "on": false })).await.ok().unwrap().0;
        assert_eq!(view["off"]["tools"]["alpha"], json!(["echo"]));
        let _ = put(a, json!({ "server": "beta", "on": false })).await.ok().unwrap();
        let (listing, _) = run(&app, &who, a, "find_tools", json!({ "query": "echo add" })).await;
        assert!(!listing.contains("alpha_echo") && !listing.contains("beta_"), "hidden in A: {listing}");
        assert!(listing.contains("alpha_add"), "its other tool is still there: {listing}");
        for (name, why) in [("alpha_echo", "`alpha_echo` is off for this session"), ("beta_echo", "server `beta` is off for this session")] {
            let (text, is_error) = run(&app, &who, a, "call_tool", json!({ "name": name, "arguments": say })).await;
            assert!(is_error && text.contains(why), "{name}: {text}");
            let (text, is_error) = run(&app, &who, a, "load_tool", json!({ "name": name })).await;
            assert!(is_error && text.contains("off for this session"), "{name}: {text}");
        }
        // B is untouched.
        assert!(run(&app, &who, b, "find_tools", json!({ "query": "echo" })).await.0.contains("alpha_echo") );
        assert_eq!(run(&app, &who, b, "call_tool", json!({ "name": "alpha_echo", "arguments": say })).await, ("echo: hi".into(), false));
        assert_eq!(run(&app, &who, b, "call_tool", json!({ "name": "beta_echo", "arguments": say })).await, ("echo: hi".into(), false));

        // The view says what is on, and why a switch is disabled.
        let view = api_get(State(app.clone()), UrlPath(a)).await.ok().unwrap().0;
        let alpha = view["servers"].as_array().unwrap().iter().find(|s| s["name"] == "alpha").unwrap();
        let tool = |n: &str| alpha["tools"].as_array().unwrap().iter().find(|t| t["name"] == n).unwrap().clone();
        assert_eq!((tool("echo")["on"].clone(), tool("echo")["global"].clone()), (json!(false), json!(true)));
        assert_eq!((tool("slow")["on"].clone(), tool("slow")["global"].clone()), (json!(false), json!(false)));
        assert_eq!((view["tools_on"].clone(), alpha["tools_on"].clone()), (json!(2), json!(2)), "alpha's add and huge, beta is off");

        // A session can only narrow: a tool that is off in Settings can't be turned on here.
        let refused = put(a, json!({ "server": "alpha", "tool": "slow", "on": true })).await.expect_err("refused");
        assert_eq!(refused.0, StatusCode::CONFLICT);
        assert!(refused.1.contains("off in Settings"), "{}", refused.1);
        assert!(run(&app, &who, a, "call_tool", json!({ "name": "alpha_slow", "arguments": {} })).await.1, "still off");
        assert_eq!(put(a, json!({ "server": "alpha", "tool": "nope", "on": false })).await.err().unwrap().0, StatusCode::NOT_FOUND);
        assert_eq!(put(a, json!({ "server": "ghost", "on": false })).await.err().unwrap().0, StatusCode::NOT_FOUND);
        assert_eq!(put(a, json!({ "server": "alpha" })).await.err().unwrap().0, StatusCode::BAD_REQUEST);
        assert_eq!(load(&db, b).await.unwrap(), Selection::default(), "B's selection never changed");

        // Back on, one by one and by reset.
        let _ = put(a, json!({ "server": "alpha", "tool": "echo", "on": true })).await.ok().unwrap();
        assert_eq!(run(&app, &who, a, "call_tool", json!({ "name": "alpha_echo", "arguments": say })).await, ("echo: hi".into(), false));
        let _ = put(a, json!({ "reset": true })).await.ok().unwrap();
        assert_eq!(load(&db, a).await.unwrap(), Selection::default());
        assert_eq!(run(&app, &who, a, "call_tool", json!({ "name": "beta_echo", "arguments": say })).await, ("echo: hi".into(), false));
    }
}
