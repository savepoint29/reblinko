# P0 Baseline Databases

The P0 baseline set is reproducible from the frozen Blinko 1.8.8 source at commit `178e4b3538a21823a50ac2481e653d56cb1ffa86`.

## Profiles

### empty
Fresh PostgreSQL 14 database with all upstream Prisma migrations applied and no user content.

### small
Synthetic instance for fast compatibility tests:
- one superadmin and one normal user
- password-auth account with deterministic test-only credentials
- notes covering Blinko/Todo, archived/recycled/shared/top/reviewed states
- hierarchical tags, reference edge and comments
- local attachment with nested `perfixPath`
- conversation/messages, config, notification and follow rows

### legacy-rich
Synthetic migration stress instance:
- everything in `small`
- legacy local and S3-style attachment paths
- public/internal shares and note history
- OAuth/loginType/linkAccount fields
- API token and 2FA config shapes
- AI providers/models/scheduled task
- MCP server rows for stdio, SSE and streamable-http
- plugin/font rows
- pg-boss-related migration state

## Generation policy

1. Start PostgreSQL 14.
2. Checkout the frozen upstream commit.
3. Apply the exact Prisma migration chain recorded in `p0/schema-snapshot.json`.
4. Populate only synthetic records; never copy a real user's database into Git.
5. Export a manifest containing schema version, row counts, representative hashes and attachment path inventory.
6. A binary dump may be generated locally/CI, but it is not committed if it contains environment-specific metadata. The canonical baseline is the deterministic manifest + seed specification.

## Acceptance

P0 freezes the dataset definitions and expected invariants. P2/P4/P10 use them for compatibility/migration tests. Actual Rust-vs-Node differential output is produced only once the corresponding Rust slice exists.
