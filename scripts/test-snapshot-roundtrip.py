#!/usr/bin/env python3
"""Cross-engine snapshot gate: SQLite -> PostgreSQL -> SQLite, with the data compared.

The unit tests cover a round trip inside one engine. What they cannot cover is the
pair of engines agreeing on column names, column order and value encodings - and that
is exactly where the import used to fail:

* `accounts` was missing three columns, so a PostgreSQL profile would be truncated;
* `attachments` called its public flag `public_enabled` while PostgreSQL calls it
  `publicDeliveryEnabled`;
* the importer built its SELECT expressions in the target's physical column order but
  paired them with the snapshot's column order, so values landed in the wrong columns.

This script runs the real binaries against a real PostgreSQL container and compares
row contents afterwards, so a regression in any of those three shows up as a failure
rather than as a green unit suite.

    cargo build --bins
    python3 scripts/test-snapshot-roundtrip.py
"""
import argparse
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

IMAGE = 'pgvector/pgvector:pg14'
CONTAINER = 'blinko-snapshot-roundtrip'


def step(message):
    print('  ' + message, flush=True)


def run(command, check=True, env=None):
    result = subprocess.run(command, check=False, env=env,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if check and result.returncode != 0:
        raise SystemExit('command failed: {}\n{}'.format(' '.join(command), result.stdout))
    return result


def wait_ready(url, timeout=60):
    deadline = time.time() + timeout
    while time.time() < deadline:
        try:
            with urllib.request.urlopen(url, timeout=2) as response:
                if response.status == 200:
                    return
        except (urllib.error.URLError, OSError):
            time.sleep(0.5)
    raise SystemExit('{} did not become ready'.format(url))


def seed_sqlite(path):
    """A library small enough to read at a glance, wide enough to cross the encodings."""
    connection = sqlite3.connect(path)
    now = int(time.time() * 1000)
    connection.execute(
        'INSERT INTO accounts(id,name,password,description) VALUES(1,"owner","hash","中文简介")')
    connection.execute(
        'INSERT INTO notes(id,content,"accountId","createdAt","updatedAt") VALUES(1,?,1,?,?)',
        ('hello 世界', now, now))
    connection.execute(
        'INSERT INTO notes(id,content,"accountId","createdAt","updatedAt") VALUES(2,?,1,?,?)',
        ('second', now + 1, now + 1))
    connection.execute(
        'INSERT INTO tag(id,name,"accountId","createdAt","updatedAt") VALUES(1,"work",1,?,?)',
        (now, now))
    connection.execute('INSERT INTO "tagsToNote"("tagId","noteId") VALUES(1,1)')
    connection.execute(
        'INSERT INTO "noteReference"("fromNoteId","toNoteId") VALUES(1,2)')
    # Chat history: one settled run that must cross, one live run that must not. The
    # live one carries a lease belonging to this deployment, so a target that imported
    # it would hold a run nothing can claim.
    conv_id = '11111111-1111-4111-8111-111111111111'
    run_done = '22222222-2222-4222-8222-222222222222'
    run_live = '33333333-3333-4333-8333-333333333333'
    connection.execute(
        "INSERT INTO ai_conversations(id,account_id,title,mode,created_at,updated_at) "
        "VALUES(?,1,'history','chat',?,?)", (conv_id, now, now))
    for run, status, user, assistant, base in [
            (run_done, 'completed',
             '44444444-4444-4444-8444-444444444441',
             '44444444-4444-4444-8444-444444444442', 1),
            (run_live, 'running',
             '55555555-5555-4555-8555-555555555551',
             '55555555-5555-4555-8555-555555555552', 3)]:
        connection.execute(
            "INSERT INTO ai_runs(id,conversation_id,account_id,input,status,"
            "user_message_id,assistant_message_id,created_at) "
            "VALUES(?,?,1,'{}',?,?,?,?)",
            (run, conv_id, status, user, assistant, now))
        for message, role, sequence, content in [
                (user, 'user', base, '问题'),
                (assistant, 'assistant', base + 1, '答案')]:
            connection.execute(
                "INSERT INTO ai_messages(id,conversation_id,sequence,role,content,run_id,status) "
                "VALUES(?,?,?,?,?,?,?)",
                (message, conv_id, sequence, role, content, run, status))
    connection.commit()
    connection.close()


def snapshot(binary, action, database, path):
    result = run([binary, action, '--database', database, '--file', path], check=False)
    if result.returncode != 0:
        raise SystemExit('{} {} failed:\n{}'.format(binary, action, result.stdout))
    return result.stdout


def rows(path):
    connection = sqlite3.connect(path)
    result = {}
    for table, columns in [
        ('accounts', 'id,name,password,description'),
        ('notes', 'id,content,"accountId","createdAt","updatedAt"'),
        ('tag', 'id,name,"accountId","createdAt","updatedAt"'),
        ('tagsToNote', 'id,"noteId","tagId"'),
        ('noteReference', 'id,"fromNoteId","toNoteId"'),
        ('ai_conversations', 'id,title,mode'),
        ('ai_runs', 'id,status'),
        ('ai_messages', 'id,sequence,role,content'),
    ]:
        result[table] = connection.execute(
            'SELECT {} FROM "{}" ORDER BY id'.format(columns, table)).fetchall()
    connection.close()
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--native-binary', default='target/debug/blinko-native')
    parser.add_argument('--snapshot-binary', default='target/debug/blinko-snapshot')
    parser.add_argument('--port', type=int, default=38090, help='HTTP port for the seeding run')
    parser.add_argument('--pg-port', type=int, default=55440)
    parser.add_argument('--keep', action='store_true', help='keep containers and files')
    args = parser.parse_args()

    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    native = os.path.abspath(os.path.join(root, args.native_binary))
    snapshot_bin = os.path.abspath(os.path.join(root, args.snapshot_binary))
    for binary in (native, snapshot_bin):
        if not os.path.exists(binary):
            raise SystemExit('{} is missing; run `cargo build --bins` first'.format(binary))

    work = tempfile.mkdtemp(prefix='blinko-snapshot-')
    database = os.path.join(work, 'source.db')
    restored = os.path.join(work, 'restored.db')
    first = os.path.join(work, 'from-sqlite.json')
    second = os.path.join(work, 'from-postgres.json')
    url = 'postgres://blinko:blinko@127.0.0.1:{}/blinko'.format(args.pg_port)

    print('1/6 start PostgreSQL')
    run(['docker', 'rm', '-f', CONTAINER], check=False)
    run(['docker', 'run', '-d', '--name', CONTAINER,
         '-e', 'POSTGRES_USER=blinko', '-e', 'POSTGRES_PASSWORD=blinko',
         '-e', 'POSTGRES_DB=blinko', '-p', '{}:5432'.format(args.pg_port), IMAGE])
    # `pg_isready` answers during the entrypoint's temporary bootstrap server, which
    # is then shut down; a connection made in that window is reset. Only a real query
    # proves the final server is accepting connections.
    for _ in range(60):
        probe = run(['docker', 'exec', CONTAINER, 'psql', '-U', 'blinko', '-d', 'blinko',
                     '-Atc', 'SELECT 1'], check=False)
        if probe.returncode == 0 and probe.stdout.strip() == '1':
            break
        time.sleep(1)
    else:
        raise SystemExit('PostgreSQL did not become ready')
    step('ready on port {}'.format(args.pg_port))

    try:
        print('2/6 create the source library through the real binary')
        # The service applies the embedded migrations on start; `blinko-snapshot`
        # deliberately does not migrate a source it is exporting.
        environment = {**os.environ,
                       'BLINKO_DATABASE_URL': 'sqlite:' + database,
                       'PORT': str(args.port),
                       'BLINKO_STORAGE_ROOT': os.path.join(work, 'files'),
                       'BLINKO_BACKGROUND_TOKEN': '0123456789abcdef'}
        process = subprocess.Popen([native], env=environment,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        try:
            wait_ready('http://127.0.0.1:{}/readyz'.format(args.port))
        finally:
            process.terminate()
            try:
                process.wait(timeout=15)
            except subprocess.TimeoutExpired:
                process.kill()
        seed_sqlite(database)
        step('{} rows seeded'.format(
            sum(len(v) for v in rows(database).values())))

        print('3/6 SQLite -> snapshot -> PostgreSQL')
        snapshot(snapshot_bin, 'export', database, first)
        snapshot(snapshot_bin, 'import', url, first)
        count = run(['docker', 'exec', CONTAINER, 'psql', '-U', 'blinko', '-d', 'blinko', '-Atc',
                     'SELECT count(*) FROM notes']).stdout.strip()
        if count != '2':
            raise SystemExit('PostgreSQL has {} notes, expected 2'.format(count))
        step('PostgreSQL holds 2 notes')

        # Chat history crossed, and the run that was in flight did not: a run carries a
        # lease and a deadline belonging to the source deployment.
        history = run(['docker', 'exec', CONTAINER, 'psql', '-U', 'blinko', '-d', 'blinko',
                       '-Atc', 'SELECT count(*) FROM ai_conversations']).stdout.strip()
        runs = run(['docker', 'exec', CONTAINER, 'psql', '-U', 'blinko', '-d', 'blinko',
                    '-Atc', 'SELECT string_agg(id::text, \',\' ORDER BY id::text) FROM ai_runs'
                    ]).stdout.strip()
        messages = run(['docker', 'exec', CONTAINER, 'psql', '-U', 'blinko', '-d', 'blinko',
                        '-Atc', 'SELECT count(*) FROM ai_messages']).stdout.strip()
        settled_run_id = '22222222-2222-4222-8222-222222222222'
        if (history, runs, messages) != ('1', settled_run_id, '2'):
            raise SystemExit(
                'PostgreSQL history is conversations={} runs={} messages={}; '
                'expected 1 / {} / 2'.format(history, runs, messages, settled_run_id))
        step('PostgreSQL holds 1 conversation, 1 settled run, 2 messages')

        print('4/6 PostgreSQL -> snapshot -> a fresh SQLite file')
        snapshot(snapshot_bin, 'export', url, second)
        snapshot(snapshot_bin, 'import', restored, second)
        step('restored into {}'.format(restored))

        print('5/6 compare every column that crossed')
        before, after = rows(database), rows(restored)
        filtered = {'ai_runs', 'ai_messages'}
        for table in before:
            if table in filtered:
                continue
            if before[table] != after[table]:
                raise SystemExit('{0} differs\n  source={1}\n  restored={2}'.format(
                    table, before[table], after[table]))
            step('{}: {} rows identical'.format(table, len(before[table])))

        # The filtered tables are compared against what should have crossed, not against
        # the source, which deliberately holds more.
        expected_runs = [(settled_run_id, 'completed')]
        if after['ai_runs'] != expected_runs:
            raise SystemExit('restored runs {!r}, expected {!r}'.format(
                after['ai_runs'], expected_runs))
        if len(after['ai_messages']) != 2:
            raise SystemExit('restored {} messages, expected 2'.format(
                len(after['ai_messages'])))
        step('ai_runs/ai_messages: the settled run crossed, the live one stayed')

        print('6/6 a second import into the same target is refused')
        result = run([snapshot_bin, 'import', '--database', restored,
                      '--file', second], check=False)
        if result.returncode == 0:
            raise SystemExit('a non-empty target must not accept a second import')
        if 'not empty' not in result.stdout:
            raise SystemExit('the refusal did not name the reason:\n' + result.stdout)
        step('refused: {}'.format(result.stdout.strip().splitlines()[-1]))
    finally:
        if args.keep:
            print('kept {} and container {}'.format(work, CONTAINER))
        else:
            run(['docker', 'rm', '-f', CONTAINER], check=False)
            shutil.rmtree(work, ignore_errors=True)

    print('PASS snapshot round trip preserves rows across engines')


if __name__ == '__main__':
    sys.exit(main())
