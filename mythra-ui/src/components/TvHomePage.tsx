import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  CircleAlert,
  Heart,
  Play,
  RefreshCw,
  Sparkles,
  Star,
} from "lucide-react";
import type { FocusEvent, ReactNode, UIEvent } from "react";

import { dedupeMediaItems, type ContinueEntry } from "../lib/homePreload";
import { cn } from "../lib/cn";
import { errorMessage, mediaTypeLabel } from "../lib/format";
import { focusTvElement } from "../lib/tvNavigation";
import type { TvHomeTab } from "../lib/tvTypes";
import type { MediaItem, MediaType, WatchProgress } from "../types/mythra";
import { buildGenreRows } from "../utils/genres";
import TvMediaCard from "./TvMediaCard";
import TvTopBar from "./TvTopBar";

export interface TvHomeSectionState {
  status: "loading" | "ready" | "error";
  items: MediaItem[];
  error: string | null;
}

export interface TvHomePageProps {
  mode: "home" | "favorites";
  continueEntries: ContinueEntry[];
  continueState: "loading" | "ready" | "error";
  continueError: string | null;
  sections: Record<"movies" | "series" | "anime", TvHomeSectionState>;
  favorites: MediaItem[];
  favoritesState: "loading" | "ready" | "error";
  favoritesError: string | null;
  favoriteIds: Set<string>;
  favoriteButtonPending: (id: string) => boolean;
  onOpenMedia: (item: MediaItem) => void;
  onOpenProgress: (progress: WatchProgress, providerId: string) => void;
  onToggleFavorite: (item: MediaItem) => void;
  onRetryContinue: () => void;
  onRetrySections: () => void;
  onRetryFavorites: () => void;
  /** Busca uma página adicional do catálogo filtrado por gênero (scroll infinito TV). */
  onLoadGenreMore?: (
    mediaType: MediaType,
    genre: string,
    page: number,
  ) => Promise<{ items: MediaItem[]; hasMore: boolean }>;
}

interface TvGenrePaginationState {
  items: MediaItem[];
  page: number;
  loading: boolean;
  hasMore: boolean;
  error: string | null;
}

const ROW_CARD_CLASS = "w-[260px] sm:w-[300px] xl:w-[340px]";
const MAX_TV_GENRE_PAGES = 12;

function dedupeById(items: MediaItem[]): MediaItem[] {
  const seen = new Set<string>();
  const out: MediaItem[] = [];
  for (const item of items) {
    if (seen.has(item.id)) continue;
    seen.add(item.id);
    out.push(item);
  }
  return out;
}

function interleave(left: MediaItem[], right: MediaItem[]): MediaItem[] {
  const out: MediaItem[] = [];
  const max = Math.max(left.length, right.length);
  for (let index = 0; index < max; index += 1) {
    if (left[index]) out.push(left[index]);
    if (right[index]) out.push(right[index]);
  }
  return out;
}

function tvUnitLabel(unitId: string | undefined | null): string {
  if (!unitId) return "";
  const seasonEpisode = unitId.match(/S(\d+).*?E(\d+)/i);
  if (seasonEpisode) return `T${Number(seasonEpisode[1])}:E${Number(seasonEpisode[2])}`;
  const xFormat = unitId.match(/(\d+)x(\d+)/i);
  if (xFormat) return `T${Number(xFormat[1])}:E${Number(xFormat[2])}`;
  const chapter = unitId.match(/(?:cap(?:itulo|ítulo)?|chapter|ep|episode)[^\d]*(\d+)/i);
  if (chapter) {
    const lower = unitId.toLowerCase();
    return lower.startsWith("cap") || lower.startsWith("chapter")
      ? `Cap. ${Number(chapter[1])}`
      : `Ep. ${Number(chapter[1])}`;
  }
  const bareNumber = unitId.match(/^(\d+)$/);
  if (bareNumber) return `Ep. ${Number(bareNumber[1])}`;
  return unitId.length <= 14 ? unitId : "";
}

function typeBadgeLabel(item: MediaItem): string {
  switch (item.media_type) {
    case "movie":
      return "Filme";
    case "series":
      return "Série";
    case "anime":
      return "Anime";
    default:
      return mediaTypeLabel(item.media_type);
  }
}

