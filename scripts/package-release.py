#!/usr/bin/env python3
"""Package an already built Fedora release, excluding private application data."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile
import tomllib

ROOT = Path(__file__).resolve().parent.parent
PIN = '0c7be696371069e0baa2515ed7aa08d5a5473aa6'
LIBS = ['libwhisper.so', 'libwhisper.so.1', 'libggml.so', 'libggml.so.0',
        'libggml-base.so', 'libggml-base.so.0', 'libggml-cpu.so',
        'libggml-cpu.so.0', 'libggml-vulkan.so', 'libggml-vulkan.so.0']


def sign_file(path, key_path):
    if not shutil.which('minisign'):
        raise SystemExit('minisign is required to sign releases (install with: sudo dnf install minisign).')
    if not key_path.is_file():
        raise SystemExit(f'Signing key not found: {key_path}')
    sig_path = path.with_name(path.name + '.minisig')
    subprocess.run(['minisign', '-S', '-s', str(key_path), '-m', str(path), '-x', str(sig_path)], check=True)
    return sig_path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--sign', action='store_true', help='Sign release.json and the release tarball with minisign.')
    parser.add_argument('--signing-key', type=Path, default=None, help='Path to minisign secret key (implies --sign).')
    args = parser.parse_args()
    signing_key = None
    if args.sign or args.signing_key is not None:
        signing_key = args.signing_key or Path(os.environ.get('FEDER_SIGNING_KEY', str(Path.home() / '.config/feder/signing.key')))
        if not shutil.which('minisign'):
            raise SystemExit('minisign is required to sign releases (install with: sudo dnf install minisign).')
        if not signing_key.is_file():
            raise SystemExit(f'Signing key not found: {signing_key}')
    os.chdir(ROOT)
    os_release = platform.freedesktop_os_release() if platform.system() == "Linux" else {}
    fedora = os_release.get("VERSION_ID", "")
    if platform.machine() != "x86_64" or os_release.get("ID") != "fedora" or not fedora.isdigit():
        raise SystemExit("This release profile supports Fedora x86_64 only.")
    if subprocess.check_output(['git', 'status', '--porcelain']).strip():
        raise SystemExit('Commit the source before packaging a traceable release.')
    revision = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()
    whisper = Path(os.environ.get('FEDER_WHISPER_DIR', str(Path.home() / '.local/share/feder/prototype-tools/whisper.cpp')))
    actual = subprocess.check_output(['git', '-C', str(whisper), 'rev-parse', 'HEAD'], text=True).strip()
    if actual != PIN or subprocess.check_output(['git', '-C', str(whisper), 'status', '--porcelain']).strip():
        raise SystemExit('Whisper source must be clean at the pinned revision.')
    cache = (whisper / 'build/CMakeCache.txt').read_text()
    if f'CMAKE_HOME_DIRECTORY:INTERNAL={whisper.resolve()}' not in cache or 'GGML_VULKAN:BOOL=ON' not in cache:
        raise SystemExit('Whisper build must be configured from this pinned source with Vulkan enabled.')
    # Rebuild every shipped native target and all three Rust binaries together.
    # A desktop-only build must never stamp stale helpers as this release.
    subprocess.run(['cmake', '--build', str(whisper / 'build'), '--target', 'whisper', '--parallel', '2'], check=True)
    environment = {**os.environ, 'FEDER_WHISPER_DIR': str(whisper)}
    subprocess.run([str(ROOT / 'scripts/build.sh'), '--release'], env=environment, check=True)
    if subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip() != revision or subprocess.check_output(['git', 'status', '--porcelain']).strip():
        raise SystemExit('Source changed during the build; commit and package again.')
    release = ROOT / 'target/release'
    version = tomllib.loads((ROOT / 'Cargo.toml').read_text())['workspace']['package']['version']
    if json.loads((ROOT / 'apps/desktop/tauri.conf.json').read_text())['version'] != version:
        raise SystemExit('Cargo and desktop version metadata must agree.')
    identity = f'{version}-{revision[:12]}-fedora{fedora}-{platform.machine()}'
    dest = ROOT / 'target/dist' / ('feder-' + identity)
    if dest.exists():
        raise SystemExit(f'Release already staged: {dest}')
    dest.mkdir(parents=True)
    try:
        expected = f'Feder {version} ({revision})'
        if subprocess.check_output([str(release / 'feder'), '--version'], text=True).strip() != expected:
            raise RuntimeError('App binary revision does not match source; rebuild first.')
        for name in ['feder', 'feder-worker', 'feder-clipboard']:
            shutil.copy2(release / name, dest / ('feder' if name == 'feder' else name))
        libdir = dest / 'runtime/build/bin'
        libdir.mkdir(parents=True)
        for name in LIBS:
            source = whisper / 'build/bin' / name
            real = source.resolve()
            if not (libdir / real.name).exists():
                shutil.copy2(real, libdir / real.name)
            if name != real.name:
                (libdir / name).symlink_to(real.name)
        shutil.copy2(whisper / 'LICENSE', dest / 'WHISPER-LICENSE')
        shutil.copy2(ROOT / 'Logo.png', dest / 'logo.png')
        shutil.copy2(ROOT / 'scripts/install-release.py', dest / 'install.py')
        shutil.copy2(ROOT / 'scripts/launch-release.py', dest / 'launch')
        (dest / 'launch').chmod(0o755)
        (dest / 'install.py').chmod(0o755)
        files = []
        for path in sorted(dest.rglob('*')):
            if path.is_symlink():
                files.append({'path': str(path.relative_to(dest)), 'link': os.readlink(path)})
            elif path.is_file():
                files.append({'path': str(path.relative_to(dest)), 'sha256': hashlib.file_digest(path.open('rb'), 'sha256').hexdigest(), 'mode': path.stat().st_mode & 0o777})
        metadata = {'format': 1, 'product_name': 'Feder', 'release_id': identity, 'version': version,
                    'source_revision': revision, 'whisper_revision': PIN,
                    'platform': f'Fedora {fedora} x86_64', 'journal_schema': 1,
                    'build_steps': ['cmake --build pinned-whisper/build --target whisper', 'scripts/build.sh --release (complete workspace)'], 'files': files}
        manifest_path = dest / 'release.json'
        manifest_path.write_text(json.dumps(metadata, indent=2) + '\n')
        if signing_key is not None:
            sign_file(manifest_path, signing_key)
        archive = dest.with_name(dest.name + '.tar.gz')
        with tarfile.open(archive, 'w:gz') as bundle:
            bundle.add(dest, arcname=dest.name)
        digest = hashlib.file_digest(archive.open('rb'), 'sha256').hexdigest()
        archive.with_name(archive.name + '.sha256').write_text(f'{digest}  {archive.name}\n')
        if signing_key is not None:
            sign_file(archive, signing_key)
        print(archive)
    except BaseException:
        shutil.rmtree(dest)
        raise


if __name__ == '__main__':
    main()
