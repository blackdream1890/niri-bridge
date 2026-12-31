# Niri desks

Open **Screen connections**. Select a saved desk, check the preview and choose **Switch and start sharing**. Drag a computer, phone or tablet next to another screen. A computer's outputs move as a group, retaining the arrangement reported by its compositor. Use the device and edge selectors for keyboard access. **Line up** previews a compact row. **Apply desk** saves the arrangement on the host. **Discard changes** leaves the active layout intact.

## When a desk does not connect

Check **Overview** or **Screen connections**. For a paused desk, choose **Start sharing** to reuse the saved pairing and layout. If only Android is offline, unlock that device and start LAN sharing there.

If attempts to connect go unanswered, check the host named in the message. When incoming requests repeatedly stall, the host checks which network interface is involved. For a direct Wi-Fi link managed by NetworkManager, choose **Reconnect Wi-Fi** on the host. Confirming may briefly interrupt other applications on that computer. NiriBridge checks device availability and input readiness again after reconnecting.

This check reads local connection state without scanning the LAN. It never resets a network automatically. If the button is unavailable, use system settings to reconnect to the current network.

## Moving between networks

On a joining computer, **Preview desk** appears when the selected host is outside the local subnet and one other saved desk of the same computer count matches. This is a suggestion. It neither joins the desk nor grants access. Confirm the preview with **Switch and start sharing**. If the host is unavailable, input returns to the local computer. Select a separately saved desk to use another host.

When the saved address stops responding, an active desk can look up the paired host’s name ending in `.local` through Avahi. This requires the paired name to match the computer’s local hostname. It works only on the original directly attached private IPv4 subnet. The new address must be unique. Both computers need version 1.3 or later for this fallback. The host must still prove its identity and accept the original desk name and membership. No address or firewall setting is overwritten. If multicast is blocked, the host moved to another subnet, or an Android address changed, update the address under **Devices**.

Unrelated devices may leave without interrupting an established desktop handoff if both endpoints support continuity and keep the same screens and active edges. A lock, changed crossing, lost control endpoint or incompatible version releases input for safety.

## First setup

- Pair the computers by reviewing certificates in **Devices & pairing**. On each computer choose **New desk**, the same desk name, the same host, and the same set of trusted computers. The host keeps the layout and opens Android connections. Other computers use its LAN address and matching port. Check local firewall settings. A shared network grants no access by itself.
- On the host choose **Use paired phone** or **Add phone or tablet**. Verify the Android address and certificate fingerprint and approve the host on Android. Each Android screen has an independent binding. The host can allow members to rearrange the existing screens. This cannot add devices, share keys or edit network settings.
- Use **Preview**, then **Switch and start sharing**. When live outputs differ from the template, select **Use detected screens** on the host, review and apply. Changing the participating computers requires explicit membership on each computer. A new address can be saved by editing the device.
- A dashed screen stays in its saved place while offline. Only lit seams accept crossings. Screen lock or a broken link releases control. After locking Android, unlock and restart sharing on the device. Use Ctrl + Alt + Shift + Escape for emergency release. The optional input-method helper needs reactivation after an APK upgrade or reboot.

## Compatibility and validation

The multi-computer mode requires Niri. Pair mode retains KDE and the original desktop and Android profile settings. Desks use a separate TLS application protocol. A desk has one coordinator and one physical input source at a time. The configured ceiling is 12 computers, 8 Android receivers, 32 outputs and 16 seams per device. These are validation bounds, not a performance rating. Use current companion builds for segmented Android edges. The host keeps device credentials separate from the public layout. The private desks.json file lives next to the selected configuration.

A desk uses logical output rectangles. Exact positive-length shared sides create reciprocal ports. No routing across gaps, corner-only contact, or spaces within a nonrectangular display group. Input sessions change on every hop. Rotation preserves neighboring outputs where possible. A conflicting rotation pauses that Android route until the layout is updated.

See the router tests in src/bridge/desk/tests.rs, DesktopCombinationTests in ui/test_ui.py and the Android session tests. These cover three independent identities over loopback TLS, two mobile shapes, placement, stale layout writes, session changes, boundary fractions, and finite desktop configurations. They do not substitute for testing each physical tablet or compositor.
