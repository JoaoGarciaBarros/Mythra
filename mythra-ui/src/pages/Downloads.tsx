import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  BookOpen,
  CircleAlert,
  Download,
  Film,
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
  getBookProgress,
  getDownloadFileUrl,
  getDownloads,
  isAbortError,
} from "../api/client";
import BookReader, { type BookReaderSource } from "../components/readers/BookReader";
import LocalBookButton from "../components/readers/LocalBookButton";
import StatusPanel from "../components/StatusPanel";
import { cn } from "../lib/cn";
import {
  fetchSampleLocalBook,
  listLocalBooks,
  loadLocalBookData,
  onLocalLibraryChange,
  removeLocalBook,
  type LocalBookMeta,
} from "../lib/localLibrary";
import {
  localAssetUrl,
  openDownloadFolderInSystem,
} from "../lib/tauriBridge";
import type { DownloadRecord, DownloadStatus, MediaType } from "../types/mythra";

const POLL_INTERVAL_MS = 1500;

const STATUS_META: Record<DownloadStatus, { label: string; badgeClass: string }> = {
  queued: { label: "Na fila", badgeClass: "border-white/60 bg-white/[0.04] text-white/75" },
  downloading: { label: "Baixando", badgeClass: "border-white/80 bg-white/10 text-white" },
  paused: { label: "Pausado", badgeClass: "border-white/60 bg-white/[0.04] text-white/70" },
  completed: { label: "Concluído", badgeClass: "border-white bg-white text-black" },
  failed: { label: "Falhou", badgeClass: "border-white/80 bg-black text-white" },
};

const MEDIA_LABEL: Record<string, string> = {
  movie: "Filme",
  series: "Série",
  anime: "Anime",
  manga: "Mangá",
  manhwa: "Manhwa",
  book: "Livro",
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
  if (record.media_type === "book") {
    return "epub";
  }
  if (String(record.metadata?.source_kind ?? "") === "hls") {
    return "m3u8";
  }
  return "mp4";
}

