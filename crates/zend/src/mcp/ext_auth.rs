//! MCP's two official authorization extensions, for a server nobody is signing in to: no browser,
//! no pasted address. They are the stable `io.modelcontextprotocol/oauth-client-credentials` and
//! `io.modelcontextprotocol/enterprise-managed-authorization` (modelcontextprotocol/ext-auth,
//! revision 2026-07-28). They are chosen by `"grant"` under `oauth` in mcp.json:
//!
//! ```json
//! "oauth": { "grant": "client_credentials", "client_id": "zenbot",
//!            "client_secret": "${ACME_SECRET}", "scope": "read" }
//! "oauth": { "grant": "client_credentials", "client_id": "zenbot", "signing_alg": "ES256",
//!            "private_key_file": "/home/me/.zenbot/acme-key.pem", "key_id": "k1" }
//! "oauth": { "grant": "enterprise_managed", "client_id": "zenbot",
//!            "idp": { "token_url": "https://idp.corp.example/oauth2/token", "client_id": "zenbot-at-idp",
//!                     "client_secret": "${IDP_SECRET}" },
//!            "identity_assertion_file": "/home/me/.zenbot/id-token" }
//! ```
//!
//! - **Client credentials** (RFC 6749 §4.4, OAuth 2.1): the protected resource metadata (RFC 9728)
//!   names the authorization server, whose metadata (RFC 8414) must match its issuer and list a
//!   method we can authenticate with (`token_endpoint_auth_methods_supported`: `client_secret_post`
//!   or `client_secret_basic` for a secret, `private_key_jwt` for a key). A secret goes in the body
//!   unless the server lists only `client_secret_basic`; a key signs an RFC 7523 assertion
//!   (RS256/384/512, ES256/384; `aud` is the issuer alone, RFC 10070). Dynamic registration isn't
//!   used: the client is the owner's.
//! - **Enterprise-managed authorization** (SEP-990, the Identity Assertion JWT Authorization Grant):
//!   the authorization server must list `urn:ietf:params:oauth:grant-profile:id-jag`; the owner's
//!   identity assertion (an OIDC ID token, SAML assertion or refresh token the owner's single
//!   sign-on produced, read from `identity_assertion` or `identity_assertion_file` at each
//!   exchange so something else can keep it fresh) is traded at the enterprise IdP (RFC 8693) for
//!   an ID-JAG naming that authorization server and this resource, and the ID-JAG for an access
//!   token (RFC 7523 `jwt-bearer`). zenbot does not log in to the IdP itself: that single sign-on
//!   is left to whatever produces the assertion.
//!
//! The access token lives in memory only (it is fetched again after a restart or a 401), and is
//! never written to disk, logged or put in an error. Endpoints must be https (http only on
//! loopback), no redirect is followed, and an error quotes the endpoint's OAuth `error` code and
//! nothing else of its body (the body can reflect the credentials sent).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{self, EcdsaKeyPair, RsaKeyPair};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::auth::{self, checked_url, Token};

pub(super) const CLIENT_CREDENTIALS_ID: &str = "io.modelcontextprotocol/oauth-client-credentials";
pub(super) const ENTERPRISE_ID: &str = "io.modelcontextprotocol/enterprise-managed-authorization";
const ID_JAG: &str = "urn:ietf:params:oauth:token-type:id-jag";
const ID_JAG_PROFILE: &str = "urn:ietf:params:oauth:grant-profile:id-jag";
const ID_TOKEN: &str = "urn:ietf:params:oauth:token-type:id_token";
const ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// How a client proves itself to a token endpoint.
#[derive(Clone, PartialEq)]
enum Proof {
    /// A public client (a Client ID Metadata Document URL, say): only its `client_id`.
    None,
    Secret(String),
    Key { key: Key, alg: Alg, kid: Option<String> },
}

#[derive(Clone, PartialEq)]
enum Key {
    Inline(String),
    File(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Alg {
    Rs256,
    Rs384,
    Rs512,
    Es256,
    Es384,
}

impl Alg {
    fn parse(name: &str) -> Result<Self> {
        Ok(match name {
            "RS256" => Self::Rs256,
            "RS384" => Self::Rs384,
            "RS512" => Self::Rs512,
            "ES256" => Self::Es256,
            "ES384" => Self::Es384,
            other => bail!("oauth.signing_alg `{other}` isn't one of RS256, RS384, RS512, ES256, ES384"),
        })
    }
    fn name(self) -> &'static str {
        match self {
            Self::Rs256 => "RS256",
            Self::Rs384 => "RS384",
            Self::Rs512 => "RS512",
            Self::Es256 => "ES256",
            Self::Es384 => "ES384",
        }
    }
}

#[derive(Clone, PartialEq)]
pub(super) struct Client {
    id: String,
    proof: Proof,
}

/// Where an enterprise identity assertion comes from.
#[derive(Clone, PartialEq)]
enum Assertion {
    Inline(String),
    File(PathBuf),
}

#[derive(Clone, PartialEq)]
pub(super) struct Idp {
    token_url: String,
    client: Client,
    assertion: Assertion,
    subject_token_type: String,
}

#[derive(Clone, PartialEq)]
pub(super) enum Grant {
    ClientCredentials { client: Client, scope: Option<String> },
    Enterprise { client: Client, idp: Idp, scope: Option<String> },
}

// Never print a secret: a `{:?}` of a server's config must be safe to log.
impl std::fmt::Debug for Grant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Grant({})", self.extension())
    }
}

