/**
 * Cliente HTTP tipado do `mythra-core` + helpers de proxy.
 *
 * A URL base é descoberta dinamicamente por `resolveApiBaseUrl()`:
 * - Dentro do shell Tauri (`window.__TAURI_INTERNALS__`), invoca o comando
 *   `get_api_base_url` via `@tauri-apps/api/core`, com retry a cada 300 ms por
 *   até 10 s (boot frio do Android), e usa `http://127.0.0.1:{porta}` — a porta
 *   é dinâmica pois o servidor Axum é embutido no processo do app
 *   (`mythra_core::start_embedded_server`). Falhas de `fetch` também são
 *   repetidas a cada 300 ms por até 10 s, atualizando a URL pelo IPC, antes de
 *   exibir o erro de conexão.
 * - No navegador puro, usa `VITE_API_URL` ou o padrão `http://127.0.0.1:8787`.
 *   Em nenhuma hipótese o modo Tauri cai nesse fallback antes de tentar o IPC.
 *
 * Todas as chamadas `fetch` e `buildProxyUrl()` aguardam a resolução da base URL
 * antes de disparar requisições. Nenhuma API exclusiva
 * de Node é usada no runtime, funcionando no navegador e em WebViews do Tauri
 * v2 (Desktop/Android).
 */

import { invoke } from "@tauri-apps/api/core";

import { isTvModeActive } from "../lib/tvModeStorage";

import type {
  ContentUnit,
  CreateDownloadPayload,
  DiscoverResponse,
  DownloadRecord,
  DownloadsResponse,
  EpisodesResponse,
  FavoritesResponse,
  HealthResponse,
  InstalledPluginInfo,
  MediaItem,
  MediaType,
  MirrorDiagnostic,
  MirrorValidationReport,
  PluginDiagnosis,
  PluginListResponse,
  ProgressDraft,
  ProgressResponse,
  ProviderCatalog,
  SearchResponse,
  SettingsResponse,
  SourceResolution,
  StreamsResponse,
  StreamSource,
  SubtitleTrack,
  SubtitlesResponse,
  TmdbTestResponse,
  WatchProgress,
} from "../types/mythra";

const DEFAULT_API_URL = "http://127.0.0.1:8787";
const DEFAULT_API_PORT = "8787";

/**
 * Resolve a base do modo web standalone (navegador puro, sem Tauri).
 *
 * - `VITE_API_URL` tem prioridade quando configurada.
 * - Em `http://tauri.localhost`/`tauri://localhost` (ou localhost/127.0.0.1)
 *   usa o backend local em `http://127.0.0.1:8787`.
 * - Quando a UI é aberta por um IP/host de rede local (ex.: celular abrindo
 *   `http://192.168.0.10:5173`), usa o mesmo host no porto padrão do backend
 *   (`http://192.168.0.10:8787`) em vez de `127.0.0.1`, que no celular
 *   apontaria para o próprio aparelho.
 */
function resolveStaticApiBaseUrl(): string {
  const configured = import.meta.env.VITE_API_URL?.trim();
  if (configured) {
    return configured.replace(/\/+$/, "");
  }
  if (typeof window === "undefined") {
    return DEFAULT_API_URL;
  }
  const location = window.location;
  const protocol = location.protocol;
  if (protocol !== "http:" && protocol !== "https:") {
    return DEFAULT_API_URL;
  }
  const hostname = (location.hostname || "").trim();
  if (
    !hostname ||
    hostname === "localhost" ||
    hostname === "127.0.0.1" ||
    hostname === "::1" ||
    hostname === "[::1]" ||
    hostname === "tauri.localhost" ||
    hostname.endsWith(".localhost")
  ) {
    return DEFAULT_API_URL;
  }
  const host = hostname.includes(":") && !hostname.startsWith("[") ? `[${hostname}]` : hostname;
  return `${protocol}//${host}:${DEFAULT_API_PORT}`;
}

/** Base do modo web standalone (navegador puro, sem Tauri). */
const STATIC_API_URL = resolveStaticApiBaseUrl();

interface TauriWindow extends Window {
  __TAURI_INTERNALS__?: unknown;
}

function hasTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof (window as TauriWindow).__TAURI_INTERNALS__ !== "undefined"
  );
}

const CONNECT_RETRY_INTERVAL_MS = 300;
const TAURI_CONNECT_TIMEOUT_MS = 10_000;
/** No navegador puro/com WebView sem IPC, tenta reconectar por até 1,5 s. */
const WEB_CONNECT_TIMEOUT_MS = 1_500;

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => {
    globalThis.setTimeout(resolve, ms);
  });
}

export function isAbortError(error: unknown): boolean {
  return (
    (error instanceof DOMException || error instanceof Error) && error.name === "AbortError"
  );
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted) {
    throw new DOMException("Requisição cancelada.", "AbortError");
  }
}

