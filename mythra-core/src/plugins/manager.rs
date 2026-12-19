//! Gerenciador persistente de plugins externos.
//!
//! Os manifestos ficam em `./plugins/{id}.json` (diretório configurável). O
//! estado `enabled` é persistido em um arquivo auxiliar oculto
//! `./plugins/.state.json`, mantendo os arquivos de manifesto puramente
//! declarativos. O [`PluginManager`] compartilha o [`ProviderRegistry`] com o
//! servidor através de um `RwLock`, permitindo instalar, ativar, desativar e
//! remover provedores em tempo de execução sem reiniciar o processo.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State as AxumState};
use axum::http::HeaderMap;
use futures_util::StreamExt;
use reqwest::header::ACCEPT;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use super::manifest::{
    default_extractor_for_action, validate_plugin_id, EndpointSpec, ExtractorRule, HttpMethod,
    MirrorConfig, MirrorMode, PluginAction, PluginCapability, PluginManifest, SingleEndpointSpec,
    ValidationStatus,
};
use super::runtime::DynamicPluginProvider;
use crate::error::{MythraError, Result};
use crate::models::{now_rfc3339, MediaItem, MediaType};
use crate::proxy::hls_proxy::{proxy_handler, ProxyQuery, ProxyState};
use crate::registry::ProviderRegistry;
use crate::storage::{StorageRepository, StoredPluginMirror};
use crate::traits::{DirectUnitContext, MetadataProvider, ReadingProvider, VideoProvider};

const STATE_FILE_NAME: &str = ".state.json";
const MAX_REMOTE_MANIFEST_BYTES: usize = 256 * 1024;
const INSTALLER_TIMEOUT_SECS: u64 = 20;
/// Revisão da migração que reconcilia o estado persistido dos espelhos com os
/// manifestos oficiais (`niche-*`). Ao carregar uma revisão antiga, o estado
/// do SQLite/JSON dos espelhos oficiais é resetado para os valores canônicos
/// do manifesto (ex.: provedores `enabled: false` não ficam presos em ON).
const CURRENT_MIRROR_STATE_REVISION: u32 = 6;
const VALIDATION_TIMEOUT_SECS: u64 = 15;
const VALIDATION_RETRY_DELAY_MS: u64 = 500;

/// Resumo público de um plugin instalado, retornado por `GET /api/plugins`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub capabilities: Vec<PluginCapability>,
    pub enabled: bool,
    /// Tipos de mídia suportados pelo plugin (para o formulário de espelhos).
    #[serde(default)]
    pub media_types: Vec<MediaType>,
    /// Lista completa de sub-provedores/espelhos com estado individual.
    #[serde(default)]
    pub mirrors: Vec<MirrorConfig>,
}

/// Relatório de uma validação real de espelho/sub-provedor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorValidationReport {
    pub plugin_id: String,
    pub mirror_id: String,
    pub name: String,
    pub validation_status: ValidationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_validated_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub streams_found: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages_found: Option<usize>,
}

/// Entrada para adicionar um espelho customizado (`POST /mirrors`).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct AddMirrorInput {
    #[serde(default)]
    pub id: Option<String>,
    pub name: String,
    #[serde(default)]
    pub url_template: Option<String>,
    #[serde(default)]
    pub stream_url_template: Option<String>,
    #[serde(default)]
    pub media_types: Vec<MediaType>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub action: Option<PluginAction>,
    #[serde(default)]
    pub extractor: Option<ExtractorRule>,
    #[serde(default)]
    pub mode: Option<MirrorMode>,
    #[serde(default)]
    pub allow_unsandboxed: Option<bool>,
}

/// Entrada para editar um espelho (`PATCH /mirrors/{id}`).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct UpdateMirrorInput {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub url_template: Option<String>,
    #[serde(default)]
    pub stream_url_template: Option<String>,
    #[serde(default)]
    pub headers: Option<HashMap<String, String>>,
    #[serde(default)]
    pub media_types: Option<Vec<MediaType>>,
    #[serde(default)]
    pub mode: Option<MirrorMode>,
    #[serde(default)]
    pub allow_unsandboxed: Option<bool>,
}

/// Resultado de uma etapa do diagnóstico de um plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDiagnosticStep {
    /// `search`, `details`, `episodes`, `streams`, `chapters`, `pages` ou `proxy`.
    pub stage: String,
    pub ok: bool,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<usize>,
}

/// Diagnóstico completo de um plugin, mostrando cada etapa executada e a
/// primeira que falhou (com status HTTP/seletor vazio quando disponível).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginDiagnosis {
    pub plugin_id: String,
    pub name: String,
    pub enabled: bool,
    pub capabilities: Vec<PluginCapability>,
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<MediaType>,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub steps: Vec<PluginDiagnosticStep>,
}

fn diagnostic_step(
    stage: &str,
    ok: bool,
    message: impl Into<String>,
    http_status: Option<u16>,
    count: Option<usize>,
) -> PluginDiagnosticStep {
    PluginDiagnosticStep {
        stage: stage.to_owned(),
        ok,
        message: message.into(),
        http_status,
        count,
    }
}

fn error_http_status(error: &MythraError) -> Option<u16> {
    match error {
        MythraError::UpstreamStatus { status, .. } => Some(*status),
        _ => None,
    }
}

#[derive(Debug, Clone)]
struct InstalledPlugin {
    manifest: PluginManifest,
    enabled: bool,
}

impl InstalledPlugin {
    fn info(&self) -> InstalledPluginInfo {
        InstalledPluginInfo {
            id: self.manifest.id.clone(),
            name: self.manifest.name.clone(),
            version: self.manifest.version.clone(),
            author: self.manifest.author.clone(),
            description: self.manifest.description.clone(),
            capabilities: self.manifest.capabilities.clone(),
            enabled: self.enabled,
            media_types: self.manifest.media_types.clone(),
            mirrors: self.manifest.mirrors.clone(),
        }
    }
}

/// Estado persistido em `.state.json`: IDs de plugins desativados e a revisão
/// da última migração aplicada aos espelhos dos manifestos oficiais.
#[derive(Debug, Default, Serialize, Deserialize)]
struct PluginStateFile {
    #[serde(default)]
    disabled: BTreeSet<String>,
    #[serde(default)]
    mirror_state_revision: u32,
    /// Espelhos excluídos manualmente pelo usuário (`plugin_id -> mirror_ids`).
    /// Uma reconciliação futura do catálogo oficial não ressuscita esses IDs.
    #[serde(default)]
    deleted_mirrors: BTreeMap<String, BTreeSet<String>>,
    /// Overrides ON/OFF persistidos imediatamente também no `.state.json`.
    #[serde(default)]
    disabled_mirrors: BTreeMap<String, BTreeSet<String>>,
}

/// Gerencia o ciclo de vida dos plugins externos e sua presença no registro.
pub struct PluginManager {
    directory: PathBuf,
    registry: Arc<RwLock<ProviderRegistry>>,
    client: Client,
    storage: Option<Arc<dyn StorageRepository>>,
    installed: RwLock<HashMap<String, InstalledPlugin>>,
    deleted_mirrors: Mutex<BTreeMap<String, BTreeSet<String>>>,
    disabled_mirrors: Mutex<BTreeMap<String, BTreeSet<String>>>,
}

fn official_manifest_json(plugin_id: &str) -> Option<&'static str> {
    match plugin_id {
        "niche-anime" => Some(include_str!("../../plugins-catalog/niche-anime.json")),
        "niche-books-comics" => Some(include_str!(
            "../../plugins-catalog/niche-books-comics.json"
        )),
        "niche-manga-manhwa" => Some(include_str!(
            "../../plugins-catalog/niche-manga-manhwa.json"
        )),
        "niche-movies-series-br" => Some(include_str!(
            "../../plugins-catalog/niche-movies-series-br.json"
        )),
        "niche-movies-series-en" => Some(include_str!(
            "../../plugins-catalog/niche-movies-series-en.json"
        )),
        _ => None,
    }
}

fn official_manifest(plugin_id: &str) -> Option<PluginManifest> {
    let raw = official_manifest_json(plugin_id)?;
    let mut manifest = PluginManifest::from_json(raw).ok()?;
    manifest.materialize_legacy_mirrors();
    Some(manifest)
}

impl PluginManager {
    /// Cria o gerenciador sem persistência SQLite de espelhos (usado em testes
    /// isolados); os manifestos JSON continuam persistidos no diretório.
    pub async fn load(
        directory: impl AsRef<Path>,
        registry: Arc<RwLock<ProviderRegistry>>,
        client: Client,
    ) -> Result<Self> {
        Self::load_with_storage(directory, registry, client, None).await
    }

