//! Interactive OAuth is only entered by `mcp login`. Ordinary startup can
//! use and refresh a grant, but never opens a browser or waits for input.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use axum::{Router, extract::Query, http::{HeaderMap, StatusCode}, routing::get};
use reqwest::{Client, Url};
use rmcp::transport::auth::{
    AuthClient, AuthError, AuthorizationManager, AuthorizationMetadata, AuthorizationRequest,
    AuthorizationSession, CredentialRefreshGuard, CredentialStore, StoredCredentials,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{net::TcpListener, sync::oneshot};

use super::{ServerConfig, Transport};
use crate::{extensions::plugins, settings::Settings, util};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum Config {
    Enabled(bool),
    Options(Options),
}

#[derive(Clone, Default, Debug, PartialEq, Deserialize, Serialize)]
pub(super) struct Options {
    #[serde(alias = "clientId")]
    client_id: Option<String>,
    #[serde(alias = "callbackPort")]
    callback_port: Option<u16>,
    #[serde(alias = "oauth_resource")]
    resource: Option<String>,
    #[serde(default)]
    scopes: Vec<String>,
}

impl ServerConfig {
    pub(super) fn options(&self) -> Result<Options> {
        let mut opts = match &self.oauth {
            Some(Config::Options(options)) => options.clone(),
            _ => Options::default(),
        };
        if let Some(resource) = &self.oauth_resource {
            opts.resource = Some(resource.clone());
        }
        opts.resource = opts.resource.as_deref().map(util::checked_env).transpose()?;
        opts.client_id = opts.client_id.as_deref().map(util::checked_env).transpose()?;
        opts.scopes.extend_from_slice(&self.scopes);
        opts.scopes.sort();
        opts.scopes.dedup();
        Ok(opts)
    }

    fn needs_login(&self) -> bool {
        matches!(self.oauth, Some(Config::Enabled(true) | Config::Options(_))) || self.oauth_resource.is_some()
    }
}

/// The key covers the *expanded* destination. A new server with a reused
/// display name must never receive a grant issued to the previous one.
fn path(home: &Path, name: &str, url: &str, opts: &Options) -> Result<PathBuf> {
    let hash = Sha256::digest(serde_json::to_vec(&(name, url, opts))?);
    Ok(home.join("oauth").join(format!("{hash:x}.json")))
}

#[derive(Serialize, Deserialize, Clone)]
struct Grant {
    generation: String,
    metadata: AuthorizationMetadata,
    resource: String,
    credentials: StoredCredentials,
}

fn read(path: &Path) -> Result<Option<Grant>> {
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).context("reading saved OAuth login"),
    };
    Ok(Some(serde_json::from_slice(&data).context("invalid saved OAuth login")?))
}

