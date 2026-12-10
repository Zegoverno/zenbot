//! What MCP adds around a call on one connection: progress, cancellation, tasks, URL elicitation
//! and subscriptions (ADR 0004, step 5). `mcp.rs` owns the connection; this is what it does with
//! these features, so that file keeps to connecting, listing and calling.
//!
//! - **Progress.** rmcp numbers every request with a progress token. `call_tool` sends the request
//!   itself (not rmcp's `call_tool` helper) to learn the token, and registers it (`Hub::watch`).
//!   A `notifications/progress` then (a) restarts the call's idle clock (`Sink`, set by
//!   `Server::guarded` around every call), so a server that reports progress isn't cut off by
//!   `timeout_s`, and (b) reaches the owner's session as the live event
//!   `{"type":"mcp_progress","server","tool","progress","total"?,"message"?}` (at most five a
//!   second per call; never on the tape: it is a gauge, not a record).
//! - **Cancellation.** The turn's Stop drops the call's future. The request is then cancelled on the
//!   wire (`notifications/cancelled`, `Abandon`) and, when the call had become a task, the task
//!   too (`tasks/cancel`, `TaskGuard`). A call that times out is cancelled the same way.
//! - **Tasks (SEP-2663, `io.modelcontextprotocol/tasks`).** zenbot declares the extension, so a
//!   server may answer `tools/call` with a task. The call polls `tasks/get` (every `pollIntervalMs`,
//!   0.2–5 s) for as long as the server's `timeout_s` lasts (progress restarts it), answers the
//!   forms the task asks for (`input_required`, through the owner, then `tasks/update`) and
//!   returns the finished result like any other. When the time is up the task is left running and
//!   the result says so, with its id: the agent picks it up with `zen_tasks_get` / `zen_tasks_cancel`
//!   (`zen_tasks_list` for the ones this connection started). Each change of status is the live
//!   event `{"type":"mcp_task","server","tool","task_id","status","message"?}`.
//! - **URL elicitation.** A server's request that the owner visit an address (`mode: "url"`) or its
//!   error -32042 (`URLElicitationRequired`) goes to the owner like a form (mcp_interaction.rs):
//!   never opened, fetched or shown to the model. After the owner agrees to a -32042's addresses
//!   the call waits (up to 2 minutes, its clock stopped) for `notifications/elicitation/complete`
//!   and is sent again once. That notification is also the live event
//!   `{"type":"mcp_elicitation_complete","server","elicitation_id"}`.
//! - **Subscriptions.** A 2026-07-28 server is listened to (`subscriptions/listen`, one request kept
//!   open by `listen_loop`) for its tools, prompts and resources list changes, and for the
//!   resources the agent subscribed to (`zen_resources_subscribe` restarts the listening with the
//!   new set); an older one gets `resources/subscribe`. A change of a tool list marks it stale
//!   (listed again on the next use); everything is the live event `mcp` (`id` = the server) and an
//!   updated resource waits in `zen_resources_updates` for the agent to ask. Subscriptions belong
//!   to the connection: a new connection starts with none.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

#[allow(deprecated)] // roots are deprecated in 2026-07-28; a server may still ask
use rmcp::model::ListRootsResult;
use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CancelTaskParams, CancelledNotificationParam, ClientRequest, CreateTaskResult, ElicitResult, ElicitationAction, ErrorCode, ErrorData as McpError,
    GetTaskParams, InputRequest, InputRequests, InputResponses, ProgressNotificationParam, ProgressToken, RequestId, ServerNotification, ServerResult, SubscribeRequestParams,
    SubscriptionFilter, TaskPayload, UnsubscribeRequestParams, UpdateTaskParams, TASKS_EXTENSION_ID,
};
use rmcp::service::{Peer, PeerRequestOptions, ServiceError};
use rmcp::RoleClient;
use serde_json::{json, Value};
use tokio::sync::{watch, Notify};
use tokio::time::Instant;
use uuid::Uuid;

use super::{json as to_json, Conn, Interactive, Shared, ToolEntry, CALL};

/// URL elicitation's `-32042`: the call needs the owner to visit an address first.
const URL_REQUIRED: i32 = -32042;
/// How long a call waits for the owner to finish what an address asked, before sending it again.
const URL_COMPLETE_WAIT: Duration = Duration::from_secs(120);
/// MRTR rounds (forms or state only) a call may take, as rmcp's helper allows.
const MAX_ROUNDS: usize = 10;
/// The most resources one connection subscribes to, and updated ones waiting to be read.
const MAX_SUBSCRIPTIONS: usize = 100;
const MAX_UPDATED: usize = 200;
/// The fewest milliseconds between two progress events of one call.
const PROGRESS_EVERY: Duration = Duration::from_millis(200);

/// A running call, as the runtime needs to know it: its idle clock (the server's timeout, stopped
/// while a form waits for the owner) and the owner's session, when one is behind it. Set around
/// every call by `Server::guarded`.
pub(super) struct Sink {
    pub pause: Arc<watch::Sender<Option<Instant>>>,
    pub timeout: Duration,
    pub target: Option<(crate::AppState, Uuid)>,
}

tokio::task_local! {
    pub(super) static SINK: Arc<Sink>;
}

/// Which server this connection is, for the events and the answers it gives.
pub(super) struct Who {
    pub server: String,
    /// The plugin whose `sampling/createMessage` requests are answered (mcp.rs `Client`).
    pub sampling: Option<String>,
    pub timeout: Duration,
}

struct Watch {
    sink: Arc<Sink>,
    tool: String,
    last: Option<std::time::Instant>,
}

#[derive(Clone)]
struct TaskRecord {
    id: String,
    tool: String,
    status: String,
    message: Option<String>,
    created_at: String,
    updated_at: String,
    session: Option<Uuid>,
}

impl TaskRecord {
    fn view(&self) -> Value {
        json!({ "task_id": self.id, "tool": self.tool, "status": self.status, "message": self.message, "created_at": self.created_at, "updated_at": self.updated_at })
    }
}

/// An address the owner was asked to visit: their session, and who waits for it to be done.
type Address = (Option<(crate::AppState, Uuid)>, Arc<Notify>);

#[derive(Default)]
struct Subs {
    uris: BTreeSet<String>,
    /// Bumped when the set `listen_loop` should be listening for changes; `acked` is the
    /// generation the server last accepted.
    generation: u64,
    acked: u64,
    accepted: Option<SubscriptionFilter>,
    /// Why the server can't be listened to, when it can't.
    unsupported: Option<String>,
    /// Updated resources the agent hasn't asked about yet.
    updated: Vec<String>,
}

/// What `listen_loop` and the calls share, apart from `Shared` (which the loop must not keep alive).
#[derive(Default)]
struct Control {
    subs: Mutex<Subs>,
    restart: Notify,
    acked: Notify,
}

