#!/usr/bin/env python3
"""Exercise the real suite launcher without connecting to a database or compiling."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class IsolatedDatabaseEnvironment(unittest.TestCase):
    def launch(self, inherited):
        with tempfile.TemporaryDirectory(prefix='blinko-runner-test-') as directory:
            root = Path(directory)
            trace = root / 'trace.jsonl'
            executable = '#!' + sys.executable + '\n' + '''import json, os, pathlib, sys
keys = ['TEST_DATABASE_URL', 'BLINKO_DATABASE_URL', 'DATABASE_URL', 'P8_RESTORE_DATABASE_URL']
with open(os.environ['TEST_RUNNER_TRACE'], 'a') as stream:
    stream.write(json.dumps({'tool': pathlib.Path(sys.argv[0]).name, 'args': sys.argv[1:], 'env': {k: os.environ.get(k) for k in keys}}) + '\\n')
'''
            for command in ('cargo', 'psql'):
                path = root / command
                path.write_text(executable)
                path.chmod(0o700)
            environment = {**os.environ, 'PATH': str(root) + os.pathsep + os.environ['PATH'],
                           'TEST_DATABASE_URL': 'postgresql://fixture@127.0.0.1:5432/parent_test',
                           'TEST_RUNNER_TRACE': str(trace)}
            for key in ('BLINKO_DATABASE_URL', 'DATABASE_URL'):
                environment.pop(key, None)
            environment.update(inherited)
            subprocess.run([sys.executable, str(Path(__file__).with_name('test-postgres.py')),
                            '--suite', 'agent_insight_runs_postgres'], env=environment,
                           check=True, capture_output=True, text=True)
            return [json.loads(line) for line in trace.read_text().splitlines()]

    def verify_child_targets(self, calls):
        children = [call for call in calls if call['tool'] == 'cargo']
        self.assertEqual(len(children), 1)
        environment = children[0]['env']
        source = environment['TEST_DATABASE_URL']
        self.assertRegex(source, r'/p85_ci_[0-9a-f]{32}$')
        self.assertEqual(environment['P8_RESTORE_DATABASE_URL'], source + '_restore')
        for key in ('BLINKO_DATABASE_URL', 'DATABASE_URL'):
            self.assertEqual(environment[key], source, key + ' must select the newly owned database')
        commands = [call['args'][-1] for call in calls if call['tool'] == 'psql']
        name = source.rsplit('/', 1)[1]
        self.assertEqual(commands, ['CREATE DATABASE ' + name, 'CREATE DATABASE ' + name + '_restore',
                                   'DROP DATABASE ' + name + '_restore WITH (FORCE)',
                                   'DROP DATABASE ' + name + ' WITH (FORCE)'])

    def test_ci_with_only_test_url_has_complete_application_configuration(self):
        self.verify_child_targets(self.launch({}))

    def test_inherited_application_urls_cannot_select_an_unrelated_database(self):
        self.verify_child_targets(self.launch({
            'BLINKO_DATABASE_URL': 'postgresql://unrelated.invalid/operator_database',
            'DATABASE_URL': 'postgresql://fallback.invalid/another_database'}))


if __name__ == '__main__':
    unittest.main()
