//! Busca e conversão de legendas via OpenSubtitles v3 (API pública Stremio).
//!
//! * Busca por IMDb ID:
//!   `GET {base}/subtitles/movie/{imdb_id}.json`
//!   `GET {base}/subtitles/series/{imdb_id}:{season}:{episode}.json`
//! * Retorna `SubtitleTrack`s com URLs locais `/api/subtitles/file?url=...`,
//!   que baixam o arquivo remoto e o convertem automaticamente para WebVTT.
//! * Idiomas prioritários: Português-BR (`por`/`pob`), Inglês (`eng`) e
//!   Espanhol (`spa`).

use std::collections::{HashMap, HashSet};

use futures_util::StreamExt;
use reqwest::header::ACCEPT;
use reqwest::Client;
use serde::Deserialize;
use url::{form_urlencoded, Url};

use crate::error::{MythraError, Result};
use crate::models::{MediaType, SubtitleTrack};

/// Base pública Stremio do OpenSubtitles v3 (sem chave de API).
pub const DEFAULT_OPENSUBTITLES_BASE_URL: &str = "https://opensubtitles-v3.strem.io";

const MAX_SEARCH_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_ERROR_SNIPPET_BYTES: usize = 16 * 1024;
const MAX_SUBTITLE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Deserialize)]
struct OpenSubtitlesResponse {
    #[serde(default)]
    subtitles: Vec<OpenSubtitleEntry>,
}

#[derive(Debug, Deserialize)]
struct OpenSubtitleEntry {
    #[serde(default)]
    url: String,
    #[serde(default)]
    lang: String,
}

/// Valida um IMDb ID (`tt` + dígitos) e devolve a forma canônica minúscula.
pub fn normalize_imdb_id(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix("imdb:")
        .or_else(|| trimmed.strip_prefix("IMDB:"))
        .unwrap_or(trimmed)
        .trim();
    let lowercase = without_prefix.to_ascii_lowercase();
    let Some(digits) = lowercase.strip_prefix("tt") else {
        return Err(MythraError::InvalidInput(format!(
            "IMDb ID inválido '{raw}': use o formato tt1234567"
        )));
    };
    if digits.len() < 5 || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(MythraError::InvalidInput(format!(
            "IMDb ID inválido '{raw}': use o formato tt1234567"
        )));
    }
    Ok(lowercase)
}

/// Normaliza o código de idioma devolvido pelo OpenSubtitles para um código
/// curto BCP 47 usado pela UI (`pt-BR`, `en`, `es`, `ja`, ...).
pub fn normalize_subtitle_lang(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase().replace('_', "-");
    if lower.is_empty() {
        return String::new();
    }
    let primary = lower.split('-').next().unwrap_or(lower.as_str());
    match primary {
        "pt" | "por" | "pob" | "pb" => "pt-BR".to_owned(),
        "en" | "eng" => "en".to_owned(),
        "es" | "spa" => "es".to_owned(),
        "ja" | "jpn" => "ja".to_owned(),
        "fr" | "fre" | "fra" => "fr".to_owned(),
        "de" | "ger" | "deu" => "de".to_owned(),
        "it" | "ita" => "it".to_owned(),
        "ru" | "rus" => "ru".to_owned(),
        "ar" | "ara" => "ar".to_owned(),
        "zh" | "chi" | "zho" => "zh".to_owned(),
        "ko" | "kor" => "ko".to_owned(),
        _ => lower,
    }
}

/// Nome legível do idioma para agrupar/rotular opções na UI.
pub fn subtitle_language_label(lang: &str) -> String {
    match lang {
        "pt-BR" => "Português (BR)".to_owned(),
        "en" => "Inglês".to_owned(),
        "es" => "Espanhol".to_owned(),
        "ja" => "Japonês".to_owned(),
        "fr" => "Francês".to_owned(),
        "de" => "Alemão".to_owned(),
        "it" => "Italiano".to_owned(),
        "ru" => "Russo".to_owned(),
        "ar" => "Árabe".to_owned(),
        "zh" => "Chinês".to_owned(),
        "ko" => "Coreano".to_owned(),
        other if !other.trim().is_empty() => other.trim().to_ascii_uppercase(),
        _ => "Idioma".to_owned(),
    }
}

fn language_priority(lang: &str) -> u8 {
    match lang {
        "pt-BR" => 0,
        "en" => 1,
        "es" => 2,
        _ => 3,
    }
}

fn parse_remote_subtitle_url(raw: &str) -> Result<Url> {
    let parsed = Url::parse(raw.trim()).map_err(|error| {
        MythraError::InvalidInput(format!("URL de legenda inválida '{raw}': {error}"))
    })?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(MythraError::InvalidInput(format!(
            "a URL de legenda deve usar http/https e ter um host: '{raw}'"
        )));
    }
    Ok(parsed)
}

