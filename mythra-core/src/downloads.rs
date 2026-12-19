//! Fila de downloads offline persistida em SQLite.
//!
//! Cada download é registrado na tabela `downloads` e executado em uma task
//! Tokio independente. O progresso (`downloaded_bytes`/`total_bytes`/`status`)
//! é atualizado no banco durante o streaming para que a UI possa acompanhar
//! sem bloquear. Arquivos de livros/MP4 usam retomada via `Range`; capítulos
//! de mangá baixam páginas sequenciais e geram um CBZ; playlists HLS baixam
//! segmentos `.ts` sequenciais para uma pasta local.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use url::Url;

use crate::error::{MythraError, Result};
use crate::models::now_rfc3339;
use crate::storage::StorageRepository;
use crate::BROWSER_USER_AGENT;

const PROGRESS_FLUSH_BYTES: i64 = 128 * 1024;
const PROGRESS_FLUSH_INTERVAL: Duration = Duration::from_millis(400);
const MAX_PLAYLIST_BYTES: usize = 4 * 1024 * 1024;
const CHUNK_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_DOWNLOAD_ATTEMPTS: u32 = 12;
const MAX_SEGMENT_ATTEMPTS: u32 = 8;
const RETRY_BASE_DELAY_MS: u64 = 250;
const RETRY_MAX_DELAY_MS: u64 = 5_000;

fn retry_delay(attempt: u32) -> Duration {
    let factor = 1u64.checked_shl(attempt.min(6)).unwrap_or(64);
    Duration::from_millis((RETRY_BASE_DELAY_MS.saturating_mul(factor)).min(RETRY_MAX_DELAY_MS))
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(
        status.as_u16(),
        408 | 425 | 429 | 500 | 502 | 503 | 504 | 520 | 521 | 522 | 523 | 524
    )
}

/// Diretório padrão visível ao usuário (`~/Downloads/Mythra`), com override
/// opcional por `MYTHRA_DOWNLOADS_DIR`. Se não for possível descobrir a pasta
/// pessoal (ex.: ambiente restrito), usa o diretório de dados do app.
pub fn default_downloads_dir(fallback: &Path) -> PathBuf {
    if let Some(raw) = std::env::var_os("MYTHRA_DOWNLOADS_DIR") {
        let trimmed = raw.to_string_lossy().trim().to_owned();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(target_os = "windows")]
    {
        let profile = std::env::var_os("USERPROFILE").or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE")?;
            let path = std::env::var_os("HOMEPATH")?;
            let mut joined = drive;
            joined.push(path);
            Some(joined)
        });
        if let Some(profile) = profile.filter(|value| !value.is_empty()) {
            return PathBuf::from(profile).join("Downloads").join("Mythra");
        }
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return PathBuf::from(home).join("Downloads").join("Mythra");
    }
    fallback.join("downloads")
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Estado persistido de um download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
}

impl DownloadStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "queued" => Some(Self::Queued),
            "downloading" => Some(Self::Downloading),
            "paused" => Some(Self::Paused),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Motor de download persistido na coluna `engine` (`http` | `hls` | `manga` |
/// `torrent`). A coluna já prepara a integração futura de BitTorrent/magnet
/// (ex.: `librqbit`) sem nova migração estrutural.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadEngine {
    #[default]
    Http,
    Hls,
    Manga,
    Torrent,
}

impl DownloadEngine {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Hls => "hls",
            Self::Manga => "manga",
            Self::Torrent => "torrent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "http" | "file" => Some(Self::Http),
            "hls" => Some(Self::Hls),
            "manga" => Some(Self::Manga),
            "torrent" | "magnet" => Some(Self::Torrent),
            _ => None,
        }
    }
}

/// Página de mangá enviada junto com o pedido de download.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DownloadPage {
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
}

/// Metadados adicionais (também persistidos em `downloads.metadata_json`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DownloadMetadata {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<DownloadPage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chapter_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
}

/// Registro persistido na tabela `downloads`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: String,
    pub title: String,
    pub media_type: String,
    pub source_url: String,
    #[serde(default)]
    pub file_path: Option<String>,
    #[serde(default)]
    pub total_bytes: i64,
    #[serde(default)]
    pub downloaded_bytes: i64,
    pub status: DownloadStatus,
    #[serde(default)]
    pub error: Option<String>,
    pub created_at: String,
    #[serde(default)]
    pub engine: DownloadEngine,
    #[serde(default, skip_serializing_if = "DownloadMetadata::is_empty")]
    pub metadata: DownloadMetadata,
}

impl DownloadMetadata {
    fn is_empty(&self) -> bool {
        self.headers.is_empty()
            && self.pages.is_empty()
            && self.provider.is_none()
            && self.item_id.is_none()
            && self.unit_id.is_none()
            && self.chapter_title.is_none()
            && self.source_kind.is_none()
            && self.filename.is_none()
            && self.format.is_none()
    }
}

/// Corpo aceito por `POST /api/downloads`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CreateDownloadRequest {
    pub title: String,
    pub media_type: String,
    #[serde(default)]
    pub source_url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub pages: Vec<DownloadPage>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub item_id: Option<String>,
    #[serde(default)]
    pub unit_id: Option<String>,
    #[serde(default)]
    pub chapter_title: Option<String>,
    #[serde(default)]
    pub source_kind: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub format: Option<String>,
}

/// Progresso persistido de leitura de um livro no leitor integrado.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BookProgress {
    pub item_id: String,
    pub file_path: String,
    pub format: String,
    pub location: String,
    pub percent: f64,
    #[serde(default = "now_rfc3339")]
    pub updated_at: String,
}

impl BookProgress {
    pub fn normalized(mut self) -> Result<Self> {
        self.item_id = self.item_id.trim().to_owned();
        if self.item_id.is_empty() {
            return Err(MythraError::InvalidInput(
                "book_progress.item_id não pode ser vazio".to_owned(),
            ));
        }
        self.file_path = self.file_path.trim().to_owned();
        self.format = self.format.trim().to_ascii_lowercase();
        if self.format.is_empty() {
            return Err(MythraError::InvalidInput(
                "book_progress.format não pode ser vazio".to_owned(),
            ));
        }
        self.location = self.location.trim().to_owned();
        if !self.percent.is_finite() {
            return Err(MythraError::InvalidInput(
                "book_progress.percent precisa ser um número finito".to_owned(),
            ));
        }
        self.percent = self.percent.clamp(0.0, 100.0);
        if self.updated_at.trim().is_empty() {
            self.updated_at = now_rfc3339();
        } else {
            self.updated_at = crate::models::normalize_timestamp(&self.updated_at)?;
        }
        Ok(self)
    }
}

fn next_download_id() -> String {
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    let counter = ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("dl-{millis:x}-{counter:x}")
}

fn sanitize_filename(raw: &str, fallback: &str) -> String {
    let mut cleaned = String::new();
    let mut last_separator = false;
    for character in raw.chars() {
        if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
            cleaned.push(character);
            last_separator = false;
        } else if !last_separator && !cleaned.is_empty() {
            cleaned.push('_');
            last_separator = true;
        }
    }
    let cleaned = cleaned.trim_matches(['_', '.']).to_owned();
    let truncated: String = cleaned.chars().take(72).collect();
    if truncated.is_empty() {
        fallback.to_owned()
    } else {
        truncated
    }
}

fn short_id(id: &str) -> String {
    id.chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(6)
        .collect()
}

fn extension_from_url(raw: &str) -> Option<String> {
    let parsed = Url::parse(raw).ok()?;
    let segment = parsed.path_segments()?.next_back()?;
    let (_, extension) = segment.rsplit_once('.')?;
    let extension = extension.trim().to_ascii_lowercase();
    let allowed = [
        "pdf", "epub", "mobi", "azw3", "cbz", "cbr", "txt", "html", "mp4", "m4v", "mkv", "webm",
        "ts", "jpg", "jpeg", "png", "webp", "gif",
    ];
    allowed.contains(&extension.as_str()).then_some(extension)
}

