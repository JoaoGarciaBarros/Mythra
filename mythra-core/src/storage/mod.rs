//! Camada de persistência local-first.
//!
//! A UI e o motor falam apenas com [`StorageRepository`]. Hoje existe a
//! implementação SQLite; amanhã o mesmo contrato pode ser atendido por
//! IndexedDB (web), um banco no Android ou um cache remoto.
//!
//! ## Gancho de sincronização
//!
//! Toda mutação local (favoritos e progresso) gera um registro em um log
//! monotônico (`changes_since`). Um motor de sync futuro pode:
//!
//! 1. ler os registros com `origin == SyncOrigin::Local` desde o último cursor;
//! 2. enviá-los ao servidor;
//! 3. aplicar mudanças recebidas com [`StorageRepository::apply_remote_change`].
//!
//! O log é local e intencionalmente simples (sem resolução de conflitos): a
//! política de merge (ex.: "last write wins" por `updated_at`) fica para o
//! adaptador de sincronização.

mod sqlite;

pub use sqlite::SqliteStorage;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::downloads::{BookProgress, DownloadRecord};
use crate::error::Result;
use crate::models::{MediaItem, WatchProgress};

/// Operação replicável de estado do usuário.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum SyncChange {
    UpsertFavorite { favorite: MediaItem },
    DeleteFavorite { media_id: String },
    UpsertProgress { progress: WatchProgress },
    DeleteProgress { media_id: String, unit_id: String },
}

impl SyncChange {
    /// Nome da operação, armazenado separadamente no log para inspeção.
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::UpsertFavorite { .. } => "upsert_favorite",
            Self::DeleteFavorite { .. } => "delete_favorite",
            Self::UpsertProgress { .. } => "upsert_progress",
            Self::DeleteProgress { .. } => "delete_progress",
        }
    }
}

/// Origem de um registro no log de sincronização.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOrigin {
    /// Mutação feita neste dispositivo; deve ser enviada ao servidor.
    Local,
    /// Mutação recebida do servidor; já está aplicada localmente.
    Remote,
}

impl SyncOrigin {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Remote => "remote",
        }
    }

    pub(crate) fn from_db(value: &str) -> Option<Self> {
        match value {
            "local" => Some(Self::Local),
            "remote" => Some(Self::Remote),
            _ => None,
        }
    }
}

/// Estado persistido de um espelho/sub-provedor de plugin (SQLite).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredPluginMirror {
    pub plugin_id: String,
    pub mirror_id: String,
    pub name: String,
    pub enabled: bool,
    pub validation_status: String,
    pub last_validated_at: Option<String>,
    pub last_error: Option<String>,
    /// JSON completo do `MirrorConfig` (templates, headers, endpoints).
    pub config_json: String,
    pub updated_at: String,
}

/// Registro imutável do log de mudanças, com cursor monotônico.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncRecord {
    /// Cursor sequencial crescente; use `sequence + 1` como próximo `since`.
    pub sequence: i64,
    pub origin: SyncOrigin,
    pub change: SyncChange,
    /// Instante em que o registro entrou no log (RFC 3339 UTC).
    pub created_at: String,
}

/// Contrato de persistência local-first do Mythra.
///
/// Implementações devem ser `Send + Sync` para serem compartilhadas entre
/// tarefas do Axum/Tauri.
#[async_trait]
pub trait StorageRepository: Send + Sync {
    /// Salva ou atualiza um favorito (upsert por `media.id`).
    async fn save_favorite(&self, item: &MediaItem) -> Result<()>;

    /// Lista favoritos do mais recente para o mais antigo.
    async fn list_favorites(&self) -> Result<Vec<MediaItem>>;

    /// Remove um favorito; retorna `false` se ele não existia.
    async fn delete_favorite(&self, media_id: &str) -> Result<bool>;

    /// Salva ou atualiza o progresso de uma unidade.
    ///
    /// Retorna o progresso normalizado (IDs sem espaços nas pontas e
    /// `updated_at` em UTC), que é o valor efetivamente persistido.
    async fn save_progress(&self, progress: &WatchProgress) -> Result<WatchProgress>;

