//! Provedor oficial **TMDB** (catálogo de filmes e séries, somente metadados).
//!
//! O TMDB nunca entrega streams diretamente: ele é a fonte canônica de
//! `tmdb_id`, `imdb_id`, títulos localizados/alternativos, ano, sinopse, nota,
//! pôster/backdrop e episódios reais de séries. As extensões de stream são
//! acionadas depois, sob demanda, usando esses IDs canônicos.
//!
//! * Busca: `GET /search/movie` e `GET /search/tv`.
//! * Detalhes: `GET /movie/{id}?append_to_response=external_ids,alternative_titles`
//!   e `GET /tv/{id}?append_to_response=external_ids,alternative_titles`.
//! * Episódios de série: `GET /tv/{id}/season/{season_number}`.
//!
//! ## Credencial
//!
//! A chave pode ser uma **API Key v3** (enviada em `?api_key=...`) ou um
//! **Bearer Token v4** (enviado em `Authorization: Bearer ...`). Quando o
//! formato do token começa com `eyJ` e contém `.` ele é tratado como JWT v4.

use std::collections::HashMap;

use async_trait::async_trait;
use futures_util::future::join_all;
use futures_util::StreamExt;
use reqwest::header::{HeaderValue, ACCEPT, AUTHORIZATION};
use reqwest::Client;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use url::Url;

use crate::error::{MythraError, Result};
use crate::models::{
    genre_matches, normalize_genre_key, title_match_rank, ContentUnit, MediaItem, MediaType,
};
use crate::traits::{MetadataProvider, RequestOptions};

/// Identificador do provedor no registro e em `MediaItem.provider_id`.
pub const PROVIDER_ID: &str = "tmdb";

/// Nome exibido na interface.
pub const DISPLAY_NAME: &str = "TMDB";

/// Base da API v3 do TMDB.
pub const DEFAULT_BASE_URL: &str = "https://api.themoviedb.org/3";

/// Variável de ambiente lida como fallback de credencial.
pub const API_KEY_ENV: &str = "TMDB_API_KEY";

/// Base pública das imagens do TMDB.
pub const IMAGE_BASE_URL: &str = "https://image.tmdb.org/t/p";

const MAX_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;
const DEFAULT_LANGUAGE: &str = "pt-BR";

/// Resolve a credencial do TMDB a partir de `TMDB_API_KEY` (trim).
pub fn credential_from_env() -> Option<String> {
    std::env::var(API_KEY_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn is_bearer_token(credential: &str) -> bool {
    let trimmed = credential.trim();
    trimmed.starts_with("eyJ") && trimmed.contains('.')
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}

fn parse_year(date: Option<&str>) -> Option<u32> {
    let raw = date?.trim();
    let prefix: String = raw.chars().take(4).collect();
    if prefix.len() != 4 {
        return None;
    }
    prefix.parse::<u32>().ok()
}

fn image_url(path: Option<&str>, size: &str) -> Option<String> {
    let raw = path?.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return Some(raw.to_owned());
    }
    Some(format!(
        "{IMAGE_BASE_URL}/{size}/{}",
        raw.trim_start_matches('/')
    ))
}

fn push_alternative(titles: &mut Vec<String>, candidate: Option<String>, main_title: &str) {
    let Some(candidate) = clean_optional(candidate) else {
        return;
    };
    if candidate.eq_ignore_ascii_case(main_title) {
        return;
    }
    if !titles
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&candidate))
    {
        titles.push(candidate);
    }
}

fn apply_canonical_ids(item: &mut MediaItem, tmdb_id: &str, imdb_id: Option<String>) {
    item.tmdb_id = Some(tmdb_id.to_owned());
    item.external_ids
        .insert("tmdb".to_owned(), tmdb_id.to_owned());
    item.external_ids
        .insert("tmdb_id".to_owned(), tmdb_id.to_owned());

    if let Some(imdb) = imdb_id
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
    {
        item.imdb_id = Some(imdb.clone());
        item.external_ids.insert("imdb".to_owned(), imdb.clone());
        item.external_ids.insert("imdb_id".to_owned(), imdb);
    }
}

/// Provedor de metadados TMDB para filmes e séries.
#[derive(Clone)]
pub struct TmdbProvider {
    client: Client,
    base_url: Url,
    credential: Option<String>,
}

impl TmdbProvider {
    /// Cria o provedor lendo a credencial de `TMDB_API_KEY`.
    pub fn new(client: Client) -> Result<Self> {
        Self::with_base_url_and_credential(client, DEFAULT_BASE_URL, credential_from_env())
    }

    /// Cria o provedor com a base pública e uma credencial explícita
    /// (API Key v3 ou Bearer Token v4).
    pub fn with_credential(client: Client, credential: Option<String>) -> Result<Self> {
        Self::with_base_url_and_credential(client, DEFAULT_BASE_URL, credential)
    }

    /// Cria o provedor com URL base alternativa (mock/proxy em testes).
    pub fn with_base_url_and_credential(
        client: Client,
        base_url: &str,
        credential: Option<String>,
    ) -> Result<Self> {
        let mut base_url = Url::parse(base_url).map_err(|error| {
            MythraError::InvalidInput(format!("URL base inválida para o TMDB: {error}"))
        })?;
        if !matches!(base_url.scheme(), "http" | "https") || base_url.host_str().is_none() {
            return Err(MythraError::InvalidInput(
                "a URL base do TMDB deve usar http/https e ter um host".to_owned(),
            ));
        }
        if !base_url.path().ends_with('/') {
            let path = format!("{}/", base_url.path().trim_end_matches('/'));
            base_url.set_path(&path);
        }
        base_url.set_query(None);
        base_url.set_fragment(None);

        Ok(Self {
            client,
            base_url,
            credential: credential
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
        })
    }

    /// `true` quando há credencial configurada.
    pub fn is_configured(&self) -> bool {
        self.credential.is_some()
    }

    fn endpoint(&self, path: &str) -> Result<Url> {
        let path = path.trim_start_matches('/');
        let mut url = self.base_url.clone();
        {
            let mut segments = url.path_segments_mut().map_err(|_| {
                MythraError::InvalidInput(
                    "a URL base do TMDB não aceita segmentos de caminho".to_owned(),
                )
            })?;
            for segment in path.split('/').filter(|segment| !segment.is_empty()) {
                segments.push(segment);
            }
        }
        Ok(url)
    }

    fn build_get(&self, mut url: Url) -> Result<reqwest::RequestBuilder> {
        let credential = self.credential.as_deref().ok_or_else(|| {
            MythraError::Config(
                "TMDB API Key/Bearer Token não configurada; defina TMDB_API_KEY ou salve em /api/settings"
                    .to_owned(),
            )
        })?;

        let mut request = self
            .client
            .get(url.clone())
            .header(ACCEPT, "application/json");
        if is_bearer_token(credential) {
            let header_value = HeaderValue::from_str(&format!("Bearer {}", credential.trim()))
                .map_err(|error| {
                    MythraError::Config(format!("Bearer Token do TMDB inválido: {error}"))
                })?;
            request = request.header(AUTHORIZATION, header_value);
        } else {
            url.query_pairs_mut().append_pair("api_key", credential);
            request = self.client.get(url).header(ACCEPT, "application/json");
        }
        Ok(request)
    }

