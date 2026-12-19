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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

use mythra_core::webview::{WebViewFallbackRequest, WebViewFallbackResult};

static WEBVIEW_FALLBACK_SEQUENCE: AtomicU64 = AtomicU64::new(1);
static EMBED_WINDOW_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Abre a pasta que contém um arquivo baixado (ou a própria pasta) no
/// gerenciador de arquivos do sistema. Usado pelo botão "Abrir pasta" da aba
/// Downloads.
#[tauri::command]
fn open_download_folder(path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("caminho do download não informado".to_owned());
    }
    let candidate = std::path::PathBuf::from(trimmed);
    let metadata = std::fs::metadata(&candidate)
        .map_err(|error| format!("arquivo/pasta não encontrado: {error}"))?;
    let folder = if metadata.is_dir() {
        candidate
    } else {
        candidate
            .parent()
            .ok_or_else(|| "não foi possível determinar a pasta do arquivo".to_owned())?
            .to_path_buf()
    };
    if !folder.exists() {
        return Err(format!("pasta '{}' não existe", folder.display()));
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer.exe")
            .arg(&folder)
            .spawn()
            .map_err(|error| format!("não foi possível abrir o Explorer: {error}"))?;
    }
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(&folder)
            .spawn()
            .map_err(|error| format!("não foi possível abrir o Finder: {error}"))?;
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        std::process::Command::new("xdg-open")
            .arg(&folder)
            .spawn()
            .map_err(|error| {
                format!("não foi possível abrir o gerenciador de arquivos: {error}")
            })?;
    }
    Ok(())
}

/// Abre um player/embed em uma `WebviewWindow` nativa controlada.
///
/// Diferente do `<iframe sandbox>`, essa janela usa a WebView real do Tauri,
/// bloqueia pop-ups (`on_new_window`) e restringe a navegação ao domínio do
/// player (`on_navigation`), evitando redirecionamentos de anúncios.
#[tauri::command]
fn open_embed_window(app: AppHandle, url: String, title: Option<String>) -> Result<(), String> {
    let target =
        tauri::Url::parse(url.trim()).map_err(|error| format!("URL de embed inválida: {error}"))?;
    if !matches!(target.scheme(), "http" | "https") || target.host_str().is_none() {
        return Err("a janela de embed aceita apenas URLs http/https".to_owned());
    }
    let allowed_host = target
        .host_str()
        .unwrap_or_default()
        .trim_start_matches("www.")
        .to_ascii_lowercase();
    let sequence = EMBED_WINDOW_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let label = format!("mythra-embed-{sequence}");
    let window_title = title
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "Mythra — Player".to_owned());
    let handle = app.clone();
    let allowed = allowed_host.clone();
    let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    app.run_on_main_thread(move || {
        let result = WebviewWindowBuilder::new(&handle, label, WebviewUrl::External(target))
            .title(window_title)
            .inner_size(960.0, 640.0)
            .on_navigation(move |url| {
                if matches!(url.scheme(), "about" | "blob" | "data") {
                    return true;
                }
                let Some(host) = url.host_str() else {
                    return false;
                };
                let normalized = host.trim_start_matches("www.").to_ascii_lowercase();
                normalized == allowed || normalized.ends_with(&format!(".{allowed}"))
            })
            .on_new_window(|_url, _features| NewWindowResponse::Deny)
            .build()
            .map(|_| ())
            .map_err(|error| format!("não foi possível abrir a janela do player: {error}"));
        let _ = sender.send(result);
    })
    .map_err(|error| format!("não foi possível agendar a janela do player: {error}"))?;
    receiver
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "tempo esgotado ao abrir a janela do player".to_owned())?
}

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

/// Registra no `mythra-core` o handler de fallback via WebView oculta.
///
/// Quando um espelho responde desafio Cloudflare/HTTP 403, o runtime pede ao
/// shell que carregue a URL em uma WebView real (mesma engine do app, sem
/// aparecer) para resolver o desafio e capturar cookies (`cf_clearance`) e o
/// `User-Agent` real. O `mythra-core` reutiliza essa sessão por domínio nas
/// requisições `reqwest` seguintes. No Android/desktop o builder é o mesmo.
fn install_webview_fallback(app: &tauri::App) {
    let handle = app.handle().clone();
    mythra_core::webview::register_webview_fallback(std::sync::Arc::new(move |request| {
        let handle = handle.clone();
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
                resolve_challenge_in_hidden_webview(handle, request)
            })
            .await
            .ok()
            .flatten()
        })
    }));
}

