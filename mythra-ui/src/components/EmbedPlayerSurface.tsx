import { useEffect, useState } from "react";
import { ExternalLink, LoaderCircle, TriangleAlert } from "lucide-react";

import { openNativeEmbedWindow } from "../lib/tauriBridge";
import type { StreamSource } from "../types/mythra";

/**
 * Sandbox restritivo para players HTML/embed: permite scripts, mesma origem,
 * formulários, apresentação e navegação do topo apenas por ativação do usuário
 * (alguns players só iniciam o play após um clique/redirect interno), mas
 * bloqueia pop-ups e navegação automática do topo.
 */
export const EMBED_IFRAME_SANDBOX =
  "allow-scripts allow-same-origin allow-forms allow-presentation allow-top-navigation-by-user-activation";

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
}

/**
 * Renderiza um player externo em `<iframe>` controlado, com aviso discreto e
 * botão "Trocar espelho" para fallback rápido quando o player demora/falha.
 */
export default function EmbedPlayerSurface({
  source,
  onSwitch,
  canSwitch = false,
}: EmbedPlayerSurfaceProps) {
  const [loaded, setLoaded] = useState(false);
  const [failed, setFailed] = useState(false);
  const [slow, setSlow] = useState(false);
  const [nativeError, setNativeError] = useState<string | null>(null);

  useEffect(() => {
    setLoaded(false);
    setFailed(false);
    setSlow(false);
    setNativeError(null);
    const timer = window.setTimeout(() => setSlow(true), 9000);
    return () => window.clearTimeout(timer);
  }, [source.url]);

  const showWarning = failed || slow;
  const embedUrl = resolveEmbedUrl(source.url);
  const allowUnsandboxed = source.allow_unsandboxed === true;

  return (
    <div className="relative h-full w-full bg-black">
      <iframe
        key={embedUrl}
        src={embedUrl}
        title={`Player embed: ${source.quality || "fonte externa"}`}
        allowFullScreen
        referrerPolicy="origin"
        sandbox={allowUnsandboxed ? undefined : EMBED_IFRAME_SANDBOX}
        allow="autoplay; encrypted-media; fullscreen; picture-in-picture; presentation"
        loading="eager"
        onLoad={() => {
          setLoaded(true);
          setFailed(false);
        }}
        onError={() => setFailed(true)}
        className="h-full w-full border-0"
      />
      <div className="pointer-events-none absolute inset-x-3 top-3 flex flex-wrap items-center justify-between gap-2">
        <div className="pointer-events-auto flex flex-wrap items-center gap-1.5">
          <span className="inline-flex items-center gap-1.5 rounded-sm border border-white/80 bg-black/65 px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white/85 backdrop-blur-sm">
            {!loaded && !failed ? (
              <LoaderCircle size={12} className="animate-spin" aria-hidden="true" />
            ) : showWarning ? (
              <TriangleAlert size={12} aria-hidden="true" />
            ) : null}
            Modo Embed
          </span>
          {allowUnsandboxed && (
            <span
              role="note"
              className="inline-flex items-center gap-1.5 rounded-sm border border-white/80 bg-black/70 px-2.5 py-1 text-[10px] font-medium text-white/80 backdrop-blur-sm"
            >
              <TriangleAlert size={12} aria-hidden="true" />
              Player sem sandbox por compatibilidade
            </span>
          )}
        </div>
        <div className="pointer-events-auto flex flex-wrap items-center gap-1.5">
          {showWarning && (
            <span className="rounded-sm border border-white/80 bg-black/70 px-2 py-1 text-[10px] text-white/80 backdrop-blur-sm">
              {failed ? "O player externo falhou." : "O player externo está demorando."}
            </span>
          )}
          {nativeError && (
            <span className="rounded-sm border border-white/80 bg-black/70 px-2 py-1 text-[10px] text-white/80 backdrop-blur-sm">
              {nativeError}
            </span>
          )}
          <button
            type="button"
            onClick={() => {
              setNativeError(null);
              void openNativeEmbedWindow(embedUrl, source.quality).catch((error: unknown) => {
                setNativeError(
                  error instanceof Error
                    ? error.message
                    : "Não foi possível abrir a janela nativa do player.",
                );
              });
            }}
            className="inline-flex min-h-11 items-center gap-2 rounded-sm border border-white/70 bg-black/70 px-3 text-[11px] font-semibold text-white/85 backdrop-blur-sm transition hover:border-white hover:bg-white/10 hover:text-white"
            title="Abre o player em uma WebviewWindow nativa do Tauri, sem sandbox e com bloqueio de pop-ups/anúncios"
          >
            <ExternalLink size={13} aria-hidden="true" />
            Abrir em WebView nativa
          </button>
          {onSwitch && (
            <button
              type="button"
              onClick={onSwitch}
              disabled={!canSwitch}
              className="inline-flex min-h-11 items-center gap-2 rounded-sm border border-white bg-white px-3.5 text-xs font-bold text-black transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-50"
            >
              <ExternalLink size={14} aria-hidden="true" />
              Trocar espelho
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
