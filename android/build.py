#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Build a signed Android 12+ companion with pinned Kotlin and Android SDK tools."""
import argparse
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import urllib.request
import zipfile
from xml.etree import ElementTree

ROOT = Path(__file__).resolve().parent
WORK = ROOT.parent / '.local/android-tool'
CACHE = WORK / 'cache'


def run(*args):
    subprocess.run(args, check=True, cwd=ROOT)


def digest(path):
    with path.open('rb') as source:
        return hashlib.file_digest(source, 'sha256').hexdigest()


def fetch(offline):
    CACHE.mkdir(parents=True, exist_ok=True)
    jars = []
    for line in (ROOT / 'toolchain.lock').read_text().splitlines():
        expected, url = line.split()
        path = CACHE / url.rsplit('/', 1)[1]
        if not path.is_file():
            if offline:
                raise SystemExit(f'Missing {path.name} in offline cache.')
            with tempfile.TemporaryDirectory(dir=CACHE) as scratch:
                tmp = Path(scratch) / 'download'
                urllib.request.urlretrieve(url, tmp)
                if digest(tmp) != expected:
                    raise SystemExit(f'Incorrect download checksum for {path.name}.')
                tmp.replace(path)
        if digest(path) != expected:
            raise SystemExit(f'Incorrect cache checksum for {path.name}.')
        if path.suffix == '.jar':
            jars.append(path)
    return jars


def compile_kotlin(jars, classpath, out, *sources):
    run('java', '--enable-native-access=ALL-UNNAMED', '-cp', os.pathsep.join(map(str, jars)),
        'org.jetbrains.kotlin.cli.jvm.K2JVMCompiler', '-jvm-target', '17', '-no-reflect', '-no-stdlib',
        '-Werror', '-classpath', os.pathsep.join(map(str, classpath)), '-d', out, *sources)


def build(offline, keystore, password, test_only, output):
    jars = fetch(offline)
    d8 = next(p for p in jars if p.name.startswith('r8-'))
    jars.remove(d8)
    stdlib = next(p for p in jars if p.name.startswith('kotlin-stdlib-'))
    version = ElementTree.parse(ROOT / 'AndroidManifest.xml').getroot().get(
        '{http://schemas.android.com/apk/res/android}versionName')
    out = output or ROOT.parent / f'dist/niri-bridge-{version}-android.apk'
    out.parent.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=WORK) as scratch:
        d = Path(scratch)
        tests = d / 'tests.jar'
        compile_kotlin(jars, [stdlib], tests, 'src/Session.kt', 'tests')
        run('java', '-cp', f'{tests}{os.pathsep}{stdlib}', 'org.niribridge.android.SessionTestKt')
        if test_only:
            return
        run('unzip', '-q', CACHE / 'build-tools_r37_linux.zip', '-d', d)
        run('unzip', '-q', CACHE / 'platform-37.0_r02.zip', 'android-37.0/android.jar', '-d', d)
        tools = d / 'android-37.0'
        sdk = tools / 'android.jar'
        res = d / 'res.zip'
        base = d / 'base.apk'
        run(tools / 'aapt2', 'compile', '--dir', 'res', '-o', res)
        run(tools / 'aapt2', 'link', '-o', base, '-I', sdk, '--manifest', 'AndroidManifest.xml',
            '--java', d / 'generated', res)
        classes = d / 'classes'
        run('javac', '--release', '17', '-d', classes, *sorted((d / 'generated').rglob('*.java')))
        compile_kotlin(jars, [stdlib, classes, sdk], d / 'app.jar', 'src')
        run('jar', 'cf', d / 'resources.jar', '-C', classes, '.')
        run('java', '-cp', d8, 'com.android.tools.r8.D8', '--release', '--lib', sdk,
            '--min-api', '31', '--output', d,
            d / 'resources.jar', d / 'app.jar', stdlib)
        with zipfile.ZipFile(base, 'a') as apk:
            for dex in sorted(d.glob('classes*.dex')):
                info = zipfile.ZipInfo(dex.name)
                apk.writestr(info, dex.read_bytes(), compress_type=zipfile.ZIP_DEFLATED)
            for path in ['../LICENSE', '../COPYRIGHT', 'licenses/kotlin/LICENSE', 'licenses/kotlin/NOTICE']:
                name = 'assets/' + path.removeprefix('../')
                apk.writestr(zipfile.ZipInfo(name), (ROOT / path).read_bytes(), compress_type=zipfile.ZIP_DEFLATED)
        run(tools / 'zipalign', '4', base, d / 'aligned.apk')
        signed = d / 'signed.apk'
        run(tools / 'apksigner', 'sign', '--ks', keystore, '--ks-key-alias', 'niribridge',
            '--ks-pass', f'file:{password}', '--v4-signing-enabled', 'false',
            '--out', signed, d / 'aligned.apk')
        run(tools / 'apksigner', 'verify', '--verbose', signed)
        run(tools / 'zipalign', '-c', '4', signed)
        signed.replace(out)
    print(digest(out), out)


if __name__ == '__main__':
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument('--output', type=Path)
    args.add_argument('--offline', action='store_true')
    args.add_argument('--test-only', action='store_true')
    args.add_argument('--keystore', type=Path)
    args.add_argument('--password-file', type=Path)
    a = args.parse_args()
    if not a.test_only:
        if not a.keystore or not a.password_file:
            args.error('Signing requires --keystore and --password-file.')
        a.keystore = a.keystore.resolve(strict=True)
        a.password_file = a.password_file.resolve(strict=True)
    build(a.offline, a.keystore, a.password_file, a.test_only, a.output)
