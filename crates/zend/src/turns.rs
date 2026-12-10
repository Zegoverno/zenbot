//! A turn's lifecycle: starting it (owner or kernel), compiling what it sends (compile.rs),
//! ending it, recording it (`turns`), durable busy prompts/tool-boundary steering, and the watchdog
//! for turns that stall. Start/finish/summary reservations are released even on task exit.

use super::*;
use zen_proto::worker;

/// A turn in progress. A session has at most one.
pub(crate) struct Turn {
    /// The engine slot it holds; freed when the turn is removed.
    pub(crate) _slot: Option<tokio::sync::OwnedSemaphorePermit>,
    pub(crate) worker: usize,
    /// Set to true to stop the kernel's tool calls for this turn (abort, crash, end).
    pub(crate) cancel: watch::Sender<bool>,
    pub(crate) last_activity: Instant,
    pub(crate) tools_running: usize,
    /// When `turn.abort` was sent (by the user or the watchdog); the turn is ended by force if it lingers.
    pub(crate) abort_sent: Option<Instant>,
    pub(crate) model: String,
    /// Instruction files this session has already been given (see context.rs).
    pub(crate) context: HashSet<PathBuf>,
    /// The turn's row in `turns`; its model and tool calls are recorded under it.
    pub(crate) turn_id: Uuid,
    pub(crate) started: Instant,
    /// Model id the provider reported for the turn's latest model call.
    pub(crate) model_resolved: Option<String>,
    /// The worker's `turn.usage` report, if any (engine, version, turn totals).
    pub(crate) reported: Value,
    /// Where this session's tools run: its own workspace, or the kernel's.
    pub(crate) workspace: PathBuf,
    /// What the turn sent (measure::record) and why it can't reuse the cache, judged at the start.
    pub(crate) sent: Value,
    pub(crate) cache_break: Option<&'static str>,
    /// The previous turn's context size, to check the provider really reused its cache.
    pub(crate) prev_context: Option<i64>,
    /// Set when a tool ended the model's turn (a question to the owner, a verdict; agent.rs);
    /// later tool calls are refused.
    pub(crate) ending: Option<&'static str>,
    /// Failed tool calls of this turn by tool and error (dispatch.rs): the same failure repeated
    /// ends the model's turn instead of letting it retry for hours.
    pub(crate) failures: HashMap<String, u32>,
    /// The session's kind (`verifier` for a child that checks work; agent.rs), read when the turn
    /// starts, so tool calls don't read it from the database.
    pub(crate) kind: Option<String>,
    /// Who the session is and what it may use (agents.rs), read when the turn starts.
    pub(crate) agent: crate::agents::Agent,
}

/// Stop turns that have gone quiet: no message from the worker and no tool running for
/// ZEN_TURN_IDLE_SECS (default 600). First ask the worker to abort; if the turn is still
/// there ZEN_TURN_ABORT_GRACE_SECS (default 30) after any abort, end it in the kernel.
pub(crate) async fn watchdog(app: AppState) {
    let idle_limit = Duration::from_secs(crate::config::get().turn_idle_secs);
    let grace = Duration::from_secs(crate::config::get().turn_abort_grace_secs);
    loop {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let mut to_abort = Vec::new();
        let mut to_end = Vec::new();
        for (id, t) in app.turns.lock().await.iter_mut() {
            match t.abort_sent {
                Some(at) if at.elapsed() > grace => to_end.push(*id),
                None if t.tools_running == 0 && t.last_activity.elapsed() > idle_limit => {
                    t.abort_sent = Some(Instant::now());
                    let _ = t.cancel.send(true);
                    to_abort.push((*id, t.worker, t.turn_id));
                }
                _ => {}
            }
        }
        // All at once: each request may wait up to 30 s for a worker that is itself stuck.
        futures_util::future::join_all(to_abort.into_iter().map(|(id, worker, turn_id)| {
            let app = &app;
            async move {
                tracing::warn!("turn in session {id} stalled; aborting");
                let _ = app.workers[worker].mind().call(&abort_request(id, turn_id)).await;
            }
        }))
        .await;
        for id in to_end {
            tracing::warn!("turn in session {id} did not stop after abort; ending it");
            finish_turn(&app, id, json!("the turn stopped responding and was ended")).await;
        }
    }
}

/// End a session's turn in the kernel: cancel its tool calls, free the session, tell clients.
/// Returns false if no turn was running (e.g. it was already ended).
pub(crate) async fn finish_turn(app: &AppState, id: Uuid, error: Value) -> bool {
    let mut finishing = app.finishing.lock().await;
    let Some(turn) = app.turns.lock().await.remove(&id) else { return false };
    finishing.insert(id);
    // A call still in flight keeps its own handle; the next turn starts a fresh order.
    app.tool_order.lock().await.remove(&id);
    drop(finishing);
    let _finishing = SessionFlag { app: app.clone(), id, finishing: true };
    let _ = turn.cancel.send(true);
    let Recorded { turn: summary, parent, session_cost: cost } = match record_turn(app, &turn, &error).await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("recording turn {}: {e:#}", turn.turn_id);
            let parent = sqlx::query_scalar("SELECT parent FROM sessions WHERE id = $1").bind(id).fetch_optional(&app.db).await.ok().flatten().flatten();
            let cost = sqlx::query_scalar(&format!("SELECT {}", session_cost("$1"))).bind(id).fetch_one(&app.db).await.unwrap_or(0.0);
            Recorded { turn: Value::Null, parent, session_cost: cost }
        }
    };
    // A cleanly finished turn leaves the engine's own session (if it keeps one) in sync with the tape.
    let es = &turn.reported["engine_session"];
    if error.is_null() && es["resumable"] == true {
        let engine = turn.model.split_once('/').map(|(e, _)| e).unwrap_or("");
        if let Err(e) = tape::append(&app.db, id, "engine_session", &json!({ "engine": engine, "id": es["id"] })).await {
            tracing::error!("recording engine session for {id}: {e:#}");
        }
    }
    app.emit(id, json!({ "type": "end", "error": error, "cost": cost, "turn": summary, "next": false })).await;
    if let Some(waiter) = app.waiters.lock().await.remove(&id) {
        let _ = waiter.send(());
    }
    // A child session's turn (a verifier) counts toward its parent's work: tell the parent's clients.
    if let Some(parent) = parent {
        app.emit(parent, json!({ "type": "child_end", "turn": summary })).await;
    }
    if error.is_null() {
        assist::after_turn(app, id, turn.kind.as_deref(), turn.ending);
        if crate::agent::owner_driven(turn.kind.as_deref()) {
            crate::memory::capture_turn(app, id);
        }
        let size = summary["context_tokens"].as_i64().or(turn.sent["est_tokens"].as_i64()).unwrap_or(0);
        prepare_summary_if_needed(app, id, &turn.model, size).await;
    }
    true
}

