import { convertFileSrc, invoke } from "@tauri-apps/api/core";

interface TauriWindow extends Window {
  __TAURI_INTERNALS__?: unknown;
}

/** `true` quando a UI está rodando dentro do shell Tauri (desktop/Android). */
export function isTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    Boolean((window as TauriWindow).__TAURI_INTERNALS__)
  );
}

/** Abre no gerenciador de arquivos do sistema a pasta que contém `filePath`. */
export async function openDownloadFolderInSystem(filePath: string): Promise<void> {
  if (!isTauriRuntime()) {
    throw new Error(
      "Abrir pasta no sistema está disponível apenas no aplicativo Mythra para desktop/Android.",
    );
  }
  await invoke("open_download_folder", { path: filePath });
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
