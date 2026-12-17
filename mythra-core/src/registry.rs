//! Registro central de provedores ativos do Mythra.
//!
//! O [`ProviderRegistry`] é o único ponto que o servidor/UI precisa conhecer
//! para buscar mídia, resolver detalhes, listar episódios/capítulos e obter
//! streams ou páginas. Provedores concretos são registrados na inicialização
//! e podem ser adicionados/removidos sem alterar o restante do núcleo.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::{join_all, BoxFuture};
use futures_util::FutureExt;
use serde::{Deserialize, Serialize};

use crate::error::{MythraError, Result};
use crate::models::{
    language_matches, normalize_language_code, ContentUnit, MediaItem, MediaType, MirrorDiagnostic,
    PageSource, StreamSource,
};
use crate::plugins::runtime::{action_mirror_state_for, diagnostics_for};
use crate::traits::{
    DirectUnitContext, MetadataProvider, ReadingProvider, RequestOptions, VideoProvider,
};

/// Timeout individual padrão de cada provedor de catálogo em uma busca global.
pub const DEFAULT_SEARCH_TIMEOUT: Duration = Duration::from_millis(3_500);
/// Timeout sob demanda para extensões consultadas ao abrir um item (8 s).
pub const DEFAULT_RESOLVE_TIMEOUT: Duration = Duration::from_secs(8);
/// Tempo de vida padrão das entradas do cache de busca.
pub const DEFAULT_SEARCH_CACHE_TTL: Duration = Duration::from_secs(300);
/// Capacidade máxima do cache LRU de buscas.
pub const DEFAULT_SEARCH_CACHE_CAPACITY: usize = 256;

/// Prefixo do ID sintético de mídia de uma fonte com resolução direta por IDs.
const DIRECT_MEDIA_PREFIX: &str = "direct:";
/// Prefixo do ID sintético de unidade de uma fonte com resolução direta.
const DIRECT_UNIT_PREFIX: &str = "direct-unit::";

/// Future de busca de um provedor, unificada para agregação concorrente.
type ProviderFuture<'a> = BoxFuture<'a, Result<Vec<MediaItem>>>;

/// Tarefa de busca: (categoria do provedor, id do provedor, future).
type SearchTask<'a> = (&'static str, String, ProviderFuture<'a>);

/// Capacidade declarada de um provedor no catálogo da API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProviderCapability {
    /// Busca/metadados/catálogo.
    Catalog,
    /// Reprodução de vídeo (streams HLS/MP4).
    Stream,
    /// Leitura (capítulos/páginas).
    Reader,
}

impl ProviderCapability {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Catalog => "catalog",
            Self::Stream => "stream",
            Self::Reader => "reader",
        }
    }
}

/// Identificação e capacidades de um provedor registrado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    /// Tipos de mídia aceitos pelo provedor (ex.: `movie`, `series`, `anime`...).
    #[serde(default)]
    pub media_types: Vec<MediaType>,
    /// Capacidades declaradas: `catalog`, `stream` e/ou `reader`.
    #[serde(default)]
    pub capabilities: Vec<ProviderCapability>,
}

/// Todos os provedores ativos, agrupados por capacidade e em lista unificada.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderCatalog {
    /// Provedores que implementam `MetadataProvider`.
    pub metadata: Vec<ProviderInfo>,
    /// Provedores que implementam `VideoProvider`.
    pub video: Vec<ProviderInfo>,
    /// Provedores que implementam `ReadingProvider`.
    pub reading: Vec<ProviderInfo>,
    /// Lista única (sem duplicatas) com id, nome, tipos e capacidades.
    #[serde(default)]
    pub providers: Vec<ProviderInfo>,
}

/// Uma fonte reproduzível/legível encontrada para um item de mídia.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceCandidate {
    pub provider_id: String,
    pub provider_name: String,
    pub capabilities: Vec<ProviderCapability>,
    /// Espelho/sub-provedor de origem dentro da extensão (quando aplicável).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_name: Option<String>,
    /// `validated` | `pending` | `failed` (quando o provedor é um plugin com espelhos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_status: Option<String>,
    /// Item já normalizado no provedor de stream/leitura (id a usar em
    /// `/api/episodes`, `/api/streams`, `/api/chapters` e `/api/pages`).
    pub media: MediaItem,
}

/// Resultado da ponte Catálogo → Stream/Reader.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SourceResolution {
    /// Detalhes do item original (provedor de catálogo ou de reprodução).
    pub item: MediaItem,
    /// `true` quando o provedor original não oferece stream/reader para o item.
    pub catalog_only: bool,
    /// Fontes reproduzíveis/legíveis encontradas, já ordenadas (preferida
    /// primeiro, confiabilidade e relevância de título/ano).
    pub sources: Vec<SourceCandidate>,
    /// Mensagem de diagnóstico quando `sources` está vazio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Diagnóstico por espelho (consultados, ignorados OFF e motivos de falha).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<MirrorDiagnostic>,
}

fn upsert_diagnostic(list: &mut Vec<MirrorDiagnostic>, diagnostic: MirrorDiagnostic) {
    if let Some(existing) = list.iter_mut().find(|item| {
        item.plugin_id == diagnostic.plugin_id
            && item.mirror_id == diagnostic.mirror_id
            && item.action == diagnostic.action
    }) {
        *existing = diagnostic;
    } else {
        list.push(diagnostic);
    }
}

