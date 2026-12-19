//! Ponte de fallback para desafios de navegador (Cloudflare/403) via WebView
//! e cache em memória de cookies/`User-Agent` por domínio.
//!
//! O `mythra-core` não depende do Tauri: o shell registra um handler (no
//! desktop/Android uma WebView oculta resolve o desafio e devolve os cookies
//! reais). Quando nenhum handler está registrado (ex.: servidor standalone ou
//! testes), o runtime simplesmente mantém o fluxo normal de erro/fallback
//! entre espelhos.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use url::Url;

/// Tempo máximo de vida dos cookies/UA capturados por domínio.
const SESSION_TTL: Duration = Duration::from_secs(30 * 60);
/// Limite de domínios em cache para evitar crescimento indefinido.
const MAX_CACHED_DOMAINS: usize = 128;

/// Pedido de resolução de desafio em WebView.
#[derive(Debug, Clone)]
pub struct WebViewFallbackRequest {
    /// URL original que respondeu com desafio/bloqueio.
    pub url: String,
    /// Classificação curta do problema (`cloudflare_challenge`, `http_403`,
    /// `http_429`, ...).
    pub reason: String,
    /// Tempo máximo que o fallback pode levar.
    pub timeout_ms: u64,
}

/// Resultado do fallback em WebView: cookies/UA reais para reutilizar em
/// requisições `reqwest` e, opcionalmente, a URL final/embed carregada.
#[derive(Debug, Clone, Default)]
pub struct WebViewFallbackResult {
    /// Cookies no formato `nome=valor` (o `attributes` do Set-Cookie é ignorado).
    pub cookies: Vec<String>,
    /// `User-Agent` efetivamente usado pela WebView.
    pub user_agent: Option<String>,
    /// URL final após redirects/desafio (útil para embed/stream nativo).
    pub final_url: Option<String>,
    /// URL direta de embed/mídia detectada na WebView, quando aplicável.
    pub embed_url: Option<String>,
    /// HTML final capturado, quando disponível (opcional).
    pub html: Option<String>,
}

pub type WebViewFallbackFuture =
    Pin<Box<dyn Future<Output = Option<WebViewFallbackResult>> + Send + 'static>>;
pub type WebViewFallbackHandler =
    Arc<dyn Fn(WebViewFallbackRequest) -> WebViewFallbackFuture + Send + Sync + 'static>;

static HANDLER: OnceLock<Mutex<Option<WebViewFallbackHandler>>> = OnceLock::new();

fn handler_slot() -> &'static Mutex<Option<WebViewFallbackHandler>> {
    HANDLER.get_or_init(|| Mutex::new(None))
}

/// Registra (ou substitui) o handler global de WebView.
pub fn register_webview_fallback(handler: WebViewFallbackHandler) {
    let mut guard = handler_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = Some(handler);
}

/// Remove o handler global (principalmente para testes).
pub fn clear_webview_fallback() {
    let mut guard = handler_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *guard = None;
}

/// `true` quando o shell registrou um fallback de WebView.
pub fn has_webview_fallback() -> bool {
    handler_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_some()
}

/// Executa o fallback de WebView, respeitando um timeout interno adicional.
pub async fn resolve_with_webview(
    request: WebViewFallbackRequest,
) -> Option<WebViewFallbackResult> {
    let handler = handler_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()?;
    let timeout = Duration::from_millis(request.timeout_ms.clamp(1_000, 15_000));
    match tokio::time::timeout(timeout, handler(request)).await {
        Ok(result) => result,
        Err(_) => {
            tracing::debug!("fallback de WebView excedeu o timeout interno");
            None
        }
    }
}

#[derive(Debug, Clone)]
struct DomainSession {
    cookies: HashMap<String, String>,
    user_agent: Option<String>,
    updated_at: Instant,
}

static SESSIONS: OnceLock<Mutex<HashMap<String, DomainSession>>> = OnceLock::new();

fn sessions() -> &'static Mutex<HashMap<String, DomainSession>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn normalized_host(url: &Url) -> Option<String> {
    let host = url
        .host_str()
        .map(str::trim)
        .filter(|host| !host.is_empty())?
        .to_ascii_lowercase();
    // Portas explícitas (ex.: mocks locais em 127.0.0.1:xxxx) isolam sessões;
    // URLs públicas padrão (443/80) continuam agrupadas apenas pelo host.
    match url.port() {
        Some(port) => Some(format!("{host}:{port}")),
        None => Some(host),
    }
}

fn parse_cookie_pair(raw: &str) -> Option<(String, String)> {
    // Aceita tanto `cf_clearance=abc` quanto uma linha `Set-Cookie` completa.
    let head = raw.split(';').next().unwrap_or(raw).trim();
    let (name, value) = head.split_once('=')?;
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    Some((name.to_owned(), value.trim().to_owned()))
}

