import { useCallback, useEffect, useRef, useState } from "react";
import type { CSSProperties, KeyboardEvent } from "react";
import Hls from "hls.js";
import type { ErrorData } from "hls.js";
import {
  Captions,
  Clapperboard,
  LoaderCircle,
  Maximize,
  Minimize,
  Pause,
  Play,
  RefreshCw,
  RotateCcw,
  RotateCw,
  SlidersHorizontal,
  TriangleAlert,
  Volume2,
  VolumeX,
} from "lucide-react";

import { buildProxyUrl } from "../api/client";
import { cn } from "../lib/cn";
import {
  clamp,
  formatClock,
  streamKindLabel,
  streamKindOf,
  streamOptionLabel,
} from "../lib/format";
import { srtToVtt } from "../lib/subtitles";
import type { StreamSource, SubtitleTrack } from "../types/mythra";
import EmbedPlayerSurface from "./EmbedPlayerSurface";
import MagnetSourceCard from "./MagnetSourceCard";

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

function subtitleKey(index: number, track: SubtitleTrack): string {
  return `${index}:${track.lang}:${track.label}`;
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
}: VideoPlayerProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const videoRef = useRef<HTMLVideoElement>(null);
  const hlsRef = useRef<Hls | null>(null);
  const pendingSeekRef = useRef<number>(Number.isFinite(initialTime) ? Math.max(0, initialTime) : 0);
  const resumeOnLoadRef = useRef<boolean>(autoPlay);
  const hasPlayedRef = useRef(false);
  const onProgressRef = useRef(onProgress);

  const [activeIndex, setActiveIndex] = useState(0);
  const [isPlaying, setIsPlaying] = useState(false);
  const [isLoading, setIsLoading] = useState(false);
  const [currentTime, setCurrentTime] = useState(pendingSeekRef.current);
  const [duration, setDuration] = useState(0);
  const [volume, setVolume] = useState(1);
  const [isMuted, setIsMuted] = useState(false);
  const [isFullscreen, setIsFullscreen] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [retryToken, setRetryToken] = useState(0);
  const [subtitleTracks, setSubtitleTracks] = useState<SubtitleState[]>([]);
  const [selectedSubtitleKey, setSelectedSubtitleKey] = useState("");
  const [subtitleNotice, setSubtitleNotice] = useState<string | null>(null);

  const safeIndex =
    streams.length > 0 ? Math.min(Math.max(activeIndex, 0), streams.length - 1) : -1;
  const source = safeIndex >= 0 ? streams[safeIndex] ?? null : null;
  const sourceKind = source ? streamKindOf(source) : null;
  const isEmbedSource = sourceKind === "embed";
  const isMagnetSource = sourceKind === "magnet";
  const isNonDirectSource = isEmbedSource || isMagnetSource;
  const readySubtitleTracks = subtitleTracks.filter((track) => track.status === "ready");

  useEffect(() => {
    onProgressRef.current = onProgress;
  }, [onProgress]);

  useEffect(() => {
    onSourceChange?.(source);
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

  // Legendas: baixa cada faixa via proxy, converte SRT→VTT e cria Blob URLs.
  useEffect(() => {
    setSelectedSubtitleKey("");
    setSubtitleNotice(null);

    if (!source || isNonDirectSource) {
      setSubtitleTracks([]);
      return;
    }

    const tracks = source.subtitles ?? [];
    if (tracks.length === 0) {
      setSubtitleTracks([]);
      return;
    }

    const controller = new AbortController();
    const objectUrls: string[] = [];
    let cancelled = false;

    const initial: SubtitleState[] = tracks.map((track, index) => ({
      key: subtitleKey(index, track),
      label: track.label,
      lang: track.lang,
      status: "loading",
      src: "",
    }));
    setSubtitleTracks(initial);

    void Promise.all(
      tracks.map(async (track, index) => {
        const key = subtitleKey(index, track);
        try {
          const subtitleProxyUrl = await buildProxyUrl({
            ...source,
            url: track.url,
          });
          const response = await fetch(subtitleProxyUrl, {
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
  }, [source, isNonDirectSource]);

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
      setIsFullscreen(Boolean(document.fullscreenElement));
    };
    document.addEventListener("fullscreenchange", handleFullscreenChange);
    return () => document.removeEventListener("fullscreenchange", handleFullscreenChange);
  }, []);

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
      return;
    }

    if (isNonDirectSource) {
      setError(null);
      setIsLoading(false);
      setIsPlaying(false);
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
    };

    const attach = async () => {
      setError(null);
      setSubtitleNotice(null);
      setIsLoading(true);
      setIsPlaying(false);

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
        }
      } else {
        attachNative();
      }
    };

    void attach();

    return () => {
      cancelled = true;
      video.removeEventListener("error", handleNativeError);
      video.pause();
      destroyHls();
      video.removeAttribute("src");
      video.load();
    };
  }, [source, retryToken, isNonDirectSource]);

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

  const toggleFullscreen = () => {
    const container = containerRef.current;
    if (!container) {
      return;
    }

    void (async () => {
      try {
        if (document.fullscreenElement) {
          await document.exitFullscreen();
          return;
        }
        if (typeof container.requestFullscreen === "function") {
          await container.requestFullscreen();
          return;
        }
        const iosVideo = videoRef.current as FullscreenVideoElement | null;
        iosVideo?.webkitEnterFullscreen?.();
      } catch {
        // WebViews podem bloquear fullscreen; o botão simplesmente não muda o estado.
      }
    })();
  };

  const cycleSubtitles = () => {
    const ready = subtitleTracks.filter((track) => track.status === "ready");
    if (ready.length === 0) {
      return;
    }
    setSelectedSubtitleKey((previous) => {
      if (!previous) {
        return ready[0].key;
      }
      const index = ready.findIndex((track) => track.key === previous);
      if (index === -1 || index === ready.length - 1) {
        return "";
      }
      return ready[index + 1].key;
    });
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
    pendingSeekRef.current = Math.max(0, lastTime);
    resumeOnLoadRef.current = false;
    setError(null);
    setRetryToken((token) => token + 1);
  };

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const target = event.target;
    if (
      target instanceof HTMLElement &&
      ["INPUT", "SELECT", "TEXTAREA", "BUTTON", "A"].includes(target.tagName)
    ) {
      return;
    }

    switch (event.key) {
      case " ":
      case "k":
      case "K":
        event.preventDefault();
        togglePlay();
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

  // Renderizado duas vezes no JSX (mobile na linha dos seletores, desktop na
  // linha principal); apenas uma cópia fica visível em cada breakpoint.
  const fullscreenButton = (
    <button
      type="button"
      onClick={toggleFullscreen}
      aria-label={isFullscreen ? "Sair da tela cheia" : "Tela cheia"}
      title={isFullscreen ? "Sair da tela cheia (F)" : "Tela cheia (F)"}
      className="flex h-11 w-11 shrink-0 items-center justify-center rounded-sm text-white/75 transition hover:bg-white/[0.07] hover:text-white"
    >
      {isFullscreen ? (
        <Minimize size={19} aria-hidden="true" />
      ) : (
        <Maximize size={19} aria-hidden="true" />
      )}
    </button>
  );

  return (
    <div
      ref={containerRef}
      tabIndex={0}
      onKeyDown={handleKeyDown}
      aria-label={playerLabel}
      className={cn(
        "player-shell select-none overflow-hidden bg-black/80 backdrop-blur-sm shadow-card outline-none",
        isFullscreen
          ? "flex h-full w-full flex-col rounded-sm border-0 bg-black"
          : "rounded-md border border-white/80",
      )}
    >
      {/* Superfície de vídeo */}
      <div
        className={cn(
          "player-surface relative w-full overflow-hidden bg-black",
          isFullscreen ? "min-h-0 flex-1" : "aspect-video",
        )}
      >
        {isEmbedSource && source ? (
          <EmbedPlayerSurface
            source={source}
            onSwitch={handleSelectNextSource}
            canSwitch={streams.length > 1}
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
          onCanPlay={() => setIsLoading(false)}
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
          }}
          onPause={() => setIsPlaying(false)}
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
          <div className="pointer-events-none absolute left-3 top-3 flex items-center gap-1.5 rounded-sm border border-white/80 bg-black/55 px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white/85 backdrop-blur-sm">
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
            <span className="flex h-14 w-14 items-center justify-center rounded-md border border-white/80 bg-white/[0.04] text-white/65">
              <Clapperboard size={26} aria-hidden="true" />
            </span>
            <p className="max-w-sm text-sm font-medium text-white/75">
              Nenhuma fonte de vídeo disponível para este episódio.
            </p>
          </div>
        )}

        {hasSource && !error && isLoading && (
          <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-black/25">
            <span className="flex h-14 w-14 items-center justify-center rounded-sm border border-white/80 bg-black/65 text-white backdrop-blur-sm">
              <LoaderCircle size={28} className="animate-spin" aria-hidden="true" />
              <span className="sr-only">Carregando vídeo…</span>
            </span>
          </div>
        )}

        {hasSource && !error && !isLoading && !isPlaying && (
          <button
            type="button"
            onClick={handleCenterPlay}
            aria-label="Reproduzir vídeo"
            className="absolute left-1/2 top-1/2 flex h-16 w-16 -translate-x-1/2 -translate-y-1/2 items-center justify-center rounded-sm bg-white text-black shadow-glow backdrop-blur-sm transition hover:scale-105 hover:bg-white/90 sm:h-[4.5rem] sm:w-[4.5rem]"
          >
            <Play size={28} fill="currentColor" className="ml-1" aria-hidden="true" />
          </button>
        )}

        {error && (
          <div
            role="alert"
            className="absolute inset-0 flex flex-col items-center justify-center gap-2.5 overflow-y-auto bg-black/90 px-4 py-4 text-center sm:gap-3 sm:px-6"
          >
            <span className="hidden h-11 w-11 items-center justify-center rounded-sm border border-white/80 bg-white/10 text-white sm:flex">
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
                    className="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-white/80 bg-white/[0.06] px-4 text-xs font-semibold text-white transition hover:border-white hover:bg-white/[0.1]"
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

      {hasSource && isNonDirectSource && source && (
        <div className="border-t border-white/40 bg-black/80 px-3 py-2.5 backdrop-blur-sm sm:px-4 sm:py-3">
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
              className="h-11 min-w-0 flex-1 rounded-sm border border-white/80 bg-black/80 px-2 text-xs font-medium text-white/85 outline-none transition hover:border-white focus:border-white disabled:cursor-default disabled:opacity-70"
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
      {hasSource && !isNonDirectSource && (
        <div className="border-t border-white/40 bg-black/80 backdrop-blur-sm px-3 py-2.5 sm:px-4 sm:py-3">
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
                className="flex min-h-11 min-w-11 items-center justify-center gap-1 rounded-sm px-2 text-white/75 transition hover:bg-white/[0.07] hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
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
                className="flex min-h-11 min-w-11 items-center justify-center gap-1 rounded-sm px-2 text-white/75 transition hover:bg-white/[0.07] hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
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
                className="flex h-11 w-11 items-center justify-center rounded-sm text-white/75 transition hover:bg-white/[0.07] hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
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
                    className="h-11 w-full min-w-0 rounded-sm border border-white/80 bg-black/80 backdrop-blur-sm px-2 text-xs font-medium text-white/85 outline-none transition hover:border-white focus:border-white disabled:cursor-default disabled:opacity-70 md:w-36"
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
                    onChange={(event) => setSelectedSubtitleKey(event.target.value)}
                    disabled={Boolean(error) || subtitleTracks.length === 0}
                    aria-label="Legendas"
                    title="Selecionar legenda"
                    className="h-11 w-full min-w-0 rounded-sm border border-white/80 bg-black/80 backdrop-blur-sm px-2 text-xs font-medium text-white/85 outline-none transition hover:border-white focus:border-white disabled:cursor-default disabled:opacity-60 md:w-36"
                  >
                    <option value="">
                      {subtitleTracks.length === 0 ? "Nenhuma" : "Desligadas"}
                    </option>
                    {subtitleTracks.map((track) => (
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
                  </select>
                </label>
              </div>
              <div className="shrink-0 md:hidden">{fullscreenButton}</div>
            </div>

            <div className="hidden shrink-0 md:block">{fullscreenButton}</div>
          </div>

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
    </div>
  );
}
