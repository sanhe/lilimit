# lilimit

lilimit is a tiny Tauri 2 desktop widget for Codex and Claude usage on macOS and Ubuntu. It can also show the limits of GitHub Copilot and Antigravity.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/widget-dark.png">
  <img src="docs/widget-light.png" alt="The mini view with two and with four services, the overview with limits and costs, and the Claude tab. The numbers are examples.">
</picture>

It shows:

- how much of each limit is left, when it resets, and whether you are on pace to run out before that
- saved limit resets, credits, and extra usage when an account has them
- what your tokens would cost at API prices today and over 7 and 30 days, per day and per model
- optional alerts when a limit runs low, may run out early, or resets

By default, lilimit refreshes its own local snapshot: local CLI credentials are read from disk, usage APIs are called, and the result is written to lilimit's config directory.

It does not integrate Hermes, does not import browser cookies, and does not scrape Chrome cookies or Chrome's Keychain storage.

## Local data sources

For token and cost history, lilimit reads the session logs that the command-line tools already keep:

- For Codex: `~/.codex/sessions` and `~/.codex/archived_sessions`, including compressed `.jsonl.zst` sessions (honoring `CODEX_HOME`).
- For Claude: Claude Code transcripts under the active Claude profile's `projects` directory.

The first scan covers 30 days and can take a few minutes with many logs; the widget shows how far it is. After that only new lines are read. Costs are estimates at public API prices, not what your plan bills. A sum that contains a model without a known price is marked with `≥`.

Codex credentials are read-only from `~/.codex/auth.json` (honoring `CODEX_HOME`). ChatGPT OAuth and Codex personal access tokens are supported. lilimit never refreshes or rewrites this CLI-owned file; if credentials expire, use the settings sign-in action or run `codex login`.

Claude credentials are read from the active Claude profile's `.credentials.json`, or from the `LILIMIT_CLAUDE_OAUTH_TOKEN` environment variable if set. `CLAUDE_CONFIG_DIR` and `CLAUDE_SECURESTORAGE_CONFIG_DIR` follow Claude Code's profile rules. lilimit never refreshes or rewrites Claude credentials; when they expire, run `claude auth login --claudeai`.

The Accounts section in settings can start the official browser login flows for both providers. lilimit runs `codex login` for ChatGPT/Codex and `claude auth login --claudeai` for a Claude subscription, then immediately fetches account and usage information from the providers' usage APIs. To show saved Claude resets, lilimit asks the installed `claude` for its version, because the usage API offers them only to recent versions. Login URLs, codes, and tokens are never returned to the webview or written to lilimit logs.

## Other services

These are off until you turn them on in settings. lilimit asks the command-line tool of the service, so it never sees that sign-in:

| Service | What lilimit runs | Sign in first with |
| --- | --- | --- |
| GitHub Copilot | `gh api copilot_internal/user` | `gh auth login` |
| Antigravity | `agy usage --json`, from version 1.5.22 on | `agy login` |

Copilot shows premium requests, chat, and completions, as far as your plan limits them. GitHub does not document this address, so it may change. lilimit does not start a sign-in for these services, and it keeps their tools from opening a browser.

## What lilimit connects to

- OpenAI and Anthropic, for the limits of the accounts you are signed in to
- GitHub and Google, through `gh` and `agy`, only if you turn these services on
- GitHub, after the start and then once a day, to look for a newer lilimit, unless you turn that off. Builds without an update key never do this.

## Data file

lilimit collected snapshot on macOS:

```sh
~/Library/Application\ Support/lilimit/collected_snapshot.json
```

lilimit collected snapshot on Ubuntu Linux:

```sh
~/.config/lilimit/collected_snapshot.json
```

The `history` directory next to it holds token counts per day and model, so that logs are not read twice. It contains no prompts, file paths, or session names. Deleting it is safe; lilimit reads the logs again.

## Widget settings

lilimit stores display preferences next to its collected data:

macOS:

```sh
~/Library/Application\ Support/lilimit/settings.json
```

Ubuntu Linux:

```sh
~/.config/lilimit/settings.json
```

The settings window lets you choose:

- Accounts: see who is signed in and sign in through the official command-line tools; on macOS, allow reading Claude Code's sign-in from the Keychain
- More services: GitHub Copilot and Antigravity, both off by default
- View: `Mini` or `Full`
- Zoom: `80%` to `200%`, or drag the widget's corner
- Theme: `System`, `Light`, or `Dark`
- Menu bar (Tray on Linux): `Bars` or `Text`
- Limits: show what is `Left` or `Used`
- Reset time: `Countdown` or `Clock`
- Hide Claude routines, hide email addresses
- Alerts: off by default
- Save energy: `Off`, `On`, or on macOS `Auto`, which follows Low Power Mode
- Look for updates: once a day, in builds that can be updated

