import { Html } from "./html.ts";

function icon(paths: string): Html {
  return new Html(
    `<svg viewBox="0 0 16 16" aria-hidden="true" focusable="false">${paths}</svg>`,
  );
}

export const REFRESH = icon('<path d="M13 8a5 5 0 1 1-1.5-3.6M13 2v3h-3"/>');
export const EXPAND = icon('<path d="M9.5 3H13v3.5M13 3 9 7M6.5 13H3V9.5M3 13l4-4"/>');
export const COLLAPSE = icon('<path d="M13 6.5H9.5V3M9.5 6.5 13.5 2.5M3 9.5h3.5V13M6.5 9.5l-4 4"/>');
export const SETTINGS = icon(
  '<path d="M2.5 5h6M12 5h1.5M2.5 11H4M7.5 11h6"/><circle cx="10.2" cy="5" r="1.7"/><circle cx="5.8" cy="11" r="1.7"/>',
);
export const HIDE = icon('<path d="M3.5 8h9"/>');
export const CLOSE = icon('<path d="m4 4 8 8M12 4l-8 8"/>');
