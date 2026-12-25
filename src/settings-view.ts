import { toggleShortcut } from "./format.ts";
import { html, type Html } from "./html.ts";
import * as icons from "./icons.ts";
import type { AccountName, ProviderAuthStatus, UpdateStatus, WidgetSettings } from "./types.ts";
import { ACCOUNTS } from "./usage.ts";

export type SettingsState = {
  settings: WidgetSettings;
  minScale: number;
  maxScale: number;
  version: string;
  update: UpdateStatus | null;
  isMac: boolean;
  /** `null` until the command-line tools have answered. */
  accounts: ProviderAuthStatus[] | null;
  signingIn: AccountName | null;
  accountNote: string | null;
  alertNote: string | null;
  problem: string | null;
};

type Choice<Value extends string> = { value: Value; label: string };

/** A row whose control picks one of a few values of a setting. */
function choiceRow<Key extends keyof WidgetSettings>(
  state: SettingsState,
  key: Key,
  label: string,
  choices: Choice<Extract<WidgetSettings[Key], string>>[],
): Html {
  return html`<div class="setting">
    <span id="label-${key}">${label}</span>
    <span class="choices" role="group" aria-labelledby="label-${key}">${choices.map(
      ({ value, label: text }) =>
        html`<button type="button" data-action="set" data-key="${key}" data-value="${value}" aria-pressed="${state.settings[key] === value ? "true" : "false"}">${text}</button>`,
    )}</span>
  </div>`;
}

function switchRow(
  key: "alerts" | "hideEmail" | "hideClaudeRoutines" | "keychainAccess" | "copilot" | "antigravity" | "checkUpdates",
  label: string,
  isOn: boolean,
  note?: string | null,
): Html {
  return html`<div class="setting">
    <span id="label-${key}">${label}${note && html`<small>${note}</small>`}</span>
    <button type="button" class="switch" role="switch" data-action="toggle" data-value="${key}" aria-checked="${isOn ? "true" : "false"}" aria-labelledby="label-${key}"><i></i></button>
  </div>`;
}

function accountRow(name: AccountName, state: SettingsState): Html {
  const account = state.accounts?.find((status) => status.provider === name);
  const isMissing = account !== undefined && !account.cliAvailable;
  const details = [
    state.accounts === null ? "Checking" : (account?.detail ?? "Unknown"),
    account?.planText ?? "",
    state.settings.hideEmail ? "" : (account?.accountEmail ?? ""),
  ].filter(Boolean);
  const label =
    state.signingIn === name ? "Waiting" : account?.loggedIn ? "Sign in again" : "Sign in";
  return html`<div class="setting" data-provider="${name}">
    <span><i class="swatch"></i>${name}<small>${details.join(", ")}</small></span>
    <button type="button" class="button" data-action="sign-in" data-value="${name}"${(state.signingIn !== null || isMissing) && html` disabled`}>${label}</button>
  </div>`;
}

function scaleRow(state: SettingsState): Html {
  const { scale } = state.settings;
  const percent = `${Math.round(scale * 100)}%`;
  return html`<div class="setting">
    <span id="label-scale">Zoom</span>
    <span class="stepper" role="group" aria-labelledby="label-scale">
      <button type="button" data-action="scale" data-value="-1" aria-label="Smaller"${scale <= state.minScale && html` disabled`}>−</button>
      <output>${percent}</output>
      <button type="button" data-action="scale" data-value="1" aria-label="Larger"${scale >= state.maxScale && html` disabled`}>+</button>
    </span>
  </div>`;
}

function updateNote({ phase, version, isChecked, error }: UpdateStatus): string {
  if (phase !== "idle") {
    return phase === "checking" ? "Looking for a newer version" : `Installing ${version ?? "the update"}`;
  }
  if (error !== null) {
    return error;
  }
  return version !== null ? `${version} is available` : isChecked ? "Up to date" : "";
}

function versionRow(state: SettingsState): Html {
  const { update, version } = state;
  if (update === null || !update.isSupported) {
    return html`<p class="quiet">Version ${version}</p>`;
  }
  const note = updateNote(update);
  // What lilimit cannot install itself can still be downloaded.
  const [action, label] =
    update.version === null
      ? ["check-update", "Check now"]
      : update.error === null && update.canInstall
        ? ["install-update", "Install and restart"]
        : ["open-releases", "Download it"];
  return html`${switchRow("checkUpdates", "Look for updates", state.settings.checkUpdates, "Once a day, on GitHub. You decide when to install.")}
  <div class="setting">
    <span>Version ${version}${note !== "" && html`<small role="status">${note}</small>`}</span>
    <button type="button" class="button" data-action="${action}"${update.phase !== "idle" && html` disabled`}>${label}</button>
  </div>`;
}

