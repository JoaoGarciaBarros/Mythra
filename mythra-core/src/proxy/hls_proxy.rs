//! Proxy Axum com streaming de chunks, bypass de CORS e reescrita de HLS.
//!
//! ## Rota
//!
//! ```text
//! GET /proxy?url=<url codificada>&headers=<json codificado>
//! ```
//!
//! * `url` é obrigatória e deve usar `http` ou `https`.
//! * `headers` é opcional: um objeto JSON `{ "Referer": "...", "User-Agent":
//!   "..." }`. Os nomes são normalizados para minúsculas e headers hop-by-hop
//!   (ou perigosos, como `Host` e `Accept-Encoding`) são ignorados.
//! * Se `User-Agent` não for informado, o upstream recebe
//!   [`crate::BROWSER_USER_AGENT`] moderno e `Referer: https://{host}/`
//!   derivado do host real quando ausente.
//!
//! ## Respostas
//!
//! * **Playlist HLS** (content-type `*mpegurl*` ou URL `.m3u8` com conteúdo
//!   textual): é lida com limite de tamanho, reescrita e devolvida como
//!   `application/vnd.apple.mpegurl`. Todas as URIs de segmentos, sub-playlists,
//!   chaves (`EXT-X-KEY`, `EXT-X-SESSION-KEY`), `EXT-X-MAP` e `EXT-X-MEDIA` são
//!   trocadas por caminhos `/proxy?...` que preservam os headers.
//! * **Demais respostas** (`.ts`, `.m4s`, `.mp4`, imagens etc.): o corpo da
//!   resposta é conectado diretamente ao cliente via `bytes_stream()`, sem
//!   bufferizar o arquivo inteiro. `Range` e respostas `206 Partial Content` são
//!   repassados, viabilizando seek em MP4 e streaming de vídeo longo.
//!
//! ## Segurança
//!
//! Este é um proxy aberto por design para uso local (localhost/Tauri/WebView).
//! Não exponha a porta do servidor à internet sem autenticação e uma política
//! de allowlist/SSRF, pois qualquer cliente poderia requisitar URLs arbitrárias
//! a partir da máquina do usuário.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Query, State};
use axum::http::header::{
    ACCEPT, ACCEPT_RANGES, CACHE_CONTROL, CONTENT_RANGE, CONTENT_TYPE, IF_MODIFIED_SINCE,
    IF_NONE_MATCH, IF_RANGE, RANGE, USER_AGENT,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use futures_util::StreamExt;
use reqwest::Client;
use serde::Deserialize;
use url::{form_urlencoded, Url};

use crate::error::{MythraError, Result};
use crate::security;
use crate::BROWSER_USER_AGENT;

/// Limite de uma playlist HLS mantida em memória (4 MiB).
const MAX_PLAYLIST_BYTES: usize = 4 * 1024 * 1024;

/// Limite do corpo de uma resposta de erro do upstream repassada ao cliente.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

/// Headers de resposta do upstream que fazem sentido para mídia/streaming.
const PASSTHROUGH_RESPONSE_HEADERS: &[&str] = &[
    "accept-ranges",
    "cache-control",
    "content-disposition",
    "content-encoding",
    "content-language",
    "content-length",
    "content-range",
    "content-type",
    "etag",
    "expires",
    "last-modified",
];

/// Allowlist de headers de requisição aceitos do chamador do proxy.
///
/// Qualquer outro nome (incluindo Host, Cookie, Authorization, headers
/// hop-by-hop e cabeçalhos arbitrários) é descartado.
const ALLOWED_REQUEST_HEADERS: &[&str] = &[
    "accept",
    "accept-language",
    "cache-control",
    "if-modified-since",
    "if-none-match",
    "if-range",
    "origin",
    "range",
    "referer",
    "user-agent",
    "x-requested-with",
];

const MAX_HEADERS_JSON_BYTES: usize = 16 * 1024;

/// Estado compartilhado do proxy.
#[derive(Clone)]
pub struct ProxyState {
    client: Client,
    /// Caminho público usado ao reescrever URIs HLS (padrão: `/proxy`).
    proxy_path: Arc<str>,
    user_agent: Arc<str>,
    session_token: Arc<str>,
    allow_private_targets: bool,
}

impl ProxyState {
    /// Cria o estado com o cliente HTTP de streaming (ver
    /// [`crate::build_proxy_client`]).
    pub fn new(client: Client) -> Self {
        Self {
            client,
            proxy_path: Arc::from("/proxy"),
            user_agent: Arc::from(BROWSER_USER_AGENT),
            session_token: Arc::from(""),
            allow_private_targets: false,
        }
    }

    /// Token de sessão inserido nas URLs reescritas de playlists HLS.
    pub fn with_session_token(mut self, token: impl Into<String>) -> Self {
        self.session_token = Arc::from(token.into());
        self
    }

    /// Permite destinos locais/privados (apenas testes/desenvolvimento
    /// explicitamente opt-in; produção mantém o bloqueio anti-SSRF).
    pub fn with_private_targets_allowed(mut self, allow: bool) -> Self {
        self.allow_private_targets = allow;
        self
    }

    /// Define o caminho público do proxy usado nas playlists reescritas.
    ///
    /// Útil se o roteador for montado sob um prefixo (ex.: `/api/proxy`). O
    /// valor deve ser um caminho absoluto começando com `/`; o valor padrão é
    /// `/proxy`.
    pub fn with_proxy_path(mut self, proxy_path: impl Into<String>) -> Self {
        let path = proxy_path.into();
        let normalized = if path.trim().is_empty() {
            "/proxy".to_owned()
        } else if path.starts_with('/') {
            path
        } else {
            format!("/{path}")
        };
        self.proxy_path = Arc::from(normalized);
        self
    }
}

/// Parâmetros de query da rota `/proxy`.
#[derive(Debug, Deserialize)]
pub struct ProxyQuery {
    /// URL absoluta de destino (`http`/`https`).
    pub url: String,
    /// JSON codificado com headers customizados (opcional).
    #[serde(default)]
    pub headers: Option<String>,
}

/// Monta um `Router` pronto (com estado aplicado) contendo `GET /proxy`.
///
/// Pode ser combinado com o roteador principal via `Router::merge`.
pub fn router(state: ProxyState) -> Router {
    Router::new()
        .route("/proxy", get(proxy_handler))
        .with_state(state)
}

/// Handler de `GET /proxy`.
pub async fn proxy_handler(
    State(state): State<ProxyState>,
    Query(query): Query<ProxyQuery>,
    incoming_headers: HeaderMap,
) -> Result<Response> {
    // 1. Valida entrada e normaliza headers customizados.
    let headers = parse_proxy_headers(query.headers.as_deref())?;
    let target = parse_upstream_url(&query.url)?;
    security::validate_outbound_parsed_url(&target, state.allow_private_targets)?;
    let target_host = target.host_str().unwrap_or("desconhecido").to_owned();

    // 2. Monta a requisição upstream com headers customizados + User-Agent padrão.
    let mut request = state.client.get(target.clone());

    for (name, value) in &headers {
        request = request.header(name.as_str(), value.as_str());
    }
    if !headers.contains_key(USER_AGENT.as_str()) {
        request = request.header(USER_AGENT, state.user_agent.as_ref());
    }
    if !headers.contains_key("referer") {
        if let Some(host) = target.host_str() {
            let origin = match target.port() {
                Some(port) => format!("{}://{}:{}", target.scheme(), host, port),
                None => format!("{}://{}", target.scheme(), host),
            };
            request = request.header("referer", format!("{origin}/"));
        }
    }
    if !headers.contains_key(ACCEPT.as_str()) {
        request = request.header(ACCEPT, "*/*");
    }

    // Range e validadores condicionais do cliente são repassados para que
    // players consigam fazer seek em MP4 e revalidar cache.
    for name in [RANGE, IF_RANGE, IF_NONE_MATCH, IF_MODIFIED_SINCE] {
        if let Some(value) = incoming_headers.get(&name) {
            request = request.header(name, value.clone());
        }
    }

    let upstream = request.send().await.map_err(|error| {
        MythraError::Upstream(format!(
            "falha ao acessar '{target_host}' através do proxy: {error}"
        ))
    })?;

    let status = upstream.status();
    let final_url = upstream.url().clone();
    let content_type = upstream.headers().get(CONTENT_TYPE).cloned();

    // 3. Erros do upstream são repassados com o status original.
    if !status.is_success() {
        let headers_before = upstream.headers().clone();
        let body = read_limited(upstream, MAX_ERROR_BODY_BYTES)
            .await
            .unwrap_or_default();
        let mut response = response_with_body(Body::from(body));
        *response.status_mut() = status;
        let response_headers = response.headers_mut();
        if let Some(value) = content_type {
            response_headers.insert(CONTENT_TYPE, value);
        } else {
            response_headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        }
        for name in [ACCEPT_RANGES, CONTENT_RANGE] {
            if let Some(value) = headers_before.get(&name) {
                response_headers.insert(name, value.clone());
            }
        }
        response_headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(response);
    }

    // 4. Playlist HLS: buffer limitado + reescrita.
    if is_hls_playlist(&final_url, &target, content_type.as_ref()) {
        let bytes = read_limited(upstream, MAX_PLAYLIST_BYTES).await?;
        let playlist = String::from_utf8_lossy(&bytes);
        let token = (!state.session_token.is_empty()).then_some(state.session_token.as_ref());
        let rewritten =
            rewrite_playlist(&playlist, &final_url, &headers, &state.proxy_path, token)?;

        let mut response = response_with_body(Body::from(rewritten.into_bytes()));
        *response.status_mut() = status;
        let response_headers = response.headers_mut();
        response_headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.apple.mpegurl"),
        );
        response_headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(response);
    }

    // 5. Binários: streaming direto, sem carregar o corpo em memória.
    let upstream_headers = upstream.headers().clone();
    let stream = upstream.bytes_stream();

    let mut response = response_with_body(Body::from_stream(stream));
    *response.status_mut() = status;
    let response_headers = response.headers_mut();

    for (name, value) in &upstream_headers {
        if PASSTHROUGH_RESPONSE_HEADERS.contains(&name.as_str()) {
            response_headers.append(name.clone(), value.clone());
        }
    }

    Ok(response)
}

