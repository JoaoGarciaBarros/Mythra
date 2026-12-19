//! # Mythra Core Engine
//!
//! Biblioteca modular e agnóstica de interface para unificar **vídeo** (filmes,
//! séries, animes) e **leitura** (mangás, manhwas, livros) em uma única
//! biblioteca local-first.
//!
//! Principais blocos:
//!
//! * [`models`] — modelos unificados de mídia, unidades, streams, páginas e progresso.
//! * [`traits`] — contratos extensíveis de provedores (`MetadataProvider`,
//!   `VideoProvider`, `ReadingProvider`).
//! * [`registry`] — registro central de provedores ativos e orquestração de buscas.
//! * [`storage`] — persistência local-first em SQLite com gancho de sincronização.
//! * [`proxy`] — proxy HTTP com streaming, CORS e reescrita de playlists HLS.
//! * [`providers`] - implementações prontas (TMDB, Cinemeta e AniList).
//! * [`plugins`] — plugins externos declarativos (manifesto JSON + runtime
//!   `json_path`/`html_css` + gerente persistente com registro dinâmico).
//! * [`server`] — montagem do router Axum (API REST + proxy), reutilizada pelo
//!   binário standalone (`mythra_server`) e pelo servidor embutido no Tauri.
//!
//! O binário de desenvolvimento (`mythra_server`) expõe esta biblioteca via REST
//! JSON na porta `8787` para testes no navegador. Aplicativos empacotados com
//! Tauri chamam [`start_embedded_server`], que sobe o mesmo router em uma porta
//! dinâmica (`127.0.0.1:0`) dentro do próprio processo.
//!
//! ## Compatibilidade
//!
//! O cliente HTTP usa `reqwest` com `rustls` (sem OpenSSL). O SQLite é embutido
//! via `rusqlite/bundled`, evitando dependências externas em Desktop e Android.

pub mod circuit_breaker;
pub mod downloads;
pub mod error;
pub mod kairou;
pub mod models;
pub mod net;
pub mod plugins;
pub mod providers;
pub mod proxy;
pub mod registry;
pub mod server;
pub mod storage;
pub mod traits;
pub mod webview;

pub use downloads::{
    BookProgress, CreateDownloadRequest, DownloadEngine, DownloadManager, DownloadPage,
    DownloadRecord, DownloadStatus,
};
pub use error::{MythraError, Result};
pub use models::{
    ContentUnit, MediaItem, MediaType, MirrorDiagnostic, PageSource, StreamFormat, StreamKind,
    StreamSource, SubtitleTrack, WatchProgress,
};
pub use plugins::{
    InstalledPluginInfo, MirrorConfig, MirrorMode, PluginManager, PluginManifest, ValidationStatus,
};
pub use registry::{
    ProviderCapability, ProviderCatalog, ProviderInfo, ProviderRegistry, SourceCandidate,
    SourceResolution,
};
pub use server::build_router;
pub use storage::{
    SqliteStorage, StorageRepository, StoredPluginMirror, SyncChange, SyncOrigin, SyncRecord,
};
pub use traits::{MetadataProvider, ReadingProvider, RequestOptions, VideoProvider};

use std::path::PathBuf;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};

/// Versão do `mythra-core`, derivada do `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// User-Agent padrão da aplicação, usado em chamadas de API e no proxy.
pub const APP_USER_AGENT: &str = concat!("Mythra/", env!("CARGO_PKG_VERSION"));

/// User-Agent moderno de navegador usado automaticamente em requisições de
/// espelhos/plugins e como fallback do proxy/cliente HTTP.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// Constrói o cliente HTTP usado pelos provedores de metadados.
///
/// Possui timeout total curto (20 s), pois respostas de catálogo/metadados são
/// pequenas. Não deve ser reutilizado para streaming de mídia.
pub fn build_api_client() -> Result<reqwest::Client> {
    let builder = net::with_doh_resolver(
        reqwest::Client::builder()
            .user_agent(APP_USER_AGENT)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::limited(10)),
    )?;
    builder.build().map_err(|error| {
        MythraError::Config(format!(
            "não foi possível criar o cliente HTTP da API: {error}"
        ))
    })
}

