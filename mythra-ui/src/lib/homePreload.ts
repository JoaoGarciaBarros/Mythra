import {
  discoverMedia,
  getContinueWatching,
  getFavorites,
  getMediaDetails,
  getProviders,
  inferProviderId,
  isAbortError,
  rememberMediaProvider,
} from "../api/client";
import { progressRatio } from "./format";
import type { MediaItem, MediaType, ProviderInfo, WatchProgress } from "../types/mythra";

export type HomeSectionKey = "movies" | "series" | "anime";

export interface ContinueEntry {
  progress: WatchProgress;
  item: MediaItem;
  providerId: string;
  ratio: number;
}

/**
 * Dados já carregados pela tela de abertura para a Home renderizar populada
 * assim que a intro terminar. `null` indica que aquele bloco não foi
 * pré-carregado (falhou ou ainda será buscado pela própria tela).
 */
export interface HomePreloadData {
  providers: ProviderInfo[] | null;
  sections: Record<HomeSectionKey, MediaItem[] | null>;
  continueEntries: ContinueEntry[] | null;
  favorites: MediaItem[] | null;
}

export function emptyHomePreloadData(): HomePreloadData {
  return {
    providers: null,
    sections: { movies: null, series: null, anime: null },
    continueEntries: null,
    favorites: null,
  };
}

export const MIN_SECTION_ITEMS = 28;
export const MAX_HOME_SECTION_ITEMS = 32;
export const DISCOVER_PAGE_SIZE = 30;

function normalizeTitleKey(value: string): string {
  return value
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, " ")
    .trim();
}

/**
 * Remove duplicatas por ID e por título (+ tipo/ano) preservando a ordem.
 * Usado ao juntar páginas de busca/destaques e múltiplas respostas de catálogo.
 */
export function dedupeMediaItems(items: MediaItem[]): MediaItem[] {
  const seenIds = new Set<string>();
  const seenExternal = new Set<string>();
  const seenTitles = new Set<string>();
  const unique: MediaItem[] = [];
  for (const item of items) {
    const title = normalizeTitleKey(item.title);
    const titleKey = `${item.media_type}:${title}:${item.year ?? ""}`;
    const externalKeys: string[] = [];
    const addExternalKey = (namespace: string, rawValue: string | null | undefined) => {
      const value = rawValue?.trim().toLowerCase();
      if (!value) return;
      externalKeys.push(`${item.media_type}:${namespace}:${value}`);
    };
    for (const [rawKey, rawValue] of Object.entries(item.external_ids ?? {})) {
      const namespace = rawKey.toLowerCase().replace(/_id$/, "");
      addExternalKey(namespace, typeof rawValue === "string" ? rawValue : null);
    }
    addExternalKey("tmdb", item.tmdb_id);
    addExternalKey("imdb", item.imdb_id);
    addExternalKey("anilist", item.anilist_id);
    if (
      seenIds.has(item.id) ||
      externalKeys.some((key) => seenExternal.has(key)) ||
      (title && seenTitles.has(titleKey))
    ) {
      continue;
    }
    seenIds.add(item.id);
    for (const key of externalKeys) {
      seenExternal.add(key);
    }
    if (title) {
      seenTitles.add(titleKey);
    }
    unique.push(item);
  }
  return unique;
}

export function placeholderItem(progress: WatchProgress, providerId: string): MediaItem {
  return {
    id: progress.media_id,
    external_ids: {},
    title: progress.unit_id || progress.media_id,
    synopsis: null,
    poster_url: null,
    banner_url: null,
    alternative_titles: [],
    year: null,
    media_type: "movie",
    provider_id: providerId || "desconhecido",
  };
}

export function flattenProviders(catalog: {
  providers?: ProviderInfo[];
  metadata: ProviderInfo[];
  video: ProviderInfo[];
}): ProviderInfo[] {
  if (catalog.providers && catalog.providers.length > 0) {
    return catalog.providers;
  }
  const byId = new Map<string, ProviderInfo>();
  for (const provider of [...catalog.metadata, ...catalog.video]) {
    if (!byId.has(provider.id)) {
      byId.set(provider.id, provider);
    }
  }
  return [...byId.values()].sort((left, right) => left.id.localeCompare(right.id));
}

export async function loadDiscoverSection(
  mediaType: MediaType,
  signal: AbortSignal,
): Promise<MediaItem[]> {
  const first = await discoverMedia(mediaType, {
    page: 1,
    limit: DISCOVER_PAGE_SIZE,
    signal,
  });
  let items = dedupeMediaItems(first);
  if (!signal.aborted && items.length < MIN_SECTION_ITEMS) {
    try {
      const second = await discoverMedia(mediaType, {
        page: 2,
        limit: DISCOVER_PAGE_SIZE,
        signal,
      });
      items = dedupeMediaItems([...items, ...second]);
    } catch (error) {
      if (isAbortError(error) || signal.aborted) {
        throw error;
      }
    }
  }
  return items.slice(0, MAX_HOME_SECTION_ITEMS);
}

export async function loadProviders(signal?: AbortSignal): Promise<ProviderInfo[]> {
  const catalog = await getProviders(signal);
  return flattenProviders(catalog);
}

export async function loadFavorites(): Promise<MediaItem[]> {
  return getFavorites();
}

export async function loadContinueEntries(signal?: AbortSignal): Promise<ContinueEntry[]> {
  const progressItems = await getContinueWatching();
  if (signal?.aborted) {
    return [];
  }
  const resolved = await Promise.all(
    progressItems.map(async (progress): Promise<ContinueEntry | null> => {
      if (signal?.aborted) {
        return null;
      }
      const ratio = progressRatio(progress);
      if (ratio === null) {
        return null;
      }
      const providerId = inferProviderId(progress.media_id);
      let item: MediaItem | null = null;
      if (providerId) {
        try {
          item = await getMediaDetails(providerId, progress.media_id, signal);
          if (signal?.aborted) {
            return null;
          }
          rememberMediaProvider(progress.media_id, providerId);
        } catch {
          item = null;
        }
      }
      return {
        progress,
        item: item ?? placeholderItem(progress, providerId),
        providerId,
        ratio,
      };
    }),
  );
  return resolved.filter((entry): entry is ContinueEntry => entry !== null);
}
