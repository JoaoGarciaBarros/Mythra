import { useEffect, useState } from "react";
import { Clock } from "lucide-react";

import { cn } from "../lib/cn";
import { TV_HOME_TABS, type TvHomeTab } from "../lib/tvTypes";

interface TvTopBarProps {
  active: TvHomeTab | null;
  onSelect?: (tab: TvHomeTab) => void;
  className?: string;
}

function formatClock(date: Date): string {
  return date.toLocaleTimeString("pt-BR", {
    hour: "2-digit",
    minute: "2-digit",
    hour12: false,
  });
}

/** Barra superior do Modo TV: abas de mídia + relógio digital discreto. */
export default function TvTopBar({ active, onSelect, className }: TvTopBarProps) {
  const [now, setNow] = useState(() => new Date());

  useEffect(() => {
    const timer = window.setInterval(() => setNow(new Date()), 15_000);
    return () => window.clearInterval(timer);
  }, []);

  return (
    <div
      className={cn(
        "tv-topbar sticky top-0 z-30 -mx-5 mb-5 flex flex-wrap items-center justify-between gap-3 border-b border-white/15 bg-black px-5 py-3 sm:-mx-7 sm:px-7 lg:-mx-9 lg:px-9",
        className,
      )}
    >
      <nav
        aria-label="Categorias do Modo TV"
        role={onSelect ? "tablist" : undefined}
        className="no-scrollbar flex min-w-0 max-w-full items-center gap-2 overflow-x-auto py-0.5"
      >
        {TV_HOME_TABS.map((tab) => {
          const isActive = active === tab.id;
          const itemClass = cn(
            "inline-flex h-9 shrink-0 items-center rounded-full border px-4 text-xs font-semibold uppercase tracking-wide transition-colors duration-150 focus:outline-none",
            isActive
              ? "border-white bg-white text-black"
              : "border-white/35 bg-black text-white/65 hover:border-white hover:text-white",
          );
          if (onSelect) {
            return (
              <button
                key={tab.id}
                type="button"
                role="tab"
                aria-selected={isActive}
                data-focusable="true"
                onClick={() => onSelect(tab.id)}
                className={itemClass}
              >
                {tab.label}
              </button>
            );
          }
          return (
            <a
              key={tab.id}
              href={tab.href}
              aria-current={isActive ? "page" : undefined}
              data-focusable="true"
              className={itemClass}
            >
              {tab.label}
            </a>
          );
        })}
      </nav>

      <div
        className="flex shrink-0 items-center gap-2 rounded-full border border-white/25 bg-black px-3 py-1.5 text-xs font-semibold tabular-nums text-white/75"
        aria-label={`Relógio: ${formatClock(now)}`}
      >
        <Clock size={13} className="text-white/60" aria-hidden="true" />
        <span>{formatClock(now)}</span>
      </div>
    </div>
  );
}
