import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent } from "react";
import Hls from "hls.js";
import type { ErrorData } from "hls.js";
import {
  Captions,
  Check,
  Clapperboard,
  List,
  Maximize,
  Minimize,
  Pause,
  PictureInPicture2,
  Play,
  RefreshCw,
  RotateCcw,
  RotateCw,
  Server,
  SkipForward,
  SlidersHorizontal,
  TriangleAlert,
  Volume2,
  VolumeX,
  X,
} from "lucide-react";

import { buildProxyUrl } from "../api/client";
import { useTvMode } from "../hooks/useTvMode";
import { cn } from "../lib/cn";
import { focusTvElement } from "../lib/tvNavigation";
import { isTauriRuntime } from "../lib/tauriBridge";
import {
  isTorrentOrMagnetStream,
  isTorrentioProviderLike,
} from "../lib/tvProviderFilter";
import {
  clamp,
  formatClock,
  streamKindLabel,
  streamKindOf,
  streamOptionLabel,
} from "../lib/format";
import {
  readPreferredSubtitleLanguage,
  rememberPreferredSubtitleLanguage,
  srtToVtt,
  subtitleLanguageLabel,
  subtitleLanguagePriority,
} from "../lib/subtitles";
import type {
  ContentUnit,
  MirrorDiagnostic,
  StreamSource,
  SubtitleTrack,
} from "../types/mythra";
import type { ProviderMirrorOption } from "./SourceSelector";
import EmbedPlayerSurface from "./EmbedPlayerSurface";
import MagnetSourceCard from "./MagnetSourceCard";
import MediaLoadingIndicator, { useLoadingStage } from "./MediaLoadingIndicator";

const PLAYER_LOADING_STAGES = [
 "Carregando vídeo...",
 "Preparando a reprodução...",
 "Aguardando resposta do servidor...",
] as const;

const CONTROLS_HIDE_DELAY_MS = 3_000;
const TV_OSD_HIDE_DELAY_MS = 4_000;
const EMPTY_SUBTITLES: SubtitleTrack[] = [];

function isTauriDesktopRuntime(): boolean {
  if (typeof navigator === "undefined" || !isTauriRuntime()) {
    return false;
  }
  return !/Android|iPhone|iPad|iPod/i.test(navigator.userAgent);
}

/**
 * Alterna o fullscreen nativo da janela Tauri (Desktop/Windows). Retorna
 * `false` fora do Tauri desktop ou se a API não estiver disponível/permitida,
 * permitindo o fallback para `element.requestFullscreen()` no browser/Android.
 */
async function setTauriNativeFullscreen(fullscreen: boolean): Promise<boolean> {
  if (!isTauriDesktopRuntime()) {
    return false;
  }
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow().setFullscreen(fullscreen);
    return true;
  } catch (error) {
    console.warn("Mythra: falha ao alternar fullscreen nativo do Tauri", error);
    return false;
  }
}

interface AndroidPipBridge {
  enterPiP?: (width: number, height: number) => void;
  setVideoPlaying?: (playing: boolean) => void;
  setVideoScreen?: (active: boolean) => void;
}

function getAndroidPipBridge(): AndroidPipBridge | null {
  if (typeof window === "undefined") {
    return null;
  }
  const candidate = window as Window & {
    MythraAndroidPiP?: AndroidPipBridge;
    __MYTHRA_ANDROID_PIP__?: AndroidPipBridge;
  };
  const bridge = candidate.MythraAndroidPiP ?? candidate.__MYTHRA_ANDROID_PIP__;
  return bridge && typeof bridge.enterPiP === "function" ? bridge : null;
}

export interface VideoPlayerProps {
  /** Fontes disponíveis. A primeira (índice 0) é selecionada inicialmente. */
  streams: StreamSource[];
  /** Tempo inicial em segundos (retomada automática). */
  initialTime?: number;
  /** Chamado em `timeupdate`/`ended` com tempo atual e duração (segundos). */
  onProgress?: (currentTime: number, duration: number) => void;
  /** Título acessível do player. */
  title?: string;
  /** Inicia reprodução automaticamente ao carregar a primeira fonte (padrão: false). */
  autoPlay?: boolean;
  /** Informa a fonte atualmente selecionada no player (para download offline). */
  onSourceChange?: (source: StreamSource | null) => void;
  /** Legenda automática (ex.: OpenSubtitles) além das fornecidas pelo stream. */
  subtitles?: SubtitleTrack[];
  /** Fecha/sai do player (usado pelo botão Fechar player e pelo Voltar do Android). */
  onExit?: () => void;
  /** Rótulo do episódio atual no OSD da TV (ex.: T1 • E3). */
  tvEpisodeLabel?: string;
  /** Episódios disponíveis para a gaveta do OSD da TV. */
  tvEpisodes?: ContentUnit[];
  tvSelectedUnitId?: string | null;
  tvOnSelectUnit?: (unitId: string) => void;
  tvNextUnitId?: string | null;
  tvOnNextUnit?: () => void;
  /** Espelhos/provedores resolvidos pelo backend para seleção manual na TV. */
  tvMirrorOptions?: ProviderMirrorOption[];
  tvSelectedMirrorId?: string | null;
  tvOnSelectMirror?: (option: ProviderMirrorOption | null, resumeTime: number) => void;
  tvDiagnostics?: MirrorDiagnostic[];
  tvActiveSourceLabel?: string | null;
}

interface SubtitleState {
  key: string;
  label: string;
  lang: string;
  status: "loading" | "ready" | "error";
  src: string;
  error?: string;
}

type FullscreenVideoElement = HTMLVideoElement & {
  webkitEnterFullscreen?: () => void;
  webkitExitFullscreen?: () => void;
  webkitDisplayingFullscreen?: boolean;
};

