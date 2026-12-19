/**
 * Limpeza defensiva do documento ao sair de leitores/players em tela cheia.
 *
 * Alguns WebViews (especialmente no Android/Windows) mantêm estilos residuais
 * no `<body>`/`<html>` ou o elemento raiz em fullscreen após a desmontagem do
 * componente, deixando a rota seguinte preta até um reload (F5). Removemos
 * apenas propriedades/classes conhecidas usadas por overlays/leitores, sem
 * tocar nas variáveis globais do app (`--app-height`, tema, etc.).
 */

const RESIDUAL_PROPERTIES = [
  "overflow",
  "overflow-x",
  "overflow-y",
  "position",
  "background",
  "background-color",
  "background-image",
  "filter",
  "z-index",
  "pointer-events",
  "touch-action",
  "height",
  "width",
  "inset",
];

const RESIDUAL_CLASSES = [
  "reader-open",
  "book-reader-open",
  "modal-open",
  "no-scroll",
  "overflow-hidden",
];

function clearResidualElementState(element: HTMLElement | null): void {
  if (!element) {
    return;
  }
  for (const property of RESIDUAL_PROPERTIES) {
    element.style.removeProperty(property);
  }
  for (const className of RESIDUAL_CLASSES) {
    element.classList.remove(className);
  }
}

export function exitFullscreenIfActive(): void {
  try {
    if (typeof document !== "undefined" && document.fullscreenElement) {
      void document.exitFullscreen?.().catch(() => undefined);
    }
  } catch {
    // WebView sem suporte à Fullscreen API.
  }
}

export function cleanupReaderDocumentState(): void {
  if (typeof document === "undefined") {
    return;
  }
  exitFullscreenIfActive();
  clearResidualElementState(document.body);
  clearResidualElementState(document.documentElement);
}
