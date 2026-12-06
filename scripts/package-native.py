#!/usr/bin/env python3
"""Build an embedded-web release for the current native OS; never publish."""
import argparse
import hashlib
import json
import os
import pathlib
import platform
import shutil
import subprocess
import tarfile
import zipfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--output', type=pathlib.Path, required=True,
                        help='fresh output directory (outside source recommended)')
    parser.add_argument('--skip-npm-ci', action='store_true',
                        help='use already installed locked frontend dependencies')
    args = parser.parse_args()
    root = pathlib.Path(__file__).resolve().parents[1]
    output = args.output.resolve()
    if output.exists():
        parser.error('output must not exist')
    system = platform.system()
    if system not in ('Linux', 'Windows'):
        parser.error('supported native build hosts: Linux and Windows')
    npm = 'npm.cmd' if system == 'Windows' else 'npm'
    def run(command):
        return subprocess.check_output(command, cwd=root, text=True)
    if not args.skip_npm_ci:
        subprocess.run([npm, 'ci', '--prefix', 'web', '--no-audit', '--no-fund'], cwd=root, check=True)
    subprocess.run([npm, 'run', 'build', '--prefix', 'web'], cwd=root, check=True)
    subprocess.run(['cargo', 'build', '--locked', '--release', '-p', 'blinko-native',
                    '--features', 'embedded-web'], cwd=root, check=True)
    target = pathlib.Path(os.environ.get('CARGO_TARGET_DIR', root / 'target'))
    if not target.is_absolute():
        target = root / target
    binary = 'blinko-native.exe' if system == 'Windows' else 'blinko-native'
    output.mkdir(parents=True)
    shutil.copy2(target / 'release' / binary, output / binary)
    shutil.copy2(root / 'LICENSE', output / 'LICENSE')
    shutil.copy2(root / 'docs/deployment/NATIVE.md', output / 'README.md')
    manifest = {'os': system, 'machine': platform.machine(),
                'rust': run(['rustc', '--version']).strip(),
                'source_commit': run(['git', 'rev-parse', 'HEAD']).strip(),
                'source_dirty': bool(run(['git', 'status', '--porcelain']).strip()),
                'embedded_web': True, 'published': False,
                'acceptance': 'not run by packaging; run scripts/test-platform-runtime.py'}
    (output / 'manifest.json').write_text(json.dumps(manifest, indent=2) + '\n', encoding='utf-8')
    (output / 'SHA256SUMS').write_text(''.join(
        hashlib.sha256(path.read_bytes()).hexdigest() + '  ' + path.name + '\n'
        for path in sorted(output.iterdir()) if path.is_file()), encoding='utf-8')
    archive = pathlib.Path(str(output) + ('.zip' if system == 'Windows' else '.tar.gz'))
    if archive.exists():
        raise FileExistsError(archive)
    if system == 'Windows':
        with zipfile.ZipFile(archive, 'w', zipfile.ZIP_DEFLATED) as bundle:
            for path in output.iterdir():
                bundle.write(path, output.name + '/' + path.name)
    else:
        with tarfile.open(archive, 'w:gz') as bundle:
            bundle.add(output, arcname=output.name)
    print(json.dumps({'archive': str(archive), 'sha256': hashlib.sha256(archive.read_bytes()).hexdigest()}))


if __name__ == '__main__':
    main()