function describeInvokeError(error: unknown): string {
  if (typeof error === "string" && error.trim()) {
    return error.trim();
  }
  if (error instanceof Error && error.message) {
    return error.message;
  }
  if (
    typeof error === "object" &&
    error !== null &&
    "message" in error &&
    typeof (error as { message?: unknown }).message === "string"
  ) {
    return (error as { message: string }).message;
  }
  return "erro desconhecido no IPC do Tauri";
}

function normalizeTauriApiBaseUrl(value: unknown): string {
  if (typeof value !== "string" || !value.trim()) {
    throw new Error(`Resposta inválida de get_api_base_url: ${String(value)}`);
  }
  const normalized = value.trim().replace(/\/+$/, "");
  let parsed: URL;
  try {
    parsed = new URL(normalized);
  } catch {
    throw new Error(`URL do backend retornada pelo Tauri é inválida: ${normalized}`);
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new Error(`URL do backend retornada pelo Tauri não é http(s): ${normalized}`);
  }
  return normalized;
}

/**
 * Descobre a URL base via IPC do Tauri com retry.
 *
 * Tenta a cada 300 ms por até 10 s, cobrindo o boot frio do Android em que o
 * comando `get_api_base_url` pode aguardar o servidor Rust ficar pronto. Se
 * todas as tentativas falharem, propaga a última mensagem capturada pelo
 * backend — nunca cai no fallback web `http://127.0.0.1:8787`.
 */
async function resolveTauriApiBaseUrl(): Promise<string> {
  const deadline = Date.now() + TAURI_CONNECT_TIMEOUT_MS;
  let lastError = "o servidor embutido do Mythra não respondeu";

  for (;;) {
    try {
      const raw = await invoke<string>("get_api_base_url");
      return normalizeTauriApiBaseUrl(raw);
    } catch (error) {
      // Sem AbortSignal no IPC; o retry é interrompido pelo deadline de 10 s.
      lastError = describeInvokeError(error);
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        break;
      }
      await sleep(Math.min(CONNECT_RETRY_INTERVAL_MS, remaining));
    }
  }

  throw new Error(lastError);
}

let resolvedApiBaseUrl: string | null = null;
let pendingApiBaseUrl: Promise<string> | null = null;
let resolvedSessionToken: string | null = null;
let pendingSessionToken: Promise<string> | null = null;

function staticSessionToken(): string {
  const configured = import.meta.env.VITE_MYTHRA_TOKEN;
  return typeof configured === "string" ? configured.trim() : "";
}

function normalizeSessionToken(value: unknown): string {
  if (typeof value !== "string" || !value.trim()) {
    throw new Error("Resposta inválida de get_session_token");
  }
  return value.trim();
}

/**
 * Resolve o token de sessão da API local.
 *
 * No Tauri consulta o IPC (o backend gera um token aleatório por execução). No
 * navegador puro usa VITE_MYTHRA_TOKEN (necessário para o servidor standalone).
 */
export async function resolveSessionToken(): Promise<string> {
  if (resolvedSessionToken !== null) {
    return resolvedSessionToken;
  }
  if (!pendingSessionToken) {
    pendingSessionToken = (async () => {
      if (!hasTauriRuntime()) {
        return staticSessionToken();
      }
      await resolveApiBaseUrl();
      const raw = await invoke<string>("get_session_token");
      return normalizeSessionToken(raw);
    })()
      .then((token) => {
        resolvedSessionToken = token;
        return token;
      })
      .finally(() => {
        pendingSessionToken = null;
      });
  }
  return pendingSessionToken;
}

function withSessionTokenParam(url: string, token: string): string {
  if (!token) {
    return url;
  }
  const separator = url.includes("?") ? "&" : "?";
  return `${url}${separator}token=${encodeURIComponent(token)}`;
}

function startResolvingApiBaseUrl(): Promise<string> {
  if (!pendingApiBaseUrl) {
    pendingApiBaseUrl = (async () => {
      if (hasTauriRuntime()) {
        return resolveTauriApiBaseUrl();
      }
      return STATIC_API_URL;
    })()
      .then((url) => {
        resolvedApiBaseUrl = url;
        return url;
      })
      .finally(() => {
        pendingApiBaseUrl = null;
      });
  }

  return pendingApiBaseUrl;
}

/**
 * Resolve (e memoriza) a URL base do backend, sem barra final.
 *
 * No Tauri chama `invoke("get_api_base_url")` com retry de até 10 s; se falhar,
 * a próxima chamada tenta novamente (não memoriza erro) e o fallback web nunca
 * é usado enquanto `window.__TAURI_INTERNALS__` existir. No navegador puro
 * retorna imediatamente `VITE_API_URL`/`http://127.0.0.1:8787`.
 */