/// Past the soft limit, prepare a summary in the background so the next turn after a pause can
/// apply it (compact.rs). One at a time per session; none while one is waiting to be applied.
pub(crate) async fn prepare_summary_if_needed(app: &AppState, id: Uuid, model: &str, size: i64) {
    let info = model_info(app, model).await.unwrap_or(Value::Null);
    let settings = compact::Settings::from_env(info["context"].as_i64());
    if !settings.over_soft(size) || !app.compacting.lock().await.insert(id) {
        return;
    }
    let (app, model) = (app.clone(), model.to_string());
    tokio::spawn(async move {
        let _guard = Compacting { app: app.clone(), id };
        let res = match compact::pending(&app.db, id).await {
            Ok(Some(_)) => Ok(None),
            Ok(None) => compact::prepare(&app, id, settings.keep_tokens(), &model).await,
            Err(e) => Err(e.into()),
        };
        match res {
            Ok(Some(c)) => tracing::info!("prepared summary {c} for session {id} ({size} tokens)"),
            Ok(None) => {}
            Err(e) => tracing::error!("preparing a summary for session {id}: {e:#}"),
        }
    });
}

struct Compacting { app: AppState, id: Uuid }
impl Drop for Compacting {
    fn drop(&mut self) {
        let (app, id) = (self.app.clone(), self.id);
        tokio::spawn(async move { app.compacting.lock().await.remove(&id); });
    }
}

/// A session's cost: its turns, plus calls recorded before turns were (they have no turn_id).
pub(crate) fn session_cost(session: &str) -> String {
    format!(
        "(COALESCE((SELECT SUM(cost_usd) FROM turns t WHERE t.session_id = {session}), 0.0)
          + COALESCE((SELECT SUM(cost_usd) FROM model_calls m WHERE m.session_id = {session} AND m.turn_id IS NULL), 0.0))"
    )
}

/// A closed turn's row as JSON, with what ending it needs from its session.
pub(crate) struct Recorded {
    pub(crate) turn: Value,
    /// The session's parent (a verifier's), whose clients hear of the turn.
    pub(crate) parent: Option<Uuid>,
    /// The session's cost, this turn included.
    pub(crate) session_cost: f64,
}

/// Close a turn's row: outcome, duration, counts and totals. The worker's own turn report wins
/// where it has a figure (Claude Code's covers side calls the stream never shows); otherwise the
/// totals are summed from the turn's model calls. Returns the row, its session's parent and cost.
pub(crate) async fn record_turn(app: &App, turn: &Turn, error: &Value) -> Result<Recorded> {
    let outcome = match error.as_str() {
        None => "ok",
        Some("interrupted") => "interrupted",
        Some(_) => "error",
    };
    let r = &per_turn_report(app, turn).await?;
    let int = |k: &str| r.get(k).and_then(Value::as_i64);
    let (first_read, context_tokens) = measure::provider_numbers(&app.db, turn.turn_id).await?;
    let render = turn.reported["render"].as_str();
    let cache_break = measure::break_at_end(turn.cache_break, render, turn.sent["resume_offered"] == true, first_read, turn.prev_context);
    let mut sent = turn.sent.clone();
    if !sent.is_null() {
        sent["render"] = json!(render);
        sent["first_cache_read"] = json!(first_read);
    }
    let row = sqlx::query(
        "WITH calls AS (SELECT COUNT(*) AS n, SUM(input_tokens) AS i, SUM(output_tokens) AS o, SUM(cache_read) AS cr,
                               SUM(cache_write) AS cw, SUM(cost_usd) AS c FROM model_calls WHERE turn_id = $1),
              tools AS (SELECT COUNT(*) AS n, (COUNT(*) FILTER (WHERE is_error)) AS e FROM tool_calls WHERE turn_id = $1)
         UPDATE turns SET ended_at = strftime('%Y-%m-%dT%H:%M:%f+00:00','now'), duration_ms = $2, outcome = $3, error = $4,
                engine = $5, engine_version = $6, model_resolved = $7,
                model_calls = (SELECT n FROM calls), tool_calls = (SELECT n FROM tools), tool_errors = (SELECT e FROM tools),
                input_tokens = COALESCE($8, (SELECT i FROM calls), 0), output_tokens = COALESCE($9, (SELECT o FROM calls), 0),
                cache_read = COALESCE($10, (SELECT cr FROM calls), 0), cache_write = COALESCE($11, (SELECT cw FROM calls), 0),
                cost_usd = COALESCE($12, (SELECT c FROM calls), 0), usage = $13,
                cache_break = $14, context_tokens = $15, context = COALESCE($16, context)
         WHERE id = $1
         RETURNING id, harness, worker, engine, engine_version, model, model_resolved, effort, duration_ms, outcome,
                   model_calls, tool_calls, tool_errors, input_tokens, output_tokens, cache_read, cache_write, cost_usd,
                   cache_break, context_tokens, context->>'render' AS render,
                   (SELECT parent FROM sessions WHERE id = turns.session_id) AS parent,
                   -- The session's cost: subqueries see the row before this update, so this
                   -- turn's new cost is added to the other turns'.
                   COALESCE((SELECT SUM(t.cost_usd) FROM turns t WHERE t.session_id = turns.session_id AND t.id <> turns.id), 0)
                     + COALESCE(cost_usd, 0)
                     + COALESCE((SELECT SUM(m.cost_usd) FROM model_calls m WHERE m.session_id = turns.session_id AND m.turn_id IS NULL), 0)
                     AS session_cost",
    )
    .bind(turn.turn_id)
    .bind(turn.started.elapsed().as_millis() as i64)
    .bind(outcome)
    .bind(error.as_str())
    .bind(r["engine"].as_str())
    .bind(r["engine_version"].as_str())
    .bind(&turn.model_resolved)
    .bind(int("input"))
    .bind(int("output"))
    .bind(int("cache_read"))
    .bind(int("cache_write"))
    .bind(r.get("cost_usd").and_then(Value::as_f64))
    .bind(if turn.reported.is_null() { None } else { Some(&turn.reported) })
    .bind(&cache_break)
    .bind(context_tokens)
    .bind(if sent.is_null() { None } else { Some(&sent) })
    .fetch_one(&app.db)
    .await?;
    Ok(Recorded { turn: turn_json(&row), parent: row.get("parent"), session_cost: row.get("session_cost") })
}

