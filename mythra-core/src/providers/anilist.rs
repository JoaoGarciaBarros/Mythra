//! Provedor de metadados **AniList** via API GraphQL pública.
//!
//! Não exige API key para consultas de catálogo. Cobre animes, mangás, one-shots
//! e novels:
//!
//! * `format == "MANGA" | "ONE_SHOT"` → [`MediaType::Manga`]
//! * `format == "NOVEL"` → [`MediaType::Book`]
//! * demais formatos → [`MediaType::Anime`]
//!
//! A busca usa `POST https://graphql.anilist.co` com a query
//! `Page(page: 1, perPage: 12) { media(search: $search, type: $type, isAdult: false) { ... } }`.
//! Como o enum `MediaType` do AniList só aceita `ANIME` e `MANGA`, o filtro
//! `book` consulta `MANGA` e mantém apenas resultados `NOVEL`; o filtro `manga`
//! consulta `MANGA` e descarta `NOVEL`.
//!
//! Este provedor fornece **apenas metadados**; a leitura de mangás depende de um
//! `ReadingProvider` próprio (ex.: um futuro provedor MangaDex).

use std::collections::HashMap;

use async_trait::async_trait;
use futures_util::future::join_all;
use futures_util::StreamExt;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use crate::error::{MythraError, Result};
use crate::models::{ContentUnit, MediaItem, MediaType};
use crate::traits::{MetadataProvider, RequestOptions};

/// Identificador do provedor no registro e em `MediaItem.provider_id`.
pub const PROVIDER_ID: &str = "anilist";

/// Endpoint GraphQL público do AniList.
pub const DEFAULT_ENDPOINT: &str = "https://graphql.anilist.co";

/// Nome exibido na interface.
pub const DISPLAY_NAME: &str = "AniList";

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;

/// Query de busca exigida pelo contrato do Mythra (12 itens, sem conteúdo adulto).
const SEARCH_QUERY: &str = r#"
query ($search: String, $type: MediaType) {
  Page(page: 1, perPage: 12) {
    media(search: $search, type: $type, isAdult: false) {
      id
      idMal
      title { romaji english native }
      description(asHtml: false)
      coverImage { large }
      bannerImage
      format
      startDate { year }
      chapters
      episodes
    }
  }
}
"#;

const DETAIL_QUERY: &str = r#"
query ($id: Int) {
  Media(id: $id) {
    id
    idMal
    title { romaji english native }
    description(asHtml: false)
    coverImage { large }
    bannerImage
    format
    startDate { year }
    chapters
    episodes
  }
}
"#;

/// Provedor de metadados AniList (animes, mangás, one-shots e novels).
#[derive(Clone)]
pub struct AniListProvider {
    client: Client,
    endpoint: Url,
}

impl AniListProvider {
    /// Cria o provedor usando `https://graphql.anilist.co`.
    pub fn new(client: Client) -> Result<Self> {
        Self::with_endpoint(client, DEFAULT_ENDPOINT)
    }

    /// Cria o provedor com um endpoint GraphQL alternativo (mock/proxy).
    pub fn with_endpoint(client: Client, endpoint: &str) -> Result<Self> {
        let mut endpoint = Url::parse(endpoint).map_err(|error| {
            MythraError::InvalidInput(format!("endpoint inválido para o AniList: {error}"))
        })?;

        if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host_str().is_none() {
            return Err(MythraError::InvalidInput(
                "o endpoint do AniList deve usar http/https e ter um host".to_owned(),
            ));
        }
        endpoint.set_query(None);
        endpoint.set_fragment(None);

        Ok(Self { client, endpoint })
    }

    async fn search_by_type(&self, query: &str, anilist_type: &str) -> Result<Vec<AniListItem>> {
        let payload = json!({
            "query": SEARCH_QUERY,
            "variables": {
                "search": query,
                "type": anilist_type,
            }
        });
        let data: SearchData = self.post_graphql(payload, None).await?;
        Ok(data.page.map(|page| page.media).unwrap_or_default())
    }

