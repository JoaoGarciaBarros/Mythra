export type TvSearchFilter = "all" | "video" | "anime";

export function isTvSearchFilter(value: string | null | undefined): value is TvSearchFilter {
  return value === "all" || value === "video" || value === "anime";
}

export const TV_SEARCH_FILTERS: ReadonlyArray<{ id: TvSearchFilter; label: string }> = [
  { id: "all", label: "Todos" },
  { id: "video", label: "Filmes & Séries" },
  { id: "anime", label: "Animes" },
];

export type TvHomeTab = "home" | "movie" | "series" | "anime";

export const TV_HOME_TABS: ReadonlyArray<{ id: TvHomeTab; label: string; href: string }> = [
  { id: "home", label: "Início", href: "#/" },
  { id: "movie", label: "Filmes", href: "#/search?type=movie" },
  { id: "series", label: "Séries", href: "#/search?type=series" },
  { id: "anime", label: "Animes", href: "#/search?type=anime" },
];