/// The worker's report with its totals made per turn. An engine that continues its own session
/// (Claude Code with --resume) reports totals for the whole session so far; the previous turn's
/// report for the same engine session is subtracted. A turn that moved to another provider
/// (failover) has one report per provider (`provider_reports`): each is made per turn the same
/// way, and they are added up. The raw report is stored as it came.
pub(crate) async fn per_turn_report(app: &App, turn: &Turn) -> Result<Value> {
    let mut r = turn.reported.clone();
    let Some(reports) = r["provider_reports"].as_array().cloned() else {
        return per_turn(app, turn.turn_id, r).await;
    };
    let mut each = Vec::new();
    for report in reports {
        each.push(per_turn(app, turn.turn_id, report).await?);
    }
    let total = sum_reports(&each);
    for k in ["input", "output", "cache_read", "cache_write", "cost_usd"] {
        r[k] = total[k].clone();
    }
    Ok(r)
}

/// One provider's report made per turn (see `per_turn_report`).
async fn per_turn(app: &App, turn_id: Uuid, r: Value) -> Result<Value> {
    let mut r = since_previous(app, turn_id, r).await?;
    // An engine that reports no cost (Codex on a subscription) gets an API-equivalent estimate,
    // so costs compare across engines.
    if r["cost_usd"].is_null() {
        let n = |k: &str| r[k].as_i64().unwrap_or(0);
        if let Some(c) = crate::prices::estimate(r["model"].as_str().unwrap_or(""), n("input"), n("cache_read"), n("output")) {
            r["cost_usd"] = json!(c);
            r["cost_estimated"] = json!(true);
        }
    }
    Ok(r)
}

/// A report of whole-session totals (Claude Code resuming its own session) less the previous
/// turn's; a report of the turn's own usage (`totals: "turn"`, Codex) as it is.
async fn since_previous(app: &App, turn_id: Uuid, mut r: Value) -> Result<Value> {
    if r["render"] != "resume" || r["totals"] == "turn" {
        return Ok(r);
    }
    let previous: Option<Value> = sqlx::query_scalar(
        "SELECT usage FROM turns WHERE session_id = (SELECT session_id FROM turns WHERE id = $1)
           AND id <> $1 AND usage->'engine_session'->>'id' = $2 ORDER BY started_at DESC LIMIT 1",
    )
    .bind(turn_id)
    .bind(r["engine_session"]["id"].as_str().unwrap_or(""))
    .fetch_optional(&app.db)
    .await?
    .flatten();
    let Some(prev) = previous else { return Ok(r) };
    for k in ["input", "output", "cache_read", "cache_write"] {
        if let (Some(now), Some(before)) = (r[k].as_i64(), prev[k].as_i64()) {
            r[k] = json!((now - before).max(0));
        }
    }
    if let (Some(now), Some(before)) = (r["cost_usd"].as_f64(), prev["cost_usd"].as_f64()) {
        r["cost_usd"] = json!((now - before).max(0.0));
    }
    Ok(r)
}

/// Per-turn provider reports added up. A figure no report gives stays null (the kernel then sums
/// the turn's model calls for it); one only some give is the sum of those (Codex reports no cost
/// on a subscription).
fn sum_reports(reports: &[Value]) -> Value {
    let mut total = json!({});
    for k in ["input", "output", "cache_read", "cache_write"] {
        let given: Vec<i64> = reports.iter().filter_map(|r| r[k].as_i64()).collect();
        total[k] = if given.is_empty() { Value::Null } else { json!(given.iter().sum::<i64>()) };
    }
    let costs: Vec<f64> = reports.iter().filter_map(|r| r["cost_usd"].as_f64()).collect();
    total["cost_usd"] = if costs.is_empty() { Value::Null } else { json!(costs.iter().sum::<f64>()) };
    total
}