    async fn post_graphql<T: DeserializeOwned>(
        &self,
        payload: Value,
        not_found: Option<String>,
    ) -> Result<T> {
        let response = self
            .client
            .post(self.endpoint.clone())
            .header(reqwest::header::ACCEPT, "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(|error| {
                MythraError::Upstream(format!("AniList: falha na requisição: {error}"))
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
        let envelope: GraphQlEnvelope<T> = serde_json::from_slice(&body).map_err(|error| {
            MythraError::InvalidResponse(format!("AniList retornou JSON inesperado: {error}"))
        })?;

        let errors: Vec<String> = envelope
            .errors
            .into_iter()
            .filter_map(|error| {
                let message = error.message.trim();
                (!message.is_empty()).then(|| message.to_owned())
            })
            .collect();

        match envelope.data {
            Some(data) if errors.is_empty() => Ok(data),
            Some(data) => {
                tracing::warn!(
                    provider = PROVIDER_ID,
                    errors = %errors.join("; "),
                    "AniList retornou dados parciais com erros GraphQL"
                );
                Ok(data)
            }
            None => {
                let message = if errors.is_empty() {
                    "AniList retornou uma resposta sem dados".to_owned()
                } else {
                    format!("AniList GraphQL: {}", errors.join("; "))
                };
                if let Some(not_found_message) = not_found {
                    if message.to_ascii_lowercase().contains("not found") {
                        return Err(MythraError::NotFound(not_found_message));
                    }
                }
                Err(MythraError::InvalidResponse(message))
            }
        }
    }
}

#[async_trait]
impl MetadataProvider for AniListProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn name(&self) -> &str {
        DISPLAY_NAME
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        matches!(
            media_type,
            None | Some(MediaType::Anime) | Some(MediaType::Manga)
        )
    }

