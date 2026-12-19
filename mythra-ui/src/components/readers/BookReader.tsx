import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CSSProperties, TouchEvent as ReactTouchEvent } from "react";
import {
  ArrowLeft,
  BookOpen,
  ChevronLeft,
  ChevronRight,
  Download,
  List,
  LoaderCircle,
  Maximize2,
  Minimize2,
  Moon,
  RotateCcw,
  Settings2,
  Sun,
  TriangleAlert,
  X,
} from "lucide-react";
import JSZip from "jszip";
import pdfWorkerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";

import {
  getBookProgress,
  getDownloadFileUrl,
  saveBookProgress,
} from "../../api/client";
import { cn } from "../../lib/cn";
import { fetchSampleLocalBook, touchLocalBook } from "../../lib/localLibrary";
import { localAssetUrl } from "../../lib/tauriBridge";
import {
  cleanupReaderDocumentState,
  exitFullscreenIfActive,
} from "../../lib/viewerCleanup";
import type { BookProgress } from "../../types/mythra";
import LocalBookButton from "./LocalBookButton";

type ReaderTheme = "light" | "sepia" | "dark";
type ReaderFont = "sans" | "serif" | "mono";
type ReaderFlow = "paginated" | "scroll";

interface ReaderSettings {
  theme: ReaderTheme;
  font: ReaderFont;
  fontSize: number;
  lineHeight: number;
  margin: number;
  flow: ReaderFlow;
}

const SETTINGS_STORAGE_KEY = "mythra:book-reader-settings";
const AUTO_HIDE_DELAY_MS = 3600;
const PROGRESS_DEBOUNCE_MS = 1000;

const DEFAULT_SETTINGS: ReaderSettings = {
  theme: "sepia",
  font: "serif",
  fontSize: 18,
  lineHeight: 1.7,
  margin: 24,
  flow: "paginated",
};

const THEMES: Record<ReaderTheme, { bg: string; fg: string; accent: string; muted: string; panel: string }> = {
  light: {
    bg: "#f8f7f3",
    fg: "#191919",
    accent: "#1d4ed8",
    muted: "#5b5b5b",
    panel: "rgba(248,247,243,0.94)",
  },
  sepia: {
    bg: "#f1e4c8",
    fg: "#3b2c1a",
    accent: "#8a4b14",
    muted: "#6f5a3c",
    panel: "rgba(241,228,200,0.94)",
  },
  dark: {
    bg: "#121212",
    fg: "#e8e2d6",
    accent: "#93c5fd",
    muted: "#a6a096",
    panel: "rgba(18,18,18,0.94)",
  },
};

const FONT_FAMILIES: Record<ReaderFont, string> = {
  sans: 'Inter, "Segoe UI", system-ui, -apple-system, sans-serif',
  serif: 'Georgia, "Times New Roman", "Noto Serif", serif',
  mono: 'ui-monospace, SFMono-Regular, Menlo, Consolas, monospace',
};

const FONT_LABELS: Record<ReaderFont, string> = {
  sans: "Sans",
  serif: "Serif",
  mono: "Monospace",
};

const THEME_LABELS: Record<ReaderTheme, string> = {
  light: "Claro",
  sepia: "Sépia",
  dark: "Escuro",
};

const FORMAT_MIME: Record<string, string> = {
  epub: "application/epub+zip",
  cbz: "application/vnd.comicbook+zip",
  zip: "application/zip",
  mobi: "application/x-mobipocket-ebook",
  azw3: "application/vnd.amazon.ebook",
  pdf: "application/pdf",
  html: "text/html",
  htm: "text/html",
  txt: "text/plain",
};

const COMIC_IMAGE_EXTENSIONS = ["png", "jpg", "jpeg", "webp", "avif"] as const;

const COMIC_IMAGE_MIME: Record<string, string> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  webp: "image/webp",
  avif: "image/avif",
};

interface ComicPage {
  name: string;
  url: string;
}

function naturalFileNameCompare(left: string, right: string): number {
  return left.localeCompare(right, undefined, {
    numeric: true,
    sensitivity: "base",
  });
}

function comicExtension(fileName: string): string {
  const base = fileName.split(/[\\/]/).pop() ?? "";
  const index = base.lastIndexOf(".");
  return index >= 0 ? base.slice(index + 1).toLowerCase() : "";
}

async function loadComicArchive(bytes: ArrayBuffer): Promise<ComicPage[]> {
  let archive: JSZip;
  try {
    archive = await JSZip.loadAsync(bytes);
  } catch {
    throw new Error(
      "Arquivo CBZ/ZIP inválido ou corrompido. Verifique se o download foi concluído corretamente.",
    );
  }
  const entries = Object.keys(archive.files)
    .filter((name) => {
      const file = archive.files[name];
      if (!file || file.dir) {
        return false;
      }
      const normalized = name.replace(/\\/g, "/");
      if (normalized.startsWith("__MACOSX/") || normalized.includes("/__MACOSX/")) {
        return false;
      }
      const base = normalized.split("/").pop() ?? "";
      if (!base || base.startsWith(".")) {
        return false;
      }
      return (COMIC_IMAGE_EXTENSIONS as readonly string[]).includes(comicExtension(base));
    })
    .sort(naturalFileNameCompare);
  if (entries.length === 0) {
    throw new Error(
      "Nenhuma imagem suportada (PNG, JPG, JPEG, WEBP ou AVIF) foi encontrada no arquivo CBZ/ZIP.",
    );
  }
  const pages: ComicPage[] = [];
  try {
    for (const name of entries) {
      const extension = comicExtension(name);
      const data = await archive.files[name].async("uint8array");
      const buffer = data.buffer.slice(
        data.byteOffset,
        data.byteOffset + data.byteLength,
      ) as ArrayBuffer;
      const blob = new Blob([buffer], {
        type: COMIC_IMAGE_MIME[extension] ?? "application/octet-stream",
      });
      pages.push({ name, url: URL.createObjectURL(blob) });
    }
  } catch (error) {
    for (const page of pages) {
      URL.revokeObjectURL(page.url);
    }
    throw error instanceof Error
      ? error
      : new Error("Falha ao extrair imagens do CBZ/ZIP.");
  }
  return pages;
}

function revokeComicPages(pages: ComicPage[]): void {
  for (const page of pages) {
    URL.revokeObjectURL(page.url);
  }
}

export interface BookReaderSource {
  itemId: string;
  title: string;
  /** `pdf`, `epub`, `cbz`, `mobi`, `azw3`, `html` ou `txt`. */
  format: string;
  /** URL local (ex.: `/api/downloads/:id/file`) ou URL do proxy local. */
  url?: string;
  /** ID de um download concluído; resolve para `/api/downloads/:id/file`. */
  downloadId?: string;
  /** Conteúdo já carregado em memória. */
  data?: ArrayBuffer;
  filePath?: string;
}

export interface BookReaderProps {
  source: BookReaderSource;
  initialProgress?: BookProgress | null;
  onBack: () => void;
  onProgressSaved?: (progress: BookProgress) => void;
}

interface TocEntry {
  label: string;
  target: string | number | null;
  depth: number;
  href?: string;
}

interface FoliateLocation {
  fraction?: number;
  cfi?: string;
  location?: { current?: number; total?: number };
  tocItem?: { label?: string } | null;
}

interface FoliateViewElement extends HTMLElement {
  open: (book: File | string) => Promise<void>;
  close?: () => void;
  init: (options: { lastLocation?: string; showTextStart?: boolean }) => Promise<void>;
  goTo: (target: string | number | { fraction: number }) => Promise<unknown>;
  goToFraction: (fraction: number) => Promise<void>;
  next: () => Promise<void>;
  prev: () => Promise<void>;
  book?: {
    toc?: unknown[];
    dir?: string;
  };
  renderer?: HTMLElement & {
    getContents?: () => Array<{ doc: Document; index: number }>;
  };
  lastLocation?: FoliateLocation;
}

interface PdfDocumentLike {
  numPages: number;
  getPage: (pageNumber: number) => Promise<PdfPageLike>;
  getOutline: () => Promise<PdfOutlineItem[] | null>;
  getDestination: (name: string) => Promise<unknown[] | null>;
  getPageIndex: (ref: unknown) => Promise<number>;
  destroy: () => Promise<void>;
}

interface PdfPageLike {
  getViewport: (params: { scale: number }) => { width: number; height: number };
  render: (params: {
    canvasContext: CanvasRenderingContext2D;
    viewport: { width: number; height: number };
  }) => { promise: Promise<void>; cancel: () => void };
}

interface PdfOutlineItem {
  title: string;
  dest?: string | unknown[] | null;
  items?: PdfOutlineItem[];
}

interface EpubRenditionLike {
  display: (target?: string) => Promise<unknown>;
  next: () => Promise<unknown>;
  prev: () => Promise<unknown>;
  on: (event: string, handler: (value: unknown) => void) => void;
  themes: {
    default: (rules: Record<string, Record<string, string>>) => void;
    fontSize: (size: string) => void;
    font: (family: string) => void;
    override: (name: string, value: string, priority?: boolean) => void;
  };
  flow: (flow: string) => void;
  destroy: () => void;
}

interface EpubBookLike {
  renderTo: (
    element: HTMLElement,
    options: Record<string, unknown>,
  ) => EpubRenditionLike;
  loaded: { navigation: Promise<{ toc: Array<{ label: string; href: string; subitems?: unknown[] }> }> };
  destroy: () => void;
}