/// Reconstrói uma playlist HLS fazendo todas as URIs passarem pelo proxy.
///
/// * `base_url` deve ser a URL **final** da playlist (após redirects), pois
///   URIs relativas são resolvidas contra ela.
/// * URIs relativas, absolutas, protocol-relative (`//cdn/...`) e com query
///   string são resolvidas com [`Url::join`] e envolvidas em
///   `{proxy_path}?url=...`.
/// * URIs com esquemas não HTTP(S) (ex.: `data:`) são preservadas como estão.
/// * Linhas de comentário com atributos `URI="..."` (`EXT-X-KEY`,
///   `EXT-X-SESSION-KEY`, `EXT-X-MAP`, `EXT-X-MEDIA`,
///   `EXT-X-I-FRAME-STREAM-INF`, `EXT-X-RENDITION-REPORT`, ...) têm apenas o
///   valor de `URI` reescrito; os demais atributos são mantidos.
/// * Quebras de linha são normalizadas para `\n` e um BOM UTF-8 inicial é
///   removido.
pub fn rewrite_playlist(
    playlist: &str,
    base_url: &Url,
    headers: &BTreeMap<String, String>,
    proxy_path: &str,
    session_token: Option<&str>,
) -> Result<String> {
    if !matches!(base_url.scheme(), "http" | "https") {
        return Err(MythraError::InvalidResponse(format!(
            "a URL base da playlist HLS deve usar http/https, recebido '{}'",
            base_url.scheme()
        )));
    }

    let headers_json = if headers.is_empty() {
        None
    } else {
        Some(serde_json::to_string(headers).map_err(|error| {
            MythraError::InvalidResponse(format!(
                "não foi possível serializar os headers da playlist: {error}"
            ))
        })?)
    };

    let playlist = playlist.strip_prefix('\u{feff}').unwrap_or(playlist);
    let mut rewritten_lines = Vec::new();

    for raw_line in playlist.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim();

        if trimmed.is_empty() {
            rewritten_lines.push(String::new());
        } else if trimmed.starts_with('#') {
            if trimmed.starts_with("#EXT") && trimmed.contains("URI=\"") {
                rewritten_lines.push(rewrite_uri_attributes(
                    line,
                    base_url,
                    headers_json.as_deref(),
                    proxy_path,
                    session_token,
                )?);
            } else {
                rewritten_lines.push(line.to_owned());
            }
        } else {
            match resolve_proxy_target(base_url, trimmed)? {
                Some(target) => rewritten_lines.push(build_proxy_url(
                    target.as_str(),
                    headers_json.as_deref(),
                    proxy_path,
                    session_token,
                )),
                None => rewritten_lines.push(trimmed.to_owned()),
            }
        }
    }

    Ok(rewritten_lines.join("\n"))
}

