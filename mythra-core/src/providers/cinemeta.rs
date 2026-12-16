//! Provedor de metadados público **Cinemeta** (addon oficial do Stremio).
//!
//! Não exige API key. Cobre filmes e séries indexados pelo IMDb:
//!
//! * Busca: `GET {base}/catalog/{movie|series}/top/search={query}.json`
//! * Detalhes: `GET {base}/meta/{movie|series}/{imdb_id}.json`
//!
//! Base padrão: `https://v3-cinemeta.strem.io`.
//!
//! ## Formato dos IDs
//!
//! Como o endpoint de detalhes do Cinemeta exige o tipo (`movie` ou `series`)
//! e o Mythra identifica a mídia apenas por `id`, o provedor usa IDs opacos
//! prefixados: `movie:tt1254207`, `series:tt0944947`. Os IDs brutos do IMDb
//! ficam em `external_ids["imdb"]`.
//!
//! Por conveniência, `get_details("tt1254207")` (sem prefixo) tenta `movie` e,
//! se não encontrar, tenta `series`.
//!
//! ## Escopo
//!
//! Apenas metadados: o Cinemeta não fornece streams. A UI combina este
//! provedor com extensões/plugins de vídeo usando os IDs IMDb/TMDB como ponte.

use std::collections::HashMap;

use async_trait::async_trait;
use futures_util::future::join_all;
use futures_util::StreamExt;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use url::Url;

use crate::error::{MythraError, Result};
use crate::models::{MediaItem, MediaType};
use crate::traits::MetadataProvider;

/// Base pública do Cinemeta.
pub const DEFAULT_BASE_URL: &str = "https://v3-cinemeta.strem.io";

/// Identificador do provedor no registro e em `MediaItem.provider_id`.
pub const PROVIDER_ID: &str = "cinemeta";

/// Limite de segurança para respostas JSON do Cinemeta (4 MiB).
const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;

/// Limite para o trecho de corpo incluído em mensagens de erro upstream.
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;

/// Provedor de metadados de filmes e séries usando a API pública Cinemeta.
#[derive(Clone)]
pub struct CinemetaProvider {
    client: Client,
    base_url: Url,
}

impl CinemetaProvider {
    /// Cria o provedor com a base pública `https://v3-cinemeta.strem.io`.
    pub fn new(client: Client) -> Result<Self> {
        Self::with_base_url(client, DEFAULT_BASE_URL)
    }

    /// Cria o provedor com uma URL base alternativa (útil para mock/proxy).
    pub fn with_base_url(client: Client, base_url: &str) -> Result<Self> {
        let mut base_url = Url::parse(base_url).map_err(|error| {
            MythraError::InvalidInput(format!("URL base inválida para o Cinemeta: {error}"))
        })?;

        if !matches!(base_url.scheme(), "http" | "https") || base_url.host_str().is_none() {
            return Err(MythraError::InvalidInput(
                "a URL base do Cinemeta deve usar http/https e ter um host".to_owned(),
            ));
        }
        if !base_url.path().ends_with('/') {
            let path = format!("{}/", base_url.path());
            base_url.set_path(&path);
        }
        base_url.set_query(None);
        base_url.set_fragment(None);

        Ok(Self { client, base_url })
    }

    /// Constrói `{base}/{segmentos...}` codificando corretamente cada segmento.
    fn endpoint(&self, segments: &[&str]) -> Result<Url> {
        let mut url = self.base_url.clone();
        {
            let mut path = url.path_segments_mut().map_err(|_| {
                MythraError::InvalidInput(
                    "a URL base do Cinemeta não aceita segmentos de caminho".to_owned(),
                )
            })?;
            for segment in segments {
                path.push(segment);
            }
        }
        Ok(url)
    }

    /// Executa uma busca em um catálogo de um tipo (`movie` ou `series`).
    async fn search_kind(&self, query: &str, kind: &str) -> Result<Vec<MediaItem>> {
        let search_segment = format!("search={query}.json");
        let endpoint = self.endpoint(&["catalog", kind, "top", &search_segment])?;
        let response: CatalogResponse = self.fetch_json(endpoint, None).await?;

        Ok(response
            .metas
            .into_iter()
            .filter_map(|meta| map_catalog_meta(meta, kind))
            .collect())
    }

