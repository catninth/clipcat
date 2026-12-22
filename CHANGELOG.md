# Changelog

## Unreleased

## 0.11.4 – 2026-12-22

- Show clips from more folders in the gallery, for example after moving them to another drive. Add the folders under **Settings → Gallery**.
- Show a loading indicator while the player opens a clip, and keep its 16:9 frame until the picture size is known.
- Load long clips faster in the player by reading less data.

## 0.11.3 – 2026-12-07

- Remember the player volume and mute state when switching clips and after restarting ClipCat.
- Remove the native hover tooltips that appeared over buttons and controls.

## 0.11.2 – 2026-11-20

- Use one button to play or pause a clip. Pause keeps the current position instead of returning to the beginning.

## 0.11.1 – 2026-11-19

- Use one button to play or stop a clip. Stop returns to the beginning. Click the video or press Space to pause and resume in place.
- Switch clips with the arrows halfway down the left and right edges of the video, including in full screen.
- Loop a selected A–B range. The whole-clip repeat control has been removed.

## 0.11.0 – 2026-11-19

- Move playback controls below the video and preview frames by hovering over the timeline. Adjust playback from 0.1× to 5×, skip five seconds, or loop a selected range.
- Save a frame-accurate selection as a sibling MP4. The optional trash checkbox recycles the original after the new clip has been saved.

## 0.10.4 – 2026-11-19

- Handle Space and Escape in the player right after it opens or changes state, instead of occasionally ignoring the key press.

## 0.10.3 – 2026-11-19

- Follow the selected microphone when Windows gives it a new device ID, for example after moving it to another USB port, instead of warning on every start.
- Remember a dismissed microphone warning across restarts until that microphone returns.
- Show the missing microphone's name in bold and shorten the warning text.

## 0.10.2 – 2026-11-19

- Trim clips in the player and save the result as a copy or replace the original.
- Toggle playback once per Space press, even when the video or a button has focus.
- Shorten the tray menu's exit label.

## 0.10.1 – 2026-11-12

- Rename the playing clip in ClipCat or Windows Explorer without interrupting playback or seeking.
- Step through the filtered gallery with the player's previous and next buttons, including across gallery pages.
- Sort clips by filename, length, creation time, or file size. Click the same field again to reverse the order.
- Update the English and Hungarian translations and remove empty hints from Settings.

## 0.10.0 – 2026-11-04

Changes since v0.9.0.

### Added

- Add a microphone volume control from 0% to 200%, with a default of 100%. Apply volume changes to recordings without rebuilding the replay buffer.
- Add a microphone test with playback at the selected volume and a live level meter, with Hungarian and English labels.

### Fixed

- Recover replay saving and capture after encoder failures, and time out stalled in-memory replay saves.
- Release the microphone test's temporary stream when device enumeration fails, including failures received after closing Settings.

### Compatibility

- Existing settings retain 100% microphone volume.
- The microphone test previews audio through the WebView rather than the OBS recording chain. Use headphones to avoid feedback.

### Tests

- Add regression coverage for device enumeration failures, cleanup after unmount, unavailable devices, and selected or default microphone playback cleanup.

## 0.9.0 – 2026-11-02

Changes since v0.8.1.

### Added

- Remember the last microphone's device ID and name across launches, and automatically reconnect the same input when it becomes available again.
- Show a Hungarian or English warning modal when the microphone is missing at startup, disconnects, or cannot be restored. Each outage shows one warning, with a shortcut to Settings.

### Changed

- Check microphone availability every two seconds and restore the remembered device if the capture source changes unexpectedly.
- Refresh the microphone list in Settings without discarding unsaved edits, and show the remembered name for disconnected inputs.
- Keep the physical input initially selected through **System default** instead of following later system-default changes.

### Fixed

- Prevent microphone recovery from silently switching to another input or interrupting video and desktop audio capture.
- Check for updates using the public release manifest so exhausted GitHub REST API rate limits no longer block update discovery.

### Compatibility

- Preserve existing microphone selections and migrate older settings automatically. Microphone-off mode remains off; selecting a different input explicitly replaces the remembered device.
- Identify microphones by device ID rather than display name so two devices with the same name cannot replace one another.

### Tests

- Add regression coverage for microphone persistence, default-device changes, disconnects, reconnection, capture isolation, source correction, and warning-modal lifecycle.
- Verify the Hungarian warning and Settings layout in Chromium with a long device name and keyboard dismissal.

## 0.8.1 – 2026-10-13

Changes since v0.8.0.

### Fixed

- Fix the License button to open ClipCat's license file.

### Changed

- Set the author name to Cat Ninth.

## 0.8.0 – 2026-10-10

Changes since v0.7.0.