/// Cria uma resposta vazia com status padrão `200 OK`.
fn response_with_body(body: Body) -> Response {
    Response::new(body)
}

/// Valida e normaliza a URL de destino do proxy.
fn parse_upstream_url(raw: &str) -> Result<Url> {
    let target = Url::parse(raw.trim()).map_err(|error| {
        MythraError::InvalidInput(format!("url inválida para o proxy: {error}"))
    })?;

    if !matches!(target.scheme(), "http" | "https") {
        return Err(MythraError::InvalidInput(format!(
            "o proxy aceita apenas URLs http/https, recebido esquema '{}'",
            target.scheme()
        )));
    }
    if target.host_str().is_none() {
        return Err(MythraError::InvalidInput(
            "a url de destino do proxy precisa ter um host".to_owned(),
        ));
    }

    Ok(target)
}

/// Faz parse do JSON de headers, valida nomes/valores e remove headers proibidos.
///
/// O mapa retornado é ordenado (`BTreeMap`) para que a serialização usada nas
/// URLs reescritas seja determinística.
fn parse_proxy_headers(raw: Option<&str>) -> Result<BTreeMap<String, String>> {
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    if raw.len() > MAX_HEADERS_JSON_BYTES {
        return Err(MythraError::InvalidInput(format!(
            "o parâmetro 'headers' excedeu o limite de {MAX_HEADERS_JSON_BYTES} bytes"
        )));
    }

    let parsed: HashMap<String, String> = serde_json::from_str(raw).map_err(|error| {
        MythraError::InvalidInput(format!(
            "o parâmetro 'headers' deve ser um objeto JSON com valores string: {error}"
        ))
    })?;

    let mut normalized = BTreeMap::new();
    for (name, value) in parsed {
        let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            MythraError::InvalidInput(format!("nome de header inválido '{name}': {error}"))
        })?;
        let canonical_name = header_name.as_str();

        if !ALLOWED_REQUEST_HEADERS.contains(&canonical_name) {
            tracing::debug!(
                header = canonical_name,
                "header fora da allowlist foi ignorado no proxy"
            );
            continue;
        }

        HeaderValue::from_str(&value).map_err(|error| {
            MythraError::InvalidInput(format!("valor inválido para o header '{name}': {error}"))
        })?;

        normalized.insert(canonical_name.to_owned(), value);
    }

    Ok(normalized)
}