    /// Busca os detalhes de um ID já tipado (`movie` ou `series`).
    async fn fetch_details(&self, kind: &str, raw_id: &str) -> Result<MediaItem> {
        let meta_segment = format!("{raw_id}.json");
        let endpoint = self.endpoint(&["meta", kind, &meta_segment])?;
        let not_found = format!("Cinemeta não encontrou metadados para '{kind}:{raw_id}'");
        let response: MetaResponse = self.fetch_json(endpoint, Some(not_found.clone())).await?;

        let Some(meta) = response.meta else {
            return Err(MythraError::NotFound(not_found));
        };

        map_meta_detail(meta, kind, raw_id)
    }

    /// Faz a requisição GET, valida o status e interpreta o JSON com limite de
    /// tamanho. Um `404` vira [`MythraError::NotFound`] quando `not_found` é
    /// fornecido.
    async fn fetch_json<T: DeserializeOwned>(
        &self,
        url: Url,
        not_found: Option<String>,
    ) -> Result<T> {
        let response = self
            .client
            .get(url)
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| {
                MythraError::Upstream(format!("Cinemeta: falha na requisição: {error}"))
            })?;

        let status = response.status();

        if !status.is_success() {
            let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES)
                .await
                .unwrap_or_default();
            let snippet: String = String::from_utf8_lossy(&body).chars().take(240).collect();

            if status.as_u16() == 404 {
                if let Some(message) = not_found {
                    return Err(MythraError::NotFound(message));
                }
            }

            return Err(MythraError::UpstreamStatus {
                provider: PROVIDER_ID.to_owned(),
                status: status.as_u16(),
                message: snippet,
            });
        }

        let body = read_body_limited(response, MAX_RESPONSE_BYTES).await?;
        serde_json::from_slice::<T>(&body).map_err(|error| {
            MythraError::InvalidResponse(format!("Cinemeta retornou JSON inesperado: {error}"))
        })
    }
}

#[async_trait]
impl MetadataProvider for CinemetaProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn name(&self) -> &str {
        "Cinemeta"
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        matches!(
            media_type,
            None | Some(MediaType::Movie) | Some(MediaType::Series)
        )
    }

    async fn search(&self, query: &str, media_type: Option<MediaType>) -> Result<Vec<MediaItem>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(MythraError::InvalidInput(
                "a consulta de busca não pode ser vazia".to_owned(),
            ));
        }

        let kinds: &[&str] = match media_type {
            None => &["movie", "series"],
            Some(MediaType::Movie) => &["movie"],
            Some(MediaType::Series) => &["series"],
            Some(other) => {
                return Err(MythraError::UnsupportedMediaType(format!(
                    "Cinemeta não fornece metadados para '{other}'"
                )));
            }
        };

        let results = join_all(kinds.iter().map(|kind| self.search_kind(query, kind))).await;

        let mut items = Vec::new();
        let mut succeeded = 0usize;
        let mut first_error = None;

        for (kind, result) in kinds.iter().zip(results) {
            match result {
                Ok(mut found) => {
                    succeeded += 1;
                    items.append(&mut found);
                }
                Err(error) => {
                    tracing::warn!(
                        provider = PROVIDER_ID,
                        kind = *kind,
                        %error,
                        "busca no Cinemeta falhou para este catálogo"
                    );
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }

        if succeeded == 0 {
            if let Some(error) = first_error {
                return Err(error);
            }
        }

        Ok(items)
    }

    async fn get_details(&self, id: &str) -> Result<MediaItem> {
        match parse_lookup(id)? {
            CinemetaLookup::Typed { kind, raw_id } => self.fetch_details(kind, raw_id).await,
            CinemetaLookup::Raw(raw_id) => {
                // ID sem prefixo: tenta filme e, se não existir, série.
                match self.fetch_details("movie", raw_id).await {
                    Ok(item) => Ok(item),
                    Err(MythraError::NotFound(_)) => self.fetch_details("series", raw_id).await,
                    Err(error) => Err(error),
                }
            }
        }
    }
}

/// Forma de resolução de um ID recebido por `get_details`.
enum CinemetaLookup<'a> {
    Typed { kind: &'static str, raw_id: &'a str },
    Raw(&'a str),
}

