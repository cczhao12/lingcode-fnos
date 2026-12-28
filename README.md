# lingcode-fnos

把蚂蚁 inclusionAI 的终端编码 Agent **Ling-Harness（`lingcode`）** 封装为**飞牛 fnOS 原生桌面应用（`.fpk`，非 Docker）**：桌面点图标经飞牛统一网关进入轻量网页聊天，后端与 Ling 子进程均以宿主机 `root` 运行。

> 不改 Ling 上游源码：只通过官方 RPC（`lingcode --mode rpc`）+ `-e` 显式加载全局权限扩展 + 启动参数/环境变量集成；升级 Ling 只需替换 `runtime/lingcode/` 官方目录。

## 功能要点

- **权限四档**：`off` 关闭模式（**出厂默认**，零弹窗零拦截）/ `auto` 自动（仅规则命中审批）/ `smart` 智能 / `strict` 严格；后端不重启即可切换。
- **审批桥**：扩展 `ctx.ui.select` → RPC `extension_ui_request` → 后端 pending 表 + WebSocket 审批卡片 + 60s 超时 fail-close；无在线前端 / 切回 `off` 立即 `cancelled:true`。
- **会话**：流式回复、工具调用折叠卡、关闭页面任务不中断、重连 `get_messages` 重建历史、空闲回收、服务重启后 `--session <file>` 续聊。
- **运维**：cgroup v2 内存/CPU 限额（默认 3 GiB / 2 核）、回合结束 `chown -R --from=root:root cczhao12:Users <cwd>`（带路径防呆）、`audit.log` 审计（20 MiB 轮转、自动脱敏 Key）。
- **模型**：OpenAI 兼容自定义端点（预设 SCNet / 蚂蚁 MaaS / ModelScope / 自定义）。支持**多模型配置**：同一供应商下可添加多个模型，每个模型独立保存端点、模型 ID、上下文窗口、最大输出与 API Key；切换当前模型后，新的请求按该模型配置启动/重建 Ling 子进程。旧版单模型 `config.json` 与 `secrets/api_key` 自动迁移，旧字段继续作为当前模型镜像保留。API Key 仅存 `var/secrets/models/<id>.key`（0600，目录 0700）并以环境变量注入子进程，不出现在命令行、日志或前端回显中。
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
| `config.json` | `models[]` 多模型列表（每项 `id/name/provider_preset/base_url/model/context_window/max_tokens`）、`active_model_id`；旧版顶层模型字段（`provider_preset/base_url/model/context_window/max_tokens`）作为当前模型镜像保留；工作目录、chown 目标、cgroup 限额、审批超时、空闲回收 |
| `secrets/models/<id>.key` | 每个模型独立的 API Key（目录 0700、文件 0600）；旧版 `secrets/api_key` 启动时一次性迁移到 `secrets/models/default.key` 并保留原文件（`secrets/.legacy_key_migrated` 防止清空后回填） |
| `permission-mode` | 单行 `off/auto/smart/strict`，缺失时创建为 `off` |
| `rules.json` | 规则与白名单（默认 6 条精简内置规则：`rm -rf`、写系统路径、`.ssh`、下载管道执行、改系统目录权限、磁盘破坏操作） |
| `sessions.json`、`sessions/` | 会话元数据；Ling 原生 session JSONL（`<ISO时间>_<uuid>.jsonl`） |
| `ling-home/`、`ling-agent/` | 隔离的 `HOME` 与 `LINGCODE_CODING_AGENT_DIR`（不污染 `/root/.lingcode`） |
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

### 多模型配置与旧版兼容

- `GET /api/config` 返回 `config`（含 `models[]`、`active_model_id` 与旧版镜像字段）、顶层 `models[]`、`active_model`、`has_api_key`；模型对象只含 `has_api_key` 布尔值，绝不返回 Key 明文。
- `POST /api/models` 新增（可带 `activate:true`）；`PUT/PATCH /api/models/<id>` 仅更新该模型并保留未提供的字段；`DELETE /api/models/<id>` 删除模型及其独立 Key（至少保留一个模型）；`POST/PUT /api/models/<id>/activate` 切换当前模型。
- `PUT /api/config` 兼容旧客户端：`base_url/model/provider_preset/context_window/max_tokens` 仅更新当前模型，`api_key` 仅写入当前模型独立 Key；同时支持 `{ "models":[...], "active_model_id":"..." }`，每个模型项可带独立 `api_key`。
- `POST /api/config/test` 支持 `{ "profile_id": "<模型配置 id>" }` 测试指定模型（使用该模型自己的端点/模型/Key/参数）；不传时沿用当前模型（旧行为）。
- 迁移：旧的扁平 `config.json` 在启动时自动生成 `models:[{id:"default",...}]` 与 `active_model_id:"default"`；`secrets/api_key` 复制为 `secrets/models/default.key`；之后清空/删除该模型 Key 不会被旧文件回填。
- 校验：模型 ID 限 `[A-Za-z0-9_-]{1,64}` 且唯一；`base_url` 必须 http(s) 且无空白；`context_window` 4096~2000000；`max_tokens` 256~131072；最多 64 个模型。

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
# 输出：dist/lingcode-fnos_0.1.0_x86.fpk 与 dist/SHA256SUMS.txt
```

3. 在 fnOS 应用中心网页手动选择 `.fpk` 安装（未签名，`--nosign`，供本地/测试安装）。

### 首次使用

1. 打开桌面「LingCode 编程助手」图标 → ⚙ 设置 → 「模型」分区管理模型（左侧列表切换编辑/新增/删除，右侧独立配置端点、模型 ID、API Key、上下文/最大输出）→ **保存并测试**（后端用该模型自己的配置拉起临时 Ling 子进程跑一次短 prompt 验证）。顶栏模型胶囊可快速切换当前模型。
2. 默认权限为「关闭模式」；需要审批时在顶栏切到 自动 / 智能 / 严格。
3. 高级规则在设置抽屉底部折叠区，仅自动/智能/严格模式生效。

## 本机（部署侧）预设值

- 默认工作目录：`/vol1/1000/lingcode-workspaces`（首次启动自动创建并属主归一为 `cczhao12:Users`）
- chown 目标：`cczhao12:Users`
- 默认模型：SCNet `https://api.scnet.cn/api/llm/v1` / `SCNet-Max`
- 资源限额：内存 3 GiB、CPU 200%（`memory.max=3221225472`、`cpu.max=200000 100000`）
- 审批超时：60 秒；空闲回收：30 分钟
- 包内 `cmd/main` 以 `config/privilege` 的 `run-as: root` 启动；`status` 运行中退出码 0、未运行 3。

## 仓库红线

- 不修改 Ling-Harness 源码、不 fork；只打包官方 release 并校验 SHA256。
- 不把默认权限改成非 OFF，不做决策模型模式、多用户、IM、RAG、插件市场。
- API Key 只走环境变量传给 Ling 子进程；日志/审计/前端/git 不出现明文 Key。
- 只向 `cczhao12/lingcode-fnos` 推送代码与 workflow；不打 tag、不创建 GitHub Release。
