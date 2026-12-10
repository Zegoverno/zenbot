//! The owner's browser sign-in to a remote MCP server, driven from the terminal (`zen mcp login`,
//! `/mcp login` in zen). The kernel and the owner's browser are usually on different
//! machines, so nothing listens for the redirect: the owner opens the link, approves, and pastes
//! back the address the browser ended on (a "can't connect" page on 127.0.0.1 is expected).
//!
//! Following the MCP authorization spec: the server's protected resource metadata (RFC 9728, from
//! the 401's `resource_metadata` or the well-known path) names the authorization server; its
//! metadata (RFC 8414 or OpenID discovery) must match its issuer and offer PKCE S256. The client is
//! the one the owner put in mcp.json, the one an earlier login registered, or a new one registered
//! dynamically (RFC 7591, a native app with a loopback redirect). When the authorization server
//! supports Client ID Metadata Documents and zenbot has a public https address for its own
//! (`oauth.client_metadata_url` or `ZEN_MCP_CLIENT_METADATA_URL`, served at `DOCUMENT_PATH`), that
//! address is the client id and registration is skipped. A server that signs in by `oauth.grant`
//! has no login. After a `403 insufficient_scope` the next login also asks for the scope the server
//! named (auth.rs keeps it until a login grants it). Authorization code with PKCE and
//! the resource indicator (RFC 8707); the returned `iss` is checked (RFC 9207). The resulting
//! credentials are stored by auth.rs, bound to the server's URL.
//!
//! Only the owner can start or finish a login (the API's token); a flow lives 10 minutes in memory,
//! and a restart forgets it. Endpoints must be https (http only on loopback), no redirects are
//! followed, and errors never quote a token endpoint's body.

use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use base64::Engine;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::auth;

/// The redirect URI a login registers and sends: fixed, so a hand-registered app can name it.
pub(crate) const REDIRECT: &str = "http://127.0.0.1:33418/callback";
/// Where the kernel serves zenbot's client metadata document (unauthenticated, outside `/api`): the
/// owner exposes it over https and names that address in `ZEN_MCP_CLIENT_METADATA_URL`.
pub(crate) const DOCUMENT_PATH: &str = "/mcp/client-metadata.json";
const FLOW_TTL: Duration = Duration::from_secs(600);

struct Flow {
    server: String,
    resource: String,
    issuer: String,
    token_url: String,
    client_id: String,
    client_secret: Option<String>,
    verifier: String,
    state: String,
    scope: Option<String>,
    iss_required: bool,
    started: Instant,
}

static FLOWS: LazyLock<std::sync::Mutex<HashMap<String, Flow>>> = LazyLock::new(Default::default);

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(15)).build()?)
}

async fn get_json(url: &reqwest::Url) -> Result<Option<Value>> {
    let response = http()?.get(url.clone()).header("Accept", "application/json").send().await
        .with_context(|| format!("couldn't reach {}", url.host_str().unwrap_or("")))?;
    if !response.status().is_success() { return Ok(None); }
    Ok(auth::read_json(response).await.ok())
}

/// `key="value"` from a WWW-Authenticate header.
pub(super) fn challenge_param(header: &str, key: &str) -> Option<String> {
    let at = header.find(&format!("{key}=\""))? + key.len() + 2;
    let end = header[at..].find('"')?;
    Some(header[at..at + end].to_string())
}

/// `{origin}/.well-known/{name}{path}`, and the same at the root when the URL has a path.
fn well_known(url: &reqwest::Url, name: &str) -> Vec<reqwest::Url> {
    let path = url.path().trim_end_matches('/');
    let mut out = Vec::new();
    for p in [path, ""] {
        if let Ok(u) = url.join(&format!("/.well-known/{name}{p}")) {
            if !out.contains(&u) { out.push(u); }
        }
    }
    out
}

