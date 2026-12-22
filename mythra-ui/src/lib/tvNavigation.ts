export const TV_FOCUSABLE_SELECTOR = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled]):not([type='hidden'])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "[tabindex]:not([tabindex='-1'])",
  "[data-focusable='true']",
].join(",");

export function isTvEditableTarget(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) {
    return false;
  }
  return (
    target.isContentEditable ||
    target.tagName === "INPUT" ||
    target.tagName === "TEXTAREA" ||
    target.tagName === "SELECT" ||
    target.closest("[contenteditable='true']") !== null
  );
}

export function isVisibleTvFocusable(element: HTMLElement): boolean {
  if (element.hidden || element.closest("[aria-hidden='true']")) {
    return false;
  }
  if (element instanceof HTMLButtonElement && element.disabled) {
    return false;
  }
  if (element.getClientRects().length === 0) {
    return false;
  }
  const style = window.getComputedStyle(element);
  return (
    style.display !== "none" &&
    style.visibility !== "hidden" &&
    style.visibility !== "collapse"
  );
}

export function collectTvFocusable(root: ParentNode = document): HTMLElement[] {
  const elements = Array.from(root.querySelectorAll<HTMLElement>(TV_FOCUSABLE_SELECTOR));
  return elements.filter(
    (element) =>
      element.tabIndex >= 0 &&
      element.getAttribute("data-tv-ignore-focus") !== "true" &&
      isVisibleTvFocusable(element),
  );
}

export function focusTvElement(element: HTMLElement): void {
  try {
    element.focus({ preventScroll: true });
  } catch {
    element.focus();
  }

  // Fileiras horizontais centralizam o card; nos demais casos mantém o
  // elemento visível no container imediato. Uma única chamada evita
  // rolagens concorrentes entre horizontal e vertical.
  const inRow = element.closest<HTMLElement>("[data-tv-row-track='true']") !== null;
  try {
    element.scrollIntoView({
      behavior: "smooth",
      block: "nearest",
      inline: inRow ? "center" : "nearest",
    });
  } catch {
    element.scrollIntoView();
  }
}

export function findFocusableInDirection(
  current: HTMLElement,
  key: string,
  candidates: HTMLElement[],
): HTMLElement | null {
  const currentRect = current.getBoundingClientRect();
  const currentX = currentRect.left + currentRect.width / 2;
  const currentY = currentRect.top + currentRect.height / 2;
  let best: HTMLElement | null = null;
  let bestScore = Number.POSITIVE_INFINITY;

  for (const candidate of candidates) {
    if (candidate === current) {
      continue;
    }
    const rect = candidate.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      continue;
    }
    const x = rect.left + rect.width / 2;
    const y = rect.top + rect.height / 2;
    const dx = x - currentX;
    const dy = y - currentY;
    let primary: number;
    let secondary: number;

    switch (key) {
      case "ArrowLeft":
        if (dx >= -2) continue;
        primary = -dx;
        secondary = Math.abs(dy);
        break;
      case "ArrowRight":
        if (dx <= 2) continue;
        primary = dx;
        secondary = Math.abs(dy);
        break;
      case "ArrowUp":
        if (dy >= -2) continue;
        primary = -dy;
        secondary = Math.abs(dx);
        break;
      case "ArrowDown":
        if (dy <= 2) continue;
        primary = dy;
        secondary = Math.abs(dx);
        break;
      default:
        continue;
    }

    // Favorece alinhamento na direção principal e penaliza desvios laterais.
    const score = primary + secondary * 2.4;
    if (score < bestScore) {
      bestScore = score;
      best = candidate;
    }
  }

  return best;
}
