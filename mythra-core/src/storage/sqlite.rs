//! Implementação assíncrona de [`StorageRepository`] sobre SQLite embutido.
//!
//! O `rusqlite` é síncrono; para não bloquear o runtime Tokio, cada operação
//! roda em `tokio::task::spawn_blocking` e acessa uma única `Connection`
//! protegida por `Mutex`. O volume esperado (favoritos e progresso) é pequeno
//! e o custo de serializar as operações é irrelevante perto do benefício de
//! manter o núcleo 100% sem bloqueio no executor assíncrono.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use rusqlite::{params, Connection, Row, Transaction};

use super::{StorageRepository, StoredPluginMirror, SyncChange, SyncOrigin, SyncRecord};
use crate::downloads::{
    BookProgress, DownloadEngine, DownloadMetadata, DownloadRecord, DownloadStatus,
};
use crate::error::{MythraError, Result};
use crate::models::{now_rfc3339, MediaItem, WatchProgress, COMPLETION_THRESHOLD};

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS favorites (
    media_id    TEXT PRIMARY KEY NOT NULL,
    provider_id TEXT NOT NULL,
    media_type  TEXT NOT NULL,
    title       TEXT NOT NULL,
    tmdb_id     TEXT,
    imdb_id     TEXT,
    anilist_id  TEXT,
    payload     TEXT NOT NULL,
    updated_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS progress (
    media_id                  TEXT NOT NULL,
    unit_id                   TEXT NOT NULL,
    progress_seconds_or_page  REAL NOT NULL,
    total                     REAL NOT NULL,
    updated_at                TEXT NOT NULL,
    PRIMARY KEY (media_id, unit_id)
);

CREATE INDEX IF NOT EXISTS idx_progress_updated_at
    ON progress (updated_at DESC);

CREATE TABLE IF NOT EXISTS sync_log (
    sequence    INTEGER PRIMARY KEY AUTOINCREMENT,
    change_kind TEXT NOT NULL,
    payload     TEXT NOT NULL,
    origin      TEXT NOT NULL CHECK (origin IN ('local', 'remote')),
    created_at  TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    key        TEXT PRIMARY KEY NOT NULL,
    value      TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS search_cache (
    cache_key  TEXT PRIMARY KEY NOT NULL,
    payload    TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS media_cache (
    provider_id TEXT NOT NULL,
    media_id    TEXT NOT NULL,
    media_type  TEXT NOT NULL,
    title       TEXT NOT NULL,
    tmdb_id     TEXT,
    imdb_id     TEXT,
    anilist_id  TEXT,
    payload     TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    PRIMARY KEY (provider_id, media_id)
);

CREATE TABLE IF NOT EXISTS plugin_mirrors (
    plugin_id         TEXT NOT NULL,
    mirror_id         TEXT NOT NULL,
    name              TEXT NOT NULL,
    enabled           INTEGER NOT NULL,
    validation_status TEXT NOT NULL,
    last_validated_at TEXT,
    last_error        TEXT,
    config_json       TEXT NOT NULL,
    updated_at        TEXT NOT NULL,
    PRIMARY KEY (plugin_id, mirror_id)
);

CREATE TABLE IF NOT EXISTS downloads (
    id               TEXT PRIMARY KEY NOT NULL,
    title            TEXT NOT NULL,
    media_type       TEXT NOT NULL,
    source_url       TEXT NOT NULL,
    file_path        TEXT,
    total_bytes      INTEGER NOT NULL DEFAULT 0,
    downloaded_bytes INTEGER NOT NULL DEFAULT 0,
    status           TEXT NOT NULL CHECK (status IN ('queued', 'downloading', 'paused', 'completed', 'failed')),
    error            TEXT,
    created_at       TEXT NOT NULL,
    engine           TEXT NOT NULL DEFAULT 'http' CHECK (engine IN ('http', 'hls', 'manga', 'torrent')),
    metadata_json    TEXT NOT NULL DEFAULT '{}'
);

CREATE INDEX IF NOT EXISTS idx_downloads_created_at
    ON downloads (created_at DESC);

CREATE TABLE IF NOT EXISTS book_progress (
    item_id    TEXT PRIMARY KEY NOT NULL,
    file_path  TEXT NOT NULL,
    format     TEXT NOT NULL,
    location   TEXT NOT NULL,
    percent    REAL NOT NULL,
    updated_at TEXT NOT NULL
);
"#;

const PROGRESS_COLUMNS: &str = "media_id, unit_id, progress_seconds_or_page, total, updated_at";

/// Repositório local-first persistido em um arquivo SQLite (por padrão
/// `mythra.db`).
///
/// `SqliteStorage` é clonável de forma barata: todas as cópias compartilham a
/// mesma conexão.
#[derive(Clone)]
pub struct SqliteStorage {
    connection: Arc<Mutex<Connection>>,
}

impl SqliteStorage {
    /// Abre (ou cria) o banco no caminho informado, cria diretórios-pai e
    /// aplica o schema com `CREATE TABLE IF NOT EXISTS`.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();

        let connection = tokio::task::spawn_blocking(move || -> Result<Connection> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent).map_err(|error| {
                        MythraError::Storage(format!(
                            "não foi possível criar o diretório '{}': {error}",
                            parent.display()
                        ))
                    })?;
                }
            }

            let connection = Connection::open(&path).map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível abrir o banco '{}': {error}",
                    path.display()
                ))
            })?;
            configure(&connection)?;
            Ok(connection)
        })
        .await
        .map_err(join_error)??;

        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    /// Cria um banco temporário em memória (útil em testes).
    pub async fn open_in_memory() -> Result<Self> {
        let connection = tokio::task::spawn_blocking(move || -> Result<Connection> {
            let connection = Connection::open_in_memory()?;
            configure(&connection)?;
            Ok(connection)
        })
        .await
        .map_err(join_error)??;

        Ok(Self {
            connection: Arc::new(Mutex::new(connection)),
        })
    }

    /// Executa uma operação síncrona em uma thread de bloqueio do Tokio.
    async fn run<T, F>(&self, operation: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let connection = Arc::clone(&self.connection);

        tokio::task::spawn_blocking(move || {
            let mut guard = connection.lock().map_err(|_| {
                MythraError::Storage(
                    "a conexão SQLite foi envenenada por um panic anterior".to_owned(),
                )
            })?;
            operation(&mut guard)
        })
        .await
        .map_err(join_error)?
    }
}

