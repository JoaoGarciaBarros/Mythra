import { useRef, useState } from "react";
import type { CSSProperties } from "react";
import { FolderOpen, LoaderCircle } from "lucide-react";

import { cn } from "../../lib/cn";
import { LOCAL_BOOK_ACCEPT, openLocalBookFile } from "../../lib/localLibrary";
import type { BookReaderSource } from "./BookReader";

export interface LocalBookButtonProps {
  onSelect: (source: BookReaderSource) => void;
  label?: string;
  className?: string;
  style?: CSSProperties;
  compact?: boolean;
  disabled?: boolean;
  onError?: (message: string) => void;
}

/**
 * Botão + `<input type="file" accept=".epub,.pdf,.cbz,.mobi">` compatível com
 * Windows e Android WebView. Lê o arquivo local, salva na Biblioteca local
 * (IndexedDB) e devolve uma fonte pronta para o `BookReader`.
 */
export default function LocalBookButton({
  onSelect,
  label = "Abrir arquivo local (.epub / .pdf / .cbz / .zip)",
  className,
  style,
  compact = false,
  disabled = false,
  onError,
}: LocalBookButtonProps) {
  const inputRef = useRef<HTMLInputElement>(null);
  const [busy, setBusy] = useState(false);

  return (
    <>
      <button
        type="button"
        disabled={disabled || busy}
        onClick={() => inputRef.current?.click()}
        aria-label={label}
        title={label}
        style={style}
        className={cn(
          className ??
            "inline-flex min-h-11 items-center justify-center gap-2 rounded border border-white/80 bg-black px-3.5 text-xs font-semibold text-white transition hover:border-white hover:bg-white hover:text-black disabled:cursor-wait disabled:opacity-50",
          compact && "px-3",
        )}
      >
        {busy ? (
          <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
        ) : (
          <FolderOpen size={15} aria-hidden="true" />
        )}
        <span className={compact ? "hidden sm:inline" : undefined}>{label}</span>
      </button>
      <input
        ref={inputRef}
        type="file"
        accept={LOCAL_BOOK_ACCEPT}
        className="sr-only"
        tabIndex={-1}
        aria-hidden="true"
        onChange={(event) => {
          const file = event.target.files?.[0];
          event.target.value = "";
          if (!file) {
            return;
          }
          setBusy(true);
          void openLocalBookFile(file)
            .then(({ source }) => {
              onSelect(source);
            })
            .catch((reason: unknown) => {
              onError?.(
                reason instanceof Error
                  ? reason.message
                  : "Não foi possível abrir o arquivo local.",
              );
            })
            .finally(() => setBusy(false));
        }}
      />
    </>
  );
}
