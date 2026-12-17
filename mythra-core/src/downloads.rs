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
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::error::{MythraError, Result};
use crate::models::now_rfc3339;
use crate::storage::StorageRepository;
use crate::BROWSER_USER_AGENT;

const PROGRESS_FLUSH_BYTES: i64 = 128 * 1024;
const PROGRESS_FLUSH_INTERVAL: Duration = Duration::from_millis(400);
const MAX_PLAYLIST_BYTES: usize = 4 * 1024 * 1024;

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
    base_dir: PathBuf,
    active: Mutex<HashMap<String, TaskHandle>>,
}

impl DownloadManager {
    pub fn new(storage: Arc<dyn StorageRepository>, client: Client, base_dir: PathBuf) -> Self {
        Self {
            storage,
            client,
            base_dir,
            active: Mutex::new(HashMap::new()),
        }
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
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
        let path = PathBuf::from(file_path);
        let Ok(base) = tokio::fs::canonicalize(&self.base_dir).await else {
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
        if !candidate.starts_with(&base) && !path.starts_with(&self.base_dir) {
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
                let mut finished = tracker.record.clone();
                finished.file_path = Some(file_path.to_string_lossy().to_string());
                finished.total_bytes = total_bytes.max(finished.downloaded_bytes);
                if finished.total_bytes <= 0 {
                    finished.total_bytes = finished.downloaded_bytes;
                }
                finished.downloaded_bytes = finished.total_bytes;
                finished.status = DownloadStatus::Completed;
                finished.error = None;
                if let Err(error) = self.update_record(&finished).await {
                    tracing::warn!(download = %id, %error, "falha ao concluir download");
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
        let dir = self.base_dir.join(sub_dir);
        tokio::fs::create_dir_all(&dir).await.map_err(|error| {
            MythraError::Storage(format!(
                "não foi possível criar '{}': {error}",
                dir.display()
            ))
        })?;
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
        let initial_final_path = build_final_path(&default_ext);
        let initial_part_path = PathBuf::from(format!("{}.part", initial_final_path.display()));
        let existing = tokio::fs::metadata(&initial_part_path)
            .await
            .map(|metadata| metadata.len() as i64)
            .unwrap_or(0);
        let offset = existing.max(0);

        let mut request = self.client.get(url.clone());
        for (name, value) in &headers {
            request = request.header(name.as_str(), value.as_str());
        }
        if offset > 0 {
            request = request.header(RANGE, format!("bytes={offset}-"));
        }
        let response = request.send().await.map_err(|error| {
            MythraError::Upstream(format!("falha ao iniciar download: {error}"))
        })?;
        let status = response.status();
        if status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && offset > 0 {
            let _ = tokio::fs::remove_file(&initial_part_path).await;
            return Err(MythraError::Upstream(
                "servidor recusou a retomada (Range); remova o download e tente novamente"
                    .to_owned(),
            ));
        }
        if !status.is_success() {
            return Err(MythraError::UpstreamStatus {
                provider: "download".to_owned(),
                status: status.as_u16(),
                message: format!("download recusado para '{}'", record.source_url),
            });
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let content_disposition = response
            .headers()
            .get("content-disposition")
            .and_then(|value| value.to_str().ok());
        let resolved_extension =
            if let Some(name) = content_disposition.and_then(filename_from_content_disposition) {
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
        let final_path = if custom_name.is_some() {
            initial_final_path
        } else {
            build_final_path(resolved_extension.as_deref().unwrap_or(&default_ext))
        };
        let part_path = PathBuf::from(format!("{}.part", final_path.display()));
        if part_path != initial_part_path
            && tokio::fs::try_exists(&initial_part_path)
                .await
                .unwrap_or(false)
        {
            let _ = tokio::fs::remove_file(&final_path).await;
            let _ = tokio::fs::rename(&initial_part_path, &part_path).await;
        }
        let resume_append = status == reqwest::StatusCode::PARTIAL_CONTENT && offset > 0;
        let effective_offset = if resume_append { offset } else { 0 };
        let content_length = response.content_length().unwrap_or(0) as i64;
        let total = response
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(parse_content_range_total)
            .unwrap_or(effective_offset + content_length);

        tracker.record.total_bytes = total;
        tracker.record.downloaded_bytes = effective_offset;
        tracker.record.file_path = Some(final_path.to_string_lossy().to_string());
        tracker.flush(true).await?;

        let mut file = if resume_append {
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
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            if cancel.load(Ordering::SeqCst) {
                let _ = file.flush().await;
                return Err(MythraError::InvalidInput("download cancelado".to_owned()));
            }
            let chunk = chunk.map_err(|error| {
                MythraError::Upstream(format!("falha no stream de download: {error}"))
            })?;
            file.write_all(&chunk).await.map_err(|error| {
                MythraError::Storage(format!("falha ao gravar arquivo de download: {error}"))
            })?;
            downloaded += chunk.len() as i64;
            tracker.record.downloaded_bytes = downloaded;
            if total <= 0 || downloaded > total {
                tracker.record.total_bytes = downloaded;
            }
            tracker.flush(false).await?;
        }
        file.flush().await.map_err(|error| {
            MythraError::Storage(format!("falha ao finalizar arquivo de download: {error}"))
        })?;
        drop(file);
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
        Ok((final_path, downloaded))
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
        let dir = self.base_dir.join("hls").join(format!(
            "{}-{}",
            sanitize_filename(&record.title, "video"),
            short_id(&record.id)
        ));
        tokio::fs::create_dir_all(&dir).await.map_err(|error| {
            MythraError::Storage(format!(
                "não foi possível criar '{}': {error}",
                dir.display()
            ))
        })?;
        let mut local_playlist =
            String::from("#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:10\n");
        let mut total_bytes = 0i64;
        let mut expected_total = 0i64;
        let segment_total = segments.len();
        for (index, segment) in segments.iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                return Err(MythraError::InvalidInput("download cancelado".to_owned()));
            }
            let segment_url = media_url.join(segment).map_err(|error| {
                MythraError::InvalidResponse(format!("segmento HLS inválido: {error}"))
            })?;
            let mut request = self.client.get(segment_url.clone());
            let segment_headers = apply_default_headers(&headers, &segment_url);
            for (name, value) in &segment_headers {
                request = request.header(name.as_str(), value.as_str());
            }
            let response = request.send().await.map_err(|error| {
                MythraError::Upstream(format!("falha ao baixar segmento HLS: {error}"))
            })?;
            if !response.status().is_success() {
                return Err(MythraError::UpstreamStatus {
                    provider: "hls".to_owned(),
                    status: response.status().as_u16(),
                    message: format!("segmento HLS {} recusado", index + 1),
                });
            }
            expected_total += response.content_length().unwrap_or(0) as i64;
            let extension =
                extension_from_url(segment_url.as_str()).unwrap_or_else(|| "ts".to_owned());
            let file_name = format!("{:04}.{}", index + 1, extension);
            let path = dir.join(&file_name);
            let mut file = tokio::fs::File::create(&path).await.map_err(|error| {
                MythraError::Storage(format!(
                    "falha ao criar segmento '{}': {error}",
                    path.display()
                ))
            })?;
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                if cancel.load(Ordering::SeqCst) {
                    return Err(MythraError::InvalidInput("download cancelado".to_owned()));
                }
                let chunk = chunk.map_err(|error| {
                    MythraError::Upstream(format!("falha no segmento HLS: {error}"))
                })?;
                file.write_all(&chunk).await.map_err(|error| {
                    MythraError::Storage(format!("falha ao gravar segmento HLS: {error}"))
                })?;
                total_bytes += chunk.len() as i64;
                tracker.record.total_bytes = expected_total.max(total_bytes);
                tracker.record.downloaded_bytes = total_bytes;
                tracker.flush(false).await?;
            }
            file.flush().await.map_err(|error| {
                MythraError::Storage(format!("falha ao finalizar segmento HLS: {error}"))
            })?;
            local_playlist.push_str(&format!("#EXTINF:10,\n{file_name}\n"));
        }
        local_playlist.push_str("#EXT-X-ENDLIST\n");
        let playlist_path = dir.join("index.m3u8");
        tokio::fs::write(&playlist_path, local_playlist.as_bytes())
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível escrever playlist local '{}': {error}",
                    playlist_path.display()
                ))
            })?;
        tracker.record.total_bytes = total_bytes.max(segment_total as i64);
        tracker.record.downloaded_bytes = total_bytes;
        Ok((playlist_path, total_bytes.max(1)))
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
        let parent = self.base_dir.join("manga").join(&title_slug);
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
            let mut request = self.client.get(url.clone());
            for (name, value) in &headers {
                request = request.header(name.as_str(), value.as_str());
            }
            let response = request.send().await.map_err(|error| {
                MythraError::Upstream(format!(
                    "falha ao baixar página {} do mangá: {error}",
                    index + 1
                ))
            })?;
            if !response.status().is_success() {
                return Err(MythraError::UpstreamStatus {
                    provider: "manga".to_owned(),
                    status: response.status().as_u16(),
                    message: format!("página {} recusada", index + 1),
                });
            }
            let content_type = response
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let extension = content_type
                .as_deref()
                .map(|value| extension_from_content_type(Some(value), ""))
                .filter(|value| !value.is_empty())
                .or_else(|| extension_from_url(url.as_str()))
                .unwrap_or_else(|| "jpg".to_owned());
            let bytes = response.bytes().await.map_err(|error| {
                MythraError::Upstream(format!(
                    "falha ao ler página {} do mangá: {error}",
                    index + 1
                ))
            })?;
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
            entries.push((file_name, bytes.to_vec()));
            tracker.record.total_bytes = pages.len() as i64;
            tracker.record.downloaded_bytes = (index + 1) as i64;
            tracker.flush(true).await?;
        }
        let cbz_path = parent.join(format!("{chapter_slug}.cbz"));
        let cbz_bytes = build_store_zip(&entries)?;
        tokio::fs::write(&cbz_path, cbz_bytes)
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível escrever CBZ '{}': {error}",
                    cbz_path.display()
                ))
            })?;
        tracker.record.total_bytes = total_bytes.max(pages.len() as i64);
        tracker.record.downloaded_bytes = tracker.record.total_bytes;
        Ok((cbz_path, tracker.record.total_bytes))
    }

    async fn fetch_text(
        &self,
        url: &Url,
        headers: &HashMap<String, String>,
    ) -> Result<(Url, String)> {
        let mut request = self
            .client
            .get(url.clone())
            .timeout(Duration::from_secs(30));
        for (name, value) in headers {
            request = request.header(name.as_str(), value.as_str());
        }
        request = request.header(ACCEPT, "*/*");
        let response = request.send().await.map_err(|error| {
            MythraError::Upstream(format!("falha ao carregar playlist HLS: {error}"))
        })?;
        let status = response.status();
        let final_url = response.url().clone();
        if !status.is_success() {
            return Err(MythraError::UpstreamStatus {
                provider: "hls".to_owned(),
                status: status.as_u16(),
                message: "playlist HLS recusada".to_owned(),
            });
        }
        let bytes = response.bytes().await.map_err(|error| {
            MythraError::Upstream(format!("falha ao ler playlist HLS: {error}"))
        })?;
        if bytes.len() > MAX_PLAYLIST_BYTES {
            return Err(MythraError::InvalidResponse(
                "playlist HLS excede o limite de 4 MiB".to_owned(),
            ));
        }
        Ok((final_url, String::from_utf8_lossy(&bytes).into_owned()))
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
