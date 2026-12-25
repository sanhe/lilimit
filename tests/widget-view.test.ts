import assert from "node:assert/strict";
import test from "node:test";

import { errorNote, periodReadout, renderWidget, type WidgetState } from "../src/widget-view.ts";
import { history, later, period, provider, row, SETTINGS, snapshot, state } from "./fixtures.ts";

function text(values: Partial<WidgetState>): string {
  return renderWidget(state(values))
    .markup.replace(/<[^>]*>/g, " ")
    .replace(/\s+/g, " ");
}

test("account data and errors are escaped", () => {
  const hostile = '<img src=x onerror="alert(1)">';
  const codex = provider("Codex", {
    accountEmail: hostile,
    planText: hostile,
    error: hostile,
    usageRows: [row("weekly", hostile, { detail: hostile })],
    history: history({
      week: { ...period(1, 1), models: [{ model: hostile, tokens: 1, costUSD: 1 }] },
    }),
  });
  for (const displayMode of ["simple", "full"] as const) {
    const { markup } = renderWidget(
      state({
        settings: { ...SETTINGS, displayMode },
        snapshot: snapshot(codex),
        tab: "Codex",
        problem: hostile,
      }),
    );
    assert.doesNotMatch(markup, /<img/);
    assert.match(markup, /&lt;img src=x onerror=&quot;/);
  }
});

test("the mini view shows the headline window and the other one", () => {
  const mini = { ...SETTINGS, displayMode: "simple" as const };
  assert.match(text({ settings: mini }), /Codex weekly 40% left Session 60%/);
  assert.match(
    text({ settings: { ...mini, quotaDisplay: "used" } }),
    /Codex weekly 60% used Session 40%/,
  );
});

test("in the mini view a limit that runs out early replaces the other window", () => {
  const pace = { expectedUsedPercent: 20, runsOutAt: later(90) };
  const codex = provider("Codex", {
    usageRows: [row("session", "Session"), row("weekly", "Weekly", { pace })],
  });
  const mini = { ...SETTINGS, displayMode: "simple" as const };
  const shown = text({ settings: mini, snapshot: snapshot(codex) });
  assert.match(shown, /Runs out in 1h 30m/);
  assert.doesNotMatch(shown, /Session/);
});

test("old numbers are marked in both views", () => {
  const claude = provider("Claude", {
    stale: true,
    updatedAt: later(-180),
    error: "error sending request",
  });
  const mini = { ...SETTINGS, displayMode: "simple" as const };
  const shown = text({ settings: mini, snapshot: snapshot(claude) });
  assert.match(shown, /Updated 3h ago/);
  assert.doesNotMatch(shown, /Updated 2m ago/);
  assert.match(
    text({ snapshot: snapshot(claude) }),
    /cannot be reached right now.* These numbers are from 3h ago\./,
  );
});

test("the email address can be hidden", () => {
  const codex = provider("Codex", { accountEmail: "dev@example.com" });
  const values = { snapshot: snapshot(codex), tab: "Codex" as const };
  assert.match(text(values), /dev@example\.com/);
  assert.doesNotMatch(
    text({ ...values, settings: { ...SETTINGS, hideEmail: true } }),
    /dev@example\.com/,
  );
});

test("errors say what to do", () => {
  const note = (error: string, values: Partial<WidgetState> = {}) => {
    const { text: message, action } = errorNote("Claude", error, state(values));
    return [message, /data-action="([^"]+)"/.exec(action?.markup ?? "")?.[1] ?? null];
  };
  const notFound = "Claude OAuth credentials not found. Run `claude` to authenticate.";
  const keychainOff = { settings: { ...SETTINGS, keychainAccess: "off" as const } };
  assert.equal(note(notFound, keychainOff)[1], "allow-keychain");
  assert.equal(note(notFound, { ...keychainOff, isMac: false })[1], "sign-in");
  assert.equal(note(notFound)[1], "sign-in");
  assert.deepEqual(note("rate limited; retry in 4m"), [
    "Claude asked to check less often. Next try in 4m.",
    null,
  ]);
  assert.match(note("error sending request for url")[0] ?? "", /cannot be reached/);
  assert.deepEqual(note("Something new"), ["Something new", null]);
});

