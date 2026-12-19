//! Executor dinâmico de plugins: interpreta um [`PluginManifest`] e implementa
//! `MetadataProvider`, `VideoProvider` e `ReadingProvider` sem recompilar.
//!
//! Cada chamada de trait vira uma requisição HTTP declarativa (template de URL,
//! método GET/POST e headers padrão do manifesto) seguida da extração dos
//! registros via `json_path` ou `html_css`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::stream::FuturesUnordered;
use futures_util::StreamExt;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE, COOKIE};
use reqwest::{Client, Method};
use scraper::{ElementRef, Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::manifest::{
    validate_header_name, AttributeRule, ExtractorRule, HttpMethod, MirrorConfig, MirrorMode,
    PluginAction, PluginManifest, SingleEndpointSpec, ValidationStatus, ALLOWED_PLACEHOLDERS,
    DEFAULT_ENDPOINT_TIMEOUT_MS, DIRECT_ID_PLACEHOLDERS,
};
use crate::circuit_breaker::{self, FailureKind};
use crate::error::{MythraError, Result};
use crate::models::{
    language_english_name, language_iso639_2, language_matches, language_short_code,
    normalize_language_code, ContentUnit, MediaItem, MediaType, MirrorDiagnostic, PageSource,
    StreamFormat, StreamKind, StreamSource,
};
use crate::storage::StorageRepository;
use crate::traits::{
    DirectUnitContext, MetadataProvider, ReadingProvider, RequestOptions, VideoProvider,
};
use crate::webview::{self, WebViewFallbackRequest, WebViewFallbackResult};
use crate::BROWSER_USER_AGENT;

const GOOGLE_BOOKS_API_KEY_ENV: [&str; 2] = ["GOOGLE_BOOKS_API_KEY", "GOOGLE_API_KEY"];
const GOOGLE_BOOKS_BACKOFF_BASE_MS: u64 = 200;
const GOOGLE_BOOKS_BACKOFF_MAX_MS: u64 = 2_000;
const GOOGLE_BOOKS_MAX_ATTEMPTS: u32 = 4;
const GOOGLE_BOOKS_CACHE_TTL_SECS: i64 = 6 * 60 * 60;

static GOOGLE_BOOKS_API_KEY: OnceLock<RwLock<Option<String>>> = OnceLock::new();
static MEMORY_SEARCH_CACHE: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();

fn memory_search_cache() -> &'static Mutex<HashMap<String, (Instant, String)>> {
    MEMORY_SEARCH_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn google_books_backoff_ms(attempt: u32) -> u64 {
    let factor = 1u64.checked_shl(attempt.min(5)).unwrap_or(32);
    GOOGLE_BOOKS_BACKOFF_BASE_MS
        .saturating_mul(factor)
        .min(GOOGLE_BOOKS_BACKOFF_MAX_MS)
}

fn parse_retry_after_ms(headers: &HeaderMap) -> Option<u64> {
    let raw = headers.get("retry-after")?.to_str().ok()?.trim();
    if let Ok(seconds) = raw.parse::<f64>() {
        if seconds.is_finite() && seconds >= 0.0 {
            return Some(((seconds * 1000.0) as u64).min(GOOGLE_BOOKS_BACKOFF_MAX_MS));
        }
    }
    None
}

fn mirror_is_google_books(mirror: &MirrorConfig) -> bool {
    if mirror.id.eq_ignore_ascii_case("google-books") {
        return true;
    }
    mirror
        .specs_for(PluginAction::Search)
        .iter()
        .filter_map(|spec| Url::parse(spec.url_template.trim()).ok())
        .any(|url| is_google_books_url(&url))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedFetchResult {
    records: Vec<HashMap<String, String>>,
    base_url: String,
    raw_body: String,
    headers: HashMap<String, String>,
    mirror_mode: MirrorMode,
    mirror_id: Option<String>,
    cached_at: i64,
}

fn unix_now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn is_free_book_doc(doc: &Value) -> Option<bool> {
    let has_fulltext = doc.get("has_fulltext").and_then(Value::as_bool);
    let public_scan = doc.get("public_scan_b").and_then(Value::as_bool);
    let ebook_access = doc.get("ebook_access").and_then(Value::as_str);
    if has_fulltext.is_none() && public_scan.is_none() && ebook_access.is_none() {
        return None;
    }
    if has_fulltext == Some(true)
        || public_scan == Some(true)
        || ebook_access.is_some_and(|access| access.eq_ignore_ascii_case("public"))
    {
        Some(true)
    } else {
        Some(false)
    }
}

/// Filtra resultados de Open Library/Archive que exigem empréstimo/login,
/// preservando os de leitura livre e colocando-os primeiro. Respostas sem os
/// campos de acesso (mocks/APIs mínimas) são preservadas por compatibilidade.
fn filter_book_search_body(body: &[u8]) -> Vec<u8> {
    let Ok(mut value) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    let pointer = if value.pointer("/response/docs").is_some() {
        "/response/docs"
    } else if value.pointer("/docs").is_some() {
        "/docs"
    } else {
        return body.to_vec();
    };
    let has_access_fields = value
        .pointer(pointer)
        .and_then(Value::as_array)
        .is_some_and(|docs| {
            docs.iter().any(|doc| {
                doc.get("has_fulltext").is_some()
                    || doc.get("public_scan_b").is_some()
                    || doc.get("ebook_access").is_some()
            })
        });
    if !has_access_fields {
        return body.to_vec();
    }
    let Some(docs) = value.pointer_mut(pointer).and_then(Value::as_array_mut) else {
        return body.to_vec();
    };
    let mut free = Vec::new();
    let mut unknown = Vec::new();
    for doc in docs.drain(..) {
        match is_free_book_doc(&doc) {
            Some(true) => free.push(doc),
            Some(false) => {}
            None => unknown.push(doc),
        }
    }
    free.extend(unknown);
    *docs = free;
    serde_json::to_vec(&value).unwrap_or_else(|_| body.to_vec())
}

fn google_books_key_slot() -> &'static RwLock<Option<String>> {
    GOOGLE_BOOKS_API_KEY.get_or_init(|| RwLock::new(None))
}

/// Configura a API key do Google Books em runtime (salva no SQLite/settings ou
/// variáveis de ambiente). `None`/vazio remove a chave.
pub fn set_google_books_api_key(value: Option<&str>) {
    let normalized = value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned);
    if let Ok(mut guard) = google_books_key_slot().write() {
        *guard = normalized;
    }
}

fn google_books_api_key() -> Option<String> {
    if let Ok(guard) = google_books_key_slot().read() {
        if let Some(value) = guard.as_ref().filter(|value| !value.trim().is_empty()) {
            return Some(value.clone());
        }
    }
    for key in GOOGLE_BOOKS_API_KEY_ENV {
        if let Ok(value) = std::env::var(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn is_google_books_url(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("www.googleapis.com"))
        && url.path().contains("/books/v1/")
}

const MAX_PLUGIN_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;
const MAX_EMBED_DEPTH: usize = 2;
const MAX_EMBED_PAGES: usize = 8;
const EMBED_FETCH_TIMEOUT_MS: u64 = 8_000;

/// Tetos por ação para requisições externas de plugins. O `min_timeout_ms` do
/// manifesto pode encurtar o timeout, mas nunca alongá-lo além destes tetos.
const SEARCH_TIMEOUT_CAP_MS: u64 = 5_000;
const METADATA_TIMEOUT_CAP_MS: u64 = 5_000;
const CHAPTERS_PAGES_TIMEOUT_CAP_MS: u64 = 6_000;
const STREAMS_TIMEOUT_CAP_MS: u64 = 8_000;
/// Janela curta para agregar espelhos saudáveis que já estão quase prontos
/// quando o primeiro resultado válido chega; espelhos lentos/travados são
/// cancelados sem bloquear a resposta.
const PARALLEL_MIRROR_GRACE_MS: u64 = 250;

const ACCEPT_LANGUAGE_PT_BR: &str = "pt-BR,pt;q=0.9,en;q=0.8";
const DEFAULT_ACCEPT_HEADER: &str =
    "text/html, application/xhtml+xml, application/json;q=0.9, */*;q=0.8";

fn effective_action_timeout_ms(action: PluginAction, configured_ms: u64) -> u64 {
    let configured = configured_ms.max(1);
    match action {
        PluginAction::Search => configured.min(SEARCH_TIMEOUT_CAP_MS),
        PluginAction::Details | PluginAction::Episodes => configured.min(METADATA_TIMEOUT_CAP_MS),
        PluginAction::Chapters | PluginAction::Pages => {
            configured.min(CHAPTERS_PAGES_TIMEOUT_CAP_MS)
        }
        PluginAction::Streams => configured.min(STREAMS_TIMEOUT_CAP_MS),
    }
}

/// No modo "Testar todos (sem pular)" cada espelho recebe um orçamento
/// individual maior (até 8 s), compatível com o painel de diagnóstico.
fn effective_action_timeout_ms_for(
    _action: PluginAction,
    configured_ms: u64,
    include_all_mirrors: bool,
) -> u64 {
    if include_all_mirrors {
        // O painel de diagnóstico pede um orçamento individual entre 6 s e 8 s
        // por espelho.
        if configured_ms == u64::MAX {
            STREAMS_TIMEOUT_CAP_MS
        } else {
            configured_ms.clamp(6_000, STREAMS_TIMEOUT_CAP_MS)
        }
    } else {
        effective_action_timeout_ms(_action, configured_ms)
    }
}

fn is_year_token(token: &str) -> bool {
    let tail_clean = token.trim_end_matches(['.', ')', ']', ',', ';', '!', '?']);
    tail_clean.len() == 4
        && (tail_clean.starts_with("19") || tail_clean.starts_with("20"))
        && tail_clean
            .chars()
            .all(|character| character.is_ascii_digit())
}

/// Higieniza títulos/consultas para todas as buscas (filmes, séries, animes,
/// mangás, manhwas e livros): normaliza aspas tipográficas, remove caracteres
/// que quebram URLs de busca, descarta ano final (`\s+(19|20)\d{2}$`) e colapsa
/// espaços extras.
///
/// Ex.: `"Frieren: Beyond Journey’s End 2020"` → `"Frieren: Beyond Journey's End"`.
fn sanitize_search_text(query: &str) -> String {
    let sanitized: String = query
        .chars()
        .map(|character| match character {
            '’' | '‘' | '‛' | '′' | 'ʼ' => '\'',
            '“' | '”' | '„' | '‟' | '″' => '"',
            // Controles, zero-width e caracteres que quebram query/path URLs.
            '?' | '&' | '#' | '%' | '\\' | '/' | '<' | '>' | '{' | '}' | '|' | '^' | '`' => ' ',
            '\u{0000}'..='\u{001f}'
            | '\u{007f}'
            | '\u{00a0}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}' => ' ',
            _ => character,
        })
        .collect();
    sanitized.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Sanitiza títulos para placeholders (`{title}`/`{alternative_titles}`) sem
/// remover um ano que faça parte do nome (ex.: `Blade Runner 2049`).
fn sanitize_title_placeholder(raw: &str) -> String {
    sanitize_search_text(raw)
}

pub fn normalize_search_query(query: &str) -> String {
    let sanitized = sanitize_search_text(query);
    let mut tokens: Vec<&str> = sanitized.split_whitespace().collect();
    if tokens.len() > 1 {
        if let Some(last) = tokens.last().copied() {
            if is_year_token(last) {
                tokens.pop();
            }
        }
    }
    tokens.join(" ")
}

/// Compatibilidade com o nome anterior (usado pela ponte AniList → Mangá).
/// Mantém o comportamento histórico de descartar uma consulta composta apenas
/// por um ano (ex.: `"1999"` → `""`).
pub fn normalize_manga_search_query(query: &str) -> String {
    let normalized = normalize_search_query(query);
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    if tokens.len() == 1 && is_year_token(tokens[0]) {
        String::new()
    } else {
        normalized
    }
}

/// Manifestos conhecidos por plugin (atualizados a cada `DynamicPluginProvider::new`).
/// Permite que o registro/API descrevam os espelhos mesmo antes da primeira
/// requisição de rede (ex.: resolução direta por IDs canônicos).
static KNOWN_MANIFESTS: OnceLock<Mutex<HashMap<String, PluginManifest>>> = OnceLock::new();
/// Último diagnóstico real por `plugin_id|ação`, incluindo tentativas que
/// falharam (o runtime grava antes de devolver o erro).
static LAST_DIAGNOSTICS: OnceLock<Mutex<HashMap<String, Vec<MirrorDiagnostic>>>> = OnceLock::new();

fn known_manifests() -> &'static Mutex<HashMap<String, PluginManifest>> {
    KNOWN_MANIFESTS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn last_diagnostics_map() -> &'static Mutex<HashMap<String, Vec<MirrorDiagnostic>>> {
    LAST_DIAGNOSTICS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn action_from_str(action: &str) -> Option<PluginAction> {
    match action.trim().to_ascii_lowercase().as_str() {
        "search" => Some(PluginAction::Search),
        "details" => Some(PluginAction::Details),
        "episodes" => Some(PluginAction::Episodes),
        "streams" => Some(PluginAction::Streams),
        "chapters" => Some(PluginAction::Chapters),
        "pages" => Some(PluginAction::Pages),
        _ => None,
    }
}

fn validation_rank(status: super::manifest::ValidationStatus) -> u8 {
    match status {
        super::manifest::ValidationStatus::Validated => 0,
        super::manifest::ValidationStatus::Pending => 1,
        super::manifest::ValidationStatus::Failed => 2,
    }
}

fn diagnostic_reason(error: &MythraError) -> String {
    let cleaned = error
        .to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if cleaned.chars().count() > 220 {
        format!("{}…", cleaned.chars().take(217).collect::<String>())
    } else {
        cleaned
    }
}

fn store_diagnostics(plugin_id: &str, action: PluginAction, diagnostics: &[MirrorDiagnostic]) {
    let key = format!("{plugin_id}|{}", action.as_str());
    let mut guard = last_diagnostics_map()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    guard.insert(key, diagnostics.to_vec());
}

/// Último diagnóstico real gravado pelo runtime para o plugin/ação.
pub fn last_diagnostics(plugin_id: &str, action: &str) -> Vec<MirrorDiagnostic> {
    let key = format!("{plugin_id}|{}", action.trim().to_ascii_lowercase());
    last_diagnostics_map()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned()
        .unwrap_or_default()
}

/// Estado dos espelhos de uma ação segundo o manifesto atual do plugin.
#[derive(Debug, Clone, Default)]
pub struct ActionMirrorState {
    /// `true` quando o plugin declara espelhos (`mirrors`) para a ação.
    pub has_mirrors: bool,
    /// Espelho habilitado preferido (`id`, `name`, `validation_status`),
    /// priorizando `validated` > `pending` > `failed`.
    pub enabled_mirror: Option<(String, String, String)>,
    /// Diagnósticos sintéticos: espelhos OFF (`ignored_off`) e habilitados
    /// aguardando consulta (`pending`).
    pub diagnostics: Vec<MirrorDiagnostic>,
}

/// Calcula o estado dos espelhos de uma ação a partir do último manifesto
/// registrado para o plugin.
pub fn action_mirror_state(
    plugin_id: &str,
    action: &str,
    media_type: Option<MediaType>,
) -> ActionMirrorState {
    action_mirror_state_for(plugin_id, action, media_type, None)
}

/// Igual a [`action_mirror_state`], mas prioriza/força um espelho escolhido
/// manualmente pelo usuário.
pub fn action_mirror_state_for(
    plugin_id: &str,
    action: &str,
    media_type: Option<MediaType>,
    preferred_mirror: Option<&str>,
) -> ActionMirrorState {
    let Some(parsed_action) = action_from_str(action) else {
        return ActionMirrorState::default();
    };
    let manifest = known_manifests()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(plugin_id)
        .cloned();
    let Some(manifest) = manifest else {
        return ActionMirrorState::default();
    };
    let declares_action = manifest
        .mirrors
        .iter()
        .any(|mirror| mirror.declares_action(parsed_action));
    if !declares_action {
        return ActionMirrorState::default();
    }

    let compatible: Vec<&super::manifest::MirrorConfig> = manifest
        .mirrors
        .iter()
        .filter(|mirror| mirror.declares_action(parsed_action))
        .filter(|mirror| mirror.supports_media_type(media_type))
        .collect();
    let requested = preferred_mirror
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let requested_known =
        requested.is_some_and(|id| compatible.iter().any(|mirror| mirror.id == id));
    let mut diagnostics = Vec::with_capacity(compatible.len());
    for mirror in &compatible {
        let enabled = mirror.enabled;
        let skipped_by_manual =
            requested_known && enabled && requested.is_some_and(|id| mirror.id != id);
        let (status, reason) = if !enabled {
            (
                "ignored_off",
                mirror
                    .note
                    .clone()
                    .or_else(|| mirror.last_error.clone())
                    .unwrap_or_else(|| "Desativado (OFF) nas Extensões".to_owned()),
            )
        } else if skipped_by_manual {
            (
                "skipped",
                format!(
                    "Não consultado: espelho '{}' selecionado manualmente",
                    requested.unwrap_or("")
                ),
            )
        } else if requested.is_some_and(|id| mirror.id == id) {
            (
                "pending",
                "Selecionado manualmente; aguardando consulta".to_owned(),
            )
        } else {
            ("pending", "Aguardando consulta nesta fonte".to_owned())
        };
        diagnostics.push(MirrorDiagnostic {
            plugin_id: plugin_id.to_owned(),
            plugin_name: manifest.name.clone(),
            mirror_id: mirror.id.clone(),
            mirror_name: mirror.name.clone(),
            action: parsed_action.as_str().to_owned(),
            enabled,
            status: status.to_owned(),
            elapsed_ms: 0,
            reason: Some(reason),
            validation_status: Some(mirror.validation_status.as_str().to_owned()),
            http_status: None,
            request_url: None,
            response_snippet: None,
        });
    }

    let mut enabled_mirrors: Vec<(usize, &super::manifest::MirrorConfig)> = compatible
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, mirror)| mirror.enabled)
        .filter(|(_, mirror)| !requested_known || requested.is_some_and(|id| mirror.id == id))
        .collect();
    enabled_mirrors
        .sort_by_key(|(index, mirror)| (validation_rank(mirror.validation_status), *index));
    let enabled_mirror = enabled_mirrors.first().map(|(_, mirror)| {
        (
            mirror.id.clone(),
            mirror.name.clone(),
            mirror.validation_status.as_str().to_owned(),
        )
    });

    ActionMirrorState {
        has_mirrors: true,
        enabled_mirror,
        diagnostics,
    }
}

/// Diagnóstico combinado para uma ação: usa o resultado real da última consulta
/// quando existir; caso contrário, descreve o manifesto (OFF/pendentes).
pub fn diagnostics_for(
    plugin_id: &str,
    action: &str,
    media_type: Option<MediaType>,
) -> Vec<MirrorDiagnostic> {
    let real = last_diagnostics(plugin_id, action);
    if !real.is_empty() {
        return real;
    }
    action_mirror_state(plugin_id, action, media_type).diagnostics
}

/// Provedor dinâmico construído a partir de um manifesto JSON.
///
/// A mesma instância implementa as três traits; o [`super::PluginManager`]
/// registra apenas as capacidades declaradas no manifesto.
#[derive(Clone)]
pub struct DynamicPluginProvider {
    manifest: Arc<PluginManifest>,
    client: Client,
    state: Arc<Mutex<RuntimeState>>,
    storage: Option<Arc<dyn StorageRepository>>,
    google_books_api_key: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct ExternalIds {
    imdb_id: Option<String>,
    tmdb_id: Option<String>,
    anilist_id: Option<String>,
    ia_id: Option<String>,
    openlibrary_id: Option<String>,
    libgen_id: Option<String>,
}

impl ExternalIds {
    fn from_external_map(external_ids: &HashMap<String, String>) -> Self {
        let mut result = Self::default();
        for (key, value) in external_ids {
            let normalized = key.trim().to_ascii_lowercase().replace([' ', '-'], "_");
            let value = value.trim();
            if value.is_empty() {
                continue;
            }
            match normalized.as_str() {
                "imdb" | "imdb_id" | "imdbid" => result.imdb_id = Some(value.to_owned()),
                "tmdb" | "tmdb_id" | "tmdbid" => result.tmdb_id = Some(value.to_owned()),
                "anilist" | "anilist_id" | "anilistid" => {
                    result.anilist_id = Some(value.to_owned())
                }
                "ia" | "ia_id" | "archive" | "archive_id" | "archiveorg" => {
                    result.ia_id = Some(value.to_owned())
                }
                "openlibrary" | "open_library" | "openlibrary_id" => {
                    result.openlibrary_id = Some(value.to_owned())
                }
                "libgen" | "libgen_id" | "md5" => result.libgen_id = Some(value.to_owned()),
                _ => {}
            }
        }
        result
    }

    fn from_media_item(item: &MediaItem) -> Self {
        let mut result = Self::from_external_map(&item.external_ids);
        if let Some(value) = item
            .tmdb_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            result.tmdb_id.get_or_insert_with(|| value.to_owned());
        }
        if let Some(value) = item
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            result.imdb_id.get_or_insert_with(|| value.to_owned());
        }
        if let Some(value) = item
            .anilist_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            result.anilist_id.get_or_insert_with(|| value.to_owned());
        }
        result.merge_from_text(&item.id);
        result
    }

    fn merge_from_text(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let lower = trimmed.to_ascii_lowercase();

        if self.imdb_id.is_none() {
            self.imdb_id = extract_imdb_id(&lower);
        }
        if self.tmdb_id.is_none() {
            self.tmdb_id = extract_tmdb_id(&lower);
        }
        if self.anilist_id.is_none() {
            self.anilist_id = extract_anilist_id(&lower);
        }
        if self.ia_id.is_none() {
            self.ia_id = extract_ia_id(trimmed);
        }
    }

    fn fill_missing_from(&mut self, other: &Self) {
        if self.imdb_id.is_none() {
            self.imdb_id = other.imdb_id.clone();
        }
        if self.tmdb_id.is_none() {
            self.tmdb_id = other.tmdb_id.clone();
        }
        if self.anilist_id.is_none() {
            self.anilist_id = other.anilist_id.clone();
        }
        if self.ia_id.is_none() {
            self.ia_id = other.ia_id.clone();
        }
        if self.openlibrary_id.is_none() {
            self.openlibrary_id = other.openlibrary_id.clone();
        }
        if self.libgen_id.is_none() {
            self.libgen_id = other.libgen_id.clone();
        }
    }
}

fn extract_anilist_id(lower: &str) -> Option<String> {
    for prefix in ["anilist:", "anilist-", "anilist_", "anilist/"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() {
                return Some(digits);
            }
        }
    }
    None
}

fn extract_imdb_id(lower: &str) -> Option<String> {
    let bytes = lower.as_bytes();
    let mut index = 0usize;
    while index + 2 < bytes.len() {
        if bytes[index] == b't' && bytes[index + 1] == b't' && bytes[index + 2].is_ascii_digit() {
            let mut end = index + 2;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            if end - (index + 2) >= 5 {
                return Some(lower[index..end].to_owned());
            }
            index = end;
        } else {
            index += 1;
        }
    }
    None
}

fn extract_tmdb_id(lower: &str) -> Option<String> {
    // Aceita prefixos explícitos como `tmdb:550`, `tmdb:tv:1399`, `tmdb-550`,
    // `tmdb_550`, `tmdb/550` e URLs `themoviedb.org/movie/550`.
    for marker in ["tmdb", "themoviedb"] {
        let mut search_from = 0usize;
        while let Some(relative) = lower[search_from..].find(marker) {
            let start = search_from + relative + marker.len();
            let mut cursor = start;
            let bytes = lower.as_bytes();
            while cursor < bytes.len()
                && matches!(bytes[cursor], b':' | b'/' | b'-' | b'_' | b'=' | b' ')
            {
                cursor += 1;
            }
            if marker == "themoviedb" {
                // Em URLs, o ID vem depois de /movie/, /tv/ ou /series/.
                let tail = &lower[start..];
                let mut found = None;
                for segment in tail.split(['/', '?', '&']) {
                    if !segment.is_empty() && segment.chars().all(|c| c.is_ascii_digit()) {
                        found = Some(segment.to_owned());
                    }
                }
                if let Some(value) = found {
                    return Some(value);
                }
            }
            // Para `tmdb:tv:1399` ou `tmdb:serie:1399`, pula o segmento de tipo.
            for kind in ["tv:", "series:", "serie:", "movie:", "filme:"] {
                let tail = &lower[cursor..];
                if let Some(after_kind) = tail.strip_prefix(kind) {
                    let digits: String = after_kind
                        .chars()
                        .take_while(|c| c.is_ascii_digit())
                        .collect();
                    if !digits.is_empty() {
                        return Some(digits);
                    }
                }
            }
            let digits_start = cursor;
            while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                cursor += 1;
            }
            if cursor > digits_start {
                return Some(lower[digits_start..cursor].to_owned());
            }
            search_from = start.max(search_from + relative + 1);
        }
    }
    None
}

fn extract_ia_id(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    if let Some(relative) = lower.find("archive.org/details/") {
        let rest = &raw[relative + "archive.org/details/".len()..];
        let id: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .collect();
        if !id.is_empty() {
            return Some(id);
        }
    }
    for prefix in ["ia:", "ia/", "ia-", "archive:", "archive/"] {
        if lower.starts_with(prefix) {
            let original_rest = &raw[prefix.len()..];
            let id: String = original_rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                .collect();
            if !id.is_empty() {
                return Some(id);
            }
        }
    }
    None
}

fn parse_season_episode_from_text(text: &str) -> (Option<u32>, Option<f32>) {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let len = bytes.len();

    // Padrão S01E02 / s1e2.
    let mut index = 0usize;
    while index + 3 < len {
        if bytes[index] == b's' && bytes[index + 1].is_ascii_digit() {
            let mut season_end = index + 1;
            while season_end < len && bytes[season_end].is_ascii_digit() {
                season_end += 1;
            }
            let mut e_pos = season_end;
            while e_pos < len && matches!(bytes[e_pos], b' ' | b'_' | b'-' | b'.') {
                e_pos += 1;
            }
            if e_pos < len
                && bytes[e_pos] == b'e'
                && e_pos + 1 < len
                && bytes[e_pos + 1].is_ascii_digit()
            {
                let mut ep_end = e_pos + 1;
                while ep_end < len && (bytes[ep_end].is_ascii_digit() || bytes[ep_end] == b'.') {
                    ep_end += 1;
                }
                if let Ok(season) = lower[index + 1..season_end].parse::<u32>() {
                    if let Ok(episode) = lower[e_pos + 1..ep_end].parse::<f32>() {
                        return (Some(season), Some(episode));
                    }
                }
            }
        }
        index += 1;
    }

    // Padrão 1x02.
    index = 0;
    while index + 2 < len {
        if bytes[index].is_ascii_digit() {
            let mut season_end = index;
            while season_end < len && bytes[season_end].is_ascii_digit() {
                season_end += 1;
            }
            if season_end < len
                && bytes[season_end] == b'x'
                && season_end + 1 < len
                && bytes[season_end + 1].is_ascii_digit()
            {
                let mut ep_end = season_end + 1;
                while ep_end < len && (bytes[ep_end].is_ascii_digit() || bytes[ep_end] == b'.') {
                    ep_end += 1;
                }
                if let (Ok(season), Ok(episode)) = (
                    lower[index..season_end].parse::<u32>(),
                    lower[season_end + 1..ep_end].parse::<f32>(),
                ) {
                    return (Some(season), Some(episode));
                }
            }
            index = season_end;
        } else {
            index += 1;
        }
    }

    (None, None)
}

#[derive(Debug, Clone, Default)]
struct RuntimeContext {
    external_ids: ExternalIds,
    media_type: Option<MediaType>,
    media_id: Option<String>,
    season: Option<u32>,
    episode: Option<f32>,
    title: Option<String>,
    alternative_titles: Vec<String>,
    year: Option<u32>,
    /// Espelho que produziu este item (usado para rotear capítulos/páginas de
    /// livros e mangás somente ao espelho de origem).
    origin_mirror: Option<String>,
}

impl RuntimeContext {
    fn from_id(id: &str) -> Self {
        let mut context = Self::default();
        context.external_ids.merge_from_text(id);
        let (season, episode) = parse_season_episode_from_text(id);
        context.season = season;
        context.episode = episode;
        context
    }

    fn from_catalog_item(item: &MediaItem) -> Self {
        Self {
            external_ids: ExternalIds::from_media_item(item),
            media_type: Some(item.media_type),
            media_id: Some(item.id.clone()),
            season: None,
            episode: None,
            title: Some(item.title.clone()),
            alternative_titles: item.alternative_titles.clone(),
            year: item.year,
            origin_mirror: None,
        }
    }

    fn merge_from_catalog(&mut self, item: &MediaItem) {
        let catalog = Self::from_catalog_item(item);
        self.external_ids.fill_missing_from(&catalog.external_ids);
        // O catálogo é a fonte canônica de título/títulos alternativos/ano
        // para os templates das extensões acionadas por busca textual.
        if catalog
            .title
            .as_deref()
            .is_some_and(|title| !title.trim().is_empty())
        {
            self.title = catalog.title;
        }
        for alternative in catalog.alternative_titles {
            if !self
                .alternative_titles
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(&alternative))
            {
                self.alternative_titles.push(alternative);
            }
        }
        if catalog.year.is_some() {
            self.year = catalog.year;
        }
        if catalog.media_type.is_some() {
            self.media_type = catalog.media_type;
        }
    }
}

#[derive(Default)]
struct RuntimeState {
    /// mídias mapeadas em `search`/`details`: id -> contexto (IDs externos e tipo)
    media: HashMap<String, RuntimeContext>,
    /// unidades geradas em `episodes`/`chapters`: id -> contexto + temporada/ep.
    units: HashMap<String, RuntimeContext>,
}

/// Registra/atualiza o manifesto conhecido de um plugin (usado pelo
/// gerenciador após persistir mudanças de validação de espelhos).
pub fn remember_manifest(manifest: &PluginManifest) {
    known_manifests()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(manifest.id.clone(), manifest.clone());
}

impl DynamicPluginProvider {
    /// Cria o executor, valida o manifesto e compila os headers padrão.
    pub fn new(manifest: PluginManifest, client: Client) -> Result<Self> {
        manifest.validate()?;
        remember_manifest(&manifest);
        Ok(Self {
            manifest: Arc::new(manifest),
            client,
            state: Arc::new(Mutex::new(RuntimeState::default())),
            storage: None,
            google_books_api_key: None,
        })
    }

    /// Injeta o repositório local (usado para cache SQLite de buscas, como
    /// Google Books).
    pub fn with_storage(mut self, storage: Option<Arc<dyn StorageRepository>>) -> Self {
        self.storage = storage;
        self
    }

    /// Define uma API key explícita do Google Books para este executor
    /// (sobrepõe a configuração global/ambiente).
    pub fn with_google_books_api_key(mut self, key: Option<&str>) -> Self {
        self.google_books_api_key = key
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        self
    }

    /// Executor isolado (ex.: validação de um único espelho) que **não**
    /// sobrescreve o manifesto conhecido do plugin instalado.
    pub(crate) fn new_isolated(manifest: PluginManifest, client: Client) -> Result<Self> {
        manifest.validate()?;
        Ok(Self {
            manifest: Arc::new(manifest),
            client,
            state: Arc::new(Mutex::new(RuntimeState::default())),
            storage: None,
            google_books_api_key: None,
        })
    }

    /// Acesso somente leitura ao manifesto interpretado.
    pub fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn request_client(&self) -> Client {
        self.client.clone()
    }

    async fn load_search_cache(&self, key: &str) -> Option<FetchResult> {
        let payload = match &self.storage {
            Some(storage) => storage.get_search_cache(key).await.ok().flatten(),
            None => memory_search_cache()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(key)
                .map(|(_, payload)| payload.clone()),
        }?;
        let cached = serde_json::from_str::<CachedFetchResult>(&payload).ok()?;
        if unix_now_secs().saturating_sub(cached.cached_at) > GOOGLE_BOOKS_CACHE_TTL_SECS {
            return None;
        }
        let base_url = Url::parse(&cached.base_url).ok()?;
        Some(FetchResult {
            records: cached.records,
            base_url,
            raw_body: cached.raw_body,
            headers: cached.headers,
            mirror_mode: cached.mirror_mode,
            mirror_id: cached.mirror_id,
        })
    }

