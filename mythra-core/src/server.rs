//! Montagem do servidor HTTP do Mythra Core Engine.
//!
//! Expõe a biblioteca `mythra-core` via REST JSON e o proxy de mídia/HLS.
//! [`build_router`] é compartilhado entre o servidor standalone
//! (`mythra_server`) e o servidor embutido no shell Tauri
//! ([`crate::start_embedded_server`]). O proxy é aberto e o CORS é permissivo
//! por design para uso em `localhost`/Tauri/WebView.
//!
//! ## Rotas
//!
//! | Método | Rota | Descrição |
//! |---|---|---|
//! | GET | `/` | Índice da API |
//! | GET | `/api/health` | Status e versão |
//! | GET | `/api/providers` | Provedores ativos (id, nome, `media_types`, `capabilities`) |
//! | GET | `/api/search?q=&type=&provider=&page=&limit=` | Busca agregada (timeout 3,5 s/provedor + cache LRU/TTL + filtro de provedor + paginação) |
//! | GET | `/api/discover?type=movie\|series\|anime&page=&limit=` | Catálogo de populares/em alta (TMDB discover, Cinemeta top, AniList trending) |
//! | GET | `/api/details/{provider}/{id}` | Detalhes de mídia |
//! | GET | `/api/sources/{provider}/{id}?preferred=` | Ponte Catálogo -> Stream (também em `/api/resolve/...`) |
//! | GET | `/api/episodes/{provider}/{media_id}` | Episódios/filme |
//! | GET | `/api/streams/{provider}/{episode_id}` | Fontes de vídeo |
//! | GET | `/api/progress` | Histórico + continuar consumindo |
//! | POST | `/api/progress` | Salvar progresso |
//! | DELETE | `/api/progress/{media_id}/{unit_id}` | Remover progresso |
//! | GET | `/api/favorites` | Listar favoritos |
//! | POST | `/api/favorites` | Salvar favorito |
//! | DELETE | `/api/favorites/{media_id}` | Remover favorito |
//! | GET | `/api/plugins` | Listar plugins externos instalados |
//! | POST | `/api/plugins` | Instalar plugin (`{ "manifest": ... }` ou `{ "url": "..." }`) |
//! | PATCH | `/api/plugins/{id}` | Ativar/desativar plugin (`{ "enabled": bool }`) |
//! | DELETE | `/api/plugins/{id}` | Remover plugin |
//! | GET | `/api/plugins/{id}/diagnose` e `/api/plugins/{id}/test` | Diagnóstico ponta a ponta do plugin (busca, detalhes, episódios, streams, proxy) |
//! | GET | `/api/subtitles?imdb_id=&type=&season=&episode=` | Legendas OpenSubtitles v3 por IMDb ID (PT-BR/EN/ES prioritários) |
//! | GET | `/api/subtitles/file?url=` | Baixa legenda remota e converte automaticamente para WebVTT |
//! | GET | `/proxy?url=&headers=` | Proxy de mídia/HLS |

use std::path::Path as FsPath;
use std::sync::Arc;

use crate::downloads::{CreateDownloadRequest, DownloadManager, DownloadRecord};
use crate::models::{
    is_torrentio_label, now_rfc3339, ContentUnit, MirrorDiagnostic, SubtitleTrack, WatchProgress,
};
use crate::plugins::runtime::{last_diagnostics, last_diagnostics_for};
use crate::plugins::{
    AddMirrorInput, InstalledPluginInfo, MirrorValidationReport, PluginDiagnosis, PluginManager,
    UpdateMirrorInput,
};
use crate::providers::{
    tmdb::credential_from_env, AniListProvider, CinemetaProvider, TmdbProvider,
};
use crate::proxy::hls_proxy::{self, ProxyState};
use crate::security;
use crate::storage::{SqliteStorage, StorageRepository};
use crate::subtitles::{fetch_subtitle_vtt, search_open_subtitles, DEFAULT_OPENSUBTITLES_BASE_URL};
use crate::{
    build_api_client, build_proxy_client, MediaItem, MediaType, MythraError, ProviderCatalog,
    ProviderRegistry, RequestOptions, Result, SourceResolution, StreamSource,
};
use axum::body::{Body, Bytes};
use axum::extract::{Path, Query, State};
use axum::http::header::{
    ACCEPT_RANGES, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS, ACCESS_CONTROL_MAX_AGE,
    CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE, VARY,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::RwLock;

const DEFAULT_PROGRESS_LIMIT: usize = 50;
static REQUEST_ID_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_request_id() -> String {
    let sequence = REQUEST_ID_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("req-{sequence}")
}
const MAX_PROGRESS_LIMIT: usize = 500;
const TMDB_API_KEY_SETTING: &str = "tmdb_api_key";
const DOWNLOADS_DIR_SETTING: &str = "downloads_dir";
const DEFAULT_PROVIDER_SETTING: &str = "default_provider";

/// Registra o catálogo oficial de filmes/séries conforme a credencial TMDB.
///
/// Com credencial TMDB (env `TMDB_API_KEY` ou `/api/settings`), o TMDB é o
/// provedor de catálogo ativo. Sem credencial, o Cinemeta permanece ativo
/// automaticamente para a busca funcionar out-of-the-box.
fn configure_catalog_providers(
    registry: &mut ProviderRegistry,
    client: reqwest::Client,
    tmdb_credential: Option<&str>,
) -> Result<()> {
    let credential = tmdb_credential
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(credential) = credential {
        registry.unregister("cinemeta");
        registry.register_metadata(Arc::new(TmdbProvider::with_credential(
            client,
            Some(credential.to_owned()),
        )?));
    } else {
        registry.unregister("tmdb");
        registry.register_metadata(Arc::new(CinemetaProvider::new(client)?));
    }
    Ok(())
}

async fn effective_tmdb_credential(
    storage: &dyn StorageRepository,
) -> Result<(Option<String>, &'static str)> {
    let stored = storage
        .get_setting(TMDB_API_KEY_SETTING)
        .await?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    if let Some(stored) = stored {
        return Ok((Some(stored), "settings"));
    }
    if let Some(env_value) = credential_from_env() {
        return Ok((Some(env_value), "env"));
    }
    Ok((None, "none"))
}

/// Estado compartilhado pelos handlers da API.
#[derive(Clone)]
struct AppState {
    /// Registro de provedores protegido por `RwLock`: os handlers leem um
    /// snapshot clonado e o `PluginManager` escreve para instalar/ativar/remover
    /// provedores em tempo de execução sem reiniciar o servidor.
    registry: Arc<RwLock<ProviderRegistry>>,
    storage: Arc<dyn StorageRepository>,
    plugins: Arc<PluginManager>,
    downloads: Arc<DownloadManager>,
    downloads_fallback_dir: std::path::PathBuf,
    /// Cliente HTTP curto para APIs de metadados/legendas (OpenSubtitles etc.).
    api_client: reqwest::Client,
    /// Em testes/desenvolvimento explícito permite alvos locais/privados.
    allow_private_targets: bool,
}

impl AppState {
    /// Inicializa SQLite, provedores nativos e plugins para um diretório de
    /// dados. O cliente de API é separado do cliente de proxy: o primeiro tem
    /// timeout curto para metadados; o segundo permanece aberto no streaming.
    async fn bootstrap(
        database_path: &FsPath,
        plugins_directory: &FsPath,
        allow_private_targets: bool,
    ) -> Result<Self> {
        let api_client = build_api_client()?;
        let storage: Arc<dyn StorageRepository> =
            Arc::new(SqliteStorage::open(database_path).await?);

        let (tmdb_credential, _) = effective_tmdb_credential(storage.as_ref()).await?;
        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
        {
            let mut guard = registry.write().await;
            configure_catalog_providers(
                &mut guard,
                api_client.clone(),
                tmdb_credential.as_deref(),
            )?;

            guard.register_metadata(Arc::new(AniListProvider::new(api_client.clone())?));
        }

        // Carrega os plugins externos do diretório informado e registra os
        // habilitados no mesmo registro compartilhado (mutável em runtime).
        let plugins = Arc::new(
            PluginManager::load_with_storage(
                plugins_directory,
                Arc::clone(&registry),
                api_client.clone(),
                Some(Arc::clone(&storage)),
            )
            .await?,
        );

        let downloads_fallback_dir = database_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| FsPath::new("."))
            .join("downloads");
        let downloads_dir = match storage
            .get_setting(DOWNLOADS_DIR_SETTING)
            .await?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        {
            Some(raw) => validate_downloads_dir(&raw).unwrap_or_else(|error| {
                tracing::warn!(%error, "downloads_dir persistido inválido; usando diretório padrão");
                crate::downloads::default_downloads_dir(&downloads_fallback_dir)
            }),
            None => crate::downloads::default_downloads_dir(&downloads_fallback_dir),
        };
        if let Err(error) = tokio::fs::create_dir_all(&downloads_dir).await {
            tracing::warn!(path = %downloads_dir.display(), %error, "não foi possível criar a pasta de downloads");
        }
        let downloads = Arc::new(DownloadManager::new(
            Arc::clone(&storage),
            build_proxy_client()?,
            downloads_dir,
        ));
        if let Ok(count) = downloads.resume_pending().await {
            if count > 0 {
                tracing::warn!(
                    count,
                    "downloads interrompidos foram marcados como falhos para retomada manual"
                );
            }
        }

        Ok(Self {
            registry,
            storage,
            plugins,
            downloads,
            downloads_fallback_dir,
            api_client,
            allow_private_targets,
        })
    }
}

