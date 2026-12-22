import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { KeyboardEvent as ReactKeyboardEvent } from "react";
import { CircleAlert, LoaderCircle, RefreshCw, SearchX, Trash2 } from "lucide-react";

import { cn } from "../lib/cn";
import { filterTvCatalogProviders } from "../lib/tvProviderFilter";
import { focusTvElement } from "../lib/tvNavigation";
import { TV_SEARCH_FILTERS, type TvSearchFilter } from "../lib/tvTypes";
import type { ContinueEntry } from "../lib/homePreload";
import {
  addTvRecentItem,
  persistTvRecentItems,
  readTvRecentItems,
} from "../lib/tvSearchHistory";
import type {
  MediaItem,
  MediaType,
  ProviderInfo,
  WatchProgress,
} from "../types/mythra";
import TvKeyboard from "./TvKeyboard";
import TvPosterCard from "./TvPosterCard";

export interface TvSearchCatalogState {
  key: string;
  status: "loading" | "ready" | "error";
  items: MediaItem[];
  error: string | null;
  page: number;
  loadingMore: boolean;
  exhausted: boolean;
  loadMoreError: string | null;
}

export interface TvSearchPageProps {
  initialQuery: string;
  mediaType?: MediaType;
  tvFilter?: TvSearchFilter;
  catalog: TvSearchCatalogState;
  continueEntries: ContinueEntry[];
  highlights: MediaItem[];
  onSearch: (query: string, mediaType?: MediaType, tvFilter?: TvSearchFilter) => void;
  onOpenMedia: (item: MediaItem) => void;
  onOpenProgress: (progress: WatchProgress, providerId: string) => void;
  onToggleFavorite: (item: MediaItem) => void;
  favoriteIds: Set<string>;
  favoriteButtonPending: (id: string) => boolean;
  compatibleProviders: ProviderInfo[];
  selectedProvider: string;
  onSelectProvider: (providerId: string) => void;
  onReload: () => void;
  onLoadMore: () => void;
}

const SEARCH_DEBOUNCE_MS = 180;

function deriveFilter(
  mediaType: MediaType | undefined,
  tvFilter: TvSearchFilter | undefined,
): TvSearchFilter {
  if (tvFilter) return tvFilter;
  if (mediaType === "anime") return "anime";
  if (mediaType === "movie" || mediaType === "series") return "video";
  return "all";
}

function apiTypeFor(
  filter: TvSearchFilter,
  trimmedQuery: string,
  currentMediaType: MediaType | undefined,
): MediaType | undefined {
  if (filter === "anime") return "anime";
  if (filter === "video") {
    if (trimmedQuery) return undefined;
    return currentMediaType === "series" ? "series" : "movie";
  }
  return undefined;
}

function routeFilter(filter: TvSearchFilter): TvSearchFilter | undefined {
  return filter === "all" ? undefined : filter;
}

/**
 * Tela de busca split-screen do Modo TV em preto e branco:
 * - esquerda (~39%): título, campo visual em pílula e teclado D-Pad 6x6;
 * - direita (~61%): grade 3 colunas de cards verticais 3:4 (pesquisas recentes
 *   / sugestões do catálogo ou resultados em tempo real).
 */