/// Guarda cookies/UA capturados por domínio para reutilização automática nas
/// próximas chamadas `reqwest`.
pub fn remember_webview_session(request_url: &str, result: &WebViewFallbackResult) {
    let Some(host) = Url::parse(request_url)
        .ok()
        .as_ref()
        .and_then(normalized_host)
    else {
        return;
    };
    let mut guard = sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.len() >= MAX_CACHED_DOMAINS && !guard.contains_key(&host) {
        // Descarta as sessões mais antigas.
        let now = Instant::now();
        guard.retain(|_, session| now.duration_since(session.updated_at) < SESSION_TTL);
        if guard.len() >= MAX_CACHED_DOMAINS {
            guard.clear();
        }
    }
    let entry = guard.entry(host).or_insert_with(|| DomainSession {
        cookies: HashMap::new(),
        user_agent: None,
        updated_at: Instant::now(),
    });
    for raw in &result.cookies {
        if let Some((name, value)) = parse_cookie_pair(raw) {
            entry.cookies.insert(name, value);
        }
    }
    if let Some(agent) = result
        .user_agent
        .as_deref()
        .map(str::trim)
        .filter(|agent| !agent.is_empty())
    {
        entry.user_agent = Some(agent.to_owned());
    }
    entry.updated_at = Instant::now();
}

fn active_session(host: &str) -> Option<DomainSession> {
    let mut guard = sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let session = guard.get(host)?.clone();
    if session.updated_at.elapsed() >= SESSION_TTL {
        guard.remove(host);
        return None;
    }
    Some(session)
}

fn session_cookie_header(host: &str) -> Option<String> {
    let session = active_session(host)?;
    if session.cookies.is_empty() {
        return None;
    }
    let mut pairs: Vec<(String, String)> = session.cookies.into_iter().collect();
    pairs.sort_by(|left, right| left.0.cmp(&right.0));
    Some(
        pairs
            .into_iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; "),
    )
}

fn session_user_agent(host: &str) -> Option<String> {
    active_session(host)?.user_agent
}

/// Cabeçalho `Cookie` em cache para o host da URL, se existir.
pub fn cookie_header_for_url(url: &Url) -> Option<String> {
    normalized_host(url).and_then(|host| session_cookie_header(&host))
}

/// `User-Agent` em cache para o host da URL, se existir.
pub fn user_agent_for_url(url: &Url) -> Option<String> {
    normalized_host(url).and_then(|host| session_user_agent(&host))
}

/// Aplica cookies/UA capturados por WebView a um mapa de headers de requisição.
/// O `Cookie` existente é preservado e mesclado (sem duplicar nomes).
pub fn apply_session_headers(headers: &mut HashMap<String, String>, url: &Url) {
    let Some(host) = normalized_host(url) else {
        return;
    };
    if let Some(agent) = session_user_agent(&host) {
        headers.insert("user-agent".to_owned(), agent);
    }
    let Some(cached_cookie) = session_cookie_header(&host) else {
        return;
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let existing = headers.get("cookie").cloned().unwrap_or_default();
    for raw in existing.split(';').chain(cached_cookie.split(';')) {
        if let Some((name, value)) = parse_cookie_pair(raw) {
            if let Some(index) = seen.get(&name).copied() {
                // Cookie capturado pela WebView tem prioridade sobre o antigo.
                pairs[index] = (name, value);
            } else {
                seen.insert(name.clone(), pairs.len());
                pairs.push((name, value));
            }
        }
    }
    if !pairs.is_empty() {
        headers.insert(
            "cookie".to_owned(),
            pairs
                .into_iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; "),
        );
    }
}

/// Limpa o cache de sessões de domínio (usado em testes).
pub fn clear_webview_sessions() {
    sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caches_cookies_and_user_agent_per_domain_and_applies_to_headers() {
        clear_webview_sessions();
        let result = WebViewFallbackResult {
            cookies: vec![
                "cf_clearance=token-123; Path=/; HttpOnly; Secure".to_owned(),
                "__cf_bm=bm-1".to_owned(),
            ],
            user_agent: Some("MythraWebView/1.0".to_owned()),
            ..Default::default()
        };
        remember_webview_session("https://mirror.example/page", &result);

        let url = Url::parse("https://mirror.example/api/search").unwrap();
        assert_eq!(
            cookie_header_for_url(&url).as_deref(),
            Some("__cf_bm=bm-1; cf_clearance=token-123")
        );
        assert_eq!(
            user_agent_for_url(&url).as_deref(),
            Some("MythraWebView/1.0")
        );

        let mut headers = HashMap::from([("cookie".to_owned(), "cf_clearance=old".to_owned())]);
        apply_session_headers(&mut headers, &url);
        assert_eq!(
            headers.get("cookie").map(String::as_str),
            Some("cf_clearance=token-123; __cf_bm=bm-1")
        );
        clear_webview_sessions();
    }
}
