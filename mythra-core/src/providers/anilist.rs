//! Provedor de metadados **AniList** via API GraphQL pública.
//!
//! Não exige API key para consultas de catálogo e cobre apenas **animes**.
//! A busca usa `POST https://graphql.anilist.co` com a query
//! `Page(page: 1, perPage: 12) { media(search: $search, type: ANIME, isAdult: false) { ... } }`.
//! Este provedor fornece apenas metadados de catálogo; a reprodução depende de
//! provedores de vídeo/extensões de stream.

use std::collections::HashMap;

use async_trait::async_trait;
use futures_util::StreamExt;
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use url::Url;

use crate::error::{MythraError, Result};
use crate::models::{
    normalize_genre_key, title_match_rank, ContentUnit, MediaItem, MediaType,
};
use crate::traits::{MetadataProvider, RequestOptions};

/// Identificador do provedor no registro e em `MediaItem.provider_id`.
pub const PROVIDER_ID: &str = "anilist";

/// Endpoint GraphQL público do AniList.
pub const DEFAULT_ENDPOINT: &str = "https://graphql.anilist.co";

/// Nome exibido na interface.
pub const DISPLAY_NAME: &str = "AniList";

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;

/// Query de busca (até 24 itens por página, sem conteúdo adulto).
const SEARCH_QUERY: &str = r#"
query ($search: String, $type: MediaType, $page: Int, $perPage: Int) {
  Page(page: $page, perPage: $perPage) {
    media(
      search: $search
      type: $type
      isAdult: false
      sort: [SEARCH_MATCH, POPULARITY_DESC]
    ) {
      id
      idMal
      title { romaji english native }
      synonyms
      description(asHtml: false)
      coverImage { large }
      bannerImage
      format
      genres
      startDate { year }
      episodes
      popularity
      averageScore
    }
  }
}
"#;