#[async_trait]
impl StorageRepository for SqliteStorage {
    async fn save_favorite(&self, item: &MediaItem) -> Result<()> {
        let change = normalize_change(&SyncChange::UpsertFavorite {
            favorite: item.clone(),
        })?;

        self.run(move |connection| {
            apply_change(connection, &change, SyncOrigin::Local)?;
            Ok(())
        })
        .await
    }

    async fn list_favorites(&self) -> Result<Vec<MediaItem>> {
        let payloads = self
            .run(|connection| {
                let mut statement = connection.prepare(
                    "SELECT payload FROM favorites ORDER BY updated_at DESC, media_id ASC",
                )?;
                let rows = statement.query_map([], |row| row.get::<_, String>(0))?;

                let mut payloads = Vec::new();
                for row in rows {
                    payloads.push(row?);
                }
                Ok(payloads)
            })
            .await?;

        payloads
            .into_iter()
            .map(|payload| {
                let mut item = serde_json::from_str::<MediaItem>(&payload).map_err(|error| {
                    MythraError::Storage(format!(
                        "favorito inválido armazenado no banco local: {error}"
                    ))
                })?;
                item.normalize_canonical_ids();
                Ok(item)
            })
            .collect()
    }

    async fn delete_favorite(&self, media_id: &str) -> Result<bool> {
        let media_id = media_id.trim();
        ensure_non_empty("media_id", media_id)?;

        let change = SyncChange::DeleteFavorite {
            media_id: media_id.to_owned(),
        };
        let (_, changed) = self
            .run(move |connection| apply_change(connection, &change, SyncOrigin::Local))
            .await?;
        Ok(changed)
    }

    async fn save_progress(&self, progress: &WatchProgress) -> Result<WatchProgress> {
        let normalized = progress.normalized()?;
        let change = SyncChange::UpsertProgress {
            progress: normalized.clone(),
        };

        self.run(move |connection| {
            apply_change(connection, &change, SyncOrigin::Local)?;
            Ok(())
        })
        .await?;

        Ok(normalized)
    }

    async fn get_progress(&self, media_id: &str) -> Result<Vec<WatchProgress>> {
        let media_id = media_id.trim().to_owned();
        ensure_non_empty("media_id", &media_id)?;

        self.run(move |connection| {
            let sql = format!(
                "SELECT {PROGRESS_COLUMNS} FROM progress \
                 WHERE media_id = ?1 ORDER BY updated_at DESC, rowid DESC"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(params![media_id], row_to_progress)?;

            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            Ok(items)
        })
        .await
    }

    async fn list_progress(&self, limit: usize) -> Result<Vec<WatchProgress>> {
        let limit = sql_limit(limit);

        self.run(move |connection| {
            let sql = format!(
                "SELECT {PROGRESS_COLUMNS} FROM progress \
                 ORDER BY updated_at DESC, rowid DESC LIMIT ?1"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows = statement.query_map(params![limit], row_to_progress)?;

            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            Ok(items)
        })
        .await
    }

    async fn get_continue_consuming(&self, limit: usize) -> Result<Vec<WatchProgress>> {
        let limit = sql_limit(limit);

        self.run(move |connection| {
            let sql = format!(
                "SELECT {PROGRESS_COLUMNS} FROM progress \
                 WHERE total > 0 AND (progress_seconds_or_page / total) < ?1 \
                 ORDER BY updated_at DESC, rowid DESC LIMIT ?2"
            );
            let mut statement = connection.prepare(&sql)?;
            let rows =
                statement.query_map(params![COMPLETION_THRESHOLD, limit], row_to_progress)?;

            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            Ok(items)
        })
        .await
    }

    async fn delete_progress(&self, media_id: &str, unit_id: &str) -> Result<bool> {
        let media_id = media_id.trim();
        let unit_id = unit_id.trim();
        ensure_non_empty("media_id", media_id)?;
        ensure_non_empty("unit_id", unit_id)?;

        let change = SyncChange::DeleteProgress {
            media_id: media_id.to_owned(),
            unit_id: unit_id.to_owned(),
        };
        let (_, changed) = self
            .run(move |connection| apply_change(connection, &change, SyncOrigin::Local))
            .await?;
        Ok(changed)
    }

    async fn changes_since(&self, since: i64, limit: usize) -> Result<Vec<SyncRecord>> {
        if since < 0 {
            return Err(MythraError::InvalidInput(
                "since deve ser maior ou igual a zero".to_owned(),
            ));
        }
        let limit = sql_limit(limit);

        let raw_rows = self
            .run(move |connection| {
                let mut statement = connection.prepare(
                    "SELECT sequence, origin, payload, created_at FROM sync_log \
                     WHERE sequence > ?1 ORDER BY sequence ASC LIMIT ?2",
                )?;
                let rows = statement.query_map(params![since, limit], |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                    ))
                })?;

                let mut raw_rows = Vec::new();
                for row in rows {
                    raw_rows.push(row?);
                }
                Ok(raw_rows)
            })
            .await?;

