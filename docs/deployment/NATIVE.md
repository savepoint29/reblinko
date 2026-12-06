# Native Windows / Linux

> **验证状态**：Linux 上已用真实二进制跑通
> `scripts/test-platform-runtime.py --backend sqlite --embedded-web`（含内嵌前端
> 资源、重启后数据与令牌持久化、备份产物下载、导出→导入往返）。**Windows 未实测**：
> 打包脚本会在 Windows 上生成 `.exe`，但 MSVC 构建、Unicode 路径、杀软行为与浏览器
> 拉起都没有在本仓库中被验证过，不要把 Linux 的结果当成 Windows 的验收。

Build on the target OS with the pinned Rust toolchain, Python 3, Node/npm and
native C build tools installed (MSVC Build Tools on Windows). From the source root:

```sh
python scripts/package-native.py --output /tmp/blinko-linux
```

On Windows, use a fresh path such as `C:\temp\blinko-windows` instead. The script
builds `web/dist` before enabling `embedded-web`, then creates a native `.tar.gz`
(Linux) or `.zip` (Windows), checksums and a build manifest. It does not
cross-compile, run acceptance, sign or publish. `--skip-npm-ci` uses dependencies
already installed from the lockfile. Linux builds require a compatible target
glibc/OpenSSL runtime; this is not a promise of a fully static executable.
Preserve corresponding source and third-party license notices when distributing
GPL-3.0 binaries; this local convenience bundle is not a complete release gate.

The application executable embeds the UI and serves it from `/` on the same port as
the API; there is no separate web server and no `BLINKO_WEB_DIR` to set. It runs from
an empty working directory, so choose persistent writable locations explicitly:

```sh
mkdir -p "$HOME/blinko-data"
export BLINKO_BIND="127.0.0.1:3000"
export BLINKO_DATABASE_URL="sqlite:$HOME/blinko-data/blinko.sqlite"
export BLINKO_STORAGE_ROOT="$HOME/blinko-data/files"
export BLINKO_OPERATIONS_ROOT="$HOME/blinko-data/operations"
./blinko-native all
```

PowerShell equivalent:

```powershell
New-Item -ItemType Directory -Force "$HOME\blinko-data" | Out-Null
$env:BLINKO_BIND = "127.0.0.1:3000"
$env:BLINKO_DATABASE_URL = "sqlite:$HOME/blinko-data/blinko.sqlite"
$env:BLINKO_STORAGE_ROOT = "$HOME\blinko-data\files"
$env:BLINKO_OPERATIONS_ROOT = "$HOME\blinko-data\operations"
.\blinko-native.exe all
```

Open `http://localhost:3000` and initialize the administrator. Native browser-open
behavior and its opt-out are subject to the binary's `help`; packaging does not
add a background launcher. Keep the default loopback exposure at the firewall,
or set `BLINKO_BIND=127.0.0.1:3000` for a single-user local installation.
The process default binds `0.0.0.0:3000`; `PORT` and then explicit `BLINKO_BIND`
override it. Never expose setup to an untrusted network before initialization.

PostgreSQL remains available by setting `BLINKO_DATABASE_URL` to a PostgreSQL
connection URL. PostgreSQL physical backup/restore additionally needs compatible
`pg_dump`/`pg_restore` on PATH. SQLite is a single-host deployment: keep the database,
WAL/SHM files and attachments on persistent local storage, and use supported backup
commands rather than copying a live database file alone.

**One process per database file.** SQLite has one writer, so running `server` and
`worker` against the same file on two machines — or starting two `all` processes — is
not a supported configuration. Pick `all` (the usual choice) or split `server` and
`worker` on the *same host*; nothing else. A second host needs PostgreSQL.

`all` runs HTTP, worker and scheduler; `server` runs HTTP only. `worker` and
`scheduler` are separate resident modes. `background-once --max-jobs 20
--max-seconds 10` is bounded. `migrate` upgrades and exits; use it once before
`BLINKO_MIGRATE=skip` starts.

Run the lifecycle gate against the packaged executable:

```sh
python scripts/test-platform-runtime.py --backend sqlite --binary /tmp/blinko-linux/blinko-native --embedded-web
```

`--embedded-web` makes the gate fetch `/` and every JS/CSS asset it references from
the running process, which is what proves the UI is inside the binary rather than
read from disk. Without the flag the gate skips those checks and reports
`"embedded_web": false`, so a result is only evidence for the mode it ran in.

The PostgreSQL variant requires `TEST_DATABASE_URL` pointing to a disposable test
server and `psql` with CREATE/DROP DATABASE permissions. It creates and drops a
unique fixture database; it never uses the supplied database as the application DB.
