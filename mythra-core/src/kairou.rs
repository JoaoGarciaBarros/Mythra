//! Suporte nativo ao PoW de playback do Kairou.
//!
//! O `kairou.space` exige uma sessão criada por proof-of-work SHA-256 antes
//! de chamar `/api/extract`: primeiro `GET /api/playback/challenge`, depois
//! `POST /api/playback/session` com o nonce resolvido. O cookie
//! `kairou_playback` resultante é cacheado em memória e renovado quando
//! expira ou quando o servidor responde 403 `playback_session_required`.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reqwest::header::{ACCEPT, ORIGIN, REFERER, SET_COOKIE, USER_AGENT};
use reqwest::Client;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use url::Url;

use std::collections::HashMap;

use crate::error::{MythraError, Result};
use crate::models::{StreamFormat, StreamKind, StreamSource, SubtitleTrack};
use crate::BROWSER_USER_AGENT;

const KAIR0U_BASE: &str = "https://www.kairou.space";
const ACCEPT_LANGUAGE_PT_BR: &str = "pt-BR,pt;q=0.9,en;q=0.8";
const SESSION_COOKIE_NAME: &str = "kairou_playback=";
const SESSION_TTL: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_POW_ATTEMPTS: u32 = 2_000_000;

#[derive(Debug, Clone)]
struct CachedSession {
    cookie: String,
    obtained_at: Instant,
}

static SESSION_CACHE: OnceLock<Mutex<Option<CachedSession>>> = OnceLock::new();
static SESSION_REFRESH_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn session_cache() -> &'static Mutex<Option<CachedSession>> {
    SESSION_CACHE.get_or_init(|| Mutex::new(None))
}

fn session_refresh_lock() -> &'static Mutex<()> {
    SESSION_REFRESH_LOCK.get_or_init(|| Mutex::new(()))
}

/// `true` quando a URL pertence ao agregador Kairou (hosts oficiais).
pub(crate) fn is_kairou_url(url: &Url) -> bool {
    matches!(
        url.host_str().map(str::to_ascii_lowercase).as_deref(),
        Some("kairou.space" | "www.kairou.space")
    )
}

/// Retorna o cookie de sessão válido, criando-o (ou renovando-o) sob demanda.
pub(crate) async fn ensure_session(client: &Client, timeout_ms: u64) -> Result<String> {
    {
        let guard = session_cache().lock().await;
        if let Some(cached) = guard.as_ref() {
            if cached.obtained_at.elapsed() < SESSION_TTL {
                return Ok(cached.cookie.clone());
            }
        }
    }
    // Single-flight: apenas uma renovação por vez; o mutex do cache nunca
    // fica retido durante I/O de rede.
    let _refresh = session_refresh_lock().lock().await;
    {
        let guard = session_cache().lock().await;
        if let Some(cached) = guard.as_ref() {
            if cached.obtained_at.elapsed() < SESSION_TTL {
                return Ok(cached.cookie.clone());
            }
        }
    }
    let cookie = create_session(client, timeout_ms).await?;
    let mut guard = session_cache().lock().await;
    *guard = Some(CachedSession {
        cookie: cookie.clone(),
        obtained_at: Instant::now(),
    });
    Ok(cookie)
}

/// Descarta a sessão em cache (após um 403 do Kairou); a próxima chamada
/// resolve um novo challenge/nonce.
pub(crate) async fn invalidate_session() {
    let mut guard = session_cache().lock().await;
    *guard = None;
}

async fn create_session(client: &Client, timeout_ms: u64) -> Result<String> {
    let request_timeout = Duration::from_millis(timeout_ms.max(1));
    let challenge_url = format!("{KAIR0U_BASE}/api/playback/challenge");
    let challenge_response = client
        .get(&challenge_url)
        .header(USER_AGENT, BROWSER_USER_AGENT)
        .header(ACCEPT, "application/json")
        .header(ORIGIN, KAIR0U_BASE)
        .header(REFERER, format!("{KAIR0U_BASE}/"))
        .header("Accept-Language", ACCEPT_LANGUAGE_PT_BR)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .header("X-Kairou-Playback", "1")
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|error| {
            MythraError::Upstream(format!("Kairou PoW: falha ao obter challenge: {error}"))
        })?;
    if !challenge_response.status().is_success() {
        return Err(MythraError::UpstreamStatus {
            provider: "kairou".to_owned(),
            status: challenge_response.status().as_u16(),
            message: "Kairou PoW: challenge recusado".to_owned(),
        });
    }
    let payload: Value = challenge_response.json().await.map_err(|error| {
        MythraError::Upstream(format!("Kairou PoW: challenge JSON inválido: {error}"))
    })?;
    let challenge = payload
        .get("challenge")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            MythraError::Upstream("Kairou PoW: resposta sem campo 'challenge'".to_owned())
        })?
        .to_owned();
    let challenge_for_pow = challenge.clone();
    let nonce = tokio::task::spawn_blocking(move || solve_pow_challenge(&challenge_for_pow))
        .await
        .map_err(|error| {
            MythraError::Upstream(format!("Kairou PoW: tarefa de cálculo falhou: {error}"))
        })??;

    let session_url = format!("{KAIR0U_BASE}/api/playback/session");
    let session_response = client
        .post(&session_url)
        .header(USER_AGENT, BROWSER_USER_AGENT)
        .header(ACCEPT, "application/json")
        .header(ORIGIN, KAIR0U_BASE)
        .header(REFERER, format!("{KAIR0U_BASE}/"))
        .header("Accept-Language", ACCEPT_LANGUAGE_PT_BR)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "cors")
        .header("Sec-Fetch-Dest", "empty")
        .header("X-Kairou-Playback", "1")
        .header("X-Kairou-Challenge", challenge)
        .header("X-Kairou-Nonce", nonce)
        .timeout(request_timeout)
        .send()
        .await
        .map_err(|error| {
            MythraError::Upstream(format!("Kairou PoW: falha ao criar sessão: {error}"))
        })?;
    if !session_response.status().is_success() {
        return Err(MythraError::UpstreamStatus {
            provider: "kairou".to_owned(),
            status: session_response.status().as_u16(),
            message: "Kairou PoW: sessão recusada".to_owned(),
        });
    }
    let cookie = session_response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
        .find(|part| part.starts_with(SESSION_COOKIE_NAME))
        .map(str::to_owned)
        .ok_or_else(|| {
            MythraError::InvalidResponse(
                "Kairou PoW: resposta de sessão sem cookie kairou_playback".to_owned(),
            )
        })?;
    Ok(cookie)
}

