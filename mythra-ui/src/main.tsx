import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import App from "./App";
import ErrorBoundary from "./components/ErrorBoundary";
import { TvModeProvider } from "./hooks/useTvMode";
import "./index.css";

function isEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  return (
    target.isContentEditable ||
    target.tagName === "INPUT" ||
    target.tagName === "TEXTAREA" ||
    target.closest("[contenteditable='true']") !== null
  );
}

// Bloqueia o menu de contexto do Chromium/WebView2 (Voltar/Atualizar/Imprimir…)
// preservando copiar/colar em campos editáveis.
window.addEventListener("contextmenu", (event) => {
  if (isEditableTarget(event.target)) {
    return;
  }
  event.preventDefault();
});

// Remove atalhos de navegador sem sentido no app desktop.
window.addEventListener("keydown", (event) => {
  const key = event.key.toLowerCase();
  if ((event.ctrlKey || event.metaKey) && key === "p") {
    event.preventDefault();
    return;
  }
  const runningInTauri = Boolean(
    (window as Window & { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__,
  );
  if (
    runningInTauri &&
    (event.key === "F5" || ((event.ctrlKey || event.metaKey) && key === "r"))
  ) {
    event.preventDefault();
  }
});

const rootElement = document.getElementById("root");

if (rootElement) {
  createRoot(rootElement).render(
    <StrictMode>
      <ErrorBoundary>
        <TvModeProvider>
          <App />
        </TvModeProvider>
      </ErrorBoundary>
    </StrictMode>,
  );
}
