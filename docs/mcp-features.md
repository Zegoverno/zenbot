# MCP feature matrix

What zenbot, as an MCP **client**, does of the official, current, non-deprecated Model Context
Protocol, checked against the sources below on 2026-12-10 and against the code of this branch
(`feat/mcp-apps-connectors`). The decision behind it is [ADR 0004](adr/0004-native-mcp-client.md);
how each part works is the header comment of its module (`crates/zend/src/mcp.rs`, `mcp/*.rs`).
The code wins over this table.

Sources: the specification revision **2026-07-28** (latest) with its changelog and its registry of
deprecated features; the extensions overview (stage table: three Stable, three Beta; five
Experimental repositories); each extension's own specification (`ext-auth`, `ext-apps`, `ext-tasks`,
`ext-skills`, `experimental-ext-server-card`, `ext-events`).

Status words: **done** (built, with a test or a run), **SDK** (done by `rmcp`, the official Rust
SDK, which we use; no test of ours beyond using it), **partial** (what is missing is said),
**not done** (and who or what comes next), **not required** (deprecated or experimental: no new
work).

## Core protocol, 2026-07-28

| Feature | zenbot | Notes |
| --- | --- | --- |
| Stateless protocol: `server/discover`, per-request protocol version, client capabilities and `clientInfo` in `_meta`, `resultType` | SDK | Older servers: `initialize` with 2025-11-25, then 2025-06-18, 2025-03-26, 2024-11-05. The revision is shown per server (`GET /mcp`). Tests: `a_2026_server_is_spoken_to_in_2026` and the 2025 ones. |
| Transports: stdio, Streamable HTTP (no sessions, no SSE resumption) | SDK | 8 MB message cap, own HTTP client layer for tokens and headers (`ZenHttp`). |
| Standard request headers `Mcp-Method`, `Mcp-Name`, and `Mcp-Param-*` for `x-mcp-header` tool parameters | SDK | rmcp sets them for tools, resources and prompts. For `events/*` it sets only `Mcp-Method`: ours adds the rest (Events, below). |
| Cacheable results (`ttlMs`, `cacheScope`) on discover and the list and read results | SDK | rmcp's client cache, on by default, dropped on a `list_changed` notification. |
| Multi Round-Trip Requests (`input_required`, `inputResponses`, `requestState`) | done | Forms and URLs reach the owner; see Elicitation. |
| `subscriptions/listen` (`toolsListChanged`, `promptsListChanged`, `resourcesListChanged`, `resourceSubscriptions`) | done | `resources/subscribe` for older servers. |
| Tools: list, call, annotations, `listChanged`, structured content and images | done | Per-tool switches in Settings → Connectors; a new connector's write tools start off. |
| Tools: `inputSchema` / `outputSchema` as any JSON Schema 2020-12 | partial | Schemas pass through untouched; zenbot checks only `required` before a call. |
| Resources: list, templates, read, subscriptions | done | `zen_resources_*` operations for the agent; the owner attaches one in the chat from the composer's connector picker (`McpPicker.svelte`, `POST /api/mcp/servers/{name}/resources/read`, templates expanded by RFC 6570). |
| Prompts: list, get | done | `zen_prompts_*` for the agent; the owner inserts one from the composer's connector picker, its arguments asked first. |
| Completion (`completion/complete`) | done | Suggestions while filling a prompt's or template's arguments in the picker (`POST /api/mcp/servers/{name}/complete`, `mcp/catalog.rs`). |
| Pagination | done | Followed for at most 100 pages. |
| Progress, cancellation | done | Progress restarts the call's timeout; Stop sends `notifications/cancelled`. |
| Elicitation: form and URL mode | done | URL mode: shown with the full checked address, never opened or fetched. In 2026-07-28 the `elicitation/complete` notification is removed: the retry is how the outcome is learned (zenbot still understands the older notification). |
| Error codes (`-32020…` allocation, resource not found `-32602`) | SDK | |
| Trace context in `_meta` (`traceparent`, `tracestate`, `baggage`) | not done | An optional convention; zenbot has no trace to propagate yet. |

## Authorization (core)

| Feature | zenbot | Notes |
| --- | --- | --- |
| Protected Resource Metadata (RFC 9728), authorization server metadata (RFC 8414 / OpenID), PKCE S256, resource indicator (RFC 8707) | done | `mcp/login.rs`, from `zen mcp login` / the web app. |
| `iss` in the authorization response checked against the recorded issuer (RFC 9207) | done | |
| `application_type` on registration | done | `native`, retried without it for servers that refuse it. |
| Client ID Metadata Documents (the current registration mechanism) | done | Used when the authorization server supports them and zenbot has a public https address for its document (`oauth.client_metadata_url`, or `ZEN_MCP_CLIENT_METADATA_URL` for all); the kernel serves it, unauthenticated, at `/mcp/client-metadata.json`. Order: a client in `mcp.json`, one an earlier login registered, the document, dynamic registration. |
| Dynamic Client Registration (deprecated, kept as the fallback) | done | Not extended. |
| Credentials bound to the issuer that issued them | partial | A login's client is reused only for the same issuer; tokens are bound to the server's URL. |
| Scope step-up on `403 insufficient_scope` | partial | The call fails saying the server needs more access and to run `zen mcp login <name>`; the scope it named is kept, and the next login asks for the old scopes plus it. Not automatic: the owner signs in again. |
| Token refresh, rotated refresh tokens persisted before use | done | `mcp/auth.rs`. |

## Official extensions

