import { Heart, LoaderCircle } from "lucide-react";

import { cn } from "../lib/cn";
import type { MediaItem } from "../types/mythra";

function typeLabelFor(item: MediaItem): string {
  const raw = item.media_type as string;
  const labels: Record<string, string> = {
    movie: "FILME",
    series: "SÉRIE",
    anime: "ANIME",
  };
  return labels[raw] ?? raw.toUpperCase();
}

export interface TvPosterCardProps {
  item: MediaItem;
  progress?: number | null;
  isFavorite?: boolean;
  favoritePending?: boolean;
  onOpen: () => void;
  onToggleFavorite?: () => void;
  typeLabel?: string;
}

/**
 * Card vertical 3:4 monocromático da busca/recentes do Modo TV:
 * pílula de tipo no topo esquerdo, coração no topo direito, capa com
 * gradiente e rodapé com progresso branco quando houver progresso salvo.
 */
export default function TvPosterCard({
  item,
  progress = null,
  isFavorite = false,
  favoritePending = false,
  onOpen,
  onToggleFavorite,
  typeLabel,
}: TvPosterCardProps) {
  const artwork = item.poster_url || item.banner_url;
  const progressValue =
    progress !== null && Number.isFinite(progress)
      ? Math.max(0, Math.min(1, progress))
      : null;
  const hasProgress = progressValue !== null && progressValue > 0;
  const percent = hasProgress ? Math.round((progressValue ?? 0) * 100) : null;

  return (
    <article className="relative w-full">
      <button
        type="button"
        onClick={onOpen}
        aria-label={`Abrir ${item.title}`}
        data-focusable="true"
        data-tv-card="true"
        className="relative block aspect-[3/4] w-full overflow-hidden rounded-2xl border border-white/55 bg-[#1e1e1e] text-left focus:border-white focus:outline-none"
      >
        {artwork ? (
          <img
            src={artwork}
            alt=""
            loading="lazy"
            decoding="async"
            draggable={false}
            className="absolute inset-0 h-full w-full object-cover"
            onError={(event) => {
              event.currentTarget.style.display = "none";
            }}
          />
        ) : (
          <div
            aria-hidden="true"
            className="absolute inset-0 flex items-center justify-center bg-gradient-to-br from-[#262626] via-[#1e1e1e] to-[#141414]"
          >
            <span className="px-3 text-center text-2xl font-black uppercase tracking-[0.14em] text-white/20">
              {item.title.slice(0, 2)}
            </span>
          </div>
        )}

        <div
          aria-hidden="true"
          className="absolute inset-0 bg-gradient-to-t from-black via-black/35 to-transparent"
        />

        <span className="absolute left-3 top-3 z-10 inline-flex items-center rounded-full bg-white px-2.5 py-1 text-[9px] font-bold uppercase tracking-[0.12em] text-black">
          {typeLabel ?? typeLabelFor(item)}
        </span>

        <div className="absolute inset-x-0 bottom-0 z-10 p-3">
          <h3 className="line-clamp-2 text-xs font-bold leading-snug text-white">
            {item.title}
          </h3>

          {hasProgress ? (
            <>
              <div className="mt-2 flex items-center justify-between text-[10px] font-medium leading-none text-white">
                <span className="lowercase">continuar</span>
                <span className="tabular-nums">{percent}%</span>
              </div>
              <div
                className="mt-1.5 h-1 w-full overflow-hidden rounded-full bg-white/25"
                role="progressbar"
                aria-label={`Progresso de ${item.title}`}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={percent ?? 0}
              >
                <div
                  className="h-full rounded-full bg-white"
                  style={{ width: `${(progressValue ?? 0) * 100}%` }}
                />
              </div>
            </>
          ) : (
            <div className="mt-1.5 h-1 w-full overflow-hidden rounded-full bg-white/15">
              <div className="h-full w-0 bg-white" />
            </div>
          )}
        </div>
      </button>

      {onToggleFavorite && (
        <button
          type="button"
          onClick={onToggleFavorite}
          disabled={favoritePending}
          aria-pressed={isFavorite}
          aria-label={
            isFavorite
              ? `Remover ${item.title} dos favoritos`
              : `Adicionar ${item.title} aos favoritos`
          }
          title={isFavorite ? "Remover dos favoritos" : "Adicionar aos favoritos"}
          data-focusable="true"
          data-tv-card-aux="true"
          className={cn(
            "absolute right-3 top-3 z-30 flex h-8 w-8 items-center justify-center rounded-full border border-white/75 bg-black/70 text-white transition hover:border-white hover:bg-black focus:outline-none disabled:cursor-not-allowed disabled:opacity-70",
          )}
        >
          {favoritePending ? (
            <LoaderCircle size={14} className="animate-spin" aria-hidden="true" />
          ) : (
            <Heart
              size={14}
              aria-hidden="true"
              className={cn(isFavorite ? "fill-white text-white" : "fill-transparent text-white")}
            />
          )}
        </button>
      )}
    </article>
  );
}