export default function TvSearchPage({
  initialQuery,
  mediaType,
  tvFilter,
  catalog,
  continueEntries,
  highlights,
  onSearch,
  onOpenMedia,
  onOpenProgress,
  onToggleFavorite,
  favoriteIds,
  favoriteButtonPending,
  compatibleProviders,
  selectedProvider,
  onSelectProvider,
  onReload,
  onLoadMore,
}: TvSearchPageProps) {
  const filter = deriveFilter(mediaType, tvFilter);
  const [queryInput, setQueryInput] = useState(initialQuery);
  const [recentItems, setRecentItems] = useState<MediaItem[]>(() => readTvRecentItems());
  const [providerDrawerOpen, setProviderDrawerOpen] = useState(false);
  const lastSubmittedRef = useRef(initialQuery.trim());

  // Sincroniza quando a rota muda externamente (ex.: sidebar ou link direto).
  useEffect(() => {
    const next = initialQuery.trim();
    if (next === lastSubmittedRef.current) {
      return;
    }
    lastSubmittedRef.current = next;
    setQueryInput(initialQuery);
  }, [initialQuery]);

  // Busca em tempo real com debounce curto.
  useEffect(() => {
    const trimmed = queryInput.trim();
    if (trimmed === lastSubmittedRef.current) {
      return;
    }
    const timer = window.setTimeout(() => {
      lastSubmittedRef.current = trimmed;
      if (trimmed) {
        onSearch(
          trimmed,
          apiTypeFor(filter, trimmed, mediaType),
          routeFilter(filter),
        );
      } else if (filter === "all") {
        onSearch("", undefined, undefined);
      } else if (filter === "anime") {
        onSearch("", "anime", "anime");
      } else if (filter === "video") {
        onSearch("", mediaType === "series" ? "series" : "movie", "video");
      } else {
        onSearch("", undefined, filter);
      }
    }, SEARCH_DEBOUNCE_MS);
    return () => window.clearTimeout(timer);
  }, [queryInput, filter, mediaType, onSearch]);

  const rememberItem = useCallback((item: MediaItem) => {
    setRecentItems((previous) => addTvRecentItem(previous, item));
  }, []);

  // Teclado físico/USB: letras/dígitos digitados em qualquer ponto da tela
  // de busca (fora de campos editáveis) atualizam o termo visualmente.
  useEffect(() => {
    const handlePhysicalKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) {
        return;
      }
      if (event.key.length !== 1 || event.key === " ") {
        return;
      }
      const target = event.target;
      if (
        target instanceof HTMLElement &&
        (target.closest("[data-tv-search-input='true']") ||
          target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      event.preventDefault();
      const searchInput = document.querySelector<HTMLElement>("[data-tv-search-input='true']");
      if (searchInput && document.activeElement !== searchInput) {
        try {
          searchInput.focus({ preventScroll: true });
        } catch {
          searchInput.focus();
        }
      }
      setQueryInput((previous) => `${previous}${event.key}`);
    };
    window.addEventListener("keydown", handlePhysicalKey);
    return () => window.removeEventListener("keydown", handlePhysicalKey);
  }, []);

  const submitQuery = useCallback(
    (term: string, nextFilter: TvSearchFilter = filter) => {
      const trimmed = term.trim();
      lastSubmittedRef.current = trimmed;
      if (trimmed) {
        onSearch(
          trimmed,
          apiTypeFor(nextFilter, trimmed, mediaType),
          routeFilter(nextFilter),
        );
      } else if (nextFilter === "all") {
        onSearch("", undefined, undefined);
      } else if (nextFilter === "anime") {
        onSearch("", "anime", "anime");
      } else if (nextFilter === "video") {
        onSearch("", mediaType === "series" ? "series" : "movie", "video");
      } else {
        onSearch("", undefined, nextFilter);
      }
    },
    [filter, mediaType, onSearch],
  );

  const handleTextBoxKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.ctrlKey || event.metaKey || event.altKey) {
      return;
    }
    if (event.key === "Backspace") {
      if (queryInput.length === 0) {
        return;
      }
      event.preventDefault();
      event.stopPropagation();
      setQueryInput((previous) => previous.slice(0, -1));
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      const trimmed = queryInput.trim();
      if (trimmed) {
        submitQuery(trimmed);
      }
      return;
    }
    if (event.key.length === 1) {
      event.preventDefault();
      event.stopPropagation();
      setQueryInput((previous) => `${previous}${event.key}`);
    }
  };

  const handleFilterChange = (next: TvSearchFilter) => {
    if (next === filter) return;
    const trimmed = queryInput.trim();
    lastSubmittedRef.current = trimmed;
    if (next === "all") {
      onSearch(trimmed, undefined, undefined);
    } else if (next === "anime") {
      onSearch(trimmed, "anime", "anime");
    } else if (next === "video") {
      onSearch(
        trimmed,
        trimmed ? undefined : mediaType === "series" ? "series" : "movie",
        "video",
      );
    }
  };

  const handleClearRecent = () => {
    setRecentItems([]);
    persistTvRecentItems([]);
    window.setTimeout(() => {
      const firstKey = document.querySelector<HTMLElement>("[data-tv-key]");
      if (firstKey) focusTvElement(firstKey);
    }, 0);
  };

  const trimmedInput = queryInput.trim();
  const routeQuery = initialQuery.trim();
  const showRecent = trimmedInput.length === 0 && filter === "all" && !mediaType;
  const isSearchPending =
    trimmedInput.length > 0 &&
    (trimmedInput !== lastSubmittedRef.current || trimmedInput !== routeQuery);

  const continueByItem = useMemo(() => {
    const map = new Map<string, ContinueEntry>();
    for (const entry of continueEntries) {
      map.set(`${entry.item.provider_id}:${entry.item.id}`, entry);
      map.set(entry.item.id, entry);
      map.set(entry.progress.media_id, entry);
    }
    return map;
  }, [continueEntries]);

  const lookupContinue = useCallback(
    (item: MediaItem): ContinueEntry | undefined =>
      continueByItem.get(`${item.provider_id}:${item.id}`) ??
      continueByItem.get(item.id),
    [continueByItem],
  );

  const fallbackRecentItems = useMemo(() => {
    const seen = new Set<string>();
    const out: MediaItem[] = [];
    for (const item of [
      ...continueEntries.map((entry) => entry.item),
      ...highlights,
    ]) {
      const key = `${item.provider_id}:${item.id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      out.push(item);
      if (out.length >= 9) break;
    }
    return out;
  }, [continueEntries, highlights]);

  const recentWithPoster = useMemo(
    () => recentItems.filter((item) => Boolean(item.poster_url || item.banner_url)),
    [recentItems],
  );

  const recentCards = showRecent
    ? recentWithPoster.length > 0
      ? recentWithPoster.slice(0, 9)
      : fallbackRecentItems
    : [];

  const filteredItems = useMemo(() => {
    if (filter === "video") {
      return catalog.items.filter(
        (item) => item.media_type === "movie" || item.media_type === "series",
      );
    }
    if (filter === "anime") {
      return catalog.items.filter((item) => item.media_type === "anime");
    }
    return catalog.items;
  }, [catalog.items, filter]);

  const handleOpenItem = (item: MediaItem) => {
    rememberItem(item);
    const continueEntry = lookupContinue(item);
    if (continueEntry) {
      onOpenProgress(continueEntry.progress, continueEntry.providerId);
      return;
    }
    onOpenMedia(item);
  };

  const visibleProviders = filterTvCatalogProviders(compatibleProviders, true);
  const effectiveSelectedProvider = visibleProviders.some(
    (provider) => provider.id === selectedProvider,
  )
    ? selectedProvider
    : "";
  const selectedProviderName = effectiveSelectedProvider
    ? (visibleProviders.find((provider) => provider.id === effectiveSelectedProvider)?.name ??
      effectiveSelectedProvider)
    : "Todos";

  const closeProviderDrawer = () => {
    setProviderDrawerOpen(false);
    window.setTimeout(() => {
      const trigger = document.querySelector<HTMLElement>("[data-tv-provider-trigger='true']");
      if (trigger) focusTvElement(trigger);
    }, 30);
  };

  useEffect(() => {
    if (!providerDrawerOpen) return;
    const timer = window.setTimeout(() => {
      const target =
        document.querySelector<HTMLElement>("[data-tv-provider-selected='true']") ??
        document.querySelector<HTMLElement>("[data-tv-provider-option='true']");
      if (target) focusTvElement(target);
    }, 30);
    return () => window.clearTimeout(timer);
  }, [providerDrawerOpen]);

  const rightHasCards = showRecent
    ? recentCards.length > 0
    : catalog.status === "ready" && !isSearchPending && filteredItems.length > 0;
  const keyboardRightSelector = rightHasCards
    ? "[data-tv-search-right='true'] [data-tv-card='true']"
    : "[data-tv-search-right='true'] [data-tv-focusable='true']";

  return (
    <div className="tv-search-page grid h-[calc(var(--app-height,100dvh)-3.5rem)] min-h-0 grid-cols-[39%_61%] gap-6 overflow-hidden bg-black text-white">
      {/* Coluna esquerda: título, campo visual em pílula e teclado (100% visível, sem scroll) */}
      <section className="flex min-h-0 flex-col overflow-hidden pr-2">
        <p className="text-[10px] font-medium uppercase tracking-[0.2em] text-white/55">
          ENCONTRE SUA PRÓXIMA AVENTURA
        </p>
        <h1 className="mt-1.5 text-[clamp(1.5rem,3.4vh,2.4rem)] font-bold uppercase leading-none tracking-[0.02em] text-white">
          PESQUISAR
        </h1>

        <div className="mt-2.5">
          <div
            role="textbox"
            aria-label="Digite para pesquisar no MYTHRA"
            aria-live="polite"
            tabIndex={0}
            data-focusable="true"
            data-tv-search-input="true"
            onKeyDown={handleTextBoxKeyDown}
            onClick={(event) => event.currentTarget.focus()}
            className="flex min-h-11 w-full items-center gap-2 rounded-full border border-white/70 bg-black px-5 text-sm text-white outline-none transition focus:border-white"
          >
            {queryInput ? (
              <span className="min-w-0 flex-1 truncate font-medium">{queryInput}</span>
            ) : (
              <span className="min-w-0 flex-1 truncate text-white/45">
                Digite para pesquisar no MYTHRA...
              </span>
            )}
            <span
              aria-hidden="true"
              className="inline-block h-4 w-0.5 shrink-0 animate-pulse rounded-full bg-white/90"
            />
          </div>
          <p className="mt-1 px-1 text-[10px] leading-tight text-white/35">
            Use o controle remoto ou digite com teclado físico/USB.
          </p>
        </div>

        <TvKeyboard
          value={queryInput}
          onChange={setQueryInput}
          rightTargetSelector={keyboardRightSelector}
          className="mt-2.5"
        />
      </section>

      {/* Coluna direita: pesquisas recentes ou resultados */}
      <section
        data-tv-search-right="true"
        className="flex min-h-0 flex-col overflow-hidden border-l border-white/25 pl-6"
        aria-label="Pesquisas recentes e resultados"
      >
        {showRecent ? (
          <div className="no-scrollbar min-h-0 flex-1 overflow-y-auto pb-6 pr-1">
            <p className="text-[10px] font-medium uppercase tracking-[0.18em] text-white/45">
              Filmes, séries e animes
            </p>
            <h2 className="mt-1.5 text-2xl font-bold uppercase tracking-tight text-white">
              Pesquisas recentes
            </h2>

            {recentCards.length > 0 ? (
              <div className="mt-5 grid grid-cols-3 gap-3 sm:gap-4">
                {recentCards.map((item) => {
                  const entry = lookupContinue(item);
                  return (
                    <TvPosterCard
                      key={`${item.provider_id}:${item.id}`}
                      item={item}
                      progress={entry?.ratio ?? null}
                      isFavorite={favoriteIds.has(item.id)}
                      favoritePending={favoriteButtonPending(item.id)}
                      onOpen={() => handleOpenItem(item)}
                      onToggleFavorite={() => onToggleFavorite(item)}
                    />
                  );
                })}
              </div>
            ) : (
              <div className="mt-5 flex flex-col items-center justify-center gap-3 rounded-2xl border border-white/25 bg-[#111111] px-5 py-10 text-center">
                <SearchX size={26} className="text-white/50" aria-hidden="true" />
                <p className="max-w-md text-sm leading-relaxed text-white/55">
                  Nenhuma pesquisa recente ainda. Use o teclado ao lado para encontrar sua
                  próxima história.
                </p>
              </div>
            )}

            {recentItems.length > 0 && (
              <button
                type="button"
                data-focusable="true"
                onClick={handleClearRecent}
                className="mt-4 inline-flex min-h-10 items-center gap-2 rounded-full border border-white/35 bg-black px-4 text-[11px] font-medium uppercase tracking-[0.12em] text-white/55 transition hover:border-white hover:text-white focus:outline-none"
              >
                <Trash2 size={13} aria-hidden="true" />
                Limpar pesquisas recentes
              </button>
            )}
          </div>
        ) : (
          <>
            <div className="shrink-0 space-y-3 pb-4">
              <div className="flex flex-wrap items-end justify-between gap-2">
                <div className="min-w-0">
                  <p className="text-[10px] font-medium uppercase tracking-[0.18em] text-white/45">
                    Busca em tempo real
                  </p>
                  <h2 className="mt-1 text-xl font-bold uppercase tracking-tight text-white sm:text-2xl">
                    Resultados da busca
                  </h2>
                </div>
                <div className="flex flex-wrap items-center justify-end gap-2">
                  {catalog.status === "ready" && !isSearchPending && filteredItems.length > 0 && (
                    <span className="text-[11px] font-medium text-white/45">
                      {filteredItems.length}{" "}
                      {filteredItems.length === 1 ? "resultado" : "resultados"}
                    </span>
                  )}
                  <button
                    type="button"
                    data-focusable="true"
                    data-tv-provider-trigger="true"
                    onClick={() => setProviderDrawerOpen(true)}
                    className="inline-flex h-9 items-center rounded-full border border-white/45 bg-black px-4 text-[11px] font-semibold uppercase tracking-wide text-white/80 hover:border-white focus:bg-white focus:text-black focus:outline-none"
                  >
                    Provedor: {selectedProviderName}
                  </button>
                </div>
              </div>

              <div
                role="tablist"
                aria-label="Filtrar resultados por categoria"
                className="no-scrollbar flex items-center gap-2 overflow-x-auto py-0.5"
              >
                {TV_SEARCH_FILTERS.map((option) => {
                  const active = filter === option.id;
                  return (
                    <button
                      key={option.id}
                      type="button"
                      role="tab"
                      aria-selected={active}
                      data-focusable="true"
                      onClick={() => handleFilterChange(option.id)}
                      className={cn(
                        "inline-flex h-9 shrink-0 items-center rounded-full border px-3.5 text-[11px] font-medium uppercase tracking-[0.08em] transition focus:outline-none",
                        active
                          ? "border-white bg-white text-black"
                          : "border-white/40 bg-black text-white/60 hover:border-white hover:text-white",
                      )}
                    >
                      {option.label}
                    </button>
                  );
                })}
              </div>

            </div>

            <div className="no-scrollbar min-h-0 flex-1 overflow-y-auto pb-8 pr-1">
              {(catalog.status === "loading" || isSearchPending) && (
                <div className="grid grid-cols-3 gap-3 sm:gap-4">
                  {Array.from({ length: 6 }, (_, index) => (
                    <div
                      key={index}
                      className="aspect-[3/4] animate-pulse rounded-2xl border border-white/10 bg-[#1e1e1e]"
                    />
                  ))}
                </div>
              )}

              {catalog.status === "error" && !isSearchPending && (
                <div className="flex flex-col items-center justify-center gap-3 rounded-2xl border border-white/30 bg-[#111111] px-5 py-9 text-center">
                  <CircleAlert size={24} className="text-white/60" aria-hidden="true" />
                  <p className="max-w-md text-sm text-white/65">
                    {catalog.error ?? "Não foi possível concluir a busca."}
                  </p>
                  <button
                    type="button"
                    data-focusable="true"
                    onClick={onReload}
                    className="inline-flex items-center gap-2 rounded-full border border-white/60 bg-black px-4 py-2 text-xs font-medium uppercase tracking-wide text-white focus:outline-none"
                  >
                    <RefreshCw size={13} aria-hidden="true" />
                    Tentar novamente
                  </button>
                </div>
              )}

              {catalog.status === "ready" && !isSearchPending && filteredItems.length === 0 && (
                <div className="flex flex-col items-center justify-center gap-3 rounded-2xl border border-white/25 bg-[#111111] px-5 py-10 text-center">
                  <SearchX size={26} className="text-white/50" aria-hidden="true" />
                  <p className="max-w-md text-sm leading-relaxed text-white/55">
                    {trimmedInput ? (
                      <>
                        Nada encontrado para{" "}
                        <span className="font-semibold text-white">“{trimmedInput}”</span>.
                        Tente outro termo ou remova o filtro de categoria.
                      </>
                    ) : (
                      "Nenhum destaque disponível nesta categoria no momento."
                    )}
                  </p>
                </div>
              )}

              {catalog.status === "ready" && !isSearchPending && filteredItems.length > 0 && (
                <div className="space-y-4">
                  <div className="grid grid-cols-3 gap-3 sm:gap-4">
                    {filteredItems.map((item) => {
                      const entry = lookupContinue(item);
                      return (
                        <TvPosterCard
                          key={`${item.provider_id}:${item.id}`}
                          item={item}
                          progress={entry?.ratio ?? null}
                          isFavorite={favoriteIds.has(item.id)}
                          favoritePending={favoriteButtonPending(item.id)}
                          onOpen={() => handleOpenItem(item)}
                          onToggleFavorite={() => onToggleFavorite(item)}
                        />
                      );
                    })}
                  </div>

                  {catalog.loadMoreError && (
                    <p role="alert" className="text-xs text-white/70">
                      {catalog.loadMoreError}
                    </p>
                  )}

                  {!catalog.exhausted && (
                    <div className="flex justify-center pt-1">
                      <button
                        type="button"
                        data-focusable="true"
                        onClick={onLoadMore}
                        disabled={catalog.loadingMore}
                        className="inline-flex min-h-11 items-center gap-2 rounded-full border border-white/50 bg-black px-5 text-xs font-medium uppercase tracking-wide text-white/80 transition hover:border-white hover:text-white focus:outline-none disabled:cursor-not-allowed disabled:opacity-50"
                      >
                        {catalog.loadingMore && (
                          <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                        )}
                        {catalog.loadingMore ? "Carregando…" : "Carregar mais"}
                      </button>
                    </div>
                  )}
                </div>
              )}
            </div>
          </>
        )}
      </section>

      {providerDrawerOpen && (
        <div
          className="fixed inset-0 z-[100] flex items-center justify-center bg-black/85 p-6"
          data-tv-overlay="true"
          role="dialog"
          aria-modal="true"
          aria-label="Selecionar provedor"
        >
          <div className="tv-player-panel flex max-h-[calc(var(--app-height,100dvh)-2rem)] w-full max-w-lg flex-col gap-4 overflow-hidden rounded-2xl border border-white/25 p-5 text-white">
            <div className="flex items-start justify-between gap-4">
              <div className="min-w-0">
                <p className="text-[10px] font-semibold uppercase tracking-[0.2em] text-white/45">
                  Catálogo e busca
                </p>
                <h2 className="mt-1 text-lg font-bold uppercase tracking-wide text-white">
                  Provedor
                </h2>
              </div>
              <button
                type="button"
                data-focusable="true"
                data-tv-overlay-close="true"
                onClick={closeProviderDrawer}
                className="inline-flex min-h-11 shrink-0 items-center rounded-full border border-white/50 bg-black px-4 text-xs font-bold uppercase tracking-wide text-white focus:outline-none"
              >
                Fechar
              </button>
            </div>
            <div className="no-scrollbar min-h-0 flex-1 space-y-2 overflow-y-auto">
              <button
                type="button"
                data-focusable="true"
                data-tv-provider-option="true"
                data-tv-provider-selected={!effectiveSelectedProvider ? "true" : undefined}
                onClick={() => {
                  onSelectProvider("");
                  closeProviderDrawer();
                }}
                className={cn(
                  "flex w-full items-center justify-between rounded-xl border px-4 py-3 text-left text-sm font-medium focus:outline-none",
                  !effectiveSelectedProvider
                    ? "border-white bg-white text-black"
                    : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                )}
              >
                Todos
                {!effectiveSelectedProvider && (
                  <span className="text-[10px] font-bold uppercase">Atual</span>
                )}
              </button>
              {visibleProviders.map((provider) => {
                const active = effectiveSelectedProvider === provider.id;
                return (
                  <button
                    key={provider.id}
                    type="button"
                    data-focusable="true"
                    data-tv-provider-option="true"
                    data-tv-provider-selected={active ? "true" : undefined}
                    onClick={() => {
                      onSelectProvider(provider.id);
                      closeProviderDrawer();
                    }}
                    className={cn(
                      "flex w-full items-center justify-between gap-3 rounded-xl border px-4 py-3 text-left text-sm font-medium focus:outline-none",
                      active
                        ? "border-white bg-white text-black"
                        : "border-white/35 bg-black text-white/80 hover:border-white hover:text-white",
                    )}
                  >
                    <span className="min-w-0 truncate">{provider.name}</span>
                    {active && (
                      <span className="shrink-0 text-[10px] font-bold uppercase">Atual</span>
                    )}
                  </button>
                );
              })}
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
