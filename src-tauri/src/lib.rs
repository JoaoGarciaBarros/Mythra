//! Shell Tauri v2 do Mythra (Desktop e Android).
//!
//! O backend Axum do `mythra-core` é embutido diretamente neste processo Rust:
//! no `setup`, o diretório de dados persistente do app é resolvido via
//! `app.path().app_data_dir()` (sandbox do Windows/Linux ou diretório interno do
//! Android), criado com `std::fs::create_dir_all` e passado a
//! `mythra_core::start_embedded_server`, que abre o SQLite em
//! `{app_data_dir}/mythra.db`, carrega os plugins de `{app_data_dir}/plugins`,
//! faz o bind da porta dinâmica (`127.0.0.1:0`, fallback `8787`) e só retorna
//! depois que o socket está aceitando conexões.
//!
//! A janela `main` é declarada com `"create": false` em `tauri.conf.json` e
//! criada programaticamente **depois** que o backend está pronto. O Tauri cria
//! janelas de configuração antes do hook `.setup`; criar a janela aqui elimina
//! a corrida em que a WebView do Android carregava e tentava acessar
//! `http://127.0.0.1:{porta}` antes do bind/registro do estado.
//!
//! A WebView descobre a URL base pelo comando [`get_api_base_url`] (invocado por
//! `resolveApiBaseUrl()` em `mythra-ui/src/api/client.ts`, com retry no boot
//! frio do Android) e pode consultar o diagnóstico completo, incluindo eventual
//! erro de inicialização, por [`get_backend_status`]. Os comandos aguardam o
//! término da inicialização (até 10 s) antes de responder.
//!
//! ## Desenvolvimento e empacotamento
//!
//! ```bash
//! cargo tauri dev                  # desktop em modo desenvolvimento
//! cargo tauri build                # instaladores desktop
//! cargo tauri android init         # gera o projeto Android
//! cargo tauri android build --apk  # gera o APK
//! ```

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{Manager, State, WebviewWindowBuilder};

const BACKEND_LOG_FILE: &str = "backend.log";
const BACKEND_READY_TIMEOUT: Duration = Duration::from_secs(10);

/// Diagnóstico completo do servidor embutido, exposto à WebView.
///
/// Quando o servidor não consegue subir, `ready` é `false`, `port` e
/// `api_base_url` ficam `None` e `error` traz a mensagem capturada (diretório
/// inválido, falha no SQLite, porta ocupada, etc.) para aparecer na UI.
#[derive(Debug, Clone, Serialize)]
struct BackendStatus {
    ready: bool,
    port: Option<u16>,
    api_base_url: Option<String>,
    error: Option<String>,
    data_dir: Option<String>,
}

impl BackendStatus {
    fn starting() -> Self {
        Self {
            ready: false,
            port: None,
            api_base_url: None,
            error: None,
            data_dir: None,
        }
    }

    fn failed(data_dir: Option<String>, error: impl Into<String>) -> Self {
        Self {
            ready: false,
            port: None,
            api_base_url: None,
            error: Some(error.into()),
            data_dir,
        }
    }
}

/// Estado global com o resultado da inicialização do backend embutido.
///
/// Começa em `starting` e é concluído pelo hook `.setup`; os comandos Tauri
/// aguardam no `Condvar` até o estado ficar pronto (ou falhar), evitando
/// respostas prematuras durante o boot frio.
struct BackendState {
    status: Mutex<BackendStatus>,
    changed: Condvar,
}

impl BackendState {
    fn starting() -> Self {
        Self {
            status: Mutex::new(BackendStatus::starting()),
            changed: Condvar::new(),
        }
    }

    fn complete(&self, status: BackendStatus) {
        let mut guard = self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = status;
        self.changed.notify_all();
    }

    fn snapshot_after_wait(&self) -> BackendStatus {
        let deadline = Instant::now() + BACKEND_READY_TIMEOUT;
        let mut guard = self
            .status
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !guard.ready && guard.error.is_none() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let (next, _) = self
                .changed
                .wait_timeout(guard, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard = next;
        }
        guard.clone()
    }
}

/// Retorna o diagnóstico completo do backend embutido: se está pronto, porta,
/// URL base (`http://127.0.0.1:{porta}`), diretório de dados e mensagem de erro
/// capturada caso o `start_embedded_server` tenha falhado. Aguarda até 10 s se
/// a inicialização ainda estiver em andamento.
#[tauri::command]
fn get_backend_status(state: State<'_, BackendState>) -> BackendStatus {
    state.snapshot_after_wait()
}

/// Retorna a URL base HTTP do backend embutido (`http://127.0.0.1:{porta}`).
///
/// Aguarda o servidor ficar pronto (até 10 s). Em caso de falha na
/// inicialização, rejeita com a mensagem capturada no `setup`, permitindo que
/// a UI faça retry no boot frio e depois exiba o erro.
#[tauri::command]
fn get_api_base_url(state: State<'_, BackendState>) -> Result<String, String> {
    let status = state.snapshot_after_wait();
    if let Some(error) = status.error {
        return Err(error);
    }
    status
        .api_base_url
        .ok_or_else(|| "o servidor embutido do Mythra ainda não está pronto".to_owned())
}