export async function resolveApiBaseUrl(): Promise<string> {
  if (resolvedApiBaseUrl) {
    return resolvedApiBaseUrl;
  }
  return startResolvingApiBaseUrl();
}

/**
 * Consulta uma única vez o IPC do Tauri para obter a porta dinâmica atual.
 *
 * Usado quando uma conexão `fetch` falha: a URL memorizada é descartada e a
 * próxima tentativa usa a porta real informada pelo backend, nunca uma porta
 * fixa desatualizada.
 */
async function refreshTauriApiBaseUrlFromIpc(): Promise<string> {
  const raw = await invoke<string>("get_api_base_url");
  const baseUrl = normalizeTauriApiBaseUrl(raw);
  resolvedApiBaseUrl = baseUrl;
  return baseUrl;
}

/** Erro normalizado de rede/HTTP/regra de negócio retornado pela API. */
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  /** Diagnóstico de espelhos retornado junto com erros de streams/páginas. */
  readonly diagnostics: MirrorDiagnostic[];

  constructor(
    message: string,
    status: number,
    code: string,
    diagnostics: MirrorDiagnostic[] = [],
  ) {
    super(message);
    this.name = "ApiError";
    this.status = status;
    this.code = code;
    this.diagnostics = diagnostics;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function networkErrorMessage(baseUrl: string): string {
  return `Não foi possível conectar ao Mythra Core em ${baseUrl}. Verifique se o backend está rodando (no modo web, use cargo run --bin mythra_server; no app Tauri, reinicie o aplicativo).`;
}

/** Avisa a UI (App) que uma chamada falhou por conexão, para diagnóstico imediato. */
function notifyConnectionFailure(message: string): void {
  if (typeof window !== "undefined" && typeof window.dispatchEvent === "function") {
    window.dispatchEvent(
      new CustomEvent("mythra:connection-error", { detail: { message } }),
    );
  }
}

function networkError(baseUrl: string): ApiError {
  const message = networkErrorMessage(baseUrl);
  notifyConnectionFailure(message);
  return new ApiError(message, 0, "network_error");
}

/**
 * Executa `fetch` com retry de conexão no ambiente Tauri.
 *
 * No boot frio do Android (ou se o WebView tentar conectar antes do socket
 * aceitar), falhas de rede são repetidas a cada 300 ms por até 10 s antes de
 * virar `ApiError`. A cada retry a URL base é reconsultada via
 * `get_api_base_url`, garantindo que a porta dinâmica real seja usada. No
 * navegador puro não há retry: o erro aparece imediatamente.
 */
async function fetchWithConnectionRetry(
  path: string,
  init: RequestInit,
  headers: Headers,
): Promise<Response> {
  throwIfAborted(init.signal ?? undefined);
  let baseUrl: string;
  try {
    baseUrl = await resolveApiBaseUrl();
  } catch (error) {
    const detail =
      error instanceof Error && error.message ? error.message : "falha ao descobrir a porta";
    throw new ApiError(
      `Não foi possível inicializar o backend embutido do Mythra (${detail}).`,
      0,
      "network_error",
    );
  }

  const isTauri = hasTauriRuntime();
  const method = (init.method ?? "GET").toUpperCase();
  const retryable = method === "GET" || method === "HEAD";
  const deadline =
    Date.now() + (isTauri ? TAURI_CONNECT_TIMEOUT_MS : WEB_CONNECT_TIMEOUT_MS);

  for (;;) {
    throwIfAborted(init.signal ?? undefined);
    try {
      return await fetch(`${baseUrl}${path}`, { ...init, headers });
    } catch (error) {
      if (isAbortError(error) || init.signal?.aborted) {
        throw error;
      }
      if (!retryable) {
        throw networkError(baseUrl);
      }

      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        throw networkError(baseUrl);
      }

      await sleep(Math.min(CONNECT_RETRY_INTERVAL_MS, remaining));
      throwIfAborted(init.signal ?? undefined);

      // No Tauri (ou em WebView instável), reconsulta a porta real via IPC
      // antes de tentar novamente; no navegador puro apenas repete o fetch.
      if (isTauri || hasTauriRuntime()) {
        try {
          baseUrl = await refreshTauriApiBaseUrlFromIpc();
        } catch {
          // Sem resposta do IPC agora: mantém a última URL conhecida e o
          // deadline acima limita as tentativas restantes.
        }
      }
    }
  }
}

/**
 * Executa uma requisição e normaliza erros.
 *
 * Aguarda `resolveApiBaseUrl()` antes do `fetch` (no Tauri isso significa
 * aguardar a porta do servidor embutido). O backend responde erros como
 * `{ "error": { "code", "message" } }`; respostas 204 (DELETE) são tratadas
 * como sucesso sem corpo.
 */
