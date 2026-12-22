import { Heart, LoaderCircle, Play, Sparkles, Tv, Film } from "lucide-react";
import type { LucideIcon } from "lucide-react";

import { cn } from "../lib/cn";
import { clamp, formatPercent, mediaTypeLabel } from "../lib/format";
import type { MediaItem, MediaType } from "../types/mythra";

interface MediaCardProps {
  item: MediaItem;
  /** Progresso em `[0, 1]`; quando informado, exibe a barra "continuar". */
  progress?: number | null;
  isFavorite?: boolean;
  favoritePending?: boolean;
  onOpen: (item: MediaItem) => void;
  onToggleFavorite?: (item: MediaItem) => void;
  className?: string;
}

interface TypeStyle {
  icon: LucideIcon;
}

const TYPE_STYLES: Record<MediaType, TypeStyle> = {
  movie: { icon: Film },
  series: { icon: Tv },
  anime: { icon: Sparkles },
};

/**
 * Card vertical 2:3 fiel ao layout Desktop@3x: badge pill branco no canto
 * superior esquerdo, coração no superior direito, barra de progresso opcional
 * na base e título em uma linha abaixo do card.
 */
export default function MediaCard({
  item,
  progress = null,
  isFavorite = false,
  favoritePending = false,
  onOpen,
  onToggleFavorite,
  className,
}: MediaCardProps) {
  const style = TYPE_STYLES[item.media_type] ?? TYPE_STYLES.movie;
  const TypeIcon = style.icon;
  const showProgress = progress !== null && Number.isFinite(progress);
  const progressValue = showProgress ? clamp(progress, 0, 1) : 0;

  return (
    <article className={cn("group relative min-w-0", className)}>
      <button
        type="button"
        onClick={() => onOpen(item)}
        aria-label={`Abrir ${item.title}`}
        data-focusable="true"
        className="block w-full text-left focus-visible:outline-offset-4"
      >
        <div className="relative aspect-[2/3] overflow-hidden rounded-xl border border-white/25 bg-[#141414] transition duration-300 group-hover:border-white/70">
          {/* Fallback generativo discreto enquanto o pôster carrega. */}
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 bg-[#141414] px-4 text-center">
            <TypeIcon size={40} strokeWidth={1.2} className="text-white/20" aria-hidden="true" />
            <span className="line-clamp-3 text-[10px] font-semibold uppercase tracking-[0.18em] text-white/35">
              {item.title}
            </span>
          </div>

          {item.poster_url && (
            <img
              src={item.poster_url}
              alt=""
              loading="lazy"
              decoding="async"
              className="absolute inset-0 h-full w-full object-cover transition duration-500 group-hover:scale-[1.03]"
              onError={(event) => {
                event.currentTarget.style.display = "none";
              }}
            />
          )}

          {/* Suave gradiente apenas na base para leitura do progresso. */}
          <div
            className="pointer-events-none absolute inset-0 bg-gradient-to-t from-black/45 via-transparent to-black/10"
            aria-hidden="true"
          />

          <span className="absolute left-2 top-2 rounded-full bg-white px-2 py-[3px] text-[10px] font-bold uppercase tracking-wider text-black shadow-sm">
            {mediaTypeLabel(item.media_type)}
          </span>

          {showProgress && (
            <div className="pointer-events-none absolute inset-x-0 bottom-0 px-2 pb-2 pt-8">
              <div className="flex items-center justify-between text-[10px] font-medium leading-none text-white">
                <span className="lowercase">continuar</span>
                <span className="tabular-nums">{formatPercent(progressValue)}</span>
              </div>
              <div
                className="mt-1.5 h-[3px] w-full overflow-hidden rounded-full bg-white/25"
                role="progressbar"
                aria-label={`Progresso de ${item.title}`}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={Math.round(progressValue * 100)}
              >
                <div
                  className="h-full rounded-full bg-white"
                  style={{ width: `${progressValue * 100}%` }}
                />
              </div>
            </div>
          )}

          <div
            className="pointer-events-none absolute inset-0 flex items-center justify-center opacity-0 transition duration-200 group-hover:opacity-100"
            aria-hidden="true"
          >
            <span className="flex h-10 w-10 items-center justify-center rounded-full bg-white/90 text-black shadow-sm">
              <Play size={17} fill="currentColor" />
            </span>
          </div>
        </div>

        <h3 className="mt-2 line-clamp-1 px-0.5 text-xs font-normal leading-snug text-white/95">
          {item.title}
        </h3>
      </button>

      {onToggleFavorite && (
        <button
          type="button"
          onClick={() => onToggleFavorite(item)}
          disabled={favoritePending}
          aria-pressed={isFavorite}
          aria-label={
            isFavorite
              ? `Remover ${item.title} dos favoritos`
              : `Adicionar ${item.title} aos favoritos`
          }
          title={isFavorite ? "Remover dos favoritos" : "Adicionar aos favoritos"}
          data-focusable="true"
          className="absolute right-2 top-2 z-10 flex h-8 w-8 items-center justify-center rounded-full border border-white/50 bg-[#0D0D0D] text-white transition hover:border-white hover:bg-[#1F1F1F] focus-visible:outline-offset-2 disabled:cursor-not-allowed disabled:opacity-70"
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
