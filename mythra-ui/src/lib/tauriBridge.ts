import { convertFileSrc, invoke } from "@tauri-apps/api/core";

interface TauriWindow extends Window {
  __TAURI_INTERNALS__?: unknown;
  MythraAndroidDownloads?: AndroidDownloadsBridge;
  __MYTHRA_ANDROID_DOWNLOADS__?: AndroidDownloadsBridge;
}

interface AndroidDownloadsBridge {
  exportToDownloads?: (filePath: string, displayName: string, mimeType: string) => void;
}

/** `true` quando a UI está rodando dentro do shell Tauri (desktop/Android). */
export function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    Boolean((window as TauriWindow).__TAURI_INTERNALS__)
  );
}

export function isAndroidDevice(): boolean {
  return typeof navigator !== "undefined" && /Android/i.test(navigator.userAgent);
}

export function isDesktopTauriRuntime(): boolean {
  return (
    isTauriRuntime() &&
    typeof navigator !== "undefined" &&
    !/Android|iPhone|iPad|iPod/i.test(navigator.userAgent)
  );
}

/** Abre no gerenciador de arquivos do sistema a pasta que contém `filePath`. */
export async function openDownloadFolderInSystem(filePath: string): Promise<void> {
  if (!isTauriRuntime()) {
    throw new Error(
      "Abrir pasta no sistema está disponível apenas no aplicativo Mythra para desktop.",
    );
  }
  if (isAndroidDevice()) {
    throw new Error("Abrir pasta não é suportado no Android; use Salvar em Downloads.");
  }
  await invoke("open_download_folder", { path: filePath });
}

/** Abre o seletor nativo de pasta no Desktop (retorna `null` se cancelado). */
export async function pickDownloadFolder(): Promise<string | null> {
  if (!isDesktopTauriRuntime()) {
    return null;
  }
  const selected = await invoke<string | null>("pick_download_folder");
  const trimmed = selected?.trim() ?? "";
  return trimmed ? trimmed : null;
}

function getAndroidDownloadsBridge(): AndroidDownloadsBridge | null {
  if (typeof window === "undefined") {
    return null;
  }
  const candidate = window as TauriWindow;
  const bridge =
    candidate.MythraAndroidDownloads ?? candidate.__MYTHRA_ANDROID_DOWNLOADS__;
  return bridge && typeof bridge.exportToDownloads === "function" ? bridge : null;
}

export function isAndroidDownloadsExportAvailable(): boolean {
  return getAndroidDownloadsBridge() !== null;
}

/** Exporta um arquivo interno do app para Downloads/Mythra via MediaStore/SAF. */
export function exportDownloadToPublicDownloads(
  filePath: string,
  displayName: string,
  mimeType: string,
): boolean {
  const bridge = getAndroidDownloadsBridge();
  if (!bridge || typeof bridge.exportToDownloads !== "function") {
    return false;
  }
  try {
    bridge.exportToDownloads(filePath, displayName, mimeType);
    return true;
  } catch (error) {
    console.warn("Mythra: falha ao solicitar exportação para Downloads", error);
    return false;
  }
}

/** Abre um player/embed em WebviewWindow nativa controlada (sem sandbox). */
export async function openNativeEmbedWindow(url: string, title?: string): Promise<void> {
  if (!isTauriRuntime()) {
    window.open(url, "_blank", "noopener,noreferrer");
    return;
  }
  await invoke("open_embed_window", {
    url,
    title: title?.trim() || undefined,
  });
}

/**
 * Converte um caminho local em URL segura do protocolo `asset` do Tauri.
 * Fora do Tauri (ou em falha) devolve a URL de fallback (ex.: `/api/downloads`).
 */
export function localAssetUrl(filePath: string | null | undefined, fallbackUrl = ""): string {
  const trimmed = filePath?.trim() ?? "";
  if (!trimmed || !isTauriRuntime()) {
    return fallbackUrl;
  }
  try {
    return convertFileSrc(trimmed);
  } catch {
    return fallbackUrl || trimmed;
  }
}
