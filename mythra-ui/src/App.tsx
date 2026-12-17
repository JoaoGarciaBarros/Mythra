import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";

import {
  checkHealth,
  inferProviderId,
  rememberMediaProvider,
} from "./api/client";
import { MythraEmblem } from "./components/MythraLogo";
import Navbar from "./components/Navbar";
import type { ApiStatus, NavTab } from "./components/Navbar";
import StarsBackground from "./components/StarsBackground";
import { isReadingMediaType, normalizeLanguage, parseMediaType } from "./lib/format";
import Home, { type ContinueKind } from "./pages/Home";
import type { MediaItem, MediaType, WatchProgress } from "./types/mythra";

// Watch (+ VideoPlayer/hls.js) e Read (+ leitor) são baixados sob demanda.
// A Home inicial não carrega nenhum dos dois; cada chunk fica em cache após o
// primeiro uso, mantendo o app leve em 4G/APK.
const Watch = lazy(() => import("./pages/Watch"));
const Read = lazy(() => import("./pages/Read"));
const Plugins = lazy(() => import("./pages/Plugins"));
const Downloads = lazy(() => import("./pages/Downloads"));

function RouteFallback({ label }: { label: string }) {
  return (
    <div className="mx-auto flex min-h-[60dvh] w-full max-w-[1600px] items-center justify-center px-4">
      <div className="flex flex-col items-center gap-4 text-white/65" role="status" aria-live="polite">
        <MythraEmblem className="h-16 w-16 animate-pulse text-white" />
        <span className="text-xs font-semibold uppercase tracking-[0.32em] text-white/70">
          MYTHRA
        </span>
        <p className="text-sm">{label}</p>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------- */
/* Roteamento hash leve (sem dependências)                                    */
/* ------------------------------------------------------------------------- */

export type Route =
  | { name: "home" }
  | { name: "search"; query: string; mediaType?: MediaType; language?: string }
  | { name: "favorites" }
  | { name: "plugins" }
  | { name: "downloads" }
  | { name: "watch"; provider: string; mediaId: string; unitId?: string }
  | { name: "read"; provider: string; mediaId: string; unitId?: string };

const HEALTH_POLL_INTERVAL_MS = 5_000;
/** Quando offline, reconsulta /api/health rapidamente para reconectar sozinho. */
const HEALTH_RETRY_INTERVAL_MS = 2_000;

function safeDecode(value: string): string {
  try {
    return decodeURIComponent(value);
  } catch {
    return value;
  }
}

/**
 * Converte `window.location.hash` em uma rota tipada.
 *
 * Rotas:
 * - `#/` → home
 * - `#/search?q=...&type=...` → busca
 * - `#/favorites` → favoritos
 * - `#/watch/{provider}/{mediaId}?unit={unitId}` → detalhes + player
 * - `#/read/{provider}/{mediaId}?unit={unitId}` → leitor (livros, mangás, manhwas)
 * - `#/plugins` → gerenciamento de extensões externas
 *
 * Qualquer rota desconhecida cai na home. O roteamento por hash funciona em
 * qualquer hospedagem estática e em WebViews Tauri (incluindo Android), sem
 * exigir fallback de servidor para `index.html`.
 */
export function parseHash(hash: string): Route {
  const raw = hash.replace(/^#/, "").replace(/^\/+/, "");
  const [pathPart, queryPart = ""] = raw.split("?", 2);
  const segments = pathPart
    .split("/")
    .filter(Boolean)
    .map(safeDecode);
  const params = new URLSearchParams(queryPart);

  switch (segments[0]) {
    case undefined:
      return { name: "home" };
    case "search": {
      const language = normalizeLanguage(params.get("lang") ?? params.get("language"));
      return {
        name: "search",
        query: (params.get("q") ?? "").trim(),
        mediaType: parseMediaType(params.get("type")),
        language: language || undefined,
      };
    }
    case "favorites":
      return { name: "favorites" };
    case "plugins":
      return { name: "plugins" };
    case "downloads":
      return { name: "downloads" };
    case "watch":
    case "read": {
      const provider = segments[1];
      const mediaId = segments[2];
      if (provider && mediaId) {
        const unitId = params.get("unit")?.trim();
        const name = segments[0] === "read" ? "read" : "watch";
        return {
          name,
          provider,
          mediaId,
          unitId: unitId ? unitId : undefined,
        };
      }
      return { name: "home" };
    }
    default:
      return { name: "home" };
  }
}

function buildSearchHash(query: string, mediaType?: MediaType, language?: string): string {
  const params = new URLSearchParams();
  params.set("q", query.trim());
  if (mediaType) {
    params.set("type", mediaType);
  }
  const normalizedLanguage = normalizeLanguage(language);
  if (normalizedLanguage) {
    params.set("lang", normalizedLanguage);
  }
  return `#/search?${params.toString()}`;
}

function buildUnitHash(
  kind: "watch" | "read",
  provider: string,
  mediaId: string,
  unitId?: string,
): string {
  const base = `#/${kind}/${encodeURIComponent(provider)}/${encodeURIComponent(mediaId)}`;
  return unitId ? `${base}?unit=${encodeURIComponent(unitId)}` : base;
}

/* ------------------------------------------------------------------------- */
/* App                                                                        */
/* ------------------------------------------------------------------------- */

/**
 * Shell da aplicação: Navbar, health check periódico, roteamento hash e
 * coordenação do flush de progresso.
 *
 * Antes de desmontar a tela Watch em qualquer navegação (links da Navbar,
 * botão Voltar, histórico do navegador), o listener de `hashchange` aguarda o
 * `flush()` registrado pelo Watch. Assim a Home já monta lendo o progresso
 * recém-salvo no backend, sem corrida entre POST e GET.
 */
export default function App() {
  const [route, setRoute] = useState<Route>(() => parseHash(window.location.hash));
  const [apiStatus, setApiStatus] = useState<ApiStatus>("checking");
  const [apiVersion, setApiVersion] = useState<string | null>(null);
  const [apiError, setApiError] = useState<string | null>(null);
  const [reconnectEpoch, setReconnectEpoch] = useState(0);

  const flushRef = useRef<(() => Promise<void>) | null>(null);

  const registerFlush = useCallback((flush: (() => Promise<void>) | null) => {
    flushRef.current = flush;
  }, []);

  // Health check em `/api/health`: na montagem, a cada 5 s quando online e a
  // cada 2 s quando offline (reconecta sozinho após queda/reinício rápido do
  // backend), além de eventos online/offline/visibilidade da WebView e de
  // falhas de conexão notificadas pelo cliente HTTP.
  useEffect(() => {
    let cancelled = false;
    let timer: number | undefined;
    let generation = 0;
    let lastKnownOnline: boolean | null = null;

    const schedule = (delay: number) => {
      if (cancelled) {
        return;
      }
      if (timer !== undefined) {
        window.clearTimeout(timer);
      }
      timer = window.setTimeout(() => {
        void runHealthCheck();
      }, delay);
    };

    const runHealthCheck = async () => {
      if (cancelled) {
        return;
      }
      const currentGeneration = ++generation;
      try {
        const health = await checkHealth();
        if (cancelled || currentGeneration !== generation) {
          return;
        }
        const online = health.status === "ok";
        setApiStatus(online ? "online" : "offline");
        setApiVersion(online && health.version ? health.version : null);
        setApiError(online ? null : `O backend respondeu status inesperado: ${health.status}`);
        if (online && lastKnownOnline === false) {
          setReconnectEpoch((epoch) => epoch + 1);
        }
        lastKnownOnline = online;
        schedule(online ? HEALTH_POLL_INTERVAL_MS : HEALTH_RETRY_INTERVAL_MS);
      } catch (error) {
        if (cancelled || currentGeneration !== generation) {
          return;
        }
        setApiStatus("offline");
        setApiVersion(null);
        setApiError(
          error instanceof Error && error.message
            ? error.message
            : "Não foi possível conectar ao backend embutido do Mythra.",
        );
        lastKnownOnline = false;
        schedule(HEALTH_RETRY_INTERVAL_MS);
      }
    };

    void runHealthCheck();

    const handleOnline = () => {
      void runHealthCheck();
    };
    const handleOffline = () => {
      generation += 1;
      setApiStatus("offline");
      setApiError("Dispositivo sem conexão de rede (evento offline da WebView).");
      lastKnownOnline = false;
      schedule(HEALTH_RETRY_INTERVAL_MS);
    };
    const handleVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void runHealthCheck();
      }
    };
    const handleConnectionError = (event: Event) => {
      const detail = (event as CustomEvent<{ message?: string }>).detail;
      generation += 1;
      setApiStatus("offline");
      setApiVersion(null);
      setApiError(
        detail?.message || "Não foi possível conectar ao backend embutido do Mythra.",
      );
      lastKnownOnline = false;
      schedule(HEALTH_RETRY_INTERVAL_MS);
    };

    window.addEventListener("online", handleOnline);
    window.addEventListener("offline", handleOffline);
    window.addEventListener("mythra:connection-error", handleConnectionError);
    document.addEventListener("visibilitychange", handleVisibilityChange);

    return () => {
      cancelled = true;
      if (timer !== undefined) {
        window.clearTimeout(timer);
      }
      window.removeEventListener("online", handleOnline);
      window.removeEventListener("offline", handleOffline);
      window.removeEventListener("mythra:connection-error", handleConnectionError);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
    };
  }, []);

  // Altura útil real da viewport (teclado virtual Android): expõe --app-height
  // e reposiciona o campo focado para continuar visível acima do teclado.
  useEffect(() => {
    const updateViewport = () => {
      const visualViewport = window.visualViewport;
      const height = Math.max(
        1,
        Math.round(visualViewport?.height ?? window.innerHeight),
      );
      document.documentElement.style.setProperty("--app-height", `${height}px`);
      const keyboardOpen = visualViewport
        ? window.innerHeight - visualViewport.height > 120
        : false;
      document.documentElement.classList.toggle("keyboard-open", keyboardOpen);
      if (keyboardOpen) {
        const active = document.activeElement;
        if (
          active instanceof HTMLElement &&
          (["INPUT", "TEXTAREA", "SELECT"].includes(active.tagName) ||
            active.isContentEditable)
        ) {
          window.setTimeout(() => {
            active.scrollIntoView({ block: "center", inline: "nearest" });
          }, 50);
        }
      }
    };

    updateViewport();
    window.addEventListener("resize", updateViewport);
    window.visualViewport?.addEventListener("resize", updateViewport);
    window.visualViewport?.addEventListener("scroll", updateViewport);
    return () => {
      window.removeEventListener("resize", updateViewport);
      window.visualViewport?.removeEventListener("resize", updateViewport);
      window.visualViewport?.removeEventListener("scroll", updateViewport);
    };
  }, []);

  // Roteamento por hash: aguarda o flush do Watch antes de trocar de tela.
  useEffect(() => {
    const handleHashChange = () => {
      let applied = false;
      const applyRoute = () => {
        if (applied) {
          return;
        }
        applied = true;
        setRoute(parseHash(window.location.hash));
      };

      const flush = flushRef.current;
      if (!flush) {
        applyRoute();
        return;
      }

      // O Watch continua montado durante o flush; só então a rota muda e ele
      // é desmontado. Se o flush falhar, o erro já foi registrado pelo hook e
      // a navegação segue (o payload permanece pendente para a próxima chance).
      void flush()
        .catch(() => undefined)
        .finally(applyRoute);
    };

    window.addEventListener("hashchange", handleHashChange);
    return () => window.removeEventListener("hashchange", handleHashChange);
  }, []);

  const handleSearch = useCallback(
    (query: string, mediaType?: MediaType, language?: string) => {
      const trimmed = query.trim();
      if (!trimmed) {
        // Na rota de busca, limpar o campo (ou digitar só espaços) volta ao
        // estado vazio da busca em vez de manter resultados antigos na tela.
        if (window.location.hash.startsWith("#/search")) {
          window.location.hash = "#/search";
        }
        return;
      }
      window.location.hash = buildSearchHash(trimmed, mediaType, language);
    },
    [],
  );

  const handleGoHome = useCallback(() => {
    window.location.hash = "#/";
  }, []);

  const handleOpenMedia = useCallback((item: MediaItem) => {
    rememberMediaProvider(item.id, item.provider_id);
    // Navegação unificada: Book/Manga/Manhwa abrem o leitor; o restante abre o player.
    const routeKind = isReadingMediaType(item.media_type) ? "read" : "watch";
    window.location.hash = buildUnitHash(routeKind, item.provider_id, item.id);
  }, []);

  const handleOpenProgress = useCallback(
    (progress: WatchProgress, providerId: string, kind: ContinueKind) => {
      const provider = providerId || inferProviderId(progress.media_id) || "desconhecido";
      rememberMediaProvider(progress.media_id, provider);
      window.location.hash = buildUnitHash(
        kind === "reading" ? "read" : "watch",
        provider,
        progress.media_id,
        progress.unit_id,
      );
    },
    [],
  );

  const activeTab: NavTab | null =
    route.name === "watch" || route.name === "read" ? null : route.name;

  return (
    <div className="app-shell">
      <StarsBackground />
      <Navbar
        activeTab={activeTab}
        apiStatus={apiStatus}
        apiVersion={apiVersion}
        apiError={apiError}
      />

      <main className="app-main relative">
        {apiStatus === "offline" && apiError && (
          <div
            role="alert"
            className="mx-auto w-full max-w-[1600px] px-4 pt-2 sm:px-6 lg:px-10"
          >
            <p className="rounded-sm border border-white/60 bg-black/85 px-3 py-2 text-xs text-white/80 backdrop-blur-sm">
              <span className="font-semibold uppercase tracking-wider text-white">
                Backend offline:
              </span>{" "}
              {apiError}
            </p>
          </div>
        )}

        {route.name === "home" && (
          <Home
            key={`home:${reconnectEpoch}`}
            mode="home"
            query=""
            onSearch={handleSearch}
            onOpenMedia={handleOpenMedia}
            onOpenProgress={handleOpenProgress}
            onGoHome={handleGoHome}
          />
        )}

        {route.name === "search" && (
          <Home
            key={`search:${reconnectEpoch}`}
            mode="search"
            query={route.query}
            mediaType={route.mediaType}
            language={route.language}
            onSearch={handleSearch}
            onOpenMedia={handleOpenMedia}
            onOpenProgress={handleOpenProgress}
            onGoHome={handleGoHome}
          />
        )}

        {route.name === "favorites" && (
          <Home
            key={`favorites:${reconnectEpoch}`}
            mode="favorites"
            query=""
            onSearch={handleSearch}
            onOpenMedia={handleOpenMedia}
            onOpenProgress={handleOpenProgress}
            onGoHome={handleGoHome}
          />
        )}

        {route.name === "watch" && (
          <Suspense fallback={<RouteFallback label="Carregando player…" />}>
            <Watch
              key={`${route.provider}:${route.mediaId}:${route.unitId ?? ""}`}
              provider={route.provider}
              mediaId={route.mediaId}
              initialUnitId={route.unitId}
              onBack={handleGoHome}
              onRegisterFlush={registerFlush}
            />
          </Suspense>
        )}

        {route.name === "read" && (
          <Suspense fallback={<RouteFallback label="Abrindo leitor…" />}>
            <Read
              key={`${route.provider}:${route.mediaId}:${route.unitId ?? ""}`}
              provider={route.provider}
              mediaId={route.mediaId}
              initialUnitId={route.unitId}
              onBack={handleGoHome}
              onRegisterFlush={registerFlush}
            />
          </Suspense>
        )}

        {route.name === "plugins" && (
          <Suspense fallback={<RouteFallback label="Carregando extensões…" />}>
            <Plugins key={`plugins:${reconnectEpoch}`} />
          </Suspense>
        )}

        {route.name === "downloads" && (
          <Suspense fallback={<RouteFallback label="Carregando downloads…" />}>
            <Downloads key={`downloads:${reconnectEpoch}`} />
          </Suspense>
        )}
      </main>
    </div>
  );
}
