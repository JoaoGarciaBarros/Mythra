import { useCallback, useEffect, useRef, useState } from "react";
import type { MouseEvent as ReactMouseEvent, ReactNode } from "react";
import {
  AlignJustify,
  ArrowLeft,
  BookOpen,
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  CircleAlert,
  Clock,
  Download,
  ExternalLink,
  FileText,
  List,
  LoaderCircle,
  Puzzle,
  RefreshCw,
  TriangleAlert,
} from "lucide-react";

import {
  ApiError,
  buildProxyUrl,
  createDownload,
  getChaptersResponse,
  getDownloadFileUrl,
  getDownloads,
  getMediaDetails,
  getPagesResponse,
  getProgressForMedia,
  isAbortError,
  readPreferredSourceProvider,
  rememberMediaProvider,
  rememberPreferredSourceProvider,
  resolvePageAsset,
  resolveSources,
} from "../api/client";
import type { ResolvedPageAsset } from "../api/client";
import { MythraEmblem, MythraMonogram } from "../components/MythraLogo";
import BookReader, { type BookReaderSource } from "../components/readers/BookReader";
import LocalBookButton from "../components/readers/LocalBookButton";
import { fetchSampleLocalBook } from "../lib/localLibrary";
import { cleanupReaderDocumentState } from "../lib/viewerCleanup";
import SourceDiagnosticsPanel from "../components/SourceDiagnosticsPanel";
import SourceSelector, {
  buildMirrorOptions,
  type ProviderMirrorOption,
} from "../components/SourceSelector";
import StatusPanel from "../components/StatusPanel";
import { useDebouncedProgress } from "../hooks/useDebouncedProgress";
import { cn } from "../lib/cn";
import {
  canonicalIdBadges,
  clamp,
  errorMessage,
  formatSavedTime,
  isCanonicalExternalKey,
  isReadingMediaType,
  LANGUAGE_OPTIONS,
  languageMatches,
  mediaTypeLabel,
  normalizeLanguage,
} from "../lib/format";
import {
  isChapterUnit,
  type ContentUnit,
  type DownloadRecord,
  type MediaItem,
  type MediaType,
  type MirrorDiagnostic,
  type SourceResolution,
  type WatchProgress,
} from "../types/mythra";

function mergeDiagnostics(
  base: MirrorDiagnostic[],
  overrides: MirrorDiagnostic[],
): MirrorDiagnostic[] {
  const merged: MirrorDiagnostic[] = [];
  const put = (diagnostic: MirrorDiagnostic) => {
    const index = merged.findIndex(
      (item) =>
        item.plugin_id === diagnostic.plugin_id &&
        item.mirror_id === diagnostic.mirror_id &&
        item.action === diagnostic.action,
    );
    if (index >= 0) {
      merged[index] = diagnostic;
    } else {
      merged.push(diagnostic);
    }
  };
  base.forEach(put);
  overrides.forEach(put);
  return merged;
}

function mentionsMirrorHint(text: string | null | undefined): boolean {
  return Boolean(text && /espelho|mirror|desativad|\bOFF\b/i.test(text));
}

export interface ReadProps {
  provider: string;
  mediaId: string;
  /** Unidade preferida (ex.: vinda de "Continuar lendo"). */
  initialUnitId?: string;
  onBack: () => void;
  /** Registra o flush do progresso para o App aguardar antes de trocar de rota. */
  onRegisterFlush: (flush: (() => Promise<void>) | null) => void;
}

type ReadingMode = "paginated" | "cascade";

interface ReaderPage {
  number: number;
  asset: ResolvedPageAsset;
}

const FONT_SIZE_MIN = 15;
const FONT_SIZE_MAX = 29;
const FONT_SIZE_STEP = 2;
const FONT_SIZE_DEFAULT = 19;
const FONT_SIZE_STORAGE_KEY = "mythra:reader-font-size";

const BADGE_BY_TYPE: Record<MediaType, string> = {
  movie: "border-white/80 bg-white/15 text-white",
  series: "border-white/80 bg-white/15 text-white",
  anime: "border-white/80 bg-white/15 text-white",
  manga: "border-white/80 bg-white/15 text-white",
  manhwa: "border-white/80 bg-white/15 text-white",
  book: "border-white/80 bg-white/15 text-white",
};

function formatUnitNumber(value: number): string {
  return Number.isInteger(value) ? String(value) : value.toFixed(1);
}

function isDownloadUnit(unit: ContentUnit): boolean {
  return isChapterUnit(unit) && Boolean(unit.download_url?.trim());
}

function safeDownloadUrl(unit: ContentUnit): string | null {
  if (!isChapterUnit(unit)) {
    return null;
  }
  const raw = unit.download_url?.trim() ?? "";
  return /^https?:\/\//i.test(raw) ? raw : null;
}

