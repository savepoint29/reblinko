#!/usr/bin/env python3
"""Run every ignored PostgreSQL integration binary in an independent owned DB.
TEST_DATABASE_URL is a test server URL, never a production database.
The provided database is not modified. Only newly generated p85_ci_* DBs are dropped.
P8_RESTORE_DATABASE_URL is created independently for the operations binary.
"""
import argparse
import concurrent.futures
import os
import pathlib
import subprocess
import sys
import threading
import urllib.parse
import uuid

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--suite', action='append', default=[], help='Run only the named test binary; repeatable')
parser.add_argument('--jobs', type=int, default=1, help='Number of isolated PostgreSQL suites to run concurrently')
args = parser.parse_args()
if args.jobs < 1:
    raise SystemExit('--jobs must be >= 1')
root = pathlib.Path(__file__).resolve().parent.parent
base = urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL'])
env = os.environ.copy()
env.update(PGHOST=base.hostname or 'localhost', PGPORT=str(base.port or 5432),
           PGUSER=urllib.parse.unquote(base.username or ''),
           PGPASSWORD=urllib.parse.unquote(base.password or ''), PGDATABASE='postgres')
print_lock = threading.Lock()


def sql(command):
    subprocess.run(['psql', '-X', '-v', 'ON_ERROR_STOP=1', '-q', '-c', command], env=env, check=True)


def url(name):
    return urllib.parse.urlunsplit(base._replace(path='/' + name))


def run_suite(package, source, parallel):
    name = 'p85_ci_' + uuid.uuid4().hex
    restore = name + '_restore'
    created = []
    try:
        for database in [name, restore]:
            sql('CREATE DATABASE ' + database)
            created.append(database)
        test_env = os.environ.copy()
        # AppConfig reads application aliases before fixtures can override it.
        # All aliases must select this owned DB, never a caller's database.
        test_env.update(TEST_DATABASE_URL=url(name), BLINKO_DATABASE_URL=url(name),
                        DATABASE_URL=url(name), P8_RESTORE_DATABASE_URL=url(restore))
        if package == 'blinko-native' and source.stem == 'oauth_postgres':
            # Only this child process can contact its loopback mock issuer.
            # Ordinary CI needs no operator deployment configuration or secrets.
            test_env.update(BLINKO_PUBLIC_URL='http://127.0.0.1:3000',
                            BLINKO_OAUTH_PRIVATE_ISSUERS='http://127.0.0.1:41027/application/o/notes/')
        profile = os.environ.get('BLINKO_TEST_PROFILE', 'release').strip().lower()
        command = ['cargo', 'test', '--locked']
        if profile != 'dev':
            command.append('--release')
        command.extend(['-p', package, '--test', source.stem, '--', '--ignored', '--test-threads=1'])
        if source.stem in ('p2_direct_upload', 'p2_transfer_jobs'):
            test_tools = pathlib.Path(os.environ.get('BLINKO_TEST_TOOLS_ROOT', '/tmp/blinko-p10-test-tools'))
            test_python = os.environ.get('BLINKO_S3_TEST_PYTHON', str(test_tools / 'python/bin/python'))
            command = [test_python, str(root / 'scripts/test-owned-s3.py'), '--', *command]
        if parallel:
            res = subprocess.run(command, cwd=root, env=test_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
            with print_lock:
                status = 'ok' if res.returncode == 0 else f'FAIL (exit {res.returncode})'
                print(f'PostgreSQL isolated suite: {package}/{source.stem} ... {status}', flush=True)
                if res.returncode != 0:
                    sys.stdout.write(res.stdout)
                    sys.stdout.flush()
            if res.returncode != 0:
                raise subprocess.CalledProcessError(res.returncode, command)
        else:
            print(f'PostgreSQL isolated suite: {package}/{source.stem}', flush=True)
            subprocess.run(command, cwd=root, env=test_env, check=True)
    finally:
        for database in reversed(created):
            sql('DROP DATABASE ' + database + ' WITH (FORCE)')


suites = []
for package, directory in [('blinko-infra', 'crates/blinko-infra/tests'),
                           ('blinko-native', 'runtimes/native/tests'),
                           ('migrate-blinko', 'tools/migrate-blinko/tests')]:
    for source in sorted((root / directory).glob('*.rs')):
        if args.suite and source.stem not in args.suite:
            continue
        if '#[ignore' not in source.read_text():
            continue
        suites.append((package, source))

if args.jobs == 1 or len(suites) <= 1:
    for package, source in suites:
        run_suite(package, source, parallel=False)
else:
    failures = []
    with concurrent.futures.ThreadPoolExecutor(max_workers=args.jobs) as pool:
        future_map = {pool.submit(run_suite, pkg, src, True): f'{pkg}/{src.stem}' for pkg, src in suites}
        for future in concurrent.futures.as_completed(future_map):
            try:
                future.result()
            except Exception as exc:
                failures.append((future_map[future], exc))
    if failures:
        for label, exc in failures:
            print(f'FAILED suite {label}: {exc}', file=sys.stderr)
        raise SystemExit(1)