    async fn store_search_cache(&self, key: &str, result: &FetchResult) {
        let Ok(payload) = serde_json::to_string(&CachedFetchResult {
            records: result.records.clone(),
            base_url: result.base_url.to_string(),
            raw_body: result.raw_body.clone(),
            headers: result.headers.clone(),
            mirror_mode: result.mirror_mode,
            mirror_id: result.mirror_id.clone(),
            cached_at: unix_now_secs(),
        }) else {
            return;
        };
        match &self.storage {
            Some(storage) => {
                if let Err(error) = storage.set_search_cache(key, &payload).await {
                    tracing::debug!(%error, "não foi possível gravar cache de busca no SQLite");
                }
            }
            None => {
                memory_search_cache()
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert(key.to_owned(), (Instant::now(), payload));
            }
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, RuntimeState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn cached_context(&self, id: &str) -> Option<RuntimeContext> {
        let state = self.lock_state();
        state.units.get(id).or_else(|| state.media.get(id)).cloned()
    }

    fn context_for_id(&self, id: &str) -> RuntimeContext {
        let mut context = self
            .cached_context(id)
            .unwrap_or_else(|| RuntimeContext::from_id(id));
        let parsed = RuntimeContext::from_id(id);
        context.external_ids.fill_missing_from(&parsed.external_ids);
        if context.season.is_none() {
            context.season = parsed.season;
        }
        if context.episode.is_none() {
            context.episode = parsed.episode;
        }
        context
    }

    fn remember_media(&self, id: &str, context: RuntimeContext) {
        if id.trim().is_empty() {
            return;
        }
        let mut state = self.lock_state();
        if state.media.len() > 2048 {
            state.media.clear();
        }
        state.media.insert(id.trim().to_owned(), context);
    }

    fn remember_unit(&self, id: &str, context: RuntimeContext) {
        if id.trim().is_empty() {
            return;
        }
        let mut state = self.lock_state();
        if state.units.len() > 4096 {
            state.units.clear();
        }
        state.units.insert(id.trim().to_owned(), context);
    }

    fn remember_media_item(&self, item: &MediaItem) {
        let mut context = RuntimeContext::from_catalog_item(item);
        if let Some(existing) = self.cached_context(&item.id) {
            context
                .external_ids
                .fill_missing_from(&existing.external_ids);
            if context.title.is_none() {
                context.title = existing.title;
            }
            if context.alternative_titles.is_empty() {
                context.alternative_titles = existing.alternative_titles;
            }
            if context.year.is_none() {
                context.year = existing.year;
            }
            if context.origin_mirror.is_none() {
                context.origin_mirror = existing.origin_mirror;
            }
        }
        self.remember_media(&item.id, context);
    }

    /// `true` quando algum espelho de `action` usa um placeholder canônico
    /// (`{tmdb_id}`, `{imdb_id}`, `{anilist_id}`) que o item possui.
    fn action_uses_available_canonical_id(&self, action: PluginAction, item: &MediaItem) -> bool {
        let templates: Vec<String> = if self
            .manifest
            .mirrors
            .iter()
            .any(|mirror| mirror.declares_action(action))
        {
            self.manifest
                .mirrors
                .iter()
                .flat_map(|mirror| mirror.specs_for(action))
                .map(|spec| spec.url_template)
                .collect()
        } else if let Some(endpoint) = self.manifest.endpoints.get(&action) {
            endpoint
                .specs()
                .iter()
                .map(|spec| spec.url_template.clone())
                .collect()
        } else {
            Vec::new()
        };
        for placeholder in DIRECT_ID_PLACEHOLDERS {
            if item.canonical_id(placeholder).is_none() {
                continue;
            }
            let needle = format!("{{{placeholder}}}");
            if templates.iter().any(|template| template.contains(&needle)) {
                return true;
            }
        }
        // `requires_ids` declarado também habilita a resolução direta quando o
        // template usa `{media_id}`/`{id}` canônico (ex.: IDs já prefixados).
        !self.manifest.requires_ids.is_empty()
            && self
                .manifest
                .requires_ids
                .iter()
                .any(|required| item.canonical_id(required).is_some())
            && templates
                .iter()
                .any(|template| template.contains("{media_id}") || template.contains("{id}"))
    }

    fn direct_context(&self, item: &MediaItem, unit: Option<&DirectUnitContext>) -> RuntimeContext {
        let mut runtime = RuntimeContext::from_catalog_item(item);
        runtime.media_id = Some(item.id.clone());
        if let Some(unit) = unit {
            runtime.season = unit.season;
            runtime.episode = unit.episode;
            if runtime.title.is_none() {
                runtime.title = unit.title.clone();
            }
        }
        runtime
    }

    fn base_url(&self) -> &str {
        self.manifest
            .base_url
            .as_deref()
            .map(|value| value.trim().trim_end_matches('/'))
            .unwrap_or("")
    }

    /// Headers efetivos de uma requisição/stream: `default_headers` +
    /// `Referer`/`Origin` derivados de `base_url` (quando ausentes) +
    /// `headers` do espelho/sub-provedor + `headers` específicos do endpoint,
    /// todos normalizados em minúsculas.
    fn effective_headers(
        &self,
        spec_headers: &HashMap<String, String>,
        mirror_headers: &HashMap<String, String>,
        request_url: &Url,
    ) -> HashMap<String, String> {
        let mut headers: HashMap<String, String> = self
            .manifest
            .default_headers
            .iter()
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.clone()))
            .collect();

        if !headers.contains_key("user-agent") {
            headers.insert("user-agent".to_owned(), BROWSER_USER_AGENT.to_owned());
        }

        // Referer/Origin automáticos derivados do host real do espelho.
        let derive_from = if request_url.host_str().is_some() {
            Some(request_url.clone())
        } else {
            self.manifest
                .base_url
                .as_deref()
                .and_then(|base| Url::parse(base.trim()).ok())
        };
        if let Some(parsed) = derive_from {
            if let Some(host) = parsed.host_str() {
                let origin = match parsed.port() {
                    Some(port) => format!("{}://{}:{}", parsed.scheme(), host, port),
                    None => format!("{}://{}", parsed.scheme(), host),
                };
                if !headers.contains_key("referer") {
                    headers.insert("referer".to_owned(), format!("{origin}/"));
                }
                if !headers.contains_key("origin") {
                    headers.insert("origin".to_owned(), origin);
                }
            }
        }

        for (name, value) in mirror_headers {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
        for (name, value) in spec_headers {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
        if !headers.contains_key("accept-language") {
            headers.insert(
                "accept-language".to_owned(),
                ACCEPT_LANGUAGE_PT_BR.to_owned(),
            );
        }
        if !headers.contains_key("accept") {
            headers.insert("accept".to_owned(), DEFAULT_ACCEPT_HEADER.to_owned());
        }
        if !headers.contains_key("sec-fetch-mode") {
            headers.insert("sec-fetch-mode".to_owned(), "cors".to_owned());
        }
        if !headers.contains_key("sec-fetch-dest") {
            headers.insert("sec-fetch-dest".to_owned(), "empty".to_owned());
        }
        if !headers.contains_key("sec-fetch-site") {
            let same_origin = match (
                request_url.host_str(),
                self.manifest
                    .base_url
                    .as_deref()
                    .and_then(|base| Url::parse(base.trim()).ok())
                    .and_then(|base| base.host_str().map(str::to_owned)),
            ) {
                (Some(request_host), Some(base_host)) => {
                    request_host.eq_ignore_ascii_case(&base_host)
                }
                _ => true,
            };
            headers.insert(
                "sec-fetch-site".to_owned(),
                if same_origin {
                    "same-origin"
                } else {
                    "cross-site"
                }
                .to_owned(),
            );
        }
        crate::webview::apply_session_headers(&mut headers, request_url);
        headers
    }

    fn mirror_plan(
        &self,
        action: PluginAction,
        context_media_type: Option<MediaType>,
        preferred_mirror: Option<&str>,
    ) -> Option<MirrorPlan> {
        let manifest = &self.manifest;
        let plugin_id = manifest.id.as_str();
        if !manifest
            .mirrors
            .iter()
            .any(|mirror| mirror.declares_action(action))
        {
            return None;
        }
        let compatible: Vec<MirrorConfig> = manifest
            .mirrors
            .iter()
            .filter(|mirror| mirror.declares_action(action))
            .filter(|mirror| mirror.supports_media_type(context_media_type))
            .cloned()
            .collect();
        let requested = preferred_mirror
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let requested_known =
            requested.is_some_and(|id| compatible.iter().any(|mirror| mirror.id == id));
        let diagnostics: Vec<MirrorDiagnostic> = compatible
            .iter()
            .map(|mirror| {
                let skipped_by_manual = requested_known
                    && mirror.enabled
                    && requested.is_some_and(|id| mirror.id != id);
                let (status, reason) = if !mirror.enabled {
                    (
                        "ignored_off",
                        mirror
                            .note
                            .clone()
                            .or_else(|| mirror.last_error.clone())
                            .unwrap_or_else(|| "Desativado (OFF) nas Extensões".to_owned()),
                    )
                } else if skipped_by_manual {
                    (
                        "skipped",
                        format!(
                            "Não consultado: espelho '{}' selecionado manualmente",
                            requested.unwrap_or("")
                        ),
                    )
                } else if requested.is_some_and(|id| mirror.id == id) {
                    (
                        "pending",
                        "Selecionado manualmente; aguardando consulta".to_owned(),
                    )
                } else {
                    ("pending", "Aguardando consulta".to_owned())
                };
                MirrorDiagnostic {
                    plugin_id: plugin_id.to_owned(),
                    plugin_name: manifest.name.clone(),
                    mirror_id: mirror.id.clone(),
                    mirror_name: mirror.name.clone(),
                    action: action.as_str().to_owned(),
                    enabled: mirror.enabled,
                    status: status.to_owned(),
                    elapsed_ms: 0,
                    reason: Some(reason),
                    validation_status: Some(mirror.validation_status.as_str().to_owned()),
                    http_status: None,
                    request_url: None,
                    response_snippet: None,
                }
            })
            .collect();
        let mut enabled: Vec<(usize, MirrorConfig)> = compatible
            .iter()
            .cloned()
            .enumerate()
            .filter(|(_, mirror)| mirror.enabled)
            .filter(|(_, mirror)| !requested_known || requested.is_some_and(|id| mirror.id == id))
            .collect();
        enabled.sort_by_key(|(index, mirror)| {
            let cooling = circuit_breaker::is_in_cooldown(&mirror_circuit_key(manifest, mirror));
            (
                u8::from(cooling),
                validation_rank(mirror.validation_status),
                *index,
            )
        });
        Some(MirrorPlan {
            compatible,
            diagnostics,
            enabled,
        })
    }

    async fn execute_mirror_specs(
        &self,
        action: PluginAction,
        mirror: &MirrorConfig,
        context: &TemplateContext,
        include_all_mirrors: bool,
    ) -> (
        Result<FetchResult>,
        u64,
        Option<u16>,
        bool,
        Option<String>,
        Option<String>,
    ) {
        let started = Instant::now();
        let plugin_id = self.manifest.id.as_str();
        let specs: Vec<SingleEndpointSpec> = mirror
            .specs_for(action)
            .into_iter()
            .filter(|spec| spec_matches_context(&spec.url_template, context))
            .collect();
        let had_specs = !specs.is_empty();
        if specs.is_empty() {
            return (
                Err(MythraError::Config(format!(
                    "espelho '{}' não possui template compatível com o contexto atual",
                    mirror.id
                ))),
                started.elapsed().as_millis() as u64,
                None,
                false,
                None,
                None,
            );
        }

        let google_books_cache_key =
            (action == PluginAction::Search && mirror_is_google_books(mirror)).then(|| {
                let language = context.language.to_ascii_lowercase();
                let query = context.query.to_ascii_lowercase();
                format!(
                    "google-books:{plugin_id}:{}:{}:{language}|{query}",
                    mirror.id, context.media_type
                )
            });
        if let Some(cache_key) = &google_books_cache_key {
            if let Some(mut cached) = self.load_search_cache(cache_key).await {
                cached.mirror_id = Some(mirror.id.clone());
                let snippet = Some(format!(
                    "cache local SQLite: {}",
                    snippet_300(&cached.raw_body)
                ));
                let request_url = mirror
                    .specs_for(action)
                    .iter()
                    .find_map(|spec| {
                        render_url_template(&spec.url_template, context, plugin_id).ok()
                    })
                    .map(|url| url.to_string());
                return (
                    Ok(cached),
                    (started.elapsed().as_millis() as u64).max(1),
                    Some(200),
                    had_specs,
                    request_url,
                    snippet,
                );
            }
        }

        let spec_count = specs.len();
        let mut last_error: Option<MythraError> = None;
        let mut last_empty: Option<FetchResult> = None;
        let mut last_request_url: Option<String> = None;
        let mut last_response_snippet: Option<String> = None;
        for (index, spec) in specs.into_iter().enumerate() {
            let attempted_url = render_url_template(&spec.url_template, context, plugin_id)
                .ok()
                .map(|url| url.to_string());
            if attempted_url.is_some() {
                last_request_url = attempted_url;
            }
            let configured_timeout = spec.min_timeout_ms.unwrap_or(DEFAULT_ENDPOINT_TIMEOUT_MS);
            let timeout_ms =
                effective_action_timeout_ms_for(action, configured_timeout, include_all_mirrors);
            let result = self
                .request_single_endpoint(
                    action,
                    &spec,
                    context,
                    timeout_ms,
                    &mirror.headers,
                    mirror.mode,
                    mirror_is_google_books(mirror),
                )
                .await;
            match result {
                Ok(mut result) if !result_is_empty(&result) || mirror.mode != MirrorMode::Auto => {
                    result.mirror_id = Some(mirror.id.clone());
                    if let Some(cache_key) = &google_books_cache_key {
                        if !result_is_empty(&result) {
                            self.store_search_cache(cache_key, &result).await;
                        }
                    }
                    let snippet = Some(snippet_300(&result.raw_body));
                    return (
                        Ok(result),
                        (started.elapsed().as_millis() as u64).max(1),
                        Some(200),
                        had_specs,
                        last_request_url,
                        snippet,
                    );
                }
                Ok(mut result) => {
                    result.mirror_id = Some(mirror.id.clone());
                    last_response_snippet = Some(snippet_300(&result.raw_body));
                    if spec_count > 1 {
                        tracing::debug!(
                            plugin = %plugin_id,
                            action = action.as_str(),
                            mirror = %mirror.id,
                            spec_index = index,
                            "template retornou lista vazia; tentando próximo template do espelho"
                        );
                    }
                    last_empty = Some(result);
                    last_error = None;
                }
                Err(error) => {
                    last_response_snippet = Some(snippet_300(&error.to_string()));
                    if spec_count > 1 {
                        tracing::warn!(
                            plugin = %plugin_id,
                            action = action.as_str(),
                            mirror = %mirror.id,
                            spec_index = index,
                            timeout_ms,
                            %error,
                            "falha em template do espelho; tentando próximo template"
                        );
                    }
                    last_error = Some(error);
                }
            }
        }
        let elapsed_ms = if had_specs {
            (started.elapsed().as_millis() as u64).max(1)
        } else {
            started.elapsed().as_millis() as u64
        };
        if let Some(empty) = last_empty {
            (
                Ok(empty),
                elapsed_ms,
                Some(200),
                had_specs,
                last_request_url,
                last_response_snippet,
            )
        } else if let Some(error) = last_error {
            let status = error_http_status(&error);
            (
                Err(error),
                elapsed_ms,
                status,
                had_specs,
                last_request_url,
                last_response_snippet,
            )
        } else {
            (
                Err(MythraError::Config(format!(
                    "espelho '{}' não retornou resposta",
                    mirror.id
                ))),
                elapsed_ms,
                None,
                had_specs,
                last_request_url,
                last_response_snippet,
            )
        }
    }

    async fn execute_mirrors_parallel(
        &self,
        action: PluginAction,
        context: &TemplateContext,
        enabled_mirrors: Vec<(usize, MirrorConfig)>,
        diagnostics: &mut [MirrorDiagnostic],
        include_all_mirrors: bool,
    ) -> Vec<MirrorFetchOutcome> {
        let parallel_started = Instant::now();
        let assigned_indices: Vec<usize> = enabled_mirrors
            .iter()
            .filter(|(_, mirror)| mirror.enabled)
            .map(|(index, _)| *index)
            .collect();
        let mirror_timeout_cap_ms =
            effective_action_timeout_ms_for(action, u64::MAX, include_all_mirrors);

        // Se há pelo menos um espelho saudável (fora de cooldown), espelhos em
        // cooldown são ignorados nesta consulta. Se todos estiverem em
        // cooldown, tenta novamente para permitir recuperação automática.
        // No modo "Testar todos (sem pular)" nenhum espelho habilitado é pulado.
        let candidates: Vec<(usize, MirrorConfig, String)> = enabled_mirrors
            .into_iter()
            .filter(|(_, mirror)| mirror.enabled)
            .map(|(index, mirror)| {
                let key = mirror_circuit_key(&self.manifest, &mirror);
                (index, mirror, key)
            })
            .collect();
        let any_healthy = candidates
            .iter()
            .any(|(_, _, key)| !circuit_breaker::is_in_cooldown(key));
        let mut active = Vec::with_capacity(candidates.len());
        for (compat_index, mirror, key) in candidates {
            if any_healthy && !include_all_mirrors {
                if let Some(remaining) = circuit_breaker::cooldown_remaining(&key) {
                    if let Some(slot) = diagnostics.get_mut(compat_index) {
                        slot.status = "cooldown".to_owned();
                        slot.elapsed_ms = 0;
                        slot.http_status = None;
                        slot.reason = Some(format!(
                            "Em cooldown ({}) após falhas consecutivas; espelho saudável priorizado",
                            format_cooldown(remaining)
                        ));
                    }
                    continue;
                }
            }
            active.push((compat_index, mirror, key));
        }

        let mut futures: FuturesUnordered<_> = active
            .into_iter()
            .map(|(compat_index, mirror, circuit_key)| async move {
                let mirror_started = Instant::now();
                let (result, elapsed_ms, http_status, had_specs, request_url, response_snippet) =
                    match tokio::time::timeout(
                        Duration::from_millis(mirror_timeout_cap_ms),
                        self.execute_mirror_specs(action, &mirror, context, include_all_mirrors),
                    )
                    .await
                    {
                        Ok(outcome) => outcome,
                        Err(_) => (
                            Err(MythraError::Upstream(format!(
                                "espelho '{}' excedeu o timeout de {} ms",
                                mirror.id, mirror_timeout_cap_ms
                            ))),
                            (mirror_started.elapsed().as_millis() as u64).max(1),
                            None,
                            true,
                            None,
                            Some(format!("timeout de {} ms", mirror_timeout_cap_ms)),
                        ),
                    };
                MirrorFetchOutcome {
                    compat_index,
                    circuit_key,
                    mirror_name: mirror.name.clone(),
                    validation_status: mirror.validation_status,
                    allow_unsandboxed: mirror.allow_unsandboxed,
                    mirror_mode: mirror.mode,
                    result,
                    elapsed_ms: elapsed_ms.max(1),
                    http_status,
                    had_specs,
                    request_url,
                    response_snippet,
                }
            })
            .collect();

        // Coleta em streaming: assim que um espelho saudável responde, espera
        // apenas uma janela curta de graça para agregar os demais saudáveis que
        // já estão quase prontos; espelhos lentos/travados são cancelados sem
        // consumir o timeout máximo.
        let mut outcomes: Vec<MirrorFetchOutcome> = Vec::new();
        let mut completed: HashSet<usize> = HashSet::new();
        let mut grace_deadline: Option<Instant> = None;
        loop {
            let next = match grace_deadline {
                Some(deadline) => {
                    tokio::select! {
                        biased;
                        outcome = futures.next() => outcome,
                        _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => None,
                    }
                }
                None => futures.next().await,
            };
            let Some(outcome) = next else {
                break;
            };
            completed.insert(outcome.compat_index);
            let viable = match &outcome.result {
                Ok(result) => !result_is_empty(result) || outcome.mirror_mode != MirrorMode::Auto,
                Err(_) => false,
            };
            outcomes.push(outcome);
            if viable && !include_all_mirrors && grace_deadline.is_none() {
                grace_deadline =
                    Some(Instant::now() + Duration::from_millis(PARALLEL_MIRROR_GRACE_MS));
            }
        }
        for outcome in &outcomes {
            record_mirror_circuit_outcome(&outcome.circuit_key, &outcome.result);
        }
        outcomes.sort_by_key(|outcome| {
            (
                validation_rank(outcome.validation_status),
                outcome.compat_index,
            )
        });

        for outcome in &outcomes {
            if let Some(slot) = diagnostics.get_mut(outcome.compat_index) {
                slot.elapsed_ms = outcome.elapsed_ms.max(1);
                slot.http_status = outcome.http_status;
                slot.request_url = outcome.request_url.clone();
                slot.response_snippet = outcome.response_snippet.clone();
                match &outcome.result {
                    Ok(result)
                        if result_is_empty(result) && outcome.mirror_mode == MirrorMode::Auto =>
                    {
                        slot.status = "empty".to_owned();
                        slot.reason = Some("Lista vazia".to_owned());
                    }
                    Ok(result) => {
                        slot.status = "ok".to_owned();
                        slot.reason = Some(if result.records.is_empty() {
                            "Resposta recebida do espelho".to_owned()
                        } else {
                            format!("Retornou {} registro(s)", result.records.len())
                        });
                    }
                    Err(error) => {
                        slot.status = "failed".to_owned();
                        slot.reason = Some(if !outcome.had_specs {
                            "Nenhum template compatível com o contexto atual".to_owned()
                        } else {
                            diagnostic_reason(error)
                        });
                    }
                }
            }
        }

        let elapsed_ms = (parallel_started.elapsed().as_millis() as u64).max(1);
        for index in assigned_indices {
            if completed.contains(&index) {
                continue;
            }
            if let Some(slot) = diagnostics.get_mut(index) {
                if slot.status == "pending" {
                    slot.status = "skipped".to_owned();
                    slot.elapsed_ms = elapsed_ms;
                    slot.http_status = None;
                    slot.reason = Some(
                        "Não aguardado: outro espelho já retornou resultado válido".to_owned(),
                    );
                }
            }
        }
        outcomes
    }

    fn requested_mirror_for_context(
        &self,
        action: PluginAction,
        context: &TemplateContext,
    ) -> Option<String> {
        if !matches!(
            action,
            PluginAction::Details | PluginAction::Chapters | PluginAction::Pages
        ) {
            return None;
        }
        let media_type = context.media_type.parse::<MediaType>().ok()?;
        if !media_type.is_reading() {
            return None;
        }
        infer_reading_mirror(&self.manifest, action, context)
    }

    async fn request_endpoint(
        &self,
        action: PluginAction,
        context: &TemplateContext,
        options: &RequestOptions,
    ) -> Result<FetchResult> {
        let manifest = &self.manifest;
        let plugin_id = manifest.id.as_str();
        let context_media_type = context.media_type.parse::<MediaType>().ok();
        let mut last_error: Option<MythraError> = None;
        let mut last_empty: Option<FetchResult> = None;
        let inferred_mirror = if options.mirror_id().is_none() {
            self.requested_mirror_for_context(action, context)
        } else {
            None
        };
        let effective_requested = options.mirror_id().or(inferred_mirror.as_deref());

        if let Some(plan) = self.mirror_plan(action, context_media_type, effective_requested) {
            let compatible_mirrors = plan.compatible;
            let mut diagnostics = plan.diagnostics;
            let enabled_mirrors = plan.enabled;
            if enabled_mirrors.is_empty() {
                store_diagnostics(plugin_id, action, &diagnostics);
                let reason = if let Some(requested) = options.mirror_id() {
                    if compatible_mirrors
                        .iter()
                        .any(|mirror| mirror.id == requested)
                    {
                        format!("o espelho '{requested}' selecionado está desativado (OFF)")
                    } else if compatible_mirrors.is_empty() {
                        "nenhum espelho compatível com o nicho".to_owned()
                    } else {
                        "todos os espelhos estão desativados (OFF)".to_owned()
                    }
                } else if compatible_mirrors.is_empty() {
                    "nenhum espelho compatível com o nicho".to_owned()
                } else {
                    "todos os espelhos estão desativados (OFF)".to_owned()
                };
                return Err(MythraError::Config(format!(
                    "plugin '{plugin_id}': nenhum espelho habilitado para o endpoint '{}' ({reason}). Abra Extensões para reativar um espelho.",
                    action.as_str()
                )));
            }

            let mut outcomes = self
                .execute_mirrors_parallel(
                    action,
                    context,
                    enabled_mirrors,
                    &mut diagnostics,
                    options.include_all_mirrors(),
                )
                .await;
            outcomes.sort_by_key(|outcome| {
                (
                    validation_rank(outcome.validation_status),
                    outcome.compat_index,
                )
            });
            let mut primary: Option<FetchResult> = None;
            let mut last_empty: Option<FetchResult> = None;
            let mut last_error: Option<MythraError> = None;
            for outcome in outcomes {
                match outcome.result {
                    Ok(fetch) => {
                        let effectively_empty =
                            result_is_empty(&fetch) && outcome.mirror_mode == MirrorMode::Auto;
                        if effectively_empty {
                            if last_empty.is_none() {
                                last_empty = Some(fetch);
                            }
                        } else if let Some(primary_fetch) = primary.as_mut() {
                            merge_fetch_result(primary_fetch, fetch);
                        } else {
                            primary = Some(fetch);
                        }
                    }
                    Err(error) => {
                        if last_error.is_none() {
                            last_error = Some(error);
                        }
                    }
                }
            }
            store_diagnostics(plugin_id, action, &diagnostics);
            if let Some(primary) = primary {
                return Ok(primary);
            }
            if let Some(empty) = last_empty {
                return Ok(empty);
            }
            if let Some(error) = last_error {
                return Err(error);
            }
            return Err(MythraError::Config(format!(
                "plugin '{plugin_id}': nenhum espelho respondeu ao endpoint '{}'",
                action.as_str()
            )));
        }

        store_diagnostics(plugin_id, action, &[]);
        let endpoint = manifest.endpoints.get(&action).ok_or_else(|| {
            MythraError::UnsupportedMediaType(format!(
                "plugin '{plugin_id}' não declara o endpoint '{}'",
                action.as_str()
            ))
        })?;
        let specs = endpoint.specs();
        if specs.is_empty() {
            return Err(MythraError::Config(format!(
                "plugin '{plugin_id}': endpoint '{}' não possui espelhos configurados",
                action.as_str()
            )));
        }
        let default_timeout_ms = endpoint.default_timeout_ms();
        let empty_mirror_headers = HashMap::new();
        for (index, spec) in specs.iter().enumerate() {
            if !spec_matches_context(&spec.url_template, context) {
                continue;
            }
            let configured_timeout = spec
                .min_timeout_ms
                .or(default_timeout_ms)
                .unwrap_or(DEFAULT_ENDPOINT_TIMEOUT_MS);
            let timeout_ms = effective_action_timeout_ms(action, configured_timeout);
            match self
                .request_single_endpoint(
                    action,
                    spec,
                    context,
                    timeout_ms,
                    &empty_mirror_headers,
                    MirrorMode::Auto,
                    false,
                )
                .await
            {
                Ok(result) => {
                    if result_is_empty(&result) {
                        if specs.len() > 1 {
                            tracing::debug!(
                                plugin = %plugin_id,
                                action = action.as_str(),
                                mirror = index,
                                "endpoint retornou lista vazia; tentando próximo fallback"
                            );
                        }
                        last_empty = Some(result);
                        last_error = None;
                        continue;
                    }
                    return Ok(result);
                }
                Err(error) => {
                    if specs.len() > 1 {
                        tracing::warn!(
                            plugin = %plugin_id,
                            action = action.as_str(),
                            mirror = index,
                            timeout_ms,
                            %error,
                            "falha em espelho do plugin; tentando próximo fallback"
                        );
                    }
                    last_error = Some(error);
                }
            }
        }

        if let Some(empty) = last_empty {
            Ok(empty)
        } else if let Some(error) = last_error {
            Err(error)
        } else {
            Err(MythraError::Config(format!(
                "plugin '{plugin_id}': nenhum espelho respondeu ao endpoint '{}'",
                action.as_str()
            )))
        }
    }

    async fn resolve_streams_request(
        &self,
        context: &TemplateContext,
        options: &RequestOptions,
    ) -> Result<Vec<StreamSource>> {
        let manifest = &self.manifest;
        let plugin_id = manifest.id.as_str();
        let action = PluginAction::Streams;
        let context_media_type = context.media_type.parse::<MediaType>().ok();
        let Some(plan) = self.mirror_plan(action, context_media_type, options.mirror_id()) else {
            let result = self.request_endpoint(action, context, options).await?;
            return self.resolve_streams_result(result, false).await;
        };
        let compatible_mirrors = plan.compatible;
        let mut diagnostics = plan.diagnostics;
        let enabled_mirrors = plan.enabled;

        if enabled_mirrors.is_empty() {
            store_diagnostics(plugin_id, action, &diagnostics);
            let reason = if let Some(requested) = options.mirror_id() {
                if compatible_mirrors
                    .iter()
                    .any(|mirror| mirror.id == requested)
                {
                    format!("o espelho '{requested}' selecionado está desativado (OFF)")
                } else if compatible_mirrors.is_empty() {
                    "nenhum espelho compatível com o nicho".to_owned()
                } else {
                    "todos os espelhos estão desativados (OFF)".to_owned()
                }
            } else if compatible_mirrors.is_empty() {
                "nenhum espelho compatível com o nicho".to_owned()
            } else {
                "todos os espelhos estão desativados (OFF)".to_owned()
            };
            return Err(MythraError::Config(format!(
                "plugin '{plugin_id}': nenhum espelho habilitado para o endpoint '{}' ({reason}). Abra Extensões para reativar um espelho.",
                action.as_str()
            )));
        }

        let mut all_streams: Vec<StreamSource> = Vec::new();
        let mut seen_urls: HashSet<String> = HashSet::new();
        let mut last_error: Option<MythraError> = None;
        let (kairou_mirrors, other_mirrors): (Vec<_>, Vec<_>) = enabled_mirrors
            .into_iter()
            .filter(|(_, mirror)| mirror.enabled)
            .partition(|(_, mirror)| mirror.id.eq_ignore_ascii_case("kairou"));
        let other_healthy_exists = other_mirrors.iter().any(|(_, mirror)| {
            let key = mirror_circuit_key(&self.manifest, mirror);
            !circuit_breaker::is_in_cooldown(&key)
        });

        // Kairou roda em tarefa própria (paralelo com os demais espelhos) e
        // com timeout curto/configurável. A latência só é medida depois do
        // await completo, nunca antes da requisição.
        let mut kairou_tasks = Vec::new();
        let include_all_mirrors = options.include_all_mirrors();
        for (compat_index, mirror) in kairou_mirrors {
            let circuit_key = mirror_circuit_key(&self.manifest, &mirror);
            if other_healthy_exists && !include_all_mirrors {
                if let Some(remaining) = circuit_breaker::cooldown_remaining(&circuit_key) {
                    if let Some(slot) = diagnostics.get_mut(compat_index) {
                        slot.status = "cooldown".to_owned();
                        slot.elapsed_ms = 0;
                        slot.http_status = None;
                        slot.reason = Some(format!(
                            "Em cooldown ({}) após falhas consecutivas; espelho saudável priorizado",
                            format_cooldown(remaining)
                        ));
                    }
                    continue;
                }
            }
            let specs: Vec<SingleEndpointSpec> = mirror
                .specs_for(action)
                .into_iter()
                .filter(|spec| spec_matches_context(&spec.url_template, context))
                .collect();
            let url = specs
                .iter()
                .find_map(|spec| render_url_template(&spec.url_template, context, plugin_id).ok())
                .map(|url| url.to_string())
                .unwrap_or_else(|| fallback_kairou_url(context));
            let configured_timeout = specs
                .iter()
                .filter_map(|spec| spec.min_timeout_ms)
                .min()
                .unwrap_or(DEFAULT_ENDPOINT_TIMEOUT_MS);
            let timeout_ms =
                effective_action_timeout_ms_for(action, configured_timeout, include_all_mirrors);
            let client = self.client.clone();
            let request_url = url.clone();
            let allow_unsandboxed = mirror.allow_unsandboxed;
            let started = Instant::now();
            let handle = tokio::spawn(async move {
                match tokio::time::timeout(
                    Duration::from_millis(timeout_ms.max(1)),
                    crate::kairou::fetch_streams(
                        &client,
                        &request_url,
                        allow_unsandboxed,
                        timeout_ms,
                    ),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => Err(MythraError::Upstream(format!(
                        "Kairou nativo excedeu o timeout de {timeout_ms} ms"
                    ))),
                }
            });
            kairou_tasks.push((compat_index, url, started, timeout_ms, handle, circuit_key));
        }

        let outcomes = if other_mirrors.is_empty() {
            Vec::new()
        } else {
            self.execute_mirrors_parallel(
                action,
                context,
                other_mirrors,
                &mut diagnostics,
                include_all_mirrors,
            )
            .await
        };
        let other_has_viable = outcomes.iter().any(|outcome| match &outcome.result {
            Ok(result) => !result_is_empty(result) || outcome.mirror_mode != MirrorMode::Auto,
            Err(_) => false,
        });

        for (compat_index, url, started, _timeout_ms, handle, circuit_key) in kairou_tasks {
            if !include_all_mirrors && other_has_viable && !handle.is_finished() {
                handle.abort();
                let elapsed_ms = (started.elapsed().as_millis() as u64).max(1);
                if let Some(slot) = diagnostics.get_mut(compat_index) {
                    slot.status = "skipped".to_owned();
                    slot.elapsed_ms = elapsed_ms;
                    slot.http_status = None;
                    slot.reason = Some(
                        "Não aguardado: outro espelho já retornou resultado válido".to_owned(),
                    );
                    slot.request_url = Some(url);
                }
                continue;
            }
            let result = match handle.await {
                Ok(result) => result,
                Err(join_error) => Err(MythraError::Upstream(format!(
                    "Kairou nativo: tarefa interrompida: {join_error}"
                ))),
            };
            match &result {
                Ok(_) => circuit_breaker::record_success(&circuit_key),
                Err(error) => {
                    if let Some(kind) = classify_mirror_failure(error) {
                        if circuit_breaker::record_failure(&circuit_key, kind) {
                            tracing::info!(
                                circuit = %circuit_key,
                                failure = kind.as_str(),
                                "circuit breaker aberto: espelho entrou em cooldown"
                            );
                        }
                    }
                }
            }
            match result {
                Ok(fetched) => {
                    let streams = fetched.streams;
                    let count = streams.len();
                    // Medido sempre depois do await completo (inclui PoW/retries);
                    // fallback para totalLatencyMs apenas se o relógio local marcar 0 ms.
                    let raw_elapsed_ms = started.elapsed().as_millis() as u64;
                    let elapsed_ms =
                        kairou_resolved_elapsed_ms(raw_elapsed_ms, fetched.reported_latency_ms);
                    if let Some(slot) = diagnostics.get_mut(compat_index) {
                        slot.status = "ok".to_owned();
                        slot.elapsed_ms = elapsed_ms;
                        slot.http_status = Some(200);
                        slot.reason = Some(format!("Kairou nativo retornou {count} fonte(s)"));
                        slot.request_url = Some(url.clone());
                        slot.response_snippet = Some(fetched.response_snippet);
                    }
                    for stream in streams {
                        if seen_urls.insert(stream.url.clone()) {
                            all_streams.push(stream);
                        }
                    }
                }
                Err(error) => {
                    let elapsed_ms = (started.elapsed().as_millis() as u64).max(1);
                    if let Some(slot) = diagnostics.get_mut(compat_index) {
                        slot.status = "failed".to_owned();
                        slot.elapsed_ms = elapsed_ms;
                        slot.http_status = error_http_status(&error);
                        slot.reason = Some(diagnostic_reason(&error));
                        slot.request_url = Some(url.clone());
                        slot.response_snippet = Some(snippet_300(&error.to_string()));
                    }
                    if last_error.is_none() {
                        last_error = Some(error);
                    }
                }
            }
        }
        for outcome in outcomes {
            match outcome.result {
                Ok(fetch_result) => {
                    let endpoint_empty =
                        result_is_empty(&fetch_result) && outcome.mirror_mode == MirrorMode::Auto;
                    match self
                        .resolve_streams_result(fetch_result, outcome.allow_unsandboxed)
                        .await
                    {
                        Ok(streams) if !streams.is_empty() => {
                            let count = streams.len();
                            if let Some(slot) = diagnostics.get_mut(outcome.compat_index) {
                                slot.status = "ok".to_owned();
                                slot.elapsed_ms = outcome.elapsed_ms;
                                slot.http_status = outcome.http_status.or(Some(200));
                                slot.reason = Some(format!("Retornou {count} fonte(s)"));
                            }
                            for stream in streams {
                                if seen_urls.insert(stream.url.clone()) {
                                    all_streams.push(stream);
                                }
                            }
                        }
                        Ok(_) => {
                            if let Some(slot) = diagnostics.get_mut(outcome.compat_index) {
                                slot.status = "empty".to_owned();
                                slot.elapsed_ms = outcome.elapsed_ms;
                                slot.reason = Some("Lista vazia".to_owned());
                            }
                            if last_error.is_none() {
                                last_error = Some(MythraError::InvalidResponse(format!(
                                    "Plugin '{}': espelho '{}' retornou lista vazia",
                                    plugin_id, outcome.mirror_name
                                )));
                            }
                        }
                        Err(error) => {
                            if let Some(slot) = diagnostics.get_mut(outcome.compat_index) {
                                slot.elapsed_ms = outcome.elapsed_ms;
                                slot.http_status =
                                    outcome.http_status.or(error_http_status(&error));
                                if endpoint_empty {
                                    slot.status = "empty".to_owned();
                                    slot.reason = Some("Lista vazia".to_owned());
                                } else {
                                    slot.status = "failed".to_owned();
                                    slot.reason = Some(diagnostic_reason(&error));
                                }
                            }
                            if last_error.is_none() {
                                last_error = Some(error);
                            }
                        }
                    }
                }
                Err(error) => {
                    if let Some(slot) = diagnostics.get_mut(outcome.compat_index) {
                        slot.elapsed_ms = outcome.elapsed_ms;
                        slot.http_status = outcome.http_status;
                        slot.status = "failed".to_owned();
                        slot.reason = Some(if !outcome.had_specs {
                            "Nenhum template compatível com o contexto atual".to_owned()
                        } else {
                            diagnostic_reason(&error)
                        });
                    }
                    if last_error.is_none() {
                        last_error = Some(error);
                    }
                }
            }
        }
        store_diagnostics(plugin_id, action, &diagnostics);
        if !all_streams.is_empty() {
            return Ok(all_streams);
        }
        if let Some(error) = last_error {
            return Err(error);
        }
        Err(MythraError::Config(format!(
            "plugin '{plugin_id}': nenhum espelho respondeu ao endpoint '{}'",
            action.as_str()
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_single_endpoint(
        &self,
        action: PluginAction,
        spec: &SingleEndpointSpec,
        context: &TemplateContext,
        timeout_ms: u64,
        mirror_headers: &HashMap<String, String>,
        mirror_mode: MirrorMode,
        is_google_books_mirror: bool,
    ) -> Result<FetchResult> {
        let manifest = &self.manifest;
        let plugin_id = manifest.id.as_str();
        let mut request_url = render_url_template(&spec.url_template, context, plugin_id)?;
        let is_google_books = is_google_books_mirror || is_google_books_url(&request_url);
        if is_google_books {
            let has_key = request_url
                .query_pairs()
                .any(|(name, _)| name.eq_ignore_ascii_case("key"));
            if !has_key {
                let api_key = self
                    .google_books_api_key
                    .clone()
                    .or_else(google_books_api_key);
                if let Some(api_key) = api_key {
                    request_url.query_pairs_mut().append_pair("key", &api_key);
                }
            }
        }
        let method = match spec.method {
            HttpMethod::Get => Method::GET,
            HttpMethod::Post => Method::POST,
        };
        let body_payload = if spec.method == HttpMethod::Post {
            match &spec.body_template {
                Some(body_template) => {
                    Some(render_body_template(body_template, context, plugin_id)?)
                }
                None => None,
            }
        } else {
            None
        };
        let expects_json = matches!(spec.extractor, ExtractorRule::JsonPath { .. })
            && !matches!(mirror_mode, MirrorMode::Embed | MirrorMode::Stremio);
        let mut kairou_retry_available = crate::kairou::is_kairou_url(&request_url);
        let mut webview_attempted = false;
        let kairou_url = kairou_retry_available;
        let mut google_books_429_attempts = 0u32;
        let (body, base_url, effective_headers) = loop {
            let effective_headers =
                self.effective_headers(&spec.headers, mirror_headers, &request_url);
            let mut header_pairs: Vec<(HeaderName, HeaderValue)> = Vec::new();
            for (name, value) in &effective_headers {
                let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                    MythraError::Config(format!(
                        "plugin '{plugin_id}': header efetivo inválido '{name}': {error}"
                    ))
                })?;
                let header_value = HeaderValue::from_str(value).map_err(|error| {
                    MythraError::Config(format!(
                        "plugin '{plugin_id}': valor inválido para header '{name}': {error}"
                    ))
                })?;
                header_pairs.push((header_name, header_value));
            }
            if body_payload.is_some() && !effective_headers.contains_key("content-type") {
                header_pairs.push((CONTENT_TYPE, HeaderValue::from_static("application/json")));
            }
            let mut request = self
                .request_client()
                .request(method.clone(), request_url.clone())
                .timeout(Duration::from_millis(timeout_ms.max(1)));
            for (header_name, header_value) in &header_pairs {
                request = request.header(header_name.clone(), header_value.clone());
            }
            if let Some(body) = &body_payload {
                request = request.body(body.clone());
            }
            let is_kairou = crate::kairou::is_kairou_url(&request_url);
            if is_kairou {
                let cookie = crate::kairou::ensure_session(&self.client, timeout_ms).await?;
                request = request.header(COOKIE, cookie);
            }
            let response = request.send().await.map_err(|error| {
                MythraError::Upstream(format!(
                    "plugin '{plugin_id}': falha na requisição ao endpoint '{}': {error}",
                    action.as_str()
                ))
            })?;
            let status = response.status();
            if is_google_books
                && status == reqwest::StatusCode::TOO_MANY_REQUESTS
                && google_books_429_attempts + 1 < GOOGLE_BOOKS_MAX_ATTEMPTS
            {
                let delay = parse_retry_after_ms(response.headers())
                    .map(Duration::from_millis)
                    .unwrap_or_else(|| {
                        Duration::from_millis(google_books_backoff_ms(google_books_429_attempts))
                    });
                drop(response);
                google_books_429_attempts += 1;
                tracing::debug!(
                    plugin = %plugin_id,
                    attempt = google_books_429_attempts,
                    delay_ms = delay.as_millis() as u64,
                    "Google Books retornou HTTP 429; aplicando exponential backoff"
                );
                tokio::time::sleep(delay).await;
                continue;
            }
            if kairou_retry_available && status == reqwest::StatusCode::FORBIDDEN {
                kairou_retry_available = false;
                crate::kairou::invalidate_session().await;
                tracing::debug!(
                    plugin = %plugin_id,
                    "Kairou respondeu 403; renovando sessão PoW e tentando novamente"
                );
                continue;
            }
            let response_headers = response.headers().clone();
            let final_url = response.url().clone();
            if !status.is_success() {
                let error_body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES, plugin_id)
                    .await
                    .unwrap_or_default();
                let snippet: String = String::from_utf8_lossy(&error_body)
                    .chars()
                    .take(240)
                    .collect();
                let issue = classify_response_issue(
                    Some(status.as_u16()),
                    &response_headers,
                    &error_body,
                    expects_json,
                );
                let allows_webview = matches!(
                    issue,
                    Some(ChallengeKind::Cloudflare) | Some(ChallengeKind::HttpBlocked(403 | 429))
                );
                if allows_webview && !webview_attempted && !kairou_url && !is_google_books {
                    webview_attempted = true;
                    if let Some(fallback) = self
                        .try_webview_fallback(&request_url, issue.unwrap(), timeout_ms)
                        .await
                    {
                        webview::remember_webview_session(request_url.as_str(), &fallback);
                        if action == PluginAction::Streams {
                            if let Some(embed_url) = fallback
                                .embed_url
                                .as_deref()
                                .and_then(|value| Url::parse(value).ok())
                                .filter(|url| {
                                    matches!(url.scheme(), "http" | "https")
                                        && url.host_str().is_some()
                                })
                            {
                                let mut record = HashMap::new();
                                record.insert("url".to_owned(), embed_url.to_string());
                                record.insert("quality".to_owned(), "auto".to_owned());
                                return Ok(FetchResult {
                                    records: vec![record],
                                    base_url: embed_url,
                                    raw_body: String::new(),
                                    headers: effective_headers,
                                    mirror_mode,
                                    mirror_id: None,
                                });
                            }
                        }
                        if let Some(html) =
                            fallback.html.clone().filter(|html| !html.trim().is_empty())
                        {
                            let resolved_url = fallback
                                .final_url
                                .as_deref()
                                .and_then(|value| Url::parse(value).ok())
                                .unwrap_or_else(|| request_url.clone());
                            break (html.into_bytes(), resolved_url, effective_headers);
                        }
                        if let Some(next) = fallback
                            .final_url
                            .as_deref()
                            .and_then(|value| Url::parse(value).ok())
                        {
                            if matches!(next.scheme(), "http" | "https")
                                && next.host_str().is_some()
                                && next != request_url
                            {
                                request_url = next;
                            }
                        }
                        continue;
                    }
                }
                let detail = match issue {
                    Some(kind) => format!(
                        "{}: {}",
                        kind.label(),
                        if snippet.trim().is_empty() {
                            "corpo vazio".to_owned()
                        } else {
                            snippet
                        }
                    ),
                    None => {
                        if snippet.trim().is_empty() {
                            "corpo vazio".to_owned()
                        } else {
                            snippet
                        }
                    }
                };
                return Err(MythraError::UpstreamStatus {
                    provider: plugin_id.to_owned(),
                    status: status.as_u16(),
                    message: format!("endpoint '{}': {detail}", action.as_str()),
                });
            }
            let mut response_body =
                read_body_limited(response, MAX_PLUGIN_RESPONSE_BYTES, plugin_id).await?;
            if action == PluginAction::Search {
                let filtered = filter_book_search_body(&response_body);
                if filtered != response_body {
                    response_body = filtered;
                }
            }
            if let Some(issue) = classify_response_issue(
                Some(status.as_u16()),
                &response_headers,
                &response_body,
                expects_json,
            ) {
                if matches!(issue, ChallengeKind::Cloudflare) && !webview_attempted {
                    webview_attempted = true;
                    if let Some(fallback) = self
                        .try_webview_fallback(&request_url, issue, timeout_ms)
                        .await
                    {
                        webview::remember_webview_session(request_url.as_str(), &fallback);
                        if action == PluginAction::Streams {
                            if let Some(embed_url) = fallback
                                .embed_url
                                .as_deref()
                                .and_then(|value| Url::parse(value).ok())
                                .filter(|url| {
                                    matches!(url.scheme(), "http" | "https")
                                        && url.host_str().is_some()
                                })
                            {
                                let mut record = HashMap::new();
                                record.insert("url".to_owned(), embed_url.to_string());
                                record.insert("quality".to_owned(), "auto".to_owned());
                                return Ok(FetchResult {
                                    records: vec![record],
                                    base_url: embed_url,
                                    raw_body: String::new(),
                                    headers: effective_headers,
                                    mirror_mode,
                                    mirror_id: None,
                                });
                            }
                        }
                        if let Some(html) =
                            fallback.html.clone().filter(|html| !html.trim().is_empty())
                        {
                            let resolved_url = fallback
                                .final_url
                                .as_deref()
                                .and_then(|value| Url::parse(value).ok())
                                .unwrap_or_else(|| request_url.clone());
                            break (html.into_bytes(), resolved_url, effective_headers);
                        }
                        if let Some(next) = fallback
                            .final_url
                            .as_deref()
                            .and_then(|value| Url::parse(value).ok())
                        {
                            if matches!(next.scheme(), "http" | "https")
                                && next.host_str().is_some()
                                && next != request_url
                            {
                                request_url = next;
                            }
                        }
                        continue;
                    }
                }
                if matches!(issue, ChallengeKind::UnexpectedHtml) {
                    return Err(MythraError::InvalidResponse(format!(
                        "plugin '{plugin_id}': endpoint '{}' retornou HTML inesperado em endpoint JSON",
                        action.as_str()
                    )));
                }
                return Err(MythraError::InvalidResponse(format!(
                    "plugin '{plugin_id}': endpoint '{}' retornou página de desafio/Cloudflare",
                    action.as_str()
                )));
            }
            break (response_body, final_url, effective_headers);
        };
        let raw_body = String::from_utf8_lossy(&body).into_owned();

        let extraction = match &spec.extractor {
            ExtractorRule::JsonPath {
                root_path,
                fields,
                image_url_template,
                value_maps,
            } => serde_json::from_slice::<Value>(&body)
                .map_err(|error| {
                    MythraError::InvalidResponse(format!(
                        "plugin '{plugin_id}': resposta JSON inválida em '{}': {error}",
                        action.as_str()
                    ))
                })
                .and_then(|root| {
                    extract_json_records(
                        &root,
                        root_path,
                        fields,
                        image_url_template.as_deref(),
                        value_maps,
                        plugin_id,
                    )
                }),
            ExtractorRule::HtmlCss {
                item_selector,
                fields,
                ..
            } => extract_html_records(&raw_body, item_selector, fields, plugin_id),
            ExtractorRule::Regex { pattern, fields } => Regex::new(pattern)
                .map_err(|error| {
                    MythraError::InvalidResponse(format!(
                        "plugin '{plugin_id}': regex inválido em '{}': {error}",
                        action.as_str()
                    ))
                })
                .and_then(|regex| extract_regex_records(&regex, &raw_body, fields, plugin_id)),
        };
        let records = match extraction {
            Ok(records) => records,
            // Em espelhos `embed`/`stremio` o corpo bruto (HTML do player ou
            // JSON Stremio) é a fonte principal: um extrator que não casa com
            // o formato não deve abortar a resolução nem a validação.
            Err(error) if matches!(mirror_mode, MirrorMode::Embed | MirrorMode::Stremio) => {
                tracing::debug!(
                    plugin = %plugin_id,
                    action = action.as_str(),
                    %error,
                    "extrator não produziu registros em espelho embed/stremio; usando corpo bruto"
                );
                Vec::new()
            }
            Err(error) => return Err(error),
        };

        Ok(FetchResult {
            records,
            base_url,
            raw_body,
            headers: effective_headers,
            mirror_mode,
            mirror_id: None,
        })
    }

    async fn try_webview_fallback(
        &self,
        url: &Url,
        issue: ChallengeKind,
        timeout_ms: u64,
    ) -> Option<WebViewFallbackResult> {
        if !webview::has_webview_fallback()
            || !matches!(url.scheme(), "http" | "https")
            || url.host_str().is_none()
        {
            return None;
        }
        let fallback_timeout = timeout_ms.clamp(1_000, 6_000);
        let result = webview::resolve_with_webview(WebViewFallbackRequest {
            url: url.to_string(),
            reason: issue.code().to_owned(),
            timeout_ms: fallback_timeout,
        })
        .await?;
        if result.cookies.is_empty()
            && result.user_agent.is_none()
            && result.final_url.is_none()
            && result.embed_url.is_none()
            && result.html.is_none()
        {
            return None;
        }
        tracing::info!(
            plugin = %self.manifest.id,
            url = %url,
            reason = issue.code(),
            cookies = result.cookies.len(),
            "fallback de WebView resolveu/coletou sessão para o desafio"
        );
        Some(result)
    }

    async fn execute_search(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(MythraError::InvalidInput(
                "a consulta de busca não pode ser vazia".to_owned(),
            ));
        }

        if !self.manifest.supports_media_type(media_type) {
            return Ok(Vec::new());
        }
        let effective_media_type =
            media_type.unwrap_or_else(|| self.manifest.fallback_media_type());
        let normalized_query = normalize_search_query(query);
        if normalized_query.is_empty() {
            return Err(MythraError::InvalidInput(
                "a consulta de busca não pode ser vazia".to_owned(),
            ));
        }
        let runtime = RuntimeContext {
            media_type: Some(effective_media_type),
            ..RuntimeContext::default()
        };
        let mut context = TemplateContext::new(
            &normalized_query,
            "",
            "",
            "",
            "1",
            &runtime,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        context.apply_language(options.language_code());
        let result = self
            .request_endpoint(PluginAction::Search, &context, options)
            .await?;
        // A busca textual acima pode ter usado múltiplos espelhos; o resultado
        // consolidado mantém os registros e o espelho de origem em `mirror_id`.

        let mut items: Vec<MediaItem> = result
            .records
            .iter()
            .filter_map(|record| {
                self.map_media_record(record, &result.base_url, result.mirror_id.as_deref())
            })
            .collect();
        if let Some(language) = options.language_code() {
            items.sort_by_key(|item| {
                if language_matches(Some(language), item.language.as_deref()) {
                    0
                } else {
                    1
                }
            });
        }

        Ok(match media_type {
            Some(requested) => items
                .into_iter()
                .filter(|item| item.media_type == requested)
                .collect(),
            None => items,
        })
    }

    async fn execute_details(&self, id: &str) -> Result<MediaItem> {
        let id = id.trim();
        if id.is_empty() {
            return Err(MythraError::InvalidInput(
                "o id da mídia não pode ser vazio".to_owned(),
            ));
        }

        let runtime = self.context_for_id(id);
        let context = TemplateContext::new(
            "",
            id,
            id,
            "",
            "1",
            &runtime,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        let result = self
            .request_endpoint(PluginAction::Details, &context, &RequestOptions::default())
            .await?;

        if let Some(item) = result.records.iter().find_map(|record| {
            self.map_media_record(record, &result.base_url, result.mirror_id.as_deref())
        }) {
            return Ok(item);
        }

        if result.records.is_empty() {
            return Err(MythraError::NotFound(format!(
                "Plugin '{}' não retornou registros no endpoint 'details' para '{id}' (seletor vazio ou recurso inexistente).",
                self.manifest.id
            )));
        }

        Err(MythraError::InvalidResponse(format!(
            "Plugin '{}': endpoint 'details' não retornou 'id' e 'title' válidos (seletor sem campos obrigatórios).",
            self.manifest.id
        )))
    }

    async fn execute_episodes(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        let media_id = media_id.trim();
        if media_id.is_empty() {
            return Err(MythraError::InvalidInput(
                "o id da mídia não pode ser vazio".to_owned(),
            ));
        }

        let media_context = self.context_for_id(media_id);
        let context = TemplateContext::new(
            "",
            media_id,
            media_id,
            media_id,
            "1",
            &media_context,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        let result = self
            .request_endpoint(PluginAction::Episodes, &context, &RequestOptions::default())
            .await?;

        let mut units = Vec::new();
        for (position, record) in result.records.iter().enumerate() {
            let Some(id) = nonempty_field(record, "id") else {
                continue;
            };
            let number = parse_f32_field(record, "number").unwrap_or((position + 1) as f32);
            let season = parse_u32_field(record, "season").unwrap_or(1);
            let title = nonempty_field(record, "title")
                .unwrap_or_else(|| format!("Episódio {}", format_number(number)));
            let air_date = nonempty_field(record, "air_date");

            let unit_key = id.clone();
            let mut unit_context = media_context.clone();
            unit_context.media_id = Some(media_id.to_owned());
            unit_context.season = Some(season);
            unit_context.episode = Some(number);
            let parsed = RuntimeContext::from_id(&unit_key);
            unit_context
                .external_ids
                .fill_missing_from(&parsed.external_ids);
            self.remember_unit(&unit_key, unit_context);

            units.push(ContentUnit::Episode {
                id,
                season,
                number,
                title,
                air_date,
                synopsis: None,
                thumbnail_url: None,
            });
        }

        if result.records.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}' não retornou registros no endpoint 'episodes' para '{media_id}' (seletor vazio ou resposta sem episódios).",
                self.manifest.id
            )));
        }
        if units.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}': endpoint 'episodes' não retornou episódios com campo 'id' (seletor sem ID válido).",
                self.manifest.id
            )));
        }

        Ok(units)
    }

    async fn execute_chapters(
        &self,
        media_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<ContentUnit>> {
        let media_id = media_id.trim();
        if media_id.is_empty() {
            return Err(MythraError::InvalidInput(
                "o id da mídia não pode ser vazio".to_owned(),
            ));
        }

        let mut media_context = self.context_for_id(media_id);
        let media_type = media_context
            .media_type
            .unwrap_or_else(|| self.manifest.fallback_media_type());
        let mut effective_media_id = media_id.to_owned();
        let probe_context = TemplateContext::new(
            "",
            &effective_media_id,
            &effective_media_id,
            &effective_media_id,
            "1",
            &media_context,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        let inferred_mirror =
            infer_reading_mirror(&self.manifest, PluginAction::Chapters, &probe_context);
        if media_type.is_reading() && (options.by_title || inferred_mirror.is_none()) {
            let exclude = if options.by_title {
                inferred_mirror.as_deref()
            } else {
                None
            };
            let mut matched = self
                .find_reading_match(media_type, &media_context, options, exclude)
                .await;
            if matched.is_none() && exclude.is_some() {
                matched = self
                    .find_reading_match(media_type, &media_context, options, None)
                    .await;
            }
            if let Some((mirror_id, matched)) = matched {
                effective_media_id = matched.id.clone();
                media_context.merge_from_catalog(&matched);
                media_context.origin_mirror = Some(mirror_id);
            }
        }
        let mut context = TemplateContext::new(
            "",
            &effective_media_id,
            &effective_media_id,
            &effective_media_id,
            "1",
            &media_context,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        context.apply_language(options.language_code());
        let result = self
            .request_endpoint(PluginAction::Chapters, &context, options)
            .await?;

        let mut units = Vec::new();
        for (position, record) in result.records.iter().enumerate() {
            let Some(id) = nonempty_field(record, "id") else {
                continue;
            };
            let number = parse_f32_field(record, "number").unwrap_or((position + 1) as f32);
            let title = nonempty_field(record, "title")
                .unwrap_or_else(|| format!("Capítulo {}", format_number(number)));
            let volume = parse_u32_field(record, "volume");
            let scanlator = nonempty_field(record, "scanlator");
            let language =
                nonempty_field(record, "language").and_then(|raw| normalize_language_code(&raw));
            let download_url = nonempty_field(record, "download_url")
                .and_then(|raw| resolve_asset_url(&result.base_url, &raw, false));

            let unit_key = id.clone();
            let mut unit_context = media_context.clone();
            unit_context.media_id = Some(media_id.to_owned());
            unit_context.season = None;
            unit_context.episode = None;
            let parsed = RuntimeContext::from_id(&unit_key);
            unit_context
                .external_ids
                .fill_missing_from(&parsed.external_ids);
            self.remember_unit(&unit_key, unit_context);

            units.push(ContentUnit::Chapter {
                id,
                volume,
                number,
                title,
                scanlator,
                language,
                download_url,
            });
        }

        if let Some(language) = options.language_code() {
            units.sort_by_key(|unit| match unit {
                ContentUnit::Chapter {
                    language: unit_language,
                    ..
                } if language_matches(Some(language), unit_language.as_deref()) => 0,
                _ => 1,
            });
        }

        if result.records.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}' não retornou registros no endpoint 'chapters' para '{media_id}' (seletor vazio ou resposta sem capítulos).",
                self.manifest.id
            )));
        }
        if units.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}': endpoint 'chapters' não retornou capítulos com campo 'id' (seletor sem ID válido).",
                self.manifest.id
            )));
        }

        Ok(units)
    }

    async fn execute_streams(
        &self,
        episode_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<StreamSource>> {
        let episode_id = episode_id.trim();
        if episode_id.is_empty() {
            return Err(MythraError::InvalidInput(
                "o id do episódio não pode ser vazio".to_owned(),
            ));
        }

        let runtime = self.context_for_id(episode_id);
        let media_id = runtime
            .media_id
            .clone()
            .unwrap_or_else(|| episode_id.to_owned());
        let mut context = TemplateContext::new(
            "",
            episode_id,
            &media_id,
            episode_id,
            "1",
            &runtime,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        context.apply_language(options.language_code());
        self.resolve_streams_request(&context, options).await
    }

    async fn resolve_streams_result(
        &self,
        result: FetchResult,
        allow_unsandboxed: bool,
    ) -> Result<Vec<StreamSource>> {
        if result.mirror_mode == MirrorMode::Stremio {
            let mut stremio_streams = parse_stremio_streams(&result.raw_body, &result.headers);
            if !stremio_streams.is_empty() {
                for stream in &mut stremio_streams {
                    stream.allow_unsandboxed = allow_unsandboxed;
                }
                return Ok(stremio_streams);
            }
        }
        let mut streams: Vec<StreamSource> = Vec::new();
        let mut seen_urls: HashSet<String> = HashSet::new();
        let mut skipped_notes: Vec<String> = Vec::new();
        let mut embed_candidates: Vec<Url> = Vec::new();

        for record in &result.records {
            let Some(raw_url) = nonempty_field(record, "url") else {
                continue;
            };
            let explicit_format =
                nonempty_field(record, "format").and_then(|raw| raw.parse::<StreamFormat>().ok());
            let quality = nonempty_field(record, "quality").unwrap_or_else(|| "auto".to_owned());
            let record_headers = self.merged_headers(&result.headers, record);
            let looks_like_markup = raw_url.contains('<')
                || raw_url.contains('\n')
                || raw_url.contains('\r')
                || (raw_url.contains('{') && raw_url.contains('}'));

            if let Some(url) =
                resolve_asset_url(&result.base_url, &raw_url, false).filter(|_| !looks_like_markup)
            {
                if explicit_format.is_some() || StreamFormat::from_url(&url).is_some() {
                    let format = explicit_format
                        .or_else(|| StreamFormat::from_url(&url))
                        .unwrap_or(StreamFormat::Hls);
                    insert_stream(
                        &mut streams,
                        &mut seen_urls,
                        url,
                        format,
                        quality,
                        record_headers,
                        allow_unsandboxed,
                    );
                    continue;
                }

                match Url::parse(&url) {
                    Ok(page_url) => {
                        let is_embed_candidate = result.mirror_mode == MirrorMode::Embed;
                        let (media, error) = self
                            .collect_media_from_page(
                                page_url.clone(),
                                &record_headers,
                                EMBED_FETCH_TIMEOUT_MS,
                            )
                            .await;
                        if media.is_empty() {
                            if is_embed_candidate {
                                embed_candidates.push(page_url);
                            }
                            if let Some(error) = error {
                                skipped_notes.push(error);
                            } else {
                                skipped_notes.push(format!(
                                    "nenhuma mídia .m3u8/.mp4/.mkv encontrada em iframe/script de '{url}'"
                                ));
                            }
                        } else {
                            for item in media {
                                insert_stream(
                                    &mut streams,
                                    &mut seen_urls,
                                    item.url,
                                    item.format,
                                    quality.clone(),
                                    item.headers,
                                    allow_unsandboxed,
                                );
                            }
                        }
                    }
                    Err(error) => {
                        skipped_notes.push(format!("URL de embed inválida '{url}': {error}"))
                    }
                }
            } else {
                let (media, error) = self
                    .collect_media_from_text(
                        &raw_url,
                        &result.base_url,
                        &record_headers,
                        EMBED_FETCH_TIMEOUT_MS,
                    )
                    .await;
                if media.is_empty() {
                    skipped_notes.push(error.unwrap_or_else(|| {
                        "registro 'url' não contém URL de mídia nem iframe reproduzível".to_owned()
                    }));
                } else {
                    for item in media {
                        insert_stream(
                            &mut streams,
                            &mut seen_urls,
                            item.url,
                            item.format,
                            quality.clone(),
                            item.headers,
                            allow_unsandboxed,
                        );
                    }
                }
            }
        }

        // Alguns sites servem o player/script diretamente no endpoint de stream
        // sem um seletor que devolva a URL final; varre o corpo bruto como fallback.
        if streams.is_empty() {
            let default_headers = self.merged_headers(&result.headers, &HashMap::new());
            let (media, error) = self
                .collect_media_from_text(
                    &result.raw_body,
                    &result.base_url,
                    &default_headers,
                    EMBED_FETCH_TIMEOUT_MS,
                )
                .await;
            for item in media {
                insert_stream(
                    &mut streams,
                    &mut seen_urls,
                    item.url,
                    item.format,
                    "auto".to_owned(),
                    item.headers,
                    allow_unsandboxed,
                );
            }
            if streams.is_empty() {
                if let Some(error) = error {
                    skipped_notes.push(error);
                }
            }
        }

        if result.mirror_mode == MirrorMode::Embed && streams.is_empty() {
            let default_headers = self.merged_headers(&result.headers, &HashMap::new());
            let mut resolved_embed = false;
            // Fallback 1: o próprio endpoint já devolveu HTML 200 com player.
            if looks_like_valid_embed_html(&result.raw_body) {
                let embed_url = result.base_url.to_string();
                insert_stream_kind(
                    &mut streams,
                    &mut seen_urls,
                    embed_url,
                    StreamFormat::Hls,
                    StreamKind::Embed,
                    "embed".to_owned(),
                    default_headers.clone(),
                    allow_unsandboxed,
                );
                resolved_embed = true;
            }
            // Fallback 2: o endpoint devolveu uma URL de player/embed (ex.:
            // JSON com `url`); valida HTTP 200 + HTML de player e usa a URL
            // final após redirects.
            if !resolved_embed {
                for candidate in embed_candidates {
                    match self
                        .fetch_embed_page(&candidate, &default_headers, EMBED_FETCH_TIMEOUT_MS)
                        .await
                    {
                        Ok((final_url, _content_type, text))
                            if looks_like_valid_embed_html(&text) =>
                        {
                            insert_stream_kind(
                                &mut streams,
                                &mut seen_urls,
                                final_url.to_string(),
                                StreamFormat::Hls,
                                StreamKind::Embed,
                                "embed".to_owned(),
                                default_headers.clone(),
                                allow_unsandboxed,
                            );
                            resolved_embed = true;
                            break;
                        }
                        Ok(_) => skipped_notes.push(format!(
                            "página de embed inválida em '{candidate}' (sem HTML de player)"
                        )),
                        Err(error) => skipped_notes.push(error.to_string()),
                    }
                }
            }
            if !resolved_embed {
                skipped_notes.push(
                    "página de embed inválida (HTTP 404/Cloudflare ou HTML sem player)".to_owned(),
                );
            }
        }

        if streams.is_empty() {
            let detail = if result.records.is_empty() {
                "seletor vazio: o endpoint 'streams' não retornou registros".to_owned()
            } else if skipped_notes.is_empty() {
                "nenhuma URL de stream válida foi produzida".to_owned()
            } else {
                skipped_notes
                    .into_iter()
                    .take(3)
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}' encontrou o título, mas nenhum seletor de stream retornou mídia válida ({}).",
                self.manifest.id, detail
            )));
        }

        Ok(streams)
    }

    async fn execute_pages(
        &self,
        chapter_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<PageSource>> {
        let chapter_id = chapter_id.trim();
        if chapter_id.is_empty() {
            return Err(MythraError::InvalidInput(
                "o id do capítulo não pode ser vazio".to_owned(),
            ));
        }

        let runtime = self.context_for_id(chapter_id);
        let media_id = runtime
            .media_id
            .clone()
            .unwrap_or_else(|| chapter_id.to_owned());
        let mut context = TemplateContext::new(
            "",
            chapter_id,
            &media_id,
            chapter_id,
            "1",
            &runtime,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        context.apply_language(options.language_code());
        let result = self
            .request_endpoint(PluginAction::Pages, &context, options)
            .await?;

        let mut pages = Vec::new();
        for (position, record) in result.records.iter().enumerate() {
            let image_url = nonempty_field(record, "image_url")
                .and_then(|raw| resolve_asset_url(&result.base_url, &raw, true));
            let content = nonempty_field(record, "content");

            if image_url.is_none() && content.is_none() {
                continue;
            }

            let index = parse_u32_field(record, "index")
                .unwrap_or_else(|| u32::try_from(position + 1).unwrap_or(u32::MAX));

            pages.push(PageSource {
                index,
                image_url: image_url.unwrap_or_default(),
                headers: self.merged_headers(&result.headers, record),
                content,
            });
        }

        if result.records.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}' não retornou registros no endpoint 'pages' para '{chapter_id}' (seletor vazio ou resposta sem páginas).",
                self.manifest.id
            )));
        }
        if pages.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}': endpoint 'pages' não retornou páginas com 'image_url' ou 'content' (seletor sem páginas válidas).",
                self.manifest.id
            )));
        }

        Ok(pages)
    }

    async fn fetch_embed_page(
        &self,
        url: &Url,
        headers: &HashMap<String, String>,
        timeout_ms: u64,
    ) -> Result<(Url, Option<String>, String)> {
        let plugin_id = self.manifest.id.as_str();
        let request_timeout = timeout_ms.max(1);
        let mut request_url = url.clone();
        let mut webview_attempted = false;
        loop {
            let mut effective_headers: HashMap<String, String> = headers
                .iter()
                .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.clone()))
                .collect();
            if !effective_headers.contains_key("user-agent") {
                effective_headers.insert("user-agent".to_owned(), BROWSER_USER_AGENT.to_owned());
            }
            if !effective_headers.contains_key("accept-language") {
                effective_headers.insert(
                    "accept-language".to_owned(),
                    ACCEPT_LANGUAGE_PT_BR.to_owned(),
                );
            }
            if !effective_headers.contains_key("sec-fetch-mode") {
                effective_headers.insert("sec-fetch-mode".to_owned(), "navigate".to_owned());
            }
            if !effective_headers.contains_key("sec-fetch-dest") {
                effective_headers.insert("sec-fetch-dest".to_owned(), "document".to_owned());
            }
            if !effective_headers.contains_key("sec-fetch-site") {
                effective_headers.insert("sec-fetch-site".to_owned(), "same-origin".to_owned());
            }
            if let Some(host) = request_url.host_str() {
                let origin = match request_url.port() {
                    Some(port) => format!("{}://{}:{}", request_url.scheme(), host, port),
                    None => format!("{}://{}", request_url.scheme(), host),
                };
                if !effective_headers.contains_key("referer") {
                    effective_headers.insert("referer".to_owned(), format!("{origin}/"));
                }
                if !effective_headers.contains_key("origin") {
                    effective_headers.insert("origin".to_owned(), origin);
                }
            }
            webview::apply_session_headers(&mut effective_headers, &request_url);
            let mut request = self
                .request_client()
                .get(request_url.clone())
                .timeout(Duration::from_millis(request_timeout));
            for (name, value) in &effective_headers {
                if name.eq_ignore_ascii_case("accept") || name.eq_ignore_ascii_case("content-type")
                {
                    continue;
                }
                let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                    MythraError::Config(format!(
                        "plugin '{plugin_id}': header inválido '{name}': {error}"
                    ))
                })?;
                let header_value = HeaderValue::from_str(value).map_err(|error| {
                    MythraError::Config(format!(
                        "plugin '{plugin_id}': valor inválido para header '{name}': {error}"
                    ))
                })?;
                request = request.header(header_name, header_value);
            }
            request = request.header(
                ACCEPT,
                "text/html, application/xhtml+xml, application/json;q=0.9, */*;q=0.8",
            );

            let response = request.send().await.map_err(|error| {
                MythraError::Upstream(format!(
                    "plugin '{plugin_id}': falha ao carregar página/embed '{request_url}': {error}"
                ))
            })?;
            let status = response.status();
            let final_url = response.url().clone();
            let response_headers = response.headers().clone();
            if !status.is_success() {
                let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES, plugin_id)
                    .await
                    .unwrap_or_default();
                let snippet: String = String::from_utf8_lossy(&body).chars().take(200).collect();
                let issue =
                    classify_response_issue(Some(status.as_u16()), &response_headers, &body, false);
                let allows_webview = matches!(
                    issue,
                    Some(ChallengeKind::Cloudflare) | Some(ChallengeKind::HttpBlocked(403 | 429))
                );
                if allows_webview && !webview_attempted {
                    webview_attempted = true;
                    if let Some(fallback) = self
                        .try_webview_fallback(&final_url, issue.unwrap(), request_timeout)
                        .await
                    {
                        webview::remember_webview_session(request_url.as_str(), &fallback);
                        if let Some(html) =
                            fallback.html.clone().filter(|html| !html.trim().is_empty())
                        {
                            let resolved_url = fallback
                                .final_url
                                .as_deref()
                                .and_then(|value| Url::parse(value).ok())
                                .unwrap_or(final_url);
                            return Ok((resolved_url, Some("text/html".to_owned()), html));
                        }
                        if let Some(embed_url) = fallback
                            .embed_url
                            .as_deref()
                            .and_then(|value| Url::parse(value).ok())
                            .filter(|url| {
                                matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                            })
                        {
                            let html = format!(
                                "<!doctype html><html><body><video src=\"{embed_url}\"></video></body></html>"
                            );
                            return Ok((embed_url, Some("text/html".to_owned()), html));
                        }
                        if let Some(next) = fallback
                            .final_url
                            .as_deref()
                            .and_then(|value| Url::parse(value).ok())
                        {
                            if matches!(next.scheme(), "http" | "https")
                                && next.host_str().is_some()
                                && next != request_url
                            {
                                request_url = next;
                            }
                        }
                        continue;
                    }
                }
                let detail = match issue {
                    Some(kind) => format!(
                        "{}: {}",
                        kind.label(),
                        if snippet.trim().is_empty() {
                            "corpo vazio".to_owned()
                        } else {
                            snippet
                        }
                    ),
                    None => {
                        if snippet.trim().is_empty() {
                            "corpo vazio".to_owned()
                        } else {
                            snippet
                        }
                    }
                };
                return Err(MythraError::UpstreamStatus {
                    provider: plugin_id.to_owned(),
                    status: status.as_u16(),
                    message: format!("etapa embed/player '{final_url}': {detail}"),
                });
            }
            let content_type = response_headers
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let body = read_body_limited(response, MAX_PLUGIN_RESPONSE_BYTES, plugin_id).await?;
            if let Some(issue) =
                classify_response_issue(Some(status.as_u16()), &response_headers, &body, false)
            {
                if matches!(issue, ChallengeKind::Cloudflare) && !webview_attempted {
                    webview_attempted = true;
                    if let Some(fallback) = self
                        .try_webview_fallback(&final_url, issue, request_timeout)
                        .await
                    {
                        webview::remember_webview_session(request_url.as_str(), &fallback);
                        if let Some(html) =
                            fallback.html.clone().filter(|html| !html.trim().is_empty())
                        {
                            let resolved_url = fallback
                                .final_url
                                .as_deref()
                                .and_then(|value| Url::parse(value).ok())
                                .unwrap_or(final_url);
                            return Ok((resolved_url, Some("text/html".to_owned()), html));
                        }
                        if let Some(embed_url) = fallback
                            .embed_url
                            .as_deref()
                            .and_then(|value| Url::parse(value).ok())
                            .filter(|url| {
                                matches!(url.scheme(), "http" | "https") && url.host_str().is_some()
                            })
                        {
                            let html = format!(
                                "<!doctype html><html><body><video src=\"{embed_url}\"></video></body></html>"
                            );
                            return Ok((embed_url, Some("text/html".to_owned()), html));
                        }
                        if let Some(next) = fallback
                            .final_url
                            .as_deref()
                            .and_then(|value| Url::parse(value).ok())
                        {
                            if matches!(next.scheme(), "http" | "https")
                                && next.host_str().is_some()
                                && next != request_url
                            {
                                request_url = next;
                            }
                        }
                        continue;
                    }
                }
                return Err(MythraError::InvalidResponse(format!(
                    "plugin '{plugin_id}': página/embed '{final_url}' retornou desafio/Cloudflare"
                )));
            }
            let text = String::from_utf8_lossy(&body).into_owned();
            return Ok((final_url, content_type, text));
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn drain_embed_queue(
        &self,
        headers: &HashMap<String, String>,
        timeout_ms: u64,
        results: &mut Vec<ResolvedMediaStream>,
        seen_media: &mut HashSet<String>,
        queue: &mut VecDeque<(Url, usize)>,
        visited: &mut HashSet<String>,
        last_error: &mut Option<String>,
    ) {
        while let Some((url, depth)) = queue.pop_front() {
            if results.len() >= 12 || visited.len() >= MAX_EMBED_PAGES {
                break;
            }
            let key = url.to_string();
            if !visited.insert(key) {
                continue;
            }
            match self.fetch_embed_page(&url, headers, timeout_ms).await {
                Ok((final_url, content_type, text)) => {
                    let is_hls = text.trim_start().starts_with("#EXTM3U")
                        || content_type
                            .as_deref()
                            .is_some_and(|value| value.to_ascii_lowercase().contains("mpegurl"));
                    if is_hls {
                        let final_string = final_url.to_string();
                        if seen_media.insert(final_string.clone()) {
                            results.push(ResolvedMediaStream {
                                url: final_string,
                                format: StreamFormat::Hls,
                                headers: media_headers_with_source(headers, &url),
                            });
                        }
                        continue;
                    }
                    let mut nested_queue = VecDeque::new();
                    collect_text_media_and_embeds(
                        &text,
                        &final_url,
                        headers,
                        depth,
                        results,
                        seen_media,
                        &mut nested_queue,
                    );
                    queue.extend(nested_queue);
                }
                Err(error) => {
                    tracing::warn!(
                        plugin = %self.manifest.id,
                        url = %url,
                        %error,
                        "falha ao carregar página/iframe de player do plugin"
                    );
                    *last_error = Some(error.to_string());
                }
            }
        }
    }

    async fn collect_media_from_page(
        &self,
        page: Url,
        headers: &HashMap<String, String>,
        timeout_ms: u64,
    ) -> (Vec<ResolvedMediaStream>, Option<String>) {
        let mut results = Vec::new();
        let mut seen_media = HashSet::new();
        let mut queue = VecDeque::from([(page, 0usize)]);
        let mut visited = HashSet::new();
        let mut last_error = None;
        self.drain_embed_queue(
            headers,
            timeout_ms,
            &mut results,
            &mut seen_media,
            &mut queue,
            &mut visited,
            &mut last_error,
        )
        .await;
        (results, last_error)
    }

    async fn collect_media_from_text(
        &self,
        text: &str,
        base_url: &Url,
        headers: &HashMap<String, String>,
        timeout_ms: u64,
    ) -> (Vec<ResolvedMediaStream>, Option<String>) {
        let mut results = Vec::new();
        let mut seen_media = HashSet::new();
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        let mut last_error = None;
        collect_text_media_and_embeds(
            text,
            base_url,
            headers,
            0,
            &mut results,
            &mut seen_media,
            &mut queue,
        );
        self.drain_embed_queue(
            headers,
            timeout_ms,
            &mut results,
            &mut seen_media,
            &mut queue,
            &mut visited,
            &mut last_error,
        )
        .await;
        (results, last_error)
    }

    /// Busca um título de leitura (livro/mangá) por título e títulos
    /// alternativos nos espelhos ativos e escolhe o melhor match normalizado.
    async fn find_reading_match(
        &self,
        media_type: MediaType,
        runtime: &RuntimeContext,
        options: &RequestOptions,
        exclude_mirror: Option<&str>,
    ) -> Option<(String, MediaItem)> {
        let mut queries: Vec<String> = Vec::new();
        for raw in std::iter::once(runtime.title.as_deref().unwrap_or(""))
            .chain(runtime.alternative_titles.iter().map(String::as_str))
        {
            let trimmed = normalize_search_query(raw);
            if trimmed.is_empty()
                || queries
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(&trimmed))
            {
                continue;
            }
            queries.push(trimmed);
        }
        if queries.is_empty() {
            return None;
        }
        let mirror_ids: Vec<String> = self
            .manifest
            .mirrors
            .iter()
            .filter(|mirror| mirror.enabled)
            .filter(|mirror| mirror.declares_action(PluginAction::Search))
            .filter(|mirror| mirror.supports_media_type(Some(media_type)))
            .filter(|mirror| {
                exclude_mirror.is_none_or(|excluded| !mirror.id.eq_ignore_ascii_case(excluded))
            })
            .map(|mirror| mirror.id.clone())
            .collect();
        let mut best: Option<(f64, String, MediaItem)> = None;
        for mirror_id in mirror_ids {
            let mirror_options = RequestOptions::new(Some(&mirror_id), options.language_code());
            for query in &queries {
                let Ok(items) = self
                    .execute_search(query, Some(media_type), &mirror_options)
                    .await
                else {
                    continue;
                };
                for item in items {
                    if item.media_type != media_type {
                        continue;
                    }
                    let score =
                        match_title_similarity(&queries, &item.title, &item.alternative_titles);
                    if score <= 0.0 {
                        continue;
                    }
                    if best
                        .as_ref()
                        .is_none_or(|(best_score, _, _)| score > *best_score)
                    {
                        best = Some((score, mirror_id.clone(), item));
                    }
                }
            }
        }
        best.and_then(|(score, mirror_id, item)| (score >= 0.45).then_some((mirror_id, item)))
    }

    fn map_media_record(
        &self,
        record: &HashMap<String, String>,
        base_url: &Url,
        fallback_mirror: Option<&str>,
    ) -> Option<MediaItem> {
        let id = nonempty_field(record, "id")?;
        let title = nonempty_field(record, "title")?;
        let origin_mirror = nonempty_field(record, "__origin_mirror")
            .or_else(|| fallback_mirror.map(str::to_owned));

        let synopsis = nonempty_field(record, "synopsis");
        let poster_url = nonempty_field(record, "poster_url")
            .and_then(|raw| resolve_asset_url(base_url, &raw, false));
        let banner_url = nonempty_field(record, "banner_url")
            .and_then(|raw| resolve_asset_url(base_url, &raw, false));

        let media_type = nonempty_field(record, "media_type")
            .and_then(|raw| raw.parse::<MediaType>().ok())
            .unwrap_or_else(|| self.manifest.fallback_media_type());

        let mut external_ids = HashMap::new();
        for (key, value) in record {
            if let Some(name) = key.strip_prefix("external_ids.") {
                if !name.is_empty() && !value.is_empty() {
                    external_ids.insert(name.to_owned(), value.clone());
                }
            }
        }

        let alternative_titles = nonempty_field(record, "alternative_titles")
            .map(|raw| {
                raw.split(['|', ';'])
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let year = parse_u32_field(record, "year");
        let language = nonempty_field(record, "language")
            .and_then(|raw| crate::models::normalize_language_code(&raw));

        let item = MediaItem {
            id,
            external_ids,
            tmdb_id: None,
            imdb_id: None,
            anilist_id: None,
            title,
            synopsis,
            poster_url,
            banner_url,
            alternative_titles,
            year,
            rating: None,
            language,
            cache_warning: None,
            media_type,
            provider_id: self.manifest.id.clone(),
        }
        .with_canonical_ids();
        self.remember_media_item(&item);
        if let Some(origin_mirror) = origin_mirror {
            let mut state = self.lock_state();
            if let Some(context) = state.media.get_mut(&item.id) {
                context.origin_mirror = Some(origin_mirror);
            }
        }
        Some(item)
    }

    /// Headers finais de um stream/página: headers efetivos do espelho
    /// (`default_headers` + `headers` do endpoint + derivados de `base_url`)
    /// sobrepostos por campos `headers.<Nome>` extraídos do registro.
    fn merged_headers(
        &self,
        base_headers: &HashMap<String, String>,
        record: &HashMap<String, String>,
    ) -> HashMap<String, String> {
        let mut headers = base_headers.clone();

        for (key, value) in record {
            let Some(header_name) = key.strip_prefix("headers.") else {
                continue;
            };
            let trimmed = value.trim();
            if trimmed.is_empty() {
                continue;
            }
            match validate_header_name(header_name) {
                Ok(valid_name) => {
                    if HeaderValue::from_str(trimmed).is_ok() {
                        headers.insert(valid_name.as_str().to_owned(), trimmed.to_owned());
                    } else {
                        tracing::warn!(
                            plugin = %self.manifest.id,
                            header = %header_name,
                            "header extraído do plugin é inválido e foi ignorado"
                        );
                    }
                }
                Err(message) => {
                    tracing::warn!(
                        plugin = %self.manifest.id,
                        header = %header_name,
                        %message,
                        "header extraído do plugin não é permitido e foi ignorado"
                    );
                }
            }
        }

        headers
    }

    fn supports_direct_video(&self, item: &MediaItem) -> bool {
        self.manifest
            .has_capability(super::manifest::PluginCapability::Video)
            && self.manifest.supports_media_type(Some(item.media_type))
            && self.action_uses_available_canonical_id(PluginAction::Streams, item)
    }

    fn supports_direct_reading(&self, item: &MediaItem) -> bool {
        self.manifest
            .has_capability(super::manifest::PluginCapability::Reading)
            && self.manifest.supports_media_type(Some(item.media_type))
            && (self.action_uses_available_canonical_id(PluginAction::Pages, item)
                || self.action_uses_available_canonical_id(PluginAction::Chapters, item))
    }

    fn merge_catalog_context_impl(&self, plugin_media_id: &str, catalog_item: &MediaItem) {
        let trimmed = plugin_media_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let mut context = self.context_for_id(trimmed);
        context.merge_from_catalog(catalog_item);
        if context.media_id.is_none() {
            context.media_id = Some(trimmed.to_owned());
        }
        self.remember_media(trimmed, context);
    }

    /// Resolve streams de um item de catálogo usando os espelhos habilitados,
    /// sem exigir a checagem de resolução direta. Usado pela validação real de
    /// um espelho isolado.
    pub async fn validate_catalog_streams(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
    ) -> Result<Vec<StreamSource>> {
        self.validate_catalog_streams_with_options(catalog_item, unit, &RequestOptions::default())
            .await
    }

    pub(crate) async fn validate_catalog_streams_with_options(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
        options: &RequestOptions,
    ) -> Result<Vec<StreamSource>> {
        let runtime = self.direct_context(catalog_item, Some(unit));
        let media_id = catalog_item.id.trim();
        let unit_id = unit
            .unit_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(media_id);
        let mut context = TemplateContext::new(
            &catalog_item.title,
            media_id,
            media_id,
            unit_id,
            "1",
            &runtime,
            catalog_item.media_type,
            self.base_url(),
        );
        context.apply_language(options.language_code());
        self.resolve_streams_request(&context, options).await
    }

    /// Resolve páginas de leitura usando os espelhos habilitados, sem exigir a
    /// checagem de resolução direta. Usado pela validação real de um espelho.
    pub async fn validate_catalog_pages(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
    ) -> Result<Vec<PageSource>> {
        self.validate_catalog_pages_with_options(catalog_item, unit, &RequestOptions::default())
            .await
    }

    async fn validate_catalog_pages_with_options(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
        options: &RequestOptions,
    ) -> Result<Vec<PageSource>> {
        let runtime = self.direct_context(catalog_item, Some(unit));
        let media_id = catalog_item.id.trim();
        let unit_id = unit
            .unit_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(media_id);
        let mut context = TemplateContext::new(
            &catalog_item.title,
            unit_id,
            media_id,
            unit_id,
            "1",
            &runtime,
            catalog_item.media_type,
            self.base_url(),
        );
        context.apply_language(options.language_code());
        let result = self
            .request_endpoint(PluginAction::Pages, &context, options)
            .await?;
        let mut pages = Vec::new();
        for (position, record) in result.records.iter().enumerate() {
            let image_url = nonempty_field(record, "image_url")
                .and_then(|raw| resolve_asset_url(&result.base_url, &raw, true));
            let content = nonempty_field(record, "content");
            if image_url.is_none() && content.is_none() {
                continue;
            }
            let index = parse_u32_field(record, "index")
                .unwrap_or_else(|| u32::try_from(position + 1).unwrap_or(u32::MAX));
            pages.push(PageSource {
                index,
                image_url: image_url.unwrap_or_default(),
                headers: self.merged_headers(&result.headers, record),
                content,
            });
        }
        if result.records.is_empty() || pages.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}': endpoint 'pages' não retornou páginas válidas para '{unit_id}'.",
                self.manifest.id
            )));
        }
        Ok(pages)
    }

    async fn execute_direct_streams(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
        options: &RequestOptions,
    ) -> Result<Option<Vec<StreamSource>>> {
        if !self.supports_direct_video(catalog_item) {
            return Ok(None);
        }
        Ok(Some(
            self.validate_catalog_streams_with_options(catalog_item, unit, options)
                .await?,
        ))
    }

    async fn execute_direct_chapters(
        &self,
        catalog_item: &MediaItem,
        options: &RequestOptions,
    ) -> Result<Option<Vec<ContentUnit>>> {
        if !self.supports_direct_reading(catalog_item) {
            return Ok(None);
        }
        let mut runtime = RuntimeContext::from_catalog_item(catalog_item);
        let mut effective_media_id = catalog_item.id.trim().to_owned();
        let probe_context = TemplateContext::new(
            "",
            &effective_media_id,
            &effective_media_id,
            &effective_media_id,
            "1",
            &runtime,
            catalog_item.media_type,
            self.base_url(),
        );
        let inferred_mirror =
            infer_reading_mirror(&self.manifest, PluginAction::Chapters, &probe_context);
        if catalog_item.media_type.is_reading() && (options.by_title || inferred_mirror.is_none()) {
            let exclude = if options.by_title {
                inferred_mirror.as_deref()
            } else {
                None
            };
            let mut matched = self
                .find_reading_match(catalog_item.media_type, &runtime, options, exclude)
                .await;
            if matched.is_none() && exclude.is_some() {
                matched = self
                    .find_reading_match(catalog_item.media_type, &runtime, options, None)
                    .await;
            }
            if let Some((mirror_id, matched)) = matched {
                effective_media_id = matched.id.clone();
                runtime.merge_from_catalog(&matched);
                runtime.origin_mirror = Some(mirror_id);
            }
        }
        let media_id = effective_media_id.as_str();
        let mut context = TemplateContext::new(
            "",
            media_id,
            media_id,
            media_id,
            "1",
            &runtime,
            catalog_item.media_type,
            self.base_url(),
        );
        context.apply_language(options.language_code());
        let result = self
            .request_endpoint(PluginAction::Chapters, &context, options)
            .await?;
        let mut units = Vec::new();
        for (position, record) in result.records.iter().enumerate() {
            let Some(id) = nonempty_field(record, "id") else {
                continue;
            };
            let number = parse_f32_field(record, "number").unwrap_or((position + 1) as f32);
            let title = nonempty_field(record, "title")
                .unwrap_or_else(|| format!("Capítulo {}", format_number(number)));
            let volume = parse_u32_field(record, "volume");
            let scanlator = nonempty_field(record, "scanlator");
            let language =
                nonempty_field(record, "language").and_then(|raw| normalize_language_code(&raw));
            let download_url = nonempty_field(record, "download_url")
                .and_then(|raw| resolve_asset_url(&result.base_url, &raw, false));
            let unit_key = id.clone();
            let mut unit_context = runtime.clone();
            unit_context.media_id = Some(media_id.to_owned());
            let parsed = RuntimeContext::from_id(&unit_key);
            unit_context
                .external_ids
                .fill_missing_from(&parsed.external_ids);
            self.remember_unit(&unit_key, unit_context);
            units.push(ContentUnit::Chapter {
                id,
                volume,
                number,
                title,
                scanlator,
                language,
                download_url,
            });
        }
        if let Some(language) = options.language_code() {
            units.sort_by_key(|unit| match unit {
                ContentUnit::Chapter {
                    language: unit_language,
                    ..
                } if language_matches(Some(language), unit_language.as_deref()) => 0,
                _ => 1,
            });
        }
        if result.records.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}' não retornou registros no endpoint 'chapters' para '{media_id}' (seletor vazio).",
                self.manifest.id
            )));
        }
        if units.is_empty() {
            return Err(MythraError::InvalidResponse(format!(
                "Plugin '{}': endpoint 'chapters' não retornou capítulos com campo 'id'.",
                self.manifest.id
            )));
        }
        Ok(Some(units))
    }

    async fn execute_direct_pages(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
        options: &RequestOptions,
    ) -> Result<Option<Vec<PageSource>>> {
        if !self.supports_direct_reading(catalog_item) {
            return Ok(None);
        }
        Ok(Some(
            self.validate_catalog_pages_with_options(catalog_item, unit, options)
                .await?,
        ))
    }
}