/// Interpreta `movie:tt...`, `series:tt...` ou um ID IMDb cru.
fn parse_lookup(id: &str) -> Result<CinemetaLookup<'_>> {
    let id = id.trim();
    if id.is_empty() {
        return Err(MythraError::InvalidInput(
            "o id do Cinemeta não pode ser vazio".to_owned(),
        ));
    }

    if let Some((prefix, raw_id)) = id.split_once(':') {
        let raw_id = raw_id.trim();
        if raw_id.is_empty() {
            return Err(MythraError::InvalidInput(format!(
                "id Cinemeta inválido '{id}': falta o ID após o prefixo"
            )));
        }

        let kind = match prefix.trim() {
            "movie" => "movie",
            "series" => "series",
            other => {
                return Err(MythraError::InvalidInput(format!(
                    "id Cinemeta inválido '{id}': prefixo '{other}' desconhecido (use movie:... ou series:...)"
                )));
            }
        };

        if raw_id.contains(':') {
            return Err(MythraError::InvalidInput(format!(
                "id Cinemeta inválido '{id}': o ID deve ter um único separador ':'"
            )));
        }

        Ok(CinemetaLookup::Typed { kind, raw_id })
    } else {
        Ok(CinemetaLookup::Raw(id))
    }
}

// -------------------------------------------------------------------------
// DTOs da API Cinemeta e mapeamento para os modelos unificados
// -------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct CatalogResponse {
    #[serde(default)]
    metas: Vec<CatalogMeta>,
}

#[derive(Debug, Deserialize)]
struct CatalogMeta {
    #[serde(default)]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    poster: Option<String>,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MetaResponse {
    #[serde(default)]
    meta: Option<MetaDetail>,
}

