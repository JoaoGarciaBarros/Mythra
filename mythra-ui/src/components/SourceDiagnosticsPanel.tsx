import { useEffect, useRef, useState } from "react";
import {
  Check,
  CheckCircle2,
  ChevronDown,
  CircleAlert,
  Clock3,
  Copy,
  EyeOff,
  LoaderCircle,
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
  /** Provedor/espelho atualmente selecionado (exibido claramente no cabeçalho). */
  activeLabel?: string | null;
  /** Id do espelho ativo (destaca a linha correspondente). */
  activeMirrorId?: string | null;
  /** Texto auxiliar quando ainda não há nenhuma consulta. */
  emptyMessage?: string;
  className?: string;
  /**
   * Reexecuta a ação atual com `all=true` (sem early-exit/cooldown),
   * consultando todos os espelhos habilitados até o fim. Pode devolver a lista
   * completa de diagnósticos para atualização imediata do painel.
   */
  onTestAll?: () => Promise<MirrorDiagnostic[] | null | void>;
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
        className: "border-white/40 bg-[#121212] text-white/55",
      };
    case "failed":
      return {
        label: "Falhou",
        icon: CircleAlert,
        className: "border-white bg-[#202020] text-white",
      };
    case "empty":
      return {
        label: "Vazio",
        icon: RefreshCw,
        className: "border-white/70 bg-[#181818] text-white/80",
      };
    case "skipped":
      return {
        label: "Não consultado",
        icon: SkipForward,
        className: "border-white/40 bg-[#121212] text-white/55",
      };
    case "cooldown":
      return {
        label: "Em cooldown",
        icon: SkipForward,
        className: "border-white/40 bg-[#121212] text-white/55",
      };
    default:
      return {
        label: "Aguardando",
        icon: Clock3,
        className: "border-white/60 bg-[#151515] text-white/70",
      };
  }
}

function buildDiagnosticLog(diagnostics: MirrorDiagnostic[]): string {
  return diagnostics
    .map((diagnostic) => {
      const snippet = (diagnostic.response_snippet ?? diagnostic.reason ?? "")
        .replace(/\s+/g, " ")
        .slice(0, 300);
      return [
        `plugin_id=${diagnostic.plugin_id}`,
        `mirror_id=${diagnostic.mirror_id}`,
        `action=${diagnostic.action}`,
        `status=${diagnostic.status}`,
        `http_status=${diagnostic.http_status ?? "-"}`,
        `tempo_ms=${diagnostic.elapsed_ms}`,
        `url=${diagnostic.request_url?.trim() || "(nao requisitada)"}`,
        `erro_resposta=${snippet || "-"}`,
      ].join(" | ");
    })
    .join("\n");
}

async function copyTextToClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // tenta o fallback abaixo
  }
  try {
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "true");
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    const ok = document.execCommand("copy");
    textarea.remove();
    return ok;
  } catch {
    return false;
  }
}

function actionLabel(action: string): string {
  switch (action) {
    case "streams":
      return "streams";
    case "episodes":
      return "episódios";
    case "search":
      return "busca";
    default:
      return action || "consulta";
  }
}

/**
 * Painel colapsável "Diagnóstico de fontes" para as telas de reprodução.
 *
 * Mostra, sem precisar conectar ao PC, cada espelho consultado (ou ignorado por
 * estar OFF), o tempo em milissegundos, o status de validação e o motivo exato
 * de falha. O alvo de toque do cabeçalho tem no mínimo 44px.
 */
