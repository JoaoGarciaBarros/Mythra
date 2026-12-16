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
import { isReadingMediaType, parseMediaType } from "./lib/format";
import Home, { type ContinueKind } from "./pages/Home";
import type { MediaItem, MediaType, WatchProgress } from "./types/mythra";

// Watch (+ VideoPlayer/hls.js) e Read (+ leitor) são baixados sob demanda.
// A Home inicial não carrega nenhum dos dois; cada chunk fica em cache após o
// primeiro uso, mantendo o app leve em 4G/APK.
const Watch = lazy(() => import("./pages/Watch"));
const Read = lazy(() => import("./pages/Read"));
const Plugins = lazy(() => import("./pages/Plugins"));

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
  | { name: "search"; query: string; mediaType?: MediaType }
  | { name: "favorites" }
  | { name: "plugins" }
  | { name: "watch"; provider: string; mediaId: string; unitId?: string }
  | { name: "read"; provider: string; mediaId: string; unitId?: string };

const HEALTH_POLL_INTERVAL_MS = 20_000;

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
    case "search":
      return {
        name: "search",
        query: (params.get("q") ?? "").trim(),
        mediaType: parseMediaType(params.get("type")),
      };
    case "favorites":
      return { name: "favorites" };
    case "plugins":
      return { name: "plugins" };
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

function buildSearchHash(query: string, mediaType?: MediaType): string {
  const params = new URLSearchParams();
  params.set("q", query.trim());
  if (mediaType) {
    params.set("type", mediaType);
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

  const flushRef = useRef<(() => Promise<void>) | null>(null);

  const registerFlush = useCallback((flush: (() => Promise<void>) | null) => {
    flushRef.current = flush;
  }, []);

  // Health check em `/api/health`: na montagem, a cada 20 s (quando visível),
  // ao voltar a visibilidade e em eventos online/offline do navegador.
  useEffect(() => {
    let cancelled = false;

    const runHealthCheck = async () => {
      try {
        const health = await checkHealth();
        if (cancelled) {
          return;
        }
        const online = health.status === "ok";
        setApiStatus(online ? "online" : "offline");
        setApiVersion(online && health.version ? health.version : null);
        setApiError(online ? null : `O backend respondeu status inesperado: ${health.status}`);
      } catch (error) {
        if (!cancelled) {
          setApiStatus("offline");
          setApiVersion(null);
          setApiError(
            error instanceof Error && error.message
              ? error.message
              : "Não foi possível conectar ao backend embutido do Mythra.",
          );
        }
      }
    };

    void runHealthCheck();

    const interval = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void runHealthCheck();
      }
    }, HEALTH_POLL_INTERVAL_MS);

    const handleOnline = () => {
      void runHealthCheck();
    };
    const handleOffline = () => {
      setApiStatus("offline");
      setApiError("Dispositivo sem conexão de rede (evento offline da WebView).");
    };
    const handleVisibilityChange = () => {
      if (document.visibilityState === "visible") {
        void runHealthCheck();
      }
    };

    window.addEventListener("online", handleOnline);
    window.addEventListener("offline", handleOffline);
    document.addEventListener("visibilitychange", handleVisibilityChange);

    return () => {
      cancelled = true;
      window.clearInterval(interval);
      window.removeEventListener("online", handleOnline);
      window.removeEventListener("offline", handleOffline);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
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

  const handleSearch = useCallback((query: string, mediaType?: MediaType) => {
    const trimmed = query.trim();
    if (!trimmed) {
      return;
    }
    window.location.hash = buildSearchHash(trimmed, mediaType);
  }, []);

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
            key="home"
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
            key="search"
            mode="search"
            query={route.query}
            mediaType={route.mediaType}
            onSearch={handleSearch}
            onOpenMedia={handleOpenMedia}
            onOpenProgress={handleOpenProgress}
            onGoHome={handleGoHome}
          />
        )}

        {route.name === "favorites" && (
          <Home
            key="favorites"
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
            <Plugins />
          </Suspense>
        )}
      </main>
    </div>
  );
}
