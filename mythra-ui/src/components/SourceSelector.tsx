import { Check, Layers } from "lucide-react";

import { cn } from "../lib/cn";
import type { ProviderCapability, SourceCandidate } from "../types/mythra";

interface SourceSelectorProps {
  /** Ex.: "Fonte de reprodução" ou "Fonte de leitura". */
  label: string;
  description?: string;
  sources: SourceCandidate[];
  selectedProviderId: string | null;
  onSelect: (providerId: string) => void;
  /** Desabilita a troca enquanto o progresso atual é persistido. */
  busy?: boolean;
}

function capabilityLabel(capability: ProviderCapability): string {
  switch (capability) {
    case "stream":
      return "Stream";
    case "reader":
      return "Leitura";
    default:
      return "Catálogo";
  }
}

/**
 * Seletor manual de fonte reproduzível/legível (Catálogo → Stream/Reader).
 *
 * Mostra somente provedores reais encontrados pelo backend; nunca oferece o
 * provedor de catálogo como fonte de play/leitura. Botões têm alvo mínimo de
 * 44px e quebram em linhas para não gerar overflow horizontal no mobile.
 */
export default function SourceSelector({
  label,
  description,
  sources,
  selectedProviderId,
  onSelect,
  busy = false,
}: SourceSelectorProps) {
  if (sources.length === 0) {
    return null;
  }

  return (
    <section className="panel p-4 sm:p-5" aria-label={label}>
      <div className="flex items-start gap-2.5">
        <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded border border-white/80 bg-white/10 text-white">
          <Layers size={17} aria-hidden="true" />
        </span>
        <div className="min-w-0">
          <h2 className="text-sm font-bold uppercase tracking-wider text-white/85">{label}</h2>
          <p className="mt-1 text-xs leading-relaxed text-white/55">
            {description ??
              "Escolha de qual provedor o Mythra deve buscar os episódios, streams ou páginas."}
          </p>
        </div>
      </div>

      <div
        role="radiogroup"
        aria-label={label}
        className="mt-3.5 flex flex-wrap gap-2"
      >
        {sources.map((source) => {
          const selected = source.provider_id === selectedProviderId;
          return (
            <button
              key={`${source.provider_id}:${source.media.id}`}
              type="button"
              role="radio"
              aria-checked={selected}
              disabled={busy}
              title={
                source.media.title && source.media.title !== source.media.id
                  ? `${source.provider_name} — ${source.media.title}`
                  : source.provider_name
              }
              onClick={() => onSelect(source.provider_id)}
              className={cn(
                "inline-flex min-h-11 max-w-full items-center gap-2 rounded border px-3 py-2 text-left text-xs font-semibold transition focus-visible:outline-offset-2 disabled:cursor-wait disabled:opacity-60",
                selected
                  ? "border-white bg-white text-black shadow-glow-sm"
                  : "border-white/60 bg-black/40 text-white/80 hover:border-white hover:text-white",
              )}
            >
              <span className="flex min-w-0 flex-col">
                <span className="truncate">{source.provider_name}</span>
                <span
                  className={cn(
                    "truncate text-[10px] font-medium normal-case",
                    selected ? "text-black/65" : "text-white/45",
                  )}
                >
                  {source.capabilities
                    .filter((capability) => capability !== "catalog")
                    .map(capabilityLabel)
                    .join(" · ") || source.provider_id}
                </span>
              </span>
              {selected && <Check size={15} className="shrink-0" aria-hidden="true" />}
            </button>
          );
        })}
      </div>
    </section>
  );
}