test("the start view tells waiting, signed out, and offline apart", () => {
  const missing = (error: string | null) => ({
    snapshot: { ...snapshot(), status: "missing" as const, error },
  });
  assert.match(text({ snapshot: null }), /Reading your limits/);
  assert.match(text(missing(null)), /Reading your limits/);
  assert.match(text(missing("Codex auth.json not found.")), /Sign in to Codex Sign in to Claude/);
  assert.match(text(missing("error sending request")), /No connection/);
});

test("costs without a full price list are marked as a minimum", () => {
  assert.deepEqual(periodReadout(period(5, 1_000)), { value: "$5.00", note: "1.0K tokens" });
  assert.equal(periodReadout(period(5, 1_000, 10)).value, "≥ $5.00");
  assert.deepEqual(periodReadout(period(0, 1_000, 1_000)), {
    value: "1.0K tokens",
    note: "no known price",
  });
});

test("says when older sessions are still being read", () => {
  const codex = provider("Codex", { history: history({ progress: 0.42 }) });
  assert.match(text({ snapshot: snapshot(codex) }), /older sessions, 42% done/);
  const done = provider("Codex", { history: history() });
  assert.doesNotMatch(text({ snapshot: snapshot(done) }), /older sessions/);
});

const COPILOT = provider("Copilot", {
  usageRows: [
    row("copilot-chat", "Chat", { percentLeft: 100 }),
    row("copilot-completions", "Completions", { percentLeft: 89.2, detail: "215 of 2,000" }),
  ],
  headlineId: "copilot-completions",
});

test("a further service appears in both views and as a tab", () => {
  const all = snapshot(provider("Codex"), provider("Claude"), COPILOT);
  const mini = text({ settings: { ...SETTINGS, displayMode: "simple" }, snapshot: all });
  assert.match(mini, /Copilot completions 89% left/);
  const full = text({ snapshot: all });
  assert.match(full, /Completions 89% left 215 of 2,000/);
  assert.match(full, /Chat 100% left/);
  // Three names and their numbers do not fit beside the overview.
  assert.match(full, /Overview Codex Claude Copilot/);
  assert.match(text({ snapshot: all, tab: "Copilot" }), /Completions/);
});

test("a service that needs setting up says how, without a sign-in button", () => {
  const message = 'Run "gh auth login" in a terminal to see Copilot.';
  const copilot = provider("Copilot", { usageRows: [], stale: true, error: message });
  const markup = renderWidget(state({ snapshot: snapshot(provider("Codex"), copilot) })).markup;
  assert.match(markup, /gh auth login/);
  assert.doesNotMatch(markup, /data-action="sign-in"/);
});

test("the full view offers an update that was found", () => {
  const update = {
    isSupported: true,
    canInstall: true,
    phase: "idle",
    isChecked: true,
    error: null,
  } as const;
  assert.doesNotMatch(text({ update: { ...update, version: null } }), /available/);
  const offer = text({ update: { ...update, version: "1.3.0" } });
  assert.match(offer, /lilimit 1\.3\.0 is available\. Install and restart/);
  const packaged = { ...update, version: "1.3.0", canInstall: false };
  assert.match(text({ update: packaged }), /available\. Download it/);
});

test("a long title is shortened next to the name in the mini view", () => {
  const usageRows = [row("antigravity-3p-weekly", "Claude and GPT weekly", { percentLeft: 25 })];
  const antigravity = provider("Antigravity", { usageRows, headlineId: "antigravity-3p-weekly" });
  const settings = { ...SETTINGS, displayMode: "simple" as const };
  assert.match(text({ settings, snapshot: snapshot(antigravity) }), /Antigravity weekly 25% left/);
});

test("the hide button names the shortcut that brings the widget back", () => {
  for (const displayMode of ["simple", "full"] as const) {
    const settings = { ...SETTINGS, displayMode };
    const hide = (isMac: boolean): string =>
      /<button[^>]*data-action="hide"[^>]*>/.exec(
        renderWidget(state({ settings, isMac })).markup,
      )?.[0] ?? "";
    assert.match(hide(true), /title="Hide widget \(⇧⌘L\)"/);
    assert.match(hide(false), /title="Hide widget \(Ctrl\+Shift\+L\)"/);
  }
});
