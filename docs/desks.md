# Niri desks

Open **Screen connections**. Select a saved desk, check the preview and choose **Switch and start sharing**. Drag a computer, phone or tablet next to another screen. A computer's outputs move as a group, retaining the arrangement reported by its compositor. Use the device and edge selectors for keyboard access. **Line up** previews a compact row. **Apply desk** saves the arrangement on the host. **Discard changes** leaves the active layout intact.

## When a desk does not connect

Check **Overview** or **Screen connections**. For a paused desk, choose **Start sharing** to reuse the saved pairing and layout. If only Android is offline, unlock that device and start LAN sharing there.

If the phone repeatedly disconnects after switching apps, check background limits for NiriBridge. On some Honor devices, go to **Settings → Apps → App launch**, find NiriBridge, switch to manual management and enable **Run in background**. Auto-launch and launch by other apps are optional. Keep the change specific to NiriBridge. Screen-off and lock still end sharing.

If two computers are waiting for members, check their desk names. Select devices on one host and use **Join a desk** on the others. When several hosts are possible, select the one already sharing the intended desk.

After a temporary interruption, the desk waits for the previous member to return. **Connection details** shows local addresses, the host and desk port. The failure count comes from actual failed attempts. A timeout only means the host did not respond in time. Missing routes, refusal, pairing failures and mismatched desks have separate messages. Recovery requires the returning device and local input readiness. Other offline screens remain offline.

If only one computer cannot join, check that the host invited it. If UFW needs a rule, on the host open **Overview → Allow a computer to join**. Choose the missing computer and enter its LAN address. Review the source, local address, interface and port before authorizing. Retry from the joining computer. Pairing is unchanged.

From 1.4.2, the private `lan-permissions.json` file stores up to 128 digests of confirmed permissions scoped to configuration, paired identity, source, destination, interface and port. These hints reduce repeat prompts. Older grants may have no record. If an administrator removes a rule, check the address under **Devices & pairing** and choose **Check and restore rule**. Granting permission alone cannot confirm a connection.

If attempts to connect go unanswered, check the host named in the message. When incoming requests repeatedly stall, the host checks which network interface is involved. For a direct Wi-Fi link managed by NetworkManager, choose **Reconnect Wi-Fi** on the host. Confirming may briefly interrupt other applications on that computer. NiriBridge checks device availability and input readiness again after reconnecting.

This check reads local connection state without scanning the LAN. It never resets a network automatically. If the button is unavailable, use system settings to reconnect to the current network.

## Moving between networks

On a joining computer, **Preview desk** appears when the selected host is outside the local subnet and one other saved desk of the same computer count matches. This is a suggestion. It neither joins the desk nor grants access. Confirm the preview with **Switch and start sharing**. If the host is unavailable, input returns to the local computer. Select a separately saved desk to use another host.

An idle host with only itself online can also suggest a single matching saved desk on another host with exactly the same computers and Android screens. Open the preview to read the current layout from that paired host before switching.

When the saved address stops responding, an active desk can look up the paired host’s name ending in `.local` through Avahi. This requires the paired name to match the computer’s local hostname. It works only on the original directly attached private IPv4 subnet. The new address must be unique. Both computers need version 1.3 or later for this fallback. The host must still prove its identity and accept the original desk name and membership. No address or firewall setting is overwritten. If multicast is blocked, the host moved to another subnet, or an Android address changed, update the address under **Edit**.

Unrelated devices may leave without interrupting an established desktop handoff if both endpoints support continuity and keep the same screens and active edges. A lock, changed crossing, lost control endpoint or incompatible version releases input for safety.

## First setup

1. Pair participating computers with each other in **Devices & pairing** and check fingerprints. On the computer that will host the desk, open **Choose devices**. It keeps the layout and connects to Android.
2. For one computer, choose **This computer + Android** and check the phones or tablets you want. **Computers only** excludes all Android devices. Select individual devices for mixed groups or use **All devices**. For local use alone, stop sharing.
3. Use **Add phone or tablet** for a new receiver. Check its address and fingerprint, unlock it and start LAN sharing. Approve each new host directly on Android at first connection. One host connects to each receiver at a time.
4. Choose **Preview**, drag the screens into place and confirm to start sharing. On each other computer select **Screen connections → Join a desk**, choose the running host, preview and confirm. If necessary, enter the host LAN address and port in **Connection settings**. Both ends need version 1.4 or later. Only paired members can request a preview. Android connection details stay on the host.
5. To change hosts, stop the old desk and select the devices on the new host. Rename conflicting desks first. For manual setup use **Advanced setup** with the same name, host and computer roster on each machine. Use **Use detected screens** to review new outputs.

- A dashed screen stays in its saved place while offline. Only lit seams accept crossings. Screen lock or a broken link releases control. After locking Android, unlock and restart sharing on the device. Use Ctrl + Alt + Shift + Escape for emergency release. The optional input-method helper needs reactivation after an APK upgrade or reboot.

## Compatibility and validation

The multi-computer mode requires Niri. Pair mode retains KDE and the original desktop and Android profile settings. Desks use a separate TLS application protocol. A desk has one coordinator and one physical input source at a time. The configured ceiling is 12 computers, 8 Android receivers, 32 outputs and 16 seams per device. These are validation bounds, not a performance rating. Use current companion builds for segmented Android edges. The host keeps device credentials separate from the public layout. The private desks.json file lives next to the selected configuration.

A desk uses logical output rectangles. Exact positive-length shared sides create reciprocal ports. No routing across gaps, corner-only contact, or spaces within a nonrectangular display group. Input sessions change on every hop. Rotation preserves neighboring outputs where possible. A conflicting rotation pauses that Android route until the layout is updated.

See the router tests in src/bridge/desk/tests.rs, GroupSelectionTests and DesktopCombinationTests in ui/test_ui.py and the Android session tests. These cover three independent identities over loopback TLS, two mobile shapes, placement, stale layout writes, session changes, boundary fractions, and finite desktop configurations. They do not substitute for testing each physical tablet or compositor.
