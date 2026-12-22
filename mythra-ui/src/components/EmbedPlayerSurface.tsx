import { useEffect, useState } from "react";
import { ExternalLink, LoaderCircle, TriangleAlert, X } from "lucide-react";

import { openNativeEmbedWindow } from "../lib/tauriBridge";
import type { StreamSource } from "../types/mythra";
import MediaLoadingIndicator, { useLoadingStage } from "./MediaLoadingIndicator";

const EMBED_LOADING_STAGES = [
  "Carregando player externo...",
  "Conectando ao espelho...",
  "Aguardando resposta do servidor...",
] as const;

/**
 * Sandbox usada apenas quando o provedor não declarou `allow_unsandboxed`.
 * Permite scripts, mesma origem, formulários e apresentação, bloqueando
 * pop-ups e redirecionamentos automáticos do topo por padrão.
 */
export const EMBED_IFRAME_SANDBOX =
  "allow-scripts allow-same-origin allow-forms allow-presentation";

/**
 * Evita Mixed Content quando a UI está em HTTPS: tenta o mesmo embed em HTTPS.
 * Em `http://tauri.localhost` (Android/Desktop) a URL original é preservada,
 * pois o WebView HTTP aceita `http://` sem bloqueio.
 */
function resolveEmbedUrl(rawUrl: string): string {
  const trimmed = rawUrl.trim();
  if (
    typeof window !== "undefined" &&
    window.location.protocol === "https:" &&
    /^http:\/\//i.test(trimmed)
  ) {
    return trimmed.replace(/^http:\/\//i, "https://");
  }
  return trimmed;
}

export interface EmbedPlayerSurfaceProps {
  source: StreamSource;
  onSwitch?: () => void;
  canSwitch?: boolean;
  onClose?: () => void;
}

/**
 * Renderiza um player externo em `<iframe>` controlado, com aviso claro de
 * bloqueio/demora, fallback para recarregar sem sandbox, troca de espelho e
 * abertura em WebviewWindow nativa do Tauri com feedback de erro.
 */
export default function EmbedPlayerSurface({
  source,
  onSwitch,
  canSwitch = false,
  onClose,
}: EmbedPlayerSurfaceProps) {
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [slow, setSlow] = useState(false);
  const [forceUnsandboxed, setForceUnsandboxed] = useState(false);
  const [nativeError, setNativeError] = useState<string | null>(null);
  const [nativeOpening, setNativeOpening] = useState(false);
  const allowUnsandboxed = source.allow_unsandboxed === true;
  const unsandboxed = allowUnsandboxed || forceUnsandboxed;
  const isMobileDevice =
    typeof navigator !== "undefined" &&
    /Android|iPhone|iPad|iPod/i.test(navigator.userAgent);

  useEffect(() => {
    setLoaded(false);
    setFailed(false);
    setSlow(false);
    setForceUnsandboxed(false);
    setNativeError(null);
    setNativeOpening(false);
  }, [source.url]);

  useEffect(() => {
    if (!onClose) {
      return;
    }
    const handleAndroidBack = (event: Event) => {
      event.preventDefault();
      onClose();
    };
    window.addEventListener("mythra:android-back", handleAndroidBack);
    return () => window.removeEventListener("mythra:android-back", handleAndroidBack);
  }, [onClose]);

  useEffect(() => {
    if (loaded || failed) {
      setSlow(false);
      return;
    }
    const timer = window.setTimeout(() => setSlow(true), 7500);
    return () => window.clearTimeout(timer);
  }, [failed, loaded, source.url, unsandboxed]);

  const showWarning = failed || (!loaded && slow);
  const embedUrl = resolveEmbedUrl(source.url);
  const embedLoadingMessage = useLoadingStage(
    !loaded && !failed ? "embed" : null,
    EMBED_LOADING_STAGES,
    2800,
  );

  const handleReloadWithoutSandbox = () => {
    setForceUnsandboxed(true);
    setLoaded(false);
    setFailed(false);
    setSlow(false);
    setNativeError(null);
  };

  const handleOpenNative = async () => {
    if (nativeOpening) {
      return;
    }
    setNativeError(null);
    setNativeOpening(true);
    try {
      await openNativeEmbedWindow(embedUrl, source.quality);
    } catch (error) {
      setNativeError(
        error instanceof Error
          ? error.message
          : "Não foi possível abrir a janela nativa do player.",
      );
    } finally {
      setNativeOpening(false);
    }
  };

  return (
    <div className="relative h-full w-full bg-black">
      <iframe
        key={`${embedUrl}:${unsandboxed ? "raw" : "sandboxed"}`}
        src={embedUrl}
        title={`Player embed: ${source.quality || "fonte externa"}`}
        allowFullScreen
        referrerPolicy="origin"
        sandbox={unsandboxed ? undefined : EMBED_IFRAME_SANDBOX}
        allow="autoplay; encrypted-media; fullscreen; picture-in-picture; presentation"
        loading="eager"
        onLoad={() => {
          setLoaded(true);
          setFailed(false);
        }}
        onError={() => {
          setFailed(true);
          // Um erro de carregamento pode ser bloqueio de sandbox: tenta uma vez
          // sem sandbox automaticamente para não deixar o player travado.
          if (!unsandboxed) {
            setForceUnsandboxed(true);
            setLoaded(false);
            setFailed(false);
          }
        }}
        className="h-full w-full border-0"
      />
      {!loaded && !failed && (
        <div className="pointer-events-none absolute inset-0 z-10 flex items-center justify-center bg-[#050505]">
          <MediaLoadingIndicator compact message={embedLoadingMessage} />
        </div>
      )}
      <div className="pointer-events-none absolute inset-x-3 top-3 z-20 flex flex-wrap items-center justify-between gap-2">
        <div className="pointer-events-auto flex flex-wrap items-center gap-1.5">
          <span className="inline-flex items-center gap-1.5 rounded-full border border-white/80 bg-[#0D0D0D] px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white/85">
            {!loaded && !failed ? (
              <LoaderCircle size={12} className="animate-spin" aria-hidden="true" />
            ) : showWarning ? (
              <TriangleAlert size={12} aria-hidden="true" />
            ) : null}
            Modo Embed
          </span>
          {unsandboxed && (
            <span
              role="note"
              className="inline-flex items-center gap-1.5 rounded-full border border-white/80 bg-[#0D0D0D] px-2.5 py-1 text-[10px] font-medium text-white/80"
            >
              <TriangleAlert size={12} aria-hidden="true" />
              Player sem sandbox
            </span>
          )}
        </div>
        <div className="pointer-events-auto flex flex-wrap items-center gap-1.5">
          {onClose && (
            <button
              type="button"
              onClick={onClose}
              aria-label="Fechar player"
              className="inline-flex min-h-11 items-center gap-1.5 rounded-full border border-white bg-white px-3 text-[11px] font-bold text-black transition hover:bg-white/90"
            >
              <X size={14} aria-hidden="true" />
              Fechar player
            </button>
          )}
          {nativeOpening && (
            <span className="inline-flex items-center gap-1.5 rounded-full border border-white/80 bg-[#0D0D0D] px-2.5 py-1 text-[10px] text-white/80">
              <LoaderCircle size={12} className="animate-spin" aria-hidden="true" />
              Abrindo WebView...
            </span>
          )}
          <button
            type="button"
            onClick={() => {
              void handleOpenNative();
            }}
            disabled={nativeOpening || isMobileDevice}
            style={isMobileDevice ? { display: "none" } : undefined}
            className="inline-flex min-h-11 items-center gap-2 rounded-full border border-white/70 bg-[#0D0D0D] px-3 text-[11px] font-semibold text-white/85 transition hover:border-white hover:bg-[#1F1F1F] hover:text-white disabled:cursor-not-allowed disabled:opacity-60"
            title="Abre o player em uma WebviewWindow nativa do Tauri, sem sandbox e com bloqueio de pop-ups/anúncios"
          >
            {nativeOpening ? (
              <LoaderCircle size={13} className="animate-spin" aria-hidden="true" />
            ) : (
              <ExternalLink size={13} aria-hidden="true" />
            )}
            {nativeOpening ? "Abrindo..." : "Abrir em WebView nativa"}
          </button>
          {onSwitch && (
            <button
              type="button"
              onClick={onSwitch}
              disabled={!canSwitch}
              className="inline-flex min-h-11 items-center gap-2 rounded-full border border-white bg-white px-3.5 text-xs font-bold text-black transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-50"
            >
              <ExternalLink size={14} aria-hidden="true" />
              {canSwitch ? "Trocar espelho" : "Único espelho"}
            </button>
          )}
        </div>
      </div>

      {(showWarning || nativeError) && (
        <div className="pointer-events-auto absolute inset-x-3 bottom-3 z-30 flex flex-col gap-2">
          {nativeError && (
            <div
              role="alert"
              className="flex flex-wrap items-center justify-between gap-2 rounded-2xl border border-white/60 bg-[#141414] px-3 py-2.5 text-xs text-white/90 shadow-card"
            >
              <span className="min-w-0 flex-1 break-words">
                Não foi possível abrir a WebView nativa: {nativeError}
              </span>
              <button
                type="button"
                onClick={() => setNativeError(null)}
                className="inline-flex min-h-9 items-center rounded-full border border-white/70 px-3 text-[11px] font-semibold text-white/80 transition hover:border-white hover:text-white"
              >
                Fechar
              </button>
            </div>
          )}
          {showWarning && (
            <div
              role="alert"
              className="flex flex-wrap items-center justify-between gap-2 rounded-2xl border border-white/60 bg-[#141414] px-3 py-2.5 text-xs text-white/90 shadow-card"
            >
              <span className="min-w-0 flex-1 leading-relaxed">
                {failed
                  ? "O player externo não carregou ou bloqueou a incorporação. "
                  : "O player externo está demorando ou pode ter bloqueado a incorporação. "}
                {unsandboxed
                  ? "Tente trocar de espelho ou abrir em janela nativa."
                  : "Tente recarregar sem sandbox, trocar de espelho ou abrir em janela nativa."}
              </span>
              <div className="flex flex-wrap items-center gap-1.5">
                {!unsandboxed && (
                  <button
                    type="button"
                    onClick={handleReloadWithoutSandbox}
                    className="inline-flex min-h-10 items-center gap-1.5 rounded-full border border-white bg-white px-3.5 text-[11px] font-bold text-black transition hover:bg-white/90"
                  >
                    Recarregar sem sandbox
                  </button>
                )}
                {onSwitch && canSwitch && (
                  <button
                    type="button"
                    onClick={onSwitch}
                    className="inline-flex min-h-10 items-center gap-1.5 rounded-full border border-white/70 bg-[#0D0D0D] px-3.5 text-[11px] font-semibold text-white transition hover:border-white hover:bg-[#1F1F1F]"
                  >
                    Próximo espelho
                  </button>
                )}
              </div>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