pub(crate) fn turn_json(r: &sqlx::sqlite::SqliteRow) -> Value {
    json!({
        "turn_id": r.get::<Uuid, _>("id"),
        "harness": r.get::<String, _>("harness"),
        "worker": r.get::<String, _>("worker"),
        "engine": r.get::<Option<String>, _>("engine"),
        "engine_version": r.get::<Option<String>, _>("engine_version"),
        "model": r.get::<String, _>("model"),
        "model_resolved": r.get::<Option<String>, _>("model_resolved"),
        "effort": r.get::<Option<String>, _>("effort"),
        "duration_ms": r.get::<Option<i64>, _>("duration_ms"),
        "outcome": r.get::<Option<String>, _>("outcome"),
        "model_calls": r.get::<Option<i32>, _>("model_calls"),
        "tool_calls": r.get::<Option<i32>, _>("tool_calls"),
        "tool_errors": r.get::<Option<i32>, _>("tool_errors"),
        "input_tokens": r.get::<Option<i64>, _>("input_tokens"),
        "output_tokens": r.get::<Option<i64>, _>("output_tokens"),
        "cache_read": r.get::<Option<i64>, _>("cache_read"),
        "cache_write": r.get::<Option<i64>, _>("cache_write"),
        "cost_usd": r.get::<Option<f64>, _>("cost_usd"),
        "cache_break": r.get::<Option<String>, _>("cache_break"),
        "context_tokens": r.get::<Option<i64>, _>("context_tokens"),
        "render": r.get::<Option<String>, _>("render"),
    })
}

/// Who started a turn: the owner (a prompt), or the kernel (a verifier's review).
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Origin {
    Owner,
    Kernel,
}

/// The owner's prompt.
pub(crate) async fn submit_prompt(app: &AppState, id: Uuid, text: String, steer: bool) -> Result<()> {
    if text.trim().is_empty() { return Ok(()); }
    let waiting: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pending_prompts WHERE session_id=$1 AND error IS NULL)")
        .bind(id).fetch_one(&app.db).await?;
    if !waiting && !app.is_busy(id).await {
        match begin_turn(app, id, text.clone(), Origin::Owner).await {
            Ok(()) => return Ok(()),
            Err(e) if e.to_string().contains("already working") => {},
            Err(e) => return Err(e),
        }
    }
    let queued: i64 = sqlx::query_scalar("INSERT INTO pending_prompts(session_id,text,steer) VALUES($1,$2,$3) RETURNING id")
        .bind(id).bind(crate::secrets::mask(&text)).bind(steer).fetch_one(&app.db).await?;
    app.emit(id, json!({"type":"status", "text":format!("Prompt #{queued} queued")})).await;
    emit_queue(app, id).await;
    Ok(())
}

/// The owner's queued prompts of session `id` in the order `prompt_loop` takes them (steers
/// first, then oldest first): `[{id, text, steer}]`. A prompt that failed to start is not queued.
pub(crate) async fn queued_prompts(db: &SqlitePool, id: Uuid) -> Result<Vec<Value>> {
    let rows = sqlx::query("SELECT id,text,steer FROM pending_prompts WHERE session_id=$1 AND error IS NULL ORDER BY steer DESC,id")
        .bind(id).fetch_all(db).await?;
    Ok(rows.iter().map(|r| json!({"id": r.get::<i64, _>("id"), "text": r.get::<String, _>("text"), "steer": r.get::<bool, _>("steer")})).collect())
}

/// Tell the session's clients what is queued now (`{"type":"queue","items":[…]}`); sent whenever
/// the queue changes, so a client always shows the whole list.
pub(crate) async fn emit_queue(app: &AppState, id: Uuid) {
    match queued_prompts(&app.db, id).await {
        Ok(items) => app.emit(id, json!({"type":"queue", "items": items})).await,
        Err(e) => tracing::warn!("listing queued prompts of session {id}: {e:#}"),
    }
}

/// Promote the queued prompt `queued` of session `id` to a steer: it goes first and the next tool
/// call is refused (dispatch.rs) so the turn stops at the boundary. False when there is no such
/// waiting prompt (it already started, failed, or belongs to another session).
pub(crate) async fn steer_queued(app: &AppState, id: Uuid, queued: i64) -> Result<bool> {
    let done = sqlx::query("UPDATE pending_prompts SET steer=1 WHERE id=$1 AND session_id=$2 AND error IS NULL")
        .bind(queued).bind(id).execute(&app.db).await?.rows_affected() == 1;
    emit_queue(app, id).await;
    Ok(done)
}

/// One dispatcher per kernel; each session's oldest prompt starts only after its previous turn.
/// The row survives restarts and is removed in the same transaction as its owner tape message.
pub(crate) async fn prompt_loop(app: AppState) {
    loop {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let rows = match sqlx::query("SELECT id,session_id,text FROM (SELECT id,session_id,text,row_number() OVER(PARTITION BY session_id ORDER BY steer DESC,id) AS rn FROM pending_prompts WHERE error IS NULL) WHERE rn=1 ORDER BY session_id")
            .fetch_all(&app.db).await {
                Ok(rows) => rows,
                Err(e) => { tracing::warn!("loading pending prompts: {e:#}"); continue; }
            };
        for row in rows {
            let session: Uuid = row.get("session_id");
            if app.is_busy(session).await { continue; }
            if !app.starting_prompts.lock().await.insert(session) { continue; }
            let app = app.clone();
            tokio::spawn(async move {
                let _starting = SessionFlag { app: app.clone(), id: session, finishing: false };
                let queued: i64 = row.get("id");
                let pending = sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM pending_prompts WHERE id=$1 AND error IS NULL)")
                    .bind(queued).fetch_one(&app.db).await.unwrap_or(false);
                if !pending { return; }
                if let Err(e) = begin_queued(&app, session, row.get("text"), Origin::Owner, Some(queued)).await {
                    if app.is_busy(session).await { return; }
                    let _ = sqlx::query("UPDATE pending_prompts SET error=$2 WHERE id=$1")
                        .bind(queued).bind(e.to_string()).execute(&app.db).await;
                    app.emit(session,json!({"type":"error","error":format!("Queued prompt #{queued} failed: {e}")})).await;
                    emit_queue(&app, session).await;
                }
            });
        }
    }
}

