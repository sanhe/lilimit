import {
  formatDate,
  formatDay,
  formatModel,
  formatMoney,
  formatReset,
  formatTokens,
  formatUpdated,
  toggleShortcut,
} from "./format.ts";
import { html, type Html } from "./html.ts";
import * as icons from "./icons.ts";
import type {
  AccountName,
  PeriodName,
  PeriodUsage,
  ProviderName,
  ProviderUsage,
  Tab,
  UpdateStatus,
  UsageRow,
  UsageSnapshot,
  WidgetSettings,
} from "./types.ts";
import {
  ACCOUNTS,
  chartDays,
  combinedPeriod,
  evenPacePercent,
  headlineRow,
  lastReadingAt,
  isInPeriod,
  levelOf,
  paceNote,
  secondaryRow,
  seriesOf,
  shownPercent,
  topModels,
  visibleRows,
  type ChartDay,
  type Series,
} from "./usage.ts";

export type WidgetState = {
  settings: WidgetSettings;
  snapshot: UsageSnapshot | null;
  update: UpdateStatus | null;
  tab: Tab;
  period: PeriodName;
  now: number;
  isMac: boolean;
  isRefreshing: boolean;
  signingIn: AccountName | null;
  /** Something the user just tried did not work. */
  problem: string | null;
};

const PERIODS: { name: PeriodName; label: string }[] = [
  { name: "today", label: "Today" },
  { name: "week", label: "7 days" },
  { name: "month", label: "30 days" },
];
const MAX_MODELS = 6;

export function renderWidget(state: WidgetState): Html {
  if (state.snapshot?.status !== "ready") {
    return renderStart(state);
  }
  return state.settings.displayMode === "full" ? renderFull(state) : renderMini(state);
}

// ---------------------------------------------------------------------------
// Shared parts
// ---------------------------------------------------------------------------

function renderControls(state: WidgetState): Html {
  const isFull = state.settings.displayMode === "full";
  const refresh = state.isRefreshing ? "Refreshing" : "Refresh";
  const resize = isFull ? "Show the mini view" : "Show details";
  return html`<div class="controls">
    <button type="button" class="icon${state.isRefreshing && " is-spinning"}" data-action="refresh" title="${refresh}" aria-label="${refresh}">${icons.REFRESH}</button>
    <button type="button" class="icon" data-action="toggle-size" title="${resize}" aria-label="${resize}">${isFull ? icons.COLLAPSE : icons.EXPAND}</button>
    <button type="button" class="icon" data-action="open-settings" title="Settings" aria-label="Settings">${icons.SETTINGS}</button>
    <button type="button" class="icon" data-action="hide" title="Hide widget (${toggleShortcut(state.isMac)})" aria-label="Hide widget">${icons.HIDE}</button>
  </div>`;
}

/**
 * The bar is what is left (or used). The notch is where the bar would end if
 * the window were used up evenly, so the gap between them is the pace.
 */
function renderMeter(row: UsageRow, state: WidgetState): Html {
  const left = row.percentLeft ?? 0;
  const display = state.settings.quotaDisplay;
  const percent = shownPercent(left, display);
  const even = evenPacePercent(row, display);
  const title =
    even === null ? null : `Even use would be at ${Math.round(even)}% ${display} by now`;
  return html`<div class="meter" role="meter" aria-label="${row.title}, percent ${display}" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${percent}"${title !== null && html` title="${title}"`}>
    <i class="meter-fill" style="width:${percent}%"></i>
    ${even !== null && html`<i class="meter-notch" style="left:${even.toFixed(1)}%"></i>`}
  </div>`;
}

function signInButton(name: AccountName, state: WidgetState, label = "Sign in"): Html {
  const isWaiting = state.signingIn === name;
  return html`<button type="button" class="button" data-action="sign-in" data-value="${name}"${state.signingIn !== null && html` disabled`}>${isWaiting ? "Finish in your browser" : label}</button>`;
}

function allowKeychainButton(label: string): Html {
  return html`<button type="button" class="button" data-action="allow-keychain">${label}</button>`;
}

