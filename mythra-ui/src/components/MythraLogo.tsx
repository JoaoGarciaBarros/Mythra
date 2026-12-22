import type { ImgHTMLAttributes } from "react";

import logoUrl from "../assets/logo.png";
import { cn } from "../lib/cn";

type LogoProps = Omit<ImgHTMLAttributes<HTMLImageElement>, "src" | "alt"> & {
  alt?: string;
};

/** Logo oficial do Mythra (`logo.png`), emblema branco sobre fundo transparente. */
export function MythraLogo({ className, alt = "Mythra", ...props }: LogoProps) {
  return (
    <img
      src={logoUrl}
      alt={alt}
      draggable={false}
      className={cn("shrink-0 select-none object-contain", className)}
      {...props}
    />
  );
}

/** Aliases mantidos para os pontos de carregamento/decoração. */
export const MythraMonogram = MythraLogo;
export const MythraEmblem = MythraLogo;

export default MythraLogo;
