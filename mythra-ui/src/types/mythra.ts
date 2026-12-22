/**
 * Tipos TypeScript espelhando os modelos JSON do `mythra-core`.
 *
 * Mantenha estes contratos alinhados com `mythra-core/src/models.rs` e com as
 * respostas HTTP do servidor Axum.
 */

export type MediaType = "movie" | "series" | "anime";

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
  /** Títulos alternativos (romaji, inglês, nativo) para a ponte catálogo → stream. */
  alternative_titles?: string[];
  /** Ano de lançamento (quando disponível). */
  year?: number | null;
  /** Nota/avaliação do catálogo (ex.: TMDB, 0–10). */
  rating?: number | null;
  /** Idioma principal normalizado (`pt-BR`, `en`, `es`, `ja`). */
  language?: string | null;
  /** Aviso discreto quando o item veio do cache local por falha temporária do provedor. */
  cache_warning?: string | null;
  /** Título em romaji informado pelo catálogo (quando disponível). */
  romaji_title?: string | null;
  /** Título nativo informado pelo catálogo (quando disponível). */
  native_title?: string | null;
  /** Quantidade de episódios informada pelo catálogo (quando disponível). */
  episodes_count?: number | null;
  /** Formato original do catálogo (ex.: `TV`, `MOVIE`). */
  format?: string | null;
  /** Gêneros/tags reais retornados pelo catálogo (TMDB, AniList, Cinemeta...). */
  genres?: string[];
  media_type: MediaType;
  provider_id: string;
}

export type ProviderCapability = "catalog" | "stream";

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

export type ContentUnit = EpisodeUnit;

export type StreamFormat = "hls" | "mp4" | "mkv";
export type StreamKind = "hls" | "mp4" | "embed" | "magnet";

export interface SubtitleTrack {
  url: string;
  /** Código de idioma (ex.: `pt-BR`, `en`). */
  lang: string;
  label: string;
  /** `true` quando a URL local já devolve WebVTT convertido pelo backend. */
  direct?: boolean;
}

export interface SubtitlesResponse {
  subtitles: SubtitleTrack[];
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
  page?: number;
  items: MediaItem[];
}

/** Resposta de `GET /api/discover?type=...&page=...&limit=...&genre=...`. */
export interface DiscoverResponse {
  type: MediaType;
  page: number;
  items: MediaItem[];
  /** `true` quando ainda há mais páginas para este tipo/gênero. */
  has_more?: boolean;
}

/** Resultado paginado de busca usado pela UI. */
export interface SearchPage {
  page: number;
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

/* ------------------------------------------------------------------------- */
/* Plugins externos                                                          */
/* ------------------------------------------------------------------------- */

export type PluginCapability = "metadata" | "video";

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
}

/** Resposta de `GET /api/plugins`. */
export interface PluginListResponse {
  plugins: InstalledPluginInfo[];
}

export interface PluginDiagnosticStep {
  /** `search`, `details`, `episodes`, `streams` ou `proxy`. */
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

export type DownloadStatus = "queued" | "downloading" | "paused" | "completed" | "failed";

export interface DownloadMetadata {
  headers?: Record<string, string>;
  provider?: string | null;
  item_id?: string | null;
  unit_id?: string | null;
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
  /** Motor de download persistido (`http` | `hls` | `torrent`). */
  engine?: "http" | "hls" | "torrent" | string;
  metadata?: DownloadMetadata;
}

export interface DownloadsResponse {
  downloads: DownloadRecord[];
  /** Pasta real onde os downloads são salvos no dispositivo. */
  downloads_dir?: string | null;
}

export interface CreateDownloadPayload {
  title: string;
  media_type: MediaType | string;
  source_url: string;
  headers?: Record<string, string>;
  provider?: string | null;
  item_id?: string | null;
  unit_id?: string | null;
  source_kind?: "file" | "hls" | "embed" | "magnet";
  engine?: "http" | "hls" | "torrent";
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
/* Configurações (TMDB API Key / Bearer Token / pasta de downloads)          */
/* ------------------------------------------------------------------------- */

export interface SettingsResponse {
  tmdb_api_key_configured: boolean;
  tmdb_api_key_source: "settings" | "env" | "none" | string;
  tmdb_api_key_hint?: string | null;
  tmdb_active: boolean;
  catalog_provider: "tmdb" | "cinemeta" | string;
  /** Provedor preferido para catálogo/busca (`""` = todos). */
  default_provider?: string | null;
  downloads_dir?: string | null;
}

export interface TmdbTestResponse {
  ok: boolean;
  message: string;
  http_status?: number | null;
}

export function isEpisodeUnit(unit: ContentUnit): unit is EpisodeUnit {
  return unit.kind === "episode";
}