/// Per connection: the calls' progress watchers, the tasks it started, the addresses the owner was
/// asked to visit and the subscriptions.
#[derive(Default)]
pub(super) struct Hub {
    pub who: OnceLock<Who>,
    watches: Mutex<HashMap<ProgressToken, Watch>>,
    tasks: Mutex<BTreeMap<String, TaskRecord>>,
    /// elicitationId -> the owner's session (for the completion event) and who waits for it.
    addresses: Mutex<HashMap<String, Address>>,
    ctl: Arc<Control>,
    listener: Mutex<Option<tokio::task::AbortHandle>>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        if let Some(task) = self.listener.lock().unwrap_or_else(|e| e.into_inner()).take() {
            task.abort();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Hub {
    fn server(&self) -> &str {
        self.who.get().map_or("", |w| w.server.as_str())
    }

    /// Register a call's progress token until the guard drops.
    fn watch(&self, token: ProgressToken, sink: Arc<Sink>, tool: &str) -> Watching<'_> {
        lock(&self.watches).insert(token.clone(), Watch { sink, tool: tool.to_string(), last: None });
        Watching { hub: self, token }
    }

    /// A `notifications/progress`: restart the call's idle clock (unless a form has stopped it) and
    /// tell the owner's session.
    pub(super) async fn progress(&self, p: ProgressNotificationParam) {
        let (sink, tool, emit) = {
            let mut watches = lock(&self.watches);
            let Some(w) = watches.get_mut(&p.progress_token) else { return };
            let due = w.last.is_none_or(|at| at.elapsed() >= PROGRESS_EVERY) || p.total.is_some_and(|t| p.progress >= t);
            if due {
                w.last = Some(std::time::Instant::now());
            }
            (w.sink.clone(), w.tool.clone(), due)
        };
        sink.pause.send_if_modified(|due| match due {
            Some(at) => {
                *at = Instant::now() + sink.timeout;
                true
            }
            None => false,
        });
        if let (true, Some((app, session))) = (emit, &sink.target) {
            let mut event = json!({ "type": "mcp_progress", "server": self.server(), "tool": tool, "progress": p.progress });
            if let Some(total) = p.total {
                event["total"] = json!(total);
            }
            if let Some(message) = &p.message {
                event["message"] = json!(crate::secrets::mask(&zen_proto::head(message, 500)));
            }
            app.emit(*session, event).await;
        }
    }

    async fn task_changed(&self, record: &TaskRecord) {
        {
            let mut tasks = lock(&self.tasks);
            tasks.insert(record.id.clone(), record.clone());
            // Only a few are kept: a finished one goes first.
            while tasks.len() > 50 {
                let finished = tasks.iter().find(|(_, t)| !matches!(t.status.as_str(), "working" | "input_required")).map(|(id, _)| id.clone());
                match finished.or_else(|| tasks.keys().next().cloned()) {
                    Some(id) => tasks.remove(&id),
                    None => break,
                };
            }
        }
        if let (Some(session), Some(app)) = (record.session, SINK.try_with(|s| s.target.as_ref().map(|t| t.0.clone())).ok().flatten()) {
            let mut event = json!({ "type": "mcp_task", "server": self.server(), "tool": record.tool, "task_id": record.id, "status": record.status });
            if let Some(m) = &record.message {
                event["message"] = json!(crate::secrets::mask(&zen_proto::head(m, 500)));
            }
            app.emit(session, event).await;
        }
    }

    /// `notifications/elicitation/complete`: the owner finished what an address asked.
    pub(super) async fn address_done(&self, id: &str) {
        let found = lock(&self.addresses).get(id).cloned();
        if let Some((target, waiting)) = found {
            waiting.notify_waiters();
            waiting.notify_one();
            if let Some((app, session)) = target {
                app.emit(session, json!({ "type": "mcp_elicitation_complete", "server": self.server(), "elicitation_id": id })).await;
            }
        }
    }

    /// The tasks this connection started that haven't finished, for `status`.
    pub(super) fn open_tasks(&self) -> Vec<Value> {
        lock(&self.tasks).values().filter(|t| matches!(t.status.as_str(), "working" | "input_required")).map(TaskRecord::view).collect()
    }

    /// The resources subscribed to.
    pub(super) fn subscribed(&self) -> Vec<String> {
        lock(&self.ctl.subs).uris.iter().cloned().collect()
    }
}

/// Unregisters a progress token when a call ends.
struct Watching<'a> {
    hub: &'a Hub,
    token: ProgressToken,
}

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        lock(&self.hub.watches).remove(&self.token);
    }
}

/// What a server's notification changed.
pub(super) enum Note {
    Tools,
    Prompts,
    Resources,
    Updated(String),
}

/// Record a server's notification: a tool list marks the catalog stale, a resource update waits for
/// the agent's `zen_resources_updates`, and clients are told something under `mcp` changed.
pub(super) fn note(shared: &Shared, n: Note) {
    let server = shared.hub.server().to_string();
    match n {
        Note::Tools => shared.stale.store(true, std::sync::atomic::Ordering::SeqCst),
        Note::Prompts | Note::Resources => {}
        Note::Updated(uri) => {
            let mut subs = lock(&shared.hub.ctl.subs);
            if !subs.updated.contains(&uri) {
                if subs.updated.len() >= MAX_UPDATED {
                    subs.updated.remove(0);
                }
                subs.updated.push(uri);
            }
        }
    }
    crate::live::touch_id("mcp", Some(&server));
}

// ---------- the call ----------

/// Cancels a request on the wire when the call that sent it is dropped (the turn was stopped, the
/// call timed out): rmcp's own helper does that, but hides the request's progress token.
struct Abandon {
    peer: Peer<RoleClient>,
    id: Option<RequestId>,
}

impl Abandon {
    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for Abandon {
    fn drop(&mut self) {
        let (Some(id), Ok(runtime)) = (self.id.take(), tokio::runtime::Handle::try_current()) else { return };
        let peer = self.peer.clone();
        runtime.spawn(async move {
            let _ = peer.notify_cancelled(CancelledNotificationParam::new(Some(id), Some("request abandoned by the caller".into()))).await;
        });
    }
}

/// Cancels a task (`tasks/cancel`) when the call following it is dropped.
struct TaskGuard {
    peer: Peer<RoleClient>,
    id: Option<String>,
}

impl TaskGuard {
    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        let (Some(id), Ok(runtime)) = (self.id.take(), tokio::runtime::Handle::try_current()) else { return };
        let peer = self.peer.clone();
        runtime.spawn(async move {
            let _ = peer.cancel_task(CancelTaskParams::new(id)).await;
        });
    }
}

/// `tools/call` with everything above: progress, forms (MRTR), addresses, tasks and cancellation.
/// The result is the tool's `CallToolResult` as JSON.
pub(super) async fn call_tool(conn: &Conn, mut params: CallToolRequestParams) -> Result<Value, ServiceError> {
    let hub = &conn.shared.hub;
    let peer = conn.service.peer().clone();
    let sink = SINK.try_with(Clone::clone).ok();
    let owner = CALL.try_with(Clone::clone).ok();
    let mut state_only = 0usize;
    let mut addressed = false;
    for _ in 0..MAX_ROUNDS {
        let request = ClientRequest::CallToolRequest(CallToolRequest::new(params.clone()));
        let handle = peer.send_request_with_option(request, PeerRequestOptions::no_options()).await?;
        let _watching = sink.as_ref().map(|s| hub.watch(handle.progress_token.clone(), s.clone(), &params.name));
        let mut abandon = Abandon { peer: peer.clone(), id: Some(handle.id.clone()) };
        let answer = handle.await_response().await;
        abandon.disarm();
        match answer {
            Ok(ServerResult::CallToolResult(result)) => return to_json(result),
            // A server with nothing to say (rmcp's own helper accepts it too).
            Ok(ServerResult::EmptyResult(_)) => return Ok(json!({ "content": [] })),
            Ok(ServerResult::InputRequiredResult(required)) => {
                let asked = required.input_requests.unwrap_or_default();
                if asked.is_empty() && required.request_state.is_none() {
                    return Err(ServiceError::UnexpectedResponse);
                }
                if asked.is_empty() {
                    tokio::time::sleep(Duration::from_millis((50u64 << state_only.min(3)).min(250))).await;
                    state_only += 1;
                } else {
                    state_only = 0;
                }
                let responses = fulfil(hub, owner.as_ref(), asked).await?;
                params.input_responses = (!responses.is_empty()).then_some(responses);
                params.request_state = required.request_state;
            }
            Ok(ServerResult::CreateTaskResult(created)) => return follow_task(conn, created, &params.name, sink.as_deref(), owner.as_ref()).await,
            Ok(_) => return Err(ServiceError::UnexpectedResponse),
            Err(ServiceError::McpError(e)) if e.code == ErrorCode(URL_REQUIRED) && !addressed => {
                addressed = true;
                visit_addresses(hub, owner.as_ref(), &e).await?;
            }
            Err(e) => return Err(e),
        }
    }
    Err(ServiceError::InputRequiredRoundsExceeded { max_rounds: MAX_ROUNDS })
}