function guessBookFormat(url: string | null | undefined, title?: string | null): string {
  const candidates = [url ?? "", title ?? ""];
  for (const candidate of candidates) {
    const match = candidate.split(/[?#]/)[0].match(/\.(epub|pdf|mobi|azw3|fb2|cbz|txt|html?)$/i);
    if (match?.[1]) {
      const extension = match[1].toLowerCase();
      return extension === "htm" || extension === "html" ? "html" : extension;
    }
  }
  return "epub";
}

function guessFormatFromRecord(record: DownloadRecord): string {
  const declared = record.metadata?.format?.trim().toLowerCase();
  if (declared) {
    return declared;
  }
  const path = record.file_path ?? record.source_url ?? "";
  const match = path.split(/[?#]/)[0].match(/\.([a-z0-9]{2,5})$/i);
  if (match?.[1]) {
    return match[1].toLowerCase();
  }
  return record.media_type === "book" ? "epub" : "cbz";
}

function isActiveDownload(record: DownloadRecord): boolean {
  return record.status === "queued" || record.status === "downloading" || record.status === "paused";
}

function downloadStatusLabel(status: DownloadRecord["status"]): string {
  switch (status) {
    case "queued":
      return "Na fila";
    case "downloading":
      return "Baixando";
    case "paused":
      return "Pausado";
    case "completed":
      return "Disponível offline";
    case "failed":
      return "Falhou";
    default:
      return status;
  }
}

function formatDownloadBytes(value: number): string {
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

function receivedIdFromUrl(url: string | null | undefined, fallback: string): string {
  if (!url) {
    return fallback;
  }
  try {
    const parsed = new URL(url);
    const segments = parsed.pathname.split("/").filter(Boolean);
    const last = segments[segments.length - 1];
    if (last && !["metadata", "files", "download"].includes(last.toLowerCase())) {
      return decodeURIComponent(last);
    }
  } catch {
    // URL relativa/inválida: tenta o último segmento do texto.
  }
  const clean = url.split(/[?#]/)[0]?.split("/").filter(Boolean).pop();
  return clean ? decodeURIComponent(clean) : fallback;
}

function describeBookMirrorFailures(
  diagnostics: MirrorDiagnostic[],
  fallbackId: string,
): string[] {
  const chapterDiagnostics = diagnostics.filter(
    (diagnostic) => diagnostic.action === "chapters" && diagnostic.enabled !== false,
  );
  const failures = chapterDiagnostics.filter(
    (diagnostic) =>
      diagnostic.status === "failed" ||
      diagnostic.status === "empty" ||
      (diagnostic.http_status != null && diagnostic.http_status >= 400),
  );
  const selected = failures.length > 0 ? failures : chapterDiagnostics;
  return selected.map((diagnostic) => {
    const mirror = diagnostic.mirror_name?.trim() || diagnostic.mirror_id || "espelho";
    const receivedId = receivedIdFromUrl(diagnostic.request_url, fallbackId);
    const http = diagnostic.http_status != null ? ` (HTTP ${diagnostic.http_status})` : "";
    const reason = diagnostic.reason?.trim() ? ` — ${diagnostic.reason.trim()}` : "";
    return `${mirror} recebeu ${receivedId}${http}${reason}`;
  });
}

/**
 * Nunca exibe o erro bruto de um espelho OFF como erro principal quando há
 * outra fonte/espelho válido ou tentativas ativas. O diagnóstico completo
 * continua visível no painel de espelhos.
 */
function sanitizeReaderError(
  message: string | null,
  diagnostics: MirrorDiagnostic[],
  hasAlternativeSource: boolean,
): string | null {
  if (!message) {
    return null;
  }
  const offMirrors = diagnostics.filter(
    (diagnostic) => diagnostic.enabled === false || diagnostic.status === "ignored_off",
  );
  const hasActiveAttempt = diagnostics.some(
    (diagnostic) => diagnostic.enabled !== false && diagnostic.status !== "ignored_off",
  );
  if (offMirrors.length === 0 || (!hasActiveAttempt && !hasAlternativeSource)) {
    return message;
  }
  const lower = message.toLowerCase();
  const mentionsOffMirror = offMirrors.some(
    (diagnostic) =>
      lower.includes(diagnostic.mirror_id.toLowerCase()) ||
      lower.includes(diagnostic.mirror_name.toLowerCase()),
  );
  const mentionsDisabled = /desativad|ignored_off|\boff\b/.test(lower);
  if (mentionsOffMirror && mentionsDisabled) {
    return hasAlternativeSource
      ? "A fonte selecionada não retornou resultados, mas há outras fontes válidas disponíveis acima. Escolha outra fonte ou espelho."
      : "Os espelhos ativos não retornaram resultados. O detalhe do espelho desativado (OFF) aparece no diagnóstico abaixo; reative-o em Extensões ou escolha outra fonte.";
  }
  return message;
}

function unitTitle(unit: ContentUnit): string {
  if (isChapterUnit(unit)) {
    const title = unit.title.trim();
    return title || `Capítulo ${formatUnitNumber(unit.number)}`;
  }
  return "Episódio";
}

function unitBadge(unit: ContentUnit): string {
  return isChapterUnit(unit) ? `C${formatUnitNumber(unit.number)}` : "E";
}

function unitMeta(unit: ContentUnit): string {
  if (!isChapterUnit(unit)) {
    return "";
  }
  const parts = [`Capítulo ${formatUnitNumber(unit.number)}`];
  if (unit.volume !== null && unit.volume !== undefined) {
    parts.push(`Vol. ${unit.volume}`);
  }
  if (unit.scanlator?.trim()) {
    parts.push(unit.scanlator.trim());
  }
  return parts.join(" · ");
}

function pageElementId(pageNumber: number): string {
  return `reader-page-${pageNumber}`;
}

/** Prioriza capítulos no idioma escolhido, mantendo a ordem original nos empates. */
function sortUnitsByLanguage(units: ContentUnit[], preferredLanguage: string): ContentUnit[] {
  const target = normalizeLanguage(preferredLanguage);
  if (!target) {
    return units;
  }
  return units
    .map((unit, index) => ({ unit, index }))
    .sort((left, right) => {
      const leftRank =
        isChapterUnit(left.unit) && languageMatches(target, left.unit.language) ? 0 : 1;
      const rightRank =
        isChapterUnit(right.unit) && languageMatches(target, right.unit.language) ? 0 : 1;
      return leftRank - rightRank || left.index - right.index;
    })
    .map((entry) => entry.unit);
}

function readStoredFontSize(): number {
  try {
    const raw = window.localStorage.getItem(FONT_SIZE_STORAGE_KEY);
    const parsed = raw ? Number.parseInt(raw, 10) : Number.NaN;
    if (Number.isFinite(parsed)) {
      return clamp(parsed, FONT_SIZE_MIN, FONT_SIZE_MAX);
    }
  } catch {
    // localStorage indisponível: usa o padrão.
  }
  return FONT_SIZE_DEFAULT;
}

/* ------------------------------------------------------------------------- */
/* Subcomponentes presentacionais                                            */
/* ------------------------------------------------------------------------- */

interface PageAssetViewProps {
  asset: ResolvedPageAsset;
  fontSize: number;
  pageNumber: number;
  lazyImages?: boolean;
  onProseClick?: (event: ReactMouseEvent<HTMLElement>) => void;
}

function PageAssetView({
  asset,
  fontSize,
  pageNumber,
  lazyImages = false,
  onProseClick,
}: PageAssetViewProps) {
  if (asset.kind === "html") {
    return (
      <div
        className="reader-prose"
        style={{ fontSize: `${fontSize}px` }}
        onClick={onProseClick}
        // O HTML vem sanitizado pelo mythra-core (ammonia) ou de data URI tratado.
        dangerouslySetInnerHTML={{ __html: asset.html }}
      />
    );
  }

  if (asset.kind === "text") {
    return (
      <pre
        className="whitespace-pre-wrap break-words font-sans leading-[1.85] text-white/85"
        style={{ fontSize: `${fontSize}px` }}
        onClick={onProseClick}
      >
        {asset.text}
      </pre>
    );
  }

  return (
    <img
      src={asset.src}
      alt={`Página ${pageNumber}`}
      loading={lazyImages ? "lazy" : "eager"}
      decoding="async"
      draggable={false}
      className="mx-auto block h-auto w-full select-none object-contain"
    />
  );
}

interface ChapterPanelProps {
  units: ContentUnit[];
  unitsLoading: boolean;
  unitsError: string | null;
  selectedChapterId: string | null;
  onSelect: (unit: ContentUnit) => void;
  embedded?: boolean;
  className?: string;
}

function ChapterPanel({
  units,
  unitsLoading,
  unitsError,
  selectedChapterId,
  onSelect,
  embedded = false,
  className,
}: ChapterPanelProps) {
  const readable = units.filter((unit) => !isDownloadUnit(unit));
  const downloads = units.filter((unit) => isDownloadUnit(unit));

  const body = unitsLoading ? (
    <div className="space-y-2 p-3" aria-hidden="true">
      {Array.from({ length: 2 }, (_, index) => (
        <div key={index} className="h-14 animate-pulse rounded bg-white/[0.04]" />
      ))}
    </div>
  ) : unitsError ? (
    <p className="px-4 py-5 text-sm text-white/50">Não foi possível carregar os capítulos.</p>
  ) : units.length === 0 ? (
    <p className="px-4 py-5 text-sm text-white/50">Nenhum capítulo disponível.</p>
  ) : (
    <div className="space-y-1.5 p-2.5 lg:max-h-[22rem] lg:overflow-y-auto">
      {readable.map((unit) => {
        const selected = unit.id === selectedChapterId;
        return (
          <button
            key={unit.id}
            type="button"
            onClick={() => onSelect(unit)}
            aria-current={selected ? "true" : undefined}
            className={cn(
              "group flex min-h-[3.25rem] w-full items-center gap-3 rounded border px-3 py-2.5 text-left transition",
              selected
                ? "border-white/80 bg-white/[0.12]"
                : "border-transparent bg-white/[0.02] hover:border-white hover:bg-white/[0.05]",
            )}
          >
            <span
              className={cn(
                "flex h-9 w-9 shrink-0 items-center justify-center rounded-sm text-[11px] font-bold tabular-nums",
                selected
                  ? "bg-white text-black"
                  : "bg-white/[0.05] text-white/65 group-hover:text-white/85",
              )}
              aria-hidden="true"
            >
              {unitBadge(unit)}
            </span>
            <span className="min-w-0 flex-1">
              <span className="block truncate text-sm font-semibold text-white">
                {unitTitle(unit)}
              </span>
              <span className="mt-0.5 block truncate text-[11px] text-white/50">
                {unitMeta(unit)}
              </span>
            </span>
            {selected && (
              <span
                className="flex h-6 w-6 shrink-0 items-center justify-center rounded-sm bg-white text-black"
                aria-hidden="true"
              >
                <BookOpen size={12} />
              </span>
            )}
          </button>
        );
      })}

      {downloads.length > 0 && (
        <div className="space-y-1.5 border-t border-white/40 pt-2.5">
          <p className="px-1 text-[10px] font-bold uppercase tracking-[0.18em] text-white/50">
            Download direto
          </p>
          {downloads.map((unit) => {
            const href = safeDownloadUrl(unit);
            if (!href) {
              return null;
            }
            return (
              <a
                key={unit.id}
                href={href}
                target="_blank"
                rel="noopener noreferrer"
                className="flex min-h-[3rem] items-center gap-3 rounded border border-white/80 bg-white/[0.03] px-3 py-2.5 text-sm font-semibold text-white/85 transition hover:border-white hover:bg-white/10 hover:text-white"
              >
                <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded-sm bg-white/10 text-white">
                  <Download size={16} aria-hidden="true" />
                </span>
                <span className="min-w-0 flex-1 truncate">{unitTitle(unit)}</span>
                <ExternalLink size={14} className="shrink-0 text-white/50" aria-hidden="true" />
              </a>
            );
          })}
        </div>
      )}
    </div>
  );

  if (embedded) {
    return <div className={className}>{body}</div>;
  }

  return (
    <section className={cn("panel overflow-hidden", className)} aria-label="Capítulos e formatos">
      <div className="flex items-center justify-between gap-3 border-b border-white/40 px-4 py-3.5">
        <div className="flex items-center gap-2">
          <List size={17} className="text-white" aria-hidden="true" />
          <h2 className="text-sm font-bold uppercase tracking-wider text-white/85">
            Capítulos e formatos
          </h2>
        </div>
        {!unitsLoading && !unitsError && (
          <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-[11px] font-medium text-white/65">
            {units.length}
          </span>
        )}
      </div>
      {body}
      <div className="border-t border-white/40 px-4 py-3 text-[11px] leading-relaxed text-white/50">
        O EPUB é um download direto; a leitura online usa o conteúdo HTML/texto paginado.
      </div>
    </section>
  );
}

function InfoPanel({ details }: { details: MediaItem }) {
  return (
    <section className="panel p-4" aria-label="Informações da obra">
      <h2 className="text-sm font-bold text-white">Sobre {details.title}</h2>
      <p className="mt-2 text-xs leading-relaxed text-white/65">
        {details.synopsis?.trim() || "Sem sinopse disponível para este título."}
      </p>
      <div className="mt-3 flex flex-wrap gap-1.5 text-[10px]">
        <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-white/65">
          Tipo: <span className="font-semibold text-white/85">{mediaTypeLabel(details.media_type)}</span>
        </span>
        <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-white/65">
          Catálogo: <span className="font-semibold text-white/85">{details.provider_id}</span>
        </span>
        <span className="max-w-full rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-white/65">
          ID: <span className="break-all font-mono text-white/75">{details.id}</span>
        </span>
        {canonicalIdBadges(details).map((badge) => (
          <span
            key={badge}
            className="max-w-full rounded-sm border border-white/50 bg-white/[0.02] px-2.5 py-1 font-mono text-[10px] text-white/55"
          >
            {badge}
          </span>
        ))}
        {Object.entries(details.external_ids ?? {})
          .filter(([key]) => !isCanonicalExternalKey(key))
          .map(([key, value]) => (
            <span
              key={key}
              className="max-w-full rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-white/65"
            >
              {key.toUpperCase()}:{" "}
              <span className="break-all font-mono text-white/75">{value}</span>
            </span>
          ))}
      </div>
    </section>
  );
}

function ReaderLoading() {
  return (
    <div className="space-y-4" aria-hidden="true">
      <div className="h-12 animate-pulse rounded-md bg-white/[0.04]" />
      <div className="flex min-h-[55dvh] animate-pulse items-center justify-center rounded-md border border-white/40 bg-white/[0.035]">
        <MythraMonogram className="h-12 w-12 animate-pulse text-white/30" />
      </div>
    </div>
  );
}

function ReadSkeleton() {
  return (
    <div className="animate-pulse" aria-hidden="true">
      <div className="flex justify-center py-2">
        <MythraEmblem className="h-12 w-12 animate-pulse text-white/50" />
      </div>
      <div className="mt-3 flex gap-2">
        <div className="h-6 w-20 rounded-sm bg-white/[0.06]" />
        <div className="h-6 w-32 rounded-sm bg-white/[0.04]" />
      </div>
      <div className="mt-3 h-9 w-2/3 max-w-xl rounded-sm bg-white/[0.07]" />
      <div className="mt-3 h-4 w-full max-w-3xl rounded bg-white/[0.04]" />
      <div className="mt-6 grid gap-6 lg:grid-cols-[minmax(0,1fr)_330px] xl:grid-cols-[minmax(0,1fr)_360px]">
        <div className="min-w-0">
          <ReaderLoading />
        </div>
        <div className="hidden space-y-4 lg:block">
          <div className="panel h-56 p-3">
            <div className="mb-3 h-5 w-40 rounded bg-white/[0.06]" />
            <div className="space-y-2">
              <div className="h-12 rounded bg-white/[0.04]" />
              <div className="h-12 rounded bg-white/[0.04]" />
            </div>
          </div>
          <div className="panel h-36" />
        </div>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------- */
/* Página                                                                     */
/* ------------------------------------------------------------------------- */

/**
 * Leitor unificado de livros, mangás e manhwas (`#/read/:provider/:id`).
 *
 * - **Paginado**: uma página por vez, setas do teclado (`←`/`→`), áreas de
 *   clique nas bordas e botões Anterior/Próximo; controle de fonte A−/A+ para
 *   páginas HTML/texto.
 * - **Cascata/Webtoon**: todas as páginas em uma coluna `max-w-3xl mx-auto`; um
 *   `IntersectionObserver` atualiza a página visível durante o scroll.
 * - **Progresso**: `useDebouncedProgress` salva `(página_atual, total_paginas)`
 *   (1-based) em `POST /api/progress`; na reabertura a página salva é restaurada.
 *   O App aguarda o `flush` registrado antes de desmontar a tela.
 */
export default function Read({
  provider,
  mediaId,
  initialUnitId,
  onBack,
  onRegisterFlush,
}: ReadProps) {
  const [catalogDetails, setCatalogDetails] = useState<MediaItem | null>(null);
  const [resolution, setResolution] = useState<SourceResolution | null>(null);
  const [detailsLoading, setDetailsLoading] = useState(true);
  const [detailsError, setDetailsError] = useState<string | null>(null);
  const [sourcesLoading, setSourcesLoading] = useState(false);
  const [sourcesError, setSourcesError] = useState<string | null>(null);
  const [sourcesReloadToken, setSourcesReloadToken] = useState(0);
  const [selectedSourceProviderId, setSelectedSourceProviderId] = useState<string | null>(null);
  const [selectedMirrorId, setSelectedMirrorId] = useState<string | null>(null);
  const [mirrorOptions, setMirrorOptions] = useState<ProviderMirrorOption[]>([]);
  const [selectedLanguage, setSelectedLanguage] = useState("");
  const [sourceBusy, setSourceBusy] = useState(false);

  const [units, setUnits] = useState<ContentUnit[]>([]);
  const [unitsLoading, setUnitsLoading] = useState(false);
  const [unitsError, setUnitsError] = useState<string | null>(null);

  const details: MediaItem | null = resolution?.item ?? catalogDetails;
  const activeSource =
    resolution?.sources.find(
      (source) =>
        source.provider_id === selectedSourceProviderId &&
        (!selectedMirrorId || source.mirror_id === selectedMirrorId),
    ) ??
    (selectedMirrorId
      ? resolution?.sources.find(
          (source) =>
            source.mirror_id === selectedMirrorId ||
            source.provider_id === selectedMirrorId,
        )
      : undefined) ??
    resolution?.sources.find((source) => source.provider_id === selectedSourceProviderId) ??
    resolution?.sources[0] ??
    null;
  const activeProviderId = activeSource?.provider_id ?? null;
  const activeMediaId = activeSource?.media.id ?? null;
  const activeMirrorLabel = selectedMirrorId
    ? (mirrorOptions.find((option) => option.id === selectedMirrorId)?.label ??
      selectedMirrorId)
    : "Todos (Auto)";

  const [selectedChapterId, setSelectedChapterId] = useState<string | null>(null);
  const [resolvedPages, setResolvedPages] = useState<ReaderPage[]>([]);
  const [pagesLoading, setPagesLoading] = useState(false);
  const [pagesError, setPagesError] = useState<string | null>(null);
  const [runtimeDiagnostics, setRuntimeDiagnostics] = useState<MirrorDiagnostic[]>([]);

  const [mode, setMode] = useState<ReadingMode>("paginated");
  const [currentPage, setCurrentPage] = useState(1);
  const [fontSize, setFontSize] = useState<number>(() => readStoredFontSize());

  const [reloadToken, setReloadToken] = useState(0);
  const [pagesReloadToken, setPagesReloadToken] = useState(0);

  const [bookReaderSource, setBookReaderSource] = useState<BookReaderSource | null>(null);
  const [downloadRecords, setDownloadRecords] = useState<DownloadRecord[]>([]);
  const [downloadActionBusy, setDownloadActionBusy] = useState(false);
  const [downloadActionError, setDownloadActionError] = useState<string | null>(null);
  const [downloadsRefreshToken, setDownloadsRefreshToken] = useState(0);
  const [titleFallbackBusy, setTitleFallbackBusy] = useState(false);
  const [sampleBookBusy, setSampleBookBusy] = useState(false);

  const savedProgressRef = useRef<WatchProgress[]>([]);
  const currentPageRef = useRef(1);
  const toolbarRef = useRef<HTMLDivElement>(null);

  const handleProgressSaved = useCallback((saved: WatchProgress) => {
    savedProgressRef.current = [
      saved,
      ...savedProgressRef.current.filter(
        (item) => !(item.media_id === saved.media_id && item.unit_id === saved.unit_id),
      ),
    ];
  }, []);

  const {
    queueProgress,
    flush,
    isSaving,
    lastSaved,
    error: progressError,
  } = useDebouncedProgress({
    debounceMs: 1200,
    maxWaitMs: 5000,
    onSaved: handleProgressSaved,
  });

  useEffect(() => {
    onRegisterFlush(flush);
    return () => onRegisterFlush(null);
  }, [flush, onRegisterFlush]);

  // Garante que nenhum estilo/fullscreen do leitor sobreviva à navegação de
  // saída (a rota seguinte não pode herdar body overflow/fixed ou backdrop).
  useEffect(() => {
    return () => {
      cleanupReaderDocumentState();
    };
  }, []);

  useEffect(() => {
    try {
      window.localStorage.setItem(FONT_SIZE_STORAGE_KEY, String(fontSize));
    } catch {
      // Sem localStorage: o tamanho continua valendo apenas nesta sessão.
    }
  }, [fontSize]);

  // Carga inicial rápida: apenas os detalhes do catálogo (IDs canônicos já
  // enriquecidos). A resolução das extensões acontece em paralelo, sem
  // bloquear a abertura da página.
  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();

    setCatalogDetails(null);
    setResolution(null);
    setDetailsLoading(true);
    setDetailsError(null);
    setSourcesLoading(false);
    setSourcesError(null);
    setSelectedSourceProviderId(null);
    setSelectedMirrorId(null);
    setMirrorOptions([]);
    setUnits([]);
    setUnitsLoading(false);
    setUnitsError(null);
    setSelectedChapterId(null);
    setResolvedPages([]);
    setPagesError(null);
    setPagesLoading(false);
    setRuntimeDiagnostics([]);
    setCurrentPage(1);
    currentPageRef.current = 1;
    savedProgressRef.current = [];

    void (async () => {
      try {
        const item = await getMediaDetails(provider, mediaId, controller.signal);
        if (cancelled || controller.signal.aborted) {
          return;
        }
        setCatalogDetails(item);
        rememberMediaProvider(mediaId, provider);
        rememberMediaProvider(item.id, item.provider_id);
      } catch (error) {
        if (cancelled || controller.signal.aborted || isAbortError(error)) {
          return;
        }
        setDetailsError(
          errorMessage(error, "Não foi possível carregar os detalhes desta obra."),
        );
      } finally {
        if (!cancelled && !controller.signal.aborted) {
          setDetailsLoading(false);
        }
      }
    })();

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [provider, mediaId, reloadToken]);

  // Resolução tardia e direcionada das extensões de leitura compatíveis.
  useEffect(() => {
    if (!catalogDetails) {
      return;
    }
    let cancelled = false;
    const controller = new AbortController();

    setResolution(null);
    setSourcesLoading(true);
    setSourcesError(null);
    setSelectedSourceProviderId(null);
    setUnits([]);
    setUnitsLoading(false);
    setUnitsError(null);
    setSelectedChapterId(null);
    setResolvedPages([]);
    setPagesError(null);
    setPagesLoading(false);
    setRuntimeDiagnostics([]);
    setCurrentPage(1);
    currentPageRef.current = 1;

    const preferred = readPreferredSourceProvider();
    resolveSources(provider, mediaId, preferred, controller.signal, {
      mirror: selectedMirrorId,
      language: selectedLanguage || null,
    })
      .then((resolved) => {
        if (cancelled || controller.signal.aborted) {
          return;
        }
        setResolution(resolved);
        setSourcesLoading(false);
        setMirrorOptions((previous) =>
          buildMirrorOptions(resolved.diagnostics ?? [], resolved.sources, previous),
        );
        const mirrorSource = selectedMirrorId
          ? resolved.sources.find(
              (source) =>
                source.mirror_id === selectedMirrorId ||
                source.provider_id === selectedMirrorId,
            )
          : null;
        const preferredAvailable =
          preferred !== null && resolved.sources.some((source) => source.provider_id === preferred);
        setSelectedSourceProviderId(
          mirrorSource?.provider_id ??
            (preferredAvailable ? preferred : (resolved.sources[0]?.provider_id ?? null)),
        );
        setUnitsLoading(resolved.sources.length > 0);
      })
      .catch((error: unknown) => {
        if (cancelled || controller.signal.aborted || isAbortError(error)) {
          return;
        }
        setSourcesError(
          errorMessage(error, "Não foi possível carregar as extensões de leitura compatíveis."),
        );
        setSourcesLoading(false);
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [
    provider,
    mediaId,
    catalogDetails?.id,
    catalogDetails?.provider_id,
    sourcesReloadToken,
    reloadToken,
    selectedMirrorId,
    selectedLanguage,
  ]);

  // Carrega capítulos/formatos e progresso do provedor de leitura selecionado.
  useEffect(() => {
    if (!activeProviderId || !activeMediaId) {
      setUnits([]);
      setUnitsLoading(false);
      setUnitsError(null);
      setSelectedChapterId(null);
      setResolvedPages([]);
      setPagesError(null);
      setPagesLoading(false);
      savedProgressRef.current = [];
      return;
    }

    let cancelled = false;
    const controller = new AbortController();
    setUnits([]);
    setUnitsLoading(true);
    setUnitsError(null);
    setSelectedChapterId(null);
    setResolvedPages([]);
    setPagesError(null);
    setPagesLoading(false);
    setRuntimeDiagnostics([]);
    setCurrentPage(1);
    currentPageRef.current = 1;
    savedProgressRef.current = [];

    void (async () => {
      const [unitsResult, progressResult] = await Promise.allSettled([
        getChaptersResponse(activeProviderId, activeMediaId, controller.signal, {
          mirror: selectedMirrorId,
          language: selectedLanguage || null,
        }),
        getProgressForMedia(activeMediaId, controller.signal),
      ]);

      if (cancelled || controller.signal.aborted) {
        return;
      }

      if (progressResult.status === "fulfilled") {
        savedProgressRef.current = progressResult.value;
      }

      if (unitsResult.status === "fulfilled") {
        const response = unitsResult.value;
        const loadedUnits = sortUnitsByLanguage(response.units, selectedLanguage);
        setUnits(loadedUnits);
        if (response.diagnostics && response.diagnostics.length > 0) {
          setRuntimeDiagnostics(response.diagnostics);
        }

        const readableUnits = loadedUnits.filter((unit) => !isDownloadUnit(unit));
        if (readableUnits.length > 0) {
          const requestedUnitId =
            initialUnitId && readableUnits.some((unit) => unit.id === initialUnitId)
              ? initialUnitId
              : null;
          const savedUnitId =
            savedProgressRef.current.find((progress) =>
              readableUnits.some((unit) => unit.id === progress.unit_id),
            )?.unit_id ?? null;
          const chosenUnitId = requestedUnitId ?? savedUnitId ?? readableUnits[0].id;

          setPagesLoading(true);
          setSelectedChapterId(chosenUnitId);
        }
      } else {
        const reason = unitsResult.reason;
        if (isAbortError(reason)) {
          return;
        }
        if (reason instanceof ApiError && reason.diagnostics.length > 0) {
          setRuntimeDiagnostics(reason.diagnostics);
        }
        setUnitsError(
          errorMessage(reason, "Não foi possível carregar os capítulos desta obra."),
        );
      }
      setUnitsLoading(false);
      rememberMediaProvider(activeMediaId, activeProviderId);
    })();

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [activeProviderId, activeMediaId, initialUnitId, selectedMirrorId, selectedLanguage]);

  // Busca as páginas do capítulo selecionado e restaura a página salva.
  useEffect(() => {
    if (!selectedChapterId || !activeProviderId) {
      setPagesLoading(false);
      return;
    }

    let cancelled = false;
    const controller = new AbortController();
    setPagesLoading(true);
    setPagesError(null);
    setResolvedPages([]);

    getPagesResponse(activeProviderId, selectedChapterId, controller.signal, {
      mirror: selectedMirrorId,
      language: selectedLanguage || null,
    })
      .then(async (response) => {
        if (cancelled || controller.signal.aborted) {
          return;
        }
        const loadedPages = response.pages;
        setRuntimeDiagnostics((previous) =>
          mergeDiagnostics(previous, response.diagnostics ?? []),
        );

        const ordered = [...loadedPages].sort((left, right) => left.index - right.index);
        const total = ordered.length;
        // `resolvePageAsset` é assíncrono (imagens passam pelo proxy e, no
        // Tauri, aguardam a porta do backend embutido antes de montar a URL).
        const resolved = await Promise.all(
          ordered.map(async (page, position) => ({
            number: position + 1,
            asset: await resolvePageAsset(page),
          })),
        );
        if (cancelled || controller.signal.aborted) {
          return;
        }

        const saved = savedProgressRef.current.find(
          (progress) => progress.unit_id === selectedChapterId,
        );
        const resumePage =
          total > 0 && saved && Number.isFinite(saved.progress_seconds_or_page)
            ? clamp(Math.round(saved.progress_seconds_or_page), 1, total)
            : 1;

        setResolvedPages(resolved);
        currentPageRef.current = resumePage;
        setCurrentPage(resumePage);
        setPagesLoading(false);
      })
      .catch((error: unknown) => {
        if (cancelled || controller.signal.aborted || isAbortError(error)) {
          return;
        }
        setResolvedPages([]);
        if (error instanceof ApiError && error.diagnostics.length > 0) {
          setRuntimeDiagnostics((previous) =>
            mergeDiagnostics(previous, error.diagnostics),
          );
        }
        setPagesError(
          errorMessage(error, "Não foi possível carregar as páginas deste capítulo."),
        );
        setPagesLoading(false);
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [activeProviderId, selectedChapterId, pagesReloadToken, selectedMirrorId, selectedLanguage]);

  // Acompanha downloads relevantes (livro/mangá) para transformar "Baixar" em
  // "Abrir offline" assim que o arquivo concluir.
  useEffect(() => {
    if (!details) {
      return;
    }
    if (
      details.media_type !== "book" &&
      details.media_type !== "manga" &&
      details.media_type !== "manhwa"
    ) {
      return;
    }
    let cancelled = false;
    let timer: number | undefined;
    const itemId = details.id;
    const itemTitle = details.title;
    const load = async () => {
      try {
        const list = await getDownloads();
        if (cancelled) {
          return;
        }
        setDownloadRecords(list);
        const hasActiveRelevant = list.some(
          (record) =>
            isActiveDownload(record) &&
            (record.metadata?.item_id === itemId || record.title === itemTitle),
        );
        if (hasActiveRelevant && !cancelled) {
          timer = window.setTimeout(() => {
            void load();
          }, 1500);
        }
      } catch {
        // Sem bloquear o leitor se a fila falhar temporariamente.
      }
    };
    void load();
    return () => {
      cancelled = true;
      if (timer !== undefined) {
        window.clearTimeout(timer);
      }
    };
  }, [details, downloadsRefreshToken, bookReaderSource]);

  const totalPages = resolvedPages.length;
  const safeCurrentPage = totalPages > 0 ? clamp(currentPage, 1, totalPages) : 1;
  const currentAsset = mode === "paginated" ? (resolvedPages[safeCurrentPage - 1]?.asset ?? null) : null;
  const hasTextPages = resolvedPages.some(
    (page) => page.asset.kind === "html" || page.asset.kind === "text",
  );
  const currentAssetIsText =
    currentAsset !== null && (currentAsset.kind === "html" || currentAsset.kind === "text");
  const canAdjustFont =
    hasTextPages && totalPages > 0 && (mode === "cascade" || currentAssetIsText);

  const queuePageProgress = useCallback(
    (page: number) => {
      if (!selectedChapterId || totalPages <= 0) {
        return;
      }
      const progressMediaId =
        activeMediaId && !activeMediaId.startsWith("direct:")
          ? activeMediaId
          : (details?.id ?? mediaId);
      queueProgress({
        media_id: progressMediaId,
        unit_id: selectedChapterId,
        progress_seconds_or_page: clamp(page, 1, totalPages),
        total: totalPages,
      });
    },
    [activeMediaId, details?.id, mediaId, queueProgress, selectedChapterId, totalPages],
  );

  const goToPage = useCallback(
    (page: number, options: { fromUser?: boolean } = {}) => {
      const max = Math.max(1, totalPages);
      const next = clamp(Math.round(page), 1, max);
      const previous = currentPageRef.current;
      currentPageRef.current = next;
      setCurrentPage(next);

      // Só grava quando houve mudança real de página causada pelo usuário
      // (clique, teclado ou scroll) — a hidratação/retomada não regrava nada.
      if (options.fromUser && next !== previous) {
        queuePageProgress(next);
      }
    },
    [queuePageProgress, totalPages],
  );

  // Setas do teclado no modo paginado.
  useEffect(() => {
    if (
      mode !== "paginated" ||
      pagesLoading ||
      Boolean(pagesError) ||
      !selectedChapterId ||
      resolvedPages.length === 0
    ) {
      return;
    }

    const handleKeyDown = (event: KeyboardEvent) => {
      const target = event.target;
      if (
        target instanceof HTMLElement &&
        (["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName) || target.isContentEditable)
      ) {
        return;
      }
      if (event.altKey || event.ctrlKey || event.metaKey) {
        return;
      }

      if (event.key === "ArrowLeft") {
        event.preventDefault();
        goToPage(currentPageRef.current - 1, { fromUser: true });
      } else if (event.key === "ArrowRight") {
        event.preventDefault();
        goToPage(currentPageRef.current + 1, { fromUser: true });
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [mode, pagesLoading, pagesError, selectedChapterId, resolvedPages.length, goToPage]);

  // Modo cascata: posiciona na página atual e observa a página visível na faixa
  // central da viewport. O observer só é "armado" após um scroll real do
  // usuário, evitando que o callback inicial (ou o scroll programático de
  // retomada) altere a página sozinho.
  useEffect(() => {
    if (mode !== "cascade" || pagesLoading || pagesError || resolvedPages.length === 0) {
      return;
    }

    const target = document.getElementById(pageElementId(currentPageRef.current));
    if (target) {
      const navHeight = 64; // header fixo (h-16)
      const toolbarHeight = toolbarRef.current?.offsetHeight ?? 0;
      const top =
        target.getBoundingClientRect().top + window.scrollY - navHeight - toolbarHeight - 12;
      window.scrollTo({ top: Math.max(0, top), behavior: "auto" });
    }

    const initialScrollY = window.scrollY;
    let armed = false;

    const handleScroll = () => {
      if (Math.abs(window.scrollY - initialScrollY) > 4) {
        armed = true;
      }
    };

    const observer = new IntersectionObserver(
      (entries) => {
        if (!armed) {
          return;
        }
        const visible = entries
          .filter((entry) => entry.isIntersecting)
          .sort((left, right) => right.intersectionRatio - left.intersectionRatio)[0];
        if (!visible) {
          return;
        }
        const pageNumber = Number((visible.target as HTMLElement).dataset.pageNumber);
        if (!Number.isFinite(pageNumber) || pageNumber === currentPageRef.current) {
          return;
        }
        goToPage(pageNumber, { fromUser: true });
      },
      {
        root: null,
        rootMargin: "-42% 0px -42% 0px",
        threshold: [0, 0.01, 0.25, 0.5],
      },
    );

    window.addEventListener("scroll", handleScroll, { passive: true });
    for (const page of resolvedPages) {
      const element = document.getElementById(pageElementId(page.number));
      if (element) {
        observer.observe(element);
      }
    }

    return () => {
      window.removeEventListener("scroll", handleScroll);
      observer.disconnect();
    };
  }, [mode, pagesLoading, pagesError, resolvedPages, selectedChapterId, pagesReloadToken, goToPage]);

  const handleProseClick = (event: ReactMouseEvent<HTMLElement>) => {
    const anchor = (event.target as HTMLElement | null)?.closest("a");
    if (!anchor) {
      return;
    }
    // Nunca deixa um link interno do livro mudar o hash e sair do leitor.
    event.preventDefault();
    const href = anchor.getAttribute("href");
    if (href && /^https?:\/\//i.test(href)) {
      window.open(href, "_blank", "noopener,noreferrer");
    }
  };

  const handleSelectChapter = async (unit: ContentUnit) => {
    if (unit.id === selectedChapterId || isDownloadUnit(unit)) {
      return;
    }

    // Persiste a página pendente do capítulo anterior antes de trocar.
    await flush();

    setResolvedPages([]);
    setPagesError(null);
    setPagesLoading(true);
    setSelectedChapterId(unit.id);
    window.scrollTo({ top: 0, behavior: "auto" });
  };

  const handleModeChange = (nextMode: ReadingMode) => {
    if (nextMode === mode) {
      return;
    }
    if (nextMode === "paginated") {
      window.scrollTo({ top: 0, behavior: "auto" });
    }
    setMode(nextMode);
  };

  const handleSelectSource = async (nextProviderId: string) => {
    if (nextProviderId === selectedSourceProviderId && !selectedMirrorId) {
      return;
    }
    setSourceBusy(true);
    try {
      await flush();
      rememberPreferredSourceProvider(nextProviderId);
      setUnits([]);
      setUnitsError(null);
      setUnitsLoading(true);
      setSelectedChapterId(null);
      setResolvedPages([]);
      setPagesError(null);
      setPagesLoading(false);
      setSelectedMirrorId(null);
      setSelectedSourceProviderId(nextProviderId);
    } finally {
      setSourceBusy(false);
    }
  };

  const handleSelectMirror = async (option: ProviderMirrorOption | null) => {
    const nextMirrorId = option?.id ?? null;
    if (nextMirrorId === selectedMirrorId) {
      return;
    }
    setSourceBusy(true);
    try {
      await flush();
      if (option?.providerId) {
        rememberPreferredSourceProvider(option.providerId);
      }
      setResolution(null);
      setSelectedSourceProviderId(option?.providerId ?? null);
      setSelectedMirrorId(nextMirrorId);
      setUnits([]);
      setUnitsError(null);
      setUnitsLoading(false);
      setSelectedChapterId(null);
      setResolvedPages([]);
      setPagesError(null);
      setPagesLoading(false);
      setRuntimeDiagnostics([]);
      setSourcesLoading(true);
      setSourcesError(null);
    } finally {
      setSourceBusy(false);
    }
  };

  const handleSelectLanguage = async (nextLanguage: string) => {
    const normalized = normalizeLanguage(nextLanguage);
    if (normalized === normalizeLanguage(selectedLanguage)) {
      return;
    }
    setSourceBusy(true);
    try {
      await flush();
      setResolution(null);
      setUnits([]);
      setUnitsError(null);
      setUnitsLoading(false);
      setSelectedChapterId(null);
      setResolvedPages([]);
      setPagesError(null);
      setPagesLoading(false);
      setRuntimeDiagnostics([]);
      setSelectedLanguage(normalized);
      setSourcesLoading(true);
      setSourcesError(null);
    } finally {
      setSourceBusy(false);
    }
  };

  const handleBack = async () => {
    await flush();
    onBack();
  };

  const adjustFontSize = (delta: number) => {
    setFontSize((previous) => clamp(previous + delta, FONT_SIZE_MIN, FONT_SIZE_MAX));
  };

  const selectedChapter = units.find((unit) => unit.id === selectedChapterId) ?? null;
  const readableUnits = units.filter((unit) => !isDownloadUnit(unit));
  const downloadUnits = units.filter((unit) => isDownloadUnit(unit));
  const providerLacksReading =
    unitsError !== null && /não está registrado|not registered/i.test(unitsError);
  const readingActive =
    Boolean(selectedChapterId) &&
    resolvedPages.length > 0 &&
    !pagesLoading &&
    !pagesError;
  const showToolbar =
    !unitsLoading && !unitsError && units.length > 0 && readableUnits.length > 0;
  const readingType = details && isReadingMediaType(details.media_type) ? details.media_type : "book";
  const typeLabel = details ? mediaTypeLabel(details.media_type) : "";
  const toolbarTitle = selectedChapter ? unitTitle(selectedChapter) : details?.title ?? "";
  const isBookType = readingType === "book";
  const isMangaType = readingType === "manga" || readingType === "manhwa";
  const bookFormatScore = (unit: ContentUnit): number => {
    const url = safeDownloadUrl(unit) ?? "";
    if (!url) {
      return 99;
    }
    const format = guessBookFormat(url, unitTitle(unit));
    const scores: Record<string, number> = {
      epub: 0,
      pdf: 1,
      mobi: 2,
      azw3: 3,
      fb2: 4,
      cbz: 5,
      html: 6,
      txt: 7,
    };
    return scores[format] ?? 20;
  };
  const bookUnit = isBookType
    ? ([...downloadUnits]
        .filter((unit) => safeDownloadUrl(unit) !== null)
        .sort((left, right) => bookFormatScore(left) - bookFormatScore(right))[0] ?? null)
    : null;
  const bookUnitUrl = bookUnit ? safeDownloadUrl(bookUnit) : null;
  const bookFormat = guessBookFormat(
    bookUnitUrl,
    bookUnit ? unitTitle(bookUnit) : details?.title,
  );
  const relevantDownloads = details
    ? downloadRecords.filter(
        (record) =>
          record.metadata?.item_id === details.id ||
          (bookUnitUrl !== null && record.source_url === bookUnitUrl),
      )
    : [];
  const completedBookDownload = isBookType
    ? ([...relevantDownloads]
        .filter((record) => record.status === "completed")
        .sort((left, right) => right.created_at.localeCompare(left.created_at))[0] ?? null)
    : null;
  const activeBookDownload = isBookType
    ? (relevantDownloads.find(
        (record) => isActiveDownload(record) || record.status === "failed",
      ) ?? null)
    : null;
  const selectedChapterDownload =
    details && selectedChapterId
      ? (downloadRecords.find(
          (record) =>
            record.metadata?.item_id === details.id &&
            record.metadata?.unit_id === selectedChapterId,
        ) ??
        downloadRecords.find(
          (record) =>
            record.metadata?.unit_id === selectedChapterId && record.title === details.title,
        ) ??
        null)
      : null;
  const selectedChapterDownloadCompleted =
    selectedChapterDownload?.status === "completed" ? selectedChapterDownload : null;
  const selectedChapterDownloadActive =
    selectedChapterDownload && isActiveDownload(selectedChapterDownload)
      ? selectedChapterDownload
      : null;

  const openBookReaderStream = async () => {
    if (!details || !bookUnitUrl || downloadActionBusy) {
      return;
    }
    setDownloadActionBusy(true);
    setDownloadActionError(null);
    try {
      // Stream/fetch via proxy local e abre no BookReader integrado.
      const proxyUrl = await buildProxyUrl({ url: bookUnitUrl });
      setBookReaderSource({
        itemId: details.id,
        title: details.title,
        format: bookFormat,
        url: proxyUrl,
        filePath: bookUnitUrl,
      });
    } catch (error) {
      setDownloadActionError(
        errorMessage(error, "Não foi possível abrir o livro agora."),
      );
    } finally {
      setDownloadActionBusy(false);
    }
  };

  const openOfflineDownload = async (
    record: DownloadRecord,
    fallbackTitle?: string,
  ) => {
    if (downloadActionBusy) {
      return;
    }
    setDownloadActionBusy(true);
    setDownloadActionError(null);
    try {
      const url = await getDownloadFileUrl(record.id);
      setBookReaderSource({
        itemId: record.metadata?.item_id?.trim() || details?.id || record.id,
        title: record.title || fallbackTitle || details?.title || "Livro",
        format: guessFormatFromRecord(record),
        url,
        downloadId: record.id,
        filePath: record.file_path ?? undefined,
      });
    } catch (error) {
      setDownloadActionError(
        errorMessage(error, "Não foi possível abrir o arquivo offline."),
      );
    } finally {
      setDownloadActionBusy(false);
    }
  };

  const startBookDownload = async () => {
    if (!details || !bookUnit || !bookUnitUrl || downloadActionBusy) {
      return;
    }
    setDownloadActionBusy(true);
    setDownloadActionError(null);
    try {
      const record = await createDownload({
        title: details.title,
        media_type: details.media_type,
        source_url: bookUnitUrl,
        provider: activeProviderId,
        item_id: details.id,
        unit_id: bookUnit.id,
        format: bookFormat,
        source_kind: "file",
        engine: "http",
      });
      setDownloadRecords((previous) => [
        record,
        ...previous.filter((item) => item.id !== record.id),
      ]);
      setDownloadsRefreshToken((token) => token + 1);
    } catch (error) {
      setDownloadActionError(
        errorMessage(error, "Não foi possível iniciar o download do livro."),
      );
    } finally {
      setDownloadActionBusy(false);
    }
  };

  const startChapterDownload = async () => {
    if (!details || !activeProviderId || !selectedChapterId || downloadActionBusy) {
      return;
    }
    setDownloadActionBusy(true);
    setDownloadActionError(null);
    try {
      const response = await getPagesResponse(activeProviderId, selectedChapterId, undefined, {
        mirror: selectedMirrorId,
        language: selectedLanguage || null,
      });
      const pages = response.pages
        .map((page) => ({
          url: page.image_url?.trim() ?? "",
          headers: page.headers ?? {},
        }))
        .filter((page) => /^https?:\/\//i.test(page.url));
      if (pages.length === 0) {
        throw new Error("Este capítulo não possui páginas de imagem baixáveis.");
      }
      const unit = units.find((item) => item.id === selectedChapterId);
      const record = await createDownload({
        title: details.title,
        media_type: details.media_type,
        source_url: pages[0].url,
        headers: pages[0].headers,
        pages,
        provider: activeProviderId,
        item_id: details.id,
        unit_id: selectedChapterId,
        chapter_title: unit ? unitTitle(unit) : selectedChapterId,
        source_kind: "manga",
        engine: "manga",
        format: "cbz",
      });
      setDownloadRecords((previous) => [
        record,
        ...previous.filter((item) => item.id !== record.id),
      ]);
      setDownloadsRefreshToken((token) => token + 1);
    } catch (error) {
      setDownloadActionError(
        errorMessage(error, "Não foi possível baixar este capítulo."),
      );
    } finally {
      setDownloadActionBusy(false);
    }
  };

  const openSampleBook = async () => {
    if (sampleBookBusy) {
      return;
    }
    setSampleBookBusy(true);
    setDownloadActionError(null);
    try {
      const { source } = await fetchSampleLocalBook();
      setBookReaderSource(source);
    } catch (error) {
      setDownloadActionError(
        errorMessage(error, "Não foi possível baixar o livro de exemplo."),
      );
    } finally {
      setSampleBookBusy(false);
    }
  };

  const searchBookByTitle = async () => {
    if (!activeProviderId || !activeMediaId || titleFallbackBusy) {
      return;
    }
    setTitleFallbackBusy(true);
    setUnitsLoading(true);
    setUnitsError(null);
    setDownloadActionError(null);
    try {
      const [unitsResult, progressResult] = await Promise.allSettled([
        getChaptersResponse(activeProviderId, activeMediaId, undefined, {
          language: selectedLanguage || null,
          byTitle: true,
        }),
        getProgressForMedia(activeMediaId),
      ]);
      if (progressResult.status === "fulfilled") {
        savedProgressRef.current = progressResult.value;
      }
      if (unitsResult.status !== "fulfilled") {
        const reason = unitsResult.reason;
        if (isAbortError(reason)) {
          return;
        }
        if (reason instanceof ApiError && reason.diagnostics.length > 0) {
          setRuntimeDiagnostics((previous) => mergeDiagnostics(previous, reason.diagnostics));
        }
        setUnitsError(
          errorMessage(reason, "Não foi possível buscar o livro por título em outro espelho."),
        );
        return;
      }
      const response = unitsResult.value;
      const loadedUnits = sortUnitsByLanguage(response.units, selectedLanguage);
      setUnits(loadedUnits);
      if (response.diagnostics && response.diagnostics.length > 0) {
        setRuntimeDiagnostics((previous) =>
          mergeDiagnostics(previous, response.diagnostics ?? []),
        );
      }
      setSelectedChapterId(null);
      setResolvedPages([]);
      setPagesError(null);
      setPagesLoading(false);
      setCurrentPage(1);
      currentPageRef.current = 1;
      const readableUnitsForTitle = loadedUnits.filter((unit) => !isDownloadUnit(unit));
      if (readableUnitsForTitle.length > 0) {
        const requested =
          initialUnitId && readableUnitsForTitle.some((unit) => unit.id === initialUnitId)
            ? initialUnitId
            : null;
        const saved =
          savedProgressRef.current.find((progress) =>
            readableUnitsForTitle.some((unit) => unit.id === progress.unit_id),
          )?.unit_id ?? null;
        const chosen = requested ?? saved ?? readableUnitsForTitle[0].id;
        setPagesLoading(true);
        setSelectedChapterId(chosen);
      }
    } catch (error) {
      setUnitsError(
        errorMessage(error, "Não foi possível buscar o livro por título em outro espelho."),
      );
    } finally {
      setUnitsLoading(false);
      setTitleFallbackBusy(false);
    }
  };

  const backButton = (
    <button
      type="button"
      onClick={() => {
        void handleBack();
      }}
      className="-ml-2 inline-flex min-h-11 items-center gap-2 rounded-sm px-3 text-sm font-medium text-white/65 transition hover:bg-white/[0.05] hover:text-white"
    >
      <ArrowLeft size={18} aria-hidden="true" />
      Voltar
    </button>
  );

  if (bookReaderSource) {
    return (
      <BookReader
        key={`${bookReaderSource.itemId}:${bookReaderSource.url ?? bookReaderSource.downloadId ?? bookReaderSource.filePath ?? ""}`}
        source={bookReaderSource}
        onBack={() => {
          setBookReaderSource(null);
          setDownloadsRefreshToken((token) => token + 1);
        }}
      />
    );
  }

  if (detailsLoading && !details) {
    return (
      <div className="mx-auto w-full max-w-[1500px] px-4 pb-14 pt-4 sm:px-6 sm:pt-6 lg:px-10">
        {backButton}
        <ReadSkeleton />
      </div>
    );
  }

  if (!details) {
    return (
      <div className="mx-auto w-full max-w-[1500px] px-4 pb-14 pt-4 sm:px-6 sm:pt-6 lg:px-10">
        {backButton}
        <div className="mt-5">
          <StatusPanel
            tone="error"
            icon={TriangleAlert}
            title="Não foi possível abrir esta obra"
            description={
              detailsError ??
              `O provedor "${provider}" não retornou detalhes para "${mediaId}".`
            }
            action={
              <div className="flex flex-wrap items-center justify-center gap-2">
                <button
                  type="button"
                  className="btn-primary"
                  onClick={() => setReloadToken((token) => token + 1)}
                >
                  <RefreshCw size={15} aria-hidden="true" />
                  Tentar novamente
                </button>
                <button
                  type="button"
                  className="btn-secondary"
                  onClick={() => {
                    void handleBack();
                  }}
                >
                  <ArrowLeft size={15} aria-hidden="true" />
                  Voltar ao início
                </button>
              </div>
            }
          />
        </div>
      </div>
    );
  }

  /* ------------------------------ Conteúdo do leitor ----------------------- */

  const combinedDiagnostics = mergeDiagnostics(
    resolution?.diagnostics ?? [],
    runtimeDiagnostics,
  );
  const hasAlternativeSource = (resolution?.sources.length ?? 0) > 1;
  const displayedSourcesError = sanitizeReaderError(
    sourcesError,
    combinedDiagnostics,
    hasAlternativeSource,
  );
  const displayedUnitsError = sanitizeReaderError(
    unitsError,
    combinedDiagnostics,
    hasAlternativeSource,
  );
  const displayedPagesError = sanitizeReaderError(
    pagesError,
    combinedDiagnostics,
    hasAlternativeSource,
  );
  const bookFailureDetails = isBookType
    ? describeBookMirrorFailures(combinedDiagnostics, activeMediaId ?? mediaId)
    : [];
  const bookUnitsErrorText =
    isBookType && unitsError
      ? bookFailureDetails.length > 0
        ? `Não foi possível carregar os capítulos. ${bookFailureDetails.join("; ")}.`
        : (displayedUnitsError ?? unitsError)
      : (displayedUnitsError ?? unitsError);
  const hasIgnoredOff = combinedDiagnostics.some(
    (diagnostic) => diagnostic.status === "ignored_off",
  );
  const allMirrorsOff =
    resolution !== null &&
    resolution.sources.length === 0 &&
    (hasIgnoredOff || mentionsMirrorHint(resolution.message));
  const extensionsShortcut = (
    <a href="#/plugins" className="btn-primary">
      <Puzzle size={15} aria-hidden="true" />
      Abrir Extensões
    </a>
  );

  let readerContent: ReactNode;

  if (sourcesError && !resolution) {
    readerContent = (
      <StatusPanel
        tone="error"
        icon={TriangleAlert}
        title="Não foi possível carregar as extensões de leitura"
        description={displayedSourcesError ?? sourcesError}
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
            {mentionsMirrorHint(sourcesError) && extensionsShortcut}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => setSourcesReloadToken((token) => token + 1)}
            >
              <RefreshCw size={15} aria-hidden="true" />
              Tentar extensões novamente
            </button>
          </div>
        }
      />
    );
  } else if (!resolution) {
    readerContent = (
      <StatusPanel
        icon={BookOpen}
        title={sourcesLoading ? "Procurando extensões de leitura" : "Carregando extensões de leitura"}
        description="Os detalhes do catálogo já estão disponíveis. As extensões de leitura compatíveis com este nicho são consultadas sob demanda, sem busca global."
      />
    );
  } else if (resolution.sources.length === 0) {
    readerContent = (
      <StatusPanel
        icon={BookOpen}
        title={
          allMirrorsOff
            ? "Todos os espelhos estão desativados (OFF)"
            : "Conteúdo encontrado apenas no catálogo"
        }
        description={
          resolution.message ??
          `"${details.title}" foi encontrado apenas no catálogo "${details.provider_id}". Instale ou habilite um plugin de leitura (reader) compatível para ler.`
        }
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
            {allMirrorsOff && extensionsShortcut}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => setSourcesReloadToken((token) => token + 1)}
            >
              <RefreshCw size={15} aria-hidden="true" />
              Procurar fontes novamente
            </button>
          </div>
        }
      />
    );
  } else if (unitsLoading) {
    readerContent = <ReaderLoading />;
  } else if (unitsError) {
    readerContent = (
      <StatusPanel
        tone="error"
        icon={TriangleAlert}
        title={
          providerLacksReading
            ? "Este provedor oferece apenas metadados"
            : "Não foi possível carregar os capítulos"
        }
        description={
          providerLacksReading
            ? `${bookUnitsErrorText ?? unitsError ?? ""} Escolha outra fonte de leitura acima ou instale um plugin de leitura compatível.`
            : (bookUnitsErrorText ?? "Não foi possível carregar os capítulos.")
        }
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
            {isBookType && activeProviderId && activeMediaId && (
              <button
                type="button"
                className="btn-primary"
                disabled={titleFallbackBusy || unitsLoading}
                onClick={() => {
                  void searchBookByTitle();
                }}
              >
                {titleFallbackBusy ? (
                  <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
                ) : (
                  <RefreshCw size={15} aria-hidden="true" />
                )}
                Buscar por título em outro espelho
              </button>
            )}
            {isBookType && (
              <LocalBookButton
                onSelect={(source) => {
                  setBookReaderSource(source);
                }}
                onError={setDownloadActionError}
              />
            )}
            {mentionsMirrorHint(unitsError) && extensionsShortcut}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => setReloadToken((token) => token + 1)}
            >
              <RefreshCw size={15} aria-hidden="true" />
              Tentar novamente
            </button>
          </div>
        }
      />
    );
  } else if (units.length === 0) {
    readerContent = (
      <StatusPanel
        icon={BookOpen}
        title="Nenhum capítulo disponível"
        description="O provedor não retornou capítulos, páginas ou formatos para esta obra."
      />
    );
  } else if (isBookType && bookUnit && bookUnitUrl) {
    const activeDownload =
      activeBookDownload &&
      (isActiveDownload(activeBookDownload) || activeBookDownload.status === "failed")
        ? activeBookDownload
        : null;
    const progressPercent =
      activeDownload && activeDownload.total_bytes > 0
        ? Math.max(
            0,
            Math.min(
              100,
              (activeDownload.downloaded_bytes / activeDownload.total_bytes) * 100,
            ),
          )
        : 0;
    readerContent = (
      <section className="panel p-5 sm:p-6" aria-label="Opções do livro">
        <div className="flex items-start gap-3">
          <span className="flex h-11 w-11 shrink-0 items-center justify-center rounded border border-white/80 bg-white/[0.06] text-white">
            <BookOpen size={20} aria-hidden="true" />
          </span>
          <div className="min-w-0 flex-1">
            <h2 className="text-base font-bold text-white">
              {completedBookDownload
                ? "Livro disponível offline"
                : "Ler agora ou baixar para ler offline"}
            </h2>
            <p className="mt-1 text-sm leading-relaxed text-white/65">
              {completedBookDownload
                ? "O arquivo já está salvo no dispositivo. Abra direto no leitor integrado, sem precisar de internet."
                : "O leitor integrado abre EPUB, PDF, MOBI e CBZ com sumário, temas, tipografia e progresso salvo. Baixe para continuar lendo sem conexão."}
            </p>
            <p className="mt-2 text-[11px] font-medium uppercase tracking-wider text-white/45">
              Formato: {bookFormat.toUpperCase()} · {unitTitle(bookUnit)}
            </p>

            <div className="mt-4 flex flex-wrap items-center gap-2">
              {completedBookDownload ? (
                <button
                  type="button"
                  className="btn-primary"
                  disabled={downloadActionBusy}
                  onClick={() => {
                    void openOfflineDownload(completedBookDownload);
                  }}
                >
                  {downloadActionBusy ? (
                    <LoaderCircle size={16} className="animate-spin" aria-hidden="true" />
                  ) : (
                    <Download size={16} aria-hidden="true" />
                  )}
                  Abrir offline
                </button>
              ) : null}
              <button
                type="button"
                className={completedBookDownload ? "btn-secondary" : "btn-primary"}
                disabled={downloadActionBusy}
                onClick={() => {
                  void openBookReaderStream();
                }}
              >
                {downloadActionBusy ? (
                  <LoaderCircle size={16} className="animate-spin" aria-hidden="true" />
                ) : (
                  <BookOpen size={16} aria-hidden="true" />
                )}
                Ler agora
              </button>
              {!completedBookDownload && (
                <button
                  type="button"
                  className="btn-secondary"
                  disabled={
                    downloadActionBusy ||
                    Boolean(activeDownload && isActiveDownload(activeDownload))
                  }
                  onClick={() => {
                    void startBookDownload();
                  }}
                >
                  {activeDownload && isActiveDownload(activeDownload) ? (
                    <LoaderCircle size={16} className="animate-spin" aria-hidden="true" />
                  ) : (
                    <Download size={16} aria-hidden="true" />
                  )}
                  {activeDownload && isActiveDownload(activeDownload)
                    ? "Baixando..."
                    : activeDownload?.status === "failed"
                      ? "Tentar baixar novamente"
                      : "Baixar"}
                </button>
              )}
              {completedBookDownload && (
                <span className="inline-flex min-h-10 items-center gap-1.5 rounded-sm border border-white bg-white px-3 text-xs font-bold uppercase tracking-wider text-black">
                  {formatDownloadBytes(
                    Math.max(
                      completedBookDownload.total_bytes,
                      completedBookDownload.downloaded_bytes,
                    ),
                  )}
                </span>
              )}
            </div>

            {activeDownload && isActiveDownload(activeDownload) && (
              <div className="mt-4" aria-live="polite">
                <div className="flex items-center justify-between text-xs text-white/70">
                  <span>{downloadStatusLabel(activeDownload.status)}</span>
                  <span className="tabular-nums">
                    {formatDownloadBytes(activeDownload.downloaded_bytes)}
                    {activeDownload.total_bytes > 0
                      ? ` / ${formatDownloadBytes(activeDownload.total_bytes)}`
                      : ""}
                  </span>
                </div>
                <div className="mt-1.5 h-2 w-full overflow-hidden rounded-sm border border-white/40 bg-white/[0.04]">
                  <div
                    className="h-full bg-white transition-[width] duration-300"
                    style={{ width: `${progressPercent}%` }}
                  />
                </div>
              </div>
            )}

            {activeDownload?.status === "failed" && activeDownload.error && (
              <p className="mt-3 text-xs text-white/70" role="alert">
                Falha no download: {activeDownload.error}
              </p>
            )}
            {downloadActionError && (
              <p className="mt-3 flex items-start gap-1.5 text-xs text-white/80" role="alert">
                <CircleAlert size={14} className="mt-0.5 shrink-0" aria-hidden="true" />
                {downloadActionError}
              </p>
            )}
          </div>
        </div>
      </section>
    );
  } else if (readableUnits.length === 0) {
    const safeDownloads = downloadUnits
      .map((unit) => ({ unit, href: safeDownloadUrl(unit) }))
      .filter((item): item is { unit: ContentUnit; href: string } => item.href !== null);

    readerContent = (
      <StatusPanel
        icon={Download}
        title="Disponível para download direto"
        description={
          safeDownloads.length > 0
            ? "Esta obra não possui uma versão HTML/texto paginável no provedor, mas você pode baixar o arquivo EPUB diretamente."
            : "Esta obra não possui conteúdo paginável nem um link de download seguro."
        }
        action={
          safeDownloads.length > 0 ? (
            <div className="flex flex-wrap items-center justify-center gap-2">
              {safeDownloads.map(({ unit, href }) => (
                <a
                  key={unit.id}
                  href={href}
                  target="_blank"
                  rel="noopener noreferrer"
                  className="btn-primary"
                >
                  <Download size={16} aria-hidden="true" />
                  {unitTitle(unit)}
                  <ExternalLink size={14} aria-hidden="true" />
                </a>
              ))}
            </div>
          ) : undefined
        }
      />
    );
  } else if (!selectedChapterId || pagesLoading) {
    readerContent = <ReaderLoading />;
  } else if (pagesError) {
    readerContent = (
      <StatusPanel
        tone="error"
        icon={TriangleAlert}
        title="Não foi possível carregar as páginas"
        description={displayedPagesError ?? pagesError}
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
            {mentionsMirrorHint(pagesError) && extensionsShortcut}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => setPagesReloadToken((token) => token + 1)}
            >
              <RefreshCw size={15} aria-hidden="true" />
              Tentar novamente
            </button>
          </div>
        }
      />
    );
  } else if (resolvedPages.length === 0) {
    readerContent = (
      <StatusPanel
        icon={FileText}
        title="Nenhuma página disponível"
        description="O capítulo selecionado não retornou páginas para leitura."
        action={
          <button
            type="button"
            className="btn-secondary"
            onClick={() => setPagesReloadToken((token) => token + 1)}
          >
            <RefreshCw size={15} aria-hidden="true" />
            Recarregar
          </button>
        }
      />
    );
  } else if (mode === "paginated" && currentAsset) {
    const isImagePage = currentAsset.kind === "image";
    readerContent = (
      <div>
        <article
          className={cn(
            "relative min-h-[55dvh] overflow-hidden rounded-md border border-white/80 shadow-card",
            isImagePage
              ? "bg-black"
              : "bg-black/80 backdrop-blur-sm px-5 py-8 sm:px-10 sm:py-12 lg:px-14",
          )}
        >
          <PageAssetView
            asset={currentAsset}
            fontSize={fontSize}
            pageNumber={safeCurrentPage}
            onProseClick={handleProseClick}
          />

          <button
            type="button"
            onClick={() => goToPage(safeCurrentPage - 1, { fromUser: true })}
            disabled={safeCurrentPage <= 1}
            aria-label="Página anterior"
            title="Página anterior (←)"
            className="group absolute inset-y-0 left-0 z-10 flex w-[18%] cursor-w-resize items-center justify-start pl-1.5 focus-visible:outline-offset-[-4px] disabled:pointer-events-none disabled:cursor-default sm:w-[13%]"
          >
            <span className="flex h-11 w-11 items-center justify-center rounded-sm border border-white/80 bg-black/65 text-white/85 opacity-75 shadow-card backdrop-blur-sm transition group-hover:bg-black/85 group-hover:opacity-100">
              <ChevronLeft size={20} aria-hidden="true" />
            </span>
          </button>

          <button
            type="button"
            onClick={() => goToPage(safeCurrentPage + 1, { fromUser: true })}
            disabled={safeCurrentPage >= totalPages}
            aria-label="Próxima página"
            title="Próxima página (→)"
            className="group absolute inset-y-0 right-0 z-10 flex w-[18%] cursor-e-resize items-center justify-end pr-1.5 focus-visible:outline-offset-[-4px] disabled:pointer-events-none disabled:cursor-default sm:w-[13%]"
          >
            <span className="flex h-11 w-11 items-center justify-center rounded-sm border border-white/80 bg-black/65 text-white/85 opacity-75 shadow-card backdrop-blur-sm transition group-hover:bg-black/85 group-hover:opacity-100">
              <ChevronRight size={20} aria-hidden="true" />
            </span>
          </button>
        </article>

        <div className="mt-4 flex items-center justify-center gap-3">
          <button
            type="button"
            onClick={() => goToPage(safeCurrentPage - 1, { fromUser: true })}
            disabled={safeCurrentPage <= 1}
            className="btn-secondary min-h-11 px-3.5 text-xs"
          >
            <ChevronLeft size={16} aria-hidden="true" />
            Anterior
          </button>
          <span className="text-xs font-medium tabular-nums text-white/65 sm:hidden">
            {safeCurrentPage} / {totalPages}
          </span>
          <button
            type="button"
            onClick={() => goToPage(safeCurrentPage + 1, { fromUser: true })}
            disabled={safeCurrentPage >= totalPages}
            className="btn-secondary min-h-11 px-3.5 text-xs"
          >
            Próxima
            <ChevronRight size={16} aria-hidden="true" />
          </button>
        </div>
      </div>
    );
  } else {
    readerContent = (
      <div className="mx-auto max-w-3xl">
        <div className="space-y-3 sm:space-y-4">
          {resolvedPages.map((page) => (
            <article
              key={page.number}
              id={pageElementId(page.number)}
              data-page-number={page.number}
              className={cn(
                "overflow-hidden",
                page.asset.kind === "image"
                  ? "rounded border border-white/40 bg-black shadow-card"
                  : "rounded-md border border-white/80 bg-black/80 backdrop-blur-sm px-4 py-6 shadow-card sm:px-9 sm:py-9",
              )}
            >
              <PageAssetView
                asset={page.asset}
                fontSize={fontSize}
                pageNumber={page.number}
                lazyImages
                onProseClick={handleProseClick}
              />
            </article>
          ))}
        </div>
        {/* Respiro para que a última página (mesmo curta) alcance a faixa
            central usada pelo IntersectionObserver ao rolar até o fim. */}
        <div className="h-[42dvh]" aria-hidden="true" />
      </div>
    );
  }

  const mobileChapters = (
    <details className="panel group mb-4 lg:hidden">
      <summary className="flex min-h-[3.25rem] cursor-pointer list-none items-center justify-between gap-3 px-4 py-3 text-sm font-semibold text-white/85 [&::-webkit-details-marker]:hidden">
        <span className="flex min-w-0 items-center gap-2">
          <List size={17} className="shrink-0 text-white" aria-hidden="true" />
          <span className="truncate">Capítulos e formatos</span>
          {!unitsLoading && !unitsError && (
            <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2 py-0.5 text-[11px] font-medium text-white/65">
              {units.length}
            </span>
          )}
        </span>
        <ChevronDown
          size={17}
          className="shrink-0 text-white/50 transition group-open:rotate-180"
          aria-hidden="true"
        />
      </summary>
      <div className="border-t border-white/40">
        <ChapterPanel
          embedded
          units={units}
          unitsLoading={unitsLoading}
          unitsError={unitsError}
          selectedChapterId={selectedChapterId}
          onSelect={(unit) => {
            void handleSelectChapter(unit);
          }}
        />
      </div>
    </details>
  );

  const sourceSelector =
    resolution && (resolution.sources.length > 0 || mirrorOptions.length > 0) ? (
      <SourceSelector
        label="Fonte de leitura"
        description={
          resolution.catalog_only
            ? `Item do catálogo "${resolution.item.provider_id}" — escolha de qual provedor ler esta obra. Fontes validadas aparecem primeiro.`
            : "Escolha de qual provedor ler esta obra. Fontes validadas aparecem primeiro."
        }
        sources={resolution.sources}
        selectedProviderId={activeSource?.provider_id ?? null}
        onSelect={(nextProviderId) => {
          void handleSelectSource(nextProviderId);
        }}
        mirrorOptions={mirrorOptions}
        selectedMirrorId={selectedMirrorId}
        onSelectMirror={(option) => {
          void handleSelectMirror(option);
        }}
        activeLabel={activeMirrorLabel}
        busy={sourceBusy}
      />
    ) : null;

  const languageSelector = (
    <section className="panel p-4 sm:p-5" aria-label="Filtro de idioma">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="min-w-0">
          <h2 className="text-sm font-bold uppercase tracking-wider text-white/85">Idioma</h2>
          <p className="mt-1 text-xs leading-relaxed text-white/55">
            Prioriza resultados e capítulos no idioma escolhido e propaga o filtro aos provedores
            que suportam idioma (Gutendex, Open Library, Archive, Google Books, Comick).
          </p>
        </div>
        <label className="relative min-w-[12rem]">
          <span className="sr-only">Selecionar idioma</span>
          <select
            value={normalizeLanguage(selectedLanguage)}
            onChange={(event) => {
              void handleSelectLanguage(event.target.value);
            }}
            aria-label="Idioma"
            disabled={sourceBusy}
            className="h-11 w-full appearance-none rounded border border-white/80 bg-black/80 pl-3.5 pr-9 text-sm font-semibold text-white outline-none transition hover:border-white focus:border-white disabled:opacity-50"
          >
            {LANGUAGE_OPTIONS.map((option) => (
              <option key={option.value || "all"} value={option.value}>
                {option.label}
              </option>
            ))}
          </select>
          <ChevronDown
            size={16}
            className="pointer-events-none absolute right-3 top-1/2 -translate-y-1/2 text-white/50"
            aria-hidden="true"
          />
        </label>
      </div>
    </section>
  );

  const handleTestAllDiagnostics = async (): Promise<MirrorDiagnostic[]> => {
    let actionDiagnostics: MirrorDiagnostic[] = [];
    try {
      if (activeProviderId && selectedChapterId) {
        const response = await getPagesResponse(activeProviderId, selectedChapterId, undefined, {
          mirror: null,
          language: selectedLanguage || null,
          includeAllMirrors: true,
        });
        actionDiagnostics = response.diagnostics ?? [];
      } else if (activeProviderId && activeMediaId) {
        const response = await getChaptersResponse(activeProviderId, activeMediaId, undefined, {
          mirror: null,
          language: selectedLanguage || null,
          includeAllMirrors: true,
        });
        actionDiagnostics = response.diagnostics ?? [];
      } else {
        const resolved = await resolveSources(
          provider,
          mediaId,
          readPreferredSourceProvider(),
          undefined,
          {
            mirror: null,
            language: selectedLanguage || null,
            includeAllMirrors: true,
          },
        );
        actionDiagnostics = resolved.diagnostics ?? [];
      }
    } catch (error) {
      if (error instanceof ApiError && error.diagnostics.length > 0) {
        actionDiagnostics = error.diagnostics;
      } else {
        throw error;
      }
    }
    setRuntimeDiagnostics((previous) => mergeDiagnostics(previous, actionDiagnostics));
    return mergeDiagnostics(resolution?.diagnostics ?? [], actionDiagnostics);
  };

  const diagnosticsPanel = resolution ? (
    <SourceDiagnosticsPanel
      diagnostics={combinedDiagnostics}
      activeLabel={activeMirrorLabel}
      activeMirrorId={selectedMirrorId}
      emptyMessage="Os espelhos das extensões de leitura aparecerão aqui durante a busca por páginas."
      onTestAll={handleTestAllDiagnostics}
    />
  ) : null;

  return (
    <div className="mx-auto w-full max-w-[1500px] px-4 pb-14 pt-4 sm:px-6 sm:pt-6 lg:px-10">
      {backButton}

      <header className="mb-4 mt-2 sm:mb-5">
        <div className="flex flex-wrap items-center gap-2">
          <span
            className={cn(
              "inline-flex items-center gap-1.5 rounded-sm border px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider",
              BADGE_BY_TYPE[readingType],
            )}
          >
            <BookOpen size={12} aria-hidden="true" />
            {typeLabel}
          </span>
          <span className="rounded-sm border border-white/80 bg-white/[0.04] px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white/65">
            Catálogo: {details.provider_id}
          </span>
          {canonicalIdBadges(details).map((badge) => (
            <span
              key={badge}
              className="rounded-sm border border-white/40 px-2 py-1 font-mono text-[10px] font-medium text-white/55"
            >
              {badge}
            </span>
          ))}
          {activeSource && activeSource.provider_id !== details.provider_id && (
            <span className="rounded-sm border border-white/80 bg-white/[0.08] px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white">
              Fonte: {activeSource.provider_name}
            </span>
          )}
          {selectedChapter && (
            <span className="rounded-sm border border-white/80 bg-white/10 px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white">
              {unitMeta(selectedChapter)}
            </span>
          )}
        </div>
        <h1 className="mt-2.5 text-2xl font-bold leading-tight tracking-tight text-white sm:text-3xl xl:text-4xl">
          {details.title}
        </h1>
        <p className="mt-2.5 line-clamp-3 max-w-4xl text-sm leading-relaxed text-white/65 lg:hidden">
          {details.synopsis?.trim() || "Sem sinopse disponível para este título."}
        </p>
        {details.cache_warning?.trim() && (
          <p
            role="status"
            className="mt-2.5 inline-flex max-w-2xl items-start gap-2 rounded-sm border border-white/50 bg-white/[0.04] px-3 py-2 text-xs leading-relaxed text-white/75"
          >
            <CircleAlert size={14} className="mt-0.5 shrink-0" aria-hidden="true" />
            {details.cache_warning}
          </p>
        )}
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <LocalBookButton
            onSelect={(source) => {
              setBookReaderSource(source);
            }}
            onError={setDownloadActionError}
          />
          {isBookType && (
            <button
              type="button"
              className="btn-secondary min-h-11 px-3.5 text-xs"
              disabled={sampleBookBusy}
              onClick={() => {
                void openSampleBook();
              }}
            >
              {sampleBookBusy ? (
                <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
              ) : (
                <BookOpen size={15} aria-hidden="true" />
              )}
              Baixar e testar livro de exemplo
            </button>
          )}
        </div>
      </header>

      {languageSelector && <div className="mb-4">{languageSelector}</div>}
      {sourceSelector && <div className="mb-4">{sourceSelector}</div>}
      {diagnosticsPanel && <div className="mb-4">{diagnosticsPanel}</div>}

      {mobileChapters}

      <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_330px] lg:items-start xl:grid-cols-[minmax(0,1fr)_360px]">
        <div className="min-w-0">
          {showToolbar && (
            <div
              ref={toolbarRef}
              className="below-header sticky z-30 mb-3 rounded-md border border-white/80 bg-black/80 px-2.5 py-2 shadow-card backdrop-blur-sm sm:px-3.5 sm:py-2.5"
            >
              <div className="flex flex-wrap items-center gap-2 sm:gap-3">
                <div className="hidden min-w-0 flex-1 items-center gap-2 lg:flex">
                  <BookOpen size={16} className="shrink-0 text-white" aria-hidden="true" />
                  <span className="truncate text-sm font-semibold text-white/85">
                    {toolbarTitle}
                  </span>
                </div>

                <div
                  role="group"
                  aria-label="Modo de leitura"
                  className="flex shrink-0 items-center rounded border border-white/80 bg-black/30 p-1"
                >
                  <button
                    type="button"
                    onClick={() => handleModeChange("paginated")}
                    aria-pressed={mode === "paginated"}
                    disabled={totalPages === 0 || pagesLoading}
                    className={cn(
                      "inline-flex min-h-11 items-center gap-1.5 rounded-sm px-2.5 text-[11px] font-semibold transition sm:px-2.5 sm:text-xs disabled:cursor-not-allowed disabled:opacity-40",
                      mode === "paginated"
                        ? "bg-white text-black shadow-sm ring-1 ring-inset ring-white"
                        : "text-white/65 hover:text-white",
                    )}
                  >
                    <FileText size={13} aria-hidden="true" />
                    Paginado
                  </button>
                  <button
                    type="button"
                    onClick={() => handleModeChange("cascade")}
                    aria-pressed={mode === "cascade"}
                    disabled={totalPages === 0 || pagesLoading}
                    className={cn(
                      "inline-flex min-h-11 items-center gap-1.5 rounded-sm px-2.5 text-[11px] font-semibold transition sm:px-2.5 sm:text-xs disabled:cursor-not-allowed disabled:opacity-40",
                      mode === "cascade"
                        ? "bg-white text-black shadow-sm ring-1 ring-inset ring-white"
                        : "text-white/65 hover:text-white",
                    )}
                  >
                    <AlignJustify size={13} aria-hidden="true" />
                    Cascata
                  </button>
                </div>

                <span className="ml-auto whitespace-nowrap rounded-sm border border-white/80 bg-white/[0.03] px-2 py-1.5 text-[11px] font-medium tabular-nums text-white/75 sm:ml-0 sm:px-2.5 sm:text-xs lg:ml-0">
                  <span className="sm:hidden">
                    {totalPages > 0 ? `${safeCurrentPage}/${totalPages}` : "—"}
                  </span>
                  <span className="hidden sm:inline">
                    {totalPages > 0 ? (
                      <>
                        Página <strong className="font-semibold text-white">{safeCurrentPage}</strong>{" "}
                        de {totalPages}
                      </>
                    ) : (
                      "Página —"
                    )}
                  </span>
                </span>

                {isMangaType && selectedChapterId && (
                  <>
                    {selectedChapterDownloadCompleted ? (
                      <button
                        type="button"
                        onClick={() => {
                          void openOfflineDownload(selectedChapterDownloadCompleted);
                        }}
                        disabled={downloadActionBusy}
                        className="btn-primary min-h-11 px-3 text-xs"
                        title="Abrir capítulo baixado no leitor offline"
                      >
                        {downloadActionBusy ? (
                          <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                        ) : (
                          <Download size={14} aria-hidden="true" />
                        )}
                        Abrir offline
                      </button>
                    ) : (
                      <button
                        type="button"
                        onClick={() => {
                          void startChapterDownload();
                        }}
                        disabled={downloadActionBusy || Boolean(selectedChapterDownloadActive)}
                        className="btn-secondary min-h-11 px-3 text-xs"
                        title="Baixar este capítulo para leitura offline"
                      >
                        {downloadActionBusy ||
                        selectedChapterDownloadActive?.status === "downloading" ||
                        selectedChapterDownloadActive?.status === "queued" ? (
                          <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                        ) : (
                          <Download size={14} aria-hidden="true" />
                        )}
                        {selectedChapterDownloadActive
                          ? downloadStatusLabel(selectedChapterDownloadActive.status)
                          : selectedChapterDownload?.status === "failed"
                            ? "Tentar baixar"
                            : "Baixar"}
                      </button>
                    )}
                  </>
                )}

                {hasTextPages && totalPages > 0 && (
                  <div
                    role="group"
                    aria-label="Tamanho da fonte"
                    className="flex shrink-0 items-center gap-0.5 rounded border border-white/80 bg-white/[0.03] p-0.5"
                  >
                    <button
                      type="button"
                      onClick={() => adjustFontSize(-FONT_SIZE_STEP)}
                      disabled={!canAdjustFont || fontSize <= FONT_SIZE_MIN}
                      aria-label="Diminuir fonte"
                      title="Diminuir fonte"
                      className="flex min-h-11 min-w-11 items-center justify-center rounded-sm text-xs font-bold text-white/85 transition hover:bg-white/[0.08] hover:text-white disabled:cursor-not-allowed disabled:opacity-35"
                    >
                      A−
                    </button>
                    <button
                      type="button"
                      onClick={() => adjustFontSize(FONT_SIZE_STEP)}
                      disabled={!canAdjustFont || fontSize >= FONT_SIZE_MAX}
                      aria-label="Aumentar fonte"
                      title="Aumentar fonte"
                      className="flex min-h-11 min-w-11 items-center justify-center rounded-sm text-sm font-bold text-white/85 transition hover:bg-white/[0.08] hover:text-white disabled:cursor-not-allowed disabled:opacity-35"
                    >
                      A+
                    </button>
                  </div>
                )}
              </div>
            </div>
          )}

          {readingActive && (
            <div
              className="mb-3 flex min-h-6 flex-wrap items-center justify-between gap-2 px-1 text-xs"
              aria-live="polite"
            >
              <div className="min-w-0">
                {progressError ? (
                  <span className="inline-flex items-center gap-1.5 text-white" role="alert">
                    <CircleAlert size={14} className="shrink-0" aria-hidden="true" />
                    Falha ao salvar progresso: {progressError}
                  </span>
                ) : isSaving ? (
                  <span className="inline-flex items-center gap-1.5 text-white">
                    <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                    Salvando progresso…
                  </span>
                ) : lastSaved ? (
                  <span className="inline-flex items-center gap-1.5 text-white/65">
                    <Clock size={14} aria-hidden="true" />
                    Progresso salvo às {formatSavedTime(lastSaved.updated_at)}
                  </span>
                ) : (
                  <span className="inline-flex items-center gap-1.5 text-white/50">
                    <Clock size={14} aria-hidden="true" />
                    O progresso é salvo automaticamente em “Continuar lendo”.
                  </span>
                )}
              </div>
              {mode === "cascade" && (
                <span className="hidden text-[11px] text-white/50 sm:inline">
                  Role para ler; a página atual é detectada automaticamente.
                </span>
              )}
            </div>
          )}

          {(downloadActionError || (isMangaType && selectedChapterDownloadActive)) && (
            <div
              className="mb-3 flex flex-wrap items-center justify-between gap-2 rounded-sm border border-white/50 bg-white/[0.04] px-3 py-2 text-xs text-white/80"
              role={downloadActionError ? "alert" : "status"}
              aria-live="polite"
            >
              {downloadActionError ? (
                <span className="inline-flex items-start gap-1.5">
                  <CircleAlert size={14} className="mt-0.5 shrink-0" aria-hidden="true" />
                  {downloadActionError}
                </span>
              ) : selectedChapterDownloadActive ? (
                <span className="inline-flex items-center gap-1.5">
                  <LoaderCircle
                    size={14}
                    className={cn(
                      selectedChapterDownloadActive.status !== "failed" && "animate-spin",
                    )}
                    aria-hidden="true"
                  />
                  Capítulo {downloadStatusLabel(selectedChapterDownloadActive.status).toLowerCase()}
                  {selectedChapterDownloadActive.total_bytes > 0
                    ? ` · ${formatDownloadBytes(selectedChapterDownloadActive.downloaded_bytes)} / ${formatDownloadBytes(selectedChapterDownloadActive.total_bytes)}`
                    : ""}
                </span>
              ) : null}
            </div>
          )}

          {readerContent}
        </div>

        <aside className="hidden min-w-0 space-y-4 lg:aside-sticky-top lg:sticky lg:block">
          <ChapterPanel
            units={units}
            unitsLoading={unitsLoading}
            unitsError={unitsError}
            selectedChapterId={selectedChapterId}
            onSelect={(unit) => {
              void handleSelectChapter(unit);
            }}
          />
          <InfoPanel details={details} />
        </aside>
      </div>
    </div>
  );
}
