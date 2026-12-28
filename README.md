# lingcode-fnos

把蚂蚁 inclusionAI 的终端编码 Agent **Ling-Harness（`lingcode`）** 封装为**飞牛 fnOS 原生桌面应用（`.fpk`，非 Docker）**：桌面点图标经飞牛统一网关进入轻量网页聊天，后端与 Ling 子进程均以宿主机 `root` 运行。

> 不改 Ling 上游源码：只通过官方 RPC（`lingcode --mode rpc`）+ `-e` 显式加载全局权限扩展 + 启动参数/环境变量集成；升级 Ling 只需替换 `runtime/lingcode/` 官方目录。

## 功能要点

- **权限四档**：`off` 关闭模式（**出厂默认**，零弹窗零拦截）/ `auto` 自动（仅规则命中审批）/ `smart` 智能 / `strict` 严格；后端不重启即可切换。
- **审批桥**：扩展 `ctx.ui.select` → RPC `extension_ui_request` → 后端 pending 表 + WebSocket 审批卡片 + 60s 超时 fail-close；无在线前端 / 切回 `off` 立即 `cancelled:true`。
- **会话**：流式回复、工具调用折叠卡、关闭页面任务不中断、重连 `get_messages` 重建历史、空闲回收、服务重启后 `--session <file>` 续聊。
- **运维**：cgroup v2 内存/CPU 限额（默认 3 GiB / 2 核；在设置中修改后**立即写入所有运行中会话的 cgroup 并实时生效**，无需重启或等待下一条消息；新会话同样生效）、回合结束 `chown -R --from=root:root cczhao12:Users <cwd>`（带路径防呆）、`audit.log` 审计（20 MiB 轮转、自动脱敏 Key）。
- **服务商与模型**：不内置任何预留/占位服务商预设。每个服务商统一配置**一个 API 地址 + 一个 API Key**，其下可添加多个模型（各自独立保存模型 ID、上下文窗口、最大输出）；同一模型只能对应一个链接和一个 API，重复链接或重复模型会被拒绝。切换模型后新的请求按所选模型及所属服务商配置启动/重建 Ling 子进程，并在 Ling 侧一次性注册该服务商下全部模型。旧版扁平 `models[]` / 单模型 `config.json` 与 `secrets/models/*.key`、`secrets/api_key` 自动迁移到 `providers[]` 与 `secrets/providers/<id>.key`（0600，目录 0700）。API Key 不会出现在命令行、日志、审计或前端响应中。
- **多格式附件**：任务输入框统一通过「添加附件」（点击选择 / `Ctrl+V` 粘贴 / 拖入页面）添加文件，覆盖文档（pdf/doc/docx/odt/rtf/epub）、表格（xls/xlsx/ods/csv/tsv）、演示文稿（ppt/pptx/odp）、文本与代码（txt/md/json/yaml/xml/html/css/js/ts/py/go/rs/c/cpp/java/sh/sql/Makefile 等）、常见图片（png/jpg/webp/gif/bmp/svg/avif/heic 等）、音频（mp3/wav/flac/aac/ogg/m4a/opus 等）、视频（mp4/mov/webm/mkv/avi 等）、压缩包（zip/tar/gz/7z/rar/zst 等）以及未知类型文件（归类为「文件」）。单个文件上限 50 MB，单条消息最多 8 个文件（每会话上限 200 个 / 500 MB）。选择后立即上传并显示状态（上传中百分比 / 已就绪 / 失败可重试 / 可移除）；发送时后端校验附件归属与路径并生成 `[附件清单]` 清单块追加到用户消息，告知 Ling 各文件的服务器绝对路径供工具读取处理，UI 解析清单渲染为附件卡片（名称、类别、大小、下载、文本/代码可在线预览；不可预览格式明确标注「不可预览」并提示将作为文件附件提交给模型）。文件保存于 `var/uploads/<session>/<id>__<name>`（文件与元数据 0600、目录 0700），通过 `/api/sessions/<sid>/attachments` 上传、`/api/sessions/<sid>/attachments/<aid>` 下载/删除，下载统一 `application/octet-stream` + `nosniff` + `attachment`；会话删除时自动清理。拒绝可执行程序扩展名（exe/dll/msi/so/dylib 等）与伪装成普通文件的 PE/ELF/Mach-O 魔数内容、空文件与非法 Base64；文件名清洗防路径穿越。
- **图片附件（保留）**：图片仍走原内联视觉链路——`Ctrl+V` 粘贴图片、拖入或通过附件按钮选择图片后显示缩略图（最多 4 张），PNG/JPEG/WebP/GIF 且约 5MB 以内直接提交；超过约 5MB 或 BMP/AVIF/SVG 等由浏览器自动降采样压缩为 PNG/JPEG 后作为 Ling prompt 的 `images` 提交，并在对话中展示图片缩略图（HEIC 等浏览器不可解码格式转入文件附件）。
- **任务输入**：任务对话框支持图片附件、`Enter` 发送、`Shift+Enter` 换行、运行中 `steer` 插话或 `followUp` 排队。
- **数据安全网（v0.1.1 / schema v2）**：数据目录写入 `schema.json` 记录数据结构版本与升级历史；启动时若发现旧版本/旧 schema，先在 `backups/snapshots/` 自动创建**升级前快照**（配置、服务商 Key、规则、权限模式、会话列表与会话历史）再执行幂等迁移，迁移后校验失败或需要回退时可一键回滚。设置 →「备份与恢复」支持手动快照（保留最近 12 个）、回滚（回滚前自动保存当前状态）、删除、导出/导入标准 `.tar` 备份（可选是否包含 API Key；不含 Key 的备份导入时不覆盖现有 Key；导入前自动快照；校验失败不改动任何数据）。另有离线 CLI：`lingcode-fnos-server --var <数据目录> --snapshot "<名称>"` / `--restore <快照ID>`。
- **安全边界**：正式模式只监听 `${TRIM_APPDEST}/app.sock`（权限 0666 供网关连接）；所有请求必须带 `X-Trim-Userid` 且 `X-Trim-Isadmin: true`（仅管理员）；WebSocket 校验同源 `Origin`。

