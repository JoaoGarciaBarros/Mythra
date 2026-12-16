import type { ReactNode } from "react";
import type { LucideIcon } from "lucide-react";

import { cn } from "../lib/cn";
import { MythraMonogram } from "./MythraLogo";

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
 * dados. Compartilhado entre Home e Watch para manter a mesma linguagem visual.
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
        "panel flex flex-col items-center justify-center gap-3 px-5 py-10 text-center sm:py-12",
        isError && "border-white bg-white/[0.06]",
        className,
      )}
      role={isError ? "alert" : undefined}
    >
      <span
        className={cn(
          "flex h-14 w-14 items-center justify-center rounded-md border",
          isError
            ? "border-white bg-white text-black"
            : "border-white/80 bg-white/10 text-white",
        )}
      >
        <MythraMonogram className="h-9 w-9 animate-pulse" strokeWidth={2.4} />
      </span>
      <div className="max-w-md space-y-1.5">
        <h3 className="flex items-center justify-center gap-2 text-base font-semibold text-white">
          <Icon size={15} className="shrink-0 text-white/55" aria-hidden="true" />
          {title}
        </h3>
        <p className="text-sm leading-relaxed text-white/65">{description}</p>
      </div>
      {action && <div className="mt-1">{action}</div>}
    </div>
  );
}
