import { useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import {
  ArrowRight,
  BookOpen,
  ChevronDown,
  CircleAlert,
  Clapperboard,
  Heart,
  History,
  Layers,
  Play,
  RefreshCw,
  Search,
  SearchX,
  Sparkles,
  TriangleAlert,
} from "lucide-react";
import type { LucideIcon } from "lucide-react";

import {
  getContinueWatching,
  getFavorites,
  getMediaDetails,
  getProviders,
  inferProviderId,
  isAbortError,
  rememberMediaProvider,
  searchMedia,
  toggleFavorite,
} from "../api/client";
import MediaCard from "../components/MediaCard";
import { MythraEmblem, MythraMonogram } from "../components/MythraLogo";
import StatusPanel from "../components/StatusPanel";
import { cn } from "../lib/cn";
import {
  errorMessage,
  isReadingMediaType,
  LANGUAGE_OPTIONS,
  languageLabel,
  MEDIA_TYPE_OPTIONS,
  mediaTypeLabel,
  normalizeLanguage,
  parseMediaType,
  progressRatio,
} from "../lib/format";
import type { MediaItem, MediaType, ProviderInfo, WatchProgress } from "../types/mythra";

/** Separa "Continuar assistindo" (vídeo) de "Continuar lendo" (leitura). */
export type ContinueKind = "video" | "reading";

export interface HomeProps {
  mode: "home" | "search" | "favorites";
  /** Consulta atual da rota `#/search?q=...`. */
  query: string;
  mediaType?: MediaType;
  language?: string;
  onSearch: (query: string, mediaType?: MediaType, language?: string) => void;
  onOpenMedia: (item: MediaItem) => void;
  onOpenProgress: (progress: WatchProgress, providerId: string, kind: ContinueKind) => void;
  onGoHome: () => void;
}

type LoadState = "loading" | "ready" | "error";

interface SearchState {
  key: string;
  status: LoadState;
  items: MediaItem[];
  error: string | null;
}

interface ContinueEntry {
  progress: WatchProgress;
  item: MediaItem;
  providerId: string;
  ratio: number;
  kind: ContinueKind;
}

const QUICK_SUGGESTIONS = ["matrix", "batman", "frieren", "frankenstein"] as const;
const CATALOG_QUERIES = ["matrix", "batman", "duna"] as const;
const READING_PROVIDER_HINTS = new Set([
  "mangadex",
  "anilist",
  "niche-manga-manhwa",
  "niche-books-comics",
]);
/** Catálogos oficiais por nicho exibidos nos chips da busca (sem scrapers externos). */
const OFFICIAL_CATALOG_IDS = ["tmdb", "cinemeta", "anilist"] as const;
const OFFICIAL_CATALOG_ORDER = new Map<string, number>(
  OFFICIAL_CATALOG_IDS.map((id, index) => [id, index]),
);
const GRID_CLASS =
  "grid grid-cols-2 gap-x-4 gap-y-7 sm:grid-cols-3 sm:gap-x-5 md:grid-cols-4 lg:grid-cols-5 2xl:grid-cols-6";

function placeholderItem(
  progress: WatchProgress,
  providerId: string,
  kind: ContinueKind,
): MediaItem {
  return {
    id: progress.media_id,
    external_ids: {},
    title: progress.unit_id || progress.media_id,
    synopsis: null,
    poster_url: null,
    banner_url: null,
    alternative_titles: [],
    year: null,
    media_type: kind === "reading" ? "book" : "movie",
    provider_id: providerId || "desconhecido",
  };
}

/** Junta os grupos legados de `/api/providers` quando `providers` não vier. */
function flattenProviders(catalog: {
  providers?: ProviderInfo[];
  metadata: ProviderInfo[];
  video: ProviderInfo[];
  reading: ProviderInfo[];
}): ProviderInfo[] {
  if (catalog.providers && catalog.providers.length > 0) {
    return catalog.providers;
  }
  const byId = new Map<string, ProviderInfo>();
  for (const provider of [...catalog.metadata, ...catalog.video, ...catalog.reading]) {
    if (!byId.has(provider.id)) {
      byId.set(provider.id, provider);
    }
  }
  return [...byId.values()].sort((left, right) => left.id.localeCompare(right.id));
}

/* ------------------------------------------------------------------------- */
/* Subcomponentes internos da Home                                           */
/* ------------------------------------------------------------------------- */

interface SearchFormProps {
  initialQuery: string;
  initialType: MediaType | "";
  initialLanguage: string;
  variant: "hero" | "compact";
  onSubmit: (query: string, mediaType?: MediaType, language?: string) => void;
  /** Na rota de busca, dispara a pesquisa automaticamente após 500 ms. */
  liveSearch?: boolean;
}

function SearchForm({
  initialQuery,
  initialType,
  initialLanguage,
  variant,
  onSubmit,
  liveSearch = false,
}: SearchFormProps) {
  const [query, setQuery] = useState(initialQuery);
  const [type, setType] = useState<MediaType | "">(initialType);
  const [language, setLanguage] = useState(initialLanguage);
  const lastSubmittedQueryRef = useRef(initialQuery.trim());
  const lastSubmittedLanguageRef = useRef(normalizeLanguage(initialLanguage));

  useEffect(() => {
    // Não sobrescreve o que o usuário está digitando quando a mudança da prop
    // veio do próprio debounce (evita perder caracteres em digitação rápida).
    if (initialQuery.trim() === lastSubmittedQueryRef.current) {
      const normalized = normalizeLanguage(initialLanguage);
      if (normalized !== lastSubmittedLanguageRef.current) {
        lastSubmittedLanguageRef.current = normalized;
        setLanguage(normalized);
      }
      return;
    }
    lastSubmittedQueryRef.current = initialQuery.trim();
    lastSubmittedLanguageRef.current = normalizeLanguage(initialLanguage);
    setQuery(initialQuery);
    setType(initialType);
    setLanguage(normalizeLanguage(initialLanguage));
  }, [initialQuery, initialType, initialLanguage]);

  // Debounce de 500 ms: a rota só muda depois que o usuário para de digitar;
  // a busca anterior é cancelada pelo AbortController no efeito da Home.
  useEffect(() => {
    if (!liveSearch) {
      return;
    }
    const trimmed = query.trim();
    const nextType = type || undefined;
    const normalizedLanguage = normalizeLanguage(language);
    const nextLanguage = normalizedLanguage || undefined;
    if (
      trimmed === initialQuery.trim() &&
      nextType === (initialType || undefined) &&
      normalizedLanguage === normalizeLanguage(initialLanguage)
    ) {
      return;
    }
    const timer = window.setTimeout(() => {
      lastSubmittedQueryRef.current = trimmed;
      lastSubmittedLanguageRef.current = normalizedLanguage;
      onSubmit(trimmed, nextType, nextLanguage);
    }, 500);
    return () => window.clearTimeout(timer);
  }, [liveSearch, query, type, language, initialQuery, initialType, initialLanguage, onSubmit]);

  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const trimmed = query.trim();
    if (!trimmed) {
      return;
    }
    const normalizedLanguage = normalizeLanguage(language);
    lastSubmittedQueryRef.current = trimmed;
    lastSubmittedLanguageRef.current = normalizedLanguage;
    onSubmit(trimmed, type || undefined, normalizedLanguage || undefined);
  };

  return (
    <form
      role="search"
      onSubmit={handleSubmit}
      className={cn("w-full", variant === "hero" && "max-w-3xl")}
    >
      <div className="flex flex-col gap-2.5 sm:flex-row">
        <label className="relative min-w-0 flex-1">
          <span className="sr-only">Buscar títulos</span>
          <Search
            size={18}
            className="pointer-events-none absolute left-4 top-1/2 -translate-y-1/2 text-white/50"
            aria-hidden="true"
          />
          <input
            type="search"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder="Busque por Matrix, Batman, Frieren ou Frankenstein…"
            autoComplete="off"
            autoCorrect="off"
            spellCheck={false}
            enterKeyHint="search"
            className="h-12 w-full rounded border border-white/80 bg-black/80 backdrop-blur-sm pl-11 pr-4 text-sm text-white shadow-inner outline-none transition placeholder:text-white/35 focus:border-white focus:bg-black focus:ring-2 focus:ring-white/40 sm:h-[3.25rem] sm:text-[15px]"
          />
        </label>

        <div className="flex flex-col gap-2.5 sm:flex-row sm:flex-wrap sm:items-center">
          <label className="relative min-w-0 sm:w-40 sm:flex-none">
            <span className="sr-only">Filtrar por tipo de mídia</span>
            <select
              value={type}
              onChange={(event) => setType(parseMediaType(event.target.value) ?? "")}
              aria-label="Tipo de mídia"
              className="h-12 w-full appearance-none rounded border border-white/80 bg-black/80 backdrop-blur-sm pl-3.5 pr-9 text-sm font-medium text-white/85 outline-none transition hover:border-white focus:border-white sm:h-[3.25rem]"
            >
              {MEDIA_TYPE_OPTIONS.map((option) => (
                <option key={option.value || "all"} value={option.value}>
                  {option.label}
                </option>
              ))}
            </select>
            <ChevronDown
              size={16}
              className="pointer-events-none absolute right-3 top-1/2 -translate-y-1/2 text-white/50"
              aria-hidden="true"
            />
          </label>

          <label className="relative min-w-0 sm:w-40 sm:flex-none">
            <span className="sr-only">Filtrar por idioma</span>
            <select
              value={normalizeLanguage(language)}
              onChange={(event) => setLanguage(normalizeLanguage(event.target.value))}
              aria-label="Idioma"
              className="h-12 w-full appearance-none rounded border border-white/80 bg-black/80 backdrop-blur-sm pl-3.5 pr-9 text-sm font-medium text-white/85 outline-none transition hover:border-white focus:border-white sm:h-[3.25rem]"
            >
              {LANGUAGE_OPTIONS.map((option) => (
                <option key={option.value || "all"} value={option.value}>
                  {option.value ? `Idioma: ${option.label}` : option.label}
                </option>
              ))}
            </select>
            <ChevronDown
              size={16}
              className="pointer-events-none absolute right-3 top-1/2 -translate-y-1/2 text-white/50"
              aria-hidden="true"
            />
          </label>

          <button
            type="submit"
            disabled={!query.trim()}
            className="inline-flex h-12 w-full shrink-0 items-center justify-center gap-2 rounded bg-white px-4 text-sm font-semibold text-black shadow-glow-sm transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-50 sm:h-[3.25rem] sm:w-auto sm:px-5"
          >
            <Search size={17} aria-hidden="true" />
            Buscar
          </button>
        </div>
      </div>
    </form>
  );
}

