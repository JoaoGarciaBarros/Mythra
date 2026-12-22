import { useEffect } from "react";

import {
  collectTvFocusable,
  findFocusableInDirection,
  focusTvElement,
  isTvEditableTarget,
  TV_FOCUSABLE_SELECTOR,
} from "../lib/tvNavigation";

const ARROW_KEYS = new Set(["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"]);

/**
 * Navegação global por D-Pad quando o Modo TV está ativo.
 *
 * Setas movem o foco espacialmente entre elementos visíveis; Enter ativa
 * elementos focáveis customizados; Escape/Backspace disparam o mesmo evento
 * de Voltar usado pelo Android (`mythra:android-back`).
 */
export function useTvDpadNavigation(active: boolean, routeKey: string): void {
  useEffect(() => {
    if (!active) {
      return;
    }

    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) {
        return;
      }
      const target = event.target;

      if (event.key === "Escape" || event.key === "Backspace") {
        if (isTvEditableTarget(target)) {
          return;
        }

        // 1) Modal/overlay aberto: fecha o overlay antes de qualquer navegação.
        const dialog = document.querySelector<HTMLElement>(
          "[role='dialog'][aria-modal='true'], [data-tv-overlay='true']",
        );
        if (dialog) {
          const closeBtn = dialog.querySelector<HTMLElement>(
            "[data-tv-overlay-close='true'], [aria-label='Fechar'], [aria-label='Fechar player']",
          );
          event.preventDefault();
          event.stopImmediatePropagation();
          closeBtn?.click();
          return;
        }

        // 2) Player/controles/fullscreen tratam o evento antes (preventDefault).
        const backEvent = new Event("mythra:android-back", { cancelable: true });
        const handled = !window.dispatchEvent(backEvent);
        if (handled) {
          event.preventDefault();
          return;
        }

        // 3) Tela de detalhes/player sem handler próprio: volta para a tela anterior.
        if (window.location.hash.startsWith("#/watch/")) {
          event.preventDefault();
          let previous = "";
          try {
            previous = window.sessionStorage.getItem("mythra-tv-return-hash") ?? "";
          } catch {
            previous = "";
          }
          window.location.hash = previous && previous !== "#" ? previous : "#/";
          return;
        }

        // 4) Foco no conteúdo (ou sem foco): leva direto para a TvSidebar.
        const sidebar = document.querySelector<HTMLElement>("[data-tv-sidebar='true']");
        const activeElement =
          document.activeElement instanceof HTMLElement ? document.activeElement : null;
        if (sidebar && (!activeElement || !sidebar.contains(activeElement))) {
          const sidebarTarget =
            sidebar.querySelector<HTMLElement>("[data-tv-sidebar-active='true']") ??
            sidebar.querySelector<HTMLElement>("[data-tv-sidebar-nav='true']");
          if (sidebarTarget) {
            event.preventDefault();
            focusTvElement(sidebarTarget);
            return;
          }
        }

        // 5) Em outra rota (quando o foco já está na sidebar), volta para a Home.
        if (
          window.location.hash &&
          window.location.hash !== "#/" &&
          window.location.hash !== "#"
        ) {
          event.preventDefault();
          window.location.hash = "#/";
        }
        return;
      }

      if (isTvEditableTarget(target)) {
        return;
      }
      if (
        target instanceof HTMLElement &&
        target.closest(".player-shell") &&
        !target.closest(".player-controls")
      ) {
        // O player trata setas/Enter/Espaço diretamente.
        return;
      }

      if (ARROW_KEYS.has(event.key)) {
        const overlay = document.querySelector<HTMLElement>(
          "[role='dialog'][aria-modal='true'], [data-tv-overlay='true']",
        );
        const focusRoot: ParentNode = overlay ?? document;
        const focusables = collectTvFocusable(focusRoot);
        if (focusables.length === 0) {
          return;
        }
        const activeElement =
          document.activeElement instanceof HTMLElement ? document.activeElement : null;
        if (
          !activeElement ||
          activeElement === document.body ||
          !focusables.includes(activeElement)
        ) {
          event.preventDefault();
          focusTvElement(focusables[0]);
          return;
        }
        const next = findFocusableInDirection(activeElement, event.key, focusables);
        if (next) {
          event.preventDefault();
          focusTvElement(next);
        }
        return;
      }

      if (event.key === "Enter") {
        const activeElement =
          document.activeElement instanceof HTMLElement ? document.activeElement : null;
        if (
          activeElement &&
          activeElement !== document.body &&
          activeElement.matches(TV_FOCUSABLE_SELECTOR) &&
          !["BUTTON", "A", "INPUT", "SELECT", "TEXTAREA"].includes(activeElement.tagName)
        ) {
          event.preventDefault();
          activeElement.click();
          return;
        }
        if (!activeElement || activeElement === document.body) {
          const first = collectTvFocusable()[0];
          if (first) {
            event.preventDefault();
            focusTvElement(first);
          }
        }
      }
    };

    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [active]);

  useEffect(() => {
    if (!active) {
      return;
    }
    const timer = window.setTimeout(() => {
      const activeElement =
        document.activeElement instanceof HTMLElement ? document.activeElement : null;
      const activeInSidebar = Boolean(activeElement?.closest("[data-tv-sidebar='true']"));
      const preferred = document.querySelector<HTMLElement>("[data-tv-autofocus='true']");
      if (preferred && preferred.tabIndex >= 0) {
        focusTvElement(preferred);
        return;
      }
      if (
        activeElement &&
        activeElement !== document.body &&
        activeElement.isConnected &&
        activeElement.tabIndex >= 0 &&
        !activeInSidebar
      ) {
        return;
      }
      const mainFocusable = collectTvFocusable(document.querySelector("main") ?? document);
      const fallback = mainFocusable[0] ?? collectTvFocusable()[0];
      if (fallback) {
        focusTvElement(fallback);
      }
    }, 140);
    return () => window.clearTimeout(timer);
  }, [active, routeKey]);
}
