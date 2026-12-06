#!/usr/bin/env python3
"""Keep the Vercel image and the shipping image building the same code.

`Dockerfile.vercel` exists only to change the runtime stage: bake `server` as the
command, drop volumes/healthcheck, and default scratch paths to /tmp. If its build
stages ever drift from `Dockerfile`, the two images silently compile different
code -- the platform test would then say nothing about the image we actually ship.

This check fails the gate when that happens.
"""
import pathlib
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
SHIP = ROOT / 'Dockerfile'
VERCEL = ROOT / 'Dockerfile.vercel'

BUILD_START = 'FROM node:'
RUNTIME_START = 'FROM debian:'


def build_stages(text):
    lines = text.splitlines()
    try:
        start = next(i for i, line in enumerate(lines) if line.startswith(BUILD_START))
        end = next(i for i, line in enumerate(lines) if line.startswith(RUNTIME_START))
    except StopIteration:
        return None
    return lines[start:end]


def main():
    if not VERCEL.exists():
        print('check-dockerfile-parity: Dockerfile.vercel is missing', file=sys.stderr)
        return 1

    ship = build_stages(SHIP.read_text(encoding='utf-8'))
    vercel = build_stages(VERCEL.read_text(encoding='utf-8'))
    if ship is None or vercel is None:
        print('check-dockerfile-parity: could not locate build stages', file=sys.stderr)
        return 1

    failures = []
    if ship != vercel:
        only_ship = [line for line in ship if line not in vercel]
        only_vercel = [line for line in vercel if line not in ship]
        failures.append(
            'build stages differ between Dockerfile and Dockerfile.vercel\n'
            f'  only in Dockerfile:        {only_ship}\n'
            f'  only in Dockerfile.vercel: {only_vercel}'
        )

    vercel_text = VERCEL.read_text(encoding='utf-8')
    if 'CMD ["blinko-native", "server"]' not in vercel_text:
        failures.append(
            'Dockerfile.vercel must end with CMD ["blinko-native", "server"]; '
            'a resident worker would be killed repeatedly by the platform'
        )
    if '${BLINKO_MODE:-all}' not in SHIP.read_text(encoding='utf-8'):
        failures.append(
            'Dockerfile must keep the BLINKO_MODE default so Docker stays on `all`'
        )
    if 'VOLUME' in vercel_text.split(RUNTIME_START, 1)[-1]:
        failures.append(
            'Dockerfile.vercel must not declare VOLUME: the platform filesystem '
            'is ephemeral and attachments belong in S3/R2'
        )

    if failures:
        for failure in failures:
            print(f'check-dockerfile-parity: {failure}', file=sys.stderr)
        return 1

    print('check-dockerfile-parity: ok')
    return 0


if __name__ == '__main__':
    sys.exit(main())