impl Grant {
    /// The extension identifier this grant declares to the server.
    pub(super) fn extension(&self) -> &'static str {
        match self {
            Self::ClientCredentials { .. } => CLIENT_CREDENTIALS_ID,
            Self::Enterprise { .. } => ENTERPRISE_ID,
        }
    }
}

fn client_of(value: &Value, expand: &dyn Fn(&str) -> String, what: &str) -> Result<Client> {
    let text = |key: &str| value[key].as_str().map(expand).filter(|s| !s.is_empty());
    let id = text("client_id").with_context(|| format!("{what} needs a client_id"))?;
    let key = match (text("private_key"), text("private_key_file")) {
        (Some(_), Some(_)) => bail!("{what}: give private_key or private_key_file, not both"),
        (Some(pem), None) => Some(Key::Inline(pem)),
        (None, Some(path)) => Some(Key::File(PathBuf::from(path))),
        (None, None) => None,
    };
    let secret = text("client_secret");
    let proof = match (secret, key) {
        (Some(_), Some(_)) => bail!("{what}: a client_secret and a private key are two ways to prove itself; give one"),
        (Some(secret), None) => Proof::Secret(secret),
        (None, Some(key)) => {
            let alg = Alg::parse(&text("signing_alg").unwrap_or_else(|| "RS256".into()))?;
            Proof::Key { key, alg, kid: text("key_id") }
        }
        (None, None) => Proof::None,
    };
    Ok(Client { id, proof })
}

/// The grant `oauth.grant` names, or None for the ordinary OAuth settings. `expand` fills `${VAR}`.
pub(super) fn parse(value: &Value, expand: &dyn Fn(&str) -> String) -> Result<Option<Grant>> {
    let Some(name) = value["grant"].as_str() else { return Ok(None) };
    ensure!(value["refresh_token"].is_null() && value["token_url"].is_null(), "oauth.grant can't be combined with a refresh_token or token_url");
    let text = |v: &Value, key: &str| v[key].as_str().map(expand).filter(|s| !s.is_empty());
    let scope = text(value, "scope");
    match name {
        "client_credentials" => {
            let client = client_of(value, expand, "oauth (client_credentials)")?;
            ensure!(client.proof != Proof::None, "oauth (client_credentials) needs a client_secret, or a private_key / private_key_file");
            Ok(Some(Grant::ClientCredentials { client, scope }))
        }
        "enterprise_managed" => {
            let client = client_of(value, expand, "oauth (enterprise_managed)")?;
            let idp_value = &value["idp"];
            ensure!(idp_value.is_object(), "oauth (enterprise_managed) needs an `idp` with its token_url and client_id");
            let token_url = text(idp_value, "token_url").context("oauth.idp needs a token_url")?;
            checked_url(&token_url, "oauth.idp.token_url")?;
            let idp_client = client_of(idp_value, expand, "oauth.idp")?;
            ensure!(!matches!(idp_client.proof, Proof::Key { .. }), "oauth.idp authenticates with a client_secret (or nothing)");
            let assertion = match (text(value, "identity_assertion"), text(value, "identity_assertion_file")) {
                (Some(_), Some(_)) => bail!("oauth: give identity_assertion or identity_assertion_file, not both"),
                (Some(a), None) => Assertion::Inline(a),
                (None, Some(path)) => Assertion::File(PathBuf::from(path)),
                (None, None) => bail!("oauth (enterprise_managed) needs an identity_assertion or identity_assertion_file from the owner's single sign-on"),
            };
            let subject_token_type = text(value, "subject_token_type").unwrap_or_else(|| ID_TOKEN.to_string());
            ensure!(subject_token_type.starts_with("urn:ietf:params:oauth:token-type:"), "oauth.subject_token_type must be an urn:ietf:params:oauth:token-type: URN");
            Ok(Some(Grant::Enterprise { client, idp: Idp { token_url, client: idp_client, assertion, subject_token_type }, scope }))
        }
        other => bail!("oauth.grant `{other}` isn't client_credentials or enterprise_managed"),
    }
}

