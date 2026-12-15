-- The `notify` tool (notify.rs): a short notice the agent chose to send the owner's phone. The
-- Matrix bridge reads new rows through GET /api/notifications and posts each to the main room as a
-- notice. A notice is never put on any session's tape beyond the tool call that made it.
CREATE TABLE notifications (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id BLOB CHECK (session_id IS NULL OR length(session_id) = 16) REFERENCES sessions(id),
    text       TEXT NOT NULL,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f+00:00','now'))
);