function isHlsStream(source: StreamSource | null): boolean {
  if (!source) {
    return false;
  }
  const kind = streamKindOf(source);
  if (kind === "embed" || kind === "magnet") {
    return false;
  }
  if (kind === "hls") {
    return true;
  }
  if (source.format === "hls") {
    return true;
  }
  const path = source.url.split(/[?#]/)[0]?.toLowerCase() ?? "";
  return path.endsWith(".m3u8");
}

function subtitleKey(track: Pick<SubtitleTrack, "url" | "lang" | "label">): string {
  return `${track.lang}::${track.url}::${track.label}`;
}

function describeMediaError(code: number | undefined): string {
  switch (code) {
    case 2:
      return "falha de rede ao carregar o vídeo";
    case 3:
      return "o arquivo não pôde ser decodificado";
    case 4:
      return "formato não suportado por este navegador/WebView";
    default:
      return "erro desconhecido na reprodução";
  }
}

function rangeStyle(percent: number): CSSProperties {
  return { "--range-progress": `${clamp(percent, 0, 100)}%` } as CSSProperties;
}

function streamKey(stream: StreamSource): string {
  return `${stream.url}::${stream.quality}`;
}

function audioTagsFromText(text: string): string[] {
  const tags: string[] = [];
  if (/pt[- ]?br|portugu/i.test(text)) tags.push("PT-BR");
  else if (/\ben\b|ingl|english/i.test(text)) tags.push("EN");
  else if (/\bja\b|japon/i.test(text)) tags.push("JA");
  else if (/\bes\b|espanhol/i.test(text)) tags.push("ES");
  if (/dublado|\bdub\b/i.test(text)) tags.push("DUB");
  else if (/legendado|\bleg\b|\bsub\b/i.test(text)) tags.push("LEG");
  else if (/dual/i.test(text)) tags.push("DUAL");
  return tags;
}

/** Extrai badges curtas de áudio/idioma a partir do rótulo da fonte. */
function streamAudioTags(stream: StreamSource): string[] {
  return audioTagsFromText(`${stream.quality} ${streamOptionLabel(stream)}`);
}

function streamQualityTag(stream: StreamSource): string | null {
  const match = `${stream.quality} ${streamOptionLabel(stream)}`.match(
    /\b(4K|2160p|1440p|1080p|720p|480p|360p|HD|SD)\b/i,
  );
  return match ? match[1].toUpperCase() : null;
}

function mirrorTags(option: ProviderMirrorOption): string[] {
  return audioTagsFromText(`${option.id} ${option.label} ${option.pluginName} ${option.note ?? ""}`);
}

function mirrorFormatTag(option: ProviderMirrorOption): string | null {
  const match = `${option.id} ${option.label} ${option.note ?? ""}`.match(
    /\b(HLS|MP4|Embed|Magnet)\b/i,
  );
  if (!match) return null;
  return match[1].toLowerCase() === "embed"
    ? "Embed"
    : match[1].toLowerCase() === "hls"
      ? "HLS"
      : match[1].toUpperCase();
}

function isMirrorUnavailable(option: ProviderMirrorOption): boolean {
  return (
    option.enabled === false ||
    option.validationStatus === "failed" ||
    option.status === "failed" ||
    option.status === "ignored_off"
  );
}

/**
 * Player de vídeo customizado do Mythra.
 *
 * - **HLS** (`format === "hls"` ou URL `.m3u8`): usa `hls.js` quando
 *   `Hls.isSupported()`; caso contrário tenta o HLS nativo do `<video>`
 *   (Safari/iOS WebView). Se nenhum dos dois existir, mostra erro claro.
 * - **MP4/MKV/diretos**: atribui `buildProxyUrl(source)` ao `<video>`.
 * - Todas as URLs de mídia e legendas passam pelo `/proxy` com os headers da
 *   fonte, evitando CORS e injetando `Referer`/`User-Agent` quando necessários.
 * - Trocar a fonte/qualidade preserva `currentTime` e retoma se estava rodando.
 * - Legendas `.vtt` e `.srt` são carregadas via proxy; SRT é convertido para
 *   WebVTT em memória e renderizado por `<track>`.
 * - Atalhos (com o player focado): Espaço/K play/pause, ←/→ ±10s, M mudo,
 *   F tela cheia, C alterna legendas.
 *
 * Para trocar de episódio, remonte o componente com uma `key` diferente — isso
 * garante que o estado interno (fonte ativa, tempo, legendas) seja reiniciado
 * com o novo `initialTime`.
 */
export default function VideoPlayer({
  streams,
  initialTime = 0,
  onProgress,
  title,
  autoPlay = false,
  onSourceChange,
  subtitles = EMPTY_SUBTITLES,
  onExit,
  tvEpisodeLabel,
  tvEpisodes,
  tvSelectedUnitId,
  tvOnSelectUnit,
  tvNextUnitId,
  tvOnNextUnit,
  tvMirrorOptions = [],
  tvSelectedMirrorId = null,
  tvOnSelectMirror,
  tvDiagnostics = [],
  tvActiveSourceLabel,
}: VideoPlayerProps) {
  const { tvMode } = useTvMode();
  const containerRef = useRef<HTMLDivElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const hlsRef = useRef<Hls | null>(null);
  const pendingSeekRef = useRef<number>(Number.isFinite(initialTime) ? Math.max(0, initialTime) : 0);
  const resumeOnLoadRef = useRef<boolean>(autoPlay);
  const hasPlayedRef = useRef(false);
  const onProgressRef = useRef(onProgress);
  const hideControlsTimerRef = useRef<number | undefined>(undefined);
  const canAutoHideControlsRef = useRef(false);
  const isFullscreenRef = useRef(false);
  const preferredSubtitleLanguageRef = useRef<string | null>(
    typeof window !== "undefined" ? readPreferredSubtitleLanguage() : null,
  );

  const [activeIndex, setActiveIndex] = useState(0);
  const [isPlaying, setIsPlaying] = useState(false);
  const [isLoading, setIsLoading] = useState(false);
  const [currentTime, setCurrentTime] = useState(pendingSeekRef.current);
  const [duration, setDuration] = useState(0);
  const [volume, setVolume] = useState(1);
  const [isMuted, setIsMuted] = useState(false);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [cssFallbackFullscreen, setCssFallbackFullscreen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [retryToken, setRetryToken] = useState(0);
  const [subtitleTracks, setSubtitleTracks] = useState<SubtitleState[]>([]);
  const [selectedSubtitleKey, setSelectedSubtitleKey] = useState("");
  const [subtitleNotice, setSubtitleNotice] = useState<string | null>(null);
  const [controlsVisible, setControlsVisible] = useState(true);
  const [fullscreenNotice, setFullscreenNotice] = useState<string | null>(null);
  const [isPictureInPicture, setIsPictureInPicture] = useState(false);
  const [pipSupported, setPipSupported] = useState(false);
  const [androidPipAvailable, setAndroidPipAvailable] = useState(false);
  const [isAndroidPipActive, setIsAndroidPipActive] = useState(false);
  const [isVideoReady, setIsVideoReady] = useState(false);
  const [tvOsdOpen, setTvOsdOpen] = useState(false);
  const [tvOsdTick, setTvOsdTick] = useState(0);
  const [tvPanel, setTvPanel] = useState<null | "sources" | "audio" | "episodes">(null);
  const [failedStreamKeys, setFailedStreamKeys] = useState<Set<string>>(new Set());
  const [tvSeekHint, setTvSeekHint] = useState<string | null>(null);
  const tvSeekHintTimerRef = useRef<number | undefined>(undefined);
  isFullscreenRef.current = isFullscreen;

  const showTvOsd = useCallback(() => {
    setTvOsdOpen(true);
    setTvOsdTick((tick) => tick + 1);
  }, []);

  const showTvSeekHint = useCallback((label: string) => {
    setTvSeekHint(label);
    if (tvSeekHintTimerRef.current !== undefined) {
      window.clearTimeout(tvSeekHintTimerRef.current);
    }
    tvSeekHintTimerRef.current = window.setTimeout(() => {
      setTvSeekHint(null);
      tvSeekHintTimerRef.current = undefined;
    }, 900);
  }, []);

  useEffect(() => {
    return () => {
      if (tvSeekHintTimerRef.current !== undefined) {
        window.clearTimeout(tvSeekHintTimerRef.current);
      }
    };
  }, []);

  const syncAndroidVideoPlaying = useCallback((playing: boolean) => {
    const bridge = getAndroidPipBridge();
    if (!bridge || typeof bridge.setVideoPlaying !== "function") {
      return;
    }
    try {
      bridge.setVideoPlaying(playing);
    } catch (error) {
      console.warn("Mythra: falha ao informar estado de vídeo ao PiP Android", error);
    }
  }, []);

  // Detecta suporte a PiP no Desktop (HTML5) e no Android (bridge nativa).
  useEffect(() => {
    setPipSupported(
      typeof document !== "undefined" && document.pictureInPictureEnabled === true,
    );
    setAndroidPipAvailable(getAndroidPipBridge() !== null);
  }, []);

  // Avisa o Android que a tela de vídeo montou/desmontou e que não há vídeo
  // tocando ao desmontar o player (evita PiP automático fora de Watch).
  useEffect(() => {
    const bridge = getAndroidPipBridge();
    if (bridge && typeof bridge.setVideoScreen === "function") {
      try {
        bridge.setVideoScreen(true);
      } catch (error) {
        console.warn("Mythra: falha ao informar tela de vídeo ao PiP Android", error);
      }
    }
    return () => {
      const cleanupBridge = getAndroidPipBridge();
      if (cleanupBridge && typeof cleanupBridge.setVideoScreen === "function") {
        try {
          cleanupBridge.setVideoScreen(false);
        } catch (error) {
          console.warn("Mythra: falha ao limpar tela de vídeo do PiP Android", error);
        }
      }
      syncAndroidVideoPlaying(false);
    };
  }, [syncAndroidVideoPlaying]);

  // Evento emitido pelo MainActivity ao entrar/sair do PiP nativo do Android.
  useEffect(() => {
    const handlePipChange = (event: Event) => {
      const detail = (event as CustomEvent<{ active?: boolean }>).detail;
      setIsAndroidPipActive(detail?.active === true);
    };
    window.addEventListener("mythra:pip-change", handlePipChange);
    return () => window.removeEventListener("mythra:pip-change", handlePipChange);
  }, []);

  // Em PiP no Android, esconde o chrome do app e mantém só o player limpo.
  useEffect(() => {
    document.documentElement.classList.toggle("mythra-pip-active", isAndroidPipActive);
    document.body.classList.toggle("mythra-pip-active", isAndroidPipActive);
    return () => {
      document.documentElement.classList.remove("mythra-pip-active");
      document.body.classList.remove("mythra-pip-active");
    };
  }, [isAndroidPipActive]);

  const safeIndex =
    streams.length > 0 ? Math.min(Math.max(activeIndex, 0), streams.length - 1) : -1;
  const source = safeIndex >= 0 ? streams[safeIndex] ?? null : null;
  const sourceKind = source ? streamKindOf(source) : null;
  const isEmbedSource = sourceKind === "embed";
  const isMagnetSource = sourceKind === "magnet";
  const isNonDirectSource = isEmbedSource || isMagnetSource;
  const readySubtitleTracks = subtitleTracks.filter((track) => track.status === "ready");
  const playerLoadingMessage = useLoadingStage(
    isLoading && Boolean(source) && !isNonDirectSource ? "buffer" : null,
    PLAYER_LOADING_STAGES,
    2800,
  );

  const canAutoHideControls = isPlaying && !isLoading && !error;
  const controlsInactive = tvMode
    ? !tvOsdOpen
    : canAutoHideControls && !controlsVisible;
  canAutoHideControlsRef.current = canAutoHideControls;

  // Em Modo TV, foca o player assim que há uma fonte para que o D-Pad controle
  // diretamente reprodução, seek e controles.
  useEffect(() => {
    if (!tvMode || !source) {
      return;
    }
    const timer = window.setTimeout(() => {
      const container = containerRef.current;
      if (!container) {
        return;
      }
      const active = document.activeElement;
      if (
        active instanceof HTMLElement &&
        (container.contains(active) ||
          ["INPUT", "SELECT", "TEXTAREA"].includes(active.tagName))
      ) {
        return;
      }
      try {
        container.focus({ preventScroll: true });
      } catch {
        container.focus();
      }
    }, 180);
    return () => window.clearTimeout(timer);
  }, [source, tvMode]);

  // Auto-hide dos controles/cursor: 3 s sem atividade enquanto reproduz.
  useEffect(() => {
    if (hideControlsTimerRef.current !== undefined) {
      window.clearTimeout(hideControlsTimerRef.current);
      hideControlsTimerRef.current = undefined;
    }
    if (!canAutoHideControls) {
      setControlsVisible(true);
      return;
    }
    setControlsVisible(true);
    hideControlsTimerRef.current = window.setTimeout(() => {
      setControlsVisible(false);
      hideControlsTimerRef.current = undefined;
    }, CONTROLS_HIDE_DELAY_MS);
    return () => {
      if (hideControlsTimerRef.current !== undefined) {
        window.clearTimeout(hideControlsTimerRef.current);
        hideControlsTimerRef.current = undefined;
      }
    };
  }, [canAutoHideControls]);

  const registerUserActivity = useCallback(() => {
    setControlsVisible(true);
    if (hideControlsTimerRef.current !== undefined) {
      window.clearTimeout(hideControlsTimerRef.current);
      hideControlsTimerRef.current = undefined;
    }
    if (canAutoHideControlsRef.current) {
      hideControlsTimerRef.current = window.setTimeout(() => {
        setControlsVisible(false);
        hideControlsTimerRef.current = undefined;
      }, CONTROLS_HIDE_DELAY_MS);
    }
  }, []);

  const openTvOsdAndFocusActions = useCallback(() => {
    setTvOsdOpen(true);
    setTvOsdTick((tick) => tick + 1);
    window.setTimeout(() => {
      const target =
        document.querySelector<HTMLElement>("[data-tv-osd-action='sources']") ??
        document.querySelector<HTMLElement>("[data-tv-osd-action]");
      if (target) focusTvElement(target);
    }, 30);
  }, []);

  // OSD da TV: qualquer interação com os botões reinicia o timer de 4s.
  useEffect(() => {
    if (!tvMode || !tvOsdOpen) {
      return;
    }
    const bump = (event: globalThis.KeyboardEvent) => {
      if (
        event.key === "ArrowLeft" ||
        event.key === "ArrowRight" ||
        event.key === "ArrowUp" ||
        event.key === "ArrowDown" ||
        event.key === "Enter" ||
        event.key === " "
      ) {
        setTvOsdTick((tick) => tick + 1);
      }
    };
    window.addEventListener("keydown", bump);
    return () => window.removeEventListener("keydown", bump);
  }, [tvMode, tvOsdOpen]);

  // OSD da TV: oculta automaticamente após ~4s durante a reprodução.
  useEffect(() => {
    if (!tvMode || !tvOsdOpen || tvPanel || !isPlaying || isLoading || error) {
      return;
    }
    const timer = window.setTimeout(() => {
      setTvOsdOpen(false);
      const container = containerRef.current;
      if (container) {
        try {
          container.focus({ preventScroll: true });
        } catch {
          container.focus();
        }
      }
    }, TV_OSD_HIDE_DELAY_MS);
    return () => window.clearTimeout(timer);
  }, [tvMode, tvOsdOpen, tvPanel, isPlaying, isLoading, error, tvOsdTick]);

  // OSD da TV: aparece ao pausar (e permanece enquanto pausado).
  useEffect(() => {
    if (!tvMode || !source || isNonDirectSource || error || isLoading) {
      return;
    }
    if (!isPlaying) {
      setTvOsdOpen(true);
      setTvOsdTick((tick) => tick + 1);
    }
  }, [tvMode, source, isNonDirectSource, error, isLoading, isPlaying]);

  // Foco inicial dentro da gaveta do OSD (item selecionado ou primeiro item).
  useEffect(() => {
    if (!tvMode || !tvPanel) {
      return;
    }
    const timer = window.setTimeout(() => {
      const panel = containerRef.current?.querySelector<HTMLElement>(
        "[data-tv-osd-panel='true']",
      );
      if (!panel) return;
      const target =
        panel.querySelector<HTMLElement>("[data-tv-panel-selected='true']") ??
        panel.querySelector<HTMLElement>("[data-tv-panel-focus='true']");
      if (target) focusTvElement(target);
    }, 30);
    return () => window.clearTimeout(timer);
  }, [tvMode, tvPanel]);

  useEffect(() => {
    onProgressRef.current = onProgress;
  }, [onProgress]);

  useEffect(() => {
    onSourceChange?.(source);
    return () => {
      onSourceChange?.(null);
    };
  }, [onSourceChange, source]);

  const seekTo = useCallback((time: number) => {
    const video = videoRef.current;
    if (!video) {
      return;
    }

    const hasFiniteDuration = Number.isFinite(video.duration) && video.duration > 0;
    const nextTime = clamp(time, 0, hasFiniteDuration ? video.duration : Math.max(0, time));

    if (video.readyState >= 1) {
      try {
        video.currentTime = nextTime;
      } catch {
        // Stream ainda sem faixa "seekable": tenta novamente no próximo seek.
      }
      pendingSeekRef.current = 0;
    } else {
      pendingSeekRef.current = nextTime;
    }
    setCurrentTime(nextTime);
  }, []);

  // Retomada automática: aplica `initialTime` quando o player monta ou quando o
  // episódio atual muda (o Watch remonta o player por `key`, mas o efeito
  // também cobre mudanças de prop em usos reutilizáveis do componente).
  useEffect(() => {
    const target = Number.isFinite(initialTime) ? Math.max(0, initialTime) : 0;
    const video = videoRef.current;
    if (video && video.readyState >= 1) {
      pendingSeekRef.current = 0;
      seekTo(target);
    } else {
      pendingSeekRef.current = target;
      setCurrentTime(target);
    }
  }, [initialTime, seekTo]);

  // Ao trocar de mídia/fonte, a legenda selecionada volta para a preferência salva.
  useEffect(() => {
    setSelectedSubtitleKey("");
  }, [source?.url, source?.kind, source?.format]);

  // Legendas (stream + automáticas): baixa via proxy/backend, converte SRT→VTT
  // e cria Blob URLs; a chave é estável por URL para preservar a seleção.
  useEffect(() => {
    setSubtitleNotice(null);

    if (!source || isNonDirectSource) {
      setSubtitleTracks([]);
      return;
    }

    const mergedTracks: SubtitleTrack[] = [];
    const seenTracks = new Set<string>();
    for (const track of [...(source.subtitles ?? []), ...subtitles]) {
      if (!track.url.trim()) {
        continue;
      }
      const dedupeKey = `${track.lang}::${track.url}`;
      if (seenTracks.has(dedupeKey)) {
        continue;
      }
      seenTracks.add(dedupeKey);
      mergedTracks.push(track);
    }
    if (mergedTracks.length === 0) {
      setSubtitleTracks([]);
      return;
    }

    const controller = new AbortController();
    const objectUrls: string[] = [];
    let cancelled = false;

    const initial: SubtitleState[] = mergedTracks.map((track) => ({
      key: subtitleKey(track),
      label: track.label,
      lang: track.lang,
      status: "loading",
      src: "",
    }));
    setSubtitleTracks(initial);

    void Promise.all(
      mergedTracks.map(async (track) => {
        const key = subtitleKey(track);
        try {
          const subtitleUrl = track.direct
            ? track.url
            : await buildProxyUrl({
                ...source,
                url: track.url,
              });
          const response = await fetch(subtitleUrl, {
            signal: controller.signal,
            headers: { Accept: "text/vtt, text/plain, */*" },
          });
          if (!response.ok) {
            throw new Error(`HTTP ${response.status}`);
          }

          const raw = await response.text();
          if (cancelled) {
            return;
          }

          const text = raw.replace(/^\uFEFF/, "");
          const vtt = text.trimStart().startsWith("WEBVTT") ? text : srtToVtt(text);
          const blobUrl = URL.createObjectURL(
            new Blob([vtt], { type: "text/vtt;charset=utf-8" }),
          );
          if (cancelled) {
            URL.revokeObjectURL(blobUrl);
            return;
          }

          objectUrls.push(blobUrl);
          setSubtitleTracks((previous) =>
            previous.map((item) =>
              item.key === key ? { ...item, status: "ready", src: blobUrl } : item,
            ),
          );
        } catch (caught) {
          if (cancelled || (caught instanceof DOMException && caught.name === "AbortError")) {
            return;
          }
          const message = caught instanceof Error ? caught.message : "falha ao carregar";
          setSubtitleTracks((previous) =>
            previous.map((item) =>
              item.key === key ? { ...item, status: "error", error: message } : item,
            ),
          );
          setSubtitleNotice(
            (previous) =>
              previous ?? `Não foi possível carregar a legenda "${track.label}" (${message}).`,
          );
        }
      }),
    );

    return () => {
      cancelled = true;
      controller.abort();
      for (const url of objectUrls) {
        URL.revokeObjectURL(url);
      }
    };
  }, [source, isNonDirectSource, subtitles]);

  // Aplica a última preferência de idioma quando as faixas ficam disponíveis.
  useEffect(() => {
    if (selectedSubtitleKey) {
      const selected = subtitleTracks.find((track) => track.key === selectedSubtitleKey);
      if (!selected || selected.status === "error") {
        setSelectedSubtitleKey("");
      }
      return;
    }
    const preferred = preferredSubtitleLanguageRef.current;
    if (!preferred || preferred === "off") {
      return;
    }
    const match =
      subtitleTracks.find((track) => track.status === "ready" && track.lang === preferred) ??
      subtitleTracks.find((track) => track.status === "loading" && track.lang === preferred);
    if (match) {
      setSelectedSubtitleKey(match.key);
    }
  }, [subtitleTracks, selectedSubtitleKey]);

  // Mantém o modo das faixas nativas sincronizado com o seletor da UI.
  useEffect(() => {
    const video = videoRef.current;
    if (!video) {
      return;
    }
    const elements = video.querySelectorAll("track");
    elements.forEach((element) => {
      const textTrack = (element as HTMLTrackElement).track;
      if (textTrack) {
        textTrack.mode =
          element.getAttribute("data-key") === selectedSubtitleKey ? "showing" : "disabled";
      }
    });
  }, [selectedSubtitleKey, subtitleTracks]);

  // Estado de tela cheia (inclui saída via Esc).
  useEffect(() => {
    const handleFullscreenChange = () => {
      if (document.fullscreenElement === containerRef.current) {
        setIsFullscreen(true);
      } else if (document.fullscreenElement === null) {
        setIsFullscreen(false);
      }
    };
    const handleWebkitBegin = () => setIsFullscreen(true);
    const handleWebkitEnd = () => setIsFullscreen(false);
    document.addEventListener("fullscreenchange", handleFullscreenChange);
    document.addEventListener("webkitbeginfullscreen", handleWebkitBegin);
    document.addEventListener("webkitendfullscreen", handleWebkitEnd);
    return () => {
      document.removeEventListener("fullscreenchange", handleFullscreenChange);
      document.removeEventListener("webkitbeginfullscreen", handleWebkitBegin);
      document.removeEventListener("webkitendfullscreen", handleWebkitEnd);
    };
  }, []);

  // Sincroniza o botão de PiP com os eventos do <video> (Desktop/HTML5).
  useEffect(() => {
    const video = videoRef.current;
    if (!video || isNonDirectSource) {
      setIsPictureInPicture(false);
      return;
    }
    const handleEnterPictureInPicture = () => setIsPictureInPicture(true);
    const handleLeavePictureInPicture = () => setIsPictureInPicture(false);
    video.addEventListener("enterpictureinpicture", handleEnterPictureInPicture);
    video.addEventListener("leavepictureinpicture", handleLeavePictureInPicture);
    if (typeof document !== "undefined" && document.pictureInPictureElement === video) {
      setIsPictureInPicture(true);
    }
    return () => {
      video.removeEventListener("enterpictureinpicture", handleEnterPictureInPicture);
      video.removeEventListener("leavepictureinpicture", handleLeavePictureInPicture);
    };
  }, [isNonDirectSource, source?.url]);

  // Ações dos botões nativos do PiP Android (rewind/toggle/forward).
  useEffect(() => {
    if (isNonDirectSource) {
      return;
    }
    const handlePipAction = (event: Event) => {
      const action = (event as CustomEvent<{ action?: string }>).detail?.action;
      const video = videoRef.current;
      if (!video) {
        return;
      }
      if (action === "rewind") {
        video.currentTime = Math.max(0, video.currentTime - 10);
        setCurrentTime(video.currentTime);
      } else if (action === "forward") {
        video.currentTime = Math.min(video.duration || Infinity, video.currentTime + 10);
        setCurrentTime(video.currentTime);
      } else if (action === "toggle") {
        if (video.paused) {
          void video.play().catch((error: unknown) => {
            console.warn("Mythra: falha ao reproduzir pela ação do PiP", error);
          });
        } else {
          video.pause();
        }
      }
    };
    window.addEventListener("mythra:pip-action", handlePipAction);
    return () => window.removeEventListener("mythra:pip-action", handlePipAction);
  }, [isNonDirectSource]);

  // Anexa a fonte ativa: hls.js, HLS nativo ou URL direta (MP4/MKV).
  // `buildProxyUrl` é assíncrono (no Tauri aguarda a porta do backend embutido),
  // por isso a resolução acontece no início do efeito, antes de tocar no vídeo.
  useEffect(() => {
    const video = videoRef.current;
    if (!video) {
      return;
    }

    if (!source) {
      setIsLoading(false);
      setIsVideoReady(false);
      syncAndroidVideoPlaying(false);
      return;
    }

    if (isNonDirectSource) {
      setError(null);
      setIsLoading(false);
      setIsPlaying(false);
      setIsVideoReady(false);
      syncAndroidVideoPlaying(false);
      return;
    }

    let cancelled = false;
    let hls: Hls | null = null;
    let hlsDestroyed = false;
    let recoveredMediaError = false;

    const destroyHls = () => {
      if (hls && !hlsDestroyed) {
        hlsDestroyed = true;
        hls.destroy();
      }
      if (hlsRef.current === hls) {
        hlsRef.current = null;
      }
    };

    const handleNativeError = () => {
      if (cancelled) {
        return;
      }
      const detail = describeMediaError(video.error?.code);
      setError(
        `Não foi possível reproduzir esta fonte (${detail}). Escolha outra fonte disponível ou tente novamente.`,
      );
      setIsLoading(false);
      setIsPlaying(false);
      setIsVideoReady(false);
      syncAndroidVideoPlaying(false);
    };

    const attach = async () => {
      setError(null);
      setSubtitleNotice(null);
      setIsLoading(true);
      setIsPlaying(false);
      setIsVideoReady(false);

      // Limpa a mídia anterior antes de anexar a nova fonte.
      video.pause();
      destroyHls();
      video.removeAttribute("src");
      video.load();
      video.addEventListener("error", handleNativeError);

      let proxiedUrl: string;
      try {
        proxiedUrl = await buildProxyUrl(source);
      } catch (caught) {
        if (!cancelled) {
          const detail =
            caught instanceof Error && caught.message
              ? caught.message
              : "falha ao descobrir a porta do backend";
          setError(
            `Não foi possível preparar o proxy de mídia (${detail}). Tente novamente.`,
          );
          setIsLoading(false);
          setIsPlaying(false);
          setIsVideoReady(false);
          syncAndroidVideoPlaying(false);
        }
        return;
      }
      if (cancelled) {
        return;
      }

      const attachNative = () => {
        video.src = proxiedUrl;
        video.load();
      };

      if (isHlsStream(source)) {
        if (Hls.isSupported()) {
          hls = new Hls({
            enableWorker: true,
            backBufferLength: 90,
            maxBufferLength: 30,
            capLevelToPlayerSize: true,
          });
          hlsRef.current = hls;

          hls.on(Hls.Events.MEDIA_ATTACHED, () => {
            if (!cancelled) {
              hls?.loadSource(proxiedUrl);
            }
          });

          hls.on(Hls.Events.ERROR, (_event, data: ErrorData) => {
            if (cancelled || !data.fatal) {
              return;
            }

            // Recupera uma vez erros de mídia (ex.: troca de codec/buffering).
            if (data.type === Hls.ErrorTypes.MEDIA_ERROR && !recoveredMediaError) {
              recoveredMediaError = true;
              hls?.recoverMediaError();
              return;
            }

            const responseCode = data.response?.code;
            const detail = responseCode
              ? `HTTP ${responseCode}`
              : data.details
                ? String(data.details)
                : "erro desconhecido";
            setError(
              `Não foi possível carregar o stream HLS (${detail}). Escolha outra fonte disponível ou tente novamente.`,
            );
            setIsLoading(false);
            setIsPlaying(false);
            setIsVideoReady(false);
            syncAndroidVideoPlaying(false);
            destroyHls();
          });

          hls.attachMedia(video);
        } else if (video.canPlayType("application/vnd.apple.mpegurl")) {
          attachNative();
        } else {
          setError(
 "Este navegador/WebView não suporta HLS via hls.js nem de forma nativa. Escolha uma fonte MP4, se disponível.",
          );
          setIsLoading(false);
          setIsVideoReady(false);
        }
      } else {
        attachNative();
      }
    };

    void attach();

    return () => {
      cancelled = true;
      syncAndroidVideoPlaying(false);
      video.removeEventListener("error", handleNativeError);
      video.pause();
      destroyHls();
      video.removeAttribute("src");
      video.load();
    };
  }, [source, retryToken, isNonDirectSource, syncAndroidVideoPlaying]);

  // -------------------------------------------------------------------------
  // Handlers de mídia
  // -------------------------------------------------------------------------

  const togglePlay = () => {
    const video = videoRef.current;
    if (!video || error) {
      return;
    }
    if (video.paused || video.ended) {
      void video.play().catch((caught: unknown) => {
        if (
          caught instanceof DOMException &&
          (caught.name === "AbortError" || caught.name === "NotAllowedError")
        ) {
          return;
        }
        setError("Não foi possível iniciar a reprodução. Tente novamente ou escolha outra fonte.");
      });
    } else {
      video.pause();
    }
  };

  const handleVideoSurfaceClick = () => {
    if (!source || error) {
      return;
    }
    containerRef.current?.focus({ preventScroll: true });
    togglePlay();
  };

  const handleCenterPlay = () => {
    containerRef.current?.focus({ preventScroll: true });
    togglePlay();
  };

  const skipBy = (deltaSeconds: number) => {
    if (error) {
      return;
    }
    const video = videoRef.current;
    const base = video && video.readyState >= 1 ? video.currentTime : currentTime;
    seekTo(base + deltaSeconds);
  };

  const handleLoadedMetadata = () => {
    const video = videoRef.current;
    if (!video) {
      return;
    }

    setDuration(Number.isFinite(video.duration) ? video.duration : 0);
    setIsVideoReady(true);

    const target = pendingSeekRef.current;
    if (Number.isFinite(target) && target > 0) {
      const maxTime =
        Number.isFinite(video.duration) && video.duration > 0
          ? Math.max(0, video.duration - 0.25)
          : target;
      const safeTarget = Math.min(target, maxTime);
      try {
        video.currentTime = safeTarget;
      } catch {
        // Alguns streams só ficam "seekable" após o primeiro canplay.
      }
      setCurrentTime(safeTarget);
    }
    pendingSeekRef.current = 0;

    const shouldResume = resumeOnLoadRef.current;
    resumeOnLoadRef.current = false;
    if (shouldResume) {
      void video.play().catch(() => {
        // Autoplay bloqueado pela política do navegador: usuário inicia no play.
      });
    }
  };

  const handleTimeUpdate = () => {
    const video = videoRef.current;
    if (!video) {
      return;
    }
    setCurrentTime(video.currentTime);
    // Ignora o `timeupdate` disparado pelo seek automático de retomada antes
    // do primeiro play: abrir a tela não deve regravar o progresso sozinho.
    if (
      hasPlayedRef.current &&
      Number.isFinite(video.duration) &&
      video.duration > 0
    ) {
      onProgressRef.current?.(video.currentTime, video.duration);
    }
  };

  const handleEnded = () => {
    const video = videoRef.current;
    setIsPlaying(false);
    setIsLoading(false);
    syncAndroidVideoPlaying(false);
    if (
      hasPlayedRef.current &&
      video &&
      Number.isFinite(video.duration) &&
      video.duration > 0
    ) {
      onProgressRef.current?.(video.duration, video.duration);
    }
  };

  const handleDurationChange = () => {
    const video = videoRef.current;
    if (video) {
      setDuration(Number.isFinite(video.duration) ? video.duration : 0);
    }
  };

  const handleVolumeChange = (nextValue: number) => {
    const video = videoRef.current;
    if (!video) {
      return;
    }
    const next = clamp(nextValue, 0, 1);
    video.volume = next;
    video.muted = next === 0;
    setVolume(next);
    setIsMuted(next === 0);
  };

  const toggleMute = () => {
    const video = videoRef.current;
    if (!video) {
      return;
    }
    if (video.muted || video.volume === 0) {
      video.muted = false;
      if (video.volume === 0) {
        video.volume = 1;
        setVolume(1);
      }
      setIsMuted(false);
    } else {
      video.muted = true;
      setIsMuted(true);
    }
  };

  const enterFullscreen = useCallback(async () => {
    const container = containerRef.current;
    if (!container) {
      return;
    }

    const applyCssFallbackFullscreen = () => {
      setCssFallbackFullscreen(true);
      setIsFullscreen(true);
      setControlsVisible(true);
      setFullscreenNotice(null);
      container.focus({ preventScroll: true });
    };

    // Desktop Tauri/WebView2: fullscreen nativo da janela (cobre a taskbar).
    if (await setTauriNativeFullscreen(true)) {
      setCssFallbackFullscreen(false);
      setIsFullscreen(true);
      setControlsVisible(true);
      container.focus({ preventScroll: true });
      return;
    }

    // Browser/Android: fallback HTML5, WebKit nativo do iOS ou CSS fullscreen.
    try {
      if (typeof container.requestFullscreen === "function") {
        await Promise.race([
          container.requestFullscreen(),
          new Promise<never>((_, reject) => {
            window.setTimeout(() => reject(new Error("requestFullscreen timeout")), 1500);
          }),
        ]);
        setCssFallbackFullscreen(false);
        setIsFullscreen(true);
        setControlsVisible(true);
        container.focus({ preventScroll: true });
        return;
      }
      const iosVideo = videoRef.current as FullscreenVideoElement | null;
      if (iosVideo?.webkitEnterFullscreen) {
        iosVideo.webkitEnterFullscreen();
        setCssFallbackFullscreen(false);
        setIsFullscreen(true);
        setControlsVisible(true);
        return;
      }
      applyCssFallbackFullscreen();
    } catch (error) {
      console.warn("Mythra: requestFullscreen falhou; usando fallback CSS", error);
      applyCssFallbackFullscreen();
    }
  }, []);

  const exitFullscreen = useCallback(async () => {
    await setTauriNativeFullscreen(false);
    const iosVideo = videoRef.current as FullscreenVideoElement | null;
    if (iosVideo?.webkitDisplayingFullscreen && iosVideo.webkitExitFullscreen) {
      try {
        iosVideo.webkitExitFullscreen();
      } catch (error) {
        console.warn("Mythra: falha ao sair do fullscreen WebKit", error);
      }
    }
    if (document.fullscreenElement) {
      try {
        await document.exitFullscreen();
      } catch (error) {
        console.warn("Mythra: falha ao sair do fullscreen HTML5", error);
      }
    }
    setCssFallbackFullscreen(false);
    setIsFullscreen(false);
  }, []);

  const toggleFullscreen = useCallback(() => {
    if (isFullscreen || document.fullscreenElement) {
      setFullscreenNotice(null);
      void exitFullscreen();
    } else {
      void enterFullscreen();
    }
  }, [enterFullscreen, exitFullscreen, isFullscreen]);

  const togglePictureInPicture = useCallback(async () => {
    if (isNonDirectSource) {
      return;
    }
    const bridge = getAndroidPipBridge();
    if (bridge && typeof bridge.enterPiP === "function") {
      const video = videoRef.current;
      const width = video && video.videoWidth > 0 ? video.videoWidth : 16;
      const height = video && video.videoHeight > 0 ? video.videoHeight : 9;
      try {
        bridge.enterPiP(width, height);
      } catch (error) {
        console.warn("Mythra: falha ao entrar em Picture-in-Picture no Android", error);
      }
      return;
    }
    if (typeof document === "undefined") {
      return;
    }
    try {
      if (document.pictureInPictureElement) {
        await document.exitPictureInPicture();
      } else {
        const video = videoRef.current;
        if (video && typeof video.requestPictureInPicture === "function") {
          await video.requestPictureInPicture();
        }
      }
    } catch (error) {
      console.warn("Mythra: falha ao alternar Picture-in-Picture", error);
    }
  }, [isNonDirectSource]);

    // Fullscreen ativo: esconde chrome do app, bloqueia scroll e garante Escape.
  useEffect(() => {
    document.documentElement.classList.toggle("player-fullscreen-active", isFullscreen);
    document.body.classList.toggle("player-fullscreen-active", isFullscreen);
    if (!isFullscreen) {
      return;
    }
    const handleFullscreenEscape = (event: globalThis.KeyboardEvent) => {
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        void exitFullscreen();
      }
    };
    window.addEventListener("keydown", handleFullscreenEscape, true);
    return () => {
      window.removeEventListener("keydown", handleFullscreenEscape, true);
      document.documentElement.classList.remove("player-fullscreen-active");
      document.body.classList.remove("player-fullscreen-active");
    };
  }, [exitFullscreen, isFullscreen]);

  // Se o componente desmontar em fullscreen, restaura janela/layout do app.
  useEffect(() => {
    return () => {
      document.documentElement.classList.remove("player-fullscreen-active");
      document.body.classList.remove("player-fullscreen-active");
      if (!isFullscreenRef.current) {
        return;
      }
      if (isTauriDesktopRuntime()) {
        void import("@tauri-apps/api/window")
          .then(({ getCurrentWindow }) => getCurrentWindow().setFullscreen(false))
          .catch(() => undefined);
      }
      if (document.fullscreenElement) {
        void document.exitFullscreen().catch(() => undefined);
      }
    };
  }, []);

  const closeTvPanel = useCallback(() => {
    const previous = tvPanel;
    if (!previous) return;
    setTvPanel(null);
    showTvOsd();
    window.setTimeout(() => {
      const target = document.querySelector<HTMLElement>(
        `[data-tv-osd-action='${previous}']`,
      );
      if (target) focusTvElement(target);
    }, 30);
  }, [showTvOsd, tvPanel]);

  // Voltar no Modo TV: fecha gaveta/OSD/aviso/fullscreen antes de sair do player.
  const handleTvBack = useCallback((): boolean => {
    if (tvMode && tvPanel) {
      closeTvPanel();
      return true;
    }
    if (tvMode && tvOsdOpen) {
      setTvOsdOpen(false);
      const container = containerRef.current;
      if (container) {
        try {
          container.focus({ preventScroll: true });
        } catch {
          container.focus();
        }
      }
      return true;
    }
    if (fullscreenNotice) {
      setFullscreenNotice(null);
      return true;
    }
    if (isFullscreenRef.current || document.fullscreenElement) {
      void exitFullscreen();
      return true;
    }
    if (isEmbedSource) {
      onExit?.();
      return true;
    }
    if (!tvMode && controlsVisible) {
      setControlsVisible(false);
      return true;
    }
    return false;
  }, [
    closeTvPanel,
    controlsVisible,
    exitFullscreen,
    fullscreenNotice,
    isEmbedSource,
    onExit,
    tvMode,
    tvOsdOpen,
    tvPanel,
  ]);

  // Botão Voltar nativo do Android: sai do fullscreen ou fecha o player.
  useEffect(() => {
    if (isEmbedSource) {
      return;
    }
    const handleAndroidBack = (event: Event) => {
      event.preventDefault();
      if (tvMode && handleTvBack()) {
        return;
      }
      if (isFullscreenRef.current || document.fullscreenElement) {
        void exitFullscreen();
      } else {
        onExit?.();
      }
    };
    window.addEventListener("mythra:android-back", handleAndroidBack);
    return () => window.removeEventListener("mythra:android-back", handleAndroidBack);
  }, [exitFullscreen, handleTvBack, isEmbedSource, onExit, tvMode]);

  const selectSubtitle = useCallback(
    (nextKey: string) => {
      setSelectedSubtitleKey(nextKey);
      if (!nextKey) {
        preferredSubtitleLanguageRef.current = "off";
        rememberPreferredSubtitleLanguage("off");
        return;
      }
      const track = subtitleTracks.find((item) => item.key === nextKey);
      if (track?.lang) {
        preferredSubtitleLanguageRef.current = track.lang;
        rememberPreferredSubtitleLanguage(track.lang);
      }
    },
    [subtitleTracks],
  );

  const cycleSubtitles = () => {
    const ready = subtitleTracks.filter((track) => track.status === "ready");
    if (ready.length === 0) {
      return;
    }
    let nextKey = "";
    if (selectedSubtitleKey) {
      const index = ready.findIndex((track) => track.key === selectedSubtitleKey);
      nextKey = index === -1 || index === ready.length - 1 ? "" : ready[index + 1].key;
    } else {
      nextKey = ready[0].key;
    }
    selectSubtitle(nextKey);
  };

  /**
   * Troca a fonte/qualidade preservando o tempo atual. Se o vídeo estava
   * tocando, a reprodução é retomada automaticamente assim que a nova fonte
   * carrega (`resumeOnLoadRef`).
   */
  const handleSelectSource = (nextIndex: number) => {
    if (nextIndex === safeIndex || nextIndex < 0 || nextIndex >= streams.length) {
      return;
    }
    const nextStream = streams[nextIndex];
    if (tvMode && nextStream && isTorrentOrMagnetStream(nextStream)) {
      return;
    }

    const video = videoRef.current;
    const videoReady = Boolean(video && video.readyState >= 1 && Number.isFinite(video.currentTime));
    const nextTime = Math.max(0, videoReady && video ? video.currentTime : pendingSeekRef.current);
    const wasPlaying = Boolean(video && !video.paused && !video.ended);

    pendingSeekRef.current = nextTime;
    resumeOnLoadRef.current = wasPlaying;
    setCurrentTime(nextTime);
    setError(null);
    setActiveIndex(nextIndex);
  };

  const handleSelectNextSource = () => {
    if (streams.length <= 1) {
      return;
    }
    handleSelectSource((safeIndex + 1) % streams.length);
  };

  const handleRetry = () => {
    const video = videoRef.current;
    const lastTime =
      video && video.readyState >= 1 && Number.isFinite(video.currentTime)
        ? video.currentTime
        : currentTime;
    if (source) {
      const key = streamKey(source);
      setFailedStreamKeys((previous) => {
        if (!previous.has(key)) return previous;
        const next = new Set(previous);
        next.delete(key);
        return next;
      });
    }
    pendingSeekRef.current = Math.max(0, lastTime);
    resumeOnLoadRef.current = false;
    setError(null);
    setRetryToken((token) => token + 1);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const target = event.target;
    const interactive =
      target instanceof HTMLElement &&
      ["INPUT", "SELECT", "TEXTAREA", "BUTTON", "A"].includes(target.tagName);

    if (
      tvMode &&
      !interactive &&
      (event.key === "Escape" || event.key === "Backspace")
    ) {
      event.preventDefault();
      event.stopPropagation();
      if (handleTvBack()) {
        return;
      }
      onExit?.();
      return;
    }

    if (interactive) {
      return;
    }

    if (tvMode && !interactive) {
      if (event.key === "ArrowUp" || event.key === "ArrowDown") {
        event.preventDefault();
        event.stopPropagation();
        openTvOsdAndFocusActions();
        return;
      }
      if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        event.preventDefault();
        event.stopPropagation();
        const delta = event.key === "ArrowLeft" ? -10 : 10;
        skipBy(delta);
        showTvSeekHint(delta < 0 ? "-10s" : "+10s");
        if (tvOsdOpen) showTvOsd();
        return;
      }
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        event.stopPropagation();
        togglePlay();
        showTvOsd();
        return;
      }
    }

    registerUserActivity();

    switch (event.key) {
      case " ":
      case "k":
      case "K":
        event.preventDefault();
        togglePlay();
        break;
      case "Enter":
        break;
      case "ArrowLeft":
        event.preventDefault();
        skipBy(-10);
        break;
      case "ArrowRight":
        event.preventDefault();
        skipBy(10);
        break;
      case "m":
      case "M":
        toggleMute();
        break;
      case "f":
      case "F":
        toggleFullscreen();
        break;
      case "c":
      case "C":
        cycleSubtitles();
        break;
      default:
        break;
    }
  };

  // -------------------------------------------------------------------------
  // Valores derivados de UI
  // -------------------------------------------------------------------------

  const seekPercent = duration > 0 ? clamp(currentTime / duration, 0, 1) * 100 : 0;
  const effectiveVolume = isMuted ? 0 : volume;
  const hasSource = Boolean(source);
  const playerLabel = title ? `Player de vídeo: ${title}` : "Player de vídeo";
  const subtitleGroups = useMemo(() => {
    const groups = new Map<string, SubtitleState[]>();
    for (const track of subtitleTracks) {
      const list = groups.get(track.lang) ?? [];
      list.push(track);
      groups.set(track.lang, list);
    }
    return [...groups.entries()]
      .sort(
        (left, right) =>
          subtitleLanguagePriority(left[0]) - subtitleLanguagePriority(right[0]) ||
          left[0].localeCompare(right[0]),
      )
      .map(([lang, tracks]) => ({
        lang,
        label: subtitleLanguageLabel(lang),
        tracks,
      }));
  }, [subtitleTracks]);

  const tvAudioOptions = useMemo(() => {
    const map = new Map<string, number>();
    streams.forEach((stream, index) => {
      const text = `${stream.quality} ${streamOptionLabel(stream)}`.toLowerCase();
      let label = "Original";
      if (/dublado/.test(text)) label = "Dublado";
      else if (/legendado/.test(text)) label = "Legendado";
      else if (/dual/.test(text)) label = "Dual Áudio";
      else if (/pt-br|portugu/.test(text)) label = "Português";
      else if (/ingl|english/.test(text)) label = "Inglês";
      if (!map.has(label)) map.set(label, index);
    });
    return Array.from(map.entries()).map(([label, index]) => ({ label, index }));
  }, [streams]);

  const tvPanelTitle =
    tvPanel === "sources"
      ? "Fonte / Servidor"
      : tvPanel === "audio"
        ? "Áudio / Legenda"
        : tvPanel === "episodes"
          ? "Episódios"
          : "";

  // Fontes que falharam ficam marcadas/desabilitadas no menu (sem sumir sem aviso).
  useEffect(() => {
    if (!tvMode || !error || !source) return;
    const key = streamKey(source);
    setFailedStreamKeys((previous) => {
      if (previous.has(key)) return previous;
      const next = new Set(previous);
      next.add(key);
      return next;
    });
  }, [error, source, tvMode]);

  const tvMirrorEntries = useMemo(() => {
    const seen = new Set<string>();
    const entries: ProviderMirrorOption[] = [];
    for (const option of tvMirrorOptions) {
      const key = `${option.pluginId}:${option.id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      entries.push(option);
    }
    for (const diagnostic of tvDiagnostics) {
      if (
        diagnostic.status !== "failed" &&
        diagnostic.status !== "ignored_off" &&
        diagnostic.validation_status !== "failed"
      ) {
        continue;
      }
      if (tvMode && isTorrentioProviderLike({ mirror_id: diagnostic.mirror_id, mirror_name: diagnostic.mirror_name, provider_id: diagnostic.plugin_id, provider_name: diagnostic.plugin_name })) {
        continue;
      }
      const key = `${diagnostic.plugin_id}:${diagnostic.mirror_id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      entries.push({
        id: diagnostic.mirror_id,
        label: diagnostic.mirror_name || diagnostic.mirror_id,
        pluginId: diagnostic.plugin_id,
        pluginName: diagnostic.plugin_name || diagnostic.plugin_id,
        providerId: null,
        enabled: false,
        validationStatus: diagnostic.validation_status ?? "failed",
        status: diagnostic.status,
        note: diagnostic.reason ?? null,
      });
    }
    if (tvMode) {
      return entries.filter((option) => !isTorrentioProviderLike(option));
    }
    return entries;
  }, [tvDiagnostics, tvMirrorOptions, tvMode]);

  const activeSourceShortLabel =
    tvActiveSourceLabel?.trim() ||
    (source
      ? source.quality.split(/[·|]/)[0]?.trim() || streamKindLabel(source)
      : "Automático");

  const tvAvailableMirrors = useMemo(
    () => tvMirrorEntries.filter((option) => !isMirrorUnavailable(option)),
    [tvMirrorEntries],
  );
  const tvUnavailableMirrors = useMemo(
    () => tvMirrorEntries.filter(isMirrorUnavailable),
    [tvMirrorEntries],
  );
  const tvAvailableStreams = useMemo(
    () =>
      streams
        .map((stream, index) => ({ stream, index }))
        .filter(
          ({ stream }) =>
            !failedStreamKeys.has(streamKey(stream)) &&
            !(tvMode && isTorrentOrMagnetStream(stream)),
        ),
    [failedStreamKeys, streams, tvMode],
  );
  const tvUnavailableStreams = useMemo(
    () =>
      streams
        .map((stream, index) => ({ stream, index }))
        .filter(
          ({ stream }) =>
            failedStreamKeys.has(streamKey(stream)) &&
            !(tvMode && isTorrentOrMagnetStream(stream)),
        ),
    [failedStreamKeys, streams, tvMode],
  );

  const captureTvResumeTime = useCallback(() => {
    const video = videoRef.current;
    if (video && video.readyState >= 1 && Number.isFinite(video.currentTime)) {
      return Math.max(0, video.currentTime);
    }
    return Math.max(0, currentTime);
  }, [currentTime]);

  const handleTvSelectMirror = (option: ProviderMirrorOption | null) => {
    if (option && isMirrorUnavailable(option)) return;
    if ((option?.id ?? null) === (tvSelectedMirrorId ?? null)) {
      closeTvPanel();
      return;
    }
    const resumeTime = captureTvResumeTime();
    closeTvPanel();
    tvOnSelectMirror?.(option, resumeTime);
  };

  const handleSourcePanelKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (tvPanel !== "sources") return;
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault();
      event.stopPropagation();
      return;
    }
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    const options = Array.from(
      event.currentTarget.querySelectorAll<HTMLElement>(
        "[data-tv-source-option='true']:not([disabled])",
      ),
    );
    event.preventDefault();
    event.stopPropagation();
    if (options.length === 0) return;
    const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const currentIndex = active ? options.indexOf(active) : -1;
    const delta = event.key === "ArrowDown" ? 1 : -1;
    const nextIndex =
      currentIndex === -1
        ? delta > 0
          ? 0
          : options.length - 1
        : Math.min(options.length - 1, Math.max(0, currentIndex + delta));
    const target = options[nextIndex];
    if (target && target !== active) {
      focusTvElement(target);
    }
  };

  // Renderizado duas vezes no JSX (mobile na linha dos seletores, desktop na
  // linha principal); apenas uma cópia fica visível em cada breakpoint.
  const fullscreenButton = (
    <button
      type="button"
      onClick={toggleFullscreen}
      aria-label={isFullscreen ? "Sair da tela cheia" : "Tela cheia"}
      title={isFullscreen ? "Sair da tela cheia (F)" : "Tela cheia (F)"}
      className="flex h-11 w-11 shrink-0 items-center justify-center rounded-sm text-white/75 transition hover:bg-[#1E1E1E] hover:text-white"
    >
      {isFullscreen ? (
        <Minimize size={19} aria-hidden="true" />
      ) : (
        <Maximize size={19} aria-hidden="true" />
      )}
    </button>
  );

  const pipActive = isPictureInPicture || isAndroidPipActive;
  const showPipButton =
    !isNonDirectSource &&
    Boolean(source) &&
    !error &&
    (androidPipAvailable || (pipSupported && isVideoReady));
  const pipButton = showPipButton && !tvMode ? (
    <button
      type="button"
      onClick={() => {
        void togglePictureInPicture();
      }}
      aria-label={pipActive ? "Sair do Picture-in-Picture" : "Picture-in-Picture"}
      title={pipActive ? "Sair do Picture-in-Picture" : "Picture-in-Picture"}
      aria-pressed={pipActive}
      className={cn(
        "flex h-11 w-11 shrink-0 items-center justify-center rounded-sm transition hover:bg-[#1E1E1E] hover:text-white",
        pipActive ? "bg-white/10 text-white" : "text-white/75",
      )}
    >
      <PictureInPicture2 size={19} aria-hidden="true" />
    </button>
  ) : null;

  return (
    <div
      ref={containerRef}
      tabIndex={0}
      onKeyDown={handleKeyDown}
      onMouseMove={registerUserActivity}
      onPointerDown={registerUserActivity}
      onClick={registerUserActivity}
      aria-label={playerLabel}
      className={cn(
        "player-shell select-none overflow-hidden outline-none",
        !tvMode && "shadow-card",
        controlsInactive && !isAndroidPipActive && "cursor-none [&_*]:cursor-none",
        isAndroidPipActive
          ? "mythra-pip-mode fixed inset-0 z-[9999] flex h-screen max-h-none w-screen max-w-none flex-col rounded-none border-0 bg-black"
          : isFullscreen
            ? cssFallbackFullscreen
              ? "player-shell-fullscreen fixed inset-0 z-50 flex h-screen max-h-none w-screen max-w-none flex-col rounded-none border-0 bg-black"
              : "player-shell-fullscreen fixed inset-0 z-[9999] flex h-screen max-h-none w-screen max-w-none flex-col rounded-none border-0 bg-black"
            : tvMode
              ? "tv-player-shell flex h-screen w-screen max-w-none flex-col rounded-none border-0 bg-black"
              : "rounded-md border border-white/80 bg-[#0D0D0D]",
      )}
    >
      {/* Superfície de vídeo */}
      <div
        className={cn(
          "player-surface relative w-full overflow-hidden bg-black",
          isAndroidPipActive || isFullscreen || tvMode ? "min-h-0 flex-1" : "aspect-video",
        )}
      >
        {isEmbedSource && source ? (
          <EmbedPlayerSurface
            source={source}
            onSwitch={handleSelectNextSource}
            canSwitch={streams.length > 1}
            onClose={onExit}
          />
        ) : isMagnetSource && source ? (
          <MagnetSourceCard source={source} />
        ) : (
          <>
        <video
          ref={videoRef}
          className="h-full w-full bg-black object-contain"
          playsInline
          preload="metadata"
          onClick={handleVideoSurfaceClick}
          onLoadedMetadata={handleLoadedMetadata}
          onDurationChange={handleDurationChange}
          onCanPlay={() => {
            setIsLoading(false);
            setIsVideoReady(true);
          }}
          onSeeked={() => setIsLoading(false)}
          onWaiting={() => setIsLoading(true)}
          onPlaying={() => {
            hasPlayedRef.current = true;
            setIsPlaying(true);
            setIsLoading(false);
          }}
          onPlay={() => {
            hasPlayedRef.current = true;
            setIsPlaying(true);
            syncAndroidVideoPlaying(true);
          }}
          onPause={() => {
            setIsPlaying(false);
            syncAndroidVideoPlaying(false);
          }}
          onTimeUpdate={handleTimeUpdate}
          onEnded={handleEnded}
          onVolumeChange={(event) => {
            const element = event.currentTarget;
            setIsMuted(element.muted);
            if (element.volume > 0) {
              setVolume(element.volume);
            }
          }}
        >
          {readySubtitleTracks.map((track) => (
            <track
              key={track.key}
              data-key={track.key}
              kind="subtitles"
              src={track.src}
              srcLang={track.lang}
              label={track.label}
              default={track.key === selectedSubtitleKey}
            />
          ))}
        </video>

        {hasSource && !error && (
          <div
            className={cn(
              "pointer-events-none absolute left-3 top-3 flex items-center gap-1.5 rounded-sm border border-white/80 bg-[#111111] px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white/85 transition-opacity duration-300",
              controlsInactive ? "opacity-0" : "opacity-100",
            )}
          >
            <span
              className={cn(
 "h-1.5 w-1.5 rounded-full",
                isLoading ? "animate-pulse bg-white" : isPlaying ? "bg-white" : "bg-white/70",
              )}
              aria-hidden="true"
            />
            {source ? streamOptionLabel(source) : ""}
          </div>
        )}

        {!hasSource && (
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 px-6 text-center">
            <span className="flex h-14 w-14 items-center justify-center rounded-md border border-white/80 bg-[#181818] text-white/65">
              <Clapperboard size={26} aria-hidden="true" />
            </span>
            <p className="max-w-sm text-sm font-medium text-white/75">
              Nenhuma fonte de vídeo disponível para este episódio.
            </p>
          </div>
        )}

        {hasSource && !error && isLoading && (
          <div className="pointer-events-none absolute inset-0 z-20 flex items-center justify-center bg-[#050505]">
            <MediaLoadingIndicator compact message={playerLoadingMessage} />
          </div>
        )}

        {hasSource && !error && !isLoading && !isPlaying && !tvMode && (
          <button
            type="button"
            onClick={handleCenterPlay}
            aria-label="Reproduzir vídeo"
            className={cn(
              "absolute left-1/2 top-1/2 flex h-16 w-16 -translate-x-1/2 -translate-y-1/2 items-center justify-center rounded-sm bg-white text-black shadow-glow transition duration-300 hover:scale-105 hover:bg-white/90 sm:h-[4.5rem] sm:w-[4.5rem]",
              controlsInactive ? "pointer-events-none opacity-0" : "opacity-100",
            )}
          >
            <Play size={28} fill="currentColor" className="ml-1" aria-hidden="true" />
          </button>
        )}

        {error && (
          <div
            role="alert"
            className="absolute inset-0 flex flex-col items-center justify-center gap-2.5 overflow-y-auto bg-[#050505] px-4 py-4 text-center sm:gap-3 sm:px-6"
          >
            <span className="hidden h-11 w-11 items-center justify-center rounded-sm border border-white/80 bg-[#222222] text-white sm:flex">
              <TriangleAlert size={22} aria-hidden="true" />
            </span>
            <p className="max-w-lg text-xs font-medium leading-relaxed text-white sm:text-sm">
              {error}
            </p>
            <div className="flex flex-wrap items-center justify-center gap-2">
              <button
                type="button"
                onClick={handleRetry}
                className="inline-flex min-h-11 items-center gap-2 rounded-sm bg-white px-4 text-xs font-semibold text-black transition hover:bg-white/90"
              >
                <RefreshCw size={14} aria-hidden="true" />
                Tentar novamente
              </button>
              {streams.map((stream, index) =>
                index === safeIndex ? null : (
                  <button
                    key={`${index}-${stream.url}`}
                    type="button"
                    onClick={() => handleSelectSource(index)}
                    className="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-white/80 bg-[#1C1C1C] px-4 text-xs font-semibold text-white transition hover:border-white hover:bg-[#222222]"
                  >
                    Usar {streamOptionLabel(stream)}
                  </button>
                ),
              )}
            </div>
            {streams.length <= 1 && (
              <p className="text-[11px] text-white/65">
                Só há uma fonte para este episódio no momento.
              </p>
            )}
          </div>
        )}
          </>
        )}
      </div>

      {!tvMode && hasSource && isNonDirectSource && source && (
        <div className="player-controls border-t border-white/40 bg-[#0D0D0D] px-3 py-2.5 sm:px-4 sm:py-3">
          <div className="flex items-center gap-2">
            <SlidersHorizontal size={15} className="shrink-0 text-white/65" aria-hidden="true" />
            <span className="shrink-0 text-[10px] font-semibold uppercase tracking-wider text-white/65">
              {streamKindLabel(source)}
            </span>
            <select
              value={safeIndex}
              onChange={(event) => handleSelectSource(Number(event.target.value))}
              disabled={streams.length <= 1}
              aria-label="Fonte e qualidade"
              title="Selecionar fonte/qualidade"
              className="h-11 min-w-0 flex-1 rounded-sm border border-white/80 bg-[#0D0D0D] px-2 text-xs font-medium text-white/85 outline-none transition hover:border-white focus:border-white disabled:cursor-default disabled:opacity-70"
            >
              {streams.map((stream, index) => (
                <option key={`${index}-${stream.url}`} value={index}>
                  {streamOptionLabel(stream)}
                </option>
              ))}
            </select>
          </div>
        </div>
      )}

      {/* Deck de controles (fora da imagem, sempre acessível em touch) */}
      {!tvMode && hasSource && !isNonDirectSource && (
        <div
          className={cn(
            "player-controls border-t border-white/40 bg-[#0D0D0D] px-3 py-2.5 transition-opacity duration-300 sm:px-4 sm:py-3",
            controlsInactive && "pointer-events-none opacity-0",
          )}
        >
          <div className="flex items-center gap-2">
            <input
              type="range"
              className="mythra-range min-w-0 flex-1"
              min={0}
              max={duration > 0 ? duration : 0}
              step={0.1}
              value={duration > 0 ? clamp(currentTime, 0, duration) : 0}
              onChange={(event) => seekTo(Number(event.target.value))}
              disabled={duration <= 0 || Boolean(error)}
              aria-label="Progresso do vídeo"
              aria-valuetext={`${formatClock(currentTime)} de ${formatClock(duration)}`}
              style={rangeStyle(seekPercent)}
            />
          </div>

          <div className="mt-1.5 flex flex-wrap items-center gap-x-1.5 gap-y-2 sm:gap-x-2">
            <div className="flex items-center gap-1 sm:gap-1.5">
              <button
                type="button"
                onClick={togglePlay}
                disabled={Boolean(error)}
                aria-label={isPlaying ? "Pausar" : "Reproduzir"}
                title={isPlaying ? "Pausar (Espaço)" : "Reproduzir (Espaço)"}
                className="flex h-11 w-11 items-center justify-center rounded-sm bg-white text-black shadow-glow-sm transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-40"
              >
                {isPlaying ? (
                  <Pause size={18} fill="currentColor" aria-hidden="true" />
                ) : (
                  <Play size={18} fill="currentColor" className="ml-0.5" aria-hidden="true" />
                )}
              </button>

              <button
                type="button"
                onClick={() => skipBy(-10)}
                disabled={Boolean(error)}
                aria-label="Voltar 10 segundos"
                title="Voltar 10s (←)"
                className="flex min-h-11 min-w-11 items-center justify-center gap-1 rounded-sm px-2 text-white/75 transition hover:bg-[#1E1E1E] hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
              >
                <RotateCcw size={17} aria-hidden="true" />
                <span className="text-[10px] font-bold tabular-nums">10</span>
              </button>

              <button
                type="button"
                onClick={() => skipBy(10)}
                disabled={Boolean(error)}
                aria-label="Avançar 10 segundos"
                title="Avançar 10s (→)"
                className="flex min-h-11 min-w-11 items-center justify-center gap-1 rounded-sm px-2 text-white/75 transition hover:bg-[#1E1E1E] hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
              >
                <RotateCw size={17} aria-hidden="true" />
                <span className="text-[10px] font-bold tabular-nums">10</span>
              </button>

              <button
                type="button"
                onClick={toggleMute}
                disabled={Boolean(error)}
                aria-label={isMuted || volume === 0 ? "Ativar som" : "Silenciar"}
                title={isMuted || volume === 0 ? "Ativar som (M)" : "Silenciar (M)"}
                className="flex h-11 w-11 items-center justify-center rounded-sm text-white/75 transition hover:bg-[#1E1E1E] hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
              >
                {isMuted || volume === 0 ? (
                  <VolumeX size={19} aria-hidden="true" />
                ) : (
                  <Volume2 size={19} aria-hidden="true" />
                )}
              </button>

              <div className="hidden items-center gap-2 lg:flex">
                <input
                  type="range"
                  className="mythra-range w-20"
                  min={0}
                  max={1}
                  step={0.05}
                  value={effectiveVolume}
                  onChange={(event) => handleVolumeChange(Number(event.target.value))}
                  disabled={Boolean(error)}
                  aria-label="Volume"
                  style={rangeStyle(effectiveVolume * 100)}
                />
              </div>
            </div>

            <span className="ml-1 whitespace-nowrap text-[11px] font-medium tabular-nums text-white/75">
              {formatClock(currentTime)}{" "}
              <span className="text-white/50">/ {formatClock(duration)}</span>
            </span>

            {/* Mobile: seletores + tela cheia em uma linha própria. Desktop:
                os seletores entram na linha principal, alinhados à direita. */}
            <div className="order-4 flex w-full min-w-0 items-center gap-2 md:order-none md:ml-auto md:w-auto">
              <div className="flex min-w-0 flex-1 items-center gap-2 md:flex-none">
                <label className="flex min-w-0 flex-1 items-center gap-1.5 md:flex-none">
                  <SlidersHorizontal
                    size={15}
                    className="shrink-0 text-white/65"
                    aria-hidden="true"
                  />
                  <span className="sr-only">Fonte / qualidade</span>
                  <select
                    value={safeIndex}
                    onChange={(event) => handleSelectSource(Number(event.target.value))}
                    disabled={streams.length <= 1}
                    aria-label="Fonte e qualidade"
                    title="Selecionar fonte/qualidade"
                    className="h-11 w-full min-w-0 rounded-sm border border-white/80 bg-[#0D0D0D] px-2 text-xs font-medium text-white/85 outline-none transition hover:border-white focus:border-white disabled:cursor-default disabled:opacity-70 md:w-36"
                  >
                    {streams.map((stream, index) => (
                      <option key={`${index}-${stream.url}`} value={index}>
                        {streamOptionLabel(stream)}
                      </option>
                    ))}
                  </select>
                </label>

                <label className="flex min-w-0 flex-1 items-center gap-1.5 md:flex-none">
                  <Captions size={15} className="shrink-0 text-white/65" aria-hidden="true" />
                  <span className="sr-only">Legendas</span>
                  <select
                    value={selectedSubtitleKey}
                    onChange={(event) => selectSubtitle(event.target.value)}
                    disabled={Boolean(error) || subtitleTracks.length === 0}
                    aria-label="Legendas"
                    title="Selecionar legenda"
                    className="h-11 w-full min-w-0 rounded-sm border border-white/80 bg-[#0D0D0D] px-2 text-xs font-medium text-white/85 outline-none transition hover:border-white focus:border-white disabled:cursor-default disabled:opacity-60 md:w-36"
                  >
                    <option value="">
                      {subtitleTracks.length === 0 ? "Nenhuma" : "Desativada"}
                    </option>
                    {subtitleGroups.map((group) => (
                      <optgroup key={group.lang || "und"} label={group.label}>
                        {group.tracks.map((track) => (
                          <option
                            key={track.key}
                            value={track.key}
                            disabled={track.status === "error"}
                          >
                            {track.label}
                            {track.status === "loading"
                              ? " (carregando…)"
                              : track.status === "error"
                                ? " (indisponível)"
                                : ""}
                          </option>
                        ))}
                      </optgroup>
                    ))}
                  </select>
                </label>
              </div>
              <div className="flex shrink-0 items-center gap-0.5 md:hidden">
                {pipButton}
                {fullscreenButton}
              </div>
            </div>

            <div className="hidden shrink-0 items-center gap-0.5 md:flex">
              {pipButton}
              {fullscreenButton}
            </div>
          </div>

          {fullscreenNotice && (
            <div
              role="alert"
              className="pointer-events-auto absolute inset-x-3 top-3 z-40 flex items-center justify-between gap-2 rounded-lg border border-white/60 bg-[#141414] px-3 py-2 text-[11px] text-white/90"
            >
              <span>{fullscreenNotice}</span>
              <button
                type="button"
                onClick={() => setFullscreenNotice(null)}
                className="rounded-full border border-white/60 px-2 py-1 text-[10px] font-semibold"
              >
                Fechar
              </button>
            </div>
          )}
          {subtitleNotice && (
            <p className="mt-2 text-[11px] leading-snug text-white/90" role="status">
              {subtitleNotice}
            </p>
          )}

          <p className="mt-2 hidden text-[10px] text-white/50 lg:block">
            Atalhos: Espaço/K play · ←/→ 10s · M mudo · F tela cheia · C legendas
          </p>
        </div>
      )}

      {/* OSD do player no Modo TV (tela cheia, sem scroll de página). */}
      {tvMode && hasSource && !isNonDirectSource && !error && (
        <>
          {tvOsdOpen && (
            <div
              data-tv-osd="true"
              className="tv-player-osd player-controls absolute inset-0 z-40 flex flex-col justify-between p-5 sm:p-8"
            >
              <div className="min-w-0">
                <h2 className="max-w-[80vw] truncate text-xl font-bold tracking-tight text-white sm:text-2xl">
                  {title}
                </h2>
                {tvEpisodeLabel && (
                  <p className="mt-1 text-sm font-medium text-white/60">{tvEpisodeLabel}</p>
                )}
              </div>

              <div className="flex items-center justify-center gap-6 sm:gap-8">
                <button
                  type="button"
                  data-focusable="true"
                  onClick={() => {
                    skipBy(-10);
                    showTvSeekHint("-10s");
                    showTvOsd();
                  }}
                  aria-label="Voltar 10 segundos"
                  className="flex h-14 min-w-14 flex-col items-center justify-center gap-0.5 rounded-full border border-white/50 bg-black px-2 text-[10px] font-bold text-white hover:border-white focus:outline-none"
                >
                  <RotateCcw size={17} aria-hidden="true" />
                  -10s
                </button>
                <button
                  type="button"
                  data-focusable="true"
                  onClick={() => {
                    togglePlay();
                    showTvOsd();
                  }}
                  aria-label={isPlaying ? "Pausar" : "Reproduzir"}
                  className="flex h-16 w-16 items-center justify-center rounded-full bg-white text-black hover:bg-white/90 focus:outline-none"
                >
                  {isPlaying ? (
                    <Pause size={26} fill="currentColor" aria-hidden="true" />
                  ) : (
                    <Play size={26} fill="currentColor" className="ml-1" aria-hidden="true" />
                  )}
                </button>
                <button
                  type="button"
                  data-focusable="true"
                  onClick={() => {
                    skipBy(10);
                    showTvSeekHint("+10s");
                    showTvOsd();
                  }}
                  aria-label="Avançar 10 segundos"
                  className="flex h-14 min-w-14 flex-col items-center justify-center gap-0.5 rounded-full border border-white/50 bg-black px-2 text-[10px] font-bold text-white hover:border-white focus:outline-none"
                >
                  <RotateCw size={17} aria-hidden="true" />
                  +10s
                </button>
              </div>

              <div className="space-y-4">
                <div className="space-y-1.5">
                  <div className="h-1.5 w-full overflow-hidden rounded-full bg-white/25">
                    <div
                      className="h-full rounded-full bg-white"
                      style={{ width: `${seekPercent}%` }}
                    />
                  </div>
                  <div className="flex items-center justify-between text-[11px] font-medium tabular-nums text-white/75">
                    <span>{formatClock(currentTime)}</span>
                    <span>{formatClock(duration)}</span>
                  </div>
                </div>

                <div className="flex flex-wrap items-center gap-2.5">
                  <button
                    type="button"
                    data-focusable="true"
                    data-tv-osd-action="sources"
                    onClick={() => {
                      setTvPanel("sources");
                      showTvOsd();
                    }}
                    className="inline-flex min-h-11 max-w-[min(44vw,26rem)] items-center gap-2 rounded-full border border-white/50 bg-black px-4 text-xs font-semibold text-white hover:border-white focus:outline-none"
                  >
                    <Server size={15} className="shrink-0" aria-hidden="true" />
                    <span className="truncate">Fonte: {activeSourceShortLabel}</span>
                  </button>
                  <button
                    type="button"
                    data-focusable="true"
                    data-tv-osd-action="audio"
                    onClick={() => {
                      setTvPanel("audio");
                      showTvOsd();
                    }}
                    className="inline-flex min-h-11 items-center gap-2 rounded-full border border-white/50 bg-black px-4 text-xs font-semibold text-white hover:border-white focus:outline-none"
                  >
                    <Captions size={15} aria-hidden="true" />
                    Áudio / Legenda
                  </button>
                  {tvEpisodes && tvEpisodes.length > 0 && (
                    <button
                      type="button"
                      data-focusable="true"
                      data-tv-osd-action="episodes"
                      onClick={() => {
                        setTvPanel("episodes");
                        showTvOsd();
                      }}
                      className="inline-flex min-h-11 items-center gap-2 rounded-full border border-white/50 bg-black px-4 text-xs font-semibold text-white hover:border-white focus:outline-none"
                    >
                      <List size={15} aria-hidden="true" />
                      Episódios
                    </button>
                  )}
                  {tvNextUnitId && tvOnNextUnit && (
                    <button
                      type="button"
                      data-focusable="true"
                      data-tv-osd-action="next"
                      onClick={() => {
                        tvOnNextUnit();
                      }}
                      className="inline-flex min-h-11 items-center gap-2 rounded-full bg-white px-4 text-xs font-bold text-black hover:bg-white/90 focus:outline-none"
                    >
                      <SkipForward size={15} aria-hidden="true" />
                      Próximo Episódio
                    </button>
                  )}
                </div>
              </div>
            </div>
          )}

          {tvPanel && (
            <div
              data-tv-osd-panel="true"
              data-tv-overlay="true"
              role="dialog"
              aria-modal="true"
              aria-label={tvPanelTitle}
              onKeyDown={tvPanel === "sources" ? handleSourcePanelKeyDown : undefined}
              className="tv-player-panel player-controls absolute inset-y-0 right-0 z-50 flex w-[min(430px,90vw)] flex-col border-l border-white/20 p-5"
            >
              <div className="flex items-center justify-between gap-3 border-b border-white/15 pb-3">
                <h3 className="text-base font-bold uppercase tracking-wide text-white">
                  {tvPanelTitle}
                </h3>
                <button
                  type="button"
                  data-focusable="true"
                  data-tv-overlay-close="true"
                  onClick={closeTvPanel}
                  aria-label="Fechar painel"
                  className="flex h-10 w-10 items-center justify-center rounded-full border border-white/40 bg-black text-white hover:border-white focus:outline-none"
                >
                  <X size={17} aria-hidden="true" />
                </button>
              </div>

              {tvPanel === "sources" && (
                <div className="no-scrollbar mt-4 flex-1 space-y-4 overflow-y-auto pr-1">
                  {tvAvailableMirrors.length === 0 &&
                    tvAvailableStreams.length === 0 &&
                    tvUnavailableMirrors.length === 0 &&
                    tvUnavailableStreams.length === 0 && (
                      <p className="px-1 text-xs text-white/50">
                        Nenhuma fonte disponível para este conteúdo.
                      </p>
                    )}

                  {(tvAvailableMirrors.length > 0 || (tvSelectedMirrorId && tvOnSelectMirror)) && (
                    <div className="space-y-2">
                      <p className="text-[10px] font-semibold uppercase tracking-[0.16em] text-white/45">
                        Provedor / Espelho
                      </p>
                      {tvSelectedMirrorId && tvOnSelectMirror && (
                        <button
                          type="button"
                          data-focusable="true"
                          data-tv-source-option="true"
                          data-tv-panel-focus="true"
                          onClick={() => handleTvSelectMirror(null)}
                          className="flex w-full items-center justify-between gap-3 rounded-xl border border-white/35 bg-black px-4 py-3 text-left text-white/80 hover:border-white hover:text-white focus:outline-none"
                        >
                          <span className="min-w-0">
                            <span className="block truncate text-sm font-semibold">Automático</span>
                            <span className="mt-0.5 block text-[10px] opacity-60">
                              Todos os espelhos do provedor
                            </span>
                          </span>
                        </button>
                      )}
                      {tvAvailableMirrors.map((option) => {
                        const selected =
                          tvSelectedMirrorId === option.id ||
                          (option.providerId != null && tvSelectedMirrorId === option.providerId);
                        const tags = mirrorTags(option);
                        const formatTag = mirrorFormatTag(option);
                        const badgeClass = selected
                          ? "rounded border border-black/30 px-1.5 py-0.5 text-[9px] font-bold uppercase leading-none text-black/75"
                          : "rounded border border-white/30 px-1.5 py-0.5 text-[9px] font-bold uppercase leading-none text-white/70";
                        return (
                          <button
                            key={`${option.pluginId}:${option.id}`}
                            type="button"
                            data-focusable="true"
                            data-tv-source-option="true"
                            data-tv-panel-focus="true"
                            data-tv-panel-selected={selected ? "true" : undefined}
                            onClick={() => handleTvSelectMirror(option)}
                            className={cn(
                              "flex w-full items-center justify-between gap-3 rounded-xl border px-4 py-3 text-left focus:outline-none",
                              selected
                                ? "border-white bg-white text-black"
                                : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                            )}
                          >
                            <span className="min-w-0 flex-1">
                              <span className="block truncate text-sm font-semibold">
                                {option.label}
                              </span>
                              <span className="mt-1 flex flex-wrap items-center gap-1.5">
                                {option.pluginName && option.pluginName !== option.label && (
                                  <span className="max-w-full truncate text-[10px] opacity-60">
                                    {option.pluginName}
                                  </span>
                                )}
                                {formatTag && <span className={badgeClass}>{formatTag}</span>}
                                {tags.map((tag) => (
                                  <span key={tag} className={badgeClass}>
                                    {tag}
                                  </span>
                                ))}
                              </span>
                            </span>
                            {selected && (
                              <span className="flex shrink-0 items-center gap-1 text-[10px] font-bold uppercase">
                                <Check size={13} aria-hidden="true" />
                                Ativo
                              </span>
                            )}
                          </button>
                        );
                      })}
                    </div>
                  )}

                  {tvAvailableStreams.length > 0 && (
                    <div className="space-y-2">
                      <p className="text-[10px] font-semibold uppercase tracking-[0.16em] text-white/45">
                        Fonte / Qualidade
                      </p>
                      {tvAvailableStreams.map(({ stream, index }) => {
                        const selected = index === safeIndex;
                        const qualityTag = streamQualityTag(stream);
                        const tags = [
                          ...(qualityTag && qualityTag !== stream.quality.trim().toUpperCase()
                            ? [qualityTag]
                            : []),
                          ...streamAudioTags(stream),
                        ];
                        const badgeClass = selected
                          ? "rounded border border-black/30 px-1.5 py-0.5 text-[9px] font-bold uppercase leading-none text-black/75"
                          : "rounded border border-white/30 px-1.5 py-0.5 text-[9px] font-bold uppercase leading-none text-white/70";
                        return (
                          <button
                            key={`${index}-${stream.url}`}
                            type="button"
                            data-focusable="true"
                            data-tv-source-option="true"
                            data-tv-panel-focus="true"
                            data-tv-panel-selected={selected ? "true" : undefined}
                            onClick={() => {
                              handleSelectSource(index);
                              closeTvPanel();
                            }}
                            className={cn(
                              "flex w-full items-center justify-between gap-3 rounded-xl border px-4 py-3 text-left focus:outline-none",
                              selected
                                ? "border-white bg-white text-black"
                                : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                            )}
                          >
                            <span className="min-w-0 flex-1">
                              <span className="block truncate text-sm font-semibold">
                                {stream.quality.trim() || `Fonte ${index + 1}`}
                              </span>
                              <span className="mt-1 flex flex-wrap items-center gap-1.5">
                                <span className={badgeClass}>{streamKindLabel(stream)}</span>
                                {tags.map((tag, tagIndex) => (
                                  <span key={`${tag}-${tagIndex}`} className={badgeClass}>
                                    {tag}
                                  </span>
                                ))}
                              </span>
                            </span>
                            {selected && (
                              <span className="flex shrink-0 items-center gap-1 text-[10px] font-bold uppercase">
                                <Check size={13} aria-hidden="true" />
                                Ativo
                              </span>
                            )}
                          </button>
                        );
                      })}
                    </div>
                  )}

                  {(tvUnavailableMirrors.length > 0 || tvUnavailableStreams.length > 0) && (
                    <div className="space-y-2">
                      <p className="text-[10px] font-semibold uppercase tracking-[0.16em] text-white/45">
                        Indisponíveis
                      </p>
                      {tvUnavailableMirrors.map((option) => (
                        <button
                          key={`off-${option.pluginId}:${option.id}`}
                          type="button"
                          disabled
                          aria-disabled="true"
                          data-focusable="true"
                          data-tv-source-option="true"
                          className="flex w-full items-center justify-between gap-3 rounded-xl border border-white/20 bg-black px-4 py-3 text-left text-white/45 focus:outline-none disabled:cursor-not-allowed disabled:opacity-60"
                        >
                          <span className="min-w-0 flex-1">
                            <span className="block truncate text-sm font-semibold">
                              {option.label}
                            </span>
                            <span className="mt-1 block truncate text-[10px] opacity-70">
                              {option.pluginName}
                              {option.note ? ` · ${option.note}` : ""}
                            </span>
                          </span>
                          <span className="shrink-0 rounded border border-white/30 px-1.5 py-0.5 text-[9px] font-bold uppercase leading-none">
                            Falha
                          </span>
                        </button>
                      ))}
                      {tvUnavailableStreams.map(({ stream, index }) => (
                        <button
                          key={`off-${index}-${stream.url}`}
                          type="button"
                          disabled
                          aria-disabled="true"
                          data-focusable="true"
                          data-tv-source-option="true"
                          className="flex w-full items-center justify-between gap-3 rounded-xl border border-white/20 bg-black px-4 py-3 text-left text-white/45 focus:outline-none disabled:cursor-not-allowed disabled:opacity-60"
                        >
                          <span className="min-w-0 flex-1">
                            <span className="block truncate text-sm font-semibold">
                              {stream.quality.trim() || `Fonte ${index + 1}`}
                            </span>
                            <span className="mt-0.5 block text-[10px] opacity-70">
                              {streamKindLabel(stream)}
                            </span>
                          </span>
                          <span className="shrink-0 rounded border border-white/30 px-1.5 py-0.5 text-[9px] font-bold uppercase leading-none">
                            Falha
                          </span>
                        </button>
                      ))}
                    </div>
                  )}
                </div>
              )}

              {tvPanel === "audio" && (
                <div className="no-scrollbar mt-4 flex-1 space-y-2 overflow-y-auto pr-1">
                  <p className="text-[10px] font-semibold uppercase tracking-[0.16em] text-white/45">
                    Áudio
                  </p>
                  {tvAudioOptions.map((option) => {
                    const selected = option.index === safeIndex;
                    return (
                      <button
                        key={option.label}
                        type="button"
                        data-focusable="true"
                        data-tv-panel-focus="true"
                        data-tv-panel-selected={selected ? "true" : undefined}
                        onClick={() => {
                          handleSelectSource(option.index);
                          closeTvPanel();
                        }}
                        className={cn(
                          "flex w-full items-center rounded-xl border px-4 py-3 text-left text-sm font-medium focus:outline-none",
                          selected
                            ? "border-white bg-white text-black"
                            : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                        )}
                      >
                        {option.label}
                      </button>
                    );
                  })}

                  <p className="mt-5 text-[10px] font-semibold uppercase tracking-[0.16em] text-white/45">
                    Legendas
                  </p>
                  <button
                    type="button"
                    data-focusable="true"
                    data-tv-panel-focus="true"
                    data-tv-panel-selected={!selectedSubtitleKey ? "true" : undefined}
                    onClick={() => {
                      selectSubtitle("");
                      closeTvPanel();
                    }}
                    className={cn(
                      "flex w-full items-center rounded-xl border px-4 py-3 text-left text-sm font-medium focus:outline-none",
                      !selectedSubtitleKey
                        ? "border-white bg-white text-black"
                        : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                    )}
                  >
                    Desativada
                  </button>
                  {subtitleTracks.length === 0 ? (
                    <p className="px-1 text-xs text-white/45">
                      Nenhuma legenda disponível para esta fonte.
                    </p>
                  ) : (
                    subtitleTracks.map((track) => {
                      const selected = selectedSubtitleKey === track.key;
                      return (
                        <button
                          key={track.key}
                          type="button"
                          data-focusable="true"
                          data-tv-panel-focus="true"
                          data-tv-panel-selected={selected ? "true" : undefined}
                          disabled={track.status === "error"}
                          onClick={() => {
                            selectSubtitle(track.key);
                            closeTvPanel();
                          }}
                          className={cn(
                            "flex w-full items-center justify-between gap-3 rounded-xl border px-4 py-3 text-left text-sm font-medium focus:outline-none disabled:cursor-not-allowed disabled:opacity-45",
                            selected
                              ? "border-white bg-white text-black"
                              : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                          )}
                        >
                          <span className="min-w-0 truncate">{track.label}</span>
                          <span className="shrink-0 text-[10px] uppercase text-current opacity-60">
                            {track.status === "loading"
                              ? "Carregando"
                              : track.lang.toUpperCase()}
                          </span>
                        </button>
                      );
                    })
                  )}
                </div>
              )}

              {tvPanel === "episodes" && (
                <div className="no-scrollbar mt-4 flex-1 space-y-2 overflow-y-auto pr-1">
                  {(tvEpisodes ?? []).map((unit) => {
                    const selected = unit.id === tvSelectedUnitId;
                    const numberLabel = Number.isInteger(unit.number)
                      ? String(unit.number)
                      : unit.number.toFixed(1);
                    const label = unit.season ? `T${unit.season} • E${numberLabel}` : `E${numberLabel}`;
                    return (
                      <button
                        key={unit.id}
                        type="button"
                        data-focusable="true"
                        data-tv-panel-focus="true"
                        data-tv-panel-selected={selected ? "true" : undefined}
                        onClick={() => {
                          tvOnSelectUnit?.(unit.id);
                          setTvPanel(null);
                        }}
                        className={cn(
                          "flex w-full items-center justify-between gap-3 rounded-xl border px-4 py-3 text-left text-sm font-medium focus:outline-none",
                          selected
                            ? "border-white bg-white text-black"
                            : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                        )}
                      >
                        <span className="shrink-0 font-bold tabular-nums">{label}</span>
                        <span className="min-w-0 truncate text-xs opacity-70">
                          {unit.title.trim() || label}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {!tvOsdOpen && tvSeekHint && (
            <div className="pointer-events-none absolute inset-x-0 bottom-10 z-30 flex flex-col items-center gap-3 px-8">
              <div className="rounded-full border border-white/40 bg-black/80 px-4 py-2 text-sm font-bold tabular-nums text-white">
                {tvSeekHint}
              </div>
              <div className="h-1 w-full max-w-[70vw] overflow-hidden rounded-full bg-white/25">
                <div
                  className="h-full rounded-full bg-white"
                  style={{ width: `${seekPercent}%` }}
                />
              </div>
              <div className="flex w-full max-w-[70vw] items-center justify-between text-[11px] font-medium tabular-nums text-white/70">
                <span>{formatClock(currentTime)}</span>
                <span>{formatClock(duration)}</span>
              </div>
            </div>
          )}
        </>
      )}
    </div>
  );
}