        raw_rows
            .into_iter()
            .map(|(sequence, origin, payload, created_at)| {
                let origin = SyncOrigin::from_db(&origin).ok_or_else(|| {
                    MythraError::Storage(format!(
                        "origem de sincronização inválida no log local: '{origin}'"
                    ))
                })?;
                let change = serde_json::from_str::<SyncChange>(&payload).map_err(|error| {
                    MythraError::Storage(format!(
                        "registro de sincronização inválido no banco local: {error}"
                    ))
                })?;
                Ok(SyncRecord {
                    sequence,
                    origin,
                    change,
                    created_at,
                })
            })
            .collect()
    }

    async fn apply_remote_change(&self, change: &SyncChange) -> Result<SyncRecord> {
        let normalized = normalize_change(change)?;
        let (record, _) = self
            .run(move |connection| apply_change(connection, &normalized, SyncOrigin::Remote))
            .await?;
        Ok(record)
    }

    async fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let key = key.trim().to_owned();
        ensure_non_empty("settings.key", &key)?;
        self.run(move |connection| {
            let mut statement = connection.prepare("SELECT value FROM settings WHERE key = ?1")?;
            let mut rows = statement.query_map(params![key], |row| row.get::<_, String>(0))?;
            match rows.next() {
                Some(row) => Ok(Some(row?)),
                None => Ok(None),
            }
        })
        .await
    }

    async fn set_setting(&self, key: &str, value: Option<&str>) -> Result<()> {
        let key = key.trim().to_owned();
        ensure_non_empty("settings.key", &key)?;
        let value = value
            .map(|raw| raw.trim().to_owned())
            .filter(|raw| !raw.is_empty());
        self.run(move |connection| {
            match value {
                Some(value) => {
                    connection.execute(
                        "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                        params![key, value, now_rfc3339()],
                    )?;
                }
                None => {
                    connection.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
                }
            }
            Ok(())
        })
        .await
    }

    async fn get_search_cache(&self, cache_key: &str) -> Result<Option<String>> {
        let cache_key = cache_key.trim().to_owned();
        ensure_non_empty("search_cache.key", &cache_key)?;
        self.run(move |connection| {
            let mut statement =
                connection.prepare("SELECT payload FROM search_cache WHERE cache_key = ?1")?;
            let mut rows =
                statement.query_map(params![cache_key], |row| row.get::<_, String>(0))?;
            match rows.next() {
                Some(row) => Ok(Some(row?)),
                None => Ok(None),
            }
        })
        .await
    }

    async fn set_search_cache(&self, cache_key: &str, payload: &str) -> Result<()> {
        let cache_key = cache_key.trim().to_owned();
        ensure_non_empty("search_cache.key", &cache_key)?;
        let payload = payload.to_owned();
        self.run(move |connection| {
            connection.execute(
                "INSERT INTO search_cache (cache_key, payload, updated_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT(cache_key) DO UPDATE SET payload = excluded.payload, updated_at = excluded.updated_at",
                params![cache_key, payload, now_rfc3339()],
            )?;
            Ok(())
        })
        .await
    }

    async fn cache_media_item(&self, item: &MediaItem) -> Result<()> {
        let mut normalized = item.clone();
        normalized.id = normalized.id.trim().to_owned();
        normalized.provider_id = normalized.provider_id.trim().to_owned();
        normalized.normalize_canonical_ids();
        normalized.validate()?;
        let payload = serde_json::to_string(&normalized).map_err(|error| {
            MythraError::Storage(format!(
                "não foi possível serializar o item de cache: {error}"
            ))
        })?;
        self.run(move |connection| {
            connection.execute(
                "INSERT INTO media_cache \
                    (provider_id, media_id, media_type, title, tmdb_id, imdb_id, anilist_id, payload, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                 ON CONFLICT(provider_id, media_id) DO UPDATE SET \
                    media_type = excluded.media_type, \
                    title = excluded.title, \
                    tmdb_id = excluded.tmdb_id, \
                    imdb_id = excluded.imdb_id, \
                    anilist_id = excluded.anilist_id, \
                    payload = excluded.payload, \
                    updated_at = excluded.updated_at",
                params![
                    normalized.provider_id,
                    normalized.id,
                    normalized.media_type.as_str(),
                    normalized.title,
                    normalized.tmdb_id,
                    normalized.imdb_id,
                    normalized.anilist_id,
                    payload,
                    now_rfc3339(),
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn get_cached_media_item(
        &self,
        provider_id: &str,
        media_id: &str,
    ) -> Result<Option<MediaItem>> {
        let provider_id = provider_id.trim().to_owned();
        let media_id = media_id.trim().to_owned();
        ensure_non_empty("provider_id", &provider_id)?;
        ensure_non_empty("media_id", &media_id)?;
        let payload = self
            .run(move |connection| {
                let mut statement = connection.prepare(
                    "SELECT payload FROM media_cache WHERE provider_id = ?1 AND media_id = ?2",
                )?;
                let mut rows = statement.query_map(params![provider_id, media_id], |row| {
                    row.get::<_, String>(0)
                })?;
                match rows.next() {
                    Some(row) => Ok(Some(row?)),
                    None => Ok(None),
                }
            })
            .await?;
        match payload {
            Some(payload) => {
                let mut item = serde_json::from_str::<MediaItem>(&payload).map_err(|error| {
                    MythraError::Storage(format!(
                        "item de cache inválido armazenado no banco local: {error}"
                    ))
                })?;
                item.normalize_canonical_ids();
                Ok(Some(item))
            }
            None => Ok(None),
        }
    }

    async fn upsert_plugin_mirror(&self, mirror: &StoredPluginMirror) -> Result<()> {
        let mirror = mirror.clone();
        let plugin_id = mirror.plugin_id.trim().to_owned();
        let mirror_id = mirror.mirror_id.trim().to_owned();
        ensure_non_empty("plugin_id", &plugin_id)?;
        ensure_non_empty("mirror_id", &mirror_id)?;
        self.run(move |connection| {
            connection.execute(
                "INSERT INTO plugin_mirrors \
                    (plugin_id, mirror_id, name, enabled, validation_status, last_validated_at, last_error, config_json, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                 ON CONFLICT(plugin_id, mirror_id) DO UPDATE SET \
                    name = excluded.name, \
                    enabled = excluded.enabled, \
                    validation_status = excluded.validation_status, \
                    last_validated_at = excluded.last_validated_at, \
                    last_error = excluded.last_error, \
                    config_json = excluded.config_json, \
                    updated_at = excluded.updated_at",
                params![
                    plugin_id,
                    mirror_id,
                    mirror.name,
                    if mirror.enabled { 1_i64 } else { 0_i64 },
                    mirror.validation_status,
                    mirror.last_validated_at,
                    mirror.last_error,
                    mirror.config_json,
                    mirror.updated_at,
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn delete_plugin_mirror(&self, plugin_id: &str, mirror_id: &str) -> Result<bool> {
        let plugin_id = plugin_id.trim().to_owned();
        let mirror_id = mirror_id.trim().to_owned();
        ensure_non_empty("plugin_id", &plugin_id)?;
        ensure_non_empty("mirror_id", &mirror_id)?;
        self.run(move |connection| {
            let affected = connection.execute(
                "DELETE FROM plugin_mirrors WHERE plugin_id = ?1 AND mirror_id = ?2",
                params![plugin_id, mirror_id],
            )?;
            Ok(affected > 0)
        })
        .await
    }

    async fn list_plugin_mirrors(&self, plugin_id: &str) -> Result<Vec<StoredPluginMirror>> {
        let plugin_id = plugin_id.trim().to_owned();
        ensure_non_empty("plugin_id", &plugin_id)?;
        self.run(move |connection| {
            let mut statement = connection.prepare(
                "SELECT plugin_id, mirror_id, name, enabled, validation_status, \
                        last_validated_at, last_error, config_json, updated_at \
                 FROM plugin_mirrors WHERE plugin_id = ?1 ORDER BY mirror_id ASC",
            )?;
            let rows = statement.query_map(params![plugin_id], |row| {
                Ok(StoredPluginMirror {
                    plugin_id: row.get(0)?,
                    mirror_id: row.get(1)?,
                    name: row.get(2)?,
                    enabled: row.get::<_, i64>(3)? != 0,
                    validation_status: row.get(4)?,
                    last_validated_at: row.get(5)?,
                    last_error: row.get(6)?,
                    config_json: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            Ok(items)
        })
        .await
    }

    async fn insert_download(&self, download: &DownloadRecord) -> Result<()> {
        let record = normalize_download(download)?;
        self.run(move |connection| {
            connection.execute(
                "INSERT INTO downloads \
                    (id, title, media_type, source_url, file_path, total_bytes, downloaded_bytes, status, error, created_at, engine, metadata_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    record.id,
                    record.title,
                    record.media_type,
                    record.source_url,
                    record.file_path,
                    record.total_bytes,
                    record.downloaded_bytes,
                    record.status.as_str(),
                    record.error,
                    record.created_at,
                    record.engine.as_str(),
                    serde_json::to_string(&record.metadata).unwrap_or_else(|_| "{}".to_owned()),
                ],
            )?;
            Ok(())
        })
        .await
    }

    async fn update_download(&self, download: &DownloadRecord) -> Result<()> {
        let record = normalize_download(download)?;
        self.run(move |connection| {
            let affected = connection.execute(
                "UPDATE downloads SET \
                    title = ?2, media_type = ?3, source_url = ?4, file_path = ?5, \
                    total_bytes = ?6, downloaded_bytes = ?7, status = ?8, error = ?9, \
                    engine = ?10, metadata_json = ?11 \
                 WHERE id = ?1",
                params![
                    record.id,
                    record.title,
                    record.media_type,
                    record.source_url,
                    record.file_path,
                    record.total_bytes,
                    record.downloaded_bytes,
                    record.status.as_str(),
                    record.error,
                    record.engine.as_str(),
                    serde_json::to_string(&record.metadata).unwrap_or_else(|_| "{}".to_owned()),
                ],
            )?;
            if affected == 0 {
                return Err(MythraError::NotFound(format!(
                    "download '{}' não existe",
                    record.id
                )));
            }
            Ok(())
        })
        .await
    }

    async fn get_download(&self, id: &str) -> Result<Option<DownloadRecord>> {
        let id = id.trim().to_owned();
        ensure_non_empty("download.id", &id)?;
        self.run(move |connection| {
            let mut statement = connection.prepare(
                "SELECT id, title, media_type, source_url, file_path, total_bytes, \
                        downloaded_bytes, status, error, created_at, engine, metadata_json \
                 FROM downloads WHERE id = ?1",
            )?;
            let mut rows = statement.query_map(params![id], row_to_download)?;
            match rows.next() {
                Some(row) => Ok(Some(row?)),
                None => Ok(None),
            }
        })
        .await
    }

    async fn list_downloads(&self) -> Result<Vec<DownloadRecord>> {
        self.run(|connection| {
            let mut statement = connection.prepare(
                "SELECT id, title, media_type, source_url, file_path, total_bytes, \
                        downloaded_bytes, status, error, created_at, engine, metadata_json \
                 FROM downloads ORDER BY created_at DESC, rowid DESC",
            )?;
            let rows = statement.query_map([], row_to_download)?;
            let mut items = Vec::new();
            for row in rows {
                items.push(row?);
            }
            Ok(items)
        })
        .await
    }

    async fn delete_download(&self, id: &str) -> Result<Option<DownloadRecord>> {
        let id = id.trim().to_owned();
        ensure_non_empty("download.id", &id)?;
        self.run(move |connection| {
            let existing = {
                let mut statement = connection.prepare(
                    "SELECT id, title, media_type, source_url, file_path, total_bytes, \
                            downloaded_bytes, status, error, created_at, engine, metadata_json \
                     FROM downloads WHERE id = ?1",
                )?;
                let mut rows = statement.query_map(params![id], row_to_download)?;
                match rows.next() {
                    Some(row) => Some(row?),
                    None => None,
                }
            };
            if existing.is_some() {
                connection.execute("DELETE FROM downloads WHERE id = ?1", params![id])?;
            }
            Ok(existing)
        })
        .await
    }

    async fn save_book_progress(&self, progress: &BookProgress) -> Result<BookProgress> {
        let normalized = progress.clone().normalized()?;
        let saved = normalized.clone();
        self.run(move |connection| {
            connection.execute(
                "INSERT INTO book_progress (item_id, file_path, format, location, percent, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(item_id) DO UPDATE SET \
                    file_path = excluded.file_path, \
                    format = excluded.format, \
                    location = excluded.location, \
                    percent = excluded.percent, \
                    updated_at = excluded.updated_at",
                params![
                    normalized.item_id,
                    normalized.file_path,
                    normalized.format,
                    normalized.location,
                    normalized.percent,
                    normalized.updated_at,
                ],
            )?;
            Ok(())
        })
        .await?;
        Ok(saved)
    }

    async fn get_book_progress(&self, item_id: &str) -> Result<Option<BookProgress>> {
        let item_id = item_id.trim().to_owned();
        ensure_non_empty("book_progress.item_id", &item_id)?;
        self.run(move |connection| {
            let mut statement = connection.prepare(
                "SELECT item_id, file_path, format, location, percent, updated_at \
                 FROM book_progress WHERE item_id = ?1",
            )?;
            let mut rows = statement.query_map(params![item_id], |row| {
                Ok(BookProgress {
                    item_id: row.get(0)?,
                    file_path: row.get(1)?,
                    format: row.get(2)?,
                    location: row.get(3)?,
                    percent: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            })?;
            match rows.next() {
                Some(row) => Ok(Some(row?)),
                None => Ok(None),
            }
        })
        .await
    }
}

fn configure(connection: &Connection) -> Result<()> {
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.execute_batch(
        "PRAGMA foreign_keys = ON;\
         PRAGMA journal_mode = WAL;\
         PRAGMA synchronous = NORMAL;",
    )?;
    connection.execute_batch(SCHEMA)?;
    // Migração retrocompatível para bancos criados antes das colunas canônicas.
    ensure_column(connection, "favorites", "tmdb_id", "TEXT")?;
    ensure_column(connection, "favorites", "imdb_id", "TEXT")?;
    ensure_column(connection, "favorites", "anilist_id", "TEXT")?;
    ensure_column(
        connection,
        "downloads",
        "engine",
        "TEXT NOT NULL DEFAULT 'http'",
    )?;
    Ok(())
}

fn ensure_column(
    connection: &Connection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<()> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let existing: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if !existing.iter().any(|name| name == column) {
        connection.execute_batch(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {definition}"
        ))?;
    }
    Ok(())
}

fn join_error(error: tokio::task::JoinError) -> MythraError {
    MythraError::Storage(format!("tarefa de banco de dados falhou: {error}"))
}

fn ensure_non_empty(field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(MythraError::InvalidInput(format!(
            "{field} não pode ser vazio"
        )));
    }
    Ok(())
}

fn sql_limit(limit: usize) -> i64 {
    i64::try_from(limit).unwrap_or(i64::MAX)
}

fn row_to_progress(row: &Row<'_>) -> rusqlite::Result<WatchProgress> {
    Ok(WatchProgress {
        media_id: row.get(0)?,
        unit_id: row.get(1)?,
        progress_seconds_or_page: row.get(2)?,
        total: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn normalize_download(download: &DownloadRecord) -> Result<DownloadRecord> {
    let mut record = download.clone();
    record.id = record.id.trim().to_owned();
    record.title = record.title.trim().to_owned();
    record.media_type = record.media_type.trim().to_ascii_lowercase();
    record.source_url = record.source_url.trim().to_owned();
    ensure_non_empty("download.id", &record.id)?;
    ensure_non_empty("download.title", &record.title)?;
    ensure_non_empty("download.media_type", &record.media_type)?;
    record.total_bytes = record.total_bytes.max(0);
    record.downloaded_bytes = record.downloaded_bytes.max(0);
    Ok(record)
}

fn row_to_download(row: &Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let status_raw: String = row.get(7)?;
    let engine_raw: String = row.get(10)?;
    let metadata_raw: String = row.get(11)?;
    let metadata = serde_json::from_str::<DownloadMetadata>(&metadata_raw).unwrap_or_default();
    Ok(DownloadRecord {
        id: row.get(0)?,
        title: row.get(1)?,
        media_type: row.get(2)?,
        source_url: row.get(3)?,
        file_path: row.get(4)?,
        total_bytes: row.get(5)?,
        downloaded_bytes: row.get(6)?,
        status: DownloadStatus::parse(&status_raw).unwrap_or(DownloadStatus::Failed),
        error: row.get(8)?,
        created_at: row.get(9)?,
        engine: DownloadEngine::parse(&engine_raw).unwrap_or_default(),
        metadata,
    })
}

/// Valida e normaliza uma mudança antes de aplicá-la ao banco.
fn normalize_change(change: &SyncChange) -> Result<SyncChange> {
    match change {
        SyncChange::UpsertFavorite { favorite } => {
            let mut normalized = favorite.clone();
            normalized.id = normalized.id.trim().to_owned();
            normalized.provider_id = normalized.provider_id.trim().to_owned();
            normalized.normalize_canonical_ids();
            normalized.validate()?;
            Ok(SyncChange::UpsertFavorite {
                favorite: normalized,
            })
        }
        SyncChange::DeleteFavorite { media_id } => {
            let media_id = media_id.trim();
            ensure_non_empty("media_id", media_id)?;
            Ok(SyncChange::DeleteFavorite {
                media_id: media_id.to_owned(),
            })
        }
        SyncChange::UpsertProgress { progress } => Ok(SyncChange::UpsertProgress {
            progress: progress.normalized()?,
        }),
        SyncChange::DeleteProgress { media_id, unit_id } => {
            let media_id = media_id.trim();
            let unit_id = unit_id.trim();
            ensure_non_empty("media_id", media_id)?;
            ensure_non_empty("unit_id", unit_id)?;
            Ok(SyncChange::DeleteProgress {
                media_id: media_id.to_owned(),
                unit_id: unit_id.to_owned(),
            })
        }
    }
}

/// Aplica a mudança de estado e registra no log, de forma atômica.
///
/// Retorna o registro criado e `true` quando a operação alterou efetivamente
/// o estado (útil para diferenciar `DELETE` existente de inexistente).
fn apply_change(
    connection: &mut Connection,
    change: &SyncChange,
    origin: SyncOrigin,
) -> Result<(SyncRecord, bool)> {
    let log_created_at = now_rfc3339();
    let transaction = connection.transaction()?;
    let state_changed = apply_state(&transaction, change, &log_created_at)?;

    let payload = serde_json::to_string(change).map_err(|error| {
        MythraError::Storage(format!(
            "não foi possível serializar a mudança de sincronização: {error}"
        ))
    })?;
    transaction.execute(
        "INSERT INTO sync_log (change_kind, payload, origin, created_at) \
         VALUES (?1, ?2, ?3, ?4)",
        params![change.kind(), payload, origin.as_str(), log_created_at],
    )?;
    let sequence = transaction.last_insert_rowid();
    transaction.commit()?;

    Ok((
        SyncRecord {
            sequence,
            origin,
            change: change.clone(),
            created_at: log_created_at,
        },
        state_changed,
    ))
}

fn apply_state(
    transaction: &Transaction<'_>,
    change: &SyncChange,
    timestamp: &str,
) -> Result<bool> {
    match change {
        SyncChange::UpsertFavorite { favorite } => {
            let payload = serde_json::to_string(favorite).map_err(|error| {
                MythraError::Storage(format!("não foi possível serializar o favorito: {error}"))
            })?;
            transaction.execute(
                "INSERT INTO favorites (media_id, provider_id, media_type, title, tmdb_id, imdb_id, anilist_id, payload, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9) \
                 ON CONFLICT(media_id) DO UPDATE SET \
                    provider_id = excluded.provider_id, \
                    media_type  = excluded.media_type, \
                    title       = excluded.title, \
                    tmdb_id     = excluded.tmdb_id, \
                    imdb_id     = excluded.imdb_id, \
                    anilist_id  = excluded.anilist_id, \
                    payload     = excluded.payload, \
                    updated_at  = excluded.updated_at",
                params![
                    favorite.id,
                    favorite.provider_id,
                    favorite.media_type.as_str(),
                    favorite.title,
                    favorite.tmdb_id,
                    favorite.imdb_id,
                    favorite.anilist_id,
                    payload,
                    timestamp,
                ],
            )?;
            Ok(true)
        }
        SyncChange::DeleteFavorite { media_id } => {
            let affected = transaction.execute(
                "DELETE FROM favorites WHERE media_id = ?1",
                params![media_id],
            )?;
            Ok(affected > 0)
        }
        SyncChange::UpsertProgress { progress } => {
            transaction.execute(
                "INSERT INTO progress \
                    (media_id, unit_id, progress_seconds_or_page, total, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(media_id, unit_id) DO UPDATE SET \
                    progress_seconds_or_page = excluded.progress_seconds_or_page, \
                    total                    = excluded.total, \
                    updated_at               = excluded.updated_at",
                params![
                    progress.media_id,
                    progress.unit_id,
                    progress.progress_seconds_or_page,
                    progress.total,
                    progress.updated_at,
                ],
            )?;
            Ok(true)
        }
        SyncChange::DeleteProgress { media_id, unit_id } => {
            let affected = transaction.execute(
                "DELETE FROM progress WHERE media_id = ?1 AND unit_id = ?2",
                params![media_id, unit_id],
            )?;
            Ok(affected > 0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::MediaType;
    use std::collections::HashMap;

    fn favorite(id: &str, title: &str) -> MediaItem {
        MediaItem {
            id: id.to_owned(),
            external_ids: HashMap::new(),
            tmdb_id: None,
            imdb_id: None,
            anilist_id: None,
            title: title.to_owned(),
            synopsis: None,
            poster_url: None,
            banner_url: None,
            alternative_titles: Vec::new(),
            year: None,
            rating: None,
            language: None,
            cache_warning: None,
            media_type: MediaType::Movie,
            provider_id: "test".to_owned(),
        }
    }

    fn progress(media_id: &str, unit_id: &str, value: f64, total: f64, at: &str) -> WatchProgress {
        WatchProgress {
            media_id: media_id.to_owned(),
            unit_id: unit_id.to_owned(),
            progress_seconds_or_page: value,
            total,
            updated_at: at.to_owned(),
        }
    }

    #[tokio::test]
    async fn favorites_roundtrip_and_persistence() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("nested").join("mythra.db");
        let storage = SqliteStorage::open(&database).await.unwrap();

        storage
            .save_favorite(&favorite("a", "Alpha"))
            .await
            .unwrap();
        storage.save_favorite(&favorite("b", "Beta")).await.unwrap();
        storage
            .save_favorite(&favorite("a", "Alpha Remastered"))
            .await
            .unwrap();

        let favorites = storage.list_favorites().await.unwrap();
        assert_eq!(favorites.len(), 2);
        assert!(favorites
            .iter()
            .any(|item| item.title == "Alpha Remastered"));

        drop(storage);
        let reopened = SqliteStorage::open(&database).await.unwrap();
        assert_eq!(reopened.list_favorites().await.unwrap().len(), 2);
        assert!(reopened.delete_favorite("a").await.unwrap());
        assert!(!reopened.delete_favorite("missing").await.unwrap());
        assert_eq!(reopened.list_favorites().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn favorite_ids_are_trimmed_on_save() {
        let storage = SqliteStorage::open_in_memory().await.unwrap();
        let mut item = favorite("  padded  ", "Padded");
        item.provider_id = " test ".to_owned();

        storage.save_favorite(&item).await.unwrap();
        let favorites = storage.list_favorites().await.unwrap();
        assert_eq!(favorites.len(), 1);
        assert_eq!(favorites[0].id, "padded");
        assert_eq!(favorites[0].provider_id, "test");
        assert!(storage.delete_favorite("padded").await.unwrap());
    }

    #[tokio::test]
    async fn progress_roundtrip_ordering_and_continue_consuming() {
        let storage = SqliteStorage::open_in_memory().await.unwrap();

        let first = storage
            .save_progress(&progress(
                "m1",
                "u1",
                10.0,
                100.0,
                "2026-12-15T10:00:00-03:00",
            ))
            .await
            .unwrap();
        assert_eq!(first.updated_at, "2026-12-15T13:00:00.000Z");

        storage
            .save_progress(&progress("m1", "u2", 96.0, 100.0, "2026-12-15T14:00:00Z"))
            .await
            .unwrap();
        storage
            .save_progress(&progress("m2", "u1", 20.0, 40.0, "2026-12-15T15:00:00Z"))
            .await
            .unwrap();

        let for_m1 = storage.get_progress("m1").await.unwrap();
        assert_eq!(for_m1.len(), 2);
        assert_eq!(for_m1[0].unit_id, "u2");
        assert_eq!(for_m1[1].unit_id, "u1");

        let recent = storage.list_progress(2).await.unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[0].media_id, "m2");

        let continue_consuming = storage.get_continue_consuming(10).await.unwrap();
        assert_eq!(continue_consuming.len(), 2);
        assert!(continue_consuming
            .iter()
            .all(|item| !item.is_completed() && item.unit_id != "u2"));

        // Atualizar o mesmo par (media_id, unit_id) não duplica linhas.
        storage
            .save_progress(&progress("m2", "u1", 40.0, 40.0, "2026-12-15T16:00:00Z"))
            .await
            .unwrap();
        let continue_consuming = storage.get_continue_consuming(10).await.unwrap();
        assert_eq!(continue_consuming.len(), 1);
        assert_eq!(continue_consuming[0].media_id, "m1");

        assert!(storage.delete_progress("m1", "u1").await.unwrap());
        assert!(!storage.delete_progress("m1", "u1").await.unwrap());
        assert_eq!(storage.get_progress("m1").await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn legacy_downloads_table_gets_engine_column_with_http_default() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("legacy.db");
        {
            let connection = Connection::open(&database).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE downloads ( \
                        id TEXT PRIMARY KEY NOT NULL, \
                        title TEXT NOT NULL, \
                        media_type TEXT NOT NULL, \
                        source_url TEXT NOT NULL, \
                        file_path TEXT, \
                        total_bytes INTEGER NOT NULL DEFAULT 0, \
                        downloaded_bytes INTEGER NOT NULL DEFAULT 0, \
                        status TEXT NOT NULL, \
                        error TEXT, \
                        created_at TEXT NOT NULL, \
                        metadata_json TEXT NOT NULL DEFAULT '{}' \
                    ); \
                    INSERT INTO downloads (id, title, media_type, source_url, status, created_at) \
                    VALUES ('old-1', 'Antigo', 'book', 'https://example.com/a.pdf', 'completed', '2026-01-01T00:00:00Z');",
                )
                .unwrap();
        }
        let storage = SqliteStorage::open(&database).await.unwrap();
        let record = storage.get_download("old-1").await.unwrap().unwrap();
        assert_eq!(record.engine, DownloadEngine::Http);
        assert_eq!(
            storage
                .get_download("old-1")
                .await
                .unwrap()
                .unwrap()
                .engine
                .as_str(),
            "http"
        );
    }

    #[tokio::test]
    async fn downloads_and_book_progress_roundtrip() {
        let storage = SqliteStorage::open_in_memory().await.unwrap();
        let download = DownloadRecord {
            id: "dl-1".to_owned(),
            title: "Livro Teste".to_owned(),
            media_type: "book".to_owned(),
            source_url: "https://example.com/livro.pdf".to_owned(),
            file_path: None,
            total_bytes: 100,
            downloaded_bytes: 25,
            status: DownloadStatus::Downloading,
            error: None,
            created_at: "2026-12-17T12:00:00.000Z".to_owned(),
            engine: DownloadEngine::Http,
            metadata: DownloadMetadata {
                format: Some("pdf".to_owned()),
                ..DownloadMetadata::default()
            },
        };
        storage.insert_download(&download).await.unwrap();
        let loaded = storage.get_download("dl-1").await.unwrap().unwrap();
        assert_eq!(loaded.status, DownloadStatus::Downloading);
        assert_eq!(loaded.metadata.format.as_deref(), Some("pdf"));

        let mut completed = loaded.clone();
        completed.status = DownloadStatus::Completed;
        completed.downloaded_bytes = 100;
        completed.file_path = Some("C:/tmp/livro.pdf".to_owned());
        storage.update_download(&completed).await.unwrap();
        assert_eq!(storage.list_downloads().await.unwrap().len(), 1);
        assert_eq!(
            storage.get_download("dl-1").await.unwrap().unwrap().status,
            DownloadStatus::Completed
        );
        let removed = storage.delete_download("dl-1").await.unwrap().unwrap();
        assert_eq!(removed.title, "Livro Teste");
        assert!(storage.list_downloads().await.unwrap().is_empty());

        let progress = BookProgress {
            item_id: "book-1".to_owned(),
            file_path: "C:/tmp/livro.pdf".to_owned(),
            format: "PDF".to_owned(),
            location: "page:12".to_owned(),
            percent: 42.5,
            updated_at: String::new(),
        };
        let saved = storage.save_book_progress(&progress).await.unwrap();
        assert_eq!(saved.format, "pdf");
        assert_eq!(saved.percent, 42.5);
        assert!(!saved.updated_at.is_empty());
        let stored = storage.get_book_progress("book-1").await.unwrap().unwrap();
        assert_eq!(stored.location, "page:12");
        assert!(storage
            .get_book_progress("missing")
            .await
            .unwrap()
            .is_none());
    }

    #[tokio::test]
    async fn invalid_progress_is_rejected() {
        let storage = SqliteStorage::open_in_memory().await.unwrap();
        let invalid = progress("m", "u", 5.0, 0.0, "2026-12-15T10:00:00Z");
        assert!(matches!(
            storage.save_progress(&invalid).await,
            Err(MythraError::InvalidInput(_))
        ));

        let bad_timestamp = progress("m", "u", 5.0, 10.0, "ontem");
        assert!(matches!(
            storage.save_progress(&bad_timestamp).await,
            Err(MythraError::InvalidInput(_))
        ));

        assert!(matches!(
            storage.list_progress(10).await,
            Ok(items) if items.is_empty()
        ));
    }

    #[tokio::test]
    async fn settings_media_cache_and_canonical_columns_are_persisted() {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("mythra.db");
        let storage = SqliteStorage::open(&database).await.unwrap();

        storage
            .set_setting("tmdb_api_key", Some("  secret-key  "))
            .await
            .unwrap();
        assert_eq!(
            storage.get_setting("tmdb_api_key").await.unwrap(),
            Some("secret-key".to_owned())
        );
        storage.set_setting("tmdb_api_key", None).await.unwrap();
        assert!(storage.get_setting("tmdb_api_key").await.unwrap().is_none());

        let mut item = favorite("tmdb:550", "Clube da Luta");
        item.external_ids
            .insert("tmdb_id".to_owned(), "550".to_owned());
        item.external_ids
            .insert("imdb".to_owned(), "tt0137523".to_owned());
        item.external_ids
            .insert("anilist_id".to_owned(), "123".to_owned());
        storage.cache_media_item(&item).await.unwrap();
        let cached = storage
            .get_cached_media_item("test", "tmdb:550")
            .await
            .unwrap()
            .expect("item em cache");
        assert_eq!(cached.tmdb_id.as_deref(), Some("550"));
        assert_eq!(cached.imdb_id.as_deref(), Some("tt0137523"));
        assert_eq!(cached.anilist_id.as_deref(), Some("123"));

        storage.save_favorite(&item).await.unwrap();
        drop(storage);
        let connection = Connection::open(&database).unwrap();
        let (tmdb_id, imdb_id, anilist_id): (Option<String>, Option<String>, Option<String>) =
            connection
                .query_row(
                    "SELECT tmdb_id, imdb_id, anilist_id FROM favorites WHERE media_id = 'tmdb:550'",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .unwrap();
        assert_eq!(tmdb_id.as_deref(), Some("550"));
        assert_eq!(imdb_id.as_deref(), Some("tt0137523"));
        assert_eq!(anilist_id.as_deref(), Some("123"));
    }

    #[tokio::test]
    async fn sync_log_tracks_local_and_remote_changes() {
        let storage = SqliteStorage::open_in_memory().await.unwrap();

        storage
            .save_favorite(&favorite("a", "Alpha"))
            .await
            .unwrap();
        storage
            .save_progress(&progress("m1", "u1", 10.0, 100.0, "2026-12-15T10:00:00Z"))
            .await
            .unwrap();

        let local_changes = storage.changes_since(0, 100).await.unwrap();
        assert_eq!(local_changes.len(), 2);
        assert!(local_changes
            .iter()
            .all(|record| record.origin == SyncOrigin::Local));
        let cursor = local_changes.last().unwrap().sequence;
        assert_eq!(cursor, 2);

        let remote = storage
            .apply_remote_change(&SyncChange::UpsertProgress {
                progress: progress("m9", "u1", 30.0, 100.0, "2026-12-15T11:00:00Z"),
            })
            .await
            .unwrap();
        assert_eq!(remote.origin, SyncOrigin::Remote);
        assert_eq!(remote.sequence, cursor + 1);
        assert_eq!(storage.get_progress("m9").await.unwrap()[0].total, 100.0);

        let after_remote = storage.changes_since(cursor, 100).await.unwrap();
        assert_eq!(after_remote.len(), 1);
        assert_eq!(after_remote[0].origin, SyncOrigin::Remote);

        let remote_delete = storage
            .apply_remote_change(&SyncChange::DeleteFavorite {
                media_id: "a".into(),
            })
            .await
            .unwrap();
        assert_eq!(remote_delete.origin, SyncOrigin::Remote);
        assert!(storage.list_favorites().await.unwrap().is_empty());
    }
}
