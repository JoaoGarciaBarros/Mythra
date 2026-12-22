import type {
  MirrorDiagnostic,
  ProviderInfo,
  SourceCandidate,
  StreamSource,
} from "../types/mythra";

/** `true` quando id/nome/rótulo menciona Torrentio (case-insensitive). */
export function isTorrentioLabel(value: string | null | undefined): boolean {
  return Boolean(value && value.toLowerCase().includes("torrentio"));
}

interface TorrentioLikeFields {
  id?: string | null;
  name?: string | null;
  label?: string | null;
  providerId?: string | null;
  provider_id?: string | null;
  provider_name?: string | null;
  pluginId?: string | null;
  pluginName?: string | null;
  mirror_id?: string | null;
  mirror_name?: string | null;
}

export function isTorrentioProviderLike(value: TorrentioLikeFields): boolean {
  return [
    value.id,
    value.name,
    value.label,
    value.providerId,
    value.provider_id,
    value.provider_name,
    value.pluginId,
    value.pluginName,
    value.mirror_id,
    value.mirror_name,
  ].some((field) => isTorrentioLabel(field));
}

/** Remove provedores Torrentio de listas de catálogo/seleção no Modo TV. */
export function filterTvCatalogProviders(
  providers: ProviderInfo[],
  tvMode: boolean,
): ProviderInfo[] {
  if (!tvMode) {
    return providers;
  }
  return providers.filter(
    (provider) => !isTorrentioLabel(provider.id) && !isTorrentioLabel(provider.name),
  );
}

/** Remove opções de espelho/provedor Torrentio no Modo TV. */
export function filterTvMirrorOptions<T extends TorrentioLikeFields>(
  options: T[],
  tvMode: boolean,
): T[] {
  if (!tvMode) {
    return options;
  }
  return options.filter((option) => !isTorrentioProviderLike(option));
}

/** Remove candidatos de fonte Torrentio no Modo TV. */
export function filterTvSources(
  sources: SourceCandidate[],
  tvMode: boolean,
): SourceCandidate[] {
  if (!tvMode) {
    return sources;
  }
  return sources.filter((source) => !isTorrentioProviderLike(source));
}

/** Remove diagnósticos relacionados ao Torrentio no Modo TV. */
export function filterTvDiagnostics(
  diagnostics: MirrorDiagnostic[],
  tvMode: boolean,
): MirrorDiagnostic[] {
  if (!tvMode) {
    return diagnostics;
  }
  return diagnostics.filter(
    (diagnostic) =>
      !isTorrentioLabel(diagnostic.mirror_id) &&
      !isTorrentioLabel(diagnostic.mirror_name) &&
      !isTorrentioLabel(diagnostic.plugin_id) &&
      !isTorrentioLabel(diagnostic.plugin_name),
  );
}

/** Streams magnet/torrent nunca são oferecidos no Modo TV. */
export function isTorrentOrMagnetStream(
  stream: Pick<StreamSource, "url" | "kind" | "quality">,
): boolean {
  const url = (stream.url ?? "").trim().toLowerCase();
  const quality = (stream.quality ?? "").toLowerCase();
  return (
    stream.kind === "magnet" ||
    url.startsWith("magnet:") ||
    url.endsWith(".torrent") ||
    url.includes(".torrent?") ||
    quality.includes("torrent")
  );
}

export function filterTvStreams(streams: StreamSource[], tvMode: boolean): StreamSource[] {
  if (!tvMode) {
    return streams;
  }
  return streams.filter((stream) => !isTorrentOrMagnetStream(stream));
}
