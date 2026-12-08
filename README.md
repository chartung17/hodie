<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/wordmark-dark.svg">
    <img src="assets/wordmark.svg" alt="Hodie" height="64">
  </picture>
</h1>

*Hodie* (Latin for "today") is a free, open-source desktop calendar for
Windows, macOS and Linux, built around **reminders you can rely on**.

Website: <https://chartung17.github.io/hodie/> ·
[Changelog](CHANGELOG.md) ·
[Privacy policy](https://chartung17.github.io/hodie/privacy.html) ·
[Terms of use](https://chartung17.github.io/hodie/terms.html) ·
Contact: hodie.calendar@gmail.com

> **Status: early development.** The calendar, repeating events, reminders,
> ICS import/export and two-way Google Calendar sync work.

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
- Change or delete just one occurrence of a repeating event, this and
  following occurrences, or all of them
- Up to 10 reminders per event ("15 minutes before", "1 day before, at
  9:00 AM" for all-day events, ...)
- Reminders window (compact or large layout) with Dismiss, Snooze, Snooze all
  and Dismiss all
- Hodie remembers the size and position of its windows
- System tray icon (Open Hodie / Show reminders / Quit). Closing a window
  hides it to the tray instead of quitting, or, if you prefer, closing the
  main window can quit Hodie (in Settings)
- "Start Hodie when I log in" setting (in Settings), which starts Hodie
  hidden in the tray
- Only one copy runs at a time. Opening it again just brings up the
  existing window
- Import events from an .ics file (from VueMinder, Google Calendar, Outlook,
  Apple Calendar, Thunderbird, ...) into a calendar of your choice or a new
  one, and export one calendar or all of them. Importing the same file again
  updates those events instead of adding copies
- Two-way sync with Google Calendar: sync any Hodie calendar with one of
  your Google calendars, or add your Google calendars to Hodie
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

## Google Calendar sync

In **Settings**, click **Sign in with Google**. Then either click **Add Google
calendars…** to bring your Google calendars into Hodie, or edit one of your
Hodie calendars (✎ in the sidebar) and choose a Google calendar to sync it
with (or "A new Google calendar with this name").

- Changes go both ways: when Hodie starts, a few seconds after you change
  something in Hodie, every 5 minutes, and whenever you click **↻ Sync with
  Google now** (in the sidebar, under your calendars, or **Sync now** in
  Settings). Changes made on Google show up in Hodie at the next sync. When
  the first sync
  links a Hodie calendar with a Google calendar, each side gets the other's
  events.
- If an event was changed in both places between syncs, the newer change wins.
- Google calendars you can only view (like holiday calendars) can't be
  changed in Hodie.
- Google keeps at most 5 reminders per event, between 0 minutes and 4 weeks
  before it. Reminders Google can't keep (such as "9:00 AM on the day" for an
  all-day event) stay in Hodie and still work there.
- Deleting a calendar in Hodie, stopping its sync, or signing out never
  deletes anything from Google, and the events stay in Hodie.
- Hodie keeps its Google sign-in in your system's password store (Windows
  Credential Manager, the macOS Keychain, or GNOME Keyring/KWallet on Linux).

### Setting up Google sign-in (for building Hodie yourself)

Google sign-in needs an OAuth client from a Google Cloud project. Release
builds get it from the repository's GitHub secrets; local builds read it from
a `.env` file. Without one, Hodie works normally but Settings says Google sync
isn't set up.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a
   project and enable the **Google Calendar API** for it.
2. Under **Google Auth Platform**, set up the app (name, support email),
   choose **External**, and add the scope
   `https://www.googleapis.com/auth/calendar`. Under **Branding**, fill in:
   - App home page: `https://chartung17.github.io/hodie/`
   - Privacy policy: `https://chartung17.github.io/hodie/privacy.html`
   - Terms of service: `https://chartung17.github.io/hodie/terms.html`
   - Authorized domain: `chartung17.github.io`, verified in
     [Google Search Console](https://search.google.com/search-console)
3. Under **Audience**, publish the app ("In production"). In "Testing" mode,
   Google sign-ins expire after 7 days. (Until Google verifies the app,
   people signing in see an "unverified app" warning, and it's limited to
   100 users.)
4. Under **Clients**, create a client of type **Desktop app**.
5. Put its ID and secret in:
   - a `.env` file in the project folder for local builds (copy
     `.env.example`; git ignores `.env`), and
   - the repository's GitHub secrets `HODIE_GOOGLE_CLIENT_ID` and
     `HODIE_GOOGLE_CLIENT_SECRET` (Settings → Secrets and variables →
     Actions) for release builds.

Google treats a desktop app's client secret as public; sign-ins are protected
by PKCE instead. Keeping it out of the repository just means anyone who forks
Hodie uses their own Google project.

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
(xdg-desktop-portal), which GNOME and KDE include. Building on Linux also
needs `libdbus-1-dev` (for saving the Google sign-in).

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

1. Set the new version in `src-tauri/tauri.conf.json`, `package.json`, and
   `src-tauri/Cargo.toml`, update the lock files to match (`package-lock.json`
   and `src-tauri/Cargo.lock`, e.g. `npm install --package-lock-only` and
   `cargo update --workspace --offline --manifest-path src-tauri/Cargo.toml`),
   move the `[Unreleased]` entries in `CHANGELOG.md` under the new version,
   and merge to `main`.
2. Tag that commit and push the tag:
   `git tag v0.1.0 && git push origin v0.1.0`
3. The **Release** workflow builds the installers, signs the updater bundles,
   generates `latest.json`, and attaches everything to a *draft* GitHub
   Release. Review it, then click **Publish**.

The builds aren't code-signed yet, so Windows SmartScreen and macOS Gatekeeper
will warn when you install them.

### Auto-updates

Hodie checks GitHub Releases (`latest.json`) shortly after startup, every 12
hours, and whenever you click **Check for updates** in Settings. Updates are
verified with a Tauri signing keypair (one-time setup):

1. Generate a keypair on your computer:
   ```sh
   npx tauri signer generate -w ~/.tauri/hodie.key
   ```
   Keep `~/.tauri/hodie.key` somewhere safe (if you lose it, existing installs
   won't be able to verify future updates).
2. Add the repository's GitHub secrets (**Settings → Secrets and variables →
   Actions**):
   - `TAURI_SIGNING_PRIVATE_KEY`: the contents of `~/.tauri/hodie.key`
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: the password you chose (leave unset
     if you used an empty password)
   - `HODIE_UPDATER_PUBKEY`: the contents of `~/.tauri/hodie.key.pub`

## Project layout

```
docs/                              The website (GitHub Pages): home page, privacy policy, terms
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
src-tauri/src/google/              Google Calendar: sign-in, API, sync
src/google.ts                      Google sign-in and sync status in Settings
assets/                            The logo, and the script that draws it
src-tauri/tauri.conf.json          App and window configuration
.github/workflows/                 CI and release pipelines
```

## License

[MIT](LICENSE)