#[derive(Debug, Deserialize)]
struct MetaDetail {
    #[serde(default)]
    id: String,
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    poster: Option<String>,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// Normaliza um tipo vindo da API, caindo no tipo solicitado se desconhecido.
fn resolve_kind<'a>(candidate: &'a str, fallback: &'a str) -> &'a str {
    match candidate.trim().to_ascii_lowercase().as_str() {
        "movie" => "movie",
        "series" => "series",
        _ => fallback,
    }
}

fn kind_to_media_type(kind: &str) -> MediaType {
    if kind == "series" {
        MediaType::Series
    } else {
        MediaType::Movie
    }
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn imdb_external_id(raw_id: &str) -> HashMap<String, String> {
    let mut external_ids = HashMap::new();
    if raw_id.to_ascii_lowercase().starts_with("tt") {
        // `imdb` é a chave histórica; `imdb_id` é o alias explícito usado no
        // encadeamento de placeholders de plugins (`{imdb_id}`).
        external_ids.insert("imdb".to_owned(), raw_id.to_owned());
        external_ids.insert("imdb_id".to_owned(), raw_id.to_owned());
    }
    external_ids
}

fn map_catalog_meta(meta: CatalogMeta, requested_kind: &str) -> Option<MediaItem> {
    let raw_id = meta.id.trim();
    let title = meta.name.trim();
    if raw_id.is_empty() || title.is_empty() {
        return None;
    }

    let kind = resolve_kind(&meta.kind, requested_kind).to_owned();

    Some(MediaItem {
        id: format!("{kind}:{raw_id}"),
        external_ids: imdb_external_id(raw_id),
        tmdb_id: None,
        imdb_id: raw_id
            .to_ascii_lowercase()
            .starts_with("tt")
            .then(|| raw_id.to_owned()),
        anilist_id: None,
        title: title.to_owned(),
        synopsis: clean_optional(meta.description),
        poster_url: clean_optional(meta.poster),
        banner_url: clean_optional(meta.background),
        alternative_titles: Vec::new(),
        year: None,
        rating: None,
        media_type: kind_to_media_type(&kind),
        provider_id: PROVIDER_ID.to_owned(),
    })
}

fn map_meta_detail(
    meta: MetaDetail,
    requested_kind: &str,
    requested_raw_id: &str,
) -> Result<MediaItem> {
    let raw_id = if meta.id.trim().is_empty() {
        requested_raw_id
    } else {
        meta.id.trim()
    };
    let title = meta.name.trim();
    if title.is_empty() {
        return Err(MythraError::InvalidResponse(format!(
            "Cinemeta retornou metadados sem título para '{requested_kind}:{requested_raw_id}'"
        )));
    }

    let kind = resolve_kind(&meta.kind, requested_kind).to_owned();

    Ok(MediaItem {
        id: format!("{kind}:{raw_id}"),
        external_ids: imdb_external_id(raw_id),
        tmdb_id: None,
        imdb_id: raw_id
            .to_ascii_lowercase()
            .starts_with("tt")
            .then(|| raw_id.to_owned()),
        anilist_id: None,
        title: title.to_owned(),
        synopsis: clean_optional(meta.description),
        poster_url: clean_optional(meta.poster),
        banner_url: clean_optional(meta.background),
        alternative_titles: Vec::new(),
        year: None,
        rating: None,
        media_type: kind_to_media_type(&kind),
        provider_id: PROVIDER_ID.to_owned(),
    })
}

/// Lê o corpo em chunks respeitando o limite máximo.
async fn read_body_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!("Cinemeta: erro ao ler a resposta: {error}"))
        })?;

        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::InvalidResponse(format!(
                "resposta do Cinemeta excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    fn movie_meta() -> serde_json::Value {
        json!({
            "id": "tt1254207",
            "type": "movie",
            "name": "Big Buck Bunny",
            "poster": "https://images.example/bbb-poster.jpg",
            "background": "https://images.example/bbb-banner.jpg",
            "description": "Um coelho gigante e bonachão..."
        })
    }

    fn series_meta() -> serde_json::Value {
        json!({
            "id": "tt0944947",
            "type": "series",
            "name": "Game of Thrones",
            "poster": "https://images.example/got-poster.jpg",
            "background": null,
            "description": "  "
        })
    }

    async fn mock_cinemeta(uri: Uri) -> Response {
        let path = uri.path();

        match path {
            "/catalog/movie/top/search=big%20buck%20bunny.json" => Json(json!({
                "metas": [movie_meta(), {"id": "", "name": "sem id"}, {"id": "tt0", "type": "movie", "name": ""}]
            }))
            .into_response(),
            "/catalog/series/top/search=big%20buck%20bunny.json" => {
                Json(json!({"metas": [series_meta()]})).into_response()
            }
            "/meta/movie/tt1254207.json" => Json(json!({"meta": movie_meta()})).into_response(),
            "/meta/series/tt0944947.json" => Json(json!({"meta": series_meta()})).into_response(),
            "/meta/movie/tt0944947.json" => {
                (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response()
            }
            "/meta/movie/tt0000000.json" => Json(json!({"meta": null})).into_response(),
            _ => (StatusCode::NOT_FOUND, Json(json!({"error": "not found"}))).into_response(),
        }
    }

    async fn spawn_mock() -> (String, JoinHandle<()>) {
        let app = Router::new().fallback(get(mock_cinemeta));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), handle)
    }

    #[test]
    fn maps_catalog_fixture_to_unified_model() {
        let response: CatalogResponse = serde_json::from_str(
            r#"{"metas":[{"id":"tt1254207","type":"movie","name":"Big Buck Bunny","poster":"https://img/p.jpg","background":"https://img/b.jpg","description":"Sinopse"}]}"#,
        )
        .unwrap();
        let item = map_catalog_meta(response.metas.into_iter().next().unwrap(), "movie").unwrap();
        assert_eq!(item.id, "movie:tt1254207");
        assert_eq!(item.title, "Big Buck Bunny");
        assert_eq!(item.media_type, MediaType::Movie);
        assert_eq!(item.provider_id, "cinemeta");
        assert_eq!(
            item.external_ids.get("imdb").map(String::as_str),
            Some("tt1254207")
        );
        assert_eq!(item.synopsis.as_deref(), Some("Sinopse"));
        assert_eq!(item.banner_url.as_deref(), Some("https://img/b.jpg"));
    }

    #[tokio::test]
    async fn search_details_and_id_fallbacks_against_mock() {
        let (base_url, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = CinemetaProvider::with_base_url(client, &base_url).unwrap();

        let items = provider.search("  big buck bunny  ", None).await.unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "movie:tt1254207");
        assert_eq!(items[1].id, "series:tt0944947");
        assert_eq!(items[1].media_type, MediaType::Series);
        assert!(items[1].synopsis.is_none());

        let only_movies = provider
            .search("big buck bunny", Some(MediaType::Movie))
            .await
            .unwrap();
        assert_eq!(only_movies.len(), 1);

        let details = provider.get_details("movie:tt1254207").await.unwrap();
        assert_eq!(details.title, "Big Buck Bunny");
        assert_eq!(details.id, "movie:tt1254207");

        // ID cru: tenta movie, cai para series no 404.
        let fallback = provider.get_details("tt0944947").await.unwrap();
        assert_eq!(fallback.id, "series:tt0944947");
        assert_eq!(fallback.media_type, MediaType::Series);

        assert!(matches!(
            provider.get_details("movie:tt0000000").await,
            Err(MythraError::NotFound(_))
        ));
        assert!(matches!(
            provider.get_details("manga:123").await,
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            provider
                .search("big buck bunny", Some(MediaType::Manga))
                .await,
            Err(MythraError::UnsupportedMediaType(_))
        ));
        assert!(matches!(
            provider.search("   ", None).await,
            Err(MythraError::InvalidInput(_))
        ));

        server.abort();
    }
}
