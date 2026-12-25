import { formatDuration } from "./format.ts";
import type {
  AccountName,
  ModelUsage,
  PeriodName,
  PeriodUsage,
  ProviderHistory,
  ProviderName,
  ProviderUsage,
  UsageRow,
  UsageSnapshot,
  WidgetSettings,
} from "./types.ts";

export const ACCOUNTS: readonly AccountName[] = ["Codex", "Claude"];
export const HISTORY_DAYS = 30;

export type Level = "ok" | "low" | "critical" | "empty";
type QuotaDisplay = WidgetSettings["quotaDisplay"];

/** When numbers last arrived. A refresh that failed everywhere does not count. */
export function lastReadingAt(snapshot: UsageSnapshot | null): string | null {
  let latest: string | null = null;
  for (const { updatedAt } of snapshot?.providers ?? []) {
    if (updatedAt !== null && (latest === null || Date.parse(updatedAt) > Date.parse(latest))) {
      latest = updatedAt;
    }
  }
  return latest ?? snapshot?.updatedAt ?? null;
}

export function levelOf(percentLeft: number): Level {
  if (percentLeft <= 0) {
    return "empty";
  }
  if (percentLeft <= 5) {
    return "critical";
  }
  return percentLeft <= 20 ? "low" : "ok";
}

export function shownPercent(percentLeft: number, display: QuotaDisplay): number {
  const left = Math.max(0, Math.min(100, percentLeft));
  // Round what is left, so that both displays always add up to 100, and never
  // round a small rest down to nothing.
  const rounded = left > 0 && left < 1 ? 1 : Math.round(left);
  return display === "left" ? rounded : 100 - rounded;
}

/** Where the meter would stand if the window were used up evenly. */
export function evenPacePercent(row: UsageRow, display: QuotaDisplay): number | null {
  if (row.pace === null) {
    return null;
  }
  const used = row.pace.expectedUsedPercent;
  return display === "left" ? 100 - used : used;
}

export type PaceNote = { text: string; isWarning: boolean };

export function paceNote(row: UsageRow, now: number): PaceNote | null {
  if (row.pace === null || row.percentLeft === null) {
    return null;
  }
  if (row.pace.runsOutAt !== null) {
    const runsOutAt = Date.parse(row.pace.runsOutAt);
    return {
      text:
        runsOutAt > now ? `Runs out in ${formatDuration(runsOutAt - now)}` : "About to run out",
      isWarning: true,
    };
  }
  const reserve = Math.round(row.pace.expectedUsedPercent - (100 - row.percentLeft));
  return { text: reserve >= 2 ? `${reserve}% in reserve` : "On pace", isWarning: false };
}

function isGeneral(row: UsageRow): boolean {
  return row.id === "session" || row.id === "weekly" || row.id === "monthly";
}

export function visibleRows(provider: ProviderUsage, settings: WidgetSettings): UsageRow[] {
  return provider.usageRows.filter(
    (row) =>
      row.percentLeft !== null && !(settings.hideClaudeRoutines && row.id === "claude-routines"),
  );
}

export function headlineRow(provider: ProviderUsage): UsageRow | null {
  const rows = provider.usageRows.filter((row) => row.percentLeft !== null);
  // Snapshots written before 0.2 do not name a headline.
  return rows.find((row) => row.id === provider.headlineId) ?? rows[0] ?? null;
}

/** Without the services that were just turned off. The next reading omits them. */
export function chosenProviders(
  snapshot: UsageSnapshot | null,
  settings: WidgetSettings,
): ProviderUsage[] {
  return (snapshot?.providers ?? []).filter(
    ({ name }) =>
      (name !== "Copilot" || settings.copilot) && (name !== "Antigravity" || settings.antigravity),
  );
}

/**
 * The other window that limits the whole account, if there is one. Where no
 * window does, the fullest of the rest.
 */