function cardSubtitle(item: MediaItem): string {
  const type = typeBadgeLabel(item);
  return item.year ? `${type} • ${item.year}` : type;
}

interface TvRowProps {
  title: string;
  children: ReactNode;
  hasMore?: boolean;
  loadingMore?: boolean;
  loadMoreError?: string | null;
  onLoadMore?: () => void;
}

function TvRow({
  title,
  children,
  hasMore = false,
  loadingMore = false,
  loadMoreError = null,
  onLoadMore,
}: TvRowProps) {
  const onLoadMoreRef = useRef(onLoadMore);
  onLoadMoreRef.current = onLoadMore;

  const handleScroll = (event: UIEvent<HTMLDivElement>) => {
    if (!hasMore || loadingMore || loadMoreError) {
      return;
    }
    const element = event.currentTarget;
    if (element.scrollLeft + element.clientWidth >= element.scrollWidth - 400) {
      onLoadMoreRef.current?.();
    }
  };

  const handleFocus = (event: FocusEvent<HTMLDivElement>) => {
    if (!hasMore || loadingMore || loadMoreError) {
      return;
    }
    const target =
      event.target instanceof HTMLElement
        ? event.target.closest<HTMLElement>("[data-tv-card='true']")
        : null;
    if (!target) {
      return;
    }
    const cards = Array.from(
      event.currentTarget.querySelectorAll<HTMLElement>("[data-tv-card='true']"),
    );
    const index = cards.indexOf(target);
    // D-Pad perto do fim da fileira: antecipa a próxima página antes de bater na borda.
    if (index >= 0 && index >= cards.length - 3) {
      onLoadMoreRef.current?.();
    }
  };

  return (
    <section aria-label={title} className="space-y-3">
      <h2 className="border-l-4 border-white pl-3 text-lg font-bold tracking-tight text-white sm:text-xl">
        {title}
      </h2>
      <div
        data-tv-row-track="true"
        onScroll={handleScroll}
        onFocus={handleFocus}
        className="no-scrollbar -mx-1 flex snap-x gap-4 overflow-x-auto px-1 pb-3 pt-1"
      >
        {children}
        {loadingMore &&
          Array.from({ length: 3 }, (_, index) => (
            <div
              key={`tv-genre-skeleton-${index}`}
              aria-hidden="true"
              className={cn(
                ROW_CARD_CLASS,
                "aspect-video shrink-0 animate-pulse rounded-2xl border border-white/10 bg-[#1e1e1e]",
              )}
            />
          ))}
        {loadMoreError && !loadingMore && onLoadMore && (
          <button
            type="button"
            data-focusable="true"
            onClick={() => onLoadMoreRef.current?.()}
            title={loadMoreError}
            className="flex shrink-0 items-center gap-2 self-center rounded-full border border-white/50 bg-black px-5 py-3 text-xs font-semibold text-white focus:bg-white focus:text-black focus:outline-none"
          >
            <RefreshCw size={14} aria-hidden="true" />
            Tentar carregar mais
          </button>
        )}
      </div>
    </section>
  );
}

function TvRowSkeleton() {
  return (
    <>
      {Array.from({ length: 5 }, (_, index) => (
        <div
          key={index}
          className={cn(
            ROW_CARD_CLASS,
            "aspect-video shrink-0 animate-pulse rounded-2xl border border-white/10 bg-[#1e1e1e]",
          )}
        />
      ))}
    </>
  );
}

function TvPanel({
  tone = "neutral",
  icon,
  title,
  description,
  action,
}: {
  tone?: "neutral" | "error";
  icon: ReactNode;
  title: string;
  description: string;
  action?: ReactNode;
}) {
  return (
    <div
      className={cn(
        "flex flex-col items-center justify-center gap-3 rounded-3xl border px-6 py-10 text-center",
        tone === "error"
          ? "border-white/40 bg-[#141414]"
          : "border-white/20 bg-[#111111]",
      )}
    >
      <span
        className="flex h-12 w-12 items-center justify-center rounded-2xl border border-white/30 bg-[#1a1a1a] text-white"
        aria-hidden="true"
      >
        {icon}
      </span>
      <div className="max-w-lg space-y-1.5">
        <h2 className="text-lg font-bold text-white">{title}</h2>
        <p className="text-sm leading-relaxed text-white/60">{description}</p>
      </div>
      {action}
    </div>
  );
}