    async fn search(&self, query: &str, media_type: Option<MediaType>) -> Result<Vec<MediaItem>> {
        let query = query.trim();
        if query.is_empty() {
            return Err(MythraError::InvalidInput(
                "a consulta de busca não pode ser vazia".to_owned(),
            ));
        }

        // AniList cobre animes e mangás; light novels (`NOVEL`) não entram
        // como livros no catálogo de leitura para não poluir a busca `book`
        // (os catálogos de livros são Open Library, Archive, Gutendex, Google Books
        // também).
        if media_type == Some(MediaType::Book) {
            return Ok(Vec::new());
        }
        let types: &[&str] = match media_type {
            None => &["ANIME", "MANGA"],
            Some(MediaType::Anime) => &["ANIME"],
            Some(MediaType::Manga) => &["MANGA"],
            Some(other) => {
                return Err(MythraError::UnsupportedMediaType(format!(
                    "AniList não fornece metadados para '{other}'"
                )));
            }
        };

        let results = join_all(
            types
                .iter()
                .map(|anilist_type| self.search_by_type(query, anilist_type)),
        )
        .await;

        let mut items = Vec::new();
        let mut succeeded = 0usize;
        let mut first_error: Option<MythraError> = None;

        for (anilist_type, result) in types.iter().zip(results) {
            match result {
                Ok(raw_items) => {
                    succeeded += 1;
                    for raw_item in raw_items {
                        let Some(item) = map_item(raw_item) else {
                            continue;
                        };
                        // `manga` mantém MANGA/ONE_SHOT; `anime` mantém ANIME.
                        // Light novels nunca são injetados como livros.
                        if item.media_type == MediaType::Book {
                            continue;
                        }
                        if let Some(requested) = media_type {
                            if item.media_type != requested {
                                continue;
                            }
                        }
                        items.push(item);
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        provider = PROVIDER_ID,
                        anilist_type = *anilist_type,
                        %error,
                        "busca no AniList falhou para este tipo"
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

    async fn search_with_options(
        &self,
        query: &str,
        media_type: Option<MediaType>,
        _options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        self.search(query, media_type).await
    }

    async fn get_details(&self, id: &str) -> Result<MediaItem> {
        let anilist_id = parse_anilist_id(id)?;
        let payload = json!({
            "query": DETAIL_QUERY,
            "variables": { "id": anilist_id }
        });
        let not_found = format!("AniList não encontrou a mídia {anilist_id}");
        let data: DetailData = self.post_graphql(payload, Some(not_found)).await?;

        let Some(media) = data.media else {
            return Err(MythraError::NotFound(format!(
                "AniList não encontrou a mídia {anilist_id}"
            )));
        };
        map_item(media).ok_or_else(|| {
            MythraError::InvalidResponse(format!(
                "AniList retornou metadados incompletos para a mídia {anilist_id}"
            ))
        })
    }

    fn supports_episode_catalog(&self) -> bool {
        true
    }

    async fn get_episodes(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        let anilist_id = parse_anilist_id(media_id)?;
        let payload = json!({
            "query": DETAIL_QUERY,
            "variables": { "id": anilist_id }
        });
        let not_found = format!("AniList não encontrou a mídia {anilist_id}");
        let data: DetailData = self.post_graphql(payload, Some(not_found)).await?;
        let Some(media) = data.media else {
            return Err(MythraError::NotFound(format!(
                "AniList não encontrou a mídia {anilist_id}"
            )));
        };
        let format = media
            .format
            .as_deref()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let total = if format == "MOVIE" {
            1
        } else {
            media.episodes.unwrap_or(1).clamp(1, 5_000)
        };
        Ok((1..=total)
            .map(|number| ContentUnit::Episode {
                id: format!("{PROVIDER_ID}:{anilist_id}:S01E{number}"),
                season: 1,
                number: number as f32,
                title: if total == 1 && format == "MOVIE" {
                    media
                        .title
                        .as_ref()
                        .and_then(|title| title.english.clone().or_else(|| title.romaji.clone()))
                        .unwrap_or_else(|| "Filme".to_owned())
                } else {
                    format!("Episódio {number}")
                },
                air_date: None,
                synopsis: None,
                thumbnail_url: None,
            })
            .collect())
    }
}

// -------------------------------------------------------------------------
// DTOs GraphQL e mapeamento para os modelos unificados
// -------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct GraphQlEnvelope<T> {
    data: Option<T>,
    #[serde(default)]
    errors: Vec<GraphQlError>,
}

#[derive(Debug, Deserialize)]
struct GraphQlError {
    #[serde(default)]
    message: String,
}

#[derive(Debug, Deserialize)]
struct SearchData {
    #[serde(rename = "Page")]
    page: Option<SearchPage>,
}

#[derive(Debug, Deserialize)]
struct SearchPage {
    #[serde(default)]
    media: Vec<AniListItem>,
}

#[derive(Debug, Deserialize)]
struct DetailData {
    #[serde(rename = "Media")]
    media: Option<AniListItem>,
}

#[derive(Debug, Deserialize)]
struct TitleDto {
    #[serde(default)]
    romaji: Option<String>,
    #[serde(default)]
    english: Option<String>,
    #[serde(default)]
    native: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CoverImageDto {
    #[serde(default)]
    large: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FuzzyDateDto {
    #[serde(default)]
    year: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct AniListItem {
    #[serde(default)]
    id: u64,
    #[serde(rename = "idMal", default)]
    id_mal: Option<u64>,
    #[serde(default)]
    title: Option<TitleDto>,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "coverImage", default)]
    cover_image: Option<CoverImageDto>,
    #[serde(rename = "bannerImage", default)]
    banner_image: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(rename = "startDate", default)]
    start_date: Option<FuzzyDateDto>,
    #[serde(default)]
    episodes: Option<u32>,
}

fn nonempty(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn map_media_type(format: Option<&str>) -> MediaType {
    match format
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase()
        .as_str()
    {
        "MANGA" | "ONE_SHOT" => MediaType::Manga,
        "NOVEL" => MediaType::Book,
        _ => MediaType::Anime,
    }
}

fn map_item(item: AniListItem) -> Option<MediaItem> {
    if item.id == 0 {
        return None;
    }

    let AniListItem {
        id,
        id_mal,
        title,
        description,
        cover_image,
        banner_image,
        format,
        start_date,
        episodes: _,
    } = item;

    let title_dto = title.unwrap_or(TitleDto {
        romaji: None,
        english: None,
        native: None,
    });
    let mut titles: Vec<String> = [title_dto.english, title_dto.romaji, title_dto.native]
        .into_iter()
        .filter_map(nonempty)
        .collect();
    let title_text = titles
        .first()
        .cloned()
        .unwrap_or_else(|| format!("AniList #{id}"));
    titles.retain(|candidate| !candidate.eq_ignore_ascii_case(&title_text));
    titles.sort();
    titles.dedup();

    let media_type = map_media_type(format.as_deref());
    let poster_url = cover_image.and_then(|cover| nonempty(cover.large));
    let banner_url = nonempty(banner_image);
    let synopsis = nonempty(description);
    let year = start_date.and_then(|date| date.year);

    let mut external_ids = HashMap::new();
    external_ids.insert("anilist".to_owned(), id.to_string());
    external_ids.insert("anilist_id".to_owned(), id.to_string());
    if let Some(mal_id) = id_mal.filter(|value| *value > 0) {
        external_ids.insert("mal".to_owned(), mal_id.to_string());
        external_ids.insert("mal_id".to_owned(), mal_id.to_string());
    }

    Some(MediaItem {
        id: format!("{PROVIDER_ID}:{id}"),
        external_ids,
        tmdb_id: None,
        imdb_id: None,
        anilist_id: Some(id.to_string()),
        title: title_text,
        synopsis,
        poster_url,
        banner_url,
        alternative_titles: titles,
        year,
        rating: None,
        language: None,
        cache_warning: None,
        media_type,
        provider_id: PROVIDER_ID.to_owned(),
    })
}

fn parse_anilist_id(id: &str) -> Result<i64> {
    let raw = id.trim();
    let raw = raw.strip_prefix("anilist:").unwrap_or(raw);
    match raw.parse::<i64>() {
        Ok(value) if value > 0 => Ok(value),
        _ => Err(MythraError::InvalidInput(format!(
            "id AniList inválido '{id}'; use anilist:{{id}} com um número positivo"
        ))),
    }
}

async fn read_body_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!("AniList: erro ao ler a resposta: {error}"))
        })?;

        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::InvalidResponse(format!(
                "resposta do AniList excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::post;
    use axum::{Json, Router};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    fn anime_json(id: u64) -> Value {
        json!({
            "id": id,
            "idMal": 52991,
            "title": {"romaji": "Sousou no Frieren", "english": "Frieren: Beyond Journey's End", "native": "葬送のフリーレン"},
            "description": "Uma maga elfa viaja pelo mundo.",
            "coverImage": {"large": "https://img.example/anime.jpg"},
            "bannerImage": "https://img.example/anime-banner.jpg",
            "format": "TV",
            "chapters": null,
            "episodes": 28
        })
    }

    fn manga_json(id: u64, format: &str) -> Value {
        json!({
            "id": id,
            "title": {"romaji": "Berserk", "english": null, "native": "ベルセルク"},
            "description": "Mangá de fantasia sombria.",
            "coverImage": {"large": "https://img.example/manga.jpg"},
            "bannerImage": null,
            "format": format,
            "chapters": 364,
            "episodes": null
        })
    }

    fn novel_json(id: u64) -> Value {
        json!({
            "id": id,
            "title": {"romaji": "Re:Zero", "english": "Re:ZERO -Starting Life in Another World-", "native": null},
            "description": "Light novel de fantasia.",
            "coverImage": {"large": "https://img.example/novel.jpg"},
            "bannerImage": "https://img.example/novel-banner.jpg",
            "format": "NOVEL",
            "chapters": 38,
            "episodes": null
        })
    }

    async fn mock_anilist(
        State(requests): State<Arc<Mutex<Vec<Value>>>>,
        Json(payload): Json<Value>,
    ) -> Response {
        if let Ok(mut log) = requests.lock() {
            log.push(payload.clone());
        }

        let query = payload
            .get("query")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let variables = payload.get("variables").cloned().unwrap_or(Value::Null);

        if query.contains("Page(") {
            let anilist_type = variables
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let media = if anilist_type == "ANIME" {
                json!([anime_json(1)])
            } else {
                json!([
                    manga_json(2, "MANGA"),
                    manga_json(3, "ONE_SHOT"),
                    novel_json(4)
                ])
            };
            return Json(json!({"data": {"Page": {"media": media}}})).into_response();
        }

        if query.contains("Media(id:") {
            let id = variables
                .get("id")
                .and_then(Value::as_i64)
                .unwrap_or_default();
            if id == 4 {
                return Json(json!({"data": {"Media": novel_json(4)}})).into_response();
            }
            if id == 1 {
                return Json(json!({"data": {"Media": anime_json(1)}})).into_response();
            }
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"errors": [{"message": "Not Found.", "status": 404}]})),
            )
                .into_response();
        }

