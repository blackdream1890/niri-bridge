# Changelog

## 1.4.2

- Distinguish missing routes, unreachable hosts, refused connections, timeouts, interrupted sessions and input failures. Show failed attempts and connection details while a desk retries.
- Keep previously connected computers out of first-time LAN setup during a disconnect. Show a recovery only after the device returns and local input is ready. Other offline screens remain visible.
- Remember exact reviewed LAN permissions privately. Rechecking a previous approval requires a deliberate action. An existing managed UFW rule no longer rewrites its installation record.
- The signed Android 1.2.0 APK is unchanged.

## 1.4.1

- Offer a matching saved desk when a computer that used to host a desk is now alone on a different LAN. Read the current layout from the paired host before switching.
- Prefer the matching host and port when joining. Ask users to choose when more than one host could apply.
- Show the joining computer’s LAN address when a preview fails on a known subnet. Allow the host to review a narrow UFW rule for a missing invited computer, independently of the legacy pair selection.
- Document per-app background restrictions for Android receivers. The signed Android 1.2.0 APK is unchanged.
- Update zbus to 6.12.0 for RUSTSEC-2026-0752.

## 1.4.0

- Choose the computers, phones and tablets to share with. Preview a saved arrangement or a new layout before starting. Switch between computers only, this computer with Android, or a custom selection.
- Join a paired host from a read-only, authenticated preview. Only invited computers can request the layout. Joining requires confirmation and existing computer pairings.
- Refresh changed display groups while preserving offline outputs. Check Android identities when joining a shared layout. The signed Android 1.2.0 companion is unchanged.

## 1.3.0

- Show connection problems and receiver status on the desk. Start a paused desk directly from Screen connections and preview a saved desk that matches the local network.
- Offer a confirmed, NetworkManager-managed Wi-Fi reconnect for incomplete incoming connections. Recheck the desk after reconnecting. Keep host addresses and ports together in the editor.
- Recover a paired computer at a new address on the same LAN using a single local name, its pinned certificate, the original port, desk name and membership. Preserve manual setup and legacy connections.
- Keep established computer-to-computer control when an unrelated device changes without affecting either endpoint or its edges. Release both sides on a stale return. Keep the Android 1.2.0 companion.

## 1.2.2

- Update zbus to 6.11.1 for RUSTSEC-2026-0740. The first packaged desktop release of the 1.2 series includes the shared desk features below and pairs with Android 1.2.0.

## 1.2.1 (source tag only)

- Fix the Android setup link in the Chinese desk guide bundled with desktop installations. The desktop packages include the shared desk features listed below.
- Keep the signed Android 1.2.0 companion and keyboard helper unchanged. Existing Android 1.2.0 installations require no update.

## 1.2.0 (source tag only)

- Arrange Niri computers and Android phones or tablets together on saved desks. Keep pair mode available.
- Route a single input source across multiple authenticated computers and Android receivers. Match Android returns by position within the contacted edge.
- Keep inactive screens in place, handle rotation and reject stale shared edits. Reload saved positions after reconnection.
- Keep network forwarding independent of virtual input setup. Discard delayed input and require the new destination to confirm readiness.

## 1.1.0

- Add an optional Android LAN receiver with pinned mutual TLS, foreground approval and lock-screen release.
- Share a phone with the selected desktop peer. Show both entry spans on the desktop maps and route returns by the crossed phone edge, including when the physical mouse belongs to the other desktop.
- Add saved phone layouts, Android keyboard and touchpad mappings, and a focused delivery test.
- Support the phone’s own input method with an optional USB-activated local keyboard helper. Keep the cursor pointing up and left at every screen edge.
- Discard stale reports during short Android window transitions and offer reconnection to trusted computers while the phone remains unlocked.

### Toolchain and dependencies

- Use Rust 1.101.0 for local and CI builds. The minimum supported Rust version remains 1.98.
- Update Tokio to 1.53.5 and keep patch updates on the 1.53 LTS branch.
- Update zbus to 6.9.0, serde_json to 1.0.157 and rustix to 1.1.7 to address RustSec advisories. Replace withdrawn versions of Serde and pin-project-lite and refresh the third-party notices.