### Added

- Add a configurable **Toggle replay buffer** global shortcut under **Settings → Keyboard shortcuts**, with support for changing or clearing the binding.
- Show enabled/disabled notifications in the existing save-popup style when toggling replay through the shortcut, sidebar switch, or tray menu. Failed changes show an error notification.

### Changed

- Share replay-state handling across keyboard, sidebar, and tray controls, with serialized toggles based on the current engine state.
- Add Hungarian and English US translations for the shortcut, hints, and notifications, and update notification-setting labels to cover replay toggles as well as saves.

### Compatibility

- Leave the new shortcut unassigned on both new and existing installations to preserve existing bindings. Assigned shortcuts are checked for conflicts and retained across launches.
- Replay toggles preserve independent manual recordings and respect the existing notification and sound preferences.

### Tests

- Add regression coverage for shortcut capture, saving, restoring, and clearing in both languages, settings migration, and invalid or duplicate bindings.

## 0.7.0 – 2026-10-02

Changes since v0.6.1.

### Added

- Add **Monitor capture** and **Automatic game capture** modes, with a monitor selector and automatic fallback to the primary display when the selected monitor is unavailable.
- Add optional AFK replay pausing with 10- or 30-minute, 1-, 2-, or 3-hour presets and custom timeouts from 10 to 86400 seconds. Keyboard or mouse input resumes replay if it is enabled; manual recordings continue with video and audio unaffected, and pending replay saves finish before pausing.
- Add an AFK pause indicator to the sidebar and tray tooltip.
- Add numeric inputs for custom replay lengths (10–1200 seconds) and integer bitrates (from 5 Mbps up to the frame-rate limit), with inline validation and one-unit slider steps.
- Identify the microphone used by **System default** with a localized default label on Windows and Linux.

### Changed

- In monitor mode, name and group replay clips by the application active when saving, and manual recordings by the application active when recording stops. Known games retain their friendly names; other applications use their executable names.
- Use the selected monitor's dimensions for native-resolution capture and bitrate recommendations.
- Replace settings dropdowns with styled, keyboard-accessible menus supporting type-ahead search, disabled options, and positioning within the viewport.
- Add Hungarian and English translations for the new controls, validation messages, and status indicators.
- Run microphone enumeration on a background worker and add `pactl` dependencies to Linux `.deb` and `.rpm` packages.

### Fixed

- Prevent settings section headings from overlapping the scroll fade.
- Show the saved-recording notification after successful finalization even if subsequent audio synchronization fails.

### Compatibility

- Existing installations retain automatic game capture and their saved desktop fallback preference. New installations default to monitor capture. AFK pausing is disabled by default for both.
- Changing the capture mode or monitor clears the replay buffer and is blocked during manual recording.
- AFK detection supports Windows and Linux X11. On Wayland, AFK detection is unavailable and the screen-sharing portal controls display selection. Controller-only input does not reset the AFK timeout.

### Tests

- Add regression coverage for AFK pause/resume and manual-recording isolation, capture settings migration, monitor selection and clip naming, custom numeric values, default microphone labeling, and dropdown keyboard navigation and accessibility.

## 0.6.0 – 2026-09-26

### Updates

- Use the shared `catninth-updater` Rust library for stable GitHub release checks, patch notes, signed downloads, and installation.
- Preserve automatic checks every six hours, localized notifications, and user-triggered installation.
- Recheck recording and clip-saving activity after downloading and reserve installation under the capture operation lock.
- Stop the capture engine and release the single-instance lock before handing off to the Windows installer or restarting after installation.
- Add updater state, progress, version precedence, and capture/installation regression tests.

## 0.5.0 – 2026-09-26

### Added

- Hungarian and English US translations, with the initial selection based on the Windows display language.
- Info section at the bottom of Settings: update check, license link, and GitHub icon.

### Fixed

- Disk save timeout, segment protection, session identification, storage and RAM limits.
- Recording engine and microphone lifecycle; working fallback after hardware encoder failures.
- Settings validation and serialized saving; protection for active recordings during reconfiguration and updates.
- Fragmented MP4 for manual recordings; finalization error reporting and preservation of partial files.
- Restricted IPC/CSP/file access, verified OBS packaging, and a GLib security backport.
- Hotkey capture cancellation, paginated gallery, bounded thumbnail cache and logging.
- CI and release workflows build the embedded UI before running native tests.

### Verification

- Regression tests and audit evidence: `docs/audit-verification.md`.

## 0.4.1 – 2026-09-21

### Fixed

- Hotkeys now work while games that swallow Windows global hotkey events have focus, such as League of Legends in borderless mode.
- Prevent duplicate actions between native hotkey events and fallback key polling.
