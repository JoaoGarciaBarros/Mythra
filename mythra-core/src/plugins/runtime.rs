//! Executor dinâmico de plugins: interpreta um [`PluginManifest`] e implementa
//! `MetadataProvider`, `VideoProvider` e `ReadingProvider` sem recompilar.
//!
//! Cada chamada de trait vira uma requisição HTTP declarativa (template de URL,
//! método GET/POST e headers padrão do manifesto) seguida da extração dos
//! registros via `json_path` ou `html_css`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use regex::Regex;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::{Client, Method};
use scraper::{ElementRef, Html, Selector};
use serde_json::Value;
use url::Url;

use super::manifest::{
    validate_header_name, AttributeRule, ExtractorRule, HttpMethod, MirrorMode, PluginAction,
    PluginManifest, SingleEndpointSpec, ALLOWED_PLACEHOLDERS, DEFAULT_ENDPOINT_TIMEOUT_MS,
    DIRECT_ID_PLACEHOLDERS,
};
use crate::error::{MythraError, Result};
use crate::models::{
    ContentUnit, MediaItem, MediaType, MirrorDiagnostic, PageSource, StreamFormat, StreamKind,
    StreamSource,
};
use crate::traits::{DirectUnitContext, MetadataProvider, ReadingProvider, VideoProvider};
use crate::BROWSER_USER_AGENT;

const MAX_PLUGIN_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;
const MAX_EMBED_DEPTH: usize = 2;
const MAX_EMBED_PAGES: usize = 8;
const EMBED_FETCH_TIMEOUT_MS: u64 = 8_000;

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
    let mut diagnostics = Vec::with_capacity(compatible.len());
    for mirror in &compatible {
        let enabled = mirror.enabled;
        diagnostics.push(MirrorDiagnostic {
            plugin_id: plugin_id.to_owned(),
            plugin_name: manifest.name.clone(),
            mirror_id: mirror.id.clone(),
            mirror_name: mirror.name.clone(),
            action: parsed_action.as_str().to_owned(),
            enabled,
            status: if enabled { "pending" } else { "ignored_off" }.to_owned(),
            elapsed_ms: 0,
            reason: Some(if enabled {
                "Aguardando consulta nesta fonte".to_owned()
            } else {
                "Desativado (OFF) nas Extensões".to_owned()
            }),
            validation_status: Some(mirror.validation_status.as_str().to_owned()),
            http_status: None,
        });
    }

    let mut enabled_mirrors: Vec<(usize, &super::manifest::MirrorConfig)> = compatible
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, mirror)| mirror.enabled)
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
}