fn forget(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

struct Store {
    path: PathBuf,
    generation: String,
}

fn store_error(error: impl std::fmt::Display) -> AuthError {
    AuthError::CredentialStoreError(error.to_string())
}

impl Store {
    fn current(&self) -> Result<Option<Grant>, AuthError> {
        Ok(read(&self.path).map_err(store_error)?.filter(|g| g.generation == self.generation))
    }
}

#[async_trait]
impl CredentialStore for Store {
    async fn load(&self) -> Result<Option<StoredCredentials>, AuthError> {
        Ok(self.current()?.map(|grant| grant.credentials))
    }

    async fn save(&self, credentials: StoredCredentials) -> Result<(), AuthError> {
        let mut grant = self.current()?.ok_or(AuthError::AuthorizationRequired)?;
        grant.credentials = credentials;
        util::atomic_write(&self.path, &serde_json::to_vec(&grant).map_err(store_error)?, None).map_err(store_error)
    }

    async fn clear(&self) -> Result<(), AuthError> {
        if self.current()?.is_some() {
            forget(&self.path).map_err(store_error)?;
        }
        Ok(())
    }

    async fn acquire_refresh_guard(&self) -> Result<Option<CredentialRefreshGuard>, AuthError> {
        let path = self.path.clone();
        let file = tokio::task::spawn_blocking(move || util::file_lock(&path)).await
            .map_err(store_error)?.map_err(store_error)?;
        Ok(Some(CredentialRefreshGuard::new(file)))
    }
}

fn endpoint(value: &str) -> Result<Url> {
    let url = Url::parse(value).context("invalid OAuth URL")?;
    let local = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    ensure!(url.host().is_some() && url.username().is_empty() && url.password().is_none()
        && url.fragment().is_none() && (url.scheme() == "https" || (url.scheme() == "http" && local)),
        "OAuth requires HTTPS (or HTTP on loopback) and a URL without user information or a fragment");
    Ok(url)
}

pub(super) async fn client(
    name: &str, url: &str, config: &ServerConfig, http: Client, custom_auth: bool,
) -> Result<Option<AuthClient<Client>>> {
    if custom_auth || matches!(config.oauth, Some(Config::Enabled(false))) {
        return Ok(None);
    }
    let Some(home) = util::harness_home() else {
        ensure!(!config.needs_login(), "OAuth needs a home directory");
        return Ok(None);
    };
    let path = path(&home, name, url, &config.options()?)?;
    let Some(grant) = read(&path)? else {
        ensure!(!config.needs_login(), "sign-in required; run `harness mcp login {name}`");
        return Ok(None);
    };
    endpoint(url)?;
    // Keep the token endpoint and resource chosen at login. Refresh must
    // never send a token to an endpoint supplied by later discovery.
    let mut manager = AuthorizationManager::new(endpoint(&grant.resource)?).await?;
    endpoint(&grant.metadata.token_endpoint)?;
    manager.set_metadata(grant.metadata);
    manager.set_credential_store(Store { path, generation: grant.generation });
    ensure!(manager.initialize_from_store().await?, "sign-in required; run `harness mcp login {name}`");
    Ok(Some(AuthClient::new(http, manager)))
}

pub async fn manage(args: &[String], settings: &Settings, dirs: &[PathBuf]) -> Result<()> {
    const USAGE: &str = "Usage: harness mcp login|logout|status <server> [--plugin-dir DIR]\n\
        Use the full server name, e.g. plugin:calendar:api. Login prints a URL to open in your browser.";
    let [action, name] = args else {
        if args.is_empty() || matches!(args[0].as_str(), "help" | "--help" | "-h") {
            println!("{USAGE}");
            return Ok(());
        }
        bail!("{USAGE}");
    };
    ensure!(matches!(action.as_str(), "login" | "logout" | "status"), "{USAGE}");
    let config = match settings.mcp_servers.get(name) {
        Some(config) => config.clone(),
        None => {
            let mut loaded = tokio::task::block_in_place(|| plugins::load(settings, dirs));
            for warning in &loaded.warnings {
                eprintln!("{warning}");
            }
            loaded.mcp_servers.remove(name).with_context(|| format!("unknown MCP server `{name}`"))?
        }
    };
    let Transport::Http { url, headers } = config.transport()? else { bail!("OAuth needs an HTTP MCP server") };
    let opts = config.options()?;
    let path = path(&util::harness_home().context("no home directory")?, name, &url, &opts)?;
    match action.as_str() {
        "login" => {
            ensure!(!matches!(config.oauth, Some(Config::Enabled(false))), "OAuth disabled for this server");
            ensure!(!headers.keys().any(|k| k.eq_ignore_ascii_case("Authorization")) && config.headers_helper.is_none(),
                "remove the configured Authorization header or headersHelper before signing in");
            let grant = login(&url, opts, |url| eprintln!("Open this URL to sign in to {name}:\n{url}")).await?;
            let _guard = util::file_lock(&path)?;
            util::atomic_write(&path, &serde_json::to_vec(&grant)?, None)?;
            println!("Signed in to {name}.");
        }
        "logout" => {
            let _guard = util::file_lock(&path)?;
            forget(&path)?;
            println!("Removed the local login for {name}.");
        }
        _ => println!("{name}: {}", if read(&path)?.is_some() { "saved login" } else { "no saved login" }),
    }
    Ok(())
}

async fn login(url: &str, opts: Options, show: impl FnOnce(&str)) -> Result<Grant> {
    let server = endpoint(url)?;
    let mut manager = AuthorizationManager::new(server.clone()).await?;
    let http = Client::builder().timeout(Duration::from_secs(10)).redirect(reqwest::redirect::Policy::none()).build()?;
    let response = http.get(server).header("Accept", "text/event-stream").send().await.ok();
    let challenge = response.as_ref().and_then(|r| r.headers().get("www-authenticate")).and_then(|h| h.to_str().ok());
    let resolution = manager.resolve_metadata_from_challenge(challenge).await.context("discovering OAuth endpoints")?;
    ensure!(resolution.source.is_discovered(), "server did not publish OAuth metadata");
    let metadata = resolution.metadata;
    endpoint(&metadata.authorization_endpoint)?;
    endpoint(&metadata.token_endpoint)?;
    if let Some(url) = &metadata.registration_endpoint {
        endpoint(url)?;
    }
    if let Some(resource) = &opts.resource {
        let scopes = if opts.scopes.is_empty() { manager.select_scopes(None, &[]) } else { opts.scopes.clone() };
        manager = AuthorizationManager::new(endpoint(resource)?).await?;
        return authorize(manager, metadata, Options { scopes, ..opts }, show).await;
    }
    authorize(manager, metadata, opts, show).await
}

async fn authorize(
    mut manager: AuthorizationManager, metadata: AuthorizationMetadata, opts: Options, show: impl FnOnce(&str),
) -> Result<Grant> {
    manager.set_metadata(metadata.clone());
    let listener = TcpListener::bind(("127.0.0.1", opts.callback_port.unwrap_or(0))).await.context("binding OAuth callback")?;
    let redirect = format!("http://{}/callback", listener.local_addr()?);
    let mut request = AuthorizationRequest::new(&redirect).with_client_name("Harness").with_scopes(opts.scopes);
    if let Some(client_id) = opts.client_id {
        request = request.with_preregistered_client(client_id);
    } else {
        ensure!(metadata.registration_endpoint.is_some(), "server requires a pre-registered oauth.clientId");
    }
    let session = AuthorizationSession::new(manager, request).await.map_err(|(_, e)| match e {
        AuthError::PkceUnsupported => anyhow!("server does not support S256 PKCE"),
        _ => anyhow!("OAuth client registration failed; check the server or configure oauth.clientId"),
    })?;
    let auth = Url::parse(session.get_authorization_url())?;
    let param = |key: &str| auth.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.into_owned());
    let state = param("state").context("no OAuth state")?;
    let resource = param("resource").context("no OAuth resource")?;
    endpoint(&resource)?;
    show(auth.as_str());
    let params = callback(listener, &state).await?;
    let code = params.get("code").context("sign-in denied by the authorization server")?;
    session.handle_callback_with_issuer(code, &state, params.get("iss").map(String::as_str)).await
        .map_err(|_| anyhow!("OAuth code exchange failed; check the issuer and client registration"))?;
    let (client_id, token) = session.get_credentials().await?;
    let received = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_secs();
    let scopes = session.auth_manager.get_current_scopes().await;
    let credentials = StoredCredentials::new(client_id, token, scopes, Some(received)).with_issuer(metadata.issuer.clone());
    Ok(Grant { generation: util::random_token(), metadata, resource, credentials })
}

