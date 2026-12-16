import { useEffect, useState } from "react";
import { ExternalLink, LoaderCircle, TriangleAlert } from "lucide-react";

import type { StreamSource } from "../types/mythra";

/**
 * Sandbox restritivo para players HTML/embed: permite scripts, mesma origem,
 * formulários e apresentação, mas bloqueia pop-ups e navegação do topo.
 */
export const EMBED_IFRAME_SANDBOX =
  "allow-scripts allow-same-origin allow-forms allow-presentation";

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

  useEffect(() => {
    setLoaded(false);
    setFailed(false);
    setSlow(false);
    const timer = window.setTimeout(() => setSlow(true), 9000);
    return () => window.clearTimeout(timer);
  }, [source.url]);

  const showWarning = failed || slow;

  return (
    <div className="relative h-full w-full bg-black">
      <iframe
        key={source.url}
        src={source.url}
        title={`Player embed: ${source.quality || "fonte externa"}`}
        allowFullScreen
        referrerPolicy="origin"
        sandbox={EMBED_IFRAME_SANDBOX}
        allow="autoplay; encrypted-media; fullscreen; picture-in-picture; presentation"
        onLoad={() => {
          setLoaded(true);
          setFailed(false);
        }}
        onError={() => setFailed(true)}
        className="w-full h-full border-0"
      />
      <div className="pointer-events-none absolute inset-x-3 top-3 flex flex-wrap items-center justify-between gap-2">
        <span className="pointer-events-auto inline-flex items-center gap-1.5 rounded-sm border border-white/80 bg-black/65 px-2.5 py-1 text-[10px] font-semibold uppercase tracking-wider text-white/85 backdrop-blur-sm">
          {!loaded && !failed ? (
            <LoaderCircle size={12} className="animate-spin" aria-hidden="true" />
          ) : showWarning ? (
            <TriangleAlert size={12} aria-hidden="true" />
          ) : null}
          Modo Embed
        </span>
        <div className="pointer-events-auto flex flex-wrap items-center gap-1.5">
          {showWarning && (
            <span className="rounded-sm border border-white/80 bg-black/70 px-2 py-1 text-[10px] text-white/80 backdrop-blur-sm">
              {failed ? "O player externo falhou." : "O player externo está demorando."}
            </span>
          )}
          {onSwitch && (
            <button
              type="button"
              onClick={onSwitch}
              disabled={!canSwitch}
              className="inline-flex min-h-8 items-center gap-1.5 rounded-sm border border-white bg-white px-2.5 text-[11px] font-bold text-black transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-50"
            >
              <ExternalLink size={12} aria-hidden="true" />
              Trocar espelho
            </button>
          )}
        </div>
      </div>
    </div>
  );
}
