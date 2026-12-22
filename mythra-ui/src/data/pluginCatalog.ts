import moviesSeriesBrManifest from "./plugins/niche-movies-series-br.json";
import moviesSeriesEnManifest from "./plugins/niche-movies-series-en.json";
import animeManifest from "./plugins/niche-anime.json";

export type NicheCatalogKey = "movies-br" | "movies-en" | "anime";

export interface NicheCatalogItem {
  key: NicheCatalogKey;
  label: string;
  summary: string;
  manifest: unknown;
}

/**
 * Catálogo rápido de extensões oficiais por nicho (espelha os manifestos em
 * `mythra-core/plugins-catalog/`). Cada item é instalável em 1 clique no modal
 * de Extensões via `POST /api/plugins` com `{ manifest }`.
 */
export const NICHE_PLUGIN_CATALOG: NicheCatalogItem[] = [
  {
    key: "movies-br",
    label: "Filmes & Séries BR",
    summary: "Coruja + Kairou (embed/HLS) · Vídeo por tmdb_id/imdb_id",
    manifest: moviesSeriesBrManifest,
  },
  {
    key: "movies-en",
    label: "Filmes & Séries EN",
    summary: "Torrentio (magnet) + VidLink/VidSrc/EmbedWave (embed) · Vídeo",
    manifest: moviesSeriesEnManifest,
  },
  {
    key: "anime",
    label: "Animes",
    summary: "Kairou (Dublado/Legendado PT-BR) + MegaPlay (PT-BR) + AniFlow (EN) por AniList ID",
    manifest: animeManifest,
  },
];
