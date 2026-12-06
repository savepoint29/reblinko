import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).with_name("compare-p10-object-inventories.py")


def row(key, body=b""):
    return {"key": key, "size": len(body), "sha256": hashlib.sha256(body).hexdigest()}


class CompareInventories(unittest.TestCase):
    def compare(self, source, copy, *args):
        with tempfile.TemporaryDirectory() as tmp:
            paths = [Path(tmp) / name for name in ("before", "after")]
            for path, data in zip(paths, (source, copy)):
                if isinstance(data, str):
                    path.write_text(data, encoding="utf-8")
                else:
                    path.write_text("".join(json.dumps(item) + "\n" for item in data),
                                    encoding="utf-8")
            return subprocess.run([sys.executable, str(SCRIPT), *paths, *args],
                                  capture_output=True, text=True, check=False)

    def test_equal_reordered_with_exact_unicode_and_percent(self):
        rows = [row("旧/空 格%2F.png", b"a"), row("unregistered/file")]
        copy = [dict(item, sha256=item["sha256"].upper()) for item in reversed(rows)]
        result = self.compare(rows, copy)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)["source_count"], 2)

    def test_unregistered_missing_extra_and_changed_bytes(self):
        a = [row("orphan"), row("changed", b"a")]
        b = [row("unexpected"), row("changed", b"b")]
        result = self.compare(a, b)
        self.assertEqual(result.returncode, 1)
        self.assertEqual([json.loads(result.stdout)[k] for k in ("missing", "extra", "changed")],
                         [1, 1, 1])
        self.assertNotIn("orphan", result.stdout)

    def test_no_unicode_or_percent_normalization(self):
        result = self.compare([row("é/%2F")], [row("e\u0301//")])
        self.assertEqual(result.returncode, 1)
        self.assertEqual(json.loads(result.stdout)["changed"], 0)

    def test_size_difference_without_digest_difference(self):
        a = row("object", b"x")
        result = self.compare([a], [dict(a, size=2)])
        self.assertEqual(result.returncode, 1)
        self.assertEqual(json.loads(result.stdout)["changed"], 1)

    def test_duplicate_object_keys_rejected_without_echo(self):
        result = self.compare([row("private/key")] * 2, [])
        self.assertEqual(result.returncode, 2)
        self.assertIn("duplicate object key", result.stderr)
        self.assertNotIn("private/key", result.stderr)

    def test_invalid_fields_and_weak_digests(self):
        for bad in [dict(row("x"), size=True), dict(row("x"), size=-1),
                    dict(row("x"), sha256="f" * 32), dict(row("x"), url="private"),
                    dict(row("x"), key="\ud800")]:
            with self.subTest(bad=bad):
                self.assertEqual(self.compare([bad], []).returncode, 2)

    def test_raw_input_and_duplicate_fields_rejected_without_echo(self):
        for raw in ['{"key":"secret", "key":"should-not-appear"}\n', 'bad-json-secret\n']:
            with self.subTest(raw=raw):
                result = self.compare(raw, [])
                self.assertEqual(result.returncode, 2)
                self.assertNotIn("secret", result.stderr)

    def test_empty_source_requires_deliberate_opt_in(self):
        self.assertEqual(self.compare([], []).returncode, 2)
        self.assertEqual(self.compare([], [], "--allow-empty").returncode, 0)

    def test_zero_size_and_empty_digest_must_agree(self):
        cases = [dict(row("empty"), sha256="0" * 64), dict(row("nonempty"), size=7)]
        for item in cases:
            with self.subTest(size=item["size"]):
                result = self.compare([item], [item])
                self.assertEqual(result.returncode, 2, result.stdout)

    def test_empty_source_override_requires_full_option(self):
        self.assertEqual(self.compare([], [], "--allow").returncode, 2)

    def test_same_file_is_not_independent_evidence(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "same"
            path.touch()
            result = subprocess.run([sys.executable, str(SCRIPT), path, path, "--allow-empty"],
                                    capture_output=True, text=True, check=False)
            self.assertEqual(result.returncode, 2)


if __name__ == "__main__":
    unittest.main()
