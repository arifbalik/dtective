# SPDX-License-Identifier: Apache-2.0
'''Tests of how the west command finds dtective, against a local HTTP server: python3 -m unittest discover zephyr'''

import functools
import hashlib
import http.server
import os
import subprocess
import sys
import tempfile
import threading
import types
import unittest
from pathlib import Path
from unittest import mock

try:
    import west.commands  # noqa: F401
except ImportError:
    sys.modules['west'] = sys.modules['west.commands'] = types.SimpleNamespace(WestCommand=object)
import west_dtective as w

SCRIPT = b'#!/bin/sh\necho fetched\n'


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


class Fetch(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        self.release = self.tmp / 'release'
        self.release.mkdir()
        (self.release / 'dtective-x86_64-linux').write_bytes(SCRIPT)
        server = http.server.ThreadingHTTPServer(('127.0.0.1', 0),
                                                 functools.partial(Quiet, directory=self.release))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.base = f'http://127.0.0.1:{server.server_port}'
        self.exe = self.tmp / 'cache' / 'bin' / 'dtective'

    def sums(self, digest):
        (self.release / 'SHA256SUMS').write_text(f'{digest}  dtective-x86_64-linux\n{"0" * 64}  other\n')

    def test_a_matching_binary_is_saved_and_runs(self):
        self.sums(hashlib.sha256(SCRIPT).hexdigest())
        w.fetch(self.base, 'dtective-x86_64-linux', self.exe)
        self.assertEqual(subprocess.check_output([self.exe]), b'fetched\n')

    def test_a_binary_that_does_not_match_is_not_saved(self):
        self.sums('0' * 64)
        with self.assertRaises(ValueError):
            w.fetch(self.base, 'dtective-x86_64-linux', self.exe)
        self.assertFalse(self.exe.parent.exists())

    def test_a_missing_release_is_an_os_error(self):
        with self.assertRaises(OSError):
            w.fetch(f'{self.base}/v9.9.9', 'dtective-x86_64-linux', self.exe)


class Binary(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name)
        # An empty PATH: no dtective and no cargo.
        env = {'PATH': str(self.tmp), 'XDG_CACHE_HOME': str(self.tmp / 'cache')}
        patcher = mock.patch.dict(os.environ, env)
        patcher.start()
        self.addCleanup(patcher.stop)

    def module(self, repository):
        (self.tmp / 'Cargo.toml').write_text(f'[package]\nversion = "1.2.3"\nrepository = "{repository}"\n')
        return self.tmp

    def test_the_repository_url_and_version_come_from_cargo_toml(self):
        repository, version = w.package()
        self.assertEqual(repository, 'https://github.com/arifbalik/dtective')
        self.assertRegex(version, r'^\d+\.\d+\.\d+')

    def test_a_cached_binary_is_used(self):
        exe = self.tmp / 'cache' / 'dtective' / '1.2.3' / 'bin' / 'dtective'
        exe.parent.mkdir(parents=True)
        exe.write_bytes(SCRIPT)
        self.assertEqual(w.binary(self.module('https://example.invalid/dtective')), str(exe))

    def test_the_release_of_the_module_version_is_fetched(self):
        for system, machine, asset, name in [('linux', 'aarch64', 'dtective-aarch64-linux', 'dtective'),
                                             ('darwin', 'arm64', 'dtective-aarch64-macos', 'dtective'),
                                             ('win32', 'AMD64', 'dtective-x86_64-windows.exe', 'dtective.exe'),
                                             ('win32', 'ARM64', 'dtective-x86_64-windows.exe', 'dtective.exe')]:
            with mock.patch.object(w, 'fetch') as fetch, mock.patch('platform.machine', return_value=machine), \
                    mock.patch.object(w.sys, 'platform', system), mock.patch('shutil.which', return_value=None):
                exe = w.binary(self.module('https://example.invalid/dtective'))
            fetch.assert_called_once_with('https://example.invalid/dtective/releases/download/v1.2.3', asset,
                                          Path(exe))
            self.assertEqual(Path(exe).name, name)

    def test_no_download_over_http_and_without_cargo_one_line_to_install(self):
        with mock.patch.object(w, 'fetch') as fetch, self.assertRaises(SystemExit) as exit:
            w.binary(self.module('http://example.invalid/dtective'))
        fetch.assert_not_called()
        self.assertIn('cargo install dtective', str(exit.exception.code))


if __name__ == '__main__':
    unittest.main()
