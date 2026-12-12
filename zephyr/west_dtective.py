# SPDX-License-Identifier: Apache-2.0
'''The `west dtective` command. It finds the build the way `west build` does and runs the dtective binary on it.
Run as a script, as the `dtective` build target does, it runs that binary with the script's arguments.'''

import argparse
import hashlib
import os
import platform
import re
import shutil
import subprocess
import sys
import urllib.request
from pathlib import Path

from west.commands import WestCommand

MODULE = Path(__file__).resolve().parent.parent
# Release assets by `sys.platform` and `platform.machine()`, built by .github/workflows/release.yml.
ASSETS = {
    ('linux', 'x86_64'): 'dtective-x86_64-linux',
    ('linux', 'aarch64'): 'dtective-aarch64-linux',
    ('linux', 'arm64'): 'dtective-aarch64-linux',
    ('darwin', 'x86_64'): 'dtective-x86_64-macos',
    ('darwin', 'arm64'): 'dtective-aarch64-macos',
    ('win32', 'AMD64'): 'dtective-x86_64-windows.exe',
    # Windows on Arm runs the x86_64 binary.
    ('win32', 'ARM64'): 'dtective-x86_64-windows.exe',
}


def package(module=MODULE):
    '''The repository URL and the version in the module's Cargo.toml, the one place that names them.'''
    text = Path(module, 'Cargo.toml').read_text()
    return [re.search(rf'^{key} = "(.*)"', text, re.M).group(1) for key in ('repository', 'version')]


def get(url):
    with urllib.request.urlopen(url, timeout=60) as r:
        if url.startswith('https://') and not r.geturl().startswith('https://'):
            raise OSError(f'{url} was redirected to {r.geturl()}')
        return r.read()


def fetch(base, asset, exe):
    '''Downloads base/asset to exe once it matches its line in base/SHA256SUMS.'''
    sums = {}
    for line in get(f'{base}/SHA256SUMS').decode().splitlines():
        digest, name = line.split()
        sums[name.lstrip('*')] = digest
    data = get(f'{base}/{asset}')
    if hashlib.sha256(data).hexdigest() != sums.get(asset):
        raise ValueError(f'{base}/{asset} does not match its SHA256SUMS')
    exe.parent.mkdir(parents=True, exist_ok=True)
    part = exe.with_suffix('.part')
    part.write_bytes(data)
    part.chmod(0o755)
    part.replace(exe)


def binary(module=MODULE):
    '''The dtective on PATH, else this module's version from the cache, downloaded or built with cargo first.'''
    if found := shutil.which('dtective'):
        return found
    repository, version = package(module)
    root = Path(os.environ.get('XDG_CACHE_HOME') or Path.home() / '.cache', 'dtective', version)
    exe = root / 'bin' / ('dtective.exe' if sys.platform == 'win32' else 'dtective')
    if exe.is_file():
        return str(exe)
    asset = ASSETS.get((sys.platform, platform.machine()))
    if asset and repository.startswith('https://'):
        print(f'dtective: downloading dtective {version} to {exe}', file=sys.stderr)
        try:
            fetch(f'{repository}/releases/download/v{version}', asset, exe)
            return str(exe)
        except OSError as e:
            print(f'dtective: download failed: {e}', file=sys.stderr)
        except ValueError as e:
            sys.exit(f'dtective: {e}, so it was not run.')
    if shutil.which('cargo'):
        print(f'dtective: building dtective {version} into {root}', file=sys.stderr)
        subprocess.run(['cargo', 'install', '--locked', '--path', str(module), '--root', str(root)], check=True)
        return str(exe)
    sys.exit('dtective: no dtective binary for this host; install Rust from https://rustup.rs, then run '
             '`cargo install dtective`.')

USAGE = '''\
west dtective [-d BUILD_DIR] [FILE]
       west dtective [-d BUILD_DIR] explain [LOG]
       west dtective --build [west build arguments]'''


class Dtective(WestCommand):
    def __init__(self):
        super().__init__('dtective', 'open dtective on a Zephyr build', 'Open dtective on a Zephyr build.')

    def do_add_parser(self, parser_adder):
        parser = parser_adder.add_parser(self.name, help=self.help, description=self.description, usage=USAGE)
        parser.add_argument('-d', '--build-dir', help='build directory (default: the one west build uses)')
        parser.add_argument('--build', nargs=argparse.REMAINDER,
                            help='run west build with the arguments that follow, then open dtective with its log')
        parser.add_argument('args', nargs='*', metavar='FILE | explain [LOG]',
                            help='a devicetree file, or explain and a build log')
        return parser

    def do_run(self, args, unknown):
        dtective = binary()
        sys.path.append(os.path.join(os.environ['ZEPHYR_BASE'], 'scripts', 'west_commands'))
        from build_helpers import find_build_dir, load_domains

        build_args = args.build or []
        # A -d among the west build arguments names the build directory too.
        build_parser = argparse.ArgumentParser(add_help=False)
        build_parser.add_argument('-d', '--build-dir')
        build_dir = find_build_dir(args.build_dir or build_parser.parse_known_args(build_args)[0].build_dir)
        if args.build is not None:
            proc = subprocess.Popen([sys.executable, '-m', 'west', 'build', '-d', build_dir, *build_args],
                                    stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            log = b''
            for line in proc.stdout:
                sys.stdout.buffer.write(line)
                sys.stdout.flush()
                log += line
            proc.wait()
            log_file = Path(build_dir, 'build.log')
            log_file.parent.mkdir(parents=True, exist_ok=True)
            log_file.write_bytes(log)
        image = load_domains(build_dir).get_default_domain().build_dir
        has_dts = Path(image, 'zephyr', 'zephyr.dts').is_file()
        if args.build is not None:
            cmd = ['--log', str(log_file), image] if has_dts else ['explain', '--build', image, str(log_file)]
        elif args.args[:1] == ['explain']:
            cmd = ['explain', '--build', image, *args.args[1:]]
        else:
            cmd = args.args or [image]
        sys.exit(subprocess.call([dtective, *cmd]) or (args.build is not None and proc.returncode))


if __name__ == '__main__':
    sys.exit(subprocess.call([binary(), *sys.argv[1:]]))