## 1.0.0

- First stable release for Ubuntu 26.04 on Linux x86_64, with physically accepted Niri sharing and saved-device use. KDE Plasma 6.6 Wayland retains earlier basic keyboard/pointer acceptance and isolated KWin/Portal coverage; its hardware scenarios were not revalidated in the 1.0 rollout.
- Retain multiple paired computers, certificates, fingerprints, connection settings and screen connections. Select one sharing target at a time; switching stops sharing until an explicit Start sharing.
- Provide copyable local LAN addresses, reviewed per-peer firewall authorization and actionable connection preparation. Preserve existing input access, paired identities and firewall state; block invalid wildcard destinations and starting with unsaved settings.
- Ship the Ubuntu amd64 Debian package, portable archive, corresponding source with locked dependencies, and SHA256SUMS through the checked-source release pipeline.
- Retain the documented limits for certificate renewal, extended input and suspend scenarios, unvalidated platforms and simultaneous multi-computer sharing.

## 1.0.0-rc.2

- Add a separate LAN firewall authorization action in Devices & pairing. Review one private IPv4 peer and the saved listening port before administrator authentication; retain existing input access and paired identities.
- Bind the reviewed firewall plan to its exact bytes and revalidate its route before applying a narrow UFW rule. Preserve disabled UFW and external rules, and track only rules created by this action.

- Prevent saving wildcard listening addresses as the other computer's connection address. Switching from waiting to connecting clears an unspecified address and asks for a reachable IP or hostname.
- Reject unspecified IPv4/IPv6 destinations before opening a network connection and show an actionable address hint. Existing configurations remain editable, while wildcard listening, DNS, loopback and normal IPv4/IPv6 destinations remain supported.
- Release the settings lock on failed preparation as well as completed edits, including when a concurrently spawned process inherited the file descriptor.

## 1.0.0-rc.1

- Refresh the security baseline to rustls 0.23.46, rustls-webpki 0.103.16 and Tokio 1.53.3. Migrate to maintained zbus 6 and its integrated wire types instead of the retired standalone zvariant crates. Retain the zero-warning dependency audit gate.

- Keep multiple explicitly paired computers and their public certificates and SHA-256 fingerprints. Importing another computer keeps earlier pairings and the current selection; repeated imports do not reset saved settings.
- Select a saved computer from Devices & pairing. Switching first stops sharing, restores that computer's connection address and local screen connections, and leaves sharing stopped until Start sharing is chosen.
- Retain legacy single-peer configurations and identities. Saved computers use independent fingerprint-addressed public certificate files; equal names do not replace one another's trust.
- Trust only the selected computer in TLS. Refuse selection while that configuration is running, including calls with a different runtime directory. Verify saved certificate fingerprints again before connecting.
- Preserve per-computer settings in the same revision-checked transaction as screen-layout changes. Cover failed writes, unacknowledged layout rollback, changed certificates, stale edits and switching away and back.
- Add English and Simplified Chinese saved-device controls and three-device installation/upgrade/removal checks.

This is a release candidate for Ubuntu 26.04 x86_64 with Niri 26.04 or KDE Plasma
6.6 Wayland. Physical multi-device switching acceptance and the stable-release
decision remain pending; see [the release checklist](docs/multi-device-pairing.md).

## 0.3.0-beta.3

- Keep native pairing-file dialogs alive until the user selects a file or cancels, fixing export and import buttons that appeared to do nothing on Niri and KDE.
- Reuse the pending chooser on repeated clicks and close it when its parent is destroyed; late responses cannot export or initiate pairing.
- Add real GTK chooser regressions for public-certificate export, import review, cancellation, reopening and parent cleanup. Fingerprint confirmation remains mandatory.

## 0.3.0-beta.2

- Update rustls to 0.23.45 to address RUSTSEC-2026-0285; keep the release audit gate enabled.

