#!/usr/bin/env python3
"""Build a Synology DSM 7 SPK for the standalone Rust GenTV server.

Usage:
  python3 server/tools/build_spk.py \
      --binary out/x86_64/gentv-server \
      --ui-dir out/x86_64/ui --jre-dir out/x86_64/jre \
      --arch x86_64 --out out/GenTVServer-3.7.39-synology-x86_64.spk

Binaries, CGI and the bundled JRE are built with the Synology DSM 7.2 Toolkit
(see server/tools/syno/build.sh), so the package targets DSM 7.2+.

The SPK never bundles official media resources; they live in the DSM shared
folder "GenTV" (/var/packages/GenTVServer/shares/GenTV, declared via
conf/resource data-share) and are fetched by the admin console sync button or
placed manually.

Layout follows tvbox-repo / KOTV DSM 7 packages:
  outer SPK: INFO, package.tgz (gzip), scripts/, conf/, WIZARD_UIFILES/, icons
  package.tgz: bin/gentv-server, client/gentv-tv.apk, apktool/, ui/ (DSM webman
               static UI + CGI + ui/config desktop app entry + icons),
               optional jre/ (DSM 7 does not use .sc port-config).
"""
import argparse
import hashlib
import os
import re
import zipfile
import shutil
import subprocess
import tempfile
from pathlib import Path

ARCHES = {
    'x86_64': 'apollolake avoton braswell broadwell broadwellnk broadwellnkv2 broadwellntbap bromolow cedarview denverton dockerx64 epyc7002 epyc7003 geminilake grantley icelaked kvmx64 purley r1000 v1000 v1000nk r1000nk x86 x86_64',
    'aarch64': 'aarch64 armada37xx armv8 rtd1296 rtd1619b',
}
VERSION = '3.7.39-3'
ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = ROOT / 'synology'
# Keep the iframe stylesheet out of the DSM desktop's ui/style.css entry point.
UI_NAMES = ('Main.js', 'config', 'gettoken.html', 'index.html', 'assets/admin.css', 'app.js')
UI_ICONS = (16, 24, 32, 48, 64, 72, 128, 256)