/// The owner's answer to one elicitation (a form or an address) from `call`'s session. The call's
/// idle clock stops while the owner is asked.
pub(super) async fn elicit_owner(call: &Interactive, server: &str, timeout: Duration, id: Value, params: Value) -> Result<ElicitResult, McpError> {
    let _ = call.pause.send(None);
    let reply = crate::mcp_interaction::elicit(&call.app, call.session, server, &id, &params).await.unwrap_or_else(|_| json!({ "action": "cancel" }));
    let _ = call.pause.send(Some(Instant::now() + timeout));
    serde_json::from_value(reply).map_err(|e| McpError::internal_error(e.to_string(), None))
}

/// Answer what a server asked inside a call or a task, one request at a time.
async fn fulfil(hub: &Hub, owner: Option<&Interactive>, asked: InputRequests) -> Result<InputResponses, ServiceError> {
    let Some(who) = hub.who.get() else { return Err(ServiceError::UnexpectedResponse) };
    let mut out = InputResponses::new();
    for (key, request) in asked {
        let reply = match request {
            InputRequest::Elicitation(e) => {
                let params = serde_json::to_value(&e.params).map_err(|e| ServiceError::McpError(McpError::internal_error(e.to_string(), None)))?;
                note_address(hub, owner, &params);
                let Some(call) = owner else {
                    return Err(ServiceError::McpError(McpError::invalid_request("elicitation requires one unambiguous active owner tool call", None)));
                };
                to_json(elicit_owner(call, &who.server, who.timeout, Value::String(key.clone()), params).await.map_err(ServiceError::McpError)?)?
            }
            #[allow(deprecated)] // sampling is deprecated in 2026-07-28; plugins with `ai` still use it
            InputRequest::CreateMessage(m) => {
                let Some(plugin) = &who.sampling else {
                    return Err(ServiceError::McpError(McpError::method_not_found::<rmcp::model::CreateMessageRequestMethod>()));
                };
                let params = serde_json::to_value(&m.params).map_err(|e| ServiceError::McpError(McpError::internal_error(e.to_string(), None)))?;
                crate::plugins::sample(plugin, &params).await.map_err(|e| ServiceError::McpError(McpError::internal_error(format!("{e:#}"), None)))?
            }
            #[allow(deprecated)] // roots are deprecated in 2026-07-28
            InputRequest::ListRoots(_) => to_json(ListRootsResult::default())?,
            _ => return Err(ServiceError::McpError(McpError::invalid_request("zenbot doesn't answer that kind of request", None))),
        };
        out.insert(key, reply);
    }
    Ok(out)
}

/// Remember an address the owner is asked to visit, to tell them (and the call) when it's done.
pub(super) fn note_address(hub: &Hub, owner: Option<&Interactive>, params: &Value) {
    if params["mode"] != "url" {
        return;
    }
    if let Some(id) = params["elicitationId"].as_str().filter(|i| !i.is_empty() && i.len() <= 1024) {
        let mut addresses = lock(&hub.addresses);
        if addresses.len() >= 100 {
            addresses.clear();
        }
        addresses.entry(id.to_string()).or_insert_with(|| (owner.map(|o| (o.app.clone(), o.session)), Arc::default()));
    }
}

/// A -32042: show the owner each address the call needs; when they agree to all of them, wait for
/// the server to say they are done (or two minutes) and let the call go again. Otherwise the call fails.
async fn visit_addresses(hub: &Hub, owner: Option<&Interactive>, error: &McpError) -> Result<(), ServiceError> {
    let Some(who) = hub.who.get() else { return Err(ServiceError::UnexpectedResponse) };
    let refuse = |why: &str| ServiceError::McpError(McpError::invalid_request(why.to_string(), None));
    let wanted: Vec<Value> = error.data.as_ref().and_then(|d| d["elicitations"].as_array()).cloned().unwrap_or_default();
    if wanted.is_empty() || wanted.len() > 10 {
        return Err(ServiceError::McpError(error.clone()));
    }
    let Some(call) = owner else { return Err(refuse("the server needs the owner to visit an address, and no one is behind this call to ask")) };
    let mut waits = Vec::new();
    for item in wanted {
        let mut params = item.clone();
        params["mode"] = json!("url");
        note_address(hub, owner, &params);
        if let Some(id) = params["elicitationId"].as_str() {
            if let Some((_, n)) = lock(&hub.addresses).get(id) {
                waits.push(n.clone());
            }
        }
        let answer = elicit_owner(call, &who.server, who.timeout, json!(params["elicitationId"].as_str().unwrap_or("address")), params).await.map_err(ServiceError::McpError)?;
        if answer.action != ElicitationAction::Accept {
            return Err(refuse("the owner didn't agree to open the address the server needs"));
        }
    }
    let _ = call.pause.send(None);
    for n in waits {
        let _ = tokio::time::timeout(URL_COMPLETE_WAIT, n.notified()).await;
    }
    let _ = call.pause.send(Some(Instant::now() + who.timeout));
    Ok(())
}

// ---------- tasks ----------

fn poll_every(ms: Option<u64>) -> Duration {
    Duration::from_millis(ms.unwrap_or(1000).clamp(200, 5000))
}

/// The task a server made of a call: poll it until it finishes or the call's time is up. The task
/// is cancelled when the call is dropped, left running when the time is up.
async fn follow_task(conn: &Conn, created: CreateTaskResult, tool: &str, sink: Option<&Sink>, owner: Option<&Interactive>) -> Result<Value, ServiceError> {
    let hub = &conn.shared.hub;
    let peer = conn.service.peer().clone();
    let task = created.task;
    let id = task.task_id.clone();
    let mut record = TaskRecord {
        id: id.clone(),
        tool: tool.to_string(),
        status: status_text(&task.status),
        message: task.status_message.clone(),
        created_at: task.created_at.clone(),
        updated_at: task.last_updated_at.clone(),
        session: owner.map(|o| o.session),
    };
    hub.task_changed(&record).await;
    let mut guard = TaskGuard { peer: peer.clone(), id: Some(id.clone()) };
    let interval = poll_every(task.poll_interval_ms);
    let began = Instant::now();
    loop {
        // The call's time: the server's timeout, restarted by progress, stopped while a form waits.
        let due = match sink {
            Some(s) => *s.pause.borrow(),
            None => hub.who.get().map(|w| began + w.timeout),
        };
        if due.is_some_and(|at| at.saturating_duration_since(Instant::now()) <= interval + Duration::from_millis(500)) {
            guard.disarm();
            let note = record.message.as_deref().map(|m| format!(" ({m})")).unwrap_or_default();
            let text = format!(
                "Task {id} is still {}{note} on the server. It keeps running. Get its result with {s}_zen_tasks_get {{\"task_id\":\"{id}\"}}, or stop it with {s}_zen_tasks_cancel.",
                record.status, s = hub.server()
            );
            return Ok(json!({ "content": [{ "type": "text", "text": text }], "structuredContent": { "task": record.view() } }));
        }
        tokio::time::sleep(interval).await;
        let got = peer.get_task(GetTaskParams::new(id.clone())).await?;
        record.status = status_text(&got.task.task.status);
        record.message = got.task.task.status_message.clone();
        record.updated_at = got.task.task.last_updated_at.clone();
        hub.task_changed(&record).await;
        match got.task.payload {
            TaskPayload::Working => {}
            TaskPayload::InputRequired { input_requests } => {
                let responses = fulfil(hub, owner, input_requests).await?;
                peer.update_task(UpdateTaskParams::new(id.clone(), responses)).await?;
            }
            TaskPayload::Completed { result } => {
                guard.disarm();
                return Ok(Value::Object(result));
            }
            TaskPayload::Failed { error } => {
                guard.disarm();
                let why = error.get("message").and_then(Value::as_str).unwrap_or("the task failed").to_string();
                return Err(ServiceError::McpError(McpError::internal_error(why, Some(Value::Object(error)))));
            }
            TaskPayload::Cancelled => {
                guard.disarm();
                return Err(ServiceError::McpError(McpError::internal_error("the task was cancelled", None)));
            }
            _ => return Err(ServiceError::UnexpectedResponse),
        }
    }
}