export default function SourceDiagnosticsPanel({
  diagnostics,
  title = "Diagnóstico de fontes",
  activeLabel,
  activeMirrorId,
  emptyMessage = "Nenhum espelho foi consultado ainda para esta mídia.",
  className,
  onTestAll,
}: SourceDiagnosticsPanelProps) {
  const [copyState, setCopyState] = useState<"idle" | "copied" | "error">("idle");
  const [testingAll, setTestingAll] = useState(false);
  const [testAllError, setTestAllError] = useState<string | null>(null);
  const [testAllDiagnostics, setTestAllDiagnostics] = useState<MirrorDiagnostic[] | null>(null);
  const copyTimerRef = useRef<number | undefined>(undefined);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (copyTimerRef.current !== undefined) {
        window.clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  useEffect(() => {
    setTestAllDiagnostics(null);
    setTestAllError(null);
  }, [diagnostics]);

  const shownDiagnostics = testAllDiagnostics ?? diagnostics;
  const consulted = shownDiagnostics.filter((item) => item.status !== "ignored_off").length;
  const ignored = shownDiagnostics.filter((item) => item.status === "ignored_off").length;
  const failed = shownDiagnostics.filter(
    (item) => item.status === "failed" || item.status === "empty",
  ).length;

  const handleTestAll = async () => {
    if (!onTestAll || testingAll) {
      return;
    }
    setTestingAll(true);
    setTestAllError(null);
    try {
      const result = await onTestAll();
      if (Array.isArray(result) && mountedRef.current) {
        setTestAllDiagnostics(result);
      }
    } catch (reason) {
      setTestAllError(
        reason instanceof Error
          ? reason.message
          : "Não foi possível testar todos os espelhos.",
      );
    } finally {
      setTestingAll(false);
    }
  };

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
          {activeLabel?.trim() && (
            <span className="hidden max-w-[11rem] truncate rounded-full border border-white bg-white px-2 py-0.5 text-[10px] font-bold uppercase tracking-wider text-black sm:inline">
              Ativo: {activeLabel.trim()}
            </span>
          )}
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
        {testAllError && (
          <p className="mb-2 rounded border border-white/60 bg-[#111111] px-2.5 py-2 text-[11px] text-white/85" role="alert">
            {testAllError}
          </p>
        )}
        {shownDiagnostics.length === 0 ? (
          <p className="px-1 py-1 text-xs leading-relaxed text-white/55">{emptyMessage}</p>
        ) : (
          <ul className="space-y-1.5">
            {shownDiagnostics.map((diagnostic) => {
              const visual = visualFor(diagnostic.status);
              const Icon = visual.icon;
              const active =
                Boolean(activeMirrorId && diagnostic.mirror_id === activeMirrorId) ||
                Boolean(activeLabel && diagnostic.mirror_name === activeLabel);
              const mirrorLabel =
                diagnostic.mirror_name && diagnostic.mirror_name !== diagnostic.mirror_id
                  ? `${diagnostic.mirror_name} (${diagnostic.mirror_id})`
                  : diagnostic.mirror_name || diagnostic.mirror_id || "espelho";
              return (
                <li
                  key={`${diagnostic.plugin_id}:${diagnostic.mirror_id}:${diagnostic.action}:${diagnostic.status}`}
                  className={cn(
 "rounded border px-2.5 py-2 text-[11px] leading-relaxed",
                    active
                      ? "border-white bg-[#202020]"
                      : "border-white/30 bg-[#121212]",
                  )}
                >
                  <div className="flex flex-wrap items-center gap-1.5">
                    <span
                      className={cn(
 "inline-flex items-center gap-1 rounded-full border px-1.5 py-0.5 text-[10px] font-bold uppercase tracking-wider",
                        visual.className,
                      )}
                    >
                      <Icon size={11} aria-hidden="true" />
                      {visual.label}
                    </span>
                    <span className="min-w-0 break-all font-mono font-semibold text-white/90">
                      {mirrorLabel}
                    </span>
                    {active && (
                      <span className="rounded-full border border-white bg-white px-1.5 py-0.5 text-[9px] font-bold uppercase tracking-wider text-black">
                        ativo
                      </span>
                    )}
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
                  {diagnostic.request_url && (
                    <p className="mt-1 break-all font-mono text-[10px] text-white/45">
                      URL: {diagnostic.request_url}
                    </p>
                  )}
                  {diagnostic.response_snippet && (
                    <p className="mt-1 break-words font-mono text-[10px] text-white/55">
                      Resposta/erro: {diagnostic.response_snippet.slice(0, 300)}
                    </p>
                  )}
                </li>
              );
            })}
          </ul>
        )}

        <div className="mt-3 flex flex-wrap items-center justify-end gap-2">
          {copyState === "copied" && (
            <span className="text-[11px] font-medium text-white/75" role="status">
              Log completo copiado para a área de transferência.
            </span>
          )}
          {copyState === "error" && (
            <span className="text-[11px] font-medium text-white/75" role="alert">
              Não foi possível copiar o log.
            </span>
          )}
          <button
            type="button"
            disabled={!onTestAll || testingAll}
            onClick={() => {
              void handleTestAll();
            }}
            className="inline-flex min-h-11 items-center gap-1.5 rounded-full border border-white bg-white px-3 text-[11px] font-bold text-black transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-40"
          >
            {testingAll ? (
              <LoaderCircle size={13} className="animate-spin" aria-hidden="true" />
            ) : (
              <RefreshCw size={13} aria-hidden="true" />
            )}
            {testingAll ? "Testando todos..." : "Testar todos (sem pular)"}
          </button>
          <button
            type="button"
            disabled={shownDiagnostics.length === 0}
            onClick={() => {
              void copyTextToClipboard(buildDiagnosticLog(shownDiagnostics)).then((ok) => {
                if (!mountedRef.current) {
                  return;
                }
                setCopyState(ok ? "copied" : "error");
                copyTimerRef.current = window.setTimeout(() => setCopyState("idle"), 2500);
              });
            }}
            className="inline-flex min-h-11 items-center gap-1.5 rounded-full border border-white/70 bg-[#181818] px-3 text-[11px] font-semibold text-white/85 transition hover:border-white hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-40"
          >
            {copyState === "copied" ? (
              <Check size={13} aria-hidden="true" />
            ) : (
              <Copy size={13} aria-hidden="true" />
            )}
            Copiar log completo
          </button>
          <a
            href="#/plugins"
            className="inline-flex min-h-11 items-center gap-1.5 rounded-full border border-white/70 bg-[#181818] px-3 text-[11px] font-semibold text-white/85 transition hover:border-white hover:bg-[#222222] hover:text-white"
          >
            <Puzzle size={13} aria-hidden="true" />
            Abrir Extensões
          </a>
        </div>
      </div>
    </details>
  );
}