async fn read_body_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!("OpenSubtitles: erro ao ler resposta: {error}"))
        })?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::InvalidResponse(format!(
                "resposta do OpenSubtitles excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn decode_subtitle_bytes(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[low, high]| u16::from_le_bytes([*low, *high]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let units: Vec<u16> = bytes[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[high, low]| u16::from_be_bytes([*high, *low]))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let without_bom = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8_lossy(without_bom).into_owned()
}

/// Converte um arquivo SRT para WebVTT (troca vírgula decimal dos timestamps
/// por ponto e garante o cabeçalho `WEBVTT`). Conteúdo que já é WebVTT é
/// devolvido sem alterações relevantes.
pub fn srt_to_vtt(input: &str) -> String {
    let normalized = input.replace("\r\n", "\n").replace('\r', "\n");
    let content = normalized.trim_start_matches('\u{feff}');
    if content.trim_start().starts_with("WEBVTT") {
        let mut existing = content.trim_start().to_owned();
        if !existing.ends_with('\n') {
            existing.push('\n');
        }
        return existing;
    }

    let mut output = String::from("WEBVTT\n\n");
    for line in content.trim_start_matches('\n').lines() {
        if line.contains("-->") {
            output.push_str(&line.replace(',', "."));
        } else {
            output.push_str(line);
        }
        output.push('\n');
    }
    output
}

/// Busca legendas no OpenSubtitles v3 por IMDb ID (+ temporada/episódio para
/// séries/animes), ordena por idioma prioritário e devolve tracks apontando
/// para o endpoint local de conversão WebVTT.
pub async fn search_open_subtitles(
    client: &Client,
    base_url: &str,
    imdb_id: &str,
    media_type: MediaType,
    season: Option<u32>,
    episode: Option<u32>,
) -> Result<Vec<SubtitleTrack>> {
    let imdb_id = normalize_imdb_id(imdb_id)?;
    let path = match media_type {
        MediaType::Movie => format!("subtitles/movie/{imdb_id}.json"),
        MediaType::Series | MediaType::Anime => {
            let season = season.unwrap_or(1).max(1);
            let episode = episode.unwrap_or(1).max(1);
            format!("subtitles/series/{imdb_id}:{season}:{episode}.json")
        }
    };
    let url = format!("{}/{}", base_url.trim_end_matches('/'), path);

    let response = client
        .get(&url)
        .header(ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| {
            MythraError::Upstream(format!("OpenSubtitles: falha na requisição: {error}"))
        })?;
    let status = response.status();
    if status.as_u16() == 404 {
        return Ok(Vec::new());
    }
    if !status.is_success() {
        let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES)
            .await
            .unwrap_or_default();
        let snippet: String = String::from_utf8_lossy(&body).chars().take(240).collect();
        return Err(MythraError::UpstreamStatus {
            provider: "opensubtitles".to_owned(),
            status: status.as_u16(),
            message: snippet,
        });
    }

    let body = read_body_limited(response, MAX_SEARCH_RESPONSE_BYTES).await?;
    let payload: OpenSubtitlesResponse = serde_json::from_slice(&body).map_err(|error| {
        MythraError::InvalidResponse(format!("OpenSubtitles retornou JSON inesperado: {error}"))
    })?;

    let mut candidates: Vec<(String, String, usize)> = Vec::new();
    let mut seen_urls = HashSet::new();
    for (index, entry) in payload.subtitles.into_iter().enumerate() {
        let remote_url = entry.url.trim();
        let lang = normalize_subtitle_lang(&entry.lang);
        if remote_url.is_empty() || lang.is_empty() {
            continue;
        }
        if parse_remote_subtitle_url(remote_url).is_err() {
            continue;
        }
        if !seen_urls.insert(remote_url.to_owned()) {
            continue;
        }
        candidates.push((remote_url.to_owned(), lang, index));
    }

    candidates.sort_by(|left, right| {
        (language_priority(&left.1), left.1.as_str(), left.2).cmp(&(
            language_priority(&right.1),
            right.1.as_str(),
            right.2,
        ))
    });

    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut tracks = Vec::with_capacity(candidates.len());
    for (remote_url, lang, _) in candidates {
        let count = counts.entry(lang.clone()).or_insert(0);
        *count += 1;
        let number = *count;
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("url", &remote_url)
            .finish();
        tracks.push(SubtitleTrack {
            url: format!("/api/subtitles/file?{query}"),
            label: format!("{} #{}", subtitle_language_label(&lang), number),
            lang,
        });
    }
    Ok(tracks)
}

