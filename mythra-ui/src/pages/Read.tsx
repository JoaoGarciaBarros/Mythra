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
  getChaptersResponse,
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
import SourceDiagnosticsPanel from "../components/SourceDiagnosticsPanel";
import SourceSelector from "../components/SourceSelector";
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
  mediaTypeLabel,
} from "../lib/format";
import {
  isChapterUnit,
  type ContentUnit,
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
  const [sourceBusy, setSourceBusy] = useState(false);

  const [units, setUnits] = useState<ContentUnit[]>([]);
  const [unitsLoading, setUnitsLoading] = useState(false);
  const [unitsError, setUnitsError] = useState<string | null>(null);

  const details: MediaItem | null = resolution?.item ?? catalogDetails;
  const activeSource =
    resolution?.sources.find((source) => source.provider_id === selectedSourceProviderId) ??
    resolution?.sources[0] ??
    null;
  const activeProviderId = activeSource?.provider_id ?? null;
  const activeMediaId = activeSource?.media.id ?? null;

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
    resolveSources(provider, mediaId, preferred, controller.signal)
      .then((resolved) => {
        if (cancelled || controller.signal.aborted) {
          return;
        }
        setResolution(resolved);
        setSourcesLoading(false);
        const preferredAvailable =
          preferred !== null && resolved.sources.some((source) => source.provider_id === preferred);
        setSelectedSourceProviderId(
          preferredAvailable ? preferred : (resolved.sources[0]?.provider_id ?? null),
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
  }, [provider, mediaId, catalogDetails?.id, catalogDetails?.provider_id, sourcesReloadToken, reloadToken]);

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
        getChaptersResponse(activeProviderId, activeMediaId, controller.signal),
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
        const loadedUnits = response.units;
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
  }, [activeProviderId, activeMediaId, initialUnitId]);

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

    getPagesResponse(activeProviderId, selectedChapterId, controller.signal)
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
  }, [activeProviderId, selectedChapterId, pagesReloadToken]);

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
    if (nextProviderId === selectedSourceProviderId) {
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
      setSelectedSourceProviderId(nextProviderId);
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
        description={sourcesError}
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
            ? `${unitsError} Escolha outra fonte de leitura acima ou instale um plugin de leitura compatível.`
            : unitsError
        }
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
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
        description={pagesError}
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
    resolution && resolution.sources.length > 0 ? (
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
        busy={sourceBusy}
      />
    ) : null;

  const diagnosticsPanel = resolution ? (
    <SourceDiagnosticsPanel
      diagnostics={combinedDiagnostics}
      emptyMessage="Os espelhos das extensões de leitura aparecerão aqui durante a busca por páginas."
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
      </header>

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