function isBookRecord(record: DownloadRecord): boolean {
  if (record.media_type === "book") {
    return true;
  }
  const format = recordFormat(record);
  return ["pdf", "epub", "mobi", "azw3", "cbz", "cbr"].includes(format);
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

export interface DownloadsProps {
  onBack?: () => void;
}

export default function Downloads({ onBack }: DownloadsProps) {
  const [items, setItems] = useState<DownloadRecord[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [busyIds, setBusyIds] = useState<Set<string>>(() => new Set());
  const [bookOverlay, setBookOverlay] = useState<BookReaderSource | null>(null);
  const [videoOverlay, setVideoOverlay] = useState<{
    title: string;
    url: string;
    fallbackUrl?: string;
    filePath: string;
  } | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [localBooks, setLocalBooks] = useState<LocalBookMeta[]>([]);
  const [localProgress, setLocalProgress] = useState<Record<string, number>>({});
  const [sampleBusy, setSampleBusy] = useState(false);
  const [localBusyId, setLocalBusyId] = useState<string | null>(null);
  const pollTimerRef = useRef<number | undefined>(undefined);

  const refreshLocalBooks = useCallback(async () => {
    const books = await listLocalBooks();
    setLocalBooks(books);
    const entries = await Promise.all(
      books.map(async (book) => {
        try {
          const progress = await getBookProgress(book.itemId);
          return [book.itemId, progress?.percent ?? 0] as const;
        } catch {
          return [book.itemId, 0] as const;
        }
      }),
    );
    setLocalProgress(Object.fromEntries(entries));
  }, []);

  useEffect(() => {
    void refreshLocalBooks();
    return onLocalLibraryChange(() => {
      void refreshLocalBooks();
    });
  }, [refreshLocalBooks, bookOverlay]);

  const load = useCallback(async (signal?: AbortSignal, silent = false) => {
    if (!silent) {
      setLoading(true);
    }
    try {
      const downloads = await getDownloads(signal);
      if (signal?.aborted) {
        return;
      }
      setItems(downloads);
      setError(null);
    } catch (reason) {
      if (signal?.aborted || isAbortError(reason)) {
        return;
      }
      if (!silent) {
        setError(
          reason instanceof Error
            ? reason.message
            : "Não foi possível carregar a fila de downloads.",
        );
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

  const hasActive = useMemo(
    () => items.some((item) => isActiveStatus(item.status)),
    [items],
  );

  useEffect(() => {
    if (pollTimerRef.current !== undefined) {
      window.clearTimeout(pollTimerRef.current);
      pollTimerRef.current = undefined;
    }
    if (!hasActive || bookOverlay) {
      return;
    }
    const controller = new AbortController();
    pollTimerRef.current = window.setTimeout(() => {
      void load(controller.signal, true);
    }, POLL_INTERVAL_MS);
    return () => {
      controller.abort();
      if (pollTimerRef.current !== undefined) {
        window.clearTimeout(pollTimerRef.current);
      }
    };
  }, [bookOverlay, hasActive, items, load]);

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
      if (isBookRecord(record)) {
        setBookOverlay({
          itemId: record.metadata?.item_id?.trim() || record.id,
          title: record.title,
          format: recordFormat(record),
          url: serverUrl,
          downloadId: record.id,
          filePath: record.file_path ?? undefined,
        });
        return;
      }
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

  const handleOpenLocalFile = (source: BookReaderSource) => {
    setActionError(null);
    setBookOverlay(source);
  };

  const handleOpenLocalBook = async (meta: LocalBookMeta) => {
    if (localBusyId) {
      return;
    }
    setLocalBusyId(meta.itemId);
    setActionError(null);
    try {
      const data = await loadLocalBookData(meta.itemId);
      if (!data) {
        throw new Error(
          "Os bytes deste livro não estão mais salvos na Biblioteca local. Abra o arquivo novamente.",
        );
      }
      setBookOverlay({
        itemId: meta.itemId,
        title: meta.title,
        format: meta.format,
        data,
        filePath: `local://${meta.fileName}`,
      });
    } catch (reason) {
      setActionError(
        reason instanceof Error ? reason.message : "Não foi possível abrir o livro local.",
      );
    } finally {
      setLocalBusyId(null);
    }
  };

  const handleRemoveLocalBook = async (meta: LocalBookMeta) => {
    setLocalBusyId(meta.itemId);
    setActionError(null);
    try {
      await removeLocalBook(meta.itemId);
      await refreshLocalBooks();
    } catch (reason) {
      setActionError(
        reason instanceof Error ? reason.message : "Não foi possível remover o livro local.",
      );
    } finally {
      setLocalBusyId(null);
    }
  };

  const handleOpenSampleBook = async () => {
    if (sampleBusy) {
      return;
    }
    setSampleBusy(true);
    setActionError(null);
    try {
      const { source } = await fetchSampleLocalBook();
      setBookOverlay(source);
      await refreshLocalBooks();
    } catch (reason) {
      setActionError(
        reason instanceof Error
          ? reason.message
          : "Não foi possível baixar o livro de exemplo.",
      );
    } finally {
      setSampleBusy(false);
    }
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
      <div className="fixed inset-0 z-[70] flex flex-col bg-black text-white">
        <header className="flex items-center gap-3 border-b border-white/30 bg-black/90 px-3 py-2">
          <button
            type="button"
            className="inline-flex min-h-11 items-center gap-2 rounded-sm px-2 text-sm font-medium text-white/80 hover:bg-white/10 hover:text-white"
            onClick={() => setVideoOverlay(null)}
          >
            <ArrowLeft size={18} aria-hidden="true" />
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
          {videoOverlay.filePath && (
            <button
              type="button"
              className="btn-secondary min-h-10 px-3 text-xs"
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
            className="inline-flex h-11 w-11 items-center justify-center rounded-sm text-white/75 hover:bg-white/10"
            aria-label="Fechar player"
            onClick={() => setVideoOverlay(null)}
          >
            <X size={18} aria-hidden="true" />
          </button>
        </header>
        <div className="flex min-h-0 flex-1 items-center justify-center bg-black">
          <video
            key={videoOverlay.url}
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
                setVideoOverlay((previous) =>
                  previous && previous.url !== fallback
                    ? { ...previous, url: fallback }
                    : previous,
                );
              }
            }}
            className="h-full w-full bg-black"
          />
        </div>
      </div>
    );
  }

  if (bookOverlay) {
    return (
      <BookReader
        key={`${bookOverlay.itemId}:${bookOverlay.url ?? bookOverlay.downloadId ?? bookOverlay.filePath ?? ""}`}
        source={bookOverlay}
        onBack={() => {
          setBookOverlay(null);
          void refreshLocalBooks();
        }}
      />
    );
  }

  const completedCount = items.filter((item) => item.status === "completed").length;
  const activeCount = items.filter((item) => isActiveStatus(item.status)).length;
  const totalBytes = items
    .filter((item) => item.status === "completed")
    .reduce((total, item) => total + Math.max(item.total_bytes, item.downloaded_bytes), 0);

  return (
    <div className="mx-auto w-full max-w-[1200px] px-4 pb-14 pt-4 sm:px-6 sm:pt-6 lg:px-10">
      <button
        type="button"
        onClick={handleBack}
        className="-ml-2 inline-flex min-h-11 items-center gap-2 rounded-sm px-3 text-sm font-medium text-white/65 transition hover:bg-white/[0.05] hover:text-white"
      >
        <ArrowLeft size={18} aria-hidden="true" />
        Voltar
      </button>

      <header className="mb-5 mt-2 flex flex-wrap items-end justify-between gap-4">
        <div>
          <span className="inline-flex items-center gap-1.5 rounded-sm border border-white/80 bg-white/[0.04] px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider text-white/80">
            <HardDriveDownload size={12} aria-hidden="true" />
            Offline
          </span>
          <h1 className="mt-2.5 text-2xl font-bold leading-tight tracking-tight text-white sm:text-3xl">
            Downloads
          </h1>
          <p className="mt-2 max-w-2xl text-sm leading-relaxed text-white/60">
            Livros, capítulos de mangá e vídeos salvos no dispositivo. Arquivos concluídos abrem
            sem conexão pelo servidor local seguro do Mythra.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <span className="rounded-sm border border-white/60 bg-white/[0.03] px-3 py-2 text-xs font-medium text-white/70">
            {completedCount} concluído{completedCount === 1 ? "" : "s"}
            {activeCount > 0 ? ` · ${activeCount} em andamento` : ""}
            {totalBytes > 0 ? ` · ${formatBytes(totalBytes)}` : ""}
          </span>
          <LocalBookButton
            onSelect={handleOpenLocalFile}
            onError={setActionError}
            disabled={sampleBusy}
          />
          <button
            type="button"
            className="btn-secondary min-h-11 px-3.5 text-xs"
            disabled={sampleBusy}
            onClick={() => {
              void handleOpenSampleBook();
            }}
          >
            {sampleBusy ? (
              <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
            ) : (
              <BookOpen size={15} aria-hidden="true" />
            )}
            Baixar e testar livro de exemplo
          </button>
          <button
            type="button"
            className="btn-secondary min-h-11 px-3.5 text-xs"
            onClick={() => {
              void load(undefined);
            }}
            disabled={loading}
          >
            <RefreshCw size={15} aria-hidden="true" />
            Atualizar
          </button>
        </div>
      </header>

      {actionError && (
        <div
          role="alert"
          className="mb-4 flex items-start gap-2 rounded-sm border border-white/80 bg-black/80 px-3 py-2.5 text-xs text-white/85"
        >
          <CircleAlert size={15} className="mt-0.5 shrink-0" aria-hidden="true" />
          {actionError}
        </div>
      )}

      <section className="panel mb-6 p-4 sm:p-5" aria-label="Biblioteca local">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="flex min-w-0 items-start gap-3">
            <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded border border-white/80 bg-white/[0.06] text-white">
              <BookOpen size={18} aria-hidden="true" />
            </span>
            <div className="min-w-0">
              <h2 className="text-sm font-bold uppercase tracking-wider text-white/85">
                Biblioteca local
              </h2>
              <p className="mt-1 text-xs leading-relaxed text-white/55">
                Arquivos .epub, .pdf, .cbz ou .mobi abertos diretamente do dispositivo. O
                progresso fica salvo e o livro reabre no ponto onde você parou.
              </p>
            </div>
          </div>
          <span className="rounded-sm border border-white/60 bg-white/[0.03] px-2.5 py-1 text-[11px] font-medium text-white/65">
            {localBooks.length} livro{localBooks.length === 1 ? "" : "s"}
          </span>
        </div>

        {localBooks.length === 0 ? (
          <p className="mt-4 rounded border border-dashed border-white/30 px-3 py-4 text-xs leading-relaxed text-white/45">
            Nenhum livro local salvo ainda. Use “Abrir arquivo local (.epub / .pdf / .cbz)” ou
            “Baixar e testar livro de exemplo” para começar.
          </p>
        ) : (
          <ul className="mt-4 space-y-2">
            {localBooks.map((book) => {
              const percent = localProgress[book.itemId] ?? 0;
              const busy = localBusyId === book.itemId;
              return (
                <li
                  key={book.itemId}
                  className="flex flex-wrap items-center gap-3 rounded border border-white/40 bg-white/[0.02] px-3 py-2.5"
                >
                  <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded border border-white/60 bg-white/[0.04] text-white">
                    <BookOpen size={16} aria-hidden="true" />
                  </span>
                  <div className="min-w-0 flex-1">
                    <p className="truncate text-sm font-semibold text-white">{book.title}</p>
                    <p className="mt-0.5 flex flex-wrap items-center gap-x-2 text-[11px] text-white/50">
                      <span className="uppercase">{book.format}</span>
                      <span>·</span>
                      <span>{formatBytes(book.size)}</span>
                      {percent > 0 && (
                        <>
                          <span>·</span>
                          <span className="font-semibold text-white/75">
                            {Math.round(Math.min(100, percent))}% lido
                          </span>
                        </>
                      )}
                    </p>
                  </div>
                  <div className="flex items-center gap-2">
                    <button
                      type="button"
                      className="btn-primary min-h-10 px-3.5 text-xs"
                      disabled={busy}
                      onClick={() => {
                        void handleOpenLocalBook(book);
                      }}
                    >
                      {busy ? (
                        <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                      ) : (
                        <BookOpen size={14} aria-hidden="true" />
                      )}
                      {percent > 0 ? "Continuar" : "Abrir"}
                    </button>
                    <button
                      type="button"
                      className="btn-secondary min-h-10 px-3 text-xs"
                      disabled={busy}
                      aria-label={`Remover livro local ${book.title}`}
                      onClick={() => {
                        void handleRemoveLocalBook(book);
                      }}
                    >
                      <Trash2 size={14} aria-hidden="true" />
                      Remover
                    </button>
                  </div>
                </li>
              );
            })}
          </ul>
        )}
      </section>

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
              className="btn-secondary"
              onClick={() => {
                void load(undefined);
              }}
            >
              <RefreshCw size={15} aria-hidden="true" />
              Tentar novamente
            </button>
          }
        />
      ) : items.length === 0 ? (
        <StatusPanel
          icon={Download}
          title="Nenhum download ainda"
          description="Use o botão Baixar no leitor (livros e capítulos de mangá) ou no player (fontes MP4/HLS diretas) para salvar conteúdo offline."
        />
      ) : (
        <ul className="space-y-3">
          {items.map((record) => {
            const statusMeta = STATUS_META[record.status] ?? STATUS_META.failed;
            const percent = progressPercent(record);
            const busy = busyIds.has(record.id);
            const mediaType = record.media_type as MediaType | string;
            const book = isBookRecord(record);
            return (
              <li key={record.id} className="panel p-4 sm:p-5">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="flex min-w-0 flex-1 items-start gap-3">
                    <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded border border-white/80 bg-white/[0.06] text-white">
                      {book ? (
                        <BookOpen size={18} aria-hidden="true" />
                      ) : (
                        <Film size={18} aria-hidden="true" />
                      )}
                    </span>
                    <div className="min-w-0">
                      <h2 className="truncate text-sm font-semibold text-white sm:text-base">
                        {record.title}
                      </h2>
                      <div className="mt-1 flex flex-wrap items-center gap-2 text-[11px] text-white/55">
                        <span>{MEDIA_LABEL[String(mediaType)] ?? String(mediaType)}</span>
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
                      className={cn(
                        "inline-flex items-center gap-1.5 rounded-sm border px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider",
                        statusMeta.badgeClass,
                      )}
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
                          className="btn-primary min-h-10 px-3.5 text-xs"
                          onClick={() => {
                            void handleOpen(record);
                          }}
                          disabled={busy}
                        >
                          {book ? (
                            <BookOpen size={14} aria-hidden="true" />
                          ) : (
                            <Play size={14} aria-hidden="true" />
                          )}
                          {book ? "Abrir no Mythra" : "Reproduzir no Mythra"}
                        </button>
                        {record.file_path?.trim() && (
                          <button
                            type="button"
                            className="btn-secondary min-h-10 px-3.5 text-xs"
                            onClick={() => {
                              void handleOpenFolder(record);
                            }}
                            disabled={busy}
                          >
                            <FolderOpen size={14} aria-hidden="true" />
                            Abrir pasta
                          </button>
                        )}
                      </>
                    )}
                    <button
                      type="button"
                      className="btn-secondary min-h-10 px-3.5 text-xs"
                      onClick={() => {
                        void handleRemove(record);
                      }}
                      disabled={busy}
                      aria-label={`Remover download ${record.title}`}
                    >
                      <Trash2 size={14} aria-hidden="true" />
                      Remover
                    </button>
                  </div>
                </div>

                <div className="mt-3">
                  <div
                    className="h-2 w-full overflow-hidden rounded-sm border border-white/40 bg-white/[0.04]"
                    role="progressbar"
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={Math.round(percent)}
                    aria-label={`Progresso de ${record.title}`}
                  >
                    <div
                      className={cn(
                        "h-full transition-[width] duration-300",
                        record.status === "failed" ? "bg-white/25" : "bg-white",
                      )}
                      style={{ width: `${percent}%` }}
                    />
                  </div>
                  <div className="mt-1.5 flex flex-wrap items-center justify-between gap-2 text-[11px] text-white/55">
                    <span className="tabular-nums">
                      {formatBytes(record.downloaded_bytes)}
                      {record.total_bytes > 0 ? ` / ${formatBytes(record.total_bytes)}` : ""}
                      {` · ${Math.round(percent)}%`}
                    </span>
                    {record.file_path && (
                      <span
                        className="max-w-full truncate font-mono text-[10px] text-white/40"
                        title={record.file_path}
                      >
                        Pasta/arquivo real: {record.file_path}
                      </span>
                    )}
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
