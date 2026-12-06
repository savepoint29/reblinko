#!/usr/bin/env python3
"""Docker SQLite lifecycle gate: build the image, run it, prove the data survives.

This is the container counterpart of `test-platform-runtime.py`. The Python gate
runs a bare binary and would pass even if the image forgot the volume, the health
check or the embedded UI; this one exercises the artifact people actually deploy.

What it checks, in order:

1. `docker compose -f compose.sqlite.yaml up -d` reaches `/readyz`.
2. `/` serves the embedded UI and every JS/CSS asset it references.
3. Setup initialises, a note is created.
4. `compose restart` - the note and the token still work.
5. A backup operation produces a downloadable SQLite file.
6. `compose down` then `up` - the named volume, not the container, holds the data.

Step 6 is the one that matters. A container that writes to its own filesystem passes
steps 1-5 and loses everything on the next `docker compose up`.
"""
import argparse
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--port', type=int, default=3311,
                        help='host port to publish (default 3311, avoids a running 3000)')
    parser.add_argument('--keep', action='store_true',
                        help='leave the container and volume in place for inspection')
    parser.add_argument('--skip-build', action='store_true',
                        help='reuse an already built image')
    args = parser.parse_args()

    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    compose = ['docker', 'compose', '-f', 'compose.sqlite.yaml']
    env = {**os.environ, 'BLINKO_PORT': str(args.port), 'BLINKO_HOST': '127.0.0.1'}
    base = 'http://127.0.0.1:' + str(args.port)

    def run(command, check=True):
        return subprocess.run(command, cwd=root, env=env, check=check,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def call(path, data=None, token=None, method=None):
        headers = {'content-type': 'application/json'}
        if token:
            headers['authorization'] = 'Bearer ' + token
        request = urllib.request.Request(
            base + path, headers=headers, method=method,
            data=None if data is None else json.dumps(data).encode())
        try:
            with urllib.request.urlopen(request, timeout=20) as response:
                return response.status, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()

    def wait_ready(label):
        for _ in range(120):
            try:
                if call('/readyz')[0] == 200:
                    return
            except OSError:
                pass
            time.sleep(1)
        raise AssertionError('not ready after ' + label)

    def state():
        for _ in range(160):
            code, body = call('/api/v2/operations/' + operation_id, token=token)
            if code != 200:
                raise AssertionError(('operation read', code, body[:200]))
            current = json.loads(body)['state']
            if current in ('succeeded', 'failed', 'cancelled'):
                return current, json.loads(body)
            time.sleep(.5)
        raise AssertionError('operation did not settle')

    steps = []
    operation_id = None
    token = None
    try:
        if not args.skip_build:
            run(compose + ['build'])
            steps.append('image build')
        run(compose + ['up', '-d'])
        wait_ready('initial start')
        steps.append('container start')

        status = run(compose + ['ps', '--format', '{{.Name}} {{.Status}}']).stdout.strip()
        if not status:
            raise AssertionError('no container listed by compose ps')
        steps.append('ps: ' + status.replace('\n', ' | '))

        # Ensure /data/blinko/files and /data/blinko/operations are not shadowed by anonymous volumes.
        container_id = run(compose + ['ps', '-q', 'app']).stdout.strip()
        mounts = json.loads(run(['docker', 'inspect', '-f', '{{json .Mounts}}', container_id]).stdout)
        destinations = sorted(m['Destination'] for m in mounts)
        if destinations != ['/data/blinko'] or not all(m.get('Name') for m in mounts):
            raise AssertionError(('unexpected container mounts (anonymous volume leak?)', mounts))
        steps.append('single named volume (/data/blinko)')

        code, body = call('/')
        html = body.decode('utf-8', 'replace')
        if code != 200 or 'Blinko Rust' not in html:
            raise AssertionError(('the embedded UI is not being served', code, html[:200]))
        assets = re.findall(r'(?:src|href)="(/assets/[^" ]+\.(?:js|css))"', html)
        if not assets:
            raise AssertionError('the served HTML references no hashed assets')
        for asset in assets:
            code, payload = call(asset)
            if code != 200 or not payload:
                raise AssertionError(('asset missing from the image', asset, code))
        steps.append('embedded ui (%d assets)' % len(assets))

        credentials = {'name': 'docker-admin', 'password': 'docker-fixture-password'}
        code, body = call('/api/v2/setup/initialize', credentials)
        if code not in (200, 201):
            # A leftover volume from a previous run would make this 409 and hide
            # whether the gate is testing a fresh deployment.
            raise AssertionError(('setup failed; is the volume clean?', code, body[:300]))
        token = json.loads(body)['token']

        code, body = call('/api/v2/notes', {'content': 'docker durable fixture'}, token)
        if code not in (200, 201):
            raise AssertionError(('note create', code, body[:300]))
        note = json.loads(body)

        attachment_bytes = b'docker sqlite durable attachment bytes'
        upload_req = urllib.request.Request(
            base + '/api/v2/resources?name=durable.txt&type=text%2Fplain&note_id=' + str(note['id']),
            headers={
                'authorization': 'Bearer ' + token,
                'content-type': 'application/octet-stream',
            },
            data=attachment_bytes,
            method='POST',
        )
        with urllib.request.urlopen(upload_req, timeout=20) as resp:
            if resp.status not in (200, 201):
                raise AssertionError(('attachment upload', resp.status))
            resource = json.loads(resp.read())
        steps.append('setup + note + attachment')

        run(compose + ['restart', 'app'])
        wait_ready('restart')
        code, body = call('/api/v2/notes/' + str(note['id']), token=token)
        if code != 200 or json.loads(body)['content'] != note['content']:
            raise AssertionError(('the note did not survive a restart', code, body[:300]))
        steps.append('restart persistence')

        code, body = call('/api/v2/operations/backup', {}, token, method='POST')
        if code != 202:
            raise AssertionError(('backup request', code, body[:300]))
        operation_id = json.loads(body)['id']
        current, operation = state()
        if current != 'succeeded':
            raise AssertionError(('backup did not succeed', operation))
        code, archive = call('/api/v2/operations/' + operation_id + '/download', token=token)
        if code != 200 or archive[:16] != b'SQLite format 3\x00':
            raise AssertionError(('the artifact is not a database', code, archive[:16]))
        steps.append('backup artifact (%d bytes)' % len(archive))

        # The single named volume, not the container or anonymous sub-volumes, must hold DB, files, and backups.
        run(compose + ['down'])
        run(compose + ['up', '-d'])
        wait_ready('recreate')
        code, body = call('/api/v2/notes/' + str(note['id']), token=token)
        if code != 200:
            raise AssertionError(('the note did not survive container recreation', code,
                                  body[:300]))
        code, body = call('/api/v2/resources/' + str(resource['id']) + '/content', token=token)
        if code != 200 or body != attachment_bytes:
            raise AssertionError(('attachment did not survive container recreation', code, body[:100]))
        code, archive_after = call('/api/v2/operations/' + operation_id + '/download', token=token)
        if code != 200 or archive_after[:16] != b'SQLite format 3\x00':
            raise AssertionError(('backup artifact did not survive container recreation', code,
                                  archive_after[:16]))
        steps.append('recreate persistence (note + attachment + backup)')

        print(json.dumps({'backend': 'docker-sqlite', 'result': 'PASS', 'steps': steps}))
    finally:
        if args.keep:
            print('kept: ' + ' '.join(compose + ['logs', '--tail', '40']), file=sys.stderr)
        else:
            subprocess.run(compose + ['down', '-v'], cwd=root, env=env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


if __name__ == '__main__':
    main()
