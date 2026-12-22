//! Modelos unificados consumidos por vídeo, armazenamento e API.
//!
//! A ideia central é que a interface do Mythra nunca dependa do formato de
//! resposta de um provedor específico: tudo é normalizado para estes tipos.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{MythraError, Result};

/// Fração do total a partir da qual um conteúdo é considerado concluído.
///
/// Usada para retirar itens praticamente terminados da lista de "continuar
/// consumindo" (créditos finais, última página de extras etc.).
pub const COMPLETION_THRESHOLD: f64 = 0.95;

/// Tipo unificado de mídia suportado pelo Mythra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaType {
    Movie,
    Series,
    Anime,
}

impl MediaType {
    /// Todos os tipos na ordem canônica.
    pub const ALL: [Self; 3] = [Self::Movie, Self::Series, Self::Anime];

    /// Representação em `snake_case`, igual à usada em JSON e query strings.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Movie => "movie",
            Self::Series => "series",
            Self::Anime => "anime",
        }
    }

    /// `true` para mídias consumidas em vídeo.
    pub const fn is_video(self) -> bool {
        matches!(self, Self::Movie | Self::Series | Self::Anime)
    }
}

impl fmt::Display for MediaType {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for MediaType {
    type Err = MythraError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "movie" => Ok(Self::Movie),
            "series" => Ok(Self::Series),
            "anime" => Ok(Self::Anime),
            other => Err(MythraError::InvalidInput(format!(
                "tipo de mídia desconhecido '{other}'; use um de: movie, series, anime"
            ))),
        }
    }
}

/// Normaliza um código/nome de idioma para a forma canônica usada pela UI
/// (`pt-BR`, `en`, `es`, `ja`). Retorna `None` para valores vazios/desconhecidos.
pub fn normalize_language_code(raw: &str) -> Option<String> {
    let value = raw.trim().to_ascii_lowercase().replace('_', "-");
    if value.is_empty() {
        return None;
    }
    let short = value
        .split(['-', ' ', ','])
        .next()
        .unwrap_or(value.as_str());
    match short {
        "pt" | "por" | "portuguese" | "portugues" | "português" => Some("pt-BR".to_owned()),
        "en" | "eng" | "english" | "ingles" | "inglês" => Some("en".to_owned()),
        "es" | "spa" | "spanish" | "espanhol" | "español" => Some("es".to_owned()),
        "ja" | "jp" | "jpn" | "japanese" | "japones" | "japonês" => Some("ja".to_owned()),
        _ => None,
    }
}

/// Código curto (`pt`, `en`, `es`, `ja`) usado em templates de provedores.
pub fn language_short_code(raw: &str) -> String {
    normalize_language_code(raw)
        .map(|code| code.split('-').next().unwrap_or("").to_owned())
        .unwrap_or_default()
}

/// `true` quando o idioma real do item/capítulo corresponde ao idioma pedido.
pub fn language_matches(preferred: Option<&str>, actual: Option<&str>) -> bool {
    let Some(preferred) = preferred.and_then(normalize_language_code) else {
        return true;
    };
    let Some(actual) = actual.and_then(normalize_language_code) else {
        return false;
    };
    preferred == actual
}