/// Resolve o challenge SHA-256 (`id.timestamp.bits.assinatura`) procurando o
/// primeiro nonce cujo digest tenha os `bits` bits mais significativos em zero.
pub(crate) fn solve_pow_challenge(challenge: &str) -> Result<String> {
    let challenge = challenge.trim();
    if challenge.is_empty() {
        return Err(MythraError::InvalidInput(
            "Kairou PoW: challenge vazio".to_owned(),
        ));
    }
    let bits = challenge
        .split('.')
        .nth(2)
        .and_then(|part| part.trim().parse::<u8>().ok())
        .unwrap_or(12)
        .clamp(1, 24);
    let full_bytes = usize::from(bits / 8);
    let remaining_bits = bits % 8;
    for nonce in 0..MAX_POW_ATTEMPTS {
        let digest = Sha256::digest(format!("{challenge}:{nonce}").as_bytes());
        let full_zero = digest[..full_bytes].iter().all(|byte| *byte == 0);
        let partial_zero = remaining_bits == 0
            || (digest
                .get(full_bytes)
                .is_some_and(|byte| (*byte >> (8 - remaining_bits)) == 0));
        if full_zero && partial_zero {
            return Ok(nonce.to_string());
        }
    }
    Err(MythraError::Upstream(format!(
        "Kairou PoW: nenhum nonce encontrado em {MAX_POW_ATTEMPTS} tentativas"
    )))
}

/// Idioma de áudio disponível no catálogo de animes do Kairou.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KairouAnimeLanguage {
    Dub,
    Sub,
}

impl KairouAnimeLanguage {
    pub(crate) fn query_value(self) -> &'static str {
        match self {
            Self::Dub => "dub",
            Self::Sub => "sub",
        }
    }

    pub(crate) fn stream_label(self) -> &'static str {
        match self {
            Self::Dub => "Dublado PT-BR",
            Self::Sub => "Legendado PT-BR",
        }
    }
}

/// Parâmetros necessários para chamar `/api/extract` de um anime no Kairou.
#[derive(Debug, Clone, Default)]
pub(crate) struct KairouAnimeRequest {
    pub anilist_id: String,
    pub title: String,
    pub romaji_title: Option<String>,
    pub native_title: Option<String>,
    pub year: Option<u32>,
    pub season: Option<u32>,
    pub episode: String,
    pub episodes_count: Option<u32>,
    pub format: Option<String>,
    pub language: Option<String>,
}

impl KairouAnimeRequest {
    /// pt-BR (ou sem preferência explícita) expõe dublado e legendado; outros
    /// idiomas explícitos consultam apenas legendado.
    pub(crate) fn requested_languages(&self) -> Vec<KairouAnimeLanguage> {
        let normalized = self
            .language
            .as_deref()
            .and_then(crate::models::normalize_language_code);
        match normalized.as_deref() {
            Some("pt-BR") | None => vec![KairouAnimeLanguage::Dub, KairouAnimeLanguage::Sub],
            Some(_) => vec![KairouAnimeLanguage::Sub],
        }
    }
}

/// Monta a URL `/api/extract` de anime incluindo `animeLang=dub|sub` e os
/// metadados opcionais (`episodesCount`, `format`, títulos e ano/temporada).
pub(crate) fn build_anime_extract_url(
    request: &KairouAnimeRequest,
    language: KairouAnimeLanguage,
) -> Result<Url> {
    let mut url = Url::parse(&format!("{KAIR0U_BASE}/api/extract")).map_err(|error| {
        MythraError::InvalidInput(format!("URL base do Kairou inválida: {error}"))
    })?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("type", "anime");
        query.append_pair("anilistId", request.anilist_id.trim());
        if !request.title.trim().is_empty() {
            query.append_pair("title", request.title.trim());
        }
        if let Some(value) = request
            .romaji_title
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            query.append_pair("romajiTitle", value);
        }
        if let Some(value) = request
            .native_title
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            query.append_pair("nativeTitle", value);
        }
        if let Some(year) = request.year {
            query.append_pair("year", &year.to_string());
        }
        if let Some(season) = request.season {
            query.append_pair("season", &season.to_string());
        }
        if !request.episode.trim().is_empty() {
            query.append_pair("episode", request.episode.trim());
        }
        query.append_pair("animeLang", language.query_value());
        if let Some(count) = request.episodes_count {
            query.append_pair("episodesCount", &count.to_string());
        }
        if let Some(value) = request
            .format
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            query.append_pair("format", value);
        }
    }
    Ok(url)
}

