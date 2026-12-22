import { lazy, Suspense, useCallback, useEffect, useRef, useState } from "react";

import {
  checkHealth,
  inferProviderId,
  rememberMediaProvider,
} from "./api/client";
import Footer from "./components/Footer";
import IntroSplash from "./components/IntroSplash";
import type { IntroResult } from "./components/IntroSplash";
import { MythraLogo } from "./components/MythraLogo";
import Navbar from "./components/Navbar";
import type { ApiStatus, NavTab } from "./components/Navbar";
import StarsBackground from "./components/StarsBackground";
import TvSidebar from "./components/TvSidebar";
import type { TvSidebarKey } from "./components/TvSidebar";
import { useTvDpadNavigation } from "./hooks/useTvDpadNavigation";
import { useTvMode } from "./hooks/useTvMode";
import { normalizeLanguage, parseMediaType } from "./lib/format";
import { isTvSearchFilter, type TvSearchFilter } from "./lib/tvTypes";
import Home from "./pages/Home";
import type { MediaItem, MediaType, WatchProgress } from "./types/mythra";

// Watch (+ VideoPlayer/hls.js) e telas administrativas carregados sob demanda.
const Watch = lazy(() => import("./pages/Watch"));
const Plugins = lazy(() => import("./pages/Plugins"));
const Downloads = lazy(() => import("./pages/Downloads"));

