import moviesSeriesBrManifest from "./plugins/niche-movies-series-br.json";
import moviesSeriesEnManifest from "./plugins/niche-movies-series-en.json";
import mangaManhwaManifest from "./plugins/niche-manga-manhwa.json";
import booksComicsManifest from "./plugins/niche-books-comics.json";

export type NicheCatalogKey =
  | "movies-br"
  | "movies-en"
  | "manga-manhwa"
  | "books-comics";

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
    summary: "SuperFlixAPI + Pomfy (embed) · Video por tmdb_id/imdb_id",
    manifest: moviesSeriesBrManifest,
  },
  {
    key: "movies-en",
    label: "Filmes & Séries EN",
    summary: "Torrentio (magnet) + VidLink/111Movies/VidFast/VidSrc/EmbedWave (embed) · Video",
    manifest: moviesSeriesEnManifest,
  },
  {
    key: "manga-manhwa",
    label: "Mangá & Manhwa",
    summary: "Comick + Mangapill + WeebCentral (MangaDex desativado) · Metadata + Reading",
    manifest: mangaManhwaManifest,
  },
  {
    key: "books-comics",
    label: "Livros & HQs",
    summary: "Open Library + Archive + Gutendex + Standard Ebooks (Google Books off) · Metadata + Reading",
    manifest: booksComicsManifest,
  },
];
