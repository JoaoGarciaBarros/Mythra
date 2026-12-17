import { useCallback, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import {
  ArrowLeft,
  BookOpen,
  CircleAlert,
  Clapperboard,
  Clock,
  Film,
  Library,
  List,
  LoaderCircle,
  Play,
  Puzzle,
  RefreshCw,
  Sparkles,
  TriangleAlert,
  Tv,
} from "lucide-react";
import type { LucideIcon } from "lucide-react";

import {
  ApiError,
  getEpisodesResponse,
  getMediaDetails,
  getProgressForMedia,
  getStreamsResponse,
  isAbortError,
  readPreferredSourceProvider,
  rememberMediaProvider,
  rememberPreferredSourceProvider,
  resolveSources,
} from "../api/client";
import { MythraEmblem, MythraMonogram } from "../components/MythraLogo";
import SourceDiagnosticsPanel from "../components/SourceDiagnosticsPanel";
import SourceSelector from "../components/SourceSelector";
import StatusPanel from "../components/StatusPanel";
import VideoPlayer from "../components/VideoPlayer";
import { useDebouncedProgress } from "../hooks/useDebouncedProgress";
import { cn } from "../lib/cn";
import {
  canonicalIdBadges,
  episodeCode,
  errorMessage,
  formatClock,
  formatPercent,
  formatSavedTime,
  isCanonicalExternalKey,
  mediaTypeLabel,
  progressRatio,
} from "../lib/format";
import {
  isEpisodeUnit,
  type ContentUnit,
  type MediaItem,
  type MediaType,
  type MirrorDiagnostic,
  type SourceResolution,
  type StreamSource,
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

export interface WatchProps {
  provider: string;
  mediaId: string;
  /** Unidade preferida (ex.: vinda de "Continuar assistindo"). */
  initialUnitId?: string;
  onBack: () => void;
  /**
   * Registra a função `flush` do progresso atual no App. O App aguarda esse
   * flush antes de trocar de rota, garantindo que a Home leia o progresso já
   * persistido ao voltar.
   */
  onRegisterFlush: (flush: (() => Promise<void>) | null) => void;
}

interface TypeVisual {
  icon: LucideIcon;
  badgeClass: string;
  fallbackClass: string;
}

const TYPE_VISUALS: Record<MediaType, TypeVisual> = {
  movie: {
    icon: Film,
    badgeClass: "border-white/80 bg-white/15 text-white",
    fallbackClass: "bg-black/80",
  },
  series: {
    icon: Tv,
    badgeClass: "border-white/80 bg-white/15 text-white",
    fallbackClass: "bg-black/80",
  },
  anime: {
    icon: Sparkles,
    badgeClass: "border-white/80 bg-white/15 text-white",
    fallbackClass: "bg-black/80",
  },
  manga: {
    icon: BookOpen,
    badgeClass: "border-white/80 bg-white/15 text-white",
    fallbackClass: "bg-black/80",
  },
  manhwa: {
    icon: Library,
    badgeClass: "border-white/80 bg-white/15 text-white",
    fallbackClass: "bg-black/80",
  },
  book: {
    icon: BookOpen,
    badgeClass: "border-white/80 bg-white/15 text-white",
    fallbackClass: "bg-black/80",
  },
};

/** Mesma regra do backend (`COMPLETION_THRESHOLD` em `models.rs`). */
const COMPLETION_THRESHOLD = 0.95;

function formatUnitNumber(value: number): string {
  return Number.isInteger(value) ? String(value) : value.toFixed(1);
}

function unitBadge(unit: ContentUnit): string {
  return isEpisodeUnit(unit)
    ? `E${formatUnitNumber(unit.number)}`
    : `C${formatUnitNumber(unit.number)}`;
}

function unitTitle(unit: ContentUnit): string {
  const title = unit.title.trim();
  if (title) {
    return title;
  }
  return isEpisodeUnit(unit) ? episodeCode(unit) : `Capítulo ${formatUnitNumber(unit.number)}`;
}

function unitMeta(unit: ContentUnit): string {
  if (isEpisodeUnit(unit)) {
    return unit.air_date ? `${episodeCode(unit)} · ${unit.air_date}` : episodeCode(unit);
  }
  const parts = [`Capítulo ${formatUnitNumber(unit.number)}`];
  if (unit.volume !== null && unit.volume !== undefined) {
    parts.push(`Vol. ${unit.volume}`);
  }
  return parts.join(" · ");
}

/** Unidade com progresso mais recente ainda não concluído. */
function pickResumeUnitId(units: ContentUnit[], progressItems: WatchProgress[]): string | null {
  for (const progress of progressItems) {
    const ratio = progressRatio(progress);
    if (ratio === null || ratio >= COMPLETION_THRESHOLD) {
      continue;
    }
    if (units.some((unit) => unit.id === progress.unit_id)) {
      return progress.unit_id;
    }
  }
  return null;
}

/** Tempo inicial de retomada (0 se não houver progresso ou se já concluiu). */
function resumeTimeFor(unitId: string, progressItems: WatchProgress[]): number {
  const progress = progressItems.find((item) => item.unit_id === unitId);
  const ratio = progressRatio(progress);
  if (!progress || ratio === null || ratio >= COMPLETION_THRESHOLD) {
    return 0;
  }
  return Math.max(0, Math.min(progress.progress_seconds_or_page, progress.total));
}

function savedUnitRatio(unitId: string, progressItems: WatchProgress[]): number | null {
  const progress = progressItems.find((item) => item.unit_id === unitId);
  const ratio = progressRatio(progress);
  return ratio !== null && ratio > 0 ? ratio : null;
}

function PlayerSkeleton() {
  return (
    <div
      className="overflow-hidden rounded-md border border-white/80 bg-black/80 backdrop-blur-sm"
      aria-hidden="true"
    >
      <div className="flex aspect-video w-full animate-pulse items-center justify-center bg-white/[0.045]">
        <MythraMonogram className="h-12 w-12 animate-pulse text-white/30" />
      </div>
      <div className="space-y-3 border-t border-white/40 px-4 py-3">
        <div className="h-1.5 w-full animate-pulse rounded-sm bg-white/[0.06]" />
        <div className="flex items-center gap-2">
          <div className="h-10 w-10 animate-pulse rounded-sm bg-white/[0.07]" />
          <div className="h-10 w-14 animate-pulse rounded-sm bg-white/[0.05]" />
          <div className="h-10 w-14 animate-pulse rounded-sm bg-white/[0.05]" />
          <div className="ml-auto h-9 w-36 animate-pulse rounded-sm bg-white/[0.05]" />
        </div>
      </div>
    </div>
  );
}

function WatchSkeleton() {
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
      <div className="mt-6 grid gap-6 lg:grid-cols-[minmax(0,1fr)_360px] xl:grid-cols-[minmax(0,1fr)_380px]">
        <div className="min-w-0">
          <PlayerSkeleton />
        </div>
        <div className="panel min-w-0 p-3">
          <div className="mb-3 h-5 w-40 rounded bg-white/[0.06]" />
          <div className="space-y-2">
            <div className="h-16 rounded bg-white/[0.04]" />
            <div className="h-16 rounded bg-white/[0.04]" />
            <div className="h-16 rounded bg-white/[0.04]" />
          </div>
        </div>
      </div>
    </div>
  );
}

/**
 * Tela de detalhes + player integrado.
 *
 * Carrega em paralelo detalhes, unidades (episódios/filme) e progresso salvo.
 * Escolhe a unidade inicial na ordem: `initialUnitId` válido → progresso
 * incompleto mais recente → primeira unidade. Ao trocar de unidade, faz
 * `flush()` do progresso pendente antes de buscar as novas fontes.
 *
 * O progresso do player é enviado ao backend via `useDebouncedProgress`
 * (debounce + maxWait + flush em navegação/reload). O App registra o flush para
 * aguardá-lo antes de desmontar esta tela.
 */
export default function Watch({
  provider,
  mediaId,
  initialUnitId,
  onBack,
  onRegisterFlush,
}: WatchProps) {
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

  const [selectedUnitId, setSelectedUnitId] = useState<string | null>(null);
  const [initialTime, setInitialTime] = useState(0);

  const [streams, setStreams] = useState<StreamSource[]>([]);
  const [streamsLoading, setStreamsLoading] = useState(false);
  const [streamsError, setStreamsError] = useState<string | null>(null);
  const [runtimeDiagnostics, setRuntimeDiagnostics] = useState<MirrorDiagnostic[]>([]);

  const [reloadToken, setReloadToken] = useState(0);
  const [streamsReloadToken, setStreamsReloadToken] = useState(0);

  const details: MediaItem | null = resolution?.item ?? catalogDetails;
  const activeSource =
    resolution?.sources.find((source) => source.provider_id === selectedSourceProviderId) ??
    resolution?.sources[0] ??
    null;
  const activeMedia = activeSource?.media ?? null;
  const activeProviderId = activeSource?.provider_id ?? null;
  const activeMediaId = activeSource?.media.id ?? null;

  const savedProgressRef = useRef<WatchProgress[]>([]);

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

  // O App aguarda este flush antes de qualquer troca de rota.
  useEffect(() => {
    onRegisterFlush(flush);
    return () => onRegisterFlush(null);
  }, [flush, onRegisterFlush]);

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
    setStreams([]);
    setStreamsLoading(false);
    setStreamsError(null);
    setRuntimeDiagnostics([]);
    setSelectedUnitId(null);
    setInitialTime(0);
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
          errorMessage(error, "Não foi possível carregar os detalhes desta mídia."),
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

  // Resolução tardia e direcionada: aciona somente extensões compatíveis com o
  // nicho do item selecionado e permite trocar de fonte sem recarregar a tela.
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
    setStreams([]);
    setStreamsLoading(false);
    setStreamsError(null);
    setRuntimeDiagnostics([]);
    setSelectedUnitId(null);
    setInitialTime(0);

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
          errorMessage(error, "Não foi possível carregar as extensões compatíveis com esta mídia."),
        );
        setSourcesLoading(false);
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [provider, mediaId, catalogDetails?.id, catalogDetails?.provider_id, sourcesReloadToken, reloadToken]);

  // Carrega episódios e progresso do provedor de reprodução selecionado.
  useEffect(() => {
    if (!activeProviderId || !activeMediaId) {
      setUnits([]);
      setUnitsLoading(false);
      setUnitsError(null);
      setSelectedUnitId(null);
      setStreams([]);
      setStreamsLoading(false);
      setStreamsError(null);
      savedProgressRef.current = [];
      return;
    }

    let cancelled = false;
    const controller = new AbortController();
    setUnits([]);
    setUnitsLoading(true);
    setUnitsError(null);
    setSelectedUnitId(null);
    setStreams([]);
    setStreamsLoading(false);
    setStreamsError(null);
    setRuntimeDiagnostics([]);
    setInitialTime(0);
    savedProgressRef.current = [];

    void (async () => {
      const [unitsResult, progressResult] = await Promise.allSettled([
        getEpisodesResponse(activeProviderId, activeMediaId, controller.signal),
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

        if (loadedUnits.length > 0) {
          const requestedUnitId =
            initialUnitId && loadedUnits.some((unit) => unit.id === initialUnitId)
              ? initialUnitId
              : null;
          const chosenUnitId =
            requestedUnitId ??
            pickResumeUnitId(loadedUnits, savedProgressRef.current) ??
            loadedUnits[0].id;

          setStreamsLoading(true);
          setSelectedUnitId(chosenUnitId);
          setInitialTime(resumeTimeFor(chosenUnitId, savedProgressRef.current));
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
          errorMessage(
            reason,
            "Não foi possível carregar os episódios/fontes desta mídia.",
          ),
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

  // Busca as fontes da unidade selecionada no provedor de reprodução ativo.
  useEffect(() => {
    if (!selectedUnitId || !activeProviderId) {
      setStreamsLoading(false);
      return;
    }

    let cancelled = false;
    const controller = new AbortController();
    setStreamsLoading(true);
    setStreamsError(null);
    setStreams([]);

    getStreamsResponse(activeProviderId, selectedUnitId, controller.signal)
      .then((response) => {
        if (!cancelled && !controller.signal.aborted) {
          setStreams(response.streams);
          setRuntimeDiagnostics((previous) =>
            mergeDiagnostics(previous, response.diagnostics ?? []),
          );
          setStreamsLoading(false);
        }
      })
      .catch((error: unknown) => {
        if (cancelled || controller.signal.aborted || isAbortError(error)) {
          return;
        }
        setStreams([]);
        if (error instanceof ApiError && error.diagnostics.length > 0) {
          setRuntimeDiagnostics((previous) =>
            mergeDiagnostics(previous, error.diagnostics),
          );
        }
        setStreamsError(
          errorMessage(error, "Não foi possível carregar as fontes de vídeo deste episódio."),
        );
        setStreamsLoading(false);
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [activeProviderId, selectedUnitId, streamsReloadToken]);

  const handlePlayerProgress = useCallback(
    (currentTime: number, duration: number) => {
      if (!selectedUnitId || !Number.isFinite(currentTime) || !Number.isFinite(duration)) {
        return;
      }
      if (duration <= 0) {
        return;
      }

      const safeTime = Math.min(Math.max(currentTime, 0), duration);
      // Em fontes com resolução direta o id da mídia é sintético (`direct:...`);
      // o histórico usa o id do catálogo para reabrir/continuar corretamente.
      const progressMediaId =
        activeMediaId && !activeMediaId.startsWith("direct:")
          ? activeMediaId
          : (details?.id ?? mediaId);
      queueProgress({
        media_id: progressMediaId,
        unit_id: selectedUnitId,
        progress_seconds_or_page: safeTime,
        total: duration,
      });
    },
    [activeMediaId, details?.id, mediaId, queueProgress, selectedUnitId],
  );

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
      setSelectedUnitId(null);
      setStreams([]);
      setStreamsError(null);
      setStreamsLoading(false);
      setInitialTime(0);
      setSelectedSourceProviderId(nextProviderId);
    } finally {
      setSourceBusy(false);
    }
  };

  const handleSelectUnit = async (unitId: string) => {
    if (unitId === selectedUnitId) {
      return;
    }

    // Persiste o que estiver pendente para a unidade anterior antes de trocar.
    await flush();

    setStreamsLoading(true);
    setStreamsError(null);
    setSelectedUnitId(unitId);
    setInitialTime(resumeTimeFor(unitId, savedProgressRef.current));
  };

  const handleBack = async () => {
    await flush();
    onBack();
  };

  const selectedUnit = units.find((unit) => unit.id === selectedUnitId) ?? null;
  const typeVisual = details ? TYPE_VISUALS[details.media_type] ?? TYPE_VISUALS.movie : TYPE_VISUALS.movie;
  const TypeIcon = typeVisual.icon;
  const typeLabel = details ? mediaTypeLabel(details.media_type) : "";
  const providerLacksVideo =
    unitsError !== null && /não está registrado|not registered/i.test(unitsError);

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

  // Enquanto os detalhes não chegam, mostra esqueleto ou erro crítico.
  if (detailsLoading && !details) {
    return (
      <div className="mx-auto w-full max-w-[1600px] px-4 pb-14 pt-4 sm:px-6 sm:pt-6 lg:px-10">
        {backButton}
        <WatchSkeleton />
      </div>
    );
  }

  if (!details) {
    return (
      <div className="mx-auto w-full max-w-[1600px] px-4 pb-14 pt-4 sm:px-6 sm:pt-6 lg:px-10">
        {backButton}
        <div className="mt-5">
          <StatusPanel
            tone="error"
            icon={TriangleAlert}
            title="Não foi possível abrir esta mídia"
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

  /* ----------------------------- Área do player ----------------------------- */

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

  let playerArea: ReactNode;
  if (sourcesError && !resolution) {
    playerArea = (
      <StatusPanel
        tone="error"
        icon={TriangleAlert}
        title="Não foi possível carregar as extensões"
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
    playerArea = (
      <StatusPanel
        icon={Clapperboard}
        title={sourcesLoading ? "Procurando extensões compatíveis" : "Carregando extensões"}
        description="Os detalhes do catálogo já estão disponíveis. As extensões de vídeo compatíveis com este nicho são consultadas sob demanda, sem busca global."
      />
    );
  } else if (resolution.sources.length === 0) {
    playerArea = (
      <StatusPanel
        icon={Clapperboard}
        title={
          allMirrorsOff
            ? "Todos os espelhos estão desativados (OFF)"
            : "Conteúdo encontrado apenas no catálogo"
        }
        description={
          resolution.message ??
          `"${details.title}" foi encontrado apenas no catálogo "${details.provider_id}". Instale ou habilite um plugin de reprodução (stream) compatível para assistir.`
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
    playerArea = <PlayerSkeleton />;
  } else if (unitsError) {
    playerArea = (
      <StatusPanel
        tone="error"
        icon={TriangleAlert}
        title={
          providerLacksVideo
            ? "Este provedor não oferece vídeo"
            : "Não foi possível carregar os episódios"
        }
        description={
          providerLacksVideo
            ? `${unitsError} Escolha outra fonte de reprodução acima ou instale um plugin de stream compatível.`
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
    playerArea = (
      <StatusPanel
        icon={Clapperboard}
        title="Nenhum episódio disponível"
        description="O provedor não retornou episódios, filmes ou unidades para esta mídia."
      />
    );
  } else if (!selectedUnitId || streamsLoading) {
    playerArea = <PlayerSkeleton />;
  } else if (streamsError) {
    playerArea = (
      <StatusPanel
        tone="error"
        icon={TriangleAlert}
        title="Não foi possível carregar as fontes de vídeo"
        description={streamsError}
        action={
          <div className="flex flex-wrap items-center justify-center gap-2">
            {mentionsMirrorHint(streamsError) && extensionsShortcut}
            <button
              type="button"
              className="btn-secondary"
              onClick={() => setStreamsReloadToken((token) => token + 1)}
            >
              <RefreshCw size={15} aria-hidden="true" />
              Tentar novamente
            </button>
          </div>
        }
      />
    );
  } else if (streams.length === 0) {
    playerArea = (
      <StatusPanel
        icon={Clapperboard}
        title="Nenhuma fonte disponível para este episódio"
        description="O provedor não retornou streams HLS/MP4 para a unidade selecionada. Tente recarregar ou escolher outra unidade."
        action={
          <button
            type="button"
            className="btn-secondary"
            onClick={() => setStreamsReloadToken((token) => token + 1)}
          >
            <RefreshCw size={15} aria-hidden="true" />
            Recarregar fontes
          </button>
        }
      />
    );
  } else {
    playerArea = (
      <VideoPlayer
        key={selectedUnitId}
        streams={streams}
        initialTime={initialTime}
        onProgress={handlePlayerProgress}
        title={
          selectedUnit
            ? `${activeMedia?.title ?? details.title} — ${unitMeta(selectedUnit)}`
            : (activeMedia?.title ?? details.title)
        }
      />
    );
  }

  const playerIsActive = units.length > 0 && streams.length > 0 && !streamsLoading && !streamsError;

  /* ------------------------------ Episódios ------------------------------- */

  const episodesPanel = (
    <section className="panel overflow-hidden" aria-label="Episódios e fontes">
      <div className="flex items-center justify-between gap-3 border-b border-white/40 px-4 py-3.5 sm:px-5">
        <div className="flex items-center gap-2">
          <List size={17} className="text-white" aria-hidden="true" />
          <h2 className="text-sm font-bold uppercase tracking-wider text-white/85">
            Episódios e fontes
          </h2>
        </div>
        {!unitsLoading && !unitsError && (
          <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-[11px] font-medium text-white/65">
            {units.length}
          </span>
        )}
      </div>

      {unitsLoading ? (
        <div className="space-y-2 p-3" aria-hidden="true">
          {Array.from({ length: 3 }, (_, index) => (
            <div key={index} className="h-16 animate-pulse rounded bg-white/[0.04]" />
          ))}
        </div>
      ) : unitsError ? (
        <p className="px-4 py-5 text-sm text-white/50">Não foi possível carregar os episódios.</p>
      ) : units.length === 0 ? (
        <p className="px-4 py-5 text-sm text-white/50">Nenhum episódio disponível.</p>
      ) : (
        <div className="max-h-[24rem] space-y-1.5 overflow-y-auto p-2.5 lg:max-h-[34rem]">
          {units.map((unit) => {
            const selected = unit.id === selectedUnitId;
            const ratio = savedUnitRatio(unit.id, savedProgressRef.current);
            return (
              <button
                key={unit.id}
                type="button"
                onClick={() => {
                  void handleSelectUnit(unit.id);
                }}
                aria-current={selected ? "true" : undefined}
                className={cn(
                  "group flex min-h-[3.5rem] w-full items-center gap-3 rounded border px-3 py-2.5 text-left transition",
                  selected
                    ? "border-white/80 bg-white/[0.12]"
                    : "border-transparent bg-white/[0.02] hover:border-white hover:bg-white/[0.05]",
                )}
              >
                <span
                  className={cn(
                    "flex h-10 w-10 shrink-0 items-center justify-center rounded-sm text-xs font-bold tabular-nums",
                    selected
                      ? "bg-white text-black"
                      : "bg-white/[0.05] text-white/65 group-hover:text-white/85",
                  )}
                  aria-hidden="true"
                >
                  {unitBadge(unit)}
                </span>

                <span className="min-w-0 flex-1">
                  <span className="flex items-center gap-2">
                    <span className="truncate text-sm font-semibold text-white">
                      {unitTitle(unit)}
                    </span>
                  </span>
                  <span className="mt-0.5 flex flex-wrap items-center gap-x-2 gap-y-0.5 text-[11px] text-white/50">
                    <span className="truncate">{unitMeta(unit)}</span>
                    {ratio !== null && (
                      <span className="shrink-0 font-medium text-white">
                        {formatPercent(ratio)} assistido
                      </span>
                    )}
                  </span>
                  {ratio !== null && (
                    <span className="mt-2 block h-1 overflow-hidden rounded-sm bg-white/10">
                      <span
                        className="block h-full rounded-sm bg-white"
                        style={{ width: `${ratio * 100}%` }}
                      />
                    </span>
                  )}
                </span>

                {selected && (
                  <span
                    className="flex h-7 w-7 shrink-0 items-center justify-center rounded-sm bg-white text-black"
                    aria-hidden="true"
                  >
                    <Play size={13} fill="currentColor" />
                  </span>
                )}
              </button>
            );
          })}
        </div>
      )}

      <div className="border-t border-white/40 px-4 py-3 text-[11px] leading-relaxed text-white/50 sm:px-5">
        Selecione um episódio ou filme. A troca de qualidade/fonte e as legendas ficam no player.
      </div>
    </section>
  );

  /* ------------------------------- Detalhes -------------------------------- */

  const detailsPanel = (
    <section className="panel p-4 sm:p-5" aria-label="Detalhes da mídia">
      <div className="flex flex-col gap-4 sm:flex-row sm:items-start">
        <div
          className={cn(
            "relative hidden aspect-[2/3] w-32 shrink-0 overflow-hidden rounded border border-white/80 bg-black/80 backdrop-blur-sm sm:block lg:w-36",
            typeVisual.fallbackClass,
          )}
        >
          <div className="absolute inset-0 flex items-center justify-center">
            <TypeIcon size={38} strokeWidth={1.3} className="text-white/25" aria-hidden="true" />
          </div>
          {details.poster_url && (
            <img
              src={details.poster_url}
              alt=""
              loading="lazy"
              decoding="async"
              className="absolute inset-0 h-full w-full object-cover"
              onError={(event) => {
                event.currentTarget.style.display = "none";
              }}
            />
          )}
        </div>

        <div className="min-w-0 flex-1">
          <h2 className="text-base font-bold text-white sm:text-lg">Sobre {details.title}</h2>
          <p className="mt-2 text-sm leading-relaxed text-white/65">
            {details.synopsis?.trim()
              ? details.synopsis
              : "Sem sinopse disponível para este título."}
          </p>

          <div className="mt-4 flex flex-wrap gap-2 text-[11px]">
            <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-white/65">
              Tipo: <span className="font-semibold text-white/85">{typeLabel}</span>
            </span>
            <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-white/65">
              Catálogo: <span className="font-semibold text-white/85">{details.provider_id}</span>
            </span>
            {activeSource && (
              <span className="rounded-sm border border-white/80 bg-white/[0.03] px-2.5 py-1 text-white/65">
                Fonte:{" "}
                <span className="font-semibold text-white/85">{activeSource.provider_name}</span>
              </span>
            )}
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
        </div>
      </div>
    </section>
  );

  const sourceSelector =
    resolution && resolution.sources.length > 0 ? (
      <SourceSelector
        label="Fonte de reprodução"
        description={
          resolution.catalog_only
            ? `Item do catálogo "${resolution.item.provider_id}" — escolha de qual provedor reproduzir este conteúdo.`
            : "Escolha de qual provedor reproduzir este conteúdo. Fontes validadas aparecem primeiro."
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
      emptyMessage="Os espelhos das extensões compatíveis aparecerão aqui durante a busca por fontes."
    />
  ) : null;

  /* --------------------------------- Render -------------------------------- */

  return (
    <div className="mx-auto w-full max-w-[1600px] px-4 pb-14 pt-4 sm:px-6 sm:pt-6 lg:px-10">
      {backButton}

      <header className="mb-5 mt-2 sm:mb-6">
        <div className="flex flex-wrap items-center gap-2">
          <span
            className={cn(
              "inline-flex items-center gap-1.5 rounded-sm border px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider",
              typeVisual.badgeClass,
            )}
          >
            <TypeIcon size={12} aria-hidden="true" />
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
          {selectedUnit && (
            <span className="rounded-sm border border-white/80 bg-white/10 px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white">
              {unitMeta(selectedUnit)}
            </span>
          )}
        </div>
        <h1 className="mt-2.5 text-2xl font-bold leading-tight tracking-tight text-white sm:text-3xl xl:text-4xl">
          {details.title}
        </h1>
      </header>

      <div className="grid gap-6 lg:grid-cols-[minmax(0,1fr)_360px] xl:grid-cols-[minmax(0,1fr)_380px]">
        <div className="order-1 min-w-0 space-y-3 lg:order-none lg:col-start-1 lg:row-start-1">
          {sourceSelector}
          {playerArea}
          {diagnosticsPanel}

          {playerIsActive && (
            <div className="flex min-h-6 flex-wrap items-center justify-between gap-2 px-1 text-xs">
              <div aria-live="polite" className="min-w-0">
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
                    O progresso é salvo automaticamente durante a reprodução.
                  </span>
                )}
              </div>

              {initialTime > 0 && (
                <span className="rounded-sm border border-white/80 bg-white/[0.08] px-2.5 py-1 text-[11px] font-medium text-white">
                  Retomado de {formatClock(initialTime)}
                </span>
              )}
            </div>
          )}
        </div>

        <aside className="order-2 min-w-0 lg:order-none lg:col-start-2 lg:row-span-2 lg:row-start-1">
          {episodesPanel}
        </aside>

        <div className="order-3 min-w-0 lg:order-none lg:col-start-1 lg:row-start-2">
          {detailsPanel}
        </div>
      </div>
    </div>
  );
}