/// The bearer token for `resource`, fetched when none is held or it's within 30 seconds of ending.
/// Held under the server's lock, so concurrent calls make one request.
pub(super) async fn bearer(grant: &Grant, server: &str, resource: &str, state: &Mutex<Option<Token>>) -> Result<String> {
    let mut state = state.lock().await;
    if let Some(token) = &*state {
        if token.value()["expires_at"].as_u64().unwrap_or(0) > auth::now() + 30 {
            if let Some(access) = token.value()["access_token"].as_str() {
                return Ok(access.to_string());
            }
        }
    }
    let (access, lifetime) = fetch(grant, resource).await.map_err(|e| anyhow!("the OAuth sign-in for MCP server `{server}` failed: {e:#}"))?;
    *state = Some(Token::new(json!({ "access_token": access, "expires_at": auth::now() + lifetime })));
    Ok(access)
}

async fn fetch(grant: &Grant, resource_url: &str) -> Result<(String, u64)> {
    let found = discover(resource_url, grant).await?;
    let (resource, issuer, meta) = (found.resource, found.issuer, found.meta);
    let token_url = checked_url(meta["token_endpoint"].as_str().unwrap_or(""), "the token endpoint")?;
    let result = match grant {
        Grant::ClientCredentials { client, scope } => {
            let mut form = vec![("grant_type".to_string(), "client_credentials".to_string()), ("resource".to_string(), resource.clone())];
            if let Some(scope) = scope {
                form.push(("scope".into(), scope.clone()));
            }
            token_request(&token_url, &issuer, &meta, client, form).await?
        }
        Grant::Enterprise { client, idp, scope } => {
            let jag = exchange_at_idp(idp, &issuer, &resource, scope.as_deref()).await?;
            let form = vec![("grant_type".to_string(), "urn:ietf:params:oauth:grant-type:jwt-bearer".to_string()), ("assertion".to_string(), jag)];
            token_request(&token_url, &issuer, &meta, client, form).await?
        }
    };
    let access = result["access_token"].as_str().filter(|s| !s.is_empty()).context("the token endpoint omitted access_token")?;
    ensure!(result["token_type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("bearer")), "the token endpoint must return a Bearer token");
    Ok((access.to_string(), result["expires_in"].as_u64().unwrap_or(300).min(365 * 86400)))
}

/// Step 1 of the enterprise flow: the identity assertion for an ID-JAG, at the IdP.
async fn exchange_at_idp(idp: &Idp, audience: &str, resource: &str, scope: Option<&str>) -> Result<String> {
    let subject = match &idp.assertion {
        Assertion::Inline(a) => a.trim().to_string(),
        Assertion::File(path) => read_private(path, 64 * 1024).context("the identity assertion file couldn't be read")?.trim().to_string(),
    };
    ensure!(!subject.is_empty(), "the identity assertion is empty (sign in at the identity provider again)");
    let mut form = vec![
        ("grant_type".to_string(), "urn:ietf:params:oauth:grant-type:token-exchange".to_string()),
        ("requested_token_type".to_string(), ID_JAG.to_string()),
        ("subject_token".to_string(), subject),
        ("subject_token_type".to_string(), idp.subject_token_type.clone()),
        ("audience".to_string(), audience.to_string()),
        ("resource".to_string(), resource.to_string()),
    ];
    if let Some(scope) = scope {
        form.push(("scope".into(), scope.to_string()));
    }
    let url = checked_url(&idp.token_url, "oauth.idp.token_url")?;
    // The IdP's own client; a secret goes in the body, a key isn't offered here.
    let mut idp_form = form;
    idp_form.push(("client_id".into(), idp.client.id.clone()));
    if let Proof::Secret(secret) = &idp.client.proof {
        idp_form.push(("client_secret".into(), secret.clone()));
    }
    let result = post_form(&url, &idp_form, None).await.context("the identity provider refused the token exchange")?;
    ensure!(result["issued_token_type"] == ID_JAG, "the identity provider didn't return an ID-JAG (issued_token_type)");
    result["access_token"].as_str().filter(|s| !s.is_empty()).map(String::from).context("the identity provider returned no ID-JAG")
}

struct Found {
    resource: String,
    issuer: String,
    meta: Value,
}

/// The protected resource's authorization server and its metadata. For the enterprise grant, the
/// first of the resource's authorization servers that lists the ID-JAG profile.
async fn discover(resource_url: &str, grant: &Grant) -> Result<Found> {
    let url = checked_url(resource_url, "the server's url")?;
    let prm = protected_resource(&url).await?;
    let resource = prm["resource"].as_str().unwrap_or(resource_url).to_string();
    ensure!(resource_matches(&resource, resource_url), "the server's metadata names another resource ({resource}); refusing");
    let issuers: Vec<&str> = prm["authorization_servers"].as_array().map(|a| a.iter().filter_map(Value::as_str).take(5).collect()).unwrap_or_default();
    ensure!(!issuers.is_empty(), "the server's metadata names no authorization server");
    let mut last = None;
    for issuer in issuers {
        let meta = match authorization_server(issuer).await {
            Ok(meta) => meta,
            Err(e) => {
                last = Some(e);
                continue;
            }
        };
        match grant {
            Grant::ClientCredentials { client, .. } => {
                if let Err(e) = check_methods(&meta, client) {
                    last = Some(e);
                    continue;
                }
                let granted = meta["grant_types_supported"].as_array().is_none_or(|g| g.iter().any(|v| v == "client_credentials"));
                if !granted {
                    last = Some(anyhow!("the authorization server doesn't list the client_credentials grant"));
                    continue;
                }
            }
            Grant::Enterprise { client, .. } => {
                if !meta["authorization_grant_profiles_supported"].as_array().is_some_and(|p| p.iter().any(|v| v == ID_JAG_PROFILE)) {
                    last = Some(anyhow!("the authorization server doesn't advertise enterprise-managed authorization ({ID_JAG_PROFILE} in authorization_grant_profiles_supported)"));
                    continue;
                }
                if let Err(e) = check_methods(&meta, client) {
                    last = Some(e);
                    continue;
                }
            }
        }
        return Ok(Found { resource, issuer: issuer.to_string(), meta });
    }
    Err(last.unwrap_or_else(|| anyhow!("no usable authorization server")))
}

/// The metadata must list a method this client can use, and for a key, the algorithm. A list
/// that's absent says nothing, and is tried.
fn check_methods(meta: &Value, client: &Client) -> Result<()> {
    let listed = |field: &str, wanted: &[&str]| -> bool { meta[field].as_array().is_none_or(|m| m.iter().filter_map(Value::as_str).any(|m| wanted.contains(&m))) };
    match &client.proof {
        Proof::None => ensure!(listed("token_endpoint_auth_methods_supported", &["none"]), "the authorization server doesn't accept a client without credentials"),
        Proof::Secret(_) => ensure!(listed("token_endpoint_auth_methods_supported", &["client_secret_post", "client_secret_basic"]), "the authorization server accepts neither client_secret_post nor client_secret_basic"),
        Proof::Key { alg, .. } => {
            ensure!(listed("token_endpoint_auth_methods_supported", &["private_key_jwt"]), "the authorization server doesn't accept private_key_jwt");
            ensure!(listed("token_endpoint_auth_signing_alg_values_supported", &[alg.name()]), "the authorization server doesn't accept {} client assertions", alg.name());
        }
    }
    Ok(())
}

/// POST to the token endpoint as `client`: the form plus its proof.
async fn token_request(url: &reqwest::Url, issuer: &str, meta: &Value, client: &Client, mut form: Vec<(String, String)>) -> Result<Value> {
    let mut basic = None;
    match &client.proof {
        Proof::None => form.push(("client_id".into(), client.id.clone())),
        Proof::Secret(secret) => {
            // The body, as the extension's example has it, unless only HTTP Basic is offered.
            let methods: Vec<&str> = meta["token_endpoint_auth_methods_supported"].as_array().map(|m| m.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
            if methods.contains(&"client_secret_basic") && !methods.contains(&"client_secret_post") {
                basic = Some((client.id.clone(), secret.clone()));
            } else {
                form.push(("client_id".into(), client.id.clone()));
                form.push(("client_secret".into(), secret.clone()));
            }
        }
        Proof::Key { key, alg, kid } => {
            let pem = match key {
                Key::Inline(pem) => pem.clone(),
                Key::File(path) => read_private(path, 16 * 1024).context("the private key file couldn't be read")?,
            };
            let assertion = client_assertion(&pem, *alg, kid.as_deref(), &client.id, issuer)?;
            form.push(("client_assertion_type".into(), ASSERTION_TYPE.into()));
            form.push(("client_assertion".into(), assertion));
        }
    }
    post_form(url, &form, basic.as_ref().map(|(i, s)| (i.as_str(), s.as_str()))).await
}

/// An RFC 7523 client assertion (§2.2): `iss` and `sub` the client, `aud` the issuer alone
/// (RFC 10070), a minute to live, a fresh `jti`.
fn client_assertion(pem: &str, alg: Alg, kid: Option<&str>, client_id: &str, issuer: &str) -> Result<String> {
    let now = auth::now();
    let mut header = json!({ "alg": alg.name(), "typ": "JWT" });
    if let Some(kid) = kid {
        header["kid"] = json!(kid);
    }
    let claims = json!({ "iss": client_id, "sub": client_id, "aud": issuer, "iat": now, "exp": now + 60, "jti": uuid::Uuid::new_v4().to_string() });
    let signing_input = format!("{}.{}", URL_SAFE_NO_PAD.encode(serde_json::to_vec(&header)?), URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims)?));
    let signature = sign(pem, alg, signing_input.as_bytes())?;
    Ok(format!("{signing_input}.{}", URL_SAFE_NO_PAD.encode(signature)))
}

/// The DER of a PEM private key, and its label (`PRIVATE KEY` is PKCS#8, `RSA PRIVATE KEY` PKCS#1).
fn pem_der(pem: &str) -> Result<(String, Vec<u8>)> {
    let mut lines = pem.lines().map(str::trim).filter(|l| !l.is_empty());
    let begin = lines.next().and_then(|l| l.strip_prefix("-----BEGIN ")).and_then(|l| l.strip_suffix("-----")).context("the private key isn't a PEM block")?;
    ensure!(!begin.contains("ENCRYPTED"), "the private key is encrypted; give it unencrypted (the file's mode is the protection)");
    ensure!(begin != "EC PRIVATE KEY", "the key is in SEC1 form; convert it: openssl pkcs8 -topk8 -nocrypt -in key.pem");
    ensure!(begin == "PRIVATE KEY" || begin == "RSA PRIVATE KEY", "the private key must be a PKCS#8 (PRIVATE KEY) or PKCS#1 (RSA PRIVATE KEY) PEM");
    let mut body = String::new();
    for line in lines {
        if line.starts_with("-----END ") {
            break;
        }
        body.push_str(line);
    }
    Ok((begin.to_string(), STANDARD.decode(body).context("the private key isn't valid base64")?))
}

fn sign(pem: &str, alg: Alg, message: &[u8]) -> Result<Vec<u8>> {
    let (label, der) = pem_der(pem)?;
    let rng = SystemRandom::new();
    match alg {
        Alg::Es256 | Alg::Es384 => {
            ensure!(label == "PRIVATE KEY", "an ES key must be PKCS#8");
            let which = if alg == Alg::Es256 { &signature::ECDSA_P256_SHA256_FIXED_SIGNING } else { &signature::ECDSA_P384_SHA384_FIXED_SIGNING };
            let key = EcdsaKeyPair::from_pkcs8(which, &der, &rng).map_err(|e| anyhow!("the private key isn't a usable {} key: {e}", alg.name()))?;
            Ok(key.sign(&rng, message).map_err(|_| anyhow!("signing failed"))?.as_ref().to_vec())
        }
        Alg::Rs256 | Alg::Rs384 | Alg::Rs512 => {
            let key = if label == "RSA PRIVATE KEY" { RsaKeyPair::from_der(&der) } else { RsaKeyPair::from_pkcs8(&der) }
                .map_err(|e| anyhow!("the private key isn't a usable RSA key: {e}"))?;
            let padding: &'static dyn signature::RsaEncoding = match alg {
                Alg::Rs256 => &signature::RSA_PKCS1_SHA256,
                Alg::Rs384 => &signature::RSA_PKCS1_SHA384,
                _ => &signature::RSA_PKCS1_SHA512,
            };
            let mut out = vec![0; key.public().modulus_len()];
            key.sign(padding, &rng, message, &mut out).map_err(|_| anyhow!("signing failed"))?;
            Ok(out)
        }
    }
}