/// Mantido por compatibilidade com versões anteriores da UI.
#[tauri::command]
fn get_backend_port(state: State<'_, BackendState>) -> Result<u16, String> {
    let status = state.snapshot_after_wait();
    if let Some(error) = status.error {
        return Err(error);
    }
    status
        .port
        .ok_or_else(|| "o servidor embutido do Mythra ainda não está pronto".to_owned())
}

fn append_backend_log(data_dir: &Path, message: &str) {
    let log_path = data_dir.join(BACKEND_LOG_FILE);
    match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(mut file) => {
            let timestamp = mythra_core::models::now_rfc3339();
            let _ = writeln!(file, "[{timestamp}] {message}");
        }
        Err(error) => {
            eprintln!(
                "[mythra] não foi possível escrever o log '{}': {error}",
                log_path.display()
            );
        }
    }
}

fn initialize_backend<R: tauri::Runtime>(app: &tauri::App<R>) -> BackendStatus {
    let app_data_dir = match app.path().app_data_dir() {
        Ok(directory) => directory,
        Err(error) => {
            let message = format!("não foi possível resolver o diretório de dados do app: {error}");
            eprintln!("[mythra] {message}");
            return BackendStatus::failed(None, message);
        }
    };

    let data_dir_text = app_data_dir.display().to_string();
    println!("[mythra] app_data_dir={data_dir_text}");

    if !app_data_dir.is_absolute() {
        let message = format!(
            "o diretório de dados do app não é absoluto (evitando caminho relativo/raiz somente leitura): '{data_dir_text}'"
        );
        eprintln!("[mythra] {message}");
        return BackendStatus::failed(Some(data_dir_text), message);
    }

    if let Err(error) = std::fs::create_dir_all(&app_data_dir) {
        let message = format!(
            "não foi possível criar o diretório de dados '{}': {error}",
            app_data_dir.display()
        );
        eprintln!("[mythra] {message}");
        return BackendStatus::failed(Some(data_dir_text), message);
    }

    let database_path = app_data_dir.join("mythra.db");
    let plugins_directory = app_data_dir.join("plugins");
    println!(
        "[mythra] banco SQLite: {} | plugins: {}",
        database_path.display(),
        plugins_directory.display()
    );

    // O runtime assíncrono do Tauri é Tokio; `block_on` mantém o contexto
    // necessário para `start_embedded_server` abrir o SQLite, carregar plugins,
    // dar bind na porta dinâmica, aguardar o socket aceitar conexões e retornar
    // a porta. Falhas são capturadas no estado (em vez de derrubar o setup)
    // para diagnóstico na UI.
    match tauri::async_runtime::block_on(mythra_core::start_embedded_server(app_data_dir.clone())) {
        Ok(port) => {
            let api_base_url = format!("http://127.0.0.1:{port}");
            let message = format!(
                "servidor embutido ouvindo em {api_base_url} | db={} | plugins={} | data_dir={data_dir_text}",
                database_path.display(),
                plugins_directory.display()
            );
            println!("[mythra] {message}");
            append_backend_log(&app_data_dir, &format!("OK {message}"));
            BackendStatus {
                ready: true,
                port: Some(port),
                api_base_url: Some(api_base_url),
                error: None,
                data_dir: Some(data_dir_text),
            }
        }
        Err(error) => {
            let message = format!(
                "falha ao iniciar o servidor embutido do Mythra em '{}': {error}",
                app_data_dir.display()
            );
            eprintln!("[mythra] {message}");
            append_backend_log(&app_data_dir, &format!("ERRO {message}"));
            BackendStatus::failed(Some(data_dir_text), message)
        }
    }
}

/// Cria a janela principal depois que o backend está pronto.
///
/// A janela é declarada com `"create": false` no `tauri.conf.json`; sem isso o
/// Tauri criaria a WebView antes de executar este hook `.setup`, abrindo uma
/// corrida entre o carregamento da UI e o bind do servidor embutido.
fn create_main_window<R: tauri::Runtime>(app: &tauri::App<R>) -> Result<(), String> {
    if app.get_webview_window("main").is_some() {
        return Ok(());
    }

    let window_config = app
        .config()
        .app
        .windows
        .iter()
        .find(|config| config.label.as_str() == "main")
        .cloned()
        .ok_or_else(|| "janela 'main' não encontrada em tauri.conf.json".to_owned())?;

    WebviewWindowBuilder::from_config(app.handle(), &window_config)
        .map_err(|error| format!("falha ao preparar a janela 'main': {error}"))?
        .build()
        .map_err(|error| format!("falha ao criar a janela 'main': {error}"))?;

    Ok(())
}

/// Ponto de entrada compartilhado entre Desktop e Android.
///
/// O atributo `#[cfg_attr(mobile, tauri::mobile_entry_point)]` é o gancho usado
/// pelo template Android gerado por `cargo tauri android init`/`build` e não
/// interfere no binário desktop.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            // Registra o estado antes de qualquer trabalho pesado: comandos IPC
            // antecipados aguardam no Condvar em vez de falhar com estado ausente.
            app.manage(BackendState::starting());

            let status = initialize_backend(app);
            {
                let state = app.state::<BackendState>();
                state.complete(status);
            }

            // Só cria a WebView depois que o backend está pronto e aceitando
            // conexões, eliminando a corrida de inicialização no Android.
            create_main_window(app).map_err(std::io::Error::other)?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_backend_status,
            get_api_base_url,
            get_backend_port
        ])
        .run(tauri::generate_context!())
        .expect("erro ao executar o aplicativo Mythra");
}