    async fn fetch_json<T: DeserializeOwned>(
        &self,
        url: Url,
        not_found: Option<String>,
    ) -> Result<T> {
        let request = self.build_get(url)?;
        let response = request.send().await.map_err(|error| {
            MythraError::Upstream(format!("TMDB: falha na requisição: {error}"))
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
            if status.as_u16() == 401 {
                return Err(MythraError::UpstreamStatus {
                    provider: PROVIDER_ID.to_owned(),
                    status: 401,
                    message: format!(
                        "TMDB API Key/Bearer Token inválida ou ausente{}",
                        if snippet.trim().is_empty() {
                            String::new()
                        } else {
                            format!(": {snippet}")
                        }
                    ),
                });
            }
            return Err(MythraError::UpstreamStatus {
                provider: PROVIDER_ID.to_owned(),
                status: status.as_u16(),
                message: snippet,
            });
        }

        let body = read_body_limited(response, MAX_RESPONSE_BYTES).await?;
        serde_json::from_slice::<T>(&body).map_err(|error| {
            MythraError::InvalidResponse(format!("TMDB retornou JSON inesperado: {error}"))
        })
    }

    /// Testa a credencial configurada consultando `GET /configuration`.
    pub async fn test_connection(&self) -> Result<()> {
        if self.credential.is_none() {
            return Err(MythraError::Config(
                "TMDB API Key/Bearer Token não configurada".to_owned(),
            ));
        }
        let url = self.endpoint("configuration")?;
        let _: serde_json::Value = self.fetch_json(url, None).await?;
        Ok(())
    }

    async fn search_kind_in_language(
        &self,
        query: &str,
        kind: &str,
        page: usize,
        language: &str,
    ) -> Result<Vec<MediaItem>> {
        let mut url = self.endpoint(&format!("search/{kind}"))?;
        url.query_pairs_mut()
            .append_pair("query", query)
            .append_pair("language", language)
            .append_pair("include_adult", "false")
            .append_pair("page", &page.max(1).to_string());
        if kind == "movie" {
            let response: SearchMovieResponse = self.fetch_json(url, None).await?;
            let mut results = response.results;
            sort_movie_dtos(query, &mut results);
            Ok(results.into_iter().filter_map(map_search_movie).collect())
        } else {
            let response: SearchTvResponse = self.fetch_json(url, None).await?;
            let mut results = response.results;
            sort_tv_dtos(query, &mut results);
            Ok(results.into_iter().filter_map(map_search_tv).collect())
        }
    }

    async fn search_kind_multilingual(
        &self,
        query: &str,
        kind: &str,
        page: usize,
        requested_language: Option<&str>,
    ) -> Result<Vec<MediaItem>> {
        let mut languages: Vec<&str> = vec!["pt-BR", "en-US"];
        if let Some(language) = requested_language {
            if !languages.iter().any(|existing| *existing == language) {
                languages.push(language);
            }
        }
        let results = join_all(
            languages
                .iter()
                .map(|language| self.search_kind_in_language(query, kind, page, language)),
        )
        .await;

        let mut items: Vec<MediaItem> = Vec::new();
        let mut index_by_id: HashMap<String, usize> = HashMap::new();
        let mut succeeded = 0usize;
        let mut first_error = None;
        for result in results {
            match result {
                Ok(found) => {
                    succeeded += 1;
                    for item in found {
                        if let Some(index) = index_by_id.get(&item.id).copied() {
                            merge_search_variant(&mut items[index], item);
                        } else {
                            index_by_id.insert(item.id.clone(), items.len());
                            items.push(item);
                        }
                    }
                }
                Err(error) => {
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
        items.sort_by_key(|item| title_rank_any(query, item));
        Ok(items)
    }

    async fn discover_kind(
        &self,
        kind: &str,
        page: usize,
        genre_ids: &[u32],
    ) -> Result<Vec<MediaItem>> {
        let mut url = self.endpoint(&format!("discover/{kind}"))?;
        {
            let mut query = url.query_pairs_mut();
            query
                .append_pair("language", DEFAULT_LANGUAGE)
                .append_pair("sort_by", "popularity.desc")
                .append_pair("include_adult", "false")
                .append_pair("include_video", "false")
                .append_pair("vote_count.gte", if kind == "movie" { "50" } else { "20" })
                .append_pair("page", &page.max(1).to_string());
            if !genre_ids.is_empty() {
                let joined = genre_ids
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join("|");
                query.append_pair("with_genres", &joined);
            }
        }
        if kind == "movie" {
            let response: SearchMovieResponse = self.fetch_json(url, None).await?;
            Ok(response
                .results
                .into_iter()
                .filter_map(map_search_movie)
                .collect())
        } else {
            let response: SearchTvResponse = self.fetch_json(url, None).await?;
            Ok(response
                .results
                .into_iter()
                .filter_map(map_search_tv)
                .collect())
        }
    }

    async fn fetch_movie_details(&self, id: u64) -> Result<MediaItem> {
        let mut url = self.endpoint(&format!("movie/{id}"))?;
        url.query_pairs_mut()
            .append_pair("append_to_response", "external_ids,alternative_titles")
            .append_pair("language", DEFAULT_LANGUAGE);
        let not_found = format!("TMDB não encontrou o filme #{id}");
        let dto: MovieDetailsDto = self.fetch_json(url, Some(not_found.clone())).await?;
        map_movie_details(dto, id)
    }

    async fn fetch_tv_details(&self, id: u64) -> Result<TvDetailsDto> {
        let mut url = self.endpoint(&format!("tv/{id}"))?;
        url.query_pairs_mut()
            .append_pair("append_to_response", "external_ids,alternative_titles")
            .append_pair("language", DEFAULT_LANGUAGE);
        let not_found = format!("TMDB não encontrou a série #{id}");
        self.fetch_json(url, Some(not_found)).await
    }

    async fn fetch_tv_item(&self, id: u64) -> Result<MediaItem> {
        let dto = self.fetch_tv_details(id).await?;
        map_tv_details(dto, id)
    }

    async fn fetch_season_episodes(
        &self,
        tv_id: u64,
        season_number: u32,
    ) -> Result<Vec<ContentUnit>> {
        let mut url = self.endpoint(&format!("tv/{tv_id}/season/{season_number}"))?;
        url.query_pairs_mut()
            .append_pair("language", DEFAULT_LANGUAGE);
        let dto: SeasonDetailsDto = self.fetch_json(url, None).await?;
        let mut units: Vec<ContentUnit> = dto
            .episodes
            .into_iter()
            .filter(|episode| episode.episode_number > 0)
            .map(|episode| {
                let season = episode.season_number.unwrap_or(season_number);
                let number = episode.episode_number;
                let title =
                    clean_optional(episode.name).unwrap_or_else(|| format!("Episódio {number}"));
                ContentUnit::Episode {
                    id: format!("tmdb:tv:{tv_id}:S{season:02}E{number:02}"),
                    season,
                    number: number as f32,
                    title,
                    air_date: clean_optional(episode.air_date),
                    synopsis: clean_optional(episode.overview),
                    thumbnail_url: image_url(episode.still_path.as_deref(), "w300"),
                }
            })
            .collect();
        units.sort_by(|left, right| {
            let ContentUnit::Episode {
                season: left_season,
                number: left_number,
                ..
            } = left;
            let ContentUnit::Episode {
                season: right_season,
                number: right_number,
                ..
            } = right;
            left_season
                .cmp(right_season)
                .then_with(|| left_number.total_cmp(right_number))
        });
        Ok(units)
    }
}

#[async_trait]
impl MetadataProvider for TmdbProvider {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn name(&self) -> &str {
        DISPLAY_NAME
    }

    fn supports(&self, media_type: Option<MediaType>) -> bool {
        matches!(
            media_type,
            None | Some(MediaType::Movie) | Some(MediaType::Series)
        )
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

        let kinds: &[&str] = match media_type {
            None => &["movie", "tv"],
            Some(MediaType::Movie) => &["movie"],
            Some(MediaType::Series) => &["tv"],
            Some(other) => {
                return Err(MythraError::UnsupportedMediaType(format!(
                    "TMDB não fornece metadados para '{other}'"
                )));
            }
        };
        let page = options.page();
        let language = match options
            .language_code()
            .and_then(crate::models::normalize_language_code)
            .as_deref()
        {
            Some("en") => "en-US",
            Some("es") => "es-ES",
            Some("ja") => "ja-JP",
            _ => DEFAULT_LANGUAGE,
        };

        let results = join_all(
            kinds.iter().map(|kind| {
                self.search_kind_multilingual(query, kind, page, Some(language))
            }),
        )
        .await;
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
                        "busca no TMDB falhou para este catálogo"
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

    async fn discover(&self, media_type: MediaType, page: usize) -> Result<Vec<MediaItem>> {
        let kind = match media_type {
            MediaType::Movie => "movie",
            MediaType::Series => "tv",
            MediaType::Anime => {
                return Err(MythraError::UnsupportedMediaType(
                    "TMDB não fornece metadados para 'anime'".to_owned(),
                ));
            }
        };
        self.discover_kind(kind, page, &[]).await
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
        let kind = match media_type {
            MediaType::Movie => "movie",
            MediaType::Series => "tv",
            MediaType::Anime => {
                return Err(MythraError::UnsupportedMediaType(
                    "TMDB não fornece metadados para 'anime'".to_owned(),
                ));
            }
        };
        let Some(genre) = options.genre() else {
            return self.discover_kind(kind, page, &[]).await;
        };
        let genre_ids = tmdb_genre_ids_for_label(kind, genre);
        if genre_ids.is_empty() {
            // Gênero sem ID direto no TMDB para este tipo: busca a página geral
            // e filtra localmente para nunca misturar gêneros na fileira.
            let items = self.discover_kind(kind, page, &[]).await?;
            return Ok(items
                .into_iter()
                .filter(|item| genre_matches(&item.genres, genre))
                .collect());
        }
        self.discover_kind(kind, page, &genre_ids).await
    }

    async fn get_details(&self, id: &str) -> Result<MediaItem> {
        match parse_tmdb_lookup(id)? {
            TmdbLookup::Typed { kind, id } => match kind {
                TmdbKind::Movie => self.fetch_movie_details(id).await,
                TmdbKind::Tv => self.fetch_tv_item(id).await,
            },
            TmdbLookup::Raw(id) => match self.fetch_movie_details(id).await {
                Ok(item) => Ok(item),
                Err(MythraError::NotFound(_)) => self.fetch_tv_item(id).await,
                Err(error) => Err(error),
            },
        }
    }

    fn supports_episode_catalog(&self) -> bool {
        true
    }

    async fn get_episodes(&self, media_id: &str) -> Result<Vec<ContentUnit>> {
        let (kind, id) = match parse_tmdb_lookup(media_id)? {
            TmdbLookup::Typed { kind, id } => (kind, id),
            TmdbLookup::Raw(id) => (TmdbKind::Tv, id),
        };
        if kind != TmdbKind::Tv {
            return Err(MythraError::UnsupportedMediaType(format!(
                "TMDB só lista episódios de séries; '{media_id}' é um filme"
            )));
        }
        let details = self.fetch_tv_details(id).await?;
        let mut seasons: Vec<u32> = details
            .seasons
            .into_iter()
            .map(|season| season.season_number)
            .collect();
        seasons.sort_unstable();
        seasons.dedup();

        let results = join_all(
            seasons
                .iter()
                .map(|season| self.fetch_season_episodes(id, *season)),
        )
        .await;
        let mut units = Vec::new();
        let mut first_error = None;
        for result in results {
            match result {
                Ok(mut found) => units.append(&mut found),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        if units.is_empty() {
            if let Some(error) = first_error {
                return Err(error);
            }
        }
        Ok(units)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TmdbKind {
    Movie,
    Tv,
}

enum TmdbLookup {
    Typed { kind: TmdbKind, id: u64 },
    Raw(u64),
}

fn parse_numeric_id(raw: &str, original: &str) -> Result<u64> {
    raw.trim()
        .parse::<u64>()
        .ok()
        .filter(|value| *value > 0)
        .ok_or_else(|| {
            MythraError::InvalidInput(format!(
                "id TMDB inválido '{original}'; use tmdb:{{id}} (filme) ou tmdb:tv:{{id}} (série)"
            ))
        })
}

fn parse_tmdb_lookup(id: &str) -> Result<TmdbLookup> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(MythraError::InvalidInput(
            "o id do TMDB não pode ser vazio".to_owned(),
        ));
    }
    let Some(rest) = trimmed.strip_prefix("tmdb:") else {
        if trimmed.chars().all(|character| character.is_ascii_digit()) {
            return Ok(TmdbLookup::Raw(parse_numeric_id(trimmed, trimmed)?));
        }
        return Err(MythraError::InvalidInput(format!(
            "id TMDB inválido '{id}'; use tmdb:{{id}} (filme) ou tmdb:tv:{{id}} (série)"
        )));
    };

    if let Some((prefix, raw_id)) = rest.split_once(':') {
        let kind = match prefix.trim().to_ascii_lowercase().as_str() {
            "movie" | "filme" => TmdbKind::Movie,
            "tv" | "series" | "serie" => TmdbKind::Tv,
            other => {
                return Err(MythraError::InvalidInput(format!(
                    "id TMDB inválido '{id}': prefixo '{other}' desconhecido (use tmdb:tv:... para séries)"
                )));
            }
        };
        return Ok(TmdbLookup::Typed {
            kind,
            id: parse_numeric_id(raw_id, id)?,
        });
    }

    Ok(TmdbLookup::Typed {
        kind: TmdbKind::Movie,
        id: parse_numeric_id(rest, id)?,
    })
}

// -------------------------------------------------------------------------
// DTOs e mapeamento
// -------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct SearchMovieResponse {
    #[serde(default)]
    results: Vec<SearchMovieDto>,
}

#[derive(Debug, Deserialize)]
struct SearchMovieDto {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    vote_count: Option<u64>,
    #[serde(default)]
    popularity: Option<f64>,
    #[serde(default)]
    genre_ids: Vec<u32>,
}

#[derive(Debug, Deserialize)]
struct SearchTvResponse {
    #[serde(default)]
    results: Vec<SearchTvDto>,
}

#[derive(Debug, Deserialize)]
struct SearchTvDto {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    vote_count: Option<u64>,
    #[serde(default)]
    popularity: Option<f64>,
    #[serde(default)]
    genre_ids: Vec<u32>,
}

#[derive(Debug, Deserialize)]
struct ExternalIdsDto {
    #[serde(default)]
    imdb_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AlternativeTitleDto {
    #[serde(default)]
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MovieAlternativeTitlesDto {
    #[serde(default)]
    titles: Vec<AlternativeTitleDto>,
}

#[derive(Debug, Deserialize)]
struct TvAlternativeTitlesDto {
    #[serde(default)]
    results: Vec<AlternativeTitleDto>,
}

#[derive(Debug, Deserialize)]
struct GenreDto {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MovieDetailsDto {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    original_title: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    imdb_id: Option<String>,
    #[serde(default)]
    external_ids: Option<ExternalIdsDto>,
    #[serde(default)]
    alternative_titles: Option<MovieAlternativeTitlesDto>,
    #[serde(default)]
    genres: Vec<GenreDto>,
}

#[derive(Debug, Deserialize)]
struct SeasonSummaryDto {
    #[serde(default)]
    season_number: u32,
}

#[derive(Debug, Deserialize)]
struct TvDetailsDto {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    original_name: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    poster_path: Option<String>,
    #[serde(default)]
    backdrop_path: Option<String>,
    #[serde(default)]
    first_air_date: Option<String>,
    #[serde(default)]
    vote_average: Option<f64>,
    #[serde(default)]
    external_ids: Option<ExternalIdsDto>,
    #[serde(default)]
    alternative_titles: Option<TvAlternativeTitlesDto>,
    #[serde(default)]
    genres: Vec<GenreDto>,
    #[serde(default)]
    seasons: Vec<SeasonSummaryDto>,
}

#[derive(Debug, Deserialize)]
struct SeasonDetailsDto {
    #[serde(default)]
    episodes: Vec<EpisodeDto>,
}

#[derive(Debug, Deserialize)]
struct EpisodeDto {
    #[serde(default)]
    episode_number: u32,
    #[serde(default)]
    season_number: Option<u32>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    still_path: Option<String>,
    #[serde(default)]
    air_date: Option<String>,
}

fn rating_from(value: Option<f64>) -> Option<f64> {
    value.filter(|rating| rating.is_finite())
}

fn title_rank_any(query: &str, item: &MediaItem) -> u8 {
    item.alternative_titles
        .iter()
        .map(String::as_str)
        .chain(item.romaji_title.iter().map(String::as_str))
        .chain(item.native_title.iter().map(String::as_str))
        .chain(std::iter::once(item.title.as_str()))
        .map(|candidate| title_match_rank(query, candidate))
        .min()
        .unwrap_or(3)
}

fn merge_search_variant(target: &mut MediaItem, other: MediaItem) {
    if target.synopsis.is_none() {
        target.synopsis = other.synopsis;
    }
    if target.poster_url.is_none() {
        target.poster_url = other.poster_url;
    }
    if target.banner_url.is_none() {
        target.banner_url = other.banner_url;
    }
    if target.year.is_none() {
        target.year = other.year;
    }
    if target.rating.is_none() {
        target.rating = other.rating;
    }
    if target.language.is_none() {
        target.language = other.language;
    }
    for genre in other.genres {
        if !target
            .genres
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&genre))
        {
            target.genres.push(genre);
        }
    }
    let mut candidates = vec![other.title];
    candidates.extend(other.alternative_titles);
    for candidate in candidates {
        let trimmed = candidate.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(&target.title) {
            continue;
        }
        if !target
            .alternative_titles
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(trimmed))
        {
            target.alternative_titles.push(trimmed.to_owned());
        }
    }
    target.alternative_titles.sort();
    target.alternative_titles.dedup();
}

fn tmdb_genre_name(id: u32) -> Option<&'static str> {
    match id {
        28 => Some("Ação"),
        12 => Some("Aventura"),
        16 => Some("Animação"),
        35 => Some("Comédia"),
        80 => Some("Crime"),
        99 => Some("Documentário"),
        18 => Some("Drama"),
        10751 => Some("Família"),
        14 => Some("Fantasia"),
        36 => Some("História"),
        27 => Some("Terror"),
        10402 => Some("Música"),
        9648 => Some("Mistério"),
        10749 => Some("Romance"),
        878 => Some("Ficção Científica"),
        10770 => Some("Cinema TV"),
        53 => Some("Suspense"),
        10752 => Some("Guerra"),
        37 => Some("Faroeste"),
        10759 => Some("Ação e Aventura"),
        10762 => Some("Kids"),
        10763 => Some("Notícias"),
        10764 => Some("Reality"),
        10765 => Some("Ficção Científica"),
        10766 => Some("Novela"),
        10767 => Some("Talk Show"),
        10768 => Some("Guerra e Política"),
        _ => None,
    }
}

/// Mapeia o rótulo normalizado (PT/EN) para os `genre_ids` do TMDB conforme o
/// tipo de catálogo (`movie`/`tv`). Retorna vazio quando o TMDB não possui um
/// gênero direto equivalente para aquele tipo.
fn tmdb_genre_ids_for_label(kind: &str, genre: &str) -> Vec<u32> {
    let key = normalize_genre_key(genre);
    let ids: &[u32] = match (kind, key.as_str()) {
        ("movie", "terror") => &[27],
        ("movie", "familia") => &[10751],
        ("tv", "familia") => &[10751, 10762],
        ("movie", "acao") => &[28],
        ("tv", "acao") => &[10759],
        ("movie", "aventura") => &[12],
        ("tv", "aventura") => &[10759],
        ("movie", "animacao") | ("tv", "animacao") => &[16],
        ("movie", "comedia") | ("tv", "comedia") => &[35],
        ("movie", "crime") | ("tv", "crime") => &[80],
        ("movie", "documentario") | ("tv", "documentario") => &[99],
        ("movie", "drama") | ("tv", "drama") => &[18],
        ("movie", "fantasia") => &[14],
        ("tv", "fantasia") => &[10765],
        ("movie", "ficcao cientifica") => &[878],
        ("tv", "ficcao cientifica") => &[10765],
        ("movie", "guerra") => &[10752],
        ("tv", "guerra") => &[10768],
        ("movie", "misterio") | ("tv", "misterio") => &[9648],
        ("movie", "musica") => &[10402],
        ("movie", "romance") => &[10749],
        ("movie", "suspense") => &[53],
        ("movie", "faroeste") | ("tv", "faroeste") => &[37],
        ("movie", "historia") => &[36],
        _ => &[],
    };
    ids.to_vec()
}

fn tmdb_genre_names(ids: &[u32]) -> Vec<String> {
    let mut genres = Vec::new();
    for id in ids {
        if let Some(name) = tmdb_genre_name(*id) {
            if !genres.iter().any(|existing: &String| existing == name) {
                genres.push(name.to_owned());
            }
        }
    }
    genres
}

fn detail_genre_names(genres: Vec<GenreDto>) -> Vec<String> {
    let mut names: Vec<String> = genres
        .into_iter()
        .filter_map(|genre| clean_optional(genre.name))
        .collect();
    names.sort();
    names.dedup();
    names
}

fn title_or_alt_rank(
    query: &str,
    title: Option<&str>,
    original: Option<&str>,
    vote_count: Option<u64>,
    popularity: Option<f64>,
) -> u8 {
    let rank = [title, original]
        .into_iter()
        .flatten()
        .map(|candidate| title_match_rank(query, candidate))
        .min()
        .unwrap_or(3);
    let established = vote_count.unwrap_or(0) >= 200 || popularity.unwrap_or(0.0) >= 5.0;
    if !established && rank <= 1 {
        // Evita títulos obscuros/sem tração dominando os primeiros lugares.
        rank + 1
    } else {
        rank
    }
}

fn sort_movie_dtos(query: &str, items: &mut [SearchMovieDto]) {
    items.sort_by(|left, right| {
        title_or_alt_rank(
            query,
            left.title.as_deref(),
            left.original_title.as_deref(),
            left.vote_count,
            left.popularity,
        )
        .cmp(&title_or_alt_rank(
            query,
            right.title.as_deref(),
            right.original_title.as_deref(),
            right.vote_count,
            right.popularity,
        ))
        .then_with(|| {
            right
                .vote_count
                .unwrap_or(0)
                .cmp(&left.vote_count.unwrap_or(0))
        })
        .then_with(|| {
            right
                .popularity
                .unwrap_or(0.0)
                .total_cmp(&left.popularity.unwrap_or(0.0))
        })
        .then_with(|| {
            right
                .vote_average
                .unwrap_or(0.0)
                .total_cmp(&left.vote_average.unwrap_or(0.0))
        })
    });
}

fn sort_tv_dtos(query: &str, items: &mut [SearchTvDto]) {
    items.sort_by(|left, right| {
        title_or_alt_rank(
            query,
            left.name.as_deref(),
            left.original_name.as_deref(),
            left.vote_count,
            left.popularity,
        )
        .cmp(&title_or_alt_rank(
            query,
            right.name.as_deref(),
            right.original_name.as_deref(),
            right.vote_count,
            right.popularity,
        ))
        .then_with(|| {
            right
                .vote_count
                .unwrap_or(0)
                .cmp(&left.vote_count.unwrap_or(0))
        })
        .then_with(|| {
            right
                .popularity
                .unwrap_or(0.0)
                .total_cmp(&left.popularity.unwrap_or(0.0))
        })
        .then_with(|| {
            right
                .vote_average
                .unwrap_or(0.0)
                .total_cmp(&left.vote_average.unwrap_or(0.0))
        })
    });
}

fn map_search_movie(dto: SearchMovieDto) -> Option<MediaItem> {
    if dto.id == 0 {
        return None;
    }
    let original = clean_optional(dto.original_title);
    let title = clean_optional(dto.title)
        .or_else(|| original.clone())
        .unwrap_or_else(|| format!("Filme TMDB #{}", dto.id));
    let tmdb_id = dto.id.to_string();
    let genres = tmdb_genre_names(&dto.genre_ids);
    let mut alternative_titles = Vec::new();
    push_alternative(&mut alternative_titles, original, &title);
    let mut item = MediaItem {
        id: format!("tmdb:{}", dto.id),
        external_ids: HashMap::new(),
        tmdb_id: None,
        imdb_id: None,
        anilist_id: None,
        title,
        synopsis: clean_optional(dto.overview),
        poster_url: image_url(dto.poster_path.as_deref(), "w500"),
        banner_url: image_url(dto.backdrop_path.as_deref(), "w1280"),
        alternative_titles,
        year: parse_year(dto.release_date.as_deref()),
        rating: rating_from(dto.vote_average),
        language: None,
        cache_warning: None,
        romaji_title: None,
        native_title: None,
        episodes_count: None,
        format: None,
        genres,
        media_type: MediaType::Movie,
        provider_id: PROVIDER_ID.to_owned(),
    };
    apply_canonical_ids(&mut item, &tmdb_id, None);
    Some(item)
}

fn map_search_tv(dto: SearchTvDto) -> Option<MediaItem> {
    if dto.id == 0 {
        return None;
    }
    let original = clean_optional(dto.original_name);
    let title = clean_optional(dto.name)
        .or_else(|| original.clone())
        .unwrap_or_else(|| format!("Série TMDB #{}", dto.id));
    let tmdb_id = dto.id.to_string();
    let genres = tmdb_genre_names(&dto.genre_ids);
    let mut alternative_titles = Vec::new();
    push_alternative(&mut alternative_titles, original, &title);
    let mut item = MediaItem {
        id: format!("tmdb:tv:{}", dto.id),
        external_ids: HashMap::new(),
        tmdb_id: None,
        imdb_id: None,
        anilist_id: None,
        title,
        synopsis: clean_optional(dto.overview),
        poster_url: image_url(dto.poster_path.as_deref(), "w500"),
        banner_url: image_url(dto.backdrop_path.as_deref(), "w1280"),
        alternative_titles,
        year: parse_year(dto.first_air_date.as_deref()),
        rating: rating_from(dto.vote_average),
        language: None,
        cache_warning: None,
        romaji_title: None,
        native_title: None,
        episodes_count: None,
        format: None,
        genres,
        media_type: MediaType::Series,
        provider_id: PROVIDER_ID.to_owned(),
    };
    apply_canonical_ids(&mut item, &tmdb_id, None);
    Some(item)
}

fn imdb_from_external(
    direct: Option<String>,
    external_ids: Option<ExternalIdsDto>,
) -> Option<String> {
    clean_optional(direct).or_else(|| clean_optional(external_ids.and_then(|ids| ids.imdb_id)))
}

fn map_movie_details(dto: MovieDetailsDto, requested_id: u64) -> Result<MediaItem> {
    let id = if dto.id == 0 { requested_id } else { dto.id };
    let original = clean_optional(dto.original_title);
    let title = clean_optional(dto.title)
        .or_else(|| original.clone())
        .ok_or_else(|| {
            MythraError::InvalidResponse(format!(
                "TMDB retornou detalhes sem título para o filme #{id}"
            ))
        })?;
    let tmdb_id = id.to_string();
    let imdb_id = imdb_from_external(dto.imdb_id, dto.external_ids);
    let mut alternative_titles = Vec::new();
    push_alternative(&mut alternative_titles, original, &title);
    if let Some(alt) = dto.alternative_titles {
        for entry in alt.titles {
            push_alternative(&mut alternative_titles, entry.title, &title);
        }
    }
    let genres = detail_genre_names(dto.genres);
    let mut item = MediaItem {
        id: format!("tmdb:{id}"),
        external_ids: HashMap::new(),
        tmdb_id: None,
        imdb_id: None,
        anilist_id: None,
        title,
        synopsis: clean_optional(dto.overview),
        poster_url: image_url(dto.poster_path.as_deref(), "w500"),
        banner_url: image_url(dto.backdrop_path.as_deref(), "w1280"),
        alternative_titles,
        year: parse_year(dto.release_date.as_deref()),
        rating: rating_from(dto.vote_average),
        language: None,
        cache_warning: None,
        romaji_title: None,
        native_title: None,
        episodes_count: None,
        format: None,
        genres,
        media_type: MediaType::Movie,
        provider_id: PROVIDER_ID.to_owned(),
    };
    apply_canonical_ids(&mut item, &tmdb_id, imdb_id);
    Ok(item)
}

fn map_tv_details(dto: TvDetailsDto, requested_id: u64) -> Result<MediaItem> {
    let id = if dto.id == 0 { requested_id } else { dto.id };
    let original = clean_optional(dto.original_name);
    let title = clean_optional(dto.name)
        .or_else(|| original.clone())
        .ok_or_else(|| {
            MythraError::InvalidResponse(format!(
                "TMDB retornou detalhes sem título para a série #{id}"
            ))
        })?;
    let tmdb_id = id.to_string();
    let imdb_id = imdb_from_external(None, dto.external_ids);
    let mut alternative_titles = Vec::new();
    push_alternative(&mut alternative_titles, original, &title);
    if let Some(alt) = dto.alternative_titles {
        for entry in alt.results {
            push_alternative(&mut alternative_titles, entry.title, &title);
        }
    }
    let genres = detail_genre_names(dto.genres);
    let mut item = MediaItem {
        id: format!("tmdb:tv:{id}"),
        external_ids: HashMap::new(),
        tmdb_id: None,
        imdb_id: None,
        anilist_id: None,
        title,
        synopsis: clean_optional(dto.overview),
        poster_url: image_url(dto.poster_path.as_deref(), "w500"),
        banner_url: image_url(dto.backdrop_path.as_deref(), "w1280"),
        alternative_titles,
        year: parse_year(dto.first_air_date.as_deref()),
        rating: rating_from(dto.vote_average),
        language: None,
        cache_warning: None,
        romaji_title: None,
        native_title: None,
        episodes_count: None,
        format: None,
        genres,
        media_type: MediaType::Series,
        provider_id: PROVIDER_ID.to_owned(),
    };
    apply_canonical_ids(&mut item, &tmdb_id, imdb_id);
    Ok(item)
}

async fn read_body_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!("TMDB: erro ao ler a resposta: {error}"))
        })?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::InvalidResponse(format!(
                "resposta do TMDB excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Query, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    #[derive(Clone, Default)]
    struct MockState {
        requests: Arc<Mutex<Vec<String>>>,
    }

    async fn mock_tmdb(
        State(state): State<MockState>,
        headers: HeaderMap,
        Query(query): Query<std::collections::BTreeMap<String, String>>,
        uri: axum::http::Uri,
    ) -> Response {
        state.requests.lock().unwrap().push(format!(
            "{}?{}",
            uri.path(),
            uri.query().unwrap_or("")
        ));

        let bearer_ok = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value == "Bearer eyJhbGciOiJIUzI1NiJ9.test.sig");
        let api_key_ok = query.get("api_key").map(String::as_str) == Some("v3-key");
        if !bearer_ok && !api_key_ok {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"status_message": "invalid api key"})),
            )
                .into_response();
        }

        match uri.path() {
            "/configuration" => {
                Json(json!({"images": {"base_url": "http://image"}})).into_response()
            }
            "/search/movie" => {
                let requested_query = query
                    .get("query")
                    .map(String::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_lowercase();
                if requested_query == "a cabana" || requested_query == "the shack" {
                    let language = query.get("language").map(String::as_str).unwrap_or_default();
                    let title = if language == "pt-BR" { "A Cabana" } else { "The Shack" };
                    return Json(json!({
                        "results": [{
                            "id": 5000,
                            "title": title,
                            "original_title": "The Shack",
                            "overview": "Um homem encontra esperança em uma cabana.",
                            "poster_path": "/shack.jpg",
                            "backdrop_path": "/shack-b.jpg",
                            "release_date": "2017-03-03",
                            "vote_average": 8.1,
                            "vote_count": 4200,
                            "popularity": 55.0,
                            "genre_ids": [18]
                        }]
                    }))
                    .into_response();
                }
                Json(json!({
                "results": [{
                    "id": 550,
                    "title": "Clube da Luta",
                    "original_title": "Fight Club",
                    "overview": "Um homem insone conhece Tyler.",
                    "poster_path": "/p.jpg",
                    "backdrop_path": "/b.jpg",
                    "release_date": "1999-10-15",
                    "vote_average": 8.4,
                    "vote_count": 28000,
                    "popularity": 70.5
                }]
            }))
            .into_response()
            }
            "/search/tv" => Json(json!({
                "results": [{
                    "id": 1399,
                    "name": "A Guerra dos Tronos",
                    "original_name": "Game of Thrones",
                    "overview": "Nobres disputam o trono.",
                    "poster_path": "/tv.jpg",
                    "backdrop_path": "/tv-b.jpg",
                    "first_air_date": "2011-04-17",
                    "vote_average": 8.2,
                    "vote_count": 23000,
                    "popularity": 80.0
                }]
            }))
            .into_response(),
            "/discover/movie" => Json(json!({
                "results": [{
                    "id": 603,
                    "title": "Matrix",
                    "original_title": "The Matrix",
                    "overview": "Um hacker descobre a verdade.",
                    "poster_path": "/matrix.jpg",
                    "backdrop_path": "/matrix-b.jpg",
                    "release_date": "1999-03-31",
                    "vote_average": 8.2,
                    "vote_count": 25000,
                    "popularity": 95.0
                }]
            }))
            .into_response(),
            "/discover/tv" => Json(json!({
                "results": [{
                    "id": 66732,
                    "name": "Stranger Things",
                    "original_name": "Stranger Things",
                    "overview": "Crianças enfrentam o sobrenatural.",
                    "poster_path": "/st.jpg",
                    "backdrop_path": "/st-b.jpg",
                    "first_air_date": "2016-07-15",
                    "vote_average": 8.6,
                    "vote_count": 17000,
                    "popularity": 120.0
                }]
            }))
            .into_response(),
            "/movie/550" => Json(json!({
                "id": 550,
                "title": "Clube da Luta",
                "original_title": "Fight Club",
                "overview": "Um homem insone conhece Tyler.",
                "poster_path": "/p.jpg",
                "backdrop_path": "/b.jpg",
                "release_date": "1999-10-15",
                "vote_average": 8.4,
                "external_ids": {"imdb_id": "tt0137523"},
                "alternative_titles": {
                    "titles": [
                        {"iso_3166_1": "PT", "title": "Clube de Combate"},
                        {"iso_3166_1": "BR", "title": "Clube da Luta"}
                    ]
                }
            }))
            .into_response(),
            "/tv/1399" => Json(json!({
                "id": 1399,
                "name": "A Guerra dos Tronos",
                "original_name": "Game of Thrones",
                "overview": "Nobres disputam o trono.",
                "poster_path": "/tv.jpg",
                "backdrop_path": "/tv-b.jpg",
                "first_air_date": "2011-04-17",
                "vote_average": 8.2,
                "external_ids": {"imdb_id": "tt0944947"},
                "alternative_titles": {
                    "results": [
                        {"iso_3166_1": "US", "title": "Game of Thrones"}
                    ]
                },
                "seasons": [{"season_number": 1}]
            }))
            .into_response(),
            "/tv/1399/season/1" => Json(json!({
                "episodes": [{
                    "episode_number": 1,
                    "season_number": 1,
                    "name": "O Inverno Está Chegando",
                    "overview": "Ned aceita ser a Mão do Rei.",
                    "still_path": "/still1.jpg",
                    "air_date": "2011-04-17"
                }, {
                    "episode_number": 2,
                    "season_number": 1,
                    "name": "A Estrada Real",
                    "overview": "Catelyn investiga.",
                    "still_path": "/still2.jpg",
                    "air_date": "2011-04-24"
                }]
            }))
            .into_response(),
            _ => (
                StatusCode::NOT_FOUND,
                Json(json!({"status_message": "not found"})),
            )
                .into_response(),
        }
    }

    async fn spawn_mock() -> (String, MockState, JoinHandle<()>) {
        let state = MockState::default();
        let app = Router::new()
            .fallback(get(mock_tmdb))
            .with_state(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), state, handle)
    }

    #[test]
    fn search_ranking_prioritizes_exact_title_then_popularity() {
        let dto = |id: u64, title: &str, votes: u64, popularity: f64| SearchMovieDto {
            id,
            title: Some(title.to_owned()),
            original_title: None,
            overview: None,
            poster_path: None,
            backdrop_path: None,
            release_date: None,
            vote_average: Some(7.5),
            vote_count: Some(votes),
            popularity: Some(popularity),
            genre_ids: Vec::new(),
        };
        let mut results = vec![
            dto(1, "Matrix Reloaded", 9000, 60.0),
            dto(2, "Matrix", 15000, 30.0),
            dto(3, "The Matrix", 25000, 80.0),
            dto(4, "Matrix Resurrections", 5000, 40.0),
            dto(5, "Matrix", 100, 1.0),
        ];
        sort_movie_dtos("Matrix", &mut results);
        let ids: Vec<u64> = results.iter().map(|item| item.id).collect();
        assert_eq!(ids[0], 3);
        assert_eq!(ids[1], 2);
        assert_eq!(ids[2], 1);
        assert_eq!(ids[3], 4);
        assert_eq!(ids[4], 5);
    }

    #[tokio::test]
    async fn discover_uses_popular_catalog_with_pagination_against_mock() {
        let (base, state, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider =
            TmdbProvider::with_base_url_and_credential(client, &base, Some("v3-key".into()))
                .unwrap();

        let movies = provider.discover(MediaType::Movie, 2).await.unwrap();
        assert_eq!(movies.len(), 1);
        assert_eq!(movies[0].id, "tmdb:603");
        assert_eq!(movies[0].media_type, MediaType::Movie);
        let series = provider.discover(MediaType::Series, 1).await.unwrap();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0].id, "tmdb:tv:66732");
        assert_eq!(series[0].media_type, MediaType::Series);
        assert!(matches!(
            provider.discover(MediaType::Anime, 1).await,
            Err(MythraError::UnsupportedMediaType(_))
        ));

        let logged = state.requests.lock().unwrap().clone();
        assert!(logged
            .iter()
            .any(|entry| { entry.starts_with("/discover/movie?") && entry.contains("page=2") }));
        assert!(logged
            .iter()
            .any(|entry| { entry.starts_with("/discover/tv?") && entry.contains("page=1") }));
        server.abort();
    }

    #[tokio::test]
    async fn discover_filters_by_genre_ids_and_page_against_mock() {
        let (base, state, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider =
            TmdbProvider::with_base_url_and_credential(client, &base, Some("v3-key".into()))
                .unwrap();

        let movie_options = RequestOptions::default().with_page(3).with_genre("Terror");
        let movies = provider
            .discover_with_options(MediaType::Movie, 3, &movie_options)
            .await
            .unwrap();
        assert_eq!(movies.len(), 1);

        let series_options = RequestOptions::default()
            .with_page(2)
            .with_genre("Para a Família");
        let series = provider
            .discover_with_options(MediaType::Series, 2, &series_options)
            .await
            .unwrap();
        assert_eq!(series.len(), 1);

        let logged = state.requests.lock().unwrap().clone();
        assert!(logged.iter().any(|entry| {
            entry.starts_with("/discover/movie?")
                && entry.contains("page=3")
                && entry.contains("with_genres=27")
        }));
        assert!(logged.iter().any(|entry| {
            entry.starts_with("/discover/tv?")
                && entry.contains("page=2")
                && entry.contains("10751")
                && entry.contains("10762")
        }));
        server.abort();
    }

    #[tokio::test]
    async fn search_details_and_external_ids_against_mock() {
        let (base, state, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = TmdbProvider::with_base_url_and_credential(
            client.clone(),
            &base,
            Some("v3-key".into()),
        )
        .unwrap();
        assert!(provider.is_configured());

        let results = provider.search("fight", None).await.unwrap();
        assert_eq!(results.len(), 2);
        let movie = &results[0];
        assert_eq!(movie.id, "tmdb:550");
        assert_eq!(movie.title, "Clube da Luta");
        assert_eq!(movie.tmdb_id.as_deref(), Some("550"));
        assert_eq!(
            movie.external_ids.get("tmdb").map(String::as_str),
            Some("550")
        );
        assert_eq!(movie.year, Some(1999));
        assert_eq!(movie.rating, Some(8.4));
        assert!(movie
            .alternative_titles
            .iter()
            .any(|title| title == "Fight Club"));
        assert_eq!(
            movie.poster_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w500/p.jpg")
        );
        assert_eq!(
            movie.banner_url.as_deref(),
            Some("https://image.tmdb.org/t/p/w1280/b.jpg")
        );

        let series = &results[1];
        assert_eq!(series.id, "tmdb:tv:1399");
        assert_eq!(series.media_type, MediaType::Series);
        assert_eq!(series.year, Some(2011));
        assert_eq!(series.rating, Some(8.2));

        // Detalhes do filme preenchem imdb_id via external_ids e títulos alternativos.
        let details = provider.get_details("tmdb:550").await.unwrap();
        assert_eq!(details.tmdb_id.as_deref(), Some("550"));
        assert_eq!(details.imdb_id.as_deref(), Some("tt0137523"));
        assert_eq!(
            details.external_ids.get("imdb").map(String::as_str),
            Some("tt0137523")
        );
        assert_eq!(
            details.external_ids.get("imdb_id").map(String::as_str),
            Some("tt0137523")
        );
        assert!(details
            .alternative_titles
            .iter()
            .any(|title| title == "Clube de Combate"));
        assert!(details
            .alternative_titles
            .iter()
            .any(|title| title == "Fight Club"));

        // Detalhes da série + episódios reais.
        let series_details = provider.get_details("tmdb:tv:1399").await.unwrap();
        assert_eq!(series_details.imdb_id.as_deref(), Some("tt0944947"));
        assert_eq!(series_details.title, "A Guerra dos Tronos");
        let episodes = provider.get_episodes("tmdb:tv:1399").await.unwrap();
        assert_eq!(episodes.len(), 2);
        match &episodes[0] {
            ContentUnit::Episode {
                id,
                season,
                number,
                title,
                air_date,
                synopsis,
                thumbnail_url,
            } => {
                assert_eq!(id, "tmdb:tv:1399:S01E01");
                assert_eq!(*season, 1);
                assert_eq!(*number, 1.0);
                assert_eq!(title, "O Inverno Está Chegando");
                assert_eq!(air_date.as_deref(), Some("2011-04-17"));
                assert_eq!(synopsis.as_deref(), Some("Ned aceita ser a Mão do Rei."));
                assert_eq!(
                    thumbnail_url.as_deref(),
                    Some("https://image.tmdb.org/t/p/w300/still1.jpg")
                );
            }
        }

        provider.test_connection().await.unwrap();

        // Bearer Token v4 usa Authorization em vez de api_key.
        let bearer = TmdbProvider::with_base_url_and_credential(
            client,
            &base,
            Some("eyJhbGciOiJIUzI1NiJ9.test.sig".into()),
        )
        .unwrap();
        bearer.test_connection().await.unwrap();

        // Requisições de detalhes incluem append_to_response.
        let logged = state.requests.lock().unwrap().clone();
        assert!(logged.iter().any(|entry| {
            entry.starts_with("/movie/550?")
                && (entry.contains("append_to_response=external_ids%2Calternative_titles")
                    || entry.contains("append_to_response=external_ids,alternative_titles"))
        }));
        server.abort();
    }

    #[tokio::test]
    async fn search_merges_pt_br_and_en_us_variants_by_tmdb_id() {
        let (base, _state, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = TmdbProvider::with_base_url_and_credential(
            client,
            &base,
            Some("v3-key".into()),
        )
        .unwrap();

        let pt = provider
            .search("A Cabana", Some(MediaType::Movie))
            .await
            .unwrap();
        assert_eq!(pt.len(), 1);
        assert_eq!(pt[0].id, "tmdb:5000");
        assert_eq!(pt[0].title, "A Cabana");
        assert!(pt[0]
            .alternative_titles
            .iter()
            .any(|title| title == "The Shack"));
        assert!(pt[0].genres.iter().any(|genre| genre == "Drama"));

        let en = provider
            .search("The Shack", Some(MediaType::Movie))
            .await
            .unwrap();
        assert_eq!(en.len(), 1);
        assert_eq!(en[0].id, pt[0].id);
        assert_eq!(en[0].title, "A Cabana");
        assert!(en[0]
            .alternative_titles
            .iter()
            .any(|title| title == "The Shack"));
        server.abort();
    }

    #[tokio::test]
    async fn errors_and_parse_rules() {
        let (base, _state, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();
        let provider =
            TmdbProvider::with_base_url_and_credential(client.clone(), &base, Some("bad".into()))
                .unwrap();
        assert!(matches!(
            provider.search("x", Some(MediaType::Movie)).await,
            Err(MythraError::UpstreamStatus { status: 401, .. })
        ));

        let provider =
            TmdbProvider::with_base_url_and_credential(client, &base, Some("v3-key".into()))
                .unwrap();
        assert!(matches!(
            provider.search("x", Some(MediaType::Anime)).await,
            Err(MythraError::UnsupportedMediaType(_))
        ));
        assert!(matches!(
            provider.get_details("tmdb:tv:abc").await,
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            provider.get_details("tmdb:tv:999").await,
            Err(MythraError::NotFound(_))
        ));
        assert!(matches!(
            provider.get_episodes("tmdb:550").await,
            Err(MythraError::UnsupportedMediaType(_))
        ));
        server.abort();
    }

    #[tokio::test]
    async fn unconfigured_provider_reports_config_error() {
        let client = Client::builder().no_proxy().build().unwrap();
        let provider = TmdbProvider::with_credential(client, None).unwrap();
        assert!(!provider.is_configured());
        assert!(matches!(
            provider.search("matrix", Some(MediaType::Movie)).await,
            Err(MythraError::Config(_))
        ));
        assert!(matches!(
            provider.test_connection().await,
            Err(MythraError::Config(_))
        ));
    }

    #[test]
    fn parse_lookup_forms() {
        assert!(matches!(
            parse_tmdb_lookup("tmdb:tv:1399").unwrap(),
            TmdbLookup::Typed {
                kind: TmdbKind::Tv,
                id: 1399
            }
        ));
        assert!(matches!(
            parse_tmdb_lookup("tmdb:550").unwrap(),
            TmdbLookup::Typed {
                kind: TmdbKind::Movie,
                id: 550
            }
        ));
        assert!(matches!(
            parse_tmdb_lookup("550").unwrap(),
            TmdbLookup::Raw(550)
        ));
        let _: Value = json!({});
    }
}