    /// Lista todo o progresso de uma mídia, do mais recente ao mais antigo.
    async fn get_progress(&self, media_id: &str) -> Result<Vec<WatchProgress>>;

    /// Lista os progressos mais recentes de todas as mídias.
    async fn list_progress(&self, limit: usize) -> Result<Vec<WatchProgress>>;

    /// Lista itens para "continuar assistindo/lendo".
    ///
    /// Exclui unidades concluídas (ver [`crate::models::COMPLETION_THRESHOLD`])
    /// e ordena por `updated_at` decrescente.
    async fn get_continue_consuming(&self, limit: usize) -> Result<Vec<WatchProgress>>;

    /// Remove o progresso de uma unidade; retorna `false` se ele não existia.
    async fn delete_progress(&self, media_id: &str, unit_id: &str) -> Result<bool>;

    /// Lê o log de mudanças com `sequence > since`, em ordem crescente.
    ///
    /// Retorna registros de ambas as origens; o sincronizador deve enviar
    /// apenas `SyncOrigin::Local` e pode usar o maior `sequence` recebido como
    /// novo cursor.
    async fn changes_since(&self, since: i64, limit: usize) -> Result<Vec<SyncRecord>>;

    /// Aplica uma mudança vinda de outro dispositivo e a registra no log com
    /// `SyncOrigin::Remote` (sem gerar um novo upload local).
    async fn apply_remote_change(&self, change: &SyncChange) -> Result<SyncRecord>;

    /// Lê uma configuração persistida (ex.: `tmdb_api_key`).
    async fn get_setting(&self, key: &str) -> Result<Option<String>>;

    /// Salva ou remove (`None`/vazio) uma configuração persistida.
    async fn set_setting(&self, key: &str, value: Option<&str>) -> Result<()>;

    /// Lê uma resposta de busca em cache local (ex.: Google Books).
    async fn get_search_cache(&self, cache_key: &str) -> Result<Option<String>>;

    /// Grava uma resposta de busca no cache local (SQLite).
    async fn set_search_cache(&self, cache_key: &str, payload: &str) -> Result<()>;

    /// Guarda um item de catálogo no cache local com colunas estruturadas para
    /// `tmdb_id`, `imdb_id` e `anilist_id`.
    async fn cache_media_item(&self, item: &MediaItem) -> Result<()>;

    /// Recupera um item de catálogo do cache local, se existir.
    async fn get_cached_media_item(
        &self,
        provider_id: &str,
        media_id: &str,
    ) -> Result<Option<MediaItem>>;

    /// Salva/atualiza o estado completo de um espelho/sub-provedor de plugin.
    async fn upsert_plugin_mirror(&self, mirror: &StoredPluginMirror) -> Result<()>;

    /// Remove o estado persistido de um espelho; retorna `true` se existia.
    async fn delete_plugin_mirror(&self, plugin_id: &str, mirror_id: &str) -> Result<bool>;

    /// Lista os espelhos persistidos de um plugin em ordem determinística.
    async fn list_plugin_mirrors(&self, plugin_id: &str) -> Result<Vec<StoredPluginMirror>>;

    /// Insere um novo download na fila.
    async fn insert_download(&self, download: &DownloadRecord) -> Result<()>;

    /// Atualiza o estado/progresso de um download existente.
    async fn update_download(&self, download: &DownloadRecord) -> Result<()>;

    /// Recupera um download pelo id.
    async fn get_download(&self, id: &str) -> Result<Option<DownloadRecord>>;

    /// Lista downloads do mais recente para o mais antigo.
    async fn list_downloads(&self) -> Result<Vec<DownloadRecord>>;

    /// Remove um download; retorna o registro removido se existia.
    async fn delete_download(&self, id: &str) -> Result<Option<DownloadRecord>>;

    /// Salva/atualiza o progresso de leitura de um livro.
    async fn save_book_progress(&self, progress: &BookProgress) -> Result<BookProgress>;

    /// Lê o progresso de leitura salvo de um livro.
    async fn get_book_progress(&self, item_id: &str) -> Result<Option<BookProgress>>;
}
