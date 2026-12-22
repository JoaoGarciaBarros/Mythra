import {
  Film,
  Heart,
  Home,
  LoaderCircle,
  Search,
  Settings,
  Sparkles,
  Tv,
  Wifi,
  WifiOff,
} from "lucide-react";
import type { LucideIcon } from "lucide-react";

import { cn } from "../lib/cn";
import { MythraLogo } from "./MythraLogo";

export type NavTab =
  | "home"
  | "movies"
  | "series"
  | "anime"
  | "favorites"
  | "search"
  | "plugins"
  | "downloads";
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
  { tab: "movies", href: "#/search?type=movie", label: "Filmes", icon: Film },
  { tab: "series", href: "#/search?type=series", label: "Séries", icon: Tv },
  { tab: "anime", href: "#/search?type=anime", label: "Animes", icon: Sparkles },
  { tab: "favorites", href: "#/favorites", label: "Favoritos", icon: Heart },
  { tab: "search", href: "#/search", label: "Buscar", icon: Search },
];

const NAV_ITEM_BASE =
 "inline-flex h-10 items-center gap-1.5 rounded-full border border-white px-3 text-[10px] font-medium uppercase tracking-wide transition xl:px-4 xl:text-xs";

/**
 * Cabeçalho em 3 blocos sobre preto puro: marca à esquerda, navegação em pills
 * no centro e ações (indicador API + Configurações) à direita. A aba ativa usa
 * o estilo invertido (fundo branco/texto preto) e as inativas ficam pretas com
 * borda e texto brancos. Em telas menores a navegação migra para a barra
 * inferior fixa.
 */
export default function Navbar({ activeTab, apiStatus, apiVersion, apiError }: NavbarProps) {
  const statusTitle =
    apiStatus === "online"
      ? `Backend conectado${apiVersion ? ` · mythra-core v${apiVersion}` : ""}`
      : apiStatus === "checking"
        ? "Verificando /api/health…"
        : apiError?.trim()
          ? `Backend indisponível — ${apiError.trim()}`
          : "Backend indisponível — inicie o mythra_server na porta 8787";

  return (
    <>
      <header className="app-header fixed inset-x-0 top-0 z-50 border-b border-white/25 bg-[#0A0A0A]">
        <div className="mx-auto flex h-[var(--header-height)] max-w-[1700px] items-center justify-between gap-3 px-4 sm:px-6 lg:px-10">
          <a
            href="#/"
            className="group flex shrink-0 items-center gap-2.5 bg-transparent focus-visible:outline-offset-4"
            aria-label="Mythra — ir para o início"
          >
            <MythraLogo className="h-8 w-auto sm:h-11" />
            <span className="text-lg font-normal uppercase tracking-[0.16em] text-white sm:text-2xl">
              MYTHRA
            </span>
          </a>

          <nav
            aria-label="Navegação principal"
            className="hidden min-w-0 items-center justify-center gap-1.5 min-[1150px]:flex xl:gap-2"
          >
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              const active = activeTab === item.tab;
              return (
                <a
                  key={item.tab}
                  href={item.href}
                  aria-current={active ? "page" : undefined}
                  className={cn(
                    NAV_ITEM_BASE,
                    active
                      ? "bg-white text-black hover:bg-white/90"
                      : "bg-[#0D0D0D] text-white hover:bg-white hover:text-black",
                  )}
                >
                  <Icon size={13} strokeWidth={active ? 2.2 : 1.8} aria-hidden="true" />
                  {item.label}
                </a>
              );
            })}
          </nav>

          <div className="flex shrink-0 items-center gap-2">
            {/* Indicador estático de status: não é botão/link e não tem ação. */}
            <div
              role="status"
              aria-label={statusTitle}
              title={statusTitle}
              className="flex h-11 w-11 shrink-0 cursor-default select-none flex-col items-center justify-center gap-0.5 rounded-full border border-white bg-[#0D0D0D]"
            >
              {apiStatus === "checking" ? (
                <LoaderCircle size={15} className="animate-spin text-white" aria-hidden="true" />
              ) : apiStatus === "online" ? (
                <Wifi size={15} strokeWidth={2.2} className="text-green-500" aria-hidden="true" />
              ) : (
                <WifiOff size={15} strokeWidth={2.2} className="text-red-500" aria-hidden="true" />
              )}
              <span className="text-[8px] font-bold uppercase leading-none tracking-wider text-white">
                API
              </span>
            </div>
            <a
              href="#/plugins"
              aria-label="Configurações e Extensões"
              title="Configurações e Extensões"
              className="inline-flex h-10 items-center gap-1.5 rounded-full border border-white bg-[#0D0D0D] px-3 text-[10px] font-semibold uppercase tracking-wider text-white transition hover:bg-white hover:text-black sm:px-3.5 sm:text-[11px]"
            >
              <Settings size={14} aria-hidden="true" />
              <span className="hidden sm:inline">Configurações</span>
            </a>
          </div>
        </div>
      </header>

      <nav
        aria-label="Navegação principal mobile"
        className="app-bottom-nav fixed inset-x-0 bottom-0 z-50 border-t border-white/25 bg-[#0A0A0A] min-[1150px]:hidden"
      >
        <div className="mx-auto flex h-[4.25rem] max-w-xl items-stretch justify-around gap-0.5 px-1">
          {NAV_ITEMS.map((item) => {
            const Icon = item.icon;
            const active = activeTab === item.tab;
            return (
              <a
                key={item.tab}
                href={item.href}
                aria-current={active ? "page" : undefined}
                className={cn(
 "my-1.5 flex min-h-12 min-w-0 flex-1 flex-col items-center justify-center gap-1 rounded-full px-0.5 text-[9px] font-medium uppercase tracking-wide transition",
                  active
                    ? "bg-white text-black"
                    : "text-white/65 hover:text-white active:text-white",
                )}
              >
                <Icon size={17} strokeWidth={active ? 2.2 : 1.7} aria-hidden="true" />
                <span className="truncate">{item.label}</span>
              </a>
            );
          })}
        </div>
      </nav>
    </>
  );
}