async fn callback(listener: TcpListener, state: &str) -> Result<HashMap<String, String>> {
    let host = listener.local_addr()?.to_string();
    let state = state.to_owned();
    let (tx, rx) = oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(tx)));
    let app = Router::new().route("/callback", get(move |headers: HeaderMap, Query(query): Query<HashMap<String, String>>| async move {
        if headers.get("host").and_then(|h| h.to_str().ok()) != Some(&host)
            || query.get("state") != Some(&state) || (!query.contains_key("code") && !query.contains_key("error"))
        {
            return (StatusCode::BAD_REQUEST, "Invalid callback.");
        }
        if let Some(tx) = sender.lock().unwrap().take() {
            let _ = tx.send(query);
        }
        (StatusCode::OK, "Return to Harness to check the result. You can close this tab.")
    }));
    let (stop, stopped) = oneshot::channel();
    let server = axum::serve(listener, app).with_graceful_shutdown(async { let _ = stopped.await; });
    let wait = async {
        let params = rx.await?;
        let _ = stop.send(());
        Ok::<_, anyhow::Error>(params)
    };
    // Bound graceful shutdown too: a stray idle connection must not hold
    // up a successful login. Dropping this future closes the listener.
    let mut server = std::pin::pin!(std::future::IntoFuture::into_future(server));
    let params = tokio::select! {
        result = &mut server => { result?; bail!("callback listener stopped"); }
        result = tokio::time::timeout(Duration::from_secs(300), wait) => result.context("sign-in timed out")??,
    };
    let _ = tokio::time::timeout(Duration::from_secs(1), server).await;
    Ok(params)
}
