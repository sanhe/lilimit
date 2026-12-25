import assert from "node:assert/strict";
import test from "node:test";

import { renderSettings, type SettingsState } from "../src/settings-view.ts";
import { SETTINGS } from "./fixtures.ts";

function markup(values: Partial<SettingsState> = {}): string {
  return renderSettings({
    settings: SETTINGS,
    minScale: 0.75,
    maxScale: 2,
    version: "1.2.3",
    isMac: true,
    accounts: null,
    signingIn: null,
    accountNote: null,
    alertNote: null,
    problem: null,
    ...values,
  }).markup;
}

test("shows the version and one close button", () => {
  assert.match(markup(), /Version 1\.2\.3/);
  assert.equal(markup().match(/data-action="close-settings"/g)?.length, 1);
  assert.match(markup({ version: "<script>" }), /Version &lt;script&gt;/);
});

test("marks the chosen values", () => {
  const settings = { ...SETTINGS, background: "dark" as const, alerts: true };
  assert.match(
    markup({ settings }),
    /data-key="background" data-value="dark" aria-pressed="true"/,
  );
  assert.match(markup({ settings }), /data-value="alerts" aria-checked="true"/);
  assert.match(markup(), /data-value="alerts" aria-checked="false"/);
});

test("offers only what the system supports", () => {
  assert.match(markup(), /Keychain/);
  assert.match(markup(), /data-value="automatic"/);
  assert.doesNotMatch(markup({ isMac: false }), /Keychain/);
  assert.doesNotMatch(markup({ isMac: false }), /data-value="automatic"/);
});

test("disables sign-in without the command-line tool and zoom at its limits", () => {
  const accounts = [
    {
      provider: "Codex" as const,
      cliAvailable: false,
      loggedIn: false,
      accountEmail: null,
      planText: null,
      detail: "Codex CLI not found",
    },
  ];
  assert.match(markup({ accounts }), /data-action="sign-in" data-value="Codex" disabled/);
  assert.match(
    markup({ settings: { ...SETTINGS, scale: 2 } }),
    /data-value="1" aria-label="Larger" disabled/,
  );
});
