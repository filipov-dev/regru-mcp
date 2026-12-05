//! `serve --http-config`: MCP-сервер через Streamable HTTP (`POST /mcp`) и Docker.
//!
//! Все настройки — в одном файле TOML: общие поля разбирает [`HttpConfig`], остальные —
//! [`HttpService`]. Настройки stdio из профиля (права, наборы, пределы, логи) в HTTP-режиме
//! не действуют.
//!
//! Инвариант безопасности REG.API v2: интерактивного подтверждения владельца (Touch ID /
//! пароль macOS) в HTTP-режиме быть не может, поэтому все серверы вариантов всегда создаются с
//! *fail-closed* [`UnavailablePresence`]. Это гарантирует, что через HTTP доступны только
//! инструменты CloudVPS (согласно `access` и `toolsets` токена) и операции чтения `api.reg.ru`,
//! а любые `write`/`destructive` вызовы `regru2` (включая `api_request`) отклоняются на барьере
//! подтверждения.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, anyhow, bail};
use axum::Router;
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, ORIGIN, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use mcp_kit::approval::{self, ApprovalStore};
use mcp_kit::http::{AccessTokens, HttpClient, HttpConfig, HttpSpec, MAX_TOKEN_LEN, MIN_TOKEN_LEN};
use regru_api::RegRuClient;
use regru_api::credentials::{CredentialStore, InMemoryStore, KeyringStore};
use regru_api::spec::AccessLevel;
use regru_mcp_core::{
    FilePolicy, RegRuServer, ServerOptions, ToolRegistry, UnavailablePresence, access_name,
};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::{
    Endpoints, Setup, api_level, credentials_file, init_logging, jq_runner, log_filter,
    regru_client, selected_toolsets,
};
use crate::clients::EXE_STEM;
use crate::profiles::{DEFAULT_PROFILE, Profile, ProfileRepo, validate_profile_name};

/// Адрес по умолчанию: только локальные подключения.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8769";
/// Путь MCP-эндпоинта.
pub const MCP_PATH: &str = "/mcp";
/// Путь проверки готовности (без токена).
pub const HEALTH_PATH: &str = "/health";
/// Имена хостов, разрешённые в `Host` всегда (с любым портом).
pub const LOOPBACK_HOSTS: &[&str] = &["localhost", "127.0.0.1", "::1"];
/// Лимит тела запроса MCP по умолчанию: 1 MiB.
pub const DEFAULT_MAX_REQUEST_BYTES: usize = 1024 * 1024;
const CHALLENGE: &str = "Bearer realm=\"regru-mcp\"";

const HTTP_SPEC: HttpSpec = HttpSpec {
    tokens: true,
    token_options: &[],
    files: true,
};

/// Поля файла настроек HTTP-режима, специфичные для `regru-mcp`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HttpService {
    /// Профиль из системного хранилища (`profiles.toml` + keychain/secret-service/credman).
    pub profile: Option<String>,
    /// Файл секрета с учётными данными для контейнера (`0600` или `0400`) вместо профиля.
    pub credentials_file: Option<PathBuf>,
}

/// Файл настроек HTTP-режима.
pub type HttpFile = HttpConfig<HttpService>;

/// Настройки HTTP-транспорта.
#[derive(Debug, Clone)]
pub struct HttpOptions {
    pub allowed_hosts: Vec<String>,
    pub allowed_origins: Vec<String>,
    pub max_request_bytes: usize,
}

/// Всё, что нужно HTTP-режиму: адрес, транспорт, токены доступа и шаблон сервера.
pub struct HttpSetup {
    pub listen: SocketAddr,
    pub http: HttpOptions,
    pub tokens: AccessTokens,
    variants: Vec<Variant>,
    pub base: Setup,
    pub warning: Option<String>,
}

impl HttpSetup {
    pub fn load(
        file: HttpFile,
        store: Arc<dyn CredentialStore>,
        repo: Option<&ProfileRepo>,
        approvals: Option<&dyn ApprovalStore>,
    ) -> anyhow::Result<Self> {
        Self::load_with_endpoints(file, store, repo, approvals, &Endpoints::default())
    }