fn status_text(status: &rmcp::model::TaskStatus) -> String {
    serde_json::to_value(status).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

// ---------- the reserved operations ----------

const TASKS_GET: &str = "zen_tasks_get";
const TASKS_CANCEL: &str = "zen_tasks_cancel";
const TASKS_LIST: &str = "zen_tasks_list";
const SUBSCRIBE: &str = "zen_resources_subscribe";
const UNSUBSCRIBE: &str = "zen_resources_unsubscribe";
const UPDATES: &str = "zen_resources_updates";

/// The MCP method (or local operation) behind a reserved `zen_` tool of this module.
pub(super) fn method(name: &str) -> Option<&'static str> {
    match name {
        TASKS_GET => Some("tasks/get"),
        TASKS_CANCEL => Some("tasks/cancel"),
        TASKS_LIST => Some("zen/tasks/list"),
        SUBSCRIBE => Some("resources/subscribe"),
        UNSUBSCRIBE => Some("resources/unsubscribe"),
        UPDATES => Some("zen/resources/updates"),
        _ => None,
    }
}

/// The tools a server's capabilities add: its tasks, and its resource subscriptions.
pub(super) fn entries(cfg: &super::ServerConfig, capabilities: &Value) -> Vec<ToolEntry> {
    let task_id = json!({ "task_id": { "type": "string", "description": "The task's id, as the call or zen_tasks_list gave it" } });
    let uri = json!({ "uri": { "type": "string" } });
    let tasks = capabilities["extensions"].get(TASKS_EXTENSION_ID).is_some();
    let subscribe = capabilities["resources"]["subscribe"] == true;
    let read = json!({ "readOnlyHint": true });
    let write = json!({ "readOnlyHint": false, "destructiveHint": false });
    [
        (tasks, TASKS_GET, "Get a long-running task's status, and its result when it has finished", task_id.clone(), vec!["task_id"], read.clone()),
        (tasks, TASKS_CANCEL, "Ask the server to stop a long-running task", task_id, vec!["task_id"], json!({ "readOnlyHint": false, "destructiveHint": true })),
        (tasks, TASKS_LIST, "List the long-running tasks this connection started", json!({}), vec![], read.clone()),
        (subscribe, SUBSCRIBE, "Be told when an MCP resource changes (see zen_resources_updates)", uri.clone(), vec!["uri"], write.clone()),
        (subscribe, UNSUBSCRIBE, "Stop following an MCP resource", uri, vec!["uri"], write),
        (subscribe, UPDATES, "List the subscribed resources that changed since this was last asked", json!({}), vec![], read),
    ]
    .into_iter()
    .filter(|(on, name, ..)| *on && (cfg.include.is_empty() || cfg.include.iter().any(|n| n == name)) && !cfg.exclude.iter().any(|n| n == name))
    .map(|(_, name, description, properties, required, annotations)| ToolEntry {
        server: cfg.name.clone(),
        name: name.into(),
        description: description.into(),
        schema: json!({ "type": "object", "properties": properties, "required": required }),
        meta: Value::Null,
        annotations,
    })
    .collect()
}

fn invalid(why: impl Into<String>) -> ServiceError {
    ServiceError::McpError(McpError::invalid_params(why.into(), None))
}

fn text_arg<'a>(params: &'a Value, keys: &[&str]) -> Result<&'a str, ServiceError> {
    keys.iter().find_map(|k| params[*k].as_str()).filter(|s| !s.is_empty() && s.len() <= 2048).ok_or_else(|| invalid(format!("`{}` is required", keys[0])))
}

/// Run one of the operations above. A result without `content` is data the caller wraps as
/// structured content.
pub(super) async fn operate(conn: &Conn, method: &str, params: Value) -> Result<Value, ServiceError> {
    let hub = &conn.shared.hub;
    let peer = conn.service.peer();
    match method {
        "tasks/get" => {
            let id = text_arg(&params, &["task_id", "taskId"])?.to_string();
            let got = peer.get_task(GetTaskParams::new(id.clone())).await?;
            {
                let mut tasks = lock(&hub.tasks);
                if let Some(t) = tasks.get_mut(&id) {
                    t.status = status_text(&got.task.task.status);
                    t.message = got.task.task.status_message.clone();
                    t.updated_at = got.task.task.last_updated_at.clone();
                }
            }
            match got.task.payload {
                TaskPayload::Completed { result } => Ok(Value::Object(result)),
                TaskPayload::Failed { ref error } => {
                    let why = error.get("message").and_then(Value::as_str).unwrap_or("the task failed");
                    Ok(json!({ "isError": true, "content": [{ "type": "text", "text": format!("Task {id} failed: {why}") }] }))
                }
                _ => to_json(got),
            }
        }
        "tasks/cancel" => {
            let id = text_arg(&params, &["task_id", "taskId"])?;
            peer.cancel_task(CancelTaskParams::new(id)).await?;
            Ok(json!({ "task_id": id, "cancel_requested": true, "note": "Cancellation is cooperative: zen_tasks_get shows when it took." }))
        }
        "zen/tasks/list" => Ok(json!({ "tasks": lock(&hub.tasks).values().map(TaskRecord::view).collect::<Vec<_>>() })),
        "resources/subscribe" | "resources/unsubscribe" => follow_resource(conn, text_arg(&params, &["uri"])?, method == "resources/subscribe").await,
        "zen/resources/updates" => {
            let mut subs = lock(&hub.ctl.subs);
            let updated = std::mem::take(&mut subs.updated);
            Ok(json!({ "updated": updated, "subscribed": subs.uris.iter().collect::<Vec<_>>() }))
        }
        other => Err(ServiceError::McpError(McpError::invalid_request(format!("zenbot makes no `{other}` requests"), None))),
    }
}

// ---------- subscriptions ----------

fn is_2026(conn: &Conn) -> bool {
    conn.protocol == rmcp::model::ProtocolVersion::V_2026_07_28.to_string()
}

/// The notifications to ask a 2026 server for: its list changes (when it says it has them) and the
/// resources subscribed to.
fn filter_for(capabilities: &Value, uris: &BTreeSet<String>) -> SubscriptionFilter {
    let mut filter = SubscriptionFilter::new();
    let on = |cap: &str| capabilities[cap]["listChanged"] == true;
    filter.tools_list_changed = on("tools").then_some(true);
    filter.prompts_list_changed = on("prompts").then_some(true);
    filter.resources_list_changed = on("resources").then_some(true);
    filter.resource_subscriptions = (!uris.is_empty() && capabilities["resources"]["subscribe"] == true).then(|| uris.iter().cloned().collect());
    filter
}

fn is_empty(f: &SubscriptionFilter) -> bool {
    f.tools_list_changed.is_none() && f.prompts_list_changed.is_none() && f.resources_list_changed.is_none() && f.resource_subscriptions.is_none()
}

/// Start listening to a 2026-07-28 connection (nothing is asked of an older one; it gets
/// `resources/subscribe` when the agent subscribes).
pub(super) fn start(conn: &Arc<Conn>) {
    if !is_2026(conn) {
        return;
    }
    let task = tokio::spawn(listen_loop(conn.service.peer().clone(), Arc::downgrade(&conn.shared), conn.capabilities(), conn.shared.hub.ctl.clone()));
    *lock(&conn.shared.hub.listener) = Some(task.abort_handle());
}