/// Normaliza um rótulo de gênero para uma chave canônica (sem acentos,
/// minúscula) usada para comparar gêneros entre provedores e filtros locais.
pub fn normalize_genre_key(raw: &str) -> String {
    let mut cleaned = String::new();
    for character in raw.trim().chars() {
        let mapped = match character {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' => Some('a'),
            'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => Some('e'),
            'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => Some('i'),
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => Some('o'),
            'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => Some('u'),
            'ç' | 'Ç' => Some('c'),
            _ => None,
        };
        if let Some(mapped) = mapped {
            cleaned.push(mapped);
        } else if character.is_alphanumeric() {
            for lower in character.to_lowercase() {
                cleaned.push(lower);
            }
        } else {
            cleaned.push(' ');
        }
    }
    let key = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    match key.as_str() {
        "terror" | "horror" => "terror".to_owned(),
        "familia" | "family" | "kids" | "para a familia" => "familia".to_owned(),
        "acao" | "action" | "action adventure" | "acao e aventura" => "acao".to_owned(),
        "ficcao cientifica"
        | "sci fi"
        | "science fiction"
        | "sci fi fantasy"
        | "ficcao e fantasia"
        | "ficcao fantasia" => "ficcao cientifica".to_owned(),
        "comedia" | "comedy" => "comedia".to_owned(),
        "drama" => "drama".to_owned(),
        "suspense" | "thriller" => "suspense".to_owned(),
        "animacao" | "animation" => "animacao".to_owned(),
        "aventura" | "adventure" => "aventura".to_owned(),
        "ficcao" | "fantasy" | "fantasia" => "fantasia".to_owned(),
        "misterio" | "mystery" => "misterio".to_owned(),
        "romance" => "romance".to_owned(),
        "crime" => "crime".to_owned(),
        "documentario" | "documentary" => "documentario".to_owned(),
        "guerra" | "war" | "war politics" => "guerra".to_owned(),
        "faroeste" | "western" => "faroeste".to_owned(),
        "musica" | "music" => "musica".to_owned(),
        "historia" | "history" => "historia".to_owned(),
        "slice of life" => "slice of life".to_owned(),
        "sports" | "esportes" => "esportes".to_owned(),
        "supernatural" | "sobrenatural" => "sobrenatural".to_owned(),
        _ => key,
    }
}

/// `true` quando algum gênero do item corresponde ao gênero solicitado.
pub fn genre_matches(item_genres: &[String], requested: &str) -> bool {
    let target = normalize_genre_key(requested);
    if target.is_empty() {
        return true;
    }
    item_genres
        .iter()
        .any(|genre| normalize_genre_key(genre) == target)
}

/// `true` quando o texto identifica o provedor/espelho Torrentio (case-insensitive).
pub fn is_torrentio_label(value: &str) -> bool {
    value.to_ascii_lowercase().contains("torrentio")
}

/// `true` para streams de torrent/magnet que não devem ser oferecidos no Modo TV.
pub fn is_torrent_or_magnet_stream(stream: &StreamSource) -> bool {
    let url = stream.url.trim().to_ascii_lowercase();
    stream.kind == StreamKind::Magnet
        || url.starts_with("magnet:")
        || url.ends_with(".torrent")
        || url.contains(".torrent?")
        || stream.quality.to_ascii_lowercase().contains("torrent")
}

/// Item de mídia normalizado (filme, série ou anime).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaItem {
    /// Identificador opaco dentro do provedor (ex.: `movie:tt0133093`).
    pub id: String,
    /// IDs em sistemas externos (chaves sugeridas: `imdb`, `tmdb`, `anilist`).
    /// Mantém também os aliases `imdb_id`/`tmdb_id`/`anilist_id` para plugins.
    #[serde(default)]
    pub external_ids: HashMap<String, String>,
    /// ID canônico do TMDB (filme ou série), quando conhecido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tmdb_id: Option<String>,
    /// ID canônico do IMDb (ex.: `tt0133093`), quando conhecido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub imdb_id: Option<String>,
    /// ID canônico do AniList (anime), quando conhecido.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anilist_id: Option<String>,
    pub title: String,
    #[serde(default)]
    pub synopsis: Option<String>,
    #[serde(default)]
    pub poster_url: Option<String>,
    #[serde(default)]
    pub banner_url: Option<String>,
    /// Títulos alternativos do catálogo (romaji, inglês, nativo etc.) usados
    /// para encontrar o mesmo conteúdo em provedores de reprodução.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternative_titles: Vec<String>,
    /// Ano de lançamento (quando o provedor de catálogo informa).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    /// Nota/avaliação do catálogo (ex.: `vote_average` do TMDB, 0–10).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rating: Option<f64>,
    /// Idioma principal da obra (código normalizado: `pt-BR`, `en`, `es`, `ja`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// Aviso discreto quando o item veio do cache local por indisponibilidade
    /// temporária do provedor (ex.: espelho fora do ar).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_warning: Option<String>,
    /// Título em romaji informado pelo catálogo (quando disponível).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub romaji_title: Option<String>,
    /// Título nativo informado pelo catálogo (quando disponível).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_title: Option<String>,
    /// Quantidade de episódios informada pelo catálogo (quando disponível).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episodes_count: Option<u32>,
    /// Formato original do catálogo (ex.: `TV`, `MOVIE`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    /// Gêneros/tags reais retornados pelo catálogo (TMDB, AniList, Cinemeta...).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub genres: Vec<String>,
    pub media_type: MediaType,
    /// ID do provedor que produziu este item (ex.: `tmdb`, `cinemeta`, `anilist`).
    pub provider_id: String,
}