- Automatically detect Niri and KDE Plasma Wayland from the active compositor socket.
- Discover KDE logical output geometry, including fractional scaling and rotated displays.
- Add a pointer-only RemoteDesktop Portal / libei backend with explicit desktop consent, revocation handling and no screen or clipboard capture.
- Share the existing capture, paired TLS, recovery, keyboard and native touchpad paths across both desktops.
- Identify graphical sessions from logind when launched by the user service; check KWin virtual-device readiness without accessing its protected process file descriptors.
- Keep KDE Breeze title-bar controls at their native proportions with visible icons, remove the inherited light top border, and use explicit tray pixels on fresh installations.
- Add an isolated two-output KWin capture/injection and authorization-revocation regression, including a stale Niri environment. KDE X11 remains unsupported.


## 0.2.0-beta.3 — 2026-09-09

- Opening the interface leaves sharing stopped until the user starts it. Stopping sharing releases input; quitting from the tray waits for sharing to stop before closing the application.
- Physical touchpad handoff restores a coherent neutral state to the compositor instead of only releasing the evdev grab. An isolated Linux-kernel test checks all initial, captured and next contact-slot combinations, including contacts held at stop. A real libinput observer checks pointer motion, three/four-finger gestures and input leakage; a separate case reproduces and repairs legacy ghost contacts.
- Ubuntu `.deb` packages install runtime dependencies and apply updates when the desktop application is reopened. The portable installer uses the same safe lifecycle.
- Upgrades automatically back up previous application files and settings, preserve identities and custom files, and leave sharing stopped. Login startup now opens only the interface.
- Legacy touchpad input can be restored without restarting the desktop or rebinding the hardware driver. Protocol mismatches are reported separately from ordinary connection failures.
- Multiple user-defined screen connections between the same two computers, with independent displays, edges and ranges. A crossing can return through a different connection.
- The GTK editor adds, selects and removes connections without overwriting other drafts; numbered, colored endpoints identify each pair.
- Stable connection IDs select the correct target display and return position. Capture uses one worker with multiple edge surfaces, allowing only one active capture.
- Existing single-edge configurations remain readable. Saving converts them to the multiple-edge format while preserving comments and unrelated settings.
- Overlapping ranges on the same display edge are rejected. Missing displays disable the affected connection while other matched connections remain usable.
- Completed configuration transactions explicitly release their file lock, including when a concurrent subprocess inherited a descriptor before exec.
- Local agent instructions are excluded from published source. Contribution and release guides clarify public attribution choices.

This version uses **input protocol 5** and must be installed on both computers.
Keep a configuration backup before upgrading: earlier versions do not read the
new `[[edges]]` format. Both initial desktops passed upgrade, repeated Start/Stop, window hiding, tray
quit, idle reopening and reconnection checks. The user confirmed normal local
touchpad movement and three/four-finger gestures after stopping, plus both
physical screen connections. Isolated tests also cover different return edges,
mapped positions and held-key cleanup. Broader hardware and long suspend
acceptance remain open.

## 0.2.0-beta.1

First public beta, targeting Ubuntu 26.04, Niri 26.04 and Linux x86_64.

- Bidirectional keyboard and pointer sharing, including native three/four-finger touchpad gestures that follow the pointer.
- Touchpad frame timestamps and asynchronous input readiness preserve pointer responsiveness.
- Paired-certificate TLS 1.3, bounded input handling, session-lock checks and recovery of held input state.
- Native GTK interface for connection status, pairing, selected input devices, startup preferences and synchronized screen-entry settings.
- English source interface and complete Simplified Chinese translation; language changes preserve unsaved edits.
- User installation, previewable removal, retained user configuration and explicit administrator authorization for input permissions.
- GPL-3.0-or-later licensing, retained dependency notices, reproducible build instructions and corresponding-source archives with locked dependencies.
- Migrated the retired rustls-pemfile wrapper to the supported rustls PEM interface.

### Compatibility and limits

Both computers should install the same release. This beta uses input protocol 4.
Other compositors and operating systems are not yet validated. Long suspend cycles,
a wider range of physical devices, complete input-method editing scenarios and
all combined gestures still need broader acceptance. Certificates are not renewed
automatically. See the setup and testing guides before deploying updates.
