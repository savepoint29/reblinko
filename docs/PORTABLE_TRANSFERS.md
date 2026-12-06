# Portable notes

Original Settings → Import/Export supports JSON v1/v2, UTF-8 Markdown and
Markdown/attachment ZIP. Choose a file, preview new/duplicate/conflict counts and
warnings, then confirm the asynchronous operation. Repeated source identities
skip; changed sources conflict. Existing edits and deletion tombstones survive.
Counts become final in the operation report. Operation artifacts/downloads are
private to the account. Cancellation preserves completed notes and cleans pending
attachment uploads through the normal Worker cleanup jobs.

JSON v2 and annotated Markdown preserve original UTC creation/update timestamps,
including six microsecond digits. JSON v1 and unannotated Markdown have no original
dates; missing dates use import time. Files without source IDs use normalized
content identity, so changing such a file creates a new source. Equal text with
different native source IDs stays two notes. JSON and standalone Markdown carry
links without attachment bytes; choose ZIP for actual attachments. External URLs
are reported and never downloaded. A transfer is not a full instance backup.

Standalone Markdown export requires selecting one note from the paged content
picker, which currently lists active notes without archive/recycle filters. The
backend accepts any explicitly selected owned note, including those states.
JSON/ZIP default to all owned notes. ZIP exports fail if a referenced
resource is missing, unreadable, foreign or pending, or selected notes/resources
change while bytes are read; retry after the concurrent edit/move finishes.

| Format | Limits |
|---|---|
| JSON | 8 MiB; 1–1000 notes |
| Standalone Markdown | 8 MiB; one note |
| ZIP | compressed 128 MiB; expanded 256 MiB; 1000 notes; 5000 entries; ratio ≤100 |
| Every note | application body limit 1 MiB; supported types -1, 0, 1, 2 |
| Every attachment | current ObjectStorage upload limit |
| Front matter (read and generated output) | 64 KiB; 32 nested containers; 8192 scanner tokens |
| Native ZIP manifest | 16 MiB; counts as an entry and expanded bytes |
| Normalized private preview | 272 MiB after JSON encoding; highly escaped input may reach this additional cap |

Front matter accepts `source_namespace`, `source_id` (strings), `created_at`,
`updated_at` (RFC3339 strings with offsets), `type`, note status booleans,
`metadata` and `sort_order`. Native files declare `format: blinko-markdown-v1`.
Unknown keys are retained in `metadata.front_matter` and the existing metadata
under `metadata.original`, with a preview warning. Duplicate keys, YAML aliases,
anchors and tags reject. Native output uses JSON mapping syntax, a YAML subset.

Generated Markdown and ZIP must obey the same reader limits before success.
Metadata outside the supported front matter byte/token/depth limits, a native
manifest over 16 MiB, or more than 5000 entries including manifest fails export
before publication; choose JSON or reduce the selected data where appropriate.

External ZIPs may contain `.md` files with ordinary relative attachment links.
Links may traverse their note's directory within the archive root; archive entry
names containing `..` reject. URI-encode literal `%`, `#`, spaces and Unicode in
link destinations once; keep ZIP names literal. URI query/fragment suffixes such
as `manual.pdf#page=3`, `vector.svg#icon`, `clip.mp4#t=10,20` and
`manual.pdf?view=fit#page=3` retain their meaning through import/export and
participate in source conflict detection. Encoded `%23`/`%3F` remain literal
filename bytes; only actual `?`/`#` delimit suffixes. Attachment lookup uses only
the resource path. No server credentials or share grants are added to links.
Both source and rewritten catalog-link bodies must fit the 1 MiB note limit;
link expansion that exceeds it fails before attachment upload/note commit and
pending reservations follow normal failure cleanup. Reference-style links/images are
supported; ordinary missing package links fail. Links to other Markdown notes
are currently unsupported dependencies and reject. Raw HTML resource attributes
(for example `<img src=...>` or `<a href=...>`) are unsupported in portable ZIPs
and fail explicitly on import/export; use Markdown links/images instead. Markdown
code examples and HTML comments are not resources. Entry names must be UTF-8;
symlinks, encrypted/duplicate/ambiguous paths, multidisk, ZIP64 and self-extracting
layouts reject. Supported content compression is stored or deflate.

Native ZIPs contain `manifest.json` with `format: blinko-markdown-v1`, `version:1`,
`notes` and `assets`. Notes record a safe `.md` path, original portable note and
original-to-asset destination map. Assets record path, original name/media type,
size and SHA256. Markdown fields/body must match the manifest and every declared
asset must verify before any import effects. To edit a native package, update its
manifest and note files coherently; ordinary external ZIPs need no manifest.

Native transports: raw `POST /api/v2/transfers/preflight?format=json|markdown|zip`
with optional filename; `POST /api/v2/transfers/{preview_id}/import` confirms the
30-minute owner-scoped preview once; `POST /api/v2/transfers/export` accepts
`{format,note_ids?}`. Markdown requires exactly one ID. Existing operation status,
cancel, private report and download endpoints continue to apply. JSON's retained
`/api/v2/operations/export` endpoint remains v1. OpenAPI and both TypeScript clients
expose the new native formats; no tRPC fallback is involved.

Keep the private operation volume through Worker restarts/retries. Expired unused
sources and terminal-operation source ZIPs are removed lazily on later preflights;
retirement processes at most 100 locked eligible records per preflight and keeps
active lease references. Failed file deletions retain their reference and persist
an attempt timestamp, rotating behind later eligible sources on future preflights.
Previews use at most 50 slots, reserving capacity for terminal-operation sources
so failures in either queue cannot starve the other. Retired terminal descriptors
are marked persistently so later batches advance.
There is no new background source-file retention scheduler. A process crash after
staging but before preview registration can leave an unreferenced private source
file. For offline recovery, stop API/Workers, back up the private operations volume
and reconcile source files against retained preview/operation descriptors before
removing only unreferenced files. Never remove a retained active source. Committed attachments
are new catalog/object paths in the operation's pinned storage configuration and
never reuse foreign owner IDs or overwrite existing bucket keys.
