//! Erros tipados do Mythra e sua conversão para respostas HTTP JSON.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;
use thiserror::Error;

/// Alias de resultado usado em toda a biblioteca.
pub type Result<T, E = MythraError> = std::result::Result<T, E>;

/// Todos os modos de falha conhecidos do núcleo.
#[derive(Debug, Error)]
pub enum MythraError {
    /// O provedor solicitado não está registrado no [`crate::ProviderRegistry`].
    #[error("provedor '{0}' não está registrado ou não é compatível com esta operação")]
    ProviderNotFound(String),

    /// O recurso solicitado não existe no provedor ou no armazenamento local.
    #[error("recurso não encontrado: {0}")]
    NotFound(String),

    /// Entrada inválida enviada pelo cliente ou por um adaptador.
    #[error("entrada inválida: {0}")]
    InvalidInput(String),

    /// O provedor não trabalha com o tipo de mídia solicitado.
    #[error("tipo de mídia não suportado: {0}")]
    UnsupportedMediaType(String),

    /// Falha de transporte ao conversar com um serviço externo.
    #[error("falha na requisição ao serviço externo: {0}")]
    Upstream(String),

    /// O serviço externo respondeu com um status HTTP de erro.
    #[error("serviço externo '{provider}' respondeu HTTP {status}: {message}")]
    UpstreamStatus {
        provider: String,
        status: u16,
        message: String,
    },

    /// O corpo recebido do serviço externo não pôde ser interpretado.
    #[error("resposta inválida do serviço externo: {0}")]
    InvalidResponse(String),

    /// Falha de persistência local (SQLite, serialização ou tarefa em background).
    #[error("erro de armazenamento local: {0}")]
    Storage(String),

    /// Configuração inválida ou falha ao inicializar um componente.
    #[error("erro de configuração: {0}")]
    Config(String),
}

impl MythraError {
    /// Código estável e legível para clientes da API.
    pub fn code(&self) -> &'static str {
        match self {
            Self::ProviderNotFound(_) => "provider_not_found",
            Self::NotFound(_) => "not_found",
            Self::InvalidInput(_) => "invalid_input",
            Self::UnsupportedMediaType(_) => "unsupported_media_type",
            Self::Upstream(_) | Self::UpstreamStatus { .. } => "upstream_error",
            Self::InvalidResponse(_) => "invalid_upstream_response",
            Self::Storage(_) => "storage_error",
            Self::Config(_) => "configuration_error",
        }
    }

    /// Status HTTP mais adequado para o erro.
    pub fn status_code(&self) -> StatusCode {
        match self {
            Self::ProviderNotFound(_) | Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::InvalidInput(_) | Self::UnsupportedMediaType(_) => StatusCode::BAD_REQUEST,
            Self::Upstream(_) | Self::UpstreamStatus { .. } | Self::InvalidResponse(_) => {
                StatusCode::BAD_GATEWAY
            }
            Self::Storage(_) | Self::Config(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl From<rusqlite::Error> for MythraError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Storage(format!("SQLite: {error}"))
    }
}

impl IntoResponse for MythraError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let body = Json(json!({
            "error": {
                "code": self.code(),
                "message": self.to_string(),
            }
        }));

        if status.is_server_error() {
            tracing::error!(error = %self, "erro interno ao processar requisição");
        } else {
            tracing::debug!(error = %self, "requisição rejeitada");
        }

        (status, body).into_response()
    }
}
