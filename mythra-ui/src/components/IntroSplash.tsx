import { useCallback, useEffect, useRef, useState } from "react";
import { RefreshCw, WifiOff } from "lucide-react";

import { checkHealth } from "../api/client";
import { cn } from "../lib/cn";
import { errorMessage } from "../lib/format";
import {
  emptyHomePreloadData,
  loadContinueEntries,
  loadDiscoverSection,
  loadFavorites,
  loadProviders,
  type HomePreloadData,
} from "../lib/homePreload";
import type { ApiStatus } from "./Navbar";
import StarsBackground from "./StarsBackground";
import { MythraLogo } from "./MythraLogo";

export interface IntroResult {
  apiStatus: ApiStatus;
  apiVersion: string | null;
  apiError: string | null;
  homeData: HomePreloadData;
}

export interface IntroSplashProps {
  /** Chamado quando o preload termina; o App monta a interface por baixo do fade. */
  onReady: (result: IntroResult) => void;
  /** Chamado após o fade-out terminar; o App desmonta a intro. */
  onFinished: () => void;
}

interface PreloadTask {
  key: string;
  run: (signal: AbortSignal, data: HomePreloadData) => Promise<void>;
}

const PRELOAD_TASKS: PreloadTask[] = [
  {
    key: "providers",
    run: async (signal, data) => {
      data.providers = await loadProviders(signal);
    },
  },
  {
    key: "movies",
    run: async (signal, data) => {
      data.sections.movies = await loadDiscoverSection("movie", signal);
    },
  },
  {
    key: "series",
    run: async (signal, data) => {
      data.sections.series = await loadDiscoverSection("series", signal);
    },
  },
  {
    key: "anime",
    run: async (signal, data) => {
      data.sections.anime = await loadDiscoverSection("anime", signal);
    },
  },
  {
    key: "continue",
    run: async (signal, data) => {
      data.continueEntries = await loadContinueEntries(signal);
    },
  },
  {
    key: "favorites",
    run: async (_signal, data) => {
      data.favorites = await loadFavorites();
    },
  },
];

const MIN_INTRO_MS = 900;
const SAFETY_TIMEOUT_MS = 5_500;
const FADE_OUT_MS = 520;

type IntroPhase = "loading" | "error" | "leaving";

/**
 * Tela de abertura em tela cheia sobre preto puro + estrelas. Executa em
 * paralelo o health-check do servidor local e o preload real dos catálogos,
 * "Continuar assistindo" e favoritos, com status/progresso visíveis. Ao final
 * faz fade-out revelando a interface já populada; em falha oferece retry ou
 * continuar offline.
 */
