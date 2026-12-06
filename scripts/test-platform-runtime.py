#!/usr/bin/env python3
"""Disposable native lifecycle gate. PostgreSQL always creates/drops its own DB."""
import argparse
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--backend', choices=('sqlite', 'postgres'), required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--embedded-web', action='store_true')
    args = parser.parse_args()
    binary = str(args.binary.resolve(strict=True))
    fixture = Path(tempfile.mkdtemp(prefix='blinko-platform-' + args.backend + '-'))
    env = {key: value for key, value in os.environ.items()
           if not key.startswith(('BLINKO_', 'DATABASE_URL', 'CRON_SECRET'))}
    env.update(BLINKO_STORAGE_ROOT=str(fixture / 'files'),
               BLINKO_OPERATIONS_ROOT=str(fixture / 'operations'),
               BLINKO_OPEN_BROWSER='false')
    pg = None
    created = False
    process = None
    name = 'platform_fixture_' + uuid.uuid4().hex
    def sql(statement):
        subprocess.run(['psql', '-X', '-q', '-v', 'ON_ERROR_STOP=1', '-c', statement],
                       env=pg, check=True, stdout=subprocess.DEVNULL)
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    # Exercise platform PORT handling rather than BLINKO_BIND.
    env['PORT'] = str(port)
    url = 'http://127.0.0.1:' + str(port)
    def call(path, data=None, token=None, method=None):
        headers = {'content-type': 'application/json'}
        if token:
            headers['authorization'] = 'Bearer ' + token
        request = urllib.request.Request(url + path, headers=headers, method=method,
            data=None if data is None else json.dumps(data).encode())
        with urllib.request.urlopen(request, timeout=15) as response:
            return json.load(response)
    def raw(path, token=None):
        headers = {}
        if token:
            headers['authorization'] = 'Bearer ' + token
        request = urllib.request.Request(url + path, headers=headers)
        with urllib.request.urlopen(request, timeout=30) as response:
            return response.read()
    def post_bytes(path, body, token=None, expected=(200,)):
        """POST an exact byte body; `call` would JSON-encode it a second time."""
        headers = {'content-type': 'application/json'}
        if token:
            headers['authorization'] = 'Bearer ' + token
        request = urllib.request.Request(url + path, headers=headers, data=body, method='POST')
        try:
            with urllib.request.urlopen(request, timeout=30) as response:
                return response.status, response.read()
        except urllib.error.HTTPError as error:
            assert error.code in expected, (path, error.code, error.read()[:300])
            return error.code, error.read()
    def settled(operation, token):
        """Waits for an operation to reach a terminal state and returns it."""
        for _ in range(120):
            if operation['state'] in ('succeeded', 'failed', 'cancelled'):
                return operation
            time.sleep(.25)
            operation = call('/api/v2/operations/' + operation['id'], token=token)
        return operation
    def denied(path, data=None, token=None, method=None, expected=(401, 403)):
        try:
            call(path, data, token, method)
        except urllib.error.HTTPError as error:
            assert error.code in expected, (path, error.code)
        else:
            raise AssertionError('request unexpectedly authorized: ' + path)
    def stop():
        nonlocal process
        if process:
            process.terminate()
            try:
                process.wait(timeout=30)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
                raise AssertionError('graceful shutdown exceeded 30 seconds')
            process = None
    def start(mode, number):
        nonlocal process
        with (fixture / ('server-' + str(number) + '.log')).open('w') as log:
            process = subprocess.Popen([binary, mode], cwd=fixture, env=env,
                                       stdout=log, stderr=subprocess.STDOUT)
        for _ in range(150):
            if process.poll() is not None:
                raise RuntimeError('native exited; diagnostics: ' + str(fixture))
            try:
                call('/readyz')
                call('/healthz')
                return
            except (OSError, ValueError):
                time.sleep(.2)
        raise RuntimeError('readiness timed out; diagnostics: ' + str(fixture))
    try:
        if args.backend == 'sqlite':
            env['BLINKO_DATABASE_URL'] = 'sqlite:' + str(fixture / 'blinko.sqlite')
        else:
            base = urllib.parse.urlsplit(os.environ['TEST_DATABASE_URL'])
            assert base.scheme in ('postgres', 'postgresql'), 'TEST_DATABASE_URL must point at a disposable test server'
            pg = {**env, 'PGHOST': base.hostname or '127.0.0.1', 'PGPORT': str(base.port or 5432),
                  'PGUSER': urllib.parse.unquote(base.username or ''),
                  'PGPASSWORD': urllib.parse.unquote(base.password or ''), 'PGDATABASE': 'postgres'}
            sql('CREATE DATABASE ' + name)
            created = True
            env['BLINKO_DATABASE_URL'] = urllib.parse.urlunsplit(base._replace(path='/' + name))
        for _ in range(2):
            subprocess.run([binary, 'migrate'], cwd=fixture, env=env, check=True, timeout=120)
        env['BLINKO_MIGRATE'] = 'skip'
        start('all', 1)
        if args.embedded_web:
            with urllib.request.urlopen(url + '/', timeout=10) as response:
                html = response.read().decode()
            assert 'Blinko Rust' in html
            assets = re.findall(r'(?:src|href)="(/assets/[^" ]+\.(?:js|css))"', html)
            assert assets, 'embedded entry assets missing'
            for asset in assets:
                with urllib.request.urlopen(url + asset, timeout=10) as response:
                    assert response.read(), asset
            denied('/api/platform-does-not-exist', expected=(404,))
        credentials = {'name': 'platform-admin', 'password': 'portable-fixture-password'}
        token = call('/api/v2/setup/initialize', credentials)['token']
        denied('/api/v2/notes')
        denied('/api/v2/notes', token='invalid')
        denied('/api/v2/auth/login', {**credentials, 'password': 'wrong'})
        denied('/api/v2/internal/background-once', {}, method='POST', expected=(404,))
        note = call('/api/v2/notes', {'content': 'platform lifecycle durable fixture'}, token)
        stop()
        start('server', 2)
        # Reuse the original token to also verify signing-secret persistence.
        persisted = call('/api/v2/notes/' + str(note['id']), token=token)
        assert persisted['content'] == note['content']
        assert call('/api/v2/auth/login', credentials)['token']
        stop()
        subprocess.run([binary, 'background-once', '--max-jobs', '1', '--max-seconds', '2'],
                       cwd=fixture, env=env, check=True, timeout=30)
        # Only the embedded engine produces backups. The status transition alone would
        # not prove anything - the artifact is downloaded and checked for the database
        # header, because a "succeeded" operation with an empty file is the exact
        # failure a backup must not have.
        if args.backend == 'sqlite':
            start('all', 3)
            operation = settled(
                call('/api/v2/operations/backup', {}, token=token, method='POST'), token)
            assert operation['state'] == 'succeeded', operation
            archive = raw('/api/v2/operations/' + operation['id'] + '/download', token=token)
            assert archive[:16] == b'SQLite format 3\x00', archive[:16]

            # Export one note by id, then feed the downloaded bytes back in. The status
            # of the import alone would prove nothing: what makes it idempotent is that
            # the export registered this instance as the source, so the round trip is a
            # duplicate rather than a second copy.
            export = settled(
                call('/api/v2/transfers/export',
                     {'format': 'json', 'note_ids': [note['id']]}, token=token, method='POST'),
                token)
            assert export['state'] == 'succeeded', export
            document = json.loads(raw('/api/v2/operations/' + export['id'] + '/download',
                                      token=token))
            assert document['format'] == 'blinko-notes-v2', document
            assert document['notes'][0]['content'] == note['content'], document
            # Six fractional digits, last three zero: this engine stores milliseconds.
            assert re.fullmatch(r'\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}000Z',
                               document['notes'][0]['created_at']), document['notes'][0]

            status, body = post_bytes('/api/v2/transfers/preflight?format=json',
                                      json.dumps(document).encode(), token=token)
            assert status == 200, body[:300]
            preview = json.loads(body)
            assert preview['duplicate_count'] == 1, preview
            assert preview['new_count'] == 0, preview
            imported = settled(
                call('/api/v2/transfers/' + preview['preview_id'] + '/import', {},
                     token=token, method='POST'), token)
            assert imported['state'] == 'succeeded', imported
            assert imported['artifact']['duplicate_count'] == 1, imported
            assert call('/api/v2/notes/' + str(note['id']), token=token)['content'] == note['content']

            # ZIP carries attachment bytes and needs the storage profile; the refusal
            # has to name that rather than fail somewhere deeper.
            status, body = post_bytes('/api/v2/transfers/preflight?format=zip', b'PK',
                                      token=token, expected=(503,))
            assert status == 503, status
            assert b'storage profile' in body, body[:300]
            stop()
        print(json.dumps({'backend': args.backend, 'result': 'PASS', 'fixture': str(fixture),
                          'checked': ['migrate twice', 'PORT', 'health', 'all', 'server restart',
                                      'persistent note/token', 'auth negatives', 'bounded background-once',
                                      'backup artifact download', 'export/import round trip'],
                          'embedded_web': args.embedded_web}))
    finally:
        try:
            stop()
        finally:
            if created:
                sql('DROP DATABASE ' + name + ' WITH (FORCE)')
            print('Fixture diagnostics retained: ' + str(fixture))


if __name__ == '__main__':
    main()