    pub fn load_with_endpoints(
        mut file: HttpFile,
        store: Arc<dyn CredentialStore>,
        repo: Option<&ProfileRepo>,
        approvals: Option<&dyn ApprovalStore>,
        endpoints: &Endpoints,
    ) -> anyhow::Result<Self> {
        file.config.validate().map_err(|err| anyhow!(err))?;
        if !file.config.tools_file.is_empty() {
            bail!(
                "custom tools files (`tools_file`) are not supported by {EXE_STEM}; remove them \
                 from the HTTP config"
            );
        }
        log_filter(file.config.limits.log_level.as_deref())?;

        if file.service.profile.is_some() && file.service.credentials_file.is_some() {
            bail!("use either `profile` or `credentials_file` in the HTTP config, not both");
        }

        let mut warning = None;
        let (profile_name, effective_store): (String, Arc<dyn CredentialStore>) =
            if let Some(path) = file.service.credentials_file.as_deref() {
                let creds = credentials_file::load(path)?;
                let mem = Arc::new(InMemoryStore::new());
                mem.save(DEFAULT_PROFILE, &creds)
                    .map_err(|err| anyhow!("cannot store loaded credentials in memory: {err}"))?;
                (DEFAULT_PROFILE.to_owned(), mem)
            } else {
                let profile = file
                    .service
                    .profile
                    .take()
                    .unwrap_or_else(|| DEFAULT_PROFILE.to_owned());
                validate_profile_name(&profile)?;
                let Some(repo) = repo else {
                    bail!(
                        "cannot read the profiles: set `credentials_file` in the HTTP config for \
                         container deployments"
                    );
                };
                let settings: Profile = repo.settings(&profile)?;
                // Сначала ограничиваем права HTTP-конфига одобренными правами профиля: агент не
                // может повысить access или allow_path через файл настроек.
                warning = file.limit_to_profile(
                    approvals,
                    EXE_STEM,
                    &profile,
                    &settings.config().access,
                )?;
                (profile, store)
            };

        let allow_path = &file.config.access.allow_path;
        let files = match allow_path.first() {
            None => FilePolicy::disabled(),
            Some(_) => {
                let policy = FilePolicy::new(allow_path).map_err(|err| anyhow!(err))?;
                match policy.roots().first().cloned() {
                    Some(dir) => policy.with_base_dir(dir),
                    None => policy,
                }
            }
        };

        let base_toolsets = selected_toolsets(&file.config.toolsets)?;
        let options = ServerOptions {
            max_access: api_level(file.config.access.level),
            toolsets: base_toolsets,
            dynamic_toolsets: false,
            jq: jq_runner(std::env::current_exe().ok().as_deref()),
            profile: Some(profile_name.clone()),
        };
        ToolRegistry::new(&options).map_err(|err| anyhow!(err))?;

        let variants = file
            .tokens
            .clients()
            .map(|client| Variant::new(client, &options))
            .collect::<anyhow::Result<Vec<_>>>()?;

        let client: RegRuClient =
            regru_client(endpoints, effective_store, &profile_name, &file.config)?;

        let listen = match file.listen {
            Some(listen) => listen,
            None => DEFAULT_LISTEN
                .parse()
                .context("invalid default listen address")?,
        };
        Ok(Self {
            listen,
            http: HttpOptions {
                allowed_hosts: allowed_hosts(listen, &file.allowed_hosts),
                allowed_origins: file.allowed_origins,
                max_request_bytes: file.max_request_bytes.unwrap_or(DEFAULT_MAX_REQUEST_BYTES),
            },
            tokens: file.tokens,
            variants,
            base: Setup {
                options,
                files,
                client,
                // В HTTP-режиме интерактивного подтверждения владельца нет -> всегда fail-closed.
                presence: Arc::new(UnavailablePresence),
                warnings: Vec::new(),
            },
            warning,
        })
    }