/// Baixa uma legenda remota e devolve o conteúdo convertido para WebVTT.
pub async fn fetch_subtitle_vtt(client: &Client, remote_url: &str) -> Result<String> {
    let url = parse_remote_subtitle_url(remote_url)?;
    let response = client
        .get(url)
        .header(ACCEPT, "text/vtt, text/plain, application/x-subrip, */*")
        .send()
        .await
        .map_err(|error| {
            MythraError::Upstream(format!("OpenSubtitles: falha ao baixar legenda: {error}"))
        })?;
    let status = response.status();
    if !status.is_success() {
        let body = read_body_limited(response, MAX_ERROR_SNIPPET_BYTES)
            .await
            .unwrap_or_default();
        let snippet: String = String::from_utf8_lossy(&body).chars().take(240).collect();
        return Err(MythraError::UpstreamStatus {
            provider: "opensubtitles".to_owned(),
            status: status.as_u16(),
            message: snippet,
        });
    }
    let body = read_body_limited(response, MAX_SUBTITLE_BYTES).await?;
    let text = decode_subtitle_bytes(&body);
    Ok(srt_to_vtt(&text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use std::sync::{Arc, Mutex};
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    #[test]
    fn normalizes_language_codes_and_labels() {
        assert_eq!(normalize_subtitle_lang("por"), "pt-BR");
        assert_eq!(normalize_subtitle_lang("pob"), "pt-BR");
        assert_eq!(normalize_subtitle_lang("eng"), "en");
        assert_eq!(normalize_subtitle_lang("spa"), "es");
        assert_eq!(normalize_subtitle_lang("jpn"), "ja");
        assert_eq!(normalize_subtitle_lang("pob_br"), "pt-BR");
        assert_eq!(subtitle_language_label("pt-BR"), "Português (BR)");
        assert_eq!(subtitle_language_label("en"), "Inglês");
    }

    #[test]
    fn validates_imdb_ids() {
        assert_eq!(normalize_imdb_id(" tt0133093 ").unwrap(), "tt0133093");
        assert_eq!(normalize_imdb_id("IMDB:TT0944947").unwrap(), "tt0944947");
        assert!(matches!(
            normalize_imdb_id("matriz"),
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            normalize_imdb_id("tt-123"),
            Err(MythraError::InvalidInput(_))
        ));
    }

    #[test]
    fn converts_srt_to_webvtt_and_preserves_existing_vtt() {
        let srt = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,500\r\nOlá, mundo\r\n\r\n2\r\n00:00:03,000 --> 00:00:04,000\r\nLinha 2\r\n";
        let vtt = srt_to_vtt(srt);
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.500"));
        assert!(vtt.contains("Olá, mundo"));
        assert!(!vtt.contains("00:00:01,000"));

        let existing = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nOi\n";
        assert_eq!(srt_to_vtt(existing), existing);
    }

    async fn mock_subtitles(
        State(requests): State<Arc<Mutex<Vec<String>>>>,
        Path((_kind, file)): Path<(String, String)>,
    ) -> Response {
        requests.lock().unwrap().push(file);
        Json(json!({
            "subtitles": [
                { "url": "https://subs.example/en-1", "lang": "eng" },
                { "url": "https://subs.example/es-1", "lang": "spa" },
                { "url": "https://subs.example/pob-1", "lang": "pob" },
                { "url": "https://subs.example/por-1", "lang": "por" },
                { "url": "https://subs.example/en-1", "lang": "eng" },
                { "url": "notaurl", "lang": "eng" }
            ]
        }))
        .into_response()
    }

    async fn spawn_mock() -> (String, Arc<Mutex<Vec<String>>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/subtitles/{kind}/{file}", get(mock_subtitles))
            .with_state(Arc::clone(&requests));
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), requests, handle)
    }

    #[tokio::test]
    async fn searches_open_subtitles_and_prioritizes_languages() {
        let (base, requests, server) = spawn_mock().await;
        let client = Client::builder().no_proxy().build().unwrap();

        let tracks =
            search_open_subtitles(&client, &base, "tt0133093", MediaType::Movie, None, None)
                .await
                .unwrap();
        assert_eq!(tracks.len(), 4);
        assert_eq!(
            tracks
                .iter()
                .map(|track| track.label.as_str())
                .collect::<Vec<_>>(),
            vec![
                "Português (BR) #1",
                "Português (BR) #2",
                "Inglês #1",
                "Espanhol #1"
            ]
        );
        assert_eq!(tracks[0].lang, "pt-BR");
        assert!(tracks[0].url.starts_with("/api/subtitles/file?url="));
        assert!(tracks[0].url.contains("https%3A%2F%2Fsubs.example%2Fpob-1"));
        assert_eq!(requests.lock().unwrap()[0], "tt0133093.json");

        let _ = search_open_subtitles(
            &client,
            &base,
            "tt0944947",
            MediaType::Series,
            Some(2),
            Some(5),
        )
        .await
        .unwrap();
        assert_eq!(
            requests.lock().unwrap().last().map(String::as_str),
            Some("tt0944947:2:5.json")
        );
        server.abort();
    }

    #[tokio::test]
    async fn fetches_remote_subtitle_and_converts_to_vtt() {
        async fn remote_srt() -> impl IntoResponse {
            (
                StatusCode::OK,
                [("content-type", "application/x-subrip")],
                "1\r\n00:00:01,000 --> 00:00:02,000\r\nLegenda\r\n",
            )
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let app = Router::new().route("/legenda.srt", get(remote_srt));
            let _ = axum::serve(listener, app).await;
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let vtt = fetch_subtitle_vtt(&client, &format!("http://{address}/legenda.srt"))
            .await
            .unwrap();
        assert!(vtt.starts_with("WEBVTT\n\n"));
        assert!(vtt.contains("00:00:01.000 --> 00:00:02.000"));
        assert!(vtt.contains("Legenda"));
        handle.abort();
    }
}