fn extension_from_content_type(content_type: Option<&str>, fallback: &str) -> String {
    let Some(value) = content_type else {
        return fallback.to_owned();
    };
    let lower = value.to_ascii_lowercase();
    if lower.contains("pdf") {
        "pdf".to_owned()
    } else if lower.contains("epub") {
        "epub".to_owned()
    } else if lower.contains("mpegurl") || lower.contains("m3u8") {
        "m3u8".to_owned()
    } else if lower.contains("video/mp4") {
        "mp4".to_owned()
    } else if lower.contains("video/webm") {
        "webm".to_owned()
    } else if lower.contains("image/jpeg") {
        "jpg".to_owned()
    } else if lower.contains("image/png") {
        "png".to_owned()
    } else if lower.contains("image/webp") {
        "webp".to_owned()
    } else if lower.contains("image/gif") {
        "gif".to_owned()
    } else {
        fallback.to_owned()
    }
}

fn filename_from_content_disposition(raw: &str) -> Option<String> {
    let candidate = raw
        .split(';')
        .filter_map(|part| part.trim().strip_prefix("filename="))
        .map(|name| name.trim_matches('"').trim())
        .find(|name| !name.is_empty())?;
    let base = candidate.rsplit(['/', '\\']).next().unwrap_or(candidate);
    Some(sanitize_filename(base, "download"))
}

fn parse_content_range_total(value: &str) -> Option<i64> {
    value.rsplit('/').next()?.trim().parse::<i64>().ok()
}

fn apply_default_headers(headers: &HashMap<String, String>, url: &Url) -> HashMap<String, String> {
    let mut effective: HashMap<String, String> = headers
        .iter()
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .filter(|(name, value)| !name.is_empty() && !value.is_empty())
        .collect();
    if !effective.contains_key("user-agent") {
        effective.insert("user-agent".to_owned(), BROWSER_USER_AGENT.to_owned());
    }
    if !effective.contains_key("referer") {
        if let Some(host) = url.host_str() {
            let origin = match url.port() {
                Some(port) => format!("{}://{}:{}", url.scheme(), host, port),
                None => format!("{}://{}", url.scheme(), host),
            };
            effective.insert("referer".to_owned(), format!("{origin}/"));
        }
    }
    effective
}

struct TaskHandle {
    cancel: Arc<AtomicBool>,
}

/// Gerenciador em memória dos downloads ativos + persistência SQLite.
pub struct DownloadManager {
    storage: Arc<dyn StorageRepository>,
    client: Client,
    base_dir: Mutex<PathBuf>,
    active: Mutex<HashMap<String, TaskHandle>>,
}

impl DownloadManager {
    pub fn new(storage: Arc<dyn StorageRepository>, client: Client, base_dir: PathBuf) -> Self {
        let _ = std::fs::create_dir_all(&base_dir);
        Self {
            storage,
            client,
            base_dir: Mutex::new(base_dir),
            active: Mutex::new(HashMap::new()),
        }
    }