/// A secret file's text: a regular file the kernel's user can read, not a link, small.
fn read_private(path: &std::path::Path, limit: u64) -> Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= limit, "not a regular file of at most {limit} bytes");
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).timeout(Duration::from_secs(30)).build()?)
}

/// A form POST that expects JSON: an error carries only the endpoint's OAuth `error` code.
async fn post_form(url: &reqwest::Url, form: &[(String, String)], basic: Option<(&str, &str)>) -> Result<Value> {
    let mut request = http()?.post(url.clone()).header("Accept", "application/json").form(form);
    if let Some((id, secret)) = basic {
        request = request.basic_auth(id, Some(secret));
    }
    let response = request.send().await.map_err(|_| anyhow!("{} could not be reached", url.host_str().unwrap_or("the token endpoint")))?;
    let status = response.status();
    let body = auth::read_json(response).await.ok();
    if !status.is_success() {
        let code = body.as_ref().and_then(|b| b["error"].as_str()).filter(|c| !c.is_empty() && c.len() <= 40 && c.chars().all(|ch| ch.is_ascii_alphanumeric() || "_.-".contains(ch)));
        bail!("{} answered HTTP {status}{}", url.host_str().unwrap_or("the token endpoint"), code.map(|c| format!(" ({c})")).unwrap_or_default());
    }
    body.context("the token endpoint's answer isn't JSON")
}

