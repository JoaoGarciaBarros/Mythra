import { MythraLogo } from "./MythraLogo";

/** Rodapé institucional centralizado, sobre preto puro. */
export default function Footer() {
  return (
    <footer className="relative z-10 border-t border-white/15 bg-[#050505] px-4 pb-28 pt-10 text-white min-[1150px]:pb-14 min-[1150px]:pt-12">
      <div className="mx-auto flex max-w-[1600px] flex-wrap items-center justify-center gap-3 text-center">
        <MythraLogo className="h-14 w-auto sm:h-16" />
        <p className="text-lg font-medium tracking-tight sm:text-2xl">
          MYTHRA: O lugar onde todos podem ter tudo
        </p>
      </div>
    </footer>
  );
}