async function request<T>(path: string, init: RequestInit = {}): Promise<T> {
  const headers = new Headers(init.headers);
  if (!headers.has("Accept")) {
    headers.set("Accept", "application/json");
  }
  if (init.body !== undefined && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  if (isTvModeActive()) {
    // O backend usa este header para bloquear Torrentio/magnet no Modo TV.
    headers.set("X-Mythra-Tv-Mode", "1");
  }
  try {
    const sessionToken = await resolveSessionToken();
    if (sessionToken) {
      headers.set("X-Mythra-Token", sessionToken);
    }
  } catch (error) {
    const detail = error instanceof Error && error.message ? error.message : "falha ao obter token";
    throw new ApiError(`Não foi possível autenticar a sessão local do Mythra (${detail}).`, 0, "auth_error");
  }

  const response = await fetchWithConnectionRetry(path, init, headers);

  if (response.status === 204) {
    return undefined as T;
  }

  const raw = await response.text();
  let data: unknown = null;
  if (raw) {
    try {
      data = JSON.parse(raw) as unknown;
    } catch {
      if (response.ok) {
        throw new ApiError(
          "O servidor retornou uma resposta que não é JSON válido.",
          response.status,
          "invalid_response",
        );
      }
    }
  }

  if (!response.ok) {
    const payload = isRecord(data) && isRecord(data.error) ? data.error : null;
    const code =
      payload && typeof payload.code === "string" ? payload.code : `http_${response.status}`;
    const message =
      payload && typeof payload.message === "string"
        ? payload.message
        : raw.trim().slice(0, 180) || `O servidor respondeu HTTP ${response.status}.`;
    const diagnostics =
      isRecord(data) && Array.isArray(data.diagnostics)
        ? (data.diagnostics as MirrorDiagnostic[])
        : [];
    throw new ApiError(message, response.status, code, diagnostics);
  }

  return data as T;
}

function buildQuery(params: Record<string, string | undefined>): string {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== "") {
      search.set(key, value);
    }
  }
  const serialized = search.toString();
  return serialized ? `?${serialized}` : "";
}

/* ------------------------------------------------------------------------- */
/* Health                                                                    */
/* ------------------------------------------------------------------------- */

export function checkHealth(): Promise<HealthResponse> {
  return request<HealthResponse>("/api/health");
}

/* ------------------------------------------------------------------------- */
/* Provedores, busca, detalhes, fontes, episódios e streams                  */
/* ------------------------------------------------------------------------- */

export function getProviders(signal?: AbortSignal): Promise<ProviderCatalog> {
  return request<ProviderCatalog>("/api/providers", { signal });
}

export interface SearchMediaOptions {
  /** Quando informado, consulta apenas esses provedores (`?provider=id1,id2`). */
  providerIds?: string[];
  /** Idioma preferido (`pt-BR`, `en`, `es`, `ja`). */
  language?: string | null;
  /** Página da busca (base 1). */
  page?: number;
  /** Limite de itens da página. */
  limit?: number;
  signal?: AbortSignal;
}

export interface DiscoverMediaOptions {
  providerIds?: string[];
  language?: string | null;
  /** Página do catálogo de destaques (base 1). */
  page?: number;
  /** Limite de itens da página. */
  limit?: number;
  /** Gênero normalizado para filtrar o catálogo (ex.: `Terror`). */
  genre?: string;
  signal?: AbortSignal;
}

export interface DiscoverMediaPageResult {
  items: MediaItem[];
  hasMore: boolean;
  page: number;
}

export interface ActionRequestOptions {
  /** Espelho/sub-provedor escolhido manualmente (`?mirror=`). */
  mirror?: string | null;
  /** Idioma preferido (`?lang=`). */
  language?: string | null;
  /** Diagnóstico completo: testa todos os espelhos sem early-exit/cooldown. */
  includeAllMirrors?: boolean;
}

function appendActionOptions(search: URLSearchParams, options?: ActionRequestOptions): void {
  const mirror = options?.mirror?.trim();
  if (mirror) {
    search.set("mirror", mirror);
  }
  const language = options?.language?.trim();
  if (language) {
    search.set("lang", language);
  }
  if (options?.includeAllMirrors) {
    search.set("all", "true");
  }
}

export async function searchMedia(
  query: string,
  mediaType?: MediaType,
  options: SearchMediaOptions = {},
): Promise<MediaItem[]> {
  const search = new URLSearchParams();
  search.set("q", query);
  if (mediaType) {
    search.set("type", mediaType);
  }
  if (options.providerIds && options.providerIds.length > 0) {
    search.set("provider", options.providerIds.join(","));
  }
  if (options.language && options.language.trim()) {
    search.set("lang", options.language.trim());
  }
  if (options.page && options.page > 0) {
    search.set("page", String(options.page));
  }
  if (options.limit && options.limit > 0) {
    search.set("limit", String(options.limit));
  }
  const response = await request<SearchResponse>(`/api/search?${search.toString()}`, {
    signal: options.signal,
  });
  return response.items;
}

