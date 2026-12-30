#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Activate the optional phone-side keyboard via one authorized debugging device."""
import argparse
import hashlib
from pathlib import Path
import re
import shlex
import subprocess
import time

PACKAGE = 'org.niribridge.android'
NAME = 'nb-phone-keys'
TARGET = ['-d']


def shell(command):
    return subprocess.check_output(['adb', *TARGET, 'shell', command], timeout=12, text=True).strip()


def running():
    return [int(pid) for pid in shell(f'pidof {NAME} || true').split()]


def main():
    args = argparse.ArgumentParser(description=__doc__)
    here = Path(__file__).resolve().parent
    local = here / 'niri-bridge-1.2.0-android.apk'
    args.add_argument('--apk', type=Path, default=local if local.is_file() else here.parent / 'dist' / local.name,
                      help='Trusted local copy of the installed APK')
    args.add_argument('--stop', action='store_true', help='Stop only the NiriBridge keyboard helper')
    args.add_argument('--serial', help='Explicit authorized adb device (defaults to USB)')
    opts = args.parse_args()
    if opts.serial:
        TARGET[:] = ['-s', opts.serial]
    if shell('id -u') != '2000':
        raise SystemExit('Use a non-root Android debugging connection.')
    if opts.stop:
        for pid in running():
            if shell(f'cat /proc/{pid}/cmdline | tr "\\000" "\\n" | head -1') != NAME:
                raise SystemExit('Keyboard process changed.')
            shell(f'kill -TERM {pid}')
        return
    uid = re.fullmatch(r'package:' + re.escape(PACKAGE) + r' uid:([0-9]+)',
                       shell(f'pm list packages -U --user 0 {PACKAGE}'))
    path = shell(f'pm path --user 0 {PACKAGE}').removeprefix('package:')
    if not uid or not path.startswith('/data/app/') or not path.endswith('/base.apk') or '\n' in path:
        raise SystemExit('Install the signed NiriBridge APK for the primary user first.')
    apk = shlex.quote(path)
    if shell(f'sha256sum {apk}').split()[0] != hashlib.sha256(opts.apk.read_bytes()).hexdigest():
        raise SystemExit('The installed APK does not match the trusted local copy.')
    if not running():
        shell(f'CLASSPATH={apk} /system/bin/setsid /system/bin/app_process /system/bin '
              f'--nice-name={NAME} {PACKAGE}.PhoneKeyboard {uid[1]} </dev/null >/dev/null 2>&1 &')
        time.sleep(.9)
    if len(running()) != 1:
        raise SystemExit('Keyboard activation failed.')
    for _ in range(10):
        if shell("dumpsys input | grep -F 'NiriBridge Keyboard' | head -1"):
            print('Android has registered the NiriBridge keyboard.')
            return
        time.sleep(.4)
    print('Helper running. Start LAN sharing and check for Try phone input method in NiriBridge.')


if __name__ == '__main__':
    main()
