import type {
  EpisodeUnit,
  MediaItem,
  MediaType,
  StreamFormat,
  StreamKind,
  StreamSource,
  WatchProgress,
} from "../types/mythra";

/** Rótulos em português para os tipos unificados do backend. */
export const MEDIA_TYPE_LABELS: Record<MediaType, string> = {
  movie: "Filme",
  series: "Série",
  anime: "Anime",
  manga: "Mangá",
  manhwa: "Manhwa",
  book: "Livro",
};

export const MEDIA_TYPE_OPTIONS: ReadonlyArray<{ value: MediaType | ""; label: string }> = [
  { value: "", label: "Todos os tipos" },
  { value: "movie", label: "Filme" },
  { value: "series", label: "Série" },
  { value: "anime", label: "Anime" },
  { value: "manga", label: "Mangá" },
  { value: "manhwa", label: "Manhwa" },
  { value: "book", label: "Livro" },
];

export const STREAM_FORMAT_LABELS: Record<StreamFormat, string> = {
  hls: "HLS",
  mp4: "MP4",
  mkv: "MKV",
};

export function isMediaType(value: string | null | undefined): value is MediaType {
  return (
    value === "movie" ||
    value === "series" ||
    value === "anime" ||
    value === "manga" ||
    value === "manhwa" ||
    value === "book"
  );
}

export function parseMediaType(value: string | null | undefined): MediaType | undefined {
  return isMediaType(value) ? value : undefined;
}

/** Livros, mangás e manhwas são consumidos no leitor (`#/read/...`). */
export function isReadingMediaType(value: MediaType): boolean {
  return value === "book" || value === "manga" || value === "manhwa";
}

export function mediaTypeLabel(value: MediaType): string {
  return MEDIA_TYPE_LABELS[value] ?? value;
}

export function streamFormatLabel(value: StreamFormat): string {
  return STREAM_FORMAT_LABELS[value] ?? value.toUpperCase();
}

/** Deduz o tipo efetivo da fonte (retrocompatível com respostas sem `kind`). */
export function streamKindOf(source: Pick<StreamSource, "kind" | "format">): StreamKind {
  if (source.kind) {
    return source.kind;
  }
  return source.format === "hls" ? "hls" : "mp4";
}

/** Rótulo curto do tipo de fonte para o seletor do player. */
export function streamKindLabel(source: Pick<StreamSource, "kind" | "format">): string {
  const kind = streamKindOf(source);
  switch (kind) {
    case "embed":
      return "Embed";
    case "magnet":
      return "Magnet";
    case "hls":
      return "HLS";
    default:
      return streamFormatLabel(source.format);
  }
}

export function streamOptionLabel(source: StreamSource): string {
  return `${source.quality} · ${streamKindLabel(source)}`;
}