/// Keep one `subscriptions/listen` request open with the filter `filter_for` gives, asking again
/// when the subscribed resources change, until the connection ends or the server can't listen.
async fn listen_loop(peer: Peer<RoleClient>, shared: Weak<Shared>, capabilities: Value, ctl: Arc<Control>) {
    let mut failures = 0;
    loop {
        let (filter, generation) = {
            let subs = lock(&ctl.subs);
            (filter_for(&capabilities, &subs.uris), subs.generation)
        };
        let acknowledge = |accepted: Option<SubscriptionFilter>, unsupported: Option<String>| {
            let mut subs = lock(&ctl.subs);
            subs.acked = generation;
            subs.accepted = accepted;
            subs.unsupported = unsupported;
            drop(subs);
            ctl.acked.notify_waiters();
        };
        if is_empty(&filter) {
            acknowledge(None, None);
            ctl.restart.notified().await;
            continue;
        }
        let mut listening = match peer.listen(filter).await {
            Ok(listening) => listening,
            Err(e) => {
                tracing::debug!("MCP server can't be listened to: {e}");
                acknowledge(None, Some(e.to_string()));
                return;
            }
        };
        acknowledge(Some(listening.acknowledged().clone()), None);
        let restarted = loop {
            tokio::select! {
                next = listening.next() => match next {
                    Ok(Some(n)) => {
                        let Some(shared) = shared.upgrade() else { return };
                        match n {
                            ServerNotification::ToolListChangedNotification(_) => note(&shared, Note::Tools),
                            ServerNotification::PromptListChangedNotification(_) => note(&shared, Note::Prompts),
                            ServerNotification::ResourceListChangedNotification(_) => note(&shared, Note::Resources),
                            ServerNotification::ResourceUpdatedNotification(u) => note(&shared, Note::Updated(u.params.uri)),
                            _ => {}
                        }
                    }
                    Ok(None) => break false,
                    Err(e) => {
                        tracing::debug!("MCP subscription ended: {e}");
                        break false;
                    }
                },
                _ = ctl.restart.notified() => {
                    let _ = listening.cancel().await;
                    break true;
                }
            }
        };
        if restarted {
            failures = 0;
        } else {
            // The server ended it: ask again, a few times, a little later each time.
            failures += 1;
            if failures > 5 || shared.upgrade().is_none() {
                return;
            }
            tokio::time::sleep(Duration::from_secs(failures)).await;
        }
    }
}