async fn get_json(url: &reqwest::Url) -> Result<Option<Value>> {
    let response = http()?.get(url.clone()).header("Accept", "application/json").send().await.map_err(|_| anyhow!("couldn't reach {}", url.host_str().unwrap_or("")))?;
    if !response.status().is_success() {
        return Ok(None);
    }
    Ok(auth::read_json(response).await.ok())
}

fn challenge_param(header: &str, key: &str) -> Option<String> {
    let at = header.find(&format!("{key}=\""))? + key.len() + 2;
    let end = header[at..].find('"')?;
    Some(header[at..at + end].to_string())
}

/// `{origin}/.well-known/{name}{path}`, then at the root.
fn well_known(url: &reqwest::Url, name: &str) -> Vec<reqwest::Url> {
    let path = url.path().trim_end_matches('/');
    let mut out = Vec::new();
    for p in [path, ""] {
        if let Ok(u) = url.join(&format!("/.well-known/{name}{p}")) {
            if !out.contains(&u) {
                out.push(u);
            }
        }
    }
    out
}

/// The server's protected resource metadata: where its 401 points, else the well-known path.
async fn protected_resource(server: &reqwest::Url) -> Result<Value> {
    let mut candidates = Vec::new();
    // An unauthenticated request, for the challenge's `resource_metadata`.
    if let Ok(response) = http()?.post(server.clone()).header("Accept", "application/json, text/event-stream").json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "server/discover" })).send().await {
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            let header = response.headers().get_all("www-authenticate").iter().filter_map(|v| v.to_str().ok()).collect::<Vec<_>>().join(", ");
            if let Some(u) = challenge_param(&header, "resource_metadata") {
                candidates.push(checked_url(&u, "resource_metadata")?);
            }
        }
    }
    candidates.extend(well_known(server, "oauth-protected-resource"));
    for url in candidates {
        if let Some(meta) = get_json(&url).await? {
            return Ok(meta);
        }
    }
    bail!("the server didn't say where to get a token (no protected resource metadata)")
}

