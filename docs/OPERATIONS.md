# Operations: Backup, Restore & Upgrades

## Online Backups

Superadmins can trigger an online backup from **Settings → Import/Export** or via `POST /api/v2/operations/backup`, then download the finished artifact from `GET /api/v2/operations/{id}/download`.

- **PostgreSQL**: Uses `pg_dump` under an exclusive maintenance window (`POST /api/v2/operations/backup` pauses conflicting writes while snapshotting) and archives attachments alongside the dump.
- **SQLite**: Uses `VACUUM INTO` to produce a consistent single-file SQLite snapshot without blocking writes. Back up `/data/blinko/files` alongside the database (in Docker `compose.sqlite.yaml`, the single `blinko_data` volume at `/data/blinko` holds the database, WAL files, attachments, and backup artifacts together).

## Offline Restore (PostgreSQL)

Restore must run **offline** against a fresh, empty target database and empty attachment directory (never overwrite a live production instance in place):

1. Stop the application container(s) so no writes or background jobs run.
2. Run the restore subcommand against an empty target database and empty `BLINKO_STORAGE_ROOT`:

   ```bash
   blinko-native restore /path/to/backup-archive.tar.gz
   ```

3. Start the application against the restored database and files volume, then verify `/readyz`, login, notes, and attachment downloads before cutting traffic over.

## Upgrades

1. Take a fresh backup before upgrading.
2. Pull or build the target image tag (`BLINKO_IMAGE=ghcr.io/savepoint29/reblinko:<version>` or local `reblinko:latest`).
3. Restart with `docker compose up -d` (or `docker compose -f compose.sqlite.yaml up -d`). Database migrations run automatically on startup unless `BLINKO_MIGRATE=skip` is configured (in which case run `blinko-native migrate` once before starting).

## Reverse Proxy & Outbound Proxy Notes

- **Reverse Proxy (TLS & Client IPs)**: Terminate TLS at Nginx, Caddy, Traefik, or your edge proxy, set `BLINKO_PUBLIC_URL=https://notes.example.com`, and configure `BLINKO_TRUSTED_PROXIES` with your proxy IP(s)/CIDR(s) so 2FA rate limiting reads the real client IP from `X-Forwarded-For` without trusting spoofed headers.
- **Outbound Proxy**: If running behind an outbound HTTP(S) proxy (`HTTP_PROXY`/`HTTPS_PROXY`), ensure internal Docker service hostnames (`localhost,127.0.0.1,postgres`) are listed in both `NO_PROXY` and `no_proxy` so internal database traffic bypasses the proxy.
