/**
 * Tipos TypeScript espelhando os modelos JSON do `mythra-core`.
 *
 * Mantenha estes contratos alinhados com `mythra-core/src/models.rs` e com as
 * respostas HTTP de `mythra-core/src/bin/mythra_server.rs`.
 */

export type MediaType = "movie" | "series" | "anime" | "manga" | "manhwa" | "book";

export interface MediaItem {
  id: string;
  external_ids: Record<string, string>;
  /** IDs canônicos estruturados (também espelhados em external_ids). */
  tmdb_id?: string | null;
  imdb_id?: string | null;
  anilist_id?: string | null;
  title: string;
  synopsis: string | null;
  poster_url: string | null;
  banner_url: string | null;
  /** Títulos alternativos (romaji, inglês, nativo) para a ponte catálogo → stream/reader. */
  alternative_titles?: string[];
  /** Ano de lançamento (quando disponível). */
  year?: number | null;
  /** Nota/avaliação do catálogo (ex.: TMDB, 0–10). */
  rating?: number | null;
  /** Idioma principal normalizado (`pt-BR`, `en`, `es`, `ja`). */
  language?: string | null;
  /** Aviso discreto quando o item veio do cache local por falha temporária do provedor. */
  cache_warning?: string | null;
  media_type: MediaType;
  provider_id: string;
}

export type ProviderCapability = "catalog" | "stream" | "reader";

export interface ProviderInfo {
  id: string;
  name: string;
  media_types: MediaType[];
  capabilities: ProviderCapability[];
}

/** Resposta de `GET /api/providers`. */
export interface ProviderCatalog {
  metadata: ProviderInfo[];
  video: ProviderInfo[];
  reading: ProviderInfo[];
  providers?: ProviderInfo[];
}

/** Diagnóstico de uma consulta/ignorado de espelho de extensão. */
export interface MirrorDiagnostic {
  plugin_id: string;
  plugin_name: string;
  mirror_id: string;
  mirror_name: string;
  action: string;
  enabled: boolean;
  /** `ok` | `failed` | `empty` | `ignored_off` | `pending` | `skipped` | `cooldown`. */
  status: string;
  elapsed_ms: number;
  reason?: string | null;
  validation_status?: ValidationStatus | null;
  http_status?: number | null;
  /** URL final exata requisitada, com placeholders substituídos. */
  request_url?: string | null;
  /** Primeiros ~300 caracteres do erro ou da resposta do espelho. */
  response_snippet?: string | null;
}

export interface SourceCandidate {
  provider_id: string;
  provider_name: string;
  capabilities: ProviderCapability[];
  mirror_id?: string | null;
  mirror_name?: string | null;
  validation_status?: ValidationStatus | null;
  media: MediaItem;
}

/** Resposta de `GET /api/sources/{provider}/{id}?preferred=...`. */
export interface SourceResolution {
  item: MediaItem;
  catalog_only: boolean;
  sources: SourceCandidate[];
  message?: string | null;
  diagnostics?: MirrorDiagnostic[];
}

export interface EpisodeUnit {
  kind: "episode";
  id: string;
  season: number;
  number: number;
  title: string;
  air_date?: string | null;
  /** Sinopse do episódio (catálogos como TMDB). */
  synopsis?: string | null;
  /** Thumbnail/still do episódio (catálogos como TMDB). */
  thumbnail_url?: string | null;
}

export interface ChapterUnit {
  kind: "chapter";
  id: string;
  volume?: number | null;
  number: number;
  title: string;
  scanlator?: string | null;
  /** Idioma do capítulo (quando o provedor informa). */
  language?: string | null;
  /** Quando presente, a unidade é um download direto (ex.: EPUB) e não um capítulo paginável. */
  download_url?: string | null;
}

export type ContentUnit = EpisodeUnit | ChapterUnit;

export type StreamFormat = "hls" | "mp4" | "mkv";
export type StreamKind = "hls" | "mp4" | "embed" | "magnet";

export interface SubtitleTrack {
  url: string;
  /** Código de idioma (ex.: `pt-BR`, `en`). */
  lang: string;
  label: string;
}

export interface StreamSource {
  url: string;
  /** Rótulo de qualidade exibido na UI (ex.: `auto`, `1080p`, `Trailer`). */
  quality: string;
  format: StreamFormat;
  /** Natureza efetiva da fonte: HLS/MP4 direto, iframe embed ou magnet. */
  kind?: StreamKind;
  /** Permite renderizar o player embed sem o atributo `sandbox` do iframe. */
  allow_unsandboxed?: boolean;
  headers?: Record<string, string>;
  subtitles?: SubtitleTrack[];
}

export interface PageSource {
  /** Índice baseado em um, na ordem de leitura. */
  index: number;
  /** URL de imagem (http/https/data URI). Pode ser vazia quando `content` é usado. */
  image_url: string;
  headers?: Record<string, string>;
  /** HTML/texto sanitizado de páginas de livros (opcional; provedores de imagem não enviam). */
  content?: string | null;
}

export interface WatchProgress {
  media_id: string;
  unit_id: string;
  progress_seconds_or_page: number;
  total: number;
  /** RFC 3339 em UTC; omitido no POST para o backend preencher com o instante atual. */
  updated_at?: string;
}

/** Payload aceito por `POST /api/progress`. */
export type ProgressDraft = Omit<WatchProgress, "updated_at"> & { updated_at?: string };

/** Resposta de `GET /api/progress` e `GET /api/progress?media_id=...`. */
export interface ProgressResponse {
  items: WatchProgress[];
  continue_consuming: WatchProgress[];
}

export interface HealthResponse {
  status: string;
  service: string;
  version: string;
}

export interface SearchResponse {
  query: string;
  type: MediaType | null;
  items: MediaItem[];
}

