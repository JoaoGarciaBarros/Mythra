import type { ReactNode } from "react";
import type { LucideIcon } from "lucide-react";

import { cn } from "../lib/cn";

export interface StatusPanelProps {
  tone?: "neutral" | "error";
  icon: LucideIcon;
  title: string;
  description: string;
  action?: ReactNode;
  className?: string;
}

/**
 * Painel central para estados vazios, erros e mensagens de carregamento sem
 * dados, no visual monocromático do redesign.
 */
export default function StatusPanel({
  tone = "neutral",
  icon: Icon,
  title,
  description,
  action,
  className,
}: StatusPanelProps) {
  const isError = tone === "error";
  return (
    <div
      className={cn(
        "flex flex-col items-center justify-center gap-3 rounded-2xl border border-white/25 bg-[#141414] px-6 py-10 text-center sm:py-12",
        isError && "border-white/60 bg-[#141414]",
        className,
      )}
      role={isError ? "alert" : undefined}
    >
      <span
        className={cn(
          "flex h-12 w-12 items-center justify-center rounded-full border",
          isError
            ? "border-white bg-white text-black"
            : "border-white/30 bg-[#0A0A0A] text-white",
        )}
      >
        <Icon size={20} aria-hidden="true" />
      </span>
      <div className="max-w-md space-y-1.5">
        <h3 className="text-base font-semibold text-white">{title}</h3>
        <p className="text-sm leading-relaxed text-muted">{description}</p>
      </div>
      {action && <div className="mt-1">{action}</div>}
    </div>
  );
}