/// Detecta se a resposta upstream é uma playlist HLS.
fn is_hls_playlist(
    final_url: &Url,
    requested_url: &Url,
    content_type: Option<&HeaderValue>,
) -> bool {
    let content_type = content_type
        .and_then(|value| value.to_str().ok())
        .map(str::to_ascii_lowercase);

    if let Some(content_type) = &content_type {
        if content_type.contains("mpegurl") {
            return true;
        }
    }

    let looks_textual = match &content_type {
        None => true,
        Some(value) => value.starts_with("text/plain") || value.contains("octet-stream"),
    };

    looks_textual
        && [final_url, requested_url]
            .iter()
            .any(|url| url_looks_like_hls_playlist(url))
}

/// `true` quando o caminho termina em `.m3u8` ou quando a URL é um proxy
/// (ex.: `/api/proxy?url=...%2Findex.m3u8...`) cujo parâmetro `url` aponta
/// para um manifesto HLS.
fn url_looks_like_hls_playlist(url: &Url) -> bool {
    if url.path().to_ascii_lowercase().ends_with(".m3u8") {
        return true;
    }
    url.query_pairs().any(|(key, value)| {
        key == "url"
            && value
                .split(['?', '#'])
                .next()
                .unwrap_or("")
                .to_ascii_lowercase()
                .ends_with(".m3u8")
    })
}

