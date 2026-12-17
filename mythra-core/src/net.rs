//! Resiliência de rede: resolução DNS com fallback DNS-over-HTTPS (DoH).
//!
//! Em redes móveis/Android alguns domínios falham na resolução DNS do sistema
//! mesmo com internet disponível. O [`DohFallbackResolver`] tenta primeiro o
//! resolver padrão (`tokio::net::lookup_host`) e, se falhar ou retornar vazio,
//! consulta os endpoints DoH públicos por IP fixo (Cloudflare `1.1.1.1` e
//! Google `8.8.8.8`), evitando depender de DNS do sistema para os próprios
//! resolvedores.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use reqwest::{Client, ClientBuilder};
use serde_json::Value;
use url::Url;

use crate::error::{MythraError, Result};
use crate::BROWSER_USER_AGENT;

const DOH_ENDPOINTS: [&str; 3] = [
    "https://cloudflare-dns.com/dns-query",
    "https://1.1.1.1/dns-query",
    "https://dns.google/resolve",
];

/// Resolver híbrido: DNS do sistema com fallback DoH (Cloudflare/Google).
pub struct DohFallbackResolver {
    doh_client: Client,
}

impl DohFallbackResolver {
    pub fn new() -> Result<Self> {
        let doh_client = Client::builder()
            .no_proxy()
            .user_agent(BROWSER_USER_AGENT)
            // Bootstrap fixo do Cloudflare DoH: evita depender do DNS do
            // sistema para o próprio resolvedor. O SNI/certificado continua
            // sendo cloudflare-dns.com (válido no rustls/webpki).
            .resolve(
                "cloudflare-dns.com",
                SocketAddr::from(([104, 16, 248, 249], 443)),
            )
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(4))
            .build()
            .map_err(|error| {
                MythraError::Config(format!(
                    "não foi possível criar o cliente DNS-over-HTTPS: {error}"
                ))
            })?;
        Ok(Self { doh_client })
    }
}

impl Resolve for DohFallbackResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let client = self.doh_client.clone();
        Box::pin(async move {
            match tokio::net::lookup_host((host.as_str(), 0)).await {
                Ok(addrs) => {
                    let resolved: Vec<SocketAddr> =
                        addrs.filter(|addr| !addr.ip().is_unspecified()).collect();
                    if !resolved.is_empty() {
                        return Ok(Box::new(resolved.into_iter()) as Addrs);
                    }
                    tracing::debug!(
                        host = %host,
                        "DNS do sistema retornou vazio/0.0.0.0; tentando DNS-over-HTTPS"
                    );
                }
                Err(error) => {
                    tracing::debug!(
                        host = %host,
                        %error,
                        "DNS do sistema falhou; tentando DNS-over-HTTPS"
                    );
                }
            }

            let addrs = resolve_with_doh(&client, &host)
                .await
                .map_err(|error| -> Box<dyn std::error::Error + Send + Sync> { error })?;
            if addrs.is_empty() {
                return Err(Box::new(std::io::Error::other(format!(
                    "DoH não retornou endereços para '{host}'"
                )))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Aplica o resolver DoH a um `ClientBuilder` do reqwest.
pub fn with_doh_resolver(builder: ClientBuilder) -> Result<ClientBuilder> {
    let resolver = Arc::new(DohFallbackResolver::new()?);
    Ok(builder.dns_resolver(resolver))
}

async fn resolve_with_doh(
    client: &Client,
    host: &str,
) -> std::result::Result<Vec<SocketAddr>, Box<dyn std::error::Error + Send + Sync>> {
    let mut last_error: Option<Box<dyn std::error::Error + Send + Sync>> = None;
    for endpoint in DOH_ENDPOINTS {
        match query_doh_endpoint(client, endpoint, host).await {
            Ok(addrs) if !addrs.is_empty() => return Ok(addrs),
            Ok(_) => {}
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
    Ok(parse_doh_answers(&payload))
}

fn parse_doh_answers(payload: &Value) -> Vec<SocketAddr> {
    payload
        .get("Answer")
        .and_then(Value::as_array)
        .map(|answers| {
            answers
                .iter()
                .filter_map(|answer| answer.get("data").and_then(Value::as_str))
                .filter_map(|data| data.trim().parse::<IpAddr>().ok())
                .filter(|ip| !ip.is_unspecified())
                .map(|ip| SocketAddr::new(ip, 0))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_doh_answers_and_ignores_non_ip_values() {
        let payload = json!({
            "Status": 0,
            "Answer": [
                {"name": "example.com.", "type": 5, "data": "alias.example.com."},
                {"name": "example.com.", "type": 1, "data": "93.184.216.34"},
                {"name": "example.com.", "type": 1, "data": "2606:2800:220:1:248:1893:25c8:1946"}
            ]
        });
        let addrs = parse_doh_answers(&payload);
        assert_eq!(addrs.len(), 2);
        assert_eq!(addrs[0], "93.184.216.34:0".parse().unwrap());
        assert!(addrs[1].is_ipv6());
        assert!(parse_doh_answers(&json!({"Status": 2})).is_empty());
        let sinkholed = json!({
            "Answer": [
                {"name": "blocked.example.", "type": 1, "data": "0.0.0.0"},
                {"name": "blocked.example.", "type": 28, "data": "::"}
            ]
        });
        assert!(parse_doh_answers(&sinkholed).is_empty());
    }
}
