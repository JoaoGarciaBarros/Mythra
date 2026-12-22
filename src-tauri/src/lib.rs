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
use std::io::Write as IoWrite;
use std::path::Path;
#[cfg(desktop)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
#[cfg(desktop)]
use tauri::webview::NewWindowResponse;
#[cfg(desktop)]
use tauri::WebviewUrl;
use tauri::WebviewWindowBuilder;
use tauri::{AppHandle, Manager, State, WebviewWindow};

use mythra_core::webview::{WebViewFallbackRequest, WebViewFallbackResult};

#[cfg(desktop)]
static WEBVIEW_FALLBACK_SEQUENCE: AtomicU64 = AtomicU64::new(1);
#[cfg(desktop)]
static EMBED_WINDOW_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// Abre a pasta que contém um arquivo baixado (ou a própria pasta) no
/// gerenciador de arquivos do sistema. Usado pelo botão "Abrir pasta" da aba
/// Downloads.
#[tauri::command]
async fn open_download_folder(app: AppHandle, path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("caminho do download nao informado".to_owned());
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let _ = (app, trimmed);
        return Err("abrir pasta nao e suportado neste dispositivo movel".to_owned());
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let candidate = std::path::PathBuf::from(trimmed);
        let canonical = std::fs::canonicalize(&candidate)
            .map_err(|error| format!("arquivo/pasta nao encontrado: {error}"))?;
        let mut roots: Vec<std::path::PathBuf> = Vec::new();
        if let Ok(data_dir) = app.path().app_data_dir() {
            if let Ok(root) = std::fs::canonicalize(data_dir.join("downloads")) {
                roots.push(root);
            }
            if let Ok(root) = std::fs::canonicalize(&data_dir) {
                roots.push(root);
            }
        }
        if let Ok(download_dir) = app.path().download_dir() {
            for root in [download_dir.join("Mythra"), download_dir] {
                if let Ok(root) = std::fs::canonicalize(root) {
                    roots.push(root);
                }
            }
        }
        if let Some(env_dir) = std::env::var_os("MYTHRA_DOWNLOADS_DIR") {
            if let Ok(root) = std::fs::canonicalize(env_dir) {
                roots.push(root);
            }
        }
        if let Some(root) = configured_downloads_root(&app).await {
            roots.push(root);
        }
        if !roots.iter().any(|root| canonical.starts_with(root)) {
            return Err("caminho fora dos diretorios de downloads permitidos".to_owned());
        }
        let folder = if canonical.is_dir() {
            canonical
        } else {
            canonical
                .parent()
                .ok_or_else(|| "nao foi possivel determinar a pasta do arquivo".to_owned())?
                .to_path_buf()
        };
        #[cfg(target_os = "windows")]
        {
            std::process::Command::new("explorer.exe")
                .arg(&folder)
                .spawn()
                .map_err(|error| format!("nao foi possivel abrir o Explorer: {error}"))?;
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open")
                .arg(&folder)
                .spawn()
                .map_err(|error| format!("nao foi possivel abrir o Finder: {error}"))?;
        }
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "android", target_os = "ios"))
        ))]
        {
            std::process::Command::new("xdg-open")
                .arg(&folder)
                .spawn()
                .map_err(|error| {
                    format!("nao foi possivel abrir o gerenciador de arquivos: {error}")
                })?;
        }
        Ok(())
    }
}

/// Lê o `downloads_dir` personalizado persistido no SQLite para autorizar o
/// botão "Abrir pasta" também em pastas escolhidas pelo usuário.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
async fn configured_downloads_root(app: &AppHandle) -> Option<std::path::PathBuf> {
    let data_dir = app.path().app_data_dir().ok()?;
    let database_path = data_dir.join("mythra.db");
    if !database_path.exists() {
        return None;
    }
    let storage = mythra_core::SqliteStorage::open(&database_path).await.ok()?;
    let raw = mythra_core::StorageRepository::get_setting(&storage, "downloads_dir")
        .await
        .ok()
        .flatten()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    std::fs::canonicalize(trimmed).ok()
}