/** Formata segundos como `m:ss` ou `h:mm:ss`. Valores inválidos viram `0:00`. */
export function formatClock(totalSeconds: number): string {
  if (!Number.isFinite(totalSeconds) || totalSeconds <= 0) {
    return "0:00";
  }
  const rounded = Math.floor(totalSeconds);
  const hours = Math.floor(rounded / 3600);
  const minutes = Math.floor((rounded % 3600) / 60);
  const seconds = rounded % 60;
  if (hours > 0) {
    return `${hours}:${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
  }
  return `${minutes}:${String(seconds).padStart(2, "0")}`;
}

export function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), max);
}

/** Razão de progresso em `[0, 1]`; retorna `null` quando não há dados úteis. */
export function progressRatio(progress: WatchProgress | null | undefined): number | null {
  if (!progress || !Number.isFinite(progress.total) || progress.total <= 0) {
    return null;
  }
  if (!Number.isFinite(progress.progress_seconds_or_page)) {
    return null;
  }
  return clamp(progress.progress_seconds_or_page / progress.total, 0, 1);
}

/** Texto curto para a unidade (ex.: `T1 E2`, `Cap. 12`). */
export function episodeCode(unit: EpisodeUnit): string {
  const number = Number.isInteger(unit.number) ? String(unit.number) : unit.number.toFixed(1);
  return `T${unit.season} E${number}`;
}

export function formatPercent(ratio: number): string {
  return `${Math.round(clamp(ratio, 0, 1) * 100)}%`;
}

export function formatSavedTime(iso: string | undefined): string {
  if (!iso) {
    return "";
  }
  const parsed = new Date(iso);
  if (Number.isNaN(parsed.getTime())) {
    return "";
  }
  return parsed.toLocaleTimeString("pt-BR", { hour: "2-digit", minute: "2-digit" });
}

/** IDs canônicos resolvidos para exibição discreta (TMDB #550, IMDb tt..., AniList #...). */
export function canonicalIdBadges(item: MediaItem): string[] {
  const external = item.external_ids ?? {};
  const badges: string[] = [];
  const tmdb = (item.tmdb_id ?? external.tmdb ?? external.tmdb_id ?? "").trim();
  if (tmdb) {
    badges.push(`TMDB #${tmdb}`);
  }
  const imdb = (item.imdb_id ?? external.imdb ?? external.imdb_id ?? "").trim();
  if (imdb) {
    badges.push(`IMDb ${imdb}`);
  }
  const anilist = (item.anilist_id ?? external.anilist ?? external.anilist_id ?? "").trim();
  if (anilist) {
    badges.push(`AniList #${anilist}`);
  }
  return badges;
}

const CANONICAL_EXTERNAL_KEYS = new Set([
  "tmdb",
  "tmdb_id",
  "imdb",
  "imdb_id",
  "anilist",
  "anilist_id",
]);

/** Opções do filtro de idioma compartilhado entre busca e leitor. */
export const LANGUAGE_OPTIONS: ReadonlyArray<{ value: string; label: string }> = [
  { value: "", label: "Todos os idiomas" },
  { value: "pt-BR", label: "PT-BR" },
  { value: "en", label: "EN" },
  { value: "es", label: "ES" },
  { value: "ja", label: "JP" },
];

/** Normaliza código/nome de idioma para `pt-BR`, `en`, `es` ou `ja`. */
export function normalizeLanguage(value: string | null | undefined): string {
  const raw = (value ?? "").trim().toLowerCase().replace(/_/g, "-");
  if (!raw) {
    return "";
  }
  const short = raw.split(/[-\s]/)[0] ?? raw;
  switch (short) {
    case "pt":
    case "por":
    case "portuguese":
    case "portugues":
    case "português":
      return "pt-BR";
    case "en":
    case "eng":
    case "english":
    case "ingles":
    case "inglês":
      return "en";
    case "es":
    case "spa":
    case "spanish":
    case "espanhol":
    case "español":
      return "es";
    case "ja":
    case "jp":
    case "jpn":
    case "japanese":
    case "japones":
    case "japonês":
      return "ja";
    default:
      return "";
  }
}

export function languageLabel(value: string | null | undefined): string {
  const normalized = normalizeLanguage(value);
  return LANGUAGE_OPTIONS.find((option) => option.value === normalized)?.label ?? "Todos";
}

export function languageMatches(
  preferred: string | null | undefined,
  actual: string | null | undefined,
): boolean {
  const target = normalizeLanguage(preferred);
  if (!target) {
    return true;
  }
  return normalizeLanguage(actual) === target;
}

/** `true` para chaves já representadas pelos badges canônicos. */
export function isCanonicalExternalKey(key: string): boolean {
  return CANONICAL_EXTERNAL_KEYS.has(key.toLowerCase());
}

/** Mensagem legível para erros desconhecidos capturados em componentes. */
export function errorMessage(error: unknown, fallback = "Algo deu errado. Tente novamente."): string {
  if (error instanceof Error && error.message.trim()) {
    return error.message;
  }
  if (typeof error === "string" && error.trim()) {
    return error;
  }
  return fallback;
}