#[derive(Debug, Clone)]
struct ResolvedMediaStream {
    url: String,
    format: StreamFormat,
    headers: HashMap<String, String>,
}

#[derive(Debug, Clone)]
struct FetchResult {
    records: Vec<HashMap<String, String>>,
    base_url: Url,
    raw_body: String,
    headers: HashMap<String, String>,
    mirror_mode: MirrorMode,
    mirror_id: Option<String>,
}

struct MirrorPlan {
    compatible: Vec<MirrorConfig>,
    diagnostics: Vec<MirrorDiagnostic>,
    enabled: Vec<(usize, MirrorConfig)>,
}

#[derive(Debug)]
struct MirrorFetchOutcome {
    compat_index: usize,
    circuit_key: String,
    mirror_name: String,
    validation_status: ValidationStatus,
    allow_unsandboxed: bool,
    mirror_mode: MirrorMode,
    result: Result<FetchResult>,
    elapsed_ms: u64,
    http_status: Option<u16>,
    had_specs: bool,
    request_url: Option<String>,
    response_snippet: Option<String>,
}

fn snippet_300(text: &str) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() > 300 {
        format!("{}…", cleaned.chars().take(299).collect::<String>())
    } else {
        cleaned
    }
}

fn error_http_status(error: &MythraError) -> Option<u16> {
    match error {
        MythraError::UpstreamStatus { status, .. } => Some(*status),
        _ => None,
    }
}