/// Constrói o cliente HTTP usado pelo proxy de mídia.
///
/// Não define timeout total: um filme pode levar horas para ser transmitido.
/// O timeout de leitura (30 s) protege contra conexões ociosas sem limitar a
/// duração total do streaming.
pub fn build_proxy_client() -> Result<reqwest::Client> {
    let builder = net::with_doh_resolver(
        reqwest::Client::builder()
            .user_agent(BROWSER_USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::limited(10)),
    )?;
    builder.build().map_err(|error| {
        MythraError::Config(format!(
            "não foi possível criar o cliente HTTP do proxy: {error}"
        ))
    })
}

/// Inicia o servidor HTTP completo do Mythra embutido no processo atual.
///
/// Usado pelo shell Tauri no Desktop e no Android:
///
/// * cria o diretório de dados do app se ainda não existir;
/// * abre o SQLite em `{data_dir}/mythra.db` e carrega os plugins de
///   `{data_dir}/plugins`;
/// * faz bind em `127.0.0.1:0` (porta dinâmica escolhida pelo SO), com
///   fallback para `127.0.0.1:8787` caso a porta dinâmica não possa ser alocada;
/// * sobe o router Axum completo (`/api/*` + `/proxy`) em uma task Tokio e
///   devolve imediatamente a porta `u16` alocada.
///
/// Deve ser chamado de dentro de um runtime Tokio ativo (no Tauri,
/// `tauri::async_runtime::block_on` ou um `tokio::spawn`).
pub async fn start_embedded_server(data_dir: PathBuf) -> Result<u16, MythraError> {
    tokio::fs::create_dir_all(&data_dir)
        .await
        .map_err(|error| {
            MythraError::Storage(format!(
                "não foi possível criar o diretório de dados '{}': {error}",
                data_dir.display()
            ))
        })?;

    let database_path = data_dir.join("mythra.db");
    let plugins_directory = data_dir.join("plugins");

    let app = server::build_router(&database_path, &plugins_directory).await?;

    let listener = match TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(listener) => listener,
        Err(dynamic_error) => {
            tracing::warn!(
                %dynamic_error,
                "não foi possível alocar porta dinâmica para o servidor embutido; tentando 127.0.0.1:8787"
            );
            TcpListener::bind(("127.0.0.1", 8787))
                .await
                .map_err(|fallback_error| {
                    MythraError::Config(format!(
                        "não foi possível escutar em 127.0.0.1:0 nem em 127.0.0.1:8787: {fallback_error}"
                    ))
                })?
        }
    };

    let address = listener.local_addr().map_err(|error| {
        MythraError::Config(format!(
            "não foi possível obter a porta local do servidor embutido: {error}"
        ))
    })?;
    let port = address.port();

    tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            tracing::error!(%error, "servidor embutido do Mythra encerrado com erro");
        }
    });

    // Aguarda o listener aceitar conexões antes de devolver a porta: assim a
    // WebView nunca recebe uma URL cujo socket ainda não está atendendo,
    // evitando ERR_CONNECTION_REFUSED no boot frio do Android.
    let readiness_deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match TcpStream::connect(address).await {
            Ok(stream) => {
                drop(stream);
                break;
            }
            Err(error) => {
                if tokio::time::Instant::now() >= readiness_deadline {
                    return Err(MythraError::Config(format!(
                        "o servidor embutido não aceitou conexões em {address}: {error}"
                    )));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    tracing::info!(
        address = %address,
        database = %database_path.display(),
        plugins_directory = %plugins_directory.display(),
        version = VERSION,
        "Servidor embutido do Mythra iniciado"
    );

    Ok(port)
}

#[cfg(test)]
mod embedded_server_tests {
    use super::*;

    #[tokio::test]
    async fn embedded_server_starts_ready_and_serves_health() {
        let data_dir = tempfile::tempdir().unwrap();
        let port = start_embedded_server(data_dir.path().to_path_buf())
            .await
            .expect("servidor embutido deveria iniciar");
        assert!(port > 0);

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client
            .get(format!("http://127.0.0.1:{port}/api/health"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        let health: serde_json::Value = response.json().await.unwrap();
        assert_eq!(health["status"], "ok");
        assert!(data_dir.path().join("mythra.db").is_file());
        assert!(data_dir.path().join("plugins").is_dir());
    }
}