impl MediaItem {
    /// Valida os campos mínimos necessários para persistência e roteamento.
    pub fn validate(&self) -> Result<()> {
        if self.id.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "media.id não pode ser vazio".to_owned(),
            ));
        }
        if self.title.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "media.title não pode ser vazio".to_owned(),
            ));
        }
        if self.provider_id.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "media.provider_id não pode ser vazio".to_owned(),
            ));
        }
        Ok(())
    }

    /// Preenche os campos canônicos (`tmdb_id`, `imdb_id`, `anilist_id`) a
    /// partir de `external_ids` (e vice-versa), aceitando aliases legados.
    ///
    /// É idempotente e preserva valores já definidos. Deve ser chamado nos
    /// limites de entrada/saída (provedores, armazenamento e API) para que
    /// itens antigos com apenas `external_ids` continuem funcionando.
    pub fn normalize_canonical_ids(&mut self) {
        fn take(map: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
            keys.iter().find_map(|key| {
                map.get(*key)
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty())
            })
        }

        let tmdb_from_map = take(&self.external_ids, &["tmdb", "tmdb_id", "tmdbid"]);
        let imdb_from_map = take(&self.external_ids, &["imdb", "imdb_id", "imdbid"]);
        let anilist_from_map = take(&self.external_ids, &["anilist", "anilist_id", "anilistid"]);

        if self.tmdb_id.as_deref().is_none_or(|value| value.is_empty()) {
            self.tmdb_id = tmdb_from_map;
        }
        if self.imdb_id.as_deref().is_none_or(|value| value.is_empty()) {
            self.imdb_id = imdb_from_map;
        }
        if self
            .anilist_id
            .as_deref()
            .is_none_or(|value| value.is_empty())
        {
            self.anilist_id = anilist_from_map;
        }

        if let Some(tmdb) = self
            .tmdb_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            self.external_ids
                .entry("tmdb".to_owned())
                .or_insert_with(|| tmdb.to_owned());
            self.external_ids
                .insert("tmdb_id".to_owned(), tmdb.to_owned());
        }
        if let Some(imdb) = self
            .imdb_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            self.external_ids
                .entry("imdb".to_owned())
                .or_insert_with(|| imdb.to_owned());
            self.external_ids
                .insert("imdb_id".to_owned(), imdb.to_owned());
        }
        if let Some(anilist) = self
            .anilist_id
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            self.external_ids
                .entry("anilist".to_owned())
                .or_insert_with(|| anilist.to_owned());
            self.external_ids
                .insert("anilist_id".to_owned(), anilist.to_owned());
        }
    }

    /// Versão consumindo `self` de [`Self::normalize_canonical_ids`].
    pub fn with_canonical_ids(mut self) -> Self {
        self.normalize_canonical_ids();
        self
    }

    /// Valor do ID canônico pedido (`tmdb_id`, `imdb_id`, `anilist_id`),
    /// considerando tanto o campo estruturado quanto `external_ids`.
    pub fn canonical_id(&self, key: &str) -> Option<&str> {
        let direct = match key {
            "tmdb_id" | "tmdb" => self
                .tmdb_id
                .as_deref()
                .or_else(|| self.external_ids.get("tmdb").map(String::as_str))
                .or_else(|| self.external_ids.get("tmdb_id").map(String::as_str)),
            "imdb_id" | "imdb" => self
                .imdb_id
                .as_deref()
                .or_else(|| self.external_ids.get("imdb").map(String::as_str))
                .or_else(|| self.external_ids.get("imdb_id").map(String::as_str)),
            "anilist_id" | "anilist" => self
                .anilist_id
                .as_deref()
                .or_else(|| self.external_ids.get("anilist").map(String::as_str))
                .or_else(|| self.external_ids.get("anilist_id").map(String::as_str)),
            _ => self.external_ids.get(key).map(String::as_str),
        };
        direct.map(str::trim).filter(|value| !value.is_empty())
    }
}