export function secondaryRow(provider: ProviderUsage): UsageRow | null {
  const headline = headlineRow(provider);
  if (headline === null) {
    return null;
  }
  const others = provider.usageRows.filter(
    (row) => row.percentLeft !== null && row.id !== headline.id,
  );
  if (isGeneral(headline)) {
    return others.find(isGeneral) ?? null;
  }
  return others.reduce<UsageRow | null>(
    (tightest, row) =>
      tightest === null || (row.percentLeft ?? 0) < (tightest.percentLeft ?? 0) ? row : tightest,
    null,
  );
}

export type Series = { provider: ProviderName; history: ProviderHistory };

export function seriesOf(providers: ProviderUsage[]): Series[] {
  return ACCOUNTS.flatMap((name) => {
    const history = providers.find((provider) => provider.name === name)?.history;
    return history ? [{ provider: name, history }] : [];
  });
}

export function combinedPeriod(series: Series[], period: PeriodName): PeriodUsage {
  const periods = series.map(({ history }) => history[period]);
  const sum = (value: (usage: PeriodUsage) => number): number =>
    periods.reduce((total, usage) => total + value(usage), 0);
  return {
    tokens: sum((usage) => usage.tokens),
    costUSD: sum((usage) => usage.costUSD),
    unpricedTokens: sum((usage) => usage.unpricedTokens),
    models: periods.flatMap((usage) => usage.models),
  };
}

/** The first few models, with the rest added up in one last entry. */
export function topModels(models: ModelUsage[], limit: number): ModelUsage[] {
  if (models.length <= limit) {
    return models;
  }
  const rest = models.slice(limit - 1);
  const priced = rest.filter((model) => model.costUSD !== null);
  return [
    ...models.slice(0, limit - 1),
    {
      model: `${rest.length} more`,
      tokens: rest.reduce((total, model) => total + model.tokens, 0),
      costUSD:
        priced.length === 0
          ? null
          : priced.reduce((total, model) => total + (model.costUSD ?? 0), 0),
    },
  ];
}

export type ChartDay = {
  day: string;
  period: PeriodName;
  tokens: number;
  costUSD: number;
  /** Providers used that day, with their height in percent of the tallest day. */
  parts: { provider: ProviderName; tokens: number; costUSD: number; height: number }[];
};

function shiftDay(day: string, offset: number): string {
  const date = new Date(`${day}T00:00:00Z`);
  date.setUTCDate(date.getUTCDate() + offset);
  return date.toISOString().slice(0, 10);
}

/** One entry per day, oldest first, including days without usage. */
export function chartDays(series: Series[]): ChartDay[] {
  const last = series
    .map(({ history }) => history.asOf)
    .sort()
    .pop();
  if (last === undefined) {
    return [];
  }
  const byDay = series.map(({ provider, history }) => ({
    provider,
    days: new Map(history.daily.map((entry) => [entry.day, entry])),
  }));
  // Costs say more, but models without a price would leave the chart empty.
  const hasCosts = series.some(({ history }) => history.month.costUSD > 0);
  const days = Array.from({ length: HISTORY_DAYS }, (_, index) => {
    const day = shiftDay(last, index - HISTORY_DAYS + 1);
    const age = HISTORY_DAYS - 1 - index;
    const parts = byDay.flatMap(({ provider, days: entries }) => {
      const entry = entries.get(day);
      return entry && entry.tokens > 0
        ? [{ provider, ...entry, height: hasCosts ? entry.costUSD : entry.tokens }]
        : [];
    });
    return {
      day,
      period: (age === 0 ? "today" : age < 7 ? "week" : "month") as PeriodName,
      tokens: parts.reduce((total, part) => total + part.tokens, 0),
      costUSD: parts.reduce((total, part) => total + part.costUSD, 0),
      parts,
    };
  });
  const heightOf = (day: ChartDay): number =>
    day.parts.reduce((total, part) => total + part.height, 0);
  const tallest = Math.max(...days.map(heightOf)) || 1;
  return days.map((day) => ({
    ...day,
    parts: day.parts.map((part) => ({ ...part, height: (part.height / tallest) * 100 })),
  }));
}

/** Whether a day of the chart belongs to the chosen period. */
export function isInPeriod(day: ChartDay, period: PeriodName): boolean {
  return (
    period === "month" ||
    day.period === period ||
    (period === "week" && day.period === "today")
  );
}
