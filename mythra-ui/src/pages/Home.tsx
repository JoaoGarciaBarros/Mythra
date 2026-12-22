import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import {
  ChevronDown,
  ChevronLeft,
  ChevronRight,
  CircleAlert,
  Heart,
  LoaderCircle,
  RefreshCw,
  Search,
  SearchX,
} from "lucide-react";

import {
  discoverMedia,
  discoverMediaPage,
  getFavorites,
  getProviders,
  isAbortError,
  removeFavorite,
  saveFavorite,
  searchMedia,
} from "../api/client";
import MediaCard from "../components/MediaCard";
import StatusPanel from "../components/StatusPanel";
import TvHomePage from "../components/TvHomePage";
import TvKeyboard from "../components/TvKeyboard";
import TvSearchPage from "../components/TvSearchPage";
import { useTvMode } from "../hooks/useTvMode";
import { cn } from "../lib/cn";
import { readDefaultProvider } from "../lib/defaultProvider";
import type { TvSearchFilter } from "../lib/tvTypes";
import { buildGenreRows, hasRealGenreRows } from "../utils/genres";
import { filterTvCatalogProviders } from "../lib/tvProviderFilter";
import {
  errorMessage,
  MEDIA_TYPE_OPTIONS,
  mediaTypeLabel,
  normalizeLanguage,
  parseMediaType,
  userPreferredLanguage,
} from "../lib/format";
import {
  DISCOVER_PAGE_SIZE,
  dedupeMediaItems,
  flattenProviders,
  loadContinueEntries,
  loadDiscoverSection,
  type ContinueEntry,
  type HomePreloadData,
} from "../lib/homePreload";
import type { MediaItem, MediaType, ProviderInfo, WatchProgress } from "../types/mythra";

export interface HomeProps {
  mode: "home" | "search" | "favorites";
  /** Consulta atual da rota `#/search?q=...`. */
  query: string;
  mediaType?: MediaType;
  language?: string;
  tvFilter?: TvSearchFilter;
  /** Dados pré-carregados pela tela de abertura (renderização já populada). */
  preload?: HomePreloadData | null;
  onSearch: (
    query: string,
    mediaType?: MediaType,
    language?: string,
    tvFilter?: TvSearchFilter,
  ) => void;
  onOpenMedia: (item: MediaItem) => void;
  onOpenProgress: (progress: WatchProgress, providerId: string) => void;
  onGoHome: () => void;
}

type LoadState = "loading" | "ready" | "error";

interface HomeSectionDefinition {
  key: "movies" | "series" | "anime";
  title: string;
  subtitle: string;
  mediaType: MediaType;
}

interface HomeSectionState {
  status: LoadState;
  items: MediaItem[];
  error: string | null;
}

interface CatalogState {
  key: string;
  status: LoadState;
  items: MediaItem[];
  error: string | null;
  page: number;
  loadingMore: boolean;
  exhausted: boolean;
  loadMoreError: string | null;
}

interface GenrePaginationState {
  /** Itens já carregados para a fileira deste gênero (inclui a carga inicial). */
  items: MediaItem[];
  /** Última página buscada para este gênero (0 = nenhuma ainda). */
  page: number;
  loading: boolean;
  hasMore: boolean;
  error: string | null;
}

const OFFICIAL_CATALOG_IDS = ["tmdb", "cinemeta", "anilist"] as const;
const OFFICIAL_CATALOG_ORDER = new Map<string, number>(
  OFFICIAL_CATALOG_IDS.map((id, index) => [id, index]),
);
const HOME_SECTIONS: HomeSectionDefinition[] = [
  {
    key: "movies",
    title: "Principais Filmes",
    subtitle: "Os filmes mais assistidos do momento.",
    mediaType: "movie",
  },
  {
    key: "series",
    title: "Principais Séries",
    subtitle: "As séries mais populares agora.",
    mediaType: "series",
  },
  {
    key: "anime",
    title: "Principais Animes",
    subtitle: "Os animes em destaque da temporada.",
    mediaType: "anime",
  },
];
const SEARCH_PAGE_SIZE = 24;
const MAX_LOAD_MORE_PAGES = 12;
const MAX_GENRE_PAGES = 12;
const RESULTS_GRID_CLASS =
 "grid grid-cols-[repeat(auto-fill,minmax(140px,1fr))] gap-x-4 gap-y-6 sm:grid-cols-[repeat(auto-fill,minmax(150px,1fr))]";
const CAROUSEL_CARD_CLASS =
 "w-[138px] shrink-0 sm:w-[154px] lg:w-[164px] xl:w-[170px]";

function sectionTabLabel(mediaType: MediaType | undefined): string | null {
  switch (mediaType) {
    case "movie":
      return "Filmes";
    case "series":
      return "Séries";
    case "anime":
      return "Animes";
    default:
      return null;
  }
}

function emptyCatalogState(key: string): CatalogState {
  return {
    key,
    status: "ready",
    items: [],
    error: null,
    page: 1,
    loadingMore: false,
    exhausted: false,
    loadMoreError: null,
  };
}

/* ------------------------------------------------------------------------- */
/* Subcomponentes                                                            */
/* ------------------------------------------------------------------------- */

interface SearchFormProps {
  initialQuery: string;
  initialType: MediaType | "";
  onSubmit: (query: string, mediaType?: MediaType) => void;
  liveSearch?: boolean;
}

