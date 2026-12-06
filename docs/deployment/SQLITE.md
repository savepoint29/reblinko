# 部署：内嵌数据库（SQLite）

本文描述用 SQLite 运行 native 运行时的方式、功能边界，以及备份与跨引擎快照迁移流程。

## 何时适用

单进程、单主机、单写者的部署：本机自用、小团队、边缘设备。SQLite 是嵌入式引擎，
没有并发写扩展性，也不适合多副本横向扩展——那类部署请用 PostgreSQL。

## 启动

```bash
export BLINKO_DATABASE_URL=sqlite:/var/lib/blinko/blinko.db
export BLINKO_BIND=127.0.0.1:8080
export BLINKO_STORAGE_ROOT=/var/lib/blinko/files
./blinko-native
```

判定方式是 URL scheme：`sqlite:` 或 `file:` 走内嵌路径，其余一律交给 PostgreSQL 连接器。
已有 PostgreSQL 部署的行为不受影响。

`blinko-native migrate` 对内嵌引擎同样有效：它会创建文件并应用全部迁移，输出
`Migrations applied; sqlite schema at version N`。

## 启动日志说明了什么

内嵌引擎启动时会打印两类警告，**它们是功能边界声明，不是噪声**：

```
WARN storage profiles are not implemented for this backend; using local storage
WARN only embedded job handlers are registered on this backend
     kinds=["attachment.object_cleanup", "attachment.object_delete",
            "backup.create", "embedding.rebuild", "embedding.upsert",
            "export.notes", "import.notes", "organization.generate",
            "scheduled.archive", "webhook.delivery"]
     unavailable="resource transfers, direct upload cleanup, zip import/export"
WARN PostgreSQL-only routes are not mounted on this backend
     unavailable="storage configuration, direct upload, resource transfers"
```

看到这些警告不等于部署坏了，但**不能据此认为功能齐全**。未挂载的路由返回 404；
需要连接池的内联接口返回 503 并说明原因：

```json
{"error":"<capability> is unavailable: <why this backend cannot answer>"}
```

## 可用与不可用

| 能力 | SQLite |
|---|---|
| 初始化管理员、登录、登出 | 可用 |
| 笔记增删改查、搜索（含中文） | 可用 |
| 附件写入本地存储 | 可用 |
| 附件对象清理（`attachment.object_delete` / `attachment.object_cleanup`） | 可用；删笔记或附件时与 `delete_pending` 同事务入队，内嵌 worker 删除本地对象后再删行 |
| 会话与 AI 目录（catalog / provider 配置） | 可用 |
| 后台任务队列与 worker | 可用（只注册内嵌实现的处理器） |
| 调度器与 `scheduled.archive` | 可用；`scheduler` / `all` 模式运行，单进程即单写者。`/api/v2/schedules` 已挂载，保存的计划下一拍就会被领取 |
| 组织整理、job 状态、引导/配置 | 可用 |
| Webhook 配置与投递 | 可用；配置与 outbox 在 SQLite 中，`webhook.delivery` 由内嵌 worker 领取并结算 |
| 向量索引作业（`embedding.upsert` / `embedding.rebuild`） | 可用；由内嵌 worker 领取。**没有注册处理器时作业会静默堆积到最大重试次数**，因此启动日志的 `kinds` 列表是可核对的能力声明，不是装饰 |
| agent（会话、运行、工具目录） | 可用；**Agent 内联的远程 MCP 工具目录仍不可用**（`ai_agent_tool_catalog` 快照是 PostgreSQL-only），运行中遇到远程工具会以 `remote_tools_unavailable` 失败 |
| RAG 管理（配置/状态/重建/检索/回答） | 可用；`/api/v2/rag/*` 全部挂载。配置变更会新建 generation，`active_generation` 直到重建完成才切换 |
| MCP 客户端（服务器增删改、发现、直连调用、审计） | 可用；`/api/v2/mcp-client/*` 全部挂载。legacy `mcpServers` 导入在 SQLite 上返回"无可导入"（该表属于 Node 版） |
| 存储 profile / 直传 / 资源迁移 | **不可用**，路由未挂载 |
| 备份（HTTP 接口 + 下载） | 可用；`POST /api/v2/operations/backup`（superadmin）入队，内嵌 worker 执行 `VACUUM INTO` 并把数据库文件作为产物发布，`GET /api/v2/operations/{id}/download` 取回 |
| 笔记导入 / 导出（JSON） | 可用；`blinko-notes-v1` 与 `v2` 双向，走与 PostgreSQL 相同的 preflight → submit → worker 流程，幂等与冲突判定共用同一份领域代码 |
| 导入 / 导出 ZIP（含附件字节） | **不可用**，返回 503 并说明缺哪一层（存储 profile）；绝不产出"成功但空"的产物 |
| 单笔记 Markdown 导出 | 可用 |
| 恢复 | 运维流程，不是接口 |