/// Monta o estado completo (SQLite, provedores nativos, plugins e proxy) e
/// devolve o router Axum compartilhado pelo servidor standalone e pelo
/// servidor embutido no Tauri.
pub async fn build_router(
    database_path: impl AsRef<FsPath>,
    plugins_directory: impl AsRef<FsPath>,
) -> Result<Router> {
    build_router_with_token(
        database_path,
        plugins_directory,
        crate::security::generate_session_token(),
    )
    .await
}

/// Monta o router com um token de sessão explícito.
pub async fn build_router_with_token(
    database_path: impl AsRef<FsPath>,
    plugins_directory: impl AsRef<FsPath>,
    session_token: impl Into<String>,
) -> Result<Router> {
    build_router_with_options(database_path, plugins_directory, session_token, false).await
}

/// Monta o router com token explícito e opção de permitir alvos locais/privados.
///
/// 'allow_private_targets' existe apenas para testes com servidores mock em
/// '127.0.0.1' e desenvolvimento explicitamente opt-in; produção usa 'false'.
pub async fn build_router_with_options(
    database_path: impl AsRef<FsPath>,
    plugins_directory: impl AsRef<FsPath>,
    session_token: impl Into<String>,
    allow_private_targets: bool,
) -> Result<Router> {
    let state = AppState::bootstrap(
        database_path.as_ref(),
        plugins_directory.as_ref(),
        allow_private_targets,
    )
    .await?;
    let proxy_client = build_proxy_client()?;
    let security = SecurityConfig {
        session_token: Arc::from(session_token.into()),
        allow_private_targets,
    };

    Ok(router(state, proxy_client, security))
}

#[derive(Clone)]
struct SecurityConfig {
    session_token: Arc<str>,
    allow_private_targets: bool,
}

fn router(state: AppState, proxy_client: reqwest::Client, security: SecurityConfig) -> Router {
    let proxy_state = ProxyState::new(proxy_client)
        .with_session_token(security.session_token.to_string())
        .with_private_targets_allowed(security.allow_private_targets);
    Router::new()
        .route("/", get(api_index))
        .route("/api/health", get(health))
        .route("/api/providers", get(list_providers))
        .route("/api/search", get(search))
        .route("/api/discover", get(discover))
        .route("/api/details/{provider}/{id}", get(details))
        .route("/api/sources/{provider}/{id}", get(sources))
        .route("/api/resolve/{provider}/{id}", get(sources))
        .route("/api/episodes/{provider}/{media_id}", get(episodes))
        .route("/api/streams/{provider}/{episode_id}", get(streams))
        .route("/api/subtitles", get(subtitles_search))
        .route("/api/subtitles/file", get(subtitle_file))
        .route("/api/progress", get(get_progress).post(save_progress))
        .route(
            "/api/progress/{media_id}/{unit_id}",
            delete(delete_progress),
        )
        .route("/api/favorites", get(list_favorites).post(save_favorite))
        .route("/api/favorites/{media_id}", delete(delete_favorite))
        .route("/api/plugins", get(list_plugins).post(install_plugin))
        .route(
            "/api/plugins/{id}",
            patch(toggle_plugin).delete(uninstall_plugin),
        )
        .route(
            "/api/plugins/{id}/diagnose",
            get(plugin_diagnose).post(plugin_test),
        )
        .route(
            "/api/plugins/{id}/test",
            get(plugin_diagnose).post(plugin_test),
        )
        .route("/api/plugins/{plugin_id}/mirrors", post(add_plugin_mirror))
        .route(
            "/api/plugins/{plugin_id}/mirrors/{mirror_id}",
            patch(update_plugin_mirror).delete(delete_plugin_mirror),
        )
        .route(
            "/api/plugins/{plugin_id}/mirrors/restore",
            post(restore_plugin_mirrors),
        )
        .route(
            "/api/plugins/{plugin_id}/mirrors/{mirror_id}/validate",
            post(validate_plugin_mirror),
        )
        .route(
            "/api/plugins/{plugin_id}/validate-all",
            post(validate_all_plugin_mirrors),
        )
        .route("/api/settings", get(get_settings).put(update_settings))
        .route("/api/settings/tmdb/test", post(test_tmdb_settings))
        .route("/api/downloads", get(list_downloads).post(create_download))
        .route("/api/downloads/{id}", delete(delete_download))
        .route("/api/downloads/{id}/resume", post(resume_download))
        .route("/api/downloads/{id}/file", get(download_file))
        .fallback(fallback_not_found)
        .with_state(state)
        .merge(hls_proxy::router(proxy_state))
        .layer(middleware::from_fn_with_state(
            security,
            security_middleware,
        ))
}

// -------------------------------------------------------------------------
// Segurança: CORS estrito + autenticação por token de sessão
// -------------------------------------------------------------------------

const ALLOWED_METHODS: &str = "GET, POST, PUT, PATCH, DELETE, OPTIONS";
const ALLOWED_HEADERS: &str = "Accept, Content-Type, Range, X-Mythra-Token, X-Mythra-Tv-Mode";
const EXPOSED_HEADERS: &str = "Content-Length, Content-Range, Accept-Ranges, Content-Type";

/// Aceita apenas origens do WebView Tauri e, em desenvolvimento, localhost.
fn is_allowed_origin(origin: &str) -> bool {
    let trimmed = origin.trim();
    if matches!(
        trimmed,
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost"
    ) {
        return true;
    }
    if let Ok(extra) = std::env::var("MYTHRA_ALLOWED_ORIGINS") {
        if extra
            .split(',')
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .any(|value| value == trimmed)
        {
            return true;
        }
    }
    if cfg!(debug_assertions) || std::env::var_os("MYTHRA_DEV_ORIGINS").is_some() {
        if let Ok(parsed) = url::Url::parse(trimmed) {
            if parsed.scheme() == "http"
                && matches!(parsed.host_str(), Some("localhost") | Some("127.0.0.1"))
            {
                return true;
            }
        }
    }
    false
}

fn apply_security_cors(headers: &mut HeaderMap, origin: Option<&str>, allow_private_network: bool) {
    let Some(origin) = origin.filter(|value| is_allowed_origin(value)) else {
        return;
    };
    if let Ok(value) = HeaderValue::from_str(origin) {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static(ALLOWED_METHODS),
    );
    headers.insert(
        ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(ALLOWED_HEADERS),
    );
    headers.insert(
        ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(EXPOSED_HEADERS),
    );
    headers.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    if allow_private_network {
        headers.insert(
            HeaderName::from_static("access-control-allow-private-network"),
            HeaderValue::from_static("true"),
        );
    }
}

fn allows_query_token(path: &str) -> bool {
    path == "/proxy"
        || path == "/api/subtitles/file"
        || (path.starts_with("/api/downloads/") && path.ends_with("/file"))
}

fn request_token(request: &Request<Body>) -> Option<String> {
    if let Some(value) = request
        .headers()
        .get(security::SESSION_TOKEN_HEADER)
        .and_then(|header| header.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return Some(value.to_owned());
    }
    if !allows_query_token(request.uri().path()) {
        return None;
    }
    let query = request.uri().query()?;
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(name, _)| name == "token")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.trim().is_empty())
}

fn unauthorized_response(origin: Option<&str>, allow_pna: bool) -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(json!({
            "error": {
                "code": "unauthorized",
                "message": "token de sessão ausente ou inválido"
            }
        })),
    )
        .into_response();
    apply_security_cors(response.headers_mut(), origin, allow_pna);
    response
}

async fn security_middleware(
    State(security): State<SecurityConfig>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let origin = request
        .headers()
        .get("origin")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let origin_ref = origin.as_deref();
    let wants_private = request
        .headers()
        .get("access-control-request-private-network")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("true"));

    if request.method() == Method::OPTIONS {
        let mut response = StatusCode::NO_CONTENT.into_response();
        apply_security_cors(response.headers_mut(), origin_ref, wants_private);
        return response;
    }

    let token = request_token(&request);
    let authorized = token
        .as_deref()
        .is_some_and(|value| security::constant_time_eq(value, &security.session_token));
    if !authorized {
        return unauthorized_response(origin_ref, wants_private);
    }

    let mut response = next.run(request).await;
    apply_security_cors(response.headers_mut(), origin_ref, true);
    response
}

// -------------------------------------------------------------------------
// Handlers
// -------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct ApiIndex {
    name: &'static str,
    version: &'static str,
    docs: &'static str,
    endpoints: Vec<&'static str>,
}