export default function TvHomePage({
  mode,
  continueEntries,
  continueState,
  continueError,
  sections,
  favorites,
  favoritesState,
  favoritesError,
  favoriteIds,
  favoriteButtonPending,
  onOpenMedia,
  onOpenProgress,
  onToggleFavorite,
  onRetryContinue,
  onRetrySections,
  onRetryFavorites,
  onLoadGenreMore,
}: TvHomePageProps) {
  const heroButtonRef = useRef<HTMLButtonElement>(null);
  const heroFocusedRef = useRef(false);
  const [homeTab, setHomeTab] = useState<TvHomeTab>("home");
  const [selectedGenre, setSelectedGenre] = useState<string>("all");
  const [genrePages, setGenrePages] = useState<Record<string, TvGenrePaginationState>>({});
  const genrePagesRef = useRef(genrePages);
  genrePagesRef.current = genrePages;
  const tvGenreLoadingRef = useRef<Set<string>>(new Set());
  const genreRowsRef = useRef<ReturnType<typeof buildGenreRows>>([]);
  const activeHomeTabRef = useRef(homeTab);
  activeHomeTabRef.current = homeTab;
  const tvGenreLoadMoreRef = useRef<(genre: string) => void>(() => {});

  const tabMediaType =
    homeTab === "movie" ? "movie" : homeTab === "series" ? "series" : homeTab === "anime" ? "anime" : null;

  const activeItems = useMemo(() => {
    if (homeTab === "movie") return dedupeById(sections.movies.items);
    if (homeTab === "series") return dedupeById(sections.series.items);
    if (homeTab === "anime") return dedupeById(sections.anime.items);
    return [];
  }, [homeTab, sections.anime.items, sections.movies.items, sections.series.items]);

  const activeSection =
    homeTab === "movie"
      ? sections.movies
      : homeTab === "series"
        ? sections.series
        : homeTab === "anime"
          ? sections.anime
          : null;

  const genreRows = useMemo(() => buildGenreRows(activeItems), [activeItems]);

  useEffect(() => {
    setSelectedGenre("all");
  }, [homeTab]);

  useEffect(() => {
    if (
      selectedGenre !== "all" &&
      genreRows.length > 0 &&
      !genreRows.some(([genre]) => genre === selectedGenre)
    ) {
      setSelectedGenre("all");
    }
  }, [genreRows, selectedGenre]);

  useEffect(() => {
    if (genreRows.length > 0) {
      setSelectedGenre("all");
    }
  }, [sections.anime.items, sections.movies.items, sections.series.items, homeTab]);

  // Recarregar as seções do catálogo invalida páginas extras antigas por gênero.
  useEffect(() => {
    tvGenreLoadingRef.current = new Set();
    setGenrePages({});
  }, [sections.anime.items, sections.movies.items, sections.series.items]);

  genreRowsRef.current = genreRows;
  const genreRowsWithPagination = useMemo(
    () =>
      genreRows.map(([genre, baseItems]) => {
        const key = `${homeTab}:${genre}`;
        const entry = genrePages[key];
        const items = entry ? dedupeMediaItems([...baseItems, ...entry.items]) : baseItems;
        return { genre, items, entry, key };
      }),
    [genreRows, genrePages, homeTab],
  );

  const handleTvGenreLoadMore = useCallback(
    (genre: string) => {
      if (!tabMediaType || !onLoadGenreMore) {
        return;
      }
      const tab = homeTab;
      const key = `${tab}:${genre}`;
      if (tvGenreLoadingRef.current.has(key)) {
        return;
      }
      const current = genrePagesRef.current[key];
      if (current?.loading || (current && !current.hasMore)) {
        return;
      }
      const previousPage = current?.page ?? 0;
      if (previousPage >= MAX_TV_GENRE_PAGES) {
        setGenrePages((previous) =>
          previous[key]
            ? {
                ...previous,
                [key]: { ...previous[key], hasMore: false, loading: false },
              }
            : previous,
        );
        return;
      }
      const baseItems =
        genreRowsRef.current.find(([name]) => name === genre)?.[1] ?? [];
      const existingItems = current
        ? dedupeMediaItems([...baseItems, ...current.items])
        : baseItems;
      const nextPage = previousPage + 1;
      tvGenreLoadingRef.current.add(key);
      setGenrePages((previous) => ({
        ...previous,
        [key]: {
          items: existingItems,
          page: previousPage,
          loading: true,
          hasMore: previous[key]?.hasMore ?? true,
          error: null,
        },
      }));
      onLoadGenreMore(tabMediaType, genre, nextPage)
        .then((result) => {
          tvGenreLoadingRef.current.delete(key);
          if (activeHomeTabRef.current !== tab) {
            return;
          }
          const merged = dedupeMediaItems([...existingItems, ...result.items]);
          const added = merged.length - existingItems.length;
          const hasMore = result.hasMore && nextPage < MAX_TV_GENRE_PAGES;
          setGenrePages((previous) => ({
            ...previous,
            [key]: {
              items: merged,
              page: nextPage,
              loading: false,
              hasMore,
              error: null,
            },
          }));
          if (added === 0 && hasMore) {
            window.setTimeout(() => {
              if (activeHomeTabRef.current === tab) {
                tvGenreLoadMoreRef.current(genre);
              }
            }, 0);
          }
        })
        .catch((error: unknown) => {
          tvGenreLoadingRef.current.delete(key);
          if (activeHomeTabRef.current !== tab) {
            return;
          }
          setGenrePages((previous) => ({
            ...previous,
            [key]: {
              items: existingItems,
              page: previousPage,
              loading: false,
              hasMore: true,
              error: errorMessage(error, "Não foi possível carregar mais títulos."),
            },
          }));
        });
    },
    [homeTab, tabMediaType, onLoadGenreMore],
  );
  tvGenreLoadMoreRef.current = handleTvGenreLoadMore;

  const recommended = useMemo(() => {
    if (homeTab === "movie") return dedupeById(sections.movies.items).slice(0, 28);
    if (homeTab === "series") return dedupeById(sections.series.items).slice(0, 28);
    if (homeTab === "anime") return dedupeById(sections.anime.items).slice(0, 28);
    return dedupeById(interleave(sections.movies.items, sections.series.items)).slice(0, 28);
  }, [homeTab, sections.anime.items, sections.movies.items, sections.series.items]);

  const featured = useMemo(() => {
    const candidates: Array<{ item: MediaItem; entry?: ContinueEntry }> = [];
    const add = (items: MediaItem[]) => {
      for (const item of items) {
        if (tabMediaType && item.media_type !== tabMediaType) continue;
        candidates.push({ item });
      }
    };
    if (tabMediaType === "movie") {
      add(sections.movies.items);
    } else if (tabMediaType === "series") {
      add(sections.series.items);
    } else if (tabMediaType === "anime") {
      add(sections.anime.items);
    } else {
      add(sections.movies.items);
      add(sections.series.items);
      add(sections.anime.items);
    }
    for (const entry of continueEntries) {
      if (!tabMediaType || entry.item.media_type === tabMediaType) {
        candidates.push({ item: entry.item, entry });
      }
    }
    add(favorites);

    return (
      candidates.find((candidate) => Boolean(candidate.item.banner_url)) ??
      candidates.find((candidate) => Boolean(candidate.item.poster_url)) ??
      candidates[0] ??
      null
    );
  }, [
    continueEntries,
    favorites,
    homeTab,
    sections.anime.items,
    sections.movies.items,
    sections.series.items,
    tabMediaType,
  ]);

  const visibleContinue =
    homeTab === "home"
      ? continueEntries
      : tabMediaType
        ? continueEntries.filter((entry) => entry.item.media_type === tabMediaType)
        : [];
  const visibleFavorites =
    homeTab === "home"
      ? favorites
      : tabMediaType
        ? favorites.filter((item) => item.media_type === tabMediaType)
        : [];

  useEffect(() => {
    if (mode !== "home" || homeTab !== "home" || !featured || heroFocusedRef.current) return;
    heroFocusedRef.current = true;
    const timer = window.setTimeout(() => {
      const target = heroButtonRef.current;
      if (!target) return;
      const active = document.activeElement;
      if (active instanceof HTMLElement && active.closest("[data-tv-sidebar='true']")) return;
      focusTvElement(target);
    }, 180);
    return () => window.clearTimeout(timer);
  }, [featured, mode, homeTab]);

  if (mode === "favorites") {
    return (
      <div className="tv-home-page mx-auto w-full max-w-[1800px] px-5 pb-12 sm:px-7 lg:px-9">
        <TvTopBar active={null} />
        <div className="space-y-6">
          <header className="space-y-1.5">
            <p className="text-[11px] font-bold uppercase tracking-[0.24em] text-white/55">
              Sua biblioteca
            </p>
            <h1 className="text-[clamp(1.7rem,3.2vw,2.6rem)] font-black tracking-tight text-white">
              Minha Lista
            </h1>
            <p className="max-w-2xl text-sm text-white/55">
              Filmes, séries e animes guardados para assistir depois.
            </p>
          </header>

          {favoritesState === "error" ? (
            <TvPanel
              tone="error"
              icon={<CircleAlert size={22} />}
              title="Não foi possível carregar a sua lista"
              description={favoritesError ?? "Verifique se o backend está online e tente novamente."}
              action={
                <button
                  type="button"
                  data-focusable="true"
                  onClick={onRetryFavorites}
                  className="inline-flex items-center gap-2 rounded-full border border-white/50 bg-black px-5 py-2.5 text-xs font-semibold text-white focus:outline-none"
                >
                  <RefreshCw size={14} aria-hidden="true" />
                  Tentar novamente
                </button>
              }
            />
          ) : favoritesState === "loading" && favorites.length === 0 ? (
            <div className="grid grid-cols-[repeat(auto-fill,minmax(220px,1fr))] gap-4">
              {Array.from({ length: 6 }, (_, index) => (
                <div
                  key={index}
                  className="aspect-video animate-pulse rounded-2xl border border-white/10 bg-[#1e1e1e]"
                />
              ))}
            </div>
          ) : favorites.length === 0 ? (
            <TvPanel
              icon={<Heart size={22} />}
              title="Sua lista está vazia"
              description="Abra um título e use o coração para guardá-lo aqui."
              action={
                <a
                  href="#/"
                  data-focusable="true"
                  className="inline-flex items-center gap-2 rounded-full bg-white px-5 py-2.5 text-xs font-bold text-black focus:outline-none"
                >
                  <Play size={14} fill="currentColor" aria-hidden="true" />
                  Abrir catálogo
                </a>
              }
            />
          ) : (
            <div className="grid grid-cols-[repeat(auto-fill,minmax(220px,1fr))] gap-4">
              {favorites.map((item) => (
                <TvMediaCard
                  key={item.id}
                  item={item}
                  subtitle={cardSubtitle(item)}
                  isFavorite
                  favoritePending={favoriteButtonPending(item.id)}
                  onOpen={() => onOpenMedia(item)}
                  onToggleFavorite={() => onToggleFavorite(item)}
                  className="w-full"
                />
              ))}
            </div>
          )}
        </div>
      </div>
    );
  }

  const continueLoading =
    continueState === "loading" &&
    visibleContinue.length === 0 &&
    (homeTab === "home" || tabMediaType !== null);
  const recommendedLoading =
    ((homeTab === "home" &&
      (sections.movies.status === "loading" || sections.series.status === "loading")) ||
      (homeTab === "movie" && sections.movies.status === "loading") ||
      (homeTab === "series" && sections.series.status === "loading") ||
      (homeTab === "anime" && sections.anime.status === "loading")) &&
    recommended.length === 0;

  const featureItem = featured?.item ?? null;
  const featureEntry = featured?.entry ?? null;
  const ratingText =
    featureItem && typeof featureItem.rating === "number"
      ? featureItem.rating.toFixed(1)
      : null;

  return (
    <div className="tv-home-page mx-auto w-full max-w-[1800px] px-5 pb-12 sm:px-7 lg:px-9">
      <TvTopBar active={homeTab} onSelect={setHomeTab} />

      {tabMediaType !== null ? (
        <div className="space-y-6">
          <div
            role="tablist"
            aria-label="Filtrar catálogo por gênero"
            className="no-scrollbar flex items-center gap-2 overflow-x-auto py-0.5"
          >
            <button
              type="button"
              role="tab"
              aria-selected={selectedGenre === "all"}
              data-focusable="true"
              onClick={() => setSelectedGenre("all")}
              className={cn(
                "inline-flex h-9 shrink-0 items-center rounded-full border px-4 text-xs font-semibold uppercase tracking-wide focus:bg-white focus:text-black focus:outline-none",
                selectedGenre === "all"
                  ? "border-white bg-white text-black"
                  : "border-white/35 bg-black text-white/65 hover:border-white hover:text-white",
              )}
            >
              Todos
            </button>
            {genreRows.map(([genre]) => {
              const active = selectedGenre === genre;
              return (
                <button
                  key={genre}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  data-focusable="true"
                  onClick={() => setSelectedGenre(genre)}
                  className={cn(
                    "inline-flex h-9 shrink-0 items-center rounded-full border px-4 text-xs font-semibold uppercase tracking-wide focus:bg-white focus:text-black focus:outline-none",
                    active
                      ? "border-white bg-white text-black"
                      : "border-white/35 bg-black text-white/65 hover:border-white hover:text-white",
                  )}
                >
                  {genre}
                </button>
              );
            })}
          </div>

          {activeSection?.status === "loading" && activeItems.length === 0 ? (
            <div className="space-y-8">
              {Array.from({ length: 2 }, (_, index) => (
                <div key={index} className="space-y-3">
                  <div className="h-6 w-44 animate-pulse rounded bg-[#1e1e1e]" />
                  <div className="flex gap-4 overflow-hidden pb-3">
                    <TvRowSkeleton />
                  </div>
                </div>
              ))}
            </div>
          ) : activeSection?.status === "error" && activeItems.length === 0 ? (
            <TvPanel
              tone="error"
              icon={<CircleAlert size={22} />}
              title="Não foi possível carregar o catálogo"
              description={
                activeSection.error ?? "Verifique a conexão com o backend e tente novamente."
              }
              action={
                <button
                  type="button"
                  data-focusable="true"
                  onClick={onRetrySections}
                  className="inline-flex items-center gap-2 rounded-full border border-white/50 bg-black px-5 py-2.5 text-xs font-semibold text-white focus:outline-none"
                >
                  <RefreshCw size={14} aria-hidden="true" />
                  Recarregar
                </button>
              }
            />
          ) : genreRows.length === 0 ? (
            <TvPanel
              icon={<Play size={22} />}
              title="Nenhum título disponível"
              description="O catálogo não retornou títulos com gêneros para esta categoria no momento."
              action={
                <button
                  type="button"
                  data-focusable="true"
                  onClick={onRetrySections}
                  className="inline-flex items-center gap-2 rounded-full border border-white/50 bg-black px-5 py-2.5 text-xs font-semibold text-white focus:outline-none"
                >
                  <RefreshCw size={14} aria-hidden="true" />
                  Recarregar
                </button>
              }
            />
          ) : (
            <div className="space-y-8">
              {(selectedGenre === "all"
                ? genreRowsWithPagination
                : genreRowsWithPagination.filter(({ genre }) => genre === selectedGenre)
              ).map(({ genre, items, entry }) => (
                <TvRow
                  key={genre}
                  title={genre}
                  hasMore={Boolean(onLoadGenreMore) && (entry?.hasMore ?? true)}
                  loadingMore={entry?.loading ?? false}
                  loadMoreError={entry?.error ?? null}
                  onLoadMore={() => handleTvGenreLoadMore(genre)}
                >
                  {items.map((item) => (
                    <TvMediaCard
                      key={`${item.provider_id}:${item.id}`}
                      item={item}
                      subtitle={cardSubtitle(item)}
                      isFavorite={favoriteIds.has(item.id)}
                      favoritePending={favoriteButtonPending(item.id)}
                      onOpen={() => onOpenMedia(item)}
                      onToggleFavorite={() => onToggleFavorite(item)}
                      className={ROW_CARD_CLASS}
                    />
                  ))}
                </TvRow>
              ))}
            </div>
          )}
        </div>
      ) : (
      <div className="space-y-8">
        {featureItem ? (
          <section
            aria-label="Destaque"
            className="relative overflow-hidden rounded-[28px] border border-white/20 bg-[#111111]"
          >
            <div className="relative h-[clamp(260px,50vh,440px)] min-h-[255px] w-full">
              {(featureItem.banner_url || featureItem.poster_url) && (
                <img
                  src={featureItem.banner_url || featureItem.poster_url || ""}
                  alt=""
                  draggable={false}
                  className="absolute inset-0 h-full w-full object-cover object-center opacity-85"
                  onError={(event) => {
                    event.currentTarget.style.display = "none";
                  }}
                />
              )}
              <div
                aria-hidden="true"
                className="absolute inset-0 bg-gradient-to-r from-black via-black/80 to-transparent"
              />
              <div
                aria-hidden="true"
                className="absolute inset-0 bg-gradient-to-t from-black via-black/25 to-transparent"
              />

              <div className="absolute inset-0 flex items-end">
                <div className="w-full max-w-[min(680px,80%)] px-6 pb-8 pt-12 sm:px-9 sm:pb-10">
                  <p className="text-[11px] font-bold uppercase tracking-[0.28em] text-white/60">
                    EM DESTAQUE / {typeBadgeLabel(featureItem).toUpperCase()}
                  </p>
                  <h1 className="mt-3 text-[clamp(1.9rem,4.2vw,3.4rem)] font-black leading-[1.02] tracking-tight text-white">
                    {featureItem.title}
                  </h1>

                  <div className="mt-3 flex flex-wrap items-center gap-x-3 gap-y-1.5 text-xs font-semibold text-white/75">
                    <span className="inline-flex items-center gap-1.5 text-white">
                      <Star size={14} fill="currentColor" aria-hidden="true" />
                      {ratingText ?? "—"}
                    </span>
                    {featureItem.year && <span>{featureItem.year}</span>}
                    <span className="rounded-full border border-white/40 bg-black/60 px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider text-white">
                      {typeBadgeLabel(featureItem)}
                    </span>
                  </div>

                  <p className="mt-3 line-clamp-3 max-w-xl text-sm leading-relaxed text-white/70">
                    {featureItem.synopsis?.trim()
                      ? featureItem.synopsis
                      : "Um título em destaque no catálogo do Mythra."}
                  </p>

                  <button
                    ref={heroButtonRef}
                    type="button"
                    data-focusable="true"
                    data-tv-autofocus="true"
                    onClick={() => {
                      if (featureEntry) {
                        onOpenProgress(featureEntry.progress, featureEntry.providerId);
                      } else {
                        onOpenMedia(featureItem);
                      }
                    }}
                    className="mt-5 inline-flex min-h-12 items-center gap-2 rounded-full bg-white px-7 text-sm font-bold text-black transition-transform duration-100 hover:bg-white/90 focus:outline-none"
                  >
                    <Play size={17} fill="currentColor" aria-hidden="true" />
                    Assistir
                  </button>
                </div>
              </div>
            </div>
          </section>
        ) : (
          <section
            aria-label="Destaque"
            className="relative overflow-hidden rounded-[28px] border border-white/20 bg-[#111111]"
          >
            <div className="flex min-h-[240px] flex-col justify-end gap-3 px-6 py-8 sm:px-9">
              <p className="text-[11px] font-bold uppercase tracking-[0.28em] text-white/60">
                MYTHRA
              </p>
              <h1 className="max-w-2xl text-[clamp(1.8rem,4vw,3rem)] font-black leading-tight tracking-tight text-white">
                Tudo o que você assiste, em um só lugar.
              </h1>
              <p className="text-sm text-white/55">
                {continueLoading || recommendedLoading
                  ? "Carregando destaques..."
                  : "Explore filmes, séries e animes no catálogo."}
              </p>
              <a
                href="#/search?type=movie"
                data-focusable="true"
                data-tv-autofocus="true"
                className="mt-2 inline-flex w-fit min-h-12 items-center gap-2 rounded-full bg-white px-7 text-sm font-bold text-black focus:outline-none"
              >
                <Sparkles size={16} aria-hidden="true" />
                Abrir catálogo
              </a>
            </div>
          </section>
        )}

        <div className="space-y-8">
          {(visibleContinue.length > 0 || continueLoading) && (
            <TvRow title="Continuar Assistindo">
              {continueLoading ? (
                <TvRowSkeleton />
              ) : (
                visibleContinue.map((entry) => {
                  const unit = tvUnitLabel(entry.progress.unit_id);
                  return (
                    <TvMediaCard
                      key={`${entry.progress.media_id}:${entry.progress.unit_id}`}
                      item={entry.item}
                      subtitle={unit ? `Continuar • ${unit}` : "Continuar"}
                      progress={entry.ratio}
                      onOpen={() => onOpenProgress(entry.progress, entry.providerId)}
                      className={ROW_CARD_CLASS}
                    />
                  );
                })
              )}
            </TvRow>
          )}

          {homeTab === "home" &&
            continueState === "error" &&
            continueEntries.length === 0 && (
              <TvPanel
                tone="error"
                icon={<CircleAlert size={22} />}
                title="Não foi possível carregar o progresso"
                description={continueError ?? "Tente novamente em instantes."}
                action={
                  <button
                    type="button"
                    data-focusable="true"
                    onClick={onRetryContinue}
                    className="inline-flex items-center gap-2 rounded-full border border-white/50 bg-black px-5 py-2.5 text-xs font-semibold text-white focus:outline-none"
                  >
                    <RefreshCw size={14} aria-hidden="true" />
                    Tentar novamente
                  </button>
                }
              />
            )}

          {(homeTab === "home" || homeTab === "movie" || homeTab === "series") && (
            <TvRow title="Recomendados para Você">
              {recommendedLoading ? (
                <TvRowSkeleton />
              ) : recommended.length > 0 ? (
                recommended.map((item) => (
                  <TvMediaCard
                    key={`${item.provider_id}:${item.id}`}
                    item={item}
                    subtitle={cardSubtitle(item)}
                    isFavorite={favoriteIds.has(item.id)}
                    favoritePending={favoriteButtonPending(item.id)}
                    onOpen={() => onOpenMedia(item)}
                    onToggleFavorite={() => onToggleFavorite(item)}
                    className={ROW_CARD_CLASS}
                  />
                ))
              ) : (
                <div className="flex w-full items-center justify-between gap-4 rounded-2xl border border-white/20 bg-[#111111] px-5 py-6 text-sm text-white/55">
                  <span>
                    {sections.movies.error || sections.series.error
                      ? "Não foi possível carregar os destaques agora."
                      : "Nenhum destaque disponível no momento."}
                  </span>
                  <button
                    type="button"
                    data-focusable="true"
                    onClick={onRetrySections}
                    className="inline-flex shrink-0 items-center gap-2 rounded-full border border-white/50 bg-black px-4 py-2 text-xs font-semibold text-white focus:outline-none"
                  >
                    <RefreshCw size={13} aria-hidden="true" />
                    Recarregar
                  </button>
                </div>
              )}
            </TvRow>
          )}

          {(homeTab === "home" || homeTab === "anime") &&
            (sections.anime.items.length > 0 || sections.anime.status === "loading") && (
              <TvRow title="Animes em Alta">
                {sections.anime.items.length > 0 ? (
                  sections.anime.items.map((item) => (
                    <TvMediaCard
                      key={`${item.provider_id}:${item.id}`}
                      item={item}
                      subtitle={cardSubtitle(item)}
                      isFavorite={favoriteIds.has(item.id)}
                      favoritePending={favoriteButtonPending(item.id)}
                      onOpen={() => onOpenMedia(item)}
                      onToggleFavorite={() => onToggleFavorite(item)}
                      className={ROW_CARD_CLASS}
                    />
                  ))
                ) : (
                  <TvRowSkeleton />
                )}
              </TvRow>
            )}

          {visibleFavorites.length > 0 && (
            <TvRow title="Minha Lista">
              {visibleFavorites.slice(0, 18).map((item) => (
                <TvMediaCard
                  key={item.id}
                  item={item}
                  subtitle={cardSubtitle(item)}
                  isFavorite
                  favoritePending={favoriteButtonPending(item.id)}
                  onOpen={() => onOpenMedia(item)}
                  onToggleFavorite={() => onToggleFavorite(item)}
                  className={ROW_CARD_CLASS}
                />
              ))}
            </TvRow>
          )}
        </div>
      </div>
      )}
    </div>
  );
}
