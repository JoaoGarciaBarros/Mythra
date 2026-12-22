//! Políticas transversais de segurança: token de sessão local e anti-SSRF.
//!
//! O servidor HTTP do Mythra escuta em `127.0.0.1`, mas sem autenticação e com
//! CORS permissivo qualquer página aberta no navegador conseguiria usar a API.
//! Este módulo concentra a geração do token de sessão por execução, a
//! validação de destinos de saída (bloqueando loopback, rede privada,
//! link-local e metadata) e a política de redirects do `reqwest`.

use std::net::IpAddr;

use reqwest::redirect::Policy;
use url::Url;

use crate::error::{MythraError, Result};

/// Cabeçalho que transporta o token de sessão nas chamadas de API.
pub const SESSION_TOKEN_HEADER: &str = "x-mythra-token";

/// Gera um token aleatório de 32 bytes (hex) para a execução atual.
///
/// Usa o CSPRNG do sistema (`getrandom`). Em ambientes onde a fonte de entropy
/// falha (raro), cai para um hash de `RandomState` + relógio + PID, ainda único
/// e imprevisível o suficiente para separar processos locais.
pub fn generate_session_token() -> String {
    let mut bytes = [0u8; 32];
    if getrandom::getrandom(&mut bytes).is_ok() {
        return to_hex(&bytes);
    }
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::time::{SystemTime, UNIX_EPOCH};

    let mut output = String::with_capacity(64);
    let state = RandomState::new();
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    for index in 0..8u64 {
        let mut hasher = state.build_hasher();
        hasher.write_u64(index);
        hasher.write_u64(nanos as u64);
        hasher.write_u64((nanos >> 64) as u64);
        hasher.write_u32(pid);
        output.push_str(&format!("{:016x}", hasher.finish()));
    }
    output
}

fn to_hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        output.push_str(&format!("{byte:02x}"));
    }
    output
}

/// Compara dois segredos sem retornar cedo na primeira diferença.
pub fn constant_time_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// `true` quando o IP é publicamente roteável.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ipv4) => is_public_ipv4(ipv4),
        IpAddr::V6(ipv6) => is_public_ipv6(ipv6),
    }
}

fn is_public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let octets = ip.octets();
    if ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip.is_broadcast()
    {
        return false;
    }
    // 0.0.0.0/8, 100.64.0.0/10 (CGNAT), 192.0.0.0/24, 198.18.0.0/15,
    // 240.0.0.0/4 e documentação (192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24).
    if octets[0] == 0
        || octets[0] >= 240
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] <= 2)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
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
        let mapped = std::net::Ipv4Addr::new(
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
    // fc00::/7 (unique local), fe80::/10 (link-local), 2001:db8::/32 (doc) e
    // 2001:10::/28 (ORCHID).
    if (segments[0] & 0xfe00) == 0xfc00
        || (segments[0] & 0xffc0) == 0xfe80
        || (segments[0] == 0x2001 && segments[1] == 0x0db8)
    {
        return false;
    }
    true
}

/// `true` quando o host é loopback/local ou um IP literal não público.
pub fn is_blocked_host(host: &str) -> bool {
    let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    if let Ok(ip) = normalized
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
    {
        return !is_public_ip(ip);
    }
    normalized == "localhost"
        || normalized.ends_with(".localhost")
        || normalized.ends_with(".local")
        || normalized.ends_with(".internal")
        || normalized.ends_with(".lan")
        || normalized.ends_with(".home.arpa")
}

/// Valida sintaxe e destino de uma URL de saída.
///
/// Quando `allow_private` é `false` (padrão de produção), rejeita hosts locais
/// e IPs literais privados/loopback/link-local/metadata. Nomes DNS públicos
/// continuam protegidos pelo `DohFallbackResolver`, que descarta respostas
/// privadas/poisonadas para domínios públicos.
pub fn validate_outbound_url(raw: &str, allow_private: bool) -> Result<Url> {
    let parsed = Url::parse(raw.trim())
        .map_err(|error| MythraError::InvalidInput(format!("URL inválida: {error}")))?;
    validate_outbound_parsed_url(&parsed, allow_private)?;
    Ok(parsed)
}

/// Mesma validação para uma URL já parseada.
pub fn validate_outbound_parsed_url(url: &Url, allow_private: bool) -> Result<()> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(MythraError::InvalidInput(format!(
            "apenas URLs http/https são permitidas, recebido esquema '{}'",
            url.scheme()
        )));
    }
    let Some(host) = url.host_str().filter(|value| !value.trim().is_empty()) else {
        return Err(MythraError::InvalidInput(
            "a URL de destino precisa ter um host".to_owned(),
        ));
    };
    if !allow_private && is_blocked_host(host) {
        return Err(MythraError::InvalidInput(format!(
            "destino bloqueado por política anti-SSRF (host local/privado): '{host}'"
        )));
    }
    Ok(())
}

/// Política de redirect que revalida cada salto contra hosts locais/privados.
pub fn safe_redirect_policy(limit: usize) -> Policy {
    Policy::custom(move |attempt| {
        if attempt.previous().len() >= limit {
            return attempt.error("limite de redirecionamentos excedido");
        }
        let url = attempt.url();
        if !matches!(url.scheme(), "http" | "https") {
            return attempt.error("redirecionamento para esquema não permitido");
        }
        let Some(host) = url.host_str() else {
            return attempt.error("redirecionamento sem host");
        };
        if is_blocked_host(host) {
            return attempt.error("redirecionamento para host local/privado bloqueado");
        }
        attempt.follow()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_distinct_hex_tokens() {
        let first = generate_session_token();
        let second = generate_session_token();
        assert_eq!(first.len(), 64);
        assert_ne!(first, second);
        assert!(first.chars().all(|character| character.is_ascii_hexdigit()));
    }

    #[test]
    fn blocks_private_and_loopback_targets_unless_allowed() {
        for raw in [
            "http://127.0.0.1:8787/api/health",
            "http://10.0.0.5/x",
            "http://172.16.0.1/x",
            "http://192.168.1.10/x",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::1]/x",
            "http://[fc00::1]/x",
            "http://[fe80::1]/x",
            "http://localhost/x",
            "http://printer.local/x",
        ] {
            assert!(
                validate_outbound_url(raw, false).is_err(),
                "deveria bloquear {raw}"
            );
            assert!(validate_outbound_url(raw, true).is_ok());
        }
        assert!(validate_outbound_url("https://example.com/x", false).is_ok());
        assert!(validate_outbound_url("file:///etc/passwd", true).is_err());
    }
}
