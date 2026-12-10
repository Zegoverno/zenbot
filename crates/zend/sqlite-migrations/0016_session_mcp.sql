-- The MCP servers and tools the owner turned off for one session (mcp/selection.rs): JSON
-- `{"servers": ["name"], "tools": {"server": ["tool"]}}`. NULL: everything that is on in Settings
-- stays on. A session can only narrow what is globally on, never widen it.
ALTER TABLE sessions ADD COLUMN mcp_off TEXT;
