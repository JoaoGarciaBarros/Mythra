//! Contratos extensíveis de provedores do Mythra.
//!
//! Qualquer fonte legítima de metadados, vídeo ou leitura pode ser adicionada
//! implementando uma destas traits e registrando o adaptador no
//! [`crate::ProviderRegistry`].

use async_trait::async_trait;

use crate::error::{MythraError, Result};
use crate::models::{ContentUnit, MediaItem, MediaType, PageSource, StreamSource};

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
/// Implementações típicas: Cinemeta (filmes/séries), TMDB, AniList, Open
/// Library e Gutendex.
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

    /// Lista os episódios (ou o filme, como unidade única) de uma mídia.
    async fn get_episodes(&self, media_id: &str) -> Result<Vec<ContentUnit>>;

    /// Lista as fontes reproduzíveis de um episódio.
    async fn get_streams(&self, episode_id: &str) -> Result<Vec<StreamSource>>;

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
}

/// Fonte de leitura (mangás, manhwas, livros EPUB/PDF).
#[async_trait]
pub trait ReadingProvider: Send + Sync {
    /// Identificador curto e estável usado em URLs.
    fn id(&self) -> &str;

    /// Nome legível para exibição.
    fn name(&self) -> &str;

    /// Informa se o provedor atende ao filtro de tipo solicitado.
    fn supports(&self, _media_type: Option<MediaType>) -> bool {
        true
    }

    /// Busca títulos disponíveis neste provedor de leitura.
    async fn search(&self, query: &str) -> Result<Vec<MediaItem>>;

    /// Lista capítulos/partes de uma mídia de leitura.
    async fn get_chapters(&self, media_id: &str) -> Result<Vec<ContentUnit>>;

    /// Lista as páginas/imagens de um capítulo na ordem de leitura.
    async fn get_pages(&self, chapter_id: &str) -> Result<Vec<PageSource>>;

    /// Detalhes opcionais de um item que existe apenas neste provedor.
    async fn get_details(&self, media_id: &str) -> Result<MediaItem> {
        Err(MythraError::UnsupportedMediaType(format!(
            "o provedor de leitura '{}' não expõe detalhes para '{media_id}'",
            self.id()
        )))
    }

    /// `true` quando o provedor de leitura resolve capítulos/páginas
    /// diretamente por IDs canônicos, sem busca textual.
    fn supports_direct_resolution(&self, _item: &MediaItem) -> bool {
        false
    }

    /// Contexto de IDs canônicos do catálogo para um item próprio resolvido.
    fn merge_catalog_context(&self, _plugin_media_id: &str, _catalog_item: &MediaItem) {}

    /// Resolve capítulos diretamente por IDs canônicos, sem busca textual.
    async fn get_direct_chapters(
        &self,
        _catalog_item: &MediaItem,
    ) -> Result<Option<Vec<ContentUnit>>> {
        Ok(None)
    }

    /// Resolve páginas diretamente por IDs canônicos, sem busca textual.
    async fn get_direct_pages(
        &self,
        _catalog_item: &MediaItem,
        _unit: &DirectUnitContext,
    ) -> Result<Option<Vec<PageSource>>> {
        Ok(None)
    }
}