`/api/v2/maintenance` 在 SQLite 上返回维护窗口是否被备份占用。该窗口只串行化两次并发
备份，**不阻塞笔记写入**：`VACUUM INTO` 读取的是一致快照，不需要停写。PostgreSQL 用同一
张表在 `pg_dump` 期间拒绝写入，两者的语义差别是刻意的，不要据此认为 SQLite 侧也有写保护。

各模式严格隔离，与 PostgreSQL 一致：`server` 只提供 HTTP，`worker` 只排空队列，
`scheduler` 只跑调度，`all` 三者一起。部署时通常用 `all`；若拆开跑，必须分别启动
`server` 和 `worker`，否则入队的任务不会被执行。

迁移策略同样一致：默认启动时应用迁移；`BLINKO_MIGRATE=skip` 时只校验、不修改，
空库或版本落后会直接拒绝启动并提示先运行 `blinko-native migrate`。

## 导入与导出

JSON 是两种引擎之间唯一可互换的格式，因此它的字段名、时间戳形状与幂等语义都**复用
PostgreSQL 的实现**（`operations::transfer::normalized`、`bounded_export_json`、
`domain::operations::source_disposition`），而不是各写一份。SQLite 侧只替换存储：JSON 与
UUID 存 `TEXT`，时间存 epoch 毫秒。

| 入口 | 行为 |
|---|---|
| `GET /api/v2/operations/{id}/download` | 取回导出文件或导入报告 |
| `POST /api/v2/transfers/export` | `{"format":"json","note_ids":[...]}`；带 `note_ids` 出 v2，全量默认 v1 |
| `POST /api/v2/transfers/preflight?format=json` | 上传文档，返回 `new_count` / `duplicate_count` / `conflict_count`，30 分钟内可提交 |
| `POST /api/v2/transfers/{preview_id}/import` | 把预览变成真正的 `import.notes` 作业 |
| `POST /api/v2/operations/import` | 上传并直接提交，一步完成 |

**时间戳会丢微秒，这一点是显式告知的。** PostgreSQL 存微秒并导出
`...T12:34:56.123456Z`；SQLite 存毫秒，导出 `...T12:34:56.123000Z`。导入 PostgreSQL 导出
的文件时后三位会被截断，preflight 的 `warnings` 里会写明。为了让"导出再导入"不被误判为
冲突，每条来源同时记录两份摘要：`source_digest`（收到的是什么）与 `export_digest`（实际
存下的是什么）。只比对前者会让客户端与自己的导出文件冲突。

导入的语义与 PostgreSQL 一致，几条容易踩的：

- **按来源身份去重，不按内容**。同一 `(source_namespace, source_id)` 再次到达且摘要相同是
  duplicate，摘要不同是 conflict，**冲突不会覆盖已有笔记**。
- **每篇笔记一个事务**。导入一千条时第 900 条失败不会回滚前 899 条；`data_operation_items`
  就是断点，重试时跳过已完成的条目。
- **删除是墓碑**。删掉导入的笔记后来源记录仍保留，再次导入同一文件不会把它复活。
- **导出即登记来源**。v2 导出会把本实例的笔记写进 `portable_note_sources`，所以导入自己的
  导出结果是 duplicate 而不是副本。
- **导入不触发自动组织**。一千条笔记不会排出一千个 LLM 整理作业（对应 PostgreSQL 的
  `blinko.organization_suppress`）。

单次上限与 PostgreSQL 相同：8 MiB、1000 篇、正文 1 MiB。SQLite 的 `length()` 对 TEXT 返回
字符数而非字节数，因此体积统计一律 `length(CAST(x AS BLOB))`，否则 8 MiB 的限制对中文
实际会放宽到约 24 MiB。

索引与快照的两个后果需要知道：`portable_transfer_namespace`（本实例身份）与
`portable_note_sources`（来源登记）**不参与快照传输**，与 PostgreSQL 一致。所以把数据迁移
到新实例后，再导入旧文件会被当成新笔记——这是有意的，副本不该继承来源的身份。