function SearchForm({
  initialQuery,
  initialType,
  onSubmit,
  liveSearch = false,
}: SearchFormProps) {
  const { tvMode } = useTvMode();
  const [query, setQuery] = useState(initialQuery);
  const [type, setType] = useState<MediaType | "">(initialType);
  const lastSubmittedRef = useRef({
    query: initialQuery.trim(),
    type: initialType || "",
  });

  // Sincroniza apenas mudanças externas de rota (ex.: clicar numa aba da Navbar).
  useEffect(() => {
    const nextQuery = initialQuery.trim();
    const nextType = initialType || "";
    if (
      nextQuery === lastSubmittedRef.current.query &&
      nextType === lastSubmittedRef.current.type
    ) {
      return;
    }
    lastSubmittedRef.current = { query: nextQuery, type: nextType };
    setQuery(initialQuery);
    setType(nextType);
  }, [initialQuery, initialType]);

  // Debounce de 400 ms: uma requisição por pausa de digitação, sem disparar a
  // cada tecla e sem sobrescrever a consulta mais nova (o efeito aborta a anterior).
  useEffect(() => {
    if (!liveSearch) {
      return;
    }
    const trimmed = query.trim();
    const nextType = type || "";
    if (trimmed === initialQuery.trim() && nextType === (initialType || "")) {
      return;
    }
    const timer = window.setTimeout(
      () => {
        lastSubmittedRef.current = { query: trimmed, type: nextType };
        onSubmit(trimmed, nextType || undefined);
      },
      tvMode ? 180 : 400,
    );
    return () => window.clearTimeout(timer);
  }, [liveSearch, query, type, initialQuery, initialType, onSubmit, tvMode]);

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = query.trim();
    if (!trimmed) {
      return;
    }
    const nextType = type || "";
    lastSubmittedRef.current = { query: trimmed, type: nextType };
    onSubmit(trimmed, nextType || undefined);
  };

  return (
    <form role="search" onSubmit={handleSubmit} className="w-full">
      <div className="flex flex-col gap-2.5 lg:flex-row lg:items-center">
        <label className="relative min-w-0 flex-1">
          <span className="sr-only">Buscar títulos</span>
          {tvMode ? (
            <div className="flex h-11 w-full items-center gap-2 rounded-full border border-white/40 bg-black px-4 text-sm text-white">
              <Search size={16} className="shrink-0 text-white/45" aria-hidden="true" />
              <div
                role="searchbox"
                aria-label="Buscar títulos"
                aria-live="polite"
                className="min-w-0 flex-1 truncate font-mono"
              >
                {query || (
                  <span className="font-sans text-white/40">
                    Use o teclado na tela abaixo
                  </span>
                )}
              </div>
            </div>
          ) : (
            <>
              <Search
                size={16}
                className="pointer-events-none absolute left-4 top-1/2 -translate-y-1/2 text-white/45"
                aria-hidden="true"
              />
              <input
                type="search"
                value={query}
                onChange={(event) => setQuery(event.target.value)}
                placeholder="Digite o nome de um filme, série ou anime…"
                autoComplete="off"
                autoCorrect="off"
                spellCheck={false}
                enterKeyHint="search"
                className="h-11 w-full rounded-full border border-white/40 bg-black pl-10 pr-4 text-sm text-white outline-none transition placeholder:text-white/40 focus:border-white"
              />
            </>
          )}
        </label>

        <div className="flex flex-wrap items-center gap-2">
          <label className="relative min-w-0 flex-1 sm:w-40 sm:flex-none">
            <span className="sr-only">Filtrar por tipo de mídia</span>
            <select
              value={type}
              onChange={(event) => setType(parseMediaType(event.target.value) ?? "")}
              aria-label="Tipo de mídia"
              data-focusable="true"
              className="h-11 w-full appearance-none rounded-full border border-white/40 bg-black pl-4 pr-9 text-xs font-medium text-white outline-none transition hover:border-white focus:border-white"
            >
              {MEDIA_TYPE_OPTIONS.map((option) => (
                <option key={option.value || "all"} value={option.value} className="bg-black text-white">
                  {option.label}
                </option>
              ))}
            </select>
            <ChevronDown
              size={14}
              className="pointer-events-none absolute right-3.5 top-1/2 -translate-y-1/2 text-white/60"
              aria-hidden="true"
            />
          </label>

          <button
            type="submit"
            disabled={!query.trim()}
            data-focusable="true"
            className="btn-primary h-11 shrink-0 px-6 text-xs uppercase tracking-wide disabled:cursor-not-allowed"
          >
            <Search size={14} aria-hidden="true" />
            Buscar
          </button>
        </div>
      </div>

      {tvMode && (
        <TvKeyboard
          value={query}
          onChange={setQuery}
          onSubmit={(nextQuery) => {
            const trimmed = nextQuery.trim();
            if (!trimmed) {
              return;
            }
            const nextType = type || "";
            lastSubmittedRef.current = { query: trimmed, type: nextType };
            onSubmit(trimmed, nextType || undefined);
          }}
        />
      )}
    </form>
  );
}

function SkeletonCarousel({ count = 7 }: { count?: number }) {
  return (
    <div className="flex gap-3.5 overflow-hidden" aria-hidden="true">
      {Array.from({ length: count }, (_, index) => (
        <div key={index} className={cn(CAROUSEL_CARD_CLASS, "animate-pulse")}>
          <div className="aspect-[2/3] rounded-xl border border-white/10 bg-[#1E1E1E]" />
          <div className="mt-2 h-3 w-4/5 rounded-full bg-[#1E1E1E]" />
        </div>
      ))}
    </div>
  );
}

function SkeletonGrid({ count = 8 }: { count?: number }) {
  return (
    <div className={RESULTS_GRID_CLASS} aria-hidden="true">
      {Array.from({ length: count }, (_, index) => (
        <div key={index} className="animate-pulse">
          <div className="aspect-[2/3] rounded-xl border border-white/10 bg-[#1E1E1E]" />
          <div className="mt-2 h-3 w-4/5 rounded-full bg-[#1E1E1E]" />
        </div>
      ))}
    </div>
  );
}

function SectionHeader({ title, subtitle }: { title: string; subtitle: string }) {
  return (
    <div className="mb-4">
      <h2 className="text-xl font-normal leading-tight text-white sm:text-2xl">{title}</h2>
      <p className="mt-1 text-xs text-muted sm:text-sm">{subtitle}</p>
    </div>
  );
}

function CompactEmpty({
  message,
  actionLabel,
  onAction,
}: {
  message: string;
  actionLabel?: string;
  onAction?: () => void;
}) {
  return (
    <div className="flex min-h-24 flex-wrap items-center justify-between gap-3 rounded-xl border border-dashed border-white/20 bg-[#0C0C0C] px-5 py-4 text-xs text-white/70">
      <span>{message}</span>
      {actionLabel && onAction && (
        <button type="button" className="btn-secondary min-h-9 px-4 text-xs" onClick={onAction}>
          {actionLabel}
        </button>
      )}
    </div>
  );
}

interface MediaCarouselProps {
  label: string;
  count: number;
  children: ReactNode;
  /** Scroll infinito: ainda há páginas para buscar nesta fileira. */
  hasMore?: boolean;
  loadingMore?: boolean;
  loadMoreError?: string | null;
  onLoadMore?: () => void;
}

