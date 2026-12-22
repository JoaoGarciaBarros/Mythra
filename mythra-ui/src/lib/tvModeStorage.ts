const TV_MODE_STORAGE_KEY = "mythra-tv-mode";

interface NativeBridgeWindow extends Window {
  MythraNative?: {
    isTv?: () => boolean;
  };
}

export function detectNativeTv(): boolean {
  if (typeof window === "undefined") {
    return false;
  }
  try {
    const bridge = (window as NativeBridgeWindow).MythraNative;
    return Boolean(bridge && typeof bridge.isTv === "function" && bridge.isTv());
  } catch {
    return false;
  }
}

export function readTvModeOverride(): boolean | null {
  if (typeof window === "undefined") {
    return null;
  }
  try {
    const raw = window.localStorage.getItem(TV_MODE_STORAGE_KEY);
    if (raw === "1" || raw === "true") {
      return true;
    }
    if (raw === "0" || raw === "false") {
      return false;
    }
  } catch {
    // localStorage indisponível: mantém detecção automática.
  }
  return null;
}

export function writeTvModeOverride(enabled: boolean | null): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    if (enabled === null) {
      window.localStorage.removeItem(TV_MODE_STORAGE_KEY);
    } else {
      window.localStorage.setItem(TV_MODE_STORAGE_KEY, enabled ? "1" : "0");
    }
  } catch {
    // localStorage indisponível: a preferência vale apenas nesta sessão.
  }
}

/** Estado efetivo do Modo TV fora de componentes React (ex.: headers da API). */
export function isTvModeActive(): boolean {
  const override = readTvModeOverride();
  if (override !== null) {
    return override;
  }
  if (typeof document !== "undefined") {
    if (
      document.documentElement.classList.contains("tv-mode") ||
      document.body.classList.contains("tv-mode")
    ) {
      return true;
    }
  }
  return detectNativeTv();
}
