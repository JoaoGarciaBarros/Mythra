import { defineConfig, loadEnv } from "vite";
import react from "@vitejs/plugin-react";

// Configuracao enxuta e compativel com WebViews (Tauri v2 / Android):
// nenhum plugin nativo, nenhuma API exclusiva de Node no runtime do cliente.
// `base: "./"` gera caminhos relativos para os assets do bundle, necessarios
// para carregar o frontend empacotado em `dist/` na WebView (Desktop e APK).
export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, ".", "MYTHRA_");
  const exposeLan = env.MYTHRA_DEV_LAN === "1" || env.MYTHRA_DEV_LAN === "true";
  return {
    base: "./",
    plugins: [react()],
    server: {
      port: 5173,
      strictPort: true,
      host: exposeLan ? "0.0.0.0" : false,
      allowedHosts: exposeLan ? true : ["localhost", "127.0.0.1"],
    },
    preview: {
      port: 4173,
      strictPort: true,
    },
    build: {
      // O chunk sob demanda de Watch/VideoPlayer inclui o hls.js (~600 kB min),
      // carregado apenas ao abrir uma midia. A Home inicial nao depende dele.
      chunkSizeWarningLimit: 900,
    },
    clearScreen: false,
  };
});