/// Who a child session is, besides its parent's: its model, agent, role and effort (each the
/// parent's, or none, when None).
#[derive(Default)]
pub(crate) struct Child<'a> {
    pub model: Option<&'a str>,
    pub agent: Option<&'a str>,
    /// A subagent's role (roles.rs), recorded on the session.
    pub role: Option<&'a str>,
    pub effort: Option<&'a str>,
}

/// Run a child session of `kind` (a verifier, a subagent) with one kernel prompt, on `who.model`
/// (the parent's when None; then the parent's effort too, unless `who.effort` names one), as
/// `who.agent` (the parent's when None; its instructions, tools and limits come with it), in
/// `who.role`, and wait for it to end (30 minutes at most). Returns the child's id; the caller
/// reads what it needs from its tape.
pub(crate) async fn run_child(app: &AppState, parent: Uuid, kind: &str, prompt: &str, dir: &std::path::Path, who: Child<'_>) -> Result<Uuid> {
    let child = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO sessions (id, title, model, effort, parent, kind, workspace, agent, role)
         SELECT $1, $2 || ': ' || title, COALESCE($6, model), COALESCE($9, CASE WHEN $6 IS NULL THEN effort END), id, $3, $5, COALESCE($7, agent), $8
         FROM sessions WHERE id = $4",
    )
    .bind(child)
    .bind(kind)
    .bind(kind)
    .bind(parent)
    .bind(dir.display().to_string())
    .bind(who.model)
    .bind(who.agent)
    .bind(who.role)
    .bind(who.effort)
    .execute(&app.db)
    .await?;
    run_and_wait(app, child, kind, prompt).await?;
    Ok(child)
}

pub(crate) async fn run_and_wait(app: &AppState, id: Uuid, kind: &str, prompt: &str) -> Result<()> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.waiters.lock().await.insert(id, tx);
    // Armed from the start: a caller that stops waiting (the parent's tool call dropped by an abort
    // or the parent's turn ending) stops this session's turn too, and so on down its own children.
    let mut guard = StopOnDrop { app: app.clone(), id, armed: true };
    if let Err(e) = begin_turn(app, id, prompt.to_string(), Origin::Kernel).await {
        app.waiters.lock().await.remove(&id);
        return Err(e);
    }
    if tokio::time::timeout(Duration::from_secs(1800), rx).await.is_err() {
        tracing::warn!("{kind} session {id} took over 30 minutes; stopping it");
        abort_turn(app, id).await;
    }
    guard.armed = false;
    app.waiters.lock().await.remove(&id);
    Ok(())
}

/// Stops a kernel-started session's turn when whoever waits for it goes away before it ends: a child
/// (a verifier, a subagent) must not keep running, and spending, after its parent was stopped.
struct StopOnDrop {
    app: AppState,
    id: Uuid,
    armed: bool,
}

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let (app, id) = (self.app.clone(), self.id);
        tokio::spawn(async move {
            app.waiters.lock().await.remove(&id);
            if app.turns.lock().await.contains_key(&id) {
                tracing::info!("stopping session {id}: whoever waited for it stopped");
                abort_turn(&app, id).await;
            }
        });
    }
}

/// An engine slot for a turn. Background work (a session with a kind) waits for one,
/// saying so in its session: subagents and verifiers from the child pool, job runs and kernel
/// sessions from the main one. The owner's turns take a main slot when free and otherwise run
/// without, so they never wait behind background work.
pub(crate) async fn engine_slot(app: &AppState, id: Uuid, kind: Option<&str>) -> Option<tokio::sync::OwnedSemaphorePermit> {
    let pool = match kind {
        Some(crate::delegate::SUBAGENT | crate::agent::VERIFIER) => app.child_slots.clone(),
        _ => app.engine_slots.clone(),
    };
    if let Ok(p) = pool.clone().try_acquire_owned() {
        return Some(p);
    }
    // No slot free: the owner's turn (no kind, or a chat room's channel) runs without one;
    // background work waits.
    if crate::agent::owner_driven(kind) {
        return None;
    }
    let limit = crate::config::get().engine_concurrency;
    app.emit(id, json!({ "type": "status", "text": format!("waiting for an engine ({limit} busy)") })).await;
    tracing::info!("session {id} waits for one of {limit} engine slots");
    pool.acquire_owned().await.ok()
}

pub(crate) async fn begin_turn(app: &AppState, id: Uuid, text: String, origin: Origin) -> Result<()> {
    begin_queued(app, id, text, origin, None).await
}