function readSettings(): ReaderSettings {
  try {
    const raw = window.localStorage.getItem(SETTINGS_STORAGE_KEY);
    if (!raw) {
      return DEFAULT_SETTINGS;
    }
    const parsed = JSON.parse(raw) as Partial<ReaderSettings>;
    return {
      theme: parsed.theme === "light" || parsed.theme === "dark" || parsed.theme === "sepia"
        ? parsed.theme
        : DEFAULT_SETTINGS.theme,
      font: parsed.font === "sans" || parsed.font === "mono" || parsed.font === "serif"
        ? parsed.font
        : DEFAULT_SETTINGS.font,
      fontSize:
        typeof parsed.fontSize === "number" && Number.isFinite(parsed.fontSize)
          ? Math.min(30, Math.max(14, parsed.fontSize))
          : DEFAULT_SETTINGS.fontSize,
      lineHeight:
        typeof parsed.lineHeight === "number" && Number.isFinite(parsed.lineHeight)
          ? Math.min(2.2, Math.max(1.3, parsed.lineHeight))
          : DEFAULT_SETTINGS.lineHeight,
      margin:
        typeof parsed.margin === "number" && Number.isFinite(parsed.margin)
          ? Math.min(64, Math.max(8, parsed.margin))
          : DEFAULT_SETTINGS.margin,
      flow: parsed.flow === "scroll" ? "scroll" : "paginated",
    };
  } catch {
    return DEFAULT_SETTINGS;
  }
}

function writeSettings(settings: ReaderSettings): void {
  try {
    window.localStorage.setItem(SETTINGS_STORAGE_KEY, JSON.stringify(settings));
  } catch {
    // localStorage indisponível: configurações valem nesta sessão.
  }
}