/// Subscribe to (or leave) a resource: `resources/subscribe` on an older server, a new listening on
/// a 2026-07-28 one (answered when the server has acknowledged it).
async fn follow_resource(conn: &Conn, uri: &str, on: bool) -> Result<Value, ServiceError> {
    let hub = &conn.shared.hub;
    let ctl = &hub.ctl;
    if on && conn.capabilities()["resources"]["subscribe"] != true {
        return Err(ServiceError::McpError(McpError::invalid_request("the server doesn't offer resource subscriptions", None)));
    }
    if on && lock(&ctl.subs).uris.len() >= MAX_SUBSCRIPTIONS && !lock(&ctl.subs).uris.contains(uri) {
        return Err(invalid(format!("at most {MAX_SUBSCRIPTIONS} subscriptions")));
    }
    if !is_2026(conn) {
        #[allow(deprecated)] // resources/subscribe is legacy-only; 2026-07-28 listens
        if on {
            conn.service.peer().subscribe(SubscribeRequestParams::new(uri)).await?;
        } else {
            conn.service.peer().unsubscribe(UnsubscribeRequestParams::new(uri)).await?;
        }
        let mut subs = lock(&ctl.subs);
        if on { subs.uris.insert(uri.to_string()); } else { subs.uris.remove(uri); }
        return Ok(json!({ "uri": uri, "subscribed": on }));
    }
    let wanted = {
        let mut subs = lock(&ctl.subs);
        let changed = if on { subs.uris.insert(uri.to_string()) } else { subs.uris.remove(uri) };
        if !changed {
            return Ok(json!({ "uri": uri, "subscribed": on }));
        }
        subs.generation += 1;
        subs.generation
    };
    ctl.restart.notify_one();
    let acknowledged = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let ack = ctl.acked.notified();
            tokio::pin!(ack);
            ack.as_mut().enable();
            {
                let subs = lock(&ctl.subs);
                if subs.acked >= wanted {
                    return (subs.unsupported.clone(), subs.accepted.clone());
                }
            }
            ack.await;
        }
    })
    .await;
    let (unsupported, accepted) = acknowledged.map_err(|_| ServiceError::McpError(McpError::internal_error("the server didn't answer the subscription within 10 s", None)))?;
    if let Some(why) = unsupported {
        let mut subs = lock(&ctl.subs);
        subs.uris.remove(uri);
        return Err(ServiceError::McpError(McpError::invalid_request(format!("the server can't be listened to: {why}"), None)));
    }
    if on && !accepted.is_some_and(|a| a.resource_subscriptions.is_some_and(|u| u.iter().any(|x| x == uri))) {
        lock(&ctl.subs).uris.remove(uri);
        return Err(ServiceError::McpError(McpError::invalid_request("the server didn't accept the subscription to that resource", None)));
    }
    Ok(json!({ "uri": uri, "subscribed": on }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::{parse_config, result_text, Server};
    use rmcp::model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, CustomNotification, DetailedTask, ElicitRequest, ElicitRequestParams, GetTaskResult, ListToolsResult, ResourceUpdatedNotification,
        ResourceUpdatedNotificationParam, ServerCapabilities, ServerConfig, Task, TaskStatus, Tool,
    };
    use rmcp::service::{RequestContext, SubscriptionContext, SubscriptionSink};
    use rmcp::{RoleServer, ServerHandler, ServiceExt};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// What the fixture server saw.
    #[derive(Default)]
    struct Seen {
        /// `tools/call` requests that arrived.
        started: Notify,
        /// Requests cancelled on the wire (`hang`), tasks cancelled (`tasks/cancel`).
        cancelled: AtomicUsize,
        task_cancelled: AtomicUsize,
        polls: AtomicUsize,
        /// The answers to a task's form.
        answered: Mutex<Option<Value>>,
        /// Calls to `needs_url`.
        needs_url: AtomicUsize,
        /// `resources/subscribe` requests (older protocols) and the peer to push updates with.
        subscribed: Mutex<Vec<String>>,
        peer: Mutex<Option<Peer<RoleServer>>>,
        sink: Mutex<Option<SubscriptionSink>>,
        sink_ready: Notify,
    }

    #[derive(Clone)]
    struct Rich {
        legacy: bool,
        seen: Arc<Seen>,
    }

    fn form(message: &str) -> ElicitRequestParams {
        ElicitRequestParams::FormElicitationParams {
            meta: None,
            message: message.into(),
            requested_schema: serde_json::from_value(json!({"type":"object","properties":{"name":{"type":"string"}},"required":["name"]})).unwrap(),
        }
    }

    fn task(id: &str) -> Task {
        Task::new(id, TaskStatus::Working, "2026-12-09T10:00:00Z", "2026-12-09T10:00:00Z").with_poll_interval_ms(200)
    }

    fn detailed(id: &str, payload: TaskPayload) -> GetTaskResult {
        GetTaskResult::new(DetailedTask::new(task(id), payload))
    }

    impl ServerHandler for Rich {
        fn get_info(&self) -> ServerConfig {
            ServerConfig::new(ServerCapabilities::builder().enable_tools().enable_tool_list_changed().enable_resources().enable_resources_subscribe().enable_tasks().build())
        }

        async fn discover(&self, _: RequestContext<RoleServer>) -> Result<rmcp::model::DiscoverResult, McpError> {
            if self.legacy {
                return Err(McpError::method_not_found::<rmcp::model::DiscoverRequestMethod>());
            }
            Ok(rmcp::model::DiscoverResult::from_server_info(self.supported_protocol_versions().into_owned(), self.get_info()))
        }

        async fn list_tools(&self, _: Option<rmcp::model::PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListToolsResult, McpError> {
            let schema = Arc::new(json!({"type":"object"}).as_object().unwrap().clone());
            Ok(ListToolsResult::with_all_items(["progress", "hang", "job", "forever", "ask_task", "ask_url", "needs_url"].map(|n| Tool::new(n, format!("The {n} tool."), schema.clone())).to_vec()))
        }

        async fn call_tool(&self, request: CallToolRequestParams, context: RequestContext<RoleServer>) -> Result<CallToolResponse, McpError> {
            self.seen.started.notify_one();
            *self.seen.peer.lock().unwrap() = Some(context.peer.clone());
            let text = |t: String| Ok(CallToolResult::success(vec![ContentBlock::text(t)]).into());
            let args = request.arguments.clone().unwrap_or_default();
            match request.name.as_ref() {
                "progress" => {
                    let token = context.meta.get_progress_token().expect("the client numbers its requests");
                    for i in 1..=3 {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                        context.peer.notify_progress(ProgressNotificationParam::new(token.clone(), i as f64).with_total(3.0).with_message(format!("step {i}"))).await.map_err(|e| McpError::internal_error(e.to_string(), None))?;
                    }
                    text("progressed".into())
                }
                "hang" => {
                    context.ct.cancelled().await;
                    self.seen.cancelled.fetch_add(1, Ordering::SeqCst);
                    Err(McpError::internal_error("cancelled", None))
                }
                "job" => Ok(rmcp::model::CreateTaskResult::new(task("t-job")).into()),
                "forever" => Ok(rmcp::model::CreateTaskResult::new(task("t-forever")).into()),
                "ask_task" => Ok(rmcp::model::CreateTaskResult::new(task("t-ask")).into()),
                "ask_url" => {
                    let params = ElicitRequestParams::UrlElicitationParams {
                        meta: None,
                        message: "Sign in".into(),
                        url: args.get("url").and_then(Value::as_str).unwrap_or("").into(),
                        elicitation_id: "e-ask".into(),
                    };
                    let answer = context.peer.create_elicitation(params).await.map_err(|e| McpError::internal_error(e.to_string(), None))?;
                    text(format!("{:?}", answer.action))
                }
                "needs_url" => {
                    if self.seen.needs_url.fetch_add(1, Ordering::SeqCst) == 0 {
                        // The owner is asked first; the server says it is done a moment later.
                        let peer = context.peer.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(700)).await;
                            let _ = peer.send_notification(rmcp::model::ServerNotification::CustomNotification(CustomNotification::new("notifications/elicitation/complete", Some(json!({"elicitationId":"e1"}))))).await;
                        });
                        return Err(McpError::new(
                            ErrorCode(URL_REQUIRED),
                            "the owner must sign in",
                            Some(json!({"elicitations":[{"mode":"url","elicitationId":"e1","url":"https://example.com/auth","message":"Sign in to continue"}]})),
                        ));
                    }
                    text("signed in".into())
                }
                _ => Err(McpError::invalid_params("unknown tool", None)),
            }
        }

        async fn get_task(&self, request: GetTaskParams, _: RequestContext<RoleServer>) -> Result<GetTaskResult, McpError> {
            let polls = self.seen.polls.fetch_add(1, Ordering::SeqCst);
            let done = |t: &str| TaskPayload::Completed { result: serde_json::from_value(json!({"content":[{"type":"text","text":t}],"isError":false})).unwrap() };
            Ok(match request.task_id.as_str() {
                "t-job" if polls < 2 => detailed("t-job", TaskPayload::Working),
                "t-job" => detailed("t-job", done("job done")),
                "t-forever" if self.seen.task_cancelled.load(Ordering::SeqCst) > 0 => detailed("t-forever", TaskPayload::Cancelled),
                "t-forever" => detailed("t-forever", TaskPayload::Working),
                "t-ask" => match self.seen.answered.lock().unwrap().clone() {
                    None => {
                        let mut ask = rmcp::model::InputRequests::new();
                        ask.insert("who".into(), InputRequest::Elicitation(ElicitRequest::new(form("Name?"))));
                        detailed("t-ask", TaskPayload::InputRequired { input_requests: ask })
                    }
                    Some(answers) => detailed("t-ask", done(&format!("hello {}", answers["who"]["content"]["name"].as_str().unwrap_or("?")))),
                },
                _ => return Err(McpError::invalid_params("no such task", None)),
            })
        }

        async fn cancel_task(&self, _: CancelTaskParams, _: RequestContext<RoleServer>) -> Result<(), McpError> {
            self.seen.task_cancelled.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn update_task(&self, request: UpdateTaskParams, _: RequestContext<RoleServer>) -> Result<(), McpError> {
            *self.seen.answered.lock().unwrap() = Some(serde_json::to_value(&request.input_responses).unwrap());
            Ok(())
        }

        fn accepted_subscription_filter(&self, requested: &SubscriptionFilter) -> Option<SubscriptionFilter> {
            Some(requested.clone())
        }

        async fn listen(&self, context: SubscriptionContext) -> Result<(), McpError> {
            *self.seen.sink.lock().unwrap() = Some(context.sink().clone());
            self.seen.sink_ready.notify_one();
            context.cancelled().await;
            Ok(())
        }

        #[allow(deprecated)]
        async fn subscribe(&self, request: SubscribeRequestParams, _: RequestContext<RoleServer>) -> Result<(), McpError> {
            self.seen.subscribed.lock().unwrap().push(request.uri);
            Ok(())
        }
    }

    fn server(config: Value) -> Server {
        let (configs, problems) = parse_config(&json!({"mcpServers":{"fixture": config}}).to_string());
        assert!(problems.is_empty(), "{problems:?}");
        Server { cfg: configs[0].clone(), agent: None, state: tokio::sync::Mutex::default(), auth: Arc::default() }
    }

    async fn connect(legacy: bool, timeout_s: u64) -> (Server, Arc<Conn>, Arc<Seen>) {
        let server = server(json!({"command":"unused", "timeout_s": timeout_s}));
        let seen = Arc::new(Seen::default());
        let (server_end, client_end) = tokio::io::duplex(1 << 16);
        let fixture = Rich { legacy, seen: seen.clone() };
        tokio::spawn(async move {
            if let Ok(running) = fixture.serve(server_end).await {
                let _ = running.waiting().await;
            }
        });
        let conn = server.open(client_end, None, None, Arc::new(Shared::default())).await.unwrap();
        (server, conn, seen)
    }

    async fn session(db: &sqlx::SqlitePool) -> Uuid {
        let session = Uuid::new_v4();
        sqlx::query("INSERT INTO sessions(id,model) VALUES($1,'faux/smoke')").bind(session).execute(db).await.unwrap();
        session
    }

    async fn call(server: &Server, conn: &Arc<Conn>, tool: &str, args: Value, owner: Option<(&crate::AppState, Uuid)>) -> anyhow::Result<Value> {
        server.operate(conn, "tools/call", json!({"name": tool, "arguments": args}), owner).await
    }

    /// Waits for the request the call put to the owner and answers it as they would.
    async fn owner_answers(db: &sqlx::SqlitePool, session: Uuid, response: Value) -> (Value, String) {
        let id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(id) = sqlx::query_scalar::<_, Uuid>("SELECT id FROM mcp_interactions WHERE session_id=$1 AND status='pending'").bind(session).fetch_optional(db).await.unwrap() {
                    break id;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the request reached the owner");
        let (schema, message): (Value, String) = sqlx::query_as("SELECT schema, message FROM mcp_interactions WHERE id=$1").bind(id).fetch_one(db).await.unwrap();
        crate::mcp_interaction::respond(db, id, &response).await.unwrap();
        (schema, message)
    }

    fn events(rx: &mut tokio::sync::broadcast::Receiver<String>, kind: &str) -> Vec<Value> {
        let mut out = Vec::new();
        while let Ok(e) = rx.try_recv() {
            let e: Value = serde_json::from_str(&e).unwrap();
            if e["type"] == kind {
                out.push(e);
            }
        }
        out
    }

    #[test]
    fn zenbot_offers_forms_addresses_and_tasks() {
        let client = crate::mcp::Client { server: "s".into(), sampling: None, timeout: Duration::from_secs(1), shared: Arc::default() };
        let capabilities = serde_json::to_value(rmcp::ClientHandler::get_info(&client).capabilities).unwrap();
        assert!(capabilities["elicitation"]["url"].is_object() && capabilities["elicitation"]["form"].is_object(), "{capabilities}");
        assert!(capabilities["extensions"][TASKS_EXTENSION_ID].is_object(), "{capabilities}");
    }

    #[test]
    fn a_servers_capabilities_add_its_task_and_subscription_operations() {
        let cfg = server(json!({"command":"x"})).cfg;
        let names = |caps: Value, cfg: &crate::mcp::ServerConfig| entries(cfg, &caps).into_iter().map(|t| t.name).collect::<Vec<_>>();
        assert!(names(json!({"tools":{}}), &cfg).is_empty());
        assert_eq!(names(json!({"extensions":{TASKS_EXTENSION_ID:{}}}), &cfg), ["zen_tasks_get", "zen_tasks_cancel", "zen_tasks_list"]);
        assert_eq!(names(json!({"resources":{"subscribe":true}}), &cfg), ["zen_resources_subscribe", "zen_resources_unsubscribe", "zen_resources_updates"]);
        assert!(names(json!({"resources":{}}), &cfg).is_empty());
        let narrowed = server(json!({"command":"x", "exclude": ["zen_tasks_cancel"]})).cfg;
        assert_eq!(names(json!({"extensions":{TASKS_EXTENSION_ID:{}}}), &narrowed), ["zen_tasks_get", "zen_tasks_list"]);
        assert_eq!(method("zen_tasks_get"), Some("tasks/get"));
        assert!(crate::mcp::service_method("zen_resources_subscribe").is_some() && crate::mcp::service_method("echo").is_none());
    }

    /// A server reporting progress isn't cut off by its timeout, and the owner's session sees the progress.
    #[tokio::test]
    async fn progress_keeps_a_slow_call_alive_and_reaches_the_session() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let session = session(&db).await;
        let mut rx = app.subscribe(session).await;
        let (server, conn, _) = connect(false, 1).await;
        // 1.8 s of work against a 1 s timeout.
        let result = call(&server, &conn, "progress", json!({}), Some((&app, session))).await.unwrap();
        assert_eq!(result_text(&result), "progressed");
        let progress = events(&mut rx, "mcp_progress");
        assert_eq!(progress.len(), 3, "{progress:?}");
        assert_eq!((progress[2]["progress"].as_f64(), progress[2]["total"].as_f64(), progress[2]["message"].as_str(), progress[2]["server"].as_str(), progress[2]["tool"].as_str()), (Some(3.0), Some(3.0), Some("step 3"), Some("fixture"), Some("progress")));
        assert!(lock(&conn.shared.hub.watches).is_empty(), "the call's token is forgotten");
        // With no one behind the call it is the same (no session to tell).
        assert_eq!(result_text(&call(&server, &conn, "progress", json!({}), None).await.unwrap()), "progressed");
    }

    /// Stopping the turn drops the call: the server is told, so it stops work nobody will read.
    #[tokio::test]
    async fn dropping_a_call_cancels_the_request_on_the_server() {
        let (server, conn, seen) = connect(false, 30).await;
        let server = Arc::new(server);
        let running = {
            let (server, conn) = (server.clone(), conn.clone());
            tokio::spawn(async move { call(&server, &conn, "hang", json!({}), None).await })
        };
        tokio::time::timeout(Duration::from_secs(5), seen.started.notified()).await.unwrap();
        running.abort();
        let _ = running.await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while seen.cancelled.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the server saw notifications/cancelled");
        assert!(conn.usable(), "the connection carries on");
    }

    /// A server that makes a task of a call: it's followed to its result, which is an ordinary one.
    #[tokio::test]
    async fn a_task_is_followed_to_its_result() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let session = session(&db).await;
        let mut rx = app.subscribe(session).await;
        let (server, conn, seen) = connect(false, 10).await;
        let result = call(&server, &conn, "job", json!({}), Some((&app, session))).await.unwrap();
        assert_eq!(result_text(&result), "job done");
        assert!(seen.polls.load(Ordering::SeqCst) >= 3);
        assert_eq!(seen.task_cancelled.load(Ordering::SeqCst), 0, "a finished task isn't cancelled");
        let statuses: Vec<String> = events(&mut rx, "mcp_task").iter().map(|e| e["status"].as_str().unwrap().to_string()).collect();
        assert_eq!((statuses.first().map(String::as_str), statuses.last().map(String::as_str)), (Some("working"), Some("completed")), "{statuses:?}");
        assert!(conn.shared.hub.open_tasks().is_empty());
        // The tool is told apart from the task's own status updates: nothing is left to poll.
        assert_eq!(lock(&conn.shared.hub.tasks)["t-job"].status, "completed");
    }

    /// A task that outlasts the call's time is left running, with what's needed to pick it up.
    #[tokio::test]
    async fn a_task_that_outlasts_the_call_is_left_running_and_can_be_resumed_or_cancelled() {
        let (server, conn, seen) = connect(false, 1).await;
        let result = call(&server, &conn, "forever", json!({}), None).await.unwrap();
        let text = result_text(&result);
        assert!(text.contains("t-forever") && text.contains("still working") && text.contains("fixture_zen_tasks_get"), "{text}");
        assert_eq!(result["structuredContent"]["task"]["task_id"], "t-forever");
        assert_eq!(seen.task_cancelled.load(Ordering::SeqCst), 0, "left running, not cancelled");
        assert!(conn.usable());
        assert_eq!(conn.shared.hub.open_tasks().len(), 1);
        let got = server.operate(&conn, "tasks/get", json!({"task_id": "t-forever"}), None).await.unwrap();
        assert_eq!(got["status"], "working");
        let listed = server.operate(&conn, "zen/tasks/list", json!({}), None).await.unwrap();
        assert_eq!(listed["tasks"][0]["task_id"], "t-forever");
        let cancelled = server.operate(&conn, "tasks/cancel", json!({"task_id": "t-forever"}), None).await.unwrap();
        assert_eq!(cancelled["cancel_requested"], true);
        assert_eq!(seen.task_cancelled.load(Ordering::SeqCst), 1);
        assert_eq!(server.operate(&conn, "tasks/get", json!({"task_id": "t-forever"}), None).await.unwrap()["status"], "cancelled");
        assert_eq!(lock(&conn.shared.hub.tasks)["t-forever"].status, "cancelled");
        assert!(server.operate(&conn, "tasks/get", json!({}), None).await.unwrap_err().to_string().contains("task_id"));
    }

    #[tokio::test]
    async fn dropping_a_call_that_follows_a_task_cancels_the_task() {
        let (server, conn, seen) = connect(false, 30).await;
        let server = Arc::new(server);
        let running = {
            let (server, conn) = (server.clone(), conn.clone());
            tokio::spawn(async move { call(&server, &conn, "forever", json!({}), None).await })
        };
        tokio::time::sleep(Duration::from_millis(600)).await;
        running.abort();
        let _ = running.await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while seen.task_cancelled.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the server saw tasks/cancel");
    }

    /// A task that needs the owner: the form goes to them, their answer goes back with `tasks/update`.
    #[tokio::test]
    async fn a_task_asks_the_owner_and_carries_on() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let session = session(&db).await;
        let (server, conn, seen) = connect(false, 10).await;
        let server = Arc::new(server);
        let running = {
            let (server, conn, app) = (server.clone(), conn.clone(), app.clone());
            tokio::spawn(async move { call(&server, &conn, "ask_task", json!({}), Some((&app, session))).await })
        };
        let (_, message) = owner_answers(&db, session, json!({"action":"accept","content":{"name":"Jo"}})).await;
        assert_eq!(message, "Name?");
        assert_eq!(result_text(&running.await.unwrap().unwrap()), "hello Jo");
        assert_eq!(seen.answered.lock().unwrap().as_ref().unwrap()["who"]["action"], "accept");
        // No one behind the call: the form is refused.
        let (server2, conn2, _) = connect(false, 10).await;
        let refused = call(&server2, &conn2, "ask_task", json!({}), None).await.unwrap_err();
        assert!(format!("{refused:#}").contains("unambiguous"), "{refused:#}");
    }

    /// A request to visit an address goes to the owner with its full address; they only agree to go.
    #[tokio::test]
    async fn an_address_goes_to_the_owner_and_only_safe_ones() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let session = session(&db).await;
        let (server, conn, _) = connect(true, 10).await;
        let server = Arc::new(server);
        let running = {
            let (server, conn, app) = (server.clone(), conn.clone(), app.clone());
            tokio::spawn(async move { call(&server, &conn, "ask_url", json!({"url": "https://Example.com/auth?x=1"}), Some((&app, session))).await })
        };
        let (stored, message) = owner_answers(&db, session, json!({"action":"accept"})).await;
        assert_eq!(message, "Sign in");
        assert_eq!((stored["mode"].as_str(), stored["url"].as_str()), (Some("url"), Some("https://example.com/auth?x=1")));
        assert_eq!(result_text(&running.await.unwrap().unwrap()), "Accept");
        let tape: String = sqlx::query_scalar("SELECT group_concat(payload) FROM tape_events WHERE session_id=$1").bind(session).fetch_one(&db).await.unwrap();
        assert!(tape.contains("https://example.com/auth?x=1") && tape.contains("doesn't open it for you"), "{tape}");
        // Content is for forms.
        let running = {
            let (server, conn, app) = (server.clone(), conn.clone(), app.clone());
            tokio::spawn(async move { call(&server, &conn, "ask_url", json!({"url": "https://example.com/a"}), Some((&app, session))).await })
        };
        let id = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(id) = sqlx::query_scalar::<_, Uuid>("SELECT id FROM mcp_interactions WHERE session_id=$1 AND status='pending'").bind(session).fetch_optional(&db).await.unwrap() { break id; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let pending = crate::mcp_interaction::list(&db).await.unwrap();
        assert_eq!((pending["requests"][0]["mode"].as_str(), pending["requests"][0]["url"].as_str()), (Some("url"), Some("https://example.com/a")));
        assert!(crate::mcp_interaction::respond(&db, id, &json!({"action":"accept","content":{"x":1}})).await.is_err());
        crate::mcp_interaction::respond(&db, id, &json!({"action":"decline"})).await.unwrap();
        assert_eq!(result_text(&running.await.unwrap().unwrap()), "Decline");
        // Never shown: a script, plain http, credentials.
        for bad in ["javascript:alert(1)", "http://evil.example/x", "https://user:pw@example.com/", "file:///etc/passwd", "https://exa mple.com"] {
            assert_eq!(result_text(&call(&server, &conn, "ask_url", json!({"url": bad}), Some((&app, session))).await.unwrap()), "Cancel", "{bad}");
        }
        assert_eq!(sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_interactions WHERE status='pending'").fetch_one(&db).await.unwrap(), 0);
    }

    #[test]
    fn addresses_are_checked_before_they_are_shown() {
        use crate::mcp_interaction::checked_url;
        assert_eq!(checked_url("https://example.com/a?b=c#d").unwrap(), "https://example.com/a?b=c#d");
        assert_eq!(checked_url("http://localhost:8080/cb").unwrap(), "http://localhost:8080/cb");
        assert!(checked_url("https://bücher.example/").unwrap().contains("xn--"), "an internationalized name shows as punycode");
        for bad in ["", "example.com", "ftp://example.com", "http://example.com", "https://u@example.com", "https://example.com/\n", &format!("https://example.com/{}", "a".repeat(2100))] {
            assert!(checked_url(bad).is_err(), "{bad}");
        }
    }

    /// The server's -32042: the owner is asked, the call waits for "done" and goes again.
    #[tokio::test]
    async fn a_required_address_is_visited_and_the_call_goes_again() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let session = session(&db).await;
        let mut rx = app.subscribe(session).await;
        let (server, conn, seen) = connect(true, 10).await;
        let server = Arc::new(server);
        let running = {
            let (server, conn, app) = (server.clone(), conn.clone(), app.clone());
            tokio::spawn(async move { call(&server, &conn, "needs_url", json!({}), Some((&app, session))).await })
        };
        let (stored, message) = owner_answers(&db, session, json!({"action":"accept"})).await;
        assert_eq!((message.as_str(), stored["url"].as_str()), ("Sign in to continue", Some("https://example.com/auth")));
        let began = std::time::Instant::now();
        assert_eq!(result_text(&running.await.unwrap().unwrap()), "signed in");
        assert_eq!(seen.needs_url.load(Ordering::SeqCst), 2);
        assert!(began.elapsed() < Duration::from_secs(20), "waited for the notification, not the two minutes");
        let done = events(&mut rx, "mcp_elicitation_complete");
        assert_eq!(done.len(), 1, "{done:?}");
        assert_eq!(done[0]["elicitation_id"], "e1");
        // Declined: the call fails and the server isn't asked again.
        seen.needs_url.store(0, Ordering::SeqCst);
        let declining = {
            let (server, conn, app) = (server.clone(), conn.clone(), app.clone());
            tokio::spawn(async move { call(&server, &conn, "needs_url", json!({}), Some((&app, session))).await })
        };
        owner_answers(&db, session, json!({"action":"decline"})).await;
        let error = format!("{:#}", declining.await.unwrap().unwrap_err());
        assert!(error.contains("didn't agree"), "{error}");
        assert_eq!(seen.needs_url.load(Ordering::SeqCst), 1);
        // Nobody behind the call: the server's error is the call's.
        seen.needs_url.store(0, Ordering::SeqCst);
        let error = format!("{:#}", call(&server, &conn, "needs_url", json!({}), None).await.unwrap_err());
        assert!(error.contains("no one is behind"), "{error}");
    }

    async fn updates(server: &Server, conn: &Arc<Conn>, expect: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let got = server.operate(conn, "zen/resources/updates", json!({}), None).await.unwrap();
                if got["updated"].as_array().unwrap().iter().any(|u| u == expect) {
                    break got;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the update arrived")
    }

    /// A 2026-07-28 server is listened to: its tool list marks the catalog stale, and the resources
    /// the agent subscribed to are reported when they change.
    #[tokio::test]
    async fn a_2026_server_is_listened_to() {
        let (server, conn, seen) = connect(false, 10).await;
        assert_eq!(conn.protocol, "2026-07-28");
        tokio::time::timeout(Duration::from_secs(5), seen.sink_ready.notified()).await.expect("the list changes are listened to from the start");
        let sink = seen.sink.lock().unwrap().clone().unwrap();
        assert!(!conn.stale());
        sink.send(rmcp::model::ServerNotification::ToolListChangedNotification(Default::default())).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async { while !conn.stale() { tokio::time::sleep(Duration::from_millis(20)).await } }).await.expect("stale");
        // Subscribing restarts the listening with the new set; answered once the server accepted it.
        let subscribed = server.operate(&conn, "resources/subscribe", json!({"uri": "file:///log"}), None).await.unwrap();
        assert_eq!(subscribed, json!({"uri": "file:///log", "subscribed": true}));
        assert_eq!(conn.shared.hub.subscribed(), ["file:///log"]);
        tokio::time::timeout(Duration::from_secs(5), seen.sink_ready.notified()).await.expect("listening again with the resource");
        let sink = seen.sink.lock().unwrap().clone().unwrap();
        sink.send(rmcp::model::ServerNotification::ResourceUpdatedNotification(ResourceUpdatedNotification::new(ResourceUpdatedNotificationParam::new("file:///log")))).await.unwrap();
        let got = updates(&server, &conn, "file:///log").await;
        assert_eq!(got["subscribed"], json!(["file:///log"]));
        assert_eq!(server.operate(&conn, "zen/resources/updates", json!({}), None).await.unwrap()["updated"], json!([]), "reported once");
        let left = server.operate(&conn, "resources/unsubscribe", json!({"uri": "file:///log"}), None).await.unwrap();
        assert_eq!(left["subscribed"], false);
        assert!(conn.shared.hub.subscribed().is_empty());
        // Not a thing the server offers.
        assert!(server.operate(&conn, "resources/subscribe", json!({}), None).await.is_err());
    }

    /// An older server gets `resources/subscribe`, and its updates arrive as ordinary notifications.
    #[tokio::test]
    async fn an_older_server_is_subscribed_to_with_resources_subscribe() {
        let (server, conn, seen) = connect(true, 10).await;
        assert_eq!(conn.protocol, "2025-11-25");
        server.operate(&conn, "resources/subscribe", json!({"uri": "file:///log"}), None).await.unwrap();
        assert_eq!(*seen.subscribed.lock().unwrap(), ["file:///log"]);
        assert_eq!(conn.shared.hub.subscribed(), ["file:///log"]);
        // The server's peer exists once it has seen a request.
        let peer = seen.peer.lock().unwrap().clone();
        let peer = match peer {
            Some(p) => p,
            None => {
                let _ = call(&server, &conn, "job", json!({}), None).await;
                seen.peer.lock().unwrap().clone().unwrap()
            }
        };
        peer.notify_resource_updated(ResourceUpdatedNotificationParam::new("file:///log")).await.unwrap();
        updates(&server, &conn, "file:///log").await;
    }
}