    /// Cria o gerenciador persistindo também o estado dos espelhos no SQLite.
    pub async fn load_with_storage(
        directory: impl AsRef<Path>,
        registry: Arc<RwLock<ProviderRegistry>>,
        client: Client,
        storage: Option<Arc<dyn StorageRepository>>,
    ) -> Result<Self> {
        let directory = directory.as_ref().to_path_buf();
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível criar o diretório de plugins '{}': {error}",
                    directory.display()
                ))
            })?;

        let state_file = read_plugin_state(&directory).await;
        let disabled = state_file.disabled;
        let reset_official_mirror_state =
            state_file.mirror_state_revision < CURRENT_MIRROR_STATE_REVISION;
        let deleted_mirrors = state_file.deleted_mirrors;
        let disabled_mirrors = state_file.disabled_mirrors;

        let manager = Self {
            directory,
            registry,
            client,
            storage,
            installed: RwLock::new(HashMap::new()),
            deleted_mirrors: Mutex::new(deleted_mirrors),
            disabled_mirrors: Mutex::new(disabled_mirrors),
        };

        let mut paths = collect_manifest_paths(&manager.directory).await?;
        paths.sort();

        let mut loaded: HashMap<String, InstalledPlugin> = HashMap::new();
        for path in paths {
            let file_name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("<arquivo>")
                .to_owned();

            let raw = match tokio::fs::read_to_string(&path).await {
                Ok(raw) => raw,
                Err(error) => {
                    tracing::warn!(file = %file_name, %error, "não foi possível ler o arquivo de plugin; ignorando");
                    continue;
                }
            };

            let mut manifest = match PluginManifest::from_json(&raw) {
                Ok(manifest) => manifest,
                Err(error) => {
                    tracing::warn!(file = %file_name, %error, "manifesto de plugin inválido; ignorando");
                    continue;
                }
            };

            if loaded.contains_key(&manifest.id) {
                tracing::warn!(
                    file = %file_name,
                    plugin = %manifest.id,
                    "id de plugin duplicado no diretório; ignorando arquivo"
                );
                continue;
            }

            let materialized = manifest.materialize_legacy_mirrors();
            let mut persist_manifest = materialized;
            let plugin_id = manifest.id.clone();
            let migrate_official_mirrors =
                reset_official_mirror_state && plugin_id.starts_with("niche-");
            let deleted_for_plugin = manager
                .deleted_mirrors
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(&plugin_id)
                .cloned()
                .unwrap_or_default();
            if let Some(official) = official_manifest(&plugin_id) {
                if migrate_official_mirrors {
                    // Reset seletivo: o manifesto oficial embutido é a fonte
                    // canônica de ON/OFF/status/URLs; preserva apenas espelhos
                    // customizados do usuário e nunca ressuscita IDs em
                    // `deleted_mirrors`.
                    let custom_mirrors: Vec<MirrorConfig> = manifest
                        .mirrors
                        .iter()
                        .filter(|mirror| mirror.custom)
                        .cloned()
                        .collect();
                    let mut next = official;
                    next.mirrors
                        .retain(|mirror| !deleted_for_plugin.contains(&mirror.id));
                    for custom in custom_mirrors {
                        if !deleted_for_plugin.contains(&custom.id)
                            && next.mirrors.iter().all(|mirror| mirror.id != custom.id)
                        {
                            next.mirrors.push(custom);
                        }
                    }
                    manifest = next;
                    persist_manifest = true;
                } else {
                    // Reconciliação não destrutiva: aplica definições oficiais
                    // atualizadas sem descartar toggles/validação do usuário e
                    // sem reintroduzir espelhos explicitamente excluídos.
                    let previous_state: HashMap<
                        String,
                        (bool, ValidationStatus, Option<String>, Option<String>),
                    > = manifest
                        .mirrors
                        .iter()
                        .map(|mirror| {
                            (
                                mirror.id.clone(),
                                (
                                    mirror.enabled,
                                    mirror.validation_status,
                                    mirror.last_validated_at.clone(),
                                    mirror.last_error.clone(),
                                ),
                            )
                        })
                        .collect();
                    let before = manifest.mirrors.len();
                    manifest
                        .mirrors
                        .retain(|mirror| !deleted_for_plugin.contains(&mirror.id));
                    let mut changed = manifest.mirrors.len() != before;
                    for official_mirror in official.mirrors {
                        if deleted_for_plugin.contains(&official_mirror.id) {
                            continue;
                        }
                        let mut merged = official_mirror.clone();
                        if let Some((enabled, status, last_at, last_error)) =
                            previous_state.get(&official_mirror.id)
                        {
                            merged.enabled = *enabled;
                            merged.validation_status = *status;
                            merged.last_validated_at = last_at.clone();
                            merged.last_error = last_error.clone();
                        }
                        if let Some(existing) = manifest
                            .mirrors
                            .iter_mut()
                            .find(|mirror| mirror.id == official_mirror.id)
                        {
                            if *existing != merged {
                                *existing = merged;
                                changed = true;
                            }
                        } else {
                            manifest.mirrors.push(merged);
                            changed = true;
                        }
                    }
                    if changed {
                        persist_manifest = true;
                    }
                }
            } else {
                let before = manifest.mirrors.len();
                manifest
                    .mirrors
                    .retain(|mirror| !deleted_for_plugin.contains(&mirror.id));
                if manifest.mirrors.len() != before {
                    persist_manifest = true;
                }
            }

            if !migrate_official_mirrors {
                if let Some(storage) = &manager.storage {
                    match storage.list_plugin_mirrors(&manifest.id).await {
                        Ok(stored) if !stored.is_empty() => {
                            let mut changed = false;
                            for record in stored {
                                let mut config =
                                    serde_json::from_str::<MirrorConfig>(&record.config_json)
                                        .unwrap_or_else(|_| MirrorConfig {
                                            id: record.mirror_id.clone(),
                                            name: record.name.clone(),
                                            enabled: record.enabled,
                                            validation_status: ValidationStatus::Pending,
                                            last_validated_at: None,
                                            last_error: None,
                                            media_types: manifest.media_types.clone(),
                                            headers: HashMap::new(),
                                            action: None,
                                            url_template: None,
                                            stream_url_template: None,
                                            endpoints: HashMap::new(),
                                            custom: true,
                                            mode: MirrorMode::Auto,
                                            allow_unsandboxed: false,
                                            note: None,
                                        });
                                config.id = record.mirror_id.clone();
                                config.name = record.name.clone();
                                config.enabled = record.enabled;
                                config.validation_status = match record.validation_status.as_str() {
                                    "validated" => ValidationStatus::Validated,
                                    "failed" => ValidationStatus::Failed,
                                    _ => ValidationStatus::Pending,
                                };
                                config.last_validated_at = record.last_validated_at.clone();
                                config.last_error = record.last_error.clone();
                                if let Some(existing) = manifest
                                    .mirrors
                                    .iter_mut()
                                    .find(|mirror| mirror.id == record.mirror_id)
                                {
                                    // O manifesto atual é a fonte canônica para
                                    // URL, modo, endpoints e flags novas; do
                                    // SQLite aplicamos apenas o estado editável
                                    // (ON/OFF e validação).
                                    existing.enabled = config.enabled;
                                    existing.validation_status = config.validation_status;
                                    existing.last_validated_at = config.last_validated_at;
                                    existing.last_error = config.last_error;
                                    changed = true;
                                } else if deleted_for_plugin.contains(&config.id) {
                                    let _ = storage
                                        .delete_plugin_mirror(&manifest.id, &config.id)
                                        .await;
                                } else if manifest
                                    .mirrors
                                    .iter()
                                    .all(|mirror| mirror.id != config.id)
                                {
                                    manifest.mirrors.push(config);
                                    changed = true;
                                }
                            }
                            if changed {
                                persist_manifest = true;
                            }
                        }
                        Ok(_) => {}
                        Err(error) => {
                            tracing::warn!(
                                plugin = %manifest.id,
                                %error,
                                "não foi possível carregar espelhos persistidos no SQLite"
                            );
                        }
                    }
                }
                let disabled_for_plugin = manager
                    .disabled_mirrors
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&plugin_id)
                    .cloned()
                    .unwrap_or_default();
                for mirror in &mut manifest.mirrors {
                    if disabled_for_plugin.contains(&mirror.id) {
                        mirror.enabled = false;
                    }
                }
            }
            if persist_manifest {
                if let Ok(serialized) = manifest.to_json_pretty() {
                    if let Err(error) = tokio::fs::write(&path, serialized.as_bytes()).await {
                        tracing::warn!(file = %file_name, %error, "não foi possível persistir espelhos no manifesto");
                    }
                }
            }
            if let Some(storage) = &manager.storage {
                // Remove linhas órfãs no SQLite (ex.: espelhos excluídos,
                // removidos do catálogo oficial ou em `deleted_mirrors`).
                if let Ok(stored) = storage.list_plugin_mirrors(&manifest.id).await {
                    for record in stored {
                        if !manifest
                            .mirrors
                            .iter()
                            .any(|mirror| mirror.id == record.mirror_id)
                        {
                            let _ = storage
                                .delete_plugin_mirror(&manifest.id, &record.mirror_id)
                                .await;
                        }
                    }
                }
                for mirror in &manifest.mirrors {
                    if let Err(error) = manager.persist_mirror_storage(&manifest.id, mirror).await {
                        tracing::warn!(
                            plugin = %manifest.id,
                            mirror = %mirror.id,
                            %error,
                            "não foi possível sincronizar espelho no SQLite"
                        );
                    }
                }
            }

            let enabled = !disabled.contains(&manifest.id);
            if enabled {
                if let Err(error) = register_provider(
                    &manager.registry,
                    manifest.clone(),
                    manager.client.clone(),
                    manager.storage.clone(),
                )
                .await
                {
                    tracing::warn!(plugin = %manifest.id, %error, "não foi possível registrar o plugin; ignorando");
                    continue;
                }
            }

            loaded.insert(manifest.id.clone(), InstalledPlugin { manifest, enabled });
        }

        let count = loaded.len();
        *manager.installed.write().await = loaded;

        if reset_official_mirror_state {
            manager
                .disabled_mirrors
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .retain(|plugin_id, _| !plugin_id.starts_with("niche-"));
            let installed = manager.installed.read().await;
            if let Err(error) = manager.persist_state(&installed).await {
                tracing::warn!(%error, "não foi possível persistir a revisão de estado dos plugins");
            }
        }

        tracing::info!(
            directory = %manager.directory.display(),
            plugins = count,
            "gerenciador de plugins inicializado"
        );

        Ok(manager)
    }

    /// Diretório persistente gerenciado (padrão `./plugins/`).
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Lista os plugins instalados em ordem determinística de `id`.
    pub async fn list_plugins(&self) -> Vec<InstalledPluginInfo> {
        let installed = self.installed.read().await;
        let mut plugins: Vec<InstalledPluginInfo> =
            installed.values().map(InstalledPlugin::info).collect();
        plugins.sort_by(|left, right| left.id.cmp(&right.id));
        plugins
    }

    /// Executa um fluxo controlado de diagnóstico de um plugin instalado:
    /// busca → detalhes → (episódios → streams → proxy) ou
    /// (capítulos → páginas → proxy), retornando cada etapa, contagem,
    /// status HTTP e a primeira etapa que falhou.
    pub async fn diagnose_plugin(
        &self,
        id: &str,
        query: Option<&str>,
        media_type: Option<MediaType>,
    ) -> Result<PluginDiagnosis> {
        validate_plugin_id(id)?;
        let (manifest, enabled) = {
            let installed = self.installed.read().await;
            let Some(entry) = installed.get(id) else {
                return Err(MythraError::NotFound(format!(
                    "plugin '{id}' não está instalado"
                )));
            };
            (entry.manifest.clone(), entry.enabled)
        };

        let provider = DynamicPluginProvider::new(manifest.clone(), self.client.clone())?
            .with_storage(self.storage.clone());
        let query_text = query
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| manifest.name.clone());

        let finish = |steps: Vec<PluginDiagnosticStep>,
                      failed_stage: Option<String>,
                      error: Option<String>| {
            PluginDiagnosis {
                plugin_id: manifest.id.clone(),
                name: manifest.name.clone(),
                enabled,
                capabilities: manifest.capabilities.clone(),
                query: query_text.clone(),
                media_type,
                ok: failed_stage.is_none(),
                failed_stage,
                error,
                steps,
            }
        };

        let mut steps: Vec<PluginDiagnosticStep> = Vec::new();

        // 1. Busca
        let search_result = if manifest.has_capability(PluginCapability::Metadata) {
            MetadataProvider::search(&provider, &query_text, media_type).await
        } else if manifest.has_capability(PluginCapability::Video) {
            VideoProvider::search(&provider, &query_text)
                .await
                .map(|items| {
                    items
                        .into_iter()
                        .filter(|item| media_type.is_none_or(|kind| item.media_type == kind))
                        .collect()
                })
        } else {
            ReadingProvider::search(&provider, &query_text)
                .await
                .map(|items| {
                    items
                        .into_iter()
                        .filter(|item| media_type.is_none_or(|kind| item.media_type == kind))
                        .collect()
                })
        };
        let search_items = match search_result {
            Ok(items) if items.is_empty() => {
                let message = format!(
                    "Plugin '{}': busca por '{}' não retornou itens (seletor vazio ou consulta sem correspondência).",
                    manifest.id, query_text
                );
                steps.push(diagnostic_step(
                    "search",
                    false,
                    message.clone(),
                    None,
                    Some(0),
                ));
                return Ok(finish(steps, Some("search".to_owned()), Some(message)));
            }
            Ok(items) => {
                steps.push(diagnostic_step(
                    "search",
                    true,
                    format!("{} item(ns) encontrado(s).", items.len()),
                    None,
                    Some(items.len()),
                ));
                items
            }
            Err(error) => {
                let message = error.to_string();
                steps.push(diagnostic_step(
                    "search",
                    false,
                    message.clone(),
                    error_http_status(&error),
                    None,
                ));
                return Ok(finish(steps, Some("search".to_owned()), Some(message)));
            }
        };

        // 2. Detalhes
        let first_item = &search_items[0];
        let details = match MetadataProvider::get_details(&provider, &first_item.id).await {
            Ok(details) => {
                steps.push(diagnostic_step(
                    "details",
                    true,
                    format!("Detalhes de '{}' carregados.", details.title),
                    None,
                    Some(1),
                ));
                details
            }
            Err(error) => {
                let message = error.to_string();
                steps.push(diagnostic_step(
                    "details",
                    false,
                    message.clone(),
                    error_http_status(&error),
                    None,
                ));
                return Ok(finish(steps, Some("details".to_owned()), Some(message)));
            }
        };

        if manifest.has_capability(PluginCapability::Video) {
            // 3. Episódios
            let episodes = match VideoProvider::get_episodes(&provider, &details.id).await {
                Ok(episodes) if episodes.is_empty() => {
                    let message = format!(
                        "Plugin '{}': endpoint 'episodes' retornou lista vazia (seletor vazio).",
                        manifest.id
                    );
                    steps.push(diagnostic_step(
                        "episodes",
                        false,
                        message.clone(),
                        None,
                        Some(0),
                    ));
                    return Ok(finish(steps, Some("episodes".to_owned()), Some(message)));
                }
                Ok(episodes) => {
                    steps.push(diagnostic_step(
                        "episodes",
                        true,
                        format!("{} episódio(s)/unidade(s) encontrado(s).", episodes.len()),
                        None,
                        Some(episodes.len()),
                    ));
                    episodes
                }
                Err(error) => {
                    let message = error.to_string();
                    steps.push(diagnostic_step(
                        "episodes",
                        false,
                        message.clone(),
                        error_http_status(&error),
                        None,
                    ));
                    return Ok(finish(steps, Some("episodes".to_owned()), Some(message)));
                }
            };

            // 4. Streams
            let first_episode_id = episodes[0].id().to_owned();
            let streams = match VideoProvider::get_streams(&provider, &first_episode_id).await {
                Ok(streams) if streams.is_empty() => {
                    let message = format!(
                        "Plugin '{}': endpoint 'streams' retornou lista vazia (seletor vazio).",
                        manifest.id
                    );
                    steps.push(diagnostic_step(
                        "streams",
                        false,
                        message.clone(),
                        None,
                        Some(0),
                    ));
                    return Ok(finish(steps, Some("streams".to_owned()), Some(message)));
                }
                Ok(streams) => {
                    steps.push(diagnostic_step(
                        "streams",
                        true,
                        format!(
                            "{} fonte(s) de vídeo encontrada(s); primeira: {} ({:?}).",
                            streams.len(),
                            streams[0].url,
                            streams[0].format
                        ),
                        None,
                        Some(streams.len()),
                    ));
                    streams
                }
                Err(error) => {
                    let message = error.to_string();
                    steps.push(diagnostic_step(
                        "streams",
                        false,
                        message.clone(),
                        error_http_status(&error),
                        None,
                    ));
                    return Ok(finish(steps, Some("streams".to_owned()), Some(message)));
                }
            };

            // 5. Proxy
            let first_stream = &streams[0];
            let headers_json = serde_json::to_string(&first_stream.headers).ok();
            let proxy_result = self
                .run_proxy_check(first_stream.url.clone(), headers_json)
                .await;
            match proxy_result {
                Ok(status) if status.is_success() => {
                    steps.push(diagnostic_step(
                        "proxy",
                        true,
                        format!("Stream entregue pelo /proxy com HTTP {}.", status.as_u16()),
                        Some(status.as_u16()),
                        None,
                    ));
                }
                Ok(status) => {
                    let message = format!(
                        "Plugin '{}': /proxy retornou HTTP {} para o stream '{}'.",
                        manifest.id,
                        status.as_u16(),
                        first_stream.url
                    );
                    steps.push(diagnostic_step(
                        "proxy",
                        false,
                        message.clone(),
                        Some(status.as_u16()),
                        None,
                    ));
                    return Ok(finish(steps, Some("proxy".to_owned()), Some(message)));
                }
                Err(error) => {
                    let message = error.to_string();
                    steps.push(diagnostic_step(
                        "proxy",
                        false,
                        message.clone(),
                        error_http_status(&error),
                        None,
                    ));
                    return Ok(finish(steps, Some("proxy".to_owned()), Some(message)));
                }
            }
        } else if manifest.has_capability(PluginCapability::Reading) {
            // 3. Capítulos
            let chapters = match ReadingProvider::get_chapters(&provider, &details.id).await {
                Ok(chapters) if chapters.is_empty() => {
                    let message = format!(
                        "Plugin '{}': endpoint 'chapters' retornou lista vazia (seletor vazio).",
                        manifest.id
                    );
                    steps.push(diagnostic_step(
                        "chapters",
                        false,
                        message.clone(),
                        None,
                        Some(0),
                    ));
                    return Ok(finish(steps, Some("chapters".to_owned()), Some(message)));
                }
                Ok(chapters) => {
                    steps.push(diagnostic_step(
                        "chapters",
                        true,
                        format!("{} capítulo(s)/unidade(s) encontrado(s).", chapters.len()),
                        None,
                        Some(chapters.len()),
                    ));
                    chapters
                }
                Err(error) => {
                    let message = error.to_string();
                    steps.push(diagnostic_step(
                        "chapters",
                        false,
                        message.clone(),
                        error_http_status(&error),
                        None,
                    ));
                    return Ok(finish(steps, Some("chapters".to_owned()), Some(message)));
                }
            };

            // 4. Páginas
            let first_chapter_id = chapters[0].id().to_owned();
            let pages = match ReadingProvider::get_pages(&provider, &first_chapter_id).await {
                Ok(pages) if pages.is_empty() => {
                    let message = format!(
                        "Plugin '{}': endpoint 'pages' retornou lista vazia (seletor vazio).",
                        manifest.id
                    );
                    steps.push(diagnostic_step(
                        "pages",
                        false,
                        message.clone(),
                        None,
                        Some(0),
                    ));
                    return Ok(finish(steps, Some("pages".to_owned()), Some(message)));
                }
                Ok(pages) => {
                    steps.push(diagnostic_step(
                        "pages",
                        true,
                        format!("{} página(s) encontrada(s).", pages.len()),
                        None,
                        Some(pages.len()),
                    ));
                    pages
                }
                Err(error) => {
                    let message = error.to_string();
                    steps.push(diagnostic_step(
                        "pages",
                        false,
                        message.clone(),
                        error_http_status(&error),
                        None,
                    ));
                    return Ok(finish(steps, Some("pages".to_owned()), Some(message)));
                }
            };

            // 5. Proxy apenas quando a primeira página é uma imagem remota;
            // páginas textuais (content) não passam pelo proxy.
            let first_page = &pages[0];
            let first_image = first_page.image_url.trim();
            if first_image.starts_with("http://") || first_image.starts_with("https://") {
                let headers_json = serde_json::to_string(&first_page.headers).ok();
                let proxy_result = self
                    .run_proxy_check(first_image.to_owned(), headers_json)
                    .await;
                match proxy_result {
                    Ok(status) if status.is_success() => {
                        steps.push(diagnostic_step(
                            "proxy",
                            true,
                            format!(
                                "Página de imagem entregue pelo /proxy com HTTP {}.",
                                status.as_u16()
                            ),
                            Some(status.as_u16()),
                            None,
                        ));
                    }
                    Ok(status) => {
                        let message = format!(
                            "Plugin '{}': /proxy retornou HTTP {} para a imagem '{}'.",
                            manifest.id,
                            status.as_u16(),
                            first_image
                        );
                        steps.push(diagnostic_step(
                            "proxy",
                            false,
                            message.clone(),
                            Some(status.as_u16()),
                            None,
                        ));
                        return Ok(finish(steps, Some("proxy".to_owned()), Some(message)));
                    }
                    Err(error) => {
                        let message = error.to_string();
                        steps.push(diagnostic_step(
                            "proxy",
                            false,
                            message.clone(),
                            error_http_status(&error),
                            None,
                        ));
                        return Ok(finish(steps, Some("proxy".to_owned()), Some(message)));
                    }
                }
            } else {
                steps.push(diagnostic_step(
                    "proxy",
                    true,
                    "Páginas textuais (content) não exigem download pelo /proxy.",
                    None,
                    None,
                ));
            }
        }

        Ok(finish(steps, None, None))
    }

    async fn run_proxy_check(
        &self,
        url: String,
        headers: Option<String>,
    ) -> Result<axum::http::StatusCode> {
        let proxy_client = crate::build_proxy_client()?;
        let proxy_state = ProxyState::new(proxy_client);
        let response = proxy_handler(
            AxumState(proxy_state),
            Query(ProxyQuery { url, headers }),
            HeaderMap::new(),
        )
        .await?;
        Ok(response.status())
    }

    /// Valida, salva em `{directory}/{id}.json` e registra um plugin a partir do
    /// JSON do manifesto. O plugin é instalado habilitado.
    pub async fn install_from_json(&self, json_str: &str) -> Result<InstalledPluginInfo> {
        let mut manifest = PluginManifest::from_json(json_str)?;
        manifest.materialize_legacy_mirrors();
        manifest.validate()?;
        let plugin_id = manifest.id.clone();
        let file_path = self.plugin_path(&plugin_id);

        // Valida a construção do executor (headers padrão etc.) antes de tocar
        // no disco ou no registro.
        let _ = DynamicPluginProvider::new(manifest.clone(), self.client.clone())?;

        let mut installed = self.installed.write().await;
        if installed.contains_key(&plugin_id) {
            return Err(MythraError::InvalidInput(format!(
                "o plugin '{plugin_id}' já está instalado; remova-o antes de reinstalar"
            )));
        }

        let serialized = manifest.to_json_pretty()?;
        tokio::fs::write(&file_path, serialized.as_bytes())
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível salvar o manifesto em '{}': {error}",
                    file_path.display()
                ))
            })?;

        installed.insert(
            plugin_id.clone(),
            InstalledPlugin {
                manifest: manifest.clone(),
                enabled: true,
            },
        );
        self.clear_plugin_mirror_state(&plugin_id);

        // Remove eventual id desativado remanescente no arquivo de estado.
        if let Err(error) = self.persist_state(&installed).await {
            installed.remove(&plugin_id);
            let _ = tokio::fs::remove_file(&file_path).await;
            return Err(error);
        }

        if let Err(error) = register_provider(
            &self.registry,
            manifest,
            self.client.clone(),
            self.storage.clone(),
        )
        .await
        {
            installed.remove(&plugin_id);
            let _ = tokio::fs::remove_file(&file_path).await;
            let _ = self.persist_state(&installed).await;
            return Err(error);
        }

        let info = installed
            .get(&plugin_id)
            .map(InstalledPlugin::info)
            .ok_or_else(|| MythraError::Storage("plugin recém-instalado desapareceu".to_owned()))?;
        tracing::info!(plugin = %info.id, version = %info.version, "plugin instalado");
        Ok(info)
    }

    /// Baixa um manifesto JSON de uma URL `http(s)` e delega para
    /// [`Self::install_from_json`]. O corpo é limitado a 256 KiB.
    pub async fn install_from_url(&self, url: &str) -> Result<InstalledPluginInfo> {
        let trimmed = url.trim();
        let parsed = url::Url::parse(trimmed).map_err(|error| {
            MythraError::InvalidInput(format!("URL de manifesto inválida: {error}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err(MythraError::InvalidInput(
                "a URL do manifesto deve usar http/https e ter um host".to_owned(),
            ));
        }

        let installer_client = crate::net::with_doh_resolver(
            Client::builder()
                .user_agent(crate::BROWSER_USER_AGENT)
                .connect_timeout(Duration::from_secs(8))
                .timeout(Duration::from_secs(INSTALLER_TIMEOUT_SECS))
                .redirect(reqwest::redirect::Policy::limited(5)),
        )?
        .build()
        .map_err(|error| {
            MythraError::Config(format!(
                "não foi possível criar o cliente de instalação de plugins: {error}"
            ))
        })?;

        let response = installer_client
            .get(parsed.clone())
            .header(ACCEPT, "application/json, text/plain;q=0.9, */*;q=0.8")
            .send()
            .await
            .map_err(|error| {
                MythraError::Upstream(format!("falha ao baixar manifesto de plugin: {error}"))
            })?;

        let status = response.status();
        if !status.is_success() {
            let body = read_remote_limited(response, 16 * 1024)
                .await
                .unwrap_or_default();
            let snippet: String = String::from_utf8_lossy(&body).chars().take(240).collect();
            return Err(MythraError::UpstreamStatus {
                provider: "plugin-installer".to_owned(),
                status: status.as_u16(),
                message: snippet,
            });
        }

        let bytes = read_remote_limited(response, MAX_REMOTE_MANIFEST_BYTES).await?;
        let text = String::from_utf8(bytes).map_err(|error| {
            MythraError::InvalidInput(format!(
                "manifesto remoto não está em UTF-8 válido: {error}"
            ))
        })?;
        self.install_from_json(&text).await
    }

    /// Ativa ou desativa um plugin instalado, atualizando o registro e o
    /// estado persistido sem reiniciar o servidor.
    pub async fn toggle_plugin(&self, id: &str, enabled: bool) -> Result<InstalledPluginInfo> {
        validate_plugin_id(id)?;

        let mut installed = self.installed.write().await;
        let Some(current) = installed.get(id) else {
            return Err(MythraError::NotFound(format!(
                "plugin '{id}' não está instalado"
            )));
        };

        let previous_enabled = current.enabled;
        if previous_enabled == enabled {
            return Ok(current.info());
        }
        let manifest = current.manifest.clone();

        if let Some(entry) = installed.get_mut(id) {
            entry.enabled = enabled;
        }

        if let Err(error) = self.persist_state(&installed).await {
            if let Some(entry) = installed.get_mut(id) {
                entry.enabled = previous_enabled;
            }
            return Err(error);
        }

        if enabled {
            if let Err(error) = register_provider(
                &self.registry,
                manifest,
                self.client.clone(),
                self.storage.clone(),
            )
            .await
            {
                if let Some(entry) = installed.get_mut(id) {
                    entry.enabled = previous_enabled;
                }
                let _ = self.persist_state(&installed).await;
                return Err(error);
            }
        } else {
            unregister_provider(&self.registry, id).await;
        }

        let info = installed
            .get(id)
            .map(InstalledPlugin::info)
            .ok_or_else(|| MythraError::NotFound(format!("plugin '{id}' não está instalado")))?;
        tracing::info!(plugin = %info.id, enabled = info.enabled, "estado do plugin atualizado");
        Ok(info)
    }

    /// Remove o arquivo do manifesto, desregistra o provedor e apaga o plugin
    /// do estado em memória/persistido.
    pub async fn uninstall_plugin(&self, id: &str) -> Result<()> {
        validate_plugin_id(id)?;

        let mut installed = self.installed.write().await;
        if !installed.contains_key(id) {
            return Err(MythraError::NotFound(format!(
                "plugin '{id}' não está instalado"
            )));
        }

        let file_path = self.plugin_path(id);
        match tokio::fs::remove_file(&file_path).await {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(MythraError::Storage(format!(
                    "não foi possível remover o arquivo do plugin '{}': {error}",
                    file_path.display()
                )));
            }
        }

        installed.remove(id);
        self.clear_plugin_mirror_state(id);

        if let Some(storage) = &self.storage {
            if let Ok(stored) = storage.list_plugin_mirrors(id).await {
                for mirror in stored {
                    let _ = storage.delete_plugin_mirror(id, &mirror.mirror_id).await;
                }
            }
        }

        if let Err(error) = self.persist_state(&installed).await {
            // Mantém o registro consistente mesmo se o arquivo de estado falhar.
            unregister_provider(&self.registry, id).await;
            return Err(error);
        }

        unregister_provider(&self.registry, id).await;
        tracing::info!(plugin = %id, "plugin removido");
        Ok(())
    }

    async fn write_manifest(&self, plugin_id: &str, manifest: &PluginManifest) -> Result<()> {
        let serialized = manifest.to_json_pretty()?;
        let path = self.plugin_path(plugin_id);
        tokio::fs::write(&path, serialized.as_bytes())
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível salvar o manifesto em '{}': {error}",
                    path.display()
                ))
            })
    }

    async fn register_if_enabled(&self, manifest: &PluginManifest, enabled: bool) -> Result<()> {
        if enabled {
            register_provider(
                &self.registry,
                manifest.clone(),
                self.client.clone(),
                self.storage.clone(),
            )
            .await?;
        }
        Ok(())
    }

    async fn persist_mirror_storage(&self, plugin_id: &str, mirror: &MirrorConfig) -> Result<()> {
        let Some(storage) = &self.storage else {
            return Ok(());
        };
        let config_json = serde_json::to_string(mirror).map_err(|error| {
            MythraError::Storage(format!("não foi possível serializar espelho: {error}"))
        })?;
        storage
            .upsert_plugin_mirror(&StoredPluginMirror {
                plugin_id: plugin_id.to_owned(),
                mirror_id: mirror.id.clone(),
                name: mirror.name.clone(),
                enabled: mirror.enabled,
                validation_status: mirror.validation_status.as_str().to_owned(),
                last_validated_at: mirror.last_validated_at.clone(),
                last_error: mirror.last_error.clone(),
                config_json,
                updated_at: now_rfc3339(),
            })
            .await
    }

    /// Adiciona um sub-provedor/espelho customizado habilitado e pendente.
    pub async fn add_mirror(
        &self,
        plugin_id: &str,
        input: AddMirrorInput,
    ) -> Result<InstalledPluginInfo> {
        validate_plugin_id(plugin_id)?;
        let name = input.name.trim().to_owned();
        if name.is_empty() {
            return Err(MythraError::InvalidInput(
                "o campo 'name' do espelho não pode ser vazio".to_owned(),
            ));
        }
        let template = input
            .stream_url_template
            .or(input.url_template)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                MythraError::InvalidInput(
                    "informe 'url_template' (ou 'stream_url_template') para o novo espelho"
                        .to_owned(),
                )
            })?;

        let mut installed = self.installed.write().await;
        let plugin = installed.get_mut(plugin_id).ok_or_else(|| {
            MythraError::NotFound(format!("plugin '{plugin_id}' não está instalado"))
        })?;
        plugin.manifest.materialize_legacy_mirrors();
        let action = input.action.unwrap_or_else(|| {
            if plugin.manifest.has_capability(PluginCapability::Video) {
                PluginAction::Streams
            } else if plugin.manifest.has_capability(PluginCapability::Reading) {
                PluginAction::Pages
            } else {
                PluginAction::Search
            }
        });
        let base_id = input
            .id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| slugify_mirror_id(&name));
        let mut mirror_id = base_id.clone();
        let mut suffix = 2;
        while plugin
            .manifest
            .mirrors
            .iter()
            .any(|mirror| mirror.id == mirror_id)
        {
            mirror_id = format!("{base_id}-{suffix}");
            suffix += 1;
        }
        let headers = input.headers;
        let media_types = if input.media_types.is_empty() {
            plugin.manifest.media_types.clone()
        } else {
            input.media_types
        };
        let extractor = input
            .extractor
            .unwrap_or_else(|| default_extractor_for_action(action));
        let mut endpoints = HashMap::new();
        endpoints.insert(
            action,
            EndpointSpec::Single(SingleEndpointSpec {
                url_template: template.clone(),
                method: HttpMethod::Get,
                body_template: None,
                min_timeout_ms: Some(5_000),
                headers: headers.clone(),
                extractor,
            }),
        );
        let mirror = MirrorConfig {
            id: mirror_id,
            name,
            enabled: true,
            validation_status: ValidationStatus::Pending,
            last_validated_at: None,
            last_error: None,
            media_types,
            headers,
            action: Some(action),
            url_template: Some(template.clone()),
            stream_url_template: (action == PluginAction::Streams).then_some(template),
            endpoints,
            custom: true,
            mode: input.mode.unwrap_or_default(),
            allow_unsandboxed: input.allow_unsandboxed.unwrap_or(false),
            note: None,
        };
        let previous_mirrors = plugin.manifest.mirrors.clone();
        plugin.manifest.mirrors.push(mirror.clone());
        if let Err(error) = plugin.manifest.validate() {
            plugin.manifest.mirrors = previous_mirrors;
            return Err(error);
        }
        let manifest = plugin.manifest.clone();
        let enabled = plugin.enabled;
        if let Err(error) = self.write_manifest(plugin_id, &manifest).await {
            plugin.manifest.mirrors = previous_mirrors;
            return Err(error);
        }
        if let Err(error) = self.register_if_enabled(&manifest, enabled).await {
            plugin.manifest.mirrors = previous_mirrors;
            let _ = self.write_manifest(plugin_id, &plugin.manifest).await;
            return Err(error);
        }
        if let Err(error) = self.persist_mirror_storage(plugin_id, &mirror).await {
            plugin.manifest.mirrors = previous_mirrors;
            let _ = self.write_manifest(plugin_id, &plugin.manifest).await;
            let _ = self.register_if_enabled(&plugin.manifest, enabled).await;
            return Err(error);
        }
        self.forget_deleted_mirror(plugin_id, &mirror.id);
        self.set_disabled_mirror_override(plugin_id, &mirror.id, true);
        let info = plugin.info();
        self.persist_state(&installed).await?;
        Ok(info)
    }

    /// Edita nome, estado on/off, URL/template, headers ou media_types de um
    /// espelho. Alterações de conteúdo o marcam novamente como `pending`.
    pub async fn update_mirror(
        &self,
        plugin_id: &str,
        mirror_id: &str,
        input: UpdateMirrorInput,
    ) -> Result<InstalledPluginInfo> {
        validate_plugin_id(plugin_id)?;
        let mut installed = self.installed.write().await;
        let plugin = installed.get_mut(plugin_id).ok_or_else(|| {
            MythraError::NotFound(format!("plugin '{plugin_id}' não está instalado"))
        })?;
        let Some(index) = plugin
            .manifest
            .mirrors
            .iter()
            .position(|mirror| mirror.id == mirror_id)
        else {
            return Err(MythraError::NotFound(format!(
                "espelho '{mirror_id}' não encontrado no plugin '{plugin_id}'"
            )));
        };
        let previous_mirror = plugin.manifest.mirrors[index].clone();
        let previous_mirrors = plugin.manifest.mirrors.clone();
        let mut content_changed = false;
        {
            let mirror = &mut plugin.manifest.mirrors[index];
            if let Some(enabled) = input.enabled {
                mirror.enabled = enabled;
            }
            if let Some(mode) = input.mode {
                mirror.mode = mode;
                content_changed = true;
            }
            if let Some(allow_unsandboxed) = input.allow_unsandboxed {
                mirror.allow_unsandboxed = allow_unsandboxed;
                content_changed = true;
            }
            if let Some(name) = input.name {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    return Err(MythraError::InvalidInput(
                        "o campo 'name' do espelho não pode ser vazio".to_owned(),
                    ));
                }
                mirror.name = trimmed.to_owned();
            }
            if let Some(media_types) = input.media_types {
                mirror.media_types = media_types;
                content_changed = true;
            }
            if let Some(headers) = input.headers {
                mirror.headers = headers.clone();
                for endpoint in mirror.endpoints.values_mut() {
                    for spec in endpoint_specs_mut(endpoint) {
                        spec.headers = headers.clone();
                    }
                }
                content_changed = true;
            }
            if let Some(template) = input.stream_url_template.or(input.url_template) {
                let template = template.trim().to_owned();
                if template.is_empty() {
                    return Err(MythraError::InvalidInput(
                        "o template de URL do espelho não pode ser vazio".to_owned(),
                    ));
                }
                let action = mirror
                    .action
                    .or_else(|| mirror.primary_action())
                    .unwrap_or(PluginAction::Streams);
                mirror.action = Some(action);
                mirror.url_template = Some(template.clone());
                if action == PluginAction::Streams {
                    mirror.stream_url_template = Some(template.clone());
                }
                if let Some(endpoint) = mirror.endpoints.get_mut(&action) {
                    let mut specs = endpoint_specs_mut(endpoint);
                    let old_template = previous_mirror
                        .stream_url_template
                        .as_deref()
                        .or(previous_mirror.url_template.as_deref());
                    if let Some(spec) = specs
                        .iter_mut()
                        .find(|spec| old_template.is_some_and(|old| spec.url_template == old))
                    {
                        spec.url_template = template.clone();
                    } else if let Some(spec) = specs.first_mut() {
                        spec.url_template = template.clone();
                    } else {
                        mirror.endpoints.insert(
                            action,
                            EndpointSpec::Single(SingleEndpointSpec {
                                url_template: template.clone(),
                                method: HttpMethod::Get,
                                body_template: None,
                                min_timeout_ms: Some(5_000),
                                headers: mirror.headers.clone(),
                                extractor: default_extractor_for_action(action),
                            }),
                        );
                    }
                } else {
                    mirror.endpoints.insert(
                        action,
                        EndpointSpec::Single(SingleEndpointSpec {
                            url_template: template.clone(),
                            method: HttpMethod::Get,
                            body_template: None,
                            min_timeout_ms: Some(5_000),
                            headers: mirror.headers.clone(),
                            extractor: default_extractor_for_action(action),
                        }),
                    );
                }
                content_changed = true;
            }
            if content_changed {
                mirror.validation_status = ValidationStatus::Pending;
                mirror.last_validated_at = None;
                mirror.last_error = None;
            }
        }
        if let Err(error) = plugin.manifest.validate() {
            plugin.manifest.mirrors = previous_mirrors;
            return Err(error);
        }
        let manifest = plugin.manifest.clone();
        let updated_mirror = plugin.manifest.mirrors[index].clone();
        let enabled = plugin.enabled;
        if let Err(error) = self.write_manifest(plugin_id, &manifest).await {
            plugin.manifest.mirrors = previous_mirrors;
            return Err(error);
        }
        if let Err(error) = self.register_if_enabled(&manifest, enabled).await {
            plugin.manifest.mirrors = previous_mirrors;
            let _ = self.write_manifest(plugin_id, &plugin.manifest).await;
            return Err(error);
        }
        if let Err(error) = self
            .persist_mirror_storage(plugin_id, &updated_mirror)
            .await
        {
            plugin.manifest.mirrors = previous_mirrors;
            let _ = self.write_manifest(plugin_id, &plugin.manifest).await;
            let _ = self.register_if_enabled(&plugin.manifest, enabled).await;
            return Err(error);
        }
        self.set_disabled_mirror_override(plugin_id, mirror_id, updated_mirror.enabled);
        let info = plugin.info();
        self.persist_state(&installed).await?;
        Ok(info)
    }

    /// Remove um sub-provedor/espelho do manifesto e do estado persistido.
    pub async fn remove_mirror(
        &self,
        plugin_id: &str,
        mirror_id: &str,
    ) -> Result<InstalledPluginInfo> {
        validate_plugin_id(plugin_id)?;
        let mut installed = self.installed.write().await;
        let plugin = installed.get_mut(plugin_id).ok_or_else(|| {
            MythraError::NotFound(format!("plugin '{plugin_id}' não está instalado"))
        })?;
        let Some(index) = plugin
            .manifest
            .mirrors
            .iter()
            .position(|mirror| mirror.id == mirror_id)
        else {
            return Err(MythraError::NotFound(format!(
                "espelho '{mirror_id}' não encontrado no plugin '{plugin_id}'"
            )));
        };
        let previous_mirrors = plugin.manifest.mirrors.clone();
        plugin.manifest.mirrors.remove(index);
        if let Err(error) = plugin.manifest.validate() {
            plugin.manifest.mirrors = previous_mirrors;
            return Err(error);
        }
        let manifest = plugin.manifest.clone();
        let enabled = plugin.enabled;
        if let Err(error) = self.write_manifest(plugin_id, &manifest).await {
            plugin.manifest.mirrors = previous_mirrors;
            return Err(error);
        }
        if let Err(error) = self.register_if_enabled(&manifest, enabled).await {
            plugin.manifest.mirrors = previous_mirrors;
            let _ = self.write_manifest(plugin_id, &plugin.manifest).await;
            return Err(error);
        }
        if let Some(storage) = &self.storage {
            let _ = storage.delete_plugin_mirror(plugin_id, mirror_id).await;
        }
        self.record_deleted_mirror(plugin_id, mirror_id);
        self.set_disabled_mirror_override(plugin_id, mirror_id, true);
        let info = plugin.info();
        self.persist_state(&installed).await?;
        Ok(info)
    }

    /// Executa o teste real isolado de um espelho e persiste o resultado no
    /// JSON do plugin e no SQLite.
    pub async fn validate_mirror(
        &self,
        plugin_id: &str,
        mirror_id: &str,
    ) -> Result<MirrorValidationReport> {
        validate_plugin_id(plugin_id)?;
        let (manifest, mirror) = {
            let installed = self.installed.read().await;
            let plugin = installed.get(plugin_id).ok_or_else(|| {
                MythraError::NotFound(format!("plugin '{plugin_id}' não está instalado"))
            })?;
            let mirror = plugin
                .manifest
                .mirrors
                .iter()
                .find(|mirror| mirror.id == mirror_id)
                .cloned()
                .ok_or_else(|| {
                    MythraError::NotFound(format!(
                        "espelho '{mirror_id}' não encontrado no plugin '{plugin_id}'"
                    ))
                })?;
            (plugin.manifest.clone(), mirror)
        };

        let outcome = self
            .run_mirror_validation_with_retry(&manifest, &mirror)
            .await;
        let now = now_rfc3339();
        let (validation_status, last_error, ok, message, http_status, streams_found, pages_found) =
            match outcome {
                Ok(outcome) => (
                    ValidationStatus::Validated,
                    None,
                    true,
                    outcome.message,
                    outcome.http_status,
                    outcome.streams_found,
                    outcome.pages_found,
                ),
                Err(error) => (
                    ValidationStatus::Failed,
                    Some(short_error_message(&error)),
                    false,
                    error.to_string(),
                    error_http_status(&error),
                    None,
                    None,
                ),
            };

        let mut installed = self.installed.write().await;
        let plugin = installed.get_mut(plugin_id).ok_or_else(|| {
            MythraError::NotFound(format!("plugin '{plugin_id}' não está instalado"))
        })?;
        let Some(target) = plugin
            .manifest
            .mirrors
            .iter_mut()
            .find(|mirror| mirror.id == mirror_id)
        else {
            return Err(MythraError::NotFound(format!(
                "espelho '{mirror_id}' não encontrado no plugin '{plugin_id}'"
            )));
        };
        target.validation_status = validation_status;
        target.last_validated_at = Some(now.clone());
        target.last_error = last_error.clone();
        let updated_mirror = target.clone();
        let manifest_clone = plugin.manifest.clone();
        self.write_manifest(plugin_id, &manifest_clone).await?;
        self.persist_mirror_storage(plugin_id, &updated_mirror)
            .await?;
        super::runtime::remember_manifest(&manifest_clone);

        Ok(MirrorValidationReport {
            plugin_id: plugin_id.to_owned(),
            mirror_id: mirror_id.to_owned(),
            name: mirror.name,
            validation_status,
            last_validated_at: Some(now),
            last_error,
            ok,
            message,
            http_status,
            streams_found,
            pages_found,
        })
    }

    /// Valida sequencialmente todos os espelhos de um plugin.
    pub async fn validate_all_mirrors(
        &self,
        plugin_id: &str,
    ) -> Result<Vec<MirrorValidationReport>> {
        validate_plugin_id(plugin_id)?;
        let mirror_ids: Vec<String> = {
            let installed = self.installed.read().await;
            let plugin = installed.get(plugin_id).ok_or_else(|| {
                MythraError::NotFound(format!("plugin '{plugin_id}' não está instalado"))
            })?;
            plugin
                .manifest
                .mirrors
                .iter()
                .map(|mirror| mirror.id.clone())
                .collect()
        };
        let mut reports = Vec::with_capacity(mirror_ids.len());
        for mirror_id in mirror_ids {
            reports.push(self.validate_mirror(plugin_id, &mirror_id).await?);
        }
        Ok(reports)
    }

    /// Executa uma tentativa de validação com timeout de 15 s; erros de
    /// transporte/timeout têm direito a 1 retry curto (500 ms).
    async fn run_mirror_validation_with_retry(
        &self,
        manifest: &PluginManifest,
        mirror: &MirrorConfig,
    ) -> Result<MirrorValidationOutcome> {
        match self.run_mirror_validation_attempt(manifest, mirror).await {
            Err(error) if matches!(error, MythraError::Upstream(_)) => {
                tracing::debug!(
                    plugin = %manifest.id,
                    mirror = %mirror.id,
                    %error,
                    "validação falhou por transporte/timeout; repetindo após 500 ms"
                );
                tokio::time::sleep(Duration::from_millis(VALIDATION_RETRY_DELAY_MS)).await;
                self.run_mirror_validation_attempt(manifest, mirror).await
            }
            other => other,
        }
    }

    async fn run_mirror_validation_attempt(
        &self,
        manifest: &PluginManifest,
        mirror: &MirrorConfig,
    ) -> Result<MirrorValidationOutcome> {
        match tokio::time::timeout(
            Duration::from_secs(VALIDATION_TIMEOUT_SECS),
            self.run_mirror_validation(manifest, mirror),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(MythraError::Upstream(format!(
                "timeout de validação do espelho ({VALIDATION_TIMEOUT_SECS}s)"
            ))),
        }
    }

    async fn run_mirror_validation(
        &self,
        manifest: &PluginManifest,
        mirror: &MirrorConfig,
    ) -> Result<MirrorValidationOutcome> {
        let mut isolated = manifest.clone();
        if isolated.mirrors.is_empty() {
            isolated.mirrors.push(mirror.clone());
        }
        for candidate in &mut isolated.mirrors {
            candidate.enabled = candidate.id == mirror.id;
        }
        if let Some(candidate) = isolated
            .mirrors
            .iter_mut()
            .find(|candidate| candidate.id == mirror.id)
        {
            candidate.enabled = true;
            candidate.validation_status = ValidationStatus::Pending;
        }
        let provider = DynamicPluginProvider::new_isolated(isolated, self.client.clone())?;
        let mut effective_types = if mirror.media_types.is_empty() {
            manifest.media_types.clone()
        } else {
            mirror.media_types.clone()
        };
        if effective_types.is_empty() {
            effective_types.push(manifest.fallback_media_type());
        }
        let has_video = manifest.has_capability(PluginCapability::Video);
        let has_reading = manifest.has_capability(PluginCapability::Reading);

        // 1) Espelhos de stream/embed (vídeo).
        if mirror.declares_action(PluginAction::Streams) {
            let (item, unit) = if is_kairou_mirror(mirror) {
                kairou_video_test(&effective_types)
            } else {
                canonical_video_test(&effective_types)
            };
            let streams = provider.validate_catalog_streams(&item, &unit).await?;
            let first_url = streams
                .first()
                .map(|stream| stream.url.clone())
                .unwrap_or_default();
            return Ok(MirrorValidationOutcome {
                message: format!(
                    "Streams extraídos com sucesso ({} fonte(s)); primeira: {}",
                    streams.len(),
                    first_url
                ),
                http_status: Some(200),
                streams_found: Some(streams.len()),
                pages_found: None,
            });
        }

        // 2) Espelhos de leitura com páginas (fluxo completo quando há busca,
        // detalhes e capítulos; senão teste direto de páginas).
        if has_reading && mirror.declares_action(PluginAction::Pages) {
            let test_type = effective_types
                .iter()
                .copied()
                .find(|kind| kind.is_reading())
                .unwrap_or(MediaType::Book);
            let full_flow = mirror.declares_action(PluginAction::Search)
                && mirror.declares_action(PluginAction::Details)
                && mirror.declares_action(PluginAction::Chapters);
            if full_flow {
                return self.validate_reading_flow(&provider, test_type, true).await;
            }
            let (item, unit) = canonical_reading_test(test_type);
            let pages = provider.validate_catalog_pages(&item, &unit).await?;
            return Ok(MirrorValidationOutcome {
                message: format!(
                    "Páginas de leitura extraídas com sucesso ({} página(s)).",
                    pages.len()
                ),
                http_status: Some(200),
                streams_found: None,
                pages_found: Some(pages.len()),
            });
        }

        // 3) Espelhos de capítulos (ex.: comick sem páginas próprias).
        if has_reading
            && mirror.declares_action(PluginAction::Chapters)
            && mirror.declares_action(PluginAction::Search)
            && mirror.declares_action(PluginAction::Details)
        {
            let test_type = effective_types
                .iter()
                .copied()
                .find(|kind| kind.is_reading())
                .unwrap_or(MediaType::Book);
            return self
                .validate_reading_flow(&provider, test_type, false)
                .await;
        }

        // 4) Espelhos de metadados/catálogo (ex.: OpenLibrary, TVMaze).
        if mirror.declares_action(PluginAction::Search) {
            let (query, test_type) = if has_video
                && !mirror.declares_action(PluginAction::Streams)
                && effective_types.contains(&MediaType::Series)
            {
                ("Game of Thrones", MediaType::Series)
            } else {
                canonical_catalog_test(&effective_types, has_video)
            };
            let items = MetadataProvider::search(&provider, query, Some(test_type)).await?;
            let first = items.first().ok_or_else(|| {
                MythraError::InvalidResponse(format!(
                    "Seletor vazio: busca de teste '{}' não retornou itens",
                    query
                ))
            })?;
            if mirror.declares_action(PluginAction::Details) {
                let details = MetadataProvider::get_details(&provider, &first.id).await?;
                if details.title.trim().is_empty() {
                    return Err(MythraError::InvalidResponse(
                        "Seletor vazio: detalhes sem título".to_owned(),
                    ));
                }
            }
            return Ok(MirrorValidationOutcome {
                message: format!(
                    "Busca/detalhes validados ({} item(ns) de teste).",
                    items.len()
                ),
                http_status: Some(200),
                streams_found: None,
                pages_found: None,
            });
        }

        Err(MythraError::InvalidInput(format!(
            "espelho '{}' não possui ação testável (streams, pages, chapters ou search)",
            mirror.id
        )))
    }

    async fn validate_reading_flow(
        &self,
        provider: &DynamicPluginProvider,
        test_type: MediaType,
        check_pages: bool,
    ) -> Result<MirrorValidationOutcome> {
        let query = canonical_reading_query(test_type);
        let items = MetadataProvider::search(provider, query, Some(test_type)).await?;
        let first = items.first().ok_or_else(|| {
            MythraError::InvalidResponse(format!(
                "Seletor vazio: busca de teste '{}' não retornou itens",
                query
            ))
        })?;
        let details = MetadataProvider::get_details(provider, &first.id).await?;
        let chapters = ReadingProvider::get_chapters(provider, &details.id).await?;
        let first_chapter = chapters.first().ok_or_else(|| {
            MythraError::InvalidResponse("Seletor vazio: nenhum capítulo extraído".to_owned())
        })?;
        // Unidades com `download_url` são formatos de download direto (PDF/EPUB)
        // no leitor; não precisam de endpoint `pages` para serem validadas.
        let download_only = matches!(
            first_chapter,
            crate::models::ContentUnit::Chapter {
                download_url: Some(url),
                ..
            } if !url.trim().is_empty()
        );
        if check_pages && !download_only {
            let pages = ReadingProvider::get_pages(provider, first_chapter.id()).await?;
            if pages.is_empty() {
                return Err(MythraError::InvalidResponse(
                    "Seletor vazio: nenhuma página extraída".to_owned(),
                ));
            }
            return Ok(MirrorValidationOutcome {
                message: format!(
                    "Leitura validada: {} capítulo(s), {} página(s) no primeiro capítulo.",
                    chapters.len(),
                    pages.len()
                ),
                http_status: Some(200),
                streams_found: None,
                pages_found: Some(pages.len()),
            });
        }
        if check_pages && download_only {
            return Ok(MirrorValidationOutcome {
                message: format!(
                    "Leitura validada: {} capítulo(s) com download direto no primeiro capítulo.",
                    chapters.len()
                ),
                http_status: Some(200),
                streams_found: None,
                pages_found: None,
            });
        }
        Ok(MirrorValidationOutcome {
            message: format!("Capítulos validados ({} capítulo(s)).", chapters.len()),
            http_status: Some(200),
            streams_found: None,
            pages_found: None,
        })
    }

    fn plugin_path(&self, id: &str) -> PathBuf {
        self.directory.join(format!("{id}.json"))
    }

    fn record_deleted_mirror(&self, plugin_id: &str, mirror_id: &str) {
        let mut guard = self
            .deleted_mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .entry(plugin_id.to_owned())
            .or_default()
            .insert(mirror_id.to_owned());
    }

    fn forget_deleted_mirror(&self, plugin_id: &str, mirror_id: &str) {
        let mut guard = self
            .deleted_mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(set) = guard.get_mut(plugin_id) {
            set.remove(mirror_id);
            if set.is_empty() {
                guard.remove(plugin_id);
            }
        }
    }

    fn clear_plugin_mirror_state(&self, plugin_id: &str) {
        self.deleted_mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(plugin_id);
        self.disabled_mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(plugin_id);
    }

    fn set_disabled_mirror_override(&self, plugin_id: &str, mirror_id: &str, enabled: bool) {
        let mut guard = self
            .disabled_mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if enabled {
            if let Some(set) = guard.get_mut(plugin_id) {
                set.remove(mirror_id);
                if set.is_empty() {
                    guard.remove(plugin_id);
                }
            }
        } else {
            guard
                .entry(plugin_id.to_owned())
                .or_default()
                .insert(mirror_id.to_owned());
        }
    }

    /// Restaura os espelhos oficiais padrão do plugin e limpa `deleted_mirrors`
    /// (e overrides ON/OFF) para que provedores oficiais possam voltar.
    pub async fn restore_default_mirrors(&self, plugin_id: &str) -> Result<InstalledPluginInfo> {
        validate_plugin_id(plugin_id)?;
        let mut installed = self.installed.write().await;
        if !installed.contains_key(plugin_id) {
            return Err(MythraError::NotFound(format!(
                "plugin '{plugin_id}' não está instalado"
            )));
        }
        self.clear_plugin_mirror_state(plugin_id);
        if let Some(official) = official_manifest(plugin_id) {
            let custom_mirrors: Vec<MirrorConfig> = installed
                .get(plugin_id)
                .map(|plugin| {
                    plugin
                        .manifest
                        .mirrors
                        .iter()
                        .filter(|mirror| mirror.custom)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            let mut next = official;
            for custom in custom_mirrors {
                if next.mirrors.iter().all(|mirror| mirror.id != custom.id) {
                    next.mirrors.push(custom);
                }
            }
            let previous_manifest = installed
                .get(plugin_id)
                .map(|plugin| plugin.manifest.clone())
                .expect("plugin verificado acima");
            {
                let plugin = installed
                    .get_mut(plugin_id)
                    .expect("plugin verificado acima");
                plugin.manifest = next;
            }
            if let Err(error) = installed
                .get(plugin_id)
                .expect("plugin verificado acima")
                .manifest
                .validate()
            {
                if let Some(plugin) = installed.get_mut(plugin_id) {
                    plugin.manifest = previous_manifest;
                }
                return Err(error);
            }
            let manifest = installed
                .get(plugin_id)
                .expect("plugin verificado acima")
                .manifest
                .clone();
            let enabled = installed
                .get(plugin_id)
                .expect("plugin verificado acima")
                .enabled;
            if let Err(error) = self.write_manifest(plugin_id, &manifest).await {
                if let Some(plugin) = installed.get_mut(plugin_id) {
                    plugin.manifest = previous_manifest;
                }
                return Err(error);
            }
            if let Err(error) = self.register_if_enabled(&manifest, enabled).await {
                if let Some(plugin) = installed.get_mut(plugin_id) {
                    plugin.manifest = previous_manifest.clone();
                }
                let _ = self.write_manifest(plugin_id, &previous_manifest).await;
                return Err(error);
            }
            if let Some(storage) = &self.storage {
                if let Ok(stored) = storage.list_plugin_mirrors(plugin_id).await {
                    for record in stored {
                        if !manifest
                            .mirrors
                            .iter()
                            .any(|mirror| mirror.id == record.mirror_id)
                        {
                            let _ = storage
                                .delete_plugin_mirror(plugin_id, &record.mirror_id)
                                .await;
                        }
                    }
                }
                for mirror in &manifest.mirrors {
                    let _ = self.persist_mirror_storage(plugin_id, mirror).await;
                }
            }
        }
        self.persist_state(&installed).await?;
        let info = installed
            .get(plugin_id)
            .map(InstalledPlugin::info)
            .ok_or_else(|| {
                MythraError::NotFound(format!("plugin '{plugin_id}' não está instalado"))
            })?;
        Ok(info)
    }

    async fn persist_state(&self, installed: &HashMap<String, InstalledPlugin>) -> Result<()> {
        let deleted_mirrors = self
            .deleted_mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let disabled_mirrors = self
            .disabled_mirrors
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let state = PluginStateFile {
            disabled: installed
                .iter()
                .filter(|(_, plugin)| !plugin.enabled)
                .map(|(id, _)| id.clone())
                .collect(),
            mirror_state_revision: CURRENT_MIRROR_STATE_REVISION,
            deleted_mirrors,
            disabled_mirrors,
        };
        let serialized = serde_json::to_string_pretty(&state).map_err(|error| {
            MythraError::Storage(format!(
                "não foi possível serializar o estado dos plugins: {error}"
            ))
        })?;
        let path = self.directory.join(STATE_FILE_NAME);
        tokio::fs::write(&path, serialized.as_bytes())
            .await
            .map_err(|error| {
                MythraError::Storage(format!(
                    "não foi possível salvar o estado dos plugins em '{}': {error}",
                    path.display()
                ))
            })
    }
}

struct MirrorValidationOutcome {
    message: String,
    http_status: Option<u16>,
    streams_found: Option<usize>,
    pages_found: Option<usize>,
}

fn endpoint_specs_mut(endpoint: &mut EndpointSpec) -> Vec<&mut SingleEndpointSpec> {
    match endpoint {
        EndpointSpec::Single(spec) => vec![spec],
        EndpointSpec::List(specs) => specs.iter_mut().collect(),
        EndpointSpec::Fallbacks(block) => block.fallbacks.iter_mut().collect(),
    }
}

fn slugify_mirror_id(name: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for character in name.chars() {
        let normalized = match character {
            'á' | 'à' | 'â' | 'ã' | 'ä' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            other => other.to_ascii_lowercase(),
        };
        if normalized.is_ascii_lowercase() || normalized.is_ascii_digit() {
            slug.push(normalized);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_owned();
    let slug = if slug.is_empty() {
        "provedor".to_owned()
    } else if !slug
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        format!("p-{slug}")
    } else {
        slug
    };
    slug.chars().take(48).collect()
}

fn short_error_message(error: &MythraError) -> String {
    let shorten = |message: &str| {
        let cleaned = message.split_whitespace().collect::<Vec<_>>().join(" ");
        if cleaned.chars().count() > 120 {
            format!("{}…", cleaned.chars().take(117).collect::<String>())
        } else {
            cleaned
        }
    };
    match error {
        MythraError::UpstreamStatus { status, .. } => format!("HTTP {status}"),
        MythraError::Upstream(message) => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("timeout") || lower.contains("timed out") {
                format!("Timeout {VALIDATION_TIMEOUT_SECS}s")
            } else if lower.contains("dns")
                || lower.contains("connect")
                || lower.contains("recus")
                || lower.contains("refused")
                || lower.contains("falha na requisição")
                || lower.contains("error sending request")
                || lower.contains("tls")
            {
                "DNS/Conexão recusada".to_owned()
            } else {
                shorten(message)
            }
        }
        MythraError::InvalidResponse(message) => {
            let lower = message.to_ascii_lowercase();
            if lower.contains("seletor vazio") {
                "Seletor vazio".to_owned()
            } else if lower.contains("desafio/cloudflare") || lower.contains("cloudflare") {
                "Desafio/Cloudflare".to_owned()
            } else {
                shorten(message)
            }
        }
        other => shorten(&other.to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn test_media_item(
    id: &str,
    title: &str,
    media_type: MediaType,
    tmdb_id: Option<&str>,
    imdb_id: Option<&str>,
    anilist_id: Option<&str>,
    alternative_titles: &[&str],
    year: u32,
) -> MediaItem {
    let mut external_ids = HashMap::new();
    if let Some(value) = tmdb_id {
        external_ids.insert("tmdb".to_owned(), value.to_owned());
        external_ids.insert("tmdb_id".to_owned(), value.to_owned());
    }
    if let Some(value) = imdb_id {
        external_ids.insert("imdb".to_owned(), value.to_owned());
        external_ids.insert("imdb_id".to_owned(), value.to_owned());
    }
    if let Some(value) = anilist_id {
        external_ids.insert("anilist".to_owned(), value.to_owned());
        external_ids.insert("anilist_id".to_owned(), value.to_owned());
    }
    MediaItem {
        id: id.to_owned(),
        external_ids,
        tmdb_id: tmdb_id.map(str::to_owned),
        imdb_id: imdb_id.map(str::to_owned),
        anilist_id: anilist_id.map(str::to_owned),
        title: title.to_owned(),
        synopsis: None,
        poster_url: None,
        banner_url: None,
        alternative_titles: alternative_titles
            .iter()
            .map(|title| (*title).to_owned())
            .collect(),
        year: Some(year),
        rating: None,
        language: None,
        cache_warning: None,
        media_type,
        provider_id: "test-catalog".to_owned(),
    }
}

fn is_kairou_mirror(mirror: &MirrorConfig) -> bool {
    mirror.id.eq_ignore_ascii_case("kairou")
        || mirror
            .specs_for(PluginAction::Streams)
            .iter()
            .any(|spec| spec.url_template.contains("kairou.space"))
}

fn kairou_video_test(media_types: &[MediaType]) -> (MediaItem, DirectUnitContext) {
    if media_types.is_empty() || media_types.contains(&MediaType::Movie) {
        (
            test_media_item(
                "tmdb:603",
                "Matrix",
                MediaType::Movie,
                Some("603"),
                Some("tt0133093"),
                None,
                &["The Matrix"],
                1999,
            ),
            DirectUnitContext {
                unit_id: Some("tmdb:603".to_owned()),
                season: Some(1),
                episode: Some(1.0),
                title: Some("Matrix".to_owned()),
            },
        )
    } else if media_types.contains(&MediaType::Series) {
        (
            test_media_item(
                "tmdb:tv:1396",
                "Breaking Bad",
                MediaType::Series,
                Some("1396"),
                Some("tt0903747"),
                None,
                &["Breaking Bad"],
                2008,
            ),
            DirectUnitContext {
                unit_id: Some("tmdb:tv:1396:S01E01".to_owned()),
                season: Some(1),
                episode: Some(1.0),
                title: Some("Piloto".to_owned()),
            },
        )
    } else {
        (
            test_media_item(
                "anilist:154587",
                "Frieren: Beyond Journey's End",
                MediaType::Anime,
                None,
                None,
                Some("154587"),
                &["Frieren: Beyond Journey's End", "Sousou no Frieren"],
                2023,
            ),
            DirectUnitContext {
                unit_id: Some("anilist:154587:S01E01".to_owned()),
                season: Some(1),
                episode: Some(1.0),
                title: Some("The Journey's End".to_owned()),
            },
        )
    }
}

fn canonical_video_test(media_types: &[MediaType]) -> (MediaItem, DirectUnitContext) {
    if media_types.is_empty() || media_types.contains(&MediaType::Movie) {
        (
            test_media_item(
                "tmdb:550",
                "Clube da Luta",
                MediaType::Movie,
                Some("550"),
                Some("tt0137523"),
                None,
                &["Fight Club"],
                1999,
            ),
            DirectUnitContext {
                unit_id: Some("tmdb:550".to_owned()),
                season: Some(1),
                episode: Some(1.0),
                title: Some("Clube da Luta".to_owned()),
            },
        )
    } else if media_types.contains(&MediaType::Series) {
        (
            test_media_item(
                "tmdb:tv:1399",
                "A Guerra dos Tronos",
                MediaType::Series,
                Some("1399"),
                Some("tt0944947"),
                None,
                &["Game of Thrones"],
                2011,
            ),
            DirectUnitContext {
                unit_id: Some("tmdb:tv:1399:S01E01".to_owned()),
                season: Some(1),
                episode: Some(1.0),
                title: Some("O Inverno Está Chegando".to_owned()),
            },
        )
    } else {
        (
            test_media_item(
                "anilist:1",
                "Cowboy Bebop",
                MediaType::Anime,
                None,
                Some("tt0213338"),
                Some("1"),
                &["Cowboy Bebop"],
                1998,
            ),
            DirectUnitContext {
                unit_id: Some("anilist:1:S01E01".to_owned()),
                season: Some(1),
                episode: Some(1.0),
                title: Some("Asteroid Blues".to_owned()),
            },
        )
    }
}

fn canonical_reading_test(media_type: MediaType) -> (MediaItem, DirectUnitContext) {
    match media_type {
        MediaType::Manga | MediaType::Manhwa => (
            test_media_item(
                "anilist:1",
                "Frieren",
                media_type,
                None,
                None,
                Some("1"),
                &["Sousou no Frieren"],
                2023,
            ),
            DirectUnitContext {
                unit_id: Some("1".to_owned()),
                season: None,
                episode: None,
                title: Some("Frieren".to_owned()),
            },
        ),
        _ => {
            let mut item = test_media_item(
                "book:84",
                "Frankenstein",
                MediaType::Book,
                None,
                None,
                None,
                &["Frankenstein; or, The Modern Prometheus"],
                1818,
            );
            item.external_ids
                .insert("ia".to_owned(), "frankenstein".to_owned());
            item.external_ids
                .insert("ia_id".to_owned(), "frankenstein".to_owned());
            (
                item,
                DirectUnitContext {
                    unit_id: Some("frankenstein".to_owned()),
                    season: None,
                    episode: None,
                    title: Some("Frankenstein".to_owned()),
                },
            )
        }
    }
}

fn canonical_reading_query(media_type: MediaType) -> &'static str {
    match media_type {
        MediaType::Manga | MediaType::Manhwa => "frieren",
        _ => "frankenstein",
    }
}

fn canonical_catalog_test(media_types: &[MediaType], has_video: bool) -> (&'static str, MediaType) {
    if has_video {
        let (item, _) = canonical_video_test(media_types);
        return (
            match item.media_type {
                MediaType::Movie => "Clube da Luta",
                MediaType::Series => "Game of Thrones",
                MediaType::Anime => "Cowboy Bebop",
                _ => "Clube da Luta",
            },
            item.media_type,
        );
    }
    let media_type = media_types
        .iter()
        .copied()
        .find(|kind| kind.is_reading())
        .unwrap_or(MediaType::Book);
    (canonical_reading_query(media_type), media_type)
}

async fn register_provider(
    registry: &Arc<RwLock<ProviderRegistry>>,
    manifest: PluginManifest,
    client: Client,
    storage: Option<Arc<dyn StorageRepository>>,
) -> Result<()> {
    let provider =
        Arc::new(DynamicPluginProvider::new(manifest.clone(), client)?.with_storage(storage));
    let mut guard = registry.write().await;

    if manifest.has_capability(PluginCapability::Metadata) {
        guard.register_metadata_external(provider.clone());
    }
    if manifest.has_capability(PluginCapability::Video) {
        guard.register_video_external(provider.clone());
    }
    if manifest.has_capability(PluginCapability::Reading) {
        guard.register_reading_external(provider);
    }

    Ok(())
}

async fn unregister_provider(registry: &Arc<RwLock<ProviderRegistry>>, id: &str) -> bool {
    registry.write().await.unregister(id)
}

async fn collect_manifest_paths(directory: &Path) -> Result<Vec<PathBuf>> {
    let mut entries = tokio::fs::read_dir(directory).await.map_err(|error| {
        MythraError::Storage(format!(
            "não foi possível ler o diretório de plugins '{}': {error}",
            directory.display()
        ))
    })?;

    let mut paths = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|error| {
        MythraError::Storage(format!(
            "erro ao iterar o diretório de plugins '{}': {error}",
            directory.display()
        ))
    })? {
        let path = entry.path();
        let is_file = entry
            .file_type()
            .await
            .map(|file_type| file_type.is_file())
            .unwrap_or(false);
        if !is_file {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if file_name.starts_with('.') || !file_name.to_ascii_lowercase().ends_with(".json") {
            continue;
        }
        paths.push(path);
    }

    Ok(paths)
}

async fn read_plugin_state(directory: &Path) -> PluginStateFile {
    let path = directory.join(STATE_FILE_NAME);
    match tokio::fs::read_to_string(&path).await {
        Ok(raw) => match serde_json::from_str::<PluginStateFile>(&raw) {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(
                    file = %path.display(),
                    %error,
                    "arquivo de estado de plugins inválido; assumindo todos habilitados"
                );
                PluginStateFile::default()
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => PluginStateFile::default(),
        Err(error) => {
            tracing::warn!(
                file = %path.display(),
                %error,
                "não foi possível ler o estado de plugins; assumindo todos habilitados"
            );
            PluginStateFile::default()
        }
    }
}

async fn read_remote_limited(response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            MythraError::Upstream(format!("erro ao ler o manifesto remoto de plugin: {error}"))
        })?;
        if body.len().saturating_add(chunk.len()) > limit {
            return Err(MythraError::InvalidInput(format!(
                "manifesto remoto excedeu o limite de {limit} bytes"
            )));
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::StorageRepository;
    use axum::extract::State;
    use axum::http::StatusCode;
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use serde_json::json;
    use std::sync::Arc as StdArc;
    use tokio::net::TcpListener;
    use tokio::task::JoinHandle;

    fn test_client() -> Client {
        Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap()
    }

    async fn spawn_mock() -> (String, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let base = StdArc::new(format!("http://{address}"));
        let app = Router::new().fallback(get(mock_handler)).with_state(base);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{address}"), handle)
    }

    async fn mock_handler(State(base): State<StdArc<String>>, uri: axum::http::Uri) -> Response {
        match uri.path() {
            "/catalog" => Json(json!({
                "items": [
                    {"id": "p1", "title": "Plugin Result", "type": "book"}
                ]
            }))
            .into_response(),
            "/item/p1" => Json(json!({
                "id": "p1",
                "title": "Plugin Result",
                "type": "book",
                "description": "Detalhes vindos do plugin"
            }))
            .into_response(),
            "/manifest.json" => Json(remote_manifest_value(base.as_str())).into_response(),
            "/streams" => Json(json!({
                "url": "https://cdn.example/test.mp4",
                "quality": "1080p",
                "format": "mp4"
            }))
            .into_response(),
            _ => (StatusCode::NOT_FOUND, "not found").into_response(),
        }
    }

    fn local_manifest_value(base: &str) -> serde_json::Value {
        json!({
            "id": "local-plugin",
            "name": "Local Plugin",
            "version": "1.2.3",
            "author": "Mythra Tests",
            "description": "Plugin instalado via JSON",
            "capabilities": ["metadata"],
            "default_media_type": "book",
            "endpoints": {
                "search": {
                    "url_template": format!("{base}/catalog?q={{query}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/items",
                        "fields": { "id": "id", "title": "title", "media_type": "type" }
                    }
                },
                "details": {
                    "url_template": format!("{base}/item/{{id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title", "synopsis": "description", "media_type": "type" }
                    }
                }
            }
        })
    }

    fn remote_manifest_value(base: &str) -> serde_json::Value {
        let mut value = local_manifest_value(base);
        value["id"] = json!("remote-plugin");
        value["name"] = json!("Remote Plugin");
        value
    }

    #[tokio::test]
    async fn install_toggle_persist_reload_and_uninstall_dynamic_provider() {
        let (base, server) = spawn_mock().await;
        let directory = tempfile::tempdir().unwrap();
        let client = test_client();
        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));

        let manager = PluginManager::load(directory.path(), Arc::clone(&registry), client.clone())
            .await
            .unwrap();
        assert!(manager.list_plugins().await.is_empty());

        // Instalação a partir do JSON.
        let info = manager
            .install_from_json(&local_manifest_value(&base).to_string())
            .await
            .unwrap();
        assert_eq!(info.id, "local-plugin");
        assert_eq!(info.version, "1.2.3");
        assert_eq!(info.capabilities, vec![PluginCapability::Metadata]);
        assert!(info.enabled);
        assert!(directory.path().join("local-plugin.json").is_file());

        let listed = manager.list_plugins().await;
        assert_eq!(listed.len(), 1);

        // Registro reflete imediatamente a instalação e a busca usa o plugin.
        let catalog = registry.read().await.clone().catalog();
        assert_eq!(catalog.metadata.len(), 1);
        assert_eq!(catalog.metadata[0].id, "local-plugin");
        assert_eq!(catalog.metadata[0].name, "Local Plugin");

        let registry_snapshot = registry.read().await.clone();
        // Busca Catalog-First global: extensões externas de vídeo/mangá ficam
        // fora, mas o catálogo externo de livros participa de `type=book` para
        // que Open Library/Archive/Gutendex/Google Books participem de `type=book`.
        let global_books = registry_snapshot
            .search("qualquer", Some(crate::models::MediaType::Book))
            .await
            .unwrap();
        assert_eq!(global_books.len(), 1);
        assert_eq!(global_books[0].provider_id, "local-plugin");
        assert!(registry_snapshot
            .search("qualquer", Some(crate::models::MediaType::Movie))
            .await
            .unwrap()
            .is_empty());
        // Também pode ser consultada explicitamente por filtro de provedor.
        let results = registry_snapshot
            .search_filtered(
                "qualquer",
                Some(crate::models::MediaType::Book),
                Some(&["local-plugin".to_owned()]),
            )
            .await
            .unwrap();
        assert_eq!(results.len(), 1);
        let plugin_item = &results[0];
        assert_eq!(plugin_item.provider_id, "local-plugin");
        assert_eq!(plugin_item.id, "p1");
        assert_eq!(plugin_item.title, "Plugin Result");
        assert_eq!(plugin_item.media_type, crate::models::MediaType::Book);

        let details = registry_snapshot
            .get_details("local-plugin", "p1")
            .await
            .unwrap();
        assert_eq!(details.title, "Plugin Result");

        // Desativação em runtime remove do registro.
        let disabled = manager.toggle_plugin("local-plugin", false).await.unwrap();
        assert!(!disabled.enabled);
        let catalog = registry.read().await.clone().catalog();
        assert!(catalog.metadata.is_empty());
        assert!(catalog.video.is_empty());
        assert!(catalog.reading.is_empty());
        let snapshot = registry.read().await.clone();
        assert!(snapshot
            .search("qualquer", Some(crate::models::MediaType::Book))
            .await
            .unwrap()
            .is_empty());

        // Recarrega em uma nova instância: o estado desativado persiste.
        drop(manager);
        let registry2 = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager2 =
            PluginManager::load(directory.path(), Arc::clone(&registry2), client.clone())
                .await
                .unwrap();
        let reloaded = manager2.list_plugins().await;
        assert_eq!(reloaded.len(), 1);
        assert!(!reloaded[0].enabled);
        assert!(registry2.read().await.clone().catalog().metadata.is_empty());

        // Reativação em runtime volta a registrar.
        let enabled = manager2.toggle_plugin("local-plugin", true).await.unwrap();
        assert!(enabled.enabled);
        let registry2_snapshot = registry2.read().await.clone();
        assert_eq!(registry2_snapshot.catalog().metadata.len(), 1);

        // Instalação a partir de URL remota.
        let remote = manager2
            .install_from_url(&format!("{base}/manifest.json"))
            .await
            .unwrap();
        assert_eq!(remote.id, "remote-plugin");
        assert!(remote.enabled);
        assert!(directory.path().join("remote-plugin.json").is_file());
        assert_eq!(manager2.list_plugins().await.len(), 2);
        assert_eq!(registry2.read().await.clone().catalog().metadata.len(), 2);

        // Remove o plugin remoto.
        manager2.uninstall_plugin("remote-plugin").await.unwrap();
        assert!(!directory.path().join("remote-plugin.json").exists());
        assert_eq!(manager2.list_plugins().await.len(), 1);
        assert_eq!(registry2.read().await.clone().catalog().metadata.len(), 1);

        // Remove o plugin local: arquivo some e registro fica vazio.
        manager2.uninstall_plugin("local-plugin").await.unwrap();
        assert!(!directory.path().join("local-plugin.json").exists());
        assert!(manager2.list_plugins().await.is_empty());
        let catalog = registry2.read().await.clone().catalog();
        assert!(catalog.metadata.is_empty());
        assert!(catalog.video.is_empty());
        assert!(catalog.reading.is_empty());
        assert!(matches!(
            manager2.uninstall_plugin("local-plugin").await,
            Err(MythraError::NotFound(_))
        ));
        assert!(matches!(
            manager2.toggle_plugin("nao-existe", true).await,
            Err(MythraError::NotFound(_))
        ));

        server.abort();
    }

    fn stream_manifest_value(base: &str) -> serde_json::Value {
        json!({
            "id": "mirror-plugin",
            "name": "Mirror Plugin",
            "version": "1.0.0",
            "capabilities": ["metadata", "video"],
            "default_media_type": "movie",
            "requires_ids": ["tmdb_id", "imdb_id"],
            "endpoints": {
                "search": {
                    "url_template": format!("{base}/catalog?q={{query}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/items",
                        "fields": { "id": "id", "title": "title", "media_type": "type" }
                    }
                },
                "details": {
                    "url_template": format!("{base}/item/{{id}}"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "id": "id", "title": "title", "media_type": "type" }
                    }
                },
                "episodes": {
                    "url_template": format!("{base}/item/{{id}}/episodes"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "/episodes",
                        "fields": { "id": "id", "title": "title" }
                    }
                },
                "streams": {
                    "url_template": format!("{base}/streams?default=1"),
                    "extractor": {
                        "type": "json_path",
                        "root_path": "",
                        "fields": { "url": "url", "quality": "quality", "format": "format" }
                    }
                }
            }
        })
    }

    #[tokio::test]
    async fn mirror_crud_validation_persists_json_and_sqlite_and_respects_runtime_flags() {
        let (base, server) = spawn_mock().await;
        let directory = tempfile::tempdir().unwrap();
        let storage: Arc<dyn StorageRepository> = Arc::new(
            crate::storage::SqliteStorage::open_in_memory()
                .await
                .unwrap(),
        );
        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager = PluginManager::load_with_storage(
            directory.path(),
            Arc::clone(&registry),
            test_client(),
            Some(Arc::clone(&storage)),
        )
        .await
        .unwrap();
        let installed = manager
            .install_from_json(&stream_manifest_value(&base).to_string())
            .await
            .unwrap();
        assert!(!installed.mirrors.is_empty());
        // Legado materializado: todos os endpoints do host viraram um espelho.
        assert!(installed
            .mirrors
            .iter()
            .all(|mirror| mirror.validation_status == ValidationStatus::Pending));

        let added = manager
            .add_mirror(
                "mirror-plugin",
                AddMirrorInput {
                    name: "Meu Provedor".to_owned(),
                    url_template: Some(format!("{base}/streams?tmdb={{tmdb_id}}&imdb={{imdb_id}}")),
                    media_types: vec![MediaType::Movie],
                    headers: HashMap::from([("X-Test".to_owned(), "1".to_owned())]),
                    ..AddMirrorInput::default()
                },
            )
            .await
            .unwrap();
        let custom = added
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "meu-provedor")
            .expect("espelho customizado");
        assert!(custom.enabled);
        assert!(custom.custom);
        assert_eq!(custom.validation_status, ValidationStatus::Pending);
        assert_eq!(custom.headers.get("X-Test").map(String::as_str), Some("1"));

        // ON/OFF é persistido e refletido no runtime/registro.
        let disabled = manager
            .update_mirror(
                "mirror-plugin",
                "meu-provedor",
                UpdateMirrorInput {
                    enabled: Some(false),
                    ..UpdateMirrorInput::default()
                },
            )
            .await
            .unwrap();
        assert!(
            !disabled
                .mirrors
                .iter()
                .find(|mirror| mirror.id == "meu-provedor")
                .unwrap()
                .enabled
        );
        let enabled = manager
            .update_mirror(
                "mirror-plugin",
                "meu-provedor",
                UpdateMirrorInput {
                    enabled: Some(true),
                    ..UpdateMirrorInput::default()
                },
            )
            .await
            .unwrap();
        assert!(
            enabled
                .mirrors
                .iter()
                .find(|mirror| mirror.id == "meu-provedor")
                .unwrap()
                .enabled
        );

        // Validação real do espelho: sucesso -> validated.
        let report = manager
            .validate_mirror("mirror-plugin", "meu-provedor")
            .await
            .unwrap();
        assert!(report.ok, "validação falhou: {report:?}");
        assert_eq!(report.validation_status, ValidationStatus::Validated);
        assert_eq!(report.streams_found, Some(1));
        assert!(report.last_validated_at.is_some());
        assert!(report.last_error.is_none());

        // Editar URL reinicia para pending; URL quebrada -> failed + HTTP 404.
        let edited = manager
            .update_mirror(
                "mirror-plugin",
                "meu-provedor",
                UpdateMirrorInput {
                    url_template: Some(format!("{base}/broken?tmdb={{tmdb_id}}")),
                    ..UpdateMirrorInput::default()
                },
            )
            .await
            .unwrap();
        let edited_mirror = edited
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "meu-provedor")
            .unwrap();
        assert_eq!(edited_mirror.validation_status, ValidationStatus::Pending);
        assert!(edited_mirror.last_validated_at.is_none());
        let failed = manager
            .validate_mirror("mirror-plugin", "meu-provedor")
            .await
            .unwrap();
        assert!(!failed.ok);
        assert_eq!(failed.validation_status, ValidationStatus::Failed);
        assert_eq!(failed.last_error.as_deref(), Some("HTTP 404"));

        // Persistência no SQLite e no JSON do plugin.
        let stored = storage.list_plugin_mirrors("mirror-plugin").await.unwrap();
        let stored_custom = stored
            .iter()
            .find(|record| record.mirror_id == "meu-provedor")
            .expect("espelho no SQLite");
        assert_eq!(stored_custom.validation_status, "failed");
        assert_eq!(stored_custom.last_error.as_deref(), Some("HTTP 404"));
        let saved_json: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(directory.path().join("mirror-plugin.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        let json_mirror = saved_json["mirrors"]
            .as_array()
            .unwrap()
            .iter()
            .find(|mirror| mirror["id"] == "meu-provedor")
            .unwrap();
        assert_eq!(json_mirror["validation_status"], "failed");
        assert_eq!(json_mirror["enabled"], true);

        // Runtime respeita enabled=false: com o único espelho de streams OFF,
        // a resolução falha sem sequer consultar o servidor.
        manager
            .update_mirror(
                "mirror-plugin",
                "meu-provedor",
                UpdateMirrorInput {
                    enabled: Some(false),
                    ..UpdateMirrorInput::default()
                },
            )
            .await
            .unwrap();
        for mirror in installed.mirrors {
            if mirror.id != "meu-provedor" {
                let _ = manager
                    .update_mirror(
                        "mirror-plugin",
                        &mirror.id,
                        UpdateMirrorInput {
                            enabled: Some(false),
                            ..UpdateMirrorInput::default()
                        },
                    )
                    .await
                    .unwrap();
            }
        }
        let snapshot = registry.read().await.clone();
        let error = snapshot
            .get_streams("mirror-plugin", "ep-1")
            .await
            .expect_err("todos os espelhos OFF deveriam falhar");
        assert!(
            error.to_string().contains("desativados")
                || error.to_string().contains("nenhum espelho habilitado"),
            "{error}"
        );

        // Recarregar com SQLite restaura o estado do espelho customizado.
        drop(manager);
        let registry2 = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager2 = PluginManager::load_with_storage(
            directory.path(),
            registry2,
            test_client(),
            Some(Arc::clone(&storage)),
        )
        .await
        .unwrap();
        let reloaded = manager2.list_plugins().await;
        let reloaded_mirror = reloaded[0]
            .mirrors
            .iter()
            .find(|mirror| mirror.id == "meu-provedor")
            .unwrap();
        assert_eq!(reloaded_mirror.validation_status, ValidationStatus::Failed);
        assert!(!reloaded_mirror.enabled);

        // Remover espelho customizado apaga do manifesto e do SQLite.
        let removed = manager2
            .remove_mirror("mirror-plugin", "meu-provedor")
            .await
            .unwrap();
        assert!(removed
            .mirrors
            .iter()
            .all(|mirror| mirror.id != "meu-provedor"));
        assert!(storage
            .list_plugin_mirrors("mirror-plugin")
            .await
            .unwrap()
            .iter()
            .all(|record| record.mirror_id != "meu-provedor"));

        server.abort();
    }

    #[tokio::test]
    async fn rejects_invalid_and_duplicate_manifests_and_skips_broken_files_on_load() {
        let (base, server) = spawn_mock().await;
        let directory = tempfile::tempdir().unwrap();
        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));

        // Arquivo inválido pré-existente não impede o carregamento.
        tokio::fs::write(directory.path().join("broken.json"), "{ não é json")
            .await
            .unwrap();
        // Arquivo oculto (estado) e não-JSON são ignorados.
        tokio::fs::write(directory.path().join("notes.txt"), "ignorar")
            .await
            .unwrap();

        let manager = PluginManager::load(directory.path(), Arc::clone(&registry), test_client())
            .await
            .unwrap();
        assert!(manager.list_plugins().await.is_empty());

        assert!(matches!(
            manager.install_from_json("{}").await,
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            manager.install_from_json("não é json").await,
            Err(MythraError::InvalidInput(_))
        ));
        assert!(!directory.path().join("local-plugin.json").exists());

        let manifest = local_manifest_value(&base).to_string();
        manager.install_from_json(&manifest).await.unwrap();
        let err = manager.install_from_json(&manifest).await.unwrap_err();
        assert!(matches!(err, MythraError::InvalidInput(_)));
        assert!(err.to_string().contains("já está instalado"));

        // URL inválida / inexistente.
        assert!(matches!(
            manager
                .install_from_url("ftp://example.com/manifest.json")
                .await,
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            manager
                .install_from_url(&format!("{base}/missing.json"))
                .await,
            Err(MythraError::UpstreamStatus { status: 404, .. })
        ));

        // Ids fora do formato não alcançam arquivos arbitrários.
        assert!(matches!(
            manager.toggle_plugin("../local-plugin", false).await,
            Err(MythraError::InvalidInput(_))
        ));
        assert!(matches!(
            manager.uninstall_plugin("../local-plugin").await,
            Err(MythraError::InvalidInput(_))
        ));

        server.abort();
    }

    #[tokio::test]
    async fn official_manifest_migration_resets_stale_on_state_and_preserves_later_toggles() {
        let directory = tempfile::tempdir().unwrap();
        let storage: Arc<dyn StorageRepository> = Arc::new(
            crate::storage::SqliteStorage::open_in_memory()
                .await
                .unwrap(),
        );
        let manifest = json!({
            "id": "niche-migration-test",
            "name": "Migração",
            "version": "1.0.0",
            "author": "Mythra",
            "description": "teste de migração",
            "capabilities": ["video"],
            "media_types": ["movie"],
            "requires_ids": ["tmdb_id"],
            "mirrors": [{
                "id": "m",
                "name": "m",
                "enabled": false,
                "mode": "embed",
                "validation_status": "validated",
                "media_types": ["movie"],
                "url_template": "https://example.com/movie/{tmdb_id}",
                "endpoints": {
                    "streams": {
                        "fallbacks": [{
                            "url_template": "https://example.com/movie/{tmdb_id}",
                            "method": "GET",
                            "extractor": {
                                "type": "html_css",
                                "item_selector": "video",
                                "fields": { "url": { "selector": "video", "attribute": "src" } }
                            }
                        }]
                    }
                }
            }]
        });
        tokio::fs::write(
            directory.path().join("niche-migration-test.json"),
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(directory.path().join(".state.json"), r#"{"disabled":[]}"#)
            .await
            .unwrap();
        storage
            .upsert_plugin_mirror(&StoredPluginMirror {
                plugin_id: "niche-migration-test".to_owned(),
                mirror_id: "m".to_owned(),
                name: "m".to_owned(),
                enabled: true,
                validation_status: "failed".to_owned(),
                last_validated_at: None,
                last_error: Some("estado antigo".to_owned()),
                config_json: "{}".to_owned(),
                updated_at: now_rfc3339(),
            })
            .await
            .unwrap();

        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager = PluginManager::load_with_storage(
            directory.path(),
            Arc::clone(&registry),
            test_client(),
            Some(Arc::clone(&storage)),
        )
        .await
        .unwrap();
        let plugins = manager.list_plugins().await;
        let mirror = &plugins[0].mirrors[0];
        assert!(!mirror.enabled, "manifesto oficial OFF deve prevalecer");
        assert_eq!(mirror.validation_status, ValidationStatus::Validated);
        let stored = storage
            .list_plugin_mirrors("niche-migration-test")
            .await
            .unwrap();
        assert!(!stored[0].enabled);
        assert_eq!(stored[0].validation_status, "validated");
        let state_raw = tokio::fs::read_to_string(directory.path().join(".state.json"))
            .await
            .unwrap();
        let state: serde_json::Value = serde_json::from_str(&state_raw).unwrap();
        assert_eq!(
            state["mirror_state_revision"],
            json!(CURRENT_MIRROR_STATE_REVISION)
        );

        // Depois da migração, toggles do usuário continuam persistindo.
        manager
            .update_mirror(
                "niche-migration-test",
                "m",
                UpdateMirrorInput {
                    enabled: Some(true),
                    ..UpdateMirrorInput::default()
                },
            )
            .await
            .unwrap();
        drop(manager);
        let registry2 = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager2 = PluginManager::load_with_storage(
            directory.path(),
            registry2,
            test_client(),
            Some(Arc::clone(&storage)),
        )
        .await
        .unwrap();
        let reloaded = manager2.list_plugins().await;
        assert!(reloaded[0].mirrors[0].enabled);
    }

    #[tokio::test]
    async fn embed_mirror_validation_accepts_http_200_player_html_without_empty_selector_error() {
        let seen = StdArc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_handler = StdArc::clone(&seen);
        let app = Router::new().route(
            "/serie/{tmdb_id}/{season}/{episode}",
            get(move |uri: axum::http::Uri| {
                let seen = StdArc::clone(&seen_handler);
                async move {
                    seen.lock().unwrap().push(uri.to_string());
                    (
                        [("content-type", "text/html; charset=utf-8")],
                        r#"<!doctype html><html><body><div id="player"></div><script>window.__PLAYER__ = { sources: [] };</script></body></html>"#,
                    )
                        .into_response()
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = format!("http://{address}");

        let directory = tempfile::tempdir().unwrap();
        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager = PluginManager::load(directory.path(), registry, test_client())
            .await
            .unwrap();
        let manifest = json!({
            "id": "embed-validation",
            "name": "Embed Validation",
            "version": "1.0.0",
            "author": "Mythra Tests",
            "description": "Validação de espelho embed",
            "capabilities": ["video"],
            "default_media_type": "series",
            "media_types": ["series"],
            "requires_ids": ["tmdb_id", "imdb_id"],
            "mirrors": [
                {
                    "id": "embed-mirror",
                    "name": "embed-mirror",
                    "enabled": true,
                    "mode": "embed",
                    "validation_status": "pending",
                    "media_types": ["series"],
                    "endpoints": {
                        "streams": {
                            "fallbacks": [
                                {
                                    "url_template": format!(
                                        "{base}/serie/{{tmdb_id}}/{{season}}/{{episode}}"
                                    ),
                                    "method": "GET",
                                    "min_timeout_ms": 8000,
                                    "extractor": {
                                        "type": "html_css",
                                        "item_selector": "iframe, video, source",
                                        "fields": {
                                            "url": {
                                                "selector": "iframe, video, source",
                                                "attribute": "src"
                                            }
                                        }
                                    }
                                }
                            ]
                        }
                    }
                }
            ]
        });
        manager
            .install_from_json(&manifest.to_string())
            .await
            .unwrap();
        let report = manager
            .validate_mirror("embed-validation", "embed-mirror")
            .await
            .unwrap();
        assert!(report.ok, "validação embed falhou: {report:?}");
        assert_eq!(report.validation_status, ValidationStatus::Validated);
        assert_eq!(report.streams_found, Some(1));
        assert!(report.message.contains(&format!("{base}/serie/1399/1/1")));
        assert!(!report.message.to_lowercase().contains("seletor vazio"));
        assert_eq!(
            seen.lock().unwrap().clone(),
            vec!["/serie/1399/1/1".to_owned()]
        );

        server.abort();
    }
    #[tokio::test]
    async fn official_migration_removes_stale_mirror_from_manifest_and_sqlite() {
        let directory = tempfile::tempdir().unwrap();
        let storage: Arc<dyn StorageRepository> = Arc::new(
            crate::storage::SqliteStorage::open_in_memory()
                .await
                .unwrap(),
        );
        let raw = include_str!("../../plugins-catalog/niche-anime.json");
        let mut value: serde_json::Value = serde_json::from_str(raw).unwrap();
        let mut stale = value["mirrors"][0].clone();
        stale["id"] = json!("stale-mirror");
        stale["name"] = json!("stale-mirror");
        value["mirrors"].as_array_mut().unwrap().push(stale);
        tokio::fs::write(
            directory.path().join("niche-anime.json"),
            serde_json::to_string_pretty(&value).unwrap(),
        )
        .await
        .unwrap();
        tokio::fs::write(
            directory.path().join(".state.json"),
            r#"{"disabled":[],"mirror_state_revision":3}"#,
        )
        .await
        .unwrap();
        storage
            .upsert_plugin_mirror(&StoredPluginMirror {
                plugin_id: "niche-anime".to_owned(),
                mirror_id: "stale-mirror".to_owned(),
                name: "stale-mirror".to_owned(),
                enabled: true,
                validation_status: "failed".to_owned(),
                last_validated_at: None,
                last_error: Some("old".to_owned()),
                config_json: "{}".to_owned(),
                updated_at: now_rfc3339(),
            })
            .await
            .unwrap();

        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager = PluginManager::load_with_storage(
            directory.path(),
            Arc::clone(&registry),
            test_client(),
            Some(Arc::clone(&storage)),
        )
        .await
        .unwrap();
        let plugins = manager.list_plugins().await;
        assert!(plugins[0]
            .mirrors
            .iter()
            .all(|mirror| mirror.id != "stale-mirror"));
        assert!(storage
            .list_plugin_mirrors("niche-anime")
            .await
            .unwrap()
            .iter()
            .all(|mirror| mirror.mirror_id != "stale-mirror"));
        let manifest = tokio::fs::read_to_string(directory.path().join("niche-anime.json"))
            .await
            .unwrap();
        assert!(!manifest.contains("stale-mirror"));
        let state: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(directory.path().join(".state.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            state["mirror_state_revision"],
            json!(CURRENT_MIRROR_STATE_REVISION)
        );
    }

    #[tokio::test]
    async fn deleted_mirror_is_not_resurrected_until_restore_default_mirrors() {
        let directory = tempfile::tempdir().unwrap();
        let storage: Arc<dyn StorageRepository> = Arc::new(
            crate::storage::SqliteStorage::open_in_memory()
                .await
                .unwrap(),
        );
        let raw = include_str!("../../plugins-catalog/niche-anime.json");
        tokio::fs::write(directory.path().join("niche-anime.json"), raw)
            .await
            .unwrap();
        let registry = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager = PluginManager::load_with_storage(
            directory.path(),
            Arc::clone(&registry),
            test_client(),
            Some(Arc::clone(&storage)),
        )
        .await
        .unwrap();
        let info = manager
            .remove_mirror("niche-anime", "kairou")
            .await
            .unwrap();
        assert!(info.mirrors.iter().all(|mirror| mirror.id != "kairou"));
        let state: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(directory.path().join(".state.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(state["deleted_mirrors"]["niche-anime"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "kairou"));
        assert!(storage
            .list_plugin_mirrors("niche-anime")
            .await
            .unwrap()
            .iter()
            .all(|mirror| mirror.mirror_id != "kairou"));
        drop(manager);

        let registry2 = Arc::new(RwLock::new(ProviderRegistry::new()));
        let manager2 = PluginManager::load_with_storage(
            directory.path(),
            Arc::clone(&registry2),
            test_client(),
            Some(Arc::clone(&storage)),
        )
        .await
        .unwrap();
        let reloaded = manager2.list_plugins().await;
        assert!(
            reloaded[0]
                .mirrors
                .iter()
                .all(|mirror| mirror.id != "kairou"),
            "espelho excluído não pode ser ressuscitado pela reconciliação"
        );
        let manifest = tokio::fs::read_to_string(directory.path().join("niche-anime.json"))
            .await
            .unwrap();
        assert!(!manifest.contains("\"id\": \"kairou\""));

        let restored = manager2
            .restore_default_mirrors("niche-anime")
            .await
            .unwrap();
        assert!(restored.mirrors.iter().any(|mirror| mirror.id == "kairou"));
        assert!(storage
            .list_plugin_mirrors("niche-anime")
            .await
            .unwrap()
            .iter()
            .any(|mirror| mirror.mirror_id == "kairou"));
        let state_after: serde_json::Value = serde_json::from_str(
            &tokio::fs::read_to_string(directory.path().join(".state.json"))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            state_after["deleted_mirrors"].get("niche-anime").is_none()
                || state_after["deleted_mirrors"]["niche-anime"]
                    .as_array()
                    .is_some_and(|items| items.is_empty())
        );
    }
}
