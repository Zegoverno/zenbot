//! MCP Server Cards (SEP-2127, the beta extension `experimental-ext-server-card`): what a remote
//! server says about itself before anyone connects. `POST /api/mcp/discover { url }` takes a domain
//! (`acme.com`, `https://acme.com`) or a server's URL (`https://acme.com/mcp`) and answers with the
//! cards found, ready for "add this connector".
//!
//! - A domain is read through its AI Catalog (`/.well-known/ai-catalog.json`, entries of type
//!   `application/mcp-server-card+json`, a `url` or inline `data`); a server URL through its card at
//!   `<url>/server-card` (the reserved location; the catalog is the fallback).
//! - A card is validated against the extension's schema (`$schema`, reverse-DNS `name`, `version` that
//!   is not a range, `description` of 1-100 characters, remotes with a template `url`, `headers`,
//!   `variables`, `supportedProtocolVersions`): a bad card is reported with its reason, never half
//!   used. The answer is a plain summary; zenbot connects only when the owner adds the server.
//! - A card is **advisory**: it can be stale or crafted, so nothing in it decides anything
//!   about security, and what it says is checked by the live connection when the owner adds the
//!   server. `extensionsInfo` (verification keys and the like) is passed on only when the card came
//!   over https from the same origin as the remote it describes, with no redirect, and never from a
//!   catalog's inline `data` (the spec's rule); otherwise it is dropped and says so.
//! - Fetching: https only (http on loopback, for development), no redirect is followed, at most
//!   512 KB, ten seconds, `If-None-Match` with the `ETag` it was given and `Cache-Control: max-age`
//!   honoured (at most a day; `no-store` is never kept). A card's address that comes from a catalog and
//!   leaves the catalog's own origin must resolve to public addresses only (no loopback, private,
//!   link-local or carrier-grade NAT), and the connection is pinned to what was checked, so a catalog
//!   can't aim the VM at its own network.
//! - A remote of type `sse` is reported as not usable: HTTP+SSE is deprecated and zenbot doesn't
//!   speak it.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, ensure, Context, Result};
use axum::http::StatusCode;
use axum::Json;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::auth::checked_url;
use crate::api::{ApiError, ApiResult};

const SCHEMA: &str = "https://static.modelcontextprotocol.io/schemas/v1/server-card.schema.json";
const CARD_TYPE: &str = "application/mcp-server-card+json";
const CATALOG_PATH: &str = "/.well-known/ai-catalog.json";
const MAX_BODY: usize = 512 * 1024;
const MAX_CARDS: usize = 10;
const MAX_ENTRIES: usize = 100;
/// The revisions zenbot's client can speak (mcp.rs).
const SPOKEN: [&str; 5] = ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

#[derive(Deserialize)]
pub(crate) struct DiscoverBody {
    url: String,
}

/// `POST /api/mcp/discover { url }`.
pub(crate) async fn api_discover(Json(b): Json<DiscoverBody>) -> ApiResult<Json<Value>> {
    discover(&b.url).await.map(Json).map_err(|e| ApiError(StatusCode::BAD_REQUEST, crate::secrets::mask(&format!("{e:#}"))))
}

/// A cached document: kept until `fresh`, revalidated with its `etag` after.
struct Cached {
    etag: Option<String>,
    body: Value,
    fresh: Instant,
}

static CACHE: LazyLock<Mutex<HashMap<String, Cached>>> = LazyLock::new(Default::default);

/// The input as an absolute URL: a bare domain gets `https://`.
fn normalize(input: &str) -> Result<reqwest::Url> {
    let input = input.trim();
    ensure!(!input.is_empty() && input.len() <= 2000, "give a domain or a server URL");
    let text = if input.contains("://") { input.to_string() } else { format!("https://{input}") };
    let mut url = checked_url(&text, "the address")?;
    url.set_query(None);
    if let Some(host) = url.host_str().and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok()) {
        let link_local = match host {
            IpAddr::V4(ip) => ip.is_link_local(),
            IpAddr::V6(ip) => (ip.segments()[0] & 0xffc0) == 0xfe80,
        };
        ensure!(!link_local, "a link-local address isn't a server");
    }
    Ok(url)
}