function RouteFallback({ label }: { label: string }) {
  return (
    <div className="mx-auto flex min-h-[60dvh] w-full max-w-[1600px] items-center justify-center px-4">
      <div className="flex flex-col items-center gap-4 text-white/65" role="status" aria-live="polite">
        <MythraLogo className="h-16 w-auto animate-pulse" />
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
  | {
      name: "search";
      query: string;
      mediaType?: MediaType;
      language?: string;
      tvFilter?: TvSearchFilter;
    }
  | { name: "favorites" }
  | { name: "plugins" }
  | { name: "downloads" }
  | { name: "watch"; provider: string; mediaId: string; unitId?: string };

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
 * - `#/plugins` → gerenciamento de extensões e configurações
 * - `#/downloads` → fila de downloads offline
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
      const rawType = params.get("type")?.trim().toLowerCase() ?? "";
      const filterParam = params.get("filter")?.trim().toLowerCase() ?? "";
      return {
        name: "search",
        query: (params.get("q") ?? "").trim(),
        mediaType: parseMediaType(rawType),
        language: language || undefined,
        tvFilter: isTvSearchFilter(filterParam) ? filterParam : undefined,
      };
    }
    case "favorites":
      return { name: "favorites" };
    case "plugins":
      return { name: "plugins" };
    case "downloads":
      return { name: "downloads" };
    case "watch": {
      const provider = segments[1];
      const mediaId = segments[2];
      if (provider && mediaId) {
        const unitId = params.get("unit")?.trim();
        return {
          name: "watch",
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

function buildSearchHash(
  query: string,
  mediaType?: MediaType,
  language?: string,
  tvFilter?: TvSearchFilter,
): string {
  const params = new URLSearchParams();
  params.set("q", query.trim());
  if (mediaType) {
    params.set("type", mediaType);
  }
  const normalizedLanguage = normalizeLanguage(language);
  if (normalizedLanguage) {
    params.set("lang", normalizedLanguage);
  }
  if (tvFilter && tvFilter !== "all") {
    params.set("filter", tvFilter);
  }
  return `#/search?${params.toString()}`;
}

function buildWatchHash(provider: string, mediaId: string, unitId?: string): string {
  const base = `#/watch/${encodeURIComponent(provider)}/${encodeURIComponent(mediaId)}`;
  return unitId ? `${base}?unit=${encodeURIComponent(unitId)}` : base;
}

function activeTabForRoute(route: Route): NavTab | null {
  switch (route.name) {
    case "home":
    case "favorites":
    case "plugins":
    case "downloads":
      return route.name;
    case "watch":
      return null;
    case "search":
      if (route.mediaType === "movie") return "movies";
      if (route.mediaType === "series") return "series";
      if (route.mediaType === "anime") return "anime";
      return "search";
  }
}

function tvSidebarKeyForRoute(route: Route): TvSidebarKey {
  switch (route.name) {
    case "home":
      return "home";
    case "favorites":
      return "favorites";
    case "plugins":
      return "plugins";
    case "search":
      return "search";
    case "downloads":
    case "watch":
      return null;
  }
}

/* ------------------------------------------------------------------------- */
/* App                                                                        */
/* ------------------------------------------------------------------------- */

/**
 * Shell da aplicação: Navbar, health check periódico, roteamento hash e
 * coordenação do flush de progresso.
 */
export default function App() {
  const [route, setRoute] = useState<Route>(() => parseHash(window.location.hash));
  const [introMounted, setIntroMounted] = useState(true);
  const [bootResult, setBootResult] = useState<IntroResult | null>(null);
  const [apiStatus, setApiStatus] = useState<ApiStatus>("checking");
  const [apiVersion, setApiVersion] = useState<string | null>(null);
  const [apiError, setApiError] = useState<string | null>(null);
  const [reconnectEpoch, setReconnectEpoch] = useState(0);
  const [healthRetryToken, setHealthRetryToken] = useState(0);
  const shellReady = bootResult !== null;
  const { tvMode } = useTvMode();
  const tvRouteKey =
    route.name === "watch"
      ? `watch:${route.provider}:${route.mediaId}`
      : route.name;
  useTvDpadNavigation(tvMode, tvRouteKey);

  const flushRef = useRef<(() => Promise<void>) | null>(null);
  const lastTvReturnHashRef = useRef("#/");

  useEffect(() => {
    if (route.name !== "watch") {
      const hash = window.location.hash || "#/";
      lastTvReturnHashRef.current = hash;
      try {
        window.sessionStorage.setItem("mythra-tv-return-hash", hash);
      } catch {
        // sessionStorage indisponível: usa apenas a referência em memória.
      }
    }
  }, [route]);

  const registerFlush = useCallback((flush: (() => Promise<void>) | null) => {
    flushRef.current = flush;
  }, []);

  const handleIntroReady = useCallback((result: IntroResult) => {
    setApiStatus(result.apiStatus);
    setApiVersion(result.apiVersion);
    setApiError(result.apiError);
    setBootResult(result);
  }, []);

  const handleIntroFinished = useCallback(() => {
    setIntroMounted(false);
  }, []);

  useEffect(() => {
    if (!shellReady) {
      return;
    }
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
    // O polling só começa quando a intro revela a interface; a intro faz o
    // health-check inicial junto com o preload.
  }, [shellReady, healthRetryToken]);

  const handleRetryApi = useCallback(() => {
    setApiStatus("checking");
    setApiError(null);
    setHealthRetryToken((token) => token + 1);
  }, []);

  useEffect(() => {
    let scrollTimer: number | undefined;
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
          if (scrollTimer !== undefined) {
            window.clearTimeout(scrollTimer);
          }
          scrollTimer = window.setTimeout(() => {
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
      if (scrollTimer !== undefined) {
        window.clearTimeout(scrollTimer);
      }
      window.removeEventListener("resize", updateViewport);
      window.visualViewport?.removeEventListener("resize", updateViewport);
      window.visualViewport?.removeEventListener("scroll", updateViewport);
    };
  }, []);

  useEffect(() => {
    const handleHashChange = () => {
      let applied = false;
      const applyRoute = () => {
        if (applied) {
          return;
        }
        applied = true;
        setRoute(parseHash(window.location.hash));
        window.scrollTo({ top: 0, behavior: "auto" });
      };

      const flush = flushRef.current;
      if (!flush) {
        applyRoute();
        return;
      }

      void flush()
        .catch(() => undefined)
        .finally(applyRoute);
    };

    window.addEventListener("hashchange", handleHashChange);
    return () => window.removeEventListener("hashchange", handleHashChange);
  }, []);

  const handleSearch = useCallback(
    (
      query: string,
      mediaType?: MediaType,
      language?: string,
      tvFilter?: TvSearchFilter,
    ) => {
      const trimmed = query.trim();
      if (!trimmed) {
        const params = new URLSearchParams();
        if (mediaType) params.set("type", mediaType);
        const normalizedLanguage = normalizeLanguage(language);
        if (normalizedLanguage) params.set("lang", normalizedLanguage);
        if (tvFilter && tvFilter !== "all") params.set("filter", tvFilter);
        const suffix = params.toString();
        const nextHash = suffix ? `#/search?${suffix}` : "#/search";
        if (window.location.hash !== nextHash) {
          window.location.hash = nextHash;
        }
        return;
      }
      window.location.hash = buildSearchHash(trimmed, mediaType, language, tvFilter);
    },
    [],
  );

  const handleGoHome = useCallback(() => {
    window.location.hash = "#/";
  }, []);

  const handleTvWatchBack = useCallback(() => {
    const target =
      lastTvReturnHashRef.current ||
      (() => {
        try {
          return window.sessionStorage.getItem("mythra-tv-return-hash") || "#/";
        } catch {
          return "#/";
        }
      })();
    window.location.hash = target && target !== "#" ? target : "#/";
  }, []);

  const handleOpenMedia = useCallback((item: MediaItem) => {
    rememberMediaProvider(item.id, item.provider_id);
    window.location.hash = buildWatchHash(item.provider_id, item.id);
  }, []);

  const handleOpenProgress = useCallback((progress: WatchProgress, providerId: string) => {
    const provider = providerId || inferProviderId(progress.media_id) || "desconhecido";
    rememberMediaProvider(progress.media_id, provider);
    window.location.hash = buildWatchHash(provider, progress.media_id, progress.unit_id);
  }, []);

  const activeTab = activeTabForRoute(route);
  const tvSidebarKey = tvSidebarKeyForRoute(route);
  const homePreload = reconnectEpoch === 0 ? (bootResult?.homeData ?? null) : null;

  return (
    <div className="app-shell relative isolate">
      {bootResult && (
        <>
          <StarsBackground />
          {tvMode ? (
            route.name !== "watch" ? (
              <TvSidebar
                activeKey={tvSidebarKey}
                apiStatus={apiStatus}
                apiVersion={apiVersion}
                apiError={apiError}
                onRetryApi={handleRetryApi}
              />
            ) : null
          ) : (
            <Navbar
              activeTab={activeTab}
              apiStatus={apiStatus}
              apiVersion={apiVersion}
              apiError={apiError}
            />
          )}

          <main className="app-main relative z-10">
            {apiStatus === "offline" && apiError && (
              <div
                role="alert"
                className="mx-auto w-full max-w-[1700px] px-4 pt-2 sm:px-6 lg:px-10"
              >
                <p className="rounded-full border border-white/40 bg-[#141414] px-4 py-2 text-xs text-white/85">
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
                preload={homePreload}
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
                tvFilter={route.tvFilter}
                preload={homePreload}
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
                preload={homePreload}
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
                  onBack={tvMode ? handleTvWatchBack : handleGoHome}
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

          {!tvMode && <Footer />}
        </>
      )}

      {introMounted && (
        <IntroSplash onReady={handleIntroReady} onFinished={handleIntroFinished} />
      )}
    </div>
  );
}
