// Mirrors of what the Rust backend sends. Field names follow its serde output.

/** Providers that lilimit can sign in to and whose sessions it can count. */
export type AccountName = "Codex" | "Claude";
/** Services whose own command-line tool is asked for the limits. */
export type ServiceName = "Copilot" | "Antigravity";
export type ProviderName = AccountName | ServiceName;
export type PeriodName = "today" | "week" | "month";
export type Tab = "overview" | ProviderName;

export type WidgetSettings = {
  displayMode: "simple" | "full";
  background: "auto" | "dark" | "light";
  keychainAccess: "off" | "allow";
  lowPowerMode: "off" | "on" | "automatic";
  hideClaudeRoutines: boolean;
  hideEmail: boolean;
  copilot: boolean;
  antigravity: boolean;
  checkUpdates: boolean;
  alerts: boolean;
  quotaDisplay: "left" | "used";
  resetDisplay: "countdown" | "clock";
  toolbarDisplay: "text" | "bars";
  scale: number;
  windowPosition: { x: number; y: number } | null;
};

export type UsageRow = {
  id: string;
  title: string;
  percentLeft: number | null;
  windowMinutes: number | null;
  resetsAt: string | null;
  detail: string | null;
  pace: { expectedUsedPercent: number; runsOutAt: string | null } | null;
};

export type ModelUsage = { model: string; tokens: number; costUSD: number | null };

export type PeriodUsage = {
  tokens: number;
  costUSD: number;
  unpricedTokens: number;
  models: ModelUsage[];
};

export type ProviderHistory = {
  /** The local day that "today" stands for, as YYYY-MM-DD. */
  asOf: string;
  /** Share of the session logs read so far, 0 to 1. */
  progress: number;
  today: PeriodUsage;
  week: PeriodUsage;
  month: PeriodUsage;
  daily: { day: string; tokens: number; costUSD: number }[];
};

export type ProviderUsage = {
  name: ProviderName;
  accountEmail: string | null;
  planText: string | null;
  updatedAt: string | null;
  usageRows: UsageRow[];
  headlineId: string | null;
  creditsRemaining: number | null;
  savedResets: { available: number; nextExpiry: string | null } | null;
  history: ProviderHistory | null;
  stale: boolean;
  error: string | null;
};

export type UsageSnapshot = {
  status: "ready" | "missing";
  revision: number;
  updatedAt: string | null;
  providers: ProviderUsage[];
  error: string | null;
};

export type ProviderAuthStatus = {
  provider: AccountName;
  cliAvailable: boolean;
  loggedIn: boolean;
  accountEmail: string | null;
  planText: string | null;
  detail: string;
};

export type ProviderLoginResponse = {
  authStatuses: ProviderAuthStatus[];
  snapshot: UsageSnapshot | null;
  refreshError: string | null;
};

export type UpdateStatus = {
  /** False in builds without the public key that updates are checked against. */
  isSupported: boolean;
  /** Otherwise the release page is opened. */
  canInstall: boolean;
  phase: "idle" | "checking" | "installing";
  /** The newer version, once one was found. */
  version: string | null;
  isChecked: boolean;
  error: string | null;
};

export type AlertPermission = "granted" | "denied" | "unavailable";

export type ScaleBounds = {
  minScale: number;
  maxScale: number;
  baseWindowSize: Record<WidgetSettings["displayMode"], { width: number; height: number }>;
};