    pub fn base_dir(&self) -> PathBuf {
        self.base_dir
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Atualiza a pasta base em runtime (configurável nas opções).
    pub fn set_base_dir(&self, directory: PathBuf) -> Result<()> {
        std::fs::create_dir_all(&directory).map_err(|error| {
            MythraError::Storage(format!(
                "não foi possível criar a pasta de downloads '{}': {error}",
                directory.display()
            ))
        })?;
        *self
            .base_dir
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = directory;
        Ok(())
    }

    /// Valida o pedido, grava como `queued` e agenda a execução assíncrona.
    pub async fn enqueue(
        self: &Arc<Self>,
        request: CreateDownloadRequest,
    ) -> Result<DownloadRecord> {
        let title = request.title.trim().to_owned();
        if title.is_empty() {
            return Err(MythraError::InvalidInput(
                "download.title não pode ser vazio".to_owned(),
            ));
        }
        let media_type = request.media_type.trim().to_ascii_lowercase();
        if media_type.is_empty() {
            return Err(MythraError::InvalidInput(
                "download.media_type não pode ser vazio".to_owned(),
            ));
        }
        let source_url = request.source_url.trim().to_owned();
        if source_url.is_empty() && request.pages.is_empty() {
            return Err(MythraError::InvalidInput(
                "download.source_url não pode ser vazio".to_owned(),
            ));
        }

        let metadata = DownloadMetadata {
            headers: request.headers,
            pages: request.pages,
            provider: request.provider.map(|value| value.trim().to_owned()),
            item_id: request.item_id.map(|value| value.trim().to_owned()),
            unit_id: request.unit_id.map(|value| value.trim().to_owned()),
            chapter_title: request.chapter_title.map(|value| value.trim().to_owned()),
            source_kind: request
                .source_kind
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty()),
            filename: request.filename.map(|value| value.trim().to_owned()),
            format: request
                .format
                .map(|value| value.trim().to_ascii_lowercase())
                .filter(|value| !value.is_empty()),
        };
        let kind = effective_source_kind(&media_type, &source_url, &metadata)?;
        if matches!(kind.as_str(), "embed" | "magnet") {
            return Err(MythraError::InvalidInput(format!(
                "download não suportado para fonte '{kind}': use um stream MP4/HLS direto (embeds e magnet exigem player/cliente externo)"
            )));
        }

        let id = next_download_id();
        let engine = match request.engine.as_deref().map(DownloadEngine::parse) {
            Some(Some(engine)) => engine,
            Some(None) => {
                return Err(MythraError::InvalidInput(
                    "engine inválido; use http, hls, manga ou torrent".to_owned(),
                ))
            }
            None => infer_download_engine(&media_type, &source_url, &metadata, &kind),
        };
        let record = DownloadRecord {
            id: id.clone(),
            title,
            media_type,
            source_url,
            file_path: None,
            total_bytes: 0,
            downloaded_bytes: 0,
            status: DownloadStatus::Queued,
            error: None,
            created_at: now_rfc3339(),
            engine,
            metadata: DownloadMetadata {
                source_kind: Some(kind),
                ..metadata
            },
        };
        self.storage.insert_download(&record).await?;
        let cancel = Arc::new(AtomicBool::new(false));
        self.active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                id.clone(),
                TaskHandle {
                    cancel: cancel.clone(),
                },
            );
        let manager = Arc::clone(self);
        let task_id = id.clone();
        tokio::spawn(async move {
            manager.clone().run_task(task_id, cancel).await;
            manager
                .active
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remove(&id);
        });
        Ok(record)
    }

    /// Cancela uma task em andamento (se existir) e remove o registro.
    /// Retorna o registro removido para que o chamador decida sobre o arquivo.
    pub async fn cancel(&self, id: &str) -> Result<Option<DownloadRecord>> {
        if let Some(handle) = self
            .active
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
        {
            handle.cancel.store(true, Ordering::SeqCst);
        }
        self.storage.delete_download(id).await
    }

    /// Remove o arquivo/pasta associado a um download (apenas dentro do
    /// diretório base de downloads).
    pub async fn remove_files(&self, record: &DownloadRecord) {
        let Some(file_path) = record.file_path.as_deref() else {
            return;
        };
        let base_dir = self.base_dir();
        let path = PathBuf::from(file_path);
        let Ok(base) = tokio::fs::canonicalize(&base_dir).await else {
            return;
        };
        let candidate = if path.exists() {
            tokio::fs::canonicalize(&path).await.ok()
        } else {
            Some(path.clone())
        };
        let Some(candidate) = candidate else {
            return;
        };
        if !candidate.starts_with(&base) && !path.starts_with(&base_dir) {
            tracing::warn!(path = %path.display(), "download fora do diretório base ignorado ao remover");
            return;
        }
        let remove_result = if path.is_dir() {
            tokio::fs::remove_dir_all(&path).await
        } else {
            tokio::fs::remove_file(&path).await
        };
        if let Err(error) = remove_result {
            if error.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(path = %path.display(), %error, "não foi possível remover arquivo de download");
            }
        }
    }

    async fn update_record(&self, record: &DownloadRecord) -> Result<()> {
        self.storage.update_download(record).await
    }

    async fn run_task(self: Arc<Self>, id: String, cancel: Arc<AtomicBool>) {
        let mut record = match self.storage.get_download(&id).await {
            Ok(Some(record)) => record,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(download = %id, %error, "falha ao carregar download");
                return;
            }
        };
        if record.status == DownloadStatus::Completed {
            return;
        }
        record.status = DownloadStatus::Downloading;
        record.error = None;
        if let Err(error) = self.update_record(&record).await {
            tracing::warn!(download = %id, %error, "falha ao marcar download como ativo");
            return;
        }

        let kind = record
            .metadata
            .source_kind
            .clone()
            .unwrap_or_else(|| "file".to_owned());
        let mut tracker = ProgressTracker::new(self.storage.as_ref(), record.clone());
        let result = match kind.as_str() {
            "manga" => self.download_manga(&mut tracker, &cancel).await,
            "hls" => self.download_hls(&mut tracker, &cancel).await,
            "embed" | "magnet" => Err(MythraError::InvalidInput(
                "download não suportado para embed/magnet".to_owned(),
            )),
            _ => self.download_file(&mut tracker, &cancel).await,
        };

        if cancel.load(Ordering::SeqCst) {
            return;
        }
        match result {
            Ok((file_path, total_bytes)) => {
                // Só marca como concluído após confirmar o arquivo real no
                // disco com tamanho > 0.
                let validated = tokio::fs::metadata(&file_path)
                    .await
                    .ok()
                    .filter(|metadata| metadata.is_file() && metadata.len() > 0);
                match validated {
                    Some(metadata) => {
                        let mut finished = tracker.record.clone();
                        finished.file_path = Some(file_path.to_string_lossy().to_string());
                        let disk_bytes = metadata.len() as i64;
                        finished.total_bytes = disk_bytes.max(total_bytes).max(1);
                        finished.downloaded_bytes = disk_bytes;
                        finished.status = DownloadStatus::Completed;
                        finished.error = None;
                        if let Err(error) = self.update_record(&finished).await {
                            tracing::warn!(download = %id, %error, "falha ao concluir download");
                        }
                    }
                    None => {
                        let mut failed = tracker.record.clone();
                        failed.status = DownloadStatus::Failed;
                        failed.error = Some(format!(
                            "o arquivo final '{}' não existe ou está vazio após o download",
                            file_path.display()
                        ));
                        let _ = self.update_record(&failed).await;
                    }
                }
            }
            Err(error) => {
                let mut failed = tracker.record.clone();
                failed.status = DownloadStatus::Failed;
                failed.error = Some(error.to_string());
                let _ = self.update_record(&failed).await;
            }
        }
    }

    async fn download_file(
        &self,
        tracker: &mut ProgressTracker<'_>,
        cancel: &AtomicBool,
    ) -> Result<(PathBuf, i64)> {
        let record = tracker.record.clone();
        let url = Url::parse(&record.source_url).map_err(|error| {
            MythraError::InvalidInput(format!("URL de download inválida: {error}"))
        })?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(MythraError::InvalidInput(
                "o download aceita apenas URLs http/https".to_owned(),
            ));
        }
        let headers = apply_default_headers(&record.metadata.headers, &url);
        let is_book = record.media_type == "book";
        let sub_dir = if is_book { "books" } else { "videos" };
        let base_dir = self.base_dir();
        let dir = base_dir.join(sub_dir);
        tokio::fs::create_dir_all(&dir).await.map_err(|error| {
            MythraError::Storage(format!(
                "não foi possível criar '{}': {error}",
                dir.display()
            ))
        })?;
        let url_ext = extension_from_url(url.as_str());
        let default_ext = if is_book {
            record
                .metadata
                .format
                .clone()
                .unwrap_or_else(|| url_ext.clone().unwrap_or_else(|| "pdf".to_owned()))
        } else {
            url_ext.clone().unwrap_or_else(|| "mp4".to_owned())
        };
        let custom_name = record
            .metadata
            .filename
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(|name| sanitize_filename(name, "download"));
        let build_final_path = |extension: &str| -> PathBuf {
            match custom_name.as_deref() {
                Some(name) => dir.join(name),
                None => dir.join(format!(
                    "{}-{}.{}",
                    sanitize_filename(&record.title, "download"),
                    short_id(&record.id),
                    extension
                )),
            }
        };

        let mut final_path = build_final_path(&default_ext);
        let mut part_path = PathBuf::from(format!("{}.part", final_path.display()));
        let mut extension_finalized = false;
        let mut total: i64 = tracker.record.total_bytes.max(0);
        let mut attempts: u32 = 0;
        let mut failures: u32 = 0;
        let mut last_error: Option<MythraError> = None;

        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(MythraError::InvalidInput("download cancelado".to_owned()));
            }
            if attempts >= MAX_DOWNLOAD_ATTEMPTS {
                return Err(last_error.unwrap_or_else(|| {
                    MythraError::Upstream(
                        "download falhou após várias tentativas de retomada".to_owned(),
                    )
                }));
            }
            attempts += 1;
            let offset = tokio::fs::metadata(&part_path)
                .await
                .map(|metadata| metadata.len() as i64)
                .unwrap_or(0)
                .max(0);

            let mut request = self.client.get(url.clone());
            for (name, value) in &headers {
                request = request.header(name.as_str(), value.as_str());
            }
            if offset > 0 {
                request = request.header(RANGE, format!("bytes={offset}-"));
            }
            let response = match tokio::time::timeout(CHUNK_TIMEOUT, request.send()).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    failures += 1;
                    last_error = Some(MythraError::Upstream(format!(
                        "falha ao iniciar download (tentativa {attempts}): {error}"
                    )));
                    if failures >= MAX_DOWNLOAD_ATTEMPTS {
                        return Err(last_error.unwrap());
                    }
                    tokio::time::sleep(retry_delay(failures - 1)).await;
                    continue;
                }
                Err(_) => {
                    failures += 1;
                    last_error = Some(MythraError::Upstream(format!(
                        "timeout de {}s aguardando resposta do download (tentativa {attempts})",
                        CHUNK_TIMEOUT.as_secs()
                    )));
                    if failures >= MAX_DOWNLOAD_ATTEMPTS {
                        return Err(last_error.unwrap());
                    }
                    tokio::time::sleep(retry_delay(failures - 1)).await;
                    continue;
                }
            };
            let status = response.status();
            if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 {
                let complete_total = response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_content_range_total);
                if complete_total == Some(offset) {
                    if tokio::fs::try_exists(&final_path).await.unwrap_or(false) {
                        let _ = tokio::fs::remove_file(&final_path).await;
                    }
                    tokio::fs::rename(&part_path, &final_path)
                        .await
                        .map_err(|error| {
                            MythraError::Storage(format!(
                                "não foi possível finalizar '{}': {error}",
                                final_path.display()
                            ))
                        })?;
                    let metadata = tokio::fs::metadata(&final_path).await.map_err(|error| {
                        MythraError::Storage(format!(
                            "arquivo final '{}' indisponível: {error}",
                            final_path.display()
                        ))
                    })?;
                    if metadata.len() == 0 {
                        return Err(MythraError::InvalidResponse(
                            "download resultou em arquivo vazio".to_owned(),
                        ));
                    }
                    return Ok((final_path, metadata.len() as i64));
                }
                let _ = tokio::fs::remove_file(&part_path).await;
                failures += 1;
                if failures >= MAX_DOWNLOAD_ATTEMPTS {
                    return Err(MythraError::Upstream(
                        "servidor recusou a retomada (Range) repetidamente".to_owned(),
                    ));
                }
                tokio::time::sleep(retry_delay(failures - 1)).await;
                continue;
            }
            if !status.is_success() {
                let retryable = is_retryable_status(status);
                last_error = Some(if retryable {
                    MythraError::Upstream(format!(
                        "download HTTP {} (tentando novamente)",
                        status.as_u16()
                    ))
                } else {
                    MythraError::UpstreamStatus {
                        provider: "download".to_owned(),
                        status: status.as_u16(),
                        message: format!("download recusado para '{}'", record.source_url),
                    }
                });
                if retryable {
                    failures += 1;
                    if failures < MAX_DOWNLOAD_ATTEMPTS {
                        tokio::time::sleep(retry_delay(failures - 1)).await;
                        continue;
                    }
                }
                return Err(last_error.unwrap());
            }

            if !extension_finalized {
                let content_type = response
                    .headers()
                    .get(CONTENT_TYPE)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let content_disposition = response
                    .headers()
                    .get("content-disposition")
                    .and_then(|value| value.to_str().ok());
                let resolved_extension = if let Some(name) =
                    content_disposition.and_then(filename_from_content_disposition)
                {
                    name.rsplit_once('.')
                        .map(|(_, extension)| extension.to_ascii_lowercase())
                } else if let Some(detected) = content_type
                    .as_deref()
                    .map(|value| extension_from_content_type(Some(value), ""))
                    .filter(|value| !value.is_empty() && value != "m3u8")
                {
                    Some(detected)
                } else {
                    url_ext.clone()
                };
                let next_final = if custom_name.is_some() {
                    final_path.clone()
                } else {
                    build_final_path(resolved_extension.as_deref().unwrap_or(&default_ext))
                };
                if next_final != final_path {
                    let next_part = PathBuf::from(format!("{}.part", next_final.display()));
                    if offset > 0 && tokio::fs::try_exists(&part_path).await.unwrap_or(false) {
                        if tokio::fs::try_exists(&next_final).await.unwrap_or(false) {
                            let _ = tokio::fs::remove_file(&next_final).await;
                        }
                        let _ = tokio::fs::rename(&part_path, &next_part).await;
                    }
                    final_path = next_final;
                    part_path = next_part;
                }
                extension_finalized = true;
            }

            let resume = status == reqwest::StatusCode::PARTIAL_CONTENT && offset > 0;
            let effective_offset = if resume { offset } else { 0 };
            let content_length = response.content_length().unwrap_or(0) as i64;
            let response_total = response
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|value| value.to_str().ok())
                .and_then(parse_content_range_total)
                .unwrap_or(effective_offset + content_length);
            if response_total > 0 {
                total = response_total;
            } else if total < effective_offset {
                total = effective_offset;
            }
            tracker.record.total_bytes = total;
            tracker.record.downloaded_bytes = effective_offset;
            tracker.record.file_path = Some(final_path.to_string_lossy().to_string());
            tracker.flush(true).await?;

            let mut file = if resume {
                tokio::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&part_path)
                    .await
            } else {
                tokio::fs::File::create(&part_path).await
            }
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível abrir '{}': {error}",
                    part_path.display()
                ))
            })?;

            let mut downloaded = effective_offset;
            let mut attempt_bytes = 0i64;
            let mut stream = response.bytes_stream();
            let mut stream_error: Option<String> = None;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    let _ = file.flush().await;
                    return Err(MythraError::InvalidInput("download cancelado".to_owned()));
                }
                let next = match tokio::time::timeout(CHUNK_TIMEOUT, stream.next()).await {
                    Ok(Some(Ok(chunk))) => chunk,
                    Ok(Some(Err(error))) => {
                        stream_error = Some(format!(
                            "falha no stream de download (tentativa {attempts}): {error}"
                        ));
                        break;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        stream_error = Some(format!(
                            "timeout de {}s sem dados no download; retomando",
                            CHUNK_TIMEOUT.as_secs()
                        ));
                        break;
                    }
                };
                file.write_all(&next).await.map_err(|error| {
                    MythraError::Storage(format!("falha ao gravar arquivo de download: {error}"))
                })?;
                let written = next.len() as i64;
                downloaded += written;
                attempt_bytes += written;
                tracker.record.downloaded_bytes = downloaded;
                if total <= 0 || downloaded > total {
                    total = downloaded;
                    tracker.record.total_bytes = total;
                }
                tracker.flush(false).await?;
            }
            let flush_result = file.flush().await;
            drop(file);
            flush_result.map_err(|error| {
                MythraError::Storage(format!("falha ao finalizar arquivo de download: {error}"))
            })?;

            if let Some(message) = stream_error {
                last_error = Some(MythraError::Upstream(message));
                if attempt_bytes > 0 {
                    failures = 0;
                } else {
                    failures += 1;
                }
                if failures >= MAX_DOWNLOAD_ATTEMPTS {
                    return Err(last_error.unwrap());
                }
                tokio::time::sleep(retry_delay(failures.max(1) - 1)).await;
                continue;
            }

            let short_read = content_length > 0 && attempt_bytes < content_length;
            let incomplete = total > 0 && downloaded < total;
            if short_read || incomplete {
                last_error = Some(MythraError::Upstream(format!(
                    "conexão encerrada antes do fim ({downloaded} de {} bytes); retomando com Range",
                    total.max(downloaded)
                )));
                if attempt_bytes > 0 {
                    failures = 0;
                } else {
                    failures += 1;
                }
                if failures >= MAX_DOWNLOAD_ATTEMPTS {
                    return Err(last_error.unwrap());
                }
                tokio::time::sleep(retry_delay(failures.max(1) - 1)).await;
                continue;
            }

            if downloaded <= 0 {
                last_error = Some(MythraError::InvalidResponse(
                    "download retornou arquivo vazio".to_owned(),
                ));
                failures += 1;
                if failures >= MAX_DOWNLOAD_ATTEMPTS {
                    return Err(last_error.unwrap());
                }
                tokio::time::sleep(retry_delay(failures - 1)).await;
                continue;
            }

            if tokio::fs::try_exists(&final_path).await.unwrap_or(false) {
                let _ = tokio::fs::remove_file(&final_path).await;
            }
            tokio::fs::rename(&part_path, &final_path)
                .await
                .map_err(|error| {
                    MythraError::Storage(format!(
                        "não foi possível renomear '{}' para '{}': {error}",
                        part_path.display(),
                        final_path.display()
                    ))
                })?;
            let metadata = tokio::fs::metadata(&final_path).await.map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível validar o arquivo final '{}': {error}",
                    final_path.display()
                ))
            })?;
            if metadata.len() == 0 {
                return Err(MythraError::InvalidResponse(
                    "download resultou em arquivo vazio".to_owned(),
                ));
            }
            return Ok((final_path, downloaded.max(metadata.len() as i64)));
        }
    }

    async fn fetch_bytes_with_retry(
        &self,
        url: &Url,
        headers: &HashMap<String, String>,
        cancel: &AtomicBool,
        label: &str,
    ) -> Result<(Vec<u8>, Option<String>)> {
        let mut attempts: u32 = 0;
        let mut last_error: Option<MythraError> = None;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(MythraError::InvalidInput("download cancelado".to_owned()));
            }
            if attempts >= MAX_SEGMENT_ATTEMPTS {
                return Err(last_error.unwrap_or_else(|| {
                    MythraError::Upstream(format!(
                        "{label}: falhou após {MAX_SEGMENT_ATTEMPTS} tentativas"
                    ))
                }));
            }
            attempts += 1;
            let mut request = self.client.get(url.clone());
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            let response = match tokio::time::timeout(CHUNK_TIMEOUT, request.send()).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    last_error = Some(MythraError::Upstream(format!(
                        "{label} (tentativa {attempts}): {error}"
                    )));
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
                Err(_) => {
                    last_error = Some(MythraError::Upstream(format!(
                        "{label}: timeout de {}s aguardando resposta (tentativa {attempts})",
                        CHUNK_TIMEOUT.as_secs()
                    )));
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
            };
            let status = response.status();
            if !status.is_success() {
                let retryable = is_retryable_status(status);
                last_error = Some(if retryable {
                    MythraError::Upstream(format!(
                        "{label}: HTTP {} (tentando novamente)",
                        status.as_u16()
                    ))
                } else {
                    MythraError::UpstreamStatus {
                        provider: "download".to_owned(),
                        status: status.as_u16(),
                        message: format!("{label} recusada"),
                    }
                });
                if retryable {
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
                return Err(last_error.unwrap());
            }
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let expected = response.content_length().unwrap_or(0) as usize;
            let mut body = Vec::with_capacity(expected.min(16 * 1024 * 1024));
            let mut stream = response.bytes_stream();
            let mut failure: Option<String> = None;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    return Err(MythraError::InvalidInput("download cancelado".to_owned()));
                }
                match tokio::time::timeout(CHUNK_TIMEOUT, stream.next()).await {
                    Ok(Some(Ok(chunk))) => body.extend_from_slice(&chunk),
                    Ok(Some(Err(error))) => {
                        failure = Some(format!(
                            "{label} (tentativa {attempts}): falha no stream: {error}"
                        ));
                        break;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        failure = Some(format!(
                            "{label}: timeout de {}s sem dados",
                            CHUNK_TIMEOUT.as_secs()
                        ));
                        break;
                    }
                }
            }
            if let Some(message) = failure {
                last_error = Some(MythraError::Upstream(message));
                tokio::time::sleep(retry_delay(attempts - 1)).await;
                continue;
            }
            if body.is_empty() {
                last_error = Some(MythraError::InvalidResponse(format!(
                    "{label}: resposta vazia"
                )));
                tokio::time::sleep(retry_delay(attempts - 1)).await;
                continue;
            }
            if expected > 0 && body.len() < expected {
                last_error = Some(MythraError::Upstream(format!(
                    "{label}: conexão encerrada antes do fim ({} de {} bytes)",
                    body.len(),
                    expected
                )));
                tokio::time::sleep(retry_delay(attempts - 1)).await;
                continue;
            }
            return Ok((body, content_type));
        }
    }

    async fn download_segment_with_retry(
        &self,
        url: &Url,
        headers: &HashMap<String, String>,
        destination: &Path,
        cancel: &AtomicBool,
        label: &str,
    ) -> Result<i64> {
        let part_path = PathBuf::from(format!("{}.part", destination.display()));
        let mut attempts: u32 = 0;
        let mut last_error: Option<MythraError> = None;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(MythraError::InvalidInput("download cancelado".to_owned()));
            }
            if attempts >= MAX_SEGMENT_ATTEMPTS {
                return Err(last_error.unwrap_or_else(|| {
                    MythraError::Upstream(format!(
                        "{label}: segmento falhou após {MAX_SEGMENT_ATTEMPTS} tentativas"
                    ))
                }));
            }
            attempts += 1;
            let offset = tokio::fs::metadata(&part_path)
                .await
                .map(|metadata| metadata.len() as i64)
                .unwrap_or(0)
                .max(0);
            let mut request = self.client.get(url.clone());
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            if offset > 0 {
                request = request.header(RANGE, format!("bytes={offset}-"));
            }
            let response = match tokio::time::timeout(CHUNK_TIMEOUT, request.send()).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    last_error = Some(MythraError::Upstream(format!(
                        "{label} (tentativa {attempts}): {error}"
                    )));
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
                Err(_) => {
                    last_error = Some(MythraError::Upstream(format!(
                        "{label}: timeout de {}s aguardando resposta do segmento (tentativa {attempts})",
                        CHUNK_TIMEOUT.as_secs()
                    )));
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
            };
            let status = response.status();
            if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 {
                let complete_total = response
                    .headers()
                    .get(CONTENT_RANGE)
                    .and_then(|value| value.to_str().ok())
                    .and_then(parse_content_range_total);
                if complete_total.is_none() || complete_total == Some(offset) {
                    if tokio::fs::try_exists(destination).await.unwrap_or(false) {
                        let _ = tokio::fs::remove_file(destination).await;
                    }
                    tokio::fs::rename(&part_path, destination)
                        .await
                        .map_err(|error| {
                            MythraError::Storage(format!(
                                "{label}: não foi possível finalizar segmento: {error}"
                            ))
                        })?;
                    return Ok(offset);
                }
                let _ = tokio::fs::remove_file(&part_path).await;
                continue;
            }
            if !status.is_success() {
                let retryable = is_retryable_status(status);
                last_error = Some(if retryable {
                    MythraError::Upstream(format!(
                        "{label}: HTTP {} (tentando novamente)",
                        status.as_u16()
                    ))
                } else {
                    MythraError::UpstreamStatus {
                        provider: "hls".to_owned(),
                        status: status.as_u16(),
                        message: format!("{label} recusado"),
                    }
                });
                if retryable {
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
                return Err(last_error.unwrap());
            }
            let resume = status == reqwest::StatusCode::PARTIAL_CONTENT && offset > 0;
            let effective_offset = if resume { offset } else { 0 };
            let content_length = response.content_length().unwrap_or(0) as i64;
            let mut file = if resume {
                tokio::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&part_path)
                    .await
            } else {
                tokio::fs::File::create(&part_path).await
            }
            .map_err(|error| {
                MythraError::Storage(format!(
                    "{label}: falha ao abrir segmento '{}': {error}",
                    part_path.display()
                ))
            })?;
            let mut downloaded = effective_offset;
            let mut attempt_bytes = 0i64;
            let mut stream = response.bytes_stream();
            let mut failure: Option<String> = None;
            loop {
                if cancel.load(Ordering::SeqCst) {
                    let _ = file.flush().await;
                    return Err(MythraError::InvalidInput("download cancelado".to_owned()));
                }
                let next = match tokio::time::timeout(CHUNK_TIMEOUT, stream.next()).await {
                    Ok(Some(Ok(chunk))) => chunk,
                    Ok(Some(Err(error))) => {
                        failure = Some(format!(
                            "{label} (tentativa {attempts}): falha no stream do segmento: {error}"
                        ));
                        break;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        failure = Some(format!(
                            "{label}: timeout de {}s sem dados no segmento",
                            CHUNK_TIMEOUT.as_secs()
                        ));
                        break;
                    }
                };
                file.write_all(&next).await.map_err(|error| {
                    MythraError::Storage(format!("{label}: falha ao gravar segmento: {error}"))
                })?;
                let written = next.len() as i64;
                downloaded += written;
                attempt_bytes += written;
            }
            let flush_result = file.flush().await;
            drop(file);
            flush_result.map_err(|error| {
                MythraError::Storage(format!("{label}: falha ao finalizar segmento: {error}"))
            })?;
            if let Some(message) = failure {
                last_error = Some(MythraError::Upstream(message));
                tokio::time::sleep(retry_delay(attempts - 1)).await;
                continue;
            }
            let short_read = content_length > 0 && attempt_bytes < content_length;
            if short_read || downloaded <= 0 {
                last_error = Some(MythraError::Upstream(format!(
                    "{label}: segmento incompleto ({downloaded} de {} bytes); retomando",
                    content_length.max(downloaded)
                )));
                tokio::time::sleep(retry_delay(attempts - 1)).await;
                continue;
            }
            if tokio::fs::try_exists(destination).await.unwrap_or(false) {
                let _ = tokio::fs::remove_file(destination).await;
            }
            tokio::fs::rename(&part_path, destination)
                .await
                .map_err(|error| {
                    MythraError::Storage(format!(
                        "{label}: não foi possível salvar segmento '{}': {error}",
                        destination.display()
                    ))
                })?;
            return Ok(downloaded);
        }
    }

    async fn download_hls(
        &self,
        tracker: &mut ProgressTracker<'_>,
        cancel: &AtomicBool,
    ) -> Result<(PathBuf, i64)> {
        let record = tracker.record.clone();
        let playlist_url = Url::parse(&record.source_url)
            .map_err(|error| MythraError::InvalidInput(format!("URL HLS inválida: {error}")))?;
        if !matches!(playlist_url.scheme(), "http" | "https") {
            return Err(MythraError::InvalidInput(
                "HLS aceita apenas URLs http/https".to_owned(),
            ));
        }
        let headers = apply_default_headers(&record.metadata.headers, &playlist_url);
        let (final_url, playlist) = self.fetch_text(&playlist_url, &headers).await?;
        let (media_url, media_playlist) = if playlist.contains("#EXT-X-STREAM-INF") {
            let variant = select_hls_variant(&playlist).ok_or_else(|| {
                MythraError::InvalidResponse("playlist HLS master sem variantes válidas".to_owned())
            })?;
            let variant_url = final_url.join(&variant).map_err(|error| {
                MythraError::InvalidResponse(format!("variante HLS inválida: {error}"))
            })?;
            let (resolved_url, text) = self.fetch_text(&variant_url, &headers).await?;
            (resolved_url, text)
        } else {
            (final_url, playlist)
        };
        let segments = parse_hls_segments(&media_playlist);
        if segments.is_empty() {
            return Err(MythraError::InvalidResponse(
                "playlist HLS sem segmentos .ts/.m4s".to_owned(),
            ));
        }
        let base_dir = self.base_dir();
        let slug = format!(
            "{}-{}",
            sanitize_filename(&record.title, "video"),
            short_id(&record.id)
        );
        let dir = base_dir.join("hls").join(&slug);
        let segments_dir = dir.join("segments");
        tokio::fs::create_dir_all(&segments_dir)
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível criar '{}': {error}",
                    segments_dir.display()
                ))
            })?;
        let mut local_playlist =
            String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n");
        let mut segment_files: Vec<PathBuf> = Vec::with_capacity(segments.len());
        let mut downloaded_total = 0i64;
        let segment_total = segments.len();
        for (index, segment) in segments.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                return Err(MythraError::InvalidInput("download cancelado".to_owned()));
            }
            let segment_url = media_url.join(segment).map_err(|error| {
                MythraError::InvalidResponse(format!("segmento HLS inválido: {error}"))
            })?;
            let extension =
                extension_from_url(segment_url.as_str()).unwrap_or_else(|| "ts".to_owned());
            let file_name = format!("{:04}.{}", index + 1, extension);
            let path = segments_dir.join(&file_name);
            let segment_headers = apply_default_headers(&headers, &segment_url);
            let written = self
                .download_segment_with_retry(
                    &segment_url,
                    &segment_headers,
                    &path,
                    cancel,
                    &format!("segmento HLS {}", index + 1),
                )
                .await?;
            downloaded_total += written;
            segment_files.push(path);
            tracker.record.downloaded_bytes = downloaded_total;
            let avg = downloaded_total / (index + 1) as i64;
            let remaining = (segment_total - index - 1) as i64;
            tracker.record.total_bytes = (downloaded_total + avg * remaining).max(downloaded_total);
            tracker.flush(false).await?;
            local_playlist.push_str(&format!("#EXTINF:10,\nsegments/{file_name}\n"));
        }
        local_playlist.push_str("#EXT-X-ENDLIST\n");
        let playlist_path = dir.join("index.m3u8");
        let _ = tokio::fs::write(&playlist_path, local_playlist.as_bytes()).await;

        // Concatena os segmentos MPEG-TS em um único arquivo reproduzível.
        let output_dir = base_dir.join("videos");
        tokio::fs::create_dir_all(&output_dir)
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível criar '{}': {error}",
                    output_dir.display()
                ))
            })?;
        let output_path = output_dir.join(format!("{slug}.ts"));
        let mut output = tokio::fs::File::create(&output_path)
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível criar vídeo concatenado '{}': {error}",
                    output_path.display()
                ))
            })?;
        let mut buffer = vec![0u8; 64 * 1024];
        for path in &segment_files {
            let mut input = tokio::fs::File::open(path).await.map_err(|error| {
                MythraError::Storage(format!(
                    "segmento HLS ausente '{}': {error}",
                    path.display()
                ))
            })?;
            loop {
                let read = input.read(&mut buffer).await.map_err(|error| {
                    MythraError::Storage(format!(
                        "falha ao ler segmento HLS '{}': {error}",
                        path.display()
                    ))
                })?;
                if read == 0 {
                    break;
                }
                output.write_all(&buffer[..read]).await.map_err(|error| {
                    MythraError::Storage(format!("falha ao concatenar segmento HLS: {error}"))
                })?;
            }
        }
        output.flush().await.map_err(|error| {
            MythraError::Storage(format!("falha ao finalizar vídeo HLS concatenado: {error}"))
        })?;
        drop(output);
        let metadata = tokio::fs::metadata(&output_path).await.map_err(|error| {
            MythraError::Storage(format!(
                "vídeo HLS concatenado indisponível '{}': {error}",
                output_path.display()
            ))
        })?;
        if metadata.len() == 0 {
            return Err(MythraError::InvalidResponse(
                "vídeo HLS concatenado resultou vazio".to_owned(),
            ));
        }
        let total_bytes = metadata.len() as i64;
        tracker.record.total_bytes = total_bytes;
        tracker.record.downloaded_bytes = total_bytes;
        Ok((output_path, total_bytes))
    }

    async fn download_manga(
        &self,
        tracker: &mut ProgressTracker<'_>,
        cancel: &AtomicBool,
    ) -> Result<(PathBuf, i64)> {
        let record = tracker.record.clone();
        let pages = record.metadata.pages.clone();
        if pages.is_empty() {
            return Err(MythraError::InvalidInput(
                "download de mangá requer a lista de páginas do capítulo".to_owned(),
            ));
        }
        let chapter_label = record
            .metadata
            .chapter_title
            .clone()
            .or_else(|| record.metadata.unit_id.clone())
            .unwrap_or_else(|| "capitulo".to_owned());
        let title_slug = sanitize_filename(&record.title, "manga");
        let chapter_slug = sanitize_filename(&chapter_label, "capitulo");
        let base_dir = self.base_dir();
        let parent = base_dir.join("manga").join(&title_slug);
        let chapter_dir = parent.join(&chapter_slug);
        tokio::fs::create_dir_all(&chapter_dir)
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível criar '{}': {error}",
                    chapter_dir.display()
                ))
            })?;
        let mut total_bytes = 0i64;
        let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(pages.len());
        for (index, page) in pages.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                return Err(MythraError::InvalidInput("download cancelado".to_owned()));
            }
            let url = Url::parse(page.url.trim()).map_err(|error| {
                MythraError::InvalidInput(format!("URL de página {} inválida: {error}", index + 1))
            })?;
            if !matches!(url.scheme(), "http" | "https") {
                return Err(MythraError::InvalidInput(
                    "páginas de mangá aceitam apenas URLs http/https".to_owned(),
                ));
            }
            let mut merged_headers = record.metadata.headers.clone();
            for (name, value) in &page.headers {
                merged_headers.insert(name.clone(), value.clone());
            }
            let headers = apply_default_headers(&merged_headers, &url);
            let (bytes, content_type) = self
                .fetch_bytes_with_retry(
                    &url,
                    &headers,
                    cancel,
                    &format!("página {} do mangá", index + 1),
                )
                .await?;
            if bytes.is_empty() {
                return Err(MythraError::InvalidResponse(format!(
                    "página {} do mangá retornou vazia",
                    index + 1
                )));
            }
            let extension = content_type
                .as_deref()
                .map(|value| extension_from_content_type(Some(value), ""))
                .filter(|value| !value.is_empty())
                .or_else(|| extension_from_url(url.as_str()))
                .unwrap_or_else(|| "jpg".to_owned());
            let file_name = format!("{:03}.{}", index + 1, extension);
            tokio::fs::write(chapter_dir.join(&file_name), &bytes)
                .await
                .map_err(|error| {
                    MythraError::Storage(format!(
                        "falha ao gravar página {} do mangá: {error}",
                        index + 1
                    ))
                })?;
            total_bytes += bytes.len() as i64;
            entries.push((file_name, bytes));
            tracker.record.total_bytes = pages.len() as i64;
            tracker.record.downloaded_bytes = (index + 1) as i64;
            tracker.flush(true).await?;
        }
        let cbz_path = parent.join(format!("{chapter_slug}.cbz"));
        let cbz_bytes = build_store_zip(&entries)?;
        tokio::fs::write(&cbz_path, &cbz_bytes)
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível escrever CBZ '{}': {error}",
                    cbz_path.display()
                ))
            })?;
        let metadata = tokio::fs::metadata(&cbz_path).await.map_err(|error| {
            MythraError::Storage(format!(
                "CBZ final indisponível '{}': {error}",
                cbz_path.display()
            ))
        })?;
        if metadata.len() == 0 {
            return Err(MythraError::InvalidResponse(
                "CBZ do mangá resultou vazio".to_owned(),
            ));
        }
        tracker.record.total_bytes = total_bytes.max(metadata.len() as i64);
        tracker.record.downloaded_bytes = tracker.record.total_bytes;
        Ok((cbz_path, tracker.record.total_bytes))
    }

    async fn fetch_text(
        &self,
        url: &Url,
        headers: &HashMap<String, String>,
    ) -> Result<(Url, String)> {
        let mut attempts: u32 = 0;
        let mut last_error: Option<MythraError> = None;
        loop {
            if attempts >= 5 {
                return Err(last_error.unwrap_or_else(|| {
                    MythraError::Upstream("falha ao carregar playlist HLS".to_owned())
                }));
            }
            attempts += 1;
            let mut request = self.client.get(url.clone());
            for (name, value) in headers {
                request = request.header(name.as_str(), value.as_str());
            }
            request = request.header(ACCEPT, "*/*");
            let response = match tokio::time::timeout(CHUNK_TIMEOUT, request.send()).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => {
                    last_error = Some(MythraError::Upstream(format!(
                        "falha ao carregar playlist HLS: {error}"
                    )));
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
                Err(_) => {
                    last_error = Some(MythraError::Upstream(format!(
                        "timeout de {}s ao aguardar playlist HLS",
                        CHUNK_TIMEOUT.as_secs()
                    )));
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
            };
            let status = response.status();
            let final_url = response.url().clone();
            if !status.is_success() {
                let retryable = is_retryable_status(status);
                last_error = Some(MythraError::UpstreamStatus {
                    provider: "hls".to_owned(),
                    status: status.as_u16(),
                    message: "playlist HLS recusada".to_owned(),
                });
                if retryable {
                    tokio::time::sleep(retry_delay(attempts - 1)).await;
                    continue;
                }
                return Err(last_error.unwrap());
            }
            let mut bytes = Vec::new();
            let mut stream = response.bytes_stream();
            let mut failure: Option<String> = None;
            loop {
                match tokio::time::timeout(CHUNK_TIMEOUT, stream.next()).await {
                    Ok(Some(Ok(chunk))) => {
                        if bytes.len().saturating_add(chunk.len()) > MAX_PLAYLIST_BYTES {
                            return Err(MythraError::InvalidResponse(
                                "playlist HLS excede o limite de 4 MiB".to_owned(),
                            ));
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    Ok(Some(Err(error))) => {
                        failure = Some(format!("falha ao ler playlist HLS: {error}"));
                        break;
                    }
                    Ok(None) => break,
                    Err(_) => {
                        failure = Some("timeout ao ler playlist HLS".to_owned());
                        break;
                    }
                }
            }
            if let Some(message) = failure {
                last_error = Some(MythraError::Upstream(message));
                tokio::time::sleep(retry_delay(attempts - 1)).await;
                continue;
            }
            return Ok((final_url, String::from_utf8_lossy(&bytes).into_owned()));
        }
    }
}

fn infer_download_engine(
    media_type: &str,
    source_url: &str,
    metadata: &DownloadMetadata,
    source_kind: &str,
) -> DownloadEngine {
    match source_kind {
        "hls" => DownloadEngine::Hls,
        "manga" => DownloadEngine::Manga,
        "magnet" | "torrent" => DownloadEngine::Torrent,
        _ if media_type == "manga" || media_type == "manhwa" || !metadata.pages.is_empty() => {
            DownloadEngine::Manga
        }
        _ if source_url
            .to_ascii_lowercase()
            .split(['?', '#'])
            .next()
            .is_some_and(|path| path.ends_with(".m3u8")) =>
        {
            DownloadEngine::Hls
        }
        _ => DownloadEngine::Http,
    }
}

fn effective_source_kind(
    media_type: &str,
    source_url: &str,
    metadata: &DownloadMetadata,
) -> Result<String> {
    if let Some(kind) = metadata.source_kind.as_deref() {
        return match kind {
            "file" | "manga" | "hls" | "embed" | "magnet" => Ok(kind.to_owned()),
            other => Err(MythraError::InvalidInput(format!(
                "source_kind desconhecido '{other}'; use file, manga, hls, embed ou magnet"
            ))),
        };
    }
    if !metadata.pages.is_empty() && (media_type == "manga" || media_type == "manhwa") {
        return Ok("manga".to_owned());
    }
    let lower = source_url.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        return Ok("magnet".to_owned());
    }
    let path = lower.split(['?', '#']).next().unwrap_or(lower.as_str());
    if path.ends_with(".m3u8") {
        return Ok("hls".to_owned());
    }
    Ok("file".to_owned())
}

struct ProgressTracker<'a> {
    storage: &'a dyn StorageRepository,
    record: DownloadRecord,
    last_flush_at: Instant,
    last_flush_bytes: i64,
}