function QuickSuggestions({
  onPick,
  className,
}: {
  onPick: (query: string) => void;
  className?: string;
}) {
  return (
    <div className={cn("flex flex-wrap items-center gap-2", className)}>
      <span className="mr-1 text-xs text-white/50">Sugestões:</span>
      {QUICK_SUGGESTIONS.map((term) => (
        <button
          key={term}
          type="button"
          onClick={() => onPick(term)}
          className="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-white/80 bg-white/[0.03] px-3.5 text-xs font-medium text-white/75 transition hover:border-white hover:bg-white/10 hover:text-white"
        >
          <Search size={12} aria-hidden="true" />
          {term}
        </button>
      ))}
    </div>
  );
}

function SectionHeading({
  icon: Icon,
  title,
  subtitle,
  action,
}: {
  icon: LucideIcon;
  title: string;
  subtitle?: string;
  action?: ReactNode;
}) {
  return (
    <div className="mb-5 flex items-end justify-between gap-4">
      <div className="min-w-0">
        <div className="flex items-center gap-2.5">
          <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded border border-white/80 bg-white/10 text-white">
            <Icon size={18} aria-hidden="true" />
          </span>
          <h2 className="text-xl font-bold tracking-tight text-white sm:text-2xl">{title}</h2>
        </div>
        {subtitle && <p className="mt-2 text-sm text-white/50">{subtitle}</p>}
      </div>
      {action && <div className="shrink-0">{action}</div>}
    </div>
  );
}

