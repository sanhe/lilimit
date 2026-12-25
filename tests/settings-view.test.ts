import assert from "node:assert/strict";
import test from "node:test";

import { renderSettings, type SettingsState } from "../src/settings-view.ts";
import type { UpdateStatus } from "../src/types.ts";
import { SETTINGS } from "./fixtures.ts";

function markup(values: Partial<SettingsState> = {}): string {
  return renderSettings({
    settings: SETTINGS,
    minScale: 0.75,
    maxScale: 2,
    version: "1.2.3",
    update: null,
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

test("the services and the tabs they add can be switched", () => {
  assert.match(markup(), /data-value="copilot" aria-checked="false"/);
  assert.match(markup(), /<kbd>1 2 3<\/kbd>/);
  const settings = { ...SETTINGS, copilot: true, antigravity: true };
  assert.match(markup({ settings }), /data-value="antigravity" aria-checked="true"/);
  assert.match(markup({ settings }), /<kbd>1 2 3 4 5<\/kbd>/);
});

test("offers updates only in builds that can check them", () => {
  const update = (values: Partial<UpdateStatus>): string =>
    markup({
      update: {
        isSupported: true,
        canInstall: true,
        phase: "idle",
        version: null,
        isChecked: false,
        error: null,
        ...values,
      },
    });
  assert.doesNotMatch(update({ isSupported: false }), /checkUpdates|check-update/);
  assert.match(update({}), /data-value="checkUpdates" aria-checked="true"/);
  assert.match(update({}), /data-action="check-update">Check now/);
  assert.match(update({ isChecked: true }), /Up to date/);
  assert.match(update({ phase: "checking" }), /data-action="check-update" disabled/);
  assert.match(update({ version: "1.3.0" }), /1\.3\.0 is available/);
  assert.match(update({ version: "1.3.0" }), /data-action="install-update">Install and restart/);
  assert.match(update({ version: "1.3.0", canInstall: false }), /data-action="open-releases"/);
  // What could not be installed can still be downloaded.
  const failed = update({ version: "1.3.0", error: "The update could not be installed." });
  assert.match(failed, /could not be installed/);
  assert.match(failed, /data-action="open-releases"/);
});