function needsKeychain(name: ProviderName, state: WidgetState): boolean {
  return state.isMac && name === "Claude" && state.settings.keychainAccess === "off";
}

const IS_OFFLINE = /sending request|decoding response|timed out|timeout|connect|network|dns|HTTP 5/i;
const IS_SIGNED_OUT = /credential|oauth|auth\.json|api-key|unauthorized|log in|authenticate/i;

function isAccount(name: ProviderName): name is AccountName {
  return ACCOUNTS.some((account) => account === name);
}

export type ErrorNote = { text: string; action: Html | null };

/** Turns a collector error into what it means and what to do about it. */
export function errorNote(name: ProviderName, error: string, state: WidgetState): ErrorNote {
  if (needsKeychain(name, state) && /not found/i.test(error)) {
    return {
      text: "Claude Code keeps its sign-in in the Keychain.",
      action: allowKeychainButton("Allow reading it"),
    };
  }
  const limited = /rate limited(?:; retry ([^;]+))?/.exec(error);
  if (limited) {
    const retry = limited[1] === undefined ? "" : ` Next try ${limited[1]}.`;
    return { text: `${name} asked to check less often.${retry}`, action: null };
  }
  // Errors of the other services already say what to do.
  if (isAccount(name) && IS_SIGNED_OUT.test(error)) {
    return { text: `Sign in to ${name} to see its limits.`, action: signInButton(name, state) };
  }
  if (IS_OFFLINE.test(error)) {
    return { text: `${name} cannot be reached right now. lilimit keeps trying.`, action: null };
  }
  return { text: error, action: null };
}

function planOf(provider: ProviderUsage): string {
  return provider.planText ?? "";
}

// ---------------------------------------------------------------------------
// Before the first reading
// ---------------------------------------------------------------------------

function renderStart(state: WidgetState): Html {
  const error = state.problem ?? state.snapshot?.error ?? null;
  const size = state.settings.displayMode === "full" ? "full" : "mini";
  if (error === null || state.isRefreshing) {
    return html`<main class="start ${size}">
      ${renderControls(state)}
      <p class="start-title">Reading your limits</p>
    </main>`;
  }
  if (!IS_SIGNED_OUT.test(error)) {
    return html`<main class="start ${size}">
      ${renderControls(state)}
      <p class="start-title">${IS_OFFLINE.test(error) ? "No connection" : "Your limits could not be read"}</p>
      <p class="start-note" title="${error}">${IS_OFFLINE.test(error) ? "lilimit keeps trying." : error}</p>
    </main>`;
  }
  return html`<main class="start ${size}">
    ${renderControls(state)}
    <p class="start-title">Connect your accounts</p>
    <div class="start-actions" title="${error}">
      ${ACCOUNTS.map((name) =>
        needsKeychain(name, state)
          ? allowKeychainButton(`Read ${name} sign-in`)
          : signInButton(name, state, `Sign in to ${name}`),
      )}
    </div>
    <p class="start-note">${needsKeychain("Claude", state) ? "Claude Code keeps its sign-in in the Keychain." : "Signing in happens in your browser."}</p>
  </main>`;
}

// ---------------------------------------------------------------------------
// Mini view
// ---------------------------------------------------------------------------

function renderMini(state: WidgetState): Html {
  const providers = state.snapshot?.providers ?? [];
  return html`<main class="mini">
    ${providers.map((provider) => renderGauge(provider, state))}
    ${
      state.problem !== null
        ? html`<p class="mini-age is-warning" role="alert" title="${state.problem}">${state.problem}</p>`
        : html`<p class="mini-age quiet">${state.isRefreshing ? "Refreshing" : formatUpdated(lastReadingAt(state.snapshot), state.now)}</p>`
    }
    ${renderControls(state)}
  </main>`;
}