/// Lê o corpo de uma resposta em chunks, respeitando um limite máximo.
///
/// Usado apenas para playlists e mensagens de erro; mídia binária nunca passa
/// por aqui.
async fn read_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(MythraError::Upstream(
                "tempo total excedido ao ler resposta upstream (slow-drip)".to_owned(),
            ));
        }
        let next = match tokio::time::timeout(remaining, stream.next()).await {
            Ok(next) => next,
            Err(_) => {
                return Err(MythraError::Upstream(
                    "tempo total excedido ao ler resposta upstream (slow-drip)".to_owned(),
                ))
            }
        };
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!("erro ao ler corpo da resposta upstream: {error}"))
        })?;

        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::Upstream(format!(
                "resposta upstream excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

/// Resolve uma URI de playlist contra a URL final do manifesto.
///
/// Retorna `Ok(None)` para URIs vazias ou com esquema não HTTP(S), que devem ser
/// preservadas sem proxy (ex.: chaves `data:`).
fn resolve_proxy_target(base_url: &Url, uri: &str) -> Result<Option<Url>> {
    let uri = uri.trim();
    if uri.is_empty() {
        return Ok(None);
    }

    match Url::parse(uri) {
        Ok(parsed) => {
            if matches!(parsed.scheme(), "http" | "https") {
                Ok(Some(parsed))
            } else {
                Ok(None)
            }
        }
        Err(url::ParseError::RelativeUrlWithoutBase) => {
            let joined = base_url.join(uri).map_err(|error| {
                MythraError::InvalidResponse(format!(
                    "URI inválida '{uri}' na playlist HLS: {error}"
                ))
            })?;
            if matches!(joined.scheme(), "http" | "https") {
                Ok(Some(joined))
            } else {
                Ok(None)
            }
        }
        Err(error) => Err(MythraError::InvalidResponse(format!(
            "URI inválida '{uri}' na playlist HLS: {error}"
        ))),
    }
}

/// Reescreve todos os atributos `URI="..."` de uma linha de tag HLS.
fn rewrite_uri_attributes(
    line: &str,
    base_url: &Url,
    headers_json: Option<&str>,
    proxy_path: &str,
    session_token: Option<&str>,
) -> Result<String> {
    const NEEDLE: &str = "URI=\"";

    let mut rewritten = String::with_capacity(line.len() + 64);
    let mut cursor = 0usize;

    while let Some(relative_start) = line[cursor..].find(NEEDLE) {
        let attribute_start = cursor + relative_start;
        let value_start = attribute_start + NEEDLE.len();

        let Some(relative_end) = line[value_start..].find('"') else {
            return Err(MythraError::InvalidResponse(
                "atributo URI sem aspas de fechamento na playlist HLS".to_owned(),
            ));
        };
        let value_end = value_start + relative_end;
        let uri = &line[value_start..value_end];

        rewritten.push_str(&line[cursor..value_start]);
        match resolve_proxy_target(base_url, uri)? {
            Some(target) => {
                rewritten.push_str(&build_proxy_url(
                    target.as_str(),
                    headers_json,
                    proxy_path,
                    session_token,
                ));
            }
            None => rewritten.push_str(uri),
        }
        rewritten.push('"');

        cursor = value_end + 1;
    }

    rewritten.push_str(&line[cursor..]);
    Ok(rewritten)
}

/// Monta a URL relativa do proxy (`/proxy?url=...&headers=...`).
///
/// O caminho é root-relative para que o player o resolva contra a origem do
/// próprio servidor Mythra, independentemente da origem do manifesto original.
fn build_proxy_url(
    target: &str,
    headers_json: Option<&str>,
    proxy_path: &str,
    session_token: Option<&str>,
) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("url", target);
    if let Some(headers_json) = headers_json {
        serializer.append_pair("headers", headers_json);
    }
    if let Some(token) = session_token.filter(|value| !value.is_empty()) {
        serializer.append_pair("token", token);
    }
    format!("{proxy_path}?{}", serializer.finish())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::header::{ACCEPT_RANGES, CONTENT_RANGE, ORIGIN};
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    use axum::routing::get as axum_get;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    fn fixture_headers() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("origin".to_owned(), "https://app.example".to_owned()),
            ("referer".to_owned(), "https://app.example/".to_owned()),
            ("user-agent".to_owned(), "CustomPlayer/2.0".to_owned()),
        ])
    }

    /// Extrai o valor do primeiro atributo `URI="..."` de uma linha.
    fn extract_uri_attribute(line: &str) -> &str {
        let start = line.find("URI=\"").expect("linha deveria ter URI") + 5;
        let end = line[start..].find('"').expect("URI deveria fechar aspas") + start;
        &line[start..end]
    }

    /// Lê um parâmetro de query de uma URL de proxy root-relative.
    fn query_param(proxy_url: &str, key: &str) -> Option<String> {
        let parsed = Url::parse(&format!("http://localhost:8787{proxy_url}")).ok()?;
        parsed
            .query_pairs()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.into_owned())
    }

    #[test]
    fn rewrites_relative_absolute_key_and_attribute_uris() {
        let playlist = "\u{feff}#EXTM3U\r\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"keys/enc.key\",IV=0x1\r\n\
#EXT-X-MAP:URI=\"/init.mp4\"\r\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",URI=\"audio/index.m3u8\",NAME=\"English\"\r\n\
#EXTINF:4.0,\r\n\
seg-1.ts\r\n\
#EXTINF:4.0,\r\n\
https://cdn.example.com/seg-2.ts?token=a%20b\r\n\
#EXT-X-STREAM-INF:BANDWIDTH=800000\r\n\
sub/720p.m3u8\r\n";
        let base = Url::parse("https://origin.example/hls/master/index.m3u8").unwrap();
        let headers = fixture_headers();

        let rewritten = rewrite_playlist(playlist, &base, &headers, "/proxy", None).unwrap();

        assert!(!rewritten.starts_with('\u{feff}'));
        assert!(!rewritten.contains('\r'));
        let lines: Vec<&str> = rewritten.lines().collect();

        assert_eq!(lines[0], "#EXTM3U");

        // Chave AES-128: URI reescrita, demais atributos preservados.
        let key_uri = extract_uri_attribute(lines[1]);
        assert!(key_uri.starts_with("/proxy?"));
        assert_eq!(
            query_param(key_uri, "url").as_deref(),
            Some("https://origin.example/hls/master/keys/enc.key")
        );
        let headers_param = query_param(key_uri, "headers").expect("headers preservados");
        let decoded: BTreeMap<String, String> = serde_json::from_str(&headers_param).unwrap();
        assert_eq!(decoded, headers);
        assert!(lines[1].ends_with(",IV=0x1"));

        // EXT-X-MAP com URI absoluta no host.
        let map_uri = extract_uri_attribute(lines[2]);
        assert_eq!(
            query_param(map_uri, "url").as_deref(),
            Some("https://origin.example/init.mp4")
        );

        // EXT-X-MEDIA: áudio relativo; atributos não-URI intactos.
        assert!(lines[3].starts_with("#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",URI=\""));
        assert!(lines[3].ends_with(",NAME=\"English\""));
        assert_eq!(
            query_param(extract_uri_attribute(lines[3]), "url").as_deref(),
            Some("https://origin.example/hls/master/audio/index.m3u8")
        );

        // Segmento relativo.
        assert_eq!(
            query_param(lines[5], "url").as_deref(),
            Some("https://origin.example/hls/master/seg-1.ts")
        );

        // Segmento absoluto com query string preservada.
        assert_eq!(
            query_param(lines[7], "url").as_deref(),
            Some("https://cdn.example.com/seg-2.ts?token=a%20b")
        );

        // Sub-playlist relativa.
        assert_eq!(
            query_param(lines[9], "url").as_deref(),
            Some("https://origin.example/hls/master/sub/720p.m3u8")
        );
    }

    #[test]
    fn detects_hls_for_proxy_url_with_m3u8_inner_target() {
        let proxy_url = Url::parse(
            "https://www.kairou.space/api/proxy?url=https%3A%2F%2Fcdn-sv01.maximaimg.online%2Fstream%2Fc%2Fchainsaw-man-dublado%2F01.mp4%2Findex.m3u8&referer=https%3A%2F%2Fapi.anivideo.net%2F&mediaToken=TOKEN",
        )
        .unwrap();
        assert!(is_hls_playlist(&proxy_url, &proxy_url, None));
        let generic = HeaderValue::from_static("application/octet-stream");
        assert!(is_hls_playlist(&proxy_url, &proxy_url, Some(&generic)));
        let mp4_url = Url::parse(
            "https://www.kairou.space/api/proxy?url=https%3A%2F%2Frr3---sn-hvaquxaxjvh-3p8ez.googlevideo.com%2Fvideoplayback%3Fid%3Dabc&referer=https%3A%2F%2Fwww.blogger.com%2F&mediaToken=TOKEN",
        )
        .unwrap();
        assert!(!is_hls_playlist(&mp4_url, &mp4_url, Some(&generic)));
    }

    #[test]
    fn omits_headers_param_when_no_custom_headers_exist() {
        let base = Url::parse("https://origin.example/live/index.m3u8").unwrap();
        let headers = BTreeMap::new();
        let rewritten = rewrite_playlist(
            "#EXTM3U\n#EXTINF:1.0,\n//cdn.example/seg.ts\n?token=1\n",
            &base,
            &headers,
            "/proxy",
            None,
        )
        .unwrap();
        let lines: Vec<&str> = rewritten.lines().collect();

        assert!(query_param(lines[2], "headers").is_none());
        assert_eq!(
            query_param(lines[2], "url").as_deref(),
            Some("https://cdn.example/seg.ts")
        );
        assert_eq!(
            query_param(lines[3], "url").as_deref(),
            Some("https://origin.example/live/index.m3u8?token=1")
        );
    }

    #[test]
    fn preserves_non_http_schemes_and_rejects_malformed_uri() {
        let base = Url::parse("https://origin.example/master.m3u8").unwrap();
        let headers = BTreeMap::new();

        let rewritten = rewrite_playlist(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"data:text/plain;base64,AAAA\"\n",
            &base,
            &headers,
            "/proxy",
            None,
        )
        .unwrap();
        assert!(rewritten.contains("URI=\"data:text/plain;base64,AAAA\""));

        let malformed = rewrite_playlist(
            "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"unterminated\n",
            &base,
            &headers,
            "/proxy",
            None,
        );
        assert!(matches!(malformed, Err(MythraError::InvalidResponse(_))));
    }

    // ---------------------------------------------------------------------
    // Teste de integração do proxy com um upstream local.
    // ---------------------------------------------------------------------

    fn custom_headers_ok(headers: &HeaderMap) -> bool {
        headers
            .get(USER_AGENT)
            .and_then(|value| value.to_str().ok())
            == Some("CustomPlayer/2.0")
            && headers.get("referer").and_then(|value| value.to_str().ok())
                == Some("https://app.example/")
            && headers.get(ORIGIN).and_then(|value| value.to_str().ok())
                == Some("https://app.example")
    }

    async fn upstream_master(headers: HeaderMap) -> Response {
        if !custom_headers_ok(&headers) {
            return (StatusCode::FORBIDDEN, "headers customizados ausentes").into_response();
        }

        let playlist = "#EXTM3U\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
#EXTINF:1.0,\n\
seg.ts\n\
#EXT-X-ENDLIST\n";
        let mut response = response_with_body(Body::from(playlist));
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/vnd.apple.mpegurl"),
        );
        response
    }

    async fn upstream_key(headers: HeaderMap) -> Response {
        if !custom_headers_ok(&headers) {
            return (StatusCode::FORBIDDEN, "headers customizados ausentes").into_response();
        }
        let mut response = response_with_body(Body::from(vec![9u8, 8, 7, 6]));
        response.headers_mut().insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        response
    }

    async fn upstream_segment(headers: HeaderMap) -> Response {
        if !custom_headers_ok(&headers) {
            return (StatusCode::FORBIDDEN, "headers customizados ausentes").into_response();
        }

        let range = headers
            .get(RANGE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();

        if range == "bytes=2-5" {
            let mut response = response_with_body(Body::from(vec![2u8, 3, 4, 5]));
            *response.status_mut() = StatusCode::PARTIAL_CONTENT;
            let response_headers = response.headers_mut();
            response_headers.insert(CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
            response_headers.insert(CONTENT_RANGE, HeaderValue::from_static("bytes 2-5/10"));
            response_headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
            response
        } else {
            let mut response = response_with_body(Body::from((0u8..10).collect::<Vec<_>>()));
            response
                .headers_mut()
                .insert(CONTENT_TYPE, HeaderValue::from_static("video/mp2t"));
            response
        }
    }

    async fn upstream_default_ua(headers: HeaderMap) -> Response {
        let agent = headers
            .get(USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        let referer = headers
            .get("referer")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default();
        if agent != BROWSER_USER_AGENT || !referer.starts_with("http://") || !referer.ends_with('/')
        {
            return (StatusCode::FORBIDDEN, "User-Agent/Referer padrão ausente").into_response();
        }
        let mut response = response_with_body(Body::from("default-ua-ok"));
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
        response
    }

    async fn spawn_server(router: Router) -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        (format!("http://{address}"), handle)
    }

    #[tokio::test]
    async fn proxy_injects_headers_rewrites_hls_and_streams_ranges() {
        let upstream_app = Router::new()
            .route("/master.m3u8", axum_get(upstream_master))
            .route("/key.bin", axum_get(upstream_key))
            .route("/seg.ts", axum_get(upstream_segment))
            .route("/default.mp4", axum_get(upstream_default_ua));
        let (upstream_base, upstream_task) = spawn_server(upstream_app).await;

        let upstream_client = Client::builder().no_proxy().build().unwrap();
        let proxy_app = router(
            ProxyState::new(upstream_client)
                .with_session_token("test-token")
                .with_private_targets_allowed(true),
        );
        let (proxy_base, proxy_task) = spawn_server(proxy_app).await;

        let client = Client::builder().no_proxy().build().unwrap();
        let custom_headers = serde_json::json!({
            "Referer": "https://app.example/",
            "User-Agent": "CustomPlayer/2.0",
            "Origin": "https://app.example",
            // Deve ser ignorado e não chegar ao upstream.
            "Host": "evil.example"
        })
        .to_string();

        let mut query = form_urlencoded::Serializer::new(String::new());
        query.append_pair("url", &format!("{upstream_base}/master.m3u8"));
        query.append_pair("headers", &custom_headers);
        query.append_pair("token", "test-token");

        // 1. Manifesto reescrito.
        let response = client
            .get(format!("{proxy_base}/proxy?{}", query.finish()))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response
            .headers()
            .get(CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("mpegurl"));

        let body = response.text().await.unwrap();
        let lines: Vec<&str> = body.lines().collect();
        assert_eq!(lines[0], "#EXTM3U");
        // A linha da chave tem o URI reescrito, mas mantém o restante do atributo.
        let key_uri = extract_uri_attribute(lines[1]).to_owned();
        assert!(key_uri.starts_with("/proxy?"));
        let key_url = Url::parse(&format!("{proxy_base}{key_uri}")).unwrap();
        let key_headers: BTreeMap<String, String> = serde_json::from_str(
            &key_url
                .query_pairs()
                .find(|(key, _)| key == "headers")
                .map(|(_, value)| value.into_owned())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            key_headers.get("referer").map(String::as_str),
            Some("https://app.example/")
        );
        assert!(!key_headers.contains_key("host"));

        // 2. Chave AES através do proxy reescrito: headers preservados + CORS.
        let key_response = client.get(key_url).send().await.unwrap();
        assert_eq!(key_response.status(), StatusCode::OK);
        assert_eq!(
            key_response.bytes().await.unwrap().as_ref(),
            &[9u8, 8, 7, 6]
        );

        // 3. Segmento através do proxy reescrito: headers + Range/206.
        let segment_url = format!("{proxy_base}{}", lines[3]);
        let segment_response = client
            .get(segment_url)
            .header(RANGE, "bytes=2-5")
            .send()
            .await
            .unwrap();
        assert_eq!(segment_response.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            segment_response
                .headers()
                .get(CONTENT_RANGE)
                .unwrap()
                .to_str()
                .unwrap(),
            "bytes 2-5/10"
        );
        assert_eq!(
            segment_response.bytes().await.unwrap().as_ref(),
            &[2u8, 3, 4, 5]
        );

        // 4. Binário sem headers customizados: User-Agent padrão + CORS + stream.
        let mut default_query = form_urlencoded::Serializer::new(String::new());
        default_query.append_pair("url", &format!("{upstream_base}/default.mp4"));
        default_query.append_pair("token", "test-token");
        let default_response = client
            .get(format!("{proxy_base}/proxy?{}", default_query.finish()))
            .send()
            .await
            .unwrap();
        assert_eq!(default_response.status(), StatusCode::OK);
        assert_eq!(default_response.text().await.unwrap(), "default-ua-ok");

        // 5. Erros de entrada são rejeitados com 400.
        let invalid_scheme = client
            .get(format!(
                "{proxy_base}/proxy?url=file%3A%2F%2F%2Fetc%2Fpasswd&token=test-token"
            ))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid_scheme.status(), StatusCode::BAD_REQUEST);

        upstream_task.abort();
        proxy_task.abort();
    }
}