## 仓库结构

```text
lingcode-fnos/
├── .cargo/config.toml                 # musl rust-lld + rsproxy 镜像
├── .github/workflows/build-fpk.yml    # workflow_dispatch / push main 自动出包（仅 artifact）
├── Cargo.toml / Cargo.lock            # Rust 后端（纯 Rust 依赖）
├── src/
│   ├── main.rs                        # AppState / 初始化 / 信号与优雅退出
│   ├── config.rs                      # 配置、密钥、规则、路径防呆、会话文件解析 + 单测
│   ├── session.rs                     # Ling 子进程、RPC 解析、审批桥、chown、空闲回收
│   ├── routes.rs                      # REST、WebSocket、静态托管、鉴权/Origin 中间件
│   ├── cgroup.rs                      # cgroup v2 限额
│   ├── backup.rs                      # schema 版本/迁移框架、快照、tar 备份导出导入
│   └── audit.rs                       # 审计日志与脱敏
├── extensions/permission-gate/index.ts # Ling 扩展：注册 fnos-custom provider + 权限门
├── web/                               # Vue 3 + Vite + TypeScript + markdown-it
├── packaging/                         # fpk 骨架：manifest、cmd/、config/、wizard/、app/ui/、图标
├── scripts/build-fpk.sh               # 组装 + fnpack 封包（本地与 Actions 共用）
└── README.md
```

## 运行时数据（全部位于 `var/` = `/vol1/@appdata/lingcode-fnos`，升级不丢）

| 路径 | 内容 |
|---|---|
| `config.json` | `providers[]` 服务商列表：每项 `id/name/base_url/models[]`，`models[]` 每项 `id/name/model/context_window/max_tokens`；`active_provider_id`、`active_model_id`；旧版顶层模型字段（`provider_preset/base_url/model/context_window/max_tokens`）作为当前模型镜像保留；工作目录、chown 目标、cgroup 限额、审批超时、空闲回收 |
| `secrets/providers/<id>.key` | 每个服务商统一的 API Key（目录 0700、文件 0600）；旧版 `secrets/models/<model>.key` / `secrets/api_key` 仅在首次迁移时读取并写入服务商 Key，之后清空 Key 不会被旧文件回填 |
| `uploads/<session-id>/` | 多格式附件文件 `<aid>__<safe-name>` 与 `<aid>.meta.json`（目录 0700、文件 0600）；随会话删除自动清理 |
| `permission-mode` | 单行 `off/auto/smart/strict`，缺失时创建为 `off` |
| `rules.json` | 规则与白名单（默认 6 条精简内置规则：`rm -rf`、写系统路径、`.ssh`、下载管道执行、改系统目录权限、磁盘破坏操作） |
| `sessions.json`、`sessions/` | 会话元数据；Ling 原生 session JSONL（`<ISO时间>_<uuid>.jsonl`） |
| `ling-home/`、`ling-agent/` | 隔离的 `HOME` 与 `LINGCODE_CODING_AGENT_DIR`（不污染 `/root/.lingcode`） |
| `schema.json` | 数据结构版本（当前 `schema_version: 2`）、应用版本与升级/回滚/导入历史（0600） |
| `backups/snapshots/<id>/` | 快照：`meta.json` + `data/`（配置、规则、权限模式、会话元数据与会话历史、`secrets/`，目录 0700 / 文件 0600；最多保留 12 个，自动清理最旧） |
| `logs/audit.log`、`logs/app.log`、`logs/ling-*.log` | 审计 / 后端 / Ling stderr |