impl<'a> ProgressTracker<'a> {
    fn new(storage: &'a dyn StorageRepository, record: DownloadRecord) -> Self {
        let last_flush_bytes = record.downloaded_bytes;
        Self {
            storage,
            record,
            last_flush_at: Instant::now(),
            last_flush_bytes,
        }
    }

    async fn flush(&mut self, force: bool) -> Result<()> {
        let changed = (self.record.downloaded_bytes - self.last_flush_bytes).abs();
        if !force
            && changed < PROGRESS_FLUSH_BYTES
            && self.last_flush_at.elapsed() < PROGRESS_FLUSH_INTERVAL
        {
            return Ok(());
        }
        self.storage.update_download(&self.record).await?;
        self.last_flush_at = Instant::now();
        self.last_flush_bytes = self.record.downloaded_bytes;
        Ok(())
    }
}

/// Seleciona a variante de maior `BANDWIDTH` de uma master playlist HLS.
fn select_hls_variant(playlist: &str) -> Option<String> {
    let mut best: Option<(u64, String)> = None;
    let mut pending_bandwidth: Option<u64> = None;
    for raw_line in playlist.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-STREAM-INF") {
            let bandwidth = line
                .split(':')
                .nth(1)?
                .split(',')
                .filter_map(|attribute| attribute.split_once('='))
                .find(|(key, _)| key.trim().eq_ignore_ascii_case("BANDWIDTH"))
                .and_then(|(_, value)| value.trim().parse::<u64>().ok())
                .unwrap_or(0);
            pending_bandwidth = Some(bandwidth);
        } else if line.starts_with('#') {
            continue;
        } else if let Some(bandwidth) = pending_bandwidth.take() {
            if best
                .as_ref()
                .is_none_or(|(current, _)| bandwidth >= *current)
            {
                best = Some((bandwidth, line.to_owned()));
            }
        }
    }
    best.map(|(_, line)| line)
}

