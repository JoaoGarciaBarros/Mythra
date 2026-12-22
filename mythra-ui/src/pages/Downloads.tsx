import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  CircleAlert,
  Copy,
  Download,
  FolderOpen,
  HardDriveDownload,
  LoaderCircle,
  Play,
  RefreshCw,
  Trash2,
  X,
} from "lucide-react";

import {
  deleteDownload,
  getDownloadFileUrl,
  getDownloadsResponse,
  isAbortError,
} from "../api/client";
import StatusPanel from "../components/StatusPanel";
import {
  exportDownloadToPublicDownloads,
  isAndroidDevice,
  isAndroidDownloadsExportAvailable,
  isDesktopTauriRuntime,
  localAssetUrl,
  openDownloadFolderInSystem,
} from "../lib/tauriBridge";
import type { DownloadRecord, DownloadStatus } from "../types/mythra";

const POLL_INTERVAL_MS = 1200;

const MEDIA_LABEL: Record<string, string> = {
  movie: "Filme",
  series: "Série",
  anime: "Anime",
};

const STATUS_META: Record<
  DownloadStatus,
  { label: string; badgeClass: string; progressClass: string }
> = {
  queued: {
    label: "Na fila",
    badgeClass: "border-white/40 text-white/75",
    progressClass: "bg-white/40",
  },
  downloading: {
    label: "Baixando",
    badgeClass: "border-white text-white",
    progressClass: "bg-white",
  },
  paused: {
    label: "Pausado",
    badgeClass: "border-white/40 text-white/70",
    progressClass: "bg-white/50",
  },
  completed: {
    label: "Concluído",
    badgeClass: "border-white bg-white text-black",
    progressClass: "bg-white",
  },
  failed: {
    label: "Falhou",
    badgeClass: "border-white/30 text-white/60",
    progressClass: "bg-white/25",
  },
};

function formatBytes(value: number): string {
  if (!Number.isFinite(value) || value <= 0) {
    return "0 B";
  }
  const units = ["B", "KB", "MB", "GB"];
  let size = value;
  let unit = 0;
  while (size >= 1024 && unit < units.length - 1) {
    size /= 1024;
    unit += 1;
  }
  return `${size >= 10 || unit === 0 ? Math.round(size) : size.toFixed(1)} ${units[unit]}`;
}

function recordFormat(record: DownloadRecord): string {
  const declared = record.metadata?.format?.trim().toLowerCase();
  if (declared) {
    return declared;
  }
  const path = record.file_path ?? "";
  const extension = path.split(/[\\/]/).pop()?.split(".").pop()?.toLowerCase();
  if (extension) {
    return extension;
  }
  if (String(record.metadata?.source_kind ?? "") === "hls") {
    return "m3u8";
  }
  return "mp4";
}

function isActiveStatus(status: DownloadStatus): boolean {
  return status === "queued" || status === "downloading" || status === "paused";
}

function progressPercent(record: DownloadRecord): number {
  if (record.status === "completed") {
    return 100;
  }
  if (record.total_bytes > 0) {
    return Math.max(0, Math.min(100, (record.downloaded_bytes / record.total_bytes) * 100));
  }
  return 0;
}

function fileNameOf(filePath: string | null | undefined, fallback: string): string {
  const trimmed = filePath?.trim() ?? "";
  if (!trimmed) {
    return fallback;
  }
  const normalized = trimmed.replace(/[\\/]+$/, "");
  const index = Math.max(normalized.lastIndexOf("/"), normalized.lastIndexOf("\\"));
  return index >= 0 ? normalized.slice(index + 1) : normalized;
}

function mimeForRecord(record: DownloadRecord): string {
  switch (recordFormat(record).toLowerCase()) {
    case "mp4":
    case "m4v":
      return "video/mp4";
    case "ts":
      return "video/mp2t";
    case "mkv":
      return "video/x-matroska";
    case "webm":
      return "video/webm";
    default:
      return "application/octet-stream";
  }
}

async function copyTextToClipboard(text: string): Promise<void> {
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    await navigator.clipboard.writeText(text);
    return;
  }
  const textarea = document.createElement("textarea");
  textarea.value = text;
  textarea.setAttribute("readonly", "");
  textarea.style.position = "fixed";
  textarea.style.opacity = "0";
  document.body.appendChild(textarea);
  textarea.focus();
  textarea.select();
  const copied = document.execCommand("copy");
  textarea.remove();
  if (!copied) {
    throw new Error("Não foi possível copiar o caminho.");
  }
}