async fn api_index() -> Json<ApiIndex> {
    Json(ApiIndex {
        name: "mythra-core",
        version: crate::VERSION,
        docs: "README.md",
        endpoints: vec![
            "GET /api/health",
            "GET /api/providers",
            "GET /api/search?q={query}&type={movie|series|anime}&provider={id1,id2}&page={n}&limit={n}&lang={pt-BR|en|es|ja}",
            "GET /api/discover?type={movie|series|anime}&page={n}&limit={n}&provider={id1,id2}&genre={genero}&lang={pt-BR|en|es|ja}&tv_mode={0|1}",
            "GET /api/details/{provider}/{id}",
            "GET /api/sources/{provider}/{id}?preferred={provider}&mirror={mirror}&lang={idioma}",
            "GET /api/resolve/{provider}/{id}?preferred={provider}&mirror={mirror}&lang={idioma}",
            "GET /api/episodes/{provider}/{media_id}",
            "GET /api/streams/{provider}/{episode_id}?mirror={mirror}&lang={idioma}",
            "GET /api/subtitles?imdb_id={tt}&type={movie|series|anime}&season={n}&episode={n}",
            "GET /api/subtitles/file?url={encoded_url}",
            "GET /api/progress?media_id={opcional}&limit={opcional}",
            "POST /api/progress",
            "DELETE /api/progress/{media_id}/{unit_id}",
            "GET /api/favorites",
            "POST /api/favorites",
            "DELETE /api/favorites/{media_id}",
            "GET /api/plugins",
            "POST /api/plugins",
            "PATCH /api/plugins/{id}",
            "DELETE /api/plugins/{id}",
            "GET /api/plugins/{id}/diagnose?q={query}&type={tipo}",
            "POST /api/plugins/{id}/test",
            "POST /api/plugins/{plugin_id}/mirrors",
            "PATCH /api/plugins/{plugin_id}/mirrors/{mirror_id}",
            "DELETE /api/plugins/{plugin_id}/mirrors/{mirror_id}",
            "POST /api/plugins/{plugin_id}/mirrors/restore",
            "POST /api/plugins/{plugin_id}/mirrors/{mirror_id}/validate",
            "POST /api/plugins/{plugin_id}/validate-all",
            "GET /api/settings",
            "PUT /api/settings",
            "POST /api/settings/tmdb/test",
            "GET /api/downloads",
            "POST /api/downloads",
            "DELETE /api/downloads/{id}?remove_file={true|false}",
            "GET /api/downloads/{id}/file",
            "GET /proxy?url={encoded_url}&headers={encoded_json}",
        ],
    })
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    service: &'static str,
    version: &'static str,
}

async fn health() -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok",
        service: "mythra-core",
        version: crate::VERSION,
    })
}

async fn list_providers(State(state): State<AppState>) -> Json<ProviderCatalog> {
    let registry = state.registry.read().await;
    Json(registry.catalog())
}

// -------------------------------------------------------------------------
// Plugins externos
// -------------------------------------------------------------------------

#[derive(Debug, Serialize)]
struct PluginListResponse {
    plugins: Vec<InstalledPluginInfo>,
}

async fn list_plugins(State(state): State<AppState>) -> Json<PluginListResponse> {
    Json(PluginListResponse {
        plugins: state.plugins.list_plugins().await,
    })
}

#[derive(Debug, Deserialize)]
struct InstallPluginRequest {
    #[serde(default)]
    manifest: Option<Value>,
    #[serde(default)]
    url: Option<String>,
}

/// Instala um plugin a partir de `{ "manifest": { ... } }` (ou string JSON) ou
/// `{ "url": "https://.../plugin.json" }`. Valida o schema, salva em
/// `plugins/{id}.json` e registra no `ProviderRegistry` imediatamente.
async fn install_plugin(
    State(state): State<AppState>,
    Json(body): Json<InstallPluginRequest>,
) -> Result<(StatusCode, Json<InstalledPluginInfo>)> {
    let info = match (body.manifest, body.url) {
        (Some(_), Some(_)) => {
            return Err(MythraError::InvalidInput(
                "informe apenas 'manifest' ou 'url', não ambos".to_owned(),
            ));
        }
        (None, None) => {
            return Err(MythraError::InvalidInput(
                "informe 'manifest' (objeto JSON do manifesto) ou 'url' de um manifesto .json"
                    .to_owned(),
            ));
        }
        (Some(manifest), None) => {
            let json_text = match manifest {
                Value::String(text) => text,
                Value::Null => {
                    return Err(MythraError::InvalidInput(
                        "o campo 'manifest' não pode ser null".to_owned(),
                    ));
                }
                other => serde_json::to_string(&other).map_err(|error| {
                    MythraError::InvalidInput(format!(
                        "não foi possível serializar o campo 'manifest': {error}"
                    ))
                })?,
            };
            state.plugins.install_from_json(&json_text).await?
        }
        (None, Some(url)) => {
            if url.trim().is_empty() {
                return Err(MythraError::InvalidInput(
                    "o campo 'url' não pode ser vazio".to_owned(),
                ));
            }
            security::validate_outbound_url(&url, state.allow_private_targets)?;
            state.plugins.install_from_url(&url).await?
        }
    };

    Ok((StatusCode::CREATED, Json(info)))
}

#[derive(Debug, Deserialize)]
struct TogglePluginRequest {
    #[serde(default)]
    enabled: Option<bool>,
}

async fn toggle_plugin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<TogglePluginRequest>,
) -> Result<Json<InstalledPluginInfo>> {
    let enabled = body.enabled.ok_or_else(|| {
        MythraError::InvalidInput("o campo 'enabled' (boolean) é obrigatório".to_owned())
    })?;
    if request_tv_mode(&headers, None) && is_torrentio_label(&id) {
        return Err(MythraError::InvalidInput(
            "Torrentio está desativado no Modo TV".to_owned(),
        ));
    }

    let info = state.plugins.toggle_plugin(&id, enabled).await?;
    Ok(Json(info))
}