/// Extrai as URIs de segmentos de uma playlist de mídia HLS.
fn parse_hls_segments(playlist: &str) -> Vec<String> {
    playlist
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Gera um ZIP sem compressão (método `store`), suficiente para CBZ.
fn build_store_zip(entries: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut output: Vec<u8> = Vec::new();
    let mut central_directory: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let offset = u32::try_from(output.len()).map_err(|_| {
            MythraError::Storage("CBZ grande demais para ZIP de 32 bits".to_owned())
        })?;
        let name_bytes = name.as_bytes();
        let crc = crc32(data);
        let size = u32::try_from(data.len())
            .map_err(|_| MythraError::Storage("imagem grande demais para CBZ".to_owned()))?;
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| MythraError::Storage("nome de arquivo CBZ inválido".to_owned()))?;
        // Local file header.
        output.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        output.extend_from_slice(&20u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes()); // store
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(&crc.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&size.to_le_bytes());
        output.extend_from_slice(&name_len.to_le_bytes());
        output.extend_from_slice(&0u16.to_le_bytes());
        output.extend_from_slice(name_bytes);
        output.extend_from_slice(data);
        // Central directory entry.
        central_directory.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central_directory.extend_from_slice(&20u16.to_le_bytes());
        central_directory.extend_from_slice(&20u16.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&crc.to_le_bytes());
        central_directory.extend_from_slice(&size.to_le_bytes());
        central_directory.extend_from_slice(&size.to_le_bytes());
        central_directory.extend_from_slice(&name_len.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&0u16.to_le_bytes());
        central_directory.extend_from_slice(&0u32.to_le_bytes());
        central_directory.extend_from_slice(&offset.to_le_bytes());
        central_directory.extend_from_slice(name_bytes);
    }
    let central_offset = u32::try_from(output.len())
        .map_err(|_| MythraError::Storage("CBZ grande demais para ZIP de 32 bits".to_owned()))?;
    let central_size = u32::try_from(central_directory.len())
        .map_err(|_| MythraError::Storage("diretório central do CBZ grande demais".to_owned()))?;
    let entries_count = u16::try_from(entries.len())
        .map_err(|_| MythraError::Storage("CBZ com páginas demais".to_owned()))?;
    output.extend_from_slice(&central_directory);
    output.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    output.extend_from_slice(&entries_count.to_le_bytes());
    output.extend_from_slice(&entries_count.to_le_bytes());
    output.extend_from_slice(&central_size.to_le_bytes());
    output.extend_from_slice(&central_offset.to_le_bytes());
    output.extend_from_slice(&0u16.to_le_bytes());
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn resumes_partial_download_with_range_and_saves_real_file() {
        const FULL: &[u8] = b"0123456789ABCDEFGHIJ";
        #[derive(Clone, Default)]
        struct ResumeState {
            ranges: Arc<Mutex<Vec<Option<String>>>>,
        }
        let state = ResumeState::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server_state = state.clone();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut request_bytes = Vec::new();
                let mut buffer = [0u8; 2048];
                loop {
                    let read = socket.read(&mut buffer).await.unwrap_or(0);
                    if read == 0 {
                        break;
                    }
                    request_bytes.extend_from_slice(&buffer[..read]);
                    if request_bytes.windows(4).any(|window| window == b"\r\n\r\n") {
                        break;
                    }
                }
                let request = String::from_utf8_lossy(&request_bytes);
                let range = request.lines().find_map(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower
                        .strip_prefix("range:")
                        .map(|value| value.trim().to_owned())
                });
                server_state.ranges.lock().unwrap().push(range.clone());
                if let Some(raw_range) = range {
                    let offset = raw_range
                        .trim_start_matches("bytes=")
                        .trim_end_matches('-')
                        .parse::<usize>()
                        .unwrap_or(0);
                    let rest = &FULL[offset.min(FULL.len())..];
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                        rest.len(),
                        offset,
                        FULL.len() - 1,
                        FULL.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(rest).await;
                } else {
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        FULL.len()
                    );
                    let _ = socket.write_all(header.as_bytes()).await;
                    let _ = socket.write_all(&FULL[..10]).await;
                }
                let _ = socket.shutdown().await;
            }
        });
        let directory = tempfile::tempdir().unwrap();
        let storage = crate::storage::SqliteStorage::open(directory.path().join("dl.db"))
            .await
            .unwrap();
        let storage: Arc<dyn StorageRepository> = Arc::new(storage);
        let client = Client::builder().no_proxy().build().unwrap();
        let manager = Arc::new(DownloadManager::new(
            Arc::clone(&storage),
            client,
            directory.path().join("downloads"),
        ));
        let record = manager
            .enqueue(CreateDownloadRequest {
                title: "Resume Test".to_owned(),
                media_type: "movie".to_owned(),
                source_url: format!("http://{address}/video.mp4"),
                source_kind: Some("file".to_owned()),
                ..Default::default()
            })
            .await
            .unwrap();
        let mut finished = record.clone();
        for _ in 0..120 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            if let Some(current) = storage.get_download(&record.id).await.unwrap() {
                finished = current;
                if finished.status == DownloadStatus::Completed
                    || finished.status == DownloadStatus::Failed
                {
                    break;
                }
            }
        }
        assert_eq!(
            finished.status,
            DownloadStatus::Completed,
            "download deveria retomar após corte: {finished:?}"
        );
        let file_path = finished.file_path.expect("caminho final");
        let bytes = tokio::fs::read(&file_path).await.unwrap();
        assert_eq!(bytes, FULL);
        let ranges = state.ranges.lock().unwrap().clone();
        assert_eq!(
            ranges.len(),
            2,
            "deve fazer primeira tentativa + Range: {ranges:?}"
        );
        assert_eq!(ranges[0], None);
        assert_eq!(ranges[1].as_deref(), Some("bytes=10-"));
        server.abort();
    }

    #[test]
    fn sanitizes_names_and_infers_kinds() {
        assert_eq!(
            sanitize_filename("Meu Livro: Vol. 1", "x"),
            "Meu_Livro_Vol._1"
        );
        assert_eq!(sanitize_filename("///", "fallback"), "fallback");
        let metadata = DownloadMetadata::default();
        assert_eq!(
            effective_source_kind("book", "https://example.com/a.pdf", &metadata).unwrap(),
            "file"
        );
        assert_eq!(
            infer_download_engine("book", "https://example.com/a.pdf", &metadata, "file"),
            DownloadEngine::Http
        );
        assert_eq!(
            infer_download_engine(
                "movie",
                "https://example.com/master.m3u8?x=1",
                &metadata,
                "hls"
            ),
            DownloadEngine::Hls
        );
        assert_eq!(
            infer_download_engine("manga", "https://example.com/page.jpg", &metadata, "manga"),
            DownloadEngine::Manga
        );
        assert_eq!(
            DownloadEngine::parse("torrent"),
            Some(DownloadEngine::Torrent)
        );
        assert_eq!(
            effective_source_kind("movie", "https://example.com/master.m3u8?x=1", &metadata)
                .unwrap(),
            "hls"
        );
        assert_eq!(
            effective_source_kind("movie", "magnet:?xt=urn:btih:abc", &metadata).unwrap(),
            "magnet"
        );
    }

    #[test]
    fn parses_hls_master_and_segments() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=800000\nlow.m3u8\n#EXT-X-STREAM-INF:BANDWIDTH=1800000\nhigh.m3u8\n";
        assert_eq!(select_hls_variant(master).as_deref(), Some("high.m3u8"));
        let media = "#EXTM3U\n#EXTINF:4.0,\nseg1.ts\n#EXTINF:4.0,\nseg2.ts\n#EXT-X-ENDLIST\n";
        assert_eq!(parse_hls_segments(media), vec!["seg1.ts", "seg2.ts"]);
    }

    #[test]
    fn builds_valid_store_zip_with_crc() {
        let bytes = build_store_zip(&[("001.jpg".to_owned(), vec![1, 2, 3, 4])]).unwrap();
        assert_eq!(&bytes[..4], &[0x50, 0x4b, 0x03, 0x04]);
        assert_eq!(crc32(&[1, 2, 3, 4]), 0xB63C_FBCD);
        assert!(bytes
            .windows(4)
            .any(|window| window == [0x50, 0x4b, 0x05, 0x06]));
    }
}
