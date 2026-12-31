#!/usr/bin/env python3
"""Stage downloaded api.gentv.app assets into the standalone Rust server data layout.

Usage:
  python3 server/tools/stage_assets.py --assets /path/to/gentv-assets \
      --out /path/to/data --base https://your-host/tv

Layout created under --out (same as the GenTVServer shared folder):
  wallpapers/                  wallpaper media files
  extensions/catalog.json      source catalogue + screenshots/icons
  releases/                    pinned Gen Extension APKs + TV/phone releases
  app-icons/index.json, files/ app icon mirror
  extension-mirror/index.json  extension mirror snapshot
  state/update.json, update-mobile.json, settings.json
"""
import argparse
import hashlib
import json
import os
import shutil
import urllib.parse
import urllib.request
from pathlib import Path


def basename(url: str) -> str:
    return urllib.parse.unquote(url.split('?')[0].rstrip('/').split('/')[-1])


def copy_dir(src: Path, dst: Path) -> int:
    dst.mkdir(parents=True, exist_ok=True)
    count = 0
    for item in sorted(src.iterdir()):
        if item.is_file() and not item.name.startswith('.'):
            target = dst / item.name
            if target.is_file() and target.stat().st_size == item.stat().st_size:
                count += 1
                continue
            shutil.copy2(item, target)
            count += 1
    return count


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open('rb') as f:
        for block in iter(lambda: f.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def load_json(path: Path):
    with path.open(encoding='utf-8') as f:
        return json.load(f)


def save_json(path: Path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, ensure_ascii=False, indent=2) + '\n', encoding='utf-8')


def transform_extension(raw: dict) -> dict:
    out = dict(raw)
    if isinstance(out.get('icon'), str):
        out['icon'] = basename(out['icon'])
    shots = out.get('screenshots')
    if isinstance(shots, list):
        fixed = []
        for shot in shots:
            if isinstance(shot, dict) and isinstance(shot.get('url'), str):
                item = dict(shot)
                item['file'] = basename(item.pop('url'))
                fixed.append(item)
        out['screenshots'] = fixed
    apk = out.get('apk')
    if isinstance(apk, dict):
        fixed = dict(apk)
        name = fixed.get('fileName') or basename(fixed.get('url', ''))
        fixed['file'] = name
        fixed.pop('url', None)
        cert = fixed.pop('signingCertificateSha256', None)
        if cert and not out.get('signingCertificateSha256'):
            out['signingCertificateSha256'] = cert
        out['apk'] = fixed
    repo = out.get('repository')
    if isinstance(repo, dict):
        full = repo.get('fullName')
        if isinstance(full, str):
            out['repository'] = full
        else:
            out.pop('repository', None)
    out.pop('minHostVersion', None)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--assets', required=True, type=Path)
    ap.add_argument('--out', required=True, type=Path)
    ap.add_argument('--base', default='https://api.gentv.app/tv', help='PUBLIC_BASE_URL (no trailing slash)')
    ap.add_argument('--download-tv-apk', action='store_true', help='Also fetch the TV release APK referenced by update-tv.json')
    args = ap.parse_args()

    assets = args.assets
    out = args.out
    base = args.base.rstrip('/')
    media = out / 'wallpapers'
    extensions = out / 'extensions'
    state = out / 'state'
    releases = out / 'releases'
    icons = out / 'app-icons'
    icon_files = icons / 'files'
    mirror = out / 'extension-mirror'

    for d in (media, extensions, releases, icon_files, mirror / 'icons', mirror / 'apks'):
        d.mkdir(parents=True, exist_ok=True)

    n_media = copy_dir(assets / 'wallpapers', media)
    n_images = copy_dir(assets / 'extensions' / 'images', extensions)
    n_apks = copy_dir(assets / 'extensions' / 'apks', releases)
    n_icons = copy_dir(assets / 'app-icons', icon_files)

    # Gen Extensions source catalogue (transformed from the published API snapshot)
    ext_raw = load_json(assets / 'extensions_catalog.json')
    transformed = [transform_extension(e) for e in ext_raw.get('extensions', [])]
    save_json(extensions / 'catalog.json', {'extensions': transformed})
    save_json(mirror / 'index.json', {})

    # App icon mirror index
    icons_raw = load_json(assets / 'app_icons.json')
    icon_entries = []
    for row in icons_raw.get('icons', []):
        name = basename(row.get('url', ''))
        path = icon_files / name
        if path.is_file():
            icon_entries.append({
                'package': row['package'],
                'file': name,
                'sha256': name.rsplit('.', 1)[0],
                'width': row.get('width', 640),
                'height': row.get('height', 360),
                'source': row.get('url', ''),
            })
    save_json(icons / 'index.json', {'source': 'api.gentv.app', 'icons': icon_entries})

    # Update manifests with URLs pointing at this server
    tv_update = load_json(assets / 'update-tv.json')
    tv_origin = tv_update.get('url', '')
    tv_name = basename(tv_origin)
    if tv_name:
        tv_target = releases / tv_name
        src = assets / 'releases' / tv_name
        if src.is_file():
            shutil.copy2(src, tv_target)
        elif args.download_tv_apk and not tv_target.is_file():
            print('downloading TV release APK:', tv_origin, flush=True)
            req = urllib.request.Request(tv_origin, headers={'User-Agent': 'curl/8.0'})
            with urllib.request.urlopen(req, timeout=180) as r, tv_target.open('wb') as f:
                shutil.copyfileobj(r, f)
        tv_update['url'] = f'{base}/releases/{tv_name}'
    save_json(state / 'update.json', tv_update)

    mobile_update = load_json(assets / 'update-mobile.json')
    mobile_name = basename(mobile_update.get('apk_url', ''))
    if mobile_name:
        mobile_update['apk_url'] = f'{base}/releases/{mobile_name}'
        mobile_target = releases / mobile_name
        src = assets / 'releases' / mobile_name
        if src.is_file():
            shutil.copy2(src, mobile_target)
    save_json(state / 'update-mobile.json', mobile_update)

    print(json.dumps({
        'base': base,
        'media_files': n_media,
        'extension_images': n_images,
        'extension_apks': n_apks,
        'app_icons': n_icons,
        'extension_entries': len(transformed),
        'icon_entries': len(icon_entries),
        'tv_update': tv_update.get('versionName'),
        'mobile_update': mobile_update.get('version'),
        'out': str(out),
    }, ensure_ascii=False, indent=2))


if __name__ == '__main__':
    main()
