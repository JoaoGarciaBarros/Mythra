import { useEffect, useRef } from "react";

interface StarLayer {
  count: number;
  rMin: number;
  rMax: number;
  baseMin: number;
  baseMax: number;
  amplitudeMin: number;
  amplitudeMax: number;
  durationMin: number;
  durationMax: number;
  glow: number;
}

interface Star {
  /** Posição normalizada (0–1) para não pular ao redimensionar. */
  x: number;
  y: number;
  r: number;
  base: number;
  amplitude: number;
  phase: number;
  twinkleDelay: number;
  twinkleDuration: number;
  glow: number;
}

const LAYERS: StarLayer[] = [
  {
    count: 300,
    rMin: 0.3,
    rMax: 1.1,
    baseMin: 0.4,
    baseMax: 0.7,
    amplitudeMin: 0.16,
    amplitudeMax: 0.28,
    durationMin: 2.2,
    durationMax: 5.2,
    glow: 0,
  },
  {
    count: 60,
    rMin: 0.8,
    rMax: 2.0,
    baseMin: 0.6,
    baseMax: 0.9,
    amplitudeMin: 0.14,
    amplitudeMax: 0.24,
    durationMin: 1.8,
    durationMax: 4.2,
    glow: 5,
  },
  {
    count: 15,
    rMin: 1.5,
    rMax: 3.0,
    baseMin: 0.8,
    baseMax: 1.0,
    amplitudeMin: 0.1,
    amplitudeMax: 0.18,
    durationMin: 1.6,
    durationMax: 3.6,
    glow: 14,
  },
];

function rand(min: number, max: number): number {
  return Math.random() * (max - min) + min;
}

/** Gera estrelas verdadeiramente aleatórias uma única vez por montagem. */
function spawnStars(): Star[] {
  const stars: Star[] = [];
  for (const layer of LAYERS) {
    for (let index = 0; index < layer.count; index += 1) {
      stars.push({
        x: Math.random(),
        y: Math.random(),
        r: rand(layer.rMin, layer.rMax),
        base: rand(layer.baseMin, layer.baseMax),
        amplitude: rand(layer.amplitudeMin, layer.amplitudeMax),
        phase: rand(0, Math.PI * 2),
        twinkleDelay: rand(0, 7),
        twinkleDuration: rand(layer.durationMin, layer.durationMax),
        glow: layer.glow,
      });
    }
  }
  return stars;
}

/**
 * Campo de estrelas em canvas fixo atrás de toda a aplicação
 * (`fixed inset-0 z-0 pointer-events-none`), visível sobre o preto puro.
 *
 * As posições/tamanhos/opacidades e o ritmo de twinkle são sorteados com
 * `Math.random()` uma única vez por montagem (guardados em `useRef`), evitando
 * grade fixa ou estrelas "pulando" entre re-renders.
 */
export default function StarsBackground({ className }: { className?: string }) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const starsRef = useRef<Star[] | null>(null);

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) {
      return;
    }
    const context = canvas.getContext("2d");
    if (!context) {
      return;
    }

    if (!starsRef.current) {
      starsRef.current = spawnStars();
    }
    const stars = starsRef.current;
    const motionQuery = window.matchMedia?.("(prefers-reduced-motion: reduce)");
    let reduceMotion = motionQuery?.matches ?? false;

    let width = 1;
    let height = 1;
    let dpr = 1;
    let animationId = 0;
    let startTime = 0;

    const resize = () => {
      width = Math.max(1, window.innerWidth);
      height = Math.max(1, window.innerHeight);
      dpr = Math.min(2, Math.max(1, window.devicePixelRatio || 1));
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
    };

    const paint = (timestamp: number) => {
      if (document.hidden || document.body.classList.contains("player-fullscreen-active")) {
        return;
      }
      if (!startTime) {
        startTime = timestamp;
      }
      const elapsed = Math.max(0, (timestamp - startTime) / 1000);
      context.setTransform(dpr, 0, 0, dpr, 0, 0);
      context.clearRect(0, 0, width, height);

      for (const star of stars) {
        const twinkle = Math.sin(
          ((elapsed + star.twinkleDelay) / star.twinkleDuration) * Math.PI * 2 + star.phase,
        );
        const opacity = Math.min(1, Math.max(0.08, star.base + twinkle * star.amplitude));

        context.save();
        if (star.glow > 0) {
          context.shadowColor = "rgba(255, 255, 255, 0.9)";
          context.shadowBlur = star.glow;
        }
        context.beginPath();
        context.arc(star.x * width, star.y * height, star.r, 0, Math.PI * 2);
        context.fillStyle = `rgba(255, 255, 255, ${opacity})`;
        context.fill();
        context.restore();
      }
    };

    const loop = (timestamp: number) => {
      if (!reduceMotion) {
        paint(timestamp);
      }
      animationId = window.requestAnimationFrame(loop);
    };

    const handleResize = () => {
      resize();
      if (reduceMotion) {
        paint(performance.now());
      }
    };

    const handleMotionChange = (event: MediaQueryListEvent) => {
      reduceMotion = event.matches;
      if (reduceMotion) {
        if (animationId) {
          window.cancelAnimationFrame(animationId);
          animationId = 0;
        }
        paint(performance.now());
      } else if (!animationId) {
        animationId = window.requestAnimationFrame(loop);
      }
    };

    resize();
    if (reduceMotion) {
      paint(performance.now());
    } else {
      animationId = window.requestAnimationFrame(loop);
    }
    window.addEventListener("resize", handleResize);
    motionQuery?.addEventListener?.("change", handleMotionChange);

    return () => {
      if (animationId) {
        window.cancelAnimationFrame(animationId);
      }
      window.removeEventListener("resize", handleResize);
      motionQuery?.removeEventListener?.("change", handleMotionChange);
    };
  }, []);

  return (
    <canvas
      ref={canvasRef}
      aria-hidden="true"
      className={`stars-background pointer-events-none fixed inset-0 z-0 h-full w-full ${className ?? ""}`}
    />
  );
}
