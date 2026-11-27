"""Offline tests for the public installer: use release-shaped fixtures, never real user paths."""
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

INSTALL = Path(__file__).resolve().parents[1] / 'scripts' / 'install.sh'
BASE = 'https://github.com/Reid00/cc-remote-clip/releases'


class InstallTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.bin = self.root / 'commands'
        self.bin.mkdir()
        out = self.root / 'install with spaces'
        self.program = out / 'cc-remote-clip'
        self.env = dict(os.environ, HOME=str(self.root), TMPDIR=str(self.root),
                        CC_REMOTE_CLIP_INSTALL_DIR=str(out), PATH=f'{self.bin}:/usr/bin:/bin',
                        FIXTURE=str(self.root), PLATFORM='Darwin', ARCH='arm64')
        self.env.pop('CC_REMOTE_CLIP_VERSION', None)
        self.command('uname', 'case "$1" in -s) echo "$PLATFORM";; -m) echo "$ARCH";; *) exit 9;; esac')
        self.command('curl', '''out= url=
while [ "$#" -gt 0 ]; do
    case $1 in -o) out=$2; shift 2;; https:*) url=$1; shift;; *) shift;; esac
done
printf '%s\\n' "$url" >> "$FIXTURE/requests"
case $url in
    */releases/latest) printf '%s' 'https://github.com/Reid00/cc-remote-clip/releases/tag/v0.1.0';;
    */releases/download/v0.1.0/*) cp "$FIXTURE/${url##*/}" "$out";;
    *) exit 22;;
esac''')
        self.assets = {}
        for arch in ['aarch64', 'x86_64']:
            name = f'cc-remote-clip-{arch}-apple-darwin'
            data = f'fixture {arch}\n'.encode()
            self.assets[name] = data
            (self.root/name).write_bytes(data)
        self.manifest = ''.join(f'{hashlib.sha256(data).hexdigest()}  {name}\n'
                                for name, data in self.assets.items())
        (self.root/'SHA256SUMS').write_text(self.manifest)

    def command(self, name, body):
        path = self.bin/name
        path.write_text('#!/bin/sh\nset -eu\n' + body + '\n')
        path.chmod(0o755)

    def install(self, ok, **extra):
        run = subprocess.run(['/bin/sh', INSTALL], env=dict(self.env, **extra), capture_output=True, text=True)
        self.assertEqual(run.returncode == 0, ok, run.stderr + run.stdout)

    def test_latest_arm_pinned_intel(self):
        self.install(True)
        self.assertEqual(self.program.read_bytes(), self.assets['cc-remote-clip-aarch64-apple-darwin'])
        self.assertTrue(os.access(self.program, os.X_OK))
        self.install(True, ARCH='x86_64', CC_REMOTE_CLIP_VERSION='v0.1.0')
        self.assertEqual(self.program.read_bytes(), self.assets['cc-remote-clip-x86_64-apple-darwin'])
        self.assertEqual((self.root/'requests').read_text().splitlines(), [
            BASE+'/latest', BASE+'/download/v0.1.0/cc-remote-clip-aarch64-apple-darwin',
            BASE+'/download/v0.1.0/SHA256SUMS', BASE+'/download/v0.1.0/cc-remote-clip-x86_64-apple-darwin',
            BASE+'/download/v0.1.0/SHA256SUMS'])

    def test_invalid_assets_preserve_current_install(self):
        self.program.parent.mkdir()
        self.program.write_bytes(b'keep existing')
        for bad in ['', self.manifest * 2, self.manifest.replace(self.manifest[:64], '0'*64)]:
            (self.root/'SHA256SUMS').write_text(bad)
            self.install(False, CC_REMOTE_CLIP_VERSION='v0.1.0')
            self.assertEqual(self.program.read_bytes(), b'keep existing')
        (self.root/'SHA256SUMS').unlink()
        self.install(False, CC_REMOTE_CLIP_VERSION='v0.1.0')
        self.assertEqual(self.program.read_bytes(), b'keep existing')
        self.assertFalse(list(self.program.parent.glob('.cc-remote-clip.*')))
        self.assertFalse(list(self.root.glob('cc-remote-clip.*')))

    def test_unsupported_inputs_and_links_do_not_download(self):
        self.install(False, PLATFORM='Linux')
        self.install(False, ARCH='riscv64')
        self.install(False, CC_REMOTE_CLIP_VERSION='v0.1.0/../../main')
        self.install(False, CC_REMOTE_CLIP_VERSION='v0.1.0\ntrailing')
        self.program.parent.mkdir()
        dest = self.root/'unrelated'; dest.write_text('untouched')
        self.program.symlink_to(dest)
        self.install(False, CC_REMOTE_CLIP_VERSION='v0.1.0')
        self.assertEqual(dest.read_text(), 'untouched')
        self.assertTrue(self.program.is_symlink())
        self.assertFalse((self.root/'requests').exists())


if __name__ == '__main__':
    unittest.main()