/// Resultado nativo do Kairou: fontes normalizadas + primeiros caracteres do
/// JSON bruto retornado por `/api/extract` (para o log de diagnóstico).
pub(crate) struct KairouFetch {
    pub streams: Vec<StreamSource>,
    pub response_snippet: String,
    /// Latência total informada pelo próprio JSON do Kairou (`totalLatencyMs`),
    /// usada apenas como fallback quando o relógio local medir 0 ms.
    pub reported_latency_ms: Option<u64>,
}

/// Extrai fontes diretamente da API do Kairou com o módulo nativo (PoW +
/// sessão em cache), sem depender de seletor JSON/CSS do manifesto.
pub(crate) async fn fetch_streams(
    client: &Client,
    extract_url: &str,
    allow_unsandboxed: bool,
    timeout_ms: u64,
) -> Result<KairouFetch> {
    fetch_extract_streams(
        client,
        extract_url,
        allow_unsandboxed,
        timeout_ms,
        None,
    )
    .await
}

/// Extrai streams de anime consultando `animeLang=dub` e/ou `animeLang=sub`.
/// Para pt-BR (ou sem preferência) as duas opções são consultadas em paralelo
/// e expostas com rótulos distintos (`Dublado PT-BR` / `Legendado PT-BR`).
pub(crate) async fn fetch_anime_streams(
    client: &Client,
    request: &KairouAnimeRequest,
    allow_unsandboxed: bool,
    timeout_ms: u64,
) -> Result<KairouFetch> {
    let languages = request.requested_languages();
    let targets: Vec<(KairouAnimeLanguage, String)> = languages
        .iter()
        .map(|language| {
            build_anime_extract_url(request, *language)
                .map(|url| (*language, url.to_string()))
        })
        .collect::<Result<Vec<_>>>()?;

    match targets.as_slice() {
        [(language, url)] => {
            fetch_extract_streams(
                client,
                url,
                allow_unsandboxed,
                timeout_ms,
                Some(*language),
            )
            .await
        }
        [(dub_language, dub_url), (sub_language, sub_url)] => {
            // Deixa uma pequena margem antes do timeout externo do runtime para
            // que uma consulta lenta não descarte o resultado da outra.
            let inner_timeout = timeout_ms.saturating_sub(300).max(1);
            let (dub_result, sub_result) = tokio::join!(
                fetch_extract_streams(
                    client,
                    dub_url,
                    allow_unsandboxed,
                    inner_timeout,
                    Some(*dub_language),
                ),
                fetch_extract_streams(
                    client,
                    sub_url,
                    allow_unsandboxed,
                    inner_timeout,
                    Some(*sub_language),
                ),
            );
            merge_anime_fetches(dub_result, sub_result)
        }
        _ => Err(MythraError::InvalidInput(
            "Kairou nativo: nenhum idioma de anime solicitado".to_owned(),
        )),
    }
}

async fn fetch_extract_streams(
    client: &Client,
    extract_url: &str,
    allow_unsandboxed: bool,
    timeout_ms: u64,
    language_hint: Option<KairouAnimeLanguage>,
) -> Result<KairouFetch> {
    let base = Url::parse(extract_url.trim()).map_err(|error| {
        MythraError::InvalidInput(format!("URL de extração Kairou inválida: {error}"))
    })?;
    if !is_kairou_url(&base) {
        return Err(MythraError::InvalidInput(
            "o módulo nativo Kairou aceita apenas URLs do host kairou.space".to_owned(),
        ));
    }
    let (payload, response_snippet) = request_extract_payload(client, &base, timeout_ms).await?;
    let reported_latency_ms = reported_latency_ms_from_payload(&payload);
    let streams = parse_sources_payload(
        &payload,
        &base,
        allow_unsandboxed,
        language_hint,
        &response_snippet,
    )?;
    Ok(KairouFetch {
        streams,
        response_snippet,
        reported_latency_ms,
    })
}

async fn request_extract_payload(
    client: &Client,
    base: &Url,
    timeout_ms: u64,
) -> Result<(Value, String)> {
    let request_timeout = Duration::from_millis(timeout_ms.max(1));
    let mut retry = true;
    let response = loop {
        let cookie = ensure_session(client, timeout_ms).await?;
        let response = client
            .get(base.clone())
            .header(USER_AGENT, BROWSER_USER_AGENT)
            .header(ACCEPT, "application/json")
            .header(ORIGIN, KAIR0U_BASE)
            .header(REFERER, format!("{KAIR0U_BASE}/"))
            .header("Accept-Language", ACCEPT_LANGUAGE_PT_BR)
            .header("Sec-Fetch-Site", "same-origin")
            .header("Sec-Fetch-Mode", "cors")
            .header("Sec-Fetch-Dest", "empty")
            .header("X-Kairou-Playback", "1")
            .header("Cookie", cookie)
            .timeout(request_timeout)
            .send()
            .await
            .map_err(|error| {
                MythraError::Upstream(format!(
                    "Kairou nativo: falha ao chamar /api/extract: {error}"
                ))
            })?;
        if retry && response.status() == reqwest::StatusCode::FORBIDDEN {
            retry = false;
            invalidate_session().await;
            continue;
        }
        break response;
    };
    let status = response.status();
    if !status.is_success() {
        let body = response.text().await.unwrap_or_default();
        let snippet: String = body.chars().take(200).collect();
        return Err(MythraError::UpstreamStatus {
            provider: "kairou".to_owned(),
            status: status.as_u16(),
            message: if snippet.trim().is_empty() {
                "Kairou nativo: /api/extract recusado".to_owned()
            } else {
                format!("Kairou nativo: {snippet}")
            },
        });
    }
    let body = response.text().await.map_err(|error| {
        MythraError::Upstream(format!("Kairou nativo: falha ao ler /api/extract: {error}"))
    })?;
    let response_snippet = truncate_snippet(&body, 300);
    let payload: Value = serde_json::from_str(&body).map_err(|error| {
        MythraError::InvalidResponse(format!(
            "Kairou nativo: JSON inválido em /api/extract: {error}; trecho: {response_snippet}"
        ))
    })?;
    Ok((payload, response_snippet))
}

