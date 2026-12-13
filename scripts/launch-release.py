#!/usr/bin/python3
"""Launch one immutable installed release without a development environment."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

RELEASE_PUBLIC_KEY = 'RWTbM+4u4H1qO7AqbNdvpq4kXm9xecdNXEiVCGZUm/2GBg6QKv4Nvz4x'


def apply_pending_update(prefix):
    pending = prefix / 'pending-update'
    meta_path = pending / 'pending.json'
    if not meta_path.is_file():
        return None
    try:
        meta = json.loads(meta_path.read_text())
        archive = pending / Path(meta['archive']).name
        minisig = pending / Path(meta['minisig']).name
        if not archive.is_file() or not minisig.is_file():
            shutil.rmtree(pending, ignore_errors=True)
            return None
        if not shutil.which('minisign'):
            print('Feder update skipped: minisign is not installed.', file=sys.stderr)
            return None
        verify = subprocess.run(
            ['minisign', '-V', '-q', '-P', RELEASE_PUBLIC_KEY, '-m', str(archive), '-x', str(minisig)],
            capture_output=True, text=True,
        )
        if verify.returncode != 0:
            print('Feder update rejected: invalid minisign signature.', file=sys.stderr)
            shutil.rmtree(pending, ignore_errors=True)
            return None
        with tempfile.TemporaryDirectory(prefix='feder-update-') as tmp:
            with tarfile.open(archive, 'r:gz') as bundle:
                bundle.extractall(tmp, filter='data')
            roots = [p for p in Path(tmp).iterdir() if p.is_dir()]
            if len(roots) != 1 or not (roots[0] / 'install.py').is_file():
                raise ValueError('Unexpected update archive layout')
            install = subprocess.run(
                [sys.executable, str(roots[0] / 'install.py'), str(roots[0]), '--prefix', str(prefix), '--require-signature'],
                capture_output=True, text=True,
            )
            if install.returncode != 0:
                print(f'Feder update install failed: {install.stderr.strip()}', file=sys.stderr)
                return None
        shutil.rmtree(pending, ignore_errors=True)
        new_launch = prefix / 'current/launch'
        if new_launch.is_file():
            return new_launch
    except Exception as error:
        print(f'Feder update failed: {error}', file=sys.stderr)
    return None


release = Path(__file__).resolve().parent
if release.parent.name == 'releases':
    prefix = release.parent.parent
    if (prefix / 'install-transaction.json').exists():
        raise SystemExit('Feder installation was interrupted. Run this release install.py --recover before launching.')
    if not os.environ.get('FEDER_SKIP_PENDING_UPDATE'):
        updated_launch = apply_pending_update(prefix)
        if updated_launch is not None and updated_launch.resolve() != Path(__file__).resolve():
            os.environ['FEDER_SKIP_PENDING_UPDATE'] = '1'
            os.execv(str(updated_launch), [str(updated_launch), *sys.argv[1:]])

for name in ['libwhisper.so.1', 'libggml.so.0', 'libggml-base.so.0',
             'libggml-cpu.so.0', 'libggml-vulkan.so.0']:
    if not (release / 'runtime/build/bin' / name).is_file():
        raise SystemExit(f'Feder bundled runtime is incomplete: {name}. Reinstall this release.')
for key in ['LD_LIBRARY_PATH', 'APPDIR', 'APPIMAGE', 'NO_AT_BRIDGE', 'FEDER_SKIP_PENDING_UPDATE']:
    os.environ.pop(key, None)
os.environ['FEDER_WHISPER_DIR'] = str(release / 'runtime')
os.execv(release / 'feder', ['feder', *sys.argv[1:]])
