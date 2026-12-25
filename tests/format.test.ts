import assert from "node:assert/strict";
import test from "node:test";

import {
  formatClock,
  formatDay,
  formatDuration,
  formatModel,
  formatMoney,
  formatReset,
  formatTokens,
  formatUpdated,
} from "../src/format.ts";
import { later, NOW } from "./fixtures.ts";

const MINUTE = 60_000;

test("durations use the two largest units and round up", () => {
  assert.equal(formatDuration(1), "1m");
  assert.equal(formatDuration(59.5 * MINUTE), "1h");
  assert.equal(formatDuration(61 * MINUTE), "1h 1m");
  assert.equal(formatDuration(24 * 60 * MINUTE), "1d");
  assert.equal(formatDuration((3 * 24 * 60 + 125) * MINUTE), "3d 2h");
});

test("reset times follow the chosen display", () => {
  assert.equal(formatReset(later(90), "countdown", NOW), "Resets in 1h 30m");
  assert.match(formatReset(later(90), "clock", NOW) ?? "", /^Resets .*\d{1,2}:30/);
  assert.equal(formatReset(later(-1), "clock", NOW), "Resetting now");
  assert.equal(formatReset(later(-60), "countdown", NOW), "Has reset since");
  assert.equal(formatReset(null, "countdown", NOW), null);
  assert.equal(formatReset("soon", "countdown", NOW), null);
});

test("clock times name the day only when it is another one", () => {
  const noon = new Date(2026, 11, 25, 12).getTime();
  const at = (day: number, hour: number) => new Date(2026, 11, day, hour, 30).getTime();
  assert.doesNotMatch(formatClock(at(25, 23), noon), /Fri|Dec/);
  assert.match(formatClock(at(26, 0), noon), /^Sat /);
  assert.match(formatClock(at(31, 9), noon), /^Thu /);
  assert.match(formatClock(new Date(2027, 0, 1, 9).getTime(), noon), /^Jan 1, /);
});

test("ages say how old the numbers are", () => {
  assert.equal(formatUpdated(null, NOW), "Not updated yet");
  assert.equal(formatUpdated(later(-0.5), NOW), "Updated just now");
  assert.equal(formatUpdated(later(-59), NOW), "Updated 59m ago");
  assert.equal(formatUpdated(later(-60 * 23), NOW), "Updated 23h ago");
  assert.match(formatUpdated(later(-60 * 50), NOW), /^Updated Dec 2\d$/);
});

test("money keeps cents only while they matter", () => {
  assert.equal(formatMoney(0), "$0.00");
  assert.equal(formatMoney(0.004), "<$0.01");
  assert.equal(formatMoney(12.3), "$12.30");
  assert.equal(formatMoney(4151.09), "$4,151");
});

test("tokens are shortened", () => {
  assert.equal(formatTokens(950), "950");
  assert.equal(formatTokens(1_234), "1.2K");
  assert.equal(formatTokens(999_600), "1.0M");
  assert.equal(formatTokens(312_400_000), "312M");
  assert.equal(formatTokens(7_409_043_508), "7.4B");
});

test("a day stays the same day in every time zone", () => {
  assert.equal(formatDay("2026-12-01"), "Dec 1");
});

test("models have readable names", () => {
  assert.equal(formatModel("claude-opus-5-6"), "Opus 5.6");
  assert.equal(formatModel("claude-opus-5"), "Opus 5");
  assert.equal(formatModel("gpt-6.3-astra"), "GPT-6.3 Astra");
  assert.equal(formatModel("gpt-5.3-codex-spark"), "GPT-5.3 Codex Spark");
  assert.equal(formatModel("codex-auto-review"), "Auto review");
  assert.equal(formatModel("something-else"), "something-else");
});