Extensions are off unless both sides declare them; zenbot declares what it implements
(`Client::get_info`).

| Extension (stage) | zenbot | Notes |
| --- | --- | --- |
| **OAuth Client Credentials** (`io.modelcontextprotocol/oauth-client-credentials`, Stable) | done | `mcp/ext_auth.rs`. `"oauth": { "grant": "client_credentials", … }` in `mcp.json`: a client secret (body, or HTTP Basic when only that is listed) or `private_key_jwt` (RS256/384/512, ES256/384, `aud` the issuer alone). The authorization server's metadata must list the method before any secret is sent. Tokens in memory only. Tests: a real HTTP server end to end, and the signature verified. Keys: PKCS#8 or PKCS#1 PEM, unencrypted (SEC1 `EC PRIVATE KEY` must be converted). |
| **Enterprise-Managed Authorization** (`io.modelcontextprotocol/enterprise-managed-authorization`, Stable) | partial | Same file. `"grant": "enterprise_managed"`: the owner's identity assertion (from `identity_assertion` or a file, read at each exchange) is traded at the enterprise IdP for an ID-JAG (RFC 8693), then for an access token (`jwt-bearer`), only at an authorization server that lists `urn:ietf:params:oauth:grant-profile:id-jag`. **Not done:** zenbot does not log the owner in to the IdP (OIDC/SAML single sign-on): something else must produce and refresh the assertion; SAML-to-refresh-token exchange. Tested against a stand-in IdP, not a real one. |
| **MCP Apps** (`io.modelcontextprotocol/ui`, Stable) | done | Any connector's `ui://` resource inline in the chat through the official `app-bridge`, sandboxed (opaque origin, the server's CSP); the app's tool calls go through the kernel to that server only, checked against the tool switches. zenbot declares the extension with `mimeTypes: ["text/html;profile=mcp-app"]`. |
| **MCP Tasks** (`io.modelcontextprotocol/tasks`, Beta, destination Core) | done | Followed to the result or left running; `zen_tasks_get/cancel/list`. |
| **Skills over MCP** (Beta) | done | `mcp/catalog.rs`: a connector's skills join `find_skills`/`load_skill` as `mcp:<server>:<uri>`; the agent loads one only after the owner approved its exact file set in Connectors (a changed set needs approval again); content checked against its entry's digests, files limited to the manifest, marked untrusted, `allowed-tools` grants nothing. |
| **Server Cards** (Beta) | partial | `mcp/discovery.rs`, `POST /api/mcp/discover { url }`: a domain through `/.well-known/ai-catalog.json`, a server URL through `<url>/server-card`; schema-checked, https-only, no redirects, ETag and `max-age`, same-origin rule for `extensionsInfo`, catalog-supplied addresses must resolve to public IPs. **Not done:** the web app doesn't call it yet (the allowlist entry is there); the card is not compared with `server/discover` on connect. |
| **Events** (`io.modelcontextprotocol/events`, Beta) | partial | `mcp/events.rs`: `zen_events_list`, `zen_events_poll`; persisted cursors, deduplication by `eventId`, payloads marked as external and capped, `Mcp-Name` / `Mcp-Param-*` headers, named errors. **Not done:** push (`events/stream`) and webhook (`events/subscribe`, which needs a public callback URL), `eventsListChanged` on the listen stream. Nothing polls by itself, and an event starts no turn: the owner (or a job the owner schedules) polls. |

## Not required

| Feature | Why | What zenbot still does |
| --- | --- | --- |
| Sampling, Roots, Logging (`logging/setLevel`, `notifications/message`, `io.modelcontextprotocol/logLevel`) | Deprecated in 2026-07-28; earliest removal on a revision released on or after 2027-07-28. "New implementations SHOULD NOT adopt them." | What exists stays and is not extended: a plugin with `ai` has its sampling requests answered (`plugins.rs`), other servers are refused; an MRTR roots request gets an empty list. ADR 0004's step 6 is dropped. |
| HTTP+SSE transport | Deprecated since 2025-03-26 | Not spoken. A Server Card remote of type `sse` is reported as not usable. |
| `includeContext: "thisServer" / "allServers"` | Deprecated, follows Sampling | |
| Experimental extensions: interceptors, variants, tool-annotations, file-uploads, filesystems; `ext-auth` DPoP and workload-identity federation | Experimental: "nothing is promised" | None. |
| The MCP Registry (`server.json`, package installs) | Not a protocol feature | Servers are added by URL (or by hand in `mcp.json`). |

## Configuring the authorization extensions

```json
"acme":  { "url": "https://mcp.acme.example/mcp",
           "oauth": { "grant": "client_credentials", "client_id": "zenbot",
                      "client_secret": "${ACME_SECRET}", "scope": "read" },
           "allow_env": ["ACME_SECRET"] }
"acme2": { "url": "https://mcp.acme.example/mcp",
           "oauth": { "grant": "client_credentials", "client_id": "zenbot", "signing_alg": "ES256",
                      "key_id": "k1", "private_key_file": "/home/exedev/.zenbot/acme-key.pem" } }
"corp":  { "url": "https://mcp.corp.example/mcp",
           "oauth": { "grant": "enterprise_managed", "client_id": "zenbot",
                      "idp": { "token_url": "https://idp.corp.example/oauth2/token", "client_id": "zenbot-sso",
                               "client_secret": "${IDP_SECRET}" },
                      "identity_assertion_file": "/home/exedev/.zenbot/corp-id-token" },
           "allow_env": ["IDP_SECRET"] }
```
