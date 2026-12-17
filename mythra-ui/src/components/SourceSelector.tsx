import { Check, Layers, PowerOff, Radio } from "lucide-react";

import { cn } from "../lib/cn";
import type { SourceCandidate, ValidationStatus } from "../types/mythra";

export interface ProviderMirrorOption {
  /** Id do espelho/sub-provedor ou do provedor quando não há espelhos. */
  id: string;
  label: string;
  pluginId: string;
  pluginName: string;
  providerId?: string | null;
  enabled?: boolean;
  validationStatus?: ValidationStatus | null;
  status?: string | null;
  note?: string | null;
}

interface SourceSelectorProps {
  /** Ex.: "Fonte de reprodução" ou "Fonte de leitura". */
  label: string;
  description?: string;
  sources: SourceCandidate[];
  selectedProviderId: string | null;
  onSelect: (providerId: string) => void;
  /** Espelhos/provedores disponíveis para escolha manual (inclui "Todos (Auto)"). */
  mirrorOptions?: ProviderMirrorOption[];
  /** Espelho forçado manualmente; `null` representa "Todos (Auto)". */
  selectedMirrorId?: string | null;
  onSelectMirror?: (option: ProviderMirrorOption | null) => void;
  /** Texto claro do provedor/espelho atualmente ativo. */
  activeLabel?: string | null;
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

function fallbackOptionsFromSources(sources: SourceCandidate[]): ProviderMirrorOption[] {
  const ordered = sortSourcesByReliability(sources);
  const seen = new Set<string>();
  const options: ProviderMirrorOption[] = [];
  for (const source of ordered) {
    const id = (source.mirror_id || source.provider_id).trim();
    if (!id || seen.has(id)) {
      continue;
    }
    seen.add(id);
    options.push({
      id,
      label: source.mirror_name || source.provider_name,
      pluginId: source.provider_id,
      pluginName: source.provider_name,
      providerId: source.provider_id,
      enabled: true,
      validationStatus: source.validation_status ?? null,
    });
  }
  return options;
}

/**
 * Seletor manual de provedor/espelho (Catálogo → Stream/Reader).
 *
 * Oferece "Todos (Auto)" e cada espelho detectado nos diagnósticos/fontes.
 * A escolha é enviada ao backend (`?mirror=`), que consulta apenas o espelho
 * selecionado e relata o motivo exato no diagnóstico.
 */
export default function SourceSelector({
  label,
  description,
  sources,
  selectedProviderId,
  onSelect,
  mirrorOptions,
  selectedMirrorId = null,
  onSelectMirror,
  activeLabel,
  busy = false,
}: SourceSelectorProps) {
  if (sources.length === 0 && (!mirrorOptions || mirrorOptions.length === 0)) {
    return null;
  }

  const options =
    mirrorOptions && mirrorOptions.length > 0
      ? mirrorOptions
      : fallbackOptionsFromSources(sources);
  const autoSelected = !selectedMirrorId;
  const activeSource = sources.find((source) => source.provider_id === selectedProviderId) ?? null;
  const resolvedActiveLabel =
    activeLabel?.trim() ||
    (activeSource
      ? activeSource.mirror_name || activeSource.provider_name
      : autoSelected
        ? "Todos (Auto)"
        : options.find((option) => option.id === selectedMirrorId)?.label ?? null);

  return (
    <section className="panel p-4 sm:p-5" aria-label={label}>
      <div className="flex items-start gap-2.5">
        <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded border border-white/80 bg-white/10 text-white">
          <Layers size={17} aria-hidden="true" />
        </span>
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="text-sm font-bold uppercase tracking-wider text-white/85">{label}</h2>
            {resolvedActiveLabel && (
              <span className="inline-flex items-center gap-1 rounded-sm border border-white bg-white px-2 py-0.5 text-[10px] font-bold uppercase tracking-wider text-black">
                <Radio size={10} aria-hidden="true" />
                Ativo: {resolvedActiveLabel}
              </span>
            )}
          </div>
          <p className="mt-1 text-xs leading-relaxed text-white/55">
            {description ??
              "Escolha \"Todos (Auto)\" ou force um provedor/espelho específico. A troca cancela requisições antigas e recarrega as fontes do provedor escolhido."}
          </p>
        </div>
      </div>

      <div
        role="radiogroup"
        aria-label={label}
        className="mt-3.5 flex flex-wrap gap-2"
      >
        <button
          type="button"
          role="radio"
          aria-checked={autoSelected}
          data-mirror-id=""
          disabled={busy}
          title="Consultar todos os espelhos ativos em paralelo (automático)"
          onClick={() => {
            if (onSelectMirror) {
              onSelectMirror(null);
            } else if (selectedProviderId) {
              onSelect(selectedProviderId);
            }
          }}
          className={cn(
            "inline-flex min-h-11 max-w-full items-center gap-2 rounded border px-3 py-2 text-left text-xs font-semibold transition focus-visible:outline-offset-2 disabled:cursor-wait disabled:opacity-60",
            autoSelected
              ? "border-white bg-white text-black shadow-glow-sm"
              : "border-white/60 bg-black/40 text-white/80 hover:border-white hover:text-white",
          )}
        >
          <span className="flex min-w-0 flex-col gap-0.5">
            <span className="flex min-w-0 items-center gap-1.5">
              <span className="truncate">Todos (Auto)</span>
              <span
                className={cn(
                  "shrink-0 rounded-sm border px-1.5 py-0.5 text-[9px] font-bold uppercase tracking-wider",
                  autoSelected
                    ? "border-black/30 bg-black/10 text-black/70"
                    : "border-white/60 bg-white/[0.04] text-white/70",
                )}
              >
                paralelo
              </span>
            </span>
            <span
              className={cn(
                "truncate text-[10px] font-medium normal-case",
                autoSelected ? "text-black/65" : "text-white/45",
              )}
            >
              Consulta todos os espelhos ativos
            </span>
          </span>
          {autoSelected && <Check size={15} className="shrink-0" aria-hidden="true" />}
        </button>

        {options.map((option) => {
          const selected = Boolean(selectedMirrorId && option.id === selectedMirrorId);
          const validationStatus = option.validationStatus ?? null;
          const disabled = Boolean(busy || option.enabled === false);
          const showPluginLine =
            Boolean(option.pluginName) &&
            option.pluginName !== option.label &&
            option.pluginName !== option.pluginId;
          return (
            <button
              key={`${option.pluginId}:${option.id}`}
              type="button"
              role="radio"
              aria-checked={selected}
              data-validation-status={validationStatus ?? undefined}
              data-mirror-id={option.id}
              disabled={disabled}
              title={
                option.note?.trim() ||
                `${option.label}${option.pluginName ? ` (${option.pluginName})` : ""}`
              }
              onClick={() => {
                if (onSelectMirror) {
                  onSelectMirror(option);
                } else if (option.providerId) {
                  onSelect(option.providerId);
                }
              }}
              className={cn(
                "inline-flex min-h-11 max-w-full items-center gap-2 rounded border px-3 py-2 text-left text-xs font-semibold transition focus-visible:outline-offset-2 disabled:cursor-not-allowed disabled:opacity-50",
                selected
                  ? "border-white bg-white text-black shadow-glow-sm"
                  : "border-white/60 bg-black/40 text-white/80 hover:border-white hover:text-white",
              )}
            >
              <span className="flex min-w-0 flex-col gap-0.5">
                <span className="flex min-w-0 items-center gap-1.5">
                  <span className="truncate">{option.label}</span>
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
                  {option.enabled === false && (
                    <span className="inline-flex shrink-0 items-center gap-0.5 rounded-sm border border-white/40 bg-white/[0.02] px-1.5 py-0.5 text-[9px] font-bold uppercase tracking-wider text-white/55">
                      <PowerOff size={9} aria-hidden="true" />
                      OFF
                    </span>
                  )}
                </span>
                <span
                  className={cn(
                    "truncate text-[10px] font-medium normal-case",
                    selected ? "text-black/65" : "text-white/45",
                  )}
                >
                  {showPluginLine ? `${option.pluginName} · ` : ""}
                  {option.id}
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

/** Cria opções de espelho a partir dos diagnósticos e fontes da resolução. */
export function buildMirrorOptions(
  diagnostics: Array<{
    plugin_id: string;
    plugin_name: string;
    mirror_id: string;
    mirror_name: string;
    status: string;
    validation_status?: ValidationStatus | null;
    reason?: string | null;
  }>,
  sources: SourceCandidate[],
  existing: ProviderMirrorOption[] = [],
): ProviderMirrorOption[] {
  const merged = new Map<string, ProviderMirrorOption>();
  for (const option of existing) {
    merged.set(`${option.pluginId}:${option.id}`, option);
  }
  for (const diagnostic of diagnostics) {
    const key = `${diagnostic.plugin_id}:${diagnostic.mirror_id}`;
    const enabled = diagnostic.status !== "ignored_off";
    const existingOption = merged.get(key);
    merged.set(key, {
      id: diagnostic.mirror_id,
      label: diagnostic.mirror_name || diagnostic.mirror_id,
      pluginId: diagnostic.plugin_id,
      pluginName: diagnostic.plugin_name || diagnostic.plugin_id,
      providerId: existingOption?.providerId ?? null,
      enabled,
      validationStatus: diagnostic.validation_status ?? null,
      status: diagnostic.status,
      note: existingOption?.note ?? diagnostic.reason ?? null,
    });
  }
  for (const source of sortSourcesByReliability(sources)) {
    const id = (source.mirror_id || source.provider_id).trim();
    if (!id) {
      continue;
    }
    const key = `${source.provider_id}:${id}`;
    const existingOption = merged.get(key);
    merged.set(key, {
      id,
      label: source.mirror_name || source.provider_name || id,
      pluginId: source.provider_id,
      pluginName: source.provider_name || source.provider_id,
      providerId: source.provider_id,
      enabled: existingOption?.enabled ?? true,
      validationStatus: source.validation_status ?? existingOption?.validationStatus ?? null,
      status: existingOption?.status ?? "ok",
      note: existingOption?.note ?? null,
    });
  }
  // Também aceita opções de provedores sem espelhos (ex.: provedor nativo).
  for (const source of sortSourcesByReliability(sources)) {
    if (source.mirror_id) {
      continue;
    }
    const key = `${source.provider_id}:${source.provider_id}`;
    if (!merged.has(key)) {
      merged.set(key, {
        id: source.provider_id,
        label: source.provider_name || source.provider_id,
        pluginId: source.provider_id,
        pluginName: source.provider_name || source.provider_id,
        providerId: source.provider_id,
        enabled: true,
        validationStatus: source.validation_status ?? null,
        status: "ok",
      });
    }
  }
  return Array.from(merged.values()).filter((option) => option.enabled !== false);
}
