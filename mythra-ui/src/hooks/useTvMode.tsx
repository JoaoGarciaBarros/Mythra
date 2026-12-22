import { createContext, useCallback, useContext, useEffect, useMemo, useState } from "react";
import type { ReactNode } from "react";

import {
  detectNativeTv,
  readTvModeOverride,
  writeTvModeOverride,
} from "../lib/tvModeStorage";

export interface TvModeContextValue {
  /** Modo TV efetivo (override manual ou detecção automática). */
  tvMode: boolean;
  /** `true` quando a bridge nativa Android reportou Android TV. */
  nativeTv: boolean;
  /** Preferência manual salva em `mythra-tv-mode`, ou `null` para automático. */
  manualOverride: boolean | null;
  setTvMode: (enabled: boolean) => void;
  toggleTvMode: () => void;
  resetTvMode: () => void;
}

const DEFAULT_VALUE: TvModeContextValue = {
  tvMode: false,
  nativeTv: false,
  manualOverride: null,
  setTvMode: () => undefined,
  toggleTvMode: () => undefined,
  resetTvMode: () => undefined,
};

const TvModeContext = createContext<TvModeContextValue>(DEFAULT_VALUE);

export function TvModeProvider({ children }: { children: ReactNode }) {
  const [nativeTv, setNativeTv] = useState(false);
  const [manualOverride, setManualOverride] = useState<boolean | null>(() =>
    readTvModeOverride(),
  );

  useEffect(() => {
    let cancelled = false;
    const detect = () => {
      const detected = detectNativeTv();
      if (!cancelled) {
        setNativeTv(detected);
      }
    };
    detect();
    // A bridge Android pode ser injetada alguns ms após o primeiro script.
    const timers = [250, 900, 2200].map((delay) =>
      window.setTimeout(detect, delay),
    );
    window.addEventListener("focus", detect);
    return () => {
      cancelled = true;
      for (const timer of timers) {
        window.clearTimeout(timer);
      }
      window.removeEventListener("focus", detect);
    };
  }, []);

  const tvMode = manualOverride !== null ? manualOverride : nativeTv;

  useEffect(() => {
    const root = document.documentElement;
    root.classList.toggle("tv-mode", tvMode);
    document.body.classList.toggle("tv-mode", tvMode);
    return () => {
      root.classList.remove("tv-mode");
      document.body.classList.remove("tv-mode");
    };
  }, [tvMode]);

  const setTvMode = useCallback((enabled: boolean) => {
    setManualOverride(enabled);
    writeTvModeOverride(enabled);
  }, []);

  const toggleTvMode = useCallback(() => {
    const next = !tvMode;
    setManualOverride(next);
    writeTvModeOverride(next);
  }, [tvMode]);

  const resetTvMode = useCallback(() => {
    setManualOverride(null);
    writeTvModeOverride(null);
  }, []);

  const value = useMemo<TvModeContextValue>(
    () => ({
      tvMode,
      nativeTv,
      manualOverride,
      setTvMode,
      toggleTvMode,
      resetTvMode,
    }),
    [tvMode, nativeTv, manualOverride, setTvMode, toggleTvMode, resetTvMode],
  );

  return <TvModeContext.Provider value={value}>{children}</TvModeContext.Provider>;
}

export function useTvMode(): TvModeContextValue {
  return useContext(TvModeContext);
}