function CardSkeletonGrid({ count = 6 }: { count?: number }) {
  return (
    <div className={GRID_CLASS} aria-hidden="true">
      {Array.from({ length: count }, (_, index) => (
        <div key={index} className="animate-pulse">
          <div className="flex aspect-[2/3] items-center justify-center rounded-md border border-white/80 bg-white/[0.045]">
            <MythraMonogram className="h-9 w-9 animate-pulse text-white/30" />
          </div>
          <div className="mt-3 h-4 w-4/5 rounded bg-white/[0.06]" />
          <div className="mt-2 h-3 w-2/5 rounded bg-white/[0.04]" />
        </div>
      ))}
    </div>
  );
}

/* ------------------------------------------------------------------------- */
/* Página                                                                     */
/* ------------------------------------------------------------------------- */

/**
 * Home única para os modos `home` (Continue Assistindo + catálogo inicial),
 * `search` (resultados da rota `#/search?q=...&type=...`) e `favorites`.
 *
 * Manter os três modos no mesmo componente evita duplicar busca, favoritos e
 * cartões; o `App` apenas troca as props conforme a rota hash.
 */
export default function Home({
  mode,
  query,
  mediaType,
  language,
  onSearch,
  onOpenMedia,
  onOpenProgress,
  onGoHome,
}: HomeProps) {
  const trimmedQuery = query.trim();
  const selectedLanguage = normalizeLanguage(language);
  const [providers, setProviders] = useState<ProviderInfo[]>([]);
  const [selectedProvider, setSelectedProvider] = useState("");
  const searchKey = `${trimmedQuery}::${mediaType ?? ""}::${selectedLanguage}::${selectedProvider}`;

  /* ----------------------------- Catálogo ------------------------------ */
  const [catalogItems, setCatalogItems] = useState<MediaItem[]>([]);
  const [catalogState, setCatalogState] = useState<LoadState>("loading");
  const [catalogError, setCatalogError] = useState<string | null>(null);
  const [catalogReloadToken, setCatalogReloadToken] = useState(0);

  /* --------------------------- Continuar ------------------------------- */
  const [continueVideoEntries, setContinueVideoEntries] = useState<ContinueEntry[]>([]);
  const [continueReadingEntries, setContinueReadingEntries] = useState<ContinueEntry[]>([]);
  const [continueState, setContinueState] = useState<LoadState>("loading");
  const [continueError, setContinueError] = useState<string | null>(null);
  const [continueReloadToken, setContinueReloadToken] = useState(0);

  /* ------------------------------ Busca -------------------------------- */
  const [searchState, setSearchState] = useState<SearchState>({
    key: "",
    status: "ready",
    items: [],
    error: null,
  });
  const [searchReloadToken, setSearchReloadToken] = useState(0);

  /* ---------------------------- Favoritos ------------------------------ */
  const [favorites, setFavorites] = useState<MediaItem[]>([]);
  const [favoritesState, setFavoritesState] = useState<LoadState>("loading");
  const [favoritesError, setFavoritesError] = useState<string | null>(null);
  const [favoritesReloadToken, setFavoritesReloadToken] = useState(0);
  const [pendingFavoriteIds, setPendingFavoriteIds] = useState<Set<string>>(new Set());
  const [favoriteToast, setFavoriteToast] = useState<string | null>(null);

  const favoriteIds = useMemo(() => new Set(favorites.map((item) => item.id)), [favorites]);

  const compatibleProviders = useMemo(() => {
    const official = providers.filter((provider) => {
      if (!provider.capabilities.includes("catalog")) {
        return false;
      }
      const isOfficial = (OFFICIAL_CATALOG_IDS as readonly string[]).includes(
        provider.id,
      );
      // Catálogos oficiais por nicho + extensão externa de livros
      // (niche-books-comics: Gutendex, Open Library, Archive e Google Books).
      const isBookCatalog =
        mediaType === "book" &&
        provider.id !== "anilist" &&
        provider.media_types.includes("book");
      if (!isOfficial && !isBookCatalog) {
        return false;
      }
      return !mediaType || provider.media_types.includes(mediaType);
    });
    // TMDB é o catálogo principal; Cinemeta só aparece como chip quando é o
    // fallback ativo (sem TMDB_API_KEY configurada).
    const hasTmdb = official.some((provider) => provider.id === "tmdb");
    return official
      .filter((provider) => provider.id !== "cinemeta" || !hasTmdb)
      .sort(
        (left, right) =>
          (OFFICIAL_CATALOG_ORDER.get(left.id) ?? 99) -
          (OFFICIAL_CATALOG_ORDER.get(right.id) ?? 99),
      );
  }, [providers, mediaType]);

  // Lista dinâmica de provedores para os chips de fonte da busca.
  useEffect(() => {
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
  }, []);

  // Se o tipo de mídia mudar e o provedor selecionado não for compatível,
  // volta para "Todas as fontes".
  useEffect(() => {
    if (
      selectedProvider &&
      providers.length > 0 &&
      !compatibleProviders.some((provider) => provider.id === selectedProvider)
    ) {
      setSelectedProvider("");
    }
  }, [compatibleProviders, providers.length, selectedProvider]);

  // Catálogo inicial: consultas rápidas nos catálogos oficiais por nicho.
  useEffect(() => {
    if (mode !== "home") {
      return;
    }

    let cancelled = false;
    const controller = new AbortController();
    setCatalogState("loading");
    setCatalogError(null);

    void (async () => {
      const results = await Promise.allSettled(
        CATALOG_QUERIES.map((term) =>
          searchMedia(term, "movie", { signal: controller.signal }),
        ),
      );
      if (cancelled) {
        return;
      }

      const merged: MediaItem[] = [];
      const seen = new Set<string>();
      let failures = 0;
      let firstFailure: unknown = null;

      for (const result of results) {
        if (result.status === "fulfilled") {
          for (const item of result.value) {
            const key = `${item.provider_id}:${item.id}`;
            if (!seen.has(key)) {
              seen.add(key);
              merged.push(item);
            }
          }
        } else {
          failures += 1;
          firstFailure ??= result.reason;
        }
      }

      if (failures === results.length) {
        setCatalogState("error");
        setCatalogError(
          errorMessage(firstFailure, "Não foi possível carregar o catálogo inicial."),
        );
        return;
      }

      setCatalogItems(merged);
      setCatalogState("ready");
    })();

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [mode, catalogReloadToken]);

  // "Continuar assistindo" + "Continuar lendo": o backend devolve só
  // media_id/unit_id; buscamos os detalhes para exibir pôster/título, inferimos
  // o provedor (mapa local + prefixo do ID) e separamos pelo media_type — livros,
  // mangás e manhwas vão para a estante; o restante fica em vídeo. Se os
  // detalhes falharem, usamos um placeholder e uma pista pelo id do provedor.
  useEffect(() => {
    if (mode !== "home") {
      return;
    }

    let cancelled = false;
    setContinueState("loading");
    setContinueError(null);

    void (async () => {
      try {
        const progressItems = await getContinueWatching();
        if (cancelled) {
          return;
        }

        const resolved = await Promise.all(
          progressItems.map(async (progress): Promise<ContinueEntry | null> => {
            const ratio = progressRatio(progress);
            if (ratio === null) {
              return null;
            }

            const providerId = inferProviderId(progress.media_id);
            let item: MediaItem | null = null;
            if (providerId) {
              try {
                item = await getMediaDetails(providerId, progress.media_id);
                rememberMediaProvider(progress.media_id, providerId);
              } catch {
                item = null;
              }
            }

            const kind: ContinueKind = item
              ? isReadingMediaType(item.media_type)
                ? "reading"
                : "video"
              : READING_PROVIDER_HINTS.has(providerId.toLowerCase())
                ? "reading"
                : "video";

            return {
              progress,
              item: item ?? placeholderItem(progress, providerId, kind),
              providerId,
              ratio,
              kind,
            };
          }),
        );

        if (cancelled) {
          return;
        }

        const entries = resolved.filter((entry): entry is ContinueEntry => entry !== null);
        setContinueVideoEntries(entries.filter((entry) => entry.kind === "video"));
        setContinueReadingEntries(entries.filter((entry) => entry.kind === "reading"));
        setContinueState("ready");
      } catch (error) {
        if (!cancelled) {
          setContinueState("error");
          setContinueError(errorMessage(error, "Não foi possível carregar o progresso."));
        }
      }
    })();

    return () => {
      cancelled = true;
    };
  }, [mode, continueReloadToken]);

  // Busca da rota `#/search?q=...&type=...` com cancelamento de requisições
  // anteriores ao mudar consulta, tipo, provedor ou sair da tela.
  useEffect(() => {
    if (mode !== "search" || !trimmedQuery) {
      setSearchState({ key: searchKey, status: "ready", items: [], error: null });
      return;
    }

    let cancelled = false;
    const controller = new AbortController();
    setSearchState({ key: searchKey, status: "loading", items: [], error: null });

    searchMedia(trimmedQuery, mediaType, {
      providerIds: selectedProvider ? [selectedProvider] : undefined,
      language: selectedLanguage || undefined,
      signal: controller.signal,
    })
      .then((items) => {
        if (!cancelled && !controller.signal.aborted) {
          setSearchState({ key: searchKey, status: "ready", items, error: null });
        }
      })
      .catch((error: unknown) => {
        if (cancelled || controller.signal.aborted || isAbortError(error)) {
          return;
        }
        setSearchState({
          key: searchKey,
          status: "error",
          items: [],
          error: errorMessage(error, "Não foi possível concluir a busca."),
        });
      });

    return () => {
      cancelled = true;
      controller.abort();
    };
  }, [
    mode,
    trimmedQuery,
    mediaType,
    selectedLanguage,
    selectedProvider,
    searchKey,
    searchReloadToken,
  ]);

  // Favoritos: carregados em qualquer modo (para os corações dos cards) e
  // usados como conteúdo da aba Favoritos.
  useEffect(() => {
    let cancelled = false;
    setFavoritesState("loading");
    setFavoritesError(null);

    getFavorites()
      .then((items) => {
        if (!cancelled) {
          setFavorites(items);
          setFavoritesState("ready");
        }
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setFavoritesState("error");
          setFavoritesError(errorMessage(error, "Não foi possível carregar os favoritos."));
        }
      });

    return () => {
      cancelled = true;
    };
  }, [mode, favoritesReloadToken]);

  // Auto-dismiss do toast de favoritos.
  useEffect(() => {
    if (!favoriteToast) {
      return;
    }
    const timer = window.setTimeout(() => setFavoriteToast(null), 3600);
    return () => window.clearTimeout(timer);
  }, [favoriteToast]);

  const handleToggleFavorite = async (item: MediaItem) => {
    if (pendingFavoriteIds.has(item.id)) {
      return;
    }

    setPendingFavoriteIds((previous) => new Set(previous).add(item.id));
    try {
      const nowFavorite = await toggleFavorite(item);
      setFavorites((previous) =>
        nowFavorite
          ? [item, ...previous.filter((favorite) => favorite.id !== item.id)]
          : previous.filter((favorite) => favorite.id !== item.id),
      );
      setFavoriteToast(
        nowFavorite
          ? `“${item.title}” adicionado aos favoritos.`
          : `“${item.title}” removido dos favoritos.`,
      );
    } catch (error) {
      setFavoriteToast(errorMessage(error, "Não foi possível atualizar os favoritos."));
    } finally {
      setPendingFavoriteIds((previous) => {
        const next = new Set(previous);
        next.delete(item.id);
        return next;
      });
    }
  };

  // Evita exibir resultados antigos por um frame quando a consulta muda.
  const effectiveSearch: SearchState =
    searchState.key === searchKey && trimmedQuery
      ? searchState
      : { key: searchKey, status: "loading", items: [], error: null };

  const favoriteButtonPending = (id: string) => pendingFavoriteIds.has(id);

  /* ------------------------------ Render ------------------------------- */

  return (
    <div className="mx-auto w-full max-w-[1600px] px-4 pb-14 pt-5 sm:px-6 sm:pt-7 lg:px-10">
      {/* ============================== HOME ============================== */}
      {mode === "home" && (
        <div className="animate-fade-in space-y-11 sm:space-y-14">
          <section className="relative overflow-hidden rounded-md border border-white/80 bg-black/80 backdrop-blur-sm shadow-card">
            <div className="bg-grid-fade pointer-events-none absolute inset-0 opacity-70" aria-hidden="true" />
            <div className="relative px-5 py-8 sm:px-8 sm:py-11 lg:px-12 lg:py-14">
              <div className="flex flex-col items-center text-center">
                <MythraEmblem className="h-16 w-16 text-white sm:h-20 sm:w-20" />
                <p className="mt-4 text-2xl font-semibold uppercase tracking-[0.35em] text-white sm:text-3xl">
                  MYTHRA
                </p>
                <p className="mt-2 text-sm tracking-wider text-white/60">
                  Agregador Open-Source de Mídia &amp; Leitura
                </p>
              </div>

              <div className="mt-8 sm:mt-10">
              <span className="inline-flex items-center gap-2 rounded-sm border border-white/80 bg-white/10 px-3 py-1.5 text-[11px] font-semibold text-white">
                <Sparkles size={13} aria-hidden="true" />
                Biblioteca local-first para vídeo e leitura
              </span>
              <h1 className="mt-5 max-w-4xl text-[2rem] font-bold leading-[1.08] tracking-[-0.03em] text-white sm:text-5xl lg:text-6xl">
                Tudo o que você assiste e lê, em{" "}
                <span className="text-white">
                  um só lugar.
                </span>
              </h1>
              <p className="mt-4 max-w-2xl text-sm leading-relaxed text-white/65 sm:text-base">
                Filmes, séries, animes, mangás e livros na mesma biblioteca. Busque, dê play e
                continue de onde parou — o progresso fica salvo no seu{" "}
                <code className="rounded bg-white/[0.06] px-1.5 py-0.5 font-mono text-[0.85em] text-white">
                  mythra-core
                </code>{" "}
                local.
              </p>

              <div className="mt-7">
                <SearchForm
                  variant="hero"
                  initialQuery=""
                  initialType=""
                  initialLanguage=""
                  onSubmit={onSearch}
                />
              </div>
              <QuickSuggestions onPick={(term) => onSearch(term)} className="mt-4" />
              </div>
            </div>
          </section>

          {/* Continuar assistindo */}
          <section aria-label="Continuar assistindo">
            <SectionHeading
              icon={History}
              title="Continuar assistindo"
              subtitle="Retome de onde parou, sem precisar procurar o tempo."
              action={
                continueState === "ready" && continueVideoEntries.length > 0 ? (
                  <span className="inline-flex items-center gap-1.5 rounded-sm border border-white/80 bg-white/[0.03] px-3 py-1.5 text-xs font-medium text-white/75">
                    <span className="h-1.5 w-1.5 rounded-full bg-white" aria-hidden="true" />
                    {continueVideoEntries.length} em andamento
                  </span>
                ) : undefined
              }
            />

            {continueState === "loading" && <CardSkeletonGrid count={4} />}

            {continueState === "error" && (
              <StatusPanel
                tone="error"
                icon={TriangleAlert}
                title="Não foi possível carregar o progresso"
                description={continueError ?? "Verifique se o backend está online e tente novamente."}
                action={
                  <button
                    type="button"
                    className="btn-secondary"
                    onClick={() => setContinueReloadToken((token) => token + 1)}
                  >
                    <RefreshCw size={15} aria-hidden="true" />
                    Tentar novamente
                  </button>
                }
              />
            )}

            {continueState === "ready" && continueVideoEntries.length === 0 && (
              <StatusPanel
                icon={Play}
                title="Nada em andamento por enquanto"
                description="Escolha um título, dê play e o Mythra salva seu progresso automaticamente para você continuar de onde parou."
                action={
                  <button
                    type="button"
                    className="btn-primary"
                    onClick={() => onSearch("matrix", "movie")}
                  >
                    <Play size={15} fill="currentColor" aria-hidden="true" />
                    Testar com "matrix"
                  </button>
                }
              />
            )}

            {continueState === "ready" && continueVideoEntries.length > 0 && (
              <div className={GRID_CLASS}>
                {continueVideoEntries.map((entry) => (
                  <MediaCard
                    key={`${entry.progress.media_id}:${entry.progress.unit_id}`}
                    item={entry.item}
                    progress={entry.ratio}
                    isFavorite={favoriteIds.has(entry.item.id)}
                    favoritePending={favoriteButtonPending(entry.item.id)}
                    onOpen={() =>
                      onOpenProgress(entry.progress, entry.providerId, "video")
                    }
                    onToggleFavorite={handleToggleFavorite}
                  />
                ))}
              </div>
            )}
          </section>

          {/* Continuar lendo (omitido em erro: o painel acima já explica a falha) */}
          {continueState !== "error" && (
            <section aria-label="Continuar lendo">
              <SectionHeading
                icon={BookOpen}
                title="Continuar lendo"
                subtitle="Livros, mangás e manhwas retomam exatamente na última página salva."
                action={
                  continueState === "ready" && continueReadingEntries.length > 0 ? (
                    <span className="inline-flex items-center gap-1.5 rounded-sm border border-white/80 bg-white/[0.03] px-3 py-1.5 text-xs font-medium text-white/75">
                      <span className="h-1.5 w-1.5 rounded-full bg-white" aria-hidden="true" />
                      {continueReadingEntries.length} na estante
                    </span>
                  ) : undefined
                }
              />

              {continueState === "loading" && <CardSkeletonGrid count={4} />}

              {continueState === "ready" && continueReadingEntries.length === 0 && (
                <StatusPanel
                  icon={BookOpen}
                  title="Sua estante está vazia"
                  description="Busque um livro no Project Gutenberg, abra o leitor e volte para continuar exatamente de onde parou. O Mythra salva a página automaticamente."
                  action={
                    <button
                      type="button"
                      className="btn-primary"
                      onClick={() => onSearch("frankenstein", "book")}
                    >
                      <BookOpen size={15} aria-hidden="true" />
                      Testar com “frankenstein”
                    </button>
                  }
                />
              )}

              {continueState === "ready" && continueReadingEntries.length > 0 && (
                <div className={GRID_CLASS}>
                  {continueReadingEntries.map((entry) => (
                    <MediaCard
                      key={`${entry.progress.media_id}:${entry.progress.unit_id}`}
                      item={entry.item}
                      progress={entry.ratio}
                      isFavorite={favoriteIds.has(entry.item.id)}
                      favoritePending={favoriteButtonPending(entry.item.id)}
                      onOpen={() =>
                        onOpenProgress(entry.progress, entry.providerId, "reading")
                      }
                      onToggleFavorite={handleToggleFavorite}
                    />
                  ))}
                </div>
              )}
            </section>
          )}

          {/* Catálogo inicial */}
          <section id="catalogo-inicial" aria-label="Catálogo inicial" className="scroll-mt-24">
            <SectionHeading
              icon={Clapperboard}
              title="Catálogo inicial"
              subtitle="Direto dos provedores ativos, sem precisar buscar."
              action={
                <button
                  type="button"
                  onClick={() => setCatalogReloadToken((token) => token + 1)}
                  disabled={catalogState === "loading"}
                  className="icon-button"
                  aria-label="Recarregar catálogo inicial"
                  title="Recarregar catálogo"
                >
                  <RefreshCw
                    size={16}
                    className={catalogState === "loading" ? "animate-spin" : undefined}
                    aria-hidden="true"
                  />
                </button>
              }
            />

            {catalogState === "loading" && <CardSkeletonGrid count={6} />}

            {catalogState === "error" && (
              <StatusPanel
                tone="error"
                icon={TriangleAlert}
                title="Não foi possível carregar o catálogo inicial"
                description={
                  catalogError ??
                  "Confirme se o mythra_server está rodando em http://127.0.0.1:8787."
                }
                action={
                  <button
                    type="button"
                    className="btn-secondary"
                    onClick={() => setCatalogReloadToken((token) => token + 1)}
                  >
                    <RefreshCw size={15} aria-hidden="true" />
                    Tentar novamente
                  </button>
                }
              />
            )}

            {catalogState === "ready" && catalogItems.length === 0 && (
              <StatusPanel
                icon={Clapperboard}
                title="Nenhum título no catálogo inicial"
                description="Os catálogos ativos não retornaram resultados para as consultas iniciais. Use a busca acima para procurar outro título."
              />
            )}

            {catalogState === "ready" && catalogItems.length > 0 && (
              <div className={GRID_CLASS}>
                {catalogItems.map((item) => (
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
          </section>
        </div>
      )}

      {/* ============================= BUSCA ============================== */}
      {mode === "search" && (
        <div className="animate-fade-in space-y-5">
          <div>
            <p className="eyebrow">Explorar</p>
            <h1 className="mt-1.5 text-2xl font-bold tracking-tight text-white sm:text-3xl">
              Buscar no Mythra
            </h1>
            <p className="mt-1.5 max-w-2xl text-sm leading-relaxed text-white/50">
              Busca Catalog-First por nicho: filmes e séries no TMDB (ou Cinemeta), animes e
              mangás no AniList e livros nos catálogos de leitura (Open Library, Archive,
              Gutendex, Open Library e Archive). As extensões de vídeo/leitura são acionadas ao abrir o título.
            </p>
          </div>

          <div className="panel p-4 sm:p-5">
            <SearchForm
              variant="compact"
              initialQuery={query}
              initialType={mediaType ?? ""}
              initialLanguage={selectedLanguage}
              onSubmit={onSearch}
              liveSearch
            />
            <QuickSuggestions
              onPick={(term) => onSearch(term, mediaType, selectedLanguage || undefined)}
              className="mt-3.5"
            />

            {compatibleProviders.length > 0 && (
              <div className="mt-4 space-y-2 border-t border-white/20 pt-4">
                <p className="eyebrow flex items-center gap-2">
                  <Layers size={13} aria-hidden="true" />
                  Catálogo
                </p>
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
                      "inline-flex min-h-11 items-center justify-center rounded border px-3.5 text-xs font-semibold transition focus-visible:outline-offset-2",
                      !selectedProvider
                        ? "border-white bg-white text-black shadow-glow-sm"
                        : "border-white/60 bg-black/40 text-white/80 hover:border-white hover:text-white",
                    )}
                  >
                    Todos os catálogos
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
                          "inline-flex min-h-11 max-w-full items-center justify-center rounded border px-3.5 text-xs font-semibold transition focus-visible:outline-offset-2",
                          selected
                            ? "border-white bg-white text-black shadow-glow-sm"
                            : "border-white/60 bg-black/40 text-white/80 hover:border-white hover:text-white",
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

          {!trimmedQuery && (
            <StatusPanel
              icon={Search}
              title="O que você quer assistir ou ler?"
              description="Digite um título acima ou escolha uma sugestão para começar. Use o seletor de tipo para filtrar por filmes, séries, animes, mangás, manhwas ou livros."
            />
          )}

          {trimmedQuery && effectiveSearch.status === "loading" && <CardSkeletonGrid count={6} />}

          {trimmedQuery && effectiveSearch.status === "error" && (
            <StatusPanel
              tone="error"
              icon={TriangleAlert}
              title="A busca não pôde ser concluída"
              description={effectiveSearch.error ?? "Tente novamente em instantes."}
              action={
                <button
                  type="button"
                  className="btn-secondary"
                  onClick={() => setSearchReloadToken((token) => token + 1)}
                >
                  <RefreshCw size={15} aria-hidden="true" />
                  Tentar novamente
                </button>
              }
            />
          )}

          {trimmedQuery &&
            effectiveSearch.status === "ready" &&
            effectiveSearch.items.length === 0 && (
              <StatusPanel
                icon={SearchX}
                title={`Nada encontrado para “${trimmedQuery}”`}
                description={
                  mediaType
                    ? `Não há resultados do tipo ${mediaTypeLabel(mediaType)}. Tente remover o filtro de tipo ou usar outro termo.`
                    : "Tente outro título ou uma das sugestões acima."
                }
              />
            )}

          {trimmedQuery &&
            effectiveSearch.status === "ready" &&
            effectiveSearch.items.length > 0 && (
              <div className="space-y-4">
                <p className="text-sm text-white/65">
                  <span className="font-semibold text-white">{effectiveSearch.items.length}</span>{" "}
                  {effectiveSearch.items.length === 1 ? "resultado" : "resultados"} para{" "}
                  <span className="font-semibold text-white">“{trimmedQuery}”</span>
                  {mediaType ? ` · ${mediaTypeLabel(mediaType)}` : null}
                  {selectedLanguage ? ` · Idioma: ${languageLabel(selectedLanguage)}` : null}
                  {selectedProvider
                    ? ` · ${compatibleProviders.find((provider) => provider.id === selectedProvider)?.name ?? selectedProvider}`
                    : null}
                </p>
                <div className={GRID_CLASS}>
                  {effectiveSearch.items.map((item) => (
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
              </div>
            )}
        </div>
      )}

      {/* ============================ FAVORITOS =========================== */}
      {mode === "favorites" && (
        <div className="animate-fade-in space-y-5">
          <div className="flex flex-wrap items-end justify-between gap-3">
            <div>
              <p className="eyebrow">Sua biblioteca</p>
              <h1 className="mt-1.5 text-2xl font-bold tracking-tight text-white sm:text-3xl">
                Favoritos
              </h1>
              <p className="mt-1.5 text-sm text-white/50">
                Filmes, séries e leituras que você guardou para depois.
              </p>
            </div>
            {favoritesState === "ready" && favorites.length > 0 && (
              <span className="inline-flex items-center gap-1.5 rounded-sm border border-white/80 bg-white/[0.08] px-3 py-1.5 text-xs font-semibold text-white">
                <Heart size={13} className="fill-white text-white" aria-hidden="true" />
                {favorites.length} {favorites.length === 1 ? "título" : "títulos"}
              </span>
            )}
          </div>

          {favoritesState === "error" ? (
            <StatusPanel
              tone="error"
              icon={TriangleAlert}
              title="Não foi possível carregar os favoritos"
              description={favoritesError ?? "Verifique se o backend está online e tente novamente."}
              action={
                <button
                  type="button"
                  className="btn-secondary"
                  onClick={() => setFavoritesReloadToken((token) => token + 1)}
                >
                  <RefreshCw size={15} aria-hidden="true" />
                  Tentar novamente
                </button>
              }
            />
          ) : favoritesState === "loading" && favorites.length === 0 ? (
            <CardSkeletonGrid count={4} />
          ) : favorites.length === 0 ? (
            <StatusPanel
              icon={Heart}
              title="Sua lista de favoritos está vazia"
              description="Toque no coração de qualquer título para guardá-lo aqui. Os favoritos ficam salvos no seu banco local."
              action={
                <button type="button" className="btn-primary" onClick={onGoHome}>
                  Explorar catálogo inicial
                  <ArrowRight size={16} aria-hidden="true" />
                </button>
              }
            />
          ) : (
            <div className={GRID_CLASS}>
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
          className="fixed bottom-[calc(6rem+var(--safe-bottom))] right-[max(var(--safe-right),1rem)] z-[70] flex max-w-sm animate-fade-in items-start gap-2.5 rounded-md border border-white/80 bg-black/80 px-4 py-3 text-sm text-white shadow-card backdrop-blur-sm md:bottom-[calc(1.5rem+var(--safe-bottom))] md:right-[max(var(--safe-right),1.5rem)]"
        >
          <CircleAlert size={17} className="mt-0.5 shrink-0 text-white" aria-hidden="true" />
          <span className="leading-snug">{favoriteToast}</span>
        </div>
      )}
    </div>
  );
}