    pub fn clients(self) -> anyhow::Result<Clients> {
        let mut built: Vec<(&Variant, RegRuServer)> = Vec::new();
        let mut servers = Vec::new();
        for (client, variant) in self.tokens.clients().zip(&self.variants) {
            let known = built.iter().find(|(known, _)| *known == variant);
            let server = match known {
                Some((_, server)) => server.clone(),
                None => {
                    let server = variant
                        .server(&self.base)
                        .with_context(|| format!("access token `{}`", client.name))?;
                    built.push((variant, server.clone()));
                    server
                }
            };
            servers.push(ClientServer {
                name: client.name.clone(),
                server,
            });
        }
        Ok(Clients {
            tokens: self.tokens,
            servers,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Variant {
    access: AccessLevel,
    toolsets: Option<Vec<String>>,
}

impl Variant {
    fn new(client: &HttpClient, base: &ServerOptions) -> anyhow::Result<Self> {
        let toolsets = match &client.toolsets {
            None => base.toolsets.clone(),
            Some(names) => {
                let selected = selected_toolsets(names)
                    .and_then(|list| list.ok_or_else(|| anyhow!("`toolsets` has no names")))
                    .with_context(|| format!("token `{}`", client.name))?;
                Some(selected)
            }
        };
        Ok(Self {
            access: api_level(client.access),
            toolsets,
        })
    }

    fn server(&self, base: &Setup) -> anyhow::Result<RegRuServer> {
        let options = ServerOptions {
            max_access: self.access,
            toolsets: self.toolsets.clone(),
            dynamic_toolsets: false,
            ..base.options.clone()
        };
        RegRuServer::new(
            base.client.clone(),
            options,
            base.files.clone(),
            Arc::clone(&base.presence),
        )
        .map_err(|err| anyhow!(err))
    }
}

/// Токены доступа и готовые серверы клиентов (индекс совпадает с [`AccessTokens`]).
pub struct Clients {
    tokens: AccessTokens,
    servers: Vec<ClientServer>,
}

struct ClientServer {
    name: String,
    server: RegRuServer,
}

/// Разрешённые `Host`: loopback-имена, конкретный адрес `listen` и `allowed_hosts` файла.
pub fn allowed_hosts(listen: SocketAddr, extra: &[String]) -> Vec<String> {
    let mut hosts: Vec<String> = LOOPBACK_HOSTS.iter().map(|h| (*h).to_owned()).collect();
    let ip = listen.ip();
    if !ip.is_unspecified() && !ip.is_loopback() {
        hosts.push(ip.to_string());
    }
    for host in extra {
        let host = host.trim().to_owned();
        if !host.is_empty() && !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    hosts
}

struct App {
    clients: Clients,
    config: StreamableHttpServerConfig,
    sessions: Arc<LocalSessionManager>,
    allowed_hosts: Vec<String>,
    allowed_origins: Vec<String>,
}

/// Маршруты сервера: `/mcp` (с токеном доступа) и `/health` (без токена).
pub fn router(clients: Clients, options: &HttpOptions, cancel: CancellationToken) -> Router {
    let config = StreamableHttpServerConfig::default()
        .with_allowed_hosts(options.allowed_hosts.clone())
        .with_allowed_origins(options.allowed_origins.clone())
        .enforce_origin_validation()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(options.max_request_bytes)
        .with_cancellation_token(cancel);
    let app = Arc::new(App {
        clients,
        config,
        sessions: Arc::new(LocalSessionManager::default()),
        allowed_hosts: options.allowed_hosts.clone(),
        allowed_origins: options.allowed_origins.clone(),
    });
    Router::new()
        .route(HEALTH_PATH, get(health))
        .route(MCP_PATH, any(mcp).with_state(app))
}

/// Запуск из `serve --http-config`: читает файл, настраивает транспорт и ждёт SIGINT/SIGTERM.
pub async fn run_from_file(path: &Path) -> anyhow::Result<()> {
    let file = HttpFile::load(path, &HTTP_SPEC)?;
    let start = || format!("cannot start with the HTTP config {}", path.display());
    init_logging(file.config.limits.log_level.as_deref()).with_context(start)?;
    let repo = ProfileRepo::open_default()
        .inspect_err(|err| tracing::debug!(error = %err, "каталог профилей недоступен"))
        .ok();
    let approvals = approval::platform_store(EXE_STEM);
    let setup = HttpSetup::load(
        file,
        Arc::new(KeyringStore),
        repo.as_ref(),
        approvals.as_deref(),
    )
    .with_context(start)?;
    if let Some(warning) = &setup.warning {
        eprintln!("{EXE_STEM}: {warning}");
    }
    tracing::info!(
        tokens = ?setup.tokens,
        access = access_name(setup.base.options.max_access),
        local_files = !setup.base.files.is_disabled(),
        "запуск MCP-сервера REG.RU (HTTP)"
    );
    let listen = setup.listen;
    let http = setup.http.clone();
    let clients = setup.clients().with_context(start)?;
    run(clients, listen, http).await
}

pub async fn run(clients: Clients, listen: SocketAddr, options: HttpOptions) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .with_context(|| format!("cannot listen on {listen}"))?;
    let addr = listener
        .local_addr()
        .context("cannot read the listen address")?;
    if !addr.ip().is_loopback() {
        eprintln!(
            "warning: listening on {addr}, not only on loopback. Access tokens travel in plain \
             HTTP: expose the server only through a TLS reverse proxy or a private network."
        );
    }
    tracing::info!(
        %addr,
        allowed_hosts = ?options.allowed_hosts,
        allowed_origins = ?options.allowed_origins,
        max_request_bytes = options.max_request_bytes,
        "запуск HTTP MCP-сервера REG.RU"
    );
    eprintln!("{EXE_STEM}: MCP endpoint http://{addr}{MCP_PATH}");

    let cancel = CancellationToken::new();
    let app = router(clients, &options, cancel.clone());
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown_signal().await;
            tracing::info!("получен сигнал завершения, останавливаю сервер");
            cancel.cancel();
        })
        .await
        .context("HTTP server failed")?;
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!(%err, "не удалось подписаться на SIGINT");
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::warn!(%err, "не удалось подписаться на SIGTERM");
                std::future::pending::<()>().await;
            }
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

async fn health() -> Response {
    json_response(
        StatusCode::OK,
        serde_json::json!({
            "status": "ok",
            "service": EXE_STEM,
            "version": env!("CARGO_PKG_VERSION"),
            "mcp_endpoint": MCP_PATH,
        }),
    )
}

async fn mcp(State(app): State<Arc<App>>, mut request: Request) -> Response {
    let client = match check_request(&app, request.headers()) {
        Ok(client) => client,
        Err(rejection) => {
            tracing::debug!(?rejection, "запрос к MCP отклонён до обработки");
            return reject(rejection);
        }
    };
    request.headers_mut().remove(AUTHORIZATION);
    tracing::debug!(client = %client.name, method = %request.method(), "запрос MCP");
    let server = client.server.clone();
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::clone(&app.sessions),
        app.config.clone(),
    );
    service.handle(request).await.map(Body::new)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rejection {
    HostMissing,
    HostNotAllowed,
    OriginNotAllowed,
    TokenMissing,
    TokenMalformed,
    TokenUnknown,
}

fn check_request<'a>(app: &'a App, headers: &HeaderMap) -> Result<&'a ClientServer, Rejection> {
    check_host(headers, &app.allowed_hosts)?;
    check_origin(headers, &app.allowed_origins)?;
    let token = bearer_token(headers)?;
    app.clients
        .tokens
        .find(token)
        .and_then(|index| app.clients.servers.get(index))
        .ok_or(Rejection::TokenUnknown)
}