/// Normaliza texto para comparação de títulos (minúsculas, sem pontuação,
/// espaços colapsados).
pub(crate) fn normalize_match_text(value: &str) -> String {
    value
        .chars()
        .flat_map(char::to_lowercase)
        .map(|character| match character {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            'ý' | 'ÿ' => 'y',
            other => other,
        })
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn strip_leading_article(value: &str) -> &str {
    for article in ["the ", "a ", "an ", "o ", "os ", "as ", "um ", "uma "] {
        if let Some(rest) = value.strip_prefix(article) {
            if !rest.is_empty() {
                return rest;
            }
        }
    }
    value
}

/// Ranque de relevância de um título candidato para a consulta:
/// `0` exato, `1` prefixo, `2` contém/todos os termos, `3` sem relação.
pub(crate) fn title_match_rank(query: &str, candidate: &str) -> u8 {
    let query = normalize_match_text(query);
    let candidate = normalize_match_text(candidate);
    if query.is_empty() || candidate.is_empty() {
        return 3;
    }
    let query_core = strip_leading_article(&query);
    let candidate_core = strip_leading_article(&candidate);
    if candidate == query || candidate_core == query_core {
        return 0;
    }
    let starts_with_words = |text: &str, prefix: &str| {
        text == prefix
            || text
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with(' '))
    };
    if starts_with_words(candidate_core, query_core) || starts_with_words(&candidate, &query) {
        return 1;
    }
    let candidate_tokens: Vec<&str> = candidate_core.split_whitespace().collect();
    let query_tokens: Vec<&str> = query_core.split_whitespace().collect();
    if !query_tokens.is_empty()
        && query_tokens
            .iter()
            .all(|token| candidate_tokens.contains(token))
    {
        return 2;
    }
    if candidate.contains(&query) || candidate_core.contains(query_core) {
        return 2;
    }
    3
}

/// Ranque mínimo considerando o título principal e os alternativos do item.
pub(crate) fn item_title_match_rank(item: &MediaItem, query: &str) -> u8 {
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

/// Unidade consumível de uma mídia.
///
/// Unidade de episódio de série/anime.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ContentUnit {
    Episode {
        id: String,
        season: u32,
        number: f32,
        #[serde(default)]
        title: String,
        #[serde(default)]
        air_date: Option<String>,
        /// Sinopse do episódio (quando o catálogo fornece, ex.: TMDB).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        synopsis: Option<String>,
        /// Thumbnail/still do episódio (quando o catálogo fornece, ex.: TMDB).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thumbnail_url: Option<String>,
    },
}

impl ContentUnit {
    /// ID opaco da unidade, usado para pedir streams ou páginas.
    pub fn id(&self) -> &str {
        match self {
            Self::Episode { id, .. } => id,
        }
    }

    /// `true` se for um episódio.
    pub const fn is_episode(&self) -> bool {
        matches!(self, Self::Episode { .. })
    }
}

/// Container/forma do stream de vídeo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamFormat {
    #[default]
    Hls,
    Mp4,
    Mkv,
}

