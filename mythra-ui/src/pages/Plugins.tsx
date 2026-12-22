import { useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import {
  Activity,
  CheckCircle2,
  CircleAlert,
  Database,
  FileText,
  Film,
  FolderOpen,
  Link2,
  LoaderCircle,
  Lock,
  Plus,
  Puzzle,
  RefreshCw,
  RotateCcw,
  Trash2,
  TriangleAlert,
  X,
} from "lucide-react";
import type { LucideIcon } from "lucide-react";

import {
  addPluginMirror,
  deletePlugin,
  deletePluginMirror,
  diagnosePlugin,
  getPlugins,
  getProviders,
  getSettings,
  installPlugin,
  restoreDefaultMirrors,
  testTmdbConnection,
  togglePlugin,
  updatePluginMirror,
  updateSettings,
  validateAllPluginMirrors,
  validatePluginMirror,
} from "../api/client";
import { MythraMonogram } from "../components/MythraLogo";
import StatusPanel from "../components/StatusPanel";
import TvVirtualKeyboardOverlay from "../components/TvVirtualKeyboardOverlay";
import { NICHE_PLUGIN_CATALOG } from "../data/pluginCatalog";
import type { NicheCatalogItem } from "../data/pluginCatalog";
import { useTvMode } from "../hooks/useTvMode";
import { cn } from "../lib/cn";
import { readDefaultProvider, writeDefaultProvider } from "../lib/defaultProvider";
import { errorMessage } from "../lib/format";
import { flattenProviders } from "../lib/homePreload";
import { isDesktopTauriRuntime, pickDownloadFolder } from "../lib/tauriBridge";
import { isTorrentioLabel } from "../lib/tvProviderFilter";
import type {
  InstalledPluginInfo,
  MediaType,
  MirrorConfig,
  MirrorValidationReport,
  PluginCapability,
  PluginDiagnosis,
  ProviderInfo,
  SettingsResponse,
  ValidationStatus,
} from "../types/mythra";

type LoadState = "loading" | "ready" | "error";
type InstallMode = "json" | "url";

interface Feedback {
  tone: "success" | "error";
  message: string;
}

interface NativeProvider {
  id: string;
  name: string;
  description: string;
  capabilities: PluginCapability[];
}

const NATIVE_PROVIDERS: NativeProvider[] = [
  {
    id: "tmdb",
    name: "TMDB (The Movie Database)",
    description:
 "Catálogo oficial de filmes e séries com tmdb_id/imdb_id, títulos alternativos, nota, temporadas e episódios reais. Ativado ao configurar a TMDB API Key/Bearer Token; nunca fornece streams direto.",
    capabilities: ["metadata"],
  },
  {
    id: "cinemeta",
    name: "Cinemeta",
    description:
 "Fallback automático de metadados públicos de filmes e séries (IMDb) quando a TMDB API Key não está configurada.",
    capabilities: ["metadata"],
  },

  {
    id: "anilist",
    name: "AniList",
    description: "Metadados GraphQL de animes (AniList).",
    capabilities: ["metadata"],
  },
];

const VALIDATION_STATUS_LABEL: Record<ValidationStatus, string> = {
  validated: "validado",
  pending: "a validar",
  failed: "falhou",
};

const VALIDATION_STATUS_CLASS: Record<ValidationStatus, string> = {
  validated: "border-white bg-white text-black",
  pending: "border-white/60 bg-[#181818] text-white/70",
  failed: "border-white/80 bg-[#121212] text-white/85",
};

const MIRROR_FORM_MEDIA_TYPES: { value: MediaType; label: string }[] = [
  { value: "movie", label: "Filme" },
  { value: "series", label: "Série" },
  { value: "anime", label: "Anime" },
];

function parseMirrorHeadersInput(raw: string): Record<string, string> {
  const headers: Record<string, string> = {};
  for (const line of raw.split(/\r?\n|;/)) {
    const trimmed = line.trim();
    if (!trimmed) {
      continue;
    }
    const separator = trimmed.indexOf(":");
    if (separator <= 0) {
      continue;
    }
    const name = trimmed.slice(0, separator).trim();
    const value = trimmed.slice(separator + 1).trim();
    if (name && value) {
      headers[name] = value;
    }
  }
  return headers;
}

const CAPABILITY_META: Record<
  PluginCapability,
  { label: string; icon: LucideIcon; className: string }
> = {
  metadata: {
    label: "Metadados",
    icon: Database,
    className: "border-white/80 bg-[#222222] text-white",
  },
  video: {
    label: "Vídeo",
    icon: Film,
    className: "border-white/80 bg-[#222222] text-white",
  },
};

const CAPABILITY_ORDER: PluginCapability[] = ["video", "metadata"];

const SAMPLE_MANIFEST = `{
 "id": "sample-tvmaze",
 "name": "TVMaze (Exemplo)",
 "version": "1.0.0",
 "author": "Mythra",
 "description": "Plugin de exemplo somente de metadados que consulta a API pública do TVMaze via JSONPath.",
 "capabilities": [
 "metadata"
  ],
 "default_media_type": "series",
 "media_types": [
 "series"
  ],
 "base_url": "https://api.tvmaze.com",
 "default_headers": {
 "Accept": "application/json"
  },
 "endpoints": {
 "search": {
 "url_template": "https://api.tvmaze.com/search/shows?q={query}",
 "method": "GET",
 "extractor": {
 "type": "json_path",
 "root_path": "",
 "fields": {
 "id": "show.id",
 "title": "show.name",
 "synopsis": "show.summary",
 "poster_url": "show.image.medium"
        }
      }
    },
 "details": {
 "url_template": "https://api.tvmaze.com/shows/{id}",
 "method": "GET",
 "extractor": {
 "type": "json_path",
 "root_path": "",
 "fields": {
 "id": "id",
 "title": "name",
 "synopsis": "summary",
 "poster_url": "image.medium"
        }
      }
    }
  }
}`;

function sortPlugins(plugins: InstalledPluginInfo[]): InstalledPluginInfo[] {
  return [...plugins].sort((left, right) => left.id.localeCompare(right.id));
}

function catalogPluginId(item: NicheCatalogItem): string {
  const manifest = item.manifest as { id?: unknown } | null;
  if (manifest && typeof manifest.id === "string" && manifest.id.trim()) {
    return manifest.id.trim();
  }
  return item.key;
}

function sortedCapabilities(capabilities: PluginCapability[]): PluginCapability[] {
  return [...capabilities].sort(
    (left, right) => CAPABILITY_ORDER.indexOf(left) - CAPABILITY_ORDER.indexOf(right),
  );
}

/* ------------------------------------------------------------------------- */
/* Componentes internos                                                      */
/* ------------------------------------------------------------------------- */

function CapabilityBadges({ capabilities }: { capabilities: PluginCapability[] }) {
  return (
    <div className="flex flex-wrap items-center gap-1.5" aria-label="Capacidades">
      {sortedCapabilities(capabilities).map((capability) => {
        const meta = CAPABILITY_META[capability] ?? CAPABILITY_META.metadata;
        const Icon = meta.icon;
        return (
          <span
            key={capability}
            className={cn(
 "inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider",
              meta.className,
            )}
          >
            <Icon size={12} aria-hidden="true" />
            {meta.label}
          </span>
        );
      })}
    </div>
  );
}

function FeedbackBanner({
  feedback,
  onDismiss,
}: {
  feedback: Feedback;
  onDismiss: () => void;
}) {
  const success = feedback.tone === "success";
  const Icon = success ? CheckCircle2 : CircleAlert;
  return (
    <div
      role={success ? "status" : "alert"}
      aria-live="polite"
      className={cn(
 "flex items-start gap-3 rounded-2xl border px-4 py-3 text-sm shadow-card",
        success
          ? "border-white/80 bg-[#202020] text-white"
          : "border-white/80 bg-[#202020] text-white",
      )}
    >
      <Icon
        size={18}
        className={cn("mt-0.5 shrink-0", success ? "text-white" : "text-white")}
        aria-hidden="true"
      />
      <p className="min-w-0 flex-1 leading-relaxed">{feedback.message}</p>
      <button
        type="button"
        onClick={onDismiss}
        aria-label="Fechar aviso"
        className="touch-target flex h-11 w-11 shrink-0 items-center justify-center rounded-full text-current opacity-70 transition hover:bg-[#202020] hover:opacity-100"
      >
        <X size={15} aria-hidden="true" />
      </button>
    </div>
  );
}

function ToggleSwitch({
  checked,
  onChange,
  disabled,
  label,
}: {
  checked: boolean;
  onChange: () => void;
  disabled?: boolean;
  label: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      title={label}
      disabled={disabled}
      onClick={onChange}
      className="touch-target relative inline-flex h-11 w-12 shrink-0 items-center justify-center rounded-full transition focus-visible:outline-offset-2 disabled:cursor-not-allowed disabled:opacity-60"
    >
      <span
        className={cn(
 "relative inline-flex h-6 w-11 items-center rounded border border-white/80 transition",
          checked ? "bg-white" : "bg-[#1A1A1A]",
        )}
        aria-hidden="true"
      >
        <span
          className={cn(
 "inline-block h-4 w-4 rounded-full shadow-sm transition-transform duration-200",
            checked ? "translate-x-[1.375rem] bg-black" : "translate-x-1 bg-white",
          )}
        />
      </span>
    </button>
  );
}

interface InstallPluginModalProps {
  onClose: () => void;
  onInstalled: (plugin: InstalledPluginInfo) => void;
}

function InstallPluginModal({ onClose, onInstalled }: InstallPluginModalProps) {
  const [mode, setMode] = useState<InstallMode>("json");
  const [jsonText, setJsonText] = useState("");
  const [url, setUrl] = useState("");
  const [submitting, setSubmitting] = useState(false);
  const [catalogPending, setCatalogPending] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const urlInputRef = useRef<HTMLInputElement>(null);
  const busy = submitting || catalogPending !== null;

  useEffect(() => {
    if (mode === "json") {
      textareaRef.current?.focus();
    } else {
      urlInputRef.current?.focus();
    }
  }, [mode]);

  // Bloqueia o scroll da página e fecha com Escape enquanto o modal está aberto.
  useEffect(() => {
    const previousOverflow = document.body.style.overflow;
    document.body.style.overflow = "hidden";

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !busy) {
        onClose();
      }
    };
    window.addEventListener("keydown", handleKeyDown);

    return () => {
      document.body.style.overflow = previousOverflow;
      window.removeEventListener("keydown", handleKeyDown);
    };
  }, [onClose, busy]);

  const handleModeChange = (nextMode: InstallMode) => {
    if (busy || nextMode === mode) {
      return;
    }
    setMode(nextMode);
    setError(null);
  };

  const handleCatalogInstall = async (item: NicheCatalogItem) => {
    if (busy) {
      return;
    }
    setError(null);
    setCatalogPending(item.key);
    try {
      const info = await installPlugin({ manifest: item.manifest });
      onInstalled(info);
    } catch (installError) {
      setError(
        errorMessage(installError, `Não foi possível instalar "${item.label}" do catálogo.`),
      );
      setCatalogPending(null);
    }
  };

  const handleSubmit = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (busy) {
      return;
    }
    setError(null);

    if (mode === "json") {
      const raw = jsonText.trim();
      if (!raw) {
        setError("Cole o JSON do manifesto para instalar a extensão.");
        return;
      }

      let parsed: unknown;
      try {
        parsed = JSON.parse(raw) as unknown;
      } catch (parseError) {
        setError(
          `JSON inválido: ${
            parseError instanceof Error ? parseError.message : "verifique a sintaxe do manifesto."
          }`,
        );
        return;
      }

      if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
        setError("O manifesto deve ser um objeto JSON — algo como { \"id\": \"meu-plugin\", ... }.");
        return;
      }

      setSubmitting(true);
      try {
        const info = await installPlugin({ manifest: parsed });
        onInstalled(info);
      } catch (installError) {
        setError(errorMessage(installError, "Não foi possível instalar a extensão."));
        setSubmitting(false);
      }
      return;
    }

    const trimmedUrl = url.trim();
    if (!trimmedUrl) {
      setError("Informe a URL de um manifesto .json.");
      return;
    }
    try {
      const parsedUrl = new URL(trimmedUrl);
      if (parsedUrl.protocol !== "http:" && parsedUrl.protocol !== "https:") {
        setError("A URL deve começar com http:// ou https://.");
        return;
      }
    } catch {
      setError("URL inválida. Exemplo: https://exemplo.com/plugin.json");
      return;
    }

    setSubmitting(true);
    try {
      const info = await installPlugin({ url: trimmedUrl });
      onInstalled(info);
    } catch (installError) {
      setError(
        errorMessage(installError, "Não foi possível instalar a extensão a partir da URL."),
      );
      setSubmitting(false);
    }
  };

  return (
    <div
      className="modal-safe modal-viewport fixed inset-x-0 top-0 z-[80] flex items-end justify-center bg-black/95 sm:items-center sm:p-4"
      role="presentation"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget && !busy) {
          onClose();
        }
      }}
    >
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="install-plugin-title"
        className="flex max-h-[calc(var(--app-height,100dvh)-var(--safe-top)-var(--safe-bottom))] w-full max-w-2xl animate-fade-in flex-col overflow-hidden rounded-t-2xl border border-white/25 bg-[#141414] shadow-card sm:max-h-[92dvh] sm:rounded-2xl"
      >
        <div className="flex items-start justify-between gap-3 border-b border-white/40 px-4 py-4 sm:px-6">
          <div className="flex min-w-0 items-center gap-3">
            <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded bg-white text-black shadow-glow-sm">
              <MythraMonogram className="h-6 w-6" />
            </span>
            <div className="min-w-0">
              <h2 id="install-plugin-title" className="text-lg font-bold text-white">
                Instalar extensão
              </h2>
              <p className="mt-0.5 text-xs leading-relaxed text-white/65 sm:text-sm">
                Adicione um provedor declarativo sem recompilar o Mythra.
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={onClose}
            disabled={busy}
            aria-label="Fechar"
            data-tv-overlay-close="true"
            className="icon-button shrink-0 disabled:cursor-not-allowed"
          >
            <X size={17} aria-hidden="true" />
          </button>
        </div>

        <form onSubmit={handleSubmit} className="flex min-h-0 flex-1 flex-col">
          <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-4 py-4 sm:px-6 sm:py-5">
            {/* Catálogo rápido: 3 extensões oficiais por nicho em 1 clique */}
            <div className="space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <p className="text-xs font-semibold text-white/75">
                  Catálogo rápido por nicho
                </p>
                <span className="text-[10px] font-semibold uppercase tracking-wider text-white/40">
                  Instalação em 1 clique
                </span>
              </div>
              <div className="grid gap-2 sm:grid-cols-2">
                {NICHE_PLUGIN_CATALOG.map((item) => {
                  const pending = catalogPending === item.key;
                  return (
                    <button
                      key={item.key}
                      type="button"
                      onClick={() => {
                        void handleCatalogInstall(item);
                      }}
                      disabled={busy}
                      aria-label={`Instalar extensão ${item.label}`}
                      className="flex min-h-11 items-start justify-between gap-3 rounded-full border border-white/80 bg-[#151515] px-3 py-2.5 text-left transition hover:border-white hover:bg-[#222222] disabled:cursor-not-allowed disabled:opacity-50"
                    >
                      <span className="min-w-0">
                        <span className="block text-xs font-semibold text-white">
                          {item.label}
                        </span>
                        <span className="mt-0.5 block text-[10px] leading-relaxed text-white/50">
                          {item.summary}
                        </span>
                      </span>
                      {pending ? (
                        <LoaderCircle
                          size={15}
                          className="mt-0.5 shrink-0 animate-spin text-white"
                          aria-hidden="true"
                        />
                      ) : (
                        <Plus
                          size={15}
                          className="mt-0.5 shrink-0 text-white/70"
                          aria-hidden="true"
                        />
                      )}
                    </button>
                  );
                })}
              </div>
              <p className="text-[11px] leading-relaxed text-white/45">
                Pacotes oficiais com fallback automático entre espelhos. Para personalizar um
                manifesto, use as abas abaixo.
              </p>
            </div>

            <div
              role="tablist"
              aria-label="Forma de instalação"
              className="grid grid-cols-2 gap-1 rounded border border-white/80 bg-[#0D0D0D] p-1"
            >
              <button
                type="button"
                role="tab"
                aria-selected={mode === "json"}
                onClick={() => handleModeChange("json")}
                disabled={busy}
                className={cn(
 "inline-flex min-h-11 items-center justify-center gap-2 rounded-full px-2 py-2 text-sm font-semibold transition disabled:cursor-not-allowed disabled:opacity-50",
                  mode === "json"
                    ? "bg-white text-black shadow-sm ring-1 ring-inset ring-white"
                    : "text-white/65 hover:text-white",
                )}
              >
                <FileText size={16} aria-hidden="true" />
                Colar JSON
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={mode === "url"}
                onClick={() => handleModeChange("url")}
                disabled={busy}
                className={cn(
 "inline-flex min-h-11 items-center justify-center gap-2 rounded-full px-2 py-2 text-sm font-semibold transition disabled:cursor-not-allowed disabled:opacity-50",
                  mode === "url"
                    ? "bg-white text-black shadow-sm ring-1 ring-inset ring-white"
                    : "text-white/65 hover:text-white",
                )}
              >
                <Link2 size={16} aria-hidden="true" />
                URL remota
              </button>
            </div>

            {mode === "json" ? (
              <div className="space-y-2.5">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <label htmlFor="plugin-manifest-json" className="text-xs font-semibold text-white/75">
                    Manifesto JSON
                  </label>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => {
                        setJsonText(SAMPLE_MANIFEST);
                        setError(null);
                      }}
                      disabled={busy}
                      className="inline-flex min-h-11 items-center gap-1.5 rounded-full border border-white/80 bg-[#151515] px-3 text-[11px] font-semibold text-white transition hover:border-white hover:bg-[#222222] disabled:opacity-50"
                    >
                      Usar exemplo (TVMaze)
                    </button>
                    <button
                      type="button"
                      onClick={() => {
                        setJsonText("");
                        setError(null);
                      }}
                      disabled={busy || jsonText.length === 0}
                      className="inline-flex min-h-11 items-center rounded-full border border-white/80 bg-[#151515] px-3 text-[11px] font-semibold text-white/75 transition hover:bg-[#1E1E1E] disabled:opacity-40"
                    >
                      Limpar
                    </button>
                  </div>
                </div>
                <textarea
                  id="plugin-manifest-json"
                  ref={textareaRef}
                  value={jsonText}
                  onChange={(event) => setJsonText(event.target.value)}
                  disabled={busy}
                  spellCheck={false}
                  autoCapitalize="off"
                  autoCorrect="off"
                  rows={15}
                  placeholder={'{\n "id": "meu-plugin",\n "name": "Meu Plugin",\n  ...\n}'}
                  className="block min-h-[16rem] w-full resize-y rounded border border-white/25 bg-[#1A1A1A] p-3.5 font-mono text-xs leading-relaxed text-white/85 outline-none transition placeholder:text-white/35 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60"
                />
                <p className="text-[11px] leading-relaxed text-white/50">
                  O <code className="font-mono text-white/65">id</code> deve ser único, minúsculo
                  (letras, números, <code className="font-mono text-white/65">-</code> e{" "}
                  <code className="font-mono text-white/65">_</code>) e diferente dos provedores
                  nativos. O servidor valida o schema antes de salvar em{" "}
                  <code className="font-mono text-white/65">./plugins/&lt;id&gt;.json</code>.
                </p>
              </div>
            ) : (
              <div className="space-y-2.5">
                <label htmlFor="plugin-manifest-url" className="block text-xs font-semibold text-white/75">
                  URL do manifesto (.json)
                </label>
                <div className="relative">
                  <Link2
                    size={17}
                    className="pointer-events-none absolute left-3.5 top-1/2 -translate-y-1/2 text-white/50"
                    aria-hidden="true"
                  />
                  <input
                    id="plugin-manifest-url"
                    ref={urlInputRef}
                    type="url"
                    inputMode="url"
                    value={url}
                    onChange={(event) => setUrl(event.target.value)}
                    disabled={busy}
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="https://exemplo.com/plugin.json"
                    className="h-12 w-full rounded border border-white/25 bg-[#1A1A1A] pl-11 pr-4 text-sm text-white outline-none transition placeholder:text-white/35 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60"
                  />
                </div>
                <p className="text-[11px] leading-relaxed text-white/50">
                  O backend baixa o arquivo diretamente (até 256 KiB), valida o schema e instala o
                  plugin já ativo. Informe apenas URLs <code className="font-mono text-white/65">http(s)</code>{" "}
                  de fontes confiáveis.
                </p>
              </div>
            )}

            {error && (
              <div
                role="alert"
                className="flex items-start gap-2.5 rounded border border-white/80 bg-[#202020] px-3.5 py-3 text-xs leading-relaxed text-white"
              >
                <TriangleAlert size={16} className="mt-0.5 shrink-0 text-white" aria-hidden="true" />
                <p className="min-w-0 flex-1 break-words">{error}</p>
              </div>
            )}
          </div>

          <div className="flex flex-col-reverse gap-2 border-t border-white/40 px-4 py-3.5 sm:flex-row sm:items-center sm:justify-between sm:px-6">
            <p className="text-[11px] text-white/50">
              A extensão entra no ar imediatamente em <code className="font-mono">/api/providers</code>.
            </p>
            <div className="flex items-center justify-end gap-2">
              <button
                type="button"
                onClick={onClose}
                disabled={busy}
                className="btn-secondary h-11 px-4 text-sm"
              >
                Cancelar
              </button>
              <button
                type="submit"
                disabled={busy}
                className="btn-primary h-11 px-4 text-sm"
              >
                {submitting ? (
                  <LoaderCircle size={16} className="animate-spin" aria-hidden="true" />
                ) : (
                  <Plus size={16} aria-hidden="true" />
                )}
                {submitting ? "Instalando…" : "Instalar extensão"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}

