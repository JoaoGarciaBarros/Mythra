import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Configuração enxuta e compatível com WebViews (Tauri v2 / Android):
// nenhum plugin nativo, nenhuma API exclusiva de Node no runtime do cliente.
// `base: "./"` gera caminhos relativos para os assets do bundle, necessários
// para carregar o frontend empacotado em `dist/` na WebView (Desktop e APK).
export default defineConfig({
  base: "./",
  plugins: [react()],
  server: {
    port: 5173,
    strictPort: true,
    // Permite abrir o dev server por IP/host da rede local (ex.: celular
    // acessando http://192.168.x.x:5173) durante a auditoria mobile.
    host: true,
    allowedHosts: true,
  },
  preview: {
    port: 4173,
    strictPort: true,
  },
  build: {
    // O chunk sob demanda de Watch/VideoPlayer inclui o hls.js (~600 kB min),
    // carregado apenas ao abrir uma mídia. A Home inicial não depende dele.
    chunkSizeWarningLimit: 900,
  },
  clearScreen: false,
});