## 本机 Windows 纯交叉编译（无 WSL/Docker/MinGW）

```powershell
$env:RUSTUP_HOME = "D:\agent\devenv\tools\rustup"
$env:CARGO_HOME  = "D:\agent\devenv\tools\cargo"
$env:PATH        = "D:\agent\devenv\tools\cargo\bin;D:\agent\devenv\tools\node;" + $env:PATH

rustup target add x86_64-unknown-linux-musl

cd D:\agent\build\lingcode-fnos
cargo tree --target x86_64-unknown-linux-musl   # 确认无 cc / openssl-sys / ring / aws-lc-sys / libsqlite3-sys
cargo build --release --target x86_64-unknown-linux-musl
# 产物：target\x86_64-unknown-linux-musl\release\lingcode-fnos-server（static-pie 纯静态）

# 前端
cd web
npm install        # 或 npm ci
npm run build      # 输出 web/dist（index.html 保留 "__BASE_PATH__" 占位符）

# 单元测试（Windows 无 MSVC 链接器时不要直接 cargo test）：
cargo test --target x86_64-unknown-linux-musl --no-run
# 测试可执行文件位于 target\x86_64-unknown-linux-musl\debug\build\...\out\，scp 到 NAS 直接运行
```

## 在 NAS 上 dev 裸跑（开发联调）

```bash
# 目录：/tmp/ling-dev/{bin,www,runtime/lingcode,extensions/permission-gate,var}
# 需准备：官方 lingcode/ 完整目录放到 runtime/lingcode；前端 dist 放到 www
/tmp/ling-dev/bin/lingcode-fnos-server --dev --tcp 127.0.0.1:18099 \
  --dest /tmp/ling-dev --var /tmp/ling-dev/var --www /tmp/ling-dev/www --base-path ""
# 通过设置接口 PUT /api/config 写入 base_url / model / workspace_root 与 api_key（旧版单模型写法仍兼容）
# 新版多模型：/api/models 增删改、/api/models/<id>/activate 切换、/api/config/test 传 profile_id 测试指定模型
```

### 服务商-模型配置与旧版兼容

- `GET /api/config` 返回 `config`（含 `providers[]`、`active_provider_id`、`active_model_id` 与旧版镜像字段）、顶层 `providers[]`/`models[]`（扁平视图）、`active_provider`、`active_model`、`has_api_key`；Key 只以 `has_api_key` 布尔值返回，绝不返回明文。
- 服务商/模型接口：
  - `GET/POST /api/providers`、`GET/PUT/PATCH/DELETE /api/providers/<id>`：服务商级 `name/base_url/api_key/clear_api_key`；同一归一化 `base_url` 只允许一个服务商。
  - `POST /api/providers/<id>/models`、`PUT/PATCH/DELETE /api/providers/<id>/models/<mid>`：模型级 `name/model/context_window/max_tokens`；模型链接与 Key 复用所属服务商，模型级不再保存重复链接/Key。
  - `POST/PUT /api/providers/<id>/models/<mid>/activate`：在服务商下切换当前模型（同时更新 `active_provider_id` 与 `active_model_id`）。
