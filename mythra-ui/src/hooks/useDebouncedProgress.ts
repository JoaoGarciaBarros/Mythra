import { useCallback, useEffect, useRef, useState } from "react";

import { saveProgress } from "../api/client";
import type { ProgressDraft, WatchProgress } from "../types/mythra";

export const DEFAULT_PROGRESS_DEBOUNCE_MS = 1200;
export const DEFAULT_PROGRESS_MAX_WAIT_MS = 5000;

export interface UseDebouncedProgressOptions {
  /** Espera após a última atualização antes de salvar (padrão: 1200 ms). */
  debounceMs?: number;
  /**
   * Tempo máximo que uma atualização pode ficar pendente durante reprodução
   * contínua (padrão: 5000 ms). Sem isso, um `timeupdate` a cada ~250 ms
   * resetaria o debounce para sempre e o progresso nunca seria salvo enquanto o
   * vídeo estivesse rodando.
   */
  maxWaitMs?: number;
  onSaved?: (progress: WatchProgress) => void;
  onError?: (message: string) => void;
}

export interface DebouncedProgressController {
  /** Enfileira uma atualização de progresso; o envio é debounced + maxWait. */
  queueProgress: (payload: ProgressDraft) => void;
  /** Força o envio imediato do que estiver pendente (aguarda envios em voo). */
  flush: () => Promise<void>;
  isSaving: boolean;
  lastSaved: WatchProgress | null;
  /** Último erro de salvamento, limpo no próximo envio bem-sucedido. */
  error: string | null;
}

/**
 * Hook de salvamento automático de progresso via `POST /api/progress`.
 *
 * Estratégia:
 * - cada atualização reinicia um timer de `debounceMs`;
 * - durante reprodução contínua, um `maxWaitMs` garante um save pelo menos a
 *   cada ~5 s, mesmo com atualizações frequentes;
 * - ao pausar/parar, o último estado é salvo após o debounce;
 * - `flush()` envia imediatamente e é aguardado antes de trocar de episódio ou
 *   rota (o `App` aguarda o flush antes de desmontar a tela Watch);
 * - `pagehide`/`visibilitychange`/unmount disparam `flush()` com `keepalive`
 *   para não perder o progresso em reload, fechamento de aba ou troca de app na
 *   WebView;
 * - os envios são serializados: um flush concorrente aguarda o envio em voo e
 *   depois persiste a atualização mais nova.
 */
export function useDebouncedProgress(
  options: UseDebouncedProgressOptions = {},
): DebouncedProgressController {
  const {
    debounceMs = DEFAULT_PROGRESS_DEBOUNCE_MS,
    maxWaitMs = DEFAULT_PROGRESS_MAX_WAIT_MS,
    onSaved,
    onError,
  } = options;

  const [isSaving, setIsSaving] = useState(false);
  const [lastSaved, setLastSaved] = useState<WatchProgress | null>(null);
  const [error, setError] = useState<string | null>(null);

  const pendingRef = useRef<ProgressDraft | null>(null);
  const timerRef = useRef<number | null>(null);
  const firstQueuedAtRef = useRef<number | null>(null);
  const inFlightRef = useRef<Promise<void> | null>(null);
  const mountedRef = useRef(true);
  const callbacksRef = useRef({ onSaved, onError });

  useEffect(() => {
    callbacksRef.current = { onSaved, onError };
  }, [onSaved, onError]);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const clearTimer = useCallback(() => {
    if (timerRef.current !== null) {
      window.clearTimeout(timerRef.current);
      timerRef.current = null;
    }
  }, []);

  const flush = useCallback(async (): Promise<void> => {
    clearTimer();

    // Serializa com qualquer envio em andamento para não sobrescrever no
    // servidor um progresso mais novo com um mais antigo.
    while (inFlightRef.current) {
      try {
        await inFlightRef.current;
      } catch {
        // A tarefa em voo já trata e registra o próprio erro.
      }
    }

    const payload = pendingRef.current;
    if (!payload) {
      return;
    }

    pendingRef.current = null;
    firstQueuedAtRef.current = null;

    if (mountedRef.current) {
      setIsSaving(true);
      setError(null);
    }

    const task = (async () => {
      try {
        const saved = await saveProgress(payload, { keepalive: true });
        if (mountedRef.current) {
          setLastSaved(saved);
        }
        callbacksRef.current.onSaved?.(saved);
      } catch (caught) {
        // Se nenhuma atualização mais nova chegou, mantém o payload pendente
        // para uma próxima tentativa (próximo update, flush ou pagehide).
        if (!pendingRef.current) {
          pendingRef.current = payload;
        }
        const message =
          caught instanceof Error && caught.message.trim()
            ? caught.message
            : "Não foi possível salvar o progresso.";
        if (mountedRef.current) {
          setError(message);
        }
        callbacksRef.current.onError?.(message);
      } finally {
        inFlightRef.current = null;
        if (mountedRef.current) {
          setIsSaving(false);
        }
      }
    })();

    inFlightRef.current = task;
    await task;
  }, [clearTimer]);

  const queueProgress = useCallback(
    (payload: ProgressDraft) => {
      pendingRef.current = payload;

      const now = Date.now();
      if (firstQueuedAtRef.current === null) {
        firstQueuedAtRef.current = now;
      }

      const elapsed = now - firstQueuedAtRef.current;
      const untilMaxWait = maxWaitMs - elapsed;
      const delay = Math.max(0, Math.min(debounceMs, untilMaxWait));

      clearTimer();

      if (delay === 0) {
        void flush();
        return;
      }

      timerRef.current = window.setTimeout(() => {
        timerRef.current = null;
        void flush();
      }, delay);
    },
    [clearTimer, debounceMs, flush, maxWaitMs],
  );

  // Flush em reload/fechamento (keepalive) e ao desmontar a tela.
  useEffect(() => {
    const handlePageHide = () => {
      if (pendingRef.current) {
        void flush();
      }
    };
    const handleVisibilityChange = () => {
      if (document.visibilityState === "hidden" && pendingRef.current) {
        void flush();
      }
    };

    window.addEventListener("pagehide", handlePageHide);
    document.addEventListener("visibilitychange", handleVisibilityChange);

    return () => {
      window.removeEventListener("pagehide", handlePageHide);
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      clearTimer();
      if (pendingRef.current) {
        void flush();
      }
    };
  }, [clearTimer, flush]);

  return { queueProgress, flush, isSaving, lastSaved, error };
}