fn origin(url: &reqwest::Url) -> String {
    format!("{}://{}:{}", url.scheme(), url.host_str().unwrap_or(""), url.port_or_known_default().unwrap_or(0))
}

/// Whether an address is one a catalog may send us to: nothing on the VM's own or a private network.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            !(v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast() || v4.is_multicast() || v4.is_documentation()
                || (o[0] == 100 && (64..128).contains(&o[1])) || o[0] == 0 || o[0] >= 240)
        }
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_public(IpAddr::V4(v4)),
            None => !(v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80),
        },
    }
}

/// An HTTP client for `url`. With `public_only`, the host is resolved here, every address must be
/// public, and the connection is pinned to those addresses.
async fn client(url: &reqwest::Url, public_only: bool) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(10));
    if public_only {
        let host = url.host_str().context("no host")?.to_string();
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs: Vec<SocketAddr> = match host.trim_matches(['[', ']']).parse::<IpAddr>() {
            Ok(ip) => vec![SocketAddr::new(ip, port)],
            Err(_) => tokio::net::lookup_host((host.as_str(), port)).await.map_err(|_| anyhow!("{host} doesn't resolve"))?.collect(),
        };
        ensure!(!addrs.is_empty() && addrs.iter().all(|a| is_public(a.ip())), "{host} isn't a public address; a catalog may not point there");
        builder = builder.resolve_to_addrs(&host, &addrs);
    }
    Ok(builder.build()?)
}

/// How long a response stays fresh: `None` when it must not be kept (`no-store`), zero when it is
/// kept only to be revalidated (no `max-age`, or `no-cache`), else `max-age` (at most a day).
fn freshness(header: Option<&str>) -> Option<Duration> {
    let lower = header.unwrap_or("").to_ascii_lowercase();
    if lower.contains("no-store") {
        return None;
    }
    if lower.contains("no-cache") {
        return Some(Duration::ZERO);
    }
    let seconds = lower.split(',').find_map(|d| d.trim().strip_prefix("max-age=").and_then(|v| v.parse::<u64>().ok())).unwrap_or(0);
    Some(Duration::from_secs(seconds.min(86_400)))
}

/// A JSON document from `url`, through the cache. `None` when the server has nothing there (404).
async fn fetch(url: &reqwest::Url, accept: &str, public_only: bool) -> Result<Option<Value>> {
    let key = url.to_string();
    let (etag, cached) = {
        let cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        match cache.get(&key) {
            Some(c) if c.fresh > Instant::now() => return Ok(Some(c.body.clone())),
            Some(c) => (c.etag.clone(), Some(c.body.clone())),
            None => (None, None),
        }
    };
    let mut request = client(url, public_only).await?.get(url.clone()).header("Accept", accept);
    if let (Some(etag), Some(_)) = (&etag, &cached) {
        request = request.header("If-None-Match", etag);
    }
    let response = request.send().await.map_err(|_| anyhow!("couldn't reach {}", url.host_str().unwrap_or("")))?;
    let status = response.status();
    let kept = freshness(response.headers().get("cache-control").and_then(|v| v.to_str().ok()));
    let new_etag = response.headers().get("etag").and_then(|v| v.to_str().ok()).filter(|e| e.len() <= 200).map(String::from);
    if status == StatusCode::NOT_MODIFIED {
        if let Some(body) = cached {
            if let Some(c) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&key) {
                c.fresh = Instant::now() + kept.unwrap_or_default();
            }
            return Ok(Some(body));
        }
        bail!("{} answered 304 to a request that had no validator", url.host_str().unwrap_or(""));
    }
    if status == StatusCode::NOT_FOUND || status == StatusCode::GONE {
        return Ok(None);
    }
    ensure!(status.is_success(), "{} answered HTTP {status}", url.host_str().unwrap_or(""));
    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| anyhow!("the answer could not be read"))?;
        ensure!(bytes.len() + chunk.len() <= MAX_BODY, "the document is over {} KB", MAX_BODY / 1024);
        bytes.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| anyhow!("the document isn't JSON"))?;
    if let Some(age) = kept {
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, Cached { etag: new_etag, body: body.clone(), fresh: Instant::now() + age });
    }
    Ok(Some(body))
}