export interface DownloadsProps {
  onBack?: () => void;
}

export default function Downloads({ onBack }: DownloadsProps) {
  const [items, setItems] = useState<DownloadRecord[]>([]);
  const [downloadsDir, setDownloadsDir] = useState("");
  const [notice, setNotice] = useState<string | null>(null);
  const [exportingId, setExportingId] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyIds, setBusyIds] = useState<Set<string>>(() => new Set());
  const [videoOverlay, setVideoOverlay] = useState<{
    title: string;
    url: string;
    fallbackUrl?: string;
    filePath: string;
  } | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [pollError, setPollError] = useState<string | null>(null);
  const [videoFailed, setVideoFailed] = useState(false);
  const [videoRetryNonce, setVideoRetryNonce] = useState(0);
  const mountedRef = useRef(true);
  const pollTimerRef = useRef<number | undefined>(undefined);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const androidDevice = isAndroidDevice();
  const desktopRuntime = isDesktopTauriRuntime();
  const androidExportAvailable = isAndroidDownloadsExportAvailable();

  useEffect(() => {
    const handleExportResult = (event: Event) => {
      const detail = (
        event as CustomEvent<{ success?: boolean; path?: string | null; error?: string | null }>
      ).detail;
      setExportingId(null);
      if (detail?.success) {
        setActionError(null);
        setNotice(
          detail.path
            ? `Arquivo exportado para ${detail.path}.`
            : "Arquivo exportado para Downloads/Mythra.",
        );
      } else {
        setActionError(detail?.error || "Não foi possível exportar o arquivo para Downloads.");
      }
    };
    window.addEventListener("mythra:export-result", handleExportResult);
    return () => window.removeEventListener("mythra:export-result", handleExportResult);
  }, []);

  useEffect(() => {
    if (!notice) {
      return;
    }
    const timer = window.setTimeout(() => setNotice(null), 6000);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const load = useCallback(async (signal?: AbortSignal, silent = false) => {
    if (!silent) {
      setLoading(true);
    }
    try {
      const response = await getDownloadsResponse(signal);
      if (signal?.aborted) {
        return;
      }
      if (!mountedRef.current) {
        return;
      }
      setItems(response.downloads);
      setDownloadsDir(response.downloads_dir?.trim() ?? "");
      setError(null);
      setPollError(null);
    } catch (reason) {
      if (signal?.aborted || isAbortError(reason)) {
        return;
      }
      if (!mountedRef.current) {
        return;
      }
      if (!silent) {
        setError(
          reason instanceof Error ? reason.message : "Nao foi possivel carregar a fila de downloads.",
        );
      } else {
        setPollError("Nao foi possivel atualizar a fila agora; tentando novamente...");
      }
    } finally {
      if (!silent && !signal?.aborted) {
        setLoading(false);
      }
    }
  }, []);

  useEffect(() => {
    const controller = new AbortController();
    void load(controller.signal);
    return () => controller.abort();
  }, [load]);

  const hasActive = useMemo(() => items.some((item) => isActiveStatus(item.status)), [items]);

  useEffect(() => {
    if (!hasActive || videoOverlay) {
      return;
    }
    let cancelled = false;
    const controller = new AbortController();
    const tick = async () => {
      await load(controller.signal, true);
      if (!cancelled) {
        pollTimerRef.current = window.setTimeout(() => {
          void tick();
        }, POLL_INTERVAL_MS);
      }
    };
    pollTimerRef.current = window.setTimeout(() => {
      void tick();
    }, POLL_INTERVAL_MS);
    return () => {
      cancelled = true;
      controller.abort();
      if (pollTimerRef.current !== undefined) {
        window.clearTimeout(pollTimerRef.current);
        pollTimerRef.current = undefined;
      }
    };
  }, [hasActive, videoOverlay, load]);

  const markBusy = (id: string, busy: boolean) => {
    setBusyIds((previous) => {
      const next = new Set(previous);
      if (busy) {
        next.add(id);
      } else {
        next.delete(id);
      }
      return next;
    });
  };

  const handleRemove = async (record: DownloadRecord) => {
    markBusy(record.id, true);
    setActionError(null);
    try {
      await deleteDownload(record.id, true);
      setItems((previous) => previous.filter((item) => item.id !== record.id));
    } catch (reason) {
      setActionError(
        reason instanceof Error ? reason.message : "Não foi possível remover o download.",
      );
      markBusy(record.id, false);
    }
  };

  const handleOpen = async (record: DownloadRecord) => {
    markBusy(record.id, true);
    setActionError(null);
    try {
      const serverUrl = await getDownloadFileUrl(record.id);
      setVideoOverlay({
        title: record.title,
        url: localAssetUrl(record.file_path, serverUrl),
        fallbackUrl: serverUrl,
        filePath: record.file_path ?? "",
      });
    } catch (reason) {
      setActionError(
        reason instanceof Error ? reason.message : "Não foi possível abrir o arquivo.",
      );
    } finally {
      markBusy(record.id, false);
    }
  };

  const handleOpenFolder = async (record: DownloadRecord) => {
    markBusy(record.id, true);
    setActionError(null);
    try {
      if (!record.file_path?.trim()) {
        throw new Error("O download ainda não possui um arquivo salvo no disco.");
      }
      await openDownloadFolderInSystem(record.file_path);
    } catch (reason) {
      setActionError(
        reason instanceof Error ? reason.message : "Não foi possível abrir a pasta.",
      );
    } finally {
      markBusy(record.id, false);
    }
  };

  const handleCopyPath = async (path: string) => {
    const trimmed = path.trim();
    if (!trimmed) {
      return;
    }
    setActionError(null);
    try {
      await copyTextToClipboard(trimmed);
      setNotice(`Caminho copiado: ${trimmed}`);
    } catch (reason) {
      setActionError(
        reason instanceof Error ? reason.message : "Não foi possível copiar o caminho.",
      );
    }
  };

  const handleOpenBaseFolder = async () => {
    if (!downloadsDir.trim()) {
      return;
    }
    setActionError(null);
    try {
      await openDownloadFolderInSystem(downloadsDir);
    } catch (reason) {
      setActionError(
        reason instanceof Error ? reason.message : "Não foi possível abrir a pasta.",
      );
    }
  };

  const handleExportToDownloads = (record: DownloadRecord) => {
    const filePath = record.file_path?.trim() ?? "";
    if (!filePath) {
      setActionError("O download ainda não possui um arquivo salvo para exportar.");
      return;
    }
    const displayName = fileNameOf(filePath, `${record.title}.${recordFormat(record)}`);
    const started = exportDownloadToPublicDownloads(filePath, displayName, mimeForRecord(record));
    if (!started) {
      setActionError("Exportação para Downloads não está disponível neste dispositivo.");
      return;
    }
    setActionError(null);
    setExportingId(record.id);
    setNotice("Salvando arquivo em Downloads/Mythra...");
  };

  const handleBack = () => {
    if (onBack) {
      onBack();
    } else {
      window.location.hash = "#/";
    }
  };

  if (videoOverlay) {
    return (
      <div
        data-tv-overlay="true"
        className="fixed inset-0 z-[70] flex flex-col bg-black text-white"
      >
        <header className="flex items-center gap-3 border-b border-white/25 bg-[#0A0A0A] px-3 py-2">
          <button
            type="button"
            className="inline-flex min-h-11 items-center gap-2 rounded-full px-3 text-xs uppercase tracking-wide text-white/80 transition hover:bg-[#222222] hover:text-white"
            onClick={() => setVideoOverlay(null)}
          >
            <ArrowLeft size={17} aria-hidden="true" />
            Voltar
          </button>
          <div className="min-w-0 flex-1">
            <p className="truncate text-sm font-semibold">{videoOverlay.title}</p>
            {videoOverlay.filePath && (
              <p className="truncate font-mono text-[10px] text-white/50">
                {videoOverlay.filePath}
              </p>
            )}
          </div>
          {videoOverlay.filePath && desktopRuntime && (
            <button
              type="button"
              data-tv-hide="true"
              className="btn-secondary min-h-10 px-4 text-xs"
              onClick={() => {
                void openDownloadFolderInSystem(videoOverlay.filePath).catch((reason: unknown) => {
                  setActionError(
                    reason instanceof Error
                      ? reason.message
                      : "Não foi possível abrir a pasta.",
                  );
                });
              }}
            >
              <FolderOpen size={14} aria-hidden="true" />
              Abrir pasta
            </button>
          )}
          <button
            type="button"
            className="inline-flex h-11 w-11 items-center justify-center rounded-full text-white/75 transition hover:bg-[#222222]"
            aria-label="Fechar player"
            data-tv-overlay-close="true"
            onClick={() => setVideoOverlay(null)}
          >
            <X size={18} aria-hidden="true" />
          </button>
        </header>
        <div className="relative flex min-h-0 flex-1 items-center justify-center bg-black">
          <video
            key={`${videoOverlay.url}:${videoRetryNonce}`}
            src={videoOverlay.url}
            controls
            autoPlay
            playsInline
            onError={() => {
              if (
                videoOverlay.fallbackUrl &&
                videoOverlay.url !== videoOverlay.fallbackUrl
              ) {
                const fallback = videoOverlay.fallbackUrl;
                setVideoFailed(false);
                setVideoRetryNonce((value) => value + 1);
                setVideoOverlay((previous) =>
                  previous && previous.url !== fallback
                    ? { ...previous, url: fallback }
                    : previous,
                );
                return;
              }
              setVideoFailed(true);
            }}
            className="h-full w-full bg-black"
          />
          {(actionError || videoFailed) && (
            <div
              role="alert"
              className="absolute inset-x-3 bottom-3 z-10 flex flex-wrap items-center justify-between gap-2 rounded-2xl border border-white/50 bg-[#141414] px-3 py-2.5 text-xs text-white/90"
            >
              <span className="min-w-0 flex-1">
                {actionError ?? "Nǜo foi poss��vel reproduzir este arquivo offline."}
              </span>
              {videoFailed && (
                <button
                  type="button"
                  className="btn-secondary min-h-10 px-3 text-xs"
                  onClick={() => {
                    setVideoFailed(false);
                    setVideoRetryNonce((value) => value + 1);
                  }}
                >
                  Tentar novamente
                </button>
              )}
            </div>
          )}
        </div>
      </div>
    );
  }

  const completedCount = items.filter((item) => item.status === "completed").length;
  const activeCount = items.filter((item) => isActiveStatus(item.status)).length;
  const totalBytes = items
    .filter((item) => item.status === "completed")
    .reduce((total, item) => total + Math.max(item.total_bytes, item.downloaded_bytes), 0);

  return (
    <div className="mx-auto w-full max-w-[1400px] px-4 pb-14 pt-6 sm:px-6 lg:px-10">
      <button
        type="button"
        onClick={handleBack}
        className="inline-flex min-h-11 items-center gap-2 rounded-full px-3 text-xs font-medium uppercase tracking-wide text-white/70 transition hover:bg-[#222222] hover:text-white"
      >
        <ArrowLeft size={16} aria-hidden="true" />
        Voltar
      </button>

      <header className="mb-6 mt-3 flex flex-wrap items-end justify-between gap-4">
        <div>
          <span className="inline-flex items-center gap-1.5 rounded-full border border-white/50 px-3 py-1 text-[10px] font-medium uppercase tracking-wider text-white/80">
            <HardDriveDownload size={12} aria-hidden="true" />
            Offline
          </span>
          <h1 className="mt-3 text-3xl font-semibold tracking-tight text-white sm:text-4xl">
            Downloads
          </h1>
          <p className="mt-2 max-w-2xl text-sm leading-relaxed text-muted">
            Filmes, séries e animes salvos no dispositivo. Arquivos concluídos abrem sem conexão
            pelo servidor local seguro do Mythra.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <span className="rounded-full border border-white/25 px-3.5 py-2 text-[11px] font-medium text-white/75">
            {completedCount} concluído{completedCount === 1 ? "" : "s"}
            {activeCount > 0 ? ` · ${activeCount} em andamento` : ""}
            {totalBytes > 0 ? ` · ${formatBytes(totalBytes)}` : ""}
          </span>
          <button
            type="button"
            className="btn-secondary min-h-10 px-4 text-xs"
            onClick={() => {
              void load(undefined);
            }}
            disabled={loading}
          >
            <RefreshCw size={14} aria-hidden="true" />
            Atualizar
          </button>
        </div>
      </header>

      <section
        aria-label="Pasta padrão de downloads"
        className="mb-5 rounded-2xl border border-white/40 bg-surface p-4"
      >
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0 flex-1">
            <p className="text-[10px] font-semibold uppercase tracking-wider text-white/60">
              Pasta padrão de downloads
            </p>
            <p className="mt-1 break-all font-mono text-xs text-white/90">
              {downloadsDir || "Carregando pasta de downloads..."}
            </p>
            <p className="mt-1.5 text-[11px] leading-relaxed text-white/50">
              {androidDevice
                ? "No Android os arquivos ficam na pasta interna do app. Use “Salvar em Downloads” em cada item concluído para exportar para Downloads/Mythra."
                : "Todos os novos downloads são salvos nesta pasta. Ela pode ser alterada em Configurações ou antes de baixar na tela do player."}
            </p>
          </div>
          {downloadsDir && (
            <div className="flex flex-wrap items-center gap-2">
              <button
                type="button"
                className="btn-secondary min-h-10 px-3 text-xs"
                onClick={() => {
                  void handleCopyPath(downloadsDir);
                }}
              >
                <Copy size={13} aria-hidden="true" />
                Copiar caminho
              </button>
              {desktopRuntime && (
                <button
                  type="button"
                  data-tv-hide="true"
                  className="btn-secondary min-h-10 px-3 text-xs"
                  onClick={() => {
                    void handleOpenBaseFolder();
                  }}
                >
                  <FolderOpen size={13} aria-hidden="true" />
                  Abrir pasta
                </button>
              )}
            </div>
          )}
        </div>
      </section>

      {notice && (
        <div
          role="status"
          className="mb-5 rounded-2xl border border-white/40 bg-surface px-4 py-3 text-xs text-white/85"
        >
          {notice}
        </div>
      )}

      {pollError && (
        <div
          role="status"
          className="mb-5 rounded-2xl border border-white/40 bg-surface px-4 py-3 text-xs text-white/80"
        >
          {pollError}
        </div>
      )}

      {actionError && (
        <div
          role="alert"
          className="mb-5 flex items-start gap-2 rounded-2xl border border-white/40 bg-surface px-4 py-3 text-xs text-white/85"
        >
          <CircleAlert size={15} className="mt-0.5 shrink-0" aria-hidden="true" />
          {actionError}
        </div>
      )}

      {loading && items.length === 0 ? (
        <div className="flex min-h-[40dvh] items-center justify-center text-white/65" role="status">
          <div className="flex flex-col items-center gap-3">
            <LoaderCircle size={26} className="animate-spin" aria-hidden="true" />
            <span className="text-sm">Carregando downloads...</span>
          </div>
        </div>
      ) : error && items.length === 0 ? (
        <StatusPanel
          tone="error"
          icon={CircleAlert}
          title="Não foi possível carregar os downloads"
          description={error}
          action={
            <button
              type="button"
              className="btn-secondary min-h-10 px-4 text-xs"
              onClick={() => {
                void load(undefined);
              }}
            >
              <RefreshCw size={14} aria-hidden="true" />
              Tentar novamente
            </button>
          }
        />
      ) : items.length === 0 ? (
        <StatusPanel
          icon={Download}
          title="Nenhum download ainda"
          description="Use o botão Baixar no player (fontes MP4/HLS diretas) para salvar conteúdo offline."
        />
      ) : (
        <ul className="space-y-3">
          {items.map((record) => {
            const statusMeta = STATUS_META[record.status] ?? STATUS_META.failed;
            const percent = progressPercent(record);
            const busy = busyIds.has(record.id);
            const mediaType = String(record.media_type);
            return (
              <li
                key={record.id}
                className="rounded-2xl border border-white/25 bg-surface p-4 transition hover:border-white/50 sm:p-5"
              >
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="flex min-w-0 items-start gap-3">
                    <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-full border border-white/25 bg-black text-white">
                      <Play size={15} aria-hidden="true" />
                    </span>
                    <div className="min-w-0">
                      <h2 className="truncate text-sm font-semibold text-white sm:text-base">
                        {record.title}
                      </h2>
                      <div className="mt-1 flex flex-wrap items-center gap-2 text-[11px] text-muted">
                        <span>{MEDIA_LABEL[mediaType] ?? mediaType}</span>
                        <span>·</span>
                        <span className="uppercase">{recordFormat(record)}</span>
                        {record.metadata?.unit_id && (
                          <>
                            <span>·</span>
                            <span className="truncate">{record.metadata.unit_id}</span>
                          </>
                        )}
                      </div>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center justify-end gap-2">
                    <span
                      className={`inline-flex items-center gap-1.5 rounded-full border px-3 py-1 text-[10px] font-bold uppercase tracking-wider ${statusMeta.badgeClass}`}
                    >
                      {isActiveStatus(record.status) && (
                        <LoaderCircle size={11} className="animate-spin" aria-hidden="true" />
                      )}
                      {statusMeta.label}
                    </span>
                    {record.status === "completed" && (
                      <>
                        <button
                          type="button"
                          className="btn-primary min-h-10 px-4 text-xs"
                          onClick={() => {
                            void handleOpen(record);
                          }}
                          disabled={busy}
                        >
                          <Play size={13} aria-hidden="true" />
                          Reproduzir no Mythra
                        </button>
                      </>
                    )}
                    <button
                      type="button"
                      className="btn-secondary min-h-10 px-4 text-xs"
                      onClick={() => {
                        void handleRemove(record);
                      }}
                      disabled={busy}
                      aria-label={`Remover download ${record.title}`}
                    >
                      <Trash2 size={13} aria-hidden="true" />
                      Remover
                    </button>
                  </div>
                </div>

                <div className="mt-4">
                  <div
                    className="h-1.5 w-full overflow-hidden rounded-full bg-[#222222]"
                    role="progressbar"
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={Math.round(percent)}
                    aria-label={`Progresso de ${record.title}`}
                  >
                    <div
                      className={`h-full rounded-full transition-[width] duration-300 ${statusMeta.progressClass}`}
                      style={{ width: `${percent}%` }}
                    />
                  </div>
                  <div className="mt-2 flex flex-wrap items-center justify-between gap-2 text-[11px] text-muted">
                    <span className="tabular-nums">
                      {formatBytes(record.downloaded_bytes)}
                      {record.total_bytes > 0 ? ` / ${formatBytes(record.total_bytes)}` : ""}
                      {` · ${Math.round(percent)}%`}
                    </span>
                  </div>
                  <div className="mt-2 flex flex-wrap items-start justify-between gap-2 rounded-xl border border-white/15 bg-black/30 px-3 py-2.5">
                    <div className="min-w-0 flex-1">
                      <p className="text-[10px] font-semibold uppercase tracking-wider text-white/50">
                        {record.file_path?.trim() ? "Arquivo salvo em" : "Pasta de destino"}
                      </p>
                      <p className="mt-0.5 break-all font-mono text-[11px] text-white/80">
                        {record.file_path?.trim() || downloadsDir || "Pasta padrão de downloads"}
                      </p>
                    </div>
                    <div className="flex shrink-0 flex-wrap items-center gap-1.5">
                      {(record.file_path?.trim() || downloadsDir) && (
                        <button
                          type="button"
                          className="btn-secondary min-h-9 px-3 text-[11px]"
                          onClick={() => {
                            void handleCopyPath(record.file_path?.trim() || downloadsDir);
                          }}
                        >
                          <Copy size={12} aria-hidden="true" />
                          Copiar caminho
                        </button>
                      )}
                      {record.status === "completed" && record.file_path?.trim() && desktopRuntime && (
                        <button
                          type="button"
                          data-tv-hide="true"
                          className="btn-secondary min-h-9 px-3 text-[11px]"
                          onClick={() => {
                            void handleOpenFolder(record);
                          }}
                          disabled={busy}
                        >
                          <FolderOpen size={12} aria-hidden="true" />
                          Abrir pasta
                        </button>
                      )}
                      {record.status === "completed" &&
                        record.file_path?.trim() &&
                        androidExportAvailable && (
                          <button
                            type="button"
                            className="btn-primary min-h-9 px-3 text-[11px]"
                            onClick={() => handleExportToDownloads(record)}
                            disabled={busy || exportingId === record.id}
                          >
                            {exportingId === record.id ? (
                              <LoaderCircle size={12} className="animate-spin" aria-hidden="true" />
                            ) : (
                              <Download size={12} aria-hidden="true" />
                            )}
                            {exportingId === record.id
                              ? "Exportando..."
                              : "Salvar em Downloads"}
                          </button>
                        )}
                    </div>
                  </div>
                  {record.status === "failed" && record.error && (
                    <p className="mt-2 flex items-start gap-1.5 text-xs text-white/75" role="alert">
                      <CircleAlert size={13} className="mt-0.5 shrink-0" aria-hidden="true" />
                      {record.error}
                    </p>
                  )}
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}