## 备份

备份通过 `VACUUM INTO` 完成（`blinko_infra::sqlite::backup::backup_to`），有三个不可省的细节：

1. 先 `wal_checkpoint(TRUNCATE)`：WAL 模式下直接拷文件会漏掉仍在 `-wal` 里的已提交页。
2. 备份后**重新只读打开并跑 `PRAGMA integrity_check`**：命令成功只代表写了文件，不代表能打开。
3. 目标文件必须不存在：`VACUUM INTO` 不会覆盖，静默覆盖会毁掉更早的那份唯一副本。

内嵌引擎也提供 HTTP 入口（`POST /api/v2/operations/backup`，仅 superadmin）：作业由内嵌
worker 执行，产物写入 `BLINKO_OPERATIONS_ROOT`（默认 `<storage>-operations`），可从
`GET /api/v2/operations/{id}/download` 取回。产物**就是数据库文件本身**，不再包一层 ZIP：
用 `sqlite3` 直接打开即可，解压只是多一步。目录权限 0700、文件权限 0600——备份里包含
口令哈希与 `JWT_SECRET`，不要把它放进任何可被其他服务读取的路径。不跑 worker 时也可以用运维命令手工备份：

```bash
sqlite3 /var/lib/blinko/blinko.db "PRAGMA wal_checkpoint(TRUNCATE); VACUUM INTO '/var/backups/blinko-$(date +%F).db';"
```

备份产物必须与应用目录分开存放，否则恢复时会连同旧库一起被覆盖。

## 恢复（运维流程，不是接口）

SQLite 没有"在线恢复"：替换数据库文件要求**所有写者停止**，包括 HTTP 进程和 worker。
因此恢复是一个停机流程：

1. 停掉 `blinko-native` 进程。确认没有残留进程持有 `.db` / `-wal` / `-shm`。
2. 把当前数据库移走（不要直接覆盖，保留现场）：
   ```bash
   mv /var/lib/blinko/blinko.db /var/lib/blinko/blinko.db.before-restore
   rm -f /var/lib/blinko/blinko.db-wal /var/lib/blinko/blinko.db-shm
   ```
3. 把备份复制到目标路径，**同时保证没有 `-wal` 侧车文件**：
   ```bash
   cp /var/backups/blinko-2026-11-03.db /var/lib/blinko/blinko.db
   ```
4. 先验证再启动：
   ```bash
   sqlite3 /var/lib/blinko/blinko.db "PRAGMA integrity_check;"
   ```
   输出必须是单行 `ok`。
5. 启动服务，确认 `/readyz` 返回 `{"status":"ready","database":"ready"}`，并用一个已知账号登录。

为什么不做成接口：让一个请求在进程内替换正在被连接池持有的数据库文件，等于在
运行中拔掉自己的磁盘。任何"自动恢复"实现都要先关闭连接池并重启进程，那已经是运维动作。

## 已知限制

- **单写者**：SQLite 一次只有一个写事务。高并发写入请改用 PostgreSQL。
- **调度器与 PostgreSQL 有两处刻意差异**：过期任务的回收由 worker 按它实际支持的
  kind 完成（调度器不重复做），因此 `scheduler` 单独运行时不做回收，建议用 `all`；
  调度 tick 报告的 `expired_jobs_dead` 恒为 0，因为它确实没有做过这件事。
- **Agent 的远程 MCP 工具目录**（`ai_agent_tool_catalog` 快照与运行期重放）仍是
  PostgreSQL-only：MCP 客户端的配置、发现与直连调用在 SQLite 上可用，但 Agent 运行中
  不会带上远程工具。
- **没有存储 profile**：`BLINKO_STORAGE_PROFILES` 不生效，附件一律写本地目录。因此
  `resource transfer` 与 `direct upload cleanup` 两类任务不注册：前者的输入是 S3
  profile，后者对应的 direct upload 路由在本引擎根本没有挂载。
- **JWT 密钥存在库里**（`config` 表 `JWT_SECRET`）。备份文件因此包含签发密钥，
  按密钥对待；快照传输默认排除该表正是出于这个原因。
- **Windows 路径**：对象键中的非法字符（`?`、`:` 等）在本地存储写入前会被转义，
  Linux 上的磁盘布局不受影响。