fn validation_rank(status: Option<&str>) -> u8 {
    match status {
        Some("validated") => 0,
        Some("pending") | None => 1,
        Some("failed") => 2,
        Some(_) => 1,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SearchCacheKey {
    query: String,
    media_type: Option<MediaType>,
    provider_id: String,
    mirror: Option<String>,
    language: Option<String>,
}

struct SearchCacheEntry {
    items: Vec<MediaItem>,
    inserted_at: Instant,
    last_used: u64,
}

struct SearchCache {
    entries: HashMap<SearchCacheKey, SearchCacheEntry>,
    ttl: Duration,
    capacity: usize,
    clock: u64,
}

impl SearchCache {
    fn new(ttl: Duration, capacity: usize) -> Self {
        Self {
            entries: HashMap::new(),
            ttl,
            capacity: capacity.max(1),
            clock: 0,
        }
    }

    fn get(&mut self, key: &SearchCacheKey) -> Option<Vec<MediaItem>> {
        let now = Instant::now();
        let mut expired = false;
        if let Some(entry) = self.entries.get_mut(key) {
            if now.duration_since(entry.inserted_at) <= self.ttl {
                self.clock = self.clock.wrapping_add(1);
                entry.last_used = self.clock;
                return Some(entry.items.clone());
            }
            expired = true;
        }
        if expired {
            self.entries.remove(key);
        }
        None
    }

    fn insert(&mut self, key: SearchCacheKey, items: Vec<MediaItem>) {
        let now = Instant::now();
        self.entries
            .retain(|_, entry| now.duration_since(entry.inserted_at) <= self.ttl);

        if !self.entries.contains_key(&key) && self.entries.len() >= self.capacity {
            if let Some(evict_key) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            {
                self.entries.remove(&evict_key);
            }
        }

        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            SearchCacheEntry {
                items,
                inserted_at: now,
                last_used: self.clock,
            },
        );
    }

    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Gerenciador central de provedores do Mythra.
///
/// Usa `BTreeMap` para que a ordem de agregação e a listagem sejam
/// determinísticas (ordenadas por `id`). O cache de buscas fica em um `Arc`
/// compartilhado entre clones do registro (usado pelo `AppState`/plugins).
#[derive(Clone)]
pub struct ProviderRegistry {
    metadata: BTreeMap<String, Arc<dyn MetadataProvider>>,
    video: BTreeMap<String, Arc<dyn VideoProvider>>,
    reading: BTreeMap<String, Arc<dyn ReadingProvider>>,
    /// Provedores externos/plugins: não entram na busca global automática,
    /// apenas em resolução direta ou quando filtrados explicitamente.
    external: HashSet<String>,
    search_timeout: Duration,
    resolve_timeout: Duration,
    cache: Arc<Mutex<SearchCache>>,
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self {
            metadata: BTreeMap::new(),
            video: BTreeMap::new(),
            reading: BTreeMap::new(),
            external: HashSet::new(),
            search_timeout: DEFAULT_SEARCH_TIMEOUT,
            resolve_timeout: DEFAULT_RESOLVE_TIMEOUT,
            cache: Arc::new(Mutex::new(SearchCache::new(
                DEFAULT_SEARCH_CACHE_TTL,
                DEFAULT_SEARCH_CACHE_CAPACITY,
            ))),
        }
    }
}

impl ProviderRegistry {
    /// Cria um registro vazio. Use os métodos `register_*` para popular.
    pub fn new() -> Self {
        Self::default()
    }

    /// Define o timeout individual de cada provedor durante buscas agregadas.
    pub fn with_search_timeout(mut self, timeout: Duration) -> Self {
        self.search_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Define o timeout sob demanda das extensões durante `resolve_sources`.
    pub fn with_resolve_timeout(mut self, timeout: Duration) -> Self {
        self.resolve_timeout = timeout.max(Duration::from_millis(1));
        self
    }

    /// Define o TTL e a capacidade do cache LRU de buscas.
    pub fn with_search_cache(mut self, ttl: Duration, capacity: usize) -> Self {
        self.cache = Arc::new(Mutex::new(SearchCache::new(ttl, capacity)));
        self
    }

    fn clear_cache(&self) {
        self.cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// `true` quando o provedor veio de uma extensão/plugin externo.
    pub fn is_external_provider(&self, provider_id: &str) -> bool {
        self.external.contains(provider_id)
    }

    /// Registra (ou substitui) um provedor nativo de metadados/catálogo.
    pub fn register_metadata(&mut self, provider: Arc<dyn MetadataProvider>) {
        let id = provider.id().to_owned();
        tracing::debug!(provider = %id, "provedor de metadados registrado");
        self.external.remove(&id);
        self.metadata.insert(id, provider);
        self.clear_cache();
    }

    /// Registra um provedor de metadados vindo de plugin externo. Ele fica
    /// fora da busca global automática, mas pode ser usado na resolução tardia
    /// por nicho e em filtros explícitos `provider=id`.
    pub fn register_metadata_external(&mut self, provider: Arc<dyn MetadataProvider>) {
        let id = provider.id().to_owned();
        tracing::debug!(provider = %id, "provedor de metadados externo registrado");
        self.external.insert(id.clone());
        self.metadata.insert(id, provider);
        self.clear_cache();
    }

    /// Registra (ou substitui) um provedor de vídeo.
    pub fn register_video(&mut self, provider: Arc<dyn VideoProvider>) {
        let id = provider.id().to_owned();
        tracing::debug!(provider = %id, "provedor de vídeo registrado");
        self.video.insert(id, provider);
        self.clear_cache();
    }

    /// Registra um provedor de vídeo de plugin externo (fora da busca global).
    pub fn register_video_external(&mut self, provider: Arc<dyn VideoProvider>) {
        let id = provider.id().to_owned();
        self.external.insert(id.clone());
        self.video.insert(id, provider);
        self.clear_cache();
    }

    /// Registra (ou substitui) um provedor de leitura.
    pub fn register_reading(&mut self, provider: Arc<dyn ReadingProvider>) {
        let id = provider.id().to_owned();
        tracing::debug!(provider = %id, "provedor de leitura registrado");
        self.reading.insert(id, provider);
        self.clear_cache();
    }

    /// Registra um provedor de leitura de plugin externo.
    pub fn register_reading_external(&mut self, provider: Arc<dyn ReadingProvider>) {
        let id = provider.id().to_owned();
        self.external.insert(id.clone());
        self.reading.insert(id, provider);
        self.clear_cache();
    }

    /// Remove um provedor de todas as capacidades em que estiver registrado.
    ///
    /// Retorna `true` se ao menos um registro foi removido. Usado pelo
    /// `PluginManager` ao desativar ou desinstalar extensões em tempo de
    /// execução, sem reiniciar o servidor.
    pub fn unregister(&mut self, id: &str) -> bool {
        let removed_metadata = self.metadata.remove(id).is_some();
        let removed_video = self.video.remove(id).is_some();
        let removed_reading = self.reading.remove(id).is_some();
        self.external.remove(id);
        if removed_metadata || removed_video || removed_reading {
            self.clear_cache();
        }
        removed_metadata || removed_video || removed_reading
    }

    fn provider_ids(&self) -> BTreeSet<String> {
        self.metadata
            .keys()
            .chain(self.video.keys())
            .chain(self.reading.keys())
            .cloned()
            .collect()
    }

    /// Descreve um provedor (id, nome, tipos de mídia e capacidades).
    pub fn provider_info(&self, id: &str) -> Option<ProviderInfo> {
        let metadata = self.metadata.get(id);
        let video = self.video.get(id);
        let reading = self.reading.get(id);
        if metadata.is_none() && video.is_none() && reading.is_none() {
            return None;
        }

        let name = metadata
            .map(|provider| provider.name())
            .or_else(|| video.map(|provider| provider.name()))
            .or_else(|| reading.map(|provider| provider.name()))
            .unwrap_or(id)
            .to_owned();

        let mut media_types = Vec::new();
        for media_type in MediaType::ALL {
            let supported = metadata.is_some_and(|provider| provider.supports(Some(media_type)))
                || video.is_some_and(|provider| provider.supports(Some(media_type)))
                || reading.is_some_and(|provider| provider.supports(Some(media_type)));
            if supported {
                media_types.push(media_type);
            }
        }

        // Catálogo só é declarado para provedores com MetadataProvider; stream
        // e reader refletem as traits correspondentes. Assim um plugin só de
        // vídeo não aparece como catálogo oficial na busca global.
        let mut capabilities = Vec::new();
        if metadata.is_some() {
            capabilities.push(ProviderCapability::Catalog);
        }
        if video.is_some() {
            capabilities.push(ProviderCapability::Stream);
        }
        if reading.is_some() {
            capabilities.push(ProviderCapability::Reader);
        }

        Some(ProviderInfo {
            id: id.to_owned(),
            name,
            media_types,
            capabilities,
        })
    }

    /// Lista os provedores ativos por capacidade e em lista unificada.
    pub fn catalog(&self) -> ProviderCatalog {
        let providers = self
            .provider_ids()
            .iter()
            .filter_map(|id| self.provider_info(id))
            .collect();
        ProviderCatalog {
            metadata: self
                .metadata
                .keys()
                .filter_map(|id| self.provider_info(id))
                .collect(),
            video: self
                .video
                .keys()
                .filter_map(|id| self.provider_info(id))
                .collect(),
            reading: self
                .reading
                .keys()
                .filter_map(|id| self.provider_info(id))
                .collect(),
            providers,
        }
    }

    /// Busca em todos os provedores compatíveis com o filtro e agrega os
    /// resultados, removendo duplicatas por `(provider_id, id)`.
    pub async fn search(
        &self,
        query: &str,
        media_type: Option<MediaType>,
    ) -> Result<Vec<MediaItem>> {
        self.search_filtered(query, media_type, None).await
    }

    /// Busca agregada com filtro opcional de provedores (`provider_ids`).
    ///
    /// * Quando `provider_ids` é informado (não vazio), apenas os provedores
    ///   listados são consultados.
    /// * Cada provedor roda em paralelo com timeout individual
    ///   ([`DEFAULT_SEARCH_TIMEOUT`] ou valor configurado em
    ///   [`Self::with_search_timeout`]); um provedor lento/offline não bloqueia
    ///   os demais além do timeout.
    /// * Resultados bem-sucedidos são memorizados em cache LRU/TTL por
    ///   `(query, tipo de mídia, provider_id)`, tornando buscas repetidas quase
    ///   instantâneas.
    pub async fn search_filtered(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        provider_ids: Option<&[String]>,
    ) -> Result<Vec<MediaItem>> {
        self.search_filtered_with_options(
            query,
            media_type,
            provider_ids,
            &RequestOptions::default(),
        )
        .await
    }

    /// Busca agregada com opções de espelho/idioma. O idioma preferido é
    /// propagado aos provedores e prioriza resultados correspondentes na
    /// ordenação final (ordenação estável).
    pub async fn search_filtered_with_options(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        provider_ids: Option<&[String]>,
        options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.search_filtered_with_options_timeout(
            query,
            media_type,
            provider_ids,
            options,
            self.search_timeout,
        )
        .await
    }

    #[allow(dead_code)]
    async fn search_filtered_with_timeout(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        provider_ids: Option<&[String]>,
        timeout_duration: Duration,
    ) -> Result<Vec<MediaItem>> {
        self.search_filtered_with_options_timeout(
            query,
            media_type,
            provider_ids,
            &RequestOptions::default(),
            timeout_duration,
        )
        .await
    }

    async fn search_filtered_with_options_timeout(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        provider_ids: Option<&[String]>,
        options: &RequestOptions,
        timeout_duration: Duration,
    ) -> Result<Vec<MediaItem>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(MythraError::InvalidInput(
                "o parâmetro de busca 'q' não pode ser vazio".to_owned(),
            ));
        }

        let filter: Option<HashSet<String>> = provider_ids
            .map(|ids| {
                ids.iter()
                    .map(|id| id.trim().to_owned())
                    .filter(|id| !id.is_empty())
                    .collect::<HashSet<_>>()
            })
            .filter(|set| !set.is_empty());

        let query_owned = query.to_owned();
        let query_key = query.to_lowercase();
        let mut tasks: Vec<SearchTask<'static>> = Vec::new();

        for provider in self.metadata.values() {
            let provider_id = provider.id().to_owned();
            if let Some(filter) = &filter {
                if !filter.contains(&provider_id) {
                    continue;
                }
            } else if self.external.contains(&provider_id) {
                // Busca global Catalog-First: extensões externas ficam fora,
                // exceto o catálogo de livros (`type=book`), que precisa
                // consultar Open Library/Standard Ebooks/Archive sem depender
                // para que os espelhos de livros ativos funcionem.
                let book_catalog =
                    media_type == Some(MediaType::Book) && provider.supports(Some(MediaType::Book));
                if !book_catalog {
                    continue;
                }
            }
            if !provider.supports(media_type) {
                continue;
            }
            let provider = Arc::clone(provider);
            let query_for_provider = query_owned.clone();
            let options_for_provider = options.clone();
            let future = async move {
                provider
                    .search_with_options(&query_for_provider, media_type, &options_for_provider)
                    .await
            }
            .boxed();
            let future = with_cache_and_timeout(
                provider_id.clone(),
                query_key.clone(),
                media_type,
                options.clone(),
                Arc::clone(&self.cache),
                timeout_duration,
                future,
            );
            tasks.push(("metadata", provider_id, future));
        }

        // Vídeo/leitura só são consultados quando o cliente pede explicitamente
        // (filtro de provedor / resolução tardia por nicho). A busca global é
        // Catalog-First e não dispara extensões de stream/reader.
        if filter.is_some() {
            for provider in self.video.values() {
                let provider_id = provider.id().to_owned();
                if let Some(filter) = &filter {
                    if !filter.contains(&provider_id) {
                        continue;
                    }
                }
                if !provider.supports(media_type) {
                    continue;
                }
                let provider = Arc::clone(provider);
                let query_for_provider = query_owned.clone();
                let options_for_provider = options.clone();
                let future = async move {
                    let mut items = provider
                        .search_with_options(&query_for_provider, &options_for_provider)
                        .await?;
                    // Alguns provedores de vídeo não filtram por tipo; garante
                    // que a resposta respeite o filtro pedido pelo cliente.
                    if let Some(requested) = media_type {
                        items.retain(|item| item.media_type == requested);
                    }
                    Ok(items)
                }
                .boxed();
                let future = with_cache_and_timeout(
                    provider_id.clone(),
                    query_key.clone(),
                    media_type,
                    options.clone(),
                    Arc::clone(&self.cache),
                    timeout_duration,
                    future,
                );
                tasks.push(("video", provider_id, future));
            }

            for provider in self.reading.values() {
                let provider_id = provider.id().to_owned();
                if let Some(filter) = &filter {
                    if !filter.contains(&provider_id) {
                        continue;
                    }
                }
                if !provider.supports(media_type) {
                    continue;
                }
                let provider = Arc::clone(provider);
                let query_for_provider = query_owned.clone();
                let options_for_provider = options.clone();
                let future = async move {
                    let mut items = provider
                        .search_with_options(&query_for_provider, &options_for_provider)
                        .await?;
                    if let Some(requested) = media_type {
                        items.retain(|item| item.media_type == requested);
                    }
                    Ok(items)
                }
                .boxed();
                let future = with_cache_and_timeout(
                    provider_id.clone(),
                    query_key.clone(),
                    media_type,
                    options.clone(),
                    Arc::clone(&self.cache),
                    timeout_duration,
                    future,
                );
                tasks.push(("reading", provider_id, future));
            }
        }

        let mut attempted = 0usize;
        let mut succeeded = 0usize;
        let mut first_error: Option<MythraError> = None;
        let mut items = Vec::new();
        let mut seen = HashSet::new();

        let results = join_all(
            tasks
                .into_iter()
                .map(|(kind, id, future)| async move { (kind, id, future.await) }),
        )
        .await;

        for (kind, provider_id, result) in results {
            attempted += 1;
            match result {
                Ok(provider_items) => {
                    succeeded += 1;
                    for item in provider_items {
                        let item = item.with_canonical_ids();
                        if seen.insert((item.provider_id.clone(), item.id.clone())) {
                            items.push(item);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        provider_kind = kind,
                        provider = %provider_id,
                        %error,
                        "provedor falhou durante a busca; continuando com os demais"
                    );
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }

        if attempted > 0 && succeeded == 0 {
            if let Some(error) = first_error {
                return Err(error);
            }
        }

        if let Some(language) = options.language_code() {
            items.sort_by_key(|item| {
                if language_matches(Some(language), item.language.as_deref()) {
                    0
                } else {
                    1
                }
            });
        }

        Ok(items)
    }

    /// Obtém detalhes de um item, procurando primeiro nos provedores de
    /// metadados e depois nos provedores de vídeo/leitura registrados.
    ///
    /// Itens de catálogo com `tmdb_id` são enriquecidos automaticamente com
    /// `imdb_id`/títulos alternativos via TMDB (quando configurado) antes de
    /// qualquer extensão ser acionada.
    pub async fn get_details(&self, provider_id: &str, id: &str) -> Result<MediaItem> {
        let item = if let Some(provider) = self.metadata.get(provider_id) {
            provider.get_details(id).await?
        } else if let Some(provider) = self.video.get(provider_id) {
            provider.get_details(id).await?
        } else if let Some(provider) = self.reading.get(provider_id) {
            provider.get_details(id).await?
        } else {
            return Err(MythraError::ProviderNotFound(provider_id.to_owned()));
        };
        let mut item = item.with_canonical_ids();
        if provider_id != "tmdb" && item.imdb_id.is_none() {
            if let Some(tmdb_id) = item.tmdb_id.clone() {
                if let Some(tmdb) = self.metadata.get("tmdb") {
                    let lookup = if matches!(item.media_type, MediaType::Series | MediaType::Anime)
                    {
                        format!("tmdb:tv:{tmdb_id}")
                    } else {
                        format!("tmdb:{tmdb_id}")
                    };
                    if let Ok(enriched) = tmdb.get_details(&lookup).await {
                        merge_missing_metadata(&mut item, enriched);
                    }
                }
            }
        }
        Ok(item.with_canonical_ids())
    }

    /// Lista episódios (ou o filme como unidade única) de uma mídia.
    ///
    /// Quando `media_id` é um ID sintético `direct:{catálogo}:{id}` de uma
    /// extensão com resolução direta por IDs, os episódios vêm do catálogo
    /// (ex.: temporadas reais do TMDB) sem busca textual na extensão.
    pub async fn get_episodes(
        &self,
        provider_id: &str,
        media_id: &str,
    ) -> Result<Vec<ContentUnit>> {
        if let Some((catalog_provider, catalog_id)) = parse_direct_media_id(media_id) {
            let video = self.video_provider(provider_id)?;
            let item = self.get_details(&catalog_provider, &catalog_id).await?;
            if !video.supports_direct_resolution(&item) {
                return Err(MythraError::InvalidInput(format!(
                    "provedor '{provider_id}' não suporta resolução direta por IDs para '{}'",
                    item.title
                )));
            }
            if item.media_type == MediaType::Movie {
                return Ok(vec![ContentUnit::Episode {
                    id: direct_movie_unit_id(&catalog_provider, &catalog_id),
                    season: 1,
                    number: 1.0,
                    title: item.title.clone(),
                    air_date: None,
                    synopsis: item.synopsis.clone(),
                    thumbnail_url: item.poster_url.clone(),
                }]);
            }
            let metadata = self
                .metadata
                .get(&catalog_provider)
                .ok_or_else(|| MythraError::ProviderNotFound(catalog_provider.clone()))?;
            if !metadata.supports_episode_catalog() {
                return Err(MythraError::UnsupportedMediaType(format!(
                    "o catálogo '{catalog_provider}' não fornece episódios para resolução direta por IDs"
                )));
            }
            let catalog_units = metadata.get_episodes(&item.id).await?;
            let mut units = Vec::new();
            for unit in catalog_units {
                if let ContentUnit::Episode {
                    season,
                    number,
                    title,
                    air_date,
                    synopsis,
                    thumbnail_url,
                    ..
                } = unit
                {
                    units.push(ContentUnit::Episode {
                        id: direct_episode_unit_id(&catalog_provider, &catalog_id, season, number),
                        season,
                        number,
                        title,
                        air_date,
                        synopsis,
                        thumbnail_url,
                    });
                }
            }
            if units.is_empty() {
                return Err(MythraError::InvalidResponse(format!(
                    "o catálogo '{catalog_provider}' não retornou episódios para '{}'",
                    item.title
                )));
            }
            return Ok(units);
        }
        if let Some(provider) = self.video.get(provider_id) {
            return provider.get_episodes(media_id).await;
        }
        // Catálogos como o TMDB expõem temporadas/episódios reais mesmo sem
        // capacidade de stream (catalog-only), sem nunca virar fonte de vídeo.
        if let Some(metadata) = self.metadata.get(provider_id) {
            if metadata.supports_episode_catalog() {
                return metadata.get_episodes(media_id).await;
            }
        }
        let provider = self.video_provider(provider_id)?;
        provider.get_episodes(media_id).await
    }

    /// Obtém as fontes reproduzíveis de um episódio.
    pub async fn get_streams(
        &self,
        provider_id: &str,
        episode_id: &str,
    ) -> Result<Vec<StreamSource>> {
        self.get_streams_with_options(provider_id, episode_id, &RequestOptions::default())
            .await
    }

    /// Obtém fontes usando um espelho preferido opcional.
    pub async fn get_streams_with_options(
        &self,
        provider_id: &str,
        episode_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<StreamSource>> {
        if let Some(unit_ref) = parse_direct_unit_id(episode_id) {
            let video = self.video_provider(provider_id)?;
            let item = self
                .get_details(&unit_ref.catalog_provider, &unit_ref.catalog_id)
                .await?;
            let unit = DirectUnitContext {
                unit_id: Some(episode_id.to_owned()),
                season: unit_ref.season,
                episode: unit_ref.episode,
                title: None,
            };
            if let Some(streams) = video
                .get_direct_streams_with_options(&item, &unit, options)
                .await?
            {
                return Ok(streams);
            }
            return Err(MythraError::InvalidInput(format!(
                "provedor '{provider_id}' não suporta resolução direta de streams por IDs"
            )));
        }
        let provider = self.video_provider(provider_id)?;
        provider.get_streams_with_options(episode_id, options).await
    }

    /// Lista capítulos de uma mídia de leitura.
    pub async fn get_chapters(
        &self,
        provider_id: &str,
        media_id: &str,
    ) -> Result<Vec<ContentUnit>> {
        self.get_chapters_with_options(provider_id, media_id, &RequestOptions::default())
            .await
    }

    /// Lista capítulos usando espelho/idioma preferidos.
    pub async fn get_chapters_with_options(
        &self,
        provider_id: &str,
        media_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<ContentUnit>> {
        let mut chapters = if let Some((catalog_provider, catalog_id)) =
            parse_direct_media_id(media_id)
        {
            let reading = self.reading_provider(provider_id)?;
            let item = self.get_details(&catalog_provider, &catalog_id).await?;
            if let Some(chapters) = reading
                .get_direct_chapters_with_options(&item, options)
                .await?
            {
                chapters
            } else {
                return Err(MythraError::InvalidInput(format!(
                    "provedor de leitura '{provider_id}' não suporta resolução direta de capítulos por IDs"
                )));
            }
        } else {
            let provider = self.reading_provider(provider_id)?;
            provider
                .get_chapters_with_options(media_id, options)
                .await?
        };
        if let Some(language) = options.language_code() {
            chapters.sort_by_key(|unit| match unit {
                ContentUnit::Chapter {
                    language: unit_language,
                    ..
                } if language_matches(Some(language), unit_language.as_deref()) => 0,
                _ => 1,
            });
        }
        Ok(chapters)
    }

    /// Obtém as páginas de um capítulo.
    pub async fn get_pages(&self, provider_id: &str, chapter_id: &str) -> Result<Vec<PageSource>> {
        self.get_pages_with_options(provider_id, chapter_id, &RequestOptions::default())
            .await
    }

    /// Obtém páginas usando espelho/idioma preferidos.
    pub async fn get_pages_with_options(
        &self,
        provider_id: &str,
        chapter_id: &str,
        options: &RequestOptions,
    ) -> Result<Vec<PageSource>> {
        if let Some(unit_ref) = parse_direct_unit_id(chapter_id) {
            let reading = self.reading_provider(provider_id)?;
            let item = self
                .get_details(&unit_ref.catalog_provider, &unit_ref.catalog_id)
                .await?;
            let unit = DirectUnitContext {
                unit_id: Some(chapter_id.to_owned()),
                season: unit_ref.season,
                episode: unit_ref.episode,
                title: None,
            };
            if let Some(pages) = reading
                .get_direct_pages_with_options(&item, &unit, options)
                .await?
            {
                return Ok(pages);
            }
            return Err(MythraError::InvalidInput(format!(
                "provedor de leitura '{provider_id}' não suporta resolução direta de páginas por IDs"
            )));
        }
        let provider = self.reading_provider(provider_id)?;
        provider.get_pages_with_options(chapter_id, options).await
    }

    /// Ponte Catálogo → Stream/Reader com resolução tardia e direcionada.
    ///
    /// 1. Busca os detalhes do item original (enriquecidos com IDs canônicos).
    /// 2. Filtra apenas extensões habilitadas compatíveis com o
    ///    `media_type` do nicho e com a capacidade exigida (`stream`/`reader`).
    /// 3. Extensões com templates parametrizados por `{tmdb_id}`/`{imdb_id}`/
    ///    `{anilist_id}` viram candidatos diretos **sem busca textual**.
    /// 4. Somente as demais extensões (ex.: anime/mangá por slug/título) são
    ///    consultadas com título + títulos alternativos, com timeout de 6 s
    ///    sob demanda (não a cada tecla digitada).
    pub async fn resolve_sources(
        &self,
        provider_id: &str,
        id: &str,
        preferred_provider: Option<&str>,
    ) -> Result<SourceResolution> {
        self.resolve_sources_with_options(
            provider_id,
            id,
            preferred_provider,
            &RequestOptions::default(),
        )
        .await
    }

    /// Versão de [`Self::resolve_sources`] com espelho/idioma preferidos.
    pub async fn resolve_sources_with_options(
        &self,
        provider_id: &str,
        id: &str,
        preferred_provider: Option<&str>,
        options: &RequestOptions,
    ) -> Result<SourceResolution> {
        let item = self.get_details(provider_id, id).await?;
        self.resolve_sources_for_item_with_options(provider_id, item, preferred_provider, options)
            .await
    }

    /// Mesma ponte Catálogo → Stream/Reader, mas usando um item já obtido
    /// (ex.: cache local quando o provedor de catálogo está temporariamente
    /// indisponível em rede móvel).
    pub async fn resolve_sources_for_item(
        &self,
        provider_id: &str,
        item: MediaItem,
        preferred_provider: Option<&str>,
    ) -> Result<SourceResolution> {
        self.resolve_sources_for_item_with_options(
            provider_id,
            item,
            preferred_provider,
            &RequestOptions::default(),
        )
        .await
    }

    /// Versão de [`Self::resolve_sources_for_item`] com espelho/idioma.
    pub async fn resolve_sources_for_item_with_options(
        &self,
        provider_id: &str,
        item: MediaItem,
        preferred_provider: Option<&str>,
        options: &RequestOptions,
    ) -> Result<SourceResolution> {
        let preferred_mirror = options.mirror_id();
        let self_playable = self.provider_is_playable(provider_id, item.media_type);
        let catalog_is_video = item.media_type.is_video();

        let mut best_by_provider: HashMap<String, (i32, SourceCandidate)> = HashMap::new();
        let mut diagnostics: Vec<MirrorDiagnostic> = Vec::new();
        let mut all_mirrors_off = false;
        let action = if catalog_is_video { "streams" } else { "pages" };

        if self_playable {
            let mirror_state = action_mirror_state_for(
                provider_id,
                action,
                Some(item.media_type),
                preferred_mirror,
            );
            for diagnostic in &mirror_state.diagnostics {
                upsert_diagnostic(&mut diagnostics, diagnostic.clone());
            }
            if mirror_state.has_mirrors && mirror_state.enabled_mirror.is_none() {
                all_mirrors_off = true;
            } else {
                let candidate = self.make_source_candidate_with_mirror(
                    provider_id,
                    item.clone(),
                    preferred_mirror,
                );
                best_by_provider.insert(provider_id.to_owned(), (0, candidate));
            }
        }

        let mut search_ids: Vec<String> = Vec::new();
        let catalog_has_episodes = self
            .metadata
            .get(&item.provider_id)
            .is_some_and(|provider| provider.supports_episode_catalog());

        for candidate_id in self.provider_ids() {
            if candidate_id == provider_id && self_playable {
                continue;
            }
            if catalog_is_video {
                let Some(video) = self.video.get(&candidate_id) else {
                    continue;
                };
                if !video.supports(Some(item.media_type)) {
                    continue;
                }
                let mirror_state = action_mirror_state_for(
                    &candidate_id,
                    action,
                    Some(item.media_type),
                    preferred_mirror,
                );
                if let Some(mirror) = preferred_mirror {
                    if mirror != candidate_id
                        && !mirror_state
                            .diagnostics
                            .iter()
                            .any(|diagnostic| diagnostic.mirror_id == mirror)
                    {
                        continue;
                    }
                }
                for diagnostic in &mirror_state.diagnostics {
                    upsert_diagnostic(&mut diagnostics, diagnostic.clone());
                }
                if mirror_state.has_mirrors && mirror_state.enabled_mirror.is_none() {
                    all_mirrors_off = true;
                    continue;
                }
                let direct_possible = video.supports_direct_resolution(&item)
                    && (item.media_type == MediaType::Movie || catalog_has_episodes);
                if direct_possible {
                    let mut media = item.clone();
                    media.provider_id = candidate_id.clone();
                    media.id = direct_media_id(&item.provider_id, &item.id);
                    let candidate = self.make_source_candidate_with_mirror(
                        &candidate_id,
                        media,
                        preferred_mirror,
                    );
                    best_by_provider.insert(candidate_id, (0, candidate));
                } else {
                    search_ids.push(candidate_id);
                }
            } else {
                let Some(reading) = self.reading.get(&candidate_id) else {
                    continue;
                };
                if !reading.supports(Some(item.media_type)) {
                    continue;
                }
                let mirror_state = action_mirror_state_for(
                    &candidate_id,
                    action,
                    Some(item.media_type),
                    preferred_mirror,
                );
                if let Some(mirror) = preferred_mirror {
                    if mirror != candidate_id
                        && !mirror_state
                            .diagnostics
                            .iter()
                            .any(|diagnostic| diagnostic.mirror_id == mirror)
                    {
                        continue;
                    }
                }
                for diagnostic in &mirror_state.diagnostics {
                    upsert_diagnostic(&mut diagnostics, diagnostic.clone());
                }
                if mirror_state.has_mirrors && mirror_state.enabled_mirror.is_none() {
                    all_mirrors_off = true;
                    continue;
                }
                if reading.supports_direct_resolution(&item) {
                    let mut media = item.clone();
                    media.provider_id = candidate_id.clone();
                    media.id = direct_media_id(&item.provider_id, &item.id);
                    let candidate = self.make_source_candidate_with_mirror(
                        &candidate_id,
                        media,
                        preferred_mirror,
                    );
                    best_by_provider.insert(candidate_id, (0, candidate));
                } else {
                    search_ids.push(candidate_id);
                }
            }
        }

        let mut target_titles: Vec<String> = Vec::new();
        for raw in std::iter::once(item.title.as_str())
            .chain(item.alternative_titles.iter().map(String::as_str))
        {
            let trimmed = raw.trim();
            if !trimmed.is_empty()
                && !target_titles
                    .iter()
                    .any(|existing| existing.eq_ignore_ascii_case(trimmed))
            {
                target_titles.push(trimmed.to_owned());
            }
        }

        let mut queries = target_titles.clone();
        if let Some(year) = item.year {
            let with_year = format!("{} {}", item.title.trim(), year);
            if !queries
                .iter()
                .any(|query| query.eq_ignore_ascii_case(&with_year))
            {
                queries.push(with_year);
            }
        }

        if !search_ids.is_empty() && !queries.is_empty() {
            let search_results = join_all(queries.iter().map(|query| {
                let ids = search_ids.as_slice();
                let timeout = self.resolve_timeout;
                let search_options = options.clone();
                async move {
                    self.search_filtered_with_options_timeout(
                        query,
                        None,
                        Some(ids),
                        &search_options,
                        timeout,
                    )
                    .await
                }
            }))
            .await;

            for result in search_results {
                match result {
                    Ok(items) => {
                        for media in items {
                            if !search_ids.iter().any(|id| id == &media.provider_id) {
                                continue;
                            }
                            if self_playable && media.provider_id == provider_id {
                                continue;
                            }

                            let title_score = target_titles
                                .iter()
                                .map(|target| title_match_score(&media.title, target))
                                .min()
                                .unwrap_or(3) as i32;
                            let year_penalty = match (item.year, media.year) {
                                (Some(expected), Some(actual)) if expected != actual => 5,
                                _ => 0,
                            };
                            let media_type_penalty = if media.media_type == item.media_type {
                                0
                            } else {
                                10
                            };
                            let score = title_score + year_penalty + media_type_penalty;

                            let should_replace = best_by_provider
                                .get(&media.provider_id)
                                .is_none_or(|(best_score, _)| score < *best_score);
                            if should_replace {
                                let candidate_provider_id = media.provider_id.clone();
                                let mut candidate = self.make_source_candidate_with_mirror(
                                    &candidate_provider_id,
                                    media,
                                    preferred_mirror,
                                );
                                // Em buscas textuais, mostra o espelho que
                                // realmente respondeu quando ele também é
                                // compatível com a ação final (streams/páginas).
                                if let Some(origin) = diagnostics_for(
                                    &candidate_provider_id,
                                    "search",
                                    Some(item.media_type),
                                )
                                .into_iter()
                                .find(|diagnostic| {
                                    diagnostic.status == "ok"
                                        && preferred_mirror
                                            .is_none_or(|mirror| diagnostic.mirror_id == mirror)
                                }) {
                                    let supports_final_action = action_mirror_state_for(
                                        &candidate_provider_id,
                                        action,
                                        Some(item.media_type),
                                        preferred_mirror,
                                    )
                                    .diagnostics
                                    .iter()
                                    .any(|diagnostic| diagnostic.mirror_id == origin.mirror_id);
                                    if supports_final_action {
                                        candidate.mirror_id = Some(origin.mirror_id);
                                        candidate.mirror_name = Some(origin.mirror_name);
                                        candidate.validation_status = origin.validation_status;
                                    }
                                }
                                best_by_provider.insert(candidate_provider_id, (score, candidate));
                            }
                        }
                    }
                    Err(error) => {
                        tracing::warn!(
                            provider = %provider_id,
                            %error,
                            "falha ao buscar fontes reproduzíveis nos provedores ativos"
                        );
                    }
                }
            }
        }

        // Coleta o diagnóstico real das buscas textuais feitas nas extensões
        // (inclui espelhos ignorados por estarem OFF e falhas por timeout).
        for candidate_id in &search_ids {
            for diagnostic in diagnostics_for(candidate_id, "search", Some(item.media_type)) {
                upsert_diagnostic(&mut diagnostics, diagnostic);
            }
        }

        let preferred = preferred_provider
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let mut ranked: Vec<(i32, SourceCandidate)> = best_by_provider.into_values().collect();
        ranked.sort_by(|(left_score, left), (right_score, right)| {
            let left_preferred_mirror = preferred_mirror.is_some_and(|mirror| {
                left.mirror_id.as_deref() == Some(mirror) || left.provider_id == mirror
            });
            let right_preferred_mirror = preferred_mirror.is_some_and(|mirror| {
                right.mirror_id.as_deref() == Some(mirror) || right.provider_id == mirror
            });
            let left_preferred = preferred.is_some_and(|id| id == left.provider_id);
            let right_preferred = preferred.is_some_and(|id| id == right.provider_id);
            right_preferred_mirror
                .cmp(&left_preferred_mirror)
                .then_with(|| right_preferred.cmp(&left_preferred))
                .then_with(|| {
                    validation_rank(left.validation_status.as_deref())
                        .cmp(&validation_rank(right.validation_status.as_deref()))
                })
                .then_with(|| left_score.cmp(right_score))
                .then_with(|| left.provider_id.cmp(&right.provider_id))
        });

        // Propaga IDs canônicos/título/ano do catálogo para o runtime das
        // extensões que precisaram de busca textual, antes de episódios/streams.
        for (_, candidate) in &ranked {
            if search_ids.iter().any(|id| id == &candidate.provider_id) {
                self.merge_catalog_context_for(candidate, &item);
            }
        }

        let mut sources: Vec<SourceCandidate> =
            ranked.into_iter().map(|(_, candidate)| candidate).collect();
        if let Some(mirror) = preferred_mirror {
            let matching: Vec<SourceCandidate> = sources
                .iter()
                .filter(|candidate| {
                    candidate.mirror_id.as_deref() == Some(mirror)
                        || candidate.provider_id == mirror
                })
                .cloned()
                .collect();
            if !matching.is_empty() {
                sources = matching;
            }
        }
        let catalog_only = !self_playable;
        let has_ignored_off = diagnostics
            .iter()
            .any(|diagnostic| diagnostic.status == "ignored_off");
        let message = if sources.is_empty() {
            let kind_label = if item.media_type.is_video() {
                "reprodução (stream)"
            } else {
                "leitura (reader)"
            };
            let suffix = if all_mirrors_off || has_ignored_off {
                " Há espelhos desativados (OFF) nas Extensões — reative ao menos um para consultar esta fonte."
            } else {
                ""
            };
            let detail = match item.media_type {
                MediaType::Anime => format!(
                    "“{}” foi encontrado no catálogo \"{}\" como anime (não mangá) e nenhum provedor de stream ativo para anime encontrou uma correspondência. Para assistir ao anime, instale ou ative um provedor de vídeo compatível em Extensões. Se você procura a versão em mangá/manhwa, abra o resultado de leitura correspondente.{}",
                    item.title, provider_id, suffix
                ),
                MediaType::Manga | MediaType::Manhwa => format!(
                    "“{}” foi encontrado como {} (leitura) no catálogo \"{}\" e nenhum provedor de leitura ativo encontrou uma correspondência. Ative a extensão de mangá/manhwa (Mangapill/WeebCentral) em Extensões para ler.{}",
                    item.title,
                    if item.media_type == MediaType::Manhwa {
                        "manhwa"
                    } else {
                        "mangá"
                    },
                    provider_id,
                    suffix
                ),
                _ => format!(
                    "“{}” foi encontrado apenas no catálogo \"{}\" e nenhum provedor de {} ativo encontrou uma correspondência. Instale ou habilite um plugin de {} compatível.{}",
                    item.title, provider_id, kind_label, kind_label, suffix
                ),
            };
            Some(detail)
        } else {
            None
        };

        Ok(SourceResolution {
            item,
            catalog_only,
            sources,
            message,
            diagnostics,
        })
    }

    fn make_source_candidate_with_mirror(
        &self,
        provider_id: &str,
        media: MediaItem,
        preferred_mirror: Option<&str>,
    ) -> SourceCandidate {
        let info = self.provider_info(provider_id);
        let action = if media.media_type.is_video() {
            "streams"
        } else {
            "pages"
        };
        let mirror_state = action_mirror_state_for(
            provider_id,
            action,
            Some(media.media_type),
            preferred_mirror,
        );
        let (mirror_id, mirror_name, validation_status) = match mirror_state.enabled_mirror {
            Some((id, name, status)) => (Some(id), Some(name), Some(status)),
            None => (
                None,
                None,
                if self.external.contains(provider_id) {
                    None
                } else {
                    // Provedor nativo disponível é tratado como confiável
                    // (validado) para não ficar atrás de espelhos pendentes.
                    Some("validated".to_owned())
                },
            ),
        };
        SourceCandidate {
            provider_id: provider_id.to_owned(),
            provider_name: info
                .as_ref()
                .map(|info| info.name.clone())
                .unwrap_or_else(|| provider_id.to_owned()),
            capabilities: info.map(|info| info.capabilities).unwrap_or_default(),
            mirror_id,
            mirror_name,
            validation_status,
            media,
        }
    }

    fn merge_catalog_context_for(&self, candidate: &SourceCandidate, catalog_item: &MediaItem) {
        if catalog_item.media_type.is_video() {
            if let Some(video) = self.video.get(&candidate.provider_id) {
                video.merge_catalog_context(&candidate.media.id, catalog_item);
            }
        } else if let Some(reading) = self.reading.get(&candidate.provider_id) {
            reading.merge_catalog_context(&candidate.media.id, catalog_item);
        }
    }

    fn provider_is_playable(&self, provider_id: &str, media_type: MediaType) -> bool {
        if media_type.is_video() {
            self.video
                .get(provider_id)
                .is_some_and(|provider| provider.supports(Some(media_type)))
        } else {
            self.reading
                .get(provider_id)
                .is_some_and(|provider| provider.supports(Some(media_type)))
        }
    }

    fn video_provider(&self, provider_id: &str) -> Result<Arc<dyn VideoProvider>> {
        self.video.get(provider_id).cloned().ok_or_else(|| {
            MythraError::ProviderNotFound(format!(
                "provedor de vídeo '{provider_id}' não está registrado"
            ))
        })
    }

    fn reading_provider(&self, provider_id: &str) -> Result<Arc<dyn ReadingProvider>> {
        self.reading.get(provider_id).cloned().ok_or_else(|| {
            MythraError::ProviderNotFound(format!(
                "provedor de leitura '{provider_id}' não está registrado"
            ))
        })
    }
}

fn with_cache_and_timeout<'a>(
    provider_id: String,
    query_key: String,
    media_type: Option<MediaType>,
    options: RequestOptions,
    cache: Arc<Mutex<SearchCache>>,
    timeout_duration: Duration,
    future: ProviderFuture<'a>,
) -> ProviderFuture<'a> {
    async move {
        let key = SearchCacheKey {
            query: query_key,
            media_type,
            provider_id: provider_id.clone(),
            mirror: options.mirror,
            language: options
                .language
                .as_deref()
                .and_then(normalize_language_code),
        };
        if let Some(cached) = cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
        {
            return Ok(cached);
        }

        let result = match tokio::time::timeout(timeout_duration, future).await {
            Ok(result) => result,
            Err(_) => Err(MythraError::Upstream(format!(
                "provedor '{}' excedeu o timeout de {} ms",
                provider_id,
                timeout_duration.as_millis()
            ))),
        };

        if let Ok(items) = &result {
            cache
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(key, items.clone());
        }
        result
    }
    .boxed()
}

fn normalize_title(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric() || character.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn title_match_score(candidate: &str, target: &str) -> u8 {
    let candidate = normalize_title(candidate);
    let target = normalize_title(target);
    if candidate.is_empty() || target.is_empty() {
        return 3;
    }
    if candidate == target {
        0
    } else if candidate.starts_with(&target) || target.starts_with(&candidate) {
        1
    } else if candidate.contains(&target) || target.contains(&candidate) {
        2
    } else {
        3
    }
}

fn direct_media_id(catalog_provider: &str, catalog_id: &str) -> String {
    format!("{DIRECT_MEDIA_PREFIX}{catalog_provider}:{catalog_id}")
}

fn parse_direct_media_id(id: &str) -> Option<(String, String)> {
    let rest = id.trim().strip_prefix(DIRECT_MEDIA_PREFIX)?;
    let (provider, catalog_id) = rest.split_once(':')?;
    if provider.is_empty() || catalog_id.trim().is_empty() {
        return None;
    }
    Some((provider.to_owned(), catalog_id.to_owned()))
}

fn format_episode_number(value: f32) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value}")
    }
}

fn direct_movie_unit_id(catalog_provider: &str, catalog_id: &str) -> String {
    format!("{DIRECT_UNIT_PREFIX}{catalog_provider}::{catalog_id}::movie")
}

fn direct_episode_unit_id(
    catalog_provider: &str,
    catalog_id: &str,
    season: u32,
    number: f32,
) -> String {
    format!(
        "{DIRECT_UNIT_PREFIX}{catalog_provider}::{catalog_id}::S{season:02}::E{}",
        format_episode_number(number)
    )
}

struct DirectUnitRef {
    catalog_provider: String,
    catalog_id: String,
    season: Option<u32>,
    episode: Option<f32>,
}

fn parse_direct_unit_id(id: &str) -> Option<DirectUnitRef> {
    let rest = id.trim().strip_prefix(DIRECT_UNIT_PREFIX)?;
    let parts: Vec<&str> = rest.split("::").collect();
    if parts.len() < 3 {
        return None;
    }
    let catalog_provider = parts[0].trim();
    let catalog_id = parts[1].trim();
    if catalog_provider.is_empty() || catalog_id.is_empty() {
        return None;
    }
    let (season, episode) = if parts.len() == 3 && parts[2] == "movie" {
        (Some(1), Some(1.0))
    } else if parts.len() >= 4 && parts[2].starts_with('S') && parts[3].starts_with('E') {
        let season = parts[2][1..].parse::<u32>().ok()?;
        let episode = parts[3][1..].parse::<f32>().ok()?;
        (Some(season), Some(episode))
    } else {
        return None;
    };
    Some(DirectUnitRef {
        catalog_provider: catalog_provider.to_owned(),
        catalog_id: catalog_id.to_owned(),
        season,
        episode,
    })
}

fn merge_missing_metadata(target: &mut MediaItem, source: MediaItem) {
    for (key, value) in source.external_ids {
        target.external_ids.entry(key).or_insert(value);
    }
    if target.tmdb_id.is_none() {
        target.tmdb_id = source.tmdb_id;
    }
    if target.imdb_id.is_none() {
        target.imdb_id = source.imdb_id;
    }
    if target.anilist_id.is_none() {
        target.anilist_id = source.anilist_id;
    }
    if target.synopsis.is_none() {
        target.synopsis = source.synopsis;
    }
    if target.poster_url.is_none() {
        target.poster_url = source.poster_url;
    }
    if target.banner_url.is_none() {
        target.banner_url = source.banner_url;
    }
    if target.year.is_none() {
        target.year = source.year;
    }
    if target.rating.is_none() {
        target.rating = source.rating;
    }
    for alternative in source.alternative_titles {
        if !target
            .alternative_titles
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&alternative))
        {
            target.alternative_titles.push(alternative);
        }
    }
    target.normalize_canonical_ids();
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn item(provider_id: &str, id: &str, media_type: MediaType) -> MediaItem {
        MediaItem {
            id: id.to_owned(),
            external_ids: HashMap::new(),
            tmdb_id: None,
            imdb_id: None,
            anilist_id: None,
            title: id.to_owned(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: Vec::new(),
            year: None,
            rating: None,
            language: None,
            cache_warning: None,
            media_type,
            provider_id: provider_id.to_owned(),
        }
    }

    struct FailingMetadata;

    #[async_trait]
    impl MetadataProvider for FailingMetadata {
        fn id(&self) -> &str {
            "broken"
        }

        fn name(&self) -> &str {
            "Broken Metadata"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            media_type.is_none_or(|value| value == MediaType::Movie)
        }

        async fn search(
            &self,
            _query: &str,
            _media_type: Option<MediaType>,
        ) -> Result<Vec<MediaItem>> {
            Err(MythraError::Upstream("offline".into()))
        }

        async fn get_details(&self, _id: &str) -> Result<MediaItem> {
            Err(MythraError::Upstream("offline".into()))
        }
    }

    struct WorkingMetadata;

    #[async_trait]
    impl MetadataProvider for WorkingMetadata {
        fn id(&self) -> &str {
            "good"
        }

        fn name(&self) -> &str {
            "Good Metadata"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            media_type.is_none_or(|value| value == MediaType::Movie)
        }

        async fn search(
            &self,
            _query: &str,
            media_type: Option<MediaType>,
        ) -> Result<Vec<MediaItem>> {
            Ok(vec![item(
                "good",
                "m1",
                media_type.unwrap_or(MediaType::Movie),
            )])
        }

        async fn get_details(&self, id: &str) -> Result<MediaItem> {
            Ok(item("good", id, MediaType::Movie))
        }
    }

    struct SlowMetadata;

    #[async_trait]
    impl MetadataProvider for SlowMetadata {
        fn id(&self) -> &str {
            "slow"
        }

        fn name(&self) -> &str {
            "Slow Metadata"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            media_type.is_none_or(|value| value == MediaType::Movie)
        }

        async fn search(
            &self,
            _query: &str,
            _media_type: Option<MediaType>,
        ) -> Result<Vec<MediaItem>> {
            tokio::time::sleep(Duration::from_secs(2)).await;
            Ok(vec![item("slow", "late", MediaType::Movie)])
        }

        async fn get_details(&self, _id: &str) -> Result<MediaItem> {
            Err(MythraError::Upstream("slow".into()))
        }
    }

    struct CountingMetadata {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl MetadataProvider for CountingMetadata {
        fn id(&self) -> &str {
            "counted"
        }

        fn name(&self) -> &str {
            "Counted Metadata"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            media_type.is_none_or(|value| value == MediaType::Movie)
        }

        async fn search(
            &self,
            _query: &str,
            _media_type: Option<MediaType>,
        ) -> Result<Vec<MediaItem>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(vec![item("counted", "c1", MediaType::Movie)])
        }

        async fn get_details(&self, id: &str) -> Result<MediaItem> {
            Ok(item("counted", id, MediaType::Movie))
        }
    }

    struct CatalogAnimeProvider;

    #[async_trait]
    impl MetadataProvider for CatalogAnimeProvider {
        fn id(&self) -> &str {
            "anilist"
        }

        fn name(&self) -> &str {
            "AniList"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            media_type.is_none_or(|value| value == MediaType::Anime)
        }

        async fn search(
            &self,
            query: &str,
            media_type: Option<MediaType>,
        ) -> Result<Vec<MediaItem>> {
            if query.to_ascii_lowercase().contains("frieren") {
                Ok(vec![self_playable_item(
                    media_type.unwrap_or(MediaType::Anime),
                )])
            } else {
                Ok(Vec::new())
            }
        }

        async fn get_details(&self, _id: &str) -> Result<MediaItem> {
            Ok(self_playable_item(MediaType::Anime))
        }
    }

    fn self_playable_item(media_type: MediaType) -> MediaItem {
        MediaItem {
            id: "anilist:1".into(),
            external_ids: HashMap::from([
                ("anilist".to_owned(), "1".to_owned()),
                ("anilist_id".to_owned(), "1".to_owned()),
            ]),
            tmdb_id: None,
            imdb_id: None,
            anilist_id: Some("1".into()),
            title: "Frieren: Beyond Journey's End".into(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: vec!["Sousou no Frieren".into()],
            year: Some(2023),
            rating: None,
            language: None,
            cache_warning: None,
            media_type,
            provider_id: "anilist".into(),
        }
    }

    struct MockVideoProvider {
        id: &'static str,
        name: &'static str,
        media_type: MediaType,
        title: &'static str,
    }

    #[async_trait]
    impl VideoProvider for MockVideoProvider {
        fn id(&self) -> &str {
            self.id
        }

        fn name(&self) -> &str {
            self.name
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            media_type.is_none_or(|value| value == self.media_type)
        }

        async fn search(&self, _query: &str) -> Result<Vec<MediaItem>> {
            Ok(vec![MediaItem {
                id: format!("{}:1", self.id),
                external_ids: HashMap::new(),
                tmdb_id: None,
                imdb_id: None,
                anilist_id: None,
                title: self.title.to_owned(),
                synopsis: None,
                poster_url: None,
                banner_url: None,
                alternative_titles: Vec::new(),
                year: Some(2023),
                rating: None,
                language: None,
                cache_warning: None,
                media_type: self.media_type,
                provider_id: self.id.to_owned(),
            }])
        }

        async fn get_episodes(&self, _media_id: &str) -> Result<Vec<ContentUnit>> {
            Ok(Vec::new())
        }

        async fn get_streams(&self, _episode_id: &str) -> Result<Vec<StreamSource>> {
            Ok(Vec::new())
        }

        async fn get_details(&self, media_id: &str) -> Result<MediaItem> {
            Ok(item(self.id, media_id, self.media_type))
        }
    }

    struct LanguageMetadata;

    #[async_trait]
    impl MetadataProvider for LanguageMetadata {
        fn id(&self) -> &str {
            "languages"
        }

        fn name(&self) -> &str {
            "Languages"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            media_type.is_none_or(|value| value == MediaType::Book)
        }

        async fn search(
            &self,
            _query: &str,
            _media_type: Option<MediaType>,
        ) -> Result<Vec<MediaItem>> {
            let mut english = item("languages", "en-book", MediaType::Book);
            english.language = Some("en".into());
            let mut portuguese = item("languages", "pt-book", MediaType::Book);
            portuguese.language = Some("pt-BR".into());
            Ok(vec![english, portuguese])
        }

        async fn get_details(&self, id: &str) -> Result<MediaItem> {
            Ok(item("languages", id, MediaType::Book))
        }
    }

    #[tokio::test]
    async fn search_prioritizes_selected_language_and_separates_cache_by_language() {
        let mut registry = ProviderRegistry::new();
        registry.register_metadata(Arc::new(LanguageMetadata));

        let default_items = registry
            .search_filtered("dom", Some(MediaType::Book), None)
            .await
            .unwrap();
        assert_eq!(
            default_items
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["en-book", "pt-book"]
        );

        let pt_items = registry
            .search_filtered_with_options(
                "dom",
                Some(MediaType::Book),
                None,
                &RequestOptions::new(None, Some("pt-BR")),
            )
            .await
            .unwrap();
        assert_eq!(
            pt_items
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["pt-book", "en-book"]
        );

        // O cache não reutiliza a ordenação de outro idioma.
        let en_items = registry
            .search_filtered_with_options(
                "dom",
                Some(MediaType::Book),
                None,
                &RequestOptions::new(None, Some("en")),
            )
            .await
            .unwrap();
        assert_eq!(
            en_items
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["en-book", "pt-book"]
        );
    }

    #[tokio::test]
    async fn search_aggregates_dedups_and_survives_partial_failure() {
        let mut registry = ProviderRegistry::new();
        registry.register_metadata(Arc::new(FailingMetadata));
        registry.register_metadata(Arc::new(WorkingMetadata));
        registry.register_video(Arc::new(MockVideoProvider {
            id: "mock-stream",
            name: "Mock Streams",
            media_type: MediaType::Movie,
            title: "mock-stream",
        }));

        // Busca global é Catalog-First: consulta apenas provedores de catálogo
        // (metadata), sem disparar o provedor de vídeo mock.
        let items = registry
            .search("anything", Some(MediaType::Movie))
            .await
            .unwrap();
        let ids: Vec<_> = items.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, vec!["m1"]);

        let series = registry
            .search("anything", Some(MediaType::Series))
            .await
            .unwrap();
        assert!(series.is_empty());

        let details = registry.get_details("mock-stream", "d1").await.unwrap();
        assert_eq!(details.id, "d1");
        assert!(matches!(
            registry.get_details("missing", "x").await,
            Err(MythraError::ProviderNotFound(_))
        ));
    }

    #[tokio::test]
    async fn search_returns_error_only_when_every_provider_fails() {
        let mut registry = ProviderRegistry::new();
        registry.register_metadata(Arc::new(FailingMetadata));

        assert!(matches!(
            registry.search("anything", Some(MediaType::Movie)).await,
            Err(MythraError::Upstream(_))
        ));
        // Nenhum provedor compatível consultado => lista vazia, sem erro.
        assert!(registry
            .search("anything", Some(MediaType::Book))
            .await
            .unwrap()
            .is_empty());
        assert!(matches!(
            registry.search("   ", None).await,
            Err(MythraError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn provider_timeout_does_not_block_fast_providers() {
        let mut registry = ProviderRegistry::new().with_search_timeout(Duration::from_millis(80));
        registry.register_metadata(Arc::new(SlowMetadata));
        registry.register_metadata(Arc::new(WorkingMetadata));

        let started = Instant::now();
        let items = registry
            .search("anything", Some(MediaType::Movie))
            .await
            .unwrap();
        let elapsed = started.elapsed();

        assert_eq!(
            items
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            vec!["m1"]
        );
        assert!(
            elapsed < Duration::from_millis(800),
            "busca demorou {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn provider_filter_restricts_search_and_cache_serves_repeats() {
        let calls = Arc::new(AtomicUsize::new(0));
        let mut registry = ProviderRegistry::new();
        registry.register_metadata(Arc::new(CountingMetadata {
            calls: Arc::clone(&calls),
        }));
        registry.register_metadata(Arc::new(WorkingMetadata));

        let only_good = registry
            .search_filtered(
                "anything",
                Some(MediaType::Movie),
                Some(&["good".to_owned()]),
            )
            .await
            .unwrap();
        assert_eq!(only_good.len(), 1);
        assert_eq!(only_good[0].provider_id, "good");
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let unknown = registry
            .search_filtered(
                "anything",
                Some(MediaType::Movie),
                Some(&["missing".to_owned()]),
            )
            .await
            .unwrap();
        assert!(unknown.is_empty());

        let first = registry
            .search_filtered(
                "anything",
                Some(MediaType::Movie),
                Some(&["counted".to_owned()]),
            )
            .await
            .unwrap();
        assert_eq!(first.len(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let started = Instant::now();
        let second = registry
            .search_filtered(
                "anything",
                Some(MediaType::Movie),
                Some(&["counted".to_owned()]),
            )
            .await
            .unwrap();
        assert_eq!(second, first);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn catalog_only_provider_never_returns_direct_streams() {
        let mut registry = ProviderRegistry::new();
        registry.register_metadata(Arc::new(CatalogAnimeProvider));

        let info = registry.provider_info("anilist").unwrap();
        assert_eq!(info.capabilities, vec![ProviderCapability::Catalog]);
        assert!(!info.capabilities.contains(&ProviderCapability::Stream));
        let catalog = registry.catalog();
        assert_eq!(catalog.providers.len(), 1);
        assert_eq!(catalog.providers[0].id, "anilist");
        assert_eq!(catalog.providers[0].media_types, vec![MediaType::Anime]);
        assert_eq!(
            catalog.providers[0].capabilities,
            vec![ProviderCapability::Catalog]
        );

        let resolution = registry
            .resolve_sources("anilist", "anilist:1", None)
            .await
            .unwrap();
        assert!(resolution.catalog_only);
        assert!(resolution.sources.is_empty());
        assert!(resolution
            .message
            .as_deref()
            .is_some_and(|message| message.contains("catálogo")));
        assert!(matches!(
            registry.get_streams("anilist", "anilist:1").await,
            Err(MythraError::ProviderNotFound(_))
        ));
    }

    #[tokio::test]
    async fn catalog_item_resolves_sources_through_stream_providers_and_prefers_selected() {
        let mut registry = ProviderRegistry::new().with_search_timeout(Duration::from_millis(500));
        registry.register_metadata(Arc::new(CatalogAnimeProvider));
        registry.register_video(Arc::new(MockVideoProvider {
            id: "zeta",
            name: "Zeta Streams",
            media_type: MediaType::Anime,
            title: "Sousou no Frieren",
        }));
        registry.register_video(Arc::new(MockVideoProvider {
            id: "alpha",
            name: "Alpha Streams",
            media_type: MediaType::Anime,
            title: "Frieren: Beyond Journey's End",
        }));

        let resolution = registry
            .resolve_sources("anilist", "anilist:1", None)
            .await
            .unwrap();
        assert!(resolution.catalog_only);
        assert_eq!(resolution.sources.len(), 2);
        assert!(resolution
            .sources
            .iter()
            .all(|source| source.provider_id != "anilist"));
        assert_eq!(
            resolution.sources[0].media.provider_id,
            resolution.sources[0].provider_id
        );

        let preferred = registry
            .resolve_sources("anilist", "anilist:1", Some("zeta"))
            .await
            .unwrap();
        assert_eq!(preferred.sources[0].provider_id, "zeta");
        assert_eq!(preferred.sources[0].media.id, "zeta:1");
        assert_eq!(preferred.sources[0].provider_name, "Zeta Streams");
    }

    struct SoloLevelingCatalog;

    #[async_trait]
    impl MetadataProvider for SoloLevelingCatalog {
        fn id(&self) -> &str {
            "anilist"
        }

        fn name(&self) -> &str {
            "AniList"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            matches!(
                media_type,
                None | Some(MediaType::Anime) | Some(MediaType::Manga)
            )
        }

        async fn search(
            &self,
            query: &str,
            media_type: Option<MediaType>,
        ) -> Result<Vec<MediaItem>> {
            if !query.to_ascii_lowercase().contains("solo leveling") {
                return Ok(Vec::new());
            }
            let kind = match media_type {
                Some(MediaType::Anime) => MediaType::Anime,
                _ => MediaType::Manga,
            };
            Ok(vec![MediaItem {
                id: if kind == MediaType::Anime {
                    "anilist:1".into()
                } else {
                    "anilist:30002".into()
                },
                external_ids: HashMap::from([("anilist".to_owned(), "30002".to_owned())]),
                tmdb_id: None,
                imdb_id: None,
                anilist_id: Some("30002".into()),
                title: "Solo Leveling".into(),
                synopsis: None,
                poster_url: None,
                banner_url: None,
                alternative_titles: vec!["Solo Leveling".into()],
                year: Some(2024),
                rating: None,
                language: None,
                cache_warning: None,
                media_type: kind,
                provider_id: "anilist".into(),
            }])
        }

        async fn get_details(&self, id: &str) -> Result<MediaItem> {
            let anime = id.ends_with(":1");
            Ok(MediaItem {
                id: id.to_owned(),
                external_ids: HashMap::new(),
                tmdb_id: None,
                imdb_id: None,
                anilist_id: Some(id.trim_start_matches("anilist:").to_owned()),
                title: "Solo Leveling".into(),
                synopsis: None,
                poster_url: None,
                banner_url: None,
                alternative_titles: vec!["Solo Leveling".into()],
                year: Some(2024),
                rating: None,
                language: None,
                cache_warning: None,
                media_type: if anime {
                    MediaType::Anime
                } else {
                    MediaType::Manga
                },
                provider_id: "anilist".into(),
            })
        }
    }

    struct MockReadingProvider;

    #[async_trait]
    impl ReadingProvider for MockReadingProvider {
        fn id(&self) -> &str {
            "niche-manga-manhwa"
        }

        fn name(&self) -> &str {
            "Mangá & Manhwa"
        }

        fn supports(&self, media_type: Option<MediaType>) -> bool {
            matches!(
                media_type,
                None | Some(MediaType::Manga) | Some(MediaType::Manhwa)
            )
        }

        async fn search(&self, _query: &str) -> Result<Vec<MediaItem>> {
            Ok(vec![MediaItem {
                id: "mangapill:solo-leveling".into(),
                external_ids: HashMap::new(),
                tmdb_id: None,
                imdb_id: None,
                anilist_id: None,
                title: "Solo Leveling".into(),
                synopsis: None,
                poster_url: None,
                banner_url: None,
                alternative_titles: Vec::new(),
                year: Some(2024),
                rating: None,
                language: None,
                cache_warning: None,
                media_type: MediaType::Manga,
                provider_id: "niche-manga-manhwa".into(),
            }])
        }

        async fn get_chapters(&self, _media_id: &str) -> Result<Vec<ContentUnit>> {
            Ok(Vec::new())
        }

        async fn get_pages(&self, _chapter_id: &str) -> Result<Vec<PageSource>> {
            Ok(Vec::new())
        }
    }

    #[tokio::test]
    async fn solo_leveling_manga_from_anilist_routes_to_reading_plugin_not_video() {
        let mut registry = ProviderRegistry::new().with_search_timeout(Duration::from_millis(500));
        registry.register_metadata(Arc::new(SoloLevelingCatalog));
        registry.register_reading(Arc::new(MockReadingProvider));
        registry.register_video(Arc::new(MockVideoProvider {
            id: "wrong-video",
            name: "Wrong Video",
            media_type: MediaType::Manga,
            title: "Solo Leveling",
        }));

        let resolution = registry
            .resolve_sources("anilist", "anilist:30002", None)
            .await
            .unwrap();
        assert_eq!(resolution.item.media_type, MediaType::Manga);
        assert_eq!(resolution.sources.len(), 1);
        assert_eq!(resolution.sources[0].provider_id, "niche-manga-manhwa");
        assert!(resolution
            .sources
            .iter()
            .all(|source| source.provider_id != "wrong-video"));

        // Anime sem provedor de stream: mensagem diferencia anime de mangá e
        // orienta abrir a leitura ou ativar provedores em Extensões.
        let mut anime_only = ProviderRegistry::new();
        anime_only.register_metadata(Arc::new(SoloLevelingCatalog));
        let anime_resolution = anime_only
            .resolve_sources("anilist", "anilist:1", None)
            .await
            .unwrap();
        assert_eq!(anime_resolution.item.media_type, MediaType::Anime);
        assert!(anime_resolution.sources.is_empty());
        let message = anime_resolution.message.as_deref().unwrap_or_default();
        assert!(message.contains("anime"), "{message}");
        assert!(message.contains("mangá"), "{message}");
        assert!(message.contains("Extensões"), "{message}");
    }
}