`Mini` has a gauge per provider, at 280x140 for two of them and 280x240 for three or four. It shows the window that stops you first, for example the weekly one when it runs out before the session does. `Full` has an overview, a tab per provider with every window, and the cost history. In both, the notch on a meter marks where the limit would be if you used it evenly.

Zoom scales the window and its contents together, so the layout stays sharp. It is capped to the monitor's work area, and the settings window keeps its size. The position of the widget is saved and restored on the next launch.

Keychain access is off by default. On macOS, `Allow` lets lilimit try a short, explicit read of Claude Code's `Claude Code-credentials` Keychain item if the active profile's `.credentials.json` is missing. This is not Chrome cookie access. Ubuntu builds ignore macOS Keychain reads.

Limits are read every 5 minutes, or every 30 minutes while energy saving is in effect, and shortly after a window resets. A manual refresh runs at once. Claude rate-limit backoff remains in force.

Alerts come at 20% and 5% left, when a limit is reached or may run out early, and when a limit that ran low resets. macOS asks for permission once. Ubuntu needs `notify-send` from `libnotify-bin`, which the `.deb` installs.

When a newer release is found, the full view, the settings, and the tray menu offer it. Nothing is installed until you choose to. The macOS app and the AppImage then replace themselves and restart; with the `.deb`, lilimit opens the release page. An update is accepted only if it is signed with lilimit's own key for exactly the announced version.

Claude retry/backoff state is stored locally as `collector_state.json` next to `settings.json` and `collected_snapshot.json`.

## Run on macOS

Install dependencies once:

```sh
pnpm install
```

Run the widget:

```sh
make dev
```

Build the frontend:

```sh
pnpm build
```

Build the Tauri app:

```sh
pnpm tauri:build
```

Run a local secret scan when `gitleaks` is installed:

```sh
make secret-scan
```

Makefile shortcuts are also available:

```sh
make install
make dev
make check
make build
make tauri-build
```

## Install on Ubuntu