/** Lista uma página de títulos populares/em alta, opcionalmente por gênero. */
export async function discoverMediaPage(
  mediaType: MediaType,
  options: DiscoverMediaOptions = {},
): Promise<DiscoverMediaPageResult> {
  const search = new URLSearchParams();
  search.set("type", mediaType);
  if (options.providerIds && options.providerIds.length > 0) {
    search.set("provider", options.providerIds.join(","));
  }
  if (options.language && options.language.trim()) {
    search.set("lang", options.language.trim());
  }
  if (options.page && options.page > 0) {
    search.set("page", String(options.page));
  }
  if (options.limit && options.limit > 0) {
    search.set("limit", String(options.limit));
  }
  const genre = options.genre?.trim();
  if (genre) {
    search.set("genre", genre);
  }
  const response = await request<DiscoverResponse>(`/api/discover?${search.toString()}`, {
    signal: options.signal,
  });
  return {
    items: response.items,
    hasMore: response.has_more ?? response.items.length > 0,
    page: response.page ?? options.page ?? 1,
  };
}

/** Lista títulos populares/em alta do catálogo oficial para o tipo informado. */
export async function discoverMedia(
  mediaType: MediaType,
  options: DiscoverMediaOptions = {},
): Promise<MediaItem[]> {
  const page = await discoverMediaPage(mediaType, options);
  return page.items;
}

export function getMediaDetails(
  provider: string,
  id: string,
  signal?: AbortSignal,
): Promise<MediaItem> {
  return request<MediaItem>(
    `/api/details/${encodeURIComponent(provider)}/${encodeURIComponent(id)}`,
    { signal },
  );
}

/**
 * Ponte Catálogo → Stream: detalhes do item + provedores reais de reprodução
 * encontrados para o título/ano.
 */
export function resolveSources(
  provider: string,
  id: string,
  preferredProvider?: string | null,
  signal?: AbortSignal,
  options: ActionRequestOptions = {},
): Promise<SourceResolution> {
  const query = new URLSearchParams();
  if (preferredProvider && preferredProvider.trim()) {
    query.set("preferred", preferredProvider.trim());
  }
  appendActionOptions(query, options);
  const suffix = query.toString() ? `?${query.toString()}` : "";
  return request<SourceResolution>(
    `/api/sources/${encodeURIComponent(provider)}/${encodeURIComponent(id)}${suffix}`,
    { signal },
  );
}

export async function getEpisodes(
  provider: string,
  id: string,
  signal?: AbortSignal,
): Promise<ContentUnit[]> {
  const response = await request<EpisodesResponse>(
    `/api/episodes/${encodeURIComponent(provider)}/${encodeURIComponent(id)}`,
    { signal },
  );
  return response.units;
}

export function getEpisodesResponse(
  provider: string,
  id: string,
  signal?: AbortSignal,
): Promise<EpisodesResponse> {
  return request<EpisodesResponse>(
    `/api/episodes/${encodeURIComponent(provider)}/${encodeURIComponent(id)}`,
    { signal },
  );
}

export function getStreamsResponse(
  provider: string,
  episodeId: string,
  signal?: AbortSignal,
  options: ActionRequestOptions = {},
): Promise<StreamsResponse> {
  const query = new URLSearchParams();
  appendActionOptions(query, options);
  const suffix = query.toString() ? `?${query.toString()}` : "";
  return request<StreamsResponse>(
    `/api/streams/${encodeURIComponent(provider)}/${encodeURIComponent(episodeId)}${suffix}`,
    { signal },
  );
}

export async function getStreams(
  provider: string,
  episodeId: string,
  signal?: AbortSignal,
): Promise<StreamSource[]> {
  const response = await getStreamsResponse(provider, episodeId, signal);
  return response.streams;
}

/* ------------------------------------------------------------------------- */
/* Legendas automáticas (OpenSubtitles v3 via backend)                       */
/* ------------------------------------------------------------------------- */

export interface SubtitleSearchOptions {
  imdbId: string;
  mediaType: MediaType;
  season?: number;
  episode?: number;
  signal?: AbortSignal;
}

/**
 * Busca legendas por IMDb ID (+ temporada/episódio) e devolve URLs locais
 * absolutas do backend, já preparadas para conversão automática em WebVTT.
 */