fn merge_fetch_result(primary: &mut FetchResult, extra: FetchResult) {
    let base_url = extra.base_url;
    let extra_mirror = extra.mirror_id;
    for mut record in extra.records {
        for key in [
            "url",
            "poster_url",
            "banner_url",
            "download_url",
            "image_url",
        ] {
            if let Some(raw) = record.get(key).cloned() {
                if let Some(resolved) = resolve_asset_url(&base_url, &raw, key == "image_url") {
                    record.insert(key.to_owned(), resolved);
                }
            }
        }
        if let Some(mirror_id) = extra_mirror.as_deref() {
            record.insert("__origin_mirror".to_owned(), mirror_id.to_owned());
        }
        primary.records.push(record);
    }
}

fn infer_reading_mirror(
    manifest: &PluginManifest,
    action: PluginAction,
    context: &TemplateContext,
) -> Option<String> {
    let media_type = context.media_type.parse::<MediaType>().ok()?;
    if !media_type.is_reading() {
        return None;
    }
    let compatible: Vec<&MirrorConfig> = manifest
        .mirrors
        .iter()
        .filter(|mirror| mirror.declares_action(action))
        .filter(|mirror| mirror.supports_media_type(Some(media_type)))
        .collect();
    if compatible.is_empty() {
        return None;
    }
    let pick = |preferred_id: Option<&str>, needle: Option<&str>| -> Option<String> {
        if let Some(preferred) = preferred_id {
            if let Some(found) = compatible
                .iter()
                .find(|mirror| mirror.id.eq_ignore_ascii_case(preferred))
            {
                return Some(found.id.clone());
            }
        }
        if let Some(needle) = needle {
            let needle = needle.to_ascii_lowercase();
            return compatible
                .iter()
                .filter(|mirror| mirror.enabled)
                .chain(compatible.iter().filter(|mirror| !mirror.enabled))
                .find(|mirror| {
                    mirror
                        .specs_for(action)
                        .iter()
                        .any(|spec| spec.url_template.to_ascii_lowercase().contains(&needle))
                })
                .map(|mirror| mirror.id.clone());
        }
        None
    };

    if let Some(origin) = context
        .origin_mirror
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if compatible
            .iter()
            .any(|mirror| mirror.id.eq_ignore_ascii_case(origin))
        {
            return Some(origin.to_owned());
        }
    }

    let joined = format!(
        "{} {} {}",
        context.id.to_ascii_lowercase(),
        context.media_id.to_ascii_lowercase(),
        context.unit_id.to_ascii_lowercase()
    );
    match media_type {
        MediaType::Book => {
            if !context.ia_id.trim().is_empty()
                || joined.contains("archive.org")
                || joined.contains("archive_id")
            {
                return pick(Some("archive"), Some("archive.org"))
                    .or_else(|| pick(Some("openlibrary"), Some("openlibrary.org")));
            }
            if !context.libgen_id.trim().is_empty()
                || joined.contains("libgen")
                || joined.contains("ads.php")
                || joined.contains("edition.php")
                || is_md5_hex(context.id.trim())
                || is_md5_hex(context.media_id.trim())
            {
                return pick(Some("libgen"), Some("libgen"));
            }
            if joined.contains("gutendex") || joined.contains("gutenberg") {
                return pick(Some("gutendex"), Some("gutendex.com"));
            }
            if joined.contains("/ebooks/") || joined.contains("standardebooks") {
                return pick(Some("standardebooks"), Some("standardebooks.org"));
            }
            None
        }
        MediaType::Manga | MediaType::Manhwa => {
            if joined.contains("mangapill") || joined.contains("/manga/") {
                return pick(Some("mangapill"), Some("mangapill.com"));
            }
            if joined.contains("weebcentral") || joined.contains("/series/") {
                return pick(Some("weebcentral"), Some("weebcentral.com"));
            }
            None
        }
        _ => None,
    }
}

fn is_md5_hex(value: &str) -> bool {
    value.len() == 32 && value.chars().all(|character| character.is_ascii_hexdigit())
}

