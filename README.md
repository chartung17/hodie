# Hodie

*Hodie* (Latin for "today") is a free, open-source desktop calendar for
Windows, macOS and Linux, built around **reminders you can rely on**.

> **Status: early development.** This first version contains the app shell and
> the reminder engine. The calendar itself (events, recurrence, ICS
> import/export, Google Calendar sync) is still to come.

## Goals

- Free and open source (MIT)
- Recurring events and per-event reminders
- **Reminders are never lost**: if your computer is asleep or off when a
  reminder is due, it appears as soon as Hodie is running again, even if the
  event is already over
- All due reminders in one window that stays on top of other windows and can
  be minimized without snoozing or dismissing anything
- Runs quietly in the system tray, and closing the window doesn't quit it
- Can start automatically when you log in
- ICS import/export
- Two-way Google Calendar sync

## What works today

- System tray icon (Open Hodie / Show reminders / Quit)
- Closing a window hides it to the tray instead of quitting
- "Start Hodie when I log in" setting, which starts Hodie hidden in the tray
- Only one copy runs at a time. Opening it again just brings up the
  existing window
- Reminders: add a reminder for a date and time, and it shows in the reminders
  window when due, with Dismiss and Snooze

## How reminders work

Hodie doesn't try to fire each reminder at an exact moment, which goes wrong
if the computer is asleep at that moment. Instead it saves every reminder's
state (pending, snoozed until a time, or dismissed) and checks every 15
seconds, including right after startup and after waking from sleep: **anything
whose time has passed and that you haven't dismissed is shown.** A reminder
can be late, but it can't go missing.

## Developing

### One-time setup (Windows)

1. Install [Rust](https://www.rust-lang.org/tools/install) (`rustup`). When it
   asks, let it install the Visual Studio C++ Build Tools.
2. Install [Node.js](https://nodejs.org/) (the LTS version).
3. WebView2 is already part of Windows 10 and 11, so there's nothing to install.

For macOS and Linux prerequisites, see
[Tauri's guide](https://v2.tauri.app/start/prerequisites/).

### Run it

```sh
npm install         # first time only
npm run tauri dev   # starts the app with live reload
```

Run the reminder engine's tests with:

```sh
cd src-tauri
cargo test
```

### Make installers locally

```sh
npm run tauri build
```

The installers end up in `src-tauri/target/release/bundle/`.

## Releasing

Installers for Windows, macOS and Linux are built automatically by GitHub
Actions:

1. Set the new version in `src-tauri/tauri.conf.json` (and `package.json` /
   `src-tauri/Cargo.toml` to match), merge it to `main`.
2. Tag that commit and push the tag:
   `git tag v0.1.0 && git push origin v0.1.0`
3. The **Release** workflow builds the installers and attaches them to a
   *draft* GitHub Release. Review it, then click **Publish**.

The builds aren't code-signed yet, so Windows SmartScreen and macOS Gatekeeper
will warn when you install them.

## Project layout

```
index.html, src/main.ts       Main window (reminders list + settings)
reminders.html, src/reminders.ts   The always-on-top reminders window
src/styles.css                Shared styles
src-tauri/src/lib.rs          App setup: tray, windows, plugins, commands
src-tauri/src/reminders.rs    Reminder data, storage and "what's due" logic
src-tauri/tauri.conf.json     App and window configuration
.github/workflows/            CI and release pipelines
```

## License

[MIT](LICENSE)
