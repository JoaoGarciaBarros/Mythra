//! Servidor HTTP local de desenvolvimento do Mythra Core Engine.
//!
//! Expõe a biblioteca `mythra-core` via REST JSON e o proxy de mídia/HLS para
//! testes no navegador usando a mesma montagem de router do servidor embutido
//! no Tauri (`mythra_core::server::build_router`). Não é um servidor de
//! produção: o proxy é aberto e o CORS é permissivo por design para uso em
//! `localhost`/Tauri/WebView.
//!
//! ## Variáveis de ambiente
//!
//! * `MYTHRA_BIND` — endereço de escuta (padrão: `127.0.0.1:8787`).
//! * `MYTHRA_DB` — caminho do arquivo SQLite (padrão: `mythra.db`).
//! * `MYTHRA_PLUGINS_DIR` — diretório de manifestos de plugins (padrão: `plugins`).
//! * `RUST_LOG` — filtro de logs (padrão: `mythra_core=info,mythra_server=info`).
//!
//! As rotas disponíveis (`/api/*` e `/proxy`) estão documentadas em
//! `src/server.rs` e no `README.md`.

use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

use mythra_core::{MythraError, Result};

const DEFAULT_BIND: &str = "127.0.0.1:8787";
const DEFAULT_DATABASE: &str = "mythra.db";
const DEFAULT_PLUGINS_DIR: &str = "plugins";

#[tokio::main]
async fn main() {
    init_tracing();

    if let Err(error) = run().await {
        error!(%error, "mythra_server encerrado com erro");
        eprintln!("mythra_server: {error}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let database_path = std::env::var("MYTHRA_DB").unwrap_or_else(|_| DEFAULT_DATABASE.to_owned());
    let bind_address = std::env::var("MYTHRA_BIND").unwrap_or_else(|_| DEFAULT_BIND.to_owned());
    let plugins_directory =
        std::env::var("MYTHRA_PLUGINS_DIR").unwrap_or_else(|_| DEFAULT_PLUGINS_DIR.to_owned());

    // Mesma montagem usada pelo servidor embutido no Tauri: SQLite, provedores
    // nativos, plugins persistentes, API REST e proxy HLS.
    let app = mythra_core::server::build_router(&database_path, &plugins_directory).await?;

    let listener = TcpListener::bind(&bind_address).await.map_err(|error| {
        MythraError::Config(format!(
            "não foi possível escutar em '{bind_address}': {error}"
        ))
    })?;
    let local_address = listener.local_addr().map_err(|error| {
        MythraError::Config(format!("não foi possível obter o endereço local: {error}"))
    })?;

    info!(
        address = %local_address,
        database = %database_path,
        plugins_directory = %plugins_directory,
        version = mythra_core::VERSION,
        "Mythra Core Engine ouvindo"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(|error| MythraError::Config(format!("erro no servidor HTTP: {error}")))?;

    Ok(())
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("mythra_core=info,mythra_server=info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .try_init();
}

async fn shutdown_signal() {
    match tokio::signal::ctrl_c().await {
        Ok(()) => info!("sinal de encerramento recebido; finalizando servidor"),
        Err(error) => tracing::warn!(%error, "não foi possível instalar o handler de Ctrl+C"),
    }
}