export interface FavoritesResponse {
  items: MediaItem[];
}

export interface EpisodesResponse {
  provider: string;
  media_id: string;
  units: ContentUnit[];
  diagnostics?: MirrorDiagnostic[];
}

export interface StreamsResponse {
  provider: string;
  episode_id: string;
  streams: StreamSource[];
  diagnostics?: MirrorDiagnostic[];
}

export interface ChaptersResponse {
  provider: string;
  media_id: string;
  units: ContentUnit[];
  diagnostics?: MirrorDiagnostic[];
}

export interface PagesResponse {
  provider: string;
  chapter_id: string;
  pages: PageSource[];
  diagnostics?: MirrorDiagnostic[];
}

/* ------------------------------------------------------------------------- */
/* Plugins externos                                                          */
/* ------------------------------------------------------------------------- */

export type PluginCapability = "metadata" | "video" | "reading";

export type ValidationStatus = "validated" | "pending" | "failed";

export interface MirrorConfig {
  id: string;
  name: string;
  enabled: boolean;
  mode?: "auto" | "embed" | "stremio";
  allow_unsandboxed?: boolean;
  validation_status: ValidationStatus;
  last_validated_at?: string | null;
  last_error?: string | null;
  media_types?: MediaType[];
  headers?: Record<string, string>;
  action?: string | null;
  url_template?: string | null;
  stream_url_template?: string | null;
  endpoints?: Record<string, unknown>;
  custom?: boolean;
  note?: string | null;
}

export interface InstalledPluginInfo {
  id: string;
  name: string;
  version: string;
  author: string;
  description: string;
  capabilities: PluginCapability[];
  enabled: boolean;
  media_types?: MediaType[];
  mirrors?: MirrorConfig[];
}

export interface MirrorValidationReport {
  plugin_id: string;
  mirror_id: string;
  name: string;
  validation_status: ValidationStatus;
  last_validated_at?: string | null;
  last_error?: string | null;
  ok: boolean;
  message: string;
  http_status?: number | null;
  streams_found?: number | null;
  pages_found?: number | null;
}

/** Resposta de `GET /api/plugins`. */
export interface PluginListResponse {
  plugins: InstalledPluginInfo[];
}

export interface PluginDiagnosticStep {
  /** `search`, `details`, `episodes`, `streams`, `chapters`, `pages` ou `proxy`. */
  stage: string;
  ok: boolean;
  message: string;
  http_status?: number | null;
  count?: number | null;
}

/** Resposta de `GET /api/plugins/{id}/diagnose` e `POST /api/plugins/{id}/test`. */
export interface PluginDiagnosis {
  plugin_id: string;
  name: string;
  enabled: boolean;
  capabilities: PluginCapability[];
  query: string;
  media_type?: MediaType | null;
  ok: boolean;
  failed_stage?: string | null;
  error?: string | null;
  steps: PluginDiagnosticStep[];
}

/** Progresso persistido de um livro no leitor integrado (SQLite `book_progress`). */
export interface BookProgress {
  item_id: string;
  file_path: string;
  format: string;
  location: string;
  percent: number;
  updated_at?: string;
}

export type DownloadStatus = "queued" | "downloading" | "paused" | "completed" | "failed";

export interface DownloadPage {
  url: string;
  headers?: Record<string, string>;
}

export interface DownloadMetadata {
  headers?: Record<string, string>;
  pages?: DownloadPage[];
  provider?: string | null;
  item_id?: string | null;
  unit_id?: string | null;
  chapter_title?: string | null;
  source_kind?: string | null;
  filename?: string | null;
  format?: string | null;
}

export interface DownloadRecord {
  id: string;
  title: string;
  media_type: MediaType | string;
  source_url: string;
  file_path?: string | null;
  total_bytes: number;
  downloaded_bytes: number;
  status: DownloadStatus;
  error?: string | null;
  created_at: string;
  /** Motor de download persistido (`http` | `hls` | `manga` | `torrent`). */
  engine?: "http" | "hls" | "manga" | "torrent" | string;
  metadata?: DownloadMetadata;
}

export interface DownloadsResponse {
  downloads: DownloadRecord[];
}

export interface CreateDownloadPayload {
  title: string;
  media_type: MediaType | string;
  source_url: string;
  headers?: Record<string, string>;
  pages?: DownloadPage[];
  provider?: string | null;
  item_id?: string | null;
  unit_id?: string | null;
  chapter_title?: string | null;
  source_kind?: "file" | "manga" | "hls" | "embed" | "magnet";
  engine?: "http" | "hls" | "manga" | "torrent";
  filename?: string | null;
  format?: string | null;
}

export interface ApiErrorBody {
  error: {
    code: string;
    message: string;
  };
}

/* ------------------------------------------------------------------------- */
/* Configurações (TMDB API Key / Bearer Token)                               */
/* ------------------------------------------------------------------------- */

export interface SettingsResponse {
  tmdb_api_key_configured: boolean;
  tmdb_api_key_source: "settings" | "env" | "none" | string;
  tmdb_api_key_hint?: string | null;
  tmdb_active: boolean;
  catalog_provider: "tmdb" | "cinemeta" | string;
  downloads_dir?: string | null;
  google_books_api_key_configured?: boolean;
  google_books_api_key_source?: "settings" | "env" | "none" | string;
  google_books_api_key_hint?: string | null;
}

export interface TmdbTestResponse {
  ok: boolean;
  message: string;
  http_status?: number | null;
}

export function isEpisodeUnit(unit: ContentUnit): unit is EpisodeUnit {
  return unit.kind === "episode";
}

export function isChapterUnit(unit: ContentUnit): unit is ChapterUnit {
  return unit.kind === "chapter";
}