impl StreamFormat {
    /// Representação textual minúscula (`hls`, `mp4`, `mkv`).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hls => "hls",
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }

    /// Infere o formato a partir do caminho/URL (sem considerar query string).
    pub fn from_url(url: &str) -> Option<Self> {
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or(url)
            .to_ascii_lowercase();
        if path.ends_with(".m3u8") {
            Some(Self::Hls)
        } else if path.ends_with(".mp4") || path.ends_with(".m4v") {
            Some(Self::Mp4)
        } else if path.ends_with(".mkv") {
            Some(Self::Mkv)
        } else {
            None
        }
    }
}

impl fmt::Display for StreamFormat {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

impl FromStr for StreamFormat {
    type Err = MythraError;

    fn from_str(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "hls" | "m3u8" => Ok(Self::Hls),
            "mp4" => Ok(Self::Mp4),
            "mkv" => Ok(Self::Mkv),
            other => Err(MythraError::InvalidInput(format!(
                "formato de stream desconhecido '{other}'; use hls, mp4 ou mkv"
            ))),
        }
    }
}

/// Faixa de legenda associada a um stream.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubtitleTrack {
    pub url: String,
    /// Código BCP 47 simplificado (ex.: `pt-BR`, `en`).
    pub lang: String,
    pub label: String,
}

/// Diagnóstico de uma tentativa/consulta de espelho (sub-provedor) de uma
/// extensão. Exposto nas respostas de `/api/sources` e `/api/streams` para
/// diagnóstico diretamente na tela do usuário.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorDiagnostic {
    pub plugin_id: String,
    pub plugin_name: String,
    pub mirror_id: String,
    pub mirror_name: String,
    /// Ação consultada: `search`, `details`, `episodes` ou `streams`.
    pub action: String,
    #[serde(default)]
    pub enabled: bool,
    /// `ok`, `failed`, `empty`, `ignored_off`, `pending` ou `skipped`.
    pub status: String,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub validation_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    /// URL final exata requisitada (placeholders já substituídos).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_url: Option<String>,
    /// Primeiros ~300 caracteres do erro ou do corpo da resposta do espelho.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_snippet: Option<String>,
}

/// Natureza da fonte de vídeo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    /// Playlist HLS (`.m3u8`), reproduzida por hls.js/`<video>`.
    #[default]
    Hls,
    /// Arquivo direto MP4/MKV para `<video>`.
    Mp4,
    /// Página HTML de player/embed para renderização em `<iframe>` controlado.
    Embed,
    /// Link magnet de torrent (Stremio/Torrentio) para cliente externo.
    Magnet,
}

impl StreamKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Hls => "hls",
            Self::Mp4 => "mp4",
            Self::Embed => "embed",
            Self::Magnet => "magnet",
        }
    }

    /// Deduz o tipo a partir do formato legado (`format`), quando `kind` não
    /// veio no JSON (retrocompatibilidade).
    pub const fn from_format(format: StreamFormat) -> Self {
        match format {
            StreamFormat::Hls => Self::Hls,
            StreamFormat::Mp4 | StreamFormat::Mkv => Self::Mp4,
        }
    }
}

impl fmt::Display for StreamKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Fonte de vídeo reproduzível, com headers que devem ser aplicados pelo proxy.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StreamSource {
    pub url: String,
    /// Rótulo de qualidade (ex.: `auto`, `1080p`, `720p`).
    pub quality: String,
    pub format: StreamFormat,
    /// Tipo efetivo da fonte (`hls`, `mp4`, `embed`, `magnet`).
    pub kind: StreamKind,
    /// Permite renderizar players `embed` sem o atributo `sandbox` do iframe
    /// (compatibilidade com players que bloqueiam frames sandboxed).
    #[serde(default)]
    pub allow_unsandboxed: bool,
    /// Headers exigidos pelo upstream (ex.: `Referer`, `User-Agent`, `Origin`).
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub subtitles: Vec<SubtitleTrack>,
}

impl<'de> Deserialize<'de> for StreamSource {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawStreamSource {
            url: String,
            #[serde(default = "default_quality")]
            quality: String,
            #[serde(default)]
            format: StreamFormat,
            #[serde(default)]
            kind: Option<StreamKind>,
            #[serde(default)]
            allow_unsandboxed: bool,
            #[serde(default)]
            headers: HashMap<String, String>,
            #[serde(default)]
            subtitles: Vec<SubtitleTrack>,
        }

