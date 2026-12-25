import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

import { bindResizeGrip } from "./resize-grip.ts";
import { renderSettings, type SettingsState } from "./settings-view.ts";
import "./styles.css";
import type {
  AccountName,
  AlertPermission,
  PeriodName,
  ProviderAuthStatus,
  ProviderLoginResponse,
  ScaleBounds,
  Tab,
  UpdateStatus,
  UsageSnapshot,
  WidgetSettings,
} from "./types.ts";
import { chartDays, chosenProviders, seriesOf } from "./usage.ts";
import { dayReadout, renderWidget, type Readout } from "./widget-view.ts";

const TICK_MS = 30_000;
const SCALE_STEP = 0.05;

const root = document.querySelector<HTMLDivElement>("#app");
if (!root) {
  throw new Error("Missing #app root");
}
const app = root;
const currentWindow = getCurrentWindow();
const isSettingsWindow = currentWindow.label === "settings";
const isMac = navigator.userAgent.includes("Mac");
const prefersDark = window.matchMedia("(prefers-color-scheme: dark)");

let settings: WidgetSettings = {
  displayMode: "simple",
  background: "auto",
  keychainAccess: "off",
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
let bounds: ScaleBounds = {
  minScale: 0.8,
  maxScale: 2,
  baseWindowSize: { simple: { width: 280, height: 140 }, full: { width: 360, height: 600 } },
};
let snapshot: UsageSnapshot | null = null;
let accounts: ProviderAuthStatus[] | null = null;
let signingIn: AccountName | null = null;
let accountNote: string | null = null;
let alertNote: string | null = null;
let problem: string | null = null;
let version = "";
let update: UpdateStatus | null = null;
let tab: Tab = "overview";
let period: PeriodName = "week";
let isRefreshing = false;
/** The day of the chart that the pointer or the arrow keys are on. */
let chartDay: number | null = null;

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

let shownMarkup = "";

function focusKey(element: Element | null): string | null {
  if (!(element instanceof HTMLElement) || !app.contains(element)) {
    return null;
  }
  const { action, key, value } = element.dataset;
  return action === undefined
    ? "chart" in element.dataset
      ? "[data-chart]"
      : null
    : `[data-action="${action}"]${key ? `[data-key="${key}"]` : ""}${value ? `[data-value="${value}"]` : ""}`;
}

function render(): void {
  const isDark =
    settings.background === "dark" || (settings.background === "auto" && prefersDark.matches);
  document.documentElement.dataset.theme = isDark ? "dark" : "light";

  const markup = (isSettingsWindow ? renderSettings(settingsState()) : renderWidget(widgetState()))
    .markup;
  if (markup === shownMarkup) {
    return;
  }
  // Rebuilding the page must not move the reader or drop the keyboard focus.
  const focused = focusKey(document.activeElement);
  const scrolled = new Map(
    [...app.querySelectorAll<HTMLElement>("[data-scroll]")].map((element) => [
      element.dataset.scroll,
      element.scrollTop,
    ]),
  );
  // Removing a focused chart counts as leaving it.
  const shownDay = chartDay;
  app.innerHTML = markup;
  shownMarkup = markup;
  for (const element of app.querySelectorAll<HTMLElement>("[data-scroll]")) {
    element.scrollTop = scrolled.get(element.dataset.scroll) ?? 0;
  }
  if (focused !== null) {
    app.querySelector<HTMLElement>(focused)?.focus({ preventScroll: true });
  }
  showChartDay(shownDay);
}

function widgetState() {
  return {
    settings,
    snapshot: snapshot && { ...snapshot, providers: chosenProviders(snapshot, settings) },
    update,
    tab,
    period,
    now: Date.now(),
    isMac,
    isRefreshing,
    signingIn,
    problem,
  };
}

function settingsState(): SettingsState {
  return {
    settings,
    minScale: bounds.minScale,
    maxScale: bounds.maxScale,
    version,
    update,
    isMac,
    accounts,
    signingIn,
    accountNote,
    alertNote,
    problem,
  };
}

// ---------------------------------------------------------------------------
// Chart
// ---------------------------------------------------------------------------

let periodReadout: Readout | null = null;

/** Shows one day of the chart in the line above it, or the period again. */
function showChartDay(index: number | null): void {
  const chart = app.querySelector<HTMLElement>("[data-chart]");
  const value = app.querySelector<HTMLElement>("[data-readout] strong");
  const note = app.querySelector<HTMLElement>("[data-readout] span");
  if (!chart || !value || !note) {
    chartDay = null;
    periodReadout = null;
    return;
  }
  const shown = chart.querySelector(".is-active");
  if (!shown) {
    periodReadout = { value: value.textContent ?? "", note: note.textContent ?? "" };
  }
  shown?.classList.remove("is-active");
  const providers = (snapshot?.providers ?? []).filter(
    (provider) => tab === "overview" || provider.name === tab,
  );
  const day = index === null ? undefined : chartDays(seriesOf(providers))[index];
  chartDay = day === undefined ? null : index;
  if (day !== undefined) {
    chart.children[index ?? 0]?.classList.add("is-active");
  }
  const readout = day === undefined ? periodReadout : dayReadout(day);
  value.textContent = readout?.value ?? "";
  note.textContent = readout?.note ?? "";
}

function moveChartDay(step: number): void {
  const count = app.querySelector("[data-chart]")?.children.length ?? 0;
  showChartDay(Math.min(count - 1, Math.max(0, (chartDay ?? count) + step)));
}

function bindChart(): void {
  app.addEventListener("pointermove", (event) => {
    const day = (event.target as Element).closest<HTMLElement>("[data-day]");
    const index = day ? Number(day.dataset.day) : null;
    const isKeyboard = document.activeElement?.matches("[data-chart]") === true;
    if (index !== chartDay && (index !== null || !isKeyboard)) {
      showChartDay(index);
    }
  });
  app.addEventListener("pointerleave", () => {
    if (chartDay !== null) {
      showChartDay(null);
    }
  });
  app.addEventListener("focusout", (event) => {
    if ((event.target as Element).matches("[data-chart]") && chartDay !== null) {
      showChartDay(null);
    }
  });
}

// ---------------------------------------------------------------------------
// Actions
// ---------------------------------------------------------------------------

async function saveSettings(patch: Partial<WidgetSettings>): Promise<void> {
  settings = { ...settings, ...patch };
  problem = null;
  render();
  try {
    settings = await invoke<WidgetSettings>("save_widget_settings", {
      // The backend owns the window position. Sending back an old one could
      // move the window to where it was before the user dragged it.
      settings: { ...settings, windowPosition: null },
    });
  } catch (error) {
    problem = `The settings could not be saved. ${messageOf(error)}`;
  }
  render();
}

async function refresh(): Promise<void> {
  if (isRefreshing) {
    return;
  }
  isRefreshing = true;
  problem = null;
  render();
  try {
    receive(await invoke<UsageSnapshot>("refresh_usage"));
  } catch (error) {
    problem = messageOf(error);
  } finally {
    isRefreshing = false;
    render();
  }
}

/** Events and command results may overtake each other; the newest one wins. */
function receive(next: UsageSnapshot): void {
  if (snapshot === null || next.revision >= snapshot.revision) {
    snapshot = next;
    keepTabValid();
    render();
  }
}

async function signIn(provider: AccountName): Promise<void> {
  if (signingIn !== null) {
    return;
  }
  signingIn = provider;
  problem = null;
  accountNote = `Finish signing in to ${provider} in your browser.`;
  render();
  try {
    const result = await invoke<ProviderLoginResponse>("login_provider", {
      provider: provider.toLowerCase(),
    });
    accounts = result.authStatuses;
    if (result.snapshot) {
      receive(result.snapshot);
    }
    accountNote = result.refreshError === null ? `Signed in to ${provider}.` : null;
    problem =
      result.refreshError === null
        ? null
        : `Signed in to ${provider}, but its limits could not be read. ${result.refreshError}`;
  } catch (error) {
    accountNote = null;
    problem = messageOf(error);
  } finally {
    signingIn = null;
    render();
  }
}

async function loadAccounts(): Promise<void> {
  try {
    accounts = await invoke<ProviderAuthStatus[]>("get_provider_auth_statuses");
  } catch (error) {
    accounts = [];
    problem = messageOf(error);
  }
  render();
}

async function toggleAlerts(): Promise<void> {
  if (settings.alerts) {
    alertNote = null;
    await saveSettings({ alerts: false });
    return;
  }
  let permission: AlertPermission;
  try {
    permission = await invoke<AlertPermission>("request_alert_permission");
  } catch (error) {
    alertNote = messageOf(error);
    render();
    return;
  }
  if (permission === "granted") {
    alertNote = null;
    await saveSettings({ alerts: true });
    return;
  }
  if (permission === "denied") {
    alertNote = "Allow notifications for lilimit in System Settings, then turn this on again.";
  } else {
    alertNote = isMac
      ? "Alerts need lilimit to run as an installed app."
      : "Alerts need notify-send. Install the libnotify-bin package.";
  }
  render();
}

function changeScale(direction: number): void {
  // Whole steps, so that the zoom stays on round numbers after a drag.
  const step = Math.round(settings.scale / SCALE_STEP + direction * 0.51);
  const scale = Math.min(bounds.maxScale, Math.max(bounds.minScale, step * SCALE_STEP));
  void saveSettings({ scale: Math.round(scale * 100) / 100 });
}

function tabs(): Tab[] {
  return ["overview", ...chosenProviders(snapshot, settings).map((provider) => provider.name)];
}

function keepTabValid(): void {
  if (!tabs().includes(tab)) {
    tab = "overview";
  }
}

function selectTab(next: Tab): void {
  if (settings.displayMode === "full" && snapshot?.status === "ready") {
    tab = next;
    chartDay = null;
    render();
  }
}

async function call(command: string, args?: Record<string, unknown>): Promise<void> {
  try {
    await invoke(command, args);
  } catch (error) {
    problem = messageOf(error);
    render();
  }
}

function act(action: string, key: string | undefined, value: string): void {
  switch (action) {
    case "refresh":
      void refresh();
      break;
    case "toggle-size":
      void saveSettings({ displayMode: settings.displayMode === "full" ? "simple" : "full" });
      break;
    case "open-settings":
      void call("show_settings_window");
      break;
    case "hide":
      void call("hide_widget_window");
      break;
    case "close-settings":
      void currentWindow.hide();
      break;
    case "tab":
      selectTab(value as Tab);
      break;
    case "period":
      period = value as PeriodName;
      chartDay = null;
      render();
      break;
    case "sign-in":
      void signIn(value as AccountName);
      break;
    case "allow-keychain":
      void saveSettings({ keychainAccess: "allow" }).then(refresh);
      break;
    case "open-page": {
      const [provider, page] = value.split(":");
      void call("open_provider_page", { provider: provider?.toLowerCase(), page });
      break;
    }
    case "check-update":
      void call("check_for_update");
      break;
    case "install-update":
      void call("install_update");
      break;
    case "open-releases":
      void call("open_release_page");
      break;
    case "set":
      void saveSettings({ [key ?? ""]: value });
      break;
    case "scale":
      changeScale(Number(value));
      break;
    case "toggle":
      if (value === "alerts") {
        void toggleAlerts();
      } else if (value === "keychainAccess") {
        const keychainAccess = settings.keychainAccess === "allow" ? "off" : "allow";
        void saveSettings({ keychainAccess });
      } else if (
        value === "hideEmail" ||
        value === "hideClaudeRoutines" ||
        value === "copilot" ||
        value === "antigravity" ||
        value === "checkUpdates"
      ) {
        void saveSettings({ [value]: !settings[value] });
      }
      break;
  }
}

function onKeydown(event: KeyboardEvent): void {
  const hasModifier = isMac ? event.metaKey : event.ctrlKey;
  if (hasModifier && event.key === "r") {
    // Without this the web view would reload the page.
    event.preventDefault();
    void refresh();
    return;
  }
  if (hasModifier && event.key === ",") {
    event.preventDefault();
    void call("show_settings_window");
    return;
  }
  if (event.metaKey || event.ctrlKey || event.altKey) {
    return;
  }
  if (event.key === "Escape") {
    if (isSettingsWindow) {
      void currentWindow.hide();
    } else if (chartDay !== null) {
      showChartDay(null);
    }
    return;
  }
  const step = event.key === "ArrowLeft" ? -1 : event.key === "ArrowRight" ? 1 : 0;
  const target = event.target as Element;
  if (step !== 0 && target.matches("[data-chart]")) {
    event.preventDefault();
    moveChartDay(step);
  } else if (step !== 0 && target.matches('[role="tab"]')) {
    event.preventDefault();
    const all = tabs();
    selectTab(all[(all.indexOf(tab) + step + all.length) % all.length] ?? tab);
    app.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]')?.focus();
  } else if (!isSettingsWindow) {
    const chosen = tabs()[Number(event.key) - 1];
    if (chosen !== undefined) {
      selectTab(chosen);
    }
  }
}