/// The string at `key`, within `[min, max]` characters.
fn text<'a>(v: &'a Value, key: &str, min: usize, max: usize) -> Result<Option<&'a str>> {
    match &v[key] {
        Value::Null => Ok(None),
        Value::String(s) => {
            let n = s.chars().count();
            ensure!(n >= min && n <= max, "`{key}` must be {min} to {max} characters");
            Ok(Some(s))
        }
        _ => bail!("`{key}` must be a string"),
    }
}

fn valid_name(name: &str) -> bool {
    let Some((ns, rest)) = name.split_once('/') else { return false };
    let ok = |s: &str, extra: &[char]| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || extra.contains(&c));
    (3..=200).contains(&name.len()) && ok(ns, &['.', '-']) && ok(rest, &['.', '_', '-'])
}

/// A version is a version, not a range (`^1.2.3`, `>=1`, `1.x`, `1.*`).
fn is_range(version: &str) -> bool {
    version.starts_with(['^', '~', '>', '<', '=']) || version.contains('*') || version.contains(' ') || version.ends_with(".x") || version.ends_with(".X")
}

fn is_token(name: &str) -> bool {
    !name.is_empty() && name.len() <= 100 && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// An `Input` (a variable, a header): what a person would be asked, never a secret's value.
fn input_view(name: &str, v: &Value) -> Result<Value> {
    ensure!(v.is_object(), "`{name}` must be an object");
    let secret = v["isSecret"] == true;
    let mut out = json!({ "name": name, "required": v["isRequired"] == true, "secret": secret });
    for (key, field) in [("description", "description"), ("format", "format"), ("placeholder", "placeholder")] {
        if let Some(s) = v[field].as_str() {
            out[key] = json!(s.chars().take(300).collect::<String>());
        }
    }
    // A pre-set value or default is shown unless the input is a secret.
    if !secret {
        for key in ["value", "default"] {
            if let Some(s) = v[key].as_str() {
                out[key] = json!(s.chars().take(300).collect::<String>());
            }
        }
    }
    if let Some(choices) = v["choices"].as_array() {
        out["choices"] = json!(choices.iter().filter_map(Value::as_str).take(50).collect::<Vec<_>>());
    }
    Ok(out)
}

/// The URL with every `{variable}` filled from its pre-set `value` or `default`, and the names
/// still without a value.
fn fill(template: &str, variables: &Map<String, Value>) -> (String, Vec<String>) {
    let mut out = String::new();
    let mut missing = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('}') else { break };
        let name = &rest[start + 1..start + end];
        match variables.get(name).and_then(|v| v["value"].as_str().or(v["default"].as_str())) {
            Some(value) if variables[name]["isSecret"] != true => out.push_str(value),
            _ => {
                if !missing.contains(&name.to_string()) {
                    missing.push(name.to_string());
                }
                out.push_str(&rest[start..start + end + 1]);
            }
        }
        rest = &rest[start + end + 1..];
    }
    out.push_str(rest);
    (out, missing)
}

