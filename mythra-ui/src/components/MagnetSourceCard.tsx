import { useEffect, useRef, useState } from "react";
import { Check, Copy, Download } from "lucide-react";

import type { StreamSource } from "../types/mythra";

export interface MagnetSourceCardProps {
  source: StreamSource;
}

/** Card para fontes Torrent/Magnet, evitando que o `<video>` tente abrir `magnet:`. */
export default function MagnetSourceCard({ source }: MagnetSourceCardProps) {
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState<string | null>(null);
  const timerRef = useRef<number | undefined>(undefined);
  useEffect(() => () => {
    if (timerRef.current !== undefined) {
      window.clearTimeout(timerRef.current);
    }
  }, []);

  const handleCopy = async () => {
    setCopyError(null);
    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(source.url);
      } else {
        const textarea = document.createElement("textarea");
        textarea.value = source.url;
        textarea.style.position = "fixed";
        textarea.style.opacity = "0";
        document.body.appendChild(textarea);
        try {
          textarea.select();
          document.execCommand("copy");
        } finally {
          textarea.remove();
        }
      }
      setCopied(true);
      if (timerRef.current !== undefined) {
        window.clearTimeout(timerRef.current);
      }
      timerRef.current = window.setTimeout(() => setCopied(false), 2500);
    } catch (error) {
      setCopyError(
        error instanceof Error && error.message
          ? error.message
          : "Não foi possível copiar o link magnet.",
      );
    }
  };

  return (
    <div className="flex h-full w-full flex-col items-center justify-center gap-3 bg-[#0D0D0D] px-5 py-7 text-center">
      <span className="flex h-12 w-12 items-center justify-center rounded-md border border-white/80 bg-[#1C1C1C] text-white">
        <Download size={22} aria-hidden="true" />
      </span>
      <div className="min-w-0 max-w-lg">
        <p className="text-sm font-bold text-white">Fonte Torrent / Magnet</p>
        <p className="mt-1 text-xs leading-relaxed text-white/60">
          Este espelho entrega um link magnet (Stremio/Torrentio). Copie o link ou abra em um
          cliente Torrent externo.
        </p>
        <p className="mt-2 break-all rounded border border-white/40 bg-[#151515] px-2.5 py-2 font-mono text-[10px] leading-relaxed text-white/65 line-clamp-3">
          {source.url}
        </p>
      </div>
      <div className="flex flex-wrap items-center justify-center gap-2">
        <button
          type="button"
          onClick={() => {
            void handleCopy();
          }}
          className="inline-flex min-h-11 items-center gap-2 rounded-sm bg-white px-4 text-xs font-semibold text-black transition hover:bg-white/90"
        >
          {copied ? (
            <Check size={15} aria-hidden="true" />
          ) : (
            <Copy size={15} aria-hidden="true" />
          )}
          {copied ? "Magnet copiado!" : "Copiar Magnet Link"}
        </button>
        <a
          href={source.url}
          target="_blank"
          rel="noopener noreferrer"
          className="inline-flex min-h-11 items-center gap-2 rounded-sm border border-white/80 bg-[#1C1C1C] px-4 text-xs font-semibold text-white transition hover:border-white hover:bg-[#262626]"
        >
          <Download size={15} aria-hidden="true" />
          Abrir em cliente Torrent externo
        </a>
      </div>
      {copyError && (
        <p role="alert" className="text-[11px] text-white/80">
          {copyError}
        </p>
      )}
    </div>
  );
}