/// Query de destaques/populares (trending + popularidade).
const DISCOVER_QUERY: &str = r#"
query ($page: Int, $perPage: Int, $genreIn: [String]) {
  Page(page: $page, perPage: $perPage) {
    media(
      type: ANIME
      isAdult: false
      genre_in: $genreIn
      sort: [TRENDING_DESC, POPULARITY_DESC]
    ) {
      id
      idMal
      title { romaji english native }
      synonyms
      description(asHtml: false)
      coverImage { large }
      bannerImage
      format
      genres
      startDate { year }
      episodes
      popularity
      averageScore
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
    synonyms
    description(asHtml: false)
    coverImage { large }
    bannerImage
    format
    genres
    startDate { year }
    episodes
  }
}
"#;

/// Provedor de metadados AniList (animes).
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

    async fn search_by_type(
        &self,
        query: &str,
        anilist_type: &str,
        page: usize,
        per_page: usize,
    ) -> Result<Vec<AniListItem>> {
        let payload = json!({
            "query": SEARCH_QUERY,
            "variables": {
                "search": query,
                "type": anilist_type,
                "page": page.max(1),
                "perPage": per_page.clamp(1, 50),
            }
        });
        let data: SearchData = self.post_graphql(payload, None).await?;
        Ok(data.page.map(|page| page.media).unwrap_or_default())
    }

    async fn discover_page(
        &self,
        page: usize,
        per_page: usize,
        genre: Option<&str>,
    ) -> Result<Vec<AniListItem>> {
        let mut variables = json!({
            "page": page.max(1),
            "perPage": per_page.clamp(1, 50),
        });
        if let Some(genre) = genre.map(str::trim).filter(|value| !value.is_empty()) {
            variables["genreIn"] = json!([anilist_genre_name(genre)]);
        }
        let payload = json!({
            "query": DISCOVER_QUERY,
            "variables": variables,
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
        matches!(media_type, None | Some(MediaType::Anime))
    }

    async fn search(&self, query: &str, media_type: Option<MediaType>) -> Result<Vec<MediaItem>> {
        self.search_with_options(query, media_type, &RequestOptions::default())
            .await
    }

    async fn search_with_options(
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
        if media_type.is_some_and(|value| value != MediaType::Anime) {
            let other = media_type
                .map(|value| value.to_string())
                .unwrap_or_default();
            return Err(MythraError::UnsupportedMediaType(format!(
                "AniList não fornece metadados para '{other}'"
            )));
        }
        let per_page = options.per_page().unwrap_or(24);
        let mut raw_items = self
            .search_by_type(query, "ANIME", options.page(), per_page)
            .await?;
        sort_anilist_items(query, &mut raw_items);
        Ok(raw_items
            .into_iter()
            .filter_map(map_item)
            .filter(|item| item.media_type == MediaType::Anime)
            .collect())
    }

    async fn discover(&self, media_type: MediaType, page: usize) -> Result<Vec<MediaItem>> {
        if media_type != MediaType::Anime {
            return Err(MythraError::UnsupportedMediaType(format!(
                "AniList não fornece metadados para '{media_type}'"
            )));
        }
        let raw_items = self.discover_page(page, 30, None).await?;
        Ok(raw_items
            .into_iter()
            .filter_map(map_item)
            .filter(|item| item.media_type == MediaType::Anime)
            .collect())
    }

    fn supports_genre_discover(&self) -> bool {
        true
    }

    async fn discover_with_options(
        &self,
        media_type: MediaType,
        page: usize,
        options: &RequestOptions,
    ) -> Result<Vec<MediaItem>> {
        if media_type != MediaType::Anime {
            return Err(MythraError::UnsupportedMediaType(format!(
                "AniList não fornece metadados para '{media_type}'"
            )));
        }
        let per_page = options.per_page().unwrap_or(30);
        let raw_items = self
            .discover_page(page, per_page, options.genre())
            .await?;
        Ok(raw_items
            .into_iter()
            .filter_map(map_item)
            .filter(|item| item.media_type == MediaType::Anime)
            .collect())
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
    synonyms: Vec<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "coverImage", default)]
    cover_image: Option<CoverImageDto>,
    #[serde(rename = "bannerImage", default)]
    banner_image: Option<String>,
    #[serde(default)]
    format: Option<String>,
    #[serde(default)]
    genres: Vec<String>,
    #[serde(rename = "startDate", default)]
    start_date: Option<FuzzyDateDto>,
    #[serde(default)]
    episodes: Option<u32>,
    #[serde(default)]
    popularity: Option<i64>,
    #[serde(rename = "averageScore", default)]
    average_score: Option<i64>,
}

/// Traduz o rótulo normalizado de gênero (PT/EN) para o nome usado pelo
/// filtro `genre_in` do AniList.
fn anilist_genre_name(genre: &str) -> String {
    let key = normalize_genre_key(genre);
    match key.as_str() {
        "terror" => "Horror".to_owned(),
        "familia" => "Kids".to_owned(),
        "acao" => "Action".to_owned(),
        "aventura" => "Adventure".to_owned(),
        "animacao" => "Animation".to_owned(),
        "comedia" => "Comedy".to_owned(),
        "drama" => "Drama".to_owned(),
        "fantasia" => "Fantasy".to_owned(),
        "ficcao cientifica" => "Sci-Fi".to_owned(),
        "misterio" => "Mystery".to_owned(),
        "romance" => "Romance".to_owned(),
        "suspense" => "Thriller".to_owned(),
        "musica" => "Music".to_owned(),
        "esportes" => "Sports".to_owned(),
        "slice of life" => "Slice of Life".to_owned(),
        "sobrenatural" => "Supernatural".to_owned(),
        _ => genre.trim().to_owned(),
    }
}

fn nonempty(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn sort_anilist_items(query: &str, items: &mut [AniListItem]) {
    items.sort_by(|left, right| {
        let rank = |item: &AniListItem| -> u8 {
            let title = item.title.as_ref();
            [
                title.and_then(|value| value.romaji.as_deref()),
                title.and_then(|value| value.english.as_deref()),
                title.and_then(|value| value.native.as_deref()),
            ]
            .into_iter()
            .flatten()
            .chain(item.synonyms.iter().map(String::as_str))
            .map(|candidate| title_match_rank(query, candidate))
            .min()
            .unwrap_or(3)
        };
        rank(left)
            .cmp(&rank(right))
            .then_with(|| {
                right
                    .popularity
                    .unwrap_or(0)
                    .cmp(&left.popularity.unwrap_or(0))
            })
            .then_with(|| {
                right
                    .average_score
                    .unwrap_or(0)
                    .cmp(&left.average_score.unwrap_or(0))
            })
    });
}

fn map_item(item: AniListItem) -> Option<MediaItem> {
    if item.id == 0 {
        return None;
    }

    let AniListItem {
        id,
        id_mal,
        title,
        synonyms,
        description,
        cover_image,
        banner_image,
        format,
        genres,
        start_date,
        episodes,
        popularity: _,
        average_score,
    } = item;
    let genres: Vec<String> = genres
        .into_iter()
        .map(|genre| genre.trim().to_owned())
        .filter(|genre| !genre.is_empty())
        .collect();

    let title_dto = title.unwrap_or(TitleDto {
        romaji: None,
        english: None,
        native: None,
    });
    let romaji_title = nonempty(title_dto.romaji.clone());
    let native_title = nonempty(title_dto.native.clone());
    let format = nonempty(format);
    let mut titles: Vec<String> = [title_dto.english, title_dto.romaji, title_dto.native]
        .into_iter()
        .chain(synonyms.into_iter().map(Some))
        .filter_map(nonempty)
        .collect();
    let title_text = titles
        .first()
        .cloned()
        .unwrap_or_else(|| format!("AniList #{id}"));
    titles.retain(|candidate| !candidate.eq_ignore_ascii_case(&title_text));
    titles.sort();
    titles.dedup();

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
        rating: average_score.map(|score| score as f64 / 10.0),
        language: None,
        cache_warning: None,
        romaji_title,
        native_title,
        episodes_count: episodes,
        format,
        genres,
        media_type: MediaType::Anime,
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
            "episodes": 28,
            "popularity": 500000,
            "averageScore": 92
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
            if query.contains("TRENDING_DESC") {
                return Json(json!({"data": {"Page": {"media": [anime_json(1)]}}})).into_response();
            }
            let anilist_type = variables
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if anilist_type != "ANIME" {
                return (StatusCode::BAD_REQUEST, "tipo inesperado").into_response();
            }
            return Json(json!({"data": {"Page": {"media": [anime_json(1)]}}})).into_response();
        }

        if query.contains("Media(id:") {
            let id = variables
                .get("id")
                .and_then(Value::as_i64)
                .unwrap_or_default();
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

        let all = provider.search("frieren", None).await.unwrap();
        assert_eq!(all.len(), 1);
        let anime = &all[0];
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

        {
            let log = requests.lock().unwrap();
            assert_eq!(log.len(), 1);
            let entry = &log[0];
            assert_eq!(entry["variables"]["type"], "ANIME");
            let query = entry["query"].as_str().unwrap();
            assert!(query.contains("Page(page: $page, perPage: $perPage)"));
            assert!(query.contains("isAdult: false"));
            assert!(query.contains("sort: [SEARCH_MATCH, POPULARITY_DESC]"));
            assert!(query.contains("popularity"));
            assert!(query.contains("averageScore"));
            assert!(query.contains("episodes"));
            assert_eq!(entry["variables"]["search"], "frieren");
            assert_eq!(entry["variables"]["page"], 1);
            assert_eq!(entry["variables"]["perPage"], 24);
        }

        let animes = provider
            .search("frieren", Some(MediaType::Anime))
            .await
            .unwrap();
        assert_eq!(animes.len(), 1);
        assert_eq!(animes[0].id, "anilist:1");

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

        assert!(provider.supports(None));
        assert!(provider.supports(Some(MediaType::Anime)));
        assert!(!provider.supports(Some(MediaType::Movie)));
        assert!(!provider.supports(Some(MediaType::Series)));

        server.abort();
    }

    #[tokio::test]
    async fn search_honors_page_size_and_ordering_options() {
        let (endpoint, requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = AniListProvider::with_endpoint(client, &endpoint).unwrap();
        let options = RequestOptions::default()
            .with_page(3)
            .with_per_page(Some(36));
        let items = provider
            .search_with_options("frieren", Some(MediaType::Anime), &options)
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].rating, Some(9.2));
        let log = requests.lock().unwrap();
        let last = log.last().unwrap();
        assert_eq!(last["variables"]["page"], 3);
        assert_eq!(last["variables"]["perPage"], 36);
        drop(log);
        server.abort();
    }

    #[tokio::test]
    async fn discover_uses_trending_catalog_for_anime_only() {
        let (endpoint, requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = AniListProvider::with_endpoint(client, &endpoint).unwrap();

        let items = provider.discover(MediaType::Anime, 2).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].media_type, MediaType::Anime);
        {
            let log = requests.lock().unwrap();
            let last = log.last().unwrap();
            let query = last["query"].as_str().unwrap();
            assert!(query.contains("TRENDING_DESC"));
            assert!(query.contains("POPULARITY_DESC"));
            assert_eq!(last["variables"]["page"], 2);
            assert_eq!(last["variables"]["perPage"], 30);
        }
        let before = requests.lock().unwrap().len();
        assert!(matches!(
            provider.discover(MediaType::Movie, 1).await,
            Err(MythraError::UnsupportedMediaType(_))
        ));
        assert_eq!(requests.lock().unwrap().len(), before);
        server.abort();
    }

    #[tokio::test]
    async fn discover_with_genre_uses_genre_in_and_page() {
        let (endpoint, requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = AniListProvider::with_endpoint(client, &endpoint).unwrap();
        let options = RequestOptions::default()
            .with_page(2)
            .with_per_page(Some(24))
            .with_genre("Terror");

        let items = provider
            .discover_with_options(MediaType::Anime, 2, &options)
            .await
            .unwrap();
        assert_eq!(items.len(), 1);
        {
            let log = requests.lock().unwrap();
            let last = log.last().unwrap();
            let query = last["query"].as_str().unwrap();
            assert!(query.contains("genre_in: $genreIn"));
            assert_eq!(last["variables"]["page"], 2);
            assert_eq!(last["variables"]["perPage"], 24);
            assert_eq!(last["variables"]["genreIn"], json!(["Horror"]));
        }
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
        }
        match episodes.last().unwrap() {
            ContentUnit::Episode { number, .. } => assert_eq!(*number, 28.0),
        }
        server.abort();
    }

    #[tokio::test]
    async fn details_returns_mapped_item_and_maps_errors() {
        let (endpoint, requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = AniListProvider::with_endpoint(client, &endpoint).unwrap();

        let details = provider.get_details("anilist:1").await.unwrap();
        assert_eq!(details.id, "anilist:1");
        assert_eq!(details.media_type, MediaType::Anime);
        assert_eq!(
            details.external_ids.get("anilist").map(String::as_str),
            Some("1")
        );
        {
            let log = requests.lock().unwrap();
            let last = log.last().unwrap();
            let query = last["query"].as_str().unwrap();
            assert!(query.contains("Media(id: $id)"));
            assert_eq!(last["variables"]["id"], 1);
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