#[cfg(target_os = "windows")]
fn pick_folder_blocking() -> Result<Option<String>, String> {
    let script = r#"Add-Type -AssemblyName System.Windows.Forms; $dialog = New-Object System.Windows.Forms.FolderBrowserDialog; $dialog.Description = 'Escolha a pasta de downloads do Mythra'; $dialog.ShowNewFolderButton = $true; if ($dialog.ShowDialog() -eq [System.Windows.Forms.DialogResult]::OK) { [Console]::Out.Write($dialog.SelectedPath) }"#;
    let output = std::process::Command::new("powershell")
        .args(["-NoProfile", "-STA", "-Command", script])
        .output()
        .map_err(|error| format!("nao foi possivel abrir o seletor de pasta: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        return Err(if stderr.is_empty() {
            "falha ao abrir o seletor de pasta".to_owned()
        } else {
            stderr
        });
    }
    let selected = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok((!selected.is_empty()).then_some(selected))
}

#[cfg(target_os = "macos")]
fn pick_folder_blocking() -> Result<Option<String>, String> {
    let output = std::process::Command::new("osascript")
        .args([
            "-e",
            "POSIX path of (choose folder with prompt \"Escolha a pasta de downloads do Mythra\")",
        ])
        .output()
        .map_err(|error| format!("nao foi possivel abrir o seletor de pasta: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if stderr.contains("User canceled") || stderr.is_empty() {
            return Ok(None);
        }
        return Err(stderr);
    }
    let selected = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok((!selected.is_empty()).then_some(selected))
}

#[cfg(all(unix, not(target_os = "macos")))]
fn pick_folder_blocking() -> Result<Option<String>, String> {
    let output = std::process::Command::new("zenity")
        .args([
            "--file-selection",
            "--directory",
            "--title=Escolha a pasta de downloads do Mythra",
        ])
        .output()
        .map_err(|error| format!("nao foi possivel abrir o seletor de pasta: {error}"))?;
    if !output.status.success() {
        return Ok(None);
    }
    let selected = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok((!selected.is_empty()).then_some(selected))
}

/// Abre o seletor nativo de pasta no Desktop para escolher o destino dos
/// downloads. No Android retorna `None` (Scoped Storage usa pasta interna +
/// exportação via MediaStore).
#[tauri::command]
async fn pick_download_folder() -> Result<Option<String>, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        Ok(None)
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        tauri::async_runtime::spawn_blocking(pick_folder_blocking)
            .await
            .map_err(|error| format!("falha ao abrir o seletor de pasta: {error}"))?
    }
}

/// Abre um player/embed em uma `WebviewWindow` nativa controlada.
///
/// Diferente do `<iframe sandbox>`, essa janela usa a WebView real do Tauri,
/// bloqueia pop-ups (`on_new_window`) e restringe a navegação ao domínio do
/// player (`on_navigation`), evitando redirecionamentos de anúncios.
#[tauri::command]
async fn open_embed_window(
    app: AppHandle,
    url: String,
    title: Option<String>,
) -> Result<(), String> {
    #[cfg(mobile)]
    {
        let _ = (app, url, title);
        return Err(
            "A janela nativa do player nao e suportada no Android/iOS. Use o player embed na propria tela."
                .to_owned(),
        );
    }
    #[cfg(desktop)]
    {
        let target = tauri::Url::parse(url.trim())
            .map_err(|error| format!("URL de embed inválida: {error}"))?;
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
                    if url.as_str() == "about:blank" {
                        return true;
                    }
                    if !matches!(url.scheme(), "http" | "https") {
                        return false;
                    }
                    let Some(host) = url.host_str() else {
                        return false;
                    };
                    let normalized = host.trim_start_matches("www.").to_ascii_lowercase();
                    normalized == allowed || normalized.ends_with(&format!(".{allowed}"))
                })
                .on_new_window(|_url, _features| NewWindowResponse::Deny)
                .on_download(|_webview, _event| false)
                .build()
                .map(|_| ())
                .map_err(|error| format!("não foi possível abrir a janela do player: {error}"));
            let _ = sender.send(result);
        })
        .map_err(|error| format!("não foi possível agendar a janela do player: {error}"))?;

        // IMPORTANTE: este comando é `async` (roda fora da thread principal).
        // Bloquear a thread principal com `run_on_main_thread` + `recv_timeout`
        // causava deadlock/timeout no Windows/WebView2; aguardamos o resultado em
        // uma blocking task do runtime sem travar a main thread.
        let join_result = tauri::async_runtime::spawn_blocking(move || {
            receiver
                .recv_timeout(Duration::from_secs(5))
                .map_err(|_| "tempo esgotado ao abrir a janela do player".to_owned())?
        })
        .await;
        match join_result {
            Ok(result) => result,
            Err(error) => Err(format!("falha ao aguardar a janela do player: {error}")),
        }
    }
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
    #[serde(skip_serializing)]
    session_token: Option<String>,
}