        (StatusCode::BAD_REQUEST, "query inesperada").into_response()
    }

    async fn spawn_mock() -> (String, Arc<Mutex<Vec<Value>>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .fallback(post(mock_anilist))
            .with_state(Arc::clone(&requests));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), requests, handle)
    }

    #[test]
    fn maps_formats_to_unified_media_types() {
        assert_eq!(map_media_type(Some("MANGA")), MediaType::Manga);
        assert_eq!(map_media_type(Some("ONE_SHOT")), MediaType::Manga);
        assert_eq!(map_media_type(Some("NOVEL")), MediaType::Book);
        assert_eq!(map_media_type(Some("TV")), MediaType::Anime);
        assert_eq!(map_media_type(Some("OVA")), MediaType::Anime);
        assert_eq!(map_media_type(None), MediaType::Anime);
    }

    #[test]
    fn parses_ids() {
        assert_eq!(parse_anilist_id("anilist:4").unwrap(), 4);
        assert_eq!(parse_anilist_id("4").unwrap(), 4);
        assert!(matches!(
            parse_anilist_id("anilist:abc"),
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            parse_anilist_id("anilist:0"),
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            parse_anilist_id(""),
            Err(MythraError::InvalidInput(_))
        ));
    }

    #[tokio::test]
    async fn search_uses_graphql_query_and_filters_by_media_type() {
        let (endpoint, requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = AniListProvider::with_endpoint(client, &endpoint).unwrap();

        // Sem filtro: consulta ANIME + MANGA e retorna apenas anime/mangá
        // (light novels não são injetados como livros).
        let all = provider.search("frieren", None).await.unwrap();
        assert_eq!(all.len(), 3);
        assert!(all.iter().all(|item| item.media_type != MediaType::Book));

        let anime = all.iter().find(|item| item.id == "anilist:1").unwrap();
        assert_eq!(anime.media_type, MediaType::Anime);
        assert_eq!(anime.title, "Frieren: Beyond Journey's End");
        assert!(anime
            .alternative_titles
            .iter()
            .any(|title| title == "Sousou no Frieren"));
        assert_eq!(
            anime.external_ids.get("mal").map(String::as_str),
            Some("52991")
        );
        assert_eq!(anime.provider_id, "anilist");
        assert_eq!(
            anime.external_ids.get("anilist").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            anime.poster_url.as_deref(),
            Some("https://img.example/anime.jpg")
        );
        assert_eq!(
            anime.banner_url.as_deref(),
            Some("https://img.example/anime-banner.jpg")
        );
        assert_eq!(
            anime.synopsis.as_deref(),
            Some("Uma maga elfa viaja pelo mundo.")
        );

        let one_shot = all.iter().find(|item| item.id == "anilist:3").unwrap();
        assert_eq!(one_shot.media_type, MediaType::Manga);
        assert_eq!(one_shot.title, "Berserk");
        assert!(all.iter().all(|item| item.id != "anilist:4"));

        // Requisições: duas buscas, tipos ANIME e MANGA, query do contrato.
        {
            let log = requests.lock().unwrap();
            assert_eq!(log.len(), 2);
            let mut types: Vec<String> = log
                .iter()
                .map(|entry| {
                    entry["variables"]["type"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned()
                })
                .collect();
            types.sort();
            assert_eq!(types, vec!["ANIME".to_owned(), "MANGA".to_owned()]);
            for entry in log.iter() {
                let query = entry["query"].as_str().unwrap();
                assert!(query.contains("Page(page: 1, perPage: 12)"));
                assert!(query.contains("isAdult: false"));
                assert!(query.contains("chapters"));
                assert!(query.contains("episodes"));
                assert_eq!(entry["variables"]["search"], "frieren");
            }
        }

        // Filtro book: AniList não fornece livros e não dispara requisição.
        let requests_before_book = requests.lock().unwrap().len();
        let books = provider
            .search("re zero", Some(MediaType::Book))
            .await
            .unwrap();
        assert!(books.is_empty());
        assert_eq!(requests.lock().unwrap().len(), requests_before_book);

        // Filtro manga: mantém MANGA/ONE_SHOT e descarta NOVEL.
        let mangas = provider
            .search("berserk", Some(MediaType::Manga))
            .await
            .unwrap();
        assert_eq!(mangas.len(), 2);
        assert!(mangas
            .iter()
            .all(|item| item.media_type == MediaType::Manga));

        // Filtro anime: mantém apenas ANIME.
        let animes = provider
            .search("frieren", Some(MediaType::Anime))
            .await
            .unwrap();
        assert_eq!(animes.len(), 1);
        assert_eq!(animes[0].id, "anilist:1");

        // Tipos de vídeo não são suportados e não geram requisição.
        let requests_before = requests.lock().unwrap().len();
        assert!(matches!(
            provider.search("matrix", Some(MediaType::Movie)).await,
            Err(MythraError::UnsupportedMediaType(_))
        ));
        assert!(matches!(
            provider.search("   ", None).await,
            Err(MythraError::InvalidInput(_))
        ));
        assert_eq!(requests.lock().unwrap().len(), requests_before);

        // A capacidade declarada acompanha o suporte real.
        assert!(provider.supports(None));
        assert!(provider.supports(Some(MediaType::Anime)));
        assert!(provider.supports(Some(MediaType::Manga)));
        assert!(!provider.supports(Some(MediaType::Book)));
        assert!(!provider.supports(Some(MediaType::Movie)));
        assert!(!provider.supports(Some(MediaType::Series)));

        server.abort();
    }

    #[tokio::test]
    async fn episodes_are_synthesized_from_anilist_episode_count_for_direct_resolution() {
        let (endpoint, _requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = AniListProvider::with_endpoint(client, &endpoint).unwrap();
        assert!(provider.supports_episode_catalog());
        let episodes = MetadataProvider::get_episodes(&provider, "anilist:1")
            .await
            .unwrap();
        assert_eq!(episodes.len(), 28);
        match &episodes[0] {
            ContentUnit::Episode {
                id, season, number, ..
            } => {
                assert_eq!(id, "anilist:1:S01E1");
                assert_eq!(*season, 1);
                assert_eq!(*number, 1.0);
            }
            other => panic!("esperava episódio, recebeu {other:?}"),
        }
        match episodes.last().unwrap() {
            ContentUnit::Episode { number, .. } => assert_eq!(*number, 28.0),
            other => panic!("esperava episódio, recebeu {other:?}"),
        }
        server.abort();
    }

    #[tokio::test]
    async fn details_returns_mapped_item_and_maps_errors() {
        let (endpoint, requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = AniListProvider::with_endpoint(client, &endpoint).unwrap();

        let details = provider.get_details("anilist:4").await.unwrap();
        assert_eq!(details.id, "anilist:4");
        assert_eq!(details.media_type, MediaType::Book);
        assert_eq!(
            details.external_ids.get("anilist").map(String::as_str),
            Some("4")
        );
        {
            let log = requests.lock().unwrap();
            let last = log.last().unwrap();
            let query = last["query"].as_str().unwrap();
            assert!(query.contains("Media(id: $id)"));
            assert_eq!(last["variables"]["id"], 4);
        }

        assert!(matches!(
            provider.get_details("anilist:999").await,
            Err(MythraError::NotFound(_))
        ));
        assert!(matches!(
            provider.get_details("anilist:abc").await,
            Err(MythraError::InvalidInput(_))
        ));

        server.abort();
    }
}