fn create_hidden_challenge_window(
    handle: &AppHandle,
    label: &str,
    url: tauri::Url,
) -> Option<WebviewWindow> {
    let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<WebviewWindow, String>>(1);
    let main_handle = handle.clone();
    let label_owned = label.to_owned();
    handle
        .run_on_main_thread(move || {
            let result =
                WebviewWindowBuilder::new(&main_handle, label_owned, WebviewUrl::External(url))
                    .title("Mythra")
                    .visible(false)
                    .decorations(false)
                    .skip_taskbar(true)
                    .inner_size(960.0, 720.0)
                    .user_agent(mythra_core::BROWSER_USER_AGENT)
                    .build()
                    .map_err(|error| error.to_string());
            let _ = sender.send(result);
        })
        .ok()?;
    receiver.recv_timeout(Duration::from_secs(3)).ok()?.ok()
}

/// Resolve o desafio de navegador em uma janela oculta e captura cookies/UA.
///
/// A janela nunca é exibida ao usuário e é sempre fechada ao final (inclusive
/// em timeout). Se o site não emitir cookies nem redirecionar para um embed,
/// retorna `None` para que o runtime preserve o erro/fallback original.
fn resolve_challenge_in_hidden_webview(
    handle: AppHandle,
    request: WebViewFallbackRequest,
) -> Option<WebViewFallbackResult> {
    let target_url = tauri::Url::parse(request.url.trim()).ok()?;
    if !matches!(target_url.scheme(), "http" | "https") || target_url.host_str().is_none() {
        return None;
    }
    let sequence = WEBVIEW_FALLBACK_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let label = format!("mythra-challenge-{sequence}");
    if let Some(existing) = handle.get_webview_window(&label) {
        let _ = existing.close();
    }
    let window = create_hidden_challenge_window(&handle, &label, target_url.clone())?;
    let timeout = Duration::from_millis(request.timeout_ms.clamp(1_500, 6_000));
    let started = Instant::now();
    let mut cookies: Vec<String> = Vec::new();
    let mut has_clearance = false;
    let mut clearance_seen_at: Option<Instant> = None;

    loop {
        std::thread::sleep(Duration::from_millis(250));
        let current_url = window.url().unwrap_or_else(|_| target_url.clone());
        if let Ok(list) = window.cookies_for_url(current_url) {
            cookies.clear();
            has_clearance = false;
            for cookie in list {
                if cookie.name() == "cf_clearance" {
                    has_clearance = true;
                }
                cookies.push(format!("{}={}", cookie.name(), cookie.value()));
            }
        }
        if has_clearance {
            let seen = *clearance_seen_at.get_or_insert_with(Instant::now);
            // Aguarda um instante para coletar cookies auxiliares (ex.: __cf_bm).
            if seen.elapsed() >= Duration::from_millis(400) {
                break;
            }
        }
        if started.elapsed() >= timeout {
            break;
        }
    }

    if has_clearance {
        let current_url = window.url().unwrap_or_else(|_| target_url.clone());
        if let Ok(list) = window.cookies_for_url(current_url) {
            cookies.clear();
            for cookie in list {
                cookies.push(format!("{}={}", cookie.name(), cookie.value()));
            }
        }
    }
    let final_url = window.url().ok().map(|url| url.to_string());
    let _ = window.close();

    if cookies.is_empty() && final_url.as_deref() == Some(request.url.trim()) {
        return None;
    }
    let embed_url = final_url.as_deref().and_then(|url| {
        let lower = url.to_ascii_lowercase();
        let looks_media = lower.contains(".m3u8") || lower.contains(".mp4");
        (looks_media && url != request.url.trim()).then(|| url.to_owned())
    });
    Some(WebViewFallbackResult {
        cookies,
        user_agent: Some(mythra_core::BROWSER_USER_AGENT.to_owned()),
        final_url,
        embed_url,
        html: None,
    })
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
            // Handler de desafios Cloudflare/403 via WebView oculta antes de
            // qualquer requisição de plugin poder acontecer.
            install_webview_fallback(app);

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
            get_backend_port,
            open_download_folder,
            open_embed_window
        ])
        .run(tauri::generate_context!())
        .expect("erro ao executar o aplicativo Mythra");
}