- 旧版兼容：`GET/POST /api/models`、`PUT/PATCH/DELETE /api/models/<id>`、`POST /api/models/<id>/activate` 仍然可用，按 `base_url` 自动归并到已有服务商（不会产生重复服务商项）；`PUT /api/config` 的旧模型字段更新当前模型，`{ "models":[...], "active_model_id":"..." }` 按 `base_url` 分组重建服务商；`api_key` 写入当前服务商。
- `POST /api/config/test` 支持 `profile_id`（模型配置 id，也接受服务商 id 取首个/当前模型）与 `provider_id`；不传时测试当前模型。
- 迁移：启动时读取旧版扁平 `models[]`（或更早的单模型字段），按归一化 `base_url` 分组为 `providers[]`，保留模型配置 ID 与当前选择；旧 Key 按当前模型优先复制为 `secrets/providers/<id>.key`，旧文件保留作回滚备份。重复 `base_url` 服务商与重复 API 模型会被合并/去重。
- 校验：服务商/模型配置 ID 限 `[A-Za-z0-9_-]{1,64}` 且唯一；`base_url` 必须 http(s)、无空白、忽略末尾 `/` 后不可重复；实际模型 ID 全局唯一（同一模型只能对应一个链接和一个 API）；`context_window` 4096~2000000；`max_tokens` 256~131072；最多 32 个服务商 / 64 个模型；每个服务商至少保留一个模型。
- 全新安装不预置任何占位服务商或默认模型，需在设置中添加真实服务商与模型。

### 数据安全网（schema / 快照 / 备份，v0.1.1）

- 启动流程：`backup::prepare_data_dir` 读取 `var/schema.json`；首次安装直接写入当前 `schema_version: 2`；0.1.0 及更早的数据目录（无 `schema.json`）会先自动创建 `pre-upgrade` 快照，再按版本顺序执行幂等迁移（v0→v1 旧配置迁移为 `providers[]`，v1→v2 归一化 config/rules/sessions），最后更新 `schema.json` 历史；同版本重启不会重复快照或迁移；若数据目录 schema 高于当前支持版本则仅告警跳过迁移。
- 快照接口：
  - `GET /api/backups`：返回 `app_version`、`schema_version`、`data_schema_version`、`data_app_version`、`history`（最近 8 条升级/回滚/导入记录）与 `snapshots`（`id/kind/label/note/created_at/app_version/schema_version/files/total_bytes`）。`kind` 取值：`pre-upgrade`（升级前自动）、`manual`（手动/CLI）、`pre-restore`（回滚前自动）、`pre-import`（导入前自动）。
  - `POST /api/backups`：`{ "label": "可选", "note": "可选" }` 创建手动快照。
  - `POST /api/backups/<id>/restore`：先自动保存 `pre-restore` 快照，再停止运行中会话并按快照恢复配置/Key/规则/权限模式/会话列表/会话历史，随后重新加载内存状态（`config_epoch` 递增）；若恢复的是旧 schema 快照会自动重新迁移到当前 schema。
  - `DELETE /api/backups/<id>`：删除快照。
- 备份接口：
  - `GET /api/backups/export[?secrets=1]`：下载标准 USTAR `.tar`（`Content-Type: application/x-tar`、`Content-Disposition: attachment`、`nosniff` + `no-store`）。默认**不含 API Key**；`secrets=1` 时包含 `secrets/providers/<id>.key` 等密钥文件，文件名带 `-with-secrets`。归档含 `manifest.json`（`format=lingcode-fnos-backup`、`format_version=1`、`app_version`、`schema_version`、`includes_secrets`、`includes_sessions`、文件清单）以及 `config.json`、`rules.json`、`permission-mode`、`sessions.json`、`sessions/*.jsonl`。
  - `POST /api/backups/import`：请求体为 `.tar` 原始字节（上限 128 MiB）。先完整校验（tar 校验和、路径白名单、拒绝软/硬链接与 `..`/绝对路径、拒绝高于当前版本的 schema、`config.json`/`rules.json`/`permission-mode`/`sessions.json` 内容校验；`secrets/` 与 `includes_secrets:true` 必须一致），校验失败返回 400 且不改动任何数据；通过后自动创建 `pre-import` 快照，再替换配置/规则/权限模式/会话列表与会话历史（备份含 Key 时替换 `secrets/`，不含 Key 时保留现有 Key），最后重新加载状态。
- 离线 CLI（不启动服务，适合升级脚本与故障恢复）：
  - `lingcode-fnos-server --var <数据目录> --snapshot "<名称>"`：创建手动快照并打印快照 ID。
  - `lingcode-fnos-server --var <数据目录> --restore <快照ID>`：离线回滚（先自动保存回滚前快照）；服务运行中执行后需重启服务。
  - 升级脚本 `packaging/cmd/upgrade_init` 会在停止旧进程前调用 `--snapshot`（旧版本二进制不支持时自动忽略）。
