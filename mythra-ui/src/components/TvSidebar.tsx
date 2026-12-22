import { useRef, useState } from "react";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";
import { Heart, Home, LoaderCircle, Search, Settings, Wifi, WifiOff } from "lucide-react";
import type { LucideIcon } from "lucide-react";

import { cn } from "../lib/cn";
import { focusTvElement, TV_FOCUSABLE_SELECTOR } from "../lib/tvNavigation";
import type { ApiStatus } from "./Navbar";
import { MythraLogo } from "./MythraLogo";

export type TvSidebarKey = "home" | "search" | "favorites" | "plugins" | null;

interface TvSidebarProps {
  activeKey: TvSidebarKey;
  apiStatus: ApiStatus;
  apiVersion?: string | null;
  apiError?: string | null;
  onRetryApi: () => void;
}

interface SidebarItem {
  key: Exclude<TvSidebarKey, null>;
  label: string;
  href: string;
  icon: LucideIcon;
}

const SIDEBAR_ITEMS: SidebarItem[] = [
  { key: "home", label: "Início", href: "#/", icon: Home },
  { key: "search", label: "Pesquisar", href: "#/search", icon: Search },
  { key: "favorites", label: "Minha Lista", href: "#/favorites", icon: Heart },
];

const SETTINGS_ITEM: SidebarItem = {
  key: "plugins",
  label: "Ajustes",
  href: "#/plugins",
  icon: Settings,
};

/**
 * Sidebar retrátil do Modo TV (monocromática):
 * navegação vertical estrita por D-Pad, status real da API e sem blur pesado.
 */