Download the latest Ubuntu artifacts from the [GitHub release page](https://github.com/sanhe/lilimit/releases).

Prefer the `.deb` package on Ubuntu:

```sh
sudo apt install ./lilimit_*_amd64.deb
lilimit
```

If you use the AppImage fallback:

```sh
chmod +x lilimit_*.AppImage
./lilimit_*.AppImage
```

The application icon (in the GNOME dash, app grid, and dock) comes from the installed `.deb`, which registers `lilimit.desktop` and the hicolor icon set. It does not appear when running `pnpm tauri:dev` or a bare AppImage in place, since those do not install a desktop entry. If the icon is missing or stale right after installing the `.deb`, refresh the caches and re-login (or restart GNOME Shell):

```sh
sudo gtk-update-icon-cache -f /usr/share/icons/hicolor
sudo update-desktop-database
```

You can sign in from lilimit settings. The equivalent terminal commands are:

```sh
codex login
claude auth login --claudeai
```

If `codex` is not on lilimit's `PATH` (common when it is installed through a Node version manager and lilimit is started from the desktop), lilimit falls back to the native Codex CLI bundled with the ChatGPT desktop app at `/usr/lib/chatgpt/resources/codex`. A `codex` on `PATH` or in a user-local install directory still takes priority.

Lilimit reads Codex credentials from `~/.codex/auth.json` and Claude credentials from `~/.claude/.credentials.json`. Its own Ubuntu data lives in `~/.config/lilimit`.

## Build on Ubuntu

Install Node.js, pnpm, and Rust first. Then install the Tauri Linux prerequisites:

```sh
sudo apt update
sudo apt install -y \
  libwebkit2gtk-4.1-dev \
  build-essential \
  curl \
  wget \
  file \
  libgtk-3-dev \
  libxdo-dev \
  libssl-dev \
  libayatana-appindicator3-dev \
  librsvg2-dev \
  patchelf \
  pkg-config
```

Then run the app from source:

```sh
pnpm install
pnpm tauri:dev
```

Build Ubuntu packages:

```sh
pnpm tauri build --bundles deb,appimage
```

The generated artifacts are written under `src-tauri/target/release/bundle/deb` and `src-tauri/target/release/bundle/appimage`.

The `release-linux` GitHub Actions workflow builds these artifacts on Ubuntu 22.04, uploads them to the workflow run as `lilimit-ubuntu-packages`, and attaches them to a draft GitHub release. See [Releases](#releases).

The same Makefile shortcuts work on Ubuntu:

```sh
make install
make dev
make check
make build
make tauri-build
```

## Build on macOS

Install Xcode Command Line Tools, Node.js, pnpm, and Rust. Then build a local DMG:

```sh
pnpm install
pnpm tauri build --bundles dmg
```

The `release-macos` GitHub Actions workflow builds one universal DMG for Apple Silicon and Intel, uploads it as `lilimit-macos-packages`, and attaches it to the draft created by `release-linux`. Until the Apple secrets below are set, releases are signed ad hoc, so macOS may require **Open Anyway** on first launch.

## Releases

Push a tag like `lilimit-v0.2.0`, wait for `release-linux`, then run the `release-macos` workflow on the same tag. Publish the draft after checking both platforms. Two things are optional and switch on by themselves once their keys exist.

### Updates

Create a key pair once and keep the private key and its password in a safe place. If they are lost, installed copies can no longer be updated.

```sh
pnpm tauri signer generate -w ~/.tauri/lilimit.key
gh secret set TAURI_SIGNING_PRIVATE_KEY < ~/.tauri/lilimit.key
gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD
```

Then put the content of `~/.tauri/lilimit.key.pub` into `plugins.updater.pubkey` in `src-tauri/tauri.conf.json`. Releases built after that carry signed updates and a `latest.json`. Copies installed before that have no key and need one more manual download.

### Notarization

This needs a paid Apple Developer account. Export a **Developer ID Application** certificate as a `.p12` file, create an App Store Connect API key with the Developer role, and set all five secrets:

| Secret | Value |
| --- | --- |
| `APPLE_CERTIFICATE` | the `.p12` file in Base64: `base64 -i certificate.p12` |
| `APPLE_CERTIFICATE_PASSWORD` | the password of the `.p12` file |
| `APPLE_API_ISSUER` | the issuer ID of the API key |
| `APPLE_API_KEY` | the key ID |
| `APPLE_API_KEY_P8` | the content of the `.p8` file |

## Notes

- The window is frameless, non-resizable, and always on top where the OS/window manager supports it.
- The menu bar or tray item shows compact bars or text like `Codex 71%  Claude 42%`. Its menu lists the current limits and can show or hide the widget, refresh, open settings, or quit.
- Press `Cmd+Shift+L` on macOS or `Ctrl+Shift+L` on Linux to show or hide the widget. The menu names this shortcut beside **Hide widget**. In the widget, the number keys switch tabs, `Cmd/Ctrl+R` refreshes, and `Cmd/Ctrl+,` opens settings.
- Codex usage is read from ChatGPT OAuth or personal-access-token credentials in `~/.codex/auth.json` and fetched from the ChatGPT usage endpoint. API-key-only Codex auth cannot read these usage stats.
- Claude usage is read from the active profile's `.credentials.json` and fetched from Anthropic's OAuth usage endpoint. On macOS, optional Keychain access can read Claude Code's credential item when explicitly enabled. Claude Code owns these credentials, so lilimit does not refresh expired Claude OAuth tokens directly; use the settings sign-in action or run `claude auth login --claudeai` to re-authenticate. Claude refreshes are rate-limited to 5 minutes, and Anthropic `429` responses use exponential backoff while keeping the last successful Claude data visible as stale.
- Browser cookie import and Chrome Keychain cookie decryption are intentionally not implemented; lilimit uses local CLI OAuth credentials instead.
- Display preferences and the last reported window position are stored in lilimit's local `settings.json`.
- Always-on-top behavior is compositor-dependent on Ubuntu. GNOME on X11 usually honors it more consistently than GNOME on Wayland.
- Global shortcut behavior is compositor-dependent on Ubuntu. GNOME Wayland may restrict app-managed global shortcuts.
- Restoring a saved position is also compositor-dependent on Ubuntu Wayland; macOS and GNOME X11 are generally more predictable.
- Tray/status icons and tray text on Ubuntu GNOME are desktop-extension/session dependent. GNOME Wayland may require AppIndicator-style support for the icon to appear, and may not show the compact text title even when lilimit updates it. The bars are rendered as an icon and are usually more portable than tray text.
- The window uses an opaque compact background because transparent frameless windows are less reliable across Linux desktop environments.
- When a provider cannot be read, the last numbers stay visible with their age and the reason.
- The limit windows, pace, saved resets, alerts, and price tables follow [CodexBar](https://github.com/steipete/CodexBar) (MIT).
- Hermes integration is intentionally not implemented yet.
