/** Markup that is safe to insert as it is. */
export class Html {
  readonly markup: string;

  constructor(markup: string) {
    this.markup = markup;
  }
}

type Part = Html | string | number | null | undefined | false | Part[];

const ESCAPES: Record<string, string> = {
  "&": "&amp;",
  "<": "&lt;",
  ">": "&gt;",
  '"': "&quot;",
  "'": "&#39;",
};

function toMarkup(part: Part): string {
  if (part instanceof Html) {
    return part.markup;
  }
  if (Array.isArray(part)) {
    return part.map(toMarkup).join("");
  }
  if (part === null || part === undefined || part === false) {
    return "";
  }
  return String(part).replace(/[&<>"']/g, (character) => ESCAPES[character] ?? character);
}

/**
 * Builds markup and escapes everything inserted into it, except other `html`
 * results. Account names, model names, and error messages come from outside.
 */
export function html(strings: TemplateStringsArray, ...parts: Part[]): Html {
  return new Html(
    strings.reduce((markup, text, index) => markup + toMarkup(parts[index - 1]) + text),
  );
}