export default function TvSidebar({
  activeKey,
  apiStatus,
  apiVersion,
  apiError,
  onRetryApi,
}: TvSidebarProps) {
  const [expanded, setExpanded] = useState(false);
  const asideRef = useRef<HTMLElement>(null);

  const apiLabel =
    apiStatus === "online"
      ? "API Online"
      : apiStatus === "checking"
        ? "API Verificando"
        : "API Offline";
  const statusTitle =
    apiStatus === "online"
      ? `API Online${apiVersion ? ` · mythra-core v${apiVersion}` : ""} · Enter para testar novamente`
      : apiStatus === "checking"
        ? "Verificando API local…"
        : `API Offline${apiError?.trim() ? ` — ${apiError.trim()}` : ""} · Enter para testar novamente`;
  const statusDotClass =
    apiStatus === "online"
      ? "bg-emerald-400"
      : apiStatus === "checking"
        ? "animate-pulse bg-white"
        : "bg-red-500";

  // Up/Down ficam travados nos itens da sidebar (sem escapar para topbar/conteúdo).
  // Right leva o foco deterministicamente para o conteúdo principal.
  const handleKeyDown = (event: ReactKeyboardEvent<HTMLElement>) => {
    if (
      event.key !== "ArrowUp" &&
      event.key !== "ArrowDown" &&
      event.key !== "ArrowRight" &&
      event.key !== "ArrowLeft"
    ) {
      return;
    }
    const container = asideRef.current;
    if (!container) return;

    if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      const items = Array.from(
        container.querySelectorAll<HTMLElement>("[data-tv-sidebar-nav='true']"),
      );
      if (items.length === 0) return;
      event.preventDefault();
      event.stopPropagation();
      const active = document.activeElement instanceof HTMLElement ? document.activeElement : null;
      const currentIndex = active ? items.indexOf(active) : -1;
      const delta = event.key === "ArrowDown" ? 1 : -1;
      const nextIndex =
        currentIndex === -1
          ? delta > 0
            ? 0
            : items.length - 1
          : Math.min(items.length - 1, Math.max(0, currentIndex + delta));
      const target = items[nextIndex];
      if (target && target !== active) {
        focusTvElement(target);
      }
      return;
    }

    if (event.key === "ArrowRight") {
      event.preventDefault();
      event.stopPropagation();
      const main = document.querySelector<HTMLElement>("main");
      const target =
        main?.querySelector<HTMLElement>("[data-tv-autofocus='true']") ??
        main?.querySelector<HTMLElement>(TV_FOCUSABLE_SELECTOR) ??
        null;
      if (target) {
        focusTvElement(target);
      }
      return;
    }

    // ArrowLeft no limite esquerdo não deve escapar da sidebar.
    event.preventDefault();
    event.stopPropagation();
  };

  const renderItem = (item: SidebarItem) => {
    const Icon = item.icon;
    const active = activeKey === item.key;
    return (
      <a
        key={item.key}
        href={item.href}
        title={!expanded ? item.label : undefined}
        aria-current={active ? "page" : undefined}
        data-focusable="true"
        data-tv-sidebar-item="true"
        data-tv-sidebar-nav="true"
        data-tv-sidebar-active={active ? "true" : undefined}
        className={cn(
          "tv-sidebar-item group relative flex h-12 w-full shrink-0 items-center rounded-2xl text-sm font-semibold transition-colors duration-150 focus:outline-none",
          expanded ? "gap-3 px-4" : "justify-center px-0",
          active ? "bg-white/10 text-white" : "text-white/60 hover:bg-white/[0.06] hover:text-white",
        )}
      >
        <span
          aria-hidden="true"
          className={cn(
            "absolute left-0 top-1/2 h-7 w-[3px] -translate-y-1/2 rounded-r-full bg-white transition-opacity duration-150",
            active ? "opacity-100" : "opacity-0",
          )}
        />
        <Icon
          size={20}
          strokeWidth={active ? 2.2 : 1.8}
          className="shrink-0 text-current"
          aria-hidden="true"
        />
        <span
          className={cn(
            "overflow-hidden whitespace-nowrap transition-opacity duration-150",
            expanded ? "ml-0 w-auto opacity-100" : "w-0 opacity-0",
          )}
        >
          {item.label}
        </span>
      </a>
    );
  };

  return (
    <aside
      ref={asideRef}
      data-tv-sidebar="true"
      aria-label="Navegação principal do Modo TV"
      onKeyDown={handleKeyDown}
      className={cn(
        "tv-sidebar fixed inset-y-0 left-0 z-[60] flex flex-col overflow-hidden border-r border-white/20 bg-[#0a0a0a] text-white transition-[width] duration-200 ease-out",
        expanded && "is-expanded",
      )}
      style={{
        paddingTop: "var(--safe-top)",
        paddingBottom: "var(--safe-bottom)",
        paddingLeft: "var(--safe-left)",
        width: expanded
          ? "calc(232px + var(--safe-left))"
          : "calc(76px + var(--safe-left))",
      }}
      onFocusCapture={() => setExpanded(true)}
      onBlurCapture={(event) => {
        const next = event.relatedTarget;
        if (!(next instanceof Node) || !event.currentTarget.contains(next)) {
          setExpanded(false);
        }
      }}
    >
      <a
        href="#/"
        tabIndex={-1}
        aria-hidden="true"
        data-tv-ignore-focus="true"
        className={cn(
          "mx-2 mt-3 flex h-16 shrink-0 items-center rounded-2xl",
          expanded ? "gap-3 px-3" : "justify-center px-0",
        )}
      >
        {expanded ? (
          <>
            <MythraLogo className="h-8 w-auto shrink-0" />
            <span className="whitespace-nowrap text-[15px] font-semibold uppercase tracking-[0.22em] text-white">
              MYTHRA
            </span>
          </>
        ) : (
          <span className="flex flex-col items-center gap-1">
            <MythraLogo className="h-7 w-7 shrink-0" />
            <span className="text-[8px] font-bold uppercase tracking-[0.18em] text-white/75">
              MYTHRA
            </span>
          </span>
        )}
      </a>

      <nav className="mt-4 flex min-h-0 flex-1 flex-col gap-1.5 px-2 pb-4" aria-label="Seções">
        {SIDEBAR_ITEMS.slice(0, 3).map(renderItem)}

        <button
          type="button"
          title={statusTitle}
          aria-label={`${apiLabel}. Pressione Enter para testar a conexão.`}
          aria-live="polite"
          data-focusable="true"
          data-tv-sidebar-item="true"
          data-tv-sidebar-nav="true"
          onClick={onRetryApi}
          className={cn(
            "tv-sidebar-item relative flex h-12 w-full shrink-0 items-center rounded-2xl text-sm font-semibold text-white/60 transition-colors duration-150 hover:bg-white/[0.06] hover:text-white focus:outline-none",
            expanded ? "gap-3 px-4" : "flex-col justify-center gap-0.5 px-0",
          )}
        >
          <span className="relative flex h-5 w-5 shrink-0 items-center justify-center">
            {apiStatus === "online" ? (
              <Wifi size={17} className="text-white/80" aria-hidden="true" />
            ) : apiStatus === "offline" ? (
              <WifiOff size={17} className="text-white/80" aria-hidden="true" />
            ) : (
              <LoaderCircle size={17} className="animate-spin text-white/80" aria-hidden="true" />
            )}
            <span
              aria-hidden="true"
              className={cn(
                "absolute -right-0.5 -top-0.5 h-2 w-2 rounded-full ring-2 ring-[#0a0a0a]",
                statusDotClass,
              )}
            />
          </span>
          <span
            className={cn(
              "overflow-hidden whitespace-nowrap",
              expanded
                ? "ml-0 w-auto opacity-100"
                : "text-[8px] font-bold uppercase tracking-[0.12em] text-white/55",
            )}
          >
            {expanded ? apiLabel : "API"}
          </span>
        </button>

        {renderItem(SETTINGS_ITEM)}
      </nav>

      <div className="px-3 pb-3">
        <div
          className={cn(
            "overflow-hidden whitespace-nowrap rounded-xl border border-white/15 bg-[#111111] text-[10px] leading-relaxed text-white/40 transition-opacity duration-150",
            expanded ? "px-3 py-2 opacity-100" : "h-0 border-0 p-0 opacity-0",
          )}
        >
          Mythra TV · D-Pad / Controle remoto
        </div>
      </div>
    </aside>
  );
}