/// One remote, checked and summarized. `card_origin` is where the card came from (None: inline).
fn remote_view(r: &Value, card_origin: Option<&str>) -> Result<Value> {
    ensure!(r.is_object(), "a remote must be an object");
    let kind = r["type"].as_str().context("a remote needs a `type`")?;
    ensure!(kind == "streamable-http" || kind == "sse", "a remote's type is streamable-http or sse, not `{kind}`");
    let template = r["url"].as_str().context("a remote needs a `url`")?;
    ensure!(template.len() <= 2000 && !template.contains(char::is_whitespace) && (template.starts_with("https://") || template.starts_with("http://") || template.starts_with('{')), "a remote's url must start with https://, http:// or a {{variable}}");
    let empty = Map::new();
    let variables = r["variables"].as_object().unwrap_or(&empty);
    ensure!(variables.len() <= 50, "too many variables");
    let (filled, missing) = fill(template, variables);
    let mut headers = Vec::new();
    for h in r["headers"].as_array().into_iter().flatten().take(50) {
        let name = h["name"].as_str().context("a header needs a `name`")?;
        ensure!(is_token(name), "`{name}` isn't a header name");
        headers.push(input_view(name, h)?);
    }
    let versions: Vec<&str> = r["supportedProtocolVersions"].as_array().map(|a| a.iter().filter_map(Value::as_str).take(20).collect()).unwrap_or_default();
    let resolved = if missing.is_empty() { checked_url(&filled, "the remote's url").ok() } else { None };
    let (usable, why) = if kind == "sse" {
        (false, Some("HTTP+SSE is deprecated; zenbot connects over streamable HTTP only"))
    } else if !versions.is_empty() && !versions.iter().any(|v| SPOKEN.contains(v)) {
        (false, Some("none of its protocol versions is one zenbot speaks"))
    } else if missing.is_empty() && resolved.is_none() {
        (false, Some("its url isn't an https address once filled in"))
    } else {
        (true, None)
    };
    // `extensionsInfo` is trusted only from the card's own origin, over https (docs/discovery.md).
    let mut info = Value::Null;
    let mut info_note = None;
    if let Some(map) = r["extensionsInfo"].as_object() {
        let same = matches!((card_origin, &resolved), (Some(c), Some(u)) if c.starts_with("https://") && c == origin(u));
        if same {
            info = Value::Object(map.iter().filter(|(k, v)| k.contains('/') && v.is_object()).map(|(k, v)| (k.clone(), v.clone())).collect());
        } else {
            info_note = Some("extensionsInfo ignored: the card isn't an https document from the same origin as this remote");
        }
    }
    Ok(json!({
        "type": kind, "url": template, "resolved_url": resolved.map(|u| u.to_string()), "needs": variables.iter().filter(|(k, _)| missing.contains(k)).map(|(k, v)| input_view(k, v)).collect::<Result<Vec<_>>>()?,
        "headers": headers, "supported_protocol_versions": versions, "usable": usable, "why_not": why,
        "extensions_info": info, "extensions_info_note": info_note,
    }))
}

