import {
  CheckCircle2,
  ChevronDown,
  CircleAlert,
  Clock3,
  EyeOff,
  Puzzle,
  RefreshCw,
  SkipForward,
} from "lucide-react";

import { cn } from "../lib/cn";
import type { MirrorDiagnostic } from "../types/mythra";

export interface SourceDiagnosticsPanelProps {
  diagnostics: MirrorDiagnostic[];
  /** Título exibido no cabeçalho colapsável. */
  title?: string;
  /** Texto auxiliar quando ainda não há nenhuma consulta. */
  emptyMessage?: string;
  className?: string;
}

const VALIDATION_LABEL: Record<string, string> = {
  validated: "validado",
  pending: "a validar",
  failed: "falhou",
};

interface DiagnosticVisual {
  label: string;
  icon: typeof CheckCircle2;
  className: string;
}

function visualFor(status: string): DiagnosticVisual {
  switch (status) {
    case "ok":
      return {
        label: "OK",
        icon: CheckCircle2,
        className: "border-white bg-white text-black",
      };
    case "ignored_off":
      return {
        label: "Ignorado (OFF)",
        icon: EyeOff,
        className: "border-white/40 bg-white/[0.02] text-white/55",
      };
    case "failed":
      return {
        label: "Falhou",
        icon: CircleAlert,
        className: "border-white bg-white/[0.08] text-white",
      };
    case "empty":
      return {
        label: "Vazio",
        icon: RefreshCw,
        className: "border-white/70 bg-white/[0.04] text-white/80",
      };
    case "skipped":
      return {
        label: "Não consultado",
        icon: SkipForward,
        className: "border-white/40 bg-white/[0.02] text-white/55",
      };
    default:
      return {
        label: "Aguardando",
        icon: Clock3,
        className: "border-white/60 bg-white/[0.03] text-white/70",
      };
  }
}

function actionLabel(action: string): string {
  switch (action) {
    case "streams":
      return "streams";
    case "pages":
      return "páginas";
    case "chapters":
      return "capítulos";
    case "episodes":
      return "episódios";
    case "search":
      return "busca";
    default:
      return action || "consulta";
  }
}

/**
 * Painel colapsável "Diagnóstico de fontes" para as telas Watch/Read.
 *
 * Mostra, sem precisar conectar ao PC, cada espelho consultado (ou ignorado por
 * estar OFF), o tempo em milissegundos, o status de validação e o motivo exato
 * de falha. O alvo de toque do cabeçalho tem no mínimo 44px.
 */
export default function SourceDiagnosticsPanel({
  diagnostics,
  title = "Diagnóstico de fontes",
  emptyMessage = "Nenhum espelho foi consultado ainda para esta mídia.",
  className,
}: SourceDiagnosticsPanelProps) {
  const consulted = diagnostics.filter((item) => item.status !== "ignored_off").length;
  const ignored = diagnostics.filter((item) => item.status === "ignored_off").length;
  const failed = diagnostics.filter(
    (item) => item.status === "failed" || item.status === "empty",
  ).length;

  return (
    <details
      className={cn(
        "panel group overflow-hidden text-white [&_summary::-webkit-details-marker]:hidden",
        className,
      )}
    >
      <summary className="flex min-h-11 cursor-pointer list-none items-center justify-between gap-3 px-4 py-2.5 focus-visible:outline-offset-[-3px]">
        <span className="flex min-w-0 items-center gap-2">
          <Puzzle size={15} className="shrink-0 text-white/80" aria-hidden="true" />
          <span className="truncate text-xs font-bold uppercase tracking-wider text-white/85">
            {title}
          </span>
        </span>
        <span className="flex shrink-0 items-center gap-2">
          <span className="hidden text-[10px] font-medium text-white/55 min-[380px]:inline">
            {consulted} espelho(s) · {ignored} OFF · {failed} falha(s)
          </span>
          <ChevronDown
            size={16}
            className="text-white/60 transition group-open:rotate-180"
            aria-hidden="true"
          />
        </span>
      </summary>

      <div className="border-t border-white/30 px-3 py-3 sm:px-4">
        {diagnostics.length === 0 ? (
          <p className="px-1 py-1 text-xs leading-relaxed text-white/55">{emptyMessage}</p>
        ) : (
          <ul className="space-y-1.5">
            {diagnostics.map((diagnostic) => {
              const visual = visualFor(diagnostic.status);
              const Icon = visual.icon;
              const mirrorLabel =
                diagnostic.mirror_name && diagnostic.mirror_name !== diagnostic.mirror_id
                  ? `${diagnostic.mirror_name} (${diagnostic.mirror_id})`
                  : diagnostic.mirror_name || diagnostic.mirror_id || "espelho";
              return (
                <li
                  key={`${diagnostic.plugin_id}:${diagnostic.mirror_id}:${diagnostic.action}:${diagnostic.status}`}
                  className="rounded border border-white/30 bg-white/[0.02] px-2.5 py-2 text-[11px] leading-relaxed"
                >
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span
                      className={cn(
                        "inline-flex items-center gap-1 rounded-sm border px-1.5 py-0.5 text-[10px] font-bold uppercase tracking-wider",
                        visual.className,
                      )}
                    >
                      <Icon size={11} aria-hidden="true" />
                      {visual.label}
                    </span>
                    <span className="min-w-0 break-all font-mono font-semibold text-white/90">
                      {mirrorLabel}
                    </span>
                    <span className="text-white/40" aria-hidden="true">
                      ·
                    </span>
                    <span className="text-white/55">{diagnostic.plugin_name || diagnostic.plugin_id}</span>
                    <span className="ml-auto shrink-0 whitespace-nowrap font-mono tabular-nums text-white/75">
                      {diagnostic.elapsed_ms} ms
                    </span>
                  </div>
                  <div className="mt-1 flex flex-wrap items-center gap-x-2 gap-y-1 text-[10px] text-white/50">
                    <span>Ação: {actionLabel(diagnostic.action)}</span>
                    {diagnostic.validation_status && (
                      <span>
                        Validação:{" "}
                        {VALIDATION_LABEL[diagnostic.validation_status] ??
                          diagnostic.validation_status}
                      </span>
                    )}
                    {diagnostic.http_status != null && (
                      <span>HTTP {diagnostic.http_status}</span>
                    )}
                  </div>
                  {diagnostic.reason && (
                    <p className="mt-1 break-words text-white/70">{diagnostic.reason}</p>
                  )}
                </li>
              );
            })}
          </ul>
        )}

        <div className="mt-3 flex justify-end">
          <a
            href="#/plugins"
            className="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-white/70 bg-white/[0.04] px-3 text-[11px] font-semibold text-white/85 transition hover:border-white hover:bg-white/10 hover:text-white"
          >
            <Puzzle size={13} aria-hidden="true" />
            Abrir Extensões
          </a>
        </div>
      </div>
    </details>
  );
}