export async function getSubtitles(
  options: SubtitleSearchOptions,
): Promise<SubtitleTrack[]> {
  const query = new URLSearchParams();
  query.set("imdb_id", options.imdbId);
  query.set("type", options.mediaType);
  if (options.mediaType !== "movie") {
    if (options.season && options.season > 0) {
      query.set("season", String(Math.round(options.season)));
    }
    if (options.episode && options.episode > 0) {
      query.set("episode", String(Math.round(options.episode)));
    }
  }
  const response = await request<SubtitlesResponse>(`/api/subtitles?${query.toString()}`, {
    signal: options.signal,
  });
  const baseUrl = await resolveApiBaseUrl();
  const sessionToken = await resolveSessionToken();
  return response.subtitles.map((track) => {
    const isLocalConverted = track.url.startsWith("/api/subtitles/file");
    const absolute = track.url.startsWith("/") ? `${baseUrl}${track.url}` : track.url;
    return {
      ...track,
      url: track.url.startsWith("/") ? withSessionTokenParam(absolute, sessionToken) : absolute,
      direct: track.direct ?? isLocalConverted,
    };
  });
}

/* ------------------------------------------------------------------------- */
/* Progresso                                                                 */
/* ------------------------------------------------------------------------- */

/**
 * Itens para "Continuar assistindo".
 *
 * O backend retorna `{ items, continue_consuming }`; este helper expõe a lista
 * já filtrada de itens não concluídos, ordenada do mais recente para o mais
 * antigo.
 */
export async function getContinueWatching(): Promise<WatchProgress[]> {
  const response = await request<ProgressResponse>("/api/progress");
  return response.continue_consuming;
}

/** Progresso salvo de uma mídia específica (todas as unidades). */
export async function getProgressForMedia(
  mediaId: string,
  signal?: AbortSignal,
): Promise<WatchProgress[]> {
  const query = buildQuery({ media_id: mediaId });
  const response = await request<ProgressResponse>(`/api/progress${query}`, { signal });
  return response.items;
}

export function saveProgress(
  payload: ProgressDraft,
  options: { keepalive?: boolean } = {},
): Promise<WatchProgress> {
  return request<WatchProgress>("/api/progress", {
    method: "POST",
    body: JSON.stringify(payload),
    keepalive: options.keepalive ?? false,
  });
}

/* ------------------------------------------------------------------------- */
/* Downloads offline                                                         */
/* ------------------------------------------------------------------------- */

export function getDownloadsResponse(signal?: AbortSignal): Promise<DownloadsResponse> {
  return request<DownloadsResponse>("/api/downloads", { signal, cache: "no-store" });
}

export async function getDownloads(signal?: AbortSignal): Promise<DownloadRecord[]> {
  const response = await getDownloadsResponse(signal);
  return response.downloads;
}