/// A card checked against the extension's schema and summarized, or why not.
fn card_view(card: &Value, card_origin: Option<&str>) -> Result<Value> {
    ensure!(card.is_object(), "a card must be a JSON object");
    ensure!(card["$schema"].as_str() == Some(SCHEMA), "`$schema` must be {SCHEMA}");
    let name = text(card, "name", 3, 200)?.context("`name` is required")?;
    ensure!(valid_name(name), "`name` must be reverse-DNS, `namespace/name`");
    let version = text(card, "version", 1, 255)?.context("`version` is required")?;
    ensure!(!is_range(version), "`version` is a range; it must be one version");
    let description = text(card, "description", 1, 100)?.context("`description` is required")?;
    let title = text(card, "title", 1, 100)?;
    let website = text(card, "websiteUrl", 1, 2000)?;
    if let Some(w) = website {
        checked_url(w, "`websiteUrl`")?;
    }
    let repository = match &card["repository"] {
        Value::Null => Value::Null,
        r => {
            ensure!(r["url"].as_str().is_some() && r["source"].as_str().is_some(), "`repository` needs `url` and `source`");
            json!({ "url": r["url"], "source": r["source"] })
        }
    };
    let icons: Vec<Value> = card["icons"].as_array().into_iter().flatten().take(10)
        .filter(|i| i["src"].as_str().is_some_and(|s| s.len() <= 100_000 && (s.starts_with("https://") || s.starts_with("data:image/"))))
        .map(|i| json!({ "src": i["src"], "mime_type": i["mimeType"], "sizes": i["sizes"], "theme": i["theme"] })).collect();
    let remotes = card["remotes"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    ensure!(remotes.len() <= 20, "too many remotes");
    let remotes = remotes.iter().map(|r| remote_view(r, card_origin)).collect::<Result<Vec<_>>>().context("a remote is invalid")?;
    Ok(json!({
        "name": name, "title": title, "version": version, "description": description, "website_url": website,
        "repository": repository, "icons": icons, "remotes": remotes,
    }))
}

/// What is found at an address: its cards, and what was set aside and why.
pub(crate) async fn discover(input: &str) -> Result<Value> {
    let url = normalize(input)?;
    let mut found: Vec<Value> = Vec::new();
    let mut skipped: Vec<Value> = Vec::new();
    let path = url.path().trim_end_matches('/').to_string();
    let accept_card = format!("{CARD_TYPE}, application/json;q=0.5");
    let mut looked = Vec::new();

    if !path.is_empty() {
        // A server's URL: its card at `<url>/server-card`, unless that is what was given.
        let card_url = if path.ends_with("/server-card") { url.clone() } else { url.join(&format!("{path}/server-card"))? };
        looked.push(card_url.to_string());
        match fetch(&card_url, &accept_card, false).await {
            Ok(Some(card)) => match card_view(&card, Some(&origin(&card_url))) {
                Ok(view) => found.push(json!({ "from": "card", "card_url": card_url.to_string(), "card": view })),
                Err(e) => skipped.push(json!({ "what": card_url.to_string(), "why": format!("{e:#}") })),
            },
            Ok(None) => {}
            Err(e) => skipped.push(json!({ "what": card_url.to_string(), "why": format!("{e:#}") })),
        }
    }
    if found.is_empty() {
        let catalog_url = url.join(CATALOG_PATH)?;
        looked.push(catalog_url.to_string());
        match fetch(&catalog_url, "application/ai-catalog+json, application/json;q=0.5", false).await {
            Ok(Some(catalog)) => read_catalog(&catalog, &catalog_url, &mut found, &mut skipped).await,
            Ok(None) => {}
            Err(e) => skipped.push(json!({ "what": catalog_url.to_string(), "why": format!("{e:#}") })),
        }
    }
    if found.is_empty() {
        let why: Vec<String> = skipped.iter().map(|s| format!("{}: {}", s["what"].as_str().unwrap_or(""), s["why"].as_str().unwrap_or(""))).collect();
        if why.is_empty() {
            bail!("no Server Card or AI Catalog here (looked at {}); the server may not publish one, add it by its URL", looked.join(", "));
        }
        bail!("no usable Server Card ({})", why.join("; "));
    }
    Ok(json!({
        "input": url.to_string(), "found": found, "skipped": skipped,
        "note": "A card is advisory: it can be out of date. Adding the server connects to it, and what it answers then is what counts.",
    }))
}

async fn read_catalog(catalog: &Value, catalog_url: &reqwest::Url, found: &mut Vec<Value>, skipped: &mut Vec<Value>) {
    let entries = catalog["entries"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if entries.len() > MAX_ENTRIES {
        skipped.push(json!({ "what": catalog_url.to_string(), "why": format!("the catalog lists {} entries; only the first {MAX_ENTRIES} are read", entries.len()) }));
    }
    let mut fetched = 0;
    for entry in entries.iter().take(MAX_ENTRIES) {
        if entry["type"].as_str().map(|t| t.trim().to_ascii_lowercase()).as_deref() != Some(CARD_TYPE) {
            continue;
        }
        let label = entry["identifier"].as_str().unwrap_or("(no identifier)").chars().take(200).collect::<String>();
        if found.len() + fetched >= MAX_CARDS {
            skipped.push(json!({ "what": label, "why": format!("more than {MAX_CARDS} cards; the rest are left") }));
            break;
        }
        if let Some(data) = entry.get("data").filter(|d| d.is_object()) {
            // Inline: no origin of its own, so nothing it says about extensions is trusted.
            match card_view(data, None) {
                Ok(view) => found.push(json!({ "from": "catalog", "identifier": label, "card": view })),
                Err(e) => skipped.push(json!({ "what": label, "why": format!("{e:#}") })),
            }
            continue;
        }
        let Some(address) = entry["url"].as_str() else {
            skipped.push(json!({ "what": label, "why": "the entry has neither `url` nor `data`" }));
            continue;
        };
        fetched += 1;
        let result: Result<Value> = async {
            let card_url = checked_url(address, "the card's url")?;
            // A card on the catalog's own origin is as public as the catalog; any other must resolve to public addresses.
            let public_only = origin(&card_url) != origin(catalog_url);
            let card = fetch(&card_url, &format!("{CARD_TYPE}, application/json;q=0.5"), public_only).await?.context("the card isn't there (404)")?;
            Ok(json!({ "from": "catalog", "identifier": label, "card_url": card_url.to_string(), "card": card_view(&card, Some(&origin(&card_url)))? }))
        }.await;
        match result {
            Ok(v) => found.push(v),
            Err(e) => skipped.push(json!({ "what": address.chars().take(300).collect::<String>(), "why": format!("{e:#}") })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::{HeaderMap, HeaderValue};
    use axum::response::IntoResponse;
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn card(name: &str, remote: Value) -> Value {
        json!({ "$schema": SCHEMA, "name": name, "version": "1.2.0", "description": "Reserves tables", "title": "Tables", "remotes": [remote] })
    }

    #[test]
    fn a_card_is_held_to_the_schema() {
        let ok = card("com.example/tables", json!({ "type": "streamable-http", "url": "https://example.com/mcp", "supportedProtocolVersions": ["2026-07-28"] }));
        let view = card_view(&ok, Some("https://example.com:443")).unwrap();
        assert_eq!((view["name"].as_str(), view["remotes"][0]["usable"].clone(), view["remotes"][0]["resolved_url"].as_str()), (Some("com.example/tables"), json!(true), Some("https://example.com/mcp")));
        let bad = |patch: Value| {
            let mut c = ok.clone();
            for (k, v) in patch.as_object().unwrap() { c[k] = v.clone(); }
            format!("{:#}", card_view(&c, None).unwrap_err())
        };
        assert!(bad(json!({ "$schema": "https://evil.example/schema.json" })).contains("$schema"));
        assert!(bad(json!({ "name": "noslash" })).contains("reverse-DNS"));
        assert!(bad(json!({ "version": "^1.2.0" })).contains("range"));
        assert!(bad(json!({ "version": "1.x" })).contains("range"));
        assert!(bad(json!({ "description": "x".repeat(101) })).contains("1 to 100"));
        assert!(bad(json!({ "remotes": [{ "type": "websocket", "url": "https://x.example/mcp" }] })).contains("remote is invalid"));
        assert!(bad(json!({ "remotes": [{ "type": "streamable-http", "url": "ftp://x.example/mcp" }] })).contains("remote is invalid"));
        assert!(bad(json!({ "remotes": [{ "type": "streamable-http", "url": "https://x.example/mcp", "headers": [{ "name": "bad header" }] }] })).contains("remote is invalid"));
    }

    #[test]
    fn variables_are_filled_secrets_are_not_and_sse_is_not_usable() {
        let remote = remote_view(&json!({ "type": "streamable-http", "url": "https://{region}.example.com/{tenant}/mcp", "variables": {
            "region": { "default": "eu" }, "tenant": { "description": "Your tenant", "isRequired": true } },
            "headers": [{ "name": "Authorization", "isSecret": true, "value": "Bearer abc" }] }), None).unwrap();
        assert_eq!(remote["needs"].as_array().unwrap().len(), 1);
        assert_eq!(remote["needs"][0]["name"], "tenant");
        assert!(remote["resolved_url"].is_null(), "a variable is still open");
        assert!(remote["headers"][0].get("value").is_none(), "a secret's value isn't passed on");
        let secret_in_url = remote_view(&json!({ "type": "streamable-http", "url": "https://x.example/{key}", "variables": { "key": { "isSecret": true, "value": "hunter2" } } }), None).unwrap();
        assert!(!secret_in_url.to_string().contains("hunter2"));
        let sse = remote_view(&json!({ "type": "sse", "url": "https://x.example/sse" }), None).unwrap();
        assert_eq!(sse["usable"], false);
        assert!(sse["why_not"].as_str().unwrap().contains("deprecated"));
        let future = remote_view(&json!({ "type": "streamable-http", "url": "https://x.example/mcp", "supportedProtocolVersions": ["2030-01-01"] }), None).unwrap();
        assert_eq!(future["usable"], false);
    }

    #[test]
    fn extensions_info_comes_only_from_the_remotes_own_https_origin() {
        let remote = json!({ "type": "streamable-http", "url": "https://mcp.example.com/mcp", "extensionsInfo": { "io.modelcontextprotocol/events": { "keys": ["k"] } } });
        let own = remote_view(&remote, Some("https://mcp.example.com:443")).unwrap();
        assert_eq!(own["extensions_info"]["io.modelcontextprotocol/events"]["keys"][0], "k");
        for elsewhere in [Some("https://cdn.example.net:443"), Some("http://mcp.example.com:80"), None] {
            let view = remote_view(&remote, elsewhere).unwrap();
            assert!(view["extensions_info"].is_null() && view["extensions_info_note"].is_string(), "{elsewhere:?}");
        }
    }

    #[test]
    fn only_public_addresses_pass() {
        for ip in ["127.0.0.1", "10.0.0.5", "192.168.1.1", "172.16.0.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fd00::1", "::ffff:10.0.0.1"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["93.184.216.34", "2606:4700::1111", "8.8.8.8"] {
            assert!(is_public(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn addresses_are_normalized_and_checked() {
        assert_eq!(normalize("acme.com").unwrap().as_str(), "https://acme.com/");
        assert_eq!(normalize(" https://acme.com/mcp?x=1 ").unwrap().as_str(), "https://acme.com/mcp");
        assert!(normalize("http://acme.com").is_err(), "plain http only on loopback");
        assert!(normalize("https://user:pw@acme.com").is_err());
        assert!(normalize("https://169.254.169.254/").is_err());
        assert!(normalize("http://127.0.0.1:8080").is_ok());
    }

    #[derive(Clone)]
    struct Site {
        hits: Arc<AtomicUsize>,
        conditional: Arc<AtomicUsize>,
        base: Arc<Mutex<String>>,
    }

    async fn serve() -> (String, Site) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let site = Site { hits: Default::default(), conditional: Default::default(), base: Arc::new(Mutex::new(base.clone())) };
        let app = axum::Router::new()
            .route("/.well-known/ai-catalog.json", get(|State(site): State<Site>| async move {
                let base = site.base.lock().unwrap().clone();
                Json(json!({ "specVersion": "1.0", "entries": [
                    { "identifier": "urn:air:example.com:mcp:tables", "type": CARD_TYPE, "url": format!("{base}/tables/server-card") },
                    { "identifier": "urn:air:example.com:mcp:inline", "type": CARD_TYPE, "data": card("com.example/inline", json!({ "type": "streamable-http", "url": format!("{base}/inline/mcp"),
                        "extensionsInfo": { "io.modelcontextprotocol/events": { "keys": ["inline"] } } })) },
                    { "identifier": "urn:air:example.com:mcp:broken", "type": CARD_TYPE, "url": format!("{base}/broken/server-card") },
                    { "identifier": "urn:air:example.com:mcp:inward", "type": CARD_TYPE, "url": "http://127.0.0.1:9/card" },
                    { "identifier": "urn:air:example.com:mcp:metadata", "type": CARD_TYPE, "url": "https://169.254.169.254/latest" },
                    { "identifier": "other", "type": "application/agent-card+json", "url": format!("{base}/other") },
                ] }))
            }))
            .route("/tables/server-card", get(|State(site): State<Site>, headers: HeaderMap| async move {
                site.hits.fetch_add(1, Ordering::SeqCst);
                if headers.get("if-none-match").is_some_and(|v| v == "\"v1\"") {
                    site.conditional.fetch_add(1, Ordering::SeqCst);
                    return StatusCode::NOT_MODIFIED.into_response();
                }
                let base = site.base.lock().unwrap().clone();
                let mut response = Json(card("com.example/tables", json!({ "type": "streamable-http", "url": format!("{base}/tables/mcp"),
                    "extensionsInfo": { "io.modelcontextprotocol/events": { "keys": ["own"] } } }))).into_response();
                response.headers_mut().insert("etag", HeaderValue::from_static("\"v1\""));
                response.headers_mut().insert("cache-control", HeaderValue::from_static("max-age=0"));
                response
            }))
            .route("/broken/server-card", get(|| async { Json(json!({ "name": "x" })) }))
            .route("/big/server-card", get(|| async { "x".repeat(MAX_BODY + 1) }))
            .route("/moved/server-card", get(|| async { (StatusCode::FOUND, [("location", "http://127.0.0.1:9/")]) }))
            .with_state(site.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, site)
    }

    #[tokio::test]
    async fn a_domain_is_read_through_its_catalog_and_what_is_wrong_is_set_aside_with_a_reason() {
        let (base, _) = serve().await;
        let answer = discover(&base).await.unwrap();
        let found: Vec<&str> = answer["found"].as_array().unwrap().iter().map(|f| f["card"]["name"].as_str().unwrap()).collect();
        assert_eq!(found, ["com.example/tables", "com.example/inline"], "the card types only, in order");
        let tables = &answer["found"][0]["card"]["remotes"][0];
        assert!(tables["extensions_info"].is_null() && tables["extensions_info_note"].is_string(), "same origin as the card, but plain http: only https is trusted");
        let inline = &answer["found"][1]["card"]["remotes"][0];
        assert!(inline["extensions_info"].is_null() && inline["extensions_info_note"].is_string(), "an inline card has no origin to trust");
        let why = |needle: &str| answer["skipped"].as_array().unwrap().iter().find(|s| s["what"].as_str().unwrap().contains(needle)).unwrap_or_else(|| panic!("{needle} in {}", answer["skipped"]))["why"].as_str().unwrap().to_string();
        assert!(why("broken").contains("$schema"));
        assert!(why("127.0.0.1:9").contains("public"), "a catalog can't point the VM at its own network");
        assert!(why("169.254").contains("HTTPS") || why("169.254").contains("public"));
    }

    #[tokio::test]
    async fn a_server_url_reads_its_card_and_a_second_look_revalidates_with_the_etag() {
        let (base, site) = serve().await;
        let url = format!("{base}/tables");
        let first = discover(&url).await.unwrap();
        assert_eq!(first["found"][0]["from"], "card");
        assert_eq!(first["found"][0]["card_url"], format!("{base}/tables/server-card"));
        let second = discover(&url).await.unwrap();
        assert_eq!(second["found"][0]["card"]["name"], "com.example/tables");
        assert_eq!((site.hits.load(Ordering::SeqCst), site.conditional.load(Ordering::SeqCst)), (2, 1), "the second request carried If-None-Match and got 304");
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed_an_oversize_document_is_refused_and_nothing_found_says_so() {
        let (base, _) = serve().await;
        let get = |path: &str| {
            let url = reqwest::Url::parse(&format!("{base}{path}")).unwrap();
            async move { fetch(&url, "application/json", false).await }
        };
        assert!(get("/moved/server-card").await.unwrap_err().to_string().contains("302"));
        assert!(get("/big/server-card").await.unwrap_err().to_string().contains("512 KB"));
        assert!(get("/absent").await.unwrap().is_none(), "a 404 is no card, not an error");
        // A host with no catalog and no card.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let empty = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, axum::Router::new()).await.unwrap() });
        let nothing = discover(&format!("{empty}/mcp")).await.unwrap_err().to_string();
        assert!(nothing.contains("no Server Card or AI Catalog") && nothing.contains("/mcp/server-card"), "{nothing}");
        // A server URL with no card of its own falls back to the domain's catalog.
        let broken = discover(&format!("{base}/broken")).await.unwrap();
        assert!(broken["found"].as_array().unwrap().len() == 2, "the catalog's good cards are found");
    }
}
