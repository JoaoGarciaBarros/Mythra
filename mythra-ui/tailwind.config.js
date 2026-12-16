/** @type {import('tailwindcss').Config} */
export default {
  content: ["./index.html", "./src/**/*.{ts,tsx}"],
  theme: {
    extend: {
      borderRadius: {
        // Cantos suavemente arredondados, sem pílulas exageradas:
        // rounded-md = 6px, rounded = 4px, rounded-sm = 2px (padrão do Tailwind).
        "3xl": "6px",
        "2xl": "6px",
        xl: "4px",
        lg: "2px",
      },
      fontFamily: {
        sans: [
          "Inter",
          "Segoe UI",
          "system-ui",
          "-apple-system",
          "BlinkMacSystemFont",
          "Roboto",
          "Helvetica Neue",
          "Arial",
          "sans-serif",
        ],
      },
      boxShadow: {
        // Brilho monocromático sutil (sem roxo/índigo).
        glow: "0 0 32px -12px rgba(255, 255, 255, 0.22)",
        "glow-sm": "0 0 18px -8px rgba(255, 255, 255, 0.18)",
        card: "0 18px 40px -24px rgba(0, 0, 0, 0.95)",
      },
      keyframes: {
        "fade-in": {
          from: { opacity: "0", transform: "translateY(6px)" },
          to: { opacity: "1", transform: "translateY(0)" },
        },
        "pulse-soft": {
          "0%, 100%": { opacity: "1" },
          "50%": { opacity: "0.55" },
        },
      },
      animation: {
        "fade-in": "fade-in 280ms ease-out both",
        "pulse-soft": "pulse-soft 1.8s ease-in-out infinite",
      },
    },
  },
  plugins: [],
};
