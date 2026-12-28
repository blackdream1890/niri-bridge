# NiriBridge

English · [简体中文](README.zh-CN.md)

Keep your keyboard and touchpad gestures with your pointer across Niri and KDE Plasma desktops.

NiriBridge shares keyboard, mouse and touchpad input between two Ubuntu Wayland computers running Niri or KDE Plasma. Each computer renders its own desktop. Move the pointer through a configured screen edge and the keyboard follows automatically; three-finger workspace switching and four-finger overview gestures follow the same destination.

**NiriBridge 1.1.0 adds Android over the LAN.** Move the pointer between two paired desktops and one phone. Set each desktop’s entrance under **Android phone** and check both paths in **Screen connections**. Cross the phone’s left edge to reach a laptop on its left or the top edge to return to a monitor above it.

Download the signed APK or the Android ZIP with the optional phone keyboard helper from [Releases](https://github.com/blackdream1890/niri-bridge/releases/tag/v1.1.0). See the [Android guide](https://github.com/blackdream1890/niri-bridge/blob/v1.1.0/android/README.md) for pairing, permissions and phone input methods. Some devices pause background apps briefly during window changes.

**Version 1.0 remembers multiple paired computers.** Each keeps its
certificate, fingerprint, address and screen connections. Choose one sharing
target in Devices & pairing; switching stops sharing until you explicitly start
it again. Adding a computer preserves earlier pairings and the current selection.

**Version 0.3 adds automatic Niri/KDE Plasma detection and a user-authorized libei pointer backend for KDE.** Keyboard and native touchpad input retain the uinput path. KDE gestures follow KDE’s own bindings; they are not remapped to Niri actions. KDE X11 is not supported.

**Version 0.2 adds a native desktop interface** with live connection status, Start/Stop sharing controls, pairing, screen arrangement and input preferences. English is the default interface language, with a complete Simplified Chinese catalog. The language follows your desktop by default and can be changed in Preferences without restarting input sharing or losing unsaved edits.

Version **1.0.0** is the first stable release for Ubuntu 26.04 on Linux x86_64. Niri 26.04 sharing and saved-device use have physical acceptance. The KDE Plasma 6.6 Wayland backend has earlier basic keyboard/pointer acceptance and isolated KWin/Portal coverage; the 1.0 rollout has not repeated its hardware acceptance. The project is licensed under **GPL-3.0-or-later**; see [LICENSE](LICENSE) and [third-party notices](THIRD_PARTY_NOTICES.md). Supported behavior and remaining acceptance limits are documented below.

## Desktop interface

Download the Ubuntu 26.04 amd64 **`.deb` package** from [GitHub Releases](https://github.com/blackdream1890/niri-bridge/releases) and verify it against `SHA256SUMS`. Open it with your package installer, or run `sudo apt install ./niri-bridge-1.1.0-ubuntu26.04-amd64.deb`. Ubuntu resolves the runtime dependencies. Then open **NiriBridge** from your application launcher.

The portable x86_64 archive remains available. After installing the [runtime dependencies](docs/setup.md), extract it and run as your desktop user:

```sh
python3 scripts/install.py
niri-bridge-ui
```

For a source checkout, first run `cargo build --locked --release`. The separate source release archive includes the locked Rust dependencies for an offline Cargo build after installing the required toolchain and system packages.

Opening NiriBridge leaves sharing stopped until you click **Start sharing**. **Stop sharing** keeps the interface open; **Quit NiriBridge** in the tray stops sharing before the application closes. Update both computers together. The installer safely stops the previous version, backs up existing application files and settings, and preserves identities, pairing, input permissions and customized service definitions.

![NiriBridge overview using demo data](docs/images/en/overview.png)

Screenshots use demo device names, fingerprints and a sample connection round-trip time.

The interface provides:

- **Overview:** authenticated connection state, the current control target and measured connection round-trip time.
- **Screen connections:** add multiple pairs of entry edges, select each pair's displays and ranges, or drag the other computer's screen group to adjust the selected connection. Saving synchronizes all connections over the existing encrypted link.
- **Devices & pairing:** save multiple trusted computers, switch the selected sharing target, export the local public pairing file and review new certificate fingerprints.
- **Preferences:** choose physical input devices, enable native touchpad gestures, manage automatic startup and select the interface language.
- **System tray:** open the interface, start/stop sharing or quit NiriBridge. Closing the window hides it in the tray; quitting from the tray stops sharing.

The UI manages the standard `niri-bridge.service` user service. The login preference starts only the interface through `niri-bridge-ui.service`; sharing is started explicitly. A manually started instance is identified separately so the interface can avoid acting on the wrong process.

## Pair and connect

1. Open NiriBridge on both computers. Existing configurations load automatically; otherwise create an identity and select the input devices to share.
2. Export a pairing file from each computer and import it on the other. Compare the full SHA-256 fingerprint with the other computer's display before confirming trust. Private keys remain on their original computer.
3. Set one computer to **wait for a connection**. On the other, enter its reachable LAN address and matching port.
4. Allow access to the selected input devices if needed, then start sharing on both computers.
5. In **Screen connections**, drag the other computer into position, choose the entry displays and save. Both sides validate their current configuration before applying the change.

Screen connections configure the crossing between computers. The monitor arrangement within each computer continues to follow its desktop configuration.

To add another computer, import its pairing file and verify its fingerprint.
Earlier computers remain in **Saved computers**. Choose a computer and click
**Switch to this computer** to restore its saved settings, then select each other
and click **Start sharing** on both computers. A newly added computer starts with
its own connection settings; configure its address and screen connections before
use. Saved computers cannot control input unless they are selected.

The complete [installation and operating guide](docs/setup.md) covers dependencies, device access, firewall rules and recovery.

## Everyday behavior

| Physical input | Pointer destination | Keyboard, pointer and gestures control |
| --- | --- | --- |
| Laptop keyboard and touchpad | Laptop | Laptop |
| Laptop keyboard and touchpad | Desktop | Desktop |
| Desktop keyboard and mouse | Desktop | Desktop |
| Desktop keyboard and mouse | Laptop | Laptop |

- **Ctrl+Alt+Shift+Escape** immediately returns control to the input source. Ordinary Escape is sent normally.
- Physical input on the receiving computer ends the shared control session and restores local control.
- Sharing pauses when either session is locked, inactive or unavailable. Unlocking allows a new crossing without automatically resuming the previous capture.
- Existing KDE Connect clipboard synchronization can continue. NiriBridge does not add a second clipboard mechanism.

Choose **Stop sharing** or **Quit NiriBridge** from the tray. The command-line equivalent for stopping sharing is:

```sh
systemctl --user stop niri-bridge.service
```

## Implementation and validation

The Rust backend uses paired-certificate TLS 1.3. Selected physical keyboard events are captured before source-side input-method filtering; uinput injection on the destination supports its desktop bindings and input method. Native touchpad frames retain their timing and are routed through a local or remote virtual touchpad, allowing the destination compositor to interpret gestures. Mouse capture uses Wayland protocols; injection uses wlr-virtual-pointer on Niri or an authorized Portal/libei session on KDE.

The GTK desktop UI communicates with the backend over a private, same-user Unix socket. It does not open a web server. Settings retain existing TOML comments, reject stale edits and are written atomically. Pairing changes require an explicit fingerprint check in the interface.

Bidirectional input, native three/four-finger gestures and corrected touchpad responsiveness have been verified on the two initial Ubuntu/Niri devices. Isolated compositor tests cover control transfer, recovery and paired configuration updates. Long suspend cycles, all input-method editing scenarios and every extended gesture remain areas for continued testing. See [test coverage and commands](docs/testing.md).

## Project documents

- [Installation and usage](docs/setup.md)
- [Design and safety boundaries](docs/design.md)
- [Testing](docs/testing.md)
- [Release procedure](docs/releasing.md)
- [Contributing and translations](CONTRIBUTING.md)
- [Security](SECURITY.md)
- [Requirements and acceptance checklist](docs/requirements.md)

The primary physical validation target is Ubuntu 26.04 with Niri 26.04. KDE Plasma 6.6 Wayland has isolated test coverage; see the test record for its current acceptance limits. Other compositors and operating systems have not been validated. The repository pins Rust 1.101.0 with `rust-toolchain.toml`.