/// The server's protected resource metadata and the scope its challenge asked for.
async fn protected_resource(server: &reqwest::Url) -> Result<(Value, Option<String>)> {
    let probe = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "zenbot", "version": env!("CARGO_PKG_VERSION") } } });
    let response = http()?.post(server.clone()).header("Accept", "application/json, text/event-stream").json(&probe).send().await
        .with_context(|| format!("couldn't reach {}", server.host_str().unwrap_or("")))?;
    anyhow::ensure!(response.status() == reqwest::StatusCode::UNAUTHORIZED || response.status() == reqwest::StatusCode::FORBIDDEN,
        "the server answered HTTP {} without asking for sign-in", response.status());
    let header = response.headers().get_all("www-authenticate").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(", ");
    let scope = challenge_param(&header, "scope");
    let mut candidates = Vec::new();
    if let Some(u) = challenge_param(&header, "resource_metadata") {
        candidates.push(auth::checked_url(&u, "resource_metadata")?);
    }
    candidates.extend(well_known(server, "oauth-protected-resource"));
    for url in candidates {
        if let Some(meta) = get_json(&url).await? {
            return Ok((meta, scope));
        }
    }
    bail!("the server didn't say where to sign in (no protected resource metadata)")
}

/// Whether the metadata's `resource` names this server (the same URL, or a prefix of it).
fn resource_matches(resource: &str, server: &str) -> bool {
    let (r, s) = (resource.trim_end_matches('/'), server.trim_end_matches('/'));
    s == r || s.starts_with(&format!("{r}/"))
}

/// The authorization server's metadata, checked against its issuer.
async fn authorization_server(issuer: &str) -> Result<Value> {
    let url = auth::checked_url(issuer, "the authorization server")?;
    let mut candidates = well_known(&url, "oauth-authorization-server");
    candidates.extend(well_known(&url, "openid-configuration"));
    if let Ok(u) = reqwest::Url::parse(&format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'))) {
        if !candidates.contains(&u) { candidates.push(u); }
    }
    for candidate in candidates {
        let Some(meta) = get_json(&candidate).await? else { continue };
        anyhow::ensure!(meta["issuer"].as_str().map(|i| i.trim_end_matches('/')) == Some(issuer.trim_end_matches('/')),
            "the authorization server's metadata names another issuer");
        for key in ["authorization_endpoint", "token_endpoint"] {
            auth::checked_url(meta[key].as_str().unwrap_or(""), key)?;
        }
        anyhow::ensure!(meta["code_challenge_methods_supported"].as_array().is_some_and(|m| m.iter().any(|v| v == "S256")),
            "the authorization server doesn't offer PKCE (S256), which MCP requires");
        return Ok(meta);
    }
    bail!("no metadata found for the authorization server {}", url.host_str().unwrap_or(""))
}

/// The client metadata document (an OAuth Client ID Metadata Document) for `url`, which is its
/// own client_id: a native app with the fixed redirect and no secret.
fn document(url: &str) -> Value {
    json!({ "client_id": url, "client_name": "zenbot", "redirect_uris": [REDIRECT], "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"], "token_endpoint_auth_method": "none", "application_type": "native" })
}

/// The document for the first of the addresses that is a valid one served at `DOCUMENT_PATH`.
pub(super) fn document_for(urls: impl IntoIterator<Item = String>) -> Option<Value> {
    urls.into_iter().find(|u| auth::client_metadata_address(u, "client metadata address").is_ok_and(|p| p.path() == DOCUMENT_PATH)).map(|u| document(&u))
}

/// The address to use as client id: the server's own `oauth.client_metadata_url`, else the
/// kernel-wide `ZEN_MCP_CLIENT_METADATA_URL`; None when it isn't a valid public https address.
fn client_metadata_url(oauth: Option<&auth::OAuthConfig>, kernel_wide: Option<String>) -> Option<String> {
    oauth.and_then(|o| o.client_metadata_url.clone()).or(kernel_wide.filter(|u| !u.trim().is_empty()).map(|u| u.trim().to_string()))
        .filter(|u| auth::client_metadata_address(u, "the client metadata address").is_ok())
}

/// Register zenbot as a native client with the loopback redirect.
async fn register(endpoint: &str) -> Result<(String, Option<String>)> {
    let url = auth::checked_url(endpoint, "registration_endpoint")?;
    let mut body = json!({ "client_name": "zenbot", "redirect_uris": [REDIRECT], "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"], "token_endpoint_auth_method": "none", "application_type": "native" });
    for attempt in 0..2 {
        let response = http()?.post(url.clone()).json(&body).send().await.context("couldn't reach the registration endpoint")?;
        if response.status().is_success() {
            let v = auth::read_json(response).await.context("invalid registration response")?;
            let id = v["client_id"].as_str().filter(|s| !s.is_empty()).context("registration returned no client_id")?;
            return Ok((id.to_string(), v["client_secret"].as_str().map(String::from)));
        }
        // Some servers refuse OpenID's `application_type`: try once without it.
        if attempt == 0 && response.status().is_client_error() {
            body.as_object_mut().unwrap().remove("application_type");
            continue;
        }
        bail!("client registration failed (HTTP {})", response.status());
    }
    unreachable!()
}