        fn default_quality() -> String {
            "auto".to_owned()
        }

        let raw = RawStreamSource::deserialize(deserializer)?;
        let kind = raw
            .kind
            .unwrap_or_else(|| StreamKind::from_format(raw.format));
        Ok(Self {
            url: raw.url,
            quality: raw.quality,
            format: raw.format,
            kind,
            allow_unsandboxed: raw.allow_unsandboxed,
            headers: raw.headers,
            subtitles: raw.subtitles,
        })
    }
}

/// Progresso local de consumo de vídeo em segundos.
///
/// `progress_seconds_or_page` mantém o nome por compatibilidade de contrato,
/// mas representa segundos assistidos de `total`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WatchProgress {
    pub media_id: String,
    pub unit_id: String,
    pub progress_seconds_or_page: f64,
    pub total: f64,
    /// Data/hora RFC 3339 em UTC. Se omitida no JSON, usa o instante atual.
    #[serde(default = "now_rfc3339")]
    pub updated_at: String,
}

impl WatchProgress {
    /// Valida os campos e a coerência numérica do progresso.
    pub fn validate(&self) -> Result<()> {
        if self.media_id.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "progress.media_id não pode ser vazio".to_owned(),
            ));
        }
        if self.unit_id.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "progress.unit_id não pode ser vazio".to_owned(),
            ));
        }
        if !self.progress_seconds_or_page.is_finite() || self.progress_seconds_or_page < 0.0 {
            return Err(MythraError::InvalidInput(
                "progress.progress_seconds_or_page deve ser um número finito maior ou igual a zero"
                    .to_owned(),
            ));
        }
        if !self.total.is_finite() || self.total <= 0.0 {
            return Err(MythraError::InvalidInput(
                "progress.total deve ser um número finito maior que zero".to_owned(),
            ));
        }
        if self.progress_seconds_or_page > self.total {
            return Err(MythraError::InvalidInput(
                "progress.progress_seconds_or_page não pode exceder progress.total".to_owned(),
            ));
        }
        if self.updated_at.trim().is_empty() {
            return Err(MythraError::InvalidInput(
                "progress.updated_at não pode ser vazio".to_owned(),
            ));
        }
        Ok(())
    }

    /// Retorna uma cópia com campos normalizados (trim e timestamp UTC em
    /// milissegundos) pronta para persistência.
    pub fn normalized(&self) -> Result<Self> {
        let mut normalized = self.clone();
        normalized.media_id = normalized.media_id.trim().to_owned();
        normalized.unit_id = normalized.unit_id.trim().to_owned();
        normalized.updated_at = normalize_timestamp(&normalized.updated_at)?;
        normalized.validate()?;
        Ok(normalized)
    }

    /// Fração concluída no intervalo `[0, 1]`.
    pub fn completion_ratio(&self) -> f64 {
        if self.total <= 0.0 {
            return 0.0;
        }
        (self.progress_seconds_or_page / self.total).clamp(0.0, 1.0)
    }

    /// `true` quando o consumo atingiu [`COMPLETION_THRESHOLD`].
    pub fn is_completed(&self) -> bool {
        self.completion_ratio() >= COMPLETION_THRESHOLD
    }
}