export function renderSettings(state: SettingsState): Html {
  const { settings, isMac } = state;
  const tray = isMac ? "Menu bar" : "Tray";
  const modifier = isMac ? "⌘" : "Ctrl+";
  const tabCount = 1 + ACCOUNTS.length + Number(settings.copilot) + Number(settings.antigravity);
  const tabKeys = Array.from({ length: tabCount }, (_, index) => index + 1).join(" ");
  return html`<main class="settings">
    <header class="bar">
      <h1>Settings</h1>
      <div class="controls">
        <button type="button" class="icon" data-action="close-settings" title="Close settings" aria-label="Close settings">${icons.CLOSE}</button>
      </div>
    </header>
    <div class="scroll" data-scroll="settings">
      ${state.problem !== null && html`<p class="notice" role="alert">${state.problem}</p>`}
      <section class="block">
        <h2>Accounts</h2>
        ${ACCOUNTS.map((name) => accountRow(name, state))}
        ${state.accountNote !== null && html`<p class="notice" role="status">${state.accountNote}</p>`}
        ${
          isMac &&
          switchRow(
            "keychainAccess",
            "Read Claude sign-in from Keychain",
            settings.keychainAccess === "allow",
            "Claude Code stores it there. lilimit only reads it.",
          )
        }
      </section>
      <section class="block">
        <h2>More services</h2>
        ${switchRow("copilot", "GitHub Copilot", settings.copilot, "Asks the GitHub CLI, gh. Sign in there first.")}
        ${switchRow("antigravity", "Antigravity", settings.antigravity, "Asks the Antigravity CLI, agy. Sign in there first.")}
      </section>
      <section class="block">
        <h2>Widget</h2>
        ${choiceRow(state, "displayMode", "View", [
          { value: "simple", label: "Mini" },
          { value: "full", label: "Full" },
        ])}
        ${scaleRow(state)}
        ${choiceRow(state, "background", "Theme", [
          { value: "auto", label: "System" },
          { value: "light", label: "Light" },
          { value: "dark", label: "Dark" },
        ])}
        ${choiceRow(state, "toolbarDisplay", `${tray} shows`, [
          { value: "bars", label: "Bars" },
          { value: "text", label: "Text" },
        ])}
      </section>
      <section class="block">
        <h2>Numbers</h2>
        ${choiceRow(state, "quotaDisplay", "Limits show what is", [
          { value: "left", label: "Left" },
          { value: "used", label: "Used" },
        ])}
        ${choiceRow(state, "resetDisplay", "Reset time as", [
          { value: "countdown", label: "Countdown" },
          { value: "clock", label: "Clock" },
        ])}
        ${switchRow("hideClaudeRoutines", "Hide Claude routines", settings.hideClaudeRoutines)}
        ${switchRow("hideEmail", "Hide email addresses", settings.hideEmail)}
      </section>
      <section class="block">
        <h2>Background work</h2>
        ${switchRow(
          "alerts",
          "Alerts",
          settings.alerts,
          state.alertNote ?? "At 20% and 5% left, when a limit may run out early, and when it resets.",
        )}
        ${choiceRow(state, "lowPowerMode", "Save energy", [
          { value: "off", label: "Off" },
          { value: "on", label: "On" },
          ...(isMac ? [{ value: "automatic" as const, label: "Auto" }] : []),
        ])}
        <p class="quiet">lilimit checks every ${settings.lowPowerMode === "on" ? "30" : "5"} minutes${settings.lowPowerMode === "automatic" && ", or every 30 in Low Power Mode"}.</p>
      </section>
      <section class="block quiet">
        <p class="split"><span>Show or hide the widget</span><kbd>${toggleShortcut(isMac)}</kbd></p>
        <p class="split"><span>Switch views in the full widget</span><kbd>${tabKeys}</kbd></p>
        <p class="split"><span>Refresh, settings</span><kbd>${modifier}R ${modifier},</kbd></p>
      </section>
      <section class="block">
        ${versionRow(state)}
      </section>
    </div>
  </main>`;
}
