#!/usr/bin/env python3
"""Build a Synology DSM 7 SPK for the standalone Rust GenTV server.

Usage:
  python3 server/tools/build_spk.py \
      --binary server/target/x86_64-unknown-linux-musl/release/gentv-server \
      --arch x86_64 --out out/GenTVServer-3.7.39-x86_64.spk

The SPK never bundles official media resources by default; they live in a shared
folder (e.g. /volume1/GenTV) and are fetched by the admin console sync button.
"""
import argparse
import hashlib
import os
import shutil
import subprocess
import tarfile
import tempfile
from pathlib import Path

ARCHES = {
    'x86_64': 'apollolake avoton braswell broadwell broadwellnk broadwellnkv2 broadwellntbap bromolow cedarview denverton dockerx64 epyc7002 epyc7003 geminilake grantley icelaked kvmx64 purley r1000 v1000 v1000nk r1000nk x86 x86_64',
    'aarch64': 'aarch64 armada37xx armv8 rtd1296 rtd1619b',
}
VERSION = '3.7.39-1'
ROOT = Path(__file__).resolve().parents[1]
TEMPLATE = ROOT / 'synology'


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
            # Valid PNG at native size; DSM accepts it for both icon slots.
            shutil.copy2(src, dst)
    else:
        # 1x1 transparent PNG fallback
        dst.write_bytes(bytes.fromhex(
            '89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c489'
            '0000000a49444154789c63000100000500010d0a2db40000000049454e44ae426082'))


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
        pkg = stage / 'pkg'
        inner = stage / 'inner'
        (pkg / 'scripts').mkdir(parents=True)
        (pkg / 'conf').mkdir(parents=True)
        (pkg / 'WIZARD_UIFILES').mkdir(parents=True)
        (inner / 'bin').mkdir(parents=True)
        (inner / 'etc').mkdir(parents=True)
        (inner / 'client').mkdir(parents=True)
        (inner / 'ui').mkdir(parents=True)

        # Payload: Rust binary, official APK template and signer tooling only.
        # Official resources are never bundled; they belong to the shared folder.
        shutil.copy2(binary, inner / 'bin' / 'gentv-server')
        os.chmod(inner / 'bin' / 'gentv-server', 0o755)
        default_apk = ROOT / 'pkg' / 'client' / 'gentv-tv.apk'
        if not default_apk.is_file():
            default_apk = ROOT.parent / 'launcher' / 'app' / 'build' / 'outputs' / 'apk' / 'debug' / 'app-debug.apk'
        apk = args.apk or default_apk
        if not apk.is_file():
            raise SystemExit(f'APK template not found: {apk}')
        shutil.copy2(apk, inner / 'client' / 'gentv-tv.apk')
        apktool = args.apktool or (ROOT / 'pkg' / 'apktool')
        if apktool.is_dir():
            shutil.copytree(apktool, inner / 'apktool', symlinks=False)
        (inner / 'etc' / 'GenTVServer.env.default').write_text(
            'GENTV_PORT=18765\nGENTV_DATA_DIR=/volume1/GenTV\n', encoding='utf-8')

        # Static admin frontend served by DSM webman at /webman/3rdparty/GenTVServer/.
        # index.cgi authenticates the DSM session, proxy.cgi forwards API calls to
        # the Rust backend on 127.0.0.1:<port>.
        ui_src = ROOT / 'ui'
        for name in ('Main.js', 'gettoken.html', 'index.html', 'style.css', 'app.js'):
            src = ui_src / name
            if not src.is_file():
                raise SystemExit(f'UI file not found: {src}')
            shutil.copy2(src, inner / 'ui' / name)
        ui_bin = args.ui_dir or (ROOT / 'pkg' / 'ui' / arch)
        for name in ('index.cgi', 'proxy.cgi'):
            src = ui_bin / name
            if not src.is_file():
                raise SystemExit(f'CGI binary not found: {src} (run server/tools/build_ui_cgi.sh {arch} {ui_bin})')
            shutil.copy2(src, inner / 'ui' / name)
            os.chmod(inner / 'ui' / name, 0o755)
        (inner / 'ui' / 'port.txt').write_text('18765\n', encoding='utf-8')
        os.chmod(inner / 'ui' / 'port.txt', 0o644)
        if args.data:
            shutil.copytree(args.data, inner / 'data', symlinks=False)

        # Metadata from template
        for folder in ('scripts', 'conf', 'WIZARD_UIFILES'):
            src = TEMPLATE / folder
            for item in sorted(src.rglob('*')):
                if item.is_file():
                    dst = pkg / folder / item.relative_to(src)
                    dst.parent.mkdir(parents=True, exist_ok=True)
                    shutil.copy2(item, dst)
                    if folder == 'scripts':
                        os.chmod(dst, 0o755)

        icon_src = args.icon or ROOT.parent / 'launcher' / 'app' / 'src' / 'main' / 'res' / 'mipmap-nodpi' / 'ic_launcher.png'
        make_icon(icon_src, pkg / 'PACKAGE_ICON.PNG', 72)
        make_icon(icon_src, pkg / 'PACKAGE_ICON_256.PNG', 256)

        # Uncompressed inner tarball (same layout as official Synology packages / KOTV SPK)
        tgz = pkg / 'package.tgz'
        with tarfile.open(tgz, 'w') as tar:
            for item in sorted(inner.rglob('*')):
                if item.is_file():
                    tar.add(item, arcname='./' + str(item.relative_to(inner)))
        extractsize = sum(item.stat().st_size for item in inner.rglob('*') if item.is_file())
        extractsize += sum(f.stat().st_size for f in pkg.rglob('*') if f.is_file() and f.name != 'package.tgz')

        info = f'''package="GenTVServer"
version="{version}"
displayname="GenTV Server"
description="GenTV 独立 Rust 服务端：DSM 内嵌管理台（CGI 认证 + 前后端分离）、共享资源目录、官方 API 一键同步、外部资源 302、APK 模板与签名生成、用户下载页。"
arch="{ARCHES[arch]}"
maintainer="GenTV"
maintainer_url="https://github.com/zhangbo8418/GenTV"
os_min_ver="7.0-40000"
reloadui="yes"
dsmuidir="ui"
dsmappname="SYNO.SDS.GenTVServer.Instance"
startable="yes"
changelog="GenTV Rust standalone server {version}."
extractsize={extractsize}
checksum="{md5_file(tgz)}"
'''
        (pkg / 'INFO').write_text(info, encoding='utf-8')
        checksum = md5_file(tgz)

        with tarfile.open(out, 'w') as tar:
            for item in sorted(pkg.rglob('*')):
                if item.is_file():
                    tar.add(item, arcname=str(item.relative_to(pkg)))

    print(f'built {out} ({out.stat().st_size} bytes, arch={arch}, checksum={checksum})')


if __name__ == '__main__':
    p = argparse.ArgumentParser()
    p.add_argument('--binary', required=True, type=Path)
    p.add_argument('--arch', required=True, choices=ARCHES.keys())
    p.add_argument('--data', type=Path)
    p.add_argument('--out', required=True, type=Path)
    p.add_argument('--version', default=VERSION)
    p.add_argument('--icon', type=Path)
    p.add_argument('--apk', type=Path)
    p.add_argument('--apktool', type=Path)
    p.add_argument('--ui-dir', type=Path,
                   help='directory with prebuilt index.cgi/proxy.cgi (default: server/pkg/ui/<arch>)')
    build(p.parse_args())
