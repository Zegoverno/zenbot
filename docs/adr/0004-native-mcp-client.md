# 0004 — zenbot as a native, complete MCP client

Status: accepted (2026-12-09), amended 2026-12-10. Owner: official rmcp + ext-apps app-bridge; every current MCP feature and official extension; features the specification deprecates are not required; plugins only wrap zenbot extras.

Amendment (2026-12-10): the first version asked for "every MCP feature, deprecated ones included". The 2026-07-28 revision deprecates Roots, Sampling, Logging, Dynamic Client Registration, the HTTP+SSE transport and `includeContext` ("new implementations SHOULD NOT adopt them"), so they are no longer a goal, and step 6 below is dropped. The audit and the feature-by-feature status are in [docs/mcp-features.md](../mcp-features.md), which is the matrix to keep current; the table below says what we meant to build, and the matrix says where it stands.

## Why

zenbot should use MCP the way Claude, ChatGPT, VS Code and Goose do: you add a server by URL, sign
in in the browser, choose its tools, and its prompts, skills and apps work with nothing zenbot-specific.
Today only plugins get the full experience (inline apps, skills, sampling). Remote servers get tools
and nothing else, and the client in `crates/zend/src/mcp.rs` is our own code, which speaks protocol
2025-06-18. Zenfitness proved the gap: to work in zenbot it had to be installed on the VM, which is
not how anyone else will use it.

## Decision

1. **Replace our own client with the official Rust SDK, `rmcp`** (3.13, maintained under
   `modelcontextprotocol/rust-sdk`, 36M downloads). It speaks the stable 2026-07-28 spec
   (`server/discover`, per-request capabilities, MRTR, `subscriptions/listen`, caching, Tasks) and
   falls back to 2025-11-25 and older servers by itself. We keep our own layer only for what is
   zenbot's: secrets, the sandbox, recording every call, and the find_tools/load_tool/call_tool
   surface the agents see.
2. **Render MCP Apps with the official host bridge**, `@modelcontextprotocol/ext-apps/app-bridge`
   (2.0.4), instead of our own `ui/*` handling in `PluginFrame.svelte`. Any server's
   `_meta.ui.resourceUri` renders inline, plugin or not.
3. **One kind of server.** A server is a stdio command or a URL, configured like Claude Desktop's
   `mcpServers`. Plugins stay only as a packaging of zenbot extras (views, commands, jobs) around a
   server; nothing MCP-shaped is plugin-only any more.

## What changes, feature by feature

| MCP feature | Today | Target |
| --- | --- | --- |
| Protocol | 2025-06-18, own client | 2026-07-28 via rmcp, older servers negotiated |
| Transports | stdio, streamable HTTP | same via rmcp, plus legacy HTTP+SSE |
| Auth | owner-provisioned refresh tokens | browser OAuth 2.1 + PKCE from the web app: PRM discovery, CIMD (DCR only as the deprecated fallback), `iss` check, tokens keyed by issuer, refresh, scope step-up; and without a person: the Client Credentials and Enterprise-Managed Authorization extensions (`mcp/ext_auth.rs`) |
| Tools | find/load/call; include/exclude in config | same, plus per-tool on/off in the web app, annotations shown, `listChanged` |
| Resources | not exposed | list/read/templates, `@`-attach in chat, subscriptions |
| Prompts | not exposed | listed as slash commands per server |
| Completion | no | argument completion for prompts and templates |
| Elicitation | form, legacy | form + URL mode, via MRTR (and the legacy path for old servers) |
| Progress, cancellation | partial | progress shown on the tool call; Stop cancels the request |
| Tasks | no | long tool calls become tasks: polled, shown, resumable |
| Skills over MCP | no | a server's skills appear in the skill list and load like local ones |
| MCP Apps | plugins only | any server, inline, through app-bridge; same sandbox and CSP rules |
| Sampling | plugins only | not required (deprecated in 2026-07-28); the plugin path stays as it is |
| Roots | no | not required (deprecated in 2026-07-28) |
| Logging | no | not required (deprecated in 2026-07-28; servers log to stderr or OpenTelemetry) |
| Legacy HTTP+SSE | no | not required (deprecated since 2025-03-26) |
| Server Cards (beta extension) | no | a domain's AI Catalog or a server's card read to fill in "add a connector"; advisory only (`mcp/discovery.rs`) |
| Events (beta extension) | no | poll delivery through `zen_events_*` with remembered cursors; push and webhook not planned (`mcp/events.rs`) |

## Web app

Settings → Connectors: add by URL (or a stdio command on this VM), "Sign in" opens the server's login,
then a list of its tools with switches, its prompts, skills and resources, and Remove. The same list
works from `zen mcp …` in the terminal and from Matrix in text.

## Security

Everything still goes through the kernel and is recorded. App frames keep today's rules (no
same-origin, the server's CSP only, tool calls limited to that server and checked against the
tool switches). OAuth tokens live in the secrets store, never in config or the browser. A new
server starts with write tools needing approval until the owner switches them on.

## Plan (each a PR, merged when CI is green)

1. rmcp behind the current interface: same tools for agents, all existing servers and plugins still
   work; the protocol moves to 2026-07-28.
2. Browser OAuth and the Connectors screen.
3. App rendering through app-bridge for any server; plugins move onto the same path.
4. Resources, prompts, completion, skills over MCP.
5. Tasks, progress, cancellation, URL elicitation, subscriptions.
6. ~~Deprecated features for older servers: sampling for every server, roots, logging, legacy HTTP+SSE.~~ Dropped (2026-12-10): deprecated, not required. Replaced by: the official extensions the audit found missing (client credentials, enterprise-managed authorization, Server Cards, Events), done in `mcp/ext_auth.rs`, `mcp/discovery.rs` and `mcp/events.rs`.
7. Zenfitness: run its HTTP server (locally first, then staging) and connect it as a normal remote
   server; uninstall the plugin; the board must render inline as it does now.

Proof for each step: the MCP conformance suite where it applies, the "everything" reference server,
and a real call from a web chat with a screenshot.