export function createDownload(payload: CreateDownloadPayload): Promise<DownloadRecord> {
  return request<DownloadRecord>("/api/downloads", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function deleteDownload(id: string, removeFile = true): Promise<void> {
  const query = buildQuery({ remove_file: removeFile ? "true" : "false" });
  return request<void>(`/api/downloads/${encodeURIComponent(id)}${query}`, {
    method: "DELETE",
  });
}

export async function getDownloadFileUrl(id: string): Promise<string> {
  const baseUrl = await resolveApiBaseUrl();
  const sessionToken = await resolveSessionToken();
  return withSessionTokenParam(
    `${baseUrl}/api/downloads/${encodeURIComponent(id)}/file`,
    sessionToken,
  );
}

/* ------------------------------------------------------------------------- */
/* Favoritos                                                                 */
/* ------------------------------------------------------------------------- */

export async function getFavorites(): Promise<MediaItem[]> {
  const response = await request<FavoritesResponse>("/api/favorites", { cache: "no-store" });
  return response.items;
}

export function saveFavorite(item: MediaItem): Promise<MediaItem> {
  return request<MediaItem>("/api/favorites", {
    method: "POST",
    body: JSON.stringify(item),
  });
}

export function removeFavorite(mediaId: string): Promise<void> {
  return request<void>(`/api/favorites/${encodeURIComponent(mediaId)}`, {
    method: "DELETE",
  });
}

/**
 * Alterna um favorito consultando o estado atual no backend.
 *
 * Retorna `true` se o item passou a ser favorito e `false` se foi removido.
 * A Home atualiza a lista local com o resultado, evitando um segundo GET.
 */
export async function toggleFavorite(item: MediaItem): Promise<boolean> {
  const favorites = await getFavorites();
  const exists = favorites.some((favorite) => favorite.id === item.id);
  if (exists) {
    await removeFavorite(item.id);
    return false;
  }
  await saveFavorite(item);
  return true;
}

/* ------------------------------------------------------------------------- */
/* Plugins externos                                                          */
/* ------------------------------------------------------------------------- */

export async function getPlugins(): Promise<InstalledPluginInfo[]> {
  const response = await request<PluginListResponse>("/api/plugins");
  return response.plugins;
}

/** Payload aceito por `POST /api/plugins`: manifesto inline ou URL remota. */
export type InstallPluginPayload = { manifest: unknown } | { url: string };

export function installPlugin(payload: InstallPluginPayload): Promise<InstalledPluginInfo> {
  return request<InstalledPluginInfo>("/api/plugins", {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function togglePlugin(id: string, enabled: boolean): Promise<InstalledPluginInfo> {
  return request<InstalledPluginInfo>(`/api/plugins/${encodeURIComponent(id)}`, {
    method: "PATCH",
    body: JSON.stringify({ enabled }),
  });
}

export function deletePlugin(id: string): Promise<void> {
  return request<void>(`/api/plugins/${encodeURIComponent(id)}`, {
    method: "DELETE",
  });
}

export interface DiagnosePluginPayload {
  query?: string;
  media_type?: MediaType;
}

/**
 * Testa um plugin de ponta a ponta via `POST /api/plugins/{id}/test`:
 * busca → detalhes → episódios → streams → proxy.
 * O resultado detalha cada etapa, status HTTP e onde falhou.
 */
export function diagnosePlugin(
  id: string,
  payload: DiagnosePluginPayload = {},
): Promise<PluginDiagnosis> {
  return request<PluginDiagnosis>(`/api/plugins/${encodeURIComponent(id)}/test`, {
    method: "POST",
    body: JSON.stringify({
      query: payload.query?.trim() || undefined,
      media_type: payload.media_type,
    }),
  });
}

/* ------------------------------------------------------------------------- */
/* Sub-provedores / espelhos das extensões                                    */
/* ------------------------------------------------------------------------- */

export interface AddPluginMirrorPayload {
  name: string;
  url_template: string;
  stream_url_template?: string;
  media_types?: MediaType[];
  headers?: Record<string, string>;
  action?: string;
}

export interface UpdatePluginMirrorPayload {
  enabled?: boolean;
  name?: string;
  url_template?: string;
  stream_url_template?: string;
  headers?: Record<string, string>;
  media_types?: MediaType[];
}

export function addPluginMirror(
  pluginId: string,
  payload: AddPluginMirrorPayload,
): Promise<InstalledPluginInfo> {
  return request<InstalledPluginInfo>(`/api/plugins/${encodeURIComponent(pluginId)}/mirrors`, {
    method: "POST",
    body: JSON.stringify(payload),
  });
}

export function updatePluginMirror(
  pluginId: string,
  mirrorId: string,
  payload: UpdatePluginMirrorPayload,
): Promise<InstalledPluginInfo> {
  return request<InstalledPluginInfo>(
    `/api/plugins/${encodeURIComponent(pluginId)}/mirrors/${encodeURIComponent(mirrorId)}`,
    {
      method: "PATCH",
      body: JSON.stringify(payload),
    },
  );
}

export function deletePluginMirror(
  pluginId: string,
  mirrorId: string,
): Promise<InstalledPluginInfo> {
  return request<InstalledPluginInfo>(
    `/api/plugins/${encodeURIComponent(pluginId)}/mirrors/${encodeURIComponent(mirrorId)}`,
    { method: "DELETE" },
  );
}

/** Limpa `deleted_mirrors` e restaura os espelhos oficiais padrão do plugin. */
export function restoreDefaultMirrors(pluginId: string): Promise<InstalledPluginInfo> {
  return request<InstalledPluginInfo>(
    `/api/plugins/${encodeURIComponent(pluginId)}/mirrors/restore`,
    { method: "POST", body: JSON.stringify({}) },
  );
}

export function validatePluginMirror(
  pluginId: string,
  mirrorId: string,
): Promise<MirrorValidationReport> {
  return request<MirrorValidationReport>(
    `/api/plugins/${encodeURIComponent(pluginId)}/mirrors/${encodeURIComponent(mirrorId)}/validate`,
    { method: "POST", body: JSON.stringify({}) },
  );
}

export function validateAllPluginMirrors(pluginId: string): Promise<MirrorValidationReport[]> {
  return request<MirrorValidationReport[]>(
    `/api/plugins/${encodeURIComponent(pluginId)}/validate-all`,
    { method: "POST", body: JSON.stringify({}) },
  );
}

/* ------------------------------------------------------------------------- */
/* Configurações (TMDB API Key / Bearer Token)                               */
/* ------------------------------------------------------------------------- */

export function getSettings(signal?: AbortSignal): Promise<SettingsResponse> {
  return request<SettingsResponse>("/api/settings", { signal });
}

export function updateSettings(payload: {
  tmdb_api_key?: string | null;
  clear_tmdb_api_key?: boolean;
  downloads_dir?: string | null;
  default_provider?: string | null;
}): Promise<SettingsResponse> {
  return request<SettingsResponse>("/api/settings", {
    method: "PUT",
    body: JSON.stringify(payload),
  });
}

export function testTmdbConnection(apiKey?: string): Promise<TmdbTestResponse> {
  const trimmed = apiKey?.trim() ?? "";
  return request<TmdbTestResponse>("/api/settings/tmdb/test", {
    method: "POST",
    body: JSON.stringify(trimmed ? { tmdb_api_key: trimmed } : {}),
  });
}

/* ------------------------------------------------------------------------- */
/* Proxy                                                                     */
/* ------------------------------------------------------------------------- */

/**
 * Converte uma fonte com URL + headers (`StreamSource`) na URL do proxy local
 * do Mythra.
 *
 * O formato é sempre:
 * `{baseUrl}/proxy?url=<encoded>&headers=<encoded json>`, onde `baseUrl` vem de
 * `resolveApiBaseUrl()` — por isso a função é assíncrona e deve ser aguardada
 * antes de atribuir a URL ao `<video>` ou ao `hls.js`.
 * Headers vazios são enviados como `{}` (nunca `undefined`), pois o backend
 * espera um objeto JSON quando o parâmetro `headers` está presente.
 */
export async function buildProxyUrl(source: {
  url: string;
  headers?: Record<string, string>;
}): Promise<string> {
  const baseUrl = await resolveApiBaseUrl();
  const sessionToken = await resolveSessionToken();
  const headers = source.headers ?? {};
  const encodedUrl = encodeURIComponent(source.url);
  const encodedHeaders = encodeURIComponent(JSON.stringify(headers));
  const url = `${baseUrl}/proxy?url=${encodedUrl}&headers=${encodedHeaders}`;
  return withSessionTokenParam(url, sessionToken);
}

/* ------------------------------------------------------------------------- */
/* Preferência de provedor de reprodução                                     */
/* ------------------------------------------------------------------------- */

const PREFERRED_SOURCE_STORAGE_KEY = "mythra:preferred-source-provider";

/** Último provedor de stream escolhido manualmente pelo usuário. */
export function readPreferredSourceProvider(): string | null {
  try {
    const value = window.localStorage.getItem(PREFERRED_SOURCE_STORAGE_KEY)?.trim();
    return value || null;
  } catch {
    return null;
  }
}

export function rememberPreferredSourceProvider(providerId: string): void {
  const trimmed = providerId.trim();
  if (!trimmed) {
    return;
  }
  try {
    window.localStorage.setItem(PREFERRED_SOURCE_STORAGE_KEY, trimmed);
  } catch {
    // localStorage indisponível: a preferência vale apenas nesta sessão.
  }
}

/* ------------------------------------------------------------------------- */
/* Memória local de provedor por mídia                                       */
/* ------------------------------------------------------------------------- */

const PROVIDER_MAP_STORAGE_KEY = "mythra:media-providers";
const MAX_REMEMBERED_PROVIDERS = 200;

function readProviderMap(): Record<string, string> {
  try {
    const raw = window.localStorage.getItem(PROVIDER_MAP_STORAGE_KEY);
    if (!raw) {
      return {};
    }
    const parsed: unknown = JSON.parse(raw);
    if (!isRecord(parsed)) {
      return {};
    }
    const entries = Object.entries(parsed).filter(
      (entry): entry is [string, string] => typeof entry[1] === "string",
    );
    return Object.fromEntries(entries);
  } catch {
    return {};
  }
}

/**
 * Lembra qual provedor originou uma mídia.
 *
 * O registro de progresso do backend guarda apenas `media_id`/`unit_id`, sem
 * `provider_id`. Para abrir "Continuar Assistindo" em itens cujo ID não começa
 * com o provedor (ex.: IDs do Cinemeta), a UI mantém este mapa local leve.
 */
export function rememberMediaProvider(mediaId: string, providerId: string): void {
  if (!mediaId || !providerId) {
    return;
  }
  try {
    const map = readProviderMap();
    const existingKeys = Object.keys(map);
    if (map[mediaId] === providerId) {
      return;
    }
    delete map[mediaId];
    map[mediaId] = providerId;
    // Limita o tamanho mantendo as entradas mais recentes (a chave reordenada
    // acima passa a ser a última em Object.keys).
    const keysToKeep = new Set([
      ...existingKeys.filter((key) => key !== mediaId).slice(-(MAX_REMEMBERED_PROVIDERS - 1)),
      mediaId,
    ]);
    const trimmed = Object.fromEntries(
      Object.entries(map).filter(([key]) => keysToKeep.has(key)),
    );
    window.localStorage.setItem(PROVIDER_MAP_STORAGE_KEY, JSON.stringify(trimmed));
  } catch {
    // localStorage indisponível (modo privado/WebView restrita): segue sem cache.
  }
}

/**
 * Descobre o provedor de uma mídia: primeiro pelo mapa local, depois pelo
 * prefixo do ID (ex.: `anilist:154587` → `anilist`).
 */
export function inferProviderId(mediaId: string): string {
  const remembered = readProviderMap()[mediaId];
  if (remembered) {
    return remembered;
  }
  const separator = mediaId.indexOf(":");
  return separator > 0 ? mediaId.slice(0, separator) : "";
}