function normalizedFormat(format: string, url?: string): string {
  const direct = format.trim().toLowerCase().replace(/^\./, "");
  if (direct) {
    return direct === "jpeg" || direct === "jpg" ? "cbz" : direct;
  }
  const lower = (url ?? "").toLowerCase().split(/[?#]/)[0];
  const extension = lower.split(".").pop() ?? "";
  return extension || "epub";
}

function formatFromDownload(format: string | undefined, filePath?: string): string {
  const direct = (format ?? "").trim().toLowerCase();
  if (direct) {
    return direct;
  }
  const extension = (filePath ?? "").split(/[\\/]/).pop()?.split(".").pop() ?? "";
  return extension.toLowerCase() || "epub";
}

function pdfFilterFor(theme: ReaderTheme): string | undefined {
  if (theme === "dark") {
    return "invert(0.92) hue-rotate(180deg) contrast(0.96)";
  }
  if (theme === "sepia") {
    return "sepia(0.32) contrast(0.98) brightness(0.98)";
  }
  return undefined;
}

function applyFoliateDocStyle(doc: Document, settings: ReaderSettings): void {
  const theme = THEMES[settings.theme];
  const styleId = "mythra-reader-style";
  let style = doc.getElementById(styleId) as HTMLStyleElement | null;
  if (!style) {
    style = doc.createElement("style");
    style.id = styleId;
    (doc.head ?? doc.documentElement).appendChild(style);
  }
  const fontFamily = FONT_FAMILIES[settings.font];
  const horizontalPadding = settings.flow === "scroll" ? Math.max(12, settings.margin) : settings.margin;
  style.textContent = `
    html, body {
      background: ${theme.bg} !important;
      color: ${theme.fg} !important;
    }
    body {
      font-family: ${fontFamily} !important;
      font-size: ${settings.fontSize}px !important;
      line-height: ${settings.lineHeight} !important;
      padding-left: ${horizontalPadding}px !important;
      padding-right: ${horizontalPadding}px !important;
      padding-top: ${settings.flow === "scroll" ? 16 : Math.max(12, settings.margin / 2)}px !important;
      padding-bottom: ${settings.flow === "scroll" ? 24 : Math.max(12, settings.margin / 2)}px !important;
      margin: 0 !important;
      max-width: none !important;
      overflow-wrap: break-word !important;
      color-scheme: ${settings.theme === "dark" ? "dark" : "light"} !important;
    }
    p, li, span, div, td, th, blockquote, h1, h2, h3, h4, h5, h6 {
      color: inherit !important;
    }
    a { color: ${theme.accent} !important; }
    img, svg, image { max-width: 100% !important; height: auto !important; }
    pre, code { font-family: ${FONT_FAMILIES.mono} !important; }
    ::selection { background: ${theme.fg} !important; color: ${theme.bg} !important; }
  `;
  doc.documentElement.style.setProperty("background-color", theme.bg, "important");
  doc.documentElement.style.setProperty("color", theme.fg, "important");
}

function flattenFoliateToc(items: unknown[], depth = 0): TocEntry[] {
  const result: TocEntry[] = [];
  for (const raw of items) {
    if (!raw || typeof raw !== "object") {
      continue;
    }
    const item = raw as { label?: unknown; href?: unknown; subitems?: unknown[] };
    const label = typeof item.label === "string" ? item.label.trim() : "";
    const href = typeof item.href === "string" ? item.href : null;
    if (label || href) {
      result.push({
        label: label || href || "Seção",
        target: href,
        href: href ?? undefined,
        depth,
      });
    }
    if (Array.isArray(item.subitems) && item.subitems.length > 0) {
      result.push(...flattenFoliateToc(item.subitems, depth + 1));
    }
  }
  return result;
}

function flattenEpubToc(
  items: Array<{ label?: string; href?: string; subitems?: unknown[] }>,
  depth = 0,
): TocEntry[] {
  const result: TocEntry[] = [];
  for (const item of items) {
    if (item.label || item.href) {
      result.push({
        label: (item.label ?? item.href ?? "Seção").trim(),
        target: item.href ?? null,
        href: item.href,
        depth,
      });
    }
    if (Array.isArray(item.subitems)) {
      result.push(
        ...flattenEpubToc(
          item.subitems as Array<{ label?: string; href?: string; subitems?: unknown[] }>,
          depth + 1,
        ),
      );
    }
  }
  return result;
}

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

export default function BookReader({
  source: incomingSource,
  initialProgress = null,
  onBack,
  onProgressSaved,
}: BookReaderProps) {
  const [source, setSource] = useState<BookReaderSource>(incomingSource);
  useEffect(() => {
    setSource(incomingSource);
  }, [incomingSource]);

  const format = useMemo(
    () => normalizedFormat(source.format || formatFromDownload(undefined, source.filePath), source.url),
    [source.format, source.filePath, source.url],
  );
  const isPdf = format === "pdf";
  const isComic = format === "cbz" || format === "zip";

  const [settings, setSettings] = useState<ReaderSettings>(() => readSettings());
  const settingsRef = useRef(settings);
  settingsRef.current = settings;

  const [chromeVisible, setChromeVisible] = useState(true);
  const [chromeTick, setChromeTick] = useState(0);
  const [tocOpen, setTocOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [toc, setToc] = useState<TocEntry[]>([]);
  const [engine, setEngine] = useState<"foliate" | "epubjs" | "pdf" | "comic" | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadingMessage, setLoadingMessage] = useState("Abrindo livro...");
  const [error, setError] = useState<string | null>(null);
  const [comicPages, setComicPages] = useState<ComicPage[]>([]);
  const comicPagesRef = useRef<ComicPage[]>([]);
  const [localOpenError, setLocalOpenError] = useState<string | null>(null);
  const [sampleBusy, setSampleBusy] = useState(false);
  const [currentPage, setCurrentPage] = useState(1);
  const [totalPages, setTotalPages] = useState(1);
  const [percent, setPercent] = useState(0);
  const [saving, setSaving] = useState(false);
  const [savedAt, setSavedAt] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [pdfDoc, setPdfDoc] = useState<PdfDocumentLike | null>(null);
  const [pdfCurrentPage, setPdfCurrentPage] = useState(1);

  const containerRef = useRef<HTMLDivElement>(null);
  const pdfCanvasContainerRef = useRef<HTMLDivElement>(null);
  const pdfScrollContainerRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<FoliateViewElement | null>(null);
  const epubBookRef = useRef<EpubBookLike | null>(null);
  const epubRenditionRef = useRef<EpubRenditionLike | null>(null);
  const pdfDocRef = useRef<PdfDocumentLike | null>(null);
  const restoreLocationRef = useRef<string | null>(null);
  const progressRef = useRef<BookProgress | null>(null);
  const saveTimerRef = useRef<number | undefined>(undefined);
  const lastSavedLocationRef = useRef<string>("");
  const touchStartRef = useRef<{ x: number; y: number; at: number } | null>(null);
  const latestPagesRef = useRef({ current: 1, total: 1 });
  latestPagesRef.current = { current: currentPage, total: totalPages };

  const theme = THEMES[settings.theme];

  const bumpChrome = useCallback(() => {
    setChromeVisible(true);
    setChromeTick((tick) => tick + 1);
  }, []);

  const flushProgress = useCallback(async (keepalive = false) => {
    if (saveTimerRef.current !== undefined) {
      window.clearTimeout(saveTimerRef.current);
      saveTimerRef.current = undefined;
    }
    const draft = progressRef.current;
    if (!draft || draft.location === lastSavedLocationRef.current) {
      return;
    }
    lastSavedLocationRef.current = draft.location;
    setSaving(true);
    setSaveError(null);
    try {
      const saved = await saveBookProgress(
        {
          ...draft,
          file_path: draft.file_path || source.filePath || source.downloadId || source.url || "",
          format: draft.format || format,
          updated_at: new Date().toISOString(),
        },
        { keepalive },
      );
      progressRef.current = saved;
      setSavedAt(saved.updated_at ?? new Date().toISOString());
      onProgressSaved?.(saved);
    } catch (reason) {
      lastSavedLocationRef.current = "";
      setSaveError(reason instanceof Error ? reason.message : "Falha ao salvar progresso.");
    } finally {
      setSaving(false);
    }
  }, [format, onProgressSaved, source.downloadId, source.filePath, source.url]);

  const queueProgress = useCallback(
    (location: string, nextPercent: number, pageCurrent: number, pageTotal: number) => {
      const safePercent = Math.max(0, Math.min(100, nextPercent));
      const safeTotal = Math.max(1, pageTotal);
      const safePage = Math.max(1, Math.min(safeTotal, pageCurrent));
      const progress: BookProgress = {
        item_id: source.itemId,
        file_path: source.filePath || source.downloadId || "",
        format,
        location,
        percent: safePercent,
        updated_at: new Date().toISOString(),
      };
      progressRef.current = progress;
      setPercent(safePercent);
      setCurrentPage(safePage);
      setTotalPages(safeTotal);
      if (saveTimerRef.current !== undefined) {
        window.clearTimeout(saveTimerRef.current);
      }
      saveTimerRef.current = window.setTimeout(() => {
        void flushProgress();
      }, PROGRESS_DEBOUNCE_MS);
    },
    [flushProgress, format, source.downloadId, source.filePath, source.itemId],
  );

  // Persiste configurações localmente.
  useEffect(() => {
    writeSettings(settings);
  }, [settings]);

  // Carrega o progresso salvo (se o pai não forneceu um para este item).
  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    const supplied =
      initialProgress && initialProgress.item_id === source.itemId ? initialProgress : null;
    if (supplied) {
      restoreLocationRef.current = supplied.location || null;
      progressRef.current = supplied;
      lastSavedLocationRef.current = supplied.location;
      setPercent(supplied.percent ?? 0);
      setTotalPages(1);
      setCurrentPage(1);
      return () => controller.abort();
    }
    progressRef.current = null;
    restoreLocationRef.current = null;
    lastSavedLocationRef.current = "";
    setPercent(0);
    setCurrentPage(1);
    setTotalPages(1);
    getBookProgress(source.itemId, controller.signal)
      .then((stored) => {
        if (cancelled) {
          return;
        }
        if (stored) {
          restoreLocationRef.current = stored.location || null;
          progressRef.current = stored;
          lastSavedLocationRef.current = stored.location;
          setPercent(stored.percent ?? 0);
        }
      })
      .catch(() => undefined);
    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [initialProgress, source.itemId]);

  // Carrega os bytes do livro local/stream.
  const [fileBytes, setFileBytes] = useState<ArrayBuffer | null>(null);
  useEffect(() => {
    let cancelled = false;
    let timedOut = false;
    const controller = new AbortController();
    const timeout = window.setTimeout(() => {
      timedOut = true;
      controller.abort();
      if (!cancelled) {
        setError("Tempo esgotado ao carregar o arquivo do livro ou quadrinho.");
        setLoading(false);
      }
    }, 25_000);
    setLoading(true);
    setError(null);
    setLoadingMessage("Carregando livro...");
    setFileBytes(null);
    setEngine(null);
    setToc([]);
    void (async () => {
      try {
        if (source.data) {
          if (!cancelled) {
            setFileBytes(source.data);
          }
          return;
        }
        let url = source.url?.trim() ?? "";
        if (!url && source.downloadId) {
          url = await getDownloadFileUrl(source.downloadId);
        }
        if (!url) {
          throw new Error("Nenhuma fonte local ou URL foi informada para abrir o livro.");
        }
        const localPath = source.filePath?.trim() ?? "";
        const localAsset =
          localPath && !localPath.startsWith("local://")
            ? localAssetUrl(localPath, "")
            : "";
        const fetchBytes = async (target: string): Promise<ArrayBuffer> => {
          const response = await fetch(target, { signal: controller.signal });
          if (!response.ok) {
            throw new Error(
              response.status === 404
                ? "Arquivo não encontrado no dispositivo (HTTP 404)."
                : `Não foi possível carregar o arquivo (HTTP ${response.status}).`,
            );
          }
          return response.arrayBuffer();
        };
        let bytes: ArrayBuffer;
        try {
          bytes = await fetchBytes(localAsset || url);
        } catch (primaryError) {
          if (cancelled || timedOut || controller.signal.aborted) {
            return;
          }
          if (!localAsset || localAsset === url) {
            throw primaryError;
          }
          // Fora do escopo do asset protocol (ex.: pasta de downloads
          // personalizada) ou fora do shell Tauri: usa o servidor local.
          bytes = await fetchBytes(url);
        }
        if (!cancelled) {
          setFileBytes(bytes);
        }
      } catch (reason) {
        if (cancelled || timedOut || controller.signal.aborted) {
          return;
        }
        setError(reason instanceof Error ? reason.message : "Falha ao carregar o arquivo do livro.");
        setLoading(false);
      } finally {
        window.clearTimeout(timeout);
      }
    })();
    return () => {
      cancelled = true;
      window.clearTimeout(timeout);
      controller.abort();
    };
  }, [source.data, source.downloadId, source.url]);

  // Limpeza defensiva ao desmontar o leitor: evita tela preta por estilos
  // residuais no body/html ou fullscreen preso no WebView.
  useEffect(() => {
    return () => {
      cleanupReaderDocumentState();
      revokeComicPages(comicPagesRef.current);
      comicPagesRef.current = [];
    };
  }, []);

  // Libera o documento PDF ao desmontar/trocar de arquivo.
  useEffect(() => {
    return () => {
      const previous = pdfDocRef.current;
      pdfDocRef.current = null;
      if (previous) {
        void previous.destroy().catch(() => undefined);
      }
    };
  }, [source.itemId, source.url, source.downloadId]);

  // Salva progresso pendente ao desmontar.
  useEffect(() => {
    return () => {
      if (saveTimerRef.current !== undefined) {
        window.clearTimeout(saveTimerRef.current);
      }
      const draft = progressRef.current;
      if (draft && draft.location !== lastSavedLocationRef.current) {
        lastSavedLocationRef.current = draft.location;
        void saveBookProgress(
          {
            ...draft,
            file_path: draft.file_path || source.filePath || source.downloadId || source.url || "",
            format: draft.format || format,
            updated_at: new Date().toISOString(),
          },
          { keepalive: true },
        ).catch(() => undefined);
      }
    };
  }, [format, source.downloadId, source.filePath, source.url]);

  /* ----------------------------------------------------------------------- */
  /* PDF (pdfjs-dist)                                                        */
  /* ----------------------------------------------------------------------- */

  useEffect(() => {
    if (!fileBytes || !isPdf) {
      return;
    }
    let cancelled = false;
    setLoading(true);
    setLoadingMessage("Abrindo PDF...");
    setError(null);
    void (async () => {
      try {
        const pdfjs = await import("pdfjs-dist");
        pdfjs.GlobalWorkerOptions.workerSrc = pdfWorkerUrl;
        const loadingTask = pdfjs.getDocument({ data: new Uint8Array(fileBytes.slice(0)) });
        const doc = (await loadingTask.promise) as unknown as PdfDocumentLike;
        if (cancelled) {
          void doc.destroy();
          return;
        }
        pdfDocRef.current = doc;
        setPdfDoc(doc);
        const total = Math.max(1, doc.numPages);
        setTotalPages(total);
        const stored = restoreLocationRef.current ?? "";
        let startPage = 1;
        if (stored.startsWith("page:")) {
          const parsed = Number.parseInt(stored.slice(5), 10);
          if (Number.isFinite(parsed)) {
            startPage = parsed;
          }
        } else if (progressRef.current?.percent) {
          startPage = Math.round((progressRef.current.percent / 100) * total);
        }
        startPage = Math.max(1, Math.min(total, startPage));
        setPdfCurrentPage(startPage);
        setCurrentPage(startPage);
        setPercent(total > 0 ? (startPage / total) * 100 : 0);
        setEngine("pdf");
        setLoading(false);
        setTocLoad(doc);
      } catch (reason) {
        if (!cancelled) {
          setError(reason instanceof Error ? reason.message : "Falha ao abrir o PDF.");
          setLoading(false);
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [fileBytes, isPdf]);

  const setTocLoad = useCallback((doc: PdfDocumentLike) => {
    void (async () => {
      try {
        const outline = await doc.getOutline();
        if (!outline || outline.length === 0) {
          setToc([]);
          return;
        }
        const resolveItems = async (
          items: PdfOutlineItem[],
          depth: number,
        ): Promise<TocEntry[]> => {
          const entries: TocEntry[] = [];
          for (const item of items) {
            let page: number | null = null;
            try {
              if (typeof item.dest === "string") {
                const destination = await doc.getDestination(item.dest);
                const ref = Array.isArray(destination) ? destination[0] : null;
                if (ref) {
                  page = (await doc.getPageIndex(ref)) + 1;
                }
              } else if (Array.isArray(item.dest)) {
                const ref = item.dest[0];
                if (ref) {
                  page = (await doc.getPageIndex(ref)) + 1;
                }
              }
            } catch {
              page = null;
            }
            entries.push({
              label: (item.title || "Seção").trim(),
              target: page,
              depth,
            });
            if (item.items && item.items.length > 0) {
              entries.push(...(await resolveItems(item.items, depth + 1)));
            }
          }
          return entries;
        };
        const entries = await resolveItems(outline, 0);
        setToc(entries);
      } catch {
        setToc([]);
      }
    })();
  }, []);

  const pdfPageFromScroll = useCallback(() => {
    const container = pdfScrollContainerRef.current;
    if (!container) {
      return;
    }
    const wrappers = Array.from(container.querySelectorAll<HTMLElement>("[data-pdf-page]"));
    if (wrappers.length === 0) {
      return;
    }
    const containerTop = container.getBoundingClientRect().top;
    const marker = container.clientHeight * 0.35;
    let active = 1;
    for (const wrapper of wrappers) {
      const pageNumber = Number(wrapper.dataset.pdfPage);
      const relativeTop =
        wrapper.getBoundingClientRect().top - containerTop + container.scrollTop;
      if (Number.isFinite(pageNumber) && relativeTop <= container.scrollTop + marker) {
        active = pageNumber;
      }
    }
    const total = Math.max(1, pdfDocRef.current?.numPages ?? totalPages);
    if (active !== currentPage) {
      setPdfCurrentPage(active);
      const nextPercent = (active / total) * 100;
      setPercent(nextPercent);
      queueProgress(`page:${active}`, nextPercent, active, total);
    }
  }, [currentPage, queueProgress, totalPages]);

  // Renderização paginada do PDF (página atual em canvas).
  useEffect(() => {
    if (!isPdf || engine !== "pdf" || !pdfDoc || settings.flow !== "paginated") {
      return;
    }
    let cancelled = false;
    let renderTask: { cancel: () => void } | null = null;
    void (async () => {
      try {
        const page = await pdfDoc.getPage(Math.max(1, Math.min(pdfDoc.numPages, pdfCurrentPage)));
        if (cancelled) {
          return;
        }
        const baseViewport = page.getViewport({ scale: 1 });
        const host = pdfCanvasContainerRef.current;
        const maxWidth = Math.min(
          Math.max(280, (host?.clientWidth ?? window.innerWidth) - 32),
          1100,
        );
        const maxHeight = Math.max(320, window.innerHeight - 150);
        const scale = Math.min(maxWidth / baseViewport.width, maxHeight / baseViewport.height);
        const dpr = Math.min(window.devicePixelRatio || 1, 2.5);
        const viewport = page.getViewport({ scale: scale * dpr });
        const canvas = host?.querySelector<HTMLCanvasElement>("canvas");
        if (!canvas || !host) {
          return;
        }
        canvas.width = Math.max(1, Math.floor(viewport.width));
        canvas.height = Math.max(1, Math.floor(viewport.height));
        canvas.style.width = `${Math.floor(baseViewport.width * scale)}px`;
        canvas.style.height = `${Math.floor(baseViewport.height * scale)}px`;
        const context = canvas.getContext("2d");
        if (!context) {
          return;
        }
        context.fillStyle = "#ffffff";
        context.fillRect(0, 0, canvas.width, canvas.height);
        const task = page.render({ canvasContext: context, viewport });
        renderTask = task;
        await task.promise;
      } catch (reason) {
        if (
          !cancelled &&
          !(reason instanceof Error && /cancel/i.test(reason.message))
        ) {
          setError(reason instanceof Error ? reason.message : "Falha ao renderizar página do PDF.");
        }
      }
    })();
    return () => {
      cancelled = true;
      renderTask?.cancel();
    };
  }, [engine, isPdf, pdfCurrentPage, pdfDoc, settings.flow]);

  // Renderização em scroll contínuo do PDF (canvas sequenciais).
  useEffect(() => {
    if (!isPdf || engine !== "pdf" || !pdfDoc || settings.flow !== "scroll") {
      return;
    }
    const host = pdfScrollContainerRef.current;
    if (!host) {
      return;
    }
    let cancelled = false;
    host.innerHTML = "";
    const total = Math.max(1, pdfDoc.numPages);
    const restorePage = Math.max(1, Math.min(total, pdfCurrentPage));
    void (async () => {
      for (let pageNumber = 1; pageNumber <= total; pageNumber += 1) {
        if (cancelled) {
          break;
        }
        try {
          const page = await pdfDoc.getPage(pageNumber);
          if (cancelled) {
            break;
          }
          const baseViewport = page.getViewport({ scale: 1 });
          const maxWidth = Math.min(Math.max(280, host.clientWidth - 24), 980);
          const scale = maxWidth / baseViewport.width;
          const dpr = Math.min(window.devicePixelRatio || 1, 2.5);
          const viewport = page.getViewport({ scale: scale * dpr });
          const wrapper = document.createElement("div");
          wrapper.dataset.pdfPage = String(pageNumber);
          wrapper.style.display = "flex";
          wrapper.style.justifyContent = "center";
          wrapper.style.padding = "10px 0";
          const canvas = document.createElement("canvas");
          canvas.width = Math.max(1, Math.floor(viewport.width));
          canvas.height = Math.max(1, Math.floor(viewport.height));
          canvas.style.width = `${Math.floor(baseViewport.width * scale)}px`;
          canvas.style.height = `${Math.floor(baseViewport.height * scale)}px`;
          canvas.style.background = "#ffffff";
          canvas.style.boxShadow = "0 2px 14px rgba(0,0,0,0.18)";
          wrapper.appendChild(canvas);
          host.appendChild(wrapper);
          const context = canvas.getContext("2d");
          if (context) {
            context.fillStyle = "#ffffff";
            context.fillRect(0, 0, canvas.width, canvas.height);
            await page.render({ canvasContext: context, viewport }).promise;
          }
          if (pageNumber === 1) {
            setLoading(false);
          }
        } catch {
          if (!cancelled) {
            setError("Falha ao renderizar páginas do PDF em modo contínuo.");
            setLoading(false);
          }
          break;
        }
      }
      if (!cancelled && restorePage > 1) {
        window.setTimeout(() => {
          const target = host.querySelector<HTMLElement>(
            `[data-pdf-page="${restorePage}"]`,
          );
          target?.scrollIntoView({ block: "start", behavior: "auto" });
        }, 50);
      }
    })();
    return () => {
      cancelled = true;
      host.innerHTML = "";
    };
  }, [engine, isPdf, pdfDoc, settings.flow]);

  const goToPdfPage = useCallback(
    (pageNumber: number) => {
      const doc = pdfDocRef.current;
      const total = Math.max(1, doc?.numPages ?? totalPages);
      const next = Math.max(1, Math.min(total, Math.round(pageNumber)));
      setPdfCurrentPage(next);
      const nextPercent = (next / total) * 100;
      setCurrentPage(next);
      setPercent(nextPercent);
      queueProgress(`page:${next}`, nextPercent, next, total);
      if (settingsRef.current.flow === "scroll") {
        const host = pdfScrollContainerRef.current;
        const target = host?.querySelector<HTMLElement>(`[data-pdf-page="${next}"]`);
        target?.scrollIntoView({ block: "start", behavior: "auto" });
      }
      bumpChrome();
    },
    [bumpChrome, queueProgress, totalPages],
  );

  /* ----------------------------------------------------------------------- */
  /* CBZ / ZIP (quadrinhos): leitor próprio com JSZip                        */
  /* ----------------------------------------------------------------------- */

  useEffect(() => {
    if (!fileBytes || isPdf || !isComic) {
      return;
    }
    let cancelled = false;
    const timeout = window.setTimeout(() => {
      if (!cancelled) {
        setError("Tempo esgotado ao abrir o quadrinho (CBZ/ZIP).");
        setLoading(false);
      }
    }, 25_000);
    const container = containerRef.current;
    if (container) {
      container.innerHTML = "";
    }
    setEngine(null);
    setLoading(true);
    setError(null);
    setLoadingMessage("Abrindo quadrinho...");
    setToc([]);
    void (async () => {
      try {
        const pages = await loadComicArchive(fileBytes);
        if (cancelled) {
          revokeComicPages(pages);
          return;
        }
        revokeComicPages(comicPagesRef.current);
        comicPagesRef.current = pages;
        setComicPages(pages);
        const total = pages.length;
        const stored = restoreLocationRef.current ?? "";
        let startPage = 1;
        if (stored.startsWith("page:")) {
          const parsed = Number.parseInt(stored.slice(5), 10);
          if (Number.isFinite(parsed)) {
            startPage = parsed;
          }
        } else if (progressRef.current?.percent) {
          startPage = Math.round((progressRef.current.percent / 100) * total);
        }
        startPage = Math.max(1, Math.min(total, startPage));
        setTotalPages(total);
        setCurrentPage(startPage);
        setPercent(total > 0 ? (startPage / total) * 100 : 0);
        setToc(
          pages.map((page, index) => ({
            label: page.name,
            target: `page:${index + 1}`,
            href: `page:${index + 1}`,
            depth: 0,
          })),
        );
        setEngine("comic");
        setLoading(false);
      } catch (reason) {
        if (!cancelled) {
          setError(
            reason instanceof Error
              ? reason.message
              : "Não foi possível abrir o quadrinho (CBZ/ZIP).",
          );
          setLoading(false);
        }
      } finally {
        window.clearTimeout(timeout);
      }
    })();
    return () => {
      cancelled = true;
      window.clearTimeout(timeout);
    };
  }, [fileBytes, isComic, isPdf]);

  /* ----------------------------------------------------------------------- */
  /* EPUB / MOBI (foliate-js) com fallback epubjs                            */
  /* ----------------------------------------------------------------------- */

  useEffect(() => {
    if (!fileBytes || isPdf || isComic) {
      return;
    }
    let cancelled = false;
    const container = containerRef.current;
    if (container) {
      container.innerHTML = "";
    }
    setEngine(null);
    setLoading(true);
    setError(null);
    setLoadingMessage(format === "cbz" ? "Abrindo quadrinho..." : "Abrindo livro...");

    const startEpubJsFallback = async (reason: unknown) => {
      if (cancelled) {
        return;
      }
      try {
        const epubjsModule = (await import("epubjs")) as unknown as {
          default: (input: ArrayBuffer) => EpubBookLike;
        } | { default?: { default?: (input: ArrayBuffer) => EpubBookLike } };
        const createBook =
          (epubjsModule as { default?: (input: ArrayBuffer) => EpubBookLike }).default ??
          (epubjsModule as { default?: { default?: (input: ArrayBuffer) => EpubBookLike } }).default
            ?.default;
        if (!createBook) {
          throw new Error("epubjs indisponível");
        }
        if (!container) {
          throw new Error("contêiner do leitor indisponível");
        }
        container.innerHTML = "";
        const book = createBook(fileBytes.slice(0));
        const rendition = book.renderTo(container, {
          width: "100%",
          height: "100%",
          flow: settingsRef.current.flow === "scroll" ? "scrolled-doc" : "paginated",
          spread: "none",
        });
        epubBookRef.current = book;
        epubRenditionRef.current = rendition;
        rendition.on("relocated", (raw) => {
          const location = raw as {
            start?: { cfi?: string; percentage?: number; displayed?: { page?: number; total?: number } };
          };
          const cfi = location.start?.cfi ?? "";
          const fraction = typeof location.start?.percentage === "number"
            ? location.start.percentage
            : 0;
          const pages = location.start?.displayed;
          const pageCurrent = typeof pages?.page === "number" ? pages.page + 1 : Math.round(fraction * 100);
          const pageTotal = typeof pages?.total === "number" ? pages.total : 100;
          queueProgress(cfi || `fraction:${fraction}`, fraction * 100, pageCurrent, pageTotal);
        });
        book.loaded.navigation
          .then((navigation) => {
            if (!cancelled) {
              setToc(flattenEpubToc(navigation.toc ?? []));
            }
          })
          .catch(() => undefined);
        const restore = restoreLocationRef.current;
        if (restore && !restore.startsWith("fraction:") && !restore.startsWith("page:")) {
          await rendition.display(restore);
        } else if (restore?.startsWith("fraction:")) {
          const fraction = Number(restore.slice(9));
          if (Number.isFinite(fraction) && fraction > 0) {
            await rendition.display(`${Math.max(0, Math.min(0.99, fraction)) * 100}%`);
          }
        }
        applyEpubJsSettings(rendition, settingsRef.current);
        if (!cancelled) {
          setEngine("epubjs");
          setLoading(false);
        }
      } catch (fallbackError) {
        if (!cancelled) {
          const firstMessage = reason instanceof Error ? reason.message : String(reason);
          const fallbackMessage =
            fallbackError instanceof Error ? fallbackError.message : String(fallbackError);
          setError(`Não foi possível abrir o livro com foliate-js (${firstMessage}) nem com epubjs (${fallbackMessage}).`);
          setLoading(false);
        }
      }
    };

    void (async () => {
      try {
        await import("foliate-js/view.js");
        if (cancelled || !container) {
          return;
        }
        const view = document.createElement("foliate-view") as FoliateViewElement;
        view.style.display = "block";
        view.style.width = "100%";
        view.style.height = "100%";
        viewRef.current = view;
        container.innerHTML = "";
        container.appendChild(view);

        view.addEventListener("relocate", (event) => {
          const detail = (event as CustomEvent<FoliateLocation>).detail;
          if (!detail) {
            return;
          }
          const fraction = typeof detail.fraction === "number" ? detail.fraction : 0;
          const nextPercent = Math.max(0, Math.min(100, fraction * 100));
          const location = detail.location;
          const pageTotal = Math.max(1, location?.total ?? 1);
          const pageCurrent = Math.min(pageTotal, (location?.current ?? 0) + 1);
          const cfi = detail.cfi || `fraction:${fraction}`;
          queueProgress(cfi, nextPercent, pageCurrent, pageTotal);
        });
        view.addEventListener("load", (event) => {
          const detail = (event as CustomEvent<{ doc?: Document }>).detail;
          if (detail?.doc) {
            applyFoliateDocStyle(detail.doc, settingsRef.current);
          }
        });
        const extension = format === "cbz" ? "cbz" : format === "mobi" ? "mobi" : format === "azw3" ? "azw3" : "epub";
        const fileName = `${(source.title || "livro").replace(/[\\/:*?"<>|]+/g, "_").slice(0, 80) || "livro"}.${extension}`;
        const file = new File([fileBytes], fileName, {
          type: FORMAT_MIME[extension] ?? "application/octet-stream",
        });
        await view.open(file);
        if (cancelled) {
          return;
        }
        setToc(flattenFoliateToc(view.book?.toc ?? []));
        if (view.renderer) {
          view.renderer.setAttribute(
            "flow",
            settingsRef.current.flow === "scroll" ? "scrolled" : "paginated",
          );
          view.renderer.setAttribute("max-inline-size", "760px");
          view.renderer.setAttribute("gap", "6%");
        }
        const restore = restoreLocationRef.current;
        if (restore) {
          if (restore.startsWith("fraction:")) {
            const fraction = Number(restore.slice(9));
            await view.goToFraction(Number.isFinite(fraction) ? fraction : 0);
          } else if (restore.startsWith("page:")) {
            await view.init({ showTextStart: true });
          } else {
            await view.init({ lastLocation: restore });
          }
        } else {
          await view.init({ showTextStart: true });
        }
        if (!cancelled) {
          setEngine("foliate");
          setLoading(false);
        }
      } catch (reason) {
        if (cancelled) {
          return;
        }
        viewRef.current = null;
        if (format === "epub" || format === "cbz" || format === "mobi" || format === "azw3") {
          if (format === "epub") {
            await startEpubJsFallback(reason);
          } else {
            setError(
              reason instanceof Error
                ? reason.message
                : "Não foi possível abrir este formato com foliate-js.",
            );
            setLoading(false);
          }
        } else {
          setError(
            reason instanceof Error ? reason.message : "Não foi possível abrir o livro.",
          );
          setLoading(false);
        }
      }
    })();

    return () => {
      cancelled = true;
      const view = viewRef.current;
      if (view) {
        try {
          view.close?.();
        } catch {
          // ignore
        }
        viewRef.current = null;
      }
      if (epubRenditionRef.current) {
        try {
          epubRenditionRef.current.destroy();
        } catch {
          // ignore
        }
        epubRenditionRef.current = null;
      }
      if (epubBookRef.current) {
        try {
          epubBookRef.current.destroy();
        } catch {
          // ignore
        }
        epubBookRef.current = null;
      }
      if (container) {
        container.innerHTML = "";
      }
    };
  }, [fileBytes, format, isPdf, queueProgress, source.title]);

  // Aplica tema/tipografia/flow quando as configurações mudam.
  useEffect(() => {
    if (engine === "foliate") {
      const view = viewRef.current;
      if (!view) {
        return;
      }
      if (view.renderer) {
        view.renderer.setAttribute(
          "flow",
          settings.flow === "scroll" ? "scrolled" : "paginated",
        );
      }
      try {
        const contents = view.renderer?.getContents?.() ?? [];
        for (const content of contents) {
          applyFoliateDocStyle(content.doc, settings);
        }
      } catch {
        // conteúdo ainda não montado
      }
    } else if (engine === "epubjs") {
      const rendition = epubRenditionRef.current;
      if (rendition) {
        applyEpubJsSettings(rendition, settings);
      }
    }
  }, [engine, settings]);

  /* ----------------------------------------------------------------------- */
  /* Navegação, atalhos, swipe e auto-ocultar barras                         */
  /* ----------------------------------------------------------------------- */

  const goToComicPage = useCallback(
    (pageNumber: number) => {
      const total = Math.max(1, comicPagesRef.current.length || totalPages);
      const next = Math.max(1, Math.min(total, Math.round(pageNumber)));
      const nextPercent = (next / total) * 100;
      setCurrentPage(next);
      setPercent(nextPercent);
      queueProgress(`page:${next}`, nextPercent, next, total);
      bumpChrome();
    },
    [bumpChrome, queueProgress, totalPages],
  );

  const goNext = useCallback(() => {
    bumpChrome();
    if (engine === "comic") {
      goToComicPage(currentPage + 1);
      return;
    }
    if (engine === "pdf") {
      goToPdfPage(pdfCurrentPage + 1);
      return;
    }
    if (engine === "foliate" && viewRef.current) {
      void viewRef.current.next().catch(() => undefined);
      return;
    }
    if (engine === "epubjs" && epubRenditionRef.current) {
      void Promise.resolve(epubRenditionRef.current.next()).catch(() => undefined);
    }
  }, [bumpChrome, currentPage, engine, goToComicPage, goToPdfPage, pdfCurrentPage]);

  const goPrevious = useCallback(() => {
    bumpChrome();
    if (engine === "comic") {
      goToComicPage(currentPage - 1);
      return;
    }
    if (engine === "pdf") {
      goToPdfPage(pdfCurrentPage - 1);
      return;
    }
    if (engine === "foliate" && viewRef.current) {
      void viewRef.current.prev().catch(() => undefined);
      return;
    }
    if (engine === "epubjs" && epubRenditionRef.current) {
      void Promise.resolve(epubRenditionRef.current.prev()).catch(() => undefined);
    }
  }, [bumpChrome, currentPage, engine, goToComicPage, goToPdfPage, pdfCurrentPage]);

  const goToTocEntry = useCallback(
    (entry: TocEntry) => {
      setTocOpen(false);
      bumpChrome();
      if (engine === "comic") {
        const target = typeof entry.target === "string" ? entry.target : "";
        const page = Number.parseInt(target.replace(/^page:/, ""), 10);
        if (Number.isFinite(page)) {
          goToComicPage(page);
        }
        return;
      }
      if (engine === "pdf") {
        if (typeof entry.target === "number" && Number.isFinite(entry.target)) {
          goToPdfPage(entry.target);
        }
        return;
      }
      if (engine === "foliate" && viewRef.current && entry.href) {
        void viewRef.current.goTo(entry.href).catch(() => undefined);
        return;
      }
      if (engine === "epubjs" && epubRenditionRef.current && entry.href) {
        void Promise.resolve(epubRenditionRef.current.display(entry.href)).catch(() => undefined);
      }
    },
    [bumpChrome, engine, goToComicPage, goToPdfPage],
  );

  const handleSliderChange = useCallback(
    (value: number) => {
      if (engine === "pdf") {
        goToPdfPage(value);
        return;
      }
      if (engine === "comic") {
        const total = Math.max(1, comicPagesRef.current.length || totalPages);
        goToComicPage((Math.max(0, Math.min(100, value)) / 100) * total);
        return;
      }
      const fraction = Math.max(0, Math.min(1, value / 100));
      const total = Math.max(1, totalPages);
      const page = Math.max(1, Math.min(total, Math.round(fraction * total)));
      queueProgress(`fraction:${fraction}`, fraction * 100, page, total);
      if (engine === "foliate" && viewRef.current) {
        void viewRef.current.goToFraction(fraction).catch(() => undefined);
      } else if (engine === "epubjs" && epubRenditionRef.current) {
        void Promise.resolve(
          epubRenditionRef.current.display(`${Math.round(fraction * 100)}%`),
        ).catch(() => undefined);
      }
    },
    [engine, goToComicPage, goToPdfPage, queueProgress, totalPages],
  );

  // Atalhos de teclado desktop.
  useEffect(() => {
    const handleKeyDown = (event: KeyboardEvent) => {
      const target = event.target;
      if (
        target instanceof HTMLElement &&
        (["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) || target.isContentEditable)
      ) {
        if (event.key === "Escape") {
          (target as HTMLElement).blur();
        }
        return;
      }
      if (event.altKey || event.ctrlKey || event.metaKey) {
        return;
      }
      if (event.key === "ArrowLeft") {
        event.preventDefault();
        goPrevious();
      } else if (event.key === "ArrowRight") {
        event.preventDefault();
        goNext();
      } else if (event.key === "Escape") {
        event.preventDefault();
        if (tocOpen || settingsOpen) {
          setTocOpen(false);
          setSettingsOpen(false);
        } else {
          void flushProgress().finally(() => {
            cleanupReaderDocumentState();
            onBack();
          });
        }
      } else if (event.key.toLowerCase() === "f") {
        event.preventDefault();
        void toggleFullscreen();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [flushProgress, goNext, goPrevious, onBack, settingsOpen, tocOpen, toggleFullscreen]);

  // Fullscreen state + atalho F.
  async function toggleFullscreen() {
    try {
      if (document.fullscreenElement) {
        await document.exitFullscreen();
      } else {
        await document.documentElement.requestFullscreen();
      }
    } catch {
      // WebView sem suporte a Fullscreen API.
    }
  }

  useEffect(() => {
    const handleFullscreen = () => setIsFullscreen(Boolean(document.fullscreenElement));
    document.addEventListener("fullscreenchange", handleFullscreen);
    return () => document.removeEventListener("fullscreenchange", handleFullscreen);
  }, []);

  // Auto-oculta barras após inatividade.
  useEffect(() => {
    if (tocOpen || settingsOpen || loading || error) {
      setChromeVisible(true);
      return;
    }
    const timer = window.setTimeout(() => {
      setChromeVisible(false);
    }, AUTO_HIDE_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [chromeTick, error, loading, settingsOpen, tocOpen]);

  const handleTouchStart = (event: ReactTouchEvent) => {
    const touch = event.touches[0];
    if (!touch) {
      return;
    }
    touchStartRef.current = { x: touch.clientX, y: touch.clientY, at: Date.now() };
    bumpChrome();
  };

  const handleTouchEnd = (event: ReactTouchEvent) => {
    const start = touchStartRef.current;
    touchStartRef.current = null;
    if (!start) {
      return;
    }
    const touch = event.changedTouches[0];
    if (!touch) {
      return;
    }
    const dx = touch.clientX - start.x;
    const dy = touch.clientY - start.y;
    const elapsed = Date.now() - start.at;
    if (Math.abs(dx) < 12 && Math.abs(dy) < 12 && elapsed < 350) {
      setChromeVisible((visible) => !visible);
      return;
    }
    if (Math.abs(dx) > 60 && Math.abs(dy) < 90 && elapsed < 900) {
      if (dx < 0) {
        goNext();
      } else {
        goPrevious();
      }
    }
  };

  const safeBack = useCallback(() => {
    exitFullscreenIfActive();
    void flushProgress().finally(() => {
      cleanupReaderDocumentState();
      onBack();
    });
  }, [flushProgress, onBack]);

  const handleLocalBookSelected = useCallback((nextSource: BookReaderSource) => {
    setLocalOpenError(null);
    setError(null);
    setFileBytes(null);
    setEngine(null);
    setPdfDoc(null);
    setComicPages([]);
    revokeComicPages(comicPagesRef.current);
    comicPagesRef.current = [];
    setLoading(true);
    setLoadingMessage("Abrindo arquivo local...");
    setChromeVisible(true);
    setSource(nextSource);
    if (nextSource.itemId.startsWith("local:")) {
      void touchLocalBook(nextSource.itemId);
    }
  }, []);

  const openSampleBook = useCallback(async () => {
    if (sampleBusy) {
      return;
    }
    setSampleBusy(true);
    setLocalOpenError(null);
    try {
      const { source: sampleSource } = await fetchSampleLocalBook();
      handleLocalBookSelected(sampleSource);
    } catch (reason) {
      setLocalOpenError(
        reason instanceof Error
          ? reason.message
          : "Não foi possível baixar o livro de exemplo.",
      );
    } finally {
      setSampleBusy(false);
    }
  }, [handleLocalBookSelected, sampleBusy]);

  /* ----------------------------------------------------------------------- */
  /* Render                                                                  */
  /* ----------------------------------------------------------------------- */

  const sliderMax = isPdf ? Math.max(1, totalPages) : 100;
  const sliderValue = isPdf
    ? Math.max(1, Math.min(sliderMax, pdfCurrentPage || currentPage))
    : Math.max(0, Math.min(100, percent));
  const sliderProgress = sliderMax > 0 ? (sliderValue / sliderMax) * 100 : 0;
  const progressStyle = { "--range-progress": `${sliderProgress}%` } as CSSProperties;
  const panelStyle: CSSProperties = {
    background: theme.panel,
    color: theme.fg,
    borderColor: settings.theme === "dark" ? "rgba(255,255,255,0.16)" : "rgba(0,0,0,0.14)",
  };
  const iconButtonClass =
    "inline-flex h-11 w-11 items-center justify-center rounded-full transition focus-visible:outline-offset-2 disabled:opacity-40";
  const iconStyle: CSSProperties = {
    color: theme.fg,
    background: "transparent",
  };

  return (
    <div
      className="book-reader fixed inset-0 z-[70] select-none overflow-hidden"
      style={{ background: theme.bg, color: theme.fg }}
      onMouseMove={bumpChrome}
      onTouchStart={handleTouchStart}
      onTouchEnd={handleTouchEnd}
      onScroll={bumpChrome}
    >
      {/* Área do conteúdo */}
      <div
        className="absolute inset-0"
        style={{
          background: theme.bg,
          paddingTop: "var(--safe-top)",
        }}
      >
        {isComic ? (
          settings.flow === "paginated" ? (
            <div
              className="flex h-full w-full items-center justify-center overflow-auto px-2 py-16"
              style={{ background: theme.bg }}
              onClick={(event) => {
                if (event.target === event.currentTarget) {
                  bumpChrome();
                }
              }}
            >
              {comicPages.length > 0 ? (
                <img
                  key={comicPages[Math.max(0, Math.min(comicPages.length - 1, currentPage - 1))]?.url}
                  src={
                    comicPages[
                      Math.max(0, Math.min(comicPages.length - 1, currentPage - 1))
                    ]?.url
                  }
                  alt={`Página ${Math.max(1, Math.min(comicPages.length, currentPage))} de ${comicPages.length}`}
                  className="mx-auto block max-h-full max-w-full object-contain"
                  draggable={false}
                />
              ) : null}
            </div>
          ) : (
            <div
              className="h-full w-full overflow-y-auto px-2"
              style={{
                background: theme.bg,
                paddingTop: "calc(64px + var(--safe-top))",
                paddingBottom: "96px",
              }}
              onScroll={bumpChrome}
            >
              <div className="mx-auto flex w-full max-w-5xl flex-col items-center gap-2">
                {comicPages.map((page, index) => (
                  <img
                    key={`${page.name}:${index}`}
                    src={page.url}
                    alt={`Página ${index + 1} de ${comicPages.length}`}
                    className="block w-full max-w-full object-contain"
                    loading={index < 3 ? "eager" : "lazy"}
                    draggable={false}
                    data-comic-page={index + 1}
                  />
                ))}
              </div>
            </div>
          )
        ) : isPdf ? (
          settings.flow === "paginated" ? (
            <div
              ref={pdfCanvasContainerRef}
              className="flex h-full w-full items-center justify-center overflow-auto px-4 py-16"
              onClick={(event) => {
                if (event.target === event.currentTarget) {
                  bumpChrome();
                }
              }}
            >
              <canvas
                className="block max-h-full max-w-full rounded shadow-lg"
                style={{ filter: pdfFilterFor(settings.theme), background: "#ffffff" }}
              />
            </div>
          ) : (
            <div
              ref={pdfScrollContainerRef}
              className="h-full w-full overflow-y-auto px-2"
              style={{
                paddingTop: `calc(64px + var(--safe-top))`,
                paddingBottom: "96px",
                filter: pdfFilterFor(settings.theme),
              }}
              onScroll={pdfPageFromScroll}
            />
          )
        ) : (
          <div
            ref={containerRef}
            className="h-full w-full"
            style={{
              background: theme.bg,
              filter: engine === "foliate" ? undefined : undefined,
            }}
          />
        )}

        {localOpenError && (
          <div
            className="absolute left-1/2 top-[calc(var(--safe-top)+64px)] z-40 w-[min(92vw,520px)] -translate-x-1/2 rounded-xl border px-3 py-2 text-xs shadow-xl"
            style={{ ...panelStyle, color: "#b91c1c" }}
            role="alert"
          >
            {localOpenError}
          </div>
        )}

        {loading && !error && (
          <div
            className="absolute inset-0 z-10 flex flex-col items-center justify-center gap-3"
            style={{ background: theme.bg, color: theme.muted }}
            role="status"
            aria-live="polite"
          >
            <LoaderCircle size={28} className="animate-spin" aria-hidden="true" />
            <p className="text-sm font-medium">{loadingMessage}</p>
          </div>
        )}

        {error && (
          <div
            className="absolute inset-0 z-10 flex flex-col items-center justify-center gap-4 px-6 text-center"
            style={{ background: theme.bg, color: theme.fg }}
            role="alert"
          >
            <TriangleAlert size={30} aria-hidden="true" />
            <div className="max-w-md space-y-1.5">
              <h2 className="text-base font-bold">Não foi possível abrir o livro</h2>
              <p className="text-sm leading-relaxed" style={{ color: theme.muted }}>
                {error}
              </p>
            </div>
            <div className="flex flex-wrap items-center justify-center gap-2">
              <LocalBookButton
                onSelect={handleLocalBookSelected}
                onError={setLocalOpenError}
                style={{ color: theme.fg, borderColor: "rgba(128,128,128,0.45)" }}
                className="inline-flex min-h-11 items-center gap-2 rounded-full border bg-transparent px-4 text-xs font-semibold sm:text-sm"
              />
              <button
                type="button"
                className="inline-flex h-11 items-center gap-2 rounded-full border px-4 text-xs font-semibold sm:text-sm"
                style={{ borderColor: "rgba(128,128,128,0.45)", color: theme.fg }}
                disabled={sampleBusy}
                onClick={() => {
                  void openSampleBook();
                }}
              >
                {sampleBusy ? (
                  <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
                ) : (
                  <Download size={15} aria-hidden="true" />
                )}
                Baixar e testar livro de exemplo
              </button>
              <button
                type="button"
                className="inline-flex h-11 items-center gap-2 rounded-full border px-4 text-xs font-semibold sm:text-sm"
                style={{ borderColor: "rgba(128,128,128,0.45)", color: theme.fg }}
                onClick={() => {
                  setError(null);
                  setFileBytes(null);
                }}
              >
                <RotateCcw size={15} aria-hidden="true" />
                Tentar novamente
              </button>
              <button
                type="button"
                className="inline-flex h-11 items-center gap-2 rounded-full border px-4 text-sm font-semibold"
                style={{ borderColor: "rgba(0,0,0,0.2)" }}
                onClick={safeBack}
              >
                <ArrowLeft size={15} aria-hidden="true" />
                Voltar
              </button>
            </div>
          </div>
        )}

        {/* Setas de página no modo paginado */}
        {!loading && !error && settings.flow === "paginated" && (
          <>
            <button
              type="button"
              aria-label="Página anterior"
              title="Página anterior (←)"
              onClick={goPrevious}
              className={cn(
                "absolute left-0 top-1/2 z-20 flex h-24 w-[12%] max-w-[72px] -translate-y-1/2 items-center justify-start pl-2 transition-opacity sm:pl-4",
                chromeVisible ? "opacity-100" : "opacity-0",
              )}
            >
              <span
                className="flex h-11 w-11 items-center justify-center rounded-full shadow-md backdrop-blur-sm"
                style={{ background: theme.panel, color: theme.fg }}
              >
                <ChevronLeft size={22} aria-hidden="true" />
              </span>
            </button>
            <button
              type="button"
              aria-label="Próxima página"
              title="Próxima página (→)"
              onClick={goNext}
              className={cn(
                "absolute right-0 top-1/2 z-20 flex h-24 w-[12%] max-w-[72px] -translate-y-1/2 items-center justify-end pr-2 transition-opacity sm:pr-4",
                chromeVisible ? "opacity-100" : "opacity-0",
              )}
            >
              <span
                className="flex h-11 w-11 items-center justify-center rounded-full shadow-md backdrop-blur-sm"
                style={{ background: theme.panel, color: theme.fg }}
              >
                <ChevronRight size={22} aria-hidden="true" />
              </span>
            </button>
          </>
        )}
      </div>

      {/* Barra superior auto-ocultável */}
      <header
        className={cn(
          "absolute inset-x-0 top-0 z-30 border-b backdrop-blur-md transition-transform duration-200",
          chromeVisible ? "translate-y-0" : "-translate-y-full",
        )}
        style={{
          ...panelStyle,
          paddingTop: "var(--safe-top)",
          background: theme.panel,
        }}
      >
        <div className="flex h-14 items-center gap-1 px-2 sm:px-4">
          <button
            type="button"
            className={iconButtonClass}
            style={iconStyle}
            onClick={safeBack}
            aria-label="Voltar"
            title="Voltar (Esc)"
          >
            <ArrowLeft size={20} aria-hidden="true" />
          </button>
          <div className="min-w-0 flex-1">
            <h1 className="truncate text-sm font-semibold sm:text-base">{source.title}</h1>
            <p className="truncate text-[10px] font-medium uppercase tracking-wider" style={{ color: theme.muted }}>
              {format.toUpperCase()} · Leitor offline
              {saving ? " · Salvando..." : savedAt ? " · Progresso salvo" : ""}
            </p>
          </div>
          <LocalBookButton
            compact
            label="Abrir arquivo local (.epub / .pdf / .cbz / .zip)"
            onSelect={handleLocalBookSelected}
            onError={setLocalOpenError}
            style={{ ...iconStyle, border: "1px solid rgba(128,128,128,0.35)", width: "auto", padding: "0 10px" }}
            className="inline-flex h-11 shrink-0 items-center gap-1.5 rounded-full text-xs font-semibold transition hover:opacity-80"
          />
          <button
            type="button"
            className={iconButtonClass}
            style={iconStyle}
            onClick={() => {
              setTocOpen((open) => !open);
              setSettingsOpen(false);
              bumpChrome();
            }}
            aria-label="Sumário"
            title="Sumário / TOC"
          >
            <List size={20} aria-hidden="true" />
          </button>
          <button
            type="button"
            className={iconButtonClass}
            style={iconStyle}
            onClick={() => {
              setSettingsOpen((open) => !open);
              setTocOpen(false);
              bumpChrome();
            }}
            aria-label="Configurações de leitura"
            title="Configurações (Aa)"
          >
            <Settings2 size={20} aria-hidden="true" />
          </button>
          <button
            type="button"
            className={cn(iconButtonClass, "hidden sm:inline-flex")}
            style={iconStyle}
            onClick={() => {
              void toggleFullscreen();
            }}
            aria-label={isFullscreen ? "Sair da tela cheia" : "Tela cheia"}
            title="Tela cheia (F)"
          >
            {isFullscreen ? <Minimize2 size={19} aria-hidden="true" /> : <Maximize2 size={19} aria-hidden="true" />}
          </button>
        </div>
        {saveError && (
          <div
            className="border-t px-4 py-1.5 text-[11px] font-medium"
            style={{ color: "#b91c1c", borderColor: "rgba(0,0,0,0.08)" }}
            role="alert"
          >
            Falha ao salvar progresso: {saveError}
          </div>
        )}
      </header>

      {/* Painel de sumário */}
      {tocOpen && (
        <aside
          className="absolute bottom-0 left-0 top-0 z-40 flex w-[min(88vw,360px)] flex-col border-r shadow-2xl backdrop-blur-md"
          style={{ ...panelStyle, paddingTop: "calc(var(--safe-top) + 56px)", background: theme.panel }}
          aria-label="Sumário"
        >
          <div className="flex items-center justify-between border-b px-4 py-2.5" style={{ borderColor: "rgba(128,128,128,0.25)" }}>
            <span className="inline-flex items-center gap-2 text-sm font-bold uppercase tracking-wider">
              <BookOpen size={16} aria-hidden="true" />
              Sumário
            </span>
            <button
              type="button"
              className={iconButtonClass}
              style={iconStyle}
              onClick={() => setTocOpen(false)}
              aria-label="Fechar sumário"
            >
              <X size={18} aria-hidden="true" />
            </button>
          </div>
          <nav className="flex-1 overflow-y-auto px-2 py-2">
            {toc.length === 0 ? (
              <p className="px-3 py-4 text-sm" style={{ color: theme.muted }}>
                Este livro não possui sumário (TOC) embutido.
              </p>
            ) : (
              toc.map((entry, index) => (
                <button
                  key={`${entry.label}-${index}`}
                  type="button"
                  className="block w-full truncate rounded-lg px-3 py-2.5 text-left text-sm transition hover:bg-black/5"
                  style={{
                    paddingLeft: `${12 + Math.min(4, entry.depth) * 14}px`,
                    color: entry.depth === 0 ? theme.fg : theme.muted,
                    fontWeight: entry.depth === 0 ? 600 : 400,
                  }}
                  onClick={() => goToTocEntry(entry)}
                >
                  {entry.label}
                </button>
              ))
            )}
          </nav>
        </aside>
      )}

      {/* Painel de configurações */}
      {settingsOpen && (
        <section
          className="absolute right-2 top-[calc(var(--safe-top)+60px)] z-40 w-[min(92vw,330px)] rounded-2xl border p-4 shadow-2xl backdrop-blur-md sm:right-4"
          style={{ ...panelStyle, background: theme.panel }}
          aria-label="Configurações de leitura"
        >
          <div className="mb-3 flex items-center justify-between">
            <h2 className="text-sm font-bold uppercase tracking-wider">Leitura</h2>
            <button
              type="button"
              className={iconButtonClass}
              style={iconStyle}
              onClick={() => setSettingsOpen(false)}
              aria-label="Fechar configurações"
            >
              <X size={18} aria-hidden="true" />
            </button>
          </div>

          <div className="space-y-4">
            <div>
              <p className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider" style={{ color: theme.muted }}>
                Tema
              </p>
              <div className="grid grid-cols-3 gap-2">
                {(["light", "sepia", "dark"] as ReaderTheme[]).map((candidate) => (
                  <button
                    key={candidate}
                    type="button"
                    onClick={() => setSettings((prev) => ({ ...prev, theme: candidate }))}
                    className={cn(
                      "inline-flex h-10 items-center justify-center gap-1.5 rounded-lg border text-xs font-semibold transition",
                      settings.theme === candidate ? "ring-2 ring-current" : "opacity-80 hover:opacity-100",
                    )}
                    style={{
                      background: THEMES[candidate].bg,
                      color: THEMES[candidate].fg,
                      borderColor: "rgba(128,128,128,0.4)",
                    }}
                  >
                    {candidate === "dark" ? (
                      <Moon size={13} aria-hidden="true" />
                    ) : (
                      <Sun size={13} aria-hidden="true" />
                    )}
                    {THEME_LABELS[candidate]}
                  </button>
                ))}
              </div>
              {isPdf && (
                <p className="mt-1.5 text-[10px]" style={{ color: theme.muted }}>
                  O contraste do PDF é ajustado por filtro CSS conforme o tema.
                </p>
              )}
            </div>

            {!isPdf && (
              <>
                <div>
                  <p className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider" style={{ color: theme.muted }}>
                    Fonte
                  </p>
                  <div className="grid grid-cols-3 gap-2">
                    {(["sans", "serif", "mono"] as ReaderFont[]).map((candidate) => (
                      <button
                        key={candidate}
                        type="button"
                        onClick={() => setSettings((prev) => ({ ...prev, font: candidate }))}
                        className={cn(
                          "h-10 rounded-lg border text-xs font-semibold transition",
                          settings.font === candidate ? "ring-2 ring-current" : "opacity-75 hover:opacity-100",
                        )}
                        style={{
                          fontFamily: FONT_FAMILIES[candidate],
                          borderColor: "rgba(128,128,128,0.4)",
                          color: theme.fg,
                        }}
                      >
                        {FONT_LABELS[candidate]}
                      </button>
                    ))}
                  </div>
                </div>

                <div>
                  <div className="mb-1.5 flex items-center justify-between">
                    <p className="text-[11px] font-semibold uppercase tracking-wider" style={{ color: theme.muted }}>
                      Tamanho
                    </p>
                    <div className="flex items-center gap-1">
                      <button
                        type="button"
                        className="h-9 w-10 rounded-lg border text-xs font-bold"
                        style={{ borderColor: "rgba(128,128,128,0.4)", color: theme.fg }}
                        onClick={() =>
                          setSettings((prev) => ({ ...prev, fontSize: Math.max(14, prev.fontSize - 1) }))
                        }
                        aria-label="Diminuir fonte"
                      >
                        A-
                      </button>
                      <span className="w-9 text-center text-xs font-semibold tabular-nums">
                        {settings.fontSize}
                      </span>
                      <button
                        type="button"
                        className="h-9 w-10 rounded-lg border text-xs font-bold"
                        style={{ borderColor: "rgba(128,128,128,0.4)", color: theme.fg }}
                        onClick={() =>
                          setSettings((prev) => ({ ...prev, fontSize: Math.min(30, prev.fontSize + 1) }))
                        }
                        aria-label="Aumentar fonte"
                      >
                        A+
                      </button>
                    </div>
                  </div>
                </div>

                <div>
                  <p className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider" style={{ color: theme.muted }}>
                    Espaçamento entre linhas
                  </p>
                  <div className="grid grid-cols-4 gap-2">
                    {[1.4, 1.6, 1.8, 2.0].map((candidate) => (
                      <button
                        key={candidate}
                        type="button"
                        onClick={() => setSettings((prev) => ({ ...prev, lineHeight: candidate }))}
                        className={cn(
                          "h-9 rounded-lg border text-xs font-semibold",
                          Math.abs(settings.lineHeight - candidate) < 0.05
                            ? "ring-2 ring-current"
                            : "opacity-75",
                        )}
                        style={{ borderColor: "rgba(128,128,128,0.4)", color: theme.fg }}
                      >
                        {candidate.toFixed(1)}
                      </button>
                    ))}
                  </div>
                </div>

                <div>
                  <p className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider" style={{ color: theme.muted }}>
                    Margens
                  </p>
                  <div className="grid grid-cols-3 gap-2">
                    {[
                      { label: "Estreita", value: 12 },
                      { label: "Média", value: 24 },
                      { label: "Larga", value: 44 },
                    ].map((candidate) => (
                      <button
                        key={candidate.value}
                        type="button"
                        onClick={() => setSettings((prev) => ({ ...prev, margin: candidate.value }))}
                        className={cn(
                          "h-9 rounded-lg border text-xs font-semibold",
                          Math.abs(settings.margin - candidate.value) < 4
                            ? "ring-2 ring-current"
                            : "opacity-75",
                        )}
                        style={{ borderColor: "rgba(128,128,128,0.4)", color: theme.fg }}
                      >
                        {candidate.label}
                      </button>
                    ))}
                  </div>
                </div>
              </>
            )}

            <div>
              <p className="mb-1.5 text-[11px] font-semibold uppercase tracking-wider" style={{ color: theme.muted }}>
                Modo de leitura
              </p>
              <div className="grid grid-cols-2 gap-2">
                {(["paginated", "scroll"] as ReaderFlow[]).map((candidate) => (
                  <button
                    key={candidate}
                    type="button"
                    onClick={() => setSettings((prev) => ({ ...prev, flow: candidate }))}
                    className={cn(
                      "h-10 rounded-lg border text-xs font-semibold",
                      settings.flow === candidate ? "ring-2 ring-current" : "opacity-75",
                    )}
                    style={{ borderColor: "rgba(128,128,128,0.4)", color: theme.fg }}
                  >
                    {candidate === "paginated" ? "Paginado" : "Scroll contínuo"}
                  </button>
                ))}
              </div>
            </div>
          </div>
        </section>
      )}

      {/* Barra inferior com progresso */}
      <footer
        className={cn(
          "absolute inset-x-0 bottom-0 z-30 border-t backdrop-blur-md transition-transform duration-200",
          chromeVisible ? "translate-y-0" : "translate-y-full",
        )}
        style={{
          ...panelStyle,
          paddingBottom: "var(--safe-bottom)",
          background: theme.panel,
        }}
      >
        <div className="flex items-center gap-3 px-3 py-2 sm:px-5">
          <button
            type="button"
            className={cn(iconButtonClass, "hidden sm:inline-flex")}
            style={iconStyle}
            onClick={goPrevious}
            aria-label="Anterior"
          >
            <ChevronLeft size={19} aria-hidden="true" />
          </button>
          <input
            type="range"
            min={isPdf ? 1 : 0}
            max={sliderMax}
            step={isPdf ? 1 : 0.1}
            value={sliderValue}
            onChange={(event) => handleSliderChange(Number(event.target.value))}
            className="mythra-range flex-1"
            style={progressStyle}
            aria-label="Progresso de leitura"
          />
          <div className="flex min-w-[8.5rem] shrink-0 items-center justify-end gap-2 text-[11px] font-semibold tabular-nums sm:text-xs">
            <span>
              {isPdf
                ? `Página ${currentPage} / ${totalPages}`
                : `Pág. ${currentPage} / ${Math.max(totalPages, 1)}`}
            </span>
            <span style={{ color: theme.muted }}>{Math.round(percent)}%</span>
          </div>
          <button
            type="button"
            className={cn(iconButtonClass, "hidden sm:inline-flex")}
            style={iconStyle}
            onClick={goNext}
            aria-label="Próxima"
          >
            <ChevronRight size={19} aria-hidden="true" />
          </button>
        </div>
      </footer>
    </div>
  );
}

function applyEpubJsSettings(
  rendition: EpubRenditionLike,
  settings: ReaderSettings,
): void {
  const theme = THEMES[settings.theme];
  const fontFamily = FONT_FAMILIES[settings.font];
  try {
    rendition.themes.default({
      html: { background: `${theme.bg} !important` },
      body: {
        background: `${theme.bg} !important`,
        color: `${theme.fg} !important`,
        "font-family": `${fontFamily} !important`,
        "line-height": `${settings.lineHeight} !important`,
        padding: `${Math.max(12, settings.margin)}px !important`,
      },
      "p, li, span, div, td, th, blockquote, h1, h2, h3, h4, h5, h6": {
        color: "inherit !important",
      },
      a: { color: `${theme.accent} !important` },
      img: { "max-width": "100% !important", height: "auto !important" },
    });
    rendition.themes.fontSize(`${settings.fontSize}px`);
    rendition.themes.font(fontFamily);
    rendition.themes.override("color", theme.fg, true);
    rendition.themes.override("background", theme.bg, true);
    rendition.flow(settings.flow === "scroll" ? "scrolled-doc" : "paginated");
  } catch {
    // API de temas do epubjs pode variar entre versões.
  }
}

/** Utilitário exportado para a página Downloads (tamanho legível). */
export { formatBytes };
