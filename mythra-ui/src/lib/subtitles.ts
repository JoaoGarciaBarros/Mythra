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
