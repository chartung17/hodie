# Hodie

*Hodie* (Latin for "today") is a free, open-source desktop calendar for
Windows, macOS and Linux, built around **reminders you can rely on**.

> **Status: early development.** The calendar, repeating events, reminders and
> ICS import/export work. Google Calendar sync is still to come.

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

- Month, week, day and list views. Click an empty day or time to add an
  event; click an event to change or delete it
- Several calendars (e.g. Personal, Work, Family), each with its own color,
  shown or hidden with a checkbox. Hidden calendars still give reminders
- Timed and all-day events, with notes
- Repeating events: daily, weekly (on chosen days), monthly (on a date, the
  nth weekday or the last weekday), yearly; every N days/weeks/months/years;
  ending never, on a date, or after a number of times
- Change or delete just one occurrence of a repeating event, or all of them
- Up to 10 reminders per event ("15 minutes before", "1 day before, at
  9:00 AM" for all-day events, ...)
- Reminders window with Dismiss, Snooze and Dismiss all
- System tray icon (Open Hodie / Show reminders / Quit). Closing a window
  hides it to the tray instead of quitting
- "Start Hodie when I log in" setting (in Settings), which starts Hodie
  hidden in the tray
- Only one copy runs at a time. Opening it again just brings up the
  existing window
- Import events from an .ics file (from VueMinder, Google Calendar, Outlook,
  Apple Calendar, Thunderbird, ...) into a calendar of your choice or a new
  one, and export one calendar or all of them. Importing the same file again
  updates those events instead of adding copies
- Light and dark mode, following your system setting

## How reminders work

Hodie doesn't try to fire each reminder at an exact moment, which goes wrong
if the computer is asleep at that moment. Instead, every 15 seconds it looks
at everything between its last check and now, so after the computer has been
asleep or off, that one check covers the whole time it was away. Each reminder
it finds is saved with its own state (pending, snoozed until a time, or
dismissed), and **anything whose time has passed and that you haven't
dismissed is shown.** A reminder can be late, but it can't go missing.

Two details:

- If a repeating event missed several reminders while the computer was off
  (say, a daily reminder during a week away), only the most recent one is
  shown, not one per day.
- If an event has several reminders (say, 1 hour and 15 minutes before), a
  later one replaces an earlier one that's still showing, so each occurrence
  appears once.

## Where your data is kept

Everything is saved in `calendar.json` in Hodie's app data folder:

- Windows: `%APPDATA%\io.github.chartung17.hodie`
- macOS: `~/Library/Application Support/io.github.chartung17.hodie`
- Linux: `~/.local/share/io.github.chartung17.hodie`

Events are stored the way the iCalendar standard stores them (a start time in
a named time zone, plus a standard repeat rule), so a daily 8:00 event stays at
8:00 when daylight saving time starts or ends.

## Developing

### One-time setup (Windows)

1. Install [Rust](https://www.rust-lang.org/tools/install) (`rustup`). When it
   asks, let it install the Visual Studio C++ Build Tools.
2. Install [Node.js](https://nodejs.org/) (the LTS version).
3. WebView2 is already part of Windows 10 and 11, so there's nothing to install.

For macOS and Linux prerequisites, see
[Tauri's guide](https://v2.tauri.app/start/prerequisites/). On Linux, the
Open/Save dialogs use your desktop's standard file dialog service
(xdg-desktop-portal), which GNOME and KDE include.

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
index.html, src/main.ts            Main window: the calendar (FullCalendar)
src/editor.ts                      The event editor
src/recurrence.ts                  Repeat options <-> iCalendar repeat rules
src/dialogs.ts                     Small question dialogs
src/calendars.ts, src/sidebar.ts   The list of calendars and the sidebar
reminders.html, src/reminders.ts   The always-on-top reminders window
src/shared.ts, src/styles.css      Shared types, helpers and styles
src-tauri/src/lib.rs               App setup: tray, windows, plugins, commands
src-tauri/src/calendar.rs          Events, time zones, expanding repeats
src-tauri/src/reminders.rs         Finding reminders whose time has come
src-tauri/src/store.rs             Saving and changing events and reminders
src-tauri/src/ics.rs               Reading and writing .ics files
src-tauri/tauri.conf.json          App and window configuration
.github/workflows/                 CI and release pipelines
```

## License

[MIT](LICENSE)
