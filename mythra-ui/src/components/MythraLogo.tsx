import type { SVGProps } from "react";

type LogoProps = SVGProps<SVGSVGElement>;

/**
 * Estrela de 4 pontas (sparkle) em coordenadas unitárias centrada em (0, 0),
 * com pontas em (0,-1), (1,0), (0,1) e (-1,0). Reutilizada no monograma, no
 * anel celestial e nos micro-detalhes da marca.
 */
const STAR_PATH =
  "M0 -1 C0.14 -0.38 0.38 -0.14 1 0 C0.38 0.14 0.14 0.38 0 1 C-0.14 0.38 -0.38 0.14 -1 0 C-0.38 -0.14 -0.14 -0.38 0 -1 Z";

/**
 * Geometria do monograma 'M' (viewBox 0 0 100 100): três pilares verticais em
 * cada lado, arestas que convergem para o nó central, losango formado pelo
 * cruzamento das diagonais longas e a ponta inferior em 'V'. Em coordenadas
 * normalizadas a partir do emblema de referência.
 */
const MONOGRAM_STROKES = [
  // Lado esquerdo
  "M14.7 36.6 V97.6",
  "M22.3 32.6 V91.4",
  "M29.9 30 V40",
  "M29.9 59.7 V85.2 L14.7 97.6",
  "M14.7 36.6 L50 74",
  "M14.7 36.6 L50 59.3",
  "M22.3 32.6 L50 59.3",
  "M29.9 30 L50 59.3",
  "M50 59.3 L39.1 73.6",
  "M29.9 59.7 L50 91",
  // Lado direito (espelhado em torno de x = 50)
  "M85.3 36.6 V97.6",
  "M77.7 32.6 V91.4",
  "M70.1 30 V40",
  "M70.1 59.7 V85.2 L85.3 97.6",
  "M85.3 36.6 L50 74",
  "M85.3 36.6 L50 59.3",
  "M77.7 32.6 L50 59.3",
  "M70.1 30 L50 59.3",
  "M50 59.3 L60.9 73.6",
  "M70.1 59.7 L50 91",
];

function MonogramShapes({ strokeWidth }: { strokeWidth: number }) {
  return (
    <>
      <g
        fill="none"
        stroke="currentColor"
        strokeWidth={strokeWidth}
        strokeLinecap="butt"
        strokeLinejoin="miter"
      >
        {MONOGRAM_STROKES.map((d) => (
          <path key={d} d={d} />
        ))}
      </g>
      <g fill="currentColor" stroke="none">
        {/* Estrela principal coroando o M */}
        <path d={STAR_PATH} transform="translate(50 33.8) scale(10.9 10.8)" />
        {/* Micro-estrelas e pontos celestes */}
        <path d={STAR_PATH} transform="translate(57.2 26.3) scale(2.6 2.65)" />
        <path d={STAR_PATH} transform="translate(43.9 40.1) scale(1.45 1.5)" />
        <circle cx="43.9" cy="28.2" r="0.55" />
        <circle cx="55.9" cy="39.1" r="0.55" />
      </g>
    </>
  );
}

/**
 * Monograma 'M' estrelado em linha branca pura (herda `currentColor`).
 * Ideal para navbar, cabeçalhos de modal, estados vazios e ícones compactos.
 */
export function MythraMonogram({
  strokeWidth = 2.6,
  ...props
}: LogoProps & { strokeWidth?: number }) {
  return (
    <svg
      viewBox="0 0 100 100"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
      {...props}
    >
      <MonogramShapes strokeWidth={strokeWidth} />
    </svg>
  );
}

/**
 * Emblema circular completo: monograma 'M' estrelado envolvido pelo anel
 * celestial fino com arcos quebrados, micro-estrelas de 4 pontas e pontos.
 */
export function MythraEmblem(props: LogoProps) {
  return (
    <svg
      viewBox="0 0 120 120"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
      {...props}
    >
      {/* Anel celestial em arcos finos e descontínuos */}
      <g fill="none" stroke="currentColor" strokeLinecap="round">
        <circle cx="60" cy="60" r="55.5" strokeWidth="0.55" opacity="0.32" />
        <circle
          cx="60"
          cy="60"
          r="55.5"
          strokeWidth="0.9"
          strokeDasharray="96 20 44 12 118 22 36 14"
          opacity="0.92"
          transform="rotate(-64 60 60)"
        />
        <circle
          cx="60"
          cy="60"
          r="55.5"
          strokeWidth="0.65"
          strokeDasharray="2 88 1.5 132 2 100"
          opacity="0.7"
          transform="rotate(22 60 60)"
        />
        <circle
          cx="60"
          cy="60"
          r="51.6"
          strokeWidth="0.55"
          strokeDasharray="28 120 22 150"
          opacity="0.45"
          transform="rotate(38 60 60)"
        />
      </g>

      {/* Estrelas e micro-pontos do anel */}
      <g fill="currentColor">
        <path d={STAR_PATH} transform="translate(60 4.2) scale(3.4 4)" />
        <path d={STAR_PATH} transform="translate(4.4 60) scale(3 3.4)" />
        <path d={STAR_PATH} transform="translate(86 11.2) scale(1.3 1.3)" opacity="0.85" />
        <path d={STAR_PATH} transform="translate(37.2 107.2) scale(1.1 1.1)" opacity="0.7" />
        <circle cx="115.5" cy="60" r="1.35" />
        <circle cx="60" cy="115.6" r="1.15" opacity="0.85" />
        <circle cx="109" cy="86.1" r="0.8" opacity="0.7" />
        <circle cx="11" cy="86.1" r="0.8" opacity="0.6" />
        <circle cx="11.9" cy="32.3" r="0.75" opacity="0.65" />
        <circle cx="108.1" cy="32.3" r="0.75" opacity="0.55" />
        <circle cx="77" cy="109.8" r="0.6" opacity="0.6" />
        <circle cx="32" cy="17.8" r="0.55" opacity="0.5" />
      </g>

      {/* Monograma central */}
      <g transform="translate(16 7) scale(0.88)">
        <MonogramShapes strokeWidth={1.65} />
      </g>
    </svg>
  );
}

export default MythraEmblem;
