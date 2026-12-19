//! Resiliência de rede: resolução DNS com fallback DNS-over-HTTPS (DoH).
//!
//! Em redes móveis/Android (e em algumas operadoras/ISPs) domínios falham na
//! resolução DNS do sistema ou retornam respostas poisonadas (`0.0.0.0`, `::`
//! ou IPs privados para domínios públicos). O [`DohFallbackResolver`] tenta
//! primeiro o resolver padrão (`tokio::net::lookup_host`) e, se falhar, vier
//! vazio ou retornar endereço poisonado, consulta endpoints DoH públicos por
//! bootstrap fixo (Cloudflare `1.1.1.1` e Google `8.8.8.8`), fazendo fallback
//! automático entre provedores. Resoluções DoH ficam em cache em memória com
//! TTL curto para reduzir a latência.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, ClientBuilder};
use serde_json::Value;
use url::Url;

use crate::error::{MythraError, Result};
use crate::BROWSER_USER_AGENT;

/// Provedores DoH na ordem de preferência. O bootstrap de cada host usa IP
/// fixo no [`DohFallbackResolver`] para não depender do DNS do sistema.
const DOH_ENDPOINTS: [&str; 3] = [
    "https://cloudflare-dns.com/dns-query",
    "https://dns.google/resolve",
    "https://1.1.1.1/dns-query",
];

const DOH_CACHE_TTL: Duration = Duration::from_secs(120);
const DOH_CACHE_MAX_ENTRIES: usize = 512;
const SYSTEM_DNS_TIMEOUT: Duration = Duration::from_millis(1_500);

#[derive(Debug, Clone)]
struct CachedDohResolution {
    addrs: Vec<SocketAddr>,
    expires_at: Instant,
}

/// Resolver híbrido: DNS do sistema com fallback DoH (Cloudflare/Google) e
/// descarte de respostas poisonadas para domínios públicos.
pub struct DohFallbackResolver {
    doh_client: Client,
    cache: Arc<Mutex<HashMap<String, CachedDohResolution>>>,
}