def md5_file(path: Path) -> str:
    h = hashlib.md5()
    with path.open('rb') as f:
        for block in iter(lambda: f.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def make_icon(src: Path, dst: Path, size: int):
    if src.is_file():
        if shutil.which('sips'):
            subprocess.run(['sips', '-Z', str(size), str(src), '--out', str(dst)],
                           check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        elif shutil.which('convert'):
            subprocess.run(['convert', str(src), '-resize', f'{size}x{size}', str(dst)],
                           check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        else:
            shutil.copy2(src, dst)
    else:
        dst.write_bytes(bytes.fromhex(
            '89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489'
            '0000000a49444154789c63000100000500010d0a2db40000000049454e44ae426082'))


def run(cmd, cwd=None):
    # macOS tar otherwise includes AppleDouble metadata files such as ._gentv-tv.apk.
    subprocess.run(cmd, cwd=cwd, check=True, env={**os.environ, 'COPYFILE_DISABLE': '1'})


def find_aapt():
    sdk = os.environ.get('ANDROID_HOME') or os.environ.get('ANDROID_SDK_ROOT')
    if sdk:
        candidates = sorted((Path(sdk) / 'build-tools').glob('*/aapt'))
        if candidates:
            return candidates[-1]
    if path := shutil.which('aapt'):
        return path
    raise SystemExit('Android SDK aapt is required to check Synology templates')


def check_template(apk: Path, package: str):
    # Check the compiled manifest. The phone package suffix alone says nothing
    # about debuggability, and renaming a debug artifact must not bypass this.
    info = subprocess.check_output([find_aapt(), 'dump', 'badging', apk], text=True)
    if not info.startswith(f"package: name='{package}' ") or 'application-debuggable' in info:
        raise SystemExit(f'Expected a non-debuggable {package} Synology template: {apk}')
    if not re.search(r" versionName='[0-9]+(?:\.[0-9]+){2}'", info.splitlines()[0]):
        raise SystemExit(f'Expected a numeric Synology template version: {apk}')
    with zipfile.ZipFile(apk) as archive:
        if any(name.lower().endswith('.apk') for name in archive.namelist()):
            raise SystemExit(f'Unexpected nested APK in template: {apk}. The NAS embeds its signed TV client.')


def build(args):
    binary = args.binary.resolve()
    if not binary.is_file():
        raise SystemExit(f'binary not found: {binary}')
    out = args.out.resolve()
    out.parent.mkdir(parents=True, exist_ok=True)
    arch = args.arch
    version = args.version or VERSION

    with tempfile.TemporaryDirectory(prefix='gentv-spk-') as td:
        stage = Path(td)
        pkg_root = stage / 'package'
        spk = stage / 'spk'
        for d in ('bin', 'client', 'ui/images', 'conf'):
            (pkg_root / d).mkdir(parents=True)
        for d in ('scripts', 'conf', 'WIZARD_UIFILES'):
            (spk / d).mkdir(parents=True)

        # --- package.tgz payload -------------------------------------------
        shutil.copy2(binary, pkg_root / 'bin' / 'gentv-server')
        os.chmod(pkg_root / 'bin' / 'gentv-server', 0o755)

        default_apk = ROOT / 'pkg' / 'client' / 'gentv-tv.apk'
        if not default_apk.is_file():
            default_apk = ROOT.parent / 'launcher' / 'app' / 'build' / 'outputs' / 'apk' / 'synology' / 'app-synology-unsigned.apk'
        apk = args.apk or default_apk
        if not apk.is_file():
            raise SystemExit(f'APK template not found: {apk}')
        check_template(apk, 'com.gentv.tv')
        shutil.copy2(apk, pkg_root / 'client' / 'gentv-tv.apk')

        # Phone companion APK template (optional for local builds, required by CI).
        phone_apk = args.phone_apk or (ROOT / 'pkg' / 'client' / 'gentv-phone.apk')
        if not args.phone_apk and not phone_apk.is_file():
            phone_apk = ROOT.parent / 'phone/app/build/outputs/apk/synology/app-synology-unsigned.apk'
        if phone_apk.is_file():
            check_template(phone_apk, 'com.gentv.mobile.debug')
            shutil.copy2(phone_apk, pkg_root / 'client' / 'gentv-phone.apk')
        elif args.phone_apk:
            raise SystemExit(f'phone APK template not found: {phone_apk}')
        else:
            print(f'warning: phone APK template missing ({phone_apk}); phone bake will be unavailable')

        apktool = args.apktool or (ROOT / 'pkg' / 'apktool')
        if apktool.is_dir():
            shutil.copytree(apktool, pkg_root / 'apktool', symlinks=False)

        # Optional bundled JRE used by apksigner when baking the TV APK.
        if args.jre_dir:
            jre = args.jre_dir.resolve()
            if not (jre / 'bin' / 'java').is_file():
                raise SystemExit(f'JRE not found: {jre}/bin/java')
            shutil.copytree(jre, pkg_root / 'jre', symlinks=False)

        # DSM webman UI: static admin frontend, CGI entry points, desktop app
        # entry (ui/config + Main.js) and icons for the DSM shortcut.
        ui_src = ROOT / 'ui'
        for name in UI_NAMES:
            src = ui_src / name
            if not src.is_file():
                raise SystemExit(f'UI file not found: {src}')
            dst = pkg_root / 'ui' / name
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(src, dst)
        for size in UI_ICONS:
            src = ui_src / 'images' / f'icon_{size}.png'
            if not src.is_file():
                raise SystemExit(f'UI icon not found: {src}')
            shutil.copy2(src, pkg_root / 'ui' / 'images' / f'icon_{size}.png')
        ui_bin = args.ui_dir or (ROOT / 'pkg' / 'ui' / arch)
        for name in ('index.cgi', 'proxy.cgi'):
            src = ui_bin / name
            if not src.is_file():
                raise SystemExit(f'CGI binary not found: {src} (run server/tools/build_ui_cgi.sh {arch} {ui_bin})')
            shutil.copy2(src, pkg_root / 'ui' / name)
            os.chmod(pkg_root / 'ui' / name, 0o755)
        # --- outer SPK metadata -------------------------------------------
        for folder in ('scripts', 'conf', 'WIZARD_UIFILES'):
            src = TEMPLATE / folder
            for item in sorted(src.rglob('*')):
                if item.is_file():
                    dst = spk / folder / item.relative_to(src)
                    dst.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(item, dst)
                    if folder == 'scripts':
                        os.chmod(dst, 0o755)
        icon_src = args.icon or ROOT.parent / 'launcher' / 'app' / 'src' / 'main' / 'res' / 'mipmap-nodpi' / 'ic_launcher.png'
        make_icon(icon_src, spk / 'PACKAGE_ICON.PNG', 72)
        make_icon(icon_src, spk / 'PACKAGE_ICON_256.PNG', 256)

        # --- package.tgz (gzip, as required by DSM) ------------------------
        tgz = spk / 'package.tgz'
        run(['tar', '-czf', str(tgz), '.'], cwd=pkg_root)
        extract_kb = sum(p.stat().st_size for p in pkg_root.rglob('*') if p.is_file())
        extract_kb = (extract_kb + 1023) // 1024
        checksum = md5_file(tgz)

        info = f'''package="GenTVServer"
version="{version}"
displayname="GenTV Server"
description="GenTV 独立 Rust 服务端：DSM 内嵌管理台（CGI 认证 + 前后端分离）、共享资源目录、官方 API 一键同步、外部资源 302、APK 模板与签名生成、用户下载页。"
arch="{ARCHES[arch]}"
maintainer="GenTV"
maintainer_url="https://github.com/zhangbo8418/GenTV"
distributor="GenTV"
distributor_url="https://github.com/zhangbo8418/GenTV"
os_min_ver="7.2-64570"
dsmuidir="ui"
dsmappname="SYNO.SDS.GenTVServer.Instance"
startable="yes"
changelog="GenTV Rust standalone server {version}."
extractsize={extract_kb}
checksum="{checksum}"
'''
        (spk / 'INFO').write_text(info, encoding='utf-8')

        # --- outer SPK tar (explicit entries, same as tvbox-repo / KOTV) ---
        entries = ['INFO', 'PACKAGE_ICON.PNG', 'PACKAGE_ICON_256.PNG', 'package.tgz',
                   'scripts', 'conf', 'WIZARD_UIFILES']
        run(['tar', '-cf', str(out)] + entries, cwd=spk)

    print(f'built {out} ({out.stat().st_size} bytes, arch={arch}, checksum={checksum})')


if __name__ == '__main__':
    p = argparse.ArgumentParser()
    p.add_argument('--binary', required=True, type=Path)
    p.add_argument('--arch', required=True, choices=ARCHES.keys())
    p.add_argument('--out', required=True, type=Path)
    p.add_argument('--version', default=VERSION)
    p.add_argument('--icon', type=Path)
    p.add_argument('--apk', type=Path)
    p.add_argument('--phone-apk', type=Path, help='phone companion APK template (client/gentv-phone.apk)')
    p.add_argument('--apktool', type=Path)
    p.add_argument('--jre-dir', type=Path, help='bundled Linux JRE directory (bin/java) for APK signing')
    p.add_argument('--ui-dir', type=Path,
                   help='directory with prebuilt index.cgi/proxy.cgi (default: server/pkg/ui/<arch>)')
    build(p.parse_args())