async fn uninstall_plugin(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode> {
    state.plugins.uninstall_plugin(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/plugins/{plugin_id}/mirrors` - adiciona um sub-provedor/espelho
/// customizado (`enabled: true`, `validation_status: pending`).
async fn add_plugin_mirror(
    State(state): State<AppState>,
    Path(plugin_id): Path<String>,
    Json(body): Json<AddMirrorInput>,
) -> Result<(StatusCode, Json<InstalledPluginInfo>)> {
    let info = state.plugins.add_mirror(&plugin_id, body).await?;
    Ok((StatusCode::CREATED, Json(info)))
}

/// `PATCH /api/plugins/{plugin_id}/mirrors/{mirror_id}` - alterna ON/OFF ou
/// edita nome, URL/template, headers e media_types do espelho.
async fn update_plugin_mirror(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((plugin_id, mirror_id)): Path<(String, String)>,
    Json(body): Json<UpdateMirrorInput>,
) -> Result<Json<InstalledPluginInfo>> {
    if request_tv_mode(&headers, None) && is_torrentio_label(&mirror_id) {
        return Err(MythraError::InvalidInput(
            "Torrentio está desativado no Modo TV".to_owned(),
        ));
    }
    let info = state
        .plugins
        .update_mirror(&plugin_id, &mirror_id, body)
        .await?;
    Ok(Json(info))
}

/// `DELETE /api/plugins/{plugin_id}/mirrors/{mirror_id}` - remove o espelho.
async fn delete_plugin_mirror(
    State(state): State<AppState>,
    Path((plugin_id, mirror_id)): Path<(String, String)>,
) -> Result<Json<InstalledPluginInfo>> {
    let info = state.plugins.remove_mirror(&plugin_id, &mirror_id).await?;
    Ok(Json(info))
}

/// `POST /api/plugins/{plugin_id}/mirrors/restore` - limpa `deleted_mirrors` e
/// restaura os espelhos oficiais padrão do plugin.
async fn restore_plugin_mirrors(
    State(state): State<AppState>,
    Path(plugin_id): Path<String>,
) -> Result<Json<InstalledPluginInfo>> {
    let info = state.plugins.restore_default_mirrors(&plugin_id).await?;
    Ok(Json(info))
}

/// `POST /api/plugins/{plugin_id}/mirrors/{mirror_id}/validate` - testa
/// somente aquele espelho com título canônico do nicho e persiste o status.
async fn validate_plugin_mirror(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((plugin_id, mirror_id)): Path<(String, String)>,
) -> Result<Json<MirrorValidationReport>> {
    if request_tv_mode(&headers, None) && is_torrentio_label(&mirror_id) {
        return Err(MythraError::InvalidInput(
            "Torrentio está desativado no Modo TV".to_owned(),
        ));
    }
    let report = state
        .plugins
        .validate_mirror(&plugin_id, &mirror_id)
        .await?;
    Ok(Json(report))
}

/// `POST /api/plugins/{plugin_id}/validate-all` - valida todos os espelhos.
async fn validate_all_plugin_mirrors(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(plugin_id): Path<String>,
) -> Result<Json<Vec<MirrorValidationReport>>> {
    let tv_mode = request_tv_mode(&headers, None);
    let reports = state.plugins.validate_all_mirrors(&plugin_id, tv_mode).await?;
    Ok(Json(reports))
}

#[derive(Debug, Deserialize, Default)]
struct PluginDiagnoseQuery {
    #[serde(default, alias = "query")]
    q: Option<String>,
    #[serde(default, rename = "type", alias = "media_type")]
    media_type: Option<String>,
    #[serde(default, alias = "tvMode")]
    tv_mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct PluginTestRequest {
    #[serde(default, alias = "q")]
    query: Option<String>,
    #[serde(default, rename = "type", alias = "media_type")]
    media_type: Option<String>,
    #[serde(default, alias = "tvMode")]
    tv_mode: Option<String>,
}

fn parse_optional_media_type(raw: Option<&str>) -> Result<Option<MediaType>> {
    match raw.map(str::trim).filter(|value| !value.is_empty()) {
        Some(value) => Ok(Some(value.parse::<MediaType>()?)),
        None => Ok(None),
    }
}

/// `GET /api/plugins/{id}/diagnose?q=...&type=...` — executa o fluxo
/// controlado de diagnóstico do plugin e detalha cada etapa.
async fn plugin_diagnose(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(params): Query<PluginDiagnoseQuery>,
) -> Result<Json<PluginDiagnosis>> {
    let media_type = parse_optional_media_type(params.media_type.as_deref())?;
    let tv_mode = request_tv_mode(&headers, params.tv_mode.as_deref());
    let diagnosis = state
        .plugins
        .diagnose_plugin(&id, params.q.as_deref(), media_type, tv_mode)
        .await?;
    Ok(Json(diagnosis))
}

/// `POST /api/plugins/{id}/test` — aceita `{ "query": "...", "media_type": "..." }`
/// (ou corpo vazio). Retorna o mesmo diagnóstico estruturado de `/diagnose`.
async fn plugin_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Result<Json<PluginDiagnosis>> {
    let request: PluginTestRequest = if body.is_empty() {
        PluginTestRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|error| {
            MythraError::InvalidInput(format!("corpo JSON inválido para testar plugin: {error}"))
        })?
    };
    let media_type = parse_optional_media_type(request.media_type.as_deref())?;
    let tv_mode = request_tv_mode(&headers, request.tv_mode.as_deref());
    let diagnosis = state
        .plugins
        .diagnose_plugin(&id, request.query.as_deref(), media_type, tv_mode)
        .await?;
    Ok(Json(diagnosis))
}

#[derive(Debug, Serialize)]
struct SettingsResponse {
    tmdb_api_key_configured: bool,
    tmdb_api_key_source: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    tmdb_api_key_hint: Option<String>,
    tmdb_active: bool,
    catalog_provider: &'static str,
    /// Provedor preferido para catálogo/busca persistido em SQLite (`""` = todos).
    default_provider: String,
    /// Pasta real onde os downloads são salvos no disco.
    downloads_dir: String,
}

fn settings_response(
    credential: Option<&str>,
    source: &'static str,
    downloads_dir: String,
    default_provider: String,
) -> SettingsResponse {
    let hint_for = |value: Option<&str>| {
        value.map(|value| {
            let chars: Vec<char> = value.chars().collect();
            if chars.len() <= 4 {
                "••••".to_owned()
            } else {
                let tail: String = chars[chars.len() - 4..].iter().collect();
                format!("••••{tail}")
            }
        })
    };
    SettingsResponse {
        tmdb_api_key_configured: credential.is_some(),
        tmdb_api_key_source: source,
        tmdb_api_key_hint: hint_for(credential),
        tmdb_active: credential.is_some(),
        catalog_provider: if credential.is_some() {
            "tmdb"
        } else {
            "cinemeta"
        },
        default_provider,
        downloads_dir,
    }
}

async fn current_settings_response(
    state: &AppState,
    tv_mode: bool,
) -> Result<SettingsResponse> {
    let (credential, source) = effective_tmdb_credential(state.storage.as_ref()).await?;
    let mut default_provider = state
        .storage
        .get_setting(DEFAULT_PROVIDER_SETTING)
        .await?
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_default();
    if tv_mode && is_torrentio_label(&default_provider) {
        // Fallback efetivo no Modo TV sem apagar a preferência salva do Desktop.
        default_provider.clear();
    }
    Ok(settings_response(
        credential.as_deref(),
        source,
        state.downloads.base_dir().to_string_lossy().to_string(),
        default_provider,
    ))
}

async fn get_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TvModeQuery>,
) -> Result<Json<SettingsResponse>> {
    let tv_mode = request_tv_mode(&headers, query.tv_mode.as_deref());
    Ok(Json(current_settings_response(&state, tv_mode).await?))
}

fn validate_downloads_dir(raw: &str) -> Result<std::path::PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(MythraError::InvalidInput(
            "downloads_dir não pode ser vazio".to_owned(),
        ));
    }
    let path = std::path::PathBuf::from(trimmed);
    if !path.is_absolute() || path.parent().is_none() {
        return Err(MythraError::InvalidInput(
            "downloads_dir deve ser um caminho absoluto e não a raiz do sistema".to_owned(),
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return Err(MythraError::InvalidInput(
            "downloads_dir não pode conter '..'".to_owned(),
        ));
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    let forbidden_prefixes = [
        "/etc",
        "/usr",
        "/bin",
        "/sbin",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/var",
        "c:\\windows",
        "c:\\program files",
        "c:\\program files (x86)",
        "c:\\programdata",
    ];
    if forbidden_prefixes.iter().any(|prefix| {
        lower == *prefix
            || lower.starts_with(&format!("{prefix}/"))
            || lower.starts_with(&format!("{prefix}\\"))
    }) {
        return Err(MythraError::InvalidInput(format!(
            "downloads_dir aponta para um diretório de sistema não permitido: '{trimmed}'"
        )));
    }
    Ok(path)
}

#[derive(Debug, Deserialize, Default)]
struct UpdateSettingsRequest {
    #[serde(default, alias = "api_key")]
    tmdb_api_key: Option<String>,
    #[serde(default)]
    clear_tmdb_api_key: Option<bool>,
    #[serde(default, alias = "downloads_directory")]
    downloads_dir: Option<String>,
    #[serde(default)]
    default_provider: Option<String>,
}

/// `PUT /api/settings` - salva/remove a credencial TMDB no SQLite e reconfigura
/// o catálogo em runtime (TMDB ou fallback automático Cinemeta).
async fn update_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<TvModeQuery>,
    Json(body): Json<UpdateSettingsRequest>,
) -> Result<Json<SettingsResponse>> {
    let tv_mode = request_tv_mode(&headers, query.tv_mode.as_deref());
    let mut changed = false;
    let clear_tmdb = body.clear_tmdb_api_key.unwrap_or(false);
    if clear_tmdb {
        state
            .storage
            .set_setting(TMDB_API_KEY_SETTING, None)
            .await?;
        changed = true;
    } else if let Some(raw) = body.tmdb_api_key {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            state
                .storage
                .set_setting(TMDB_API_KEY_SETTING, None)
                .await?;
        } else {
            state
                .storage
                .set_setting(TMDB_API_KEY_SETTING, Some(trimmed))
                .await?;
        }
        changed = true;
    }

    if let Some(raw) = body.downloads_dir {
        let trimmed = raw.trim();
        let target = if trimmed.is_empty() {
            state
                .storage
                .set_setting(DOWNLOADS_DIR_SETTING, None)
                .await?;
            crate::downloads::default_downloads_dir(&state.downloads_fallback_dir)
        } else {
            let validated = validate_downloads_dir(trimmed)?;
            state
                .storage
                .set_setting(DOWNLOADS_DIR_SETTING, Some(&validated.to_string_lossy()))
                .await?;
            validated
        };
        state.downloads.set_base_dir(target)?;
        changed = true;
    }

    if let Some(raw) = body.default_provider {
        let trimmed = raw.trim();
        if tv_mode && is_torrentio_label(trimmed) {
            return Err(MythraError::InvalidInput(
                "Torrentio está desativado no Modo TV; escolha outro provedor ou Todos"
                    .to_owned(),
            ));
        }
        if trimmed.is_empty() {
            let stored = state
                .storage
                .get_setting(DEFAULT_PROVIDER_SETTING)
                .await?
                .unwrap_or_default();
            if !(tv_mode && is_torrentio_label(&stored)) {
                state
                    .storage
                    .set_setting(DEFAULT_PROVIDER_SETTING, None)
                    .await?;
            }
        } else {
            if trimmed.len() > 64
                || !trimmed
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-' || character == '_')
            {
                return Err(MythraError::InvalidInput(
                    "default_provider inválido; use o id de um provedor (letras, números, '-' ou '_')"
                        .to_owned(),
                ));
            }
            state
                .storage
                .set_setting(DEFAULT_PROVIDER_SETTING, Some(trimmed))
                .await?;
        }
        changed = true;
    }

    if !changed {
        return Err(MythraError::InvalidInput(
            "informe 'tmdb_api_key', 'clear_tmdb_api_key', 'downloads_dir' ou 'default_provider'"
                .to_owned(),
        ));
    }

    let (credential, _) = effective_tmdb_credential(state.storage.as_ref()).await?;
    let api_client = build_api_client()?;
    {
        let mut registry = state.registry.write().await;
        configure_catalog_providers(&mut registry, api_client, credential.as_deref())?;
    }
    Ok(Json(current_settings_response(&state, tv_mode).await?))
}

#[derive(Debug, Deserialize, Default)]
struct TestTmdbRequest {
    #[serde(default, alias = "api_key")]
    tmdb_api_key: Option<String>,
}

#[derive(Debug, Serialize)]
struct TmdbTestResponse {
    ok: bool,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    http_status: Option<u16>,
}

/// `POST /api/settings/tmdb/test` - valida a credencial informada no corpo ou
/// a atualmente configurada consultando `GET /configuration` do TMDB.
async fn test_tmdb_settings(
    State(state): State<AppState>,
    body: axum::body::Bytes,
) -> Result<Json<TmdbTestResponse>> {
    let request: TestTmdbRequest = if body.is_empty() {
        TestTmdbRequest::default()
    } else {
        serde_json::from_slice(&body).map_err(|error| {
            MythraError::InvalidInput(format!("corpo JSON inválido para testar TMDB: {error}"))
        })?
    };
    let credential = request
        .tmdb_api_key
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let credential = match credential {
        Some(value) => Some(value),
        None => effective_tmdb_credential(state.storage.as_ref()).await?.0,
    };
    let Some(credential) = credential else {
        return Ok(Json(TmdbTestResponse {
            ok: false,
            message:
                "Informe uma TMDB API Key/Bearer Token ou salve uma credencial antes de testar."
                    .to_owned(),
            http_status: None,
        }));
    };
    let provider = TmdbProvider::with_credential(build_api_client()?, Some(credential))?;
    match provider.test_connection().await {
        Ok(()) => Ok(Json(TmdbTestResponse {
            ok: true,
            message: "Conexão com o TMDB validada com sucesso.".to_owned(),
            http_status: Some(200),
        })),
        Err(error) => {
            let http_status = match &error {
                MythraError::UpstreamStatus { status, .. } => Some(*status),
                _ => None,
            };
            Ok(Json(TmdbTestResponse {
                ok: false,
                message: error.to_string(),
                http_status,
            }))
        }
    }
}

#[derive(Debug, Deserialize, Default)]
struct SearchParams {
    q: String,
    #[serde(rename = "type")]
    media_type: Option<String>,
    /// Filtro opcional de provedores (`provider=id` ou `provider=id1,id2`).
    provider: Option<String>,
    /// Aliases opcionais para múltiplos provedores separados por vírgula.
    providers: Option<String>,
    /// Idioma preferido (`pt-BR`, `en`, `es`, `ja`).
    #[serde(default, alias = "language")]
    lang: Option<String>,
    limit: Option<usize>,
    /// Página da busca (base 1).
    page: Option<usize>,
    /// Diagnóstico completo: testa todos os espelhos da busca sem early-exit.
    #[serde(default, alias = "test_all", alias = "include_all")]
    all: bool,
    /// Modo TV via query string (equivalente ao header `X-Mythra-Tv-Mode: 1`).
    #[serde(default, alias = "tvMode")]
    tv_mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct TvModeQuery {
    #[serde(default, alias = "tvMode")]
    tv_mode: Option<String>,
}

fn parse_tv_mode_flag(value: Option<&str>) -> bool {
    matches!(
        value
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}

fn request_tv_mode(headers: &HeaderMap, query_value: Option<&str>) -> bool {
    if parse_tv_mode_flag(query_value) {
        return true;
    }
    headers
        .get("x-mythra-tv-mode")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| parse_tv_mode_flag(Some(value)))
}

fn parse_provider_filter(provider: Option<&str>, providers: Option<&str>) -> Option<Vec<String>> {
    let mut ids = Vec::new();
    for raw in [provider, providers].into_iter().flatten() {
        for id in raw.split(',') {
            let trimmed = id.trim();
            if !trimmed.is_empty() && !ids.iter().any(|existing| existing == trimmed) {
                ids.push(trimmed.to_owned());
            }
        }
    }
    if ids.is_empty() {
        None
    } else {
        Some(ids)
    }
}

#[derive(Debug, Serialize)]
struct SearchResponse {
    query: String,
    #[serde(rename = "type")]
    media_type: Option<MediaType>,
    page: usize,
    items: Vec<MediaItem>,
}

async fn search(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<SearchParams>,
) -> Result<Json<SearchResponse>> {
    let query = params.q.trim();
    if query.is_empty() {
        return Err(MythraError::InvalidInput(
            "o parâmetro 'q' é obrigatório e não pode ser vazio".to_owned(),
        ));
    }

    let media_type = match params
        .media_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => Some(raw.parse::<MediaType>()?),
        None => None,
    };

    let provider_filter =
        parse_provider_filter(params.provider.as_deref(), params.providers.as_deref());
    let page = params.page.unwrap_or(1).max(1);
    let tv_mode = request_tv_mode(&headers, params.tv_mode.as_deref());
    let options = RequestOptions::new(None, params.lang.as_deref())
        .with_include_all_mirrors(params.all)
        .with_page(page)
        .with_per_page(params.limit)
        .with_tv_mode(tv_mode);
    let registry = state.registry.read().await.clone();
    let mut items = registry
        .search_filtered_with_options(query, media_type, provider_filter.as_deref(), &options)
        .await?;
    if let Some(limit) = params.limit {
        items.truncate(limit);
    }

    // Cache local-first: permite abrir o título mesmo se o provedor de
    // catálogo ficar instável/lento logo depois da busca (rede móvel).
    for item in &items {
        if let Err(error) = state.storage.cache_media_item(item).await {
            tracing::debug!(
                provider = %item.provider_id,
                id = %item.id,
                %error,
                "não foi possível guardar item da busca no cache local"
            );
        }
    }

    Ok(Json(SearchResponse {
        query: query.to_owned(),
        media_type,
        page,
        items,
    }))
}

#[derive(Debug, Deserialize)]
struct DiscoverParams {
    #[serde(rename = "type", alias = "media_type")]
    media_type: Option<String>,
    /// Filtro opcional de provedores (`provider=id` ou `provider=id1,id2`).
    provider: Option<String>,
    providers: Option<String>,
    page: Option<usize>,
    limit: Option<usize>,
    /// Filtro opcional de gênero normalizado (ex.: `Terror`, `Ação`).
    genre: Option<String>,
    #[serde(default, alias = "language")]
    lang: Option<String>,
    /// Modo TV via query string (equivalente ao header `X-Mythra-Tv-Mode: 1`).
    #[serde(default, alias = "tvMode")]
    tv_mode: Option<String>,
}

#[derive(Debug, Serialize)]
struct DiscoverResponse {
    #[serde(rename = "type")]
    media_type: MediaType,
    page: usize,
    items: Vec<MediaItem>,
    /// `true` quando ainda há mais páginas para este tipo/gênero.
    has_more: bool,
}

const MAX_DISCOVER_LIMIT: usize = 100;

async fn discover(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<DiscoverParams>,
) -> Result<Json<DiscoverResponse>> {
    let raw_type = params
        .media_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            MythraError::InvalidInput(
                "o parâmetro 'type' é obrigatório (movie, series ou anime)".to_owned(),
            )
        })?;
    let media_type = raw_type.parse::<MediaType>()?;
    let page = params.page.unwrap_or(1).max(1);
    let limit = params.limit.unwrap_or(30).clamp(1, MAX_DISCOVER_LIMIT);
    let provider_filter =
        parse_provider_filter(params.provider.as_deref(), params.providers.as_deref());
    let genre = params
        .genre
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let mut options = RequestOptions::new(None, params.lang.as_deref())
        .with_page(page)
        .with_per_page(Some(limit))
        .with_tv_mode(request_tv_mode(&headers, params.tv_mode.as_deref()));
    if let Some(genre) = genre {
        options = options.with_genre(genre);
    }
    let registry = state.registry.read().await.clone();
    let discover_page = registry
        .discover_page_filtered(media_type, page, provider_filter.as_deref(), &options)
        .await?;
    let had_more = discover_page.has_more;
    let mut items = discover_page.items;
    items.retain(|item| item.media_type == media_type);
    let truncated = items.len() > limit;
    items.truncate(limit);
    let has_more = had_more || truncated;

    for item in &items {
        if let Err(error) = state.storage.cache_media_item(item).await {
            tracing::debug!(
                provider = %item.provider_id,
                id = %item.id,
                %error,
                "não foi possível guardar item de destaque no cache local"
            );
        }
    }

    Ok(Json(DiscoverResponse {
        media_type,
        page,
        items,
        has_more,
    }))
}

async fn details(
    State(state): State<AppState>,
    Path((provider, id)): Path<(String, String)>,
) -> Result<Json<MediaItem>> {
    let registry = state.registry.read().await.clone();
    // Extensões externas: o item já foi cacheado na busca e os espelhos podem
    // ser lentos (ex.: primeiro espelho OFF/instável). Cache-first evita travar
    // a abertura da tela no celular; provedores nativos seguem frescos.
    let cached_item = state
        .storage
        .get_cached_media_item(&provider, &id)
        .await
        .ok()
        .flatten();
    if registry.is_external_provider(&provider) {
        if let Some(cached) = cached_item {
            return Ok(Json(cached));
        }
    }
    let item = match registry.get_details(&provider, &id).await {
        Ok(item) => item,
        Err(error) => {
            // Fallback local-first: devolve o item do cache SQLite (populado
            // pela busca/detalhes anteriores) se o upstream estiver fora/lento.
            match state.storage.get_cached_media_item(&provider, &id).await {
                Ok(Some(mut cached)) => {
                    tracing::warn!(
                        provider = %provider,
                        id = %id,
                        %error,
                        "detalhes indisponíveis no upstream; usando cache local"
                    );
                    if cached.cache_warning.is_none() {
                        cached.cache_warning = Some(
                            "Provedor indisponível no momento; exibindo a cópia salva no cache local."
                                .to_owned(),
                        );
                    }
                    return Ok(Json(cached));
                }
                _ => return Err(error),
            }
        }
    };
    // Mantém o cache local com colunas estruturadas tmdb_id/imdb_id/anilist_id.
    if let Err(error) = state.storage.cache_media_item(&item).await {
        tracing::warn!(provider = %provider, id = %id, %error, "não foi possível salvar item no cache local");
    }
    Ok(Json(item))
}

#[derive(Debug, Deserialize, Default)]
struct SourceQuery {
    /// Provedor de stream/reader preferido; quando presente, é priorizado na
    /// ordenação das fontes encontradas.
    preferred: Option<String>,
    /// Espelho/sub-provedor escolhido manualmente (`?mirror=` ou `?preferred_mirror=`).
    #[serde(default, alias = "preferred_mirror")]
    mirror: Option<String>,
    /// Idioma preferido (`?lang=` ou `?language=`).
    #[serde(default, alias = "language")]
    lang: Option<String>,
    /// Diagnóstico completo: não usa early-exit nem cooldown.
    #[serde(default, alias = "test_all", alias = "include_all")]
    all: bool,
    /// Modo TV via query string (equivalente ao header `X-Mythra-Tv-Mode: 1`).
    #[serde(default, alias = "tvMode")]
    tv_mode: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct ActionQuery {
    /// Espelho/sub-provedor escolhido manualmente (`?mirror=` ou `?preferred_mirror=`).
    #[serde(default, alias = "preferred_mirror")]
    mirror: Option<String>,
    /// Idioma preferido (`?lang=` ou `?language=`).
    #[serde(default, alias = "language")]
    lang: Option<String>,
    /// Diagnóstico completo: testa todos os espelhos sem pular/early-exit.
    #[serde(default, alias = "test_all", alias = "include_all")]
    all: bool,
    /// Modo TV via query string (equivalente ao header `X-Mythra-Tv-Mode: 1`).
    #[serde(default, alias = "tvMode")]
    tv_mode: Option<String>,
}

/// Ponte Catálogo → Stream/Reader: devolve o item de catálogo e as fontes
/// reproduzíveis/legíveis encontradas nos provedores ativos com capacidade
/// `stream` ou `reader`.
async fn sources(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((provider, id)): Path<(String, String)>,
    Query(params): Query<SourceQuery>,
) -> Result<Json<SourceResolution>> {
    let registry = state.registry.read().await.clone();
    let preferred = params
        .preferred
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let options = RequestOptions::new(params.mirror.as_deref(), params.lang.as_deref())
        .with_include_all_mirrors(params.all)
        .with_tv_mode(request_tv_mode(&headers, params.tv_mode.as_deref()));
    // Para extensões externas, usa primeiro o item em cache (evita refazer
    // details em espelhos lentos). Para catálogos nativos, mantém a busca
    // fresca com fallback para o cache em caso de erro.
    let cached_item = state
        .storage
        .get_cached_media_item(&provider, &id)
        .await
        .ok()
        .flatten();
    let resolution = if registry.is_external_provider(&provider) {
        if let Some(cached) = cached_item {
            registry
                .resolve_sources_for_item_with_options(&provider, cached, preferred, &options)
                .await?
        } else {
            registry
                .resolve_sources_with_options(&provider, &id, preferred, &options)
                .await?
        }
    } else {
        match registry
            .resolve_sources_with_options(&provider, &id, preferred, &options)
            .await
        {
            Ok(resolution) => resolution,
            Err(error) => match state.storage.get_cached_media_item(&provider, &id).await {
                Ok(Some(cached)) => {
                    tracing::warn!(
                        provider = %provider,
                        id = %id,
                        %error,
                        "detalhes indisponíveis ao resolver fontes; usando item do cache local"
                    );
                    registry
                        .resolve_sources_for_item_with_options(
                            &provider, cached, preferred, &options,
                        )
                        .await?
                }
                _ => return Err(error),
            },
        }
    };
    Ok(Json(resolution))
}

fn error_response_with_diagnostics(
    error: MythraError,
    diagnostics: Vec<MirrorDiagnostic>,
) -> Response {
    let status = error.status_code();
    let body = Json(json!({
        "error": {
            "code": error.code(),
            "message": error.to_string(),
        },
        "diagnostics": diagnostics,
    }));
    (status, body).into_response()
}

#[derive(Debug, Serialize)]
struct EpisodesResponse {
    provider: String,
    media_id: String,
    units: Vec<ContentUnit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    diagnostics: Vec<MirrorDiagnostic>,
}

async fn episodes(
    State(state): State<AppState>,
    Path((provider, media_id)): Path<(String, String)>,
) -> Response {
    let registry = state.registry.read().await.clone();
    let diagnostics = last_diagnostics(&provider, "episodes");
    match registry.get_episodes(&provider, &media_id).await {
        Ok(units) => Json(EpisodesResponse {
            provider,
            media_id,
            units,
            diagnostics,
        })
        .into_response(),
        Err(error) => error_response_with_diagnostics(error, diagnostics),
    }
}

#[derive(Debug, Serialize)]
struct StreamsResponse {
    provider: String,
    episode_id: String,
    streams: Vec<StreamSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    diagnostics: Vec<MirrorDiagnostic>,
}

async fn streams(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((provider, episode_id)): Path<(String, String)>,
    Query(params): Query<ActionQuery>,
) -> Response {
    let registry = state.registry.read().await.clone();
    let request_id = next_request_id();
    let options = RequestOptions::new(params.mirror.as_deref(), params.lang.as_deref())
        .with_include_all_mirrors(params.all)
        .with_tv_mode(request_tv_mode(&headers, params.tv_mode.as_deref()))
        .with_request_id(&request_id);
    match registry
        .get_streams_with_options(&provider, &episode_id, &options)
        .await
    {
        Ok(streams) => {
            let diagnostics = last_diagnostics_for(&provider, "streams", &request_id);
            Json(StreamsResponse {
                provider,
                episode_id,
                streams,
                diagnostics,
            })
            .into_response()
        }
        Err(error) => error_response_with_diagnostics(
            error,
            last_diagnostics_for(&provider, "streams", &request_id),
        ),
    }
}

#[derive(Debug, Deserialize)]
struct SubtitlesParams {
    imdb_id: Option<String>,
    #[serde(rename = "type", alias = "media_type")]
    media_type: Option<String>,
    season: Option<u32>,
    episode: Option<u32>,
}

#[derive(Debug, Serialize)]
struct SubtitlesResponse {
    subtitles: Vec<SubtitleTrack>,
}

async fn subtitles_search(
    State(state): State<AppState>,
    Query(params): Query<SubtitlesParams>,
) -> Result<Json<SubtitlesResponse>> {
    let imdb_id = params
        .imdb_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            MythraError::InvalidInput("o parâmetro 'imdb_id' é obrigatório".to_owned())
        })?;
    let media_type = match params
        .media_type
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(raw) => raw.parse::<MediaType>()?,
        None => MediaType::Movie,
    };
    let subtitles = search_open_subtitles(
        &state.api_client,
        DEFAULT_OPENSUBTITLES_BASE_URL,
        imdb_id,
        media_type,
        params.season,
        params.episode,
    )
    .await?;
    Ok(Json(SubtitlesResponse { subtitles }))
}

#[derive(Debug, Deserialize)]
struct SubtitleFileParams {
    url: String,
}

async fn subtitle_file(
    State(state): State<AppState>,
    Query(params): Query<SubtitleFileParams>,
) -> Result<Response> {
    let target = security::validate_outbound_url(&params.url, state.allow_private_targets)?;
    let vtt = fetch_subtitle_vtt(&state.api_client, target.as_str()).await?;
    let mut response = Response::new(Body::from(vtt));
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/vtt; charset=utf-8"),
    );
    response.headers_mut().insert(
        CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    Ok(response)
}

#[derive(Debug, Deserialize)]
struct ProgressQuery {
    media_id: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, Serialize)]
struct ProgressResponse {
    items: Vec<WatchProgress>,
    continue_consuming: Vec<WatchProgress>,
}

async fn get_progress(
    State(state): State<AppState>,
    Query(params): Query<ProgressQuery>,
) -> Result<Json<ProgressResponse>> {
    let limit = params
        .limit
        .unwrap_or(DEFAULT_PROGRESS_LIMIT)
        .clamp(1, MAX_PROGRESS_LIMIT);

    let media_id = params
        .media_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty());

    let (items, continue_consuming) = match media_id {
        Some(media_id) => {
            let items = state.storage.get_progress(media_id).await?;
            let continue_consuming = items
                .iter()
                .filter(|progress| !progress.is_completed())
                .take(limit)
                .cloned()
                .collect();
            (items, continue_consuming)
        }
        None => {
            let items = state.storage.list_progress(limit).await?;
            let continue_consuming = state.storage.get_continue_consuming(limit).await?;
            (items, continue_consuming)
        }
    };

    Ok(Json(ProgressResponse {
        items,
        continue_consuming,
    }))
}

async fn save_progress(
    State(state): State<AppState>,
    Json(mut progress): Json<WatchProgress>,
) -> Result<Json<WatchProgress>> {
    if progress.updated_at.trim().is_empty() {
        progress.updated_at = now_rfc3339();
    }
    let saved = state.storage.save_progress(&progress).await?;
    Ok(Json(saved))
}

async fn delete_progress(
    State(state): State<AppState>,
    Path((media_id, unit_id)): Path<(String, String)>,
) -> Result<StatusCode> {
    if state.storage.delete_progress(&media_id, &unit_id).await? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(MythraError::NotFound(format!(
            "não há progresso salvo para media_id='{media_id}' e unit_id='{unit_id}'"
        )))
    }
}

#[derive(Debug, Serialize)]
struct FavoritesResponse {
    items: Vec<MediaItem>,
}

async fn list_favorites(State(state): State<AppState>) -> Result<Json<FavoritesResponse>> {
    let items = state.storage.list_favorites().await?;
    Ok(Json(FavoritesResponse { items }))
}

async fn save_favorite(
    State(state): State<AppState>,
    Json(mut item): Json<MediaItem>,
) -> Result<Json<MediaItem>> {
    item.id = item.id.trim().to_owned();
    item.provider_id = item.provider_id.trim().to_owned();
    item.normalize_canonical_ids();
    item.validate()?;
    state.storage.save_favorite(&item).await?;
    Ok(Json(item))
}

async fn delete_favorite(
    State(state): State<AppState>,
    Path(media_id): Path<String>,
) -> Result<StatusCode> {
    // DELETE idempotente: remover algo já ausente não é erro (evita rollback
    // indevido na atualização otimista da UI em caso de corrida/recarregamento).
    state.storage.delete_favorite(&media_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Serialize)]
struct DownloadsResponse {
    downloads: Vec<DownloadRecord>,
    /// Pasta real onde os downloads são salvos (configurável via /api/settings).
    downloads_dir: String,
}

async fn list_downloads(State(state): State<AppState>) -> Result<Json<DownloadsResponse>> {
    let downloads = state.storage.list_downloads().await?;
    Ok(Json(DownloadsResponse {
        downloads,
        downloads_dir: state.downloads.base_dir().to_string_lossy().to_string(),
    }))
}

async fn create_download(
    State(state): State<AppState>,
    Json(body): Json<CreateDownloadRequest>,
) -> Result<(StatusCode, Json<DownloadRecord>)> {
    security::validate_outbound_url(&body.source_url, state.allow_private_targets)?;
    let record = state.downloads.enqueue(body).await?;
    Ok((StatusCode::CREATED, Json(record)))
}

#[derive(Debug, Deserialize, Default)]
struct DeleteDownloadQuery {
    #[serde(default)]
    remove_file: bool,
}

async fn delete_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteDownloadQuery>,
) -> Result<StatusCode> {
    let removed = state.downloads.cancel(&id).await?;
    let Some(record) = removed else {
        return Err(MythraError::NotFound(format!(
            "download '{id}' não encontrado"
        )));
    };
    if query.remove_file {
        state.downloads.remove_files(&record).await;
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn resume_download(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<DownloadRecord>> {
    let record = state.downloads.resume(&id).await?;
    Ok(Json(record))
}

fn content_type_for_download(path: &FsPath) -> &'static str {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "m3u8" => "application/vnd.apple.mpegurl",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "ts" => "video/mp2t",
        _ => "application/octet-stream",
    }
}

fn parse_range_header(raw: &str, total: u64) -> Option<(u64, u64)> {
    let spec = raw.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (start_raw, end_raw) = spec.split_once('-')?;
    let start_raw = start_raw.trim();
    let end_raw = end_raw.trim();
    if start_raw.is_empty() {
        let suffix: u64 = end_raw.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let length = suffix.min(total);
        return Some((total.saturating_sub(length), total.saturating_sub(1)));
    }
    let start: u64 = start_raw.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_raw.is_empty() {
        total.saturating_sub(1)
    } else {
        end_raw.parse::<u64>().ok()?.min(total.saturating_sub(1))
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

async fn download_file(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request_headers: HeaderMap,
) -> Result<Response> {
    let record = state
        .storage
        .get_download(&id)
        .await?
        .ok_or_else(|| MythraError::NotFound(format!("download '{id}' não existe")))?;
    let file_path = record
        .file_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            MythraError::NotFound(format!("download '{id}' ainda não possui arquivo local"))
        })?;
    let base = tokio::fs::canonicalize(state.downloads.base_dir())
        .await
        .map_err(|error| {
            MythraError::Storage(format!("diretório de downloads inválido: {error}"))
        })?;
    let path = tokio::fs::canonicalize(file_path).await.map_err(|_| {
        MythraError::NotFound(format!("arquivo do download '{id}' não foi encontrado"))
    })?;
    if !path.starts_with(&base) {
        return Err(MythraError::InvalidInput(
            "arquivo de download fora do diretório base permitido".to_owned(),
        ));
    }
    let metadata = tokio::fs::metadata(&path).await.map_err(|_| {
        MythraError::NotFound(format!("arquivo do download '{id}' não foi encontrado"))
    })?;
    if !metadata.is_file() {
        return Err(MythraError::NotFound(format!(
            "o download '{id}' não aponta para um arquivo único"
        )));
    }
    let total = metadata.len();
    let requested_range = request_headers
        .get(RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let (status, start, end) = if let Some(raw_range) = requested_range {
        match parse_range_header(raw_range, total) {
            Some((start, end)) => (StatusCode::PARTIAL_CONTENT, start, end),
            None => {
                let mut response = StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                response.headers_mut().insert(
                    CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{total}"))
                        .unwrap_or_else(|_| HeaderValue::from_static("bytes */*")),
                );
                return Ok(response);
            }
        }
    } else if total == 0 {
        (StatusCode::OK, 0, 0)
    } else {
        (StatusCode::OK, 0, total - 1)
    };
    let length = if total == 0 {
        0
    } else {
        end.saturating_sub(start) + 1
    };
    let mut file = tokio::fs::File::open(&path).await.map_err(|error| {
        MythraError::Storage(format!(
            "não foi possível abrir '{}': {error}",
            path.display()
        ))
    })?;
    if start > 0 {
        file.seek(SeekFrom::Start(start)).await.map_err(|error| {
            MythraError::Storage(format!("falha ao posicionar leitura do download: {error}"))
        })?;
    }
    let remaining = length;
    let stream = futures_util::stream::unfold(
        (file, vec![0u8; 64 * 1024], remaining),
        |(mut file, mut buffer, mut remaining)| async move {
            if remaining == 0 {
                return None;
            }
            let max_read = buffer.len().min(remaining as usize);
            match file.read(&mut buffer[..max_read]).await {
                Ok(0) => None,
                Ok(read) => {
                    remaining -= read as u64;
                    let bytes = Bytes::copy_from_slice(&buffer[..read]);
                    Some((
                        Ok::<Bytes, std::io::Error>(bytes),
                        (file, buffer, remaining),
                    ))
                }
                Err(error) => Some((Err(error), (file, buffer, 0))),
            }
        },
    );
    let mut response = Response::new(Body::from_stream(stream));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static(content_type_for_download(&path)),
    );
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(CONTENT_LENGTH, value);
    }
    if status == StatusCode::PARTIAL_CONTENT {
        if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}")) {
            headers.insert(CONTENT_RANGE, value);
        }
    }
    Ok(response)
}
async fn fallback_not_found() -> MythraError {
    MythraError::NotFound("rota não encontrada".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn test_security() -> SecurityConfig {
        SecurityConfig {
            session_token: Arc::from("test-token"),
            allow_private_targets: true,
        }
    }

    fn test_client() -> reqwest::Client {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("x-mythra-token"),
            HeaderValue::from_static("test-token"),
        );
        reqwest::Client::builder()
            .no_proxy()
            .default_headers(headers)
            .build()
            .unwrap()
    }

    async fn spawn_cors_router() -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new()
            .route("/ping", get(|| async { "pong" }))
            .layer(middleware::from_fn_with_state(
                test_security(),
                security_middleware,
            ));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), handle)
    }

    fn assert_cors_headers(headers: &reqwest::header::HeaderMap, origin: &str) {
        assert_eq!(
            headers
                .get("access-control-allow-origin")
                .and_then(|value| value.to_str().ok()),
            Some(origin)
        );
        assert_eq!(
            headers
                .get("access-control-allow-methods")
                .and_then(|value| value.to_str().ok()),
            Some(ALLOWED_METHODS)
        );
        assert_eq!(
            headers
                .get("access-control-allow-headers")
                .and_then(|value| value.to_str().ok()),
            Some(ALLOWED_HEADERS)
        );
        assert_eq!(
            headers
                .get("access-control-allow-private-network")
                .and_then(|value| value.to_str().ok()),
            Some("true")
        );
    }

    #[tokio::test]
    async fn configure_catalog_providers_falls_back_to_cinemeta_without_tmdb_key() {
        let client = test_client();
        let mut registry = ProviderRegistry::new();

        configure_catalog_providers(&mut registry, client.clone(), None).unwrap();
        let catalog = registry.catalog();
        let ids: Vec<&str> = catalog.metadata.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["cinemeta"]);
        let cinemeta = registry.provider_info("cinemeta").unwrap();
        assert_eq!(
            cinemeta.capabilities,
            vec![crate::ProviderCapability::Catalog]
        );
        assert_eq!(
            cinemeta.media_types,
            vec![MediaType::Movie, MediaType::Series]
        );

        // Com credencial, TMDB substitui o fallback Cinemeta.
        configure_catalog_providers(&mut registry, client, Some("v3-key")).unwrap();
        let catalog = registry.catalog();
        let ids: Vec<&str> = catalog.metadata.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["tmdb"]);
        assert_eq!(
            catalog.metadata[0].media_types,
            vec![MediaType::Movie, MediaType::Series]
        );

        // Limpar a credencial restaura automaticamente o Cinemeta.
        configure_catalog_providers(&mut registry, reqwest::Client::new(), None).unwrap();
        let ids: Vec<String> = registry
            .catalog()
            .metadata
            .into_iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, vec!["cinemeta".to_owned()]);
    }

    #[tokio::test]
    async fn settings_endpoints_persist_tmdb_key_and_reconfigure_catalog() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("mythra.db");
        let plugins_path = directory.path().join("plugins");
        let app = build_router_with_options(&database_path, &plugins_path, "test-token", true)
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = test_client();
        let base = format!("http://{address}");

        let initial: serde_json::Value = client
            .get(format!("{base}/api/settings"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(initial.get("tmdb_api_key_source").is_some());
        assert!(initial.get("catalog_provider").is_some());

        let updated: serde_json::Value = client
            .put(format!("{base}/api/settings"))
            .json(&serde_json::json!({ "tmdb_api_key": "  v3-test-key  " }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(updated["tmdb_api_key_configured"], true);
        assert_eq!(updated["tmdb_api_key_source"], "settings");
        assert_eq!(updated["tmdb_active"], true);
        assert_eq!(updated["catalog_provider"], "tmdb");
        assert_eq!(updated["tmdb_api_key_hint"], "••••-key");

        let providers: serde_json::Value = client
            .get(format!("{base}/api/providers"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let metadata_ids: Vec<&str> = providers["metadata"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|provider| provider["id"].as_str())
            .collect();
        assert!(metadata_ids.contains(&"tmdb"));
        assert!(!metadata_ids.contains(&"cinemeta"));

        let fetched: serde_json::Value = client
            .get(format!("{base}/api/settings"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(fetched["tmdb_api_key_configured"], true);

        let storage = SqliteStorage::open(&database_path).await.unwrap();
        assert_eq!(
            storage.get_setting(TMDB_API_KEY_SETTING).await.unwrap(),
            Some("v3-test-key".to_owned())
        );
        // A resposta não devolve a chave completa (apenas dica mascarada).
        assert!(fetched.get("tmdb_api_key").is_none());

        server.abort();
    }

    #[tokio::test]
    async fn plugin_mirror_rest_endpoints_add_patch_and_delete() {
        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("mythra.db");
        let plugins_path = directory.path().join("plugins");
        tokio::fs::create_dir_all(&plugins_path).await.unwrap();
        let manifest = serde_json::json!({
            "id": "mirror-api",
            "name": "Mirror API",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "default_media_type": "movie",
            "endpoints": {
                "search": {
                    "url_template": "http://127.0.0.1:9/search?q={query}",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/results",
                        "fields": { "id": "id", "title": "title" }
                    }
                },
                "details": {
                    "url_template": "http://127.0.0.1:9/details/{id}",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title" }
                    }
                }
            }
        });
        tokio::fs::write(
            plugins_path.join("mirror-api.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .await
        .unwrap();

        let app = build_router_with_options(&database_path, &plugins_path, "test-token", true)
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = test_client();
        let base = format!("http://{address}");

        let listed: serde_json::Value = client
            .get(format!("{base}/api/plugins"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let plugin = &listed["plugins"][0];
        assert_eq!(plugin["id"], "mirror-api");
        assert_eq!(plugin["mirrors"].as_array().unwrap().len(), 1);

        let added_response = client
            .post(format!("{base}/api/plugins/mirror-api/mirrors"))
            .json(&serde_json::json!({
                "name": "Extra Provider",
                "url_template": "http://127.0.0.1:9/extra?q={query}",
                "headers": { "Referer": "https://example.com/" }
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(added_response.status(), reqwest::StatusCode::CREATED);
        let added: serde_json::Value = added_response.json().await.unwrap();
        let extra = added["mirrors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mirror| mirror["id"] == "extra-provider")
            .expect("espelho adicionado");
        assert_eq!(extra["enabled"], true);
        assert_eq!(extra["validation_status"], "pending");
        assert_eq!(extra["custom"], true);
        assert_eq!(extra["headers"]["Referer"], "https://example.com/");

        let patched: serde_json::Value = client
            .patch(format!(
                "{base}/api/plugins/mirror-api/mirrors/extra-provider"
            ))
            .json(&serde_json::json!({ "enabled": false }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let patched_extra = patched["mirrors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mirror| mirror["id"] == "extra-provider")
            .unwrap();
        assert_eq!(patched_extra["enabled"], false);

        let deleted: serde_json::Value = client
            .delete(format!(
                "{base}/api/plugins/mirror-api/mirrors/extra-provider"
            ))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(deleted["mirrors"]
            .as_array()
            .unwrap()
            .iter()
            .all(|mirror| mirror["id"] != "extra-provider"));

        server.abort();
    }

    #[tokio::test]
    async fn cors_headers_are_present_on_preflight_and_regular_responses() {
        let (base_url, handle) = spawn_cors_router().await;
        let client = test_client();

        let preflight = client
            .request(reqwest::Method::OPTIONS, format!("{base_url}/ping"))
            .header("Origin", "http://tauri.localhost")
            .header("Access-Control-Request-Method", "POST")
            .header("Access-Control-Request-Headers", "content-type")
            .header("Access-Control-Request-Private-Network", "true")
            .send()
            .await
            .unwrap();
        assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
        assert_cors_headers(preflight.headers(), "http://tauri.localhost");

        let response = client
            .get(format!("{base_url}/ping"))
            .header("Origin", "https://tauri.localhost")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_cors_headers(response.headers(), "https://tauri.localhost");

        handle.abort();
    }

    #[tokio::test]
    async fn downloads_stream_local_file_endpoint_roundtrip() {
        use axum::routing::get as axum_get;

        async fn mock_video() -> impl IntoResponse {
            ([(CONTENT_TYPE, "video/mp4")], b"video de teste".as_slice())
        }
        let mock_router = Router::new().route("/video.mp4", axum_get(mock_video));
        let mock_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock_address = mock_listener.local_addr().unwrap();
        let mock_server = tokio::spawn(async move {
            let _ = axum::serve(mock_listener, mock_router).await;
        });

        let directory = tempfile::tempdir().unwrap();
        let database_path = directory.path().join("mythra.db");
        let plugins_path = directory.path().join("plugins");
        let app = build_router_with_options(&database_path, &plugins_path, "test-token", true)
            .await
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let client = test_client();
        let base = format!("http://{address}");

        let created: serde_json::Value = client
            .post(format!("{base}/api/downloads"))
            .json(&serde_json::json!({
                "title": "Filme Teste",
                "media_type": "movie",
                "source_url": format!("http://{mock_address}/video.mp4"),
                "item_id": "movie:1",
                "format": "mp4",
                "source_kind": "file"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let id = created["id"].as_str().unwrap().to_owned();
        assert_eq!(created["status"], "queued");

        let mut completed = false;
        let mut last: serde_json::Value = serde_json::Value::Null;
        for _ in 0..80 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            let list: serde_json::Value = client
                .get(format!("{base}/api/downloads"))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            last = list["downloads"][0].clone();
            if last["status"] == "completed" {
                completed = true;
                break;
            }
            if last["status"] == "failed" {
                break;
            }
        }
        assert!(completed, "download deveria concluir: {last}");
        let expected_bytes = b"video de teste".len() as i64;
        assert_eq!(last["downloaded_bytes"], expected_bytes);
        let file = client
            .get(format!("{base}/api/downloads/{id}/file"))
            .send()
            .await
            .unwrap();
        assert_eq!(file.status(), reqwest::StatusCode::OK);
        assert_eq!(file.headers().get(CONTENT_TYPE).unwrap(), "video/mp4");
        assert_eq!(file.bytes().await.unwrap().as_ref(), b"video de teste");

        let deleted = client
            .delete(format!("{base}/api/downloads/{id}?remove_file=true"))
            .send()
            .await
            .unwrap();
        assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
        let list: serde_json::Value = client
            .get(format!("{base}/api/downloads"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(list["downloads"].as_array().unwrap().is_empty());

        server.abort();
        mock_server.abort();
    }
}