function bindInput(): void {
  // One listener for everything: the page is rebuilt with every change.
  app.addEventListener("click", (event) => {
    const control = (event.target as Element).closest<HTMLButtonElement>("[data-action]");
    if (control && !control.disabled) {
      act(control.dataset.action ?? "", control.dataset.key, control.dataset.value ?? "");
    }
  });
  app.addEventListener("mousedown", (event) => {
    const target = event.target as Element;
    if (event.button === 0 && target.closest(".bar, .mini, .start") && !target.closest("button")) {
      event.preventDefault();
      void currentWindow.startDragging();
    }
  });
  window.addEventListener("keydown", onKeydown);
  prefersDark.addEventListener("change", render);
}

// ---------------------------------------------------------------------------
// Start
// ---------------------------------------------------------------------------

async function loadBounds(): Promise<void> {
  bounds = await invoke<ScaleBounds>("get_scale_bounds");
}

async function start(): Promise<void> {
  bindInput();
  // Listen first, so that nothing sent while the page loads is missed.
  await listen<WidgetSettings>("settings-changed", (event) => {
    settings = event.payload;
    keepTabValid();
    render();
    // More services make the mini view taller.
    void loadBounds();
  });
  await listen<UpdateStatus>("update-changed", (event) => {
    update = event.payload;
    render();
  });
  settings = await invoke<WidgetSettings>("get_widget_settings");
  update = await invoke<UpdateStatus>("get_update_status");
  await loadBounds();
  render();

  if (isSettingsWindow) {
    version = await getVersion();
    render();
    // The accounts may have changed whenever the window comes back.
    window.addEventListener("focus", () => void loadAccounts());
    await loadAccounts();
    return;
  }

  bindChart();
  bindResizeGrip({
    scale: () => settings.scale,
    bounds: () => bounds,
    baseSize: () => bounds.baseWindowSize[settings.displayMode],
    onEnd: (scale) => {
      settings = { ...settings, scale };
    },
  });
  await listen<UsageSnapshot>("usage-changed", (event) => receive(event.payload));
  receive(await invoke<UsageSnapshot>("get_usage_snapshot"));
  // Countdowns and the age of the data move on between readings.
  window.setInterval(render, TICK_MS);
  // Some WebKitGTK builds forget a zoom that was set before the page loaded.
  await invoke("reapply_widget_scale");
}

start().catch((error: unknown) => {
  problem = messageOf(error);
  render();
});
