import type { MediaItem } from "../types/mythra";

export const GENRE_ORDER = [
  "Terror",
  "Para a Família",
  "Ação",
  "Ficção Científica",
  "Comédia",
  "Drama",
  "Suspense",
  "Animação",
  "Aventura",
] as const;

export function normalizeGenre(raw: string): string {
  const key = raw
    .trim()
    .normalize("NFD")
    .replace(/[\u0300-\u036f]/g, "")
    .toLowerCase();
  switch (key) {
    case "terror":
    case "horror":
      return "Terror";
    case "familia":
    case "family":
    case "kids":
    case "para a familia":
      return "Para a Família";
    case "acao":
    case "action":
    case "action & adventure":
    case "acao e aventura":
      return "Ação";
    case "ficcao cientifica":
    case "sci-fi":
    case "science fiction":
    case "sci-fi & fantasy":
    case "ficcao e fantasia":
    case "ficcao & fantasia":
      return "Ficção Científica";
    case "comedia":
    case "comedy":
      return "Comédia";
    case "drama":
      return "Drama";
    case "suspense":
    case "thriller":
      return "Suspense";
    case "animacao":
    case "animation":
      return "Animação";
    case "aventura":
    case "adventure":
      return "Aventura";
    case "ficcao":
    case "fantasy":
    case "fantasia":
      return "Fantasia";
    case "misterio":
    case "mystery":
      return "Mistério";
    case "romance":
      return "Romance";
    case "crime":
      return "Crime";
    case "documentario":
    case "documentary":
      return "Documentário";
    case "guerra":
    case "war":
      return "Guerra";
    case "faroeste":
    case "western":
      return "Faroeste";
    case "musica":
    case "music":
      return "Música";
    case "historia":
    case "history":
      return "História";
    case "slice of life":
      return "Slice of Life";
    case "sports":
      return "Esportes";
    case "supernatural":
      return "Sobrenatural";
    default:
      return raw.trim();
  }
}

export function genreRank(genre: string): number {
  const index = (GENRE_ORDER as readonly string[]).indexOf(genre);
  return index === -1 ? GENRE_ORDER.length : index;
}

export type GenreRow = [genre: string, items: MediaItem[]];

/**
 * Agrupa itens pelos gêneros reais retornados pelo catálogo, normalizando os
 * nomes em português e ordenando os gêneros prioritários primeiro. Quando
 * nenhum item possui gênero, devolve uma fileira de fallback "Destaques".
 */
export function buildGenreRows(items: MediaItem[]): GenreRow[] {
  const seenItems = new Set<string>();
  const uniqueItems: MediaItem[] = [];
  for (const item of items) {
    const key = `${item.provider_id}:${item.id}`;
    if (seenItems.has(key)) continue;
    seenItems.add(key);
    uniqueItems.push(item);
  }

  const grouped = new Map<string, MediaItem[]>();
  for (const item of uniqueItems) {
    const rawGenres = Array.isArray(item.genres) ? item.genres : [];
    const genres = Array.from(
      new Set(rawGenres.map(normalizeGenre).filter((genre) => Boolean(genre))),
    );
    for (const genre of genres) {
      const list = grouped.get(genre) ?? [];
      if (!list.some((existing) => existing.id === item.id)) {
        list.push(item);
      }
      grouped.set(genre, list);
    }
  }
  if (grouped.size === 0 && uniqueItems.length > 0) {
    grouped.set("Destaques", uniqueItems);
  }
  return Array.from(grouped.entries())
    .filter(([, list]) => list.length > 0)
    .sort(([left], [right]) => {
      if (left === "Destaques") return -1;
      if (right === "Destaques") return 1;
      const rankDiff = genreRank(left) - genreRank(right);
      return rankDiff !== 0 ? rankDiff : left.localeCompare(right, "pt-BR");
    });
}

export function hasRealGenreRows(rows: GenreRow[]): boolean {
  return rows.some(([genre]) => genre !== "Destaques");
}