#[derive(Debug, Clone, Default)]
struct ExternalIds {
    imdb_id: Option<String>,
    tmdb_id: Option<String>,
    anilist_id: Option<String>,
    ia_id: Option<String>,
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
        })
    }

    /// Executor isolado (ex.: validação de um único espelho) que **não**
    /// sobrescreve o manifesto conhecido do plugin instalado.
    pub(crate) fn new_isolated(manifest: PluginManifest, client: Client) -> Result<Self> {
        manifest.validate()?;
        Ok(Self {
            manifest: Arc::new(manifest),
            client,
            state: Arc::new(Mutex::new(RuntimeState::default())),
        })
    }

    /// Acesso somente leitura ao manifesto interpretado.
    pub fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn request_client(&self) -> Client {
        self.client.clone()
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
        headers
    }

    async fn request_endpoint(
        &self,
        action: PluginAction,
        context: &TemplateContext,
    ) -> Result<FetchResult> {
        let manifest = &self.manifest;
        let plugin_id = manifest.id.as_str();
        let use_mirrors = manifest
            .mirrors
            .iter()
            .any(|mirror| mirror.declares_action(action));
        let context_media_type = context.media_type.parse::<MediaType>().ok();
        let mut last_error: Option<MythraError> = None;
        let mut last_empty: Option<FetchResult> = None;

        if use_mirrors {
            let compatible_mirrors: Vec<&super::manifest::MirrorConfig> = manifest
                .mirrors
                .iter()
                .filter(|mirror| mirror.declares_action(action))
                .filter(|mirror| mirror.supports_media_type(context_media_type))
                .collect();
            let mut diagnostics: Vec<MirrorDiagnostic> = compatible_mirrors
                .iter()
                .map(|mirror| MirrorDiagnostic {
                    plugin_id: plugin_id.to_owned(),
                    plugin_name: manifest.name.clone(),
                    mirror_id: mirror.id.clone(),
                    mirror_name: mirror.name.clone(),
                    action: action.as_str().to_owned(),
                    enabled: mirror.enabled,
                    status: if mirror.enabled {
                        "pending"
                    } else {
                        "ignored_off"
                    }
                    .to_owned(),
                    elapsed_ms: 0,
                    reason: Some(if mirror.enabled {
                        "Aguardando consulta".to_owned()
                    } else {
                        "Desativado (OFF) nas Extensões".to_owned()
                    }),
                    validation_status: Some(mirror.validation_status.as_str().to_owned()),
                    http_status: None,
                })
                .collect();
            let mut enabled_mirrors: Vec<(usize, &super::manifest::MirrorConfig)> =
                compatible_mirrors
                    .iter()
                    .copied()
                    .enumerate()
                    .filter(|(_, mirror)| mirror.enabled)
                    .collect();
            enabled_mirrors
                .sort_by_key(|(index, mirror)| (validation_rank(mirror.validation_status), *index));
            if enabled_mirrors.is_empty() {
                store_diagnostics(plugin_id, action, &diagnostics);
                let reason = if compatible_mirrors.is_empty() {
                    "nenhum espelho compatível com o nicho"
                } else {
                    "todos os espelhos estão desativados (OFF)"
                };
                return Err(MythraError::Config(format!(
                    "plugin '{plugin_id}': nenhum espelho habilitado para o endpoint '{}' ({reason}). Abra Extensões para reativar um espelho.",
                    action.as_str()
                )));
            }

            let enabled_mirror_count = enabled_mirrors.len();
            for (position, (compat_index, mirror)) in enabled_mirrors.iter().copied().enumerate() {
                let all_specs = mirror.specs_for(action);
                let spec_count = all_specs.len();
                let specs: Vec<SingleEndpointSpec> = all_specs
                    .into_iter()
                    .filter(|spec| spec_matches_context(&spec.url_template, context))
                    .collect();
                let had_specs = !specs.is_empty();
                let started = Instant::now();
                let mut mirror_status = "failed";
                let mut mirror_reason: Option<String> = None;
                for (index, spec) in specs.into_iter().enumerate() {
                    let configured_timeout =
                        spec.min_timeout_ms.unwrap_or(DEFAULT_ENDPOINT_TIMEOUT_MS);
                    // Buscas precisam caber no orçamento agregado (3,5 s) para
                    // que um espelho morto não impeça o fallback no próximo.
                    let timeout_ms = match action {
                        PluginAction::Search => configured_timeout.min(2_000),
                        PluginAction::Chapters | PluginAction::Episodes => {
                            configured_timeout.min(4_000)
                        }
                        _ => configured_timeout,
                    };
                    let result = self
                        .request_single_endpoint(
                            action,
                            &spec,
                            context,
                            timeout_ms,
                            &mirror.headers,
                            mirror.mode,
                        )
                        .await;
                    match result {
                        Ok(result)
                            if !result_is_empty(&result) || mirror.mode != MirrorMode::Auto =>
                        {
                            if let Some(slot) = diagnostics.get_mut(compat_index) {
                                slot.status = "ok".to_owned();
                                slot.elapsed_ms = started.elapsed().as_millis() as u64;
                                slot.reason = Some(if result.records.is_empty() {
                                    "Resposta recebida do espelho".to_owned()
                                } else {
                                    format!("Retornou {} registro(s)", result.records.len())
                                });
                            }
                            for (rest_index, _) in enabled_mirrors.iter().skip(position + 1) {
                                if let Some(slot) = diagnostics.get_mut(*rest_index) {
                                    slot.status = "skipped".to_owned();
                                    slot.reason = Some(
                                        "Não consultado: espelho anterior respondeu com sucesso"
                                            .to_owned(),
                                    );
                                }
                            }
                            store_diagnostics(plugin_id, action, &diagnostics);
                            return Ok(result);
                        }
                        Ok(result) => {
                            tracing::debug!(
                                plugin = %plugin_id,
                                action = action.as_str(),
                                mirror = %mirror.id,
                                "espelho retornou lista vazia; tentando próximo espelho"
                            );
                            mirror_status = "empty";
                            mirror_reason = Some("Lista vazia".to_owned());
                            last_empty = Some(result);
                            last_error = None;
                        }
                        Err(error) => {
                            if spec_count > 1 || enabled_mirror_count > 1 {
                                tracing::warn!(
                                    plugin = %plugin_id,
                                    action = action.as_str(),
                                    mirror = %mirror.id,
                                    spec_index = index,
                                    timeout_ms,
                                    %error,
                                    "falha em espelho do plugin; tentando próximo espelho"
                                );
                            }
                            mirror_status = "failed";
                            mirror_reason = Some(diagnostic_reason(&error));
                            last_error = Some(error);
                        }
                    }
                }
                if let Some(slot) = diagnostics.get_mut(compat_index) {
                    slot.status = mirror_status.to_owned();
                    slot.elapsed_ms = started.elapsed().as_millis() as u64;
                    slot.reason = Some(mirror_reason.unwrap_or_else(|| {
                        if !had_specs {
                            "Nenhum template compatível com o contexto atual".to_owned()
                        } else {
                            "Espelho não retornou mídia".to_owned()
                        }
                    }));
                }
            }
            store_diagnostics(plugin_id, action, &diagnostics);
        } else {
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
                let timeout_ms = match action {
                    PluginAction::Search => configured_timeout.min(2_000),
                    PluginAction::Chapters | PluginAction::Episodes => {
                        configured_timeout.min(4_000)
                    }
                    _ => configured_timeout,
                };
                match self
                    .request_single_endpoint(
                        action,
                        spec,
                        context,
                        timeout_ms,
                        &empty_mirror_headers,
                        MirrorMode::Auto,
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

    async fn request_single_endpoint(
        &self,
        action: PluginAction,
        spec: &SingleEndpointSpec,
        context: &TemplateContext,
        timeout_ms: u64,
        mirror_headers: &HashMap<String, String>,
        mirror_mode: MirrorMode,
    ) -> Result<FetchResult> {
        let manifest = &self.manifest;
        let plugin_id = manifest.id.as_str();
        let url = render_url_template(&spec.url_template, context, plugin_id)?;
        let method = match spec.method {
            HttpMethod::Get => Method::GET,
            HttpMethod::Post => Method::POST,
        };
        let effective_headers = self.effective_headers(&spec.headers, mirror_headers, &url);

        let mut request = self
            .request_client()
            .request(method, url)
            .timeout(Duration::from_millis(timeout_ms));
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
            request = request.header(header_name, header_value);
        }
        if !effective_headers.contains_key("accept") {
            request = request.header(ACCEPT, "application/json, text/html;q=0.9, */*;q=0.8");
        }

        if spec.method == HttpMethod::Post {
            if let Some(body_template) = &spec.body_template {
                let body = render_body_template(body_template, context, plugin_id)?;
                if !effective_headers.contains_key("content-type") {
                    request = request.header(CONTENT_TYPE, "application/json");
                }
                request = request.body(body);
            }
        }

        let response = request.send().await.map_err(|error| {
            MythraError::Upstream(format!(
                "plugin '{plugin_id}': falha na requisição ao endpoint '{}': {error}",
                action.as_str()
            ))
        })?;

        let status = response.status();
        if !status.is_success() {
            let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES, plugin_id)
                .await
                .unwrap_or_default();
            let snippet: String = String::from_utf8_lossy(&body).chars().take(240).collect();
            return Err(MythraError::UpstreamStatus {
                provider: plugin_id.to_owned(),
                status: status.as_u16(),
                message: format!(
                    "endpoint '{}': {}",
                    action.as_str(),
                    if snippet.trim().is_empty() {
                        "corpo vazio".to_owned()
                    } else {
                        snippet
                    }
                ),
            });
        }

        let response_headers = response.headers().clone();
        let base_url = response.url().clone();
        let body = read_body_limited(response, MAX_PLUGIN_RESPONSE_BYTES, plugin_id).await?;
        if looks_like_challenge(&response_headers, &body) {
            return Err(MythraError::InvalidResponse(format!(
                "plugin '{plugin_id}': endpoint '{}' retornou página de desafio/Cloudflare",
                action.as_str()
            )));
        }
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
        })
    }

    async fn execute_search(
        &self,
        query: &str,
        media_type: Option<MediaType>,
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
        let runtime = RuntimeContext {
            media_type: Some(media_type.unwrap_or_else(|| self.manifest.fallback_media_type())),
            ..RuntimeContext::default()
        };
        let context = TemplateContext::new(
            query,
            "",
            "",
            "",
            "1",
            &runtime,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        let result = self
            .request_endpoint(PluginAction::Search, &context)
            .await?;

        let items: Vec<MediaItem> = result
            .records
            .iter()
            .filter_map(|record| self.map_media_record(record, &result.base_url))
            .collect();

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
            .request_endpoint(PluginAction::Details, &context)
            .await?;

        if let Some(item) = result
            .records
            .iter()
            .find_map(|record| self.map_media_record(record, &result.base_url))
        {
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
            .request_endpoint(PluginAction::Episodes, &context)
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

    async fn execute_chapters(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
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
            .request_endpoint(PluginAction::Chapters, &context)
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
                download_url,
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

    async fn execute_streams(&self, episode_id: &str) -> Result<Vec<StreamSource>> {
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
        let context = TemplateContext::new(
            "",
            episode_id,
            &media_id,
            episode_id,
            "1",
            &runtime,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        let result = self
            .request_endpoint(PluginAction::Streams, &context)
            .await?;
        self.resolve_streams_result(result).await
    }

    async fn resolve_streams_result(&self, result: FetchResult) -> Result<Vec<StreamSource>> {
        if result.mirror_mode == MirrorMode::Stremio {
            let stremio_streams = parse_stremio_streams(&result.raw_body, &result.headers);
            if !stremio_streams.is_empty() {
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

    async fn execute_pages(&self, chapter_id: &str) -> Result<Vec<PageSource>> {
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
        let context = TemplateContext::new(
            "",
            chapter_id,
            &media_id,
            chapter_id,
            "1",
            &runtime,
            self.manifest.fallback_media_type(),
            self.base_url(),
        );
        let result = self.request_endpoint(PluginAction::Pages, &context).await?;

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
        let mut effective_headers: HashMap<String, String> = headers
            .iter()
            .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.clone()))
            .collect();
        if !effective_headers.contains_key("user-agent") {
            effective_headers.insert("user-agent".to_owned(), BROWSER_USER_AGENT.to_owned());
        }
        if !effective_headers.contains_key("referer") {
            if let Some(host) = url.host_str() {
                let origin = match url.port() {
                    Some(port) => format!("{}://{}:{}", url.scheme(), host, port),
                    None => format!("{}://{}", url.scheme(), host),
                };
                effective_headers.insert("referer".to_owned(), format!("{origin}/"));
            }
        }
        let mut request = self
            .request_client()
            .get(url.clone())
            .timeout(Duration::from_millis(timeout_ms.max(1)));
        for (name, value) in &effective_headers {
            if name.eq_ignore_ascii_case("accept") || name.eq_ignore_ascii_case("content-type") {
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
                "plugin '{plugin_id}': falha ao carregar página/embed '{url}': {error}"
            ))
        })?;
        let status = response.status();
        let final_url = response.url().clone();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if !status.is_success() {
            let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES, plugin_id)
                .await
                .unwrap_or_default();
            let snippet: String = String::from_utf8_lossy(&body).chars().take(200).collect();
            return Err(MythraError::UpstreamStatus {
                provider: plugin_id.to_owned(),
                status: status.as_u16(),
                message: format!(
                    "etapa embed/player '{}': {}",
                    final_url,
                    if snippet.trim().is_empty() {
                        "corpo vazio".to_owned()
                    } else {
                        snippet
                    }
                ),
            });
        }
        let response_headers = response.headers().clone();
        let body = read_body_limited(response, MAX_PLUGIN_RESPONSE_BYTES, plugin_id).await?;
        if looks_like_challenge(&response_headers, &body) {
            return Err(MythraError::InvalidResponse(format!(
                "plugin '{plugin_id}': página/embed '{final_url}' retornou desafio/Cloudflare"
            )));
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        Ok((final_url, content_type, text))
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

    fn map_media_record(
        &self,
        record: &HashMap<String, String>,
        base_url: &Url,
    ) -> Option<MediaItem> {
        let id = nonempty_field(record, "id")?;
        let title = nonempty_field(record, "title")?;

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
            media_type,
            provider_id: self.manifest.id.clone(),
        }
        .with_canonical_ids();
        self.remember_media_item(&item);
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
        let runtime = self.direct_context(catalog_item, Some(unit));
        let media_id = catalog_item.id.trim();
        let unit_id = unit
            .unit_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(media_id);
        let context = TemplateContext::new(
            &catalog_item.title,
            media_id,
            media_id,
            unit_id,
            "1",
            &runtime,
            catalog_item.media_type,
            self.base_url(),
        );
        let result = self
            .request_endpoint(PluginAction::Streams, &context)
            .await?;
        self.resolve_streams_result(result).await
    }

    /// Resolve páginas de leitura usando os espelhos habilitados, sem exigir a
    /// checagem de resolução direta. Usado pela validação real de um espelho.
    pub async fn validate_catalog_pages(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
    ) -> Result<Vec<PageSource>> {
        let runtime = self.direct_context(catalog_item, Some(unit));
        let media_id = catalog_item.id.trim();
        let unit_id = unit
            .unit_id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(media_id);
        let context = TemplateContext::new(
            &catalog_item.title,
            unit_id,
            media_id,
            unit_id,
            "1",
            &runtime,
            catalog_item.media_type,
            self.base_url(),
        );
        let result = self.request_endpoint(PluginAction::Pages, &context).await?;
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
    ) -> Result<Option<Vec<StreamSource>>> {
        if !self.supports_direct_video(catalog_item) {
            return Ok(None);
        }
        Ok(Some(
            self.validate_catalog_streams(catalog_item, unit).await?,
        ))
    }

    async fn execute_direct_chapters(
        &self,
        catalog_item: &MediaItem,
    ) -> Result<Option<Vec<ContentUnit>>> {
        if !self.supports_direct_reading(catalog_item) {
            return Ok(None);
        }
        let runtime = RuntimeContext::from_catalog_item(catalog_item);
        let media_id = catalog_item.id.trim();
        let context = TemplateContext::new(
            "",
            media_id,
            media_id,
            media_id,
            "1",
            &runtime,
            catalog_item.media_type,
            self.base_url(),
        );
        let result = self
            .request_endpoint(PluginAction::Chapters, &context)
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
                download_url,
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
    ) -> Result<Option<Vec<PageSource>>> {
        if !self.supports_direct_reading(catalog_item) {
            return Ok(None);
        }
        Ok(Some(self.validate_catalog_pages(catalog_item, unit).await?))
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
}

fn spec_matches_context(template: &str, context: &TemplateContext) -> bool {
    let lower = template.trim().to_ascii_lowercase();
    let path = lower.split('?').next().unwrap_or(lower.as_str());
    let path = path.trim_end_matches('/');
    match context.media_type.as_str() {
        "movie" => {
            !(path.contains("/serie/")
                || path.contains("/series/")
                || path.contains("/tv/")
                || path.ends_with("/serie")
                || path.ends_with("/series")
                || path.ends_with("/tv"))
        }
        "series" | "anime" => {
            !(path.contains("/filme/")
                || path.contains("/movie/")
                || path.ends_with("/filme")
                || path.ends_with("/movie"))
        }
        _ => true,
    }
}

fn insert_stream_kind(
    streams: &mut Vec<StreamSource>,
    seen_urls: &mut HashSet<String>,
    url: String,
    format: StreamFormat,
    kind: StreamKind,
    quality: String,
    headers: HashMap<String, String>,
) {
    if seen_urls.insert(url.clone()) {
        streams.push(StreamSource {
            url,
            quality,
            format,
            kind,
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
) {
    let kind = StreamKind::from_format(format);
    insert_stream_kind(streams, seen_urls, url, format, kind, quality, headers);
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
        "challenge-platform",
        "attention required! | cloudflare",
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

fn looks_like_challenge(headers: &HeaderMap, body: &[u8]) -> bool {
    if headers
        .get("cf-mitigated")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("challenge"))
    {
        return true;
    }
    let sample_len = body.len().min(64 * 1024);
    let sample = String::from_utf8_lossy(&body[..sample_len]).to_ascii_lowercase();
    if !(sample.contains("<html") || sample.contains("<!doctype html") || sample.contains("<title"))
    {
        return false;
    }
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
        "just a moment",
        "cf-chl",
        "cf_chl",
        "challenge-platform",
        "attention required! | cloudflare",
        "checking your browser before accessing",
        "enable javascript and cookies to continue",
        "ddos protection by cloudflare",
    ]
    .iter()
    .any(|marker| sample.contains(marker))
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
    season: String,
    episode: String,
    media_type: String,
    base_url: String,
    title: String,
    alternative_titles: String,
    year: String,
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
        Self {
            query: query.to_owned(),
            id: id.to_owned(),
            media_id: media_id.to_owned(),
            unit_id: unit_id.to_owned(),
            page: page.to_owned(),
            imdb_id: runtime.external_ids.imdb_id.clone().unwrap_or_default(),
            tmdb_id: runtime.external_ids.tmdb_id.clone().unwrap_or_default(),
            anilist_id: runtime.external_ids.anilist_id.clone().unwrap_or_default(),
            ia_id: runtime.external_ids.ia_id.clone().unwrap_or_default(),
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
            title: runtime
                .title
                .clone()
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| query.to_owned()),
            alternative_titles: runtime.alternative_titles.join("|"),
            year: runtime
                .year
                .map(|year| year.to_string())
                .unwrap_or_default(),
        }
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
            "season" => &self.season,
            "episode" => &self.episode,
            "media_type" => &self.media_type,
            "base_url" => &self.base_url,
            "title" => &self.title,
            "alternative_titles" => &self.alternative_titles,
            "year" => &self.year,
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

fn render_url_template(template: &str, context: &TemplateContext, plugin_id: &str) -> Result<Url> {
    let mutable_placeholders = template.matches('{').count() > 1;
    let mut rendered = template.trim().to_owned();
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
        let value = context.value(placeholder);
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
        Value::Null | Value::Array(_) | Value::Object(_) => None,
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
    let selected = resolve_json_path(root, root_path).ok_or_else(|| {
        MythraError::InvalidResponse(format!(
            "plugin '{plugin_id}': root_path '{root_path}' não encontrado na resposta JSON"
        ))
    })?;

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
        self.execute_search(query, media_type).await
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
        self.execute_search(query, None).await
    }

    async fn get_episodes(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        self.execute_episodes(media_id).await
    }

    async fn get_streams(&self, episode_id: &str) -> Result<Vec<StreamSource>> {
        self.execute_streams(episode_id).await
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
        self.execute_direct_streams(catalog_item, unit).await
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
        self.execute_search(query, None).await
    }

    async fn get_chapters(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        self.execute_chapters(media_id).await
    }

    async fn get_pages(&self, chapter_id: &str) -> Result<Vec<PageSource>> {
        self.execute_pages(chapter_id).await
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
        self.execute_direct_chapters(catalog_item).await
    }

    async fn get_direct_pages(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
    ) -> Result<Option<Vec<PageSource>>> {
        self.execute_direct_pages(catalog_item, unit).await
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
}