function renderGauge(provider: ProviderUsage, state: WidgetState): Html {
  const row = headlineRow(provider);
  if (row === null || row.percentLeft === null) {
    const note = errorNote(provider.name, provider.error ?? "No limits reported.", state);
    return html`<section class="gauge" data-provider="${provider.name}">
      <h2>${provider.name}</h2>
      <p class="gauge-problem" title="${provider.error}">${note.text}</p>
      ${note.action}
    </section>`;
  }
  const { quotaDisplay, resetDisplay } = state.settings;
  const pace = paceNote(row, state.now);
  const second = secondaryRow(provider);
  return html`<section class="gauge" data-provider="${provider.name}" data-level="${levelOf(row.percentLeft)}">
    <h2 class="split">${provider.name} <span class="quiet" title="${row.title}">${gaugeLabel(row.title)}</span></h2>
    <p class="gauge-value"><strong>${shownPercent(row.percentLeft, quotaDisplay)}%</strong> ${quotaDisplay}</p>
    ${renderMeter(row, state)}
    <p>${formatReset(row.resetsAt, resetDisplay, state.now)}</p>
    ${
      // There is room for one more line, so the most pressing news wins.
      provider.stale
        ? html`<p class="is-warning" title="${provider.error}">${formatUpdated(provider.updatedAt, state.now)}</p>`
        : pace?.isWarning
          ? html`<p class="is-warning">${pace.text}</p>`
          : second !== null && second.percentLeft !== null
            ? html`<p>${second.title} ${shownPercent(second.percentLeft, quotaDisplay)}%</p>`
            : pace !== null && html`<p>${pace.text}</p>`
    }
  </section>`;
}

// ---------------------------------------------------------------------------
// Full view
// ---------------------------------------------------------------------------

function renderFull(state: WidgetState): Html {
  const snapshot = state.snapshot;
  const providers = snapshot?.providers ?? [];
  const selected = providers.find((provider) => provider.name === state.tab);
  return html`<main class="full">
    <header class="bar">
      <p>${state.isRefreshing ? "Refreshing" : formatUpdated(lastReadingAt(snapshot), state.now)}</p>
      ${renderControls(state)}
    </header>
    <div class="tabs" role="tablist" aria-label="Views">
      ${renderTab("overview", null, state)}
      ${providers.map((provider) =>
        // More names than this leave no room for their numbers.
        renderTab(provider.name, providers.length > 2 ? null : provider, state),
      )}
    </div>
    <div class="scroll" role="tabpanel" data-scroll="${state.tab}">
      ${state.problem !== null && html`<p class="notice" role="alert">${state.problem}</p>`}
      ${state.update !== null && state.update.version !== null && renderUpdate(state.update)}
      ${selected ? renderProvider(selected, state) : renderOverview(providers, state)}
    </div>
  </main>`;
}

function renderUpdate({ version, phase, error, canInstall }: UpdateStatus): Html {
  const byHand = error !== null || !canInstall;
  const isInstalling = phase === "installing";
  return html`<div class="notice" role="status">
    <p>${error ?? `lilimit ${version} is available.`}</p>
    <button type="button" class="button" data-action="${byHand ? "open-releases" : "install-update"}"${isInstalling && html` disabled`}>${isInstalling ? "Installing" : byHand ? "Download it" : "Install and restart"}</button>
  </div>`;
}

/** What fits next to the name. The whole title is in the tooltip. */
function gaugeLabel(title: string): string {
  const label = title.toLowerCase();
  return label.length > 12 ? label.slice(label.lastIndexOf(" ") + 1) : label;
}

function renderTab(tab: Tab, provider: ProviderUsage | null, state: WidgetState): Html {
  const row = provider === null ? null : headlineRow(provider);
  const isSelected = state.tab === tab;
  return html`<button type="button" class="tab" role="tab" data-action="tab" data-value="${tab}" data-provider="${tab}" aria-selected="${isSelected ? "true" : "false"}">
    <span class="tab-line">${tab === "overview" ? "Overview" : tab}${
      row !== null &&
      row.percentLeft !== null &&
      html` <strong>${shownPercent(row.percentLeft, state.settings.quotaDisplay)}%</strong>`
    }</span>
  </button>`;
}