- 审计：快照创建/删除、回滚、导出（含是否含密钥标记）、导入均写入 `logs/audit.log`（`event: backup_snapshot|backup_delete|backup_restore|backup_export|backup_import` 等），不记录密钥明文。

`--dev` 仅允许配合 `--tcp 127.0.0.1:<port>`，跳过 `X-Trim-*` 与 Origin 校验用于本地联调；正式运行不带 `--dev/--tcp`，只监听 Unix Socket。

## 打 fpk

### 方式 A：GitHub Actions（推荐，之后升级 Ling 只需点按钮）

仓库 `cczhao12/lingcode-fnos` → **Actions → build-fpk → Run workflow**，`ling_version` 留 `latest` 或填具体 tag（如 `v1.0.0`）。工作流会：解析版本 → 下载官方 `lingcode-linux-x64.tar.gz` 并 `SHA256SUMS` 校验 → 构建前端 → 交叉编译后端并跑单测 → 下载官方 `fnpack 1.3.3` → `scripts/build-fpk.sh` 出包 → 上传 artifact `lingcode-fnos-fpk-ling<版本>-<run>`（**只上传 artifact，不创建 Release**）。

### 方式 B：本地/NAS 封包

1. 下载并校验官方 Ling 包（SHA256 `c6f7bc02aa373cf9be4a5daf4aa0512364f4f8c89b887a7f430b9bee967ee402`，v1.0.0），解压得到完整 `lingcode/` 目录。
2. 在装有 Linux 版 `fnpack` 的环境（如 NAS，`/usr/local/bin/fnpack`）执行：

```bash
bash scripts/build-fpk.sh \
  --binary target/x86_64-unknown-linux-musl/release/lingcode-fnos-server \
  --ling-dir <解压出的 lingcode 目录> \
  --web-dir web/dist \
  --fnpack /usr/local/bin/fnpack
# 输出：dist/lingcode-fnos_0.1.1_x86.fpk 与 dist/SHA256SUMS.txt
```

3. 在 fnOS 应用中心网页手动选择 `.fpk` 安装（未签名，`--nosign`，供本地/测试安装）。

### 首次使用

1. 打开桌面「LingCode 编程助手」图标 → ⚙ 设置 → 「模型」分区：先点击「添加服务商」填写服务商名称（可选）、API 地址、API Key 和首个模型；保存后在服务商下继续「添加模型」并调整上下文/最大输出。每个服务商仅维护一个链接与一个 Key，模型列表支持「设为当前 / 编辑 / 保存并测试 / 删除」。顶栏模型胶囊按服务商分组快速切换当前模型。
2. 任务输入框点击回形针按钮选择文件、`Ctrl+V` 粘贴（图片或文件，任意焦点）或拖入；可混合添加图片与文档、表格、演示、文本/代码、音视频、压缩包等，上传完成即可发送；发送后消息内显示附件卡片（文本/代码可预览，其余可下载并标注「不可预览」），图片继续显示缩略图。
3. 默认权限为「关闭模式」；需要审批时在顶栏切到 自动 / 智能 / 严格。
4. 高级规则在设置弹窗「高级规则」分区，仅自动/智能/严格模式生效。

## 默认运行参数（与模型配置无关）

- 默认工作目录：`/vol1/1000/lingcode-workspaces`（首次启动自动创建并属主归一为 `cczhao12:Users`）
- chown 目标：`cczhao12:Users`
- 服务商/模型：**无内置占位或默认项**；升级时由旧 `config.json` 自动迁移，全新安装为空状态等待添加
- 资源限额：内存 3 GiB、CPU 200%（`memory.max=3221225472`、`cpu.max=200000 100000`）；设置中保存新的内存/CPU 限额后，后端会把新值直接写入所有运行中会话的 `memory.max` / `cpu.max` 并更新 `cgroup_status`，同时持久化到 `config.json` 供新会话使用
- 审批超时：60 秒；空闲回收：30 分钟
- 包内 `cmd/main` 以 `config/privilege` 的 `run-as: root` 启动；`status` 运行中退出码 0、未运行 3。

## 仓库红线

- 不修改 Ling-Harness 源码、不 fork；只打包官方 release 并校验 SHA256。
- 不把默认权限改成非 OFF，不做决策模型模式、多用户、IM、RAG、插件市场。
- API Key 只走环境变量传给 Ling 子进程；日志/审计/前端/git 不出现明文 Key。
- 只向 `cczhao12/lingcode-fnos` 推送代码与 workflow；不打 tag、不创建 GitHub Release。