impl BackendStatus {
    fn starting() -> Self {
        Self {
            ready: false,
            port: None,
            api_base_url: None,
            error: None,
            data_dir: None,
            session_token: None,
        }
    }

    fn failed(data_dir: Option<String>, error: impl Into<String>) -> Self {
        Self {
            ready: false,
            port: None,
            api_base_url: None,
            error: Some(error.into()),
            data_dir,
            session_token: None,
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
async fn get_backend_status(state: State<'_, Arc<BackendState>>) -> Result<BackendStatus, String> {
    let state = Arc::clone(state.inner());
    tauri::async_runtime::spawn_blocking(move || state.snapshot_after_wait())
        .await
        .map_err(|error| format!("falha ao aguardar o backend: {error}"))
}

/// Retorna a URL base HTTP do backend embutido (`http://127.0.0.1:{porta}`).
///
/// Aguarda o servidor ficar pronto (até 10 s). Em caso de falha na
/// inicialização, rejeita com a mensagem capturada no `setup`, permitindo que
/// a UI faça retry no boot frio e depois exiba o erro.
#[tauri::command]
async fn get_api_base_url(state: State<'_, Arc<BackendState>>) -> Result<String, String> {
    let state = Arc::clone(state.inner());
    let status = tauri::async_runtime::spawn_blocking(move || state.snapshot_after_wait())
        .await
        .map_err(|error| format!("falha ao aguardar o backend: {error}"))?;
    if let Some(error) = status.error {
        return Err(error);
    }
    status
        .api_base_url
        .ok_or_else(|| "servidor embutido ainda nao esta pronto".to_owned())
}
/// Mantido por compatibilidade com versões anteriores da UI.
#[tauri::command]
async fn get_backend_port(state: State<'_, Arc<BackendState>>) -> Result<u16, String> {
    let state = Arc::clone(state.inner());
    let status = tauri::async_runtime::spawn_blocking(move || state.snapshot_after_wait())
        .await
        .map_err(|error| format!("falha ao aguardar o backend: {error}"))?;
    if let Some(error) = status.error {
        return Err(error);
    }
    status
        .port
        .ok_or_else(|| "servidor embutido ainda nao esta pronto".to_owned())
}
/// Retorna o token de sessão da execução atual do servidor embutido.
#[tauri::command]
async fn get_session_token(state: State<'_, Arc<BackendState>>) -> Result<String, String> {
    let state = Arc::clone(state.inner());
    let status = tauri::async_runtime::spawn_blocking(move || state.snapshot_after_wait())
        .await
        .map_err(|error| format!("falha ao aguardar o backend: {error}"))?;
    if let Some(error) = status.error {
        return Err(error);
    }
    status
        .session_token
        .ok_or_else(|| "token de sessao ainda nao esta disponivel".to_owned())
}
/// Registra no `mythra-core` o handler de fallback via WebView oculta.
///
/// Quando um espelho responde desafio Cloudflare/HTTP 403, o runtime pede ao
/// shell que carregue a URL em uma WebView real (mesma engine do app, sem
/// aparecer) para resolver o desafio e capturar cookies (`cf_clearance`) e o
/// `User-Agent` real. O `mythra-core` reutiliza essa sessão por domínio nas
/// requisições `reqwest` seguintes. No Android/desktop o builder é o mesmo.
fn install_webview_fallback(app: &tauri::App) {
    #[cfg(desktop)]
    {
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
    #[cfg(mobile)]
    {
        let _ = app;
    }
}

#[cfg_attr(mobile, allow(dead_code))]
fn create_hidden_challenge_window(
    handle: &AppHandle,
    label: &str,
    url: tauri::Url,
) -> Option<WebviewWindow> {
    #[cfg(mobile)]
    {
        let _ = (handle, label, url);
        return None;
    }
    #[cfg(desktop)]
    {
        let allowed_host = url
            .host_str()?
            .trim_start_matches("www.")
            .to_ascii_lowercase();
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Result<WebviewWindow, String>>(1);
        let main_handle = handle.clone();
        let label_owned = label.to_owned();
        handle
            .run_on_main_thread(move || {
                let nav_host = allowed_host.clone();
                let result =
                    WebviewWindowBuilder::new(&main_handle, label_owned, WebviewUrl::External(url))
                        .title("Mythra")
                        .visible(false)
                        .decorations(false)
                        .skip_taskbar(true)
                        .inner_size(960.0, 720.0)
                        .incognito(true)
                        .user_agent(mythra_core::BROWSER_USER_AGENT)
                        .on_navigation(move |candidate| {
                            if candidate.as_str() == "about:blank" {
                                return true;
                            }
                            if !matches!(candidate.scheme(), "http" | "https") {
                                return false;
                            }
                            let Some(host) = candidate.host_str() else {
                                return false;
                            };
                            let normalized = host.trim_start_matches("www.").to_ascii_lowercase();
                            normalized == nav_host || normalized.ends_with(&format!(".{nav_host}"))
                        })
                        .on_new_window(|_url, _features| NewWindowResponse::Deny)
                        .on_download(|_webview, _event| false)
                        .build()
                        .map_err(|error| error.to_string());
                let _ = sender.send(result);
            })
            .ok()?;
        receiver.recv_timeout(Duration::from_secs(3)).ok()?.ok()
    }
}
/// Resolve o desafio de navegador em uma janela oculta e captura cookies/UA.
///
/// A janela nunca é exibida ao usuário e é sempre fechada ao final (inclusive
/// em timeout). Se o site não emitir cookies nem redirecionar para um embed,
/// retorna `None` para que o runtime preserve o erro/fallback original.
#[cfg_attr(mobile, allow(dead_code))]
fn resolve_challenge_in_hidden_webview(
    handle: AppHandle,
    request: WebViewFallbackRequest,
) -> Option<WebViewFallbackResult> {
    #[cfg(mobile)]
    {
        let _ = (handle, request);
        return None;
    }
    #[cfg(desktop)]
    {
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
                    let name = cookie.name();
                    if name == "cf_clearance" {
                        has_clearance = true;
                    }
                    if matches!(name, "cf_clearance" | "__cf_bm") {
                        cookies.push(format!("{name}={}", cookie.value()));
                    }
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
                    let name = cookie.name();
                    if matches!(name, "cf_clearance" | "__cf_bm") {
                        cookies.push(format!("{name}={}", cookie.value()));
                    }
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

static LOG_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

struct BackendLogFile {
    file: Option<std::fs::File>,
}

impl IoWrite for BackendLogFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(file) = self.file.as_mut() {
            file.write(buf)
        } else {
            Ok(buf.len())
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()
        } else {
            Ok(())
        }
    }
}

struct BackendLogWriter;
impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for BackendLogWriter {
    type Writer = BackendLogFile;
    fn make_writer(&'a self) -> Self::Writer {
        let Some(dir) = LOG_DIR.get() else {
            return BackendLogFile { file: None };
        };
        let log_path = dir.join(BACKEND_LOG_FILE);
        if let Ok(metadata) = std::fs::metadata(&log_path) {
            if metadata.len() > 2 * 1024 * 1024 {
                let rotated = dir.join("backend.log.1");
                let _ = std::fs::remove_file(&rotated);
                let _ = std::fs::rename(&log_path, rotated);
            }
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .ok();
        BackendLogFile { file }
    }
}

async fn initialize_backend(
    handle: AppHandle,
    app_data_dir: std::path::PathBuf,
) -> (BackendStatus, Option<mythra_core::EmbeddedServer>) {
    let data_dir_text = app_data_dir.display().to_string();
    println!("[mythra] app_data_dir={data_dir_text}");
    let _ = LOG_DIR.set(app_data_dir.clone());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(BackendLogWriter)
        .with_target(false)
        .try_init();

    if !app_data_dir.is_absolute() || app_data_dir.parent().is_none() {
        let message =
            format!("o diretorio de dados do app nao e absoluto/seguro: '{data_dir_text}'");
        eprintln!("[mythra] {message}");
        return (BackendStatus::failed(Some(data_dir_text), message), None);
    }

    if let Err(error) = std::fs::create_dir_all(&app_data_dir) {
        let message = format!(
            "nao foi possivel criar o diretorio de dados '{}': {error}",
            app_data_dir.display()
        );
        eprintln!("[mythra] {message}");
        return (BackendStatus::failed(Some(data_dir_text), message), None);
    }
    let app_data_dir = std::fs::canonicalize(&app_data_dir).unwrap_or(app_data_dir);
    let data_dir_text = app_data_dir.display().to_string();

    let database_path = app_data_dir.join("mythra.db");
    let plugins_directory = app_data_dir.join("plugins");
    println!(
        "[mythra] banco SQLite: {} | plugins: {}",
        database_path.display(),
        plugins_directory.display()
    );

    match mythra_core::start_embedded_server(app_data_dir.clone()).await {
        Ok(server) => {
            let port = server.port;
            let session_token = server.session_token.clone();
            let api_base_url = format!("http://127.0.0.1:{port}");
            let message = format!(
                "servidor embutido ouvindo em {api_base_url} | db={} | plugins={} | data_dir={data_dir_text}",
                database_path.display(),
                plugins_directory.display()
            );
            println!("[mythra] {message}");
            append_backend_log(&app_data_dir, &format!("OK {message}"));
            let _ = handle;
            (
                BackendStatus {
                    ready: true,
                    port: Some(port),
                    api_base_url: Some(api_base_url),
                    error: None,
                    data_dir: Some(data_dir_text),
                    session_token: Some(session_token),
                },
                Some(server),
            )
        }
        Err(error) => {
            let message = format!(
                "falha ao iniciar o servidor embutido do Mythra em '{}': {error}",
                app_data_dir.display()
            );
            eprintln!("[mythra] {message}");
            append_backend_log(&app_data_dir, &format!("ERRO {message}"));
            (BackendStatus::failed(Some(data_dir_text), message), None)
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
            app.manage(Arc::new(BackendState::starting()));
            install_webview_fallback(app);
            let app_data_dir = app.path().app_data_dir().map_err(std::io::Error::other)?;
            create_main_window(app).map_err(std::io::Error::other)?;
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let (status, embedded_server) =
                    initialize_backend(handle.clone(), app_data_dir).await;
                if let Some(server) = embedded_server {
                    handle.manage(server);
                }
                let state = handle.state::<Arc<BackendState>>();
                state.complete(status);
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_backend_status,
            get_api_base_url,
            get_backend_port,
            get_session_token,
            open_download_folder,
            pick_download_folder,
            open_embed_window
        ])
        .run(tauri::generate_context!())
        .expect("erro ao executar o aplicativo Mythra");
}