/** Trilho horizontal com scroll suave, sem scrollbar e setas no hover (desktop). */
function MediaCarousel({
  label,
  count,
  children,
  hasMore = false,
  loadingMore = false,
  loadMoreError = null,
  onLoadMore,
}: MediaCarouselProps) {
  const trackRef = useRef<HTMLDivElement>(null);
  const onLoadMoreRef = useRef(onLoadMore);
  onLoadMoreRef.current = onLoadMore;
  const [canScrollLeft, setCanScrollLeft] = useState(false);
  const [canScrollRight, setCanScrollRight] = useState(false);

  const updateArrows = useCallback(() => {
    const element = trackRef.current;
    if (!element) {
      return;
    }
    setCanScrollLeft(element.scrollLeft > 4);
    setCanScrollRight(element.scrollLeft + element.clientWidth < element.scrollWidth - 4);
  }, []);

  const handleScroll = useCallback(() => {
    updateArrows();
    const element = trackRef.current;
    if (!element || !hasMore || loadingMore || loadMoreError) {
      return;
    }
    if (element.scrollLeft + element.clientWidth >= element.scrollWidth - 400) {
      onLoadMoreRef.current?.();
    }
  }, [hasMore, loadingMore, loadMoreError, updateArrows]);

  useEffect(() => {
    updateArrows();
    const element = trackRef.current;
    if (!element) {
      return;
    }
    const observer =
      typeof ResizeObserver !== "undefined" ? new ResizeObserver(updateArrows) : null;
    observer?.observe(element);
    window.addEventListener("resize", updateArrows);
    const frame = window.requestAnimationFrame(() => {
      updateArrows();
      const current = trackRef.current;
      if (
        current &&
        hasMore &&
        !loadingMore &&
        !loadMoreError &&
        current.scrollWidth <= current.clientWidth + 4
      ) {
        // Fileira curta (cabe inteira sem scroll): já busca a próxima página.
        onLoadMoreRef.current?.();
      }
    });
    return () => {
      observer?.disconnect();
      window.removeEventListener("resize", updateArrows);
      window.cancelAnimationFrame(frame);
    };
  }, [count, hasMore, loadingMore, loadMoreError, updateArrows]);

  const scrollByPage = (direction: -1 | 1) => {
    const element = trackRef.current;
    if (!element) {
      return;
    }
    const distance = Math.max(280, Math.round(element.clientWidth * 0.8));
    element.scrollBy({ left: direction * distance, behavior: "smooth" });
  };

  return (
    <div className="group/carousel relative">
      <div
        ref={trackRef}
        onScroll={handleScroll}
        role="list"
        aria-label={label}
        className="no-scrollbar carousel-track flex gap-3.5 overflow-x-auto scroll-smooth pb-1"
      >
        {children}
        {loadingMore &&
          Array.from({ length: 3 }, (_, index) => (
            <div
              key={`genre-skeleton-${index}`}
              aria-hidden="true"
              className={cn(CAROUSEL_CARD_CLASS, "shrink-0")}
            >
              <div className="aspect-[2/3] animate-pulse rounded-xl border border-white/10 bg-[#1E1E1E]" />
              <div className="mt-2 h-3 w-4/5 animate-pulse rounded-full bg-[#1E1E1E]" />
            </div>
          ))}
        {loadMoreError && !loadingMore && onLoadMore && (
          <div role="listitem" className="flex shrink-0 items-center px-2">
            <button
              type="button"
              onClick={() => onLoadMoreRef.current?.()}
              className="btn-secondary min-h-10 whitespace-nowrap px-4 text-[11px]"
              title={loadMoreError}
            >
              Tentar carregar mais
            </button>
          </div>
        )}
      </div>

      {canScrollLeft && (
        <button
          type="button"
          onClick={() => scrollByPage(-1)}
          aria-label={`Rolar ${label} para a esquerda`}
          className="absolute left-0 top-[calc(50%-0.85rem)] z-10 hidden h-10 w-10 -translate-y-1/2 items-center justify-center rounded-full border border-white bg-black text-white opacity-0 shadow-card transition hover:bg-white hover:text-black focus-visible:opacity-100 group-hover/carousel:opacity-100 md:flex"
        >
          <ChevronLeft size={20} aria-hidden="true" />
        </button>
      )}
      {canScrollRight && (
        <button
          type="button"
          onClick={() => scrollByPage(1)}
          aria-label={`Rolar ${label} para a direita`}
          className="absolute right-0 top-[calc(50%-0.85rem)] z-10 hidden h-10 w-10 -translate-y-1/2 items-center justify-center rounded-full border border-white bg-black text-white opacity-0 shadow-card transition hover:bg-white hover:text-black focus-visible:opacity-100 group-hover/carousel:opacity-100 md:flex"
        >
          <ChevronRight size={20} aria-hidden="true" />
        </button>
      )}
    </div>
  );
}

/* ------------------------------------------------------------------------- */
/* Página                                                                     */
/* ------------------------------------------------------------------------- */