fn resource_matches(resource: &str, server: &str) -> bool {
    let (r, s) = (resource.trim_end_matches('/'), server.trim_end_matches('/'));
    s == r || s.starts_with(&format!("{r}/"))
}

/// The authorization server's metadata (RFC 8414, then OpenID), which must name this issuer and a
/// token endpoint.
async fn authorization_server(issuer: &str) -> Result<Value> {
    let url = checked_url(issuer, "the authorization server")?;
    let mut candidates = well_known(&url, "oauth-authorization-server");
    candidates.extend(well_known(&url, "openid-configuration"));
    if let Ok(u) = reqwest::Url::parse(&format!("{}/.well-known/openid-configuration", issuer.trim_end_matches('/'))) {
        if !candidates.contains(&u) {
            candidates.push(u);
        }
    }
    for candidate in candidates {
        let Some(meta) = get_json(&candidate).await? else { continue };
        ensure!(meta["issuer"].as_str().map(|i| i.trim_end_matches('/')) == Some(issuer.trim_end_matches('/')), "the authorization server's metadata names another issuer");
        checked_url(meta["token_endpoint"].as_str().unwrap_or(""), "token_endpoint")?;
        return Ok(meta);
    }
    bail!("no metadata found for the authorization server {}", url.host_str().unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::routing::{get, post};
    use axum::{Form, Json, Router};
    use ring::signature::KeyPair;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex as StdMutex};

    type Seen = Arc<StdMutex<Vec<(String, HashMap<String, String>)>>>;

    fn pem(label: &str, der: &[u8]) -> String {
        format!("-----BEGIN {label}-----\n{}\n-----END {label}-----\n", STANDARD.encode(der).as_bytes().chunks(64).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("\n"))
    }

    fn expand(s: &str) -> String { s.to_string() }

    /// One server playing the resource, its authorization server and an IdP; `methods` and
    /// `profiles` are what its metadata lists. Returns its address and what its token endpoints saw.
    async fn serve(methods: Value, profiles: Value) -> (String, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen: Seen = Default::default();
        let meta = json!({ "issuer": base, "token_endpoint": format!("{base}/token"), "token_endpoint_auth_methods_supported": methods,
            "token_endpoint_auth_signing_alg_values_supported": ["ES256", "RS256"], "authorization_grant_profiles_supported": profiles });
        let prm = json!({ "resource": format!("{base}/mcp"), "authorization_servers": [base.clone()] });
        let app = Router::new()
            .route("/.well-known/oauth-protected-resource/mcp", get({ let p = prm.clone(); move || async move { Json(p) } }))
            .route("/.well-known/oauth-authorization-server", get({ let m = meta.clone(); move || async move { Json(m) } }))
            .route("/token", post(|State(seen): State<Seen>, headers: axum::http::HeaderMap, Form(form): Form<HashMap<String, String>>| async move {
                let auth = headers.get("authorization").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
                seen.lock().unwrap().push((auth, form.clone()));
                if form.get("grant_type").map(String::as_str) == Some("urn:ietf:params:oauth:grant-type:token-exchange") {
                    return Json(json!({ "issued_token_type": ID_JAG, "access_token": "the-jag", "token_type": "N_A", "expires_in": 300 }));
                }
                Json(json!({ "access_token": "the-access-token", "token_type": "Bearer", "expires_in": 3600 }))
            }))
            .with_state(seen.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, seen)
    }

    #[tokio::test]
    async fn client_secret_goes_in_the_body_and_the_token_is_kept_until_it_ends() {
        let (base, seen) = serve(json!(["client_secret_post"]), json!([])).await;
        let grant = parse(&json!({ "grant": "client_credentials", "client_id": "zen", "client_secret": "s3cret", "scope": "read" }), &expand).unwrap().unwrap();
        let state = Mutex::new(None);
        let resource = format!("{base}/mcp");
        assert_eq!(bearer(&grant, "acme", &resource, &state).await.unwrap(), "the-access-token");
        assert_eq!(bearer(&grant, "acme", &resource, &state).await.unwrap(), "the-access-token");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "the second call used the held token");
        let form = &seen[0].1;
        assert_eq!((form["grant_type"].as_str(), form["client_id"].as_str(), form["client_secret"].as_str()), ("client_credentials", "zen", "s3cret"));
        assert_eq!((form["resource"].as_str(), form["scope"].as_str()), (resource.as_str(), "read"));
        assert!(seen[0].0.is_empty(), "no Basic header when the body carries it");
    }

    #[tokio::test]
    async fn a_server_that_lists_only_basic_gets_basic() {
        let (base, seen) = serve(json!(["client_secret_basic"]), json!([])).await;
        let grant = parse(&json!({ "grant": "client_credentials", "client_id": "zen", "client_secret": "s3cret" }), &expand).unwrap().unwrap();
        bearer(&grant, "acme", &format!("{base}/mcp"), &Mutex::new(None)).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].0, format!("Basic {}", STANDARD.encode("zen:s3cret")));
        assert!(!seen[0].1.contains_key("client_secret"));
    }

    #[tokio::test]
    async fn a_server_that_doesnt_list_our_method_is_refused_before_any_secret_is_sent() {
        let (base, seen) = serve(json!(["private_key_jwt"]), json!([])).await;
        let grant = parse(&json!({ "grant": "client_credentials", "client_id": "zen", "client_secret": "s3cret" }), &expand).unwrap().unwrap();
        let error = format!("{:#}", bearer(&grant, "acme", &format!("{base}/mcp"), &Mutex::new(None)).await.unwrap_err());
        assert!(error.contains("neither client_secret_post nor client_secret_basic"), "{error}");
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_signed_assertion_names_the_client_and_the_issuer_and_verifies() {
        let (base, seen) = serve(json!(["private_key_jwt"]), json!([])).await;
        let rng = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
        let public = EcdsaKeyPair::from_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, der.as_ref(), &rng).unwrap().public_key().as_ref().to_vec();
        let dir = std::env::temp_dir().join(format!("zen-ext-auth-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let key_file = dir.join("key.pem");
        std::fs::write(&key_file, pem("PRIVATE KEY", der.as_ref())).unwrap();
        let grant = parse(&json!({ "grant": "client_credentials", "client_id": "zen", "signing_alg": "ES256", "key_id": "k1", "private_key_file": key_file.to_str().unwrap() }), &expand).unwrap().unwrap();
        bearer(&grant, "acme", &format!("{base}/mcp"), &Mutex::new(None)).await.unwrap();
        let form = seen.lock().unwrap()[0].1.clone();
        assert_eq!(form["client_assertion_type"], ASSERTION_TYPE);
        assert!(!form.contains_key("client_id") && !form.contains_key("client_secret"));
        let jwt = &form["client_assertion"];
        let parts: Vec<&str> = jwt.split('.').collect();
        let decode = |p: &str| serde_json::from_slice::<Value>(&URL_SAFE_NO_PAD.decode(p).unwrap()).unwrap();
        assert_eq!((decode(parts[0])["alg"].clone(), decode(parts[0])["kid"].clone()), (json!("ES256"), json!("k1")));
        let claims = decode(parts[1]);
        assert_eq!((claims["iss"].clone(), claims["sub"].clone(), claims["aud"].clone()), (json!("zen"), json!("zen"), json!(base)));
        assert!(claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap() <= 60 && claims["jti"].as_str().is_some_and(|j| !j.is_empty()));
        let signed = format!("{}.{}", parts[0], parts[1]);
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, &public).verify(signed.as_bytes(), &URL_SAFE_NO_PAD.decode(parts[2]).unwrap()).expect("the signature verifies");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keys_are_checked_before_use() {
        assert!(pem_der("-----BEGIN EC PRIVATE KEY-----\nAA==\n-----END EC PRIVATE KEY-----").unwrap_err().to_string().contains("openssl pkcs8"));
        assert!(pem_der("-----BEGIN ENCRYPTED PRIVATE KEY-----\nAA==\n-----END ENCRYPTED PRIVATE KEY-----").unwrap_err().to_string().contains("encrypted"));
        assert!(pem_der("not a key").is_err());
        assert!(sign(&pem("PRIVATE KEY", b"junk"), Alg::Es256, b"x").is_err());
    }

    #[tokio::test]
    async fn enterprise_trades_the_assertion_for_an_id_jag_and_the_id_jag_for_a_token() {
        let (base, seen) = serve(json!(["client_secret_post"]), json!([ID_JAG_PROFILE])).await;
        let dir = std::env::temp_dir().join(format!("zen-ext-auth-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("id-token");
        std::fs::write(&file, "the-id-token\n").unwrap();
        let grant = parse(&json!({ "grant": "enterprise_managed", "client_id": "zen", "client_secret": "mcp-secret", "scope": "chat.read",
            "idp": { "token_url": format!("{base}/token"), "client_id": "zen-at-idp", "client_secret": "idp-secret" }, "identity_assertion_file": file.to_str().unwrap() }), &expand).unwrap().unwrap();
        assert_eq!(grant.extension(), ENTERPRISE_ID);
        let resource = format!("{base}/mcp");
        assert_eq!(bearer(&grant, "acme", &resource, &Mutex::new(None)).await.unwrap(), "the-access-token");
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2);
        let exchange = &seen[0].1;
        assert_eq!(exchange["grant_type"], "urn:ietf:params:oauth:grant-type:token-exchange");
        assert_eq!((exchange["requested_token_type"].as_str(), exchange["subject_token"].as_str(), exchange["subject_token_type"].as_str()), (ID_JAG, "the-id-token", ID_TOKEN));
        assert_eq!((exchange["audience"].as_str(), exchange["resource"].as_str()), (base.as_str(), resource.as_str()));
        assert_eq!((exchange["client_id"].as_str(), exchange["client_secret"].as_str()), ("zen-at-idp", "idp-secret"));
        let grant_request = &seen[1].1;
        assert_eq!(grant_request["grant_type"], "urn:ietf:params:oauth:grant-type:jwt-bearer");
        assert_eq!((grant_request["assertion"].as_str(), grant_request["client_id"].as_str(), grant_request["client_secret"].as_str()), ("the-jag", "zen", "mcp-secret"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn enterprise_needs_the_server_to_say_it_takes_id_jags_and_sends_no_assertion_otherwise() {
        let (base, seen) = serve(json!(["client_secret_post"]), json!([])).await;
        let grant = parse(&json!({ "grant": "enterprise_managed", "client_id": "zen", "idp": { "token_url": format!("{base}/token"), "client_id": "x" }, "identity_assertion": "tok" }), &expand).unwrap().unwrap();
        let error = format!("{:#}", bearer(&grant, "acme", &format!("{base}/mcp"), &Mutex::new(None)).await.unwrap_err());
        assert!(error.contains("authorization_grant_profiles_supported"), "{error}");
        assert!(seen.lock().unwrap().is_empty(), "the owner's assertion was not sent anywhere");
    }

    #[test]
    fn settings_are_checked_and_never_printed() {
        let bad = |v: Value| parse(&v, &expand).unwrap_err().to_string();
        assert!(bad(json!({ "grant": "client_credentials", "client_id": "a" })).contains("client_secret, or a private_key"));
        assert!(bad(json!({ "grant": "client_credentials", "client_id": "a", "client_secret": "s", "private_key": "k" })).contains("give one"));
        assert!(bad(json!({ "grant": "client_credentials", "client_id": "a", "client_secret": "s", "refresh_token": "r" })).contains("can't be combined"));
        assert!(bad(json!({ "grant": "magic", "client_id": "a" })).contains("isn't client_credentials"));
        assert!(bad(json!({ "grant": "enterprise_managed", "client_id": "a", "idp": { "token_url": "http://idp.example/token", "client_id": "b" }, "identity_assertion": "t" })).contains("HTTPS"));
        assert!(bad(json!({ "grant": "enterprise_managed", "client_id": "a", "idp": { "token_url": "https://idp.example/token", "client_id": "b" } })).contains("identity_assertion"));
        assert!(parse(&json!({ "client_id": "a" }), &expand).unwrap().is_none(), "no grant: ordinary settings");
        let grant = parse(&json!({ "grant": "client_credentials", "client_id": "a", "client_secret": "hunter2" }), &expand).unwrap().unwrap();
        assert!(!format!("{grant:?}").contains("hunter2"));
    }
}
