# Android companion

English · [简体中文](README.zh-CN.md)

NiriBridge for Android receives a single active keyboard and pointer session. The app uses native Android views, Kotlin 2.5.0 and Android Keystore. It targets Android 17 (API 37) and can be installed on Android 12 (API 31) and later. Test each phone before relying on keyboard shortcuts, gestures or background operation. The LAN keyboard depends on Android's accessibility input method APIs introduced in API 33.

In NiriBridge 1.2, open **Screen connections** on the Niri host, select a desk and use **Devices** to add a phone or tablet. Verify the host separately on each Android device. Drag the device alongside a screen, preview and apply. The exit position selects the destination when multiple screens share a side.

## Local Wi-Fi

1. Connect the phone and computer to the same trusted private network. Open NiriBridge on the phone, select **Local Wi-Fi**, then tap **Start sharing**. To permit connections from previously approved computers after a temporary disconnect, enable **Wait for trusted computers after disconnect** before starting. Android 17 asks for local network access. Allow notifications to keep the stop action visible.
2. On the computer, enter the phone's Wi-Fi address and the displayed first 32 hexadecimal characters of its certificate fingerprint. The port is 42811. On the phone, verify the displayed computer fingerprint against the computer's own certificate before accepting it. Each computer needs separate approval.
3. For LAN input, tap **Enable input in accessibility settings**, review the requested access, and enable the service only if you trust this installation. This service can perform gestures, navigation and text input on your behalf. It does not request screen capture, window content or keyboard event filtering. Enabling it does not start sharing.
4. Open **Test input** on the phone. Move, click, scroll and type on that page. Its focused test surface counts events, not their contents. To finish a control session, cross an enabled exit edge or choose **Return to computer**. **Stop sharing** also closes the network listener. Deselect the accessibility service in system settings if you no longer use LAN input.

The phone listens only on an RFC 1918 IPv4 address of a Wi-Fi interface. It requires a self-signed computer identity with the TLS client authentication usage. TLS 1.3 proves possession of the computer key. An unknown fingerprint enters pairing only, and no input is accepted until explicitly approved. **Forget** revokes a computer and stops sharing. Replacing the phone identity or the computer certificate requires another verification. Private keys remain on their original devices.

Screen-off, lock, loss of the active network and an explicit stop always revoke access. Start sharing manually after unlocking. A different address after a network change may require updating the address on the computer.

A dropped connection or missing heartbeat releases all input. By default it ends sharing. When the reconnect option is enabled the phone waits for a new authenticated connection while unlocked. The previous control session cannot continue. Each transport needs a fresh challenge and an initial idle heartbeat, then another explicit crossing before input resumes.

### Screen edges

On LAN, a compatible host can include multiple allowed edges. Each crossing starts at the configured entrance. The set of exits is captured for that crossing only. Moving to a different enabled edge can transfer control to another authorized, unlocked computer. An unconfigured edge never sends a handoff. Without a list of allowed edges, only the entry edge leads back.

### Verify delivery

In LAN mode on Android 13+, **Test input** counts incoming reports without dispatching them. To test actual delivery, tap **Verify actual input**. The only permitted targets for the test are an empty, non-persistent text field and its touch area. The phone displays counts for the A key, Ctrl+A, clicks and scroll gestures arriving at the field. Motion counts indicate cursor movement. The test hides the software keyboard and rejects text changes. Leaving the focused test area releases the active grant. **End verification** returns to the report-only view. This test does not establish app-specific shortcut or input method support.

## USB

**USB accessory** requires the computer to put the phone into compatible Android Open Accessory mode. On compatible devices, USB HID provides the mouse and keyboard. The app handles session authorization, screen state and return requests. Switching USB mode may temporarily interrupt file transfer.

**ADB compatibility** is for an explicitly authorized development computer only. The app accepts a local abstract socket from the Android shell UID. The desktop uses an ADB port forward for status and an independent Android HID channel. Do not enable USB debugging for untrusted computers. Neither USB mode needs the accessibility service. The optional edge strip requires permission to display over other apps. Some apps and system areas can suppress this strip, so keep the emergency return shortcut available.

Use **Ctrl + Alt + Shift + Escape** on the input source for emergency release. No transport requires screen mirroring.

## Build

Use Linux x86_64, JDK 25 LTS, Python 3.11+ and unzip. Review Android SDK terms before fetching the SDK. The build uses pinned SDK Platform 37.0, Build Tools 37.0.0 and the Android Maven D8 9.6.3 compiler to handle Kotlin 2.5 metadata. No Gradle daemon, Docker engine, Google Play services, Android Studio or native ABI toolchain is required.

From the repository root, run the JVM tests first. The download cache is under the ignored project-local directory `.local/android-tool/cache`. Every artifact is checked against `android/toolchain.lock`.

```sh
python3 -B android/build.py --test-only
python3 -B android/build.py --offline --keystore "$KEYSTORE" --password-file "$PASSWORD_FILE"
```

Use a private PKCS#12 signing keystore with the `niribridge` alias and a protected password file outside the repository. Preserve the signing identity for updates. The script verifies the signature and alignment before replacing the output in `dist/`. This signing identity is separate from the per-installation keys stored by Android Keystore. The app contains the Kotlin standard library under its upstream Apache 2.0 license. The compiler, SDK tools and other compiler dependencies are build-time only.

## Wire format

A session exchanges UTF-8 JSON messages delimited by LF, up to 1024 bytes including LF. The desktop sends version 1, the current control state, a screen side, and one random 32-byte Base64 challenge per connection. Legacy phone sessions time out after one second. The phone signs the challenge, increasing sequence number, readiness, control state, dimensions, rotation, exit request and whether the input test page is focused. Signatures use SHA256withECDSA on P-256. When the focused delivery test is enabled an additional signed boolean distinguishes it from ordinary report counters. Optional event counters are diagnostic and never grant authorization.

Only a trusted LAN connection with a current, active grant accepts HID reports over TLS. USB control messages cannot inject input through the app. No transport records keyboard or pointer contents in diagnostic logs.

## Optional phone IME

From the extracted Android ZIP, run `python3 activate-keyboard.py` with the matching APK in the same folder. To deactivate it there, run `python3 activate-keyboard.py --stop`.

On a primary-user Android device with the system HID tool, an authorized USB computer can run `python3 -B android/activate-keyboard.py` from the project root after installing the matching signed APK and starting LAN sharing. Once **Try phone input method** appears, disconnect USB. The keyboard uses the phone's current input method and dictionary. Repeat activation after reboot or an APK upgrade. Use `python3 -B android/activate-keyboard.py --stop` to deactivate the helper. The shell helper reads only keyboard reports from an Android pipe. It has no listening network socket and cannot turn on sharing.

With a compatible LAN desktop, each input packet echoes a recent sequence number. During a window transition, old reports are discarded while the transport tolerates up to four seconds without a heartbeat. A real disconnect releases input and follows the user's reconnect preference.