fn random() -> String {
    format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple())
}

fn challenge(verifier: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Start a login: `{flow, authorize_url, auth_server}`. The owner opens the URL in a browser.
pub(crate) async fn start(server: &str) -> Result<Value> {
    let cfg = super::server_config(server).await.with_context(|| format!("no MCP server named `{server}` in mcp.json"))?;
    start_with(&cfg, std::env::var("ZEN_MCP_CLIENT_METADATA_URL").ok()).await
}

async fn start_with(cfg: &super::ServerConfig, kernel_wide_metadata_url: Option<String>) -> Result<Value> {
    let server = cfg.name.as_str();
    anyhow::ensure!(cfg.oauth.as_ref().is_none_or(|o| o.grant.is_none()),
        "`{server}` gets its access from `oauth.grant` in mcp.json (no person signs in); there is nothing to log in to");
    let url = cfg.url.as_deref().context("only a remote (url) server signs in; a local one gets its credentials from env")?;
    let server_url = auth::checked_url(url, "the server's url")?;
    let (prm, challenge_scope) = protected_resource(&server_url).await?;
    let resource = prm["resource"].as_str().unwrap_or(url).to_string();
    anyhow::ensure!(resource_matches(&resource, url), "the server's metadata names another resource ({resource}); not signing in");
    let issuer = prm["authorization_servers"].as_array().and_then(|a| a.first()).and_then(Value::as_str)
        .context("the server's metadata names no authorization server")?.to_string();
    let meta = authorization_server(&issuer).await?;
    let oauth = cfg.oauth.as_ref();
    let earlier = auth::registration(server, &issuer);
    // Configured client, then one an earlier login made, then a metadata document the server
    // supports (the current mechanism), then dynamic registration (deprecated).
    let cimd = client_metadata_url(oauth, kernel_wide_metadata_url).filter(|_| meta["client_id_metadata_document_supported"] == true);
    let (client_id, client_secret) = match (oauth.and_then(|o| o.client_id.clone()), earlier, cimd) {
        (Some(id), _, _) => (id, oauth.and_then(|o| o.client_secret.clone())),
        (None, Some(found), _) => found,
        (None, None, Some(document_url)) => (document_url, None),
        (None, None, None) => match meta["registration_endpoint"].as_str() {
            Some(endpoint) => register(endpoint).await?,
            None => bail!("{} doesn't register apps automatically: register one there with the redirect URI {REDIRECT}, then put its client_id (and client_secret) under `oauth` for `{server}` in mcp.json",
                reqwest::Url::parse(&issuer).ok().and_then(|u| u.host_str().map(String::from)).unwrap_or(issuer.clone())),
        },
    };
    let mut scope = challenge_scope.or(oauth.and_then(|o| o.scope.clone())).or_else(|| {
        prm["scopes_supported"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty())
    });
    // Step-up: a 403 told us what the server needs; ask for it on top of what was granted before.
    if let Some(required) = auth::required_scope(server) {
        scope = Some(auth::scope_union(&[&auth::granted_scope(server).unwrap_or_default(), scope.as_deref().unwrap_or(""), &required]));
    }
    let (verifier, state) = (random(), uuid::Uuid::new_v4().simple().to_string());
    let mut authorize = auth::checked_url(meta["authorization_endpoint"].as_str().unwrap_or(""), "authorization_endpoint")?;
    {
        let mut q = authorize.query_pairs_mut();
        q.append_pair("response_type", "code").append_pair("client_id", &client_id).append_pair("redirect_uri", REDIRECT)
            .append_pair("code_challenge", &challenge(&verifier)).append_pair("code_challenge_method", "S256")
            .append_pair("state", &state).append_pair("resource", &resource);
        if let Some(s) = &scope { q.append_pair("scope", s); }
    }
    let flow = uuid::Uuid::new_v4().simple().to_string();
    let auth_server = authorize.host_str().unwrap_or("").to_string();
    let mut flows = FLOWS.lock().unwrap_or_else(|e| e.into_inner());
    flows.retain(|_, f| f.started.elapsed() < FLOW_TTL);
    flows.insert(flow.clone(), Flow {
        server: server.to_string(), resource, issuer, token_url: meta["token_endpoint"].as_str().unwrap_or("").to_string(),
        client_id, client_secret, verifier, state, scope,
        iss_required: meta["authorization_response_iss_parameter_supported"] == true, started: Instant::now(),
    });
    Ok(json!({ "flow": flow, "authorize_url": authorize.as_str(), "auth_server": auth_server, "redirect": REDIRECT }))
}

/// What the owner pasted: the code, after checking the state and issuer of a full redirect URL.
fn code_from(flow: &Flow, pasted: &str) -> Result<String> {
    let pasted = pasted.trim();
    if !pasted.contains("://") {
        anyhow::ensure!(!pasted.is_empty() && pasted.len() <= 4096 && !pasted.contains(char::is_whitespace), "paste the whole address your browser ended on");
        anyhow::ensure!(!flow.iss_required, "paste the whole address your browser ended on (this server's answer must be checked)");
        return Ok(pasted.to_string());
    }
    let url = reqwest::Url::parse(pasted).context("that isn't an address")?;
    let q: HashMap<String, String> = url.query_pairs().into_owned().collect();
    if let Some(error) = q.get("error") {
        bail!("the sign-in was refused: {error} {}", zen_proto::head(q.get("error_description").map(String::as_str).unwrap_or(""), 200));
    }
    anyhow::ensure!(q.get("state") == Some(&flow.state), "that address belongs to another sign-in (state doesn't match); start again");
    match q.get("iss") {
        Some(iss) => anyhow::ensure!(iss.trim_end_matches('/') == flow.issuer.trim_end_matches('/'), "the answer came from another authorization server; not signing in"),
        None => anyhow::ensure!(!flow.iss_required, "the answer lacks the issuer this server promised; not signing in"),
    }
    q.get("code").filter(|c| !c.is_empty()).cloned().context("the address has no code")
}

/// Finish a login with what the owner pasted; stores the credentials and returns a summary.
pub(crate) async fn finish(flow_id: &str, pasted: &str) -> Result<Value> {
    let flow = {
        let mut flows = FLOWS.lock().unwrap_or_else(|e| e.into_inner());
        flows.retain(|_, f| f.started.elapsed() < FLOW_TTL);
        flows.remove(flow_id).context("this sign-in expired or was already used; start again")?
    };
    let code = code_from(&flow, pasted)?;
    let mut form = vec![("grant_type", "authorization_code".to_string()), ("code", code), ("redirect_uri", REDIRECT.to_string()),
        ("client_id", flow.client_id.clone()), ("code_verifier", flow.verifier.clone()), ("resource", flow.resource.clone())];
    if let Some(secret) = &flow.client_secret { form.push(("client_secret", secret.clone())); }
    let result = auth::token_request(&flow.token_url, &form).await?;
    let access = result["access_token"].as_str().filter(|s| !s.is_empty()).context("the token endpoint returned no access token")?;
    let lifetime = result["expires_in"].as_u64().unwrap_or(3600).min(365 * 86400);
    let expires_at = auth::now().saturating_add(lifetime);
    let mut value = json!({ "login": true, "resource": flow.resource, "issuer": flow.issuer, "token_url": flow.token_url,
        "client_id": flow.client_id, "redirect": REDIRECT, "scope": result["scope"].as_str().map(String::from).or(flow.scope),
        "access_token": access, "expires_at": expires_at });
    if let Some(s) = &flow.client_secret { value["client_secret"] = json!(s); }
    let refresh = result["refresh_token"].as_str().filter(|s| !s.is_empty());
    if let Some(r) = refresh { value["refresh_token"] = json!(r); }
    auth::save(&flow.server, &value)?;
    auth::scope_granted(&flow.server, value["scope"].as_str().unwrap_or(""));
    super::signed_in(&flow.server).await;
    Ok(json!({ "server": flow.server, "expires_at": expires_at, "renews": refresh.is_some() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flow(iss_required: bool) -> Flow {
        Flow { server: "s".into(), resource: "https://mcp.example.com/mcp".into(), issuer: "https://auth.example.com".into(),
            token_url: "https://auth.example.com/token".into(), client_id: "c".into(), client_secret: None,
            verifier: "v".into(), state: "st".into(), scope: None, iss_required, started: Instant::now() }
    }

    /// A resource that asks for sign-in, and the authorization server behind it: `cimd` says whether
    /// it takes metadata documents; it also registers clients (as `dcr-client`).
    async fn stand_in(cimd: bool) -> (String, tokio::task::JoinHandle<()>) {
        use axum::{http::StatusCode, response::IntoResponse, routing::{get, post}, Json};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let challenge = format!("Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\"");
        let prm = json!({"resource": format!("{base}/mcp"), "authorization_servers": [base], "scopes_supported": ["files:read"]});
        let mut meta = json!({"issuer": base, "authorization_endpoint": format!("{base}/authorize"), "token_endpoint": format!("{base}/token"),
            "registration_endpoint": format!("{base}/register"), "code_challenge_methods_supported": ["S256"]});
        if cimd { meta["client_id_metadata_document_supported"] = json!(true); }
        let app = axum::Router::new()
            .route("/mcp", post(move || { let c = challenge.clone(); async move { (StatusCode::UNAUTHORIZED, [("www-authenticate", c)]).into_response() } }))
            .route("/.well-known/oauth-protected-resource/mcp", get(move || async move { Json(prm) }))
            .route("/.well-known/oauth-authorization-server", get(move || async move { Json(meta) }))
            .route("/register", post(|Json(body): Json<Value>| async move {
                assert_eq!(body["application_type"], "native");
                Json(json!({"client_id": "dcr-client"}))
            }));
        (base, tokio::spawn(async move { let _ = axum::serve(listener, app).await; }))
    }

    fn config(name: &str, base: &str, oauth: Value) -> super::super::ServerConfig {
        let (configs, problems) = super::super::parse_config(&json!({"mcpServers": {name: {"url": format!("{base}/mcp"), "oauth": oauth}}}).to_string());
        assert!(problems.is_empty(), "{problems:?}");
        configs[0].clone()
    }

    fn client_of(started: &Value) -> String {
        let url = reqwest::Url::parse(started["authorize_url"].as_str().unwrap()).unwrap();
        url.query_pairs().find(|(k, _)| k == "client_id").unwrap().1.into_owned()
    }

    fn scope_of(started: &Value) -> Option<String> {
        reqwest::Url::parse(started["authorize_url"].as_str().unwrap()).unwrap().query_pairs().find(|(k, _)| k == "scope").map(|(_, v)| v.into_owned())
    }

    const DOCUMENT_URL: &str = "https://zen.example.com/mcp/client-metadata.json";

    #[tokio::test]
    async fn the_metadata_document_is_the_client_when_the_server_takes_it_and_registration_when_not() {
        let (base, task) = stand_in(true).await;
        // From the server's own config, or kernel-wide; the server supports documents.
        let own = config("cimd-own", &base, json!({"client_metadata_url": DOCUMENT_URL}));
        assert_eq!(client_of(&start_with(&own, None).await.unwrap()), DOCUMENT_URL);
        let plain = config("cimd-wide", &base, json!({}));
        assert_eq!(client_of(&start_with(&plain, Some(DOCUMENT_URL.into())).await.unwrap()), DOCUMENT_URL);
        // No address of ours: registration, as before. An address that isn't public https is ignored.
        assert_eq!(client_of(&start_with(&plain, None).await.unwrap()), "dcr-client");
        assert_eq!(client_of(&start_with(&plain, Some("http://127.0.0.1/mcp/client-metadata.json".into())).await.unwrap()), "dcr-client");
        // A client the owner configured comes first.
        let hand = config("cimd-hand", &base, json!({"client_id": "mine", "client_metadata_url": DOCUMENT_URL}));
        assert_eq!(client_of(&start_with(&hand, None).await.unwrap()), "mine");
        task.abort();
        let (base, task) = stand_in(false).await;
        let own = config("cimd-unsupported", &base, json!({"client_metadata_url": DOCUMENT_URL}));
        assert_eq!(client_of(&start_with(&own, None).await.unwrap()), "dcr-client", "a server without support gets registration");
        task.abort();
        assert!(super::super::auth::OAuthConfig::parse(&json!({"client_metadata_url": "http://zen.example.com/x"}), &[], &mut Vec::new()).is_err(), "https only");
    }

    #[test]
    fn the_metadata_document_names_zenbot_as_a_native_public_client() {
        let doc = document_for([DOCUMENT_URL.to_string()]).expect("served at the fixed path");
        assert_eq!(doc, json!({"client_id": DOCUMENT_URL, "client_name": "zenbot", "redirect_uris": [REDIRECT],
            "grant_types": ["authorization_code", "refresh_token"], "response_types": ["code"], "token_endpoint_auth_method": "none", "application_type": "native"}));
        assert!(document_for(["https://zen.example.com/elsewhere.json".to_string(), "http://zen.example.com/mcp/client-metadata.json".to_string()]).is_none(), "its own address, over https");
        assert_eq!(document_for(["not a url".to_string(), DOCUMENT_URL.to_string()]).unwrap()["client_id"], DOCUMENT_URL);
    }

    #[tokio::test]
    async fn a_step_up_login_asks_for_the_old_and_the_required_scopes() {
        let (base, task) = stand_in(false).await;
        let cfg = config("stepup-login", &base, json!({}));
        assert_eq!(scope_of(&start_with(&cfg, None).await.unwrap()).as_deref(), Some("files:read"));
        auth::save("stepup-login", &json!({"login": true, "resource": format!("{base}/mcp"), "issuer": base, "scope": "files:read mail:read", "access_token": "t", "expires_at": 1})).unwrap();
        auth::note_required_scope("stepup-login", "files:write mail:read").unwrap();
        assert_eq!(scope_of(&start_with(&cfg, None).await.unwrap()).as_deref(), Some("files:read mail:read files:write"));
        // Until a login grants it, it stays asked for; once granted, it's forgotten.
        auth::scope_granted("stepup-login", "files:read");
        assert!(auth::required_scope("stepup-login").is_some());
        auth::scope_granted("stepup-login", "files:read files:write mail:read");
        assert!(auth::required_scope("stepup-login").is_none());
        let _ = std::fs::remove_file(auth::directory().join("stepup-login.json"));
        task.abort();
    }

    #[tokio::test]
    async fn a_grant_server_has_no_login() {
        let cfg = config("grant-login", "https://mcp.example.com", json!({"grant": "client_credentials", "client_id": "zen", "client_secret": "s"}));
        let error = start_with(&cfg, None).await.unwrap_err().to_string();
        assert!(error.contains("oauth.grant") && error.contains("nothing to log in to"), "{error}");
    }

    #[test]
    fn pasted_answers_are_checked() {
        let f = flow(false);
        assert_eq!(code_from(&f, "http://127.0.0.1:33418/callback?code=abc&state=st").unwrap(), "abc");
        assert_eq!(code_from(&f, " http://127.0.0.1:33418/callback?code=abc&state=st&iss=https%3A%2F%2Fauth.example.com%2F ").unwrap(), "abc");
        assert!(code_from(&f, "http://127.0.0.1:33418/callback?code=abc&state=other").is_err(), "another flow's state");
        assert!(code_from(&f, "http://127.0.0.1:33418/callback?code=abc&state=st&iss=https%3A%2F%2Fevil.example").is_err(), "another issuer");
        assert!(code_from(&f, "http://127.0.0.1:33418/callback?error=access_denied&state=st").unwrap_err().to_string().contains("refused"));
        assert_eq!(code_from(&f, "abc").unwrap(), "abc", "a bare code");
        let strict = flow(true);
        assert!(code_from(&strict, "abc").is_err() && code_from(&strict, "http://127.0.0.1:33418/callback?code=abc&state=st").is_err());
    }

    #[test]
    fn discovery_helpers() {
        assert_eq!(challenge_param(r#"Bearer error="invalid_token", resource_metadata="https://x/.well-known/oauth-protected-resource", scope="a b""#, "scope").as_deref(), Some("a b"));
        let u = reqwest::Url::parse("https://mcp.example.com/v1/mcp").unwrap();
        let wk: Vec<String> = well_known(&u, "oauth-protected-resource").iter().map(|u| u.to_string()).collect();
        assert_eq!(wk, ["https://mcp.example.com/.well-known/oauth-protected-resource/v1/mcp", "https://mcp.example.com/.well-known/oauth-protected-resource"]);
        assert!(resource_matches("https://mcp.example.com", "https://mcp.example.com/mcp"));
        assert!(resource_matches("https://mcp.example.com/mcp/", "https://mcp.example.com/mcp"));
        assert!(!resource_matches("https://mcp.example.com/m", "https://mcp.example.com/mcp"));
        assert!(!resource_matches("https://evil.example.com", "https://mcp.example.com/mcp"));
        // RFC 7636 appendix B.
        assert_eq!(challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }
}
