//! Contratos extensíveis de provedores do Mythra.
//!
//! Qualquer fonte legítima de metadados ou vídeo pode ser adicionada
//! implementando uma destas traits e registrando o adaptador no
//! [`crate::ProviderRegistry`].

use async_trait::async_trait;

use crate::error::{MythraError, Result};
use crate::models::{ContentUnit, MediaItem, MediaType, StreamSource};

/// Opções opcionais de uma chamada de provedor: espelho preferido, idioma e
/// paginação da busca/catálogo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestOptions {
    /// Espelho/sub-provedor escolhido manualmente (ex.: `vidlink`, `kairou`).
    pub mirror: Option<String>,
    /// Idioma preferido (`pt-BR`, `en`, `es`, `ja`).
    pub language: Option<String>,
    /// Modo diagnóstico completo: consulta todos os espelhos habilitados até o
    /// fim, sem retorno antecipado/early-exit, cooldown ou cancelamento.
    pub include_all_mirrors: bool,
    /// Página solicitada (base 1) para buscas/catálogos paginados.
    pub page: usize,
    /// Itens desejados por página (quando o provedor aceita tamanho custom).
    pub per_page: Option<usize>,
    /// Gênero normalizado (ex.: `Terror`, `Ação`) para catálogos paginados.
    pub genre: Option<String>,
    /// Modo TV: bloqueia Torrentio e streams torrent/magnet na resolução.
    pub tv_mode: bool,
    /// Identificador opcional da requisição para isolar diagnósticos concorrentes.
    pub request_id: Option<String>,
}

impl Default for RequestOptions {
    fn default() -> Self {
        Self {
            mirror: None,
            language: None,
            include_all_mirrors: false,
            page: 1,
            per_page: None,
            genre: None,
            tv_mode: false,
            request_id: None,
        }
    }
}

impl RequestOptions {
    pub fn new(mirror: Option<&str>, language: Option<&str>) -> Self {
        Self {
            mirror: mirror
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            language: language
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned),
            include_all_mirrors: false,
            page: 1,
            per_page: None,
            genre: None,
            tv_mode: false,
            request_id: None,
        }
    }

    pub fn with_include_all_mirrors(mut self, include_all_mirrors: bool) -> Self {
        self.include_all_mirrors = include_all_mirrors;
        self
    }

    pub fn with_page(mut self, page: usize) -> Self {
        self.page = page.max(1);
        self
    }

    pub fn with_per_page(mut self, per_page: Option<usize>) -> Self {
        self.per_page = per_page.filter(|value| *value > 0);
        self
    }

    pub fn with_genre(mut self, genre: &str) -> Self {
        self.genre = Some(genre.trim().to_owned()).filter(|value| !value.is_empty());
        self
    }

    pub fn genre(&self) -> Option<&str> {
        self.genre.as_deref()
    }

    pub fn with_tv_mode(mut self, tv_mode: bool) -> Self {
        self.tv_mode = tv_mode;
        self
    }

    pub fn tv_mode(&self) -> bool {
        self.tv_mode
    }

    pub fn with_request_id(mut self, request_id: impl Into<String>) -> Self {
        let trimmed = request_id.into().trim().to_owned();
        if !trimmed.is_empty() {
            self.request_id = Some(trimmed);
        }
        self
    }

    pub fn request_id(&self) -> Option<&str> {
        self.request_id.as_deref()
    }

    pub fn include_all_mirrors(&self) -> bool {
        self.include_all_mirrors
    }

    pub fn page(&self) -> usize {
        self.page.max(1)
    }

    pub fn per_page(&self) -> Option<usize> {
        self.per_page
    }

    pub fn mirror_id(&self) -> Option<&str> {
        self.mirror.as_deref()
    }

    pub fn language_code(&self) -> Option<&str> {
        self.language.as_deref()
    }
}

/// Contexto de uma unidade resolvida diretamente por IDs canônicos de catálogo
/// (`tmdb_id`, `imdb_id`, `anilist_id`) sem busca textual na extensão.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DirectUnitContext {
    /// ID da unidade no provedor de catálogo (ex.: `tmdb:tv:1399:S1E2`).
    pub unit_id: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<f32>,
    pub title: Option<String>,
}

/// Fonte de metadados (catálogo, sinopse, pôster, banner).
///
/// Implementações típicas: Cinemeta (filmes/séries), TMDB, AniList e
/// provedores externos de metadados.
#[async_trait]
pub trait MetadataProvider: Send + Sync {
    /// Identificador curto e estável usado em URLs (ex.: `cinemeta`).
    fn id(&self) -> &str;

    /// Nome legível para exibição na interface.
    fn name(&self) -> &str;

    /// Informa se o provedor atende ao filtro de tipo solicitado.
    ///
    /// `None` significa "todos os tipos"; o padrão é aceitar tudo.
    fn supports(&self, _media_type: Option<MediaType>) -> bool {
        true
    }

    /// Busca itens cujo título corresponda à consulta.
    ///
    /// `media_type = None` permite retornar mais de um tipo (ex.: filmes e
    /// séries). Provedores que não suportam o tipo devem retornar
    /// [`MythraError::UnsupportedMediaType`].
    async fn search(&self, query: &str, media_type: Option<MediaType>) -> Result<Vec<MediaItem>>;

