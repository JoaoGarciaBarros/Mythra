import {
  BookOpen,
  Film,
  Heart,
  Library,
  LoaderCircle,
  Play,
  Sparkles,
  Tv,
} from "lucide-react";
import type { LucideIcon } from "lucide-react";

import { cn } from "../lib/cn";
import { clamp, formatPercent, mediaTypeLabel } from "../lib/format";
import type { MediaItem, MediaType } from "../types/mythra";

interface MediaCardProps {
  item: MediaItem;
  /** Progresso em `[0, 1]`; quando informado, exibe a barra "Continuar". */
  progress?: number | null;
  isFavorite?: boolean;
  favoritePending?: boolean;
  onOpen: (item: MediaItem) => void;
  onToggleFavorite?: (item: MediaItem) => void;
  className?: string;
}

interface TypeStyle {
  badgeClass: string;
  fallbackClass: string;
  icon: LucideIcon;
}

const TYPE_STYLES: Record<MediaType, TypeStyle> = {
  movie: {
    badgeClass: "bg-white text-black",
    fallbackClass: "bg-black/80",
    icon: Film,
  },
  series: {
    badgeClass: "bg-white text-black",
    fallbackClass: "bg-black/80",
    icon: Tv,
  },
  anime: {
    badgeClass: "bg-white text-black",
    fallbackClass: "bg-black/80",
    icon: Sparkles,
  },
  manga: {
    badgeClass: "bg-white text-black",
    fallbackClass: "bg-black/80",
    icon: BookOpen,
  },
  manhwa: {
    badgeClass: "bg-white text-black",
    fallbackClass: "bg-black/80",
    icon: Library,
  },
  book: {
    badgeClass: "bg-white text-black",
    fallbackClass: "bg-black/80",
    icon: BookOpen,
  },
};

/**
 * Card responsivo de mídia com pôster (ou fallback generativo), badge de tipo,
 * botão de favorito e barra de progresso opcional.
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
  const typeLabel = mediaTypeLabel(item.media_type);
  const showProgress = progress !== null && Number.isFinite(progress);
  const progressValue = showProgress ? clamp(progress, 0, 1) : 0;

  return (
    <article className={cn("group relative min-w-0", className)}>
      <button
        type="button"
        onClick={() => onOpen(item)}
        aria-label={`Abrir ${item.title}`}
        className="block w-full rounded-md text-left focus-visible:outline-offset-4"
      >
        <div
          className={cn(
            "relative aspect-[2/3] overflow-hidden rounded-md border border-white/80 bg-black/80 backdrop-blur-sm shadow-card transition duration-300 group-hover:-translate-y-1 group-hover:border-white group-hover:shadow-glow-sm",
            style.fallbackClass,
          )}
        >
          {/* Fallback generativo: sempre presente atrás do pôster real. */}
          <div className="absolute inset-0 flex flex-col items-center justify-center gap-3 px-4 text-center">
            <TypeIcon size={46} strokeWidth={1.25} className="text-white/25" aria-hidden="true" />
            <span className="line-clamp-3 text-[11px] font-semibold uppercase tracking-[0.2em] text-white/35">
              {item.title}
            </span>
          </div>

          {item.poster_url && (
            <img
              src={item.poster_url}
              alt=""
              loading="lazy"
              decoding="async"
              className="absolute inset-0 h-full w-full object-cover transition duration-500 group-hover:scale-[1.04]"
              onError={(event) => {
                // Pôster indisponível: revela o fallback generativo atrás da imagem.
                event.currentTarget.style.display = "none";
              }}
            />
          )}

          <div
            className="pointer-events-none absolute inset-0 bg-black/30"
            aria-hidden="true"
          />

          <span
            className={cn(
              "absolute left-2.5 top-2.5 rounded-sm px-2.5 py-1 text-[10px] font-bold uppercase tracking-wider shadow-sm backdrop-blur-sm",
              style.badgeClass,
            )}
          >
            {typeLabel}
          </span>

          {showProgress && (
            <div className="absolute inset-x-0 bottom-0 space-y-1.5 p-3">
              <div className="flex items-center justify-between text-[10px] font-bold uppercase tracking-wider text-white/90">
                <span>Continuar</span>
                <span className="tabular-nums">{formatPercent(progressValue)}</span>
              </div>
              <div
                className="h-1.5 overflow-hidden rounded-sm bg-white/20"
                role="progressbar"
                aria-label={`Progresso de ${item.title}`}
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={Math.round(progressValue * 100)}
              >
                <div
                  className="h-full rounded-sm bg-white"
                  style={{ width: `${progressValue * 100}%` }}
                />
              </div>
            </div>
          )}

          <div
            className="pointer-events-none absolute inset-0 flex items-center justify-center opacity-0 transition duration-200 group-hover:opacity-100"
            aria-hidden="true"
          >
            <span className="flex h-12 w-12 items-center justify-center rounded-sm bg-white text-black shadow-glow-sm backdrop-blur-sm">
              <Play size={20} fill="currentColor" />
            </span>
          </div>
        </div>

        <div className="mt-3 px-0.5">
          <h3 className="line-clamp-2 text-[15px] font-semibold leading-snug text-white transition group-hover:text-white">
            {item.title}
          </h3>
          <p className="mt-1 line-clamp-1 text-xs text-white/50">Fonte: {item.provider_id}</p>
        </div>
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
          className={cn(
            "absolute right-2.5 top-2.5 z-10 flex h-11 w-11 items-center justify-center rounded-sm border border-white/80 bg-black/55 text-white/85 backdrop-blur-sm transition hover:bg-black/80 focus-visible:outline-offset-2 disabled:cursor-wait disabled:opacity-70",
            isFavorite ? "hover:text-white" : "hover:text-white",
          )}
        >
          {favoritePending ? (
            <LoaderCircle size={17} className="animate-spin" aria-hidden="true" />
          ) : (
            <Heart
              size={18}
              aria-hidden="true"
              className={cn(isFavorite ? "fill-white text-white" : "fill-transparent")}
            />
          )}
        </button>
      )}
    </article>
  );
}
