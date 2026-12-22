const DEFAULT_PROVIDER_STORAGE_KEY = "mythra-default-provider";

export function readDefaultProvider(): string {
  if (typeof window === "undefined") {
    return "";
  }
  try {
    return (window.localStorage.getItem(DEFAULT_PROVIDER_STORAGE_KEY) ?? "").trim();
  } catch {
    return "";
  }
}

export function writeDefaultProvider(providerId: string): void {
  if (typeof window === "undefined") {
    return;
  }
  try {
    const trimmed = providerId.trim();
    if (trimmed) {
      window.localStorage.setItem(DEFAULT_PROVIDER_STORAGE_KEY, trimmed);
    } else {
      window.localStorage.removeItem(DEFAULT_PROVIDER_STORAGE_KEY);
    }
  } catch {
    // localStorage indisponível: o backend ainda persiste o valor.
  }
}