export default function IntroSplash({ onReady, onFinished }: IntroSplashProps) {
  const [attempt, setAttempt] = useState(0);
  const [phase, setPhase] = useState<IntroPhase>("loading");
  const [statusText, setStatusText] = useState("Iniciando servidor local...");
  const [progress, setProgress] = useState(6);
  const [error, setError] = useState<string | null>(null);

  const onReadyRef = useRef(onReady);
  const onFinishedRef = useRef(onFinished);
  onReadyRef.current = onReady;
  onFinishedRef.current = onFinished;

  const startLeaving = useCallback((result: IntroResult) => {
    setStatusText("Quase pronto...");
    setProgress(100);
    setPhase("leaving");
    onReadyRef.current(result);
  }, []);

  // Após o fade-out (520 ms) a intro pode ser desmontada com segurança.
  useEffect(() => {
    if (phase !== "leaving") {
      return;
    }
    const timer = window.setTimeout(() => onFinishedRef.current(), FADE_OUT_MS);
    return () => window.clearTimeout(timer);
  }, [phase]);

  useEffect(() => {
    let cancelled = false;
    const controller = new AbortController();
    const homeData = emptyHomePreloadData();
    const startedAt = performance.now();
    const totalDataTasks = PRELOAD_TASKS.length;
    let completedTasks = 0;
    let succeededTasks = 0;
    let healthSettled = false;
    let healthInfo: { version: string | null } | null = null;
    let settled = false;
    let safetyTimer: number | undefined;
    let finishTimer: number | undefined;

    setPhase("loading");
    setError(null);
    setStatusText("Iniciando servidor local...");
    setProgress(6);

    const clearTimers = () => {
      if (safetyTimer !== undefined) {
        window.clearTimeout(safetyTimer);
        safetyTimer = undefined;
      }
      if (finishTimer !== undefined) {
        window.clearTimeout(finishTimer);
        finishTimer = undefined;
      }
    };

    const fail = (message: string) => {
      if (cancelled || settled) {
        return;
      }
      settled = true;
      clearTimers();
      controller.abort();
      setError(message);
      setStatusText("Falha ao iniciar");
      setPhase("error");
    };

    const updateProgress = () => {
      if (cancelled || settled) {
        return;
      }
      if (!healthSettled) {
        setStatusText("Iniciando servidor local...");
        setProgress(8);
        return;
      }
      const ratio = totalDataTasks > 0 ? completedTasks / totalDataTasks : 1;
      setProgress(Math.min(96, 18 + Math.round(ratio * 78)));
      if (completedTasks === 0) {
        setStatusText("Conectando à API...");
      } else if (completedTasks <= 2) {
        setStatusText("Sincronizando catálogos...");
      } else if (completedTasks < totalDataTasks) {
        setStatusText("Carregando biblioteca...");
      } else {
        setStatusText("Quase pronto...");
      }
    };

    const complete = () => {
      if (cancelled || settled) {
        return;
      }
      settled = true;
      if (safetyTimer !== undefined) {
        window.clearTimeout(safetyTimer);
        safetyTimer = undefined;
      }
      const snapshot: HomePreloadData = {
        providers: homeData.providers,
        sections: { ...homeData.sections },
        continueEntries: homeData.continueEntries,
        favorites: homeData.favorites,
      };
      const result: IntroResult = {
        apiStatus: "online",
        apiVersion: healthInfo?.version ?? null,
        apiError: null,
        homeData: snapshot,
      };
      setStatusText("Quase pronto...");
      setProgress(100);
      controller.abort();
      const remaining = Math.max(0, MIN_INTRO_MS - (performance.now() - startedAt));
      const reveal = () => {
        if (!cancelled) {
          startLeaving(result);
        }
      };
      if (remaining > 0) {
        finishTimer = window.setTimeout(reveal, remaining);
      } else {
        reveal();
      }
    };

    const maybeComplete = () => {
      if (cancelled || settled || !healthInfo) {
        return;
      }
      if (completedTasks < totalDataTasks) {
        return;
      }
      if (succeededTasks === 0) {
        fail("A API local respondeu, mas não foi possível carregar os dados iniciais do Mythra.");
        return;
      }
      complete();
    };

    // Health-check e dados correm em paralelo durante a intro.
    void checkHealth()
      .then((health) => {
        if (cancelled || settled) {
          return;
        }
        healthSettled = true;
        if (health.status !== "ok") {
          fail(
            `O servidor local respondeu com status inesperado (${health.status || "desconhecido"}).`,
          );
          return;
        }
        healthInfo = { version: health.version?.trim() || null };
        updateProgress();
        maybeComplete();
      })
      .catch((caught: unknown) => {
        if (cancelled || settled) {
          return;
        }
        healthSettled = true;
        const detail = errorMessage(caught, "").trim();
        const generic =
          "Não foi possível conectar ao servidor local do Mythra. Verifique se o backend está em execução e tente novamente.";
        const technical = /failed to fetch|networkerror|load failed/i.test(detail) ? "" : detail;
        fail(technical || generic);
      });

    for (const task of PRELOAD_TASKS) {
      void task
        .run(controller.signal, homeData)
        .then(() => {
          if (cancelled || settled) {
            return;
          }
          succeededTasks += 1;
          completedTasks += 1;
          updateProgress();
          maybeComplete();
        })
        .catch(() => {
          if (cancelled || settled) {
            return;
          }
          completedTasks += 1;
          updateProgress();
          maybeComplete();
        });
    }

    // Nunca trava a abertura: com API online revela o que já chegou; sem
    // resposta do servidor mostra erro com retry/offline.
    safetyTimer = window.setTimeout(() => {
      if (cancelled || settled) {
        return;
      }
      if (!healthInfo) {
        fail(
          "Tempo esgotado ao conectar ao servidor local do Mythra. Verifique se o backend está em execução e tente novamente.",
        );
        return;
      }
      if (completedTasks >= totalDataTasks && succeededTasks === 0) {
        fail("A API local respondeu, mas não foi possível carregar os dados iniciais do Mythra.");
        return;
      }
      complete();
    }, SAFETY_TIMEOUT_MS);

    return () => {
      cancelled = true;
      controller.abort();
      clearTimers();
    };
  }, [attempt, startLeaving]);

  const handleContinueOffline = useCallback(() => {
    if (phase === "leaving") {
      return;
    }
    startLeaving({
      apiStatus: "offline",
      apiVersion: null,
      apiError: error ?? "Conexão com o servidor local do Mythra indisponível.",
      homeData: emptyHomePreloadData(),
    });
  }, [error, phase, startLeaving]);

  const leaving = phase === "leaving";

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Abertura do Mythra"
      className={cn(
        "fixed inset-0 z-[100] flex items-center justify-center overflow-hidden bg-black text-white transition-[opacity,transform] duration-500 ease-out",
        leaving ? "pointer-events-none scale-[1.015] opacity-0" : "scale-100 opacity-100",
      )}
    >
      <StarsBackground />
      <div className="relative z-10 flex w-full max-w-md flex-col items-center px-6 text-center">
        <MythraLogo className="intro-logo h-28 w-auto sm:h-36" />

        {phase === "error" ? (
          <div className="mt-7 w-full max-w-sm space-y-4">
            <div
              role="alert"
              className="rounded-2xl border border-white/25 bg-[#141414] px-4 py-3 text-xs leading-relaxed text-white/85"
            >
              {error ?? "Não foi possível iniciar o Mythra."}
            </div>
            <div className="flex flex-wrap items-center justify-center gap-2">
              <button
                type="button"
                className="btn-primary h-11 px-5 text-xs"
                onClick={() => {
                  setPhase("loading");
                  setError(null);
                  setAttempt((value) => value + 1);
                }}
              >
                <RefreshCw size={14} aria-hidden="true" />
                Tentar novamente
              </button>
              <button
                type="button"
                onClick={handleContinueOffline}
                className="inline-flex min-h-11 items-center gap-1.5 rounded-full px-3 text-[11px] font-medium text-white/55 underline-offset-4 transition hover:text-white hover:underline"
              >
                <WifiOff size={13} aria-hidden="true" />
                Continuar offline
              </button>
            </div>
          </div>
        ) : (
          <div className="mt-7 w-full max-w-sm space-y-3">
            <p
              role="status"
              aria-live="polite"
              className="min-h-5 text-xs font-medium tracking-wide text-white/80 sm:text-sm"
            >
              {statusText}
            </p>
            <div
              className="h-[3px] w-full overflow-hidden rounded-full bg-[#1A1A1A]"
              role="progressbar"
              aria-label="Progresso da inicialização"
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={progress}
            >
              <div
                className="h-full rounded-full bg-white transition-[width] duration-500 ease-out"
                style={{ width: `${Math.max(0, Math.min(100, progress))}%` }}
              />
            </div>
            <p className="text-[9px] font-semibold uppercase tracking-[0.28em] text-white/35">
              Preparando o Mythra
            </p>
          </div>
        )}
      </div>
    </div>
  );
}
