import { Download, Heart, Home, LoaderCircle, Puzzle, Search, Wifi, WifiOff } from "lucide-react";
import type { LucideIcon } from "lucide-react";

import { cn } from "../lib/cn";
import { MythraMonogram } from "./MythraLogo";

export type NavTab = "home" | "search" | "favorites" | "plugins" | "downloads";
export type ApiStatus = "checking" | "online" | "offline";

interface NavbarProps {
  activeTab: NavTab | null;
  apiStatus: ApiStatus;
  apiVersion?: string | null;
  apiError?: string | null;
}

interface NavItem {
  tab: NavTab;
  href: string;
  label: string;
  icon: LucideIcon;
}

const NAV_ITEMS: NavItem[] = [
  { tab: "home", href: "#/", label: "Início", icon: Home },
  { tab: "search", href: "#/search", label: "Buscar", icon: Search },
  { tab: "downloads", href: "#/downloads", label: "Downloads", icon: Download },
  { tab: "favorites", href: "#/favorites", label: "Favoritos", icon: Heart },
  { tab: "plugins", href: "#/plugins", label: "Extensões", icon: Puzzle },
];

const STATUS_META: Record<
  ApiStatus,
  { label: string; dotClass: string; containerClass: string; icon: LucideIcon }
> = {
  checking: {
    label: "Verificando API",
    dotClass: "bg-white/60 animate-pulse",
    containerClass: "border-white/80 bg-black/80 backdrop-blur-sm text-white/80",
    icon: LoaderCircle,
  },
  online: {
    label: "API online",
    dotClass: "bg-white",
    containerClass: "border-white/80 bg-black/80 backdrop-blur-sm text-white",
    icon: Wifi,
  },
  offline: {
    label: "API offline",
    dotClass: "bg-white/40",
    containerClass: "border-white/80 bg-black/80 backdrop-blur-sm text-white/65",
    icon: WifiOff,
  },
};

/**
 * Cabeçalho fixo (desktop) + navegação inferior fixa (mobile).
 *
 * No mobile, os quatro destinos principais ficam em uma barra inferior com áreas
 * de toque de 56px, padrão confortável para WebViews/APK. No desktop, a mesma
 * navegação aparece em pills no topo.
 */
export default function Navbar({ activeTab, apiStatus, apiVersion, apiError }: NavbarProps) {
  const status = STATUS_META[apiStatus];
  const StatusIcon = status.icon;
  const statusTitle =
    apiStatus === "online"
      ? `Backend conectado${apiVersion ? ` · mythra-core v${apiVersion}` : ""}`
      : apiStatus === "checking"
        ? "Verificando /api/health..."
        : apiError?.trim()
          ? `Backend indisponível — ${apiError.trim()}`
          : "Backend indisponível — inicie o mythra_server na porta 8787";

  return (
    <>
      <header className="app-header fixed inset-x-0 top-0 z-50 border-b border-white/80 bg-black/80 backdrop-blur-sm">
        <div className="mx-auto flex h-16 max-w-[1600px] items-center justify-between gap-2 px-3 min-[380px]:gap-3 sm:px-6 lg:px-10">
          <a
            href="#/"
            className="group flex min-h-11 min-w-0 shrink items-center gap-2 rounded border border-white/40 px-2 py-1.5 opacity-100 transition duration-200 hover:border-white/80 hover:opacity-[0.85] focus-visible:border-white/80 focus-visible:opacity-[0.85]"
            aria-label="Mythra - ir para o início"
          >
            <MythraMonogram className="h-7 w-7 shrink-0 text-white" />
            <span className="truncate text-base font-semibold uppercase tracking-widest text-white min-[380px]:text-lg">
              MYTHRA
            </span>
          </a>

          <nav aria-label="Navegação principal" className="hidden items-center gap-1 md:flex">
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              const active = activeTab === item.tab;
              return (
                <a
                  key={item.tab}
                  href={item.href}
                  aria-current={active ? "page" : undefined}
                  className={cn(
                    "flex min-h-11 items-center gap-1.5 rounded-sm px-2.5 py-2 text-xs font-medium transition lg:gap-2 lg:px-4 lg:text-sm",
                    active
                      ? "bg-white text-black ring-1 ring-inset ring-white"
                      : "text-white/65 hover:bg-white/[0.05] hover:text-white",
                  )}
                >
                  <Icon size={16} strokeWidth={2.1} aria-hidden="true" />
                  {item.label}
                </a>
              );
            })}
          </nav>

          <div
            className={cn(
              "flex min-h-11 shrink-0 items-center gap-1.5 rounded-sm border px-2 py-1 text-[11px] font-semibold sm:gap-2 sm:px-3",
              status.containerClass,
            )}
            title={statusTitle}
            role="status"
            aria-live="polite"
          >
            {apiStatus === "checking" ? (
              <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
            ) : (
              <StatusIcon size={14} className="hidden sm:block" aria-hidden="true" />
            )}
            <span className="hidden sm:inline">{status.label}</span>
            <span className="sm:hidden">
              {apiStatus === "online" ? "Online" : apiStatus === "offline" ? "Offline" : "..."}
            </span>
            <span
              className={cn("h-1.5 w-1.5 shrink-0 rounded-full", status.dotClass)}
              aria-hidden="true"
            />
          </div>
        </div>
      </header>

      <nav
        aria-label="Navegação principal mobile"
        className="app-bottom-nav fixed inset-x-0 bottom-0 z-50 border-t border-white/80 bg-black/80 backdrop-blur-sm md:hidden"
      >
        <div className="relative mx-auto flex h-16 max-w-lg items-stretch justify-around px-1 sm:px-2">
          {/* Monograma 'M' como crista discreta no centro da barra inferior */}
          <span
            className="pointer-events-none absolute left-1/2 top-1/2 z-0 flex h-6 w-6 -translate-x-1/2 -translate-y-1/2 items-center justify-center text-white/35"
            aria-hidden="true"
          >
            <MythraMonogram className="h-6 w-6" strokeWidth={2.8} />
          </span>
          {NAV_ITEMS.map((item) => {
            const Icon = item.icon;
            const active = activeTab === item.tab;
            return (
              <a
                key={item.tab}
                href={item.href}
                aria-current={active ? "page" : undefined}
                className={cn(
                  "relative z-10 flex min-h-14 min-w-0 flex-1 flex-col items-center justify-center gap-1 rounded px-1 text-[11px] font-semibold transition",
                  active ? "text-white" : "text-white/50 active:text-white/85",
                )}
              >
                {active && (
                  <span
                    className="absolute top-0 h-0.5 w-8 rounded-sm bg-white"
                    aria-hidden="true"
                  />
                )}
                <span
                  className={cn(
                    "flex h-8 w-12 items-center justify-center rounded-sm transition",
                    active ? "bg-white text-black" : "bg-transparent",
                  )}
                >
                  <Icon size={20} strokeWidth={active ? 2.3 : 1.9} aria-hidden="true" />
                </span>
                {item.label}
              </a>
            );
          })}
        </div>
      </nav>
    </>
  );
}
