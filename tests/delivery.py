"""Exercise installation transaction failures without user directories or native apps."""
import argparse
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parent.parent
spec = importlib.util.spec_from_file_location('install_release', ROOT / 'scripts/install-release.py')
installer = importlib.util.module_from_spec(spec)
spec.loader.exec_module(installer)


class Delivery(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.args = argparse.Namespace(prefix=self.root / 'prefix', data_dir=self.root / 'data',
                                       applications_dir=self.root / 'apps', bin_dir=self.root / 'bin',
                                       recover=False, rollback=False)
        self.args.data_dir.mkdir()
        self.settings = self.args.data_dir / 'settings.json'
        self.settings.write_text(json.dumps({'model_profile': 'large_v3_turbo', 'input_name': None,
                                            'native_lib_dir': '/existing/runtime', 'preferred_hold': 'F2',
                                            'model_path': '/private/kept-model.bin'}))
        self.original = self.settings.read_bytes()
        self.journal = self.args.data_dir / 'journal.sqlite3'
        self.journal.write_bytes(b'untouched-journal')

    def bundle(self, identity, binary='feder'):
        root = self.root / identity
        root.mkdir()
        files = []
        names = [binary, 'feder-worker', 'feder-clipboard', 'launch', 'install.py',
                 'logo.png', 'WHISPER-LICENSE', 'runtime/build/bin/libwhisper.so',
                 'runtime/build/bin/libwhisper.so.1', 'runtime/build/bin/libggml.so.0',
                 'runtime/build/bin/libggml-base.so.0', 'runtime/build/bin/libggml-cpu.so.0',
                 'runtime/build/bin/libggml-vulkan.so.0']
        for name in names:
            p = root / name
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes((ROOT / 'scripts/launch-release.py').read_bytes() if name == 'launch' else (identity + name).encode())
            p.chmod(0o755)
            files.append({'path': name, 'sha256': hashlib.sha256(p.read_bytes()).hexdigest(), 'mode': 0o755})
        (root / 'release.json').write_text(json.dumps({'format': 1, 'release_id': identity,
            'journal_schema': 1, 'source_revision': 'test', 'files': files}))
        return root

    def install(self, identity):
        self.args.bundle = self.bundle(identity)
        return installer.activate(self.args)

    def assert_preserved(self):
        value = json.loads(self.settings.read_text())
        self.assertEqual(value['model_path'], '/private/kept-model.bin')
        self.assertEqual(value['preferred_hold'], 'F2')
        self.assertEqual(self.journal.read_bytes(), b'untouched-journal')

    def test_install_upgrade_and_rollback_preserve_user_data(self):
        a = self.install('release-a')
        self.args.bundle = self.bundle('release-b', binary='feder')
        manifest = self.args.bundle / 'release.json'
        manifest.write_text(json.dumps({**json.loads(manifest.read_text()), 'product_name': 'Feder'}))
        b = installer.activate(self.args)
        self.assertEqual((self.args.bin_dir / 'feder').resolve(), Path(b['current']) / 'launch')
        icon_id = 'io.github.KyleDerZweite.feder'
        icon = self.root / 'icons/hicolor/512x512/apps' / (icon_id + '.png')
        self.assertEqual(icon.resolve(), Path(b['current']) / 'logo.png')
        for entry in self.args.applications_dir.glob('*.desktop'):
            self.assertIn(f'Icon={icon_id}\n', entry.read_text())
            self.assertIn('Name=Feder\n', entry.read_text())
        self.assertEqual(Path(b['previous']), Path(a['current']))
        self.args.rollback = True
        rolled = installer.activate(self.args)
        self.assertEqual(rolled['release_id'], 'release-a')
        self.assertEqual(icon.resolve(), Path(a['current']) / 'logo.png')
        self.assertIn('Name=Feder\n', (self.args.applications_dir / 'feder.desktop').read_text())
        self.assert_preserved()
        self.assertEqual(json.loads(self.settings.read_text())['native_lib_dir'], str(self.args.prefix / 'current/runtime/build/bin'))
        self.assertEqual(Path(a['settings_backup']).joinpath('metadata.json').stat().st_mode & 0o777, 0o600)

    def test_custom_theme_icon_is_preserved(self):
        icon = self.root / 'icons/hicolor/512x512/apps/io.github.KyleDerZweite.feder.png'
        icon.parent.mkdir(parents=True)
        icon.write_bytes(b'custom')
        self.install('release-a')
        self.assertEqual(icon.read_bytes(), b'custom')
        entry = (self.args.applications_dir / 'feder.desktop').read_text()
        self.assertIn(f'Icon={self.args.prefix}/current/logo.png\n', entry)

    def test_corruption_rejected_before_settings_or_link_mutation(self):
        self.args.bundle = self.bundle('corrupt')
        (self.args.bundle / 'feder-worker').write_bytes(b'corrupt')
        with self.assertRaisesRegex(ValueError, 'Checksum'):
            installer.activate(self.args)
        self.assertEqual(self.settings.read_bytes(), self.original)
        self.assertFalse((self.args.prefix / 'current').exists())

    def test_release_collision_preserves_installed_release(self):
        first = self.install('release-a')
        self.args.bundle = self.root / 'release-a'
        metadata = json.loads((self.args.bundle / 'release.json').read_text())
        metadata['source_revision'] = 'different'
        (self.args.bundle / 'release.json').write_text(json.dumps(metadata))
        with self.assertRaisesRegex(ValueError, 'collision'):
            installer.activate(self.args)
        self.assertEqual((self.args.prefix / 'current').resolve(), Path(first['current']))
        self.assert_preserved()

    def test_handled_failure_restores_settings_and_entries(self):
        self.install('release-a')
        before = self.settings.read_bytes()
        old = (self.args.prefix / 'current').resolve()
        self.args.bundle = self.bundle('release-b')
        real_link = installer.link
        def fail_current(path, target):
            if path == self.args.prefix / 'current' and Path(target).name == 'release-b':
                raise OSError('injected activation failure')
            return real_link(path, target)
        with patch.object(installer, 'link', fail_current):
            with self.assertRaisesRegex(OSError, 'injected'):
                installer.activate(self.args)
        self.assertEqual(self.settings.read_bytes(), before)
        self.assertEqual((self.args.prefix / 'current').resolve(), old)
        self.assertFalse((self.args.prefix / 'install-transaction.json').exists())
        self.assert_preserved()

    def test_interrupted_activation_recovers_before_next_operation(self):
        self.install('release-a')
        before = self.settings.read_bytes()
        old = (self.args.prefix / 'current').resolve()
        self.args.bundle = self.bundle('release-b')
        real_link = installer.link
        def interrupt(path, target):
            result = real_link(path, target)
            if path == self.args.prefix / 'current':
                raise KeyboardInterrupt('simulated process interruption')
            return result
        with patch.object(installer, 'link', interrupt):
            with self.assertRaises(KeyboardInterrupt):
                installer.activate(self.args)
        self.assertTrue((self.args.prefix / 'install-transaction.json').exists())
        launch = subprocess.run(['python3', str(self.args.prefix / 'current/launch')], capture_output=True)
        self.assertNotEqual(launch.returncode, 0)
        self.assertIn(b'--recover', launch.stderr)
        self.args.recover = True
        installer.activate(self.args)
        self.assertEqual((self.args.prefix / 'current').resolve(), old)
        self.assertEqual(self.settings.read_bytes(), before)
        self.assert_preserved()

    def test_unlisted_file_and_escaping_library_link_are_rejected(self):
        bundle = self.bundle('unsafe')
        extra = bundle / 'unexpected'
        extra.write_bytes(b'unlisted')
        with self.assertRaisesRegex(ValueError, 'unlisted'):
            installer.verify(bundle)
        extra.unlink()
        library = bundle / 'runtime/build/bin/libwhisper.so'
        library.unlink()
        library.symlink_to(self.settings)
        with self.assertRaisesRegex(ValueError, 'escapes'):
            installer.verify(bundle)

    def test_custom_data_environment_matches_application_precedence(self):
        bundle = self.bundle('environment')
        runtime = self.root / 'runtime'
        runtime.mkdir()
        default = self.root / 'xdg/feder/app'
        default.mkdir(parents=True)
        default_file = default / 'settings.json'
        default_file.write_bytes(self.original)
        result = subprocess.run(['python3', str(ROOT / 'scripts/install-release.py'), str(bundle),
            '--prefix', str(self.args.prefix), '--applications-dir', str(self.args.applications_dir),
            '--bin-dir', str(self.args.bin_dir)], capture_output=True,
            env={**os.environ, 'XDG_RUNTIME_DIR': str(runtime), 'XDG_DATA_HOME': str(self.root / 'xdg'),
                 'FEDER_DATA_DIR': str(self.args.data_dir)})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotEqual(self.settings.read_bytes(), self.original)
        self.assertEqual(default_file.read_bytes(), self.original)

    def test_running_app_lock_refuses_cli_install(self):
        runtime = self.root / 'runtime'
        runtime.mkdir()
        with (runtime / 'feder-app.lock').open('a+b') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            result = subprocess.run(['python3', str(ROOT / 'scripts/install-release.py'),
                                     '--prefix', str(self.args.prefix)],
                                    env={**os.environ, 'XDG_RUNTIME_DIR': str(runtime)}, capture_output=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(b'Quit Feder', result.stderr)
        self.assertFalse(self.args.prefix.exists())


    def test_require_signature_rejects_unsigned_bundle(self):
        bundle = self.bundle('unsigned')
        with self.assertRaisesRegex(ValueError, 'signature is required'):
            installer.verify(bundle, require_signature=True)

    @unittest.skipUnless(shutil.which('minisign'), 'minisign not installed')
    def test_signed_bundle_verification_and_tamper_rejection(self):
        key_dir = self.root / 'keys'
        key_dir.mkdir()
        sec = key_dir / 'test.key'
        pub = key_dir / 'test.pub'
        subprocess.run(['minisign', '-G', '-W', '-s', str(sec), '-p', str(pub)], check=True, capture_output=True)
        pubkey = pub.read_text().strip().splitlines()[-1]
        bundle = self.bundle('signed')
        manifest = bundle / 'release.json'
        sig = bundle / 'release.json.minisig'
        subprocess.run(['minisign', '-S', '-W', '-s', str(sec), '-m', str(manifest), '-x', str(sig)], check=True, capture_output=True)
        # Valid signature passes
        metadata = installer.verify(bundle, require_signature=True, public_key=pubkey)
        self.assertEqual(metadata['release_id'], 'signed')
        # Wrong public key (pinned key) is rejected
        with self.assertRaisesRegex(ValueError, 'Invalid release signature'):
            installer.verify(bundle, require_signature=True)
        # Tampered manifest is rejected
        tampered = json.loads(manifest.read_text())
        tampered['source_revision'] = 'tampered'
        manifest.write_text(json.dumps(tampered))
        with self.assertRaisesRegex(ValueError, 'Invalid release signature'):
            installer.verify(bundle, require_signature=True, public_key=pubkey)


if __name__ == '__main__':
    unittest.main()
