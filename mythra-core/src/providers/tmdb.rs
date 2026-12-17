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
use crate::models::{ContentUnit, MediaItem, MediaType};
use crate::traits::MetadataProvider;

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
    if raw.len() < 4 {
        return None;
    }
    raw[..4].parse::<u32>().ok()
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

    async fn search_kind(&self, query: &str, kind: &str) -> Result<Vec<MediaItem>> {
        let mut url = self.endpoint(&format!("search/{kind}"))?;
        url.query_pairs_mut()
            .append_pair("query", query)
            .append_pair("language", DEFAULT_LANGUAGE)
            .append_pair("include_adult", "false");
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
        units.sort_by(|left, right| match (left, right) {
            (
                ContentUnit::Episode {
                    season: left_season,
                    number: left_number,
                    ..
                },
                ContentUnit::Episode {
                    season: right_season,
                    number: right_number,
                    ..
                },
            ) => left_season
                .cmp(right_season)
                .then_with(|| left_number.total_cmp(right_number)),
            _ => std::cmp::Ordering::Equal,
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

fn map_search_movie(dto: SearchMovieDto) -> Option<MediaItem> {
    if dto.id == 0 {
        return None;
    }
    let original = clean_optional(dto.original_title);
    let title = clean_optional(dto.title)
        .or_else(|| original.clone())
        .unwrap_or_else(|| format!("Filme TMDB #{}", dto.id));
    let tmdb_id = dto.id.to_string();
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
            "/search/movie" => Json(json!({
                "results": [{
                    "id": 550,
                    "title": "Clube da Luta",
                    "original_title": "Fight Club",
                    "overview": "Um homem insone conhece Tyler.",
                    "poster_path": "/p.jpg",
                    "backdrop_path": "/b.jpg",
                    "release_date": "1999-10-15",
                    "vote_average": 8.4
                }]
            }))
            .into_response(),
            "/search/tv" => Json(json!({
                "results": [{
                    "id": 1399,
                    "name": "A Guerra dos Tronos",
                    "original_name": "Game of Thrones",
                    "overview": "Nobres disputam o trono.",
                    "poster_path": "/tv.jpg",
                    "backdrop_path": "/tv-b.jpg",
                    "first_air_date": "2011-04-17",
                    "vote_average": 8.2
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
            other => panic!("esperava episódio, recebeu {other:?}"),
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
