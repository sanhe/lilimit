import type {
  PeriodUsage,
  ProviderHistory,
  ProviderUsage,
  UsageRow,
  UsageSnapshot,
  WidgetSettings,
} from "../src/types.ts";
import type { WidgetState } from "../src/widget-view.ts";

export const NOW = Date.parse("2026-12-25T12:00:00Z");
const MINUTE = 60_000;

export function later(minutes: number): string {
  return new Date(NOW + minutes * MINUTE).toISOString();
}

export const SETTINGS: WidgetSettings = {
  displayMode: "full",
  background: "auto",
  keychainAccess: "allow",
  lowPowerMode: "off",
  hideClaudeRoutines: false,
  hideEmail: false,
  copilot: false,
  antigravity: false,
  checkUpdates: true,
  alerts: false,
  quotaDisplay: "left",
  resetDisplay: "countdown",
  toolbarDisplay: "bars",
  scale: 1,
  windowPosition: null,
};

export function row(id: string, title: string, values: Partial<UsageRow> = {}): UsageRow {
  return {
    id,
    title,
    percentLeft: 60,
    windowMinutes: null,
    resetsAt: null,
    detail: null,
    pace: null,
    ...values,
  };
}

export function period(costUSD: number, tokens: number, unpricedTokens = 0): PeriodUsage {
  return { tokens, costUSD, unpricedTokens, models: [] };
}

export function history(values: Partial<ProviderHistory> = {}): ProviderHistory {
  return {
    asOf: "2026-12-25",
    progress: 1,
    today: period(1, 1_000),
    week: period(7, 7_000),
    month: period(30, 30_000),
    daily: [],
    ...values,
  };
}

export function provider(
  name: ProviderUsage["name"],
  values: Partial<ProviderUsage> = {},
): ProviderUsage {
  return {
    name,
    accountEmail: null,
    planText: null,
    updatedAt: later(-2),
    usageRows: [row("session", "Session"), row("weekly", "Weekly", { percentLeft: 40 })],
    headlineId: "weekly",
    creditsRemaining: null,
    savedResets: null,
    history: null,
    stale: false,
    error: null,
    ...values,
  };
}

export function snapshot(...providers: ProviderUsage[]): UsageSnapshot {
  return { status: "ready", revision: 1, updatedAt: later(-2), providers, error: null };
}

export function state(values: Partial<WidgetState> = {}): WidgetState {
  return {
    settings: SETTINGS,
    snapshot: snapshot(provider("Codex"), provider("Claude")),
    update: null,
    tab: "overview",
    period: "week",
    now: NOW,
    isMac: true,
    isRefreshing: false,
    signingIn: null,
    problem: null,
    ...values,
  };
}
