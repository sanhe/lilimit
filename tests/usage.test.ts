import assert from "node:assert/strict";
import test from "node:test";

import {
  chartDays,
  chosenProviders,
  combinedPeriod,
  evenPacePercent,
  headlineRow,
  isInPeriod,
  levelOf,
  paceNote,
  secondaryRow,
  seriesOf,
  shownPercent,
  topModels,
  visibleRows,
} from "../src/usage.ts";
import type { WidgetSettings } from "../src/types.ts";
import { history, later, NOW, period, provider, row, SETTINGS, snapshot } from "./fixtures.ts";

test("both displays add up to 100 and never hide a small rest", () => {
  for (const left of [0, 0.4, 12.5, 37.4, 99.6, 100]) {
    assert.equal(shownPercent(left, "left") + shownPercent(left, "used"), 100);
  }
  assert.equal(shownPercent(0.2, "left"), 1);
  assert.equal(shownPercent(0, "left"), 0);
  assert.equal(shownPercent(130, "left"), 100);
});

test("levels change at 20, 5, and 0 percent", () => {
  assert.deepEqual([21, 20, 5, 0].map(levelOf), ["ok", "low", "critical", "empty"]);
});

test("the notch mirrors with the display", () => {
  const paced = row("weekly", "Weekly", { pace: { expectedUsedPercent: 30, runsOutAt: null } });
  assert.equal(evenPacePercent(paced, "left"), 70);
  assert.equal(evenPacePercent(paced, "used"), 30);
  assert.equal(evenPacePercent(row("weekly", "Weekly"), "left"), null);
});

test("the pace is a reserve, on pace, or a warning", () => {
  const note = (percentLeft: number, runsOutAt: string | null) =>
    paceNote(
      row("weekly", "Weekly", { percentLeft, pace: { expectedUsedPercent: 50, runsOutAt } }),
      NOW,
    );
  assert.deepEqual(note(70, null), { text: "20% in reserve", isWarning: false });
  assert.deepEqual(note(51, null), { text: "On pace", isWarning: false });
  assert.deepEqual(note(30, later(90)), { text: "Runs out in 1h 30m", isWarning: true });
  assert.deepEqual(note(30, later(-1)), { text: "About to run out", isWarning: true });
  assert.equal(paceNote(row("weekly", "Weekly"), NOW), null);
});

test("picks the headline and the other general window", () => {
  const codex = provider("Codex");
  assert.equal(headlineRow(codex)?.id, "weekly");
  assert.equal(secondaryRow(codex)?.id, "session");
  assert.equal(headlineRow({ ...codex, headlineId: null })?.id, "session");
  assert.equal(headlineRow({ ...codex, usageRows: [] }), null);
  const spark = { ...codex, usageRows: [row("weekly", "Weekly"), row("codex-spark", "Spark")] };
  assert.equal(secondaryRow(spark), null);
});

test("routines can be hidden", () => {
  const claude = provider("Claude", {
    usageRows: [row("session", "Session"), row("claude-routines", "Daily routines")],
  });
  assert.equal(visibleRows(claude, SETTINGS).length, 2);
  assert.equal(visibleRows(claude, { ...SETTINGS, hideClaudeRoutines: true }).length, 1);
});

test("adds up the providers of a period", () => {
  const series = seriesOf([
    provider("Claude", { history: history({ week: period(2, 200, 50) }) }),
    provider("Codex", { history: history({ week: period(3, 300) }) }),
  ]);
  assert.deepEqual(
    series.map((entry) => entry.provider),
    ["Codex", "Claude"],
  );
  const sum = combinedPeriod(series, "week");
  assert.deepEqual([sum.costUSD, sum.tokens, sum.unpricedTokens], [5, 500, 50]);
});

test("folds the smallest models into one entry", () => {
  const models = [5, 4, 3, 2].map((cost, index) => ({
    model: `m${index}`,
    tokens: 10,
    costUSD: cost,
  }));
  assert.equal(topModels(models, 4).length, 4);
  assert.deepEqual(topModels(models, 3)[2], { model: "2 more", tokens: 20, costUSD: 5 });
  const unpriced = models.map((model) => ({ ...model, costUSD: null }));
  assert.equal(topModels(unpriced, 3)[2]?.costUSD, null);
});

test("the chart has 30 days, with gaps and a shared scale", () => {
  const days = chartDays(
    seriesOf([
      provider("Codex", {
        history: history({
          daily: [
            { day: "2026-12-25", tokens: 10, costUSD: 5 },
            { day: "2026-12-19", tokens: 10, costUSD: 10 },
          ],
        }),
      }),
      provider("Claude", {
        history: history({ daily: [{ day: "2026-12-19", tokens: 30, costUSD: 10 }] }),
      }),
    ]),
  );
  assert.equal(days.length, 30);
  assert.equal(days[0]?.day, "2026-11-26");
  assert.deepEqual(days[0]?.parts, []);
  assert.deepEqual(
    days[23]?.parts.map((part) => [part.provider, part.height]),
    [
      ["Codex", 50],
      ["Claude", 50],
    ],
  );
  assert.equal(days[29]?.parts[0]?.height, 25);
  const inPeriod = (name: "today" | "week" | "month") =>
    days.filter((day) => isInPeriod(day, name)).length;
  assert.deepEqual([inPeriod("today"), inPeriod("week"), inPeriod("month")], [1, 7, 30]);
});

test("the chart falls back to tokens when nothing has a price", () => {
  const days = chartDays(
    seriesOf([
      provider("Codex", {
        history: history({
          month: period(0, 10, 10),
          daily: [{ day: "2026-12-25", tokens: 10, costUSD: 0 }],
        }),
      }),
    ]),
  );
  assert.equal(days[29]?.parts[0]?.height, 100);
  assert.deepEqual(chartDays([]), []);
});

test("a service disappears as soon as it is turned off", () => {
  const all = snapshot(provider("Codex"), provider("Copilot"), provider("Antigravity"));
  const names = (values: Partial<WidgetSettings>): string[] =>
    chosenProviders(all, { ...SETTINGS, ...values }).map(({ name }) => name);
  assert.deepEqual(names({}), ["Codex"]);
  assert.deepEqual(names({ copilot: true }), ["Codex", "Copilot"]);
  assert.deepEqual(names({ antigravity: true }), ["Codex", "Antigravity"]);
  assert.deepEqual(chosenProviders(null, SETTINGS), []);
});

test("without a window for the whole account, the fullest other one comes second", () => {
  const copilot = provider("Copilot", {
    usageRows: [
      row("a", "A", { percentLeft: 90 }),
      row("b", "B", { percentLeft: 20 }),
      row("c", "C", { percentLeft: 60 }),
    ],
    headlineId: "b",
  });
  assert.equal(secondaryRow(copilot)?.id, "c");
});