/// Data/hora atual em RFC 3339 UTC com milissegundos (ex.: `2026-12-15T12:00:00.000Z`).
pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// Valida e converte um timestamp RFC 3339 para UTC com milissegundos.
///
/// A normalização garante que a ordenação lexicográfica no SQLite coincida
/// com a ordem cronológica, mesmo que o cliente envie outro fuso horário.
pub fn normalize_timestamp(value: &str) -> Result<String> {
    let parsed = DateTime::parse_from_rfc3339(value.trim()).map_err(|error| {
        MythraError::InvalidInput(format!(
            "updated_at deve estar em RFC 3339 (ex.: 2026-12-15T12:00:00Z): {error}"
        ))
    })?;
    Ok(parsed
        .with_timezone(&Utc)
        .to_rfc3339_opts(SecondsFormat::Millis, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_type_roundtrip() {
        for media_type in MediaType::ALL {
            assert_eq!(
                media_type.as_str().parse::<MediaType>().unwrap(),
                media_type
            );
        }
        assert!("unknown".parse::<MediaType>().is_err());
        assert_eq!("  Movie ".parse::<MediaType>().unwrap(), MediaType::Movie);
    }

    #[test]
    fn content_unit_serializes_with_kind_tag() {
        let episode = ContentUnit::Episode {
            id: "ep-1".into(),
            season: 1,
            number: 2.0,
            title: "Piloto".into(),
            air_date: Some("2026-01-01".into()),
            synopsis: None,
            thumbnail_url: None,
        };
        let json = serde_json::to_value(&episode).unwrap();
        assert_eq!(json["kind"], "episode");
        assert_eq!(json["id"], "ep-1");
    }

    #[test]
    fn progress_validation_and_completion() {
        let mut progress = WatchProgress {
            media_id: "tmdb:550".into(),
            unit_id: "tmdb:550:movie".into(),
            progress_seconds_or_page: 50.0,
            total: 100.0,
            updated_at: "2026-12-15T12:00:00-03:00".into(),
        };
        assert!(!progress.is_completed());
        let normalized = progress.normalized().unwrap();
        assert_eq!(normalized.updated_at, "2026-12-15T15:00:00.000Z");
        assert_eq!(progress.completion_ratio(), 0.5);

        progress.progress_seconds_or_page = 95.0;
        assert!(progress.is_completed());
        progress.progress_seconds_or_page = 101.0;
        assert!(matches!(
            progress.validate(),
            Err(MythraError::InvalidInput(_))
        ));
        progress.progress_seconds_or_page = f64::NAN;
        assert!(progress.validate().is_err());
        progress.progress_seconds_or_page = 10.0;
        progress.total = 0.0;
        assert!(progress.validate().is_err());
    }

    #[test]
    fn progress_defaults_updated_at_when_missing() {
        let progress: WatchProgress = serde_json::from_str(
            r#"{"media_id":"m","unit_id":"u","progress_seconds_or_page":12,"total":24}"#,
        )
        .unwrap();
        assert!(DateTime::parse_from_rfc3339(&progress.updated_at).is_ok());
    }

    #[test]
    fn language_helpers_normalize_and_match_codes() {
        assert_eq!(normalize_language_code("PT-br").as_deref(), Some("pt-BR"));
        assert_eq!(
            normalize_language_code("portuguese").as_deref(),
            Some("pt-BR")
        );
        assert_eq!(normalize_language_code("eng").as_deref(), Some("en"));
        assert_eq!(normalize_language_code("español").as_deref(), Some("es"));
        assert_eq!(normalize_language_code("JP").as_deref(), Some("ja"));
        assert_eq!(normalize_language_code("  ").as_deref(), None);
        assert_eq!(language_short_code("pt-BR"), "pt");
        assert!(language_matches(Some("pt-BR"), Some("por")));
        assert!(language_matches(Some("pt-BR"), Some("Portuguese")));
        assert!(!language_matches(Some("pt-BR"), Some("eng")));
        assert!(language_matches(None, Some("eng")));
        assert!(!language_matches(Some("en"), None));
    }

    #[test]
    fn stream_format_inference() {
        assert_eq!(
            StreamFormat::from_url("https://cdn.example/master.m3u8?token=1"),
            Some(StreamFormat::Hls)
        );
        assert_eq!(
            StreamFormat::from_url("https://cdn.example/movie.MP4"),
            Some(StreamFormat::Mp4)
        );
        assert_eq!(
            StreamFormat::from_url("https://cdn.example/movie.mkv#t=5"),
            Some(StreamFormat::Mkv)
        );
        assert_eq!(StreamFormat::from_url("https://cdn.example/live"), None);
    }
}