export default function Home({
  mode,
  query,
  mediaType,
  language: routeLanguage,
  tvFilter,
  preload,
  onSearch,
  onOpenMedia,
  onOpenProgress,
  onGoHome,
}: HomeProps) {
  const { tvMode } = useTvMode();
  const trimmedQuery = query.trim();
  const preferredLanguage = normalizeLanguage(routeLanguage) || userPreferredLanguage();
  const preloadedProviders = preload?.providers ?? null;
  const preloadedContinue = preload?.continueEntries ?? null;
  const preloadedSections = preload?.sections ?? null;
  const preloadedFavorites = preload?.favorites ?? null;

  const [providers, setProviders] = useState<ProviderInfo[]>(() => preloadedProviders ?? []);
  const [selectedProvider, setSelectedProvider] = useState(() => readDefaultProvider());

  const [continueEntries, setContinueEntries] = useState<ContinueEntry[]>(
    () => preloadedContinue ?? [],
  );
  const [continueState, setContinueState] = useState<LoadState>(() =>
    preloadedContinue !== null ? "ready" : "loading",
  );
  const [continueError, setContinueError] = useState<string | null>(null);
  const [continueReloadToken, setContinueReloadToken] = useState(0);

  const [sections, setSections] = useState<Record<HomeSectionDefinition["key"], HomeSectionState>>(
    () => {
      const sectionState = (key: HomeSectionDefinition["key"]): HomeSectionState => {
        const items = preloadedSections?.[key] ?? null;
        return items !== null
          ? { status: "ready", items, error: null }
          : { status: "loading", items: [], error: null };
      };
      return {
        movies: sectionState("movies"),
        series: sectionState("series"),
        anime: sectionState("anime"),
      };
    },
  );
  const [sectionsReloadToken, setSectionsReloadToken] = useState(0);

  const browsingCatalog = mode === "search" && !trimmedQuery && Boolean(mediaType);
  const catalogKey = `${mode}|${mediaType ?? ""}|${trimmedQuery}|${selectedProvider}|${preferredLanguage}`;
  const [catalogState, setCatalogState] = useState<CatalogState>(() =>
    emptyCatalogState(catalogKey),
  );
  const [catalogReloadToken, setCatalogReloadToken] = useState(0);
  const [selectedGenre, setSelectedGenre] = useState("all");
  const activeCatalogKeyRef = useRef(catalogKey);
  activeCatalogKeyRef.current = catalogKey;
  const [genrePages, setGenrePages] = useState<Record<string, GenrePaginationState>>({});
  const genrePagesRef = useRef(genrePages);
  genrePagesRef.current = genrePages;
  const genreLoadingRef = useRef<Set<string>>(new Set());
  const browseGenreRowsRef = useRef<ReturnType<typeof buildGenreRows>>([]);
  const genreLoadMoreRef = useRef<(genre: string) => void>(() => {});

  const [favorites, setFavorites] = useState<MediaItem[]>(() => preloadedFavorites ?? []);
  const [favoritesState, setFavoritesState] = useState<LoadState>(() =>
    preloadedFavorites !== null ? "ready" : "loading",
  );
  const [favoritesError, setFavoritesError] = useState<string | null>(null);
  const [favoritesReloadToken, setFavoritesReloadToken] = useState(0);
  const [pendingFavoriteIds, setPendingFavoriteIds] = useState<Set<string>>(new Set());
  const [favoriteToast, setFavoriteToast] = useState<string | null>(null);
  const favoritesMutationVersionRef = useRef(0);
  const pendingFavoriteIdsRef = useRef<Set<string>>(new Set());
  const favoritesRef = useRef(favorites);
  favoritesRef.current = favorites;

  const favoriteIds = useMemo(() => new Set(favorites.map((item) => item.id)), [favorites]);

  const compatibleProviders = useMemo(() => {
    const catalogProviders = filterTvCatalogProviders(
      providers.filter(
        (provider) =>
          provider.capabilities.includes("catalog") &&
          (!mediaType || provider.media_types.includes(mediaType)),
      ),
      tvMode,
    );
    const hasTmdb = catalogProviders.some((provider) => provider.id === "tmdb");
    return catalogProviders
      .filter((provider) => provider.id !== "cinemeta" || !hasTmdb)
      .sort((left, right) => {
        const leftRank = OFFICIAL_CATALOG_ORDER.get(left.id) ?? 99;
        const rightRank = OFFICIAL_CATALOG_ORDER.get(right.id) ?? 99;
        return leftRank !== rightRank
          ? leftRank - rightRank
          : left.name.localeCompare(right.name, "pt-BR");
      });
  }, [providers, mediaType, tvMode]);

  useEffect(() => {
    if (preloadedProviders !== null) {
      return;
    }
    const controller = new AbortController();
    getProviders(controller.signal)
      .then((catalog) => {
        if (!controller.signal.aborted) {
          setProviders(flattenProviders(catalog));
        }
      })
      .catch((error: unknown) => {
        if (!controller.signal.aborted && !isAbortError(error)) {
          setProviders([]);
        }
      });
    return () => controller.abort();
  }, [preloadedProviders]);

  useEffect(() => {
    if (
      selectedProvider &&
      providers.length > 0 &&
      !compatibleProviders.some((provider) => provider.id === selectedProvider)
    ) {
      setSelectedProvider("");
    }
  }, [compatibleProviders, providers.length, selectedProvider]);

  // "Continuar assistindo": detalhes + progresso mais recente.
  useEffect(() => {
    if (mode !== "home") {
      return;
    }
    if (preloadedContinue !== null && continueReloadToken === 0) {
      return;
    }
    let cancelled = false;
    const controller = new AbortController();
    setContinueState("loading");
    setContinueError(null);

    void (async () => {
      try {
        const resolved = await loadContinueEntries(controller.signal);
        if (cancelled || controller.signal.aborted) {
          return;
        }
        setContinueEntries(resolved);
        setContinueState("ready");
      } catch (error) {
        if (!cancelled && !controller.signal.aborted) {
          setContinueState("error");
          setContinueError(errorMessage(error, "Não foi possível carregar o progresso."));
        }
      }
    })();

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [mode, continueReloadToken, preloadedContinue]);

  // Seções principais: catálogo de populares/em alta (TMDB discover, Cinemeta top, AniList trending).
  useEffect(() => {
    if (mode !== "home") {
      return;
    }
    const sectionsToLoad = HOME_SECTIONS.filter(
      (section) => sectionsReloadToken > 0 || preloadedSections?.[section.key] == null,
    );
    if (sectionsToLoad.length === 0) {
      return;
    }
    let cancelled = false;
    const controller = new AbortController();
    setSections((previous) => {
      const next = { ...previous };
      for (const section of sectionsToLoad) {
        next[section.key] = { ...next[section.key], status: "loading", error: null };
      }
      return next;
    });

    void (async () => {
      const results = await Promise.all(
        sectionsToLoad.map(async (section) => {
          try {
            const items = await loadDiscoverSection(section.mediaType, controller.signal);
            return {
              key: section.key,
              status: "ready" as const,
              items,
              error: null,
            };
          } catch (error) {
            if (controller.signal.aborted || isAbortError(error)) {
              return {
                key: section.key,
                status: "ready" as const,
                items: [] as MediaItem[],
                error: null,
              };
            }
            return {
              key: section.key,
              status: "error" as const,
              items: [] as MediaItem[],
              error: errorMessage(error, `Não foi possível carregar ${section.title}.`),
            };
          }
        }),
      );
      if (cancelled || controller.signal.aborted) {
        return;
      }
      setSections((previous) => {
        const next = { ...previous };
        for (const result of results) {
          next[result.key] = {
            status: result.status,
            items: result.items,
            error: result.error,
          };
        }
        return next;
      });
    })();

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [mode, sectionsReloadToken, preloadedSections]);

  // Busca paginada + catálogo automático por nicho (Filmes/Séries/Animes).
  useEffect(() => {
    if (mode !== "search" || (!trimmedQuery && !mediaType)) {
      setCatalogState(emptyCatalogState(catalogKey));
      return;
    }
    let cancelled = false;
    const controller = new AbortController();
    setCatalogState({
      key: catalogKey,
      status: "loading",
      items: [],
      error: null,
      page: 1,
      loadingMore: false,
      exhausted: false,
      loadMoreError: null,
    });

    const providerIds = selectedProvider ? [selectedProvider] : undefined;
    const request = browsingCatalog && mediaType
      ? discoverMedia(mediaType, {
          providerIds,
          language: preferredLanguage,
          page: 1,
          limit: DISCOVER_PAGE_SIZE,
          signal: controller.signal,
        })
      : searchMedia(trimmedQuery, mediaType, {
          providerIds,
          language: preferredLanguage,
          page: 1,
          limit: SEARCH_PAGE_SIZE,
          signal: controller.signal,
        });

    request
      .then((rawItems) => {
        if (cancelled || controller.signal.aborted) {
          return;
        }
        setCatalogState((previous) =>
          previous.key === catalogKey
            ? {
                ...previous,
                status: "ready",
                items: dedupeMediaItems(rawItems),
                page: 1,
                error: null,
              }
            : previous,
        );
      })
      .catch((error: unknown) => {
        if (cancelled || controller.signal.aborted || isAbortError(error)) {
          return;
        }
        setCatalogState((previous) =>
          previous.key === catalogKey
            ? {
                ...previous,
                status: "error",
                items: [],
                error: errorMessage(
                  error,
                  browsingCatalog
                    ? "Não foi possível carregar os destaques."
                    : "Não foi possível concluir a busca.",
                ),
              }
            : previous,
        );
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [
    mode,
    trimmedQuery,
    mediaType,
    selectedProvider,
    browsingCatalog,
    catalogKey,
    catalogReloadToken,
    preferredLanguage,
  ]);

  useEffect(() => {
    let cancelled = false;
    const versionAtStart = favoritesMutationVersionRef.current;
    // Sempre revalida no backend ao montar/entrar em Favoritos; o preload
    // continua servindo como pintura inicial para evitar tela vazia.
    if (favorites.length === 0) {
      setFavoritesState("loading");
    }
    setFavoritesError(null);
    getFavorites()
      .then((items) => {
        if (!cancelled) {
          if (favoritesMutationVersionRef.current === versionAtStart) {
            favoritesRef.current = items;
            setFavorites(items);
          }
          setFavoritesState("ready");
        }
      })
      .catch((error: unknown) => {
        if (cancelled) {
          return;
        }
        if (favoritesMutationVersionRef.current !== versionAtStart) {
          setFavoritesState("ready");
          return;
        }
        setFavoritesState("error");
        setFavoritesError(errorMessage(error, "Não foi possível carregar os favoritos."));
      });
    return () => {
      cancelled = true;
    };
  }, [mode, favoritesReloadToken, preloadedFavorites]);

  useEffect(() => {
    if (!favoriteToast) {
      return;
    }
    const timer = window.setTimeout(() => setFavoriteToast(null), 3200);
    return () => window.clearTimeout(timer);
  }, [favoriteToast]);

  const handleToggleFavorite = useCallback(
    async (item: MediaItem) => {
      if (pendingFavoriteIdsRef.current.has(item.id)) {
        return;
      }
      const currentFavorites = favoritesRef.current;
      const previousItem = currentFavorites.find((favorite) => favorite.id === item.id) ?? item;
      const wasFavorite = currentFavorites.some((favorite) => favorite.id === item.id);
      favoritesMutationVersionRef.current += 1;
      pendingFavoriteIdsRef.current.add(item.id);
      setPendingFavoriteIds((previous) => new Set(previous).add(item.id));
      // Atualização otimista: a UI reflete imediatamente e só reverte em erro.
      const optimistic = wasFavorite
        ? currentFavorites.filter((favorite) => favorite.id !== item.id)
        : [item, ...currentFavorites.filter((favorite) => favorite.id !== item.id)];
      favoritesRef.current = optimistic;
      setFavorites(optimistic);
      setFavoriteToast(
        wasFavorite
          ? `“${item.title}” removido dos favoritos.`
          : `“${item.title}” adicionado aos favoritos.`,
      );
      try {
        if (wasFavorite) {
          await removeFavorite(item.id);
        } else {
          const saved = await saveFavorite(item);
          const latest = favoritesRef.current;
          const withSaved = latest.map((favorite) =>
            favorite.id === item.id ? saved : favorite,
          );
          favoritesRef.current = withSaved;
          setFavorites(withSaved);
        }
      } catch (error) {
        const latest = favoritesRef.current;
        const rolledBack = wasFavorite
          ? latest.some((favorite) => favorite.id === item.id)
            ? latest
            : [previousItem, ...latest]
          : latest.filter((favorite) => favorite.id !== item.id);
        favoritesRef.current = rolledBack;
        setFavorites(rolledBack);
        setFavoriteToast(errorMessage(error, "Não foi possível atualizar os favoritos."));
      } finally {
        pendingFavoriteIdsRef.current.delete(item.id);
        setPendingFavoriteIds((previous) => {
          const next = new Set(previous);
          next.delete(item.id);
          return next;
        });
      }
    },
    [],
  );

  const favoriteButtonPending = (id: string) => pendingFavoriteIds.has(id);
  const activeCatalog =
    catalogState.key === catalogKey
      ? catalogState
      : {
          key: catalogKey,
          status: "loading" as const,
          items: [] as MediaItem[],
          error: null,
          page: 1,
          loadingMore: false,
          exhausted: false,
          loadMoreError: null,
        };

  const browseGenreRows = useMemo(() => {
    if (!browsingCatalog || activeCatalog.status !== "ready" || activeCatalog.items.length === 0) {
      return [] as ReturnType<typeof buildGenreRows>;
    }
    return buildGenreRows(activeCatalog.items);
  }, [activeCatalog.items, activeCatalog.status, browsingCatalog]);
  browseGenreRowsRef.current = browseGenreRows;
  const genreRowsWithItems = useMemo(
    () =>
      browseGenreRows.map(([genre, baseItems]) => {
        const entry = genrePages[genre];
        const items = entry ? dedupeMediaItems([...baseItems, ...entry.items]) : baseItems;
        return [genre, items, entry] as const;
      }),
    [browseGenreRows, genrePages],
  );
  const browseHasRealGenres = useMemo(
    () => hasRealGenreRows(browseGenreRows),
    [browseGenreRows],
  );

  useEffect(() => {
    setSelectedGenre("all");
  }, [catalogKey]);

  // Cada catálogo/filtro tem paginação independente por gênero.
  useEffect(() => {
    genreLoadingRef.current = new Set();
    setGenrePages({});
  }, [catalogKey, catalogReloadToken]);

  useEffect(() => {
    if (
      selectedGenre !== "all" &&
      browseGenreRows.length > 0 &&
      !browseGenreRows.some(([genre]) => genre === selectedGenre)
    ) {
      setSelectedGenre("all");
    }
  }, [browseGenreRows, selectedGenre]);

  const handleLoadMore = useCallback(async () => {
    if (mode !== "search" || (!trimmedQuery && !mediaType)) {
      return;
    }
    if (
      catalogState.key !== catalogKey ||
      catalogState.status !== "ready" ||
      catalogState.loadingMore ||
      catalogState.exhausted
    ) {
      return;
    }
    if (catalogState.page >= MAX_LOAD_MORE_PAGES) {
      setCatalogState((previous) =>
        previous.key === catalogKey ? { ...previous, exhausted: true } : previous,
      );
      return;
    }

    const requestKey = catalogKey;
    const nextPage = catalogState.page + 1;
    const providerIds = selectedProvider ? [selectedProvider] : undefined;
    setCatalogState((previous) =>
      previous.key === requestKey
        ? { ...previous, loadingMore: true, loadMoreError: null }
        : previous,
    );

    try {
      const rawItems =
        browsingCatalog && mediaType
          ? await discoverMedia(mediaType, {
              providerIds,
              language: preferredLanguage,
              page: nextPage,
              limit: DISCOVER_PAGE_SIZE,
            })
          : await searchMedia(trimmedQuery, mediaType, {
              providerIds,
              language: preferredLanguage,
              page: nextPage,
              limit: SEARCH_PAGE_SIZE,
            });
      if (activeCatalogKeyRef.current !== requestKey) {
        return;
      }
      setCatalogState((previous) => {
        if (previous.key !== requestKey) {
          return previous;
        }
        const merged = dedupeMediaItems([...previous.items, ...rawItems]);
        const added = merged.length - previous.items.length;
        return {
          ...previous,
          items: merged,
          page: nextPage,
          loadingMore: false,
          exhausted: added === 0 || nextPage >= MAX_LOAD_MORE_PAGES,
        };
      });
    } catch (error) {
      if (activeCatalogKeyRef.current !== requestKey) {
        return;
      }
      setCatalogState((previous) =>
        previous.key === requestKey
          ? {
              ...previous,
              loadingMore: false,
              loadMoreError: errorMessage(
                error,
 "Não foi possível carregar mais resultados.",
              ),
            }
          : previous,
      );
    }
  }, [
    mode,
    trimmedQuery,
    mediaType,
    selectedProvider,
    browsingCatalog,
    catalogKey,
    catalogState,
    preferredLanguage,
  ]);

  const handleGenreLoadMore = useCallback(
    (genre: string) => {
      if (!browsingCatalog || !mediaType) {
        return;
      }
      const requestKey = catalogKey;
      if (activeCatalogKeyRef.current !== requestKey) {
        return;
      }
      if (genreLoadingRef.current.has(genre)) {
        return;
      }
      const current = genrePagesRef.current[genre];
      if (current?.loading || (current && !current.hasMore)) {
        return;
      }
      const previousPage = current?.page ?? 0;
      if (previousPage >= MAX_GENRE_PAGES) {
        setGenrePages((previous) =>
          previous[genre]
            ? {
                ...previous,
                [genre]: { ...previous[genre], hasMore: false, loading: false },
              }
            : previous,
        );
        return;
      }
      const baseItems =
        browseGenreRowsRef.current.find(([name]) => name === genre)?.[1] ?? [];
      const existingItems = current
        ? dedupeMediaItems([...baseItems, ...current.items])
        : baseItems;
      const nextPage = previousPage + 1;
      genreLoadingRef.current.add(genre);
      setGenrePages((previous) => ({
        ...previous,
        [genre]: {
          items: existingItems,
          page: previousPage,
          loading: true,
          hasMore: previous[genre]?.hasMore ?? true,
          error: null,
        },
      }));
      const providerIds = selectedProvider ? [selectedProvider] : undefined;
      discoverMediaPage(mediaType, {
        providerIds,
        language: preferredLanguage,
        page: nextPage,
        limit: DISCOVER_PAGE_SIZE,
        genre,
      })
        .then((result) => {
          genreLoadingRef.current.delete(genre);
          if (activeCatalogKeyRef.current !== requestKey) {
            return;
          }
          const merged = dedupeMediaItems([...existingItems, ...result.items]);
          const added = merged.length - existingItems.length;
          const hasMore = result.hasMore && nextPage < MAX_GENRE_PAGES;
          setGenrePages((previous) => ({
            ...previous,
            [genre]: {
              items: merged,
              page: nextPage,
              loading: false,
              hasMore,
              error: null,
            },
          }));
          if (added === 0 && hasMore) {
            // Página filtrada localmente sem itens novos: avança automaticamente.
            window.setTimeout(() => {
              if (activeCatalogKeyRef.current === requestKey && mediaType) {
                genreLoadMoreRef.current(genre);
              }
            }, 0);
          }
        })
        .catch((error: unknown) => {
          genreLoadingRef.current.delete(genre);
          if (activeCatalogKeyRef.current !== requestKey || isAbortError(error)) {
            return;
          }
          setGenrePages((previous) => ({
            ...previous,
            [genre]: {
              items: existingItems,
              page: previousPage,
              loading: false,
              hasMore: true,
              error: errorMessage(error, "Não foi possível carregar mais títulos."),
            },
          }));
        });
    },
    [browsingCatalog, mediaType, catalogKey, selectedProvider, preferredLanguage],
  );
  genreLoadMoreRef.current = handleGenreLoadMore;

  const handleTvLoadGenreMore = useCallback(
    async (type: MediaType, genre: string, page: number) => {
      const providerIds = selectedProvider ? [selectedProvider] : undefined;
      const result = await discoverMediaPage(type, {
        providerIds,
        language: preferredLanguage,
        page,
        limit: DISCOVER_PAGE_SIZE,
        genre,
      });
      return { items: result.items, hasMore: result.hasMore };
    },
    [selectedProvider, preferredLanguage],
  );

  const handleSearchSubmit = useCallback(
    (query: string, nextType?: MediaType) => {
      onSearch(query, nextType);
    },
    [onSearch],
  );

  const handleTvSearch = useCallback(
    (nextQuery: string, nextType?: MediaType, nextFilter?: TvSearchFilter) => {
      onSearch(nextQuery, nextType, routeLanguage, nextFilter);
    },
    [onSearch, routeLanguage],
  );

  const tvSearchHighlights = useMemo(
    () =>
      dedupeMediaItems([
        ...sections.movies.items,
        ...sections.series.items,
        ...sections.anime.items,
        ...favorites,
      ]),
    [favorites, sections.anime.items, sections.movies.items, sections.series.items],
  );

  const activeSectionLabel = sectionTabLabel(mediaType);
  const catalogIsSearch = Boolean(trimmedQuery);
  const showCatalog = mode === "search" && (catalogIsSearch || Boolean(mediaType));
  const searchHeading = catalogIsSearch
    ? "Buscar no Mythra"
    : activeSectionLabel
      ? activeSectionLabel
      : "Buscar no Mythra";
  const searchSubtitle = catalogIsSearch
    ? mediaType
      ? `Busca de ${mediaTypeLabel(mediaType).toLowerCase()} no catálogo oficial. As extensões de vídeo são acionadas ao abrir o título.`
      : "Filmes e séries no TMDB/Cinemeta; animes no AniList. As extensões de vídeo são acionadas ao abrir o título."
    : activeSectionLabel
      ? `Títulos populares e em alta agora em ${activeSectionLabel}.`
      : "Digite um título acima ou selecione as abas Filmes, Séries ou Animes para explorar os destaques.";

  if (tvMode) {
    if (mode === "search") {
      return (
        <TvSearchPage
          initialQuery={trimmedQuery}
          mediaType={mediaType}
          tvFilter={tvFilter}
          catalog={activeCatalog}
          continueEntries={continueEntries}
          highlights={tvSearchHighlights}
          onSearch={handleTvSearch}
          onOpenMedia={onOpenMedia}
          onOpenProgress={onOpenProgress}
          onToggleFavorite={handleToggleFavorite}
          favoriteIds={favoriteIds}
          favoriteButtonPending={favoriteButtonPending}
          compatibleProviders={compatibleProviders}
          selectedProvider={selectedProvider}
          onSelectProvider={setSelectedProvider}
          onReload={() => setCatalogReloadToken((token) => token + 1)}
          onLoadMore={() => {
            void handleLoadMore();
          }}
        />
      );
    }

    return (
      <TvHomePage
        mode={mode}
        continueEntries={continueEntries}
        continueState={continueState}
        continueError={continueError}
        sections={sections}
        favorites={favorites}
        favoritesState={favoritesState}
        favoritesError={favoritesError}
        favoriteIds={favoriteIds}
        favoriteButtonPending={favoriteButtonPending}
        onOpenMedia={onOpenMedia}
        onOpenProgress={onOpenProgress}
        onToggleFavorite={(item) => {
          void handleToggleFavorite(item);
        }}
        onRetryContinue={() => setContinueReloadToken((token) => token + 1)}
        onRetrySections={() => setSectionsReloadToken((token) => token + 1)}
        onRetryFavorites={() => setFavoritesReloadToken((token) => token + 1)}
        onLoadGenreMore={handleTvLoadGenreMore}
      />
    );
  }

  return (
    <div className="mx-auto w-full max-w-[1700px] pb-10">
      {/* ============================== HOME ============================== */}
      {mode === "home" && (
        <div className="animate-fade-in">
          <section className="px-4 pb-9 pt-12 text-center sm:pb-10 sm:pt-16">
            <h1 className="text-3xl font-bold uppercase tracking-[0.06em] text-white sm:text-[42px]">
              MYTHRA
            </h1>
            <p className="mt-3 text-lg font-semibold tracking-tight text-white sm:text-2xl">
              Tudo o que você assiste, em um só lugar.
            </p>
          </section>

          <div className="space-y-8 px-4 sm:space-y-9 sm:px-6 lg:px-10">
            <section aria-label="Continuar assistindo">
              <SectionHeader
                title="Continuar assistindo"
                subtitle="Retorne de onde parou, sem precisar procurar o tempo."
              />
              {continueState === "loading" && <SkeletonCarousel count={8} />}
              {continueState === "error" && (
                <CompactEmpty
                  message={continueError ?? "Verifique se o backend está online e tente novamente."}
                  actionLabel="Tentar novamente"
                  onAction={() => setContinueReloadToken((token) => token + 1)}
                />
              )}
              {continueState === "ready" && continueEntries.length === 0 && (
                <CompactEmpty
                  message="Nada em andamento por enquanto. Escolha um título e dê play para continuar de onde parou."
                  actionLabel="Explorar filmes"
                  onAction={() => onSearch("", "movie")}
                />
              )}
              {continueState === "ready" && continueEntries.length > 0 && (
                <MediaCarousel label="Continuar assistindo" count={continueEntries.length}>
                  {continueEntries.map((entry) => (
                    <div
                      key={`${entry.progress.media_id}:${entry.progress.unit_id}`}
                      role="listitem"
                      className={cn(CAROUSEL_CARD_CLASS, "snap-start")}
                    >
                      <MediaCard
                        item={entry.item}
                        progress={entry.ratio}
                        isFavorite={favoriteIds.has(entry.item.id)}
                        favoritePending={favoriteButtonPending(entry.item.id)}
                        onOpen={() => onOpenProgress(entry.progress, entry.providerId)}
                        onToggleFavorite={handleToggleFavorite}
                      />
                    </div>
                  ))}
                </MediaCarousel>
              )}
            </section>

            {HOME_SECTIONS.map((section) => {
              const state = sections[section.key];
              return (
                <section key={section.key} aria-label={section.title}>
                  <SectionHeader title={section.title} subtitle={section.subtitle} />
                  {state.status === "loading" && <SkeletonCarousel count={8} />}
                  {state.status === "error" && (
                    <CompactEmpty
                      message={state.error ?? `Não foi possível carregar ${section.title}.`}
                      actionLabel="Tentar novamente"
                      onAction={() => setSectionsReloadToken((token) => token + 1)}
                    />
                  )}
                  {state.status === "ready" && state.items.length === 0 && (
                    <CompactEmpty
                      message={`Nenhum título disponível em ${section.title} agora.`}
                      actionLabel="Explorar"
                      onAction={() => onSearch("", section.mediaType)}
                    />
                  )}
                  {state.status === "ready" && state.items.length > 0 && (
                    <MediaCarousel label={section.title} count={state.items.length}>
                      {state.items.map((item) => (
                        <div
                          key={`${item.provider_id}:${item.id}`}
                          role="listitem"
                          className={cn(CAROUSEL_CARD_CLASS, "snap-start")}
                        >
                          <MediaCard
                            item={item}
                            isFavorite={favoriteIds.has(item.id)}
                            favoritePending={favoriteButtonPending(item.id)}
                            onOpen={onOpenMedia}
                            onToggleFavorite={handleToggleFavorite}
                          />
                        </div>
                      ))}
                    </MediaCarousel>
                  )}
                </section>
              );
            })}
          </div>
        </div>
      )}

      {/* ============================= BUSCA ============================== */}
      {mode === "search" && (
        <div className="animate-fade-in space-y-6 px-4 pt-8 sm:px-6 lg:px-10">
          <div>
            <p className="eyebrow">{activeSectionLabel ? "Explorar" : "Buscar"}</p>
            <h1 className="mt-2 text-3xl font-semibold tracking-tight text-white sm:text-4xl">
              {searchHeading}
            </h1>
            <p className="mt-2 max-w-2xl text-sm leading-relaxed text-muted">
              {searchSubtitle}
            </p>
          </div>

          <div className="rounded-2xl border border-white/25 bg-surface p-4 sm:p-5">
            <SearchForm
              initialQuery={query}
              initialType={mediaType ?? ""}
              onSubmit={handleSearchSubmit}
              liveSearch
            />

            {compatibleProviders.length > 0 && (
              <div className="mt-4 space-y-2.5 border-t border-white/10 pt-4">
                <p className="eyebrow">Catálogo</p>
                <div
                  role="radiogroup"
                  aria-label="Filtrar busca por catálogo"
                  className="flex flex-wrap gap-2"
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={!selectedProvider}
                    onClick={() => setSelectedProvider("")}
                    className={cn(
 "inline-flex min-h-9 items-center rounded-full border px-3.5 text-[11px] font-medium uppercase tracking-wide transition",
                      !selectedProvider
                        ? "border-white bg-white text-black hover:bg-white/90"
                        : "border-white/60 bg-black text-white hover:border-white hover:bg-[#222222]",
                    )}
                  >
                    Todos
                  </button>
                  {compatibleProviders.map((provider) => {
                    const selected = selectedProvider === provider.id;
                    return (
                      <button
                        key={provider.id}
                        type="button"
                        role="radio"
                        aria-checked={selected}
                        title={`${provider.name} · ${provider.capabilities.join(", ")}`}
                        onClick={() => setSelectedProvider(provider.id)}
                        className={cn(
 "inline-flex min-h-9 max-w-full items-center rounded-full border px-3.5 text-[11px] font-medium uppercase tracking-wide transition",
                          selected
                            ? "border-white bg-white text-black hover:bg-white/90"
                            : "border-white/60 bg-black text-white hover:border-white hover:bg-[#222222]",
                        )}
                      >
                        <span className="truncate">{provider.name}</span>
                      </button>
                    );
                  })}
                </div>
              </div>
            )}
          </div>

          {!showCatalog && (
            <StatusPanel
              icon={Search}
              title="O que você quer assistir?"
              description="Digite um título acima ou selecione as abas Filmes, Séries ou Animes para carregar os títulos populares e em alta."
            />
          )}

          {showCatalog && activeCatalog.status === "loading" && <SkeletonGrid count={12} />}

          {showCatalog && activeCatalog.status === "error" && (
            <StatusPanel
              tone="error"
              icon={CircleAlert}
              title={
                catalogIsSearch
                  ? "A busca não pôde ser concluída"
                  : "Não foi possível carregar os destaques"
              }
              description={activeCatalog.error ?? "Tente novamente em instantes."}
              action={
                <button
                  type="button"
                  className="btn-secondary min-h-10 px-4 text-xs"
                  onClick={() => setCatalogReloadToken((token) => token + 1)}
                >
                  <RefreshCw size={14} aria-hidden="true" />
                  Tentar novamente
                </button>
              }
            />
          )}

          {showCatalog && activeCatalog.status === "ready" && activeCatalog.items.length === 0 && (
            <StatusPanel
              icon={SearchX}
              title={
                catalogIsSearch
                  ? `Nada encontrado para “${trimmedQuery}”`
                  : `Nenhum destaque disponível em ${activeSectionLabel ?? "agora"}`
              }
              description={
                mediaType
                  ? `Não há resultados do tipo ${mediaTypeLabel(mediaType)}. Tente remover o filtro de tipo, usar outro termo ou trocar de catálogo.`
                  : "Tente outro título ou revise os filtros."
              }
            />
          )}

          {showCatalog && activeCatalog.status === "ready" && activeCatalog.items.length > 0 && (
            <div className="space-y-5">
              <p className="text-sm text-muted">
                {catalogIsSearch ? (
                  <>
                    <span className="font-semibold text-white">{activeCatalog.items.length}</span>{" "}
                    {activeCatalog.items.length === 1 ? "resultado" : "resultados"} para{" "}
                    <span className="font-semibold text-white">“{trimmedQuery}”</span>
                  </>
                ) : (
                  <>
                    <span className="font-semibold text-white">{activeCatalog.items.length}</span>{" "}
                    {activeCatalog.items.length === 1 ? "título popular" : "títulos populares"} em{" "}
                    <span className="font-semibold text-white">{activeSectionLabel}</span>
                  </>
                )}
                {mediaType ? ` · ${mediaTypeLabel(mediaType)}` : null}
                {selectedProvider
                  ? ` · ${compatibleProviders.find((provider) => provider.id === selectedProvider)?.name ?? selectedProvider}`
                  : null}
              </p>

              {browsingCatalog && browseHasRealGenres && (
                <div
                  role="tablist"
                  aria-label="Filtrar catálogo por gênero"
                  className="flex flex-wrap items-center gap-2"
                >
                  <button
                    type="button"
                    role="tab"
                    aria-selected={selectedGenre === "all"}
                    data-focusable="true"
                    onClick={() => setSelectedGenre("all")}
                    className={cn(
                      "inline-flex min-h-9 items-center rounded-full border px-3.5 text-[11px] font-medium uppercase tracking-wide transition focus:bg-white focus:text-black focus:outline-none",
                      selectedGenre === "all"
                        ? "border-white bg-white text-black hover:bg-white/90"
                        : "border-white/60 bg-black text-white hover:border-white hover:bg-[#222222]",
                    )}
                  >
                    Todos
                  </button>
                  {browseGenreRows.map(([genre]) => {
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
                          "inline-flex min-h-9 items-center rounded-full border px-3.5 text-[11px] font-medium uppercase tracking-wide transition focus:bg-white focus:text-black focus:outline-none",
                          active
                            ? "border-white bg-white text-black hover:bg-white/90"
                            : "border-white/60 bg-black text-white hover:border-white hover:bg-[#222222]",
                        )}
                      >
                        {genre}
                      </button>
                    );
                  })}
                </div>
              )}

              {browsingCatalog && browseHasRealGenres ? (
                <div className="space-y-8">
                  {(selectedGenre === "all"
                    ? genreRowsWithItems
                    : genreRowsWithItems.filter(([genre]) => genre === selectedGenre)
                  ).map(([genre, items, pagination]) => (
                    <section key={genre} aria-label={genre}>
                      <SectionHeader
                        title={genre}
                        subtitle={`${items.length} ${
                          items.length === 1 ? "título" : "títulos"
                        } em ${genre}.`}
                      />
                      <MediaCarousel
                        label={genre}
                        count={items.length}
                        hasMore={pagination?.hasMore ?? true}
                        loadingMore={pagination?.loading ?? false}
                        loadMoreError={pagination?.error ?? null}
                        onLoadMore={() => handleGenreLoadMore(genre)}
                      >
                        {items.map((item) => (
                          <div
                            key={`${item.provider_id}:${item.id}`}
                            role="listitem"
                            className={cn(CAROUSEL_CARD_CLASS, "snap-start")}
                          >
                            <MediaCard
                              item={item}
                              isFavorite={favoriteIds.has(item.id)}
                              favoritePending={favoriteButtonPending(item.id)}
                              onOpen={onOpenMedia}
                              onToggleFavorite={handleToggleFavorite}
                            />
                          </div>
                        ))}
                      </MediaCarousel>
                    </section>
                  ))}
                </div>
              ) : (
                <div className={RESULTS_GRID_CLASS}>
                  {activeCatalog.items.map((item) => (
                    <MediaCard
                      key={`${item.provider_id}:${item.id}`}
                      item={item}
                      isFavorite={favoriteIds.has(item.id)}
                      favoritePending={favoriteButtonPending(item.id)}
                      onOpen={onOpenMedia}
                      onToggleFavorite={handleToggleFavorite}
                    />
                  ))}
                </div>
              )}

              <div className="flex flex-col items-center gap-2 pt-1">
                {activeCatalog.loadMoreError && (
                  <p role="alert" className="text-xs text-white/75">
                    {activeCatalog.loadMoreError}
                  </p>
                )}
                {!activeCatalog.exhausted ? (
                  <button
                    type="button"
                    onClick={() => void handleLoadMore()}
                    disabled={activeCatalog.loadingMore}
                    className="btn-secondary min-h-11 px-6 text-xs uppercase tracking-wide disabled:cursor-not-allowed disabled:opacity-60"
                  >
                    {activeCatalog.loadingMore && (
                      <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                    )}
                    {activeCatalog.loadingMore ? "Carregando…" : "Carregar mais"}
                  </button>
                ) : activeCatalog.items.length >= SEARCH_PAGE_SIZE ? (
                  <p className="text-[11px] uppercase tracking-[0.16em] text-muted">
                    Fim dos resultados
                  </p>
                ) : null}
              </div>
            </div>
          )}
        </div>
      )}

      {/* ============================ FAVORITOS =========================== */}
      {mode === "favorites" && (
        <div className="animate-fade-in space-y-6 px-4 pt-8 sm:px-6 lg:px-10">
          <div className="flex flex-wrap items-end justify-between gap-3">
            <div>
              <p className="eyebrow">Sua biblioteca</p>
              <h1 className="mt-2 text-3xl font-semibold tracking-tight text-white sm:text-4xl">
                Favoritos
              </h1>
              <p className="mt-2 text-sm text-muted">
                Filmes, séries e animes que você guardou para assistir depois.
              </p>
            </div>
            {favoritesState === "ready" && favorites.length > 0 && (
              <span className="inline-flex items-center gap-1.5 rounded-full border border-white/40 px-3.5 py-1.5 text-[11px] font-medium uppercase tracking-wide text-white">
                <Heart size={12} className="fill-white text-white" aria-hidden="true" />
                {favorites.length} {favorites.length === 1 ? "título" : "títulos"}
              </span>
            )}
          </div>

          {favoritesState === "error" ? (
            <StatusPanel
              tone="error"
              icon={CircleAlert}
              title="Não foi possível carregar os favoritos"
              description={favoritesError ?? "Verifique se o backend está online e tente novamente."}
              action={
                <button
                  type="button"
                  className="btn-secondary min-h-10 px-4 text-xs"
                  onClick={() => setFavoritesReloadToken((token) => token + 1)}
                >
                  <RefreshCw size={14} aria-hidden="true" />
                  Tentar novamente
                </button>
              }
            />
          ) : favoritesState === "loading" && favorites.length === 0 ? (
            <SkeletonGrid count={7} />
          ) : favorites.length === 0 ? (
            <StatusPanel
              icon={Heart}
              title="Sua lista de favoritos está vazia"
              description="Toque no coração de qualquer título para guardá-lo aqui. Os favoritos ficam salvos no seu banco local."
              action={
                <button type="button" className="btn-primary min-h-10 px-5 text-xs" onClick={onGoHome}>
                  Explorar catálogo
                </button>
              }
            />
          ) : (
            <div className={RESULTS_GRID_CLASS}>
              {favorites.map((item) => (
                <MediaCard
                  key={item.id}
                  item={item}
                  isFavorite
                  favoritePending={favoriteButtonPending(item.id)}
                  onOpen={onOpenMedia}
                  onToggleFavorite={handleToggleFavorite}
                />
              ))}
            </div>
          )}
        </div>
      )}

      {/* Toast de ações de favorito */}
      {favoriteToast && (
        <div
          role="status"
          aria-live="polite"
          className="fixed bottom-[calc(5.5rem+var(--safe-bottom))] right-[max(var(--safe-right),1rem)] z-[70] flex max-w-sm animate-fade-in items-start gap-2.5 rounded-full border border-white/40 bg-surface px-4 py-3 text-xs text-white md:bottom-6 md:right-6"
        >
          <CircleAlert size={15} className="mt-0.5 shrink-0 text-white" aria-hidden="true" />
          <span className="leading-snug">{favoriteToast}</span>
        </div>
      )}
    </div>
  );
}
