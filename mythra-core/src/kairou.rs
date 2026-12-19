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

fn session_cache() -> &'static Mutex<Option<CachedSession>> {
    SESSION_CACHE.get_or_init(|| Mutex::new(None))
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
    let mut guard = session_cache().lock().await;
    if let Some(cached) = guard.as_ref() {
        if cached.obtained_at.elapsed() < SESSION_TTL {
            return Ok(cached.cookie.clone());
        }
    }
    let cookie = create_session(client, timeout_ms).await?;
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
    let nonce = solve_pow_challenge(&challenge)?;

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
    let request_timeout = Duration::from_millis(timeout_ms.max(1));
    let base = Url::parse(extract_url.trim()).map_err(|error| {
        MythraError::InvalidInput(format!("URL de extração Kairou inválida: {error}"))
    })?;
    if !is_kairou_url(&base) {
        return Err(MythraError::InvalidInput(
            "o módulo nativo Kairou aceita apenas URLs do host kairou.space".to_owned(),
        ));
    }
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
    let response_snippet = {
        let cleaned = body.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.chars().count() > 300 {
            format!("{}…", cleaned.chars().take(299).collect::<String>())
        } else {
            cleaned
        }
    };
    let payload: Value = serde_json::from_str(&body).map_err(|error| {
        MythraError::InvalidResponse(format!(
            "Kairou nativo: JSON inválido em /api/extract: {error}; trecho: {response_snippet}"
        ))
    })?;
    let reported_latency_ms = reported_latency_ms_from_payload(&payload);
    let sources = extract_sources_array(&payload);
    let mut streams: Vec<StreamSource> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let headers = kairou_headers();
    for item in sources {
        let Some(object) = item.as_object() else {
            continue;
        };
        let raw_url = [
            "url",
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
        let url = match Url::parse(raw_url).or_else(|_| base.join(raw_url)) {
            Ok(url) if matches!(url.scheme(), "http" | "https") => url.to_string(),
            _ => continue,
        };
        let explicit_kind = ["kind", "format", "type"]
            .iter()
            .find_map(|key| object.get(*key).and_then(Value::as_str))
            .map(str::to_ascii_lowercase);
        let format = match explicit_kind.as_deref() {
            Some("hls") | Some("m3u8") | Some("application/vnd.apple.mpegurl") => StreamFormat::Hls,
            Some("mp4") | Some("video/mp4") => StreamFormat::Mp4,
            Some("mkv") => StreamFormat::Mkv,
            _ => match StreamFormat::from_url(&url) {
                Some(format) => format,
                None => continue,
            },
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        let quality = ["resolution", "quality", "label", "name", "serverName"]
            .iter()
            .find_map(|key| {
                object.get(*key).and_then(|value| match value {
                    Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
                    Value::Number(number) => Some(number.to_string()),
                    _ => None,
                })
            })
            .unwrap_or_else(|| "auto".to_owned());
        let kind = match explicit_kind.as_deref() {
            Some("embed") | Some("iframe") => StreamKind::Embed,
            _ => StreamKind::from_format(format),
        };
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
    Ok(KairouFetch {
        streams,
        response_snippet,
        reported_latency_ms,
    })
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