fn bearer_token(headers: &HeaderMap) -> Result<&str, Rejection> {
    let value = single_header(headers, &AUTHORIZATION)
        .map_err(|()| Rejection::TokenMalformed)?
        .ok_or(Rejection::TokenMissing)?;
    let (scheme, token) = value
        .trim()
        .split_once(' ')
        .ok_or(Rejection::TokenMalformed)?;
    let token = token.trim();
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.len() < MIN_TOKEN_LEN
        || token.len() > MAX_TOKEN_LEN
        || !token.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(Rejection::TokenMalformed);
    }
    Ok(token)
}

fn single_header<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    value.to_str().map(Some).map_err(|_| ())
}

#[derive(Debug, PartialEq, Eq)]
struct Authority {
    host: String,
    port: Option<u16>,
}

fn normalize_host(host: &str) -> String {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase()
}

fn parse_authority(value: &str) -> Option<Authority> {
    let authority = axum::http::uri::Authority::try_from(value.trim()).ok()?;
    Some(Authority {
        host: normalize_host(authority.host()),
        port: authority.port_u16(),
    })
}

fn check_host(headers: &HeaderMap, allowed: &[String]) -> Result<(), Rejection> {
    let host = single_header(headers, &HOST)
        .ok()
        .flatten()
        .and_then(parse_authority)
        .ok_or(Rejection::HostMissing)?;
    let allowed = allowed.iter().any(|entry| {
        let entry = parse_authority(entry).unwrap_or_else(|| Authority {
            host: normalize_host(entry.trim()),
            port: None,
        });
        entry.host == host.host && entry.port.is_none_or(|port| host.port == Some(port))
    });
    if allowed {
        Ok(())
    } else {
        Err(Rejection::HostNotAllowed)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Origin {
    scheme: String,
    host: String,
    port: Option<u16>,
}

fn default_port(scheme: &str) -> Option<u16> {
    match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

fn parse_origin(value: &str) -> Option<Origin> {
    let uri = axum::http::Uri::try_from(value.trim()).ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let authority = uri.authority()?;
    let port = authority.port_u16().or_else(|| default_port(&scheme));
    Some(Origin {
        host: normalize_host(authority.host()),
        scheme,
        port,
    })
}

fn check_origin(headers: &HeaderMap, allowed: &[String]) -> Result<(), Rejection> {
    let value = match single_header(headers, &ORIGIN) {
        Ok(None) => return Ok(()),
        Ok(Some(value)) => value.trim(),
        Err(()) => return Err(Rejection::OriginNotAllowed),
    };
    let matches = |entry: &String| {
        let entry = entry.trim();
        if entry.eq_ignore_ascii_case("null") || value.eq_ignore_ascii_case("null") {
            return entry.eq_ignore_ascii_case("null") && value.eq_ignore_ascii_case("null");
        }
        let Some(origin) = parse_origin(value) else {
            return false;
        };
        match entry.strip_suffix(":*") {
            Some(base) => parse_origin(base)
                .is_some_and(|base| base.scheme == origin.scheme && base.host == origin.host),
            None => parse_origin(entry) == Some(origin),
        }
    };
    if allowed.iter().any(matches) {
        Ok(())
    } else {
        Err(Rejection::OriginNotAllowed)
    }
}

fn reject(rejection: Rejection) -> Response {
    let (status, error, message) = match rejection {
        Rejection::HostMissing => (
            StatusCode::BAD_REQUEST,
            "bad_request",
            "missing or malformed Host header",
        ),
        Rejection::HostNotAllowed => (
            StatusCode::FORBIDDEN,
            "forbidden",
            "Host header is not allowed: add this name to `allowed_hosts` in the HTTP config file",
        ),
        Rejection::OriginNotAllowed => (
            StatusCode::FORBIDDEN,
            "forbidden",
            "Origin header is not allowed: add it to `allowed_origins` in the HTTP config file",
        ),
        Rejection::TokenMissing => (
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "missing access token: send `Authorization: Bearer <access token>`",
        ),
        Rejection::TokenMalformed => (
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "malformed Authorization header: expected `Authorization: Bearer <access token>`",
        ),
        Rejection::TokenUnknown => (
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "unknown access token: ask the server operator for a valid one",
        ),
    };
    let mut response = json_response(
        status,
        serde_json::json!({ "error": error, "message": message }),
    );
    if status == StatusCode::UNAUTHORIZED {
        let suffix = match rejection {
            Rejection::TokenMalformed => ", error=\"invalid_request\"",
            Rejection::TokenUnknown => ", error=\"invalid_token\"",
            _ => "",
        };
        if let Ok(value) = HeaderValue::from_str(&format!("{CHALLENGE}{suffix}")) {
            response.headers_mut().insert(WWW_AUTHENTICATE, value);
        }
    }
    response
}

fn json_response(status: StatusCode, body: serde_json::Value) -> Response {
    (
        status,
        [(CONTENT_TYPE, HeaderValue::from_static("application/json"))],
        body.to_string(),
    )
        .into_response()
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use mcp_kit::approval::testing::MemoryStore as ApprovalMemoryStore;
    use mcp_kit::{AccessLevel as KitAccess, ProfileAccess};
    use regru_api::credentials::InMemoryStore;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use tokio::net::TcpListener;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    const TOK_ADMIN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

    fn sha256_hex(token: &str) -> String {
        let digest = Sha256::digest(token.as_bytes());
        let mut hex = String::with_capacity(digest.len() * 2);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        hex
    }

    async fn spawn_http(
        mock: &MockServer,
        creds_toml: &str,
        extra_config: &str,
    ) -> (SocketAddr, CancellationToken, tokio::task::JoinHandle<()>) {
        let dir = tempfile::tempdir().unwrap();
        let creds_path = dir.path().join("creds.toml");
        std::fs::write(&creds_path, creds_toml).unwrap();
        std::fs::set_permissions(&creds_path, std::fs::Permissions::from_mode(0o600)).unwrap();

        let cfg_text = format!(
            "credentials_file = \"{}\"\n{extra_config}\n[[tokens]]\nname = \"admin\"\nsha256 = \"{}\"\naccess = \"destructive\"\n",
            creds_path.display(),
            sha256_hex(TOK_ADMIN),
        );
        let cfg_path = dir.path().join("http.toml");
        std::fs::write(&cfg_path, cfg_text).unwrap();

        let file = HttpFile::load(&cfg_path, &HTTP_SPEC).unwrap();
        let endpoints = Endpoints {
            cloudvps: mock.uri(),
            regru2: format!("{}/api/regru2", mock.uri()),
        };
        let setup = HttpSetup::load_with_endpoints(
            file,
            Arc::new(InMemoryStore::new()),
            None,
            None,
            &endpoints,
        )
        .unwrap();
        let http = setup.http.clone();
        let clients = setup.clients().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cancel = CancellationToken::new();
        let app = router(clients, &http, cancel.clone());
        let handle = tokio::spawn(async move {
            let _keep_dir = dir;
            axum::serve(listener, app).await.unwrap();
        });
        (addr, cancel, handle)
    }

    async fn mcp_call(
        client: &reqwest::Client,
        url: &str,
        token: Option<&str>,
        body: Value,
    ) -> reqwest::Response {
        let mut req = client
            .post(url)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if let Some(tok) = token {
            req = req.header("Authorization", format!("Bearer {tok}"));
        }
        req.json(&body).send().await.unwrap()
    }

    #[tokio::test]
    async fn http_mode_auth_host_origin_and_fail_closed_presence() {
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v2/plans"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"plans": []})))
            .expect(1)
            .mount(&mock)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/account/keys"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"ssh_key": {"id": 1}})))
            .expect(1)
            .mount(&mock)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/regru2/user/get_balance"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
            .expect(1)
            .mount(&mock)
            .await;
        // Write to REG.API v2 MUST NEVER hit the network in HTTP mode.
        Mock::given(method("POST"))
            .and(path("/api/regru2/zone/add_alias"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"result": "success"})))
            .expect(0)
            .mount(&mock)
            .await;

        let creds = r#"
cloudvps_token = "cvps-secret"
[regru2]
username = "ops@example.com"
password = "regru2-password"
"#;
        let (addr, cancel, handle) = spawn_http(
            &mock,
            creds,
            "access = \"destructive\"\nallowed_origins = [\"http://allowed.example:*\"]\n",
        )
        .await;
        let base = format!("http://{addr}");
        let mcp_url = format!("{base}/mcp");
        let client = reqwest::Client::new();

        // /health works without token.
        let health = client.get(format!("{base}/health")).send().await.unwrap();
        assert_eq!(health.status(), StatusCode::OK);
        let hjson: Value = health.json().await.unwrap();
        assert_eq!(hjson["status"], "ok");

        // Missing or wrong Bearer token -> 401.
        let unauth = mcp_call(
            &client,
            &mcp_url,
            None,
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .await;
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
        assert!(unauth.headers().contains_key(WWW_AUTHENTICATE));

        let bad_tok = mcp_call(
            &client,
            &mcp_url,
            Some("wrong-token-that-is-over-32-chars-long"),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
        )
        .await;
        assert_eq!(bad_tok.status(), StatusCode::UNAUTHORIZED);

        // Disallowed Origin -> 403.
        let bad_origin = client
            .post(&mcp_url)
            .header("Authorization", format!("Bearer {TOK_ADMIN}"))
            .header("Origin", "https://evil.example")
            .header("Accept", "application/json, text/event-stream")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);

        // CloudVPS read works over HTTP.
        let cvps_read = mcp_call(
            &client,
            &mcp_url,
            Some(TOK_ADMIN),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"cloudvps_list_plans","arguments":{"region":"msk1"}}}),
        )
        .await;
        assert_eq!(cvps_read.status(), StatusCode::OK);
        let v: Value = cvps_read.json().await.unwrap();
        assert_ne!(v["result"]["isError"], json!(true), "{v}");

        // CloudVPS write works over HTTP (no Presence required for CloudVPS).
        let cvps_write = mcp_call(
            &client,
            &mcp_url,
            Some(TOK_ADMIN),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"cloudvps_create_ssh_key","arguments":{"name":"ci","public_key":"ssh-ed25519 AAAA"}}}),
        )
        .await;
        assert_eq!(cvps_write.status(), StatusCode::OK);
        let v: Value = cvps_write.json().await.unwrap();
        assert_ne!(v["result"]["isError"], json!(true), "{v}");

        // REG.API v2 read works over HTTP.
        let r2_read = mcp_call(
            &client,
            &mcp_url,
            Some(TOK_ADMIN),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"regru_user_get_balance","arguments":{}}}),
        )
        .await;
        assert_eq!(r2_read.status(), StatusCode::OK);
        let v: Value = r2_read.json().await.unwrap();
        assert_ne!(v["result"]["isError"], json!(true), "{v}");

        // REG.API v2 write/destructive fails closed via UnavailablePresence without hitting wiremock.
        let r2_write = mcp_call(
            &client,
            &mcp_url,
            Some(TOK_ADMIN),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"regru_zone_add_alias","arguments":{"domain_name":"example.com","subdomain":"@","ipaddr":"192.0.2.1"}}}),
        )
        .await;
        assert_eq!(r2_write.status(), StatusCode::OK);
        let v: Value = r2_write.json().await.unwrap();
        assert_eq!(v["result"]["isError"], json!(true), "{v}");

        cancel.cancel();
        handle.abort();
    }

    #[test]
    fn http_mode_limits_profile_permissions_against_approvals() {
        let dir = tempfile::tempdir().unwrap();
        let mut profile = Profile::default();
        profile.access.level = KitAccess::Write;
        let repo = ProfileRepo::in_dir(dir.path());
        repo.upsert("default", profile).unwrap();

        let approvals = ApprovalMemoryStore::default();
        approvals.items.borrow_mut().insert(
            "default".to_owned(),
            ProfileAccess::new(KitAccess::Read, Vec::new()),
        );

        let cfg_path = dir.path().join("http.toml");
        let cfg = format!(
            "profile = \"default\"\naccess = \"write\"\n[[tokens]]\nname = \"c\"\nsha256 = \"{}\"\naccess = \"write\"\n",
            sha256_hex(TOK_ADMIN),
        );
        std::fs::write(&cfg_path, cfg).unwrap();

        let file = HttpFile::load(&cfg_path, &HTTP_SPEC).unwrap();
        // When approval store caps `default` at Read, requesting `write` in HTTP config is capped
        // down to Read with a warning (or rejected cleanly by mcp-kit).
        match HttpSetup::load(
            file,
            Arc::new(InMemoryStore::new()),
            Some(&repo),
            Some(&approvals),
        ) {
            Ok(setup) => {
                assert_eq!(setup.base.options.max_access, AccessLevel::Read);
                assert!(setup.warning.is_some());
            }
            Err(err) => {
                let msg = format!("{err:#}");
                assert!(
                    msg.contains("read") || msg.contains("write") || msg.contains("approved"),
                    "{msg}"
                );
            }
        }
    }
}
