/**
 * Converte SRT para WebVTT (formato aceito por `<track>`), trocando a vírgula
 * decimal dos timestamps por ponto e garantindo o cabeçalho `WEBVTT`.
 *
 * Um arquivo que já começa com `WEBVTT` é devolvido sem alterações.
 */
export function srtToVtt(input: string): string {
  const normalized = input.replace(/^\uFEFF/, "").replace(/\r\n?/g, "\n");
  if (normalized.trimStart().startsWith("WEBVTT")) {
    return normalized;
  }

  const withVttTimestamps = normalized.replace(
    /(\d{1,2}):(\d{2}):(\d{2})[,.](\d{1,3})/g,
    (_match, hours: string, minutes: string, seconds: string, millis: string) =>
      `${hours.padStart(2, "0")}:${minutes}:${seconds}.${millis.padEnd(3, "0")}`,
  );

  return `WEBVTT\n\n${withVttTimestamps.trimStart()}`;
}

const PREFERRED_SUBTITLE_LANGUAGE_KEY = "mythra:preferred-subtitle-lang";

/** Código do último idioma de legenda escolhido (`off` = desativada). */
export function readPreferredSubtitleLanguage(): string | null {
  try {
    const stored = window.localStorage.getItem(PREFERRED_SUBTITLE_LANGUAGE_KEY)?.trim();
    return stored || null;
  } catch {
    return null;
  }
}

export function rememberPreferredSubtitleLanguage(lang: string): void {
  const normalized = lang.trim();
  if (!normalized) {
    return;
  }
  try {
    window.localStorage.setItem(PREFERRED_SUBTITLE_LANGUAGE_KEY, normalized);
  } catch {
    // localStorage indisponível: a preferência vale apenas nesta sessão.
  }
}

export function subtitleLanguageLabel(lang: string): string {
  switch (lang) {
    case "pt-BR":
      return "Português (BR)";
    case "en":
      return "Inglês";
    case "es":
      return "Espanhol";
    case "ja":
      return "Japonês";
    case "fr":
      return "Francês";
    case "de":
      return "Alemão";
    case "it":
      return "Italiano";
    case "ru":
      return "Russo";
    case "ar":
      return "Árabe";
    case "zh":
      return "Chinês";
    case "ko":
      return "Coreano";
    default:
      return lang.trim() ? lang.trim().toUpperCase() : "Idioma";
  }
}

export function subtitleLanguagePriority(lang: string): number {
  switch (lang) {
    case "pt-BR":
      return 0;
    case "en":
      return 1;
    case "es":
      return 2;
    default:
      return 3;
  }
}