impl DohFallbackResolver {
    pub fn new() -> Result<Self> {
        let doh_client = Client::builder()
            .no_proxy()
            .user_agent(BROWSER_USER_AGENT)
            // Bootstrap fixo dos provedores DoH: evita depender do DNS do
            // sistema para resolver o próprio resolvedor. O SNI/certificado
            // continua sendo o do host original (válido no rustls/webpki).
            .resolve(
                "cloudflare-dns.com",
                SocketAddr::from(([104, 16, 248, 249], 443)),
            )
            .resolve("dns.google", SocketAddr::from(([8, 8, 8, 8], 443)))
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(4))
            .build()
            .map_err(|error| {
                MythraError::Config(format!(
                    "não foi possível criar o cliente DNS-over-HTTPS: {error}"
                ))
            })?;
        Ok(Self {
            doh_client,
            cache: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}

impl Resolve for DohFallbackResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let cache_key = host.to_ascii_lowercase();
        let client = self.doh_client.clone();
        let cache = Arc::clone(&self.cache);
        Box::pin(async move {
            if let Ok(ip) = host.parse::<IpAddr>() {
                return Ok(Box::new(std::iter::once(SocketAddr::new(ip, 0))) as Addrs);
            }
            if let Some(addrs) = cache_get(&cache, &cache_key) {
                return Ok(Box::new(addrs.into_iter()) as Addrs);
            }

            let local_host = is_local_host(&host);
            match tokio::time::timeout(
                SYSTEM_DNS_TIMEOUT,
                tokio::net::lookup_host((host.as_str(), 0)),
            )
            .await
            {
                Ok(Ok(addrs)) => {
                    let resolved: Vec<SocketAddr> = addrs.collect();
                    let poisoned =
                        !local_host && resolved.iter().any(|addr| !is_public_ip(addr.ip()));
                    if !poisoned && !resolved.is_empty() {
                        return Ok(Box::new(resolved.into_iter()) as Addrs);
                    }
                    tracing::debug!(
                        host = %host,
                        poisoned,
                        "DNS do sistema retornou vazio/endereço poisonado; tentando DNS-over-HTTPS"
                    );
                }
                Ok(Err(error)) => {
                    tracing::debug!(
                        host = %host,
                        %error,
                        "DNS do sistema falhou; tentando DNS-over-HTTPS"
                    );
                }
                Err(_) => {
                    tracing::debug!(
                        host = %host,
                        "DNS do sistema excedeu o timeout; tentando DNS-over-HTTPS"
                    );
                }
            }

            let addrs = resolve_with_doh(&client, &host, &DOH_ENDPOINTS)
                .await
                .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { error })?;
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::other(format!(
                    "DoH não retornou endereços para '{host}'"
                )))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            cache_insert(&cache, &cache_key, &addrs);
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Aplica o resolver DoH a um `ClientBuilder` do reqwest.
pub fn with_doh_resolver(builder: ClientBuilder) -> Result<ClientBuilder> {
    let resolver = Arc::new(DohFallbackResolver::new()?);
    Ok(builder.dns_resolver(resolver))
}

fn cache_get(
    cache: &Mutex<HashMap<String, CachedDohResolution>>,
    key: &str,
) -> Option<Vec<SocketAddr>> {
    let now = Instant::now();
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(entry) = guard.get(key) {
        if entry.expires_at > now {
            return Some(entry.addrs.clone());
        }
        guard.remove(key);
    }
    None
}

fn cache_insert(
    cache: &Mutex<HashMap<String, CachedDohResolution>>,
    key: &str,
    addrs: &[SocketAddr],
) {
    if addrs.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.len() >= DOH_CACHE_MAX_ENTRIES && !guard.contains_key(key) {
        guard.retain(|_, entry| entry.expires_at > now);
        if guard.len() >= DOH_CACHE_MAX_ENTRIES {
            guard.clear();
        }
    }
    guard.insert(
        key.to_owned(),
        CachedDohResolution {
            addrs: addrs.to_vec(),
            expires_at: now + DOH_CACHE_TTL,
        },
    );
}

async fn resolve_with_doh(
    client: &Client,
    host: &str,
    endpoints: &[&str],
) -> std::result::Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    let mut last_error: Option<Box<dyn std::error::Error + Send + Sync>> = None;
    for endpoint in endpoints {
        match query_doh_endpoint(client, endpoint, host).await {
            Ok(addrs) if !addrs.is_empty() => return Ok(addrs),
            Ok(_) => {
                last_error = Some(Box::new(std::io::Error::other(format!(
                    "DoH '{endpoint}' não retornou endereços para '{host}'"
                ))));
            }
            Err(error) => {
                tracing::debug!(
                    host = %host,
                    endpoint,
                    %error,
                    "consulta DNS-over-HTTPS falhou; tentando próximo resolvedor"
                );
                last_error = Some(error);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| {
        Box::new(std::io::Error::other(format!(
            "nenhum resolvedor DoH retornou endereços para '{host}'"
        )))
    }))
}

async fn query_doh_endpoint(
    client: &Client,
    endpoint: &str,
    host: &str,
) -> std::result::Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    let mut url = Url::parse(endpoint)?;
    url.query_pairs_mut()
        .append_pair("name", host)
        .append_pair("type", "A");
    let response = client
        .get(url)
        .header("accept", "application/dns-json")
        .send()
        .await?;
    if !response.status().is_success() {
        return Err(Box::new(std::io::Error::other(format!(
            "DoH respondeu HTTP {}",
            response.status()
        ))));
    }
    let payload: Value = response.json().await?;
    parse_doh_answers_for_host(&payload, host).map_err(|message| {
        Box::new(std::io::Error::other(message)) as Box<dyn std::error::Error + Send + Sync>
    })
}

/// Extrai endereços das respostas DoH. Qualquer IP poisonado/não público para
/// um domínio público invalida a resposta inteira (erro de DNS), permitindo o
/// fallback automático para o próximo provedor DoH.
fn parse_doh_answers_for_host(
    payload: &Value,
    host: &str,
) -> std::result::Result<Vec<SocketAddr>, String> {
    let Some(answers) = payload.get("Answer").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let allow_private = is_local_host(host);
    let mut addrs = Vec::new();
    let mut poisoned = Vec::new();
    for answer in answers {
        let Some(data) = answer.get("data").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        let Ok(ip) = data.parse::<IpAddr>() else {
            // CNAMEs e outros tipos que não são endereços IP são ignorados.
            continue;
        };
        if allow_private || is_public_ip(ip) {
            addrs.push(SocketAddr::new(ip, 0));
        } else {
            poisoned.push(data.to_owned());
        }
    }
    if !poisoned.is_empty() {
        return Err(format!(
            "resposta DoH poisonada/não pública para '{host}': {}",
            poisoned.join(", ")
        ));
    }
    Ok(addrs)
}

fn is_local_host(host: &str) -> bool {
    let lower = host.trim().trim_end_matches('.').to_ascii_lowercase();
    lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
        || lower.ends_with(".lan")
        || lower.ends_with(".home.arpa")
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ipv4) => is_public_ipv4(ipv4),
        IpAddr::V6(ipv6) => is_public_ipv6(ipv6),
    }
}

fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || octets == [255, 255, 255, 255]
    {
        return false;
    }
    // 0.0.0.0/8 ("this network"), 100.64.0.0/10 (CGNAT), 240.0.0.0/4
    // (reservado/broadcast) e faixas de documentação.
    if octets[0] == 0
        || octets[0] >= 240
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
    {
        return false;
    }
    true
}

fn is_public_ipv6(ip: std::net::Ipv6Addr) -> bool {
    let segments = ip.segments();
    // IPv4-mapped (`::ffff:a.b.c.d`) herda as regras IPv4.
    if segments[0] == 0
        && segments[1] == 0
        && segments[2] == 0
        && segments[3] == 0
        && segments[4] == 0
        && segments[5] == 0xffff
    {
        let mapped = Ipv4Addr::new(
            (segments[6] >> 8) as u8,
            segments[6] as u8,
            (segments[7] >> 8) as u8,
            segments[7] as u8,
        );
        return is_public_ipv4(mapped);
    }
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return false;
    }
    // fc00::/7 (unique local), fe80::/10 (link-local) e 2001:db8::/32 (doc).
    if (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn rejects_poisoned_doh_answers_and_accepts_public_ips() {
        let good = json!({
            "Status": 0,
            "Answer": [
                {"name": "example.com.", "type": 5, "data": "alias.example.com."},
                {"name": "example.com.", "type": 1, "data": "93.184.216.34"},
                {"name": "example.com.", "type": 28, "data": "2606:2800:220:1:248:1893:25c8:1946"}
            ]
        });
        let addrs = parse_doh_answers_for_host(&good, "example.com").unwrap();
        assert_eq!(addrs.len(), 2);
        assert_eq!(addrs[0], "93.184.216.34:0".parse().unwrap());
        assert!(addrs[1].is_ipv6());
        assert!(
            parse_doh_answers_for_host(&json!({"Status": 2}), "example.com")
                .unwrap()
                .is_empty()
        );

        for poisoned in [
            json!({"Answer": [{"type": 1, "data": "0.0.0.0"}]}),
            json!({"Answer": [{"type": 28, "data": "::"}]}),
            json!({"Answer": [{"type": 1, "data": "10.0.0.5"}]}),
            json!({"Answer": [{"type": 1, "data": "127.0.0.1"}]}),
            json!({"Answer": [{"type": 28, "data": "fe80::1"}]}),
            json!({"Answer": [{"type": 28, "data": "::ffff:10.0.0.9"}]}),
            json!({"Answer": [{"type": 1, "data": "93.184.216.34"}, {"type": 1, "data": "192.168.1.20"}]}),
        ] {
            assert!(
                parse_doh_answers_for_host(&poisoned, "example.com").is_err(),
                "resposta poisonada deveria falhar: {poisoned}"
            );
        }

        // Hosts locais podem resolver para loopback/privado legitimamente.
        let local = json!({"Answer": [{"type": 1, "data": "127.0.0.1"}]});
        assert_eq!(
            parse_doh_answers_for_host(&local, "localhost")
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn doh_cache_honors_short_ttl() {
        let cache = Mutex::new(HashMap::new());
        let addrs = vec!["93.184.216.34:0".parse::<SocketAddr>().unwrap()];
        cache_insert(&cache, "example.com", &addrs);
        assert_eq!(cache_get(&cache, "example.com"), Some(addrs));

        {
            let mut guard = cache.lock().unwrap();
            let entry = guard.get_mut("example.com").unwrap();
            entry.expires_at = Instant::now() - Duration::from_secs(1);
        }
        assert!(cache_get(&cache, "example.com").is_none());
    }

    #[tokio::test]
    async fn falls_back_to_next_doh_provider_when_first_is_poisoned() {
        let hits = Arc::new(AtomicUsize::new(0));
        let poison_hits = Arc::clone(&hits);
        let router = Router::new()
            .route(
                "/poison",
                get(move || {
                    let poison_hits = Arc::clone(&poison_hits);
                    async move {
                        poison_hits.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "Status": 0,
                            "Answer": [
                                {"name": "example.com.", "type": 1, "data": "0.0.0.0"},
                                {"name": "example.com.", "type": 1, "data": "10.0.0.7"}
                            ]
                        }))
                    }
                }),
            )
            .route(
                "/good",
                get(|| async {
                    Json(json!({
                        "Status": 0,
                        "Answer": [
                            {"name": "example.com.", "type": 1, "data": "93.184.216.34"}
                        ]
                    }))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        let client = Client::builder().no_proxy().build().unwrap();
        let poison_url = format!("http://{address}/poison");
        let good_url = format!("http://{address}/good");
        let addrs = resolve_with_doh(&client, "example.com", &[&poison_url, &good_url])
            .await
            .expect("deveria cair no provedor DoH saudável");
        assert_eq!(addrs, vec!["93.184.216.34:0".parse().unwrap()]);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }
}