function renderRow(row: UsageRow, state: WidgetState): Html {
  const { quotaDisplay, resetDisplay } = state.settings;
  const left = row.percentLeft ?? 0;
  const pace = paceNote(row, state.now);
  const reset = formatReset(row.resetsAt, resetDisplay, state.now);
  const other = formatReset(
    row.resetsAt,
    resetDisplay === "clock" ? "countdown" : "clock",
    state.now,
  );
  const hasNote = row.detail !== null || reset !== null || pace !== null;
  return html`<div class="window" data-level="${levelOf(left)}">
    <p class="split"><span>${row.title}</span><span><strong>${shownPercent(left, quotaDisplay)}%</strong> ${quotaDisplay}</span></p>
    ${renderMeter(row, state)}
    ${
      hasNote &&
      html`<p class="split quiet">
        <span${other !== null && html` title="${other}"`}>${row.detail}${row.detail !== null && reset !== null && ". "}${reset}</span>
        ${pace !== null && html`<span class="${pace.isWarning ? "is-warning" : ""}">${pace.text}</span>`}
      </p>`
    }
  </div>`;
}

function renderProblem(provider: ProviderUsage, state: WidgetState): Html | null {
  if (provider.error === null) {
    return null;
  }
  const note = errorNote(provider.name, provider.error, state);
  const isOld = provider.usageRows.length > 0;
  return html`<div class="notice" title="${provider.error}">
    <p>${note.text}${isOld && ` These numbers are from ${formatUpdated(provider.updatedAt, state.now).replace("Updated ", "")}.`}</p>
    ${note.action}
  </div>`;
}

function renderOverview(providers: ProviderUsage[], state: WidgetState): Html {
  return html`${providers.map((provider) => {
    const main = [headlineRow(provider), secondaryRow(provider)].filter((row) => row !== null);
    return html`<section class="block" data-provider="${provider.name}">
      <h2><button type="button" class="link-title" data-action="tab" data-value="${provider.name}">${provider.name}</button> <span class="quiet">${planOf(provider)}</span></h2>
      ${renderProblem(provider, state)}
      ${main.map((row) => renderRow(row, state))}
    </section>`;
  })}
  ${renderHistory(seriesOf(providers), state)}`;
}

function renderProvider(provider: ProviderUsage, state: WidgetState): Html {
  const account = [
    planOf(provider),
    state.settings.hideEmail ? "" : (provider.accountEmail ?? ""),
  ].filter(Boolean);
  const { savedResets, creditsRemaining } = provider;
  const nextExpiry = savedResets?.nextExpiry ? formatDate(savedResets.nextExpiry) : null;
  return html`<section class="block" data-provider="${provider.name}">
    ${account.length > 0 && html`<p class="split quiet">${account.map((text) => html`<span>${text}</span>`)}</p>`}
    ${renderProblem(provider, state)}
    ${visibleRows(provider, state.settings).map((row) => renderRow(row, state))}
    ${
      savedResets !== null &&
      html`<p class="split"><span>Saved resets</span><span><strong>${savedResets.available}</strong>${nextExpiry !== null && html` <span class="quiet">use by ${nextExpiry}</span>`}</span></p>`
    }
    ${
      creditsRemaining !== null &&
      creditsRemaining > 0 &&
      html`<p class="split"><span>Credits left</span><strong>${creditsRemaining.toLocaleString("en-US", { maximumFractionDigits: 2 })}</strong></p>`
    }
  </section>
  ${renderHistory(seriesOf([provider]), state)}
  <div class="links">
    <button type="button" class="button" data-action="open-page" data-value="${provider.name}:usage">Usage page</button>
    <button type="button" class="button" data-action="open-page" data-value="${provider.name}:status">Service status</button>
  </div>`;
}

// ---------------------------------------------------------------------------
// Cost and tokens
// ---------------------------------------------------------------------------

export type Readout = { value: string; note: string };

/** What the line above the chart says about a period or a single day. */
export function periodReadout(usage: PeriodUsage): Readout {
  const tokens = `${formatTokens(usage.tokens)} tokens`;
  if (usage.tokens > 0 && usage.unpricedTokens >= usage.tokens) {
    return { value: tokens, note: "no known price" };
  }
  const isPartial = usage.unpricedTokens > 0;
  return { value: `${isPartial ? "≥ " : ""}${formatMoney(usage.costUSD)}`, note: tokens };
}