    /// Busca com opções explícitas (espelho/idioma/paginação). Implementações
    /// dinâmicas sobrescrevem; provedores nativos simplesmente ignoram as opções
    /// extras.
    async fn search_with_options(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        _options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.search(query, media_type).await
    }

    /// Lista títulos populares/em alta no catálogo para o tipo informado.
    ///
    /// `page` é base 1. Provedores sem catálogo de destaque retornam
    /// [`MythraError::UnsupportedMediaType`]; o registro ignora esses erros
    /// quando agrega provedores.
    async fn discover(&self, media_type: MediaType, page: usize) -> Result<Vec<MediaItem>> {
        let _ = (media_type, page);
        Err(MythraError::UnsupportedMediaType(format!(
            "o provedor '{}' não oferece catálogo em destaque",
            self.id()
        )))
    }

    /// Informa se o provedor aplica filtro de gênero nativamente no catálogo
    /// (`discover_with_options`). Provedores sem suporte são filtrados
    /// localmente pelo registro após buscar a página do catálogo geral.
    fn supports_genre_discover(&self) -> bool {
        false
    }

    /// Lista itens do catálogo respeitando paginação e filtro de gênero.
    async fn discover_with_options(
        &self,
        media_type: MediaType,
        page: usize,
        _options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.discover(media_type, page).await
    }

    /// Obtém os detalhes completos de um item pelo ID opaco do provedor.
    async fn get_details(&self, id: &str) -> Result<MediaItem>;

    /// `true` quando o provedor de catálogo consegue listar episódios reais
    /// de uma série (ex.: TMDB). Usado para sustentar a resolução direta por
    /// IDs de extensões de stream sem busca textual.
    fn supports_episode_catalog(&self) -> bool {
        false
    }

    /// Lista episódios reais de uma série do catálogo.
    async fn get_episodes(&self, _media_id: &str) -> Result<Vec<ContentUnit>> {
        Err(MythraError::UnsupportedMediaType(format!(
            "o provedor de catálogo '{}' não expõe episódios",
            self.id()
        )))
    }
}

/// Fonte de streams de vídeo (filmes, séries, animes).
///
/// O provedor devolve URLs e headers; o cliente Mythra decide se passa pelo
/// [`crate::proxy`] para contornar CORS e reescrever HLS.
#[async_trait]
pub trait VideoProvider: Send + Sync {
    /// Identificador curto e estável usado em URLs.
    fn id(&self) -> &str;

    /// Nome legível para exibição.
    fn name(&self) -> &str;

    /// Informa se o provedor atende ao filtro de tipo solicitado.
    fn supports(&self, _media_type: Option<MediaType>) -> bool {
        true
    }

    /// Busca títulos disponíveis diretamente neste provedor de vídeo.
    async fn search(&self, query: &str) -> Result<Vec<MediaItem>>;

    /// Busca com opções explícitas (espelho/idioma).
    async fn search_with_options(
        &self,
        query: &str,
        _options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.search(query).await
    }

    /// Lista os episódios (ou o filme, como unidade única) de uma mídia.
    async fn get_episodes(&self, media_id: &str) -> Result<Vec<ContentUnit>>;

    /// Lista as fontes reproduzíveis de um episódio.
    async fn get_streams(&self, episode_id: &str) -> Result<Vec<StreamSource>>;

    /// Lista as fontes usando um espelho preferido opcional.
    async fn get_streams_with_options(
        &self,
        episode_id: &str,
        _options: &RequestOptions,
    ) -> Result<Vec<StreamSource>> {
        self.get_streams(episode_id).await
    }

    /// Detalhes opcionais de um item que existe apenas neste provedor de vídeo.
    ///
    /// O padrão informa que o provedor não expõe metadados próprios; plugins
    /// declarativos podem sobrescrever para fechar o fluxo busca → detalhes →
    /// episódios → streams.
    async fn get_details(&self, media_id: &str) -> Result<MediaItem> {
        Err(MythraError::UnsupportedMediaType(format!(
            "o provedor de vídeo '{}' não expõe detalhes para '{media_id}'",
            self.id()
        )))
    }

    /// `true` quando o provedor consegue resolver streams diretamente a partir
    /// de IDs canônicos de catálogo (ex.: templates com `{tmdb_id}`/`{imdb_id}`)
    /// sem executar busca textual.
    fn supports_direct_resolution(&self, _item: &MediaItem) -> bool {
        false
    }

    /// Injeta no runtime do provedor o contexto de IDs canônicos do item de
    /// catálogo para um item próprio (id de plugin) já resolvido.
    fn merge_catalog_context(&self, _plugin_media_id: &str, _catalog_item: &MediaItem) {}

    /// Resolve streams diretamente a partir do item de catálogo e da unidade,
    /// sem busca textual. Retorna `Ok(None)` quando não suportado.
    async fn get_direct_streams(
        &self,
        _catalog_item: &MediaItem,
        _unit: &DirectUnitContext,
    ) -> Result<Option<Vec<StreamSource>>> {
        Ok(None)
    }

    /// Resolve streams diretos usando um espelho preferido opcional.
    async fn get_direct_streams_with_options(
        &self,
        catalog_item: &MediaItem,
        unit: &DirectUnitContext,
        _options: &RequestOptions,
    ) -> Result<Option<Vec<StreamSource>>> {
        self.get_direct_streams(catalog_item, unit).await
    }
}
