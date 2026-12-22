import { useEffect, useState } from "react";

import { cn } from "../lib/cn";
import { MythraLogo } from "./MythraLogo";

/**
 * Mensagem em estágios para carregamentos de mídia: começa com a etapa inicial
 * e avança automaticamente a cada `intervalMs`, sem nunca deixar a tela sem
 * feedback enquanto o provedor/player demora.
 */
export function useLoadingStage(
  key: string | null,
  stages: readonly string[],
  intervalMs = 2600,
): string {
  const [index, setIndex] = useState(0);

  useEffect(() => {
    setIndex(0);
    if (!key || stages.length <= 1) {
      return;
    }
    const timers = stages.slice(1).map((_, offset) =>
      window.setTimeout(() => setIndex(offset + 1), intervalMs * (offset + 1)),
    );
    return () => {
      for (const timer of timers) {
        window.clearTimeout(timer);
      }
    };
  }, [key, stages, intervalMs]);

  const safeIndex = Math.min(index, Math.max(0, stages.length - 1));
  return stages[safeIndex] ?? "";
}

export interface MediaLoadingIndicatorProps {
  message: string;
  /** Versão compacta para overlays dentro do player. */
  compact?: boolean;
  className?: string;
}

/**
 * Estado de carregamento de mídia: logo.png centralizada com pulse/brilho
 * sutil e mensagem dinâmica logo abaixo.
 */
export default function MediaLoadingIndicator({
  message,
  compact = false,
  className,
}: MediaLoadingIndicatorProps) {
  return (
    <div
      role="status"
      aria-live="polite"
      className={cn("flex flex-col items-center justify-center gap-3 text-center", className)}
    >
      <div
        className={cn(
          "relative flex items-center justify-center",
          compact ? "h-16 w-16" : "h-24 w-24",
        )}
      >
        <span
          className="mythra-logo-glow absolute inset-1 rounded-full bg-white/10 blur-2xl"
          aria-hidden="true"
        />
        <MythraLogo
          className={cn("mythra-logo-loading relative w-auto", compact ? "h-12" : "h-20")}
        />
      </div>
      <p
        className={cn(
          "max-w-xs font-medium leading-relaxed tracking-wide text-white/85",
          compact ? "text-[11px]" : "text-xs sm:text-sm",
        )}
      >
        {message}
      </p>
      {!compact && (
        <span className="mythra-loading-bar" aria-hidden="true">
          <span />
        </span>
      )}
    </div>
  );
}