/** What the same line says while a day of the chart is selected. */
export function dayReadout(day: ChartDay): Readout {
  const label = formatDay(day.day);
  if (day.tokens === 0) {
    return { value: "Nothing", note: label };
  }
  if (day.costUSD === 0) {
    return { value: `${formatTokens(day.tokens)} tokens`, note: label };
  }
  const shares =
    day.parts.length > 1
      ? day.parts.map((part) => `${part.provider} ${formatMoney(part.costUSD)}`).join(", ")
      : `${formatTokens(day.tokens)} tokens`;
  return { value: formatMoney(day.costUSD), note: `${label}: ${shares}` };
}

function renderHistory(series: Series[], state: WidgetState): Html | null {
  if (series.length === 0) {
    return null;
  }
  const usage = combinedPeriod(series, state.period);
  const readout = periodReadout(usage);
  const progress = Math.min(...series.map(({ history }) => history.progress));
  const unpriced = usage.models.filter((model) => model.costUSD === null);
  return html`<section class="block history">
    <h2 class="split" title="What these tokens would cost through the API. Your plan is billed differently.">Cost at API prices
      <span class="choices" role="group" aria-label="Period">${PERIODS.map(
        ({ name, label }) =>
          html`<button type="button" data-action="period" data-value="${name}" aria-pressed="${state.period === name ? "true" : "false"}">${label}</button>`,
      )}</span>
    </h2>
    <p class="split readout" data-readout aria-live="polite"><strong>${readout.value}</strong><span class="quiet">${readout.note}</span></p>
    ${series.length > 1 && renderShares(series, state)}
    ${renderChart(series, state)}
    ${series.length === 1 && renderModels(usage, state)}
    ${
      unpriced.length > 0 &&
      html`<p class="quiet">${unpriced.map((model) => formatModel(model.model)).join(", ")} ${unpriced.length === 1 ? "has" : "have"} no known price.</p>`
    }
    ${
      progress < 0.995 &&
      html`<p class="quiet">Still reading older sessions, ${Math.floor(progress * 100)}% done.</p>`
    }
  </section>`;
}

function renderChart(series: Series[], state: WidgetState): Html {
  const days = chartDays(series);
  const first = days[0];
  const names = series.map(({ provider }) => provider).join(" and ");
  return html`<div class="chart" data-chart tabindex="0" role="group" aria-label="${names}, cost per day for 30 days. Use the arrow keys to read single days.">
    ${days.map(
      (day, index) =>
        html`<div class="day${!isInPeriod(day, state.period) && " is-outside"}" data-day="${index}">${[...day.parts]
          .reverse()
          .map(
            (part) =>
              html`<i data-provider="${part.provider}" style="height:${part.height.toFixed(1)}%"></i>`,
          )}</div>`,
    )}
  </div>
  <p class="split quiet axis"><span>${first && formatDay(first.day)}</span><span>Today</span></p>`;
}

function renderShares(series: Series[], state: WidgetState): Html {
  return html`<p class="shares">${series.map(({ provider, history }) => {
    const { value } = periodReadout(history[state.period]);
    return html`<span data-provider="${provider}"><i class="swatch"></i>${provider} ${value}</span>`;
  })}</p>`;
}

function renderModels(usage: PeriodUsage, state: WidgetState): Html {
  if (usage.models.length === 0) {
    return html`<p class="quiet">${state.period === "today" ? "Nothing used today." : "Nothing used in this period."}</p>`;
  }
  return html`<table>
    <tbody>${topModels(usage.models, MAX_MODELS).map(
      (model) =>
        html`<tr><th scope="row">${formatModel(model.model)}</th><td class="quiet">${formatTokens(model.tokens)}</td><td>${model.costUSD === null ? "" : formatMoney(model.costUSD)}</td></tr>`,
    )}</tbody>
  </table>`;
}