/* ------------------------------------------------------------------------- */
/* Página                                                                     */
/* ------------------------------------------------------------------------- */

/**
 * Gerenciamento de extensões (`#/plugins`).
 *
 * Lista os provedores nativos (somente metadados) e os plugins externos
 * instalados. Permite instalar por JSON ou URL remota, ativar/desativar em
 * runtime e remover com confirmação. Toda mutação reflete imediatamente no
 * `/api/providers` do backend.
 */
export default function Plugins() {
  const { tvMode, nativeTv, manualOverride, toggleTvMode, resetTvMode } = useTvMode();
  const [plugins, setPlugins] = useState<InstalledPluginInfo[]>([]);
  const [loadState, setLoadState] = useState<LoadState>("loading");
  const [loadError, setLoadError] = useState<string | null>(null);
  const [reloadToken, setReloadToken] = useState(0);
  const [pendingIds, setPendingIds] = useState<Set<string>>(new Set());
  const [bulkInstalling, setBulkInstalling] = useState(false);
  const [confirmingDeleteId, setConfirmingDeleteId] = useState<string | null>(null);
  const [feedback, setFeedback] = useState<Feedback | null>(null);
  const [installOpen, setInstallOpen] = useState(false);
  const [diagnosingId, setDiagnosingId] = useState<string | null>(null);
  const [diagnosticOpenId, setDiagnosticOpenId] = useState<string | null>(null);
  const [diagnosticQueries, setDiagnosticQueries] = useState<Record<string, string>>({});
  const [diagnosticResults, setDiagnosticResults] = useState<Record<string, PluginDiagnosis>>({});
  const [settings, setSettings] = useState<SettingsResponse | null>(null);
  const [settingsLoading, setSettingsLoading] = useState(true);
  const [settingsError, setSettingsError] = useState<string | null>(null);
  const [settingsReloadToken, setSettingsReloadToken] = useState(0);
  const [tmdbKey, setTmdbKey] = useState("");
    const [downloadsDir, setDownloadsDir] = useState("");
  const [settingsBusy, setSettingsBusy] = useState(false);
  const [defaultProvider, setDefaultProvider] = useState(() => readDefaultProvider());
  const [providerBusy, setProviderBusy] = useState(false);
  const [availableProviders, setAvailableProviders] = useState<ProviderInfo[]>([]);
  const [tmdbTest, setTmdbTest] = useState<{ ok: boolean; message: string } | null>(null);
  const [mirrorPendingKeys, setMirrorPendingKeys] = useState<Set<string>>(new Set());
  const [confirmingMirrorDeleteKey, setConfirmingMirrorDeleteKey] = useState<string | null>(null);
  const [restoringPluginIds, setRestoringPluginIds] = useState<Set<string>>(new Set());
  const [validatingPluginIds, setValidatingPluginIds] = useState<Set<string>>(new Set());
  const [disablingFailedPluginIds, setDisablingFailedPluginIds] = useState<Set<string>>(new Set());
  const [addingMirrorPluginId, setAddingMirrorPluginId] = useState<string | null>(null);
  const [newMirrorName, setNewMirrorName] = useState("");
  const [newMirrorUrl, setNewMirrorUrl] = useState("");
  const [newMirrorHeaders, setNewMirrorHeaders] = useState("");
  const [newMirrorMediaTypes, setNewMirrorMediaTypes] = useState<MediaType[]>([]);
  const [addMirrorBusy, setAddMirrorBusy] = useState(false);
  const [tvKeyboardTarget, setTvKeyboardTarget] = useState<"tmdb" | null>(null);
  const addMirrorFormRef = useRef<HTMLFormElement>(null);

  const closeTvKeyboard = () => {
    setTvKeyboardTarget(null);
    window.setTimeout(() => {
      const element = document.querySelector<HTMLElement>(
        "[data-tv-settings-input='tmdb']",
      );
      if (element) {
        try {
          element.focus({ preventScroll: true });
        } catch {
          element.focus();
        }
      }
    }, 30);
  };

  useEffect(() => {
    if (!addingMirrorPluginId) {
      return;
    }
    const timer = window.setTimeout(() => {
      addMirrorFormRef.current?.scrollIntoView({ block: "nearest", inline: "nearest" });
    }, 60);
    return () => window.clearTimeout(timer);
  }, [addingMirrorPluginId]);

  useEffect(() => {
    let cancelled = false;
    setLoadState("loading");
    setLoadError(null);

    getPlugins()
      .then((items) => {
        if (!cancelled) {
          setPlugins(sortPlugins(items));
          setLoadState("ready");
        }
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setLoadState("error");
          setLoadError(errorMessage(error, "Não foi possível carregar as extensões."));
        }
      });

    return () => {
      cancelled = true;
    };
  }, [reloadToken]);

  useEffect(() => {
    if (!feedback) {
      return;
    }
    const timer = window.setTimeout(() => setFeedback(null), 6000);
    return () => window.clearTimeout(timer);
  }, [feedback]);

  useEffect(() => {
    const controller = new AbortController();
    getProviders(controller.signal)
      .then((catalog) => {
        if (!controller.signal.aborted) {
          setAvailableProviders(flattenProviders(catalog));
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) {
          setAvailableProviders([]);
        }
      });
    return () => controller.abort();
  }, [reloadToken]);

  const defaultProviderOptions = useMemo(() => {
    const catalogProviders = availableProviders
      .filter((provider) => provider.capabilities.includes("catalog"))
      .filter(
        (provider) =>
          !(
            tvMode &&
            (isTorrentioLabel(provider.id) || isTorrentioLabel(provider.name))
          ),
      )
      .map((provider) => ({ id: provider.id, name: provider.name }));
    if (catalogProviders.length > 0) {
      return catalogProviders;
    }
    return NATIVE_PROVIDERS.filter((provider) => provider.capabilities.includes("metadata"))
      .filter(
        (provider) =>
          !(
            tvMode &&
            (isTorrentioLabel(provider.id) || isTorrentioLabel(provider.name))
          ),
      )
      .map((provider) => ({ id: provider.id, name: provider.name }));
  }, [availableProviders, tvMode]);
  const effectiveDefaultProvider =
    tvMode && isTorrentioLabel(defaultProvider) ? "" : defaultProvider;

  const handleSelectDefaultProvider = async (providerId: string) => {
    if (providerBusy || settingsBusy) {
      return;
    }
    if (tvMode && isTorrentioLabel(providerId)) {
      return;
    }
    if (tvMode && providerId === "" && isTorrentioLabel(defaultProvider)) {
      setFeedback({
        tone: "success",
        message:
          "Torrentio fica desativado no Modo TV; a preferência salva será mantida para o Desktop.",
      });
      return;
    }
    setProviderBusy(true);
    try {
      const updated = await updateSettings({ default_provider: providerId });
      setSettings(updated);
      const next = (updated.default_provider ?? providerId).trim();
      setDefaultProvider(next);
      writeDefaultProvider(next);
      setFeedback({
        tone: "success",
        message: next
          ? `Provedor padrão definido como ${
              defaultProviderOptions.find((provider) => provider.id === next)?.name ?? next
            }.`
          : "Provedor padrão definido como Todos (automático).",
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, "Não foi possível salvar o provedor padrão."),
      });
    } finally {
      setProviderBusy(false);
    }
  };

  useEffect(() => {
    let cancelled = false;
    setSettingsLoading(true);
    setSettingsError(null);
    getSettings()
      .then((data) => {
        if (!cancelled) {
          setSettings(data);
          setDownloadsDir(data.downloads_dir ?? "");
          const persistedProvider = (data.default_provider ?? "").trim();
          const localBefore = readDefaultProvider();
          if (tvMode && !persistedProvider && isTorrentioLabel(localBefore)) {
            // Backend devolveu fallback "Todos" no Modo TV: preserva a
            // preferência local (Torrentio) para quando voltar ao Desktop.
            setDefaultProvider(localBefore);
          } else {
            setDefaultProvider(persistedProvider);
            if (!(tvMode && isTorrentioLabel(persistedProvider))) {
              writeDefaultProvider(persistedProvider);
            }
          }
          setSettingsLoading(false);
        }
      })
      .catch((error: unknown) => {
        if (!cancelled) {
          setSettingsError(
            errorMessage(error, "Não foi possível carregar as configurações do catálogo."),
          );
          setSettingsLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [settingsReloadToken, tvMode]);

  const handleSaveTmdbKey = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (settingsBusy) {
      return;
    }
    const trimmed = tmdbKey.trim();
    if (!trimmed) {
      setFeedback({
        tone: "error",
        message: "Informe uma TMDB API Key (v3) ou Bearer Token (v4) para salvar.",
      });
      return;
    }
    setSettingsBusy(true);
    setTmdbTest(null);
    try {
      const updated = await updateSettings({ tmdb_api_key: trimmed });
      setSettings(updated);
      setTmdbKey("");
      setFeedback({
        tone: "success",
        message: "TMDB API Key salva no SQLite. O catálogo oficial de filmes e séries agora é o TMDB.",
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, "Não foi possível salvar a TMDB API Key."),
      });
    } finally {
      setSettingsBusy(false);
    }
  };

  const handleClearTmdbKey = async () => {
    if (settingsBusy) {
      return;
    }
    setSettingsBusy(true);
    setTmdbTest(null);
    try {
      const updated = await updateSettings({ clear_tmdb_api_key: true });
      setSettings(updated);
      setTmdbKey("");
      setFeedback({
        tone: "success",
        message:
 "Credencial TMDB removida. Sem chave, o Cinemeta é reativado automaticamente como catálogo de filmes e séries.",
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, "Não foi possível remover a TMDB API Key."),
      });
    } finally {
      setSettingsBusy(false);
    }
  };

  const handleSaveDownloadsDir = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    if (settingsBusy) {
      return;
    }
    setSettingsBusy(true);
    try {
      const updated = await updateSettings({ downloads_dir: downloadsDir.trim() });
      setSettings(updated);
      setDownloadsDir(updated.downloads_dir ?? "");
      setFeedback({
        tone: "success",
        message: "Pasta de downloads atualizada.",
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, "Não foi possível atualizar a pasta de downloads."),
      });
    } finally {
      setSettingsBusy(false);
    }
  };

  const handlePickDownloadsDir = async () => {
    if (settingsBusy) {
      return;
    }
    setSettingsBusy(true);
    try {
      const selected = await pickDownloadFolder();
      if (!selected) {
        return;
      }
      const updated = await updateSettings({ downloads_dir: selected });
      setSettings(updated);
      setDownloadsDir(updated.downloads_dir ?? selected);
      setFeedback({
        tone: "success",
        message: `Pasta de downloads atualizada para ${updated.downloads_dir ?? selected}.`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, "Não foi possível escolher a pasta de downloads."),
      });
    } finally {
      setSettingsBusy(false);
    }
  };

  const handleTestTmdb = async () => {
    if (settingsBusy) {
      return;
    }
    setSettingsBusy(true);
    setTmdbTest(null);
    try {
      const result = await testTmdbConnection(tmdbKey.trim() || undefined);
      setTmdbTest({ ok: result.ok, message: result.message });
    } catch (error) {
      setTmdbTest({
        ok: false,
        message: errorMessage(error, "Não foi possível testar a conexão com o TMDB."),
      });
    } finally {
      setSettingsBusy(false);
    }
  };

  const enabledCount = useMemo(
    () => plugins.filter((plugin) => plugin.enabled).length,
    [plugins],
  );

  const officialPluginIds = useMemo(
    () => NICHE_PLUGIN_CATALOG.map(catalogPluginId),
    [],
  );
  const allOfficialReady = useMemo(
    () =>
      officialPluginIds.length > 0 &&
      officialPluginIds.every((id) =>
        plugins.some((plugin) => plugin.id === id && plugin.enabled),
      ),
    [officialPluginIds, plugins],
  );

  const markPending = (id: string, pending: boolean) => {
    setPendingIds((previous) => {
      const next = new Set(previous);
      if (pending) {
        next.add(id);
      } else {
        next.delete(id);
      }
      return next;
    });
  };

  const handleInstalled = (info: InstalledPluginInfo) => {
    setPlugins((previous) => sortPlugins([...previous.filter((plugin) => plugin.id !== info.id), info]));
    setLoadState("ready");
    setInstallOpen(false);
    setFeedback({
      tone: "success",
      message: `Extensão “${info.name}” instalada e ativa. O provedor “${info.id}” já está disponível em /api/providers.`,
    });
  };

  const handleInstallAllOfficial = async () => {
    if (bulkInstalling || loadState !== "ready") {
      return;
    }
    setBulkInstalling(true);
    setFeedback(null);
    let installedCount = 0;
    let activatedCount = 0;
    const failures: string[] = [];

    for (const item of NICHE_PLUGIN_CATALOG) {
      const manifestId = catalogPluginId(item);
      const existing = plugins.find((plugin) => plugin.id === manifestId) ?? null;
      try {
        if (existing) {
          if (!existing.enabled) {
            const updated = await togglePlugin(existing.id, true);
            setPlugins((previous) =>
              sortPlugins(previous.map((plugin) => (plugin.id === updated.id ? updated : plugin))),
            );
            activatedCount += 1;
          }
        } else {
          let info = await installPlugin({ manifest: item.manifest });
          if (!info.enabled) {
            info = await togglePlugin(info.id, true);
          }
          setPlugins((previous) =>
            sortPlugins([...previous.filter((plugin) => plugin.id !== info.id), info]),
          );
          installedCount += 1;
        }
      } catch (error) {
        failures.push(`${item.label}: ${errorMessage(error, "falha ao instalar")}`);
      }
    }

    setBulkInstalling(false);
    setLoadState("ready");
    if (failures.length > 0) {
      setFeedback({
        tone: "error",
        message: `Algumas extensões padrão não puderam ser instaladas/ativadas: ${failures.join("; ")}`,
      });
    } else {
      setFeedback({
        tone: "success",
        message:
          installedCount === 0 && activatedCount === 0
            ? "Todas as extensões padrão já estavam instaladas e ativas."
            : `Extensões padrão prontas: ${installedCount} instalada(s) e ${activatedCount} ativada(s).`,
      });
    }
  };

  const handleCloseInstall = () => {
    setInstallOpen(false);
  };

  const handleToggle = async (plugin: InstalledPluginInfo) => {
    if (pendingIds.has(plugin.id)) {
      return;
    }
    if (tvMode && (isTorrentioLabel(plugin.id) || isTorrentioLabel(plugin.name))) {
      setFeedback({
        tone: "error",
        message: "Torrentio está desativado no Modo TV.",
      });
      return;
    }
    markPending(plugin.id, true);
    try {
      const updated = await togglePlugin(plugin.id, !plugin.enabled);
      setPlugins((previous) =>
        sortPlugins(previous.map((item) => (item.id === updated.id ? updated : item))),
      );
      setFeedback({
        tone: "success",
        message: updated.enabled
          ? `Extensão “${updated.name}” ativada. O provedor “${updated.id}” foi registrado novamente.`
          : `Extensão “${updated.name}” desativada. O provedor “${updated.id}” saiu do registro até ser reativado.`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, "Não foi possível atualizar o estado da extensão."),
      });
    } finally {
      markPending(plugin.id, false);
    }
  };

  const handleDiagnose = async (plugin: InstalledPluginInfo) => {
    setDiagnosticOpenId(plugin.id);
    setDiagnosingId(plugin.id);
    try {
      const query = (diagnosticQueries[plugin.id] ?? "").trim();
      const diagnosis = await diagnosePlugin(plugin.id, query ? { query } : {});
      setDiagnosticResults((previous) => ({ ...previous, [plugin.id]: diagnosis }));
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, `Não foi possível diagnosticar a extensão “${plugin.name}”.`),
      });
    } finally {
      setDiagnosingId((current) => (current === plugin.id ? null : current));
    }
  };

  const replacePlugin = (info: InstalledPluginInfo) => {
    setPlugins((previous) =>
      sortPlugins(previous.map((item) => (item.id === info.id ? info : item))),
    );
  };

  const markMirrorPending = (key: string, pending: boolean) => {
    setMirrorPendingKeys((previous) => {
      const next = new Set(previous);
      if (pending) {
        next.add(key);
      } else {
        next.delete(key);
      }
      return next;
    });
  };

  const handleToggleMirror = async (plugin: InstalledPluginInfo, mirror: MirrorConfig) => {
    const key = `${plugin.id}:${mirror.id}`;
    if (mirrorPendingKeys.has(key)) {
      return;
    }
    if (tvMode && (isTorrentioLabel(mirror.id) || isTorrentioLabel(mirror.name))) {
      setFeedback({
        tone: "error",
        message: "Torrentio está desativado no Modo TV.",
      });
      return;
    }
    markMirrorPending(key, true);
    try {
      const updated = await updatePluginMirror(plugin.id, mirror.id, {
        enabled: !mirror.enabled,
      });
      replacePlugin(updated);
      setFeedback({
        tone: "success",
        message: `Provedor "${mirror.name}" agora está ${mirror.enabled ? "OFF (desativado)" : "ON (ativado)"}.`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, `Não foi possível alterar o provedor "${mirror.name}".`),
      });
    } finally {
      markMirrorPending(key, false);
    }
  };

  const applyValidationReport = (report: MirrorValidationReport) => {
    setPlugins((previous) =>
      previous.map((plugin) => {
        if (plugin.id !== report.plugin_id) {
          return plugin;
        }
        return {
          ...plugin,
          mirrors: (plugin.mirrors ?? []).map((mirror) =>
            mirror.id === report.mirror_id
              ? {
                  ...mirror,
                  validation_status: report.validation_status,
                  last_validated_at: report.last_validated_at ?? null,
                  last_error: report.last_error ?? null,
                }
              : mirror,
          ),
        };
      }),
    );
  };

  const handleValidateMirror = async (plugin: InstalledPluginInfo, mirror: MirrorConfig) => {
    const key = `${plugin.id}:${mirror.id}`;
    if (mirrorPendingKeys.has(key)) {
      return;
    }
    if (tvMode && (isTorrentioLabel(mirror.id) || isTorrentioLabel(mirror.name))) {
      setFeedback({
        tone: "error",
        message: "Torrentio está desativado no Modo TV.",
      });
      return;
    }
    markMirrorPending(key, true);
    try {
      const report = await validatePluginMirror(plugin.id, mirror.id);
      applyValidationReport(report);
      setFeedback({
        tone: report.ok ? "success" : "error",
        message: report.ok
          ? `"${mirror.name}" validado: ${report.message}`
          : `"${mirror.name}" falhou: ${report.last_error ?? report.message}`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, `Não foi possível validar "${mirror.name}".`),
      });
    } finally {
      markMirrorPending(key, false);
    }
  };

  const handleValidateAllMirrors = async (plugin: InstalledPluginInfo) => {
    if (validatingPluginIds.has(plugin.id)) {
      return;
    }
    setValidatingPluginIds((previous) => new Set(previous).add(plugin.id));
    try {
      const reports = await validateAllPluginMirrors(plugin.id);
      for (const report of reports) {
        applyValidationReport(report);
      }
      const validCount = reports.filter((report) => report.ok).length;
      setFeedback({
        tone: validCount === reports.length ? "success" : "error",
        message: `Validação de "${plugin.name}": ${validCount}/${reports.length} provedor(es) validado(s).`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, `Não foi possível validar os provedores de "${plugin.name}".`),
      });
    } finally {
      setValidatingPluginIds((previous) => {
        const next = new Set(previous);
        next.delete(plugin.id);
        return next;
      });
    }
  };

  const handleDisableFailedMirrors = async (plugin: InstalledPluginInfo) => {
    if (disablingFailedPluginIds.has(plugin.id)) {
      return;
    }
    const failedEnabled = (plugin.mirrors ?? []).filter(
      (mirror) => mirror.enabled && mirror.validation_status === "failed",
    );
    if (failedEnabled.length === 0) {
      setFeedback({
        tone: "success",
        message: `"${plugin.name}" não possui provedores falhos ativos para desativar.`,
      });
      return;
    }
    setDisablingFailedPluginIds((previous) => new Set(previous).add(plugin.id));
    let disabledCount = 0;
    try {
      for (const mirror of failedEnabled) {
        const updated = await updatePluginMirror(plugin.id, mirror.id, { enabled: false });
        replacePlugin(updated);
        disabledCount += 1;
      }
      setFeedback({
        tone: "success",
        message: `"${plugin.name}": ${disabledCount} provedor(es) falho(s) desativado(s) (OFF).`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(
          error,
          `Não foi possível desativar os provedores falhos de "${plugin.name}".`,
        ),
      });
    } finally {
      setDisablingFailedPluginIds((previous) => {
        const next = new Set(previous);
        next.delete(plugin.id);
        return next;
      });
    }
  };

  const openAddMirror = (pluginId: string) => {
    setAddingMirrorPluginId(pluginId);
    setNewMirrorName("");
    setNewMirrorUrl("");
    setNewMirrorHeaders("");
    setNewMirrorMediaTypes([]);
  };

  const handleAddMirror = async (event: FormEvent<HTMLFormElement>, plugin: InstalledPluginInfo) => {
    event.preventDefault();
    if (addMirrorBusy) {
      return;
    }
    const name = newMirrorName.trim();
    const urlTemplate = newMirrorUrl.trim();
    if (!name || !urlTemplate) {
      setFeedback({
        tone: "error",
        message: "Informe nome e URL/template do novo provedor.",
      });
      return;
    }
    setAddMirrorBusy(true);
    try {
      const updated = await addPluginMirror(plugin.id, {
        name,
        url_template: urlTemplate,
        media_types: newMirrorMediaTypes.length > 0 ? newMirrorMediaTypes : undefined,
        headers: parseMirrorHeadersInput(newMirrorHeaders),
      });
      replacePlugin(updated);
      setAddingMirrorPluginId(null);
      setFeedback({
        tone: "success",
        message: `Provedor "${name}" adicionado em "${plugin.name}" com status "a validar" e ON.`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, `Não foi possível adicionar o provedor "${name}".`),
      });
    } finally {
      setAddMirrorBusy(false);
    }
  };

  const handleDeleteMirror = async (plugin: InstalledPluginInfo, mirror: MirrorConfig) => {
    const key = `${plugin.id}:${mirror.id}`;
    if (mirrorPendingKeys.has(key)) {
      return;
    }
    setConfirmingMirrorDeleteKey(null);
    markMirrorPending(key, true);
    try {
      const updated = await deletePluginMirror(plugin.id, mirror.id);
      replacePlugin(updated);
      setFeedback({
        tone: "success",
        message: `Provedor "${mirror.name}" excluído de "${plugin.name}".`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, `Não foi possível excluir o provedor "${mirror.name}".`),
      });
    } finally {
      markMirrorPending(key, false);
    }
  };

  const handleRestoreDefaultMirrors = async (plugin: InstalledPluginInfo) => {
    if (restoringPluginIds.has(plugin.id)) {
      return;
    }
    setRestoringPluginIds((previous) => new Set(previous).add(plugin.id));
    try {
      const updated = await restoreDefaultMirrors(plugin.id);
      replacePlugin(updated);
      setConfirmingMirrorDeleteKey(null);
      setFeedback({
        tone: "success",
        message: `Espelhos padrão de "${plugin.name}" restaurados e lista de excluídos limpa.`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(
          error,
          `Não foi possível restaurar os espelhos padrão de "${plugin.name}".`,
        ),
      });
    } finally {
      setRestoringPluginIds((previous) => {
        const next = new Set(previous);
        next.delete(plugin.id);
        return next;
      });
    }
  };

  const handleDelete = async (plugin: InstalledPluginInfo) => {
    if (pendingIds.has(plugin.id)) {
      return;
    }
    markPending(plugin.id, true);
    try {
      await deletePlugin(plugin.id);
      setPlugins((previous) => previous.filter((item) => item.id !== plugin.id));
      setConfirmingDeleteId(null);
      setFeedback({
        tone: "success",
        message: `Extensão “${plugin.name}” removida. O arquivo ${plugin.id}.json foi apagado e o provedor saiu do registro.`,
      });
    } catch (error) {
      setFeedback({
        tone: "error",
        message: errorMessage(error, "Não foi possível remover a extensão."),
      });
    } finally {
      markPending(plugin.id, false);
    }
  };

  return (
    <div className="mx-auto w-full max-w-[1400px] px-4 pb-14 pt-5 sm:px-6 sm:pt-7 lg:px-10">
      <header className="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
        <div className="min-w-0">
          <p className="eyebrow">Personalização</p>
          <h1 className="mt-1.5 flex items-center gap-2.5 text-2xl font-bold tracking-tight text-white sm:text-3xl">
            Extensões
          </h1>
          <p className="mt-2 max-w-3xl text-sm leading-relaxed text-white/50">
            Provedores nativos e plugins declarativos instalados localmente. Estenda metadados,
            vídeo com manifestos JSON, sem recompilar o Mythra.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2 self-start sm:self-auto">
          <button
            type="button"
            onClick={() => {
              void handleInstallAllOfficial();
            }}
            disabled={bulkInstalling || loadState !== "ready" || allOfficialReady}
            title="Instala e ativa Filmes & Séries BR, Filmes & Séries EN e Animes"
            className="btn-secondary min-h-11 px-4 text-xs uppercase tracking-wide disabled:cursor-not-allowed disabled:opacity-60"
          >
            {bulkInstalling ? (
              <LoaderCircle size={16} className="animate-spin" aria-hidden="true" />
            ) : allOfficialReady ? (
              <CheckCircle2 size={16} aria-hidden="true" />
            ) : (
              <Puzzle size={16} aria-hidden="true" />
            )}
            {bulkInstalling
              ? "Instalando..."
              : allOfficialReady
                ? "Todas instaladas"
                : "Instalar todas as extensões padrão"}
          </button>
          <button
            type="button"
            onClick={() => setInstallOpen(true)}
            className="btn-primary shrink-0 self-start sm:self-auto"
          >
            <Plus size={17} aria-hidden="true" />
            Instalar extensão
          </button>
        </div>
      </header>

      {feedback && (
        <div className="mt-5">
          <FeedbackBanner feedback={feedback} onDismiss={() => setFeedback(null)} />
        </div>
      )}

      {/* Configurações do catálogo oficial (TMDB / fallback Cinemeta) */}
      <section className="mt-7 sm:mt-9" aria-label="Configurações do catálogo">
        <div className="panel p-4 sm:p-5">
          <div className="flex items-start gap-3">
            <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded border border-white/80 bg-[#222222] text-white">
              <Database size={17} aria-hidden="true" />
            </span>
            <div className="min-w-0 flex-1">
              <h2 className="text-lg font-bold tracking-tight text-white sm:text-xl">
                Catálogo oficial TMDB
              </h2>
              <p className="mt-1.5 max-w-3xl text-xs leading-relaxed text-white/55 sm:text-sm">
                Configure opcionalmente sua <strong className="font-semibold text-white/80">TMDB API Key</strong>{" "}
                (v3) ou <strong className="font-semibold text-white/80">Bearer Token</strong> (v4). A chave
                fica salva no SQLite local; sem chave, o Cinemeta permanece ativo automaticamente como
                catálogo de filmes e séries.
              </p>

              {settingsLoading && !settings ? (
                <p className="mt-3 flex items-center gap-2 text-xs text-white/60">
                  <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                  Carregando configurações.
                </p>
              ) : settingsError && !settings ? (
                <div className="mt-3">
                  <StatusPanel
                    tone="error"
                    icon={TriangleAlert}
                    title="Não foi possível carregar as configurações"
                    description={settingsError}
                    action={
                      <button
                        type="button"
                        className="btn-secondary"
                        onClick={() => setSettingsReloadToken((token) => token + 1)}
                      >
                        <RefreshCw size={15} aria-hidden="true" />
                        Tentar novamente
                      </button>
                    }
                  />
                </div>
              ) : (
                <>
                  <div className="mt-3 flex flex-wrap items-center gap-2 text-[11px]">
                    <span className="rounded-full border border-white/80 bg-[#151515] px-2.5 py-1 text-white/65">
                      Catálogo ativo:{" "}
                      <span className="font-semibold text-white">
                        {settings?.catalog_provider === "tmdb" ? "TMDB" : "Cinemeta (fallback)"}
                      </span>
                    </span>
                    <span className="rounded-full border border-white/80 bg-[#151515] px-2.5 py-1 text-white/65">
                      TMDB:{" "}
                      <span className="font-semibold text-white">
                        {settings?.tmdb_api_key_configured
                          ? settings.tmdb_api_key_source === "env"
                            ? "configurado via TMDB_API_KEY"
                            : `configurado (${settings.tmdb_api_key_hint ?? "salvo"})`
                          : "sem chave"}
                      </span>
                    </span>
                  </div>

                  <form onSubmit={handleSaveTmdbKey} className="mt-3.5 space-y-2.5">
                    <label
                      htmlFor={tvMode ? undefined : "tmdb-api-key"}
                      className="block text-xs font-semibold text-white/75"
                    >
                      TMDB API Key / Bearer Token
                    </label>
                    <div className="flex flex-col gap-2 sm:flex-row">
                      {tvMode ? (
                        <button
                          type="button"
                          data-focusable="true"
                          data-tv-settings-input="tmdb"
                          aria-label="TMDB API Key / Bearer Token. Pressione Enter para abrir o teclado virtual."
                          onClick={() => setTvKeyboardTarget("tmdb")}
                          className="flex h-12 min-h-12 w-full min-w-0 items-center rounded-full border border-white/50 bg-black px-4 text-left text-sm text-white focus:outline-none sm:flex-1"
                        >
                          <span
                            className={cn(
                              "min-w-0 truncate",
                              !tmdbKey && "text-white/40",
                            )}
                          >
                            {tmdbKey
                              ? "•".repeat(Math.min(tmdbKey.length, 32))
                              : settings?.tmdb_api_key_configured
                                ? `Configurada (${settings.tmdb_api_key_hint ?? "salvo"}). Pressione Enter para substituir.`
                                : "Pressione Enter para digitar a chave"}
                          </span>
                        </button>
                      ) : (
                      <input
                        id="tmdb-api-key"
                        type="password"
                        value={tmdbKey}
                        onChange={(event) => setTmdbKey(event.target.value)}
                        disabled={settingsBusy}
                        autoComplete="off"
                        spellCheck={false}
                        placeholder={
                          settings?.tmdb_api_key_configured
                            ? `Configurada (${settings.tmdb_api_key_hint ?? "••••"}). Informe outra para substituir.`
                            : "Cole sua TMDB API Key v3 ou Bearer Token v4"
                        }
                        className="h-12 min-h-12 w-full min-w-0 shrink-0 rounded border border-white/25 bg-[#1A1A1A] px-3.5 text-sm text-white outline-none transition placeholder:text-white/35 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60 sm:flex-1"
                      />
                      )}
                      <div className="flex flex-wrap gap-2">
                        <button
                          type="submit"
                          disabled={settingsBusy || !tmdbKey.trim()}
                          className="btn-primary min-h-12 shrink-0 px-4 text-sm disabled:cursor-not-allowed disabled:opacity-50"
                        >
                          {settingsBusy ? (
                            <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
                          ) : (
                            <CheckCircle2 size={15} aria-hidden="true" />
                          )}
                          Salvar chave
                        </button>
                        <button
                          type="button"
                          onClick={() => {
                            void handleTestTmdb();
                          }}
                          disabled={settingsBusy}
                          className="btn-secondary min-h-12 shrink-0 px-4 text-sm disabled:cursor-not-allowed disabled:opacity-50"
                        >
                          <Activity size={15} aria-hidden="true" />
                          Testar conexão
                        </button>
                        {settings?.tmdb_api_key_configured && settings.tmdb_api_key_source !== "env" && (
                          <button
                            type="button"
                            onClick={() => {
                              void handleClearTmdbKey();
                            }}
                            disabled={settingsBusy}
                            className="inline-flex min-h-12 shrink-0 items-center gap-1.5 rounded px-3 text-xs font-semibold text-white/70 transition hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
                          >
                            <Trash2 size={14} aria-hidden="true" />
                            Remover
                          </button>
                        )}
                      </div>
                    </div>
                    <p className="text-[11px] leading-relaxed text-white/45">
                      “Testar conexão” valida a chave digitada (ou a salva, se o campo estiver vazio)
                      consultando o endpoint /configuration do TMDB. Também é possível definir a
                      variável de ambiente <code className="font-mono text-white/65">TMDB_API_KEY</code>.
                    </p>
                  </form>

                  {tmdbTest && (
                    <div
                      role={tmdbTest.ok ? "status" : "alert"}
                      aria-live="polite"
                      className="mt-3 flex items-start gap-2.5 rounded border border-white/80 bg-[#181818] px-3.5 py-2.5 text-xs leading-relaxed text-white/80"
                    >
                      {tmdbTest.ok ? (
                        <CheckCircle2 size={15} className="mt-0.5 shrink-0 text-white" aria-hidden="true" />
                      ) : (
                        <CircleAlert size={15} className="mt-0.5 shrink-0 text-white" aria-hidden="true" />
                      )}
                      <span className="min-w-0 flex-1 break-words">{tmdbTest.message}</span>
                    </div>
                  )}

                  {!tvMode && (
                    <form onSubmit={handleSaveDownloadsDir} className="mt-5 space-y-2.5 border-t border-white/15 pt-4">
                    <label
                      htmlFor="downloads-dir"
                      className="block text-xs font-semibold text-white/75"
                    >
                      Pasta de downloads
                    </label>
                    <div className="flex flex-col gap-2 sm:flex-row">
                      <input
                        id="downloads-dir"
                        type="text"
                        value={downloadsDir}
                        onChange={(event) => setDownloadsDir(event.target.value)}
                        disabled={settingsBusy}
                        spellCheck={false}
                        placeholder="Deixe vazio para usar a pasta padrão do dispositivo"
                        className="h-12 min-h-12 w-full min-w-0 shrink-0 rounded border border-white/25 bg-[#1A1A1A] px-3.5 text-sm text-white outline-none transition placeholder:text-white/35 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60 sm:flex-1"
                      />
                      {isDesktopTauriRuntime() && (
                        <button
                          type="button"
                          onClick={() => {
                            void handlePickDownloadsDir();
                          }}
                          disabled={settingsBusy}
                          data-tv-hide="true"
                          className="btn-secondary min-h-12 shrink-0 px-4 text-sm disabled:cursor-not-allowed disabled:opacity-50"
                        >
                          <FolderOpen size={15} aria-hidden="true" />
                          Escolher pasta
                        </button>
                      )}
                      <button
                        type="submit"
                        disabled={settingsBusy}
                        className="btn-secondary min-h-12 shrink-0 px-4 text-sm disabled:cursor-not-allowed disabled:opacity-50"
                      >
                        Salvar pasta
                      </button>
                    </div>
                    <p className="text-[11px] leading-relaxed text-white/45">
                      Desktop: padrão <code className="font-mono text-white/65">~/Downloads/Mythra</code>{" "}
                      (no Windows, <code className="font-mono text-white/65">%USERPROFILE%\Downloads\Mythra</code>).
                      Android: os arquivos ficam na pasta interna do app e podem ser exportados para{" "}
                      <code className="font-mono text-white/65">Downloads/Mythra</code> na aba Downloads.
                      A pasta atual aparece sempre na aba Downloads com “Copiar caminho”, “Abrir pasta” e
                      “Salvar em Downloads”.
                    </p>
                  </form>
                  )}
                </>
              )}

              <div className="mt-5 border-t border-white/15 pt-4" data-default-provider-settings="true">
                <p className="text-xs font-semibold text-white/75">Provedor padrão</p>
                <p className="mt-1 max-w-2xl text-[11px] leading-relaxed text-white/45">
                  Escolha o provedor preferido para catálogo e busca. “Todos” consulta todos os
                  provedores ativos; a escolha fica salva localmente no servidor do Mythra.
                </p>
                <div
                  role="radiogroup"
                  aria-label="Provedor padrão de catálogo e busca"
                  className="mt-3 flex flex-wrap items-center gap-2"
                >
                  <button
                    type="button"
                    role="radio"
                    aria-checked={!effectiveDefaultProvider}
                    data-focusable="true"
                    disabled={providerBusy}
                    onClick={() => {
                      void handleSelectDefaultProvider("");
                    }}
                    className={cn(
                      "inline-flex h-10 items-center rounded-full border px-4 text-[11px] font-semibold uppercase tracking-wide focus:bg-white focus:text-black focus:outline-none disabled:cursor-not-allowed disabled:opacity-50",
                      !effectiveDefaultProvider
                        ? "border-white bg-white text-black"
                        : "border-white/35 bg-black text-white/65 hover:border-white hover:text-white",
                    )}
                  >
                    Todos
                  </button>
                  {defaultProviderOptions.map((provider) => {
                    const active = effectiveDefaultProvider === provider.id;
                    return (
                      <button
                        key={provider.id}
                        type="button"
                        role="radio"
                        aria-checked={active}
                        data-focusable="true"
                        disabled={providerBusy}
                        onClick={() => {
                          void handleSelectDefaultProvider(provider.id);
                        }}
                        className={cn(
                          "inline-flex h-10 max-w-full items-center rounded-full border px-4 text-[11px] font-semibold uppercase tracking-wide focus:bg-white focus:text-black focus:outline-none disabled:cursor-not-allowed disabled:opacity-50",
                          active
                            ? "border-white bg-white text-black"
                            : "border-white/35 bg-black text-white/65 hover:border-white hover:text-white",
                        )}
                      >
                        <span className="truncate">{provider.name}</span>
                      </button>
                    );
                  })}
                </div>
              </div>

              <div className="mt-5 border-t border-white/15 pt-4" data-tv-mode-settings="true">
                <div className="flex flex-wrap items-start justify-between gap-3">
                  <div className="min-w-0">
                    <p className="text-xs font-semibold text-white/75">
                      Modo TV (Android TV / Google TV / Fire TV)
                    </p>
                    <p className="mt-1 max-w-2xl text-[11px] leading-relaxed text-white/45">
                      {nativeTv
                        ? "TV detectada automaticamente: layout em paisagem, foco ampliado e teclado virtual na busca."
                        : "Ative manualmente para simular o Modo TV em qualquer dispositivo (foco por D-Pad, teclado virtual e ajustes de layout)."}
                      {manualOverride !== null
                        ? " Preferência manual ativa (mythra-tv-mode)."
                        : ""}
                    </p>
                  </div>
                  <div className="flex flex-wrap items-center gap-2">
                    <button
                      type="button"
                      role="switch"
                      aria-checked={tvMode}
                      data-focusable="true"
                      onClick={toggleTvMode}
                      className="btn-secondary min-h-10 px-4 text-xs"
                    >
                      {tvMode ? "Modo TV ativo" : "Ativar Modo TV"}
                    </button>
                    {manualOverride !== null && (
                      <button
                        type="button"
                        onClick={resetTvMode}
                        data-focusable="true"
                        className="min-h-10 rounded-full px-3 text-[11px] font-semibold text-white/65 transition hover:bg-[#222222] hover:text-white"
                      >
                        Usar automático
                      </button>
                    )}
                  </div>
                </div>
              </div>
            </div>
          </div>
        </div>
      </section>

      {/* Extensões externas */}
      <section className="mt-7 sm:mt-9" aria-label="Extensões externas">
        <div className="mb-4 flex flex-wrap items-end justify-between gap-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2.5">
              <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded border border-white/80 bg-[#222222] text-white">
                <Puzzle size={18} aria-hidden="true" />
              </span>
              <h2 className="text-xl font-bold tracking-tight text-white sm:text-2xl">
                Extensões externas
              </h2>
            </div>
            <p className="mt-2 text-sm text-white/50">
              Manifestos instalados em <code className="font-mono text-white/65">./plugins/</code>{" "}
              com ativação e remoção em tempo de execução.
            </p>
          </div>
          {loadState === "ready" && plugins.length > 0 && (
            <span className="inline-flex items-center gap-1.5 rounded-full border border-white/80 bg-[#151515] px-3 py-1.5 text-xs font-medium text-white/75">
              <span className="h-1.5 w-1.5 rounded-full bg-white" aria-hidden="true" />
              {plugins.length} {plugins.length === 1 ? "instalada" : "instaladas"} · {enabledCount}{" "}
              {enabledCount === 1 ? "ativa" : "ativas"}
            </span>
          )}
        </div>

        {loadState === "loading" && (
          <div className="space-y-3" aria-hidden="true">
            {Array.from({ length: 2 }, (_, index) => (
              <div key={index} className="panel flex animate-pulse items-start gap-3 p-5">
                <MythraMonogram className="h-8 w-8 shrink-0 animate-pulse text-white/35" />
                <div className="min-w-0 flex-1">
                  <div className="h-5 w-56 max-w-full rounded bg-[#1C1C1C]" />
                  <div className="mt-2 h-3 w-32 rounded bg-[#181818]" />
                  <div className="mt-4 h-4 w-full max-w-xl rounded bg-[#181818]" />
                  <div className="mt-3 flex gap-2">
                    <div className="h-6 w-24 rounded-full bg-[#1A1A1A]" />
                    <div className="h-6 w-24 rounded-full bg-[#1A1A1A]" />
                  </div>
                </div>
              </div>
            ))}
          </div>
        )}

        {loadState === "error" && (
          <StatusPanel
            tone="error"
            icon={TriangleAlert}
            title="Não foi possível carregar as extensões"
            description={loadError ?? "Verifique se o backend está online e tente novamente."}
            action={
              <button
                type="button"
                className="btn-secondary"
                onClick={() => setReloadToken((token) => token + 1)}
              >
                <RefreshCw size={15} aria-hidden="true" />
                Tentar novamente
              </button>
            }
          />
        )}

        {loadState === "ready" && plugins.length === 0 && (
          <StatusPanel
            icon={Puzzle}
            title="Nenhuma extensão externa instalada"
            description="Instale um plugin declarativo colando o JSON do manifesto ou informando a URL de um arquivo .json. O provedor entra no ar imediatamente, sem reiniciar o servidor."
            action={
              <button
                type="button"
                className="btn-primary"
                onClick={() => setInstallOpen(true)}
              >
                <Plus size={16} aria-hidden="true" />
                Instalar extensão
              </button>
            }
          />
        )}

        {loadState === "ready" && plugins.length > 0 && (
          <div className="space-y-3">
            {plugins.map((plugin) => {
              const pending = pendingIds.has(plugin.id);
              const confirming = confirmingDeleteId === plugin.id;
              const torrentioPluginBlocked =
                tvMode && (isTorrentioLabel(plugin.id) || isTorrentioLabel(plugin.name));
              return (
                <article
                  key={plugin.id}
                  className="panel p-4 sm:p-5"
                  aria-label={`Extensão ${plugin.name}`}
                >
                  <div className="flex flex-col gap-4 sm:flex-row sm:items-start sm:justify-between">
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <h3 className="text-base font-bold text-white sm:text-lg">{plugin.name}</h3>
                        <span className="rounded-full border border-white/80 bg-[#151515] px-2 py-0.5 text-[10px] font-semibold text-white/65">
                          v{plugin.version}
                        </span>
                        <span
                          className={cn(
 "inline-flex items-center gap-1 rounded-full border px-2.5 py-0.5 text-[10px] font-bold uppercase tracking-wider",
                            plugin.enabled
                              ? "border-white bg-white text-black"
                              : "border-white/80 bg-[#151515] text-white/65",
                          )}
                        >
                          <span
                            className={cn(
 "h-1.5 w-1.5 rounded-full",
                              plugin.enabled ? "bg-black" : "bg-white/50",
                            )}
                            aria-hidden="true"
                          />
                          {plugin.enabled ? "Ativa" : "Desativada"}
                        </span>
                        {torrentioPluginBlocked && (
                          <span className="inline-flex items-center rounded-full border border-white/50 bg-black px-2.5 py-0.5 text-[10px] font-bold uppercase tracking-wider text-white/70">
                            Desativado na TV
                          </span>
                        )}
                      </div>

                      <p className="mt-1.5 break-all font-mono text-[11px] text-white/50">
                        {plugin.id}
                        {plugin.author.trim() ? ` · por ${plugin.author}` : ""}
                      </p>

                      {plugin.description.trim() && (
                        <p className="mt-2 max-w-3xl text-sm leading-relaxed text-white/65">
                          {plugin.description}
                        </p>
                      )}

                      <div className="mt-3">
                        <CapabilityBadges capabilities={plugin.capabilities} />
                      </div>
                    </div>

                    <div className="flex shrink-0 flex-wrap items-center gap-2 sm:flex-col sm:items-end">
                      <div className="flex items-center gap-2.5">
                        <span className="text-xs font-medium text-white/65">
                          {plugin.enabled ? "Ativada" : "Desativada"}
                        </span>
                        <ToggleSwitch
                          checked={plugin.enabled}
                          onChange={() => {
                            void handleToggle(plugin);
                          }}
                          disabled={pending || torrentioPluginBlocked}
                          label={
                            torrentioPluginBlocked
                              ? `Torrentio desativado no Modo TV`
                              : plugin.enabled
                                ? `Desativar extensão ${plugin.name}`
                                : `Ativar extensão ${plugin.name}`
                          }
                        />
                      </div>
                      <div className="flex flex-wrap items-center justify-end gap-1.5">
                        <button
                          type="button"
                          onClick={() => {
                            void handleDiagnose(plugin);
                          }}
                          disabled={diagnosingId === plugin.id}
                          className="inline-flex min-h-11 items-center gap-2 rounded border border-white/60 px-3 text-xs font-semibold text-white/85 transition hover:border-white hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-60"
                        >
                          {diagnosingId === plugin.id ? (
                            <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
                          ) : (
                            <Activity size={15} aria-hidden="true" />
                          )}
                          {diagnosingId === plugin.id ? "Testando…" : "Testar"}
                        </button>
                        <button
                          type="button"
                          onClick={() => setConfirmingDeleteId(confirming ? null : plugin.id)}
                          disabled={pending}
                          aria-expanded={confirming}
                          className="inline-flex min-h-11 items-center gap-2 rounded px-3 text-xs font-semibold text-white transition hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
                        >
                          <Trash2 size={15} aria-hidden="true" />
                          Remover
                        </button>
                      </div>
                    </div>
                  </div>

                  {/* Sub-provedores / espelhos granulares */}
                  <div
                    className="mt-4 rounded border border-white/60 bg-[#0D0D0D] p-3.5 sm:p-4"
                    aria-label={`Provedores de ${plugin.name}`}
                  >
                    <div className="flex flex-wrap items-start justify-between gap-2">
                      <div className="min-w-0">
                        <p className="eyebrow">Provedores / espelhos</p>
                        <p className="mt-1 break-all font-mono text-sm font-semibold text-white">
                          {plugin.id}
                        </p>
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <button
                          type="button"
                          onClick={() => {
                            void handleValidateAllMirrors(plugin);
                          }}
                          disabled={
                            validatingPluginIds.has(plugin.id) ||
                            (plugin.mirrors ?? []).length === 0
                          }
                          className="inline-flex min-h-11 items-center gap-1.5 rounded border border-white/60 px-3 text-xs font-semibold text-white/80 transition hover:border-white hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
                        >
                          {validatingPluginIds.has(plugin.id) ? (
                            <LoaderCircle size={13} className="animate-spin" aria-hidden="true" />
                          ) : (
                            <Activity size={13} aria-hidden="true" />
                          )}
                          Validar todos
                        </button>
                        {(plugin.mirrors ?? []).some(
                          (mirror) => mirror.enabled && mirror.validation_status === "failed",
                        ) && (
                          <button
                            type="button"
                            onClick={() => {
                              void handleDisableFailedMirrors(plugin);
                            }}
                            disabled={
                              disablingFailedPluginIds.has(plugin.id) ||
                              validatingPluginIds.has(plugin.id)
                            }
                            className="inline-flex min-h-11 items-center gap-1.5 rounded border border-white/60 px-3 text-xs font-semibold text-white/80 transition hover:border-white hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
                          >
                            {disablingFailedPluginIds.has(plugin.id) ? (
                              <LoaderCircle size={13} className="animate-spin" aria-hidden="true" />
                            ) : (
                              <CircleAlert size={13} aria-hidden="true" />
                            )}
                            Desativar falhos
                          </button>
                        )}
                        <button
                          type="button"
                          onClick={() => {
                            void handleRestoreDefaultMirrors(plugin);
                          }}
                          disabled={
                            restoringPluginIds.has(plugin.id) ||
                            validatingPluginIds.has(plugin.id)
                          }
                          className="inline-flex min-h-11 items-center gap-1.5 rounded border border-white/60 px-3 text-xs font-semibold text-white/80 transition hover:border-white hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
                        >
                          {restoringPluginIds.has(plugin.id) ? (
                            <LoaderCircle size={13} className="animate-spin" aria-hidden="true" />
                          ) : (
                            <RotateCcw size={13} aria-hidden="true" />
                          )}
                          Restaurar espelhos padrão
                        </button>
                        <button
                          type="button"
                          onClick={() => openAddMirror(plugin.id)}
                          className="inline-flex min-h-11 items-center gap-1.5 rounded border border-white bg-white px-3 text-xs font-bold text-black transition hover:bg-white/90"
                        >
                          <Plus size={13} aria-hidden="true" />
                          Adicionar provedor
                        </button>
                      </div>
                    </div>

                    <ul className="mt-3 space-y-1.5">
                      {(plugin.mirrors ?? []).map((mirror) => {
                        const key = `${plugin.id}:${mirror.id}`;
                        const pending = mirrorPendingKeys.has(key);
                        const status = mirror.validation_status ?? "pending";
                        const torrentioBlocked =
                          tvMode &&
                          (isTorrentioLabel(mirror.id) || isTorrentioLabel(mirror.name));
                        return (
                          <li
                            key={mirror.id}
                            className="rounded border border-white/40 bg-[#121212] px-3 py-2"
                          >
                            <div className="flex flex-wrap items-center gap-2 text-xs sm:text-sm">
                              <span className="break-all font-mono font-semibold text-white">
                                - {mirror.name}
                              </span>
                              {torrentioBlocked && (
                                <span className="rounded-full border border-white/50 bg-black px-2 py-0.5 text-[10px] font-bold uppercase tracking-wider text-white/70">
                                  Desativado na TV
                                </span>
                              )}
                              <span className="text-white/35" aria-hidden="true">
                                -
                              </span>
                              <span
                                className={cn(
 "rounded-full border px-2 py-0.5 text-[10px] font-bold uppercase tracking-wider",
                                  VALIDATION_STATUS_CLASS[status] ??
                                    VALIDATION_STATUS_CLASS.pending,
                                )}
                              >
                                {VALIDATION_STATUS_LABEL[status] ?? status}
                              </span>
                              <span className="text-white/35" aria-hidden="true">
                                -
                              </span>
                              <button
                                type="button"
                                role="switch"
                                aria-checked={torrentioBlocked ? false : mirror.enabled}
                                aria-label={
                                  torrentioBlocked
                                    ? `Torrentio desativado no Modo TV`
                                    : `${mirror.enabled ? "Desativar" : "Ativar"} provedor ${mirror.name}`
                                }
                                disabled={pending || torrentioBlocked}
                                onClick={() => {
                                  void handleToggleMirror(plugin, mirror);
                                }}
                                className={cn(
 "inline-flex min-h-11 min-w-11 items-center justify-center rounded-full border px-2.5 py-1 font-mono text-[11px] font-bold transition focus-visible:outline-offset-2 disabled:cursor-not-allowed disabled:opacity-60",
                                  torrentioBlocked
                                    ? "border-white/40 bg-[#0F0F0F] text-white/45"
                                    : mirror.enabled
                                      ? "border-white bg-white text-black"
                                      : "border-white/60 bg-[#0F0F0F] text-white/60 hover:border-white hover:text-white",
                                )}
                              >
                                {torrentioBlocked
                                  ? "TV"
                                  : pending
                                    ? "..."
                                    : mirror.enabled
                                      ? "ON"
                                      : "OFF"}
                              </button>
                              <span className="ml-auto flex flex-wrap items-center gap-1.5">
                                <button
                                  type="button"
                                  onClick={() => {
                                    void handleValidateMirror(plugin, mirror);
                                  }}
                                  disabled={pending || torrentioBlocked}
                                  className="inline-flex min-h-11 items-center gap-1.5 rounded border border-white/60 px-3 py-1 text-[11px] font-semibold text-white/80 transition hover:border-white hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-60"
                                >
                                  {pending ? (
                                    <LoaderCircle size={12} className="animate-spin" aria-hidden="true" />
                                  ) : (
                                    <Activity size={12} aria-hidden="true" />
                                  )}
                                  Validar
                                </button>
                                {(() => {
                                  const confirmKey = key;
                                  const confirmingMirror =
                                    confirmingMirrorDeleteKey === confirmKey;
                                  return (
                                    <button
                                      type="button"
                                      onClick={() => {
                                        if (confirmingMirror) {
                                          void handleDeleteMirror(plugin, mirror);
                                        } else {
                                          setConfirmingMirrorDeleteKey(confirmKey);
                                        }
                                      }}
                                      onBlur={() => {
                                        if (confirmingMirror) {
                                          setConfirmingMirrorDeleteKey(null);
                                        }
                                      }}
                                      disabled={pending}
                                      aria-label={
                                        confirmingMirror
                                          ? "Confirmar exclusão do provedor " + mirror.name
                                          : "Excluir provedor " + mirror.name
                                      }
                                      title={
                                        confirmingMirror
                                          ? "Clique novamente para confirmar a exclusão"
                                          : "Excluir este provedor"
                                      }
                                      className={
                                        confirmingMirror
                                          ? "inline-flex min-h-11 items-center gap-1 rounded border border-white bg-white px-3 py-1 text-[11px] font-bold text-black transition disabled:cursor-not-allowed disabled:opacity-50"
                                          : "inline-flex min-h-11 items-center gap-1 rounded px-3 py-1 text-[11px] font-semibold text-white/60 transition hover:bg-[#222222] hover:text-white disabled:cursor-not-allowed disabled:opacity-50"
                                      }
                                    >
                                      <Trash2 size={12} aria-hidden="true" />
                                      {confirmingMirror ? "Confirmar exclusão?" : "Excluir"}
                                    </button>
                                  );
                                })()}
                              </span>
                            </div>
                            {(mirror.last_error || mirror.url_template) && (
                              <div className="mt-1 space-y-0.5 text-[11px] leading-relaxed">
                                {mirror.last_error && (
                                  <p className="break-words text-white/75">
                                    Erro: {mirror.last_error}
                                  </p>
                                )}
                                {mirror.url_template && (
                                  <p className="break-all font-mono text-white/40">
                                    {mirror.url_template}
                                  </p>
                                )}
                              </div>
                            )}
                          </li>
                        );
                      })}
                      {(plugin.mirrors ?? []).length === 0 && (
                        <li className="text-xs text-white/45">Nenhum provedor configurado.</li>
                      )}
                    </ul>

                    {addingMirrorPluginId === plugin.id && (
                      <form
                        onSubmit={(event) => {
                          void handleAddMirror(event, plugin);
                        }}
                        ref={addMirrorFormRef}
                        className="mt-3 space-y-2.5 rounded border border-white/60 bg-[#0F0F0F] p-3"
                      >
                        <p className="text-xs font-semibold text-white/80">
                          Novo provedor para <span className="font-mono">{plugin.id}</span>
                        </p>
                        <div className="grid gap-2 sm:grid-cols-2">
                          <label className="min-w-0 text-[11px] text-white/60">
                            Nome
                            <input
                              type="text"
                              value={newMirrorName}
                              onChange={(event) => setNewMirrorName(event.target.value)}
                              disabled={addMirrorBusy}
                              placeholder="ex.: meu-provedor"
                              autoComplete="off"
                              spellCheck={false}
                              className="mt-1 h-11 w-full rounded border border-white/25 bg-[#1A1A1A] px-3 text-sm text-white outline-none placeholder:text-white/30 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60"
                            />
                          </label>
                          <label className="min-w-0 text-[11px] text-white/60">
                            URL template
                            <input
                              type="text"
                              value={newMirrorUrl}
                              onChange={(event) => setNewMirrorUrl(event.target.value)}
                              disabled={addMirrorBusy}
                              placeholder="https://api.exemplo.com/filme/{tmdb_id}?format=json"
                              autoComplete="off"
                              spellCheck={false}
                              className="mt-1 h-11 w-full rounded border border-white/25 bg-[#1A1A1A] px-3 font-mono text-xs text-white outline-none placeholder:text-white/30 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60"
                            />
                          </label>
                        </div>
                        <div>
                          <p className="text-[11px] text-white/60">Tipos de mídia (opcional)</p>
                          <div className="mt-1.5 flex flex-wrap gap-1.5">
                            {MIRROR_FORM_MEDIA_TYPES.map((option) => {
                              const selected = newMirrorMediaTypes.includes(option.value);
                              return (
                                <button
                                  key={option.value}
                                  type="button"
                                  aria-pressed={selected}
                                  onClick={() =>
                                    setNewMirrorMediaTypes((previous) =>
                                      selected
                                        ? previous.filter((value) => value !== option.value)
                                        : [...previous, option.value],
                                    )
                                  }
                                  className={cn(
 "min-h-11 min-w-11 rounded-full border px-3 text-[11px] font-semibold transition",
                                    selected
                                      ? "border-white bg-white text-black"
                                      : "border-white/50 bg-[#0F0F0F] text-white/65 hover:border-white hover:text-white",
                                  )}
                                >
                                  {option.label}
                                </button>
                              );
                            })}
                          </div>
                        </div>
                        <label className="block text-[11px] text-white/60">
                          Headers (opcional, um por linha: <span className="font-mono">Nome: valor</span>)
                          <textarea
                            value={newMirrorHeaders}
                            onChange={(event) => setNewMirrorHeaders(event.target.value)}
                            disabled={addMirrorBusy}
                            rows={2}
                            placeholder={"Referer: https://site.exemplo/\nUser-Agent: Mythra/1.0"}
                            spellCheck={false}
                            className="mt-1 w-full resize-y rounded border border-white/25 bg-[#1A1A1A] px-3 py-2 font-mono text-xs text-white outline-none placeholder:text-white/30 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60"
                          />
                        </label>
                        <div className="flex flex-wrap items-center justify-end gap-2">
                          <button
                            type="button"
                            onClick={() => setAddingMirrorPluginId(null)}
                            disabled={addMirrorBusy}
                            className="btn-secondary min-h-11 px-3 text-xs"
                          >
                            Cancelar
                          </button>
                          <button
                            type="submit"
                            disabled={addMirrorBusy}
                            className="btn-primary min-h-11 px-4 text-xs disabled:cursor-not-allowed disabled:opacity-60"
                          >
                            {addMirrorBusy ? (
                              <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                            ) : (
                              <Plus size={14} aria-hidden="true" />
                            )}
                            Salvar
                          </button>
                        </div>
                      </form>
                    )}
                  </div>

                  {diagnosticOpenId === plugin.id && (
                    <div className="mt-4 rounded border border-white/80 bg-[#0F0F0F] p-3.5 sm:p-4">
                      <div className="flex flex-wrap items-start justify-between gap-2">
                        <div className="min-w-0">
                          <p className="eyebrow">Diagnóstico do plugin</p>
                          <p className="mt-1 text-xs leading-relaxed text-white/60">
                            Executa busca → detalhes → episódios/streams (ou capítulos/páginas) → proxy e
                            mostra a etapa exata de falha.
                          </p>
                        </div>
                        <button
                          type="button"
                          onClick={() => setDiagnosticOpenId(null)}
                          aria-label="Fechar diagnóstico"
                          className="icon-button shrink-0"
                        >
                          <X size={16} aria-hidden="true" />
                        </button>
                      </div>

                      <form
                        onSubmit={(event) => {
                          event.preventDefault();
                          void handleDiagnose(plugin);
                        }}
                        className="mt-3 flex flex-col gap-2 sm:flex-row"
                      >
                        <label className="min-w-0 flex-1">
                          <span className="sr-only">Título para testar a extensão</span>
                          <input
                            type="search"
                            value={diagnosticQueries[plugin.id] ?? ""}
                            onChange={(event) =>
                              setDiagnosticQueries((previous) => ({
                                ...previous,
                                [plugin.id]: event.target.value,
                              }))
                            }
                            disabled={diagnosingId === plugin.id}
                            placeholder="Título para testar (opcional; padrão: nome da extensão)"
                            autoComplete="off"
                            spellCheck={false}
                            className="h-12 w-full rounded border border-white/25 bg-[#1A1A1A] px-3.5 text-sm text-white outline-none transition placeholder:text-white/35 focus:border-white focus:ring-2 focus:ring-white/40 disabled:opacity-60"
                          />
                        </label>
                        <button
                          type="submit"
                          disabled={diagnosingId === plugin.id}
                          className="btn-primary min-h-12 shrink-0 px-4 text-sm disabled:cursor-not-allowed disabled:opacity-60"
                        >
                          {diagnosingId === plugin.id ? (
                            <LoaderCircle size={16} className="animate-spin" aria-hidden="true" />
                          ) : (
                            <Activity size={16} aria-hidden="true" />
                          )}
                          {diagnosingId === plugin.id ? "Testando…" : "Executar teste"}
                        </button>
                      </form>

                      {(() => {
                        const diagnosis = diagnosticResults[plugin.id];
                        if (!diagnosis) {
                          return diagnosingId === plugin.id ? (
                            <p className="mt-3 flex items-center gap-2 text-xs text-white/65">
                              <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                              Executando fluxo de diagnóstico…
                            </p>
                          ) : null;
                        }
                        return (
                          <div className="mt-3 space-y-3">
                            <div
                              role={diagnosis.ok ? "status" : "alert"}
                              className={cn(
 "flex items-start gap-2.5 rounded border px-3 py-2.5 text-xs leading-relaxed",
                                diagnosis.ok
                                  ? "border-white bg-[#202020] text-white"
                                  : "border-white bg-[#181818] text-white",
                              )}
                            >
                              {diagnosis.ok ? (
                                <CheckCircle2 size={16} className="mt-0.5 shrink-0" aria-hidden="true" />
                              ) : (
                                <TriangleAlert size={16} className="mt-0.5 shrink-0" aria-hidden="true" />
                              )}
                              <div className="min-w-0">
                                <p className="font-semibold">
                                  {diagnosis.ok
                                    ? "Fluxo completo validado"
                                    : diagnosis.failed_stage
                                      ? `Falhou na etapa "${diagnosis.failed_stage}"`
                                      : "Diagnóstico concluído com falhas"}
                                </p>
                                <p className="mt-0.5 text-white/70">
                                  Consulta: “{diagnosis.query}”
                                  {diagnosis.failed_stage && diagnosis.error
                                    ? ` — ${diagnosis.error}`
                                    : ""}
                                </p>
                              </div>
                            </div>

                            <ol className="space-y-2">
                              {diagnosis.steps.map((step) => (
                                <li
                                  key={step.stage}
                                  className="flex items-start gap-2.5 rounded border border-white/60 bg-[#121212] px-3 py-2 text-xs leading-relaxed"
                                >
                                  {step.ok ? (
                                    <CheckCircle2
                                      size={15}
                                      className="mt-0.5 shrink-0 text-white"
                                      aria-hidden="true"
                                    />
                                  ) : (
                                    <CircleAlert
                                      size={15}
                                      className="mt-0.5 shrink-0 text-white"
                                      aria-hidden="true"
                                    />
                                  )}
                                  <div className="min-w-0 flex-1">
                                    <p className="flex flex-wrap items-center gap-1.5 font-semibold uppercase tracking-wider text-white/85">
                                      {step.stage}
                                      {step.http_status != null && (
                                        <span className="rounded-full border border-white/60 px-1.5 py-0.5 text-[10px] font-bold normal-case">
                                          HTTP {step.http_status}
                                        </span>
                                      )}
                                      {step.count != null && (
                                        <span className="rounded-full border border-white/60 px-1.5 py-0.5 text-[10px] font-bold normal-case">
                                          {step.count} item(ns)
                                        </span>
                                      )}
                                    </p>
                                    <p className="mt-0.5 break-words text-white/65">{step.message}</p>
                                  </div>
                                </li>
                              ))}
                            </ol>
                          </div>
                        );
                      })()}
                    </div>
                  )}

                  {confirming && (
                    <div className="mt-4 flex flex-col gap-3 rounded border border-white/80 bg-[#1C1C1C] px-4 py-3.5 sm:flex-row sm:items-center sm:justify-between">
                      <p className="text-xs leading-relaxed text-white">
                        Remover <strong>{plugin.name}</strong> apaga{" "}
                        <code className="font-mono text-white">{plugin.id}.json</code> e
                        desregistra o provedor imediatamente. Essa ação não pode ser desfeita.
                      </p>
                      <div className="flex shrink-0 items-center justify-end gap-2">
                        <button
                          type="button"
                          onClick={() => setConfirmingDeleteId(null)}
                          disabled={pending}
                          className="btn-secondary min-h-11 px-3 text-xs"
                        >
                          Cancelar
                        </button>
                        <button
                          type="button"
                          onClick={() => {
                            void handleDelete(plugin);
                          }}
                          disabled={pending}
                          className="inline-flex min-h-11 items-center gap-1.5 rounded bg-white px-3.5 text-xs font-semibold text-black transition hover:bg-white/90 disabled:cursor-not-allowed disabled:opacity-50"
                        >
                          {pending ? (
                            <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
                          ) : (
                            <Trash2 size={14} aria-hidden="true" />
                          )}
                          Remover definitivamente
                        </button>
                      </div>
                    </div>
                  )}
                </article>
              );
            })}
          </div>
        )}
      </section>

      {/* Provedores nativos */}
      <section className="mt-10 sm:mt-12" aria-label="Provedores nativos">
        <div className="mb-4 flex flex-wrap items-end justify-between gap-3">
          <div className="min-w-0">
            <div className="flex items-center gap-2.5">
              <span className="flex h-9 w-9 shrink-0 items-center justify-center rounded border border-white/80 bg-[#181818] text-white/75">
                <Lock size={17} aria-hidden="true" />
              </span>
              <h2 className="text-xl font-bold tracking-tight text-white sm:text-2xl">
                Provedores nativos
              </h2>
            </div>
            <p className="mt-2 text-sm text-white/50">
              Compilados no <code className="font-mono text-white/65">mythra-core</code>. São
              somente metadados e não podem ser desativados nem removidos por aqui.
            </p>
          </div>
          <span className="inline-flex items-center gap-1.5 rounded-full border border-white/80 bg-[#151515] px-3 py-1.5 text-xs font-medium text-white/65">
            <Lock size={12} aria-hidden="true" />
            {NATIVE_PROVIDERS.length} nativos
          </span>
        </div>

        <div className="grid gap-3 sm:grid-cols-2">
          {NATIVE_PROVIDERS.map((provider) => (
            <article key={provider.id} className="panel p-4 sm:p-5" aria-label={`Provedor nativo ${provider.name}`}>
              <div className="flex items-start justify-between gap-3">
                <div className="min-w-0">
                  <h3 className="text-base font-bold text-white">{provider.name}</h3>
                  <p className="mt-0.5 font-mono text-[11px] text-white/50">{provider.id}</p>
                </div>
                <span className="inline-flex shrink-0 items-center gap-1 rounded-full border border-white/80 bg-[#181818] px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider text-white/65">
                  <Lock size={11} aria-hidden="true" />
                  Nativo
                </span>
              </div>
              <p className="mt-2.5 text-sm leading-relaxed text-white/65">{provider.description}</p>
              <div className="mt-3">
                <CapabilityBadges capabilities={provider.capabilities} />
              </div>
            </article>
          ))}
        </div>
      </section>

      <div className="panel mt-8 flex items-start gap-3 p-4 text-xs leading-relaxed text-white/50 sm:mt-10">
        <Puzzle size={17} className="mt-0.5 shrink-0 text-white" aria-hidden="true" />
        <p>
          Extensões externas são manifestos JSON declarativos. O backend acessa as URLs definidas
          no manifesto e injeta os <code className="font-mono text-white/65">default_headers</code>{" "}
          nas requisições e nos streams/páginas entregues ao <code className="font-mono text-white/65">/proxy</code>.
          Instale apenas manifestos de fontes confiáveis.
        </p>
      </div>

      {tvMode && tvKeyboardTarget && (
        <TvVirtualKeyboardOverlay
          title="TMDB API Key / Bearer Token"
          value={tmdbKey}
          onChange={setTmdbKey}
          secure
          placeholder="Digite a chave com o controle remoto"
          onClose={closeTvKeyboard}
        />
      )}

      {installOpen && (
        <InstallPluginModal onClose={handleCloseInstall} onInstalled={handleInstalled} />
      )}
    </div>
  );
}
