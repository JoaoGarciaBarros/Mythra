import TvKeyboard from "./TvKeyboard";

export interface TvVirtualKeyboardOverlayProps {
  title: string;
  value: string;
  onChange: (value: string) => void;
  onClose: () => void;
  placeholder?: string;
  secure?: boolean;
}

/**
 * Overlay de teclado virtual D-Pad do Modo TV para campos de texto das
 * Configurações/Ajustes. Abre somente por interação explícita (Enter/clique)
 * no campo e fecha por "Concluir" ou Voltar, devolvendo o foco ao campo.
 */
export default function TvVirtualKeyboardOverlay({
  title,
  value,
  onChange,
  onClose,
  placeholder = "Digite com o controle remoto",
  secure = false,
}: TvVirtualKeyboardOverlayProps) {
  const displayValue = secure && value ? "•".repeat(Math.min(value.length, 32)) : value;

  return (
    <div
      className="fixed inset-0 z-[100] flex items-center justify-center bg-black/85 p-6"
      data-tv-overlay="true"
      role="dialog"
      aria-modal="true"
      aria-label={title}
    >
      <div className="tv-player-panel flex max-h-[calc(var(--app-height,100dvh)-2rem)] w-full max-w-3xl flex-col gap-4 overflow-hidden rounded-2xl border border-white/25 p-5 text-white">
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            <p className="text-[10px] font-semibold uppercase tracking-[0.2em] text-white/45">
              Teclado virtual
            </p>
            <h2 className="mt-1 truncate text-lg font-bold uppercase tracking-wide text-white">
              {title}
            </h2>
          </div>
          <button
            type="button"
            data-focusable="true"
            data-tv-overlay-close="true"
            onClick={onClose}
            className="inline-flex min-h-11 shrink-0 items-center rounded-full bg-white px-5 text-xs font-bold uppercase tracking-wide text-black focus:outline-none"
          >
            Concluir
          </button>
        </div>

        <div
          role="textbox"
          aria-label={title}
          aria-live="polite"
          className="flex min-h-12 w-full items-center gap-2 rounded-full border border-white/60 bg-black px-5 text-sm text-white"
        >
          {displayValue ? (
            <span className="min-w-0 flex-1 break-all font-mono">{displayValue}</span>
          ) : (
            <span className="min-w-0 flex-1 truncate text-white/40">{placeholder}</span>
          )}
          <span
            aria-hidden="true"
            className="inline-block h-4 w-0.5 shrink-0 animate-pulse rounded-full bg-white"
          />
        </div>

        <div className="no-scrollbar min-h-0 overflow-y-auto">
          <TvKeyboard value={value} onChange={onChange} />
        </div>
      </div>
    </div>
  );
}
