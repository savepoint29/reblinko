#!/usr/bin/env python3
"""Check schema rendering at the migration's nullable-array boundary."""
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('generator', Path(__file__).with_name('generate-ts-client.py'))
generator = importlib.util.module_from_spec(spec)
spec.loader.exec_module(generator)

class SchemaTests(unittest.TestCase):
    def test_enum_array(self):
        self.assertEqual(generator.schema_type({"type":"array","items":{"type":"string","enum":["read","write"]}}), '("read" | "write")[]')
    def test_nullable_reference_array(self):
        self.assertEqual(generator.schema_type({'type': ['array', 'null'], 'items': {'type': 'integer'}}), 'number[] | null')
    def test_nullable_named_array(self):
        self.assertEqual(generator.schema_type({'type': ['null', 'array'], 'items': {'$ref': '#/components/schemas/NoteResponse'}}), 'NoteResponse[] | null')
    def test_existing_nullable_scalars(self):
        self.assertEqual(generator.schema_type({'type': ['integer', 'null']}), 'number | null')

if __name__ == '__main__':
    unittest.main()