fn merge_anime_fetches(
    dub_result: Result<KairouFetch>,
    sub_result: Result<KairouFetch>,
) -> Result<KairouFetch> {
    let mut streams: Vec<StreamSource> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut snippets: Vec<String> = Vec::new();
    let mut reported_latency_ms: Option<u64> = None;
    let mut first_error: Option<MythraError> = None;

    for (label, result) in [("dub", dub_result), ("sub", sub_result)] {
        match result {
            Ok(fetch) => {
                snippets.push(format!("{label}: {}", fetch.response_snippet));
                if let Some(ms) = fetch.reported_latency_ms {
                    reported_latency_ms = Some(reported_latency_ms.map_or(ms, |current| current.max(ms)));
                }
                for stream in fetch.streams {
                    let key = stream_dedup_key(&stream);
                    if seen.insert(key) {
                        streams.push(stream);
                    }
                }
            }
            Err(error) => {
                snippets.push(format!("{label}: erro: {error}"));
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }

    if streams.is_empty() {
        return Err(first_error.unwrap_or_else(|| {
            MythraError::InvalidResponse(
                "Kairou nativo: nenhuma fonte dublada ou legendada encontrada".to_owned(),
            )
        }));
    }

    // Agrupa Dublado PT-BR antes de Legendado PT-BR, preservando a ordem da API
    // dentro de cada grupo.
    streams.sort_by_key(|stream| u8::from(!stream.quality.starts_with("Dublado PT-BR")));

    Ok(KairouFetch {
        streams,
        response_snippet: truncate_snippet(&snippets.join(" | "), 300),
        reported_latency_ms,
    })
}

fn parse_sources_payload(
    payload: &Value,
    base_url: &Url,
    allow_unsandboxed: bool,
    language_hint: Option<KairouAnimeLanguage>,
    response_snippet: &str,
) -> Result<Vec<StreamSource>> {
    let sources = extract_sources_array(payload);
    let mut streams: Vec<StreamSource> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let headers = kairou_headers();

    for item in sources {
        let Some(object) = item.as_object() else {
            continue;
        };
        let raw_url = [
            "url",
            "proxiedUrl",
            "file",
            "link",
            "streamUrl",
            "stream_url",
            "playUrl",
            "src",
        ]
        .iter()
        .find_map(|key| object.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty());
        let Some(raw_url) = raw_url else {
            continue;
        };
        let Some(url) = resolve_kairou_source_url(base_url, raw_url, object) else {
            continue;
        };
        let parsed_url = Url::parse(&url).ok();
        let explicit_kind = ["kind", "format", "type"]
            .iter()
            .find_map(|key| object.get(*key).and_then(Value::as_str))
            .map(str::to_ascii_lowercase);
        let Some(format) =
            resolve_stream_format(explicit_kind.as_deref(), parsed_url.as_ref(), &url)
        else {
            continue;
        };
        let kind = match explicit_kind.as_deref() {
            Some("embed") | Some("iframe") => StreamKind::Embed,
            _ => StreamKind::from_format(format),
        };
        let language = language_hint.map(|fallback| detect_source_language(object, fallback));
        let quality = build_stream_quality(object, language);
        let dedup_key = stream_dedup_key_parts(&url, language, parsed_url.as_ref());
        if !seen.insert(dedup_key) {
            continue;
        }
        let subtitles = object
            .get("subtitles")
            .and_then(Value::as_array)
            .map(|tracks| {
                tracks
                    .iter()
                    .filter_map(|track| {
                        let track = track.as_object()?;
                        let url = track
                            .get("url")
                            .or_else(|| track.get("file"))
                            .and_then(Value::as_str)?
                            .trim()
                            .to_owned();
                        if url.is_empty() {
                            return None;
                        }
                        let lang = track
                            .get("lang")
                            .or_else(|| track.get("language"))
                            .and_then(Value::as_str)
                            .unwrap_or("und")
                            .to_owned();
                        let label = track
                            .get("label")
                            .or_else(|| track.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or(&lang)
                            .to_owned();
                        Some(SubtitleTrack { url, lang, label })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        streams.push(StreamSource {
            url,
            quality,
            format,
            kind,
            allow_unsandboxed,
            headers: headers.clone(),
            subtitles,
        });
    }

    if streams.is_empty() {
        return Err(MythraError::InvalidResponse(format!(
            "Kairou nativo: /api/extract respondeu sem fontes HLS/MP4 reproduzíveis; trecho: {response_snippet}"
        )));
    }
    Ok(streams)
}

/// Resolve a URL retornada pelo `/api/extract` (normalmente `/api/proxy?...`)
/// preservando a query string e completando `referer`, `mediaToken` e
/// `absOrigin` quando o objeto os traga em campos separados.
fn resolve_kairou_source_url(
    base_url: &Url,
    raw_url: &str,
    object: &serde_json::Map<String, Value>,
) -> Option<String> {
    let mut url = Url::parse(raw_url)
        .or_else(|_| base_url.join(raw_url))
        .ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if is_kairou_url(&url) && url.path().trim_end_matches('/').ends_with("/api/proxy") {
        let existing: std::collections::HashSet<String> =
            url.query_pairs().map(|(key, _)| key.into_owned()).collect();
        let mut extra: Vec<(String, String)> = Vec::new();
        for (canonical, aliases) in [
            ("referer", &["referer", "referrer"][..]),
            ("mediaToken", &["mediaToken", "media_token", "mediatoken"][..]),
            ("absOrigin", &["absOrigin", "abs_origin", "absorigin"][..]),
        ] {
            if existing.contains(canonical) {
                continue;
            }
            if let Some(value) = aliases.iter().find_map(|key| {
                object
                    .get(*key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            }) {
                extra.push((canonical.to_owned(), value.to_owned()));
            }
        }
        if !extra.is_empty() {
            let mut pairs: Vec<(String, String)> = url
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), value.into_owned()))
                .collect();
            pairs.extend(extra);
            url.query_pairs_mut().clear().extend_pairs(pairs);
        }
    }
    Some(url.to_string())
}

fn kairou_proxy_inner_url(url: &Url) -> Option<String> {
    if !is_kairou_url(url) {
        return None;
    }
    url.query_pairs()
        .find(|(key, _)| key == "url")
        .map(|(_, value)| value.into_owned())
}

fn resolve_stream_format(
    explicit_kind: Option<&str>,
    parsed_url: Option<&Url>,
    raw_url: &str,
) -> Option<StreamFormat> {
    match explicit_kind {
        Some("hls") | Some("m3u8") | Some("application/vnd.apple.mpegurl") => {
            return Some(StreamFormat::Hls)
        }
        Some("mp4") | Some("video/mp4") => return Some(StreamFormat::Mp4),
        Some("mkv") => return Some(StreamFormat::Mkv),
        _ => {}
    }
    if let Some(inner) = parsed_url.and_then(kairou_proxy_inner_url) {
        if let Some(format) = StreamFormat::from_url(&inner) {
            return Some(format);
        }
    }
    StreamFormat::from_url(raw_url)
}

fn detect_source_language(
    object: &serde_json::Map<String, Value>,
    fallback: KairouAnimeLanguage,
) -> KairouAnimeLanguage {
    let mut track_texts: Vec<String> = Vec::new();
    if let Some(tracks) = object.get("audioTracks").and_then(Value::as_array) {
        for track in tracks {
            if let Some(track) = track.as_object() {
                for key in ["label", "language", "name"] {
                    if let Some(value) = track.get(key).and_then(Value::as_str) {
                        track_texts.push(value.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    if track_texts
        .iter()
        .any(|text| text.contains("dubl") || text.contains("dub"))
    {
        return KairouAnimeLanguage::Dub;
    }
    if track_texts.iter().any(|text| {
        text.contains("leg") || text.contains("legend") || text.contains("sub")
    }) {
        return KairouAnimeLanguage::Sub;
    }

    let mut metadata_texts: Vec<String> = Vec::new();
    for key in ["serverLabel", "id", "title", "provider", "name"] {
        if let Some(value) = object.get(key).and_then(Value::as_str) {
            metadata_texts.push(value.to_ascii_lowercase());
        }
    }
    if metadata_texts
        .iter()
        .any(|text| text.contains("dubl") || text.contains("dub"))
    {
        return KairouAnimeLanguage::Dub;
    }
    if metadata_texts.iter().any(|text| {
        text.contains("leg") || text.contains("-sub") || text.contains(" sub")
    }) {
        return KairouAnimeLanguage::Sub;
    }
    fallback
}

fn build_stream_quality(
    object: &serde_json::Map<String, Value>,
    language: Option<KairouAnimeLanguage>,
) -> String {
    let base = ["resolution", "quality", "label", "name", "serverName"]
        .iter()
        .find_map(|key| {
            object.get(*key).and_then(|value| match value {
                Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
        })
        .unwrap_or_else(|| "auto".to_owned());
    let Some(language) = language else {
        return base;
    };
    let mut parts = vec![language.stream_label().to_owned()];
    let base_trimmed = base.trim();
    let base_lower = base_trimmed.to_ascii_lowercase();
    if !base_trimmed.is_empty()
        && base_lower != "auto"
        && !base_lower.contains("dub")
        && !base_lower.contains("leg")
        && !base_lower.contains("pt-br")
    {
        parts.push(base_trimmed.to_owned());
    }
    if let Some(provider) = object
        .get("provider")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let provider_lower = provider.to_ascii_lowercase();
        if !provider_lower.contains("kairou")
            && !parts
                .iter()
                .any(|part| part.to_ascii_lowercase().contains(&provider_lower))
        {
            parts.push(provider.to_owned());
        }
    }
    parts.join(" · ")
}

fn stream_dedup_key(stream: &StreamSource) -> String {
    let parsed = Url::parse(&stream.url).ok();
    let language = if stream.quality.starts_with("Dublado PT-BR") {
        Some(KairouAnimeLanguage::Dub)
    } else if stream.quality.starts_with("Legendado PT-BR") {
        Some(KairouAnimeLanguage::Sub)
    } else {
        None
    };
    stream_dedup_key_parts(&stream.url, language, parsed.as_ref())
}

fn stream_dedup_key_parts(
    url: &str,
    language: Option<KairouAnimeLanguage>,
    parsed_url: Option<&Url>,
) -> String {
    let canonical = parsed_url
        .and_then(kairou_proxy_inner_url)
        .unwrap_or_else(|| url.to_owned());
    format!(
        "{}|{}",
        language.map(KairouAnimeLanguage::query_value).unwrap_or(""),
        canonical
    )
}

fn truncate_snippet(text: &str, max_chars: usize) -> String {
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if cleaned.chars().count() > max_chars {
        format!("{}…", cleaned.chars().take(max_chars.saturating_sub(1)).collect::<String>())
    } else {
        cleaned
    }
}

fn reported_latency_ms_from_payload(payload: &Value) -> Option<u64> {
    fn walk(value: &Value) -> Option<u64> {
        match value {
            Value::Object(map) => {
                for key in ["totalLatencyMs", "total_latency_ms"] {
                    if let Some(raw) = map.get(key) {
                        if let Some(ms) = raw.as_u64() {
                            return Some(ms);
                        }
                        if let Some(ms) = raw.as_f64().filter(|ms| *ms >= 0.0) {
                            return Some(ms.round() as u64);
                        }
                    }
                }
                map.values().find_map(walk)
            }
            Value::Array(items) => items.iter().find_map(walk),
            _ => None,
        }
    }
    walk(payload)
}

fn kairou_headers() -> HashMap<String, String> {
    let mut headers = HashMap::new();
    headers.insert("referer".to_owned(), format!("{KAIR0U_BASE}/"));
    headers.insert("origin".to_owned(), KAIR0U_BASE.to_owned());
    headers.insert("user-agent".to_owned(), BROWSER_USER_AGENT.to_owned());
    headers.insert(
        "accept-language".to_owned(),
        ACCEPT_LANGUAGE_PT_BR.to_owned(),
    );
    headers.insert("sec-fetch-site".to_owned(), "same-origin".to_owned());
    headers.insert("sec-fetch-mode".to_owned(), "cors".to_owned());
    headers.insert("sec-fetch-dest".to_owned(), "empty".to_owned());
    headers
}

fn extract_sources_array(payload: &Value) -> Vec<&Value> {
    if let Some(array) = payload.as_array() {
        return array.iter().collect();
    }
    for pointer in [
        "/sources",
        "/data/sources",
        "/streams",
        "/data/streams",
        "/result/sources",
        "/data",
    ] {
        match payload.pointer(pointer) {
            Some(Value::Array(array)) => return array.iter().collect(),
            Some(Value::Object(object)) => {
                for key in ["sources", "streams", "items", "results"] {
                    if let Some(Value::Array(array)) = object.get(key) {
                        return array.iter().collect();
                    }
                }
            }
            _ => {}
        }
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_anime_request() -> KairouAnimeRequest {
        KairouAnimeRequest {
            anilist_id: "127230".to_owned(),
            title: "Chainsaw Man".to_owned(),
            romaji_title: Some("Chainsaw Man".to_owned()),
            native_title: Some("チェンソーマン".to_owned()),
            year: Some(2022),
            season: Some(1),
            episode: "1".to_owned(),
            episodes_count: Some(12),
            format: Some("TV".to_owned()),
            language: Some("pt-BR".to_owned()),
        }
    }

    #[test]
    fn recognizes_kairou_hosts() {
        assert!(is_kairou_url(
            &Url::parse("https://www.kairou.space/api/extract").unwrap()
        ));
        assert!(is_kairou_url(
            &Url::parse("https://kairou.space/api/extract").unwrap()
        ));
        assert!(!is_kairou_url(
            &Url::parse("https://example.com/api/extract").unwrap()
        ));
    }

    #[test]
    fn builds_anime_extract_url_with_dub_and_metadata() {
        let request = sample_anime_request();
        let url = build_anime_extract_url(&request, KairouAnimeLanguage::Dub).unwrap();
        let pairs: HashMap<String, String> = url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(url.host_str(), Some("www.kairou.space"));
        assert_eq!(url.path(), "/api/extract");
        assert_eq!(pairs.get("type").map(String::as_str), Some("anime"));
        assert_eq!(pairs.get("anilistId").map(String::as_str), Some("127230"));
        assert_eq!(pairs.get("title").map(String::as_str), Some("Chainsaw Man"));
        assert_eq!(
            pairs.get("romajiTitle").map(String::as_str),
            Some("Chainsaw Man")
        );
        assert_eq!(
            pairs.get("nativeTitle").map(String::as_str),
            Some("チェンソーマン")
        );
        assert_eq!(pairs.get("year").map(String::as_str), Some("2022"));
        assert_eq!(pairs.get("season").map(String::as_str), Some("1"));
        assert_eq!(pairs.get("episode").map(String::as_str), Some("1"));
        assert_eq!(pairs.get("animeLang").map(String::as_str), Some("dub"));
        assert_eq!(pairs.get("episodesCount").map(String::as_str), Some("12"));
        assert_eq!(pairs.get("format").map(String::as_str), Some("TV"));

        let sub = build_anime_extract_url(&request, KairouAnimeLanguage::Sub).unwrap();
        assert!(sub
            .query_pairs()
            .any(|(key, value)| key == "animeLang" && value == "sub"));

        assert_eq!(
            request.requested_languages(),
            vec![KairouAnimeLanguage::Dub, KairouAnimeLanguage::Sub]
        );
        let mut no_pref = request.clone();
        no_pref.language = None;
        assert_eq!(
            no_pref.requested_languages(),
            vec![KairouAnimeLanguage::Dub, KairouAnimeLanguage::Sub]
        );
        let mut english = request;
        english.language = Some("en".to_owned());
        assert_eq!(
            english.requested_languages(),
            vec![KairouAnimeLanguage::Sub]
        );
    }

    #[test]
    fn parses_kairou_proxy_hls_webp_and_mp4_googlevideo_sources() {
        let payload = serde_json::json!({
            "ok": true,
            "totalLatencyMs": 10506,
            "sources": [
                {
                    "id": "sakura-127230-1-dub",
                    "provider": "sakura",
                    "serverLabel": "Sakura Anime · PT-BR Dub",
                    "title": "Sakura Anime 1080p",
                    "url": "/api/proxy?url=https%3A%2F%2Fcdn-sv01.maximaimg.online%2Fstream%2Fc%2Fchainsaw-man-dublado%2F01.mp4%2Findex.m3u8&referer=https%3A%2F%2Fapi.anivideo.net%2F&mediaToken=TOKEN_HLS&absOrigin=https%3A%2F%2Fwww.kairou.space",
                    "kind": "hls",
                    "resolution": "1080p",
                    "audioTracks": [{"label": "Português (Dublado)", "language": "pt"}]
                },
                {
                    "id": "hikari-127230-1-dub",
                    "provider": "hikari",
                    "serverLabel": "Hikari Anime (720p) · PT-BR Dub",
                    "title": "Hikari Anime 720p",
                    "url": "/api/proxy?url=https%3A%2F%2Frr3---sn-hvaquxaxjvh-3p8ez.googlevideo.com%2Fvideoplayback%3Fexpire%3D1797856129%26id%3Df36c8e9e822dd0da%26itag%3D22%26source%3Dblogger&referer=https%3A%2F%2Fwww.blogger.com%2F&mediaToken=TOKEN_MP4&absOrigin=https%3A%2F%2Fwww.kairou.space",
                    "kind": "mp4",
                    "resolution": "720p",
                    "audioTracks": [{"label": "Português (Dublado)", "language": "pt"}]
                },
                {
                    "id": "kaze-127230-1-sub",
                    "provider": "kaze",
                    "serverLabel": "Kaze Anime (720p) · PT-BR Leg",
                    "title": "Kaze Anime 720p",
                    "url": "/api/proxy?url=https%3A%2F%2Frr2---sn-hvaquxaxjvh-3p8ez.googlevideo.com%2Fvideoplayback%3Fid%3D042d5286b43c70e9%26itag%3D22&referer=https%3A%2F%2Fwww.blogger.com%2F&mediaToken=TOKEN_SUB",
                    "kind": "mp4",
                    "resolution": "720p",
                    "audioTracks": [{"label": "Japonês (Legenda PT-BR)", "language": "ja"}]
                }
            ]
        });
        let base = Url::parse(
            "https://www.kairou.space/api/extract?type=anime&anilistId=127230&animeLang=dub",
        )
        .unwrap();
        let streams = parse_sources_payload(
            &payload,
            &base,
            false,
            Some(KairouAnimeLanguage::Dub),
            "snippet",
        )
        .unwrap();
        assert_eq!(streams.len(), 3);

        let hls = &streams[0];
        assert_eq!(hls.format, StreamFormat::Hls);
        assert_eq!(hls.kind, StreamKind::Hls);
        assert!(hls.quality.starts_with("Dublado PT-BR"));
        let hls_url = Url::parse(&hls.url).unwrap();
        assert_eq!(hls_url.host_str(), Some("www.kairou.space"));
        assert_eq!(hls_url.path(), "/api/proxy");
        let hls_query: HashMap<String, String> = hls_url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(
            hls_query.get("url").map(String::as_str),
            Some("https://cdn-sv01.maximaimg.online/stream/c/chainsaw-man-dublado/01.mp4/index.m3u8")
        );
        assert_eq!(
            hls_query.get("referer").map(String::as_str),
            Some("https://api.anivideo.net/")
        );
        assert_eq!(
            hls_query.get("mediaToken").map(String::as_str),
            Some("TOKEN_HLS")
        );
        assert_eq!(
            hls_query.get("absOrigin").map(String::as_str),
            Some("https://www.kairou.space")
        );
        assert_eq!(
            hls.headers.get("referer").map(String::as_str),
            Some("https://www.kairou.space/")
        );

        let mp4 = &streams[1];
        assert_eq!(mp4.format, StreamFormat::Mp4);
        assert_eq!(mp4.kind, StreamKind::Mp4);
        assert!(mp4.quality.starts_with("Dublado PT-BR"));
        let mp4_url = Url::parse(&mp4.url).unwrap();
        let mp4_query: HashMap<String, String> = mp4_url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let inner = mp4_query.get("url").expect("url interna");
        assert!(inner.starts_with("https://rr3---sn-hvaquxaxjvh-3p8ez.googlevideo.com/videoplayback?"));
        assert_eq!(
            mp4_query.get("referer").map(String::as_str),
            Some("https://www.blogger.com/")
        );
        assert_eq!(
            mp4_query.get("mediaToken").map(String::as_str),
            Some("TOKEN_MP4")
        );
        assert_eq!(
            mp4_query.get("absOrigin").map(String::as_str),
            Some("https://www.kairou.space")
        );

        let sub = &streams[2];
        assert!(sub.quality.starts_with("Legendado PT-BR"));
        assert_eq!(sub.format, StreamFormat::Mp4);
    }

    #[test]
    fn rewrite_playlist_preserves_kairou_proxy_query_params_for_webp_segments() {
        let playlist = "#EXTM3U\n\
#EXT-X-TARGETDURATION:10\n\
#EXT-X-VERSION:3\n\
#EXTINF:10.000,\n\
/api/proxy?url=https%3A%2F%2Fcdn-sv01.maximaimg.online%2Fstream%2Fc%2Fchainsaw-man-dublado%2F01.mp4%2Fseg-1-v1-a1.webp&referer=https%3A%2F%2Fapi.anivideo.net%2F&mediaToken=TOKEN_SEG&absOrigin=https%3A%2F%2Fwww.kairou.space\n";
        let base = Url::parse(
            "https://www.kairou.space/api/proxy?url=https%3A%2F%2Fcdn-sv01.maximaimg.online%2Fstream%2Fc%2Fchainsaw-man-dublado%2F01.mp4%2Findex.m3u8&referer=https%3A%2F%2Fapi.anivideo.net%2F&mediaToken=TOKEN_PLAYLIST",
        )
        .unwrap();
        let headers: std::collections::BTreeMap<String, String> =
            kairou_headers().into_iter().collect();
        let rewritten =
            crate::proxy::hls_proxy::rewrite_playlist(playlist, &base, &headers, "/proxy", None)
                .unwrap();
        let segment_line = rewritten
            .lines()
            .find(|line| line.starts_with("/proxy?"))
            .expect("segmento reescrito");
        let outer = Url::parse(&format!("http://localhost:8787{segment_line}")).unwrap();
        let outer_query: HashMap<String, String> = outer
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        let target = Url::parse(outer_query.get("url").expect("url do segmento")).unwrap();
        assert_eq!(target.host_str(), Some("www.kairou.space"));
        assert_eq!(target.path(), "/api/proxy");
        let target_query: HashMap<String, String> = target
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(
            target_query.get("url").map(String::as_str),
            Some("https://cdn-sv01.maximaimg.online/stream/c/chainsaw-man-dublado/01.mp4/seg-1-v1-a1.webp")
        );
        assert_eq!(
            target_query.get("referer").map(String::as_str),
            Some("https://api.anivideo.net/")
        );
        assert_eq!(
            target_query.get("mediaToken").map(String::as_str),
            Some("TOKEN_SEG")
        );
        assert_eq!(
            target_query.get("absOrigin").map(String::as_str),
            Some("https://www.kairou.space")
        );
        let forwarded_headers: HashMap<String, String> = serde_json::from_str(
            outer_query.get("headers").expect("headers preservados"),
        )
        .unwrap();
        assert_eq!(
            forwarded_headers.get("referer").map(String::as_str),
            Some("https://www.kairou.space/")
        );
    }

    #[test]
    fn fills_missing_kairou_proxy_params_from_source_object() {
        let base = Url::parse("https://www.kairou.space/api/extract?type=anime").unwrap();
        let object = serde_json::json!({
            "url": "/api/proxy?url=https%3A%2F%2Fexample.com%2Fvideo.mp4",
            "referer": "https://www.blogger.com/",
            "mediaToken": "TOKEN_FIELD",
            "absOrigin": "https://www.kairou.space"
        });
        let resolved = resolve_kairou_source_url(&base, "/api/proxy?url=https%3A%2F%2Fexample.com%2Fvideo.mp4", object.as_object().unwrap()).unwrap();
        let url = Url::parse(&resolved).unwrap();
        let query: HashMap<String, String> = url
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect();
        assert_eq!(query.get("referer").map(String::as_str), Some("https://www.blogger.com/"));
        assert_eq!(query.get("mediaToken").map(String::as_str), Some("TOKEN_FIELD"));
        assert_eq!(query.get("absOrigin").map(String::as_str), Some("https://www.kairou.space"));
    }

    #[test]
    fn extracts_reported_total_latency_ms_from_kairou_payload() {
        let payload = serde_json::json!({
            "sources": [],
            "totalLatencyMs": 5294
        });
        assert_eq!(reported_latency_ms_from_payload(&payload), Some(5294));
        let nested = serde_json::json!({
            "data": { "meta": { "total_latency_ms": 10514 } }
        });
        assert_eq!(reported_latency_ms_from_payload(&nested), Some(10514));
    }

    #[test]
    fn solves_pow_challenge_with_expected_leading_zero_bits() {
        let challenge = "test-challenge.1797546112645.12.signature";
        let nonce = solve_pow_challenge(challenge).expect("nonce");
        let digest = Sha256::digest(format!("{challenge}:{nonce}").as_bytes());
        assert_eq!(digest[0], 0);
        assert_eq!(digest[1] >> 4, 0);
    }
}
