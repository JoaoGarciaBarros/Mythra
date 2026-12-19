//! Circuit breaker em memória por espelho.
//!
//! Falhas consecutivas de rede (timeout, HTTP 403/404/429 ou desafio
//! Cloudflare) colocam o espelho em cooldown temporário para que as próximas
//! consultas priorizem automaticamente os espelhos saudáveis. O estado é
//! global ao processo e indexado por uma chave estável (`plugin|espelho|origem`).

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Quantidade de falhas relevantes consecutivas necessária para abrir o
/// circuito (colocar o espelho em cooldown).
pub const FAILURE_THRESHOLD: u32 = 2;
/// Tempo de cooldown padrão (5 minutos).
pub const COOLDOWN: Duration = Duration::from_secs(5 * 60);

/// Tipos de falha que alimentam o circuit breaker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Timeout,
    Http403,
    Http404,
    Http429,
    Cloudflare,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Http403 => "HTTP 403",
            Self::Http404 => "HTTP 404",
            Self::Http429 => "HTTP 429",
            Self::Cloudflare => "Cloudflare",
        }
    }
}

#[derive(Debug, Clone, Default)]
struct CircuitEntry {
    consecutive_failures: u32,
    cooldown_until: Option<Instant>,
    last_failure: Option<FailureKind>,
    opened_count: u32,
}

static CIRCUITS: OnceLock<Mutex<HashMap<String, CircuitEntry>>> = OnceLock::new();

fn circuits() -> &'static Mutex<HashMap<String, CircuitEntry>> {
    CIRCUITS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Registra sucesso: zera falhas consecutivas e encerra qualquer cooldown.
pub fn record_success(key: &str) {
    if let Some(entry) = circuits()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get_mut(key)
    {
        entry.consecutive_failures = 0;
        entry.cooldown_until = None;
        entry.last_failure = None;
    }
}

/// Registra uma falha relevante no instante atual. Devolve `true` quando o
/// circuito acabou de abrir (atingiu o limite e entrou em cooldown).
pub fn record_failure(key: &str, kind: FailureKind) -> bool {
    record_failure_at(key, kind, Instant::now())
}

fn record_failure_at(key: &str, kind: FailureKind, now: Instant) -> bool {
    let mut guard = circuits()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = guard.entry(key.to_owned()).or_default();
    if entry.cooldown_until.is_some_and(|deadline| deadline <= now) {
        // Cooldown expirou: começa uma nova janela de tentativas.
        entry.cooldown_until = None;
        entry.consecutive_failures = 0;
    }
    entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
    entry.last_failure = Some(kind);
    if entry.consecutive_failures >= FAILURE_THRESHOLD {
        entry.cooldown_until = Some(now + COOLDOWN);
        entry.opened_count = entry.opened_count.saturating_add(1);
        true
    } else {
        false
    }
}

/// Tempo restante de cooldown, quando o espelho está temporariamente pausado.
pub fn cooldown_remaining(key: &str) -> Option<Duration> {
    cooldown_remaining_at(key, Instant::now())
}

fn cooldown_remaining_at(key: &str, now: Instant) -> Option<Duration> {
    let mut guard = circuits()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let entry = guard.get_mut(key)?;
    let deadline = entry.cooldown_until?;
    if deadline <= now {
        entry.cooldown_until = None;
        entry.consecutive_failures = 0;
        return None;
    }
    Some(deadline.saturating_duration_since(now))
}

/// `true` quando o espelho está em cooldown ativo.
pub fn is_in_cooldown(key: &str) -> bool {
    cooldown_remaining(key).is_some()
}

/// Último tipo de falha observado (usado em diagnósticos/testes).
pub fn last_failure(key: &str) -> Option<FailureKind> {
    circuits()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .and_then(|entry| entry.last_failure)
}

/// Total de falhas consecutivas atuais (usado em diagnósticos/testes).
pub fn consecutive_failures(key: &str) -> u32 {
    circuits()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(key)
        .map_or(0, |entry| entry.consecutive_failures)
}

/// Remove o estado de um espelho (ou todos, quando `key` é `None`).
pub fn reset(key: Option<&str>) {
    let mut guard = circuits()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match key {
        Some(key) => {
            guard.remove(key);
        }
        None => guard.clear(),
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_after_consecutive_failures_and_closes_on_success() {
        let key = "test-plugin|mirror|https://example.test";
        reset(Some(key));

        assert!(!record_failure(key, FailureKind::Timeout));
        assert_eq!(consecutive_failures(key), 1);
        assert!(!is_in_cooldown(key));

        assert!(record_failure(key, FailureKind::Http403));
        assert_eq!(consecutive_failures(key), 2);
        assert!(is_in_cooldown(key));
        let remaining = cooldown_remaining(key).expect("cooldown ativo");
        assert!(remaining <= COOLDOWN && remaining > Duration::from_secs(4 * 60));
        assert_eq!(last_failure(key), Some(FailureKind::Http403));

        record_success(key);
        assert!(!is_in_cooldown(key));
        assert_eq!(consecutive_failures(key), 0);
        reset(Some(key));
    }

    #[test]
    fn cooldown_expires_and_resets_failure_window() {
        let key = "expiry-plugin|mirror|https://example.test";
        reset(Some(key));
        let start = Instant::now();

        assert!(!record_failure_at(key, FailureKind::Cloudflare, start));
        assert!(record_failure_at(
            key,
            FailureKind::Cloudflare,
            start + Duration::from_secs(1)
        ));
        let inside = start + Duration::from_secs(30);
        assert!(cooldown_remaining_at(key, inside).is_some());

        let after = start + Duration::from_secs(1) + COOLDOWN + Duration::from_secs(1);
        assert!(cooldown_remaining_at(key, after).is_none());
        assert_eq!(consecutive_failures(key), 0);

        // Após expirar o contador foi zerado, então duas falhas novas abrem
        // novamente o circuito.
        assert!(!record_failure_at(key, FailureKind::Http404, after));
        assert!(record_failure_at(
            key,
            FailureKind::Http404,
            after + Duration::from_secs(1)
        ));
        reset(Some(key));
    }
}