fn normalize_match_title(raw: &str) -> String {
    let folded: String = raw
        .chars()
        .flat_map(|character| {
            let lower = character.to_ascii_lowercase();
            match lower {
                'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => vec!['a'],
                'é' | 'è' | 'ê' | 'ë' => vec!['e'],
                'í' | 'ì' | 'î' | 'ï' => vec!['i'],
                'ó' | 'ò' | 'ô' | 'õ' | 'ö' => vec!['o'],
                'ú' | 'ù' | 'û' | 'ü' => vec!['u'],
                'ç' => vec!['c'],
                'ñ' => vec!['n'],
                'ý' | 'ÿ' => vec!['y'],
                other => vec![other],
            }
        })
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect();
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn match_title_similarity(
    targets: &[String],
    candidate: &str,
    candidate_alternatives: &[String],
) -> f64 {
    let target_norms: Vec<String> = targets
        .iter()
        .map(|value| normalize_match_title(value))
        .filter(|value| !value.is_empty())
        .collect();
    let candidate_norms: Vec<String> = std::iter::once(candidate)
        .chain(candidate_alternatives.iter().map(String::as_str))
        .map(normalize_match_title)
        .filter(|value| !value.is_empty())
        .collect();
    let mut best = 0.0f64;
    for target in &target_norms {
        let target_tokens: HashSet<&str> = target.split_whitespace().collect();
        for candidate in &candidate_norms {
            if target == candidate {
                return 1.0;
            }
            if target.len() >= 3
                && candidate.len() >= 3
                && (candidate.contains(target.as_str()) || target.contains(candidate.as_str()))
            {
                let shorter = target.len().min(candidate.len()) as f64;
                let longer = target.len().max(candidate.len()) as f64;
                best = best.max(0.82 + 0.08 * (shorter / longer.max(1.0)));
            }
            let candidate_tokens: HashSet<&str> = candidate.split_whitespace().collect();
            let intersection = target_tokens.intersection(&candidate_tokens).count() as f64;
            let union = target_tokens.union(&candidate_tokens).count() as f64;
            if union > 0.0 {
                best = best.max(intersection / union);
            }
        }
    }
    best
}

fn fallback_kairou_url(context: &TemplateContext) -> String {
    let title = percent_encode_path(&context.title);
    match context.media_type.as_str() {
        "anime" => format!(
            "https://www.kairou.space/api/extract?type=anime&anilistId={}&title={}&episode={}&animeLang=legendado",
            percent_encode_path(&context.anilist_id),
            title,
            percent_encode_path(&context.episode),
        ),
        "series" => format!(
            "https://www.kairou.space/api/extract?type=tv&tmdbId={}&title={}&season={}&episode={}",
            percent_encode_path(&context.tmdb_id),
            title,
            percent_encode_path(&context.season),
            percent_encode_path(&context.episode),
        ),
        _ => format!(
            "https://www.kairou.space/api/extract?type=movie&tmdbId={}&title={}",
            percent_encode_path(&context.tmdb_id),
            title,
        ),
    }
}

fn spec_matches_context(template: &str, context: &TemplateContext) -> bool {
    let lower = template.trim().to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or(lower.as_str());
    let path = path.trim_end_matches('/');
    let has_movie_query = lower.contains("type=movie") || lower.contains("type=filme");
    let has_series_query =
        lower.contains("type=tv") || lower.contains("type=series") || lower.contains("type=serie");
    let has_anime_query = lower.contains("type=anime");
    let path_is_movie = path.contains("/filme/")
        || path.contains("/movie/")
        || path.ends_with("/filme")
        || path.ends_with("/movie");
    let path_is_series = path.contains("/serie/")
        || path.contains("/series/")
        || path.contains("/tv/")
        || path.ends_with("/serie")
        || path.ends_with("/series")
        || path.ends_with("/tv");
    match context.media_type.as_str() {
        "movie" => !(path_is_series || has_series_query || has_anime_query),
        "series" => !(path_is_movie || has_movie_query || has_anime_query),
        "anime" => !(path_is_movie || has_movie_query || has_series_query),
        _ => true,
    }
}

#[allow(clippy::too_many_arguments)]
fn insert_stream_kind(
    streams: &mut Vec<StreamSource>,
    seen_urls: &mut HashSet<String>,
    url: String,
    format: StreamFormat,
    kind: StreamKind,
    quality: String,
    headers: HashMap<String, String>,
    allow_unsandboxed: bool,
) {
    if seen_urls.insert(url.clone()) {
        streams.push(StreamSource {
            url,
            quality,
            format,
            kind,
            allow_unsandboxed,
            headers,
            subtitles: Vec::new(),
        });
    }
}

fn insert_stream(
    streams: &mut Vec<StreamSource>,
    seen_urls: &mut HashSet<String>,
    url: String,
    format: StreamFormat,
    quality: String,
    headers: HashMap<String, String>,
    allow_unsandboxed: bool,
) {
    let kind = StreamKind::from_format(format);
    insert_stream_kind(
        streams,
        seen_urls,
        url,
        format,
        kind,
        quality,
        headers,
        allow_unsandboxed,
    );
}

fn looks_like_valid_embed_html(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.len() < 40 {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    if [
        "just a moment",
        "cf-chl",
        "cf_chl",
        "cf-browser-verification",
        "challenge-platform",
        "attention required",
        "checking your browser before accessing",
        "enable javascript and cookies to continue",
        "ddos protection by cloudflare",
        "page not found",
        "404 not found",
        "video not found",
        "file not found",
        "access denied",
        "error 404",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
    {
        return false;
    }
    let looks_html = lower.contains("<!doctype html")
        || lower.contains("<html")
        || lower.contains("<body")
        || lower.contains("<iframe")
        || lower.contains("<script");
    if !looks_html {
        return false;
    }
    [
        "<iframe", "<video", "<script", ".m3u8", "player", "embed", "jwplayer", "videojs", "hls",
        "sources", "data-src",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn magnet_from_info_hash(info_hash: &str) -> Option<String> {
    let hash = info_hash.trim();
    if hash.len() < 32
        || !hash
            .chars()
            .all(|character| character.is_ascii_alphanumeric())
    {
        return None;
    }
    Some(format!("magnet:?xt=urn:btih:{hash}"))
}

fn parse_stremio_streams(raw_body: &str, headers: &HashMap<String, String>) -> Vec<StreamSource> {
    let Ok(root) = serde_json::from_str::<Value>(raw_body) else {
        return Vec::new();
    };
    let Some(streams) = root.get("streams").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut results: Vec<StreamSource> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for stream in streams {
        let title = stream
            .get("title")
            .and_then(Value::as_str)
            .or_else(|| stream.get("name").and_then(Value::as_str))
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| {
                let single_line = value.split_whitespace().collect::<Vec<_>>().join(" ");
                if single_line.chars().count() > 90 {
                    format!("{}…", single_line.chars().take(89).collect::<String>())
                } else {
                    single_line
                }
            })
            .unwrap_or_else(|| "Torrent".to_owned());

        let info_hash = stream
            .get("infoHash")
            .and_then(Value::as_str)
            .and_then(magnet_from_info_hash);
        let raw_url = stream
            .get("url")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let magnet = info_hash.or_else(|| {
            raw_url
                .filter(|url| url.starts_with("magnet:"))
                .map(str::to_owned)
        });
        if let Some(magnet) = magnet {
            if seen.insert(magnet.clone()) {
                results.push(StreamSource {
                    url: magnet,
                    quality: title,
                    format: StreamFormat::Mp4,
                    kind: StreamKind::Magnet,
                    allow_unsandboxed: false,
                    headers: headers.clone(),
                    subtitles: Vec::new(),
                });
            }
            continue;
        }
        if let Some(url) =
            raw_url.filter(|url| url.starts_with("http://") || url.starts_with("https://"))
        {
            if let Some(format) = StreamFormat::from_url(url) {
                if seen.insert(url.to_owned()) {
                    results.push(StreamSource {
                        url: url.to_owned(),
                        quality: title,
                        format,
                        kind: StreamKind::from_format(format),
                        allow_unsandboxed: false,
                        headers: headers.clone(),
                        subtitles: Vec::new(),
                    });
                }
            }
        }
    }
    results
}

fn media_url_regexes() -> &'static (Regex, Regex) {
    static REGEXES: OnceLock<(Regex, Regex)> = OnceLock::new();
    REGEXES.get_or_init(|| {
        let absolute = Regex::new(
            r#"(?i)(?:https?:)?//[^\s"'<>\\(){};,]+?\.(?:m3u8|mp4|mkv)(?:\?[^\s"'<>\\(){};,]*)?"#,
        )
        .expect("regex absoluto de mídia válido");
        let relative = Regex::new(
            r#"(?i)(?:^|[\s"'=(:,])((?:\.{0,2}/|/)?[^\s"'<>\\(){};,]*?\.(?:m3u8|mp4|mkv)(?:\?[^\s"'<>\\(){};,]*)?)"#,
        )
        .expect("regex relativo de mídia válido");
        (absolute, relative)
    })
}

fn normalize_script_text(text: &str) -> String {
    text.replace("\\/", "/")
        .replace("\\u0026", "&")
        .replace("\\u003d", "=")
        .replace("\\u003D", "=")
        .replace("&amp;", "&")
}

fn trim_media_candidate(raw: &str) -> &str {
    raw.trim().trim_matches(|character: char| {
        matches!(
            character,
            '"' | '\'' | '`' | ')' | ']' | '}' | ';' | ',' | '<' | '>'
        )
    })
}

fn find_media_urls_in_text(text: &str) -> Vec<String> {
    let normalized = normalize_script_text(text);
    let (absolute, relative) = media_url_regexes();
    let mut urls = Vec::new();
    let mut seen = HashSet::new();

    let mut ranges = Vec::new();
    for found in absolute.find_iter(&normalized) {
        let raw = trim_media_candidate(found.as_str()).to_owned();
        ranges.push((found.start(), found.end()));
        if !raw.is_empty() && seen.insert(raw.clone()) {
            urls.push(raw);
        }
    }

    let mut masked = normalized.into_bytes();
    for (start, end) in ranges {
        for byte in &mut masked[start..end] {
            if *byte != b'\n' && *byte != b'\r' {
                *byte = b' ';
            }
        }
    }
    let masked = String::from_utf8_lossy(&masked);

    for captures in relative.captures_iter(&masked) {
        if let Some(capture) = captures.get(1) {
            let raw = trim_media_candidate(capture.as_str()).to_owned();
            if !raw.is_empty() && seen.insert(raw.clone()) {
                urls.push(raw);
            }
        }
    }

    urls.truncate(64);
    urls
}

fn find_embed_page_sources(text: &str) -> Vec<String> {
    if !text.contains('<') {
        return Vec::new();
    }
    let document = Html::parse_document(text);
    let Ok(selector) = Selector::parse("iframe, video, source, embed") else {
        return Vec::new();
    };
    let mut sources = Vec::new();
    for element in document.select(&selector) {
        for attribute in ["src", "data-src", "data-file"] {
            if let Some(value) = element.value().attr(attribute) {
                let trimmed = value.trim();
                if !trimmed.is_empty() && !sources.iter().any(|item| item == trimmed) {
                    sources.push(trimmed.to_owned());
                }
            }
        }
    }
    sources
}

fn media_headers_with_source(
    base_headers: &HashMap<String, String>,
    source_page: &Url,
) -> HashMap<String, String> {
    let mut headers = base_headers.clone();
    if !headers.contains_key("referer") {
        headers.insert("referer".to_owned(), source_page.to_string());
    }
    if !headers.contains_key("origin") {
        if let Some(host) = source_page.host_str() {
            let origin = match source_page.port() {
                Some(port) => format!("{}://{}:{}", source_page.scheme(), host, port),
                None => format!("{}://{}", source_page.scheme(), host),
            };
            headers.insert("origin".to_owned(), origin);
        }
    }
    headers
}

fn collect_text_media_and_embeds(
    text: &str,
    page_base: &Url,
    base_headers: &HashMap<String, String>,
    depth: usize,
    results: &mut Vec<ResolvedMediaStream>,
    seen_media: &mut HashSet<String>,
    queue: &mut VecDeque<(Url, usize)>,
) {
    for raw in find_media_urls_in_text(text) {
        let candidate = trim_media_candidate(&raw);
        let Some(resolved) = resolve_asset_url(page_base, candidate, false) else {
            continue;
        };
        let Some(format) = StreamFormat::from_url(&resolved) else {
            continue;
        };
        if seen_media.insert(resolved.clone()) {
            results.push(ResolvedMediaStream {
                url: resolved,
                format,
                headers: media_headers_with_source(base_headers, page_base),
            });
        }
    }

    for raw in find_embed_page_sources(text) {
        let Some(resolved) = resolve_asset_url(page_base, &raw, false) else {
            continue;
        };
        if let Some(format) = StreamFormat::from_url(&resolved) {
            if seen_media.insert(resolved.clone()) {
                results.push(ResolvedMediaStream {
                    url: resolved,
                    format,
                    headers: media_headers_with_source(base_headers, page_base),
                });
            }
            continue;
        }
        if depth < MAX_EMBED_DEPTH {
            if let Ok(url) = Url::parse(&resolved) {
                queue.push_back((url, depth + 1));
            }
        }
    }
}

fn extract_regex_records(
    regex: &Regex,
    text: &str,
    fields: &HashMap<String, String>,
    plugin_id: &str,
) -> Result<Vec<HashMap<String, String>>> {
    let mut records = Vec::new();
    for captures in regex.captures_iter(text) {
        let mut record = HashMap::new();
        for (field, group) in fields {
            let group = group.trim();
            let matched = if let Ok(index) = group.parse::<usize>() {
                captures.get(index)
            } else {
                captures.name(group)
            };
            if let Some(matched) = matched {
                let value = matched.as_str().trim();
                if !value.is_empty() {
                    record.insert(field.clone(), value.to_owned());
                }
            }
        }
        if !record.is_empty() {
            records.push(record);
        }
    }
    if records.is_empty() {
        return Err(MythraError::InvalidResponse(format!(
            "plugin '{plugin_id}': extrator regex não encontrou correspondências no corpo da resposta"
        )));
    }
    Ok(records)
}

fn result_is_empty(result: &FetchResult) -> bool {
    result.records.is_empty() || result.records.iter().all(HashMap::is_empty)
}

/// Classificação limpa de bloqueios/desafios de borda (Cloudflare, 403/429 e
/// HTML inesperado em endpoints JSON).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChallengeKind {
    Cloudflare,
    HttpBlocked(u16),
    UnexpectedHtml,
}

impl ChallengeKind {
    fn code(self) -> &'static str {
        match self {
            Self::Cloudflare => "cloudflare_challenge",
            Self::HttpBlocked(403) => "http_403",
            Self::HttpBlocked(429) => "http_429",
            Self::HttpBlocked(_) => "http_blocked",
            Self::UnexpectedHtml => "unexpected_html",
        }
    }

    fn label(self) -> String {
        match self {
            Self::Cloudflare => "desafio Cloudflare".to_owned(),
            Self::HttpBlocked(403) => "bloqueio HTTP 403".to_owned(),
            Self::HttpBlocked(429) => "limite/bloqueio HTTP 429".to_owned(),
            Self::HttpBlocked(status) => format!("bloqueio HTTP {status}"),
            Self::UnexpectedHtml => "HTML inesperado em endpoint JSON".to_owned(),
        }
    }
}

fn text_has_cloudflare_challenge(text: &str) -> bool {
    let bytes = text.as_bytes();
    let sample_len = bytes.len().min(64 * 1024);
    let sample = String::from_utf8_lossy(&bytes[..sample_len]).to_ascii_lowercase();
    if sample.contains("cloudflare")
        && (sample.contains("challenge")
            || sample.contains("just a moment")
            || sample.contains("attention required")
            || sample.contains("captcha")
            || sample.contains("checking your browser"))
    {
        return true;
    }
    [
        "just a moment...",
        "just a moment",
        "cf-browser-verification",
        "cf-chl-",
        "cf_chl_",
        "challenge-platform",
        "attention required! | cloudflare",
        "attention required",
        "checking your browser before accessing",
        "enable javascript and cookies to continue",
        "ddos protection by cloudflare",
    ]
    .iter()
    .any(|marker| sample.contains(marker))
}

fn headers_have_cloudflare_challenge(headers: &HeaderMap) -> bool {
    headers
        .get("cf-mitigated")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("challenge"))
}

fn body_has_cloudflare_challenge(body: &[u8]) -> bool {
    let sample_len = body.len().min(64 * 1024);
    text_has_cloudflare_challenge(&String::from_utf8_lossy(&body[..sample_len]))
}

fn looks_like_challenge(headers: &HeaderMap, body: &[u8]) -> bool {
    headers_have_cloudflare_challenge(headers) || body_has_cloudflare_challenge(body)
}

fn looks_like_html_body(body: &[u8]) -> bool {
    let sample_len = body.len().min(4 * 1024);
    let sample = String::from_utf8_lossy(&body[..sample_len])
        .trim_start()
        .to_ascii_lowercase();
    sample.starts_with("<!doctype html")
        || sample.starts_with("<html")
        || sample.starts_with("<head")
        || sample.starts_with("<body")
        || (sample.starts_with('<') && sample.contains("<html"))
}

fn classify_response_issue(
    status: Option<u16>,
    headers: &HeaderMap,
    body: &[u8],
    expects_json: bool,
) -> Option<ChallengeKind> {
    if looks_like_challenge(headers, body) {
        return Some(ChallengeKind::Cloudflare);
    }
    if let Some(status) = status {
        if status == 403 || status == 429 {
            return Some(ChallengeKind::HttpBlocked(status));
        }
    }
    if expects_json && looks_like_html_body(body) {
        return Some(ChallengeKind::UnexpectedHtml);
    }
    None
}

fn mirror_origin(manifest: &PluginManifest, mirror: &MirrorConfig) -> String {
    let from_template = mirror
        .primary_action()
        .and_then(|action| mirror.specs_for(action).into_iter().next())
        .and_then(|spec| Url::parse(spec.url_template.trim()).ok())
        .and_then(|url| {
            url.host_str().map(|host| {
                let port = url.port_or_known_default().unwrap_or(0);
                format!("{}://{}:{}", url.scheme(), host.to_ascii_lowercase(), port)
            })
        });
    from_template
        .or_else(|| {
            manifest
                .base_url
                .as_deref()
                .and_then(|base| Url::parse(base.trim()).ok())
                .and_then(|url| {
                    url.host_str().map(|host| {
                        let port = url.port_or_known_default().unwrap_or(0);
                        format!("{}://{}:{}", url.scheme(), host.to_ascii_lowercase(), port)
                    })
                })
        })
        .unwrap_or_default()
}

fn mirror_circuit_key(manifest: &PluginManifest, mirror: &MirrorConfig) -> String {
    format!(
        "{}|{}|{}",
        manifest.id,
        mirror.id,
        mirror_origin(manifest, mirror)
    )
}

fn classify_mirror_failure(error: &MythraError) -> Option<FailureKind> {
    let full = error.to_string().to_ascii_lowercase();
    if full.contains("cloudflare")
        || full.contains("just a moment")
        || full.contains("cf-chl")
        || full.contains("desafio")
        || full.contains("challenge")
    {
        return Some(FailureKind::Cloudflare);
    }
    if full.contains("timeout")
        || full.contains("timed out")
        || full.contains("excedeu o timeout")
        || full.contains("tempo limite")
    {
        return Some(FailureKind::Timeout);
    }
    match error {
        MythraError::UpstreamStatus { status, .. } => match *status {
            403 => Some(FailureKind::Http403),
            404 => Some(FailureKind::Http404),
            429 => Some(FailureKind::Http429),
            _ => None,
        },
        _ => None,
    }
}

fn record_mirror_circuit_outcome(circuit_key: &str, result: &Result<FetchResult>) {
    match result {
        Ok(_) => circuit_breaker::record_success(circuit_key),
        Err(error) => {
            if let Some(kind) = classify_mirror_failure(error) {
                if circuit_breaker::record_failure(circuit_key, kind) {
                    tracing::info!(
                        circuit = %circuit_key,
                        failure = kind.as_str(),
                        "circuit breaker aberto: espelho entrou em cooldown"
                    );
                }
            }
        }
    }
}

fn kairou_resolved_elapsed_ms(raw_elapsed_ms: u64, reported_latency_ms: Option<u64>) -> u64 {
    if raw_elapsed_ms == 0 {
        reported_latency_ms.unwrap_or(1).max(1)
    } else {
        raw_elapsed_ms
    }
}

fn format_cooldown(remaining: Duration) -> String {
    let seconds = remaining.as_secs();
    if seconds >= 60 {
        format!("{} min {} s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds} s")
    }
}

struct TemplateContext {
    query: String,
    id: String,
    media_id: String,
    unit_id: String,
    page: String,
    imdb_id: String,
    tmdb_id: String,
    anilist_id: String,
    ia_id: String,
    openlibrary_id: String,
    libgen_id: String,
    origin_mirror: Option<String>,
    season: String,
    episode: String,
    media_type: String,
    base_url: String,
    title: String,
    alternative_titles: String,
    year: String,
    language: String,
    lang: String,
    language_iso: String,
    language_name: String,
}

impl TemplateContext {
    #[allow(clippy::too_many_arguments)]
    fn new(
        query: &str,
        id: &str,
        media_id: &str,
        unit_id: &str,
        page: &str,
        runtime: &RuntimeContext,
        fallback_media_type: MediaType,
        base_url: &str,
    ) -> Self {
        let raw_title = runtime
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| query.to_owned());
        Self {
            query: normalize_search_query(query),
            id: id.to_owned(),
            media_id: media_id.to_owned(),
            unit_id: unit_id.to_owned(),
            page: page.to_owned(),
            imdb_id: runtime.external_ids.imdb_id.clone().unwrap_or_default(),
            tmdb_id: runtime.external_ids.tmdb_id.clone().unwrap_or_default(),
            anilist_id: runtime.external_ids.anilist_id.clone().unwrap_or_default(),
            ia_id: runtime.external_ids.ia_id.clone().unwrap_or_default(),
            openlibrary_id: runtime
                .external_ids
                .openlibrary_id
                .clone()
                .unwrap_or_default(),
            libgen_id: runtime.external_ids.libgen_id.clone().unwrap_or_default(),
            origin_mirror: runtime.origin_mirror.clone(),
            season: runtime
                .season
                .map(|season| season.to_string())
                .unwrap_or_else(|| "1".to_owned()),
            episode: runtime
                .episode
                .map(format_number)
                .unwrap_or_else(|| "1".to_owned()),
            media_type: media_type_key(runtime.media_type.unwrap_or(fallback_media_type))
                .to_owned(),
            base_url: base_url.trim().trim_end_matches('/').to_owned(),
            title: sanitize_title_placeholder(&raw_title),
            alternative_titles: runtime
                .alternative_titles
                .iter()
                .map(|title| sanitize_title_placeholder(title))
                .filter(|title| !title.is_empty())
                .collect::<Vec<_>>()
                .join("|"),
            year: runtime
                .year
                .map(|year| year.to_string())
                .unwrap_or_default(),
            language: String::new(),
            lang: String::new(),
            language_iso: String::new(),
            language_name: String::new(),
        }
    }

    fn apply_language(&mut self, language: Option<&str>) {
        let Some(raw) = language.map(str::trim).filter(|value| !value.is_empty()) else {
            return;
        };
        self.language = normalize_language_code(raw).unwrap_or_default();
        self.lang = language_short_code(raw);
        self.language_iso = language_iso639_2(raw);
        self.language_name = language_english_name(raw);
    }

    fn value(&self, placeholder: &str) -> &str {
        match placeholder {
            "query" => &self.query,
            "id" => &self.id,
            "media_id" => &self.media_id,
            "unit_id" => &self.unit_id,
            "page" => &self.page,
            "imdb_id" => &self.imdb_id,
            "tmdb_id" => &self.tmdb_id,
            "anilist_id" => &self.anilist_id,
            "ia_id" => &self.ia_id,
            "openlibrary_id" => &self.openlibrary_id,
            "season" => &self.season,
            "episode" => &self.episode,
            "media_type" => &self.media_type,
            "base_url" => &self.base_url,
            "title" => &self.title,
            "alternative_titles" => &self.alternative_titles,
            "year" => &self.year,
            "language" => &self.language,
            "lang" => &self.lang,
            "language_iso" => &self.language_iso,
            "language_name" => &self.language_name,
            _ => "",
        }
    }
}

fn media_type_key(media_type: MediaType) -> &'static str {
    match media_type {
        MediaType::Movie => "movie",
        MediaType::Series => "series",
        MediaType::Anime => "anime",
        MediaType::Manga => "manga",
        MediaType::Manhwa => "manhwa",
        MediaType::Book => "book",
    }
}

fn percent_encode_path(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~' | b'/' | b':')
        {
            encoded.push(char::from(*byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

const OPTIONAL_LANGUAGE_PLACEHOLDERS: [&str; 4] =
    ["language", "lang", "language_iso", "language_name"];

fn is_plausible_archive_id(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with('/')
        && !trimmed.starts_with('.')
        && !trimmed.contains('/')
        && !trimmed.contains("://")
}

fn remove_optional_placeholder(rendered: &mut String, placeholder: &str) {
    let needle = format!("{{{placeholder}}}");
    while let Some(index) = rendered.find(&needle) {
        let end = index + needle.len();
        // Cláusula do Internet Archive: ` AND language:({language_name})` ou
        // sua forma percent-encoded (`%20AND%20language%3A%28...%29`).
        let clause_variants = [
            format!(" AND language:({needle})"),
            format!("%20AND%20language%3A%28{needle}%29"),
        ];
        let mut removed_clause = false;
        for clause_needle in &clause_variants {
            let mut search_from = 0usize;
            while let Some(relative) = rendered[search_from..].find(clause_needle) {
                let clause_start = search_from + relative;
                let clause_end = clause_start + clause_needle.len();
                if index >= clause_start && index < clause_end {
                    let preceded_by_token =
                        rendered[..clause_start]
                            .chars()
                            .last()
                            .is_some_and(|character| {
                                character.is_ascii_alphanumeric()
                                    || matches!(character, '"' | '\'' | ')' | ']' | '}')
                            });
                    if preceded_by_token {
                        rendered.replace_range(clause_start..clause_end, "");
                        removed_clause = true;
                        break;
                    }
                }
                search_from = clause_end;
            }
            if removed_clause {
                break;
            }
        }
        if removed_clause {
            continue;
        }
        // Parâmetro de query string: `&lang={lang}` ou `?lang={lang}`.
        let delimiter = rendered[..index].rfind(['?', '&']);
        let Some(delimiter_pos) = delimiter else {
            rendered.replace_range(index..end, "");
            continue;
        };
        let delimiter_char = rendered.as_bytes()[delimiter_pos] as char;
        let has_equals = rendered[delimiter_pos..index].contains('=');
        if !has_equals {
            rendered.replace_range(index..end, "");
            continue;
        }
        if delimiter_char == '&' {
            rendered.replace_range(delimiter_pos..end, "");
        } else if rendered[end..].starts_with('&') {
            // Mantém o `?` para o próximo parâmetro.
            rendered.replace_range(delimiter_pos + 1..end + 1, "");
        } else {
            rendered.replace_range(delimiter_pos..end, "");
        }
    }
}

fn render_url_template(template: &str, context: &TemplateContext, plugin_id: &str) -> Result<Url> {
    let mutable_placeholders = template.matches('{').count() > 1;
    let mut rendered = template.trim().to_owned();
    for placeholder in OPTIONAL_LANGUAGE_PLACEHOLDERS {
        if context.value(placeholder).is_empty() && rendered.contains(&format!("{{{placeholder}}}"))
        {
            remove_optional_placeholder(&mut rendered, placeholder);
        }
    }
    // Alguns extratores devolvem `id` já absoluto (ex.: `link[rel=canonical]`).
    // Em templates da forma `https://host{id}` evita concatenar duas origens
    // (`https://hosthttps://host/...`), usando o valor absoluto diretamente.
    if let Some(open) = rendered.find('{') {
        if let Some(close_rel) = rendered[open..].find('}') {
            let placeholder = rendered[open + 1..open + close_rel].to_owned();
            let prefix = rendered[..open].to_owned();
            if matches!(placeholder.as_str(), "id" | "media_id" | "unit_id") {
                let host_prefix = prefix
                    .strip_prefix("https://")
                    .or_else(|| prefix.strip_prefix("http://"));
                if host_prefix.is_some_and(|rest| !rest.is_empty() && !rest.contains('/')) {
                    let value = context.value(&placeholder);
                    if value.starts_with("http://") || value.starts_with("https://") {
                        let suffix = rendered[open + close_rel + 1..].to_owned();
                        rendered = format!("{value}{suffix}");
                    }
                }
            }
        }
    }
    for placeholder in ALLOWED_PLACEHOLDERS {
        let needle = format!("{{{placeholder}}}");
        if !rendered.contains(&needle) {
            continue;
        }
        let raw_value = context.value(placeholder);
        let fallback_archive_id;
        let value = if placeholder == "ia_id" && raw_value.is_empty() {
            let id_candidate = context.value("id");
            let media_candidate = context.value("media_id");
            fallback_archive_id = if is_plausible_archive_id(id_candidate) {
                id_candidate
            } else if is_plausible_archive_id(media_candidate) {
                media_candidate
            } else {
                ""
            };
            fallback_archive_id
        } else {
            raw_value
        };
        if value.is_empty() {
            return Err(MythraError::Upstream(format!(
                "plugin '{plugin_id}': placeholder '{{{placeholder}}}' sem valor para o template '{}'",
                template.trim()
            )));
        }
        let encoded =
            if placeholder == "base_url" || (template.trim() == needle && !mutable_placeholders) {
                value.to_owned()
            } else if matches!(placeholder, "id" | "media_id" | "unit_id") {
                percent_encode_path(value)
            } else {
                percent_encode(value)
            };
        rendered = rendered.replace(&needle, &encoded);
    }

    let rendered = rendered.trim();
    match Url::parse(rendered) {
        Ok(url) => {
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err(MythraError::InvalidResponse(format!(
                    "plugin '{plugin_id}': o template gerou uma URL que não é http/https: '{rendered}'"
                )));
            }
            Ok(url)
        }
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let base = context.value("base_url");
            if base.is_empty() {
                return Err(MythraError::InvalidResponse(format!(
                    "plugin '{plugin_id}': URL relativa '{rendered}' gerada sem 'base_url' no manifesto"
                )));
            }
            let normalized_base = if rendered.starts_with('/')
                || rendered.starts_with('?')
                || rendered.starts_with('#')
                || base.ends_with('/')
            {
                base.to_owned()
            } else {
                format!("{base}/")
            };
            let base_url = Url::parse(&normalized_base).map_err(|error| {
                MythraError::InvalidResponse(format!(
                    "plugin '{plugin_id}': 'base_url' inválida: {error}"
                ))
            })?;
            let url = base_url.join(rendered).map_err(|error| {
                MythraError::InvalidResponse(format!(
                    "plugin '{plugin_id}': URL relativa inválida '{rendered}': {error}"
                ))
            })?;
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                return Err(MythraError::InvalidResponse(format!(
                    "plugin '{plugin_id}': a URL resolvida não é http/https: '{url}'"
                )));
            }
            Ok(url)
        }
        Err(error) => Err(MythraError::InvalidResponse(format!(
            "plugin '{plugin_id}': URL inválida gerada pelo template '{rendered}': {error}"
        ))),
    }
}

fn render_body_template(
    template: &str,
    context: &TemplateContext,
    plugin_id: &str,
) -> Result<String> {
    let mut rendered = template.to_owned();
    for placeholder in ALLOWED_PLACEHOLDERS {
        let escaped = escape_json_fragment(context.value(placeholder));
        rendered = rendered.replace(&format!("{{{placeholder}}}"), &escaped);
    }
    if rendered.len() > 1024 * 1024 {
        return Err(MythraError::InvalidResponse(format!(
            "plugin '{plugin_id}': body_template gerou um corpo excessivamente grande"
        )));
    }
    Ok(rendered)
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(*byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn escape_json_fragment(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            control if control.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", u32::from(control)));
            }
            other => escaped.push(other),
        }
    }
    escaped
}

// -------------------------------------------------------------------------
// Extração JSONPath / HTML CSS
// -------------------------------------------------------------------------

/// Resolve um caminho JSON relativo a `value`.
///
/// Aceita `""`/`"."`/`"$"` (o próprio valor), JSON Pointer (`"/results"`,
/// `"/formats/image~1jpeg"`), `$.campo`, caminho com ponto (`"show.name"`,
/// `"items.0.id"`) e índices numéricos em arrays.
fn resolve_json_path<'a>(value: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.trim();
    if path.is_empty() || path == "." || path == "$" || path == "/" {
        return Some(value);
    }
    if path.starts_with('/') {
        return value.pointer(path);
    }

    let path = path
        .strip_prefix("$.")
        .or_else(|| path.strip_prefix('$'))
        .unwrap_or(path);
    if path.is_empty() {
        return Some(value);
    }

    let mut current = value;
    for segment in path.split('.').filter(|segment| !segment.is_empty()) {
        if let Ok(index) = segment.parse::<usize>() {
            current = current.get(index)?;
        } else {
            current = current.get(segment)?;
        }
    }
    Some(current)
}

fn json_scalar_to_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(boolean) => Some(boolean.to_string()),
        Value::Array(items) => {
            let joined = items
                .iter()
                .filter_map(json_scalar_to_string)
                .collect::<Vec<_>>()
                .join(",");
            (!joined.is_empty()).then_some(joined)
        }
        Value::Null | Value::Object(_) => None,
    }
}

fn apply_value_map(
    value_maps: &HashMap<String, HashMap<String, String>>,
    field: &str,
    raw: &str,
) -> String {
    let Some(map) = value_maps.get(field) else {
        return raw.to_owned();
    };
    if let Some(mapped) = map.get(raw) {
        return mapped.clone();
    }
    if let Some((_, mapped)) = map.iter().find(|(key, _)| key.eq_ignore_ascii_case(raw)) {
        return mapped.clone();
    }
    if let Some(default) = map.get("*") {
        return default.clone();
    }
    raw.to_owned()
}

/// Renderiza templates de campos (`{"poster_url": "https://covers/{cover_i}"}`)
/// resolvendo cada placeholder primeiro no item e depois no documento raiz.
/// Placeholders ausentes fazem o campo ser omitido (sem falhar a extração).
fn render_field_template(
    template: &str,
    item: &Value,
    root: &Value,
    index: usize,
) -> Option<String> {
    let mut rendered = String::with_capacity(template.len());
    let mut cursor = 0usize;
    while let Some(relative_open) = template[cursor..].find('{') {
        let open = cursor + relative_open;
        rendered.push_str(&template[cursor..open]);
        let relative_close = template[open + 1..].find('}')?;
        let close = open + 1 + relative_close;
        let name = &template[open + 1..close];

        let value = if name == "index" {
            Some((index + 1).to_string())
        } else if name == "item" {
            json_scalar_to_string(item)
        } else {
            resolve_json_path(item, name)
                .and_then(json_scalar_to_string)
                .or_else(|| resolve_json_path(root, name).and_then(json_scalar_to_string))
        }?;
        rendered.push_str(value.trim());
        cursor = close + 1;
    }
    rendered.push_str(&template[cursor..]);
    Some(rendered.trim().to_owned())
}