async fn begin_queued(app: &AppState, id: Uuid, text: String, origin: Origin, queued: Option<i64>) -> Result<()> {
    anyhow::ensure!(!app.finishing.lock().await.contains(&id), "this session is already working; wait or abort");
    let row = sqlx::query(
        "SELECT s.model, s.effort, s.title, s.workspace, s.kind, s.agent, s.role, p.agent AS parent_agent
         FROM sessions s LEFT JOIN sessions p ON p.id = s.parent WHERE s.id = $1",
    )
    .bind(id)
    .fetch_optional(&app.db)
    .await?;
    let Some(row) = row else { anyhow::bail!("session not found") };
    let model: String = row.get("model");
    let kind: Option<String> = row.get("kind");
    let title: String = row.get("title");
    // A broken agent.toml stops the turn: never run with tools the owner meant to take away.
    let mut who = crate::agents::load(&row.get::<String, _>("agent"))?;
    // A subagent's role narrows its tools further. The role is the delegating agent's (zenbot's when
    // it handed the task to another agent); a broken roles file stops the turn too.
    if let Some(role) = row.get::<Option<String>, _>("role") {
        let from = row.get::<Option<String>, _>("parent_agent").unwrap_or_else(|| who.name.clone());
        if let Some(tools) = crate::roles::load(&from)?.get(&role)?.tools.clone() {
            who = who.in_role(&role, &tools);
        }
    }
    // A session without a workspace runs in its agent's (another agent's own, never the owner's home).
    let workspace = row.get::<Option<String>, _>("workspace").map(PathBuf::from).or_else(|| who.workspace_dir()).unwrap_or_else(|| app.workspace.clone());
    // An agent from before vaults gets its own at its next turn.
    who.ensure_vault()?;

    let Some(widx) = worker_for(app, &model).await else {
        anyhow::bail!("no worker serves model `{model}`; pick another with /model");
    };
    // Always send an explicit level, so what ran is known (engines don't all report their default).
    let info = model_info(app, &model).await.unwrap_or(Value::Null);
    let effort: Option<String> = row.get::<Option<String>, _>("effort").or_else(|| info["default_effort"].as_str().map(String::from));
    if let Some(e) = &effort {
        if !efforts(&info).contains(&e.as_str()) {
            anyhow::bail!("model `{model}` doesn't take effort `{e}`; pick another with /effort");
        }
    }
    let slot = engine_slot(app, id, kind.as_deref()).await;
    let turn_id = Uuid::new_v4();
    let (cancel, mut stopped) = watch::channel(false);
    {
        let mut turns = app.turns.lock().await;
        if turns.contains_key(&id) {
            anyhow::bail!("this session is already working; wait or abort");
        }
        turns.insert(
            id,
            Turn {
                _slot: slot,
                worker: widx,
                cancel,
                last_activity: Instant::now(),
                tools_running: 0,
                abort_sent: None,
                model: model.clone(),
                context: HashSet::new(),
                turn_id,
                started: Instant::now(),
                model_resolved: None,
                reported: Value::Null,
                workspace: workspace.clone(),
                sent: Value::Null,
                cache_break: None,
                prev_context: None,
                failures: HashMap::new(),
                ending: None,
                kind: kind.clone(),
                agent: who.clone(),
            },
        );
    }
    // How far the start got, for cleaning up when it fails.
    let (mut row_written, mut busy_sent) = (false, false);
    let res: Result<()> = async {
        let prev = measure::previous(&app.db, id).await?;
        // The tape is read once; everything below is derived from it (read again after a summary).
        let mut blocks = tape::load_all(&app.db, id).await?;
        // A prepared summary is applied after a pause (the cache has expired anyway) or past the
        // hard limit; past the hard limit with none prepared, one is made now. The limit is judged
        // on what the tape holds too: the previous turn's measure misses a turn that ended in an
        // error or ran on an engine that compacts on its own (one overnight run grew to ~9M tokens
        // while measuring 203k, and the next turn was refused as too long).
        if let Some(p) = &prev {
            let settings = compact::Settings::from_env(info["context"].as_i64());
            let paused = p.idle_secs.is_some_and(|s| s >= settings.idle_secs);
            let over = settings.over_hard(p.size().max(compact::tape_tokens(&blocks)));
            let ready = match compact::pending(&app.db, id).await? {
                Some(c) => Some(c),
                None if over => {
                    app.emit(id, json!({ "type": "status", "text": "summarizing older turns to make room" })).await;
                    // The summary can take minutes: the watchdog must not take that for a stalled
                    // turn, and an abort stops the wait.
                    hold(app, id, turn_id, true).await;
                    let made = tokio::select! {
                        made = async {
                            // A summary already being prepared in the background is waited for, not
                            // made a second time (both would be paid; one would be thrown away).
                            while app.compacting.lock().await.contains(&id) {
                                tokio::time::sleep(Duration::from_millis(500)).await;
                            }
                            match compact::pending(&app.db, id).await {
                                Ok(Some(c)) => Ok(Some(c)),
                                _ => compact::prepare(app, id, settings.keep_tokens(), &model).await,
                            }
                        } => Some(made),
                        _ = stopped.wait_for(|s| *s) => None,
                    };
                    hold(app, id, turn_id, false).await;
                    made.unwrap_or_else(|| Err(anyhow::anyhow!(INTERRUPTED)))?
                }
                None => None,
            };
            if let Some(c) = ready.filter(|_| paused || over) {
                compact::apply(&app.db, id, c).await?;
                tracing::info!("applied summary {c} to session {id}");
                blocks = tape::load_all(&app.db, id).await?;
            }
        }
        // The engine's own session can be resumed only if nothing was written since it last
        // matched the tape (no other turn, summary or new instructions in between).
        // Bookkeeping blocks (questions, verifications, …) don't touch what the engine saw.
        let engine = model.split_once('/').map(|(e, _)| e).unwrap_or("");
        let last = blocks.iter().rev().find(|b| matches!(b.kind.as_str(), "message" | "compaction" | "envelope" | "base" | "engine_session")).cloned();
        // zenbot's instructions come from the kernel's workspace; another agent's from its own.
        let instructions_from = if who.name == crate::agents::DEFAULT { &app.workspace } else { &workspace };
        let base = compile::base_prompt(&app.db, id, &blocks, instructions_from, &app.repo, &who).await?;
        let tools = agent::specs_for(kind.as_deref(), &who);
        let tools = crate::delegate::with_roles(tools, &who.name, compile::current_tools(&app.db, &blocks).await?.as_ref());
        let system = agent::system_for(&base, kind.as_deref());
        let (envelope, new_envelope) = compile::envelope(&app.db, id, &blocks, &system, &tools).await?;
        let resume = match (&last, new_envelope) {
            (Some(b), None) if b.kind == "engine_session" && b.payload["engine"] == engine => {
                Some(worker::Resume { id: b.payload["id"].as_str().unwrap_or_default().to_string() })
            }
            _ => None,
        };
        let (history, summary) = compile::history(&blocks);
        let today = chrono::Local::now().format("%Y-%m-%d (%A)").to_string();
        let mcp = crate::mcp::session_selection(&app.db, id).await?;
        let turn_context = compile::turn_context(&blocks, &today, &mcp);
        let sent = measure::record(&envelope, &history, &summary, &text, &turn_context, resume.is_some(), new_envelope);
        let cache_break = measure::break_at_start(prev.as_ref(), &model, &envelope.hash, &sent);
        // An abort or the watchdog may have ended the turn while it was being prepared: then
        // finish_turn has told the clients, and there's nothing left to do.
        if !still_ours(app, id, turn_id).await? {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO turns (id, session_id, harness, worker, model, effort, envelope, context, cache_break)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(turn_id)
        .bind(id)
        .bind(&app.harness)
        .bind(&app.workers[widx].name)
        .bind(&model)
        .bind(&effort)
        .bind(&envelope.hash)
        .bind(&sent)
        .bind(cache_break)
        .execute(&app.db)
        .await?;
        row_written = true;
        let extra = context_in(&blocks);
        if let Some(t) = app.turns.lock().await.get_mut(&id) {
            t.context = extra.iter().cloned().collect();
            t.sent = sent;
            t.cache_break = cache_break;
            t.prev_context = prev.as_ref().and_then(|p| p.context_tokens);
        }
        let mut user = json!({ "role": "user", "content": text, "timestamp": chrono::Utc::now().timestamp_millis() });
        if let Some(c) = &turn_context {
            user["context"] = json!(c);
        }
        if origin == Origin::Kernel {
            user["kernel"] = json!(true);
        }
        if origin == Origin::Owner { tape::append_owner_queued(&app.db, id, &user, queued).await?; }
        else { tape::append(&app.db, id, "message", &user).await?; }
        if title.is_empty() && origin == Origin::Owner {
            let t: String = text.chars().take(60).collect();
            sqlx::query("UPDATE sessions SET title = $2 WHERE id = $1").bind(id).bind(t.trim()).execute(&app.db).await?;
        }
        app.emit(id, json!({ "type": "message", "message": user })).await;
        if queued.is_some() { emit_queue(app, id).await; }
        if !still_ours(app, id, turn_id).await? {
            return Ok(());
        }
        // `busy` goes out before the worker starts, so it can't arrive after the turn's `end`.
        app.emit(id, json!({ "type": "busy", "busy": true, "turn_id": turn_id, "harness": app.harness, "model": model, "effort": effort })).await;
        busy_sent = true;
        app.workers[widx]
            .mind()
            .call(&worker::Request::TurnStart(worker::TurnStart {
                session_id: id.to_string(),
                turn_id: Some(turn_id.to_string()),
                model: model.clone(),
                effort: effort.clone(),
                system_prompt: envelope.system.clone(),
                history,
                prompt: text.clone(),
                prompt_context: turn_context.clone(),
                tools: envelope.tools.as_array().cloned().unwrap_or_default(),
                resume,
                kind: kind.clone(),
            }))
            .await?;
        // An abort that came while `turn.start` was on its way may have reached the worker before
        // the turn did: send it again now that the worker has the turn.
        let aborted = app.turns.lock().await.get(&id).is_some_and(|t| t.turn_id == turn_id && *t.cancel.borrow());
        if aborted {
            let _ = app.workers[widx].mind().call(&abort_request(id, turn_id)).await;
        }
        Ok(())
    }
    .await;
    match res {
        Ok(()) => Ok(()),
        Err(e) => {
            // The turn never started; close its row (if it was written) as an error, and end it
            // for clients that were told it started.
            let turn = {
                let mut turns = app.turns.lock().await;
                if turns.get(&id).is_some_and(|t| t.turn_id == turn_id) {
                    turns.remove(&id)
                } else {
                    None
                }
            };
            if let Some(turn) = turn {
                let error = json!(e.to_string());
                let summary = if row_written { record_turn(app, &turn, &error).await.map(|r| r.turn).unwrap_or(Value::Null) } else { Value::Null };
                if busy_sent {
                    app.emit(id, json!({ "type": "end", "error": error, "turn": summary, "next": false })).await;
                }
            }
            Err(e)
        }
    }
}

/// The error a turn stopped before it reached the worker ends with (an abort while summarizing).
const INTERRUPTED: &str = "interrupted";

/// Whether the session's turn is still the one `turn_id` names and hasn't been stopped. Errors
/// (as interrupted) when it is but was stopped; false when it is gone (ended by the kernel).
async fn still_ours(app: &App, id: Uuid, turn_id: Uuid) -> Result<bool> {
    match app.turns.lock().await.get(&id) {
        Some(t) if t.turn_id == turn_id => {
            anyhow::ensure!(!*t.cancel.borrow(), INTERRUPTED);
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Count kernel work for a turn before it reaches the worker (a summary made inline) as a running
/// tool, so the watchdog doesn't take the quiet for a stall; it counts as activity when it ends.
async fn hold(app: &App, id: Uuid, turn_id: Uuid, on: bool) {
    if let Some(t) = app.turns.lock().await.get_mut(&id).filter(|t| t.turn_id == turn_id) {
        if on {
            t.tools_running += 1;
        } else {
            t.tools_running = t.tools_running.saturating_sub(1);
            t.last_activity = Instant::now();
        }
    }
}

/// The worker's `turn.abort` for a session's turn.
fn abort_request(id: Uuid, turn_id: Uuid) -> worker::Request {
    worker::Request::TurnAbort(worker::TurnAbort { session_id: id.to_string(), turn_id: Some(turn_id.to_string()) })
}

/// Stop a session's turn: its tools at once, then the model (the worker's `turn.abort`). The
/// watchdog ends the turn if it lingers.
pub(crate) async fn abort_turn(app: &App, id: Uuid) {
    let worker = app.turns.lock().await.get_mut(&id).map(|t| {
        let _ = t.cancel.send(true);
        t.abort_sent.get_or_insert_with(Instant::now);
        (t.worker, t.turn_id)
    });
    if let Some((w, turn_id)) = worker.and_then(|(i, t)| Some((app.workers.get(i)?, t))) {
        let _ = w.mind().call(&abort_request(id, turn_id)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failover_reports_are_added_up() {
        let claude = json!({ "provider": "claude", "input": 1000, "output": 50, "cache_read": 9000, "cache_write": 10, "cost_usd": 0.25 });
        let codex = json!({ "provider": "codex", "input": 400, "output": 20, "cache_read": 100, "cost_usd": null });
        let t = sum_reports(&[claude, codex]);
        assert_eq!((t["input"].as_i64(), t["output"].as_i64(), t["cache_read"].as_i64(), t["cache_write"].as_i64()), (Some(1400), Some(70), Some(9100), Some(10)));
        assert_eq!(t["cost_usd"].as_f64(), Some(0.25));
        let none = sum_reports(&[json!({ "provider": "codex" })]);
        assert!(none["input"].is_null() && none["cost_usd"].is_null(), "nothing reported: the model calls are summed instead");
    }
}

/// Keep start/finish reservations even when their owning task panics or is cancelled.
struct SessionFlag { app: AppState, id: Uuid, finishing: bool }
impl Drop for SessionFlag {
    fn drop(&mut self) {
        let (app, id, finishing) = (self.app.clone(), self.id, self.finishing);
        tokio::spawn(async move {
            if finishing { app.finishing.lock().await.remove(&id); }
            else { app.starting_prompts.lock().await.remove(&id); }
        });
    }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    async fn queue(db: &SqlitePool, id: Uuid, text: &str, steer: bool) -> i64 {
        sqlx::query_scalar("INSERT INTO pending_prompts(session_id,text,steer) VALUES($1,$2,$3) RETURNING id").bind(id).bind(text).bind(steer).fetch_one(db).await.unwrap()
    }

    #[tokio::test]
    async fn queue_lists_waiting_prompts_in_the_order_they_start() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let (id, other) = (Uuid::new_v4(), Uuid::new_v4());
        for s in [id, other] { sqlx::query("INSERT INTO sessions (id, title, model) VALUES (?, 'test', 'faux/smoke')").bind(s).execute(&db).await.unwrap(); }
        let (a, b, c) = (queue(&db, id, "first", false).await, queue(&db, id, "second", false).await, queue(&db, id, "failed", false).await);
        queue(&db, other, "elsewhere", false).await;
        sqlx::query("UPDATE pending_prompts SET error='boom' WHERE id=$1").bind(c).execute(&db).await.unwrap();
        let ids = |v: &[Value]| v.iter().map(|i| i["id"].as_i64().unwrap()).collect::<Vec<_>>();
        let list = queued_prompts(&db, id).await.unwrap();
        assert_eq!(ids(&list), vec![a, b], "this session's, failed ones left out");
        assert_eq!(list[0], json!({"id": a, "text": "first", "steer": false}));
        let mut rx = app.subscribe(id).await;
        assert!(steer_queued(&app, id, b).await.unwrap());
        let ev: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
        assert_eq!(ev["type"], "queue");
        assert_eq!(ids(ev["items"].as_array().unwrap()), vec![b, a], "a steer goes first");
        assert_eq!(ev["items"][0]["steer"], true);
        assert_eq!(ev["items"][1]["steer"], false);
        assert!(steer_queued(&app, id, b).await.unwrap(), "promoting a steer again is harmless");
    }

    #[tokio::test]
    async fn steer_only_promotes_a_waiting_prompt_of_the_session() {
        let (_dir, db) = crate::test_util::database().await;
        let app = crate::test_util::app(db.clone());
        let (id, other) = (Uuid::new_v4(), Uuid::new_v4());
        for s in [id, other] { sqlx::query("INSERT INTO sessions (id, title, model) VALUES (?, 'test', 'faux/smoke')").bind(s).execute(&db).await.unwrap(); }
        let theirs = queue(&db, other, "theirs", false).await;
        let failed = queue(&db, id, "failed", false).await;
        sqlx::query("UPDATE pending_prompts SET error='boom' WHERE id=$1").bind(failed).execute(&db).await.unwrap();
        assert!(!steer_queued(&app, id, theirs).await.unwrap(), "another session's prompt");
        assert!(!steer_queued(&app, id, failed).await.unwrap(), "a failed prompt");
        assert!(!steer_queued(&app, id, 9999).await.unwrap(), "no such prompt");
        assert!(queued_prompts(&db, other).await.unwrap().iter().all(|i| i["steer"] == false));
    }

    #[tokio::test]
    async fn queued_prompt_leaves_the_queue_when_it_reaches_the_tape() {
        let (_dir, db) = crate::test_util::database().await;
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO sessions (id, title, model) VALUES (?, 'test', 'faux/smoke')").bind(id).execute(&db).await.unwrap();
        let q = queue(&db, id, "hello", true).await;
        tape::append_owner_queued(&db, id, &json!({"role":"user","content":"hello"}), Some(q)).await.unwrap();
        assert!(queued_prompts(&db, id).await.unwrap().is_empty());
    }
}

#[cfg(test)]
mod reservation_tests {
    use super::*;
    #[tokio::test]
    async fn summary_panic_releases_its_reservation() {
        let db = sqlx::sqlite::SqlitePoolOptions::new().connect_lazy("sqlite::memory:").unwrap();
        let app = crate::test_util::app(db);
        let id = Uuid::new_v4();
        app.compacting.lock().await.insert(id);
        let child = app.clone();
        assert!(tokio::spawn(async move {
            let _guard = Compacting {app: child, id};
            panic!("simulated summary panic");
        }).await.is_err());
        tokio::time::timeout(Duration::from_secs(1),async {
            while app.compacting.lock().await.contains(&id) {tokio::task::yield_now().await;}
        }).await.unwrap();
    }
}
