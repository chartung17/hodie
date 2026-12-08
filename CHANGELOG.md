# Changelog

All notable changes to Hodie are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and Hodie follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added
- Automatic updates from GitHub Releases: checks for new versions in the
  background and from **Settings → Updates**, with a one-click **Update and
  restart** button in the sidebar and Settings.

## [0.1.1] - 2026-12-08

### Added
- **Compact reminders layout** (now the default) so 10+ reminders fit in the
  reminders window without scrolling, with an option to switch back to **Large**
  reminders in **Settings → Reminder size** or from the reminders window footer.
- **Google sync stopped alert:** pops up the reminders window with a warning
  banner and a **Sign in again** button whenever Google sync stops due to an
  expired or missing sign-in.
- Direct **Sign in again** button in the sidebar when Google sync is stopped,
  and immediate sync after signing back in.
- **This and following** option when deleting a repeating event occurrence
  (truncating the repeat rule and syncing the change to Google Calendar).

## [0.1.0] - 2026-11-30

### Added
- Initial release of Hodie for Windows, macOS, and Linux.
- Month, week, day, and list calendar views with timed and all-day events,
  notes, and repeating events (daily, weekly, monthly, yearly).
- Reliable reminders engine that catches up after sleep or shutdown, with an
  always-on-top Reminders window supporting Dismiss, Snooze, Snooze all, and
  Dismiss all.
- Multiple calendars with custom colors and show/hide toggles.
- Two-way Google Calendar sync with manual **Sync now** support.
- `.ics` import and export.
- System tray integration, optional autostart at login, configurable window
  close behavior, remembered window sizes/positions, and light/dark mode.

[Unreleased]: https://github.com/chartung17/hodie/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/chartung17/hodie/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/chartung17/hodie/releases/tag/v0.1.0