/// Renderiza o `image_url_template` de forma estrita: placeholders ausentes
/// geram `InvalidResponse` (permitindo que o fallback tente outro espelho).
fn render_image_template(
    template: &str,
    root: &Value,
    item: &Value,
    item_scalar: Option<&str>,
    index: usize,
    plugin_id: &str,
) -> Result<String> {
    let mut rendered = String::with_capacity(template.len());
    let mut cursor = 0usize;
    while let Some(relative_open) = template[cursor..].find('{') {
        let open = cursor + relative_open;
        rendered.push_str(&template[cursor..open]);
        let Some(relative_close) = template[open + 1..].find('}') else {
            return Err(MythraError::InvalidResponse(format!(
                "plugin '{plugin_id}': image_url_template com placeholder aberto sem '}}'"
            )));
        };
        let close = open + 1 + relative_close;
        let name = &template[open + 1..close];

        let value = if name == "index" {
            Some((index + 1).to_string())
        } else if name == "item" {
            item_scalar
                .map(str::to_owned)
                .or_else(|| json_scalar_to_string(item))
        } else {
            resolve_json_path(root, name)
                .and_then(json_scalar_to_string)
                .or_else(|| resolve_json_path(item, name).and_then(json_scalar_to_string))
        };
        let Some(value) = value else {
            return Err(MythraError::InvalidResponse(format!(
                "plugin '{plugin_id}': image_url_template: placeholder '{{{name}}}' não encontrado"
            )));
        };
        rendered.push_str(value.trim());
        cursor = close + 1;
    }
    rendered.push_str(&template[cursor..]);
    Ok(rendered.trim().to_owned())
}

fn extract_json_records(
    root: &Value,
    root_path: &str,
    fields: &HashMap<String, String>,
    image_url_template: Option<&str>,
    value_maps: &HashMap<String, HashMap<String, String>>,
    plugin_id: &str,
) -> Result<Vec<HashMap<String, String>>> {
    let selected = match resolve_json_path(root, root_path) {
        Some(Value::Null) | None if root_path.trim() == "/files" => return Ok(Vec::new()),
        Some(value) => value,
        None => {
            return Err(MythraError::InvalidResponse(format!(
                "plugin '{plugin_id}': root_path '{root_path}' não encontrado na resposta JSON"
            )))
        }
    };

    let items: Vec<&Value> = match selected {
        Value::Array(array) => array.iter().collect(),
        Value::Object(_) => vec![selected],
        _ => Vec::new(),
    };

    let mut records = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let mut record = HashMap::new();
        for (field, path) in fields {
            let text = if path.contains('{') || path.contains('}') {
                render_field_template(path, item, root, index)
            } else {
                resolve_json_path(item, path).and_then(json_scalar_to_string)
            };
            let Some(text) = text else {
                continue;
            };
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                record.insert(field.clone(), apply_value_map(value_maps, field, trimmed));
            }
        }

        if let Some(template) = image_url_template {
            let item_scalar = json_scalar_to_string(item);
            let rendered = render_image_template(
                template,
                root,
                item,
                item_scalar.as_deref(),
                index,
                plugin_id,
            )?;
            if !rendered.is_empty() {
                record.insert("image_url".to_owned(), rendered);
            }
        }

        records.push(record);
    }

    Ok(records)
}

fn extract_html_records(
    html: &str,
    item_selector: &str,
    fields: &HashMap<String, AttributeRule>,
    plugin_id: &str,
) -> Result<Vec<HashMap<String, String>>> {
    let document = Html::parse_document(html);
    let item_selector = Selector::parse(item_selector).map_err(|error| {
        MythraError::InvalidResponse(format!(
            "plugin '{plugin_id}': seletor CSS de item inválido: {error:?}"
        ))
    })?;

    let mut compiled_fields: Vec<(&String, &AttributeRule, Selector)> =
        Vec::with_capacity(fields.len());
    for (field, rule) in fields {
        let selector = Selector::parse(&rule.selector).map_err(|error| {
            MythraError::InvalidResponse(format!(
                "plugin '{plugin_id}': seletor CSS inválido para o campo '{field}': {error:?}"
            ))
        })?;
        compiled_fields.push((field, rule, selector));
    }

    let mut records = Vec::new();
    for item in document.select(&item_selector) {
        let mut record = HashMap::new();
        for (field, rule, selector) in &compiled_fields {
            // O seletor do campo pode apontar para um descendente ou para o
            // próprio elemento do item (ex.: item_selector "img.page" e campo
            // com selector "img.page" attribute "src").
            let target = item.select(selector).next().or_else(|| {
                if selector.matches(&item) {
                    Some(item)
                } else {
                    None
                }
            });

            let Some(target) = target else {
                continue;
            };
            let Some(value) = extract_html_value(target, rule.attribute.as_deref()) else {
                continue;
            };
            if !value.is_empty() {
                record.insert((*field).clone(), value);
            }
        }
        records.push(record);
    }

    Ok(records)
}

fn extract_html_value(element: ElementRef<'_>, attribute: Option<&str>) -> Option<String> {
    let attribute = attribute.map(str::trim).filter(|value| !value.is_empty());

    match attribute {
        None => normalized_element_text(element),
        Some(name) if name.eq_ignore_ascii_case("text") => normalized_element_text(element),
        Some(name)
            if name.eq_ignore_ascii_case("html") || name.eq_ignore_ascii_case("inner_html") =>
        {
            let html = element.inner_html();
            let trimmed = html.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        }
        Some(name) => element
            .attr(name)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned),
    }
}

fn normalized_element_text(element: ElementRef<'_>) -> Option<String> {
    let text = element.text().collect::<Vec<_>>().join(" ");
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!normalized.is_empty()).then_some(normalized)
}

// -------------------------------------------------------------------------
// Mapeamento de campos / URLs / números
// -------------------------------------------------------------------------

fn nonempty_field(record: &HashMap<String, String>, field: &str) -> Option<String> {
    let value = record.get(field)?.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_owned())
    }
}

fn parse_f32_field(record: &HashMap<String, String>, field: &str) -> Option<f32> {
    let value = record.get(field)?.trim().parse::<f32>().ok()?;
    value.is_finite().then_some(value)
}

fn parse_u32_field(record: &HashMap<String, String>, field: &str) -> Option<u32> {
    let raw = record.get(field)?.trim();
    if let Ok(value) = raw.parse::<u32>() {
        return Some(value);
    }
    let value = raw.parse::<f64>().ok()?;
    if value.is_finite() && value >= 0.0 && value <= f64::from(u32::MAX) {
        Some(value as u32)
    } else {
        None
    }
}

fn format_number(value: f32) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

/// Resolve URLs relativas contra a URL final da resposta. Só aceita `http(s)`
/// (e `data:` quando `allow_data` for verdadeiro, para imagens de páginas).
fn resolve_asset_url(base_url: &Url, raw: &str, allow_data: bool) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    if allow_data && raw.len() >= 5 && raw.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return Some(raw.to_owned());
    }

    match Url::parse(raw) {
        Ok(parsed) => {
            if matches!(parsed.scheme(), "http" | "https") {
                Some(parsed.to_string())
            } else {
                None
            }
        }
        Err(url::ParseError::RelativeUrlWithoutBase) => base_url
            .join(raw)
            .ok()
            .filter(|joined| matches!(joined.scheme(), "http" | "https"))
            .map(|joined| joined.to_string()),
        Err(_) => None,
    }
}

