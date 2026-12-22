import { Heart, LoaderCircle } from "lucide-react";

import { cn } from "../lib/cn";
import type { MediaItem } from "../types/mythra";

export interface TvMediaCardProps {
  item: MediaItem;
  subtitle?: string | null;
  progress?: number | null;
  isFavorite?: boolean;
  favoritePending?: boolean;
  onOpen: () => void;
  onToggleFavorite?: () => void;
  autofocus?: boolean;
  className?: string;
}

/**
 * Card horizontal 16:9 do Modo TV (monocromático) com título, subtítulo e
 * barra de progresso branca na borda inferior.
 */
export default function TvMediaCard({
  item,
  subtitle,
  progress = null,
  isFavorite = false,
  favoritePending = false,
  onOpen,
  onToggleFavorite,
  autofocus = false,
  className,
}: TvMediaCardProps) {
  const image = item.banner_url || item.poster_url;
  const progressValue =
    progress !== null && Number.isFinite(progress)
      ? Math.max(0, Math.min(1, progress))
      : null;

  return (
    <article className={cn("relative shrink-0", className)}>
      <button
        type="button"
        onClick={onOpen}
        aria-label={`Abrir ${item.title}`}
        data-focusable="true"
        data-tv-card="true"
        data-tv-autofocus={autofocus ? "true" : undefined}
        className="relative block aspect-video w-full overflow-hidden rounded-2xl border border-white/25 bg-[#1e1e1e] text-left focus:outline-none"
      >
        {image ? (
          <img
            src={image}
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
            className="absolute inset-0 flex items-center justify-center bg-gradient-to-br from-[#262626] via-[#1e1e1e] to-[#111111]"
          >
            <span className="text-3xl font-black uppercase tracking-[0.18em] text-white/20">
              {item.title.slice(0, 2)}
            </span>
          </div>
        )}

        <div
          aria-hidden="true"
          className="absolute inset-0 bg-gradient-to-t from-black via-black/45 to-transparent"
        />

        <div className="absolute inset-x-0 bottom-0 z-10 p-3.5">
          <h3 className="line-clamp-1 text-sm font-bold leading-snug text-white">
            {item.title}
          </h3>
          {subtitle && (
            <p className="mt-0.5 line-clamp-1 text-[11px] font-medium text-white/65">
              {subtitle}
            </p>
          )}
        </div>

        {progressValue !== null && progressValue > 0 && (
          <div
            className="absolute inset-x-0 bottom-0 z-20 h-1.5 bg-black/55"
            role="progressbar"
            aria-label={`Progresso de ${item.title}`}
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={Math.round(progressValue * 100)}
          >
            <div
              className="h-full rounded-r-full bg-white"
              style={{ width: `${progressValue * 100}%` }}
            />
          </div>
        )}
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
          className="absolute right-3 top-3 z-30 flex h-9 w-9 items-center justify-center rounded-full border border-white/60 bg-black/75 text-white transition hover:border-white hover:bg-black focus:outline-none disabled:cursor-not-allowed disabled:opacity-70"
        >
          {favoritePending ? (
            <LoaderCircle size={15} className="animate-spin" aria-hidden="true" />
          ) : (
            <Heart
              size={15}
              aria-hidden="true"
              className={cn(isFavorite ? "fill-white text-white" : "fill-transparent text-white")}
            />
          )}
        </button>
      )}
    </article>
  );
}
