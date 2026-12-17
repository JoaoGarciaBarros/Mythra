import { Check, Layers } from "lucide-react";

import { cn } from "../lib/cn";
import type {
  ProviderCapability,
  SourceCandidate,
  ValidationStatus,
} from "../types/mythra";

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

const STATUS_RANK: Record<ValidationStatus, number> = {
  validated: 0,
  pending: 1,
  failed: 2,
};

const STATUS_LABEL: Record<ValidationStatus, string> = {
  validated: "validado",
  pending: "a validar",
  failed: "falhou",
};

const STATUS_CLASS: Record<ValidationStatus, string> = {
  validated: "border-white bg-white text-black",
  pending: "border-white/60 bg-white/[0.04] text-white/70",
  failed: "border-white/80 bg-white/[0.02] text-white/80",
};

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

function reliabilityRank(source: SourceCandidate): number {
  if (!source.validation_status) {
    return 1;
  }
  return STATUS_RANK[source.validation_status] ?? 1;
}

/** Ordena fontes por confiabilidade: validated > pending > failed, preservando a ordem relativa nos empates. */
export function sortSourcesByReliability(sources: SourceCandidate[]): SourceCandidate[] {
  return sources
    .map((source, index) => ({ source, index }))
    .sort(
      (left, right) =>
        reliabilityRank(left.source) - reliabilityRank(right.source) ||
        left.index - right.index,
    )
    .map((entry) => entry.source);
}

/**
 * Seletor manual de fonte reproduzível/legível (Catálogo → Stream/Reader).
 *
 * Mostra somente provedores reais encontrados pelo backend; nunca oferece o
 * provedor de catálogo como fonte de play/leitura. As opções são ordenadas por
 * confiabilidade (`validated` > `pending` > `failed`) e exibem o nome do
 * espelho de origem. Botões têm alvo mínimo de 44px e quebram em linhas para
 * não gerar overflow horizontal no mobile.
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

  const orderedSources = sortSourcesByReliability(sources);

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
              "Escolha de qual provedor o Mythra deve buscar os episódios, streams ou páginas. Fontes validadas aparecem primeiro."}
          </p>
        </div>
      </div>

      <div
        role="radiogroup"
        aria-label={label}
        className="mt-3.5 flex flex-wrap gap-2"
      >
        {orderedSources.map((source) => {
          const selected = source.provider_id === selectedProviderId;
          const mirrorName = source.mirror_name?.trim() || null;
          const validationStatus = source.validation_status ?? null;
          const mainLabel = mirrorName || source.provider_name;
          const showProviderLine = Boolean(mirrorName && mirrorName !== source.provider_name);
          return (
            <button
              key={`${source.provider_id}:${source.media.id}`}
              type="button"
              role="radio"
              aria-checked={selected}
              data-validation-status={validationStatus ?? undefined}
              data-mirror-id={source.mirror_id ?? undefined}
              disabled={busy}
              title={
                source.media.title && source.media.title !== source.media.id
                  ? `${mainLabel} — ${source.media.title}`
                  : `${mainLabel} (${source.provider_name})`
              }
              onClick={() => onSelect(source.provider_id)}
              className={cn(
                "inline-flex min-h-11 max-w-full items-center gap-2 rounded border px-3 py-2 text-left text-xs font-semibold transition focus-visible:outline-offset-2 disabled:cursor-wait disabled:opacity-60",
                selected
                  ? "border-white bg-white text-black shadow-glow-sm"
                  : "border-white/60 bg-black/40 text-white/80 hover:border-white hover:text-white",
              )}
            >
              <span className="flex min-w-0 flex-col gap-0.5">
                <span className="flex min-w-0 items-center gap-1.5">
                  <span className="truncate">{mainLabel}</span>
                  {validationStatus && (
                    <span
                      className={cn(
                        "shrink-0 rounded-sm border px-1.5 py-0.5 text-[9px] font-bold uppercase tracking-wider",
                        selected && validationStatus === "validated"
                          ? "border-black/30 bg-black/10 text-black/70"
                          : STATUS_CLASS[validationStatus] ?? STATUS_CLASS.pending,
                      )}
                    >
                      {STATUS_LABEL[validationStatus] ?? validationStatus}
                    </span>
                  )}
                </span>
                <span
                  className={cn(
                    "truncate text-[10px] font-medium normal-case",
                    selected ? "text-black/65" : "text-white/45",
                  )}
                >
                  {showProviderLine ? `${source.provider_name} · ` : ""}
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
