import type { MediaItem } from "../types/mythra";

const TV_RECENT_SEARCHES_KEY = "mythra-tv-recent-searches";
const TV_RECENT_ITEMS_KEY = "mythra-tv-recent-items";
const MAX_RECENT_SEARCHES = 8;
const MAX_RECENT_ITEMS = 9;

function normalizeStoredMediaItem(raw: unknown): MediaItem | null {
  if (typeof raw !== "object" || raw === null) {
    return null;
  }
  const record = raw as Record<string, unknown>;
  if (
    typeof record.id !== "string" ||
    typeof record.title !== "string" ||
    typeof record.provider_id !== "string" ||
    (record.media_type !== "movie" &&
      record.media_type !== "series" &&
      record.media_type !== "anime")
  ) {
    return null;
  }
  return {
    ...(record as unknown as MediaItem),
    external_ids:
      typeof record.external_ids === "object" && record.external_ids !== null
        ? (record.external_ids as Record<string, string>)
        : {},
  };
}

export function readTvRecentItems(): MediaItem[] {
  if (typeof window === "undefined") {
    return [];
  }
  try {
    const raw = window.localStorage.getItem(TV_RECENT_ITEMS_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    const seen = new Set<string>();
    const out: MediaItem[] = [];
    for (const entry of parsed) {
      const item = normalizeStoredMediaItem(entry);
      if (!item) continue;
      const key = `${item.provider_id}:${item.id}`;
      if (seen.has(key)) continue;
      seen.add(key);
      out.push(item);
      if (out.length >= MAX_RECENT_ITEMS) break;
    }
    return out;
  } catch {
    return [];
  }
}

export function persistTvRecentItems(items: MediaItem[]): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(
      TV_RECENT_ITEMS_KEY,
      JSON.stringify(items.slice(0, MAX_RECENT_ITEMS)),
    );
  } catch {
    // localStorage indisponível: mantém apenas em memória.
  }
}

export function addTvRecentItem(items: MediaItem[], item: MediaItem): MediaItem[] {
  const key = `${item.provider_id}:${item.id}`;
  const next = [
    item,
    ...items.filter((existing) => `${existing.provider_id}:${existing.id}` !== key),
  ].slice(0, MAX_RECENT_ITEMS);
  persistTvRecentItems(next);
  return next;
}

export function readTvRecentSearches(): string[] {
  if (typeof window === "undefined") {
    return [];
  }
  try {
    const raw = window.localStorage.getItem(TV_RECENT_SEARCHES_KEY);
    if (!raw) {
      return [];
    }
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) {
      return [];
    }
    const unique: string[] = [];
    const seen = new Set<string>();
    for (const value of parsed) {
      if (typeof value !== "string") {
        continue;
      }
      const trimmed = value.trim();
      const key = trimmed.toLowerCase();
      if (!trimmed || seen.has(key)) {
        continue;
      }
      seen.add(key);
      unique.push(trimmed);
      if (unique.length >= MAX_RECENT_SEARCHES) {
        break;
      }
    }
    return unique;
  } catch {
    return [];
  }
}

export function persistTvRecentSearches(items: string[]): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    window.localStorage.setItem(
      TV_RECENT_SEARCHES_KEY,
      JSON.stringify(items.slice(0, MAX_RECENT_SEARCHES)),
    );
  } catch {
    // localStorage indisponível: mantém apenas em memória.
  }
}

export function addTvRecentSearch(items: string[], term: string): string[] {
  const trimmed = term.trim();
  if (!trimmed) {
    return items;
  }
  const normalized = trimmed.toLowerCase();
  const next = [
    trimmed,
    ...items.filter((item) => item.trim().toLowerCase() !== normalized),
  ].slice(0, MAX_RECENT_SEARCHES);
  persistTvRecentSearches(next);
  return next;
}