async fn read_body_limited(
    response: reqwest::Response,
    limit: usize,
    plugin_id: &str,
) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!(
                "plugin '{plugin_id}': erro ao ler a resposta: {error}"
            ))
        })?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::InvalidResponse(format!(
                "plugin '{plugin_id}': resposta excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

#[async_trait]
impl MetadataProvider for DynamicPluginProvider {
    fn id(&self) -> &str {
        &self.manifest.id
    }

    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        self.manifest.supports_media_type(media_type)
    }

    async fn search(&self, query: &str, media_type: Option<MediaType>) -> Result<Vec<MediaItem>> {
        self.execute_search(query, media_type, &RequestOptions::default())
            .await
    }

    async fn search_with_options(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.execute_search(query, media_type, options).await
    }

    async fn get_details(&self, id: &str) -> Result<MediaItem> {
        self.execute_details(id).await
    }
}

#[async_trait]
impl VideoProvider for DynamicPluginProvider {
    fn id(&self) -> &str {
        &self.manifest.id
    }

    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        self.manifest.supports_media_type(media_type)
    }

    async fn search(&self, query: &str) -> Result<Vec<MediaItem>> {
        self.execute_search(query, None, &RequestOptions::default())
            .await
    }

    async fn search_with_options(
        &self,
        query: &str,
        options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.execute_search(query, None, options).await
    }

    async fn get_episodes(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        self.execute_episodes(media_id).await
    }

    async fn get_streams(&self, episode_id: &str) -> Result<Vec<StreamSource>> {
        self.execute_streams(episode_id, &RequestOptions::default())
            .await
    }

    async fn get_streams_with_options(
        &self,
        episode_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<StreamSource>> {
        self.execute_streams(episode_id, options).await
    }

    async fn get_details(&self, media_id: &str) -> Result<MediaItem> {
        self.execute_details(media_id).await
    }

    fn supports_direct_resolution(&self, item: &MediaItem) -> bool {
        self.supports_direct_video(item)
    }

    fn merge_catalog_context(&self, plugin_media_id: &str, catalog_item: &MediaItem) {
        self.merge_catalog_context_impl(plugin_media_id, catalog_item);
    }

    async fn get_direct_streams(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
    ) -> Result<Option<Vec<StreamSource>>> {
        self.execute_direct_streams(catalog_item, unit, &RequestOptions::default())
            .await
    }

    async fn get_direct_streams_with_options(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
        options: &RequestOptions,
    ) -> Result<Option<Vec<StreamSource>>> {
        self.execute_direct_streams(catalog_item, unit, options)
            .await
    }
}

#[async_trait]
impl ReadingProvider for DynamicPluginProvider {
    fn id(&self) -> &str {
        &self.manifest.id
    }

    fn name(&self) -> &str {
        &self.manifest.name
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        self.manifest.supports_media_type(media_type)
    }

    async fn search(&self, query: &str) -> Result<Vec<MediaItem>> {
        self.execute_search(query, None, &RequestOptions::default())
            .await
    }

    async fn search_with_options(
        &self,
        query: &str,
        options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.execute_search(query, None, options).await
    }

    async fn get_chapters(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        self.execute_chapters(media_id, &RequestOptions::default())
            .await
    }

    async fn get_chapters_with_options(
        &self,
        media_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<ContentUnit>> {
        self.execute_chapters(media_id, options).await
    }

    async fn get_pages(&self, chapter_id: &str) -> Result<Vec<PageSource>> {
        self.execute_pages(chapter_id, &RequestOptions::default())
            .await
    }

    async fn get_pages_with_options(
        &self,
        chapter_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<PageSource>> {
        self.execute_pages(chapter_id, options).await
    }

    async fn get_details(&self, media_id: &str) -> Result<MediaItem> {
        self.execute_details(media_id).await
    }

    fn supports_direct_resolution(&self, item: &MediaItem) -> bool {
        self.supports_direct_reading(item)
    }

    fn merge_catalog_context(&self, plugin_media_id: &str, catalog_item: &MediaItem) {
        self.merge_catalog_context_impl(plugin_media_id, catalog_item);
    }

    async fn get_direct_chapters(
        &self,
        catalog_item: &MediaItem,
    ) -> Result<Option<Vec<ContentUnit>>> {
        self.execute_direct_chapters(catalog_item, &RequestOptions::default())
            .await
    }

    async fn get_direct_chapters_with_options(
        &self,
        catalog_item: &MediaItem,
        options: &RequestOptions,
    ) -> Result<Option<Vec<ContentUnit>>> {
        self.execute_direct_chapters(catalog_item, options).await
    }

    async fn get_direct_pages(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
    ) -> Result<Option<Vec<PageSource>>> {
        self.execute_direct_pages(catalog_item, unit, &RequestOptions::default())
            .await
    }

    async fn get_direct_pages_with_options(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
        options: &RequestOptions,
    ) -> Result<Option<Vec<PageSource>>> {
        self.execute_direct_pages(catalog_item, unit, options).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    use axum::extract::{Path, Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use axum::{Json, Router};
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    fn test_client() -> Client {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("test client")
    }

    async fn spawn_router(router: Router) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{address}"), handle)
    }

    // ----------------------------- JSONPath mock -----------------------------

    #[derive(Clone)]
    struct JsonMockState {
        post_bodies: Arc<Mutex<Vec<Value>>>,
    }

    async fn json_search(
        State(state): State<JsonMockState>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Response {
        if headers.get("x-token").and_then(|value| value.to_str().ok()) != Some("secret") {
            return (StatusCode::UNAUTHORIZED, "missing default header").into_response();
        }
        if let Ok(mut log) = state.post_bodies.lock() {
            log.push(body.clone());
        }
        if body["q"] != "matrix" || body["page"] != "1" {
            return (StatusCode::BAD_REQUEST, "bad body").into_response();
        }
        Json(json!({
            "results": [
                {
                    "id": "m1",
                    "title": "The Matrix",
                    "poster": "/covers/m1.jpg",
                    "kind": "movie",
                    "imdb_id": "tt0133093",
                    "tags": ["action", "sci-fi"]
                }
            ]
        }))
        .into_response()
    }

    async fn json_details(headers: HeaderMap, Path(id): Path<String>) -> Response {
        if headers.get("x-token").and_then(|value| value.to_str().ok()) != Some("secret") {
            return (StatusCode::UNAUTHORIZED, "missing default header").into_response();
        }
        if id != "m1" {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        Json(json!({
            "id": "m1",
            "title": "The Matrix",
            "description": "Um hacker descobre a verdade sobre a realidade.",
            "poster": "/covers/m1.jpg",
            "type": "movie",
            "imdb_id": "tt0133093"
        }))
        .into_response()
    }

    async fn json_episodes(Path(id): Path<String>) -> Response {
        if id != "m1" {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        Json(json!({
            "episodes": [
                {"id": "e1", "title": "Pilot", "season": 2, "number": 1.5, "air_date": "2026-01-02"},
                {"id": "e2"}
            ]
        }))
        .into_response()
    }

    async fn json_streams(Path(episode_id): Path<String>) -> Response {
        if episode_id != "e1" {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        Json(json!({
            "streams": [
                {"url": "/media/e1.m3u8", "quality": "1080p"},
                {
                    "url": "https://cdn.example/e1.mp4",
                    "quality": "720p",
                    "format": "mp4",
                    "referer": "https://override.example/"
                }
            ]
        }))
        .into_response()
    }

    fn json_manifest(base: &str) -> PluginManifest {
        serde_json::from_value(json!({
            "id": "custom-hls-feed",
            "name": "Custom HLS Feed",
            "version": "1.0.0",
            "author": "Mythra Tests",
            "description": "Plugin de teste",
            "capabilities": ["metadata", "video"],
            "default_headers": {
                "X-Token": "secret",
                "Referer": "https://default.example/",
                "User-Agent": "MythraPluginTest/1.0"
            },
            "endpoints": {
                "search": {
                    "url_template": format!("{base}/search"),
                    "method": "POST",
                    "body_template": "{\"q\":\"{query}\",\"page\":\"{page}\"}",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/results",
                        "fields": {
                            "id": "id",
                            "title": "title",
                            "poster_url": "poster",
                            "media_type": "kind",
                            "external_ids.imdb": "imdb_id"
                        }
                    }
                },
                "details": {
                    "url_template": format!("{base}/items/{{id}}"),
                    "method": "GET",
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": {
                            "id": "id",
                            "title": "title",
                            "synopsis": "description",
                            "poster_url": "poster",
                            "media_type": "type",
                            "external_ids.imdb": "imdb_id"
                        }
                    }
                },
                "episodes": {
                    "url_template": format!("{base}/items/{{id}}/episodes"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/episodes",
                        "fields": {
                            "id": "id",
                            "title": "title",
                            "season": "season",
                            "number": "number",
                            "air_date": "air_date"
                        }
                    }
                },
                "streams": {
                    "url_template": format!("{base}/episodes/{{unit_id}}/streams"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/streams",
                        "fields": {
                            "url": "url",
                            "quality": "quality",
                            "format": "format",
                            "headers.Referer": "referer"
                        }
                    }
                }
            }
        }))
        .expect("manifest json")
    }

    #[tokio::test]
    async fn json_path_runtime_extracts_media_episodes_and_streams() {
        let state = JsonMockState {
            post_bodies: Arc::new(Mutex::new(Vec::new())),
        };
        let router = Router::new()
            .route("/search", post(json_search))
            .route("/items/{id}", get(json_details))
            .route("/items/{id}/episodes", get(json_episodes))
            .route("/episodes/{episode_id}/streams", get(json_streams))
            .with_state(state.clone());
        let (base, server) = spawn_router(router).await;

        let provider = DynamicPluginProvider::new(json_manifest(&base), test_client()).unwrap();

        let items = MetadataProvider::search(&provider, "matrix", None)
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        let item = &items[0];
        assert_eq!(item.id, "m1");
        assert_eq!(item.title, "The Matrix");
        assert_eq!(item.provider_id, "custom-hls-feed");
        assert_eq!(item.media_type, MediaType::Movie);
        assert_eq!(item.poster_url, Some(format!("{base}/covers/m1.jpg")));
        assert_eq!(
            item.external_ids.get("imdb").map(String::as_str),
            Some("tt0133093")
        );

        // POST com body_template renderizado e header padrão injetado.
        {
            let bodies = state.post_bodies.lock().unwrap();
            assert_eq!(bodies.len(), 1);
            assert_eq!(bodies[0]["q"], "matrix");
            assert_eq!(bodies[0]["page"], "1");
        }

        // Filtro de tipo é aplicado pelo MetadataProvider.
        assert!(
            MetadataProvider::search(&provider, "matrix", Some(MediaType::Book))
                .await
                .unwrap()
                .is_empty()
        );

        let details = MetadataProvider::get_details(&provider, "m1")
            .await
            .unwrap();
        assert_eq!(details.title, "The Matrix");
        assert_eq!(
            details.synopsis.as_deref(),
            Some("Um hacker descobre a verdade sobre a realidade.")
        );
        assert_eq!(details.poster_url, Some(format!("{base}/covers/m1.jpg")));

        let episodes = VideoProvider::get_episodes(&provider, "m1").await.unwrap();
        assert_eq!(episodes.len(), 2);
        match &episodes[0] {
            ContentUnit::Episode {
                id,
                season,
                number,
                title,
                air_date,
                ..
            } => {
                assert_eq!(id, "e1");
                assert_eq!(*season, 2);
                assert!((*number - 1.5).abs() < f32::EPSILON);
                assert_eq!(title, "Pilot");
                assert_eq!(air_date.as_deref(), Some("2026-01-02"));
            }
            other => panic!("esperava episódio, recebeu {other:?}"),
        }
        match &episodes[1] {
            ContentUnit::Episode {
                id,
                season,
                number,
                title,
                air_date,
                ..
            } => {
                assert_eq!(id, "e2");
                assert_eq!(*season, 1);
                assert!((*number - 2.0).abs() < f32::EPSILON);
                assert_eq!(title, "Episódio 2");
                assert!(air_date.is_none());
            }
            other => panic!("esperava episódio, recebeu {other:?}"),
        }

        let streams = VideoProvider::get_streams(&provider, "e1").await.unwrap();
        assert_eq!(streams.len(), 2);

        assert_eq!(streams[0].url, format!("{base}/media/e1.m3u8"));
        assert_eq!(streams[0].quality, "1080p");
        assert_eq!(streams[0].format, StreamFormat::Hls);
        // Headers padrão do manifesto chegam ao stream (e portanto ao /proxy).
        assert_eq!(
            streams[0].headers.get("x-token").map(String::as_str),
            Some("secret")
        );
        assert_eq!(
            streams[0].headers.get("user-agent").map(String::as_str),
            Some("MythraPluginTest/1.0")
        );
        assert_eq!(
            streams[0].headers.get("referer").map(String::as_str),
            Some("https://default.example/")
        );

        assert_eq!(streams[1].url, "https://cdn.example/e1.mp4");
        assert_eq!(streams[1].quality, "720p");
        assert_eq!(streams[1].format, StreamFormat::Mp4);
        assert_eq!(
            streams[1].headers.get("referer").map(String::as_str),
            Some("https://override.example/")
        );

        server.abort();
    }

    // ------------------------------ HTML CSS mock ----------------------------

    async fn html_requires_referer(headers: &HeaderMap) -> bool {
        headers.get("referer").and_then(|value| value.to_str().ok())
            == Some("https://reader.example/")
    }

    async fn html_search(
        headers: HeaderMap,
        Query(query): Query<BTreeMap<String, String>>,
    ) -> Response {
        if !html_requires_referer(&headers).await {
            return (StatusCode::UNAUTHORIZED, "missing referer").into_response();
        }
        if query.get("q").map(String::as_str) != Some("alice") {
            return (StatusCode::BAD_REQUEST, "bad query").into_response();
        }
        (
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            r#"<!doctype html><html><body>
                <article class="book" data-id="b1">
                  <a class="title" href="/books/b1">Alice no País das Maravilhas</a>
                  <img class="cover" src="/covers/b1.jpg" alt="capa">
                  <p class="summary">Uma menina curiosa cai na toca do coelho.</p>
                </article>
                <article class="book" data-id="b2">
                  <a class="title" href="/books/b2">Alice Através do Espelho</a>
                </article>
            </body></html>"#,
        )
            .into_response()
    }

    async fn html_details(headers: HeaderMap, Path(id): Path<String>) -> Response {
        if !html_requires_referer(&headers).await {
            return (StatusCode::UNAUTHORIZED, "missing referer").into_response();
        }
        if id != "b1" {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        (
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            r#"<!doctype html><html><body>
                <main class="book" data-id="b1">
                  <h1>Alice no País das Maravilhas</h1>
                  <img class="cover" src="/covers/b1.jpg" alt="capa">
                  <div class="desc">Resumo <b>completo</b> da obra.</div>
                </main>
            </body></html>"#,
        )
            .into_response()
    }

    async fn html_chapters(headers: HeaderMap, Path(id): Path<String>) -> Response {
        if !html_requires_referer(&headers).await {
            return (StatusCode::UNAUTHORIZED, "missing referer").into_response();
        }
        if id != "b1" {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        (
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            r#"<!doctype html><html><body>
                <ul>
                  <li class="chapter" data-id="c1"><a href="/read/c1">Capítulo 1 — A Toca do Coelho</a></li>
                  <li class="chapter" data-id="c2"><a href="/read/c2">Capítulo 2 — A Lagoa de Lágrimas</a></li>
                </ul>
            </body></html>"#,
        )
            .into_response()
    }

    async fn html_pages(headers: HeaderMap, Path(id): Path<String>) -> Response {
        if !html_requires_referer(&headers).await {
            return (StatusCode::UNAUTHORIZED, "missing referer").into_response();
        }
        if id != "c1" {
            return (StatusCode::NOT_FOUND, "not found").into_response();
        }
        (
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            r#"<!doctype html><html><body>
                <div class="pages">
                  <img class="page" src="/pages/c1-1.jpg" alt="página 1">
                  <img class="page" src="/pages/c1-2.jpg" alt="página 2">
                </div>
            </body></html>"#,
        )
            .into_response()
    }

    fn html_manifest(base: &str) -> PluginManifest {
        serde_json::from_value(json!({
            "id": "custom-opds",
            "name": "Custom OPDS",
            "version": "0.2.0",
            "author": "Mythra Tests",
            "description": "Plugin HTML de leitura",
            "capabilities": ["metadata", "reading"],
            "default_media_type": "book",
            "default_headers": { "Referer": "https://reader.example/" },
            "endpoints": {
                "search": {
                    "url_template": format!("{base}/catalog?q={{query}}"),
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "article.book",
                        "fields": {
                            "id": { "selector": "article.book", "attribute": "data-id" },
                            "title": { "selector": "a.title", "attribute": "text" },
                            "poster_url": { "selector": "img.cover", "attribute": "src" },
                            "synopsis": { "selector": ".summary" }
                        }
                    }
                },
                "details": {
                    "url_template": format!("{base}/books/{{id}}"),
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "main.book",
                        "fields": {
                            "id": { "selector": "main.book", "attribute": "data-id" },
                            "title": { "selector": "h1" },
                            "synopsis": { "selector": ".desc", "attribute": "text" },
                            "poster_url": { "selector": "img.cover", "attribute": "src" }
                        }
                    }
                },
                "chapters": {
                    "url_template": format!("{base}/books/{{id}}/chapters"),
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "li.chapter",
                        "fields": {
                            "id": { "selector": "li.chapter", "attribute": "data-id" },
                            "title": { "selector": "a" }
                        }
                    }
                },
                "pages": {
                    "url_template": format!("{base}/read/{{id}}/pages"),
                    "extractor": {
                        "type": "html_css",
                        "item_selector": "img.page",
                        "fields": {
                            "image_url": { "selector": "img.page", "attribute": "src" }
                        }
                    }
                }
            }
        }))
        .expect("html manifest")
    }

    #[tokio::test]
    async fn html_css_runtime_extracts_search_details_chapters_and_pages() {
        let router = Router::new()
            .route("/catalog", get(html_search))
            .route("/books/{id}", get(html_details))
            .route("/books/{id}/chapters", get(html_chapters))
            .route("/read/{id}/pages", get(html_pages));
        let (base, server) = spawn_router(router).await;

        let provider = DynamicPluginProvider::new(html_manifest(&base), test_client()).unwrap();

        let items = MetadataProvider::search(&provider, "alice", Some(MediaType::Book))
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "b1");
        assert_eq!(items[0].title, "Alice no País das Maravilhas");
        assert_eq!(items[0].media_type, MediaType::Book);
        assert_eq!(items[0].poster_url, Some(format!("{base}/covers/b1.jpg")));
        assert_eq!(
            items[0].synopsis.as_deref(),
            Some("Uma menina curiosa cai na toca do coelho.")
        );
        assert_eq!(items[1].id, "b2");
        assert_eq!(items[1].title, "Alice Através do Espelho");
        assert!(items[1].poster_url.is_none());

        // O fallback de tipo vem de default_media_type; filtro diferente => vazio.
        assert!(
            MetadataProvider::search(&provider, "alice", Some(MediaType::Movie))
                .await
                .unwrap()
                .is_empty()
        );

        let details = MetadataProvider::get_details(&provider, "b1")
            .await
            .unwrap();
        assert_eq!(details.title, "Alice no País das Maravilhas");
        assert_eq!(
            details.synopsis.as_deref(),
            Some("Resumo completo da obra.")
        );
        assert_eq!(details.poster_url, Some(format!("{base}/covers/b1.jpg")));

        let chapters = ReadingProvider::get_chapters(&provider, "b1")
            .await
            .unwrap();
        assert_eq!(chapters.len(), 2);
        match &chapters[0] {
            ContentUnit::Chapter {
                id,
                number,
                title,
                download_url,
                ..
            } => {
                assert_eq!(id, "c1");
                assert_eq!(*number, 1.0);
                assert_eq!(title, "Capítulo 1 — A Toca do Coelho");
                assert!(download_url.is_none());
            }
            other => panic!("esperava capítulo, recebeu {other:?}"),
        }
        match &chapters[1] {
            ContentUnit::Chapter { id, number, .. } => {
                assert_eq!(id, "c2");
                assert!((*number - 2.0).abs() < f32::EPSILON);
            }
            other => panic!("esperava capítulo, recebeu {other:?}"),
        }

        let pages = ReadingProvider::get_pages(&provider, "c1").await.unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].index, 1);
        assert_eq!(pages[0].image_url, format!("{base}/pages/c1-1.jpg"));
        assert_eq!(pages[1].index, 2);
        assert_eq!(pages[1].image_url, format!("{base}/pages/c1-2.jpg"));
        assert!(pages.iter().all(|page| page.content.is_none()));
        assert!(pages
            .iter()
            .all(|page| page.headers.get("referer").map(String::as_str)
                == Some("https://reader.example/")));

        server.abort();
    }

    // ----------------------- Fallbacks / multi-fontes ------------------------

    #[derive(Clone, Default)]
    struct FallbackMockState {
        hits: Arc<Mutex<Vec<String>>>,
    }

    async fn fallback_unavailable(State(state): State<FallbackMockState>) -> Response {
        state.hits.lock().unwrap().push("unavailable".into());
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            "<html><head><title>Just a moment...</title></head><body>cf-chl</body></html>",
        )
            .into_response()
    }

    async fn fallback_challenge(State(state): State<FallbackMockState>) -> Response {
        state.hits.lock().unwrap().push("challenge".into());
        (
            StatusCode::OK,
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            "<!doctype html><html><title>Just a moment...</title><body>challenge-platform</body></html>",
        )
            .into_response()
    }

    async fn fallback_empty(State(state): State<FallbackMockState>) -> Response {
        state.hits.lock().unwrap().push("empty".into());
        Json(json!({ "results": [] })).into_response()
    }

    async fn fallback_slow(State(state): State<FallbackMockState>) -> Response {
        state.hits.lock().unwrap().push("slow".into());
        let _ =
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(400))).await;
        Json(json!({ "results": [{ "id": "slow", "title": "Slow Mirror" }] })).into_response()
    }

    async fn fallback_good(State(state): State<FallbackMockState>) -> Response {
        state.hits.lock().unwrap().push("good".into());
        Json(json!({
            "results": [{ "id": "ok", "title": "Good Mirror" }]
        }))
        .into_response()
    }

    async fn fallback_details() -> Response {
        Json(json!({ "id": "ok", "title": "Good Mirror" })).into_response()
    }

    #[tokio::test]
    async fn fallback_tries_next_mirror_on_503_challenge_empty_and_timeout() {
        let state = FallbackMockState::default();
        let router = Router::new()
            .route("/unavailable", get(fallback_unavailable))
            .route("/challenge", get(fallback_challenge))
            .route("/empty", get(fallback_empty))
            .route("/slow", get(fallback_slow))
            .route("/good", get(fallback_good))
            .route("/details/{id}", get(fallback_details))
            .with_state(state.clone());
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "fallback-feed",
            "name": "Fallback Feed",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "endpoints": {
                "search": {
                    "min_timeout_ms": 5000,
                    "fallbacks": [
                        {
                            "url_template": format!("{base}/unavailable?q={{query}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        },
                        {
                            "url_template": format!("{base}/challenge?q={{query}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        },
                        {
                            "url_template": format!("{base}/empty?q={{query}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        },
                        {
                            "url_template": format!("{base}/slow?q={{query}}"),
                            "min_timeout_ms": 100,
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        },
                        {
                            "url_template": format!("{base}/good?q={{query}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        }
                    ]
                },
                "details": {
                    "url_template": format!("{base}/details/{{id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title" }
                    }
                }
            }
        }))
        .expect("manifesto de fallback");

        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();
        let items = MetadataProvider::search(&provider, "matrix", None)
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "ok");
        assert_eq!(items[0].title, "Good Mirror");
        assert_eq!(items[0].provider_id, "fallback-feed");

        let hits = state.hits.lock().unwrap().clone();
        assert_eq!(
            hits,
            vec!["unavailable", "challenge", "empty", "slow", "good"]
        );

        server.abort();
    }

    // ------------------ MangaDex / template de imagem -------------------------

    #[tokio::test]
    async fn mangadex_pages_image_url_template_interpolates_base_and_hash() {
        let router = Router::new().route(
            "/at-home/server/{chapter_id}",
            get(|Path(chapter_id): Path<String>| async move {
                if chapter_id != "ch-1" {
                    return (StatusCode::NOT_FOUND, "not found").into_response();
                }
                Json(json!({
                    "baseUrl": "https://uploads.mangadex.org",
                    "chapter": {
                        "hash": "hash-abc",
                        "data": ["page-1.jpg", "page-2.png"],
                        "dataSaver": ["small-1.jpg"]
                    }
                }))
                .into_response()
            }),
        );
        let (base, server) = spawn_router(router).await;

        let raw = include_str!("../../plugins-catalog/niche-manga-manhwa.json");
        let mut value: Value = serde_json::from_str(raw).expect("manifesto mangá");
        for mirror in value["mirrors"].as_array_mut().unwrap() {
            let is_mangadex = mirror["id"] == "mangadex";
            mirror["enabled"] = json!(is_mangadex);
        }
        let mangadex = value["mirrors"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|mirror| mirror["id"] == "mangadex")
            .unwrap();
        mangadex["endpoints"]["pages"]["fallbacks"][0]["url_template"] =
            json!(format!("{base}/at-home/server/{{unit_id}}"));
        mangadex["url_template"] = json!(format!("{base}/at-home/server/{{unit_id}}"));
        let manifest: PluginManifest = serde_json::from_value(value).unwrap();
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let pages = ReadingProvider::get_pages(&provider, "ch-1").await.unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[0].index, 1);
        assert_eq!(
            pages[0].image_url,
            "https://uploads.mangadex.org/data/hash-abc/page-1.jpg"
        );
        assert_eq!(pages[1].index, 2);
        assert_eq!(
            pages[1].image_url,
            "https://uploads.mangadex.org/data/hash-abc/page-2.png"
        );
        assert!(pages.iter().all(|page| page.content.is_none()));

        server.abort();
    }

    #[tokio::test]
    async fn mangadex_search_maps_original_language_and_cover_template() {
        let router = Router::new().route(
            "/manga",
            get(|| async {
                Json(json!({
                    "data": [
                        {
                            "id": "md-ko",
                            "attributes": {
                                "title": { "en": "Solo Leveling" },
                                "description": { "en": "Um caçador desperta." },
                                "originalLanguage": "ko"
                            },
                            "relationships": [
                                {
                                    "type": "cover_art",
                                    "attributes": { "fileName": "cover-ko.jpg" }
                                }
                            ]
                        },
                        {
                            "id": "md-ja",
                            "attributes": {
                                "title": { "en": "Frieren" },
                                "description": { "en": "Uma elfa maga." },
                                "originalLanguage": "ja"
                            },
                            "relationships": [
                                {
                                    "type": "cover_art",
                                    "attributes": { "fileName": "cover-ja.jpg" }
                                }
                            ]
                        }
                    ]
                }))
            }),
        );
        let (base, server) = spawn_router(router).await;

        let raw = include_str!("../../plugins-catalog/niche-manga-manhwa.json");
        let mut value: Value = serde_json::from_str(raw).expect("manifesto mangá");
        for mirror in value["mirrors"].as_array_mut().unwrap() {
            let is_mangadex = mirror["id"] == "mangadex";
            mirror["enabled"] = json!(is_mangadex);
        }
        let mangadex = value["mirrors"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|mirror| mirror["id"] == "mangadex")
            .unwrap();
        mangadex["endpoints"]["search"]["fallbacks"][0]["url_template"] =
            json!(format!("{base}/manga?title={{query}}"));
        mangadex["url_template"] = json!(format!("{base}/manga?title={{query}}"));
        let manifest: PluginManifest = serde_json::from_value(value).unwrap();
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let items = MetadataProvider::search(&provider, "frieren", None)
            .await
            .unwrap();
        assert_eq!(items.len(), 2);
        let manhwa = items.iter().find(|item| item.id == "md-ko").unwrap();
        assert_eq!(manhwa.media_type, MediaType::Manhwa);
        assert_eq!(
            manhwa.poster_url.as_deref(),
            Some("https://uploads.mangadex.org/covers/md-ko/cover-ko.jpg")
        );
        assert_eq!(
            manhwa.external_ids.get("mangadex").map(String::as_str),
            Some("md-ko")
        );
        let manga = items.iter().find(|item| item.id == "md-ja").unwrap();
        assert_eq!(manga.media_type, MediaType::Manga);
        assert_eq!(
            manga.poster_url.as_deref(),
            Some("https://uploads.mangadex.org/covers/md-ja/cover-ja.jpg")
        );

        server.abort();
    }

    // --------------------- Encadeamento de IDs / temporada -------------------

    #[tokio::test]
    async fn streams_placeholder_chain_uses_imdb_tmdb_season_and_episode() {
        async fn chain_search() -> Response {
            Json(json!({
                "results": [
                    {
                        "id": "m1",
                        "title": "The Matrix",
                        "media_type": "movie",
                        "imdb_id": "tt0133093",
                        "tmdb_id": "603"
                    }
                ]
            }))
            .into_response()
        }

        async fn chain_details() -> Response {
            Json(json!({
                "id": "m1",
                "title": "The Matrix",
                "imdb_id": "tt0133093",
                "tmdb_id": "603"
            }))
            .into_response()
        }

        async fn chain_episodes(Path(id): Path<String>) -> Response {
            if id != "m1" {
                return (StatusCode::NOT_FOUND, "not found").into_response();
            }
            Json(json!({
                "episodes": [
                    { "id": "S02E03", "title": "Episode 3", "season": 2, "number": 3 }
                ]
            }))
            .into_response()
        }

        async fn chain_streams(
            Path((imdb, tmdb, season, episode, media_type, unit)): Path<(
                String,
                String,
                String,
                String,
                String,
                String,
            )>,
        ) -> Response {
            if imdb != "tt0133093"
                || tmdb != "603"
                || season != "2"
                || episode != "3"
                || media_type != "movie"
                || unit != "S02E03"
            {
                return (StatusCode::BAD_REQUEST, "placeholders incorretos").into_response();
            }
            Json(json!({
                "streams": [
                    { "url": "https://cdn.example/matrix-s02e03.mp4", "quality": "1080p" }
                ]
            }))
            .into_response()
        }

        let router = Router::new()
            .route("/search", get(chain_search))
            .route("/details/{id}", get(chain_details))
            .route("/episodes/{id}", get(chain_episodes))
            .route(
                "/stream/{imdb_id}/{tmdb_id}/{season}/{episode}/{media_type}/{unit_id}",
                get(chain_streams),
            );
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "chain-feed",
            "name": "Chain Feed",
            "version": "1.0.0",
            "capabilities": ["metadata", "video"],
            "endpoints": {
                "search": {
                    "url_template": format!("{base}/search?q={{query}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/results",
                        "fields": {
                            "id": "id",
                            "title": "title",
                            "media_type": "media_type",
                            "external_ids.imdb": "imdb_id",
                            "external_ids.tmdb": "tmdb_id"
                        }
                    }
                },
                "details": {
                    "url_template": format!("{base}/details/{{id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": {
                            "id": "id",
                            "title": "title",
                            "external_ids.imdb": "imdb_id",
                            "external_ids.tmdb": "tmdb_id"
                        }
                    }
                },
                "episodes": {
                    "url_template": format!("{base}/episodes/{{id}}?imdb={{imdb_id}}&tmdb={{tmdb_id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/episodes",
                        "fields": {
                            "id": "id",
                            "title": "title",
                            "season": "season",
                            "number": "number"
                        }
                    }
                },
                "streams": {
                    "url_template": format!(
                        "{base}/stream/{{imdb_id}}/{{tmdb_id}}/{{season}}/{{episode}}/{{media_type}}/{{unit_id}}"
                    ),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/streams",
                        "fields": { "url": "url", "quality": "quality" }
                    }
                }
            }
        }))
        .expect("manifesto de cadeia");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let items = MetadataProvider::search(&provider, "matrix", None)
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].external_ids.get("imdb").map(String::as_str),
            Some("tt0133093")
        );

        let units = VideoProvider::get_episodes(&provider, "m1").await.unwrap();
        assert_eq!(units.len(), 1);
        match &units[0] {
            ContentUnit::Episode {
                id, season, number, ..
            } => {
                assert_eq!(id, "S02E03");
                assert_eq!(*season, 2);
                assert!((*number - 3.0).abs() < f32::EPSILON);
            }
            other => panic!("esperava episódio, recebeu {other:?}"),
        }

        let streams = VideoProvider::get_streams(&provider, "S02E03")
            .await
            .unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].url, "https://cdn.example/matrix-s02e03.mp4");
        assert_eq!(streams[0].format, StreamFormat::Mp4);
        assert_eq!(streams[0].quality, "1080p");

        // Extração automática de IDs a partir do próprio ID quando não há cache.
        let parsed = RuntimeContext::from_id("series:tt0944947:tmdb-1396:S01E02");
        assert_eq!(parsed.external_ids.imdb_id.as_deref(), Some("tt0944947"));
        assert_eq!(parsed.external_ids.tmdb_id.as_deref(), Some("1396"));
        assert_eq!(parsed.season, Some(1));
        assert_eq!(parsed.episode, Some(2.0));

        server.abort();
    }

    #[test]
    fn regex_extractor_and_media_url_scanner_decode_escaped_and_relative_urls() {
        let regex = Regex::new(r#"file"\s*:\s*"(?P<media>[^"]+\.m3u8[^"]*)"#).unwrap();
        let fields = HashMap::from([("url".to_owned(), "media".to_owned())]);
        let records = extract_regex_records(
            &regex,
            r#"<script>{"file":"/hls/master.m3u8?token=abc"}</script>"#,
            &fields,
            "regex-plugin",
        )
        .unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["url"], "/hls/master.m3u8?token=abc");

        let urls = find_media_urls_in_text(
            r#"window.__PLAYER__ = {"sources":[{"file":"\/hls\/master.m3u8?token=abc\u0026lang=pt"}],"fallback":"https:\/\/cdn.example\/movie.mp4"};"#,
        );
        assert!(
            urls.iter()
                .any(|url| url == "/hls/master.m3u8?token=abc&lang=pt"),
            "{urls:?}"
        );
        assert!(
            urls.iter()
                .any(|url| url == "https://cdn.example/movie.mp4"),
            "{urls:?}"
        );

        assert!(extract_regex_records(
            &Regex::new(r"nada_aqui").unwrap(),
            "<html></html>",
            &fields,
            "regex-plugin",
        )
        .is_err());
    }

    #[tokio::test]
    async fn merged_catalog_context_feeds_all_template_placeholders() {
        async fn capture(
            State(seen): State<Arc<Mutex<Vec<String>>>>,
            uri: axum::http::Uri,
        ) -> Response {
            seen.lock().unwrap().push(uri.to_string());
            Json(json!({
                "streams": [{ "url": "https://cdn.example/x.mp4", "quality": "720p" }]
            }))
            .into_response()
        }

        let seen = Arc::new(Mutex::new(Vec::new()));
        let router = Router::new()
            .route(
                "/search",
                get(|| async {
                    Json(json!({
                        "results": [{
                            "id": "m1",
                            "title": "Plugin Title",
                            "type": "movie"
                        }]
                    }))
                }),
            )
            .route(
                "/details/{id}",
                get(|| async {
                    Json(json!({"id": "m1", "title": "Plugin Title", "type": "movie"}))
                }),
            )
            .route(
                "/episodes/{id}",
                get(|| async {
                    Json(json!({
                        "episodes": [{"id": "e1", "title": "Ep", "season": 2, "number": 3}]
                    }))
                }),
            )
            .route("/out/{*rest}", get(capture))
            .with_state(Arc::clone(&seen));
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "context-plugin",
            "name": "Context Plugin",
            "version": "1.0.0",
            "capabilities": ["metadata", "video"],
            "default_media_type": "movie",
            "endpoints": {
                "search": {
                    "url_template": format!("{base}/search?q={{query}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/results",
                        "fields": { "id": "id", "title": "title", "media_type": "type" }
                    }
                },
                "details": {
                    "url_template": format!("{base}/details/{{id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title", "media_type": "type" }
                    }
                },
                "episodes": {
                    "url_template": format!("{base}/episodes/{{id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/episodes",
                        "fields": { "id": "id", "title": "title", "season": "season", "number": "number" }
                    }
                },
                "streams": {
                    "url_template": format!(
                        "{base}/out/{{anilist_id}}/{{tmdb_id}}/{{imdb_id}}/{{season}}/{{episode}}/{{year}}?title={{title}}&alt={{alternative_titles}}&type={{media_type}}"
                    ),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/streams",
                        "fields": { "url": "url", "quality": "quality" }
                    }
                }
            }
        }))
        .expect("manifesto de contexto");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let items = MetadataProvider::search(&provider, "qualquer", Some(MediaType::Movie))
            .await
            .unwrap();
        assert_eq!(items.len(), 1);

        let catalog_item = MediaItem {
            id: "tmdb:550".into(),
            external_ids: HashMap::new(),
            tmdb_id: Some("550".into()),
            imdb_id: Some("tt0137523".into()),
            anilist_id: Some("123".into()),
            title: "Catalog Title".into(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: vec!["Alt One".into(), "Alt Two".into()],
            year: Some(2024),
            rating: None,
            language: None,
            cache_warning: None,
            media_type: MediaType::Movie,
            provider_id: "tmdb".into(),
        };
        VideoProvider::merge_catalog_context(&provider, "m1", &catalog_item);

        let units = VideoProvider::get_episodes(&provider, "m1").await.unwrap();
        assert_eq!(units.len(), 1);
        let streams = VideoProvider::get_streams(&provider, units[0].id())
            .await
            .unwrap();
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].url, "https://cdn.example/x.mp4");

        let recorded = seen.lock().unwrap().clone();
        assert_eq!(recorded.len(), 1, "{recorded:?}");
        let uri = &recorded[0];
        assert!(uri.starts_with("/out/123/550/tt0137523/2/3/2024?"), "{uri}");
        assert!(uri.contains("title=Catalog%20Title"), "{uri}");
        assert!(uri.contains("alt=Alt%20One%7CAlt%20Two"), "{uri}");
        assert!(uri.contains("type=movie"), "{uri}");

        server.abort();
    }

    #[tokio::test]
    async fn disabled_mirror_is_never_queried_and_all_off_fails_clearly() {
        let hits = Arc::new(Mutex::new(Vec::<String>::new()));
        let shared = Arc::clone(&hits);
        let app = Router::new()
            .route(
                "/off",
                get({
                    let hits = Arc::clone(&shared);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.lock().unwrap().push("off".to_owned());
                            Json(json!({
                                "results": [{ "id": "off-item", "title": "Off", "type": "movie" }]
                            }))
                        }
                    }
                }),
            )
            .route(
                "/on",
                get({
                    let hits = Arc::clone(&shared);
                    move || {
                        let hits = Arc::clone(&hits);
                        async move {
                            hits.lock().unwrap().push("on".to_owned());
                            Json(json!({
                                "results": [{ "id": "on-item", "title": "On", "type": "movie" }]
                            }))
                        }
                    }
                }),
            );
        let (base, server) = spawn_router(app).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "mirror-runtime",
            "name": "Mirror Runtime",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "default_media_type": "movie",
            "endpoints": {
                "search": {
                    "url_template": format!("{base}/legacy?q={{query}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/results",
                        "fields": { "id": "id", "title": "title" }
                    }
                },
                "details": {
                    "url_template": format!("{base}/details/{{id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title" }
                    }
                }
            },
            "mirrors": [
                {
                    "id": "off",
                    "name": "off",
                    "enabled": false,
                    "endpoints": {
                        "search": {
                            "url_template": format!("{base}/off?q={{query}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        }
                    }
                },
                {
                    "id": "on",
                    "name": "on",
                    "enabled": true,
                    "endpoints": {
                        "search": {
                            "url_template": format!("{base}/on?q={{query}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        }
                    }
                }
            ]
        }))
        .expect("manifesto de espelhos");
        let provider = DynamicPluginProvider::new(manifest.clone(), test_client()).unwrap();
        let items = MetadataProvider::search(&provider, "x", Some(MediaType::Movie))
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "on-item");
        assert_eq!(hits.lock().unwrap().clone(), vec!["on".to_owned()]);

        // Desliga o único espelho habilitado: nenhum request e erro claro.
        let mut all_off = manifest;
        for mirror in &mut all_off.mirrors {
            mirror.enabled = false;
        }
        let provider = DynamicPluginProvider::new(all_off, test_client()).unwrap();
        let error = MetadataProvider::search(&provider, "x", Some(MediaType::Movie))
            .await
            .expect_err("todos OFF deve falhar");
        assert!(error.to_string().contains("desativados"), "{error}");
        assert_eq!(hits.lock().unwrap().clone(), vec!["on".to_owned()]);

        server.abort();
    }

    // ------------------------ Embed / Stremio (magnet) ----------------------

    #[tokio::test]
    async fn embed_mirror_resolves_tmdb_season_episode_as_embed_kind() {
        async fn embed_player() -> Response {
            (
                [("content-type", "text/html; charset=utf-8")],
                r#"<!doctype html><html><body><div id="player"></div><script>window.__PLAYER__ = { sources: [] };</script></body></html>"#,
            )
                .into_response()
        }

        let router = Router::new()
            .route("/filme/{tmdb_id}", get(embed_player))
            .route("/serie/{tmdb_id}/{season}/{episode}", get(embed_player));
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "embed-mirror-test",
            "name": "Embed Mirror Test",
            "version": "1.0.0",
            "capabilities": ["video"],
            "default_media_type": "movie",
            "media_types": ["movie", "series"],
            "requires_ids": ["tmdb_id", "imdb_id"],
            "mirrors": [
                {
                    "id": "embed-test",
                    "name": "embed-test",
                    "enabled": true,
                    "mode": "embed",
                    "media_types": ["movie", "series"],
                    "endpoints": {
                        "streams": {
                            "fallbacks": [
                                {
                                    "url_template": format!("{base}/filme/{{tmdb_id}}"),
                                    "method": "GET",
                                    "min_timeout_ms": 8000,
                                    "extractor": {
                                        "type": "html_css",
                                        "item_selector": "iframe, video, source",
                                        "fields": {
                                            "url": {
                                                "selector": "iframe, video, source",
                                                "attribute": "src"
                                            }
                                        }
                                    }
                                },
                                {
                                    "url_template": format!(
                                        "{base}/serie/{{tmdb_id}}/{{season}}/{{episode}}"
                                    ),
                                    "method": "GET",
                                    "min_timeout_ms": 8000,
                                    "extractor": {
                                        "type": "html_css",
                                        "item_selector": "iframe, video, source",
                                        "fields": {
                                            "url": {
                                                "selector": "iframe, video, source",
                                                "attribute": "src"
                                            }
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }
            ]
        }))
        .expect("manifesto embed");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let item = MediaItem {
            id: "tmdb:tv:1399".into(),
            external_ids: HashMap::new(),
            tmdb_id: Some("1399".into()),
            imdb_id: Some("tt0944947".into()),
            anilist_id: None,
            title: "A Guerra dos Tronos".into(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: vec!["Game of Thrones".into()],
            year: Some(2011),
            rating: None,
            language: None,
            cache_warning: None,
            media_type: MediaType::Series,
            provider_id: "tmdb".into(),
        };
        let unit = DirectUnitContext {
            unit_id: Some("tmdb:tv:1399:S01E02".into()),
            season: Some(1),
            episode: Some(2.0),
            title: Some("A Estrada Real".into()),
        };

        let streams = provider
            .validate_catalog_streams(&item, &unit)
            .await
            .expect("embed deveria resolver");
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].kind, StreamKind::Embed);
        assert_eq!(streams[0].url, format!("{base}/serie/1399/1/2"));
        assert_eq!(
            streams[0].headers.get("user-agent").map(String::as_str),
            Some(BROWSER_USER_AGENT)
        );
        let expected_referer = format!("{base}/");
        assert_eq!(
            streams[0].headers.get("referer").map(String::as_str),
            Some(expected_referer.as_str())
        );

        server.abort();
    }

    #[tokio::test]
    async fn stremio_mirror_parser_returns_magnet_kind_with_valid_magnet_link() {
        async fn torrentio_streams() -> Response {
            Json(json!({
                "streams": [
                    {
                        "name": "Torrentio 1080p",
                        "title": "Fight Club 1080p BluRay",
                        "infoHash": "ABCDEF0123456789ABCDEF0123456789ABCDEF01"
                    },
                    {
                        "name": "Entrada inválida sem hash",
                        "title": "Sem magnet"
                    }
                ]
            }))
            .into_response()
        }

        let router = Router::new().route("/stream/{*rest}", get(torrentio_streams));
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "torrentio-test",
            "name": "Torrentio Test",
            "version": "1.0.0",
            "capabilities": ["video"],
            "default_media_type": "movie",
            "media_types": ["movie", "series"],
            "requires_ids": ["tmdb_id", "imdb_id"],
            "mirrors": [
                {
                    "id": "torrentio",
                    "name": "torrentio",
                    "enabled": true,
                    "mode": "stremio",
                    "endpoints": {
                        "streams": {
                            "url_template": format!("{base}/stream/movie/{{imdb_id}}.json"),
                            "method": "GET",
                            "min_timeout_ms": 8000,
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/streams",
                                "fields": {
                                    "url": "url",
                                    "quality": "title"
                                }
                            }
                        }
                    }
                }
            ]
        }))
        .expect("manifesto stremio");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let item = MediaItem {
            id: "tmdb:550".into(),
            external_ids: HashMap::new(),
            tmdb_id: Some("550".into()),
            imdb_id: Some("tt0137523".into()),
            anilist_id: None,
            title: "Clube da Luta".into(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: vec!["Fight Club".into()],
            year: Some(1999),
            rating: None,
            language: None,
            cache_warning: None,
            media_type: MediaType::Movie,
            provider_id: "tmdb".into(),
        };
        let unit = DirectUnitContext {
            unit_id: Some("tmdb:550".into()),
            season: Some(1),
            episode: Some(1.0),
            title: Some("Clube da Luta".into()),
        };

        let streams = provider
            .validate_catalog_streams(&item, &unit)
            .await
            .expect("stremio deveria resolver");
        assert_eq!(streams.len(), 1);
        assert_eq!(streams[0].kind, StreamKind::Magnet);
        assert_eq!(
            streams[0].url,
            "magnet:?xt=urn:btih:ABCDEF0123456789ABCDEF0123456789ABCDEF01"
        );
        assert!(streams[0].url.starts_with("magnet:?xt=urn:btih:"));

        server.abort();
    }

    #[derive(Clone, Default)]
    struct ParallelMirrorState {
        hits: Arc<Mutex<Vec<String>>>,
    }

    async fn parallel_mirror(
        Path((name, _tmdb_id)): Path<(String, String)>,
        State(state): State<ParallelMirrorState>,
    ) -> Response {
        state.hits.lock().unwrap().push(name.clone());
        tokio::time::sleep(Duration::from_millis(100)).await;
        let streams = match name.as_str() {
            "pending" => json!([
                {"url": "https://cdn.example/validated.m3u8", "quality": "validated"},
                {"url": "https://cdn.example/pending.m3u8", "quality": "pending"}
            ]),
            _ => json!([{
                "url": format!("https://cdn.example/{name}.m3u8"),
                "quality": name
            }]),
        };
        Json(json!({ "streams": streams })).into_response()
    }

    #[tokio::test]
    async fn all_active_mirrors_are_queried_in_parallel_and_streams_are_aggregated() {
        let state = ParallelMirrorState::default();
        let router = Router::new()
            .route("/{name}/{tmdb_id}", get(parallel_mirror))
            .with_state(state.clone());
        let (base, server) = spawn_router(router).await;

        let mut mirrors = Vec::new();
        for (id, status, enabled) in [
            ("failed", "failed", true),
            ("pending", "pending", true),
            ("validated", "validated", true),
            ("off", "validated", false),
        ] {
            mirrors.push(json!({
                "id": id,
                "name": id,
                "enabled": enabled,
                "validation_status": status,
                "media_types": ["movie"],
                "endpoints": {
                    "streams": {
                        "fallbacks": [{
                            "url_template": format!("{base}/{id}/{{tmdb_id}}"),
                            "min_timeout_ms": 8000,
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/streams",
                                "fields": { "url": "url", "quality": "quality" }
                            }
                        }]
                    }
                }
            }));
        }
        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "parallel-mirrors",
            "name": "Parallel Mirrors",
            "version": "1.0.0",
            "capabilities": ["video"],
            "default_media_type": "movie",
            "media_types": ["movie"],
            "requires_ids": ["tmdb_id"],
            "mirrors": mirrors
        }))
        .expect("manifesto de espelhos paralelos");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();
        let item = MediaItem {
            id: "tmdb:550".into(),
            external_ids: HashMap::new(),
            tmdb_id: Some("550".into()),
            imdb_id: None,
            anilist_id: None,
            title: "Clube da Luta".into(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: Vec::new(),
            year: None,
            rating: None,
            language: None,
            cache_warning: None,
            media_type: MediaType::Movie,
            provider_id: "tmdb".into(),
        };
        let unit = DirectUnitContext {
            unit_id: Some("tmdb:550".into()),
            season: Some(1),
            episode: Some(1.0),
            title: None,
        };

        let started = Instant::now();
        let streams = provider
            .validate_catalog_streams(&item, &unit)
            .await
            .unwrap();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(280),
            "espelhos deveriam rodar em paralelo (3x100ms); levou {elapsed:?}"
        );
        assert_eq!(
            streams
                .iter()
                .map(|stream| stream.url.as_str())
                .collect::<Vec<_>>(),
            vec![
                "https://cdn.example/validated.m3u8",
                "https://cdn.example/pending.m3u8",
                "https://cdn.example/failed.m3u8",
            ]
        );

        let mut hits = state.hits.lock().unwrap().clone();
        hits.sort();
        assert_eq!(hits, vec!["failed", "pending", "validated"]);
        assert!(!hits.iter().any(|name| name == "off"));

        let diagnostics = last_diagnostics("parallel-mirrors", "streams");
        assert_eq!(diagnostics.len(), 4);
        assert!(diagnostics.iter().all(|diag| diag.status != "skipped"));
        let off = diagnostics
            .iter()
            .find(|diag| diag.mirror_id == "off")
            .unwrap();
        assert!(!off.enabled);
        assert_eq!(off.status, "ignored_off");
        for (id, reason_part) in [
            ("validated", "1 fonte"),
            ("pending", "2 fonte"),
            ("failed", "1 fonte"),
        ] {
            let diag = diagnostics
                .iter()
                .find(|diag| diag.mirror_id == id)
                .unwrap();
            assert!(diag.enabled);
            assert_eq!(diag.status, "ok", "{diag:?}");
            assert!(diag.elapsed_ms >= 80, "{diag:?}");
            assert!(diag
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains(reason_part)));
        }

        // Seleção manual de um espelho específico: aborta/ignora os demais e
        // registra skipped no diagnóstico sem consultar os outros espelhos.
        state.hits.lock().unwrap().clear();
        let selected = provider
            .validate_catalog_streams_with_options(
                &item,
                &unit,
                &RequestOptions::new(Some("pending"), None),
            )
            .await
            .unwrap();
        assert_eq!(
            selected
                .iter()
                .map(|stream| stream.url.as_str())
                .collect::<Vec<_>>(),
            vec![
                "https://cdn.example/validated.m3u8",
                "https://cdn.example/pending.m3u8",
            ]
        );
        assert_eq!(*state.hits.lock().unwrap(), vec!["pending".to_owned()]);
        let selected_diagnostics = last_diagnostics("parallel-mirrors", "streams");
        let pending = selected_diagnostics
            .iter()
            .find(|diag| diag.mirror_id == "pending")
            .unwrap();
        assert_eq!(pending.status, "ok");
        assert!(selected_diagnostics
            .iter()
            .find(|diag| diag.mirror_id == "validated")
            .is_some_and(|diag| {
                diag.status == "skipped"
                    && diag
                        .reason
                        .as_deref()
                        .is_some_and(|reason| reason.contains("pending"))
            }));
        assert_eq!(
            selected_diagnostics
                .iter()
                .find(|diag| diag.mirror_id == "off")
                .unwrap()
                .status,
            "ignored_off"
        );

        server.abort();
    }

    #[tokio::test]
    async fn language_filter_propagates_to_template_and_prioritizes_results_and_chapters() {
        async fn search_lang() -> Response {
            Json(json!({
                "items": [
                    {"id": "en", "title": "English Book", "lang": "en"},
                    {"id": "pt", "title": "Livro Português", "lang": "pt"}
                ]
            }))
            .into_response()
        }
        async fn chapters_lang() -> Response {
            Json(json!({
                "chapters": [
                    {"hid": "en-chapter", "chap": "1", "title": "Chapter 1", "lang": "en"},
                    {"hid": "pt-chapter", "chap": "2", "title": "Capítulo 2", "lang": "pt"}
                ]
            }))
            .into_response()
        }
        let router = Router::new()
            .route("/search", get(search_lang))
            .route("/chapters", get(chapters_lang));
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "language-plugin",
            "name": "Language Plugin",
            "version": "1.0.0",
            "capabilities": ["metadata", "reading"],
            "default_media_type": "manga",
            "media_types": ["manga"],
            "mirrors": [{
                "id": "lang-mirror",
                "name": "lang-mirror",
                "enabled": true,
                "validation_status": "validated",
                "endpoints": {
                    "search": {
                        "fallbacks": [{
                            "url_template": format!("{base}/search?q={{query}}&languages={{lang}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/items",
                                "fields": {"id": "id", "title": "title", "language": "lang"}
                            }
                        }]
                    },
                    "details": {
                        "fallbacks": [{
                            "url_template": format!("{base}/search?id={{id}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "",
                                "fields": {"id": "id", "title": "title"}
                            }
                        }]
                    },
                    "chapters": {
                        "fallbacks": [{
                            "url_template": format!("{base}/chapters?id={{id}}&lang={{lang}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/chapters",
                                "fields": {
                                    "id": "hid",
                                    "number": "chap",
                                    "title": "title",
                                    "language": "lang"
                                }
                            }
                        }]
                    },
                    "pages": {
                        "fallbacks": [{
                            "url_template": format!("{base}/pages?id={{id}}"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/pages",
                                "fields": {"image_url": "url"}
                            }
                        }]
                    }
                }
            }]
        }))
        .expect("manifesto de idioma");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let items = MetadataProvider::search_with_options(
            &provider,
            "livro",
            Some(MediaType::Manga),
            &RequestOptions::new(None, Some("pt-BR")),
        )
        .await
        .unwrap();
        assert_eq!(items[0].id, "pt");
        assert_eq!(items[0].language.as_deref(), Some("pt-BR"));
        assert_eq!(items[1].id, "en");

        let chapters = ReadingProvider::get_chapters_with_options(
            &provider,
            "m1",
            &RequestOptions::new(None, Some("pt-BR")),
        )
        .await
        .unwrap();
        assert_eq!(chapters[0].id(), "pt-chapter");
        match &chapters[0] {
            ContentUnit::Chapter { language, .. } => {
                assert_eq!(language.as_deref(), Some("pt-BR"));
            }
            other => panic!("esperava capítulo, recebeu {other:?}"),
        }

        // Sem idioma selecionado, o parâmetro opcional é removido do template.
        let url = render_url_template(
            &format!("{base}/search?q={{query}}&languages={{lang}}"),
            &TemplateContext::new(
                "livro",
                "",
                "",
                "",
                "1",
                &RuntimeContext::default(),
                MediaType::Manga,
                &base,
            ),
            "language-plugin",
        )
        .unwrap();
        assert!(!url.as_str().contains("languages="), "{url}");

        // Cláusula percent-encoded do Internet Archive também é removida
        // quando nenhum idioma foi escolhido e aplicada quando há idioma.
        let archive_template = "https://archive.org/advancedsearch.php?q={query}%20AND%20language%3A%28{language_name}%29&output=json";
        let no_lang_url = render_url_template(
            archive_template,
            &TemplateContext::new(
                "dom casmurro",
                "",
                "",
                "",
                "1",
                &RuntimeContext::default(),
                MediaType::Book,
                "https://archive.org",
            ),
            "language-plugin",
        )
        .unwrap();
        assert_eq!(
            no_lang_url.as_str(),
            "https://archive.org/advancedsearch.php?q=dom%20casmurro&output=json"
        );
        let mut all_languages_context = TemplateContext::new(
            "dom casmurro",
            "",
            "",
            "",
            "1",
            &RuntimeContext::default(),
            MediaType::Book,
            "https://archive.org",
        );
        all_languages_context.apply_language(Some("Todos"));
        let all_languages_url =
            render_url_template(archive_template, &all_languages_context, "language-plugin")
                .unwrap();
        assert_eq!(
            all_languages_url.as_str(),
            "https://archive.org/advancedsearch.php?q=dom%20casmurro&output=json"
        );
        let mut pt_context = TemplateContext::new(
            "dom casmurro",
            "",
            "",
            "",
            "1",
            &RuntimeContext::default(),
            MediaType::Book,
            "https://archive.org",
        );
        pt_context.apply_language(Some("pt-BR"));
        let pt_url = render_url_template(archive_template, &pt_context, "language-plugin").unwrap();
        assert!(
            pt_url.as_str().contains("language%3A%28Portuguese%29"),
            "{pt_url}"
        );

        server.abort();
    }

    #[tokio::test]
    async fn ia_id_placeholder_falls_back_to_id_and_missing_ia_only_fails_that_mirror() {
        let context = TemplateContext::new(
            "",
            "archive-item-1",
            "",
            "",
            "1",
            &RuntimeContext::default(),
            MediaType::Book,
            "https://archive.org",
        );
        let url =
            render_url_template("https://archive.org/metadata/{ia_id}", &context, "books").unwrap();
        assert_eq!(url.as_str(), "https://archive.org/metadata/archive-item-1");

        let work_context = TemplateContext::new(
            "",
            "/works/OL1W",
            "",
            "",
            "1",
            &RuntimeContext::default(),
            MediaType::Book,
            "https://openlibrary.org",
        );
        let error = render_url_template(
            "https://archive.org/metadata/{ia_id}",
            &work_context,
            "books",
        )
        .unwrap_err();
        assert!(error.to_string().contains("ia_id"), "{error}");

        async fn metadata(Path(id): Path<String>) -> Response {
            match id.as_str() {
                "ia-good" => Json(json!({
                    "files": [{"name": "ia-good.pdf", "title": "Livro Archive"}]
                }))
                .into_response(),
                _ => (StatusCode::NOT_FOUND, "missing").into_response(),
            }
        }
        let router = Router::new().route("/metadata/{id}", get(metadata));
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "ia-test",
            "name": "IA Test",
            "version": "1.0.0",
            "capabilities": ["reading"],
            "default_media_type": "book",
            "media_types": ["book"],
            "mirrors": [
                {
                    "id": "openlibrary",
                    "name": "openlibrary",
                    "enabled": true,
                    "validation_status": "validated",
                    "endpoints": {
                        "chapters": {
                            "fallbacks": [{
                                "url_template": format!("{base}/metadata/{{ia_id}}"),
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/files",
                                    "fields": {"id": "name", "title": "title"}
                                }
                            }]
                        },
                        "pages": {
                            "fallbacks": [{
                                "url_template": format!("{base}/metadata/{{ia_id}}"),
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/files",
                                    "fields": {"content": "name"}
                                }
                            }]
                        }
                    }
                },
                {
                    "id": "archive",
                    "name": "archive",
                    "enabled": true,
                    "validation_status": "pending",
                    "endpoints": {
                        "chapters": {
                            "fallbacks": [{
                                "url_template": format!("{base}/metadata/ia-good"),
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/files",
                                    "fields": {"id": "name", "title": "title"}
                                }
                            }]
                        },
                        "pages": {
                            "fallbacks": [{
                                "url_template": format!("{base}/metadata/ia-good"),
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/files",
                                    "fields": {"content": "name"}
                                }
                            }]
                        }
                    }
                }
            ]
        }))
        .expect("manifesto archive");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let mut mirror_item = MediaItem {
            id: "ia-good".into(),
            external_ids: HashMap::new(),
            tmdb_id: None,
            imdb_id: None,
            anilist_id: None,
            title: "Livro".into(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: Vec::new(),
            year: None,
            rating: None,
            language: None,
            cache_warning: None,
            media_type: MediaType::Book,
            provider_id: "ia-test".into(),
        };
        mirror_item
            .external_ids
            .insert("ia".to_owned(), "ia-good".to_owned());
        provider.remember_media_item(&mirror_item);
        // O contexto do item `openlibrary` não tem `ia_id`: ele falha, mas o
        // espelho `archive` responde e os demais provedores não são abortados.
        let mut openlibrary_item = mirror_item.clone();
        openlibrary_item.id = "/works/OL1W".into();
        openlibrary_item.external_ids.clear();
        provider.remember_media_item(&openlibrary_item);
        let chapters = provider.get_chapters("/works/OL1W").await.unwrap();
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].id(), "ia-good.pdf");
        let diagnostics = last_diagnostics("ia-test", "chapters");
        assert!(diagnostics
            .iter()
            .find(|diag| diag.mirror_id == "archive")
            .is_some_and(|diag| diag.status == "ok"));
        assert!(diagnostics
            .iter()
            .find(|diag| diag.mirror_id == "openlibrary")
            .is_some_and(|diag| diag.status == "failed"
                && diag
                    .reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("ia_id"))));

        server.abort();
    }

    #[tokio::test]
    async fn embed_mirror_propagates_allow_unsandboxed_to_stream_source() {
        async fn player_html() -> Response {
            (
                [("content-type", "text/html; charset=utf-8")],
                r#"<!doctype html><html><body><div id="player"></div><script>window.__PLAYER__ = { sources: [] };</script></body></html>"#,
            )
                .into_response()
        }
        let router = Router::new()
            .route("/autoembed/{tmdb_id}", get(player_html))
            .route("/vidlink/{tmdb_id}", get(player_html));
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "unsandboxed-embed",
            "name": "Unsandboxed Embed",
            "version": "1.0.0",
            "capabilities": ["video"],
            "default_media_type": "movie",
            "media_types": ["movie"],
            "requires_ids": ["tmdb_id"],
            "mirrors": [
                {
                    "id": "vidlink",
                    "name": "vidlink",
                    "enabled": true,
                    "mode": "embed",
                    "validation_status": "pending",
                    "endpoints": {
                        "streams": {
                            "fallbacks": [{
                                "url_template": format!("{base}/vidlink/{{tmdb_id}}"),
                                "min_timeout_ms": 8000,
                                "extractor": {
                                    "type": "html_css",
                                    "item_selector": "iframe",
                                    "fields": {"url": {"selector": "iframe", "attribute": "src"}}
                                }
                            }]
                        }
                    }
                },
                {
                    "id": "autoembed",
                    "name": "autoembed",
                    "enabled": true,
                    "mode": "embed",
                    "allow_unsandboxed": true,
                    "validation_status": "pending",
                    "endpoints": {
                        "streams": {
                            "fallbacks": [{
                                "url_template": format!("{base}/autoembed/{{tmdb_id}}"),
                                "min_timeout_ms": 8000,
                                "extractor": {
                                    "type": "html_css",
                                    "item_selector": "iframe",
                                    "fields": {"url": {"selector": "iframe", "attribute": "src"}}
                                }
                            }]
                        }
                    }
                }
            ]
        }))
        .expect("manifesto unsandboxed");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();
        let item = MediaItem {
            id: "tmdb:550".into(),
            external_ids: HashMap::new(),
            tmdb_id: Some("550".into()),
            imdb_id: None,
            anilist_id: None,
            title: "Clube da Luta".into(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: Vec::new(),
            year: None,
            rating: None,
            language: None,
            cache_warning: None,
            media_type: MediaType::Movie,
            provider_id: "tmdb".into(),
        };
        let unit = DirectUnitContext {
            unit_id: Some("tmdb:550".into()),
            season: Some(1),
            episode: Some(1.0),
            title: None,
        };
        let streams = provider
            .validate_catalog_streams(&item, &unit)
            .await
            .unwrap();
        assert_eq!(streams.len(), 2);
        let vidlink = streams
            .iter()
            .find(|stream| stream.url.ends_with("/vidlink/550"))
            .unwrap();
        let autoembed = streams
            .iter()
            .find(|stream| stream.url.ends_with("/autoembed/550"))
            .unwrap();
        assert!(!vidlink.allow_unsandboxed);
        assert!(autoembed.allow_unsandboxed);
        assert_eq!(autoembed.kind, StreamKind::Embed);

        server.abort();
    }

    #[derive(Clone, Default)]
    struct BookMirrorState {
        hits: Arc<Mutex<Vec<String>>>,
    }

    async fn book_mirror(
        Path(provider): Path<String>,
        State(state): State<BookMirrorState>,
    ) -> Response {
        state.hits.lock().unwrap().push(provider.clone());
        match provider.as_str() {
            "openlibrary" => Json(json!({
                "docs": [{
                    "key": "/works/OL1W",
                    "title": "Open Library Book",
                    "cover_i": 1
                }]
            }))
            .into_response(),
            "archive" => Json(json!({
                "response": {
                    "docs": [{
                        "identifier": "archive-book",
                        "title": "Archive Book",
                        "has_fulltext": true,
                        "public_scan_b": true
                    }, {
                        "identifier": "archive-lending",
                        "title": "Archive Lending Book",
                        "has_fulltext": false,
                        "public_scan_b": false
                    }]
                }
            }))
            .into_response(),
            "gutendex" => Json(json!({
                "results": [{
                    "id": 1342,
                    "title": "Gutendex Book",
                    "authors": [{ "name": "Jane Austen" }],
                    "languages": ["en"],
                    "formats": {
                        "image/jpeg": "https://example.test/gutendex.jpg",
                        "text/html": "https://example.test/gutendex.html"
                    }
                }]
            }))
            .into_response(),
            "google-books" => Json(json!({
                "items": [{
                    "id": "gb1",
                    "volumeInfo": { "title": "Google Book" }
                }]
            }))
            .into_response(),
            _ => (StatusCode::NOT_FOUND, "not found").into_response(),
        }
    }

    #[tokio::test]
    async fn book_plugin_search_aggregates_gutendex_openlibrary_archive_and_google_books() {
        let state = BookMirrorState::default();
        let router = Router::new()
            .route("/{provider}", get(book_mirror))
            .with_state(state.clone());
        let (base, server) = spawn_router(router).await;

        let raw = include_str!("../../plugins-catalog/niche-books-comics.json");
        let mut value: Value = serde_json::from_str(raw).unwrap();
        for mirror in value["mirrors"].as_array_mut().unwrap() {
            let id = mirror["id"].as_str().unwrap().to_owned();
            if let Some(endpoints) = mirror["endpoints"].as_object_mut() {
                if let Some(search) = endpoints.get_mut("search") {
                    if let Some(fallbacks) = search["fallbacks"].as_array_mut() {
                        for spec in fallbacks {
                            spec["url_template"] = json!(format!("{base}/{id}?q={{query}}"));
                        }
                    }
                }
            }
        }
        let manifest: PluginManifest =
            serde_json::from_value(value).expect("manifesto de livros deve permanecer válido");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let items = MetadataProvider::search(&provider, "solo leveling", Some(MediaType::Book))
            .await
            .expect("busca de livros");
        let mut titles: Vec<&str> = items.iter().map(|item| item.title.as_str()).collect();
        titles.sort();
        assert_eq!(
            titles,
            vec![
                "Archive Book",
                "Google Book",
                "Gutendex Book",
                "Open Library Book"
            ]
        );
        assert!(!titles.contains(&"Archive Lending Book"));
        assert!(items
            .iter()
            .all(|item| item.provider_id == "niche-books-comics"));
        assert!(items.iter().all(|item| item.media_type == MediaType::Book));
        let archive_item = items
            .iter()
            .find(|item| item.title == "Archive Book")
            .unwrap();
        assert_eq!(
            archive_item.external_ids.get("ia").map(String::as_str),
            Some("archive-book")
        );

        let diagnostics = last_diagnostics("niche-books-comics", "search");
        let status_for = |id: &str| {
            diagnostics
                .iter()
                .find(|diag| diag.mirror_id == id)
                .unwrap_or_else(|| panic!("diagnóstico ausente para {id}: {diagnostics:?}"))
        };
        for id in ["gutendex", "openlibrary", "archive", "google-books"] {
            let diag = status_for(id);
            assert_eq!(diag.status, "ok", "{diag:?}");
            assert!(diag.elapsed_ms >= 1, "{diag:?}");
            assert!(
                diag.request_url
                    .as_deref()
                    .is_some_and(|url| url.starts_with(&base)),
                "log deve registrar a URL final requisitada: {diag:?}"
            );
            assert!(
                diag.response_snippet
                    .as_deref()
                    .is_some_and(|snippet| !snippet.is_empty()),
                "log deve registrar o início da resposta: {diag:?}"
            );
        }
        assert!(diagnostics.iter().all(|diag| diag.status != "skipped"));
        let hits = state.hits.lock().unwrap().clone();
        for id in ["gutendex", "openlibrary", "archive", "google-books"] {
            assert!(hits.iter().any(|hit| hit == id), "hit ausente: {id}");
        }

        server.abort();
    }

    #[test]
    fn normalizes_manga_search_query_removes_year_and_curly_apostrophes() {
        assert_eq!(
            normalize_manga_search_query("Frieren: Beyond Journey’s End 2020"),
            "Frieren: Beyond Journey's End"
        );
        assert_eq!(
            normalize_manga_search_query("  “Solo   Leveling”  2021  "),
            "\"Solo Leveling\""
        );
        assert_eq!(normalize_manga_search_query("Berserk 1997"), "Berserk");
        assert_eq!(normalize_manga_search_query("1999"), "");
    }

    #[test]
    fn action_timeout_caps_are_short_and_configurable() {
        assert_eq!(
            effective_action_timeout_ms(PluginAction::Search, 15_000),
            5_000
        );
        assert_eq!(
            effective_action_timeout_ms(PluginAction::Search, 1_200),
            1_200
        );
        assert_eq!(
            effective_action_timeout_ms(PluginAction::Details, 15_000),
            5_000
        );
        assert_eq!(
            effective_action_timeout_ms(PluginAction::Chapters, 15_000),
            6_000
        );
        assert_eq!(
            effective_action_timeout_ms(PluginAction::Pages, 15_000),
            6_000
        );
        assert_eq!(
            effective_action_timeout_ms(PluginAction::Streams, 20_000),
            8_000
        );
        assert_eq!(
            effective_action_timeout_ms(PluginAction::Streams, 4_000),
            4_000
        );
        assert_eq!(
            effective_action_timeout_ms_for(PluginAction::Search, 15_000, true),
            8_000
        );
        assert_eq!(
            effective_action_timeout_ms_for(PluginAction::Search, 1_000, true),
            6_000
        );
        assert_eq!(
            effective_action_timeout_ms_for(PluginAction::Search, u64::MAX, true),
            8_000
        );
    }

    #[tokio::test]
    async fn parallel_search_returns_when_healthy_mirror_responds_without_waiting_slow_mirror() {
        async fn fast() -> Response {
            Json(json!({
                "results": [{ "id": "fast-1", "title": "Fast Book" }]
            }))
            .into_response()
        }
        async fn slow() -> Response {
            tokio::time::sleep(Duration::from_millis(1_500)).await;
            Json(json!({
                "results": [{ "id": "slow-1", "title": "Slow Book" }]
            }))
            .into_response()
        }
        let router = Router::new()
            .route("/fast", get(fast))
            .route("/slow", get(slow));
        let (base, server) = spawn_router(router).await;

        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "parallel-search-early",
            "name": "Parallel Search Early",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "default_media_type": "book",
            "media_types": ["book"],
            "mirrors": [
                {
                    "id": "slow",
                    "name": "slow",
                    "enabled": true,
                    "validation_status": "validated",
                    "endpoints": {
                        "search": {
                            "fallbacks": [{
                                "url_template": format!("{base}/slow"),
                                "min_timeout_ms": 15000,
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        },
                        "details": {
                            "fallbacks": [{
                                "url_template": format!("{base}/slow"),
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        }
                    }
                },
                {
                    "id": "fast",
                    "name": "fast",
                    "enabled": true,
                    "validation_status": "pending",
                    "endpoints": {
                        "search": {
                            "fallbacks": [{
                                "url_template": format!("{base}/fast"),
                                "min_timeout_ms": 15000,
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        },
                        "details": {
                            "fallbacks": [{
                                "url_template": format!("{base}/fast"),
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        }
                    }
                }
            ]
        }))
        .expect("manifesto de busca paralela");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        let started = Instant::now();
        let items = MetadataProvider::search(&provider, "fast", Some(MediaType::Book))
            .await
            .expect("busca deve retornar resultados do espelho saudável");
        let elapsed = started.elapsed();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].id, "fast-1");
        assert!(
            elapsed < Duration::from_millis(900),
            "espelho lento não deve bloquear a resposta: {elapsed:?}"
        );
        let diagnostics = last_diagnostics("parallel-search-early", "search");
        let slow_diag = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.mirror_id == "slow")
            .expect("diagnóstico do espelho lento");
        assert_eq!(slow_diag.status, "skipped");
        assert!(slow_diag.elapsed_ms >= 1, "{slow_diag:?}");
        assert!(slow_diag
            .reason
            .as_deref()
            .is_some_and(|reason| !reason.is_empty()));

        server.abort();
    }

    #[tokio::test]
    async fn full_test_mode_queries_all_mirrors_without_early_exit() {
        async fn fast() -> Response {
            Json(json!({
                "results": [{ "id": "fast-1", "title": "Fast Book" }]
            }))
            .into_response()
        }
        async fn slow() -> Response {
            tokio::time::sleep(Duration::from_millis(400)).await;
            Json(json!({
                "results": [{ "id": "slow-1", "title": "Slow Book" }]
            }))
            .into_response()
        }
        let router = Router::new()
            .route("/fast", get(fast))
            .route("/slow", get(slow));
        let (base, server) = spawn_router(router).await;
        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "diagnostics-full-test-all",
            "name": "Diagnostics Full Test All",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "default_media_type": "book",
            "media_types": ["book"],
            "mirrors": [
                {
                    "id": "slow",
                    "name": "slow",
                    "enabled": true,
                    "validation_status": "validated",
                    "endpoints": {
                        "search": {
                            "fallbacks": [{
                                "url_template": format!("{base}/slow"),
                                "min_timeout_ms": 8000,
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        },
                        "details": {
                            "fallbacks": [{
                                "url_template": format!("{base}/slow"),
                                "min_timeout_ms": 8000,
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        }
                    }
                },
                {
                    "id": "fast",
                    "name": "fast",
                    "enabled": true,
                    "validation_status": "pending",
                    "endpoints": {
                        "search": {
                            "fallbacks": [{
                                "url_template": format!("{base}/fast"),
                                "min_timeout_ms": 8000,
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        },
                        "details": {
                            "fallbacks": [{
                                "url_template": format!("{base}/fast"),
                                "min_timeout_ms": 8000,
                                "extractor": {
                                    "type": "json_path",
                                    "root_path": "/results",
                                    "fields": { "id": "id", "title": "title" }
                                }
                            }]
                        }
                    }
                }
            ]
        }))
        .expect("manifesto full test");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();
        let options = RequestOptions::default().with_include_all_mirrors(true);
        let started = Instant::now();
        let items = MetadataProvider::search_with_options(
            &provider,
            "book",
            Some(MediaType::Book),
            &options,
        )
        .await
        .expect("busca full test");
        assert!(
            started.elapsed() >= Duration::from_millis(300),
            "modo testar todos deve aguardar o espelho lento até o fim"
        );
        assert_eq!(items.len(), 2);
        let diagnostics = last_diagnostics("diagnostics-full-test-all", "search");
        for id in ["slow", "fast"] {
            let diag = diagnostics
                .iter()
                .find(|diag| diag.mirror_id == id)
                .unwrap_or_else(|| panic!("diagnóstico ausente para {id}"));
            assert_eq!(diag.status, "ok", "{diag:?}");
            assert!(diag.elapsed_ms >= 1);
        }
        let slow_diag = diagnostics
            .iter()
            .find(|diag| diag.mirror_id == "slow")
            .unwrap();
        assert!(slow_diag.elapsed_ms >= 300, "{slow_diag:?}");
        server.abort();
    }

    #[tokio::test]
    async fn google_books_retries_429_uses_api_key_and_caches_in_sqlite() {
        #[derive(Clone, Default)]
        struct GoogleBooksState {
            hits: Arc<Mutex<Vec<String>>>,
            attempts: Arc<Mutex<u32>>,
        }
        async fn volumes(
            State(state): State<GoogleBooksState>,
            Query(params): Query<BTreeMap<String, String>>,
        ) -> Response {
            state
                .hits
                .lock()
                .unwrap()
                .push(params.get("key").cloned().unwrap_or_default());
            let mut attempts = state.attempts.lock().unwrap();
            *attempts += 1;
            if *attempts <= 2 {
                return (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "0.01")],
                    "quota",
                )
                    .into_response();
            }
            Json(json!({
                "items": [{
                    "id": "gb-1",
                    "volumeInfo": { "title": "Google Book Cached" }
                }]
            }))
            .into_response()
        }
        let state = GoogleBooksState::default();
        let router = Router::new()
            .route("/volumes", get(volumes))
            .with_state(state.clone());
        let (base, server) = spawn_router(router).await;
        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "google-books-cache-test",
            "name": "Google Books Cache Test",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "default_media_type": "book",
            "media_types": ["book"],
            "mirrors": [{
                "id": "google-books",
                "name": "google-books",
                "enabled": true,
                "validation_status": "pending",
                "endpoints": {
                    "search": {
                        "fallbacks": [{
                            "url_template": format!("{base}/volumes?q={{query}}"),
                            "min_timeout_ms": 8000,
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/items",
                                "fields": { "id": "id", "title": "volumeInfo.title" }
                            }
                        }]
                    },
                    "details": {
                        "fallbacks": [{
                            "url_template": format!("{base}/volumes?id={{id}}"),
                            "min_timeout_ms": 8000,
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/items",
                                "fields": { "id": "id", "title": "volumeInfo.title" }
                            }
                        }]
                    }
                }
            }]
        }))
        .expect("manifesto google books");
        let storage: Arc<dyn StorageRepository> = Arc::new(
            crate::storage::SqliteStorage::open_in_memory()
                .await
                .unwrap(),
        );
        let provider = DynamicPluginProvider::new(manifest, test_client())
            .unwrap()
            .with_storage(Some(Arc::clone(&storage)))
            .with_google_books_api_key(Some("test-google-key"));
        let first = MetadataProvider::search(&provider, "dune", Some(MediaType::Book))
            .await
            .expect("busca google books");
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].title, "Google Book Cached");
        {
            let hits = state.hits.lock().unwrap();
            assert_eq!(hits.len(), 3, "deve tentar 2x 429 + 1x sucesso");
            assert!(hits.iter().all(|key| key == "test-google-key"), "{hits:?}");
        }
        let second = MetadataProvider::search(&provider, "dune", Some(MediaType::Book))
            .await
            .expect("busca em cache");
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].title, "Google Book Cached");
        assert_eq!(
            state.hits.lock().unwrap().len(),
            3,
            "cache evitou nova busca"
        );
        assert!(storage
            .get_search_cache("google-books:google-books-cache-test:google-books:book:|dune")
            .await
            .unwrap()
            .is_some());
        assert!(google_books_backoff_ms(0) < google_books_backoff_ms(1));
        assert!(google_books_backoff_ms(10) <= GOOGLE_BOOKS_BACKOFF_MAX_MS);
        server.abort();
    }

    #[test]
    fn filters_openlibrary_and_archive_lending_items() {
        let openlibrary = serde_json::to_vec(&json!({
            "docs": [
                {"key": "/works/OL1W", "title": "Free", "has_fulltext": true, "public_scan_b": true},
                {"key": "/works/OL2W", "title": "Lending", "has_fulltext": false, "public_scan_b": false},
                {"key": "/works/OL3W", "title": "Unknown"}
            ]
        }))
        .unwrap();
        let filtered = filter_book_search_body(&openlibrary);
        let payload: Value = serde_json::from_slice(&filtered).unwrap();
        let docs = payload["docs"].as_array().unwrap();
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0]["title"], "Free");
        assert_eq!(docs[1]["title"], "Unknown");

        let archive = serde_json::to_vec(&json!({
            "response": {"docs": [
                {"identifier": "lend", "title": "Archive Lend", "has_fulltext": false},
                {"identifier": "free", "title": "Archive Free", "public_scan_b": true}
            ]}
        }))
        .unwrap();
        let filtered = filter_book_search_body(&archive);
        let payload: Value = serde_json::from_slice(&filtered).unwrap();
        let docs = payload["response"]["docs"].as_array().unwrap();
        assert_eq!(docs.len(), 1);
        assert_eq!(docs[0]["identifier"], "free");
    }

    #[test]
    fn normalizes_search_queries_for_all_media_types_and_url_hygiene() {
        assert_eq!(
            normalize_search_query("  Dune:   Part Two & 2024  "),
            "Dune: Part Two"
        );
        assert_eq!(
            normalize_search_query("Alice’s Adventures? 1965"),
            "Alice's Adventures"
        );
        assert_eq!(
            normalize_search_query("Frieren: Beyond Journey’s End 2020"),
            "Frieren: Beyond Journey's End"
        );
        assert_eq!(
            normalize_search_query("“Solo Leveling” 2021"),
            "\"Solo Leveling\""
        );
        // Título/placeholder preserva anos que fazem parte do nome.
        assert_eq!(
            sanitize_title_placeholder("Blade Runner 2049"),
            "Blade Runner 2049"
        );
        assert_eq!(normalize_search_query("1984"), "1984");
        assert_eq!(normalize_manga_search_query("1999"), "");
    }

    #[test]
    fn classifies_cloudflare_challenges_http_blocks_and_unexpected_json_html() {
        use reqwest::header::HeaderValue;

        let headers = HeaderMap::new();
        for body in [
            "<html><title>Just a moment...</title></html>",
            "<html><body>cf-browser-verification</body></html>",
            "<html><body><div id=\"cf-chl-widget\"></div></body></html>",
            "<html><title>Attention Required! | Cloudflare</title></html>",
        ] {
            assert_eq!(
                classify_response_issue(Some(200), &headers, body.as_bytes(), false),
                Some(ChallengeKind::Cloudflare),
                "{body}"
            );
        }
        let mut challenge_headers = HeaderMap::new();
        challenge_headers.insert("cf-mitigated", HeaderValue::from_static("challenge"));
        assert_eq!(
            classify_response_issue(Some(403), &challenge_headers, b"{}", false),
            Some(ChallengeKind::Cloudflare)
        );
        assert_eq!(
            classify_response_issue(Some(403), &headers, b"blocked", false),
            Some(ChallengeKind::HttpBlocked(403))
        );
        assert_eq!(
            classify_response_issue(Some(429), &headers, b"slow down", false),
            Some(ChallengeKind::HttpBlocked(429))
        );
        assert_eq!(
            classify_response_issue(
                Some(200),
                &headers,
                b"<!doctype html><html><body>x</body></html>",
                true
            ),
            Some(ChallengeKind::UnexpectedHtml)
        );
        assert_eq!(
            classify_response_issue(Some(200), &headers, br#"{"results":[]}"#, true),
            None
        );
        assert!(!looks_like_valid_embed_html(
            "<html><title>Just a moment...</title><body>cf-browser-verification</body></html>"
        ));
    }

    #[test]
    fn effective_headers_include_realistic_browser_defaults() {
        let manifest = html_manifest("https://reader.example");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();
        let url = Url::parse("https://reader.example/search").unwrap();
        let headers = provider.effective_headers(&HashMap::new(), &HashMap::new(), &url);
        assert_eq!(
            headers.get("accept-language").map(String::as_str),
            Some(ACCEPT_LANGUAGE_PT_BR)
        );
        assert!(headers
            .get("accept")
            .is_some_and(|value| value.contains("text/html")));
        assert_eq!(
            headers.get("sec-fetch-mode").map(String::as_str),
            Some("cors")
        );
        assert_eq!(
            headers.get("sec-fetch-dest").map(String::as_str),
            Some("empty")
        );
        assert_eq!(
            headers.get("sec-fetch-site").map(String::as_str),
            Some("same-origin")
        );
        assert!(headers.contains_key("user-agent"));
    }

    #[tokio::test]
    async fn search_normalizes_query_before_request_for_all_media_types() {
        #[derive(Clone, Default)]
        struct QueryCaptureState {
            seen: Arc<Mutex<Vec<String>>>,
        }
        async fn capture(
            State(state): State<QueryCaptureState>,
            Query(params): Query<BTreeMap<String, String>>,
        ) -> Response {
            state
                .seen
                .lock()
                .unwrap()
                .push(params.get("q").cloned().unwrap_or_default());
            Json(json!({
                "results": [{ "id": "r1", "title": "Result" }]
            }))
            .into_response()
        }
        let state = QueryCaptureState::default();
        let router = Router::new()
            .route("/search", get(capture))
            .with_state(state.clone());
        let (base, server) = spawn_router(router).await;
        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "query-hygiene-search",
            "name": "Query Hygiene Search",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "default_media_type": "book",
            "media_types": ["book", "movie", "series", "anime", "manga", "manhwa"],
            "mirrors": [{
                "id": "mirror",
                "name": "mirror",
                "enabled": true,
                "validation_status": "validated",
                "endpoints": {
                    "search": {
                        "url_template": format!("{base}/search?q={{query}}"),
                        "extractor": {
                            "type": "json_path",
                            "root_path": "/results",
                            "fields": { "id": "id", "title": "title" }
                        }
                    },
                    "details": {
                        "url_template": format!("{base}/search?q={{id}}"),
                        "extractor": {
                            "type": "json_path",
                            "root_path": "/results",
                            "fields": { "id": "id", "title": "title" }
                        }
                    }
                }
            }]
        }))
        .expect("manifesto de higiene de query");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        for query in [
            "  Dune:   Part Two & 2024  ",
            "Alice’s Adventures? 1965",
            "Frieren: Beyond Journey’s End 2020",
            "“Solo Leveling” 2021",
        ] {
            let items = MetadataProvider::search(&provider, query, None)
                .await
                .unwrap();
            assert_eq!(items.len(), 1);
        }
        let seen = state.seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![
                "Dune: Part Two".to_owned(),
                "Alice's Adventures".to_owned(),
                "Frieren: Beyond Journey's End".to_owned(),
                "\"Solo Leveling\"".to_owned(),
            ]
        );
        server.abort();
    }

    #[tokio::test]
    async fn circuit_breaker_cools_down_failing_mirror_and_prioritizes_healthy() {
        #[derive(Clone, Default)]
        struct CircuitMockState {
            hits: Arc<Mutex<Vec<String>>>,
        }
        async fn failing(State(state): State<CircuitMockState>) -> Response {
            state.hits.lock().unwrap().push("fail".to_owned());
            (StatusCode::FORBIDDEN, "blocked").into_response()
        }
        async fn healthy(State(state): State<CircuitMockState>) -> Response {
            state.hits.lock().unwrap().push("ok".to_owned());
            Json(json!({
                "results": [{ "id": "healthy-1", "title": "Healthy" }]
            }))
            .into_response()
        }
        let state = CircuitMockState::default();
        let router = Router::new()
            .route("/fail", get(failing))
            .route("/ok", get(healthy))
            .with_state(state.clone());
        let (base, server) = spawn_router(router).await;
        let manifest: PluginManifest = serde_json::from_value(json!({
            "id": "circuit-runtime-test",
            "name": "Circuit Runtime Test",
            "version": "1.0.0",
            "capabilities": ["metadata"],
            "default_media_type": "book",
            "media_types": ["book"],
            "mirrors": [
                {
                    "id": "unstable",
                    "name": "unstable",
                    "enabled": true,
                    "validation_status": "validated",
                    "endpoints": {
                        "search": {
                            "url_template": format!("{base}/fail"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        },
                        "details": {
                            "url_template": format!("{base}/fail"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        }
                    }
                },
                {
                    "id": "stable",
                    "name": "stable",
                    "enabled": true,
                    "validation_status": "pending",
                    "endpoints": {
                        "search": {
                            "url_template": format!("{base}/ok"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        },
                        "details": {
                            "url_template": format!("{base}/ok"),
                            "extractor": {
                                "type": "json_path",
                                "root_path": "/results",
                                "fields": { "id": "id", "title": "title" }
                            }
                        }
                    }
                }
            ]
        }))
        .expect("manifesto de circuit breaker");
        let provider = DynamicPluginProvider::new(manifest, test_client()).unwrap();

        for _ in 0..2 {
            let items = MetadataProvider::search(&provider, "book", Some(MediaType::Book))
                .await
                .expect("espelho saudável deve responder");
            assert_eq!(items.len(), 1);
        }
        let hits_after_two = state.hits.lock().unwrap().clone();
        assert_eq!(
            hits_after_two.iter().filter(|hit| *hit == "fail").count(),
            2
        );
        assert_eq!(hits_after_two.iter().filter(|hit| *hit == "ok").count(), 2);

        let items = MetadataProvider::search(&provider, "book", Some(MediaType::Book))
            .await
            .expect("terceira busca deve usar apenas espelho saudável");
        assert_eq!(items.len(), 1);
        let hits = state.hits.lock().unwrap().clone();
        assert_eq!(hits.iter().filter(|hit| *hit == "fail").count(), 2);
        assert_eq!(hits.iter().filter(|hit| *hit == "ok").count(), 3);

        let diagnostics = last_diagnostics("circuit-runtime-test", "search");
        let unstable = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.mirror_id == "unstable")
            .expect("diagnóstico do espelho instável");
        assert_eq!(unstable.status, "cooldown");
        assert!(unstable
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("cooldown")));
        let stable = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.mirror_id == "stable")
            .expect("diagnóstico do espelho saudável");
        assert_eq!(stable.status, "ok");
        assert!(stable.elapsed_ms >= 1);

        // Modo "Testar todos (sem pular)" ignora cooldown e consulta o espelho
        // instável novamente.
        let full_options = RequestOptions::default().with_include_all_mirrors(true);
        let items = MetadataProvider::search_with_options(
            &provider,
            "book",
            Some(MediaType::Book),
            &full_options,
        )
        .await
        .expect("testar todos deve consultar inclusive espelho em cooldown");
        assert_eq!(items.len(), 1);
        let hits = state.hits.lock().unwrap().clone();
        assert_eq!(hits.iter().filter(|hit| *hit == "fail").count(), 3);
        assert_eq!(hits.iter().filter(|hit| *hit == "ok").count(), 4);
        let diagnostics = last_diagnostics("circuit-runtime-test", "search");
        let unstable = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.mirror_id == "unstable")
            .expect("diagnóstico pós full test");
        assert_eq!(unstable.status, "failed", "{unstable:?}");
        let stable = diagnostics
            .iter()
            .find(|diagnostic| diagnostic.mirror_id == "stable")
            .unwrap();
        assert_eq!(stable.status, "ok");

        server.abort();
    }

    #[tokio::test]
    async fn kairou_latency_is_measured_after_full_await_with_reported_fallback() {
        let started = Instant::now();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let raw = started.elapsed().as_millis() as u64;
        let elapsed = kairou_resolved_elapsed_ms(raw, Some(9999));
        assert!(elapsed >= 15, "latência real pós-await: {elapsed}");
        assert!(elapsed < 5_000, "latência inesperada: {elapsed}");
        assert_eq!(kairou_resolved_elapsed_ms(0, Some(5294)), 5294);
        assert_eq!(kairou_resolved_elapsed_ms(0, None), 1);
    }

    #[test]
    fn classify_mirror_failure_recognizes_timeout_blocks_and_cloudflare() {
        assert_eq!(
            classify_mirror_failure(&MythraError::Upstream("operation timed out".to_owned())),
            Some(FailureKind::Timeout)
        );
        assert_eq!(
            classify_mirror_failure(&MythraError::UpstreamStatus {
                provider: "p".to_owned(),
                status: 403,
                message: "blocked".to_owned(),
            }),
            Some(FailureKind::Http403)
        );
        assert_eq!(
            classify_mirror_failure(&MythraError::UpstreamStatus {
                provider: "p".to_owned(),
                status: 404,
                message: "missing".to_owned(),
            }),
            Some(FailureKind::Http404)
        );
        assert_eq!(
            classify_mirror_failure(&MythraError::InvalidResponse(
                "página de desafio/Cloudflare".to_owned()
            )),
            Some(FailureKind::Cloudflare)
        );
    }
}
