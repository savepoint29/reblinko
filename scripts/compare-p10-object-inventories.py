#!/usr/bin/env python3
"""Compare two complete, independently collected object inventories offline."""
import argparse
import hashlib
import json
import re
import sys

SHA256 = re.compile(r"[0-9a-fA-F]{64}")
EMPTY_SHA256 = hashlib.sha256(b"").hexdigest()
FIELDS = {"key", "size", "sha256"}


class InventoryError(ValueError):
    pass


def unique_fields(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise InventoryError("duplicate JSON field")
        result[key] = value
    return result


def inventory(path, label):
    entries = {}
    line = 0
    try:
        with open(path, encoding="utf-8", newline="") as stream:
            for line, raw in enumerate(stream, 1):
                try:
                    row = json.loads(raw, object_pairs_hook=unique_fields)
                except ValueError:
                    raise InventoryError("invalid JSON or duplicate field") from None
                if not isinstance(row, dict) or set(row) != FIELDS:
                    raise InventoryError("expected key, size and sha256 fields")
                key, size, checksum = row["key"], row["size"], row["sha256"]
                if not isinstance(key, str) or not key:
                    raise InventoryError("expected a nonempty object key")
                try:
                    key.encode("utf-8")
                except UnicodeError:
                    raise InventoryError("invalid object key encoding") from None
                if type(size) is not int or size < 0:
                    raise InventoryError("expected a nonnegative integer size")
                if not isinstance(checksum, str) or not SHA256.fullmatch(checksum):
                    raise InventoryError("expected a 64-digit SHA-256 digest")
                checksum = checksum.lower()
                if (size == 0) != (checksum == EMPTY_SHA256):
                    raise InventoryError("empty object size and SHA-256 disagree")
                if key in entries:
                    raise InventoryError("duplicate object key")
                entries[key] = (size, checksum)
    except InventoryError as error:
        raise InventoryError(f"{label} line {line}: {error}") from None
    except (OSError, UnicodeError):
        raise InventoryError(f"{label}: could not read UTF-8 inventory") from None
    return entries


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("source", help="immutable source inventory (JSON Lines)")
    parser.add_argument("copy", help="independently measured copy inventory")
    parser.add_argument("--allow-empty", action="store_true",
                        help="allow an independently verified empty source")
    args = parser.parse_args()
    try:
        from os.path import samefile

        if samefile(args.source, args.copy):
            raise InventoryError("source and copy must be different files")
        source = inventory(args.source, "source")
        copy = inventory(args.copy, "copy")
        if not source and not args.allow_empty:
            raise InventoryError("source is empty; verify listing coverage first")
    except OSError:
        print("invalid inventory: both paths must refer to readable files", file=sys.stderr)
        return 2
    except InventoryError as error:
        print(f"invalid inventory: {error}", file=sys.stderr)
        return 2

    missing = sum(key not in copy for key in source)
    extra = sum(key not in source for key in copy)
    changed = sum(key in copy and copy[key] != values for key, values in source.items())
    print(json.dumps({
        "source_count": len(source), "copy_count": len(copy),
        "missing": missing, "extra": extra, "changed": changed,
    }, sort_keys=True))
    return int(bool(missing or extra or changed))


if __name__ == "__main__":
    sys.exit(main())
