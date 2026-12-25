import type { WidgetSettings } from "./types.ts";

const MINUTE_MS = 60_000;
const DAY_MS = 24 * 60 * MINUTE_MS;

// The interface is in English, but the clock follows the system (12 or 24 h).
const HOUR_CYCLE = new Intl.DateTimeFormat(undefined, { hour: "numeric" }).resolvedOptions()
  .hourCycle;

function dateFormat(options: Intl.DateTimeFormatOptions): Intl.DateTimeFormat {
  return new Intl.DateTimeFormat("en-US", { ...options, hourCycle: HOUR_CYCLE });
}

const TIME = dateFormat({ hour: "numeric", minute: "2-digit" });
const WEEKDAY = dateFormat({ weekday: "short" });
const DATE = dateFormat({ month: "short", day: "numeric" });

/** `2d 4h`, `3h 12m`, `8m`. Rounds up, so it never says 0m too early. */
export function formatDuration(ms: number): string {
  const total = Math.max(1, Math.ceil(ms / MINUTE_MS));
  const days = Math.floor(total / 1440);
  const hours = Math.floor(total / 60) % 24;
  const minutes = total % 60;
  if (days > 0) {
    return hours > 0 ? `${days}d ${hours}h` : `${days}d`;
  }
  if (hours > 0) {
    return minutes > 0 ? `${hours}h ${minutes}m` : `${hours}h`;
  }
  return `${minutes}m`;
}

function startOfDay(time: number): number {
  return new Date(time).setHours(0, 0, 0, 0);
}

/** `14:30` today, `Thu 14:30` within a week, `Jan 5, 14:30` otherwise. */
export function formatClock(time: number, now: number): string {
  // Rounded, because days are 23 or 25 hours long when the clocks change.
  const days = Math.round((startOfDay(time) - startOfDay(now)) / DAY_MS);
  const clock = TIME.format(time);
  if (days === 0) {
    return clock;
  }
  return days > 0 && days < 7
    ? `${WEEKDAY.format(time)} ${clock}`
    : `${DATE.format(time)}, ${clock}`;
}

export function formatReset(
  resetsAt: string | null,
  display: WidgetSettings["resetDisplay"],
  now: number,
): string | null {
  const time = resetsAt === null ? Number.NaN : Date.parse(resetsAt);
  if (!Number.isFinite(time)) {
    return null;
  }
  if (time <= now) {
    // Old numbers stay visible while the provider cannot be read.
    return now - time < 10 * MINUTE_MS ? "Resetting now" : "Has reset since";
  }
  return display === "clock"
    ? `Resets ${formatClock(time, now)}`
    : `Resets in ${formatDuration(time - now)}`;
}

/** `Updated just now`, `Updated 4m ago`, or the date when it is an old one. */
export function formatUpdated(updatedAt: string | null, now: number): string {
  const time = updatedAt === null ? Number.NaN : Date.parse(updatedAt);
  if (!Number.isFinite(time)) {
    return "Not updated yet";
  }
  const minutes = Math.floor((now - time) / MINUTE_MS);
  if (minutes < 1) {
    return "Updated just now";
  }
  if (minutes < 60) {
    return `Updated ${minutes}m ago`;
  }
  return now - time < DAY_MS
    ? `Updated ${Math.floor(minutes / 60)}h ago`
    : `Updated ${DATE.format(time)}`;
}

export function formatMoney(usd: number): string {
  // Cents stop mattering in larger sums, and the room is needed.
  const digits = usd >= 1000 ? 0 : 2;
  if (usd > 0 && usd < 0.01) {
    return "<$0.01";
  }
  return `$${usd.toLocaleString("en-US", {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
  })}`;
}

/** `950`, `45K`, `1.2M`, `312M`, `4.5B`. */
export function formatTokens(tokens: number): string {
  for (const [size, unit] of [
    [1e9, "B"],
    [1e6, "M"],
    [1e3, "K"],
  ] as const) {
    // 999,600 is 1.0M, not 1000K.
    if (tokens >= size * 0.9995) {
      const value = tokens / size;
      return `${value < 9.95 ? value.toFixed(1) : Math.round(value)}${unit}`;
    }
  }
  return String(Math.round(tokens));
}

/** `Dec 21` for a moment, in local time. */
export function formatDate(moment: string): string {
  return DATE.format(new Date(moment));
}

/** `Dec 21` for a `YYYY-MM-DD` day. */
export function formatDay(day: string): string {
  return DATE.format(new Date(`${day}T12:00:00`));
}

function capitalize(word: string): string {
  return word.charAt(0).toUpperCase() + word.slice(1);
}

/** `claude-opus-5-6` is Opus 5.6 and `gpt-6.3-astra` is GPT-6.3 Astra. */
export function formatModel(model: string): string {
  const claude = /^claude-([a-z]+)-(\d+)(?:-(\d{1,2}))?$/.exec(model);
  if (claude) {
    const [, family = "", major = "", minor] = claude;
    return `${capitalize(family)} ${minor === undefined ? major : `${major}.${minor}`}`;
  }
  const gpt = /^gpt-([\d.]+)((?:-[a-z]+)*)$/.exec(model);
  if (gpt) {
    const [, version = "", names = ""] = gpt;
    return [`GPT-${version}`, ...names.split("-").filter(Boolean).map(capitalize)].join(" ");
  }
  return model === "codex-auto-review" ? "Auto review" : model;
}

/** The system-wide shortcut that shows or hides the widget. */
export function toggleShortcut(isMac: boolean): string {
  return isMac ? "⇧⌘L" : "Ctrl+Shift+L";
}
