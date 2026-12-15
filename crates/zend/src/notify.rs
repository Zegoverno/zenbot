//! `notify`: the agent sends the owner a short notice on his phone.
//!
//! The model chooses to call it, when the owner is likely away from the session and something
//! needs him (a long task finished, a decision is waiting, a preview is ready); nothing calls it
//! for him at a turn's end. The notice is a row of `notifications` (migration 0017), not a message
//! of any session: it is on no tape beyond the tool call itself, so no session's context grows.
//! The Matrix bridge polls `GET /api/notifications?after=<id>` (`list`) and posts each new one to
//! the main room as a notice, with the session it came from; the kernel sends nothing itself. A
//! bridge that is not configured or not running leaves the rows waiting, and the tool's answer
//! says so when no bridge has fetched for a while (`LAST_FETCH`, kept in memory: after a kernel
//! restart it is unknown until the bridge's next poll, a minute at most).
//!
//! Only owner-driven sessions get the tool (agent.rs): a scheduled job already reports to the
//! owner, a subagent's parent decides what he hears, and verifiers and reviews have no business
//! with his phone. The text is masked like any outward text and capped.

use std::sync::atomic::{AtomicI64, Ordering};

use anyhow::{ensure, Result};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::AppState;

/// The longest notice, in characters.
const MAX_CHARS: usize = 1000;
/// The most notices one request returns.
const MAX_LIMIT: i64 = 200;
/// A bridge that last fetched longer ago than this (seconds) is taken as not delivering.
const STALE_SECS: i64 = 300;
/// When the bridge last fetched (unix seconds); 0 when not since the kernel started.
static LAST_FETCH: AtomicI64 = AtomicI64::new(0);

pub fn spec() -> Value {
    json!({
        "name": "notify",
        "description": "Send the owner a short notice on his phone (the main Matrix room) when he is likely away from this session and something needs him: a long task finished, a decision is waiting, a preview is ready. Use sparingly; not for routine progress. Not needed in a Matrix session: its answers already reach him.",
        "parameters": {
            "type": "object",
            "properties": { "text": { "type": "string", "description": "The notice: one or two lines of Markdown, at most 1000 characters" } },
            "required": ["text"]
        }
    })
}

/// Run the `notify` tool.
pub async fn run_tool(app: &AppState, session: Uuid, args: &Value) -> (String, bool) {
    match send(&app.db, session, args).await {
        Ok(text) => (text, false),
        Err(e) => (e.to_string(), true),
    }
}

async fn send(db: &SqlitePool, session: Uuid, args: &Value) -> Result<String> {
    let text = crate::secrets::mask(args["text"].as_str().map(str::trim).unwrap_or(""));
    ensure!(!text.is_empty(), "notify needs `text`");
    ensure!(text.chars().count() <= MAX_CHARS, "keep a notice under {MAX_CHARS} characters; say it shorter");
    sqlx::query("INSERT INTO notifications (session_id, text) VALUES ($1, $2)").bind(session).bind(&text).execute(db).await?;
    Ok(if delivering() {
        "Queued: it goes to the owner's phone in a few seconds.".to_string()
    } else {
        "Saved, but no Matrix bridge has fetched notices lately: it may not be delivered until the bridge runs.".to_string()
    })
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// Whether a bridge fetched notices recently.
fn delivering() -> bool {
    now() - LAST_FETCH.load(Ordering::Relaxed) <= STALE_SECS
}

/// Notices after `after`, oldest first, each with its session's id and title, and `latest`, the
/// newest id there is (so a bridge with no cursor can start there and skip the old ones). This
/// counts as the bridge's fetch.
pub async fn list(db: &SqlitePool, after: i64, limit: i64) -> Result<Value> {
    LAST_FETCH.store(now(), Ordering::Relaxed);
    let rows = sqlx::query(
        "SELECT n.id, n.session_id, s.title, n.text, n.created_at FROM notifications n LEFT JOIN sessions s ON s.id = n.session_id
         WHERE n.id > $1 ORDER BY n.id LIMIT $2",
    )
    .bind(after)
    .bind(limit.clamp(1, MAX_LIMIT))
    .fetch_all(db)
    .await?;
    let latest: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(id), 0) FROM notifications").fetch_one(db).await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<i64, _>("id"), "session": r.get::<Option<Uuid>, _>("session_id"),
                "title": r.get::<Option<String>, _>("title"), "text": r.get::<String, _>("text"),
                "created_at": r.get::<String, _>("created_at"),
            })
        })
        .collect();
    Ok(json!({ "items": items, "latest": latest }))
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn session(db: &SqlitePool, title: &str) -> Uuid {
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO sessions (id, title, model) VALUES (?, ?, 'faux/smoke')").bind(id).bind(title).execute(db).await.unwrap();
        id
    }

    #[tokio::test]
    async fn a_notice_is_saved_and_read_back_in_order_with_its_session() {
        let (_dir, db) = crate::test_util::database().await;
        let (a, b) = (session(&db, "Build").await, session(&db, "").await);
        let first = send(&db, a, &json!({ "text": "  Build done, preview at :8095.  " })).await.unwrap();
        assert!(first.starts_with("Saved") || first.starts_with("Queued"), "{first}");
        send(&db, b, &json!({ "text": "second" })).await.unwrap();
        let all = list(&db, 0, 50).await.unwrap();
        let items = all["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!((items[0]["text"].as_str(), items[0]["title"].as_str()), (Some("Build done, preview at :8095."), Some("Build")));
        assert_eq!(items[0]["session"].as_str(), Some(a.to_string().as_str()));
        assert!(items[0]["id"].as_i64() < items[1]["id"].as_i64() && items[0]["created_at"].is_string());
        assert_eq!(all["latest"], items[1]["id"]);
        let after = list(&db, items[0]["id"].as_i64().unwrap(), 50).await.unwrap();
        assert_eq!(after["items"].as_array().unwrap().len(), 1);
        assert_eq!(list(&db, 0, 1).await.unwrap()["items"].as_array().unwrap().len(), 1, "limit");
        assert_eq!(list(&db, 99, 50).await.unwrap()["latest"], items[1]["id"], "latest is there even when nothing is new");
    }

    #[tokio::test]
    async fn empty_and_long_notices_are_refused_and_nothing_goes_on_the_tape() {
        let (_dir, db) = crate::test_util::database().await;
        let s = session(&db, "t").await;
        assert!(send(&db, s, &json!({})).await.is_err());
        assert!(send(&db, s, &json!({ "text": "  \n " })).await.is_err());
        assert!(send(&db, s, &json!({ "text": "x".repeat(MAX_CHARS + 1) })).await.is_err());
        send(&db, s, &json!({ "text": "x".repeat(MAX_CHARS) })).await.unwrap();
        assert_eq!(list(&db, 0, 50).await.unwrap()["items"].as_array().unwrap().len(), 1);
        let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tape_events WHERE session_id = $1").bind(s).fetch_one(&db).await.unwrap();
        assert_eq!(events, 0, "a notice is not a session message");
    }

    #[tokio::test]
    async fn the_answer_says_when_no_bridge_is_fetching() {
        let (_dir, db) = crate::test_util::database().await;
        let s = session(&db, "t").await;
        LAST_FETCH.store(0, Ordering::Relaxed);
        assert!(send(&db, s, &json!({ "text": "hi" })).await.unwrap().contains("may not be delivered"));
        list(&db, 0, 1).await.unwrap();
        assert!(send(&db, s, &json!({ "text": "hi" })).await.unwrap().starts_with("Queued"));
    }
}
