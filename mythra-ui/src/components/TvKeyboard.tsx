import { useEffect, useRef } from "react";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";

import { cn } from "../lib/cn";
import { findFocusableInDirection, focusTvElement } from "../lib/tvNavigation";

const KEY_ROWS = [
  "ABCDEF",
  "GHIJKL",
  "MNOPQR",
  "STUVWX",
  "YZ1234",
  "567890",
] as const;

type TvKeyboardAction = "space" | "backspace" | "clear";

const ACTIONS: ReadonlyArray<{ id: TvKeyboardAction; label: string }> = [
  { id: "space", label: "ESPAÇO" },
  { id: "backspace", label: "APAGAR" },
  { id: "clear", label: "LIMPAR" },
];

export interface TvKeyboardProps {
  value: string;
  onChange: (value: string) => void;
  /** Mantido por compatibilidade; a busca do Modo TV é em tempo real. */
  onSubmit?: (value: string) => void;
  /** Elemento focado ao pressionar ArrowRight na borda direita do teclado. */
  rightTargetSelector?: string;
  className?: string;
}

/**
 * Teclado virtual em grade 6x6 + linha de ações para Android TV.
 * 100% navegável por D-Pad (setas espaciais + Enter/OK nativo dos botões).
 */
export default function TvKeyboard({
  value,
  onChange,
  rightTargetSelector,
  className,
}: TvKeyboardProps) {
  const containerRef = useRef<HTMLDivElement>(null);
  const firstKeyRef = useRef<HTMLButtonElement>(null);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      const active = document.activeElement;
      const insideKeyboard =
        active instanceof HTMLElement &&
        active.closest("[data-tv-keyboard='true']") !== null;
      if (!insideKeyboard && firstKeyRef.current) {
        focusTvElement(firstKeyRef.current);
      }
    }, 100);
    return () => window.clearTimeout(timer);
  }, []);

  const handleAction = (action: TvKeyboardAction) => {
    if (action === "space") {
      onChange(`${value} `);
    } else if (action === "backspace") {
      onChange(value.slice(0, -1));
    } else {
      onChange("");
    }
  };

  const handleKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (
      event.key !== "ArrowUp" &&
      event.key !== "ArrowDown" &&
      event.key !== "ArrowLeft" &&
      event.key !== "ArrowRight"
    ) {
      return;
    }
    const container = containerRef.current;
    if (!container) {
      return;
    }
    const keys = Array.from(container.querySelectorAll<HTMLElement>("[data-tv-key]"));
    const active =
      document.activeElement instanceof HTMLElement && container.contains(document.activeElement)
        ? document.activeElement
        : null;
    if (!active) {
      event.preventDefault();
      event.stopPropagation();
      if (keys[0]) {
        focusTvElement(keys[0]);
      }
      return;
    }
    const next = findFocusableInDirection(active, event.key, keys);
    if (!next) {
      if (event.key === "ArrowRight" && rightTargetSelector) {
        const target = document.querySelector<HTMLElement>(rightTargetSelector);
        if (target) {
          event.preventDefault();
          event.stopPropagation();
          focusTvElement(target);
          return;
        }
      }
      // Sem tecla naquela direção: deixa o evento subir para a navegação
      // global alcançar os controles externos/coluna da direita.
      return;
    }
    event.preventDefault();
    event.stopPropagation();
    focusTvElement(next);
  };

  return (
    <div
      ref={containerRef}
      data-tv-keyboard="true"
      onKeyDown={handleKeyDown}
      className={cn("w-full", className)}
      aria-label="Teclado virtual do Modo TV"
    >
      <div className="grid grid-cols-6 gap-1.5">
        {KEY_ROWS.flatMap((row, rowIndex) =>
          row.split("").map((character, columnIndex) => (
            <button
              key={character}
              ref={rowIndex === 0 && columnIndex === 0 ? firstKeyRef : undefined}
              type="button"
              data-tv-key="true"
              data-tv-autofocus={rowIndex === 0 && columnIndex === 0 ? "true" : undefined}
              data-focusable="true"
              aria-label={`Tecla ${character}`}
              onClick={() => onChange(`${value}${character}`)}
              className="tv-key flex h-[clamp(2rem,5.3vh,2.75rem)] min-h-[2rem] items-center justify-center rounded-xl border border-white/65 bg-black text-xs font-bold text-white transition duration-100 hover:border-white focus:border-white focus:outline-none sm:text-sm"
            >
              {character}
            </button>
          )),
        )}
      </div>

      <div className="mt-1.5 grid grid-cols-3 gap-1.5">
        {ACTIONS.map((action) => (
          <button
            key={action.id}
            type="button"
            data-tv-key="true"
            data-focusable="true"
            onClick={() => handleAction(action.id)}
            className="tv-key h-[clamp(2rem,5.3vh,2.75rem)] min-h-[2rem] rounded-full border border-white/65 bg-black px-3 text-[10px] font-bold uppercase tracking-[0.12em] text-white transition duration-100 hover:border-white focus:border-white focus:outline-none sm:text-[11px]"
          >
            {action.label}
          </button>
        ))}
      </div>
    </div>
  );
}
