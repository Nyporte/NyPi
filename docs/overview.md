# NyPi 项目全景说明书

本文档基于当前仓库最新源码（12 个 Rust Crate，约 8.8 万行代码）编写，**只描述当前真实生效的系统全貌，不夹杂已淘汰的历史过渡方案**，用于一文看清整个项目的定位、结构、运行机制、存储设计与安全边界。

---

## 一、 项目定位与五条工程底线

**NyPi** 是一个用 Rust（2024 Edition，Tokio 异步运行时）从零编写、编译为**单一无外部运行时依赖二进制文件（`nypi`）**的个人常驻智能体框架（默认智能体名为 **Lucia**）。

上游参考项目 `../Pi`（TypeScript）解决的是“人在终端前敲一句命令、模型在当前目录改一次代码”的交互式编程问题；而 NyPi 要解决的是**构建一个 24/7 在线、跨多台设备、能长期推进复杂目标并替用户把关风险的个人幕僚长**。

整套代码围绕五条写死在机制里的底线展开（对应 [principles.md](principles.md)）：

1. **行动链绝不静默中断（B6）**：任何任务绝不允许悄无声息地停掉。每次运行必须以 `Done`、`Blocked`、`Failed`、`Continuing` 之一收尾；后台每项激活也必须给出明确处置结果。进程崩溃有看门狗（`Watchdog`）恢复，无人值守时的结果先进发件箱（`Outbox`）保底重试投递。
2. **说话、决策、执行三层分离（D84）**：前台 `Chat` 负责秒回对话与只读查询，绝不直接改东西；后台 `Principal` 用最强模型做规划、管状态、派任务与独立验收，绝不直接对用户说话；任务池中的 `Worker` 与专业代理（`Specialist`）负责动文件、跑命令与联网。对外始终表现为同一个连贯身份。
3. **监管独立于模型之外（A1 / R5）**：审计、敏感操作审批（`Inspector`）与受保护路径拦截（`Guard` + 操作系统内核沙盒）全部运行在宿主代码中。智能体无法修改自己的核心规则、审计日志、账本与密钥文件。
4. **机密可用但不可见（D76 / D77 / D87）**：环境变量文件进入私有表，绝不导出给子进程；业务密码与 Token 密封在机密库中，模型只能看到引用句柄（`cred://scope/name`），由宿主工具在请求发出时代填，且所有工具返回、平面日志与网页看板输出均经实时脱敏器（`LiveScrubber`）清洗。
5. **单中枢、多设备节点、薄界面（D66 / D79 / D80）**：全系统只有一个 `Hub` 持有对话、模型密钥与状态存储；每台电脑或手机只运行无模型代码的执行节点（`Node`）或交互界面（`Interface`），从根源避免多端状态冲突与密钥散落。

---

## 二、 仓库分层与各 Crate 职责表

仓库主体是 Rust 工作区，严格遵循**自左向右单向依赖**（左侧包绝不依赖右侧包）；看板页面 `crates/nypi-board-ui` 是独立的 React + TypeScript 前端（D107），只通过看板的 HTTP 接口与实时流通信。端侧执行包被完全隔离在模型与会话代码之外，确保可独立编译到移动端：

```mermaid
flowchart LR
    subgraph Proto["纯协议包 (仅依赖 serde)"]
        NP["nypi-node-proto"]
        HP["nypi-hub-proto"]
        BP["nypi-board-proto"]
    end

    subgraph Edge["端侧执行、组网与前端视图 (零模型/零会话依赖)"]
        NODE["nypi-node"]
        MESH["nypi-mesh (组网与状态复制)"]
        BUI["nypi-board-ui (React)"]
    end

    subgraph Stack["核心运行时栈 (严格自左向右依赖)"]
        VT["nypi-vault (不依赖任何 NyPi crate)"] --> CR["nypi-core"]
        AI["nypi-ai"] --> AG["nypi-agent"] --> CR
        CR --> HB["nypi-hub"] --> BD["nypi-board"] --> CLI["nypi-cli"]
        CR --> EV["nypi-eval"]
        EV --> CLI
    end

    NP --> NODE
    NODE --> CR
    NODE --> MESH
    VT --> MESH
    MESH --> HB
    HP --> HB
    HP --> CLI
    BP --> BD
    BP --> BUI
    BUI -. "build-board.sh 静态内嵌" .-> CLI
```

| Crate | 核心职责与包含内容 | 关键入口文件 |
| :--- | :--- | :--- |
| **nypi-ai** | 统一消息与流事件枚举、零厂商 SDK 的五大模型协议适配（Anthropic、OpenAI Chat、OpenAI Responses、Gemini、Bedrock SigV4 二进制流、测试用 `faux`）、Gemini（`gemini-embedding-2`）与 OpenAI 兼容端点的文本向量（D112，不在本机运行任何模型） | `crates/nypi-ai/src/lib.rs` |
| **nypi-agent** | 纯粹的多轮状态机：请求模型 → 并行/串行执行工具 → 处理前后钩子（`ToolHooks` / `TurnHooks`）→ 排空插话（`steering`）与追问（`follow_up`）队列 | `crates/nypi-agent/src/agent.rs` |
| **nypi-vault** | 持久化存储层，不依赖任何其他 NyPi crate、不调用模型（D126）：追加写 JSONL 增量折叠器 `Folded<S: LogFold>` 与进程内按文件共享的写锁、整文件原子写 `atomic.rs`、`SharedByKey`、记忆与金库共用的检索混合排序 `ranking.rs`、向量来源接口 `Embed` 与记忆的居中校准语句、情景记忆库、Markdown 金库与双向链接检索索引（`store.rs` 的 `VaultStore`）、资产台账 `AssetRegistry`、`ChaCha20-Poly1305` 机密库与 `LiveScrubber`；以及所有进程共用的底层（D130）：NyPi 主目录布局 `home.rs`（`Paths`、`real_path`、`lexical_path`）、`run/` 进程状态文件 `process_status.rs`（含 `process_alive`）与轮次锁 `round_lock.rs`，由 `nypi-core` 再导出 | `crates/nypi-vault/src/lib.rs` |
| **nypi-node-proto** / **nypi-node** | Hub 与设备节点之间的调用协议（`Call` / `Cancel` / `Output` / `Finished` / `Refused`）及单设备工具表、本地门禁、断网租约续传日志 `journal.rs` | `crates/nypi-node/src/link.rs` |
| **nypi-mesh** | 零模型的多设备组网与状态复制层（D130），只依赖 `nypi-vault` 与 `nypi-node`，不依赖 `nypi-ai`/`nypi-agent`/`nypi-core`：本机身份 `instance.rs`、双向 TLS 1.3 确认码准入与链路 `pairing.rs`、直连优先选路 `reach.rs`、直连地址与端口映射 `direct.rs`、局域网发现 `mdns.rs`、WebSocket 传输 `ws.rs`、中继 `relay.rs`、Hub 状态差量复制与热备提升 `state.rs` / `standby.rs`、属主专用套接字 `owner_socket.rs`；所需设置由 Hub 以 `MeshSettings` / `RelayConfig` 传入（`nypi_hub::mesh`），自身不读设置文件，也不带 HTTP 客户端库（D131：UPnP 走普通 TCP） | `crates/nypi-mesh/src/lib.rs` |
| **nypi-core** | 核心智能体引擎：`Chat` / `Principal`（`principal/`） / `TaskPool` 三平面、四层上下文组装 `briefing.rs`、证据核验 `evidence.rs`、长期项目 `campaign.rs`、跨端场所 `place.rs`、安全监管 `inspector/` / `sandbox.rs`、MCP 客户端、专家委派 `specialist.rs`、反思与画像 | `crates/nypi-core/src/lib.rs` |
| **nypi-hub-proto** / **nypi-hub** | 常驻中枢：全局唯一主对话 `PrimaryStream`、统一协议外壳 `shell/`（同一循环处理命令解析、响应、审批、提醒、草稿、加入应答与斜杠命令；`Planes` 之后为单 worker 的 `worker_only.rs` 或三平面的 `three_planes.rs`，`rpc.rs` 是它的 stdio，D123）、设备注册表 `nodes/`（注册表 `mod.rs`、单条节点链路 `link.rs`、经设备当前链路收发的调用/取消/询问/更新 `routing.rs`、ACP 会话与 Fabric 转发 `acp.rs`）、机器与浏览器接入的网络接线 `daemon/network.rs` 及交给 `nypi-mesh` 的设置 `mesh.rs`、统一渠道 `channels/`（Telegram 与入站 Webhook）、后台定时器与看门狗调度；`nypi-hub-proto` 定义 Hub 发出的全部类型化记录（D128），进程内按类型匹配、出站时只序列化一次，并以 `ExchangeTracker` 按 `trace_id` 跟踪每次请求直到结束（D136）；只被 `nypi-hub` 与 `nypi-cli` 直接使用 | `crates/nypi-hub/src/lib.rs` |
| **nypi-board** | Web 看板服务（D122 独立库、D127 随 Hub 同进程托管于独立 Tokio Runtime，无 Hub 时仍可独立运行只读/设置恢复模式）：HTTP 接口、实时流（SSE）、增量对话与轨迹推送（`LiveEvent::ChatTurns` / `Traces`）、用户操作；通过 `nypi_hub::board_host::HostedBoard` / `Voice` 直连主对话与公网浏览器，页面静态文件与 supervisor 存活探测由 `nypi-cli` 以 `Host` 注入 | `crates/nypi-board/src/lib.rs` |
| **nypi-board-proto** / **nypi-board-ui** | Web 看板的前后端通信结构（Rust，仅 serde）与 React + TypeScript 单页应用（Vite 构建，非 Cargo 包，D107；`src/api/generated.ts` 由 `cargo test -p nypi-board-proto` 从 Rust 类型生成并检查漂移，黄金样例 `contract/golden.json` 由 Rust、`tsc`/vitest 与 NyPi.app 的 Swift 检查共同校验，D123） | `crates/nypi-board-ui/src/main.tsx` |
| **nypi-eval** | 离线沙盒评测框架：内置本地故障注入 HTTP 服务器 `FaultServer`，客观检查磁盘与请求结果，支持单层 Worker 与 `--three-planes` 三层全链路评测 | `crates/nypi-eval/src/lib.rs` |
| **nypi-cli** | 最终生成单一 `nypi` 二进制文件：包含行终端、Ratatui 全屏 `--tui`、后台守护 `supervisor`（系统服务安装在 `supervisor/service_manager.rs`）及全部管理子命令（命令行定义 `cli.rs`、去向判定 `dispatch.rs`、Hub 管理命令 `admin.rs`，D136）；`nypi board` 运行 `nypi-board`，并通过 `build.rs` 内嵌页面文件交给它 | `crates/nypi-cli/src/main.rs` |

---

## 三、 运行进程与多设备网络拓扑

系统按职责拆成六个清晰的运行角色，无论是否安装后台常驻服务，内部走的都是同一套协议循环：

```mermaid
flowchart TB
    subgraph UserSide["交互入口 (Interfaces & Channels — 不持有模型与状态)"]
        TTY["终端 nypi / nypi -p / attach / send"]
        TUI["全屏终端 nypi --tui"]
        TG["Telegram 配对会话"]
        WH["外部入站 Webhook (文章/链接投喂)"]
        WEB["手机/电脑浏览器 (Board 页面)"]
    end

    subgraph Services["常驻守护与中继服务"]
        SUP["nypi supervisor (零 Token 保活与兜底巡检)"]
        RLY["nypi relay (入口后的 HTTP/WebSocket 中继, 位于 Cloudflare 或反向代理之后)"]
    end

    subgraph HubProc["核心中枢 nypi hub run (Hub — 唯一状态写入与决策中心)"]
        PS["唯一主对话 PrimaryStream<br/>Chat ⇄ Principal ⇄ TaskPool"]
        SCH["内置模块: Scheduler · Watchdog · Jobs"]
        NREG["设备节点注册表 Nodes & 单点角色门禁 remote.rs"]
        BRD["托管看板 nypi-board (独立 Tokio Runtime, 进程内 Desk/Voice/serve_public)"]
    end

    subgraph Devices["跨设备执行层 (Nodes — 各自拥有本地 Guard + Sandbox 否决权)"]
        LNODE["本机内置节点 Place::local"]
        RNODE["远端电脑/设备 nypi node run<br/>(Ed25519 + TLS 1.3 + 断网续传日志)"]
    end

    TTY & TUI -- "Unix Socket / TLS Link (附带 Focus)" --> PS
    TG --> PS
    WH -- "写入 00-inbox/ (非用户指令源)" --> PS
    WEB <-->|"局域网: Token Cookie + CSRF"| BRD
    WEB -->|"经入口: 浏览器会话 (六位码准入)"| RLY
    RLY -- "控制连接 (Hub 密钥签名) / 数据 WebSocket" --> NREG
    NREG -- "浏览器请求" --> BRD
    PS -. "单连接多路复用 BoardLink (实时步骤流)" .-> BRD
    BRD -- "审批 / 叫停 / 插话 / 发消息" --> PS
    SUP == "监控心跳与秒级拉起" ==> HubProc & BRD
    PS --> LNODE & NREG
    NREG <-->|"直连: TLS 1.3 (hub.listen 7681)"| RNODE
    RNODE <-->|"经中继: WebSocket 内的同一端到端 TLS 1.3"| RLY
```

### 关键拓扑机制

1. **全局唯一主对话（`PrimaryStream`）与环境焦点（`Focus`）**
   不再按文件夹切分孤立会话。无论你在哪个目录敲 `nypi`、在手机发 Telegram 还是在网页看板发消息，接入的都是同一个连续会话（`sessions/primary`）。每个客户端发消息时只附带当前的环境焦点 `Focus { device, folder }`（代表“用户此刻站在这台设备的这个目录里说话”）。哪怕没启动常驻的 `hub` 直接单次运行，`CLI` 也会在进程内启动同构的内存微型 `Hub`（`daemon::Local`），行为完全一致。
2. **跨设备调用路由（`Place`）与受控目录上下文**
   基础设备工具（`read`、`write`、`edit`、`bash`、`grep`、`find`、`ls`）均支持按次指定 `folder` 和可选的 `device`（特殊设备独占工具通过 `on_device` 调用）。每次调用先由 Hub 的 `Inspector` 按**目标设备的主目录与信任规则**做策略与审批检查，再发往目标设备的 `Node`，由该设备本地的 `Guard` 和内核沙盒做二次把关。远端受信任目录的 `AGENTS.md`、技能、原生专家及白名单运行参数自动同步生效，但远端配置绝不能关闭或削弱 Hub 的安全与审批规则。
3. **两种实例与经用户确认的加入（`nypi-mesh` 的 `instance.rs`、`pairing.rs`，D93）**
   每台机器要么是 Hub，要么是某个 Hub 的节点，由 `~/.nypi/instance.json` 记录（模式、名称、实例 ID、任期 `epoch`、信任的 Hub 公钥指纹、信任级别）；同一个 `supervisor` 服务（macOS LaunchAgent 或 Linux systemd 用户单元）按模式保活对应进程。新机器执行 `nypi node up`：在同一局域网内通过 mDNS 找到 Hub，不在同一网络时使用用户自己的入口（`--entry nypi.example.com:443`，写入 `settings.json` 并在之后每次升级中保留；公开构建默认没有内置入口，D97）找到 Hub，双方用两把公钥指纹与 TLS 导出值（RFC 5705）算出同一个六位确认码；Hub 把加入请求推送到终端、Telegram 与看板，用户核对码一致后选择 **`personal`**（本人电脑，可执行调用也可对话）或 **`exec-only`**（只执行调用）。请求 10 分钟过期，同时最多 3 个、单 IP 每天 10 个、全天 30 个，且绝不进入对话或唤醒 `Principal`；`nypi devices invite` 可发一次性邀请码。每台机器只有一把密钥；连接首行声明用途（`node` / `talk` / `join` / `leave` / `probe`），由 `daemon/remote.rs` **只按准入信任级别与用途**分流：节点连接永远只按节点协议读取，`talk` 只对 `personal` 机器开放；`nypi devices remove` 会立即切断其存活连接。
4. **直连优先、中继兜底（`nypi-mesh` 的 `reach.rs`、`direct.rs`、`mdns.rs`、`relay.rs`，D94）**
   Hub 在 `hub.listen`（默认 `0.0.0.0:7681` 与 `[::]:7681`）直接接受机器连接，并每 10 秒整理自己的直连候选地址（各网卡私网 IPv4、全局或唯一本地 IPv6、用户在路由器转发的 `hub.publicAddress`、以及开启 `hub.portMapping` 后经 NAT-PMP/UPnP-IGD 映射的端口），在 `Welcome` 中下发并在变化时推送给节点；同时在局域网用 mDNS（`_nypi._tcp`，TXT 带公钥指纹与 `epoch`）广播自己。节点每次连接先并发探测 mDNS 听到的 Hub 与已知候选地址（同网段优先、上次成功的最先），只有 TLS 握手出示**已固定的 Hub 公钥**才算数，同钥多个 Hub 取最高 `epoch`，低于已知 `epoch` 的一律拒绝；1.5 秒内无直连则走入口。经中继连接的节点每分钟重试直连，一旦成功即切换，进行中的调用由节点日志接续。入口背后的 **`nypi relay`** 是普通的 HTTP/1.1 + WebSocket 服务（默认 `127.0.0.1:7682`），放在 Cloudflare Tunnel、Cloudflare 代理或 Nginx/Caddy 之后，VPS 无需公网端口、IP 不暴露：`/_nypi/hub` 是 Hub 用密钥签名挑战建立的控制连接，`/_nypi/link` 把机器的 WebSocket 与 Hub 回拨的数据 WebSocket 逐帧拼接，**帧内仍是两端密钥之间的同一套端到端 TLS 1.3**，中继与 Cloudflare 都读不到、也冒充不了任何一端；其余路径是浏览器请求，由 Hub 进程内直交托管看板的 `HostedBoard::serve_public`（无 `board-public.sock`，D127）。中继限制每 IP 每分钟连接数、等待数、请求大小与每条链路带宽，没有 Hub 注册时拒绝链接、对浏览器回 503，只保存 Hub 指纹、`epoch` 与实例 ID。手机打开 `https://nypi.example.com` 时看板只给出带六位码的准入页（绝不暴露 `/api/*`），用户在可信处批准后才发放 `HttpOnly`/`Secure`/`SameSite=Strict` 会话 Cookie（注册表只存其哈希），`nypi devices remove` 立即结束该会话及其实时流。
5. **Hub 可迁移、任何时刻只有一个 Hub（`nypi-mesh` 的 `state.rs`、`standby.rs`，Hub 的 `daemon/handover.rs`，D95）**
   每台 `personal` 节点保留一份 Hub 状态的**热备副本**（`~/.nypi/standby/`，任何工具不可读）：即整个 NyPi 主目录去掉只属于单台机器的部分（`run/`、`logs/`、`bin/`、`models/`、`node/`、设备密钥、`instance.json` 等），包含会话、Vault、任务账本、目标、存储、设备注册表、Hub 密钥、加密秘密库及其主密钥、以及设置中列出的环境文件（主目录外的放到 `env/<名称>`）。同步按差量进行：只追加的 `.jsonl` 发送新增尾部，其他文件长度或 SHA-256 变化时整份发送，删除的文件同步删除；节点逐个校验全部通过才应用。直连时每 `hub.standbyMinutes`（默认 5 分钟）以及 `Principal` 做出决定后最快一分钟同步一次；经中继时最多每 30 分钟一次且不超过中继单链路带宽的一半；`exec-only` 节点永远拿不到副本。在个人节点上执行 **`nypi hub here`** 即计划迁移：旧 Hub 暂停调度与空闲反思，等待 `Principal` 当前激活结束（最多 `hub.handoverWaitSeconds` 秒），在下一个工具边界停下正在运行的任务（账本中保留为中断，新 Hub 像重启后一样续跑），发送最后一份差量，确认目标应用后把自己写成 `epoch` N+1 的节点、通知所有节点新地址、关闭链接与中继控制连接、停掉看板，最后才回复 `released`；目标把副本变成正式主目录（自身原有状态移到 `diverged/node-<时间>/`），安装主密钥，写成 N+1 的 Hub 并由 supervisor 启动。迁移在 `released` 之前任何一步失败，则旧 Hub 以原 `epoch` 重启、目标不变。Hub 失联超过 `hub.forceAfterSeconds`（默认 120 秒）时可用 **`nypi hub here --force`** 从热备副本接管（提示副本时间与可能丢失的内容并需确认）。**唯一 Hub** 由 `epoch` 保证：中继只接受更高的 `epoch`（或同一实例的相同 `epoch`），节点拒绝更低的 `epoch`；旧 Hub 一旦从中继拒绝、节点问候或 mDNS 得知更高的 `epoch`，立刻停工，把状态整体移到 `diverged/<旧epoch>-<时间>/`，自己变成节点，并在连上新 Hub 后通过其通知箱告诉用户状态所在位置，绝不自动合并。Hub 密钥随 Hub 迁移，所有机器无需重新加入。
6. **在任何个人机器上执行 Hub 命令（`protocol.rs`、`output.rs`，D96）**
   各类存储都在 Hub 上，因此在 `personal` 节点上执行 `tasks`、`goals`、`memory`、`portrait`、`schedule`、`specialists`、`reflections`、`review`（旧名 `dmn` 仍可用）、`rate`、`scorecard`、`notices`、`trace`、`eval --list`、`devices`、`secrets` 时，命令以 `HubCommand::Admin { argv }` 通过 `talk` 链接送到 Hub，由 `daemon/remote.rs` 在进入对话之前、仅对 `personal` 机器、且仅对 `protocol.rs` 白名单内的命令执行；Hub 用与本机终端完全相同的代码运行（输出经 `outln!` 宏收集到该任务自己的缓冲区），再把文本与退出码送回。`nypi secrets set` 在节点上以不回显方式读取值、经固定公钥的 TLS 链接发送，由 Hub 存入秘密库，值绝不出现在输出、日志或审计记录中；`rate` 的逐条评定在节点上询问并逐条发送。会启动运行的子命令（`goals review`、`specialists run`、`schedule tick`、`review run`、`tasks resume`、基准测试）不转发；`exec-only` 节点上这些命令直接拒绝，Hub 也会拒绝。
7. **经签名验证的自我更新（`nypi-cli/src/release.rs`、`nypi-cli/src/update.rs`，D98；D126 起清单与签名校验也归程序本身）**
   每个 GitHub Release 包含各目标平台的 `nypi-<版本>-<目标>.tar.gz`、`SHA256SUMS`、`manifest.json` 以及 `manifest.json.sig`（对清单原始字节的 Ed25519 签名）。发布公钥在构建时通过 `NYPI_RELEASE_PUBKEY` 内置。`nypi update` 先验签名，再比较版本（降级必须用 `--version` 明确指定），下载本机目标的归档并边下载边计算 SHA-256，大小与哈希必须与签名清单一致；只解出其中唯一的 `nypi`（含越界路径或链接的归档整体拒绝），执行 `nypi.new --version` 预检，然后把旧二进制保存为 `nypi.prev`、写入 `run/update-pending.json`、原子重命名替换 `~/.nypi/bin/nypi` 并重启 supervisor。supervisor 在所有服务连续存活 30 秒后确认更新；若服务反复崩溃或 90 秒内未能存活，则停服、恢复 `nypi.prev`、把该版本记为 `blockedVersion`、向通知箱发错误通知并退出由服务管理器以旧二进制重启。后台模式 `update.mode`：`notify`（默认，每 6 小时检查一次，每个版本只提醒一次）、`auto`（仅在空闲且处于 `autoApplyWindow` 内自动更新，运行中继的机器除非 `autoRelay` 否则只提醒）、`off`。Hub 上 `nypi update --node <名称>` / `--all` 可逐台滚动更新节点（每台节点用自己内置的公钥自行验证），最后更新 Hub；`exec-only` 节点无权发起。智能体不能执行 `nypi update`（无论以何种路径调用 `nypi`、子命令前带何种全局参数）。仓库附带 CI、三平台发布工作流与 `scripts/install.sh` 安装脚本。D99 的完善：更新待确认时，supervisor 的第一轮会按各服务文件记录的 PID 停掉所有仍运行旧二进制的进程（包括之前的 supervisor 启动的进程），再用新二进制重新启动，确认计时由此开始；更新待确认期间 supervisor 被启动超过 3 次时，在进入循环前就恢复 `nypi.prev`；`--check` 与交互确认支持 `--allow-unsigned`；自动更新失败会对该版本提醒一次；预发布版本按 SemVer 2.0.0 排序；发布公钥可直接写入源码中的 `DEFAULT_RELEASE_PUBLIC_KEY`。macOS 的 `~/Library/LaunchAgents` 与 Linux 的 `~/.config/systemd/user` 均受 `Protected` 写保护，工具无法植入在沙盒外运行的服务。热备同步缓存每个文件的长度、修改时间与 SHA-256（日志还缓存摘要状态），未变化的文件不再读取，增长的日志只读尾部。中继只在连接来自本机回环（反向代理或 `cloudflared` 所在处）时才信任转发头，并取 `X-Forwarded-For` 的最后一项，或只读 `trustedHeader` 指定的头。看板静态文件带 `ETag`，浏览器已有时返回 `304`，API 仍为 `no-store`。
8. **断网不丢调用结果（`nypi-node/src/journal.rs`）**
   远端节点对每个调用 ID 记本地追加日志，确保至多执行一次；网络闪断期间正在运行的命令继续保留 120 秒租约，重连后自动补交未确认的执行结果。

---

## 四、 三层核心运行与协作机制（`Chat` · `Principal` · `Worker`）

当开启对话模式（配置了 `chat.model`）时，Hub 内部严格按三层分工运转：

```mermaid
sequenceDiagram
    actor User as "用户"
    participant Chat as "Chat 层 (快模型 · 唯一发声口)"
    participant Prin as "Principal 层 (默认 agy 编码代理, 可回退到 NyPi 自己的模型 · 激活调度栈)"
    participant Vault as "金库与存储 (Vault / Ledger / Goals)"
    participant Pool as "TaskPool (并发 Worker / Specialist)"

    User->>Chat: 发送消息 (连发自动合并; 携带当前设备与目录 Focus)
    alt 闲聊、常识 或 <runtime_status> 已能回答
        Chat->>User: 第一段即时回复 (无工具, 按词召回记忆, 不唤醒 Principal)
    else 只需读取即可回答 (结尾 [[LOOKUP]])
        Chat->>User: 第一段一句话交代要查什么
        Chat->>Vault: 第二段并行只读查询 (inspect_task / inspect_system / 金库 / 记忆 / <=1.5s 读文件 / web_fetch)
        Chat->>User: 第二个气泡给出答案 (查询来源作为附件挂在气泡下方)
    else 需要改动、跑命令、排查问题、深度方案权衡 或存在可查明的分支 (结尾 [[PRINCIPAL]])
        Chat->>User: 秒回交代下一步安排 (不猜结论, 模糊细节直接放行交后台查)
        Chat->>Prin: 回复发出后移交 UserSignal (P0, 用户原话 + 最近对话 + 查询所得 gathered)
        Prin->>Vault: 毫秒级组装四层上下文 (系统规则 + 全局态势 + <briefing_pack>)
        Prin->>Pool: start_task 下发一个或多个并行任务 (可设 batch_unless_failed)
        loop 任务执行与旁路观察
            Pool->>Pool: 读写设备/网络, 实时将验证与死胡同记入 findings.md
            Note over Pool: Thinking 模块在长任务/压缩点旁路观察, 卡死胡同时通过 steer 提醒换思路
            Pool->>Vault: 结项前写入结构化 report.md (对照完成标准逐项附上 [tN])
        end
        Pool->>Prin: 提交结项 (P1 TaskSettled + 宿主自动提取的不可伪造证据清单)
        Prin->>Prin: 核对 report.md 与证据清单 (存疑调 inspect_task_evidence 查原始输出)
        alt 改完未验证 或 遇普通技术报错(如 403)即停
            Prin->>Pool: 静默打回 continue_task 指明新方向重做 (不打扰用户)
        else 验证闭环 或 触及四类必须由用户本人授权的边界
            Prin->>Vault: 更新项目 plan.md / goals.md, 沉淀经验笔记
            Prin->>Chat: stimulate_chat(事实 + [tN] 依据 + 备选方案对比 + 推荐选择)
            Chat->>User: 用统一第一人称自然转达完整结论与建议
        end
    end
```

### 1. 第一层：`Chat`（前台对话与快速查询层，`chat/`）
- **唯一对外声音**：系统里只有 `Chat` 能向用户说话（含实时回复与转达后台通知），全程用统一的“我”交流，不暴露内部模块名。
- **两段式、全系统只读、零副作用（D114）**：第一段即时回复不带工具；需要读取时以 `[[LOOKUP]]` 结尾，第二段在独立智能体上并行使用 `inspect_task`、`inspect_system`、金库、记忆、资产、日程、目标的只读包装器、**硬限时 1.5 秒且绝不弹审批框**的设备只读工具（`read`、`grep`、`find`、`ls`）与 `web_fetch`。一旦目标文件需要审批或读取超时立即返回提示，绝不卡死前台。
- **用户消息绝对优先**：用户连敲几句消息会自动合并成一轮回答；回复中途追发消息自动并入当前轮；若后台刚送来一条用户尚未看见的汇报（`Stimulus`）正在措辞，此时用户发来新消息，系统会立即中止汇报措辞、优先回答用户，随后再重新组织汇报。
- **免盘问放行与结尾标记**：后台能靠无副作用检查摸清的模糊点，不在前台反问，回复以 `[[PRINCIPAL]]` 结尾直接上交（D114，取代 `signal_principal`，Chat 不再起草 `topic`）。`[[PRINCIPAL]]` 默认即享最高优先级（`P0`）并自动汇入正在处理的同题请求；`[[INTERRUPT]]` 专门用于紧急叫停、取消或推翻方向。

### 2. 第二层：`Principal`（后台统筹、规划与验收层，`principal/`）
- **按优先级抢占的独占激活栈（`Activation`）**：同一时刻最多运行一个激活，分三级优先级：
  - `P0`（用户通过 `Chat` 转交的诉求）> `P1`（任务结项验收、定时任务触发、Webhook 外部素材入库）> `P2`（全局履职复盘：没有任务运行时每 10 分钟一次、任务持续运行时每小时一次，或由用户手动发起，见下文）。
  - 当 `P0` 到来打断正在运行的 `P1`/`P2` 时，**已完成的多步推理与工具结果原样保留挂起（`Suspended`）**；等 `P0` 处理完写入决策日志（`DecisionJournal`）后，被挂起的激活弹出恢复，并在末尾自动补上 `<resumption_delta>` 告知刚才期间发生了什么新决定。
- **由谁运行（D137）**：默认在编码代理 `agy` 上经 ACP 运行，只能使用 `Principal` 自己的工具；代理失败时自动回退到 NyPi 自己的循环（`principal.model`），不重复已做过的事。也可设为 `native` 直接使用 Planning 模型（详见第六节 2ac）。
- **四层同心上下文（`briefing.rs`）**：
  1. **缓存稳定的系统提示词**：`principal.md`（规则 + 做事方法）+ 用户画像 `<portrait>` + 自我规则 `<self>`，跨轮次与跨激活字节级不变，最大化命中大模型前缀缓存；
  2. **全局态势（`<situational_radar>`）**：按双时钟排序的目标状态、在途任务、挂起/排队激活、未来 48 小时日程、当前焦点与在线设备、最近 15 条历史决策；
  3. **毫秒级预装资料包（`<briefing_pack>`）**：首轮调用模型前，按触发话题不阻塞地从本地提取匹配的完整项目计划 `plan.md`、`30-entities/` 与 `20-playbooks/` 命中段落及 1 跳关联笔记名、相关情景记忆与资产句柄（`cred://...`）；
  4. **当前激活轨迹与恢复增量**。
- **长期目标项目管理（`campaign.rs`）**：多步目标在 `goals.md` 上绑定 `vault: 10-projects/<slug>`，由 `Principal` 维护 `plan.md`（目标、里程碑状态 `[ ] / [~] / [!] / [x]`、关键决策、关联笔记）。所有归属该目标的任务运行时都会在工作区上方置顶看到最新的 `<project_plan>`。全局履职复盘按目标的**双时钟**排序推进：临近或逾期截止日优先，其次推进最久未动过的活跃目标。
- **全局履职复盘（D145、D146、D149，`global_review.rs`、`review_log.rs`）**：`Principal` 唯一的自主触发机制，取代原先的空闲巡视（DMN）、定时目标巡检与 Autopilot 三套引擎；复盘只由 `Principal` 执行（D149），没有 Chat 模型就没有复盘，自动或手动都一样。只有一个开关 `globalReview.enabled`，默认开启，只能由用户自己的设置文件修改。两只时钟由 `Principal` 的运行循环持有、按进程清醒时间计时，各自只在任务池的一种状态下生效：**安静时钟**——没有任务运行时，以「最后一个任务停下、上次复盘结束、进程启动（或开关打开）」三者中最晚的时刻加 10 分钟为准，所以空闲期间每 10 分钟复盘一次，刚启动的 Hub 不会立刻复盘；**周期时钟**——有任务运行时，距上次复盘（或启动）满 1 小时复盘一次，长时间运行或卡住的任务因此有人盯。除此之外没有任何东西拦住复盘（D146）：没有每日次数或 Token 上限，复盘没做事也不会让时钟休息——时钟并不知道上一次复盘做了什么；节奏只由两只时钟、「同一时刻最多一个复盘」以及 `P0`/`P1` 优先决定。当日次数与 Token 仍然统计并显示，但只是记录。复盘按顺序逐项履行五项职责，前一项正常就继续往下做得更深：进行中的任务（`task_status`，卡住的用 `steer_task` 打断或纠偏）；承诺与后续是否兑现（核对近期决策、任务与记忆，校正 `plan.md` 与 `goals.md`）；目标推进（草稿优先；已在等用户决定的里程碑不再追问，改做别的里程碑、别的目标或下一项）；更深一层的工作（清单上的 `[ ]` 做完了或在等用户时不停下：从用户的目标、`<portrait>`、活跃的代码库与研究/准备工作区、知识库中选出最能帮到用户的可逆工作，以草稿方式完成——例如对性能、结构或边界情况的深入排查并在补丁分支上修好测好，更难的面试演练与反问压力测试、对照文献核对论点，把来之不易的做法写进 `20-playbooks/`、把长期事实写进 `30-entities/`，或为下一阶段准备有证据支撑的方案草稿；同时归档 `00-inbox/`；每次选新的事，没有变化的不重做）；不打扰（在后台持续推进，不发例行汇报；只有已验证的结果或完成的草稿、真实风险、只有用户能做的事才经 `stimulate_chat` 告知）。只有在极少数情况下才回答 `NOTHING`：正在运行的任务已经是最有价值的工作、并发名额已满，且每项职责都确实在正轨上；目标在等用户、计划里没有未完成的 `[ ]` 都不算这种情况，而是转入第四项。这是提示词的规则，代码不对「没做事的复盘」计数或拦截（D78）。**开场上下文每样只说一次，且在复盘真正开始时才生成（D149）**：态势雷达与其他激活完全相同（目标的两只时钟、进行中的任务、48 小时内的定时任务、近期决策）；复盘自己的材料只由简报包的 `Idle` 分支一处生成，作为看板 Briefing 视图直接显示的类型化条目——当前不在运行的任务（`tasks`）、记忆中的承诺、事件与决定（`memory`，不含敏感条目）、知识库收件箱（`inbox`）、知识库整理（`upkeep`：`idle-notes` 提示词、刚归档的工作区、近期反思的经验）、此前的复盘（`reviews`：当前时间、当日次数、上次结果、上次告知用户的话）。触发消息 `principal-idle` 只有一行说明为何复盘、手动发起时附带的话（`{{digest}}`，时钟触发时为空）和五项职责，不含任何状态。知识库的归档整理（`review_log::consolidate`）在复盘开始时执行（`Runner::upkeep`），被丢弃或仍在排队的复盘不会移动任何文件。
- **防静默收尾硬约束**：除全局履职复盘外，任何激活结束时，若既没派/改任务、没改存储、没调 `stimulate_chat`，也没调 `conclude_activation` 写明无需动作的理由，宿主会自动追问一次强制收尾。
- **转述也是流式的（D101）**：`Chat` 转述 `Principal` 的 `stimulate_chat` 时，只在回复仍可能是 `SKIP`（尚无文字，或只是 `S`/`SK`/`SKI`/`SKIP` 的开头）时暂存事件；一旦确定不是 `SKIP` 就立刻放出已暂存的内容并逐字流式输出，`SKIP` 则什么也不显示。用户在转述途中开口时，已开始显示的转述以 `chat_cancelled` 撤回（TUI 移除气泡、Telegram 删除消息、看板丢弃该轮），待回答完用户后重新转述。Telegram 中 `Chat` 的回复先发一条带光标 `▍` 的消息，之后每秒至多编辑一次（`editMessageText`，遵守 `429` 的 `retry_after`），超长时在下一条消息续写，结束时最后编辑一次去掉光标，绝不重复发送。

### 3. 第三层：`TaskPool`、`Worker`、`Specialist` 与证据核验（`task_pool.rs`、`evidence.rs`）
- **并发隔离执行**：任务池支持最多 `tasks.maxConcurrent` 个任务并行运行。常驻通道 `Lane::Own` 在切换不同设备或项目目录时自动开启新会话防止跨项目上下文污染；并发超出的任务走独立运行环境的 `Lane::Beside`（MCP 放在后台协程连接，不阻塞派单）。
- **抗压缩工作区三件套**：复杂任务自动在金库建立 `10-workspaces/YYMMDD-<slug>/`：
  - `brief.md`：任务目标、可验证的完成标准（`Done when`）与停止边界（`Bounds`）；
  - `findings.md`：边执行边记录已证实的事实（带 `[tN]`）与已排除的死胡同，每轮置顶重现，即使长会话触发压缩（`Compaction`）也绝不丢记忆、不重走死路；
  - `report.md`：结项前写入的正式报告（完成标准逐条核对、核心交付物与依据、排除路径与残余风险）。
- **宿主生成的不可伪造证据清单（`Harness Evidence Manifest`）**：任务结项交给 `Principal` 验收时，宿主代码直接读取该任务的原始会话文件，解析报告中引用的每一个 `[tN]`（列出真实调用的命令、耗时、成败与输出摘要、标出不存在的伪造引用），**并自动检测“最后一次改文件后是否运行过读取或测试命令”**——若改完文件没做任何检查就报 `Done`，清单直接亮出醒目告警。`Principal` 还可随时调用 `inspect_task_evidence` 查看任意步骤的完整原始输出。
- **编码代理作为工人（D109，`acp.rs`、`acp_worker/`）**：`Principal` 派出的本机任务默认交给支持 Agent Client Protocol（ACP）的编码代理执行——开箱即用的是 Antigravity CLI（`agy acp --stdio`，配置项 `tasks.agy`），也可在 `tasks.acpAgents` 下按名称添加任意 ACP 代理，消耗的是该代理自己的订阅额度而非 NyPi 的 API Token。代理作为该任务运行时的回合循环（`nypi_agent::ExternalLoop`）运行，因此账本、会话文件、`[tN]` 引用、看板实时卡片、插话、叫停、`Principal` 验收与同会话退回（`continue_task`）都与原生工人完全一致；报告由宿主写成 `report.md`，证据清单按 ACP 标准 `kind`（`edit`/`execute`/`read` 等）归类而不依赖代理的工具名。路由：其他设备上的任务、需要 `cred://` 凭证或金库/目标/日程/资产工具的任务走原生工人（`runner: "native"`）；代理未安装、未登录或启动失败时自动回退原生工人并告警一次。安全：代理及其子进程整体运行在 NyPi 内核沙盒内（实测 agy 会不经询问运行它认为安全的命令，甚至绕过自带沙盒，故由内核守住 `Protected`），剥离 NyPi 的供应商密钥，永不传入 `--dangerously-skip-permissions` 一类跳过询问的参数；代理的每次权限请求都走 `Inspector` 统一审批闸门（D140 起先按 NyPi 自己的策略与审批模式判断，策略读得懂的常规本地操作直接放行），且只批准本次（`allow_once`）。只依赖协议标准字段，启动方式全部写在设置里；代理升级后用 `nypi acp check [名称] [--full]` 实测是否仍可用。
- **统一设备织网（D110，`fabric.rs`、`nypi_node::harness` / `fabric_mcp`）**：编码代理（ACP Harness）成为每台电脑 Node 的对称能力——Hub 进程内的本机 Node 与每个远端 `nypi node` 都通过同一个 `device::LocalHarnessHost`，只按**该设备自己**的 `settings.json`（`tasks.agy`、`tasks.acpAgents`）启动代理，运行在该设备的沙盒与目录中；Hub 只按名称请求（`AcpOpen`），从不下发可执行路径或参数。ACP 行经 Node 链路复用传输（`AcpSend` / `AcpRecv` / `AcpClosed`），任务路由到其工作地所在设备上声明可用（`Report.harnesses`）的代理，远端任务使用远端目录而非 Hub 目录；链路断开时会话立即结束、任务如实结算，Node 在租约到期后终止代理进程组。每个会话还会注入任务级 Fabric MCP 服务器：端点由代理所在 Node 在本机回环（`127.0.0.1`）上提供（256 位 Bearer 常量时间校验、OAuth 探测返回 404、`server/discover` 返回 -32601、通知返回 202），请求转给 Hub 的 `FabricSession`——这是唯一的权威闸门：`nypi_devices`、带必填 `device` 的 `nypi_read/write/edit/grep/find/ls/bash/on_device`、只读 `nypi_vault_search/read` 与代填 `cred://` 的 `nypi_http_request`，逐次经 `Place::judged` → Guard → 审批审查员 → 用户（标注 `[agy@vps]`）→ 目标 Node 的 Guard 与沙盒 → `LiveScrubber`，并写入 `FabricCallLog`。服务器名是每会话随机的 `nypi_<8位十六进制>`：只有该名称下的权限请求（即时名称或 agy 1.5.26 的 `call_mcp_tool` 包装，D140）会被直接 `allow_once`（避免重复询问用户），其他名称照常审批，跳过权限请求直接调用也同样受闸门约束；agy 对 MCP 调用回报的结果为空，由宿主从日志回填真实输出、`[tN]` 与设备到证据清单（如 `nypi_bash [vps] cargo test`）。`tasks.fabric` 属于仅用户可设的安全配置；`mcpTransport` 选择 `http`（agy 默认）或 `stdio`（经隐藏命令 `nypi mcp-bridge`，仅允许 `http://127.0.0.1:<端口>/mcp`）。
- **织网加固与跨链路稳定会话（D111）**：`FabricSession` 按连接与按回合分别取消——停止回合或中断工具会撤回其织网调用（等待用户的审批在各端立即关闭），连接结束只撤回该连接的调用，重连后会话照常服务；每次调用记录当时的任务 ID（`continue_task` 的新一轮不再带旧 ID）；跨设备工具可指定 `folder`，在该目录执行并按其审查。Hub 把 ACP 会话保存在设备注册表而非单条链路上：消息总走设备当前链路，链路被替换（Relay → Direct）或在宽限期（15 秒，且不超过租约）内重连时会话无缝继续，超时才结束；收到未知会话的帧立即回 `acp_close` 回收孤儿进程；Node 在代理启动前就登记会话，启动期间的关闭也能终止进程。`mcpTransport` 由设备自己的配置决定；回环端点支持 `chunked` 请求体并限制头部行长度；`nypi mcp-bridge` 并发转发。ACP 任务不再连接 Hub 的 MCP 服务器、也跳过记忆阀与原生提示准备；回合间代理退出时自动在新会话重发一次；供应商密钥名改用静态列表加缓存，不再每次加载 1360 个模型。看板设备卡显示编码代理徽标，可靠性页新增审批审查员（自动放行/转交用户）与织网调用（次数/错误）计数。
- **向量改走 Gemini API（D112）**：移除本机 Qwen3 向量模型、`candle`、`tokenizers`、`local-embeddings` 特性与 `nypi memory model download`。默认来源为 Gemini `gemini-embedding-2`（768 维，`batchEmbedContents`，密钥走 `x-goog-api-key` 请求头，取自 `GEMINI_API_KEY` 或 `auth.json`），查询与文档分别加检索前缀，旧文本模型改用 `taskType`；向量仍按 24 条通用记忆的均值居中后归一化，引用名为 `gemini/<模型>/<维度>/centered`，换模型或维度时启动回填自动重算。无密钥则退回关键词检索；`"embeddings": []` 让一切留在本机。
- **专业代理委派（`Specialist`）与行进间提醒（`Thinking`）**：在 `~/.nypi/specialists/` 下可配置带专属经验日志 `experience.md` 的原生专家；工人通过 `delegate` 同步委派（调用等待专家报告），Principal 也可通过 `TaskBrief::specialist` 让专家直接承接任务池中的任务（D129）。外部 CLI 专家已退役：编程代理改为经 ACP 承接任务（`tasks.acpAgents`），外部程序改为命令工具（`commandTools`），旧的 `"kind": "external"` 配置会被拒绝并给出迁移提示；并行与竞速统一由 Principal 通过任务池安排。任务执行期间，`Thinking` 模块监听长耗时与压缩节点，发现原地打转时通过 `steer` 发送换路提醒（写入审计记录）。

---

## 五、 存储、记忆与机密体系（`~/.nypi/` 目录全景）

NyPi 不依赖任何外部数据库进程，全部采用**纯文本 Markdown + 追加写 JSONL（账本、日程、发件箱与记忆配合进程内 `Folded<S>` 增量折叠缓存，万级记录重复读取仅需约 9 微秒）**，跨进程定时轮询使用不会继承给子进程的 POSIX 文件记录锁 `RoundLock`（`nypi_vault::round_lock`）：

```text
~/.nypi/
├── settings.json / models.json / AGENTS.md   # 全局配置、自定义模型表与全局指令（常驻进程的开关与工作目录在 `hub.enabled` / `hub.cwd`，Telegram 在 `channels.telegram.enabled`；旧的 `daemon` 段仍照读，D100）
├── prompt/<名称>.md                          # 用户改写的提示词，替代内置文本 (Settings 页写入，智能体不可写，D106)
├── auth.json / .env                          # 模型密钥与环境变量文件 (私有查表，绝不导出给子进程)
├── secrets.enc (secrets.key)                 # 加密机密库 (主密钥在系统 Keychain 或仅属主可读的 secrets.key)
├── hub-id.key / device-id.key                # Hub 与本机身份私钥 (Protected，工具不可读)
├── instance.json                             # 本机是 Hub 还是节点、任期 epoch、信任的 Hub 指纹与信任级别
├── devices/ (peers.json / pairing.json / requests.json) # 已准入机器及信任级别、一次性邀请码 (只存 SHA-256)、待答复的加入请求
├── devices.json                              # 设备节点注册表
├── run/                                      # hub.sock 与 hub.json / nodes.sock / board.json / relay.json / telegram.sock 与 telegram.code
├── goals.md (及 goals-history/)              # 短/中/长期目标清单 (行级安全编辑，自动留存历史版本)
├── agents/<name>/self.md (及 history/)       # 智能体可自演化经验层 (仅限通过 self_prompt 工具版本化修改)
├── specialists/<name>/                       # 专业代理配置 profile.json、instructions.md、experience.md
├── sessions/ (primary/)                      # 全局主对话与任务树状 JSONL 会话文件
├── chat/                                     # turns.jsonl (Chat 每轮详细记录) 与对话历史
├── principal/                                # status.json 与 activations/<id>.jsonl (每次激活完整步骤故事)
├── stores/                                   # decisions.jsonl / activations.jsonl (Principal 决策流水账与激活索引)
├── tasks/ledger.jsonl                        # 全局任务状态账本
├── schedules/schedules.jsonl                 # 定时与条件触发器
├── memory/memories.jsonl                     # 情景记忆库 (含向量)
├── portrait/portrait.jsonl                   # 强制原文引证校验的用户画像
├── assets.jsonl                              # 明文资产台账 (域名/服务器/到期日，凭证只存 cred:// 句柄)
├── outbox/notices.jsonl                      # 未送达通知的保底发件箱
├── dmn/passes.jsonl                          # 全局履职复盘记录 (沿用旧目录名；旧引擎的记录仍可读并计入当日统计)
├── audit/YYYY-MM-DD.jsonl                    # Inspector 同步记录的因果脉冲全量审计日志
├── reflections/                              # 任务事后复盘日志与技能改进建议
└── vault/                                    # Lucia 独立维护的结构化 Markdown 知识金库 (仅限 vault_* 工具读写)
    ├── 00-inbox/                             # Webhook 或随手投喂的外部链接、文章暂存池
    ├── 10-projects/<slug>/plan.md            # 跨多任务的长期目标项目计划
    ├── 10-workspaces/YYMMDD-<slug>/          # 任务工作区 (brief.md / findings.md / report.md)
    ├── 20-playbooks/                         # 沉淀的标准操作手册与排障经验
    ├── 30-entities/                          # 项目、服务器、人物与外部系统档案 (支持 [[双向链接]])
    └── 90-archive/                           # 到期自动归档的历史任务工作区
```

### 三层知识与机密协同亮点
1. **防跑偏的情景记忆与防脑补的用户画像**：
   - 记忆检索采用**相关性相乘过滤模型**（Gemini `gemini-embedding-2` 语义相似度融合中文去停用词 BM25，乘以重要性、情绪与 ACT-R 使用频率衰减得分），低相关记忆直接一票否决，并在轻松语境下自动扣留负面敏感记忆；召回结果附在最新一条用户消息末尾，绝不破坏系统提示词缓存。
   - 画像（`Portrait`）在每轮对话后从用户原话提取长期偏好，**宿主代码强制核对每条特质附带的原文引述 `quote` 是否在原消息中真实存在**，找不到原文支撑的总结直接丢弃。
2. **带 1 跳关联扩展的自有金库（`nypi-vault`）**：按 Markdown 标题分块建立混合索引，`vault_search` 命中笔记段落时自动附上该笔记通过 `[[WikiLink]]` 指向的相邻笔记列表，方便顺藤摸瓜查阅关联背景。
3. **资产与机密彻底分家**：到期日、账号名、用途等管理信息放在明文 `assets.jsonl` 供日常巡检提醒；真实密码、渠道凭证（Webhook / Telegram）与 API Token 存入由系统 Keychain（或主密钥）加密的 `secrets.enc`。智能体调用 `http_request` 时只传 `cred://scope/name`，由宿主在请求发出瞬间填入请求头，并将响应与日志中的原始串及 4 种 Base64 变形全部抹除。

---

## 六、 安全防线、全透明看板与质量评估

### 1. 五道运行时安全防线
- **统一受保护清单（`protected.rs`）**：逐级解析真实路径与悬空软链接，严禁任何智能体工具写入 `~/.nypi`、项目 `.nypi`、用户技能目录或读取任何密钥与配对文件。
- **应用层 `Guard` + 操作系统内核沙盒（`sandbox.rs`）**：macOS 使用 `sandbox-exec`（Seatbelt），Linux 使用 `bwrap`（Bubblewrap），禁止子进程写受保护目录或连接 `~/.nypi/run/` 下的控制套接字；同时通过 `scrub_env` 剥离启动进程携带的敏感环境变量。
- **四条硬性人工授权边界与跨端审批（`inspector/`）**：高危命令（如 `git push`、`rm -r`、改 `~/.ssh`、外发邮件等）及涉及花钱、凭证、身份核验、不可撤回公开发布的操作会挂起审批，同步推送至当前终端、TUI、Telegram 与 Web 看板，任一端首次确认即全端生效。
- **三段式统一审批闸门（D109，`guardian.rs`）**：原生工人与 ACP 代理的每个审批请求都依次经过：① `Guard`（含 `check_external`）直接拒绝永不允许的操作；② 审批审查员（独立模型槽位 `approval.guardian.model`，默认回退到 Planning 模型，提示词 `guardian-system`/`guardian-policy`/`guardian-review` 存于提示词库）——只有返回干净 JSON、`allow`、风险不高于 `maxAutoApproveRisk`（默认 `low`，最高 `medium`）且附理由时才放行并记入审计，其余一切（升级、高风险、报错、超时、格式不符）连同理由转交用户，它从不自行拒绝，也不参与 `Chat` 的只读查询；③ 用户。超过 `approval.timeoutSeconds`（改为 180 秒）未答即拒绝、全端关闭并写入审计。受信任项目的 `.nypi/settings.json` 只能设置白名单 `PROJECT_SETTINGS`（`config.rs`，D125）列出的键：模型与思考级别、运行方式（压缩、重试、排队模式、续跑、卡住时限、状态行）、`skillPaths` 与 `appendSystemPrompt`、项目自己的 `commandTools` 与 `mcpServers`（与用户同名或在 `env`/`headers` 中引用 `${NAME}` 的条目被忽略）、只增不减的审批清单（`approval.tools`/`approval.commands` 追加到用户清单之后），以及任务池规模与审阅设置；沙箱、审批与审查员、受信凭证、`envFiles`、任务执行器与编码代理、记忆与通知端点、Hub、中继、看板、频道与更新一律只取用户自己的设置，被忽略的键在启动时以一条警告列出。`USER_ONLY_SETTINGS` 记录永远不得进入白名单的键。
- **外部投喂隔离（`channels/webhook.rs`）**：外部 Webhook 必须通过机密库中的密钥鉴权，推入的内容先存为 `00-inbox/` 素材，并以非用户来源唤醒 `Principal`，明确声明素材内容绝非用户指令，防范间接提示词注入。

### 2. 工作台（`nypi board`，D107 三平面指挥台）
独立进程运行（由 `supervisor` 守护，默认仅监听本机，支持带一次性 Token 链接局域网/Tailscale 手机访问），前端为编译时内嵌进二进制的 React + TypeScript 单页应用（Vite 构建，字体本地打包，严格的内容安全策略只允许页面自身的脚本、样式与字体）。D107 从零重写了前端，取代 D102 的"口语化工作台"：同一个页面用于 `NyPi.app` 窗口、桌面浏览器与手机，直接使用系统的工程术语（`Chat`、`Principal`、`Worker`、`P0/P1/P2`、`Trace`、`Briefing Pack`、`Evidence Manifest`、`Cache Hit`、`Context`、`Vault`、`Memory`、`Portrait`；其余一律用简洁中文，同一事物只用一个名字，如全局履职复盘、审批、警报、定时任务，词汇统一放在页面的 `lib/words.ts`，D148）。页面根部只保持一条实时流（`/api/live?chat=1&watch=*`），切换视图不断开；断线重连后重新拉取 `/api/now` 与 `/api/chat`，不留"幽灵转圈"。浅色/深色两套配色（画布与 `NyPi.app` 窗口一致：`#FAF9F6` / `#0B0C0F`），三平面各有柔和识别色（Chat 靛蓝、Principal 紫、Worker 青绿，"需要你"为橙色火花）。全页只用一种无衬线字体：拉丁字母用随页面打包的 Inter，中文用系统自带的无衬线字体，等宽字体只用于代码与标识符；界面文字为简洁的中文，系统术语保留原名（D138）。
- **顶部 `Plane Pulse Strip`**：平时保持安静，只在有内容时出现胶囊：`Principal`（工作中或有挂起/排队的激活时：当前步骤、`P0/P1/P2`、挂起与排队数）、`Worker`（有任务运行时：数量与重试告警）、`待你处理`（橙色火花；数字就是首页收件箱 `Now.inbox` 的条数，侧边栏「实时」、手机底部标签、窗口标题与 NyPi.app 菜单栏用的是同一个数；从任何页面点击都会回到 `Live` 并平滑滚动到下一个待处理的条目、短暂高亮，多次点击依次轮转，D146）。空闲的平面与当日花费不再显示（花费在 `Health`）。末端是实时连接指示与抽屉开关（`⌘\`），抽屉关着而有工作在运行时开关上带一个圆点。在 `NyPi.app` 中位于 38px 原生拖拽条之下，不被遮挡。宽屏左侧边栏（实时、Trace、工作、大脑、健康，底部设置），手机为顶部精简状态栏（只显示运行中平面的圆点与设置）加底部五个标签。
- **`Live`（`/`）**：只有一条对话流，所有等用户处理的事都在其中、各出现一次（D146，不再有单独的「需要你」卡片区）：`Principal` 让 Chat 提出的决策就是那一轮回复的气泡本身，未答时气泡头部带橙点「待你处理」标记与安静的「忽略」，选项卡片在正文下方，点选、回复任何话或忽略后标记与计数立即消失；审批（「审批」：允许 / 附理由拒绝）、设备加入（「设备加入」：六位验证码，作为我的电脑接纳 / 仅执行任务 / 拒绝）与告警（「警报」：逐条忽略）作为 Lucia 一侧的条目排在对话末尾、紧贴输入框，控件就在条目上；只有未配置 Chat 模型时，受阻或停滞的任务才以同样的形式出现（「任务在问你」「任务停滞」）。每个条目都有固定的 DOM id，深链接（`/?approval=`、`/?join=`、`/?turn=`）与顶部胶囊都精确滚动到它并高亮。对话流居中，回复实时流式写出，向上翻阅时不抢滚动条而显示“回到最新”；中文输入法确认候选时按回车不会误发送，发送失败则恢复输入框内容。每轮用过查询或唤起 `Principal` 的回复下方有一行无边框的轨迹（参与平面、总耗时、运行中/重试/出错标记），与回复正文融为一体；展开后才显示费用、缓存命中率、`Waterfall` 链接与步骤树。回复逐帧按到达的文字直接显示，不节流、不逐词淡入（D138）。右侧抽屉只由用户打开或关闭（开关、`⌘\`、点运行中平面的胶囊或任一步骤），任何平面的动作都不会自动打开、关闭或改变它的宽度（D138）；其中 Live Flight 显示每个工人的上下文占用条、重试信息、**运行中命令的最后几行输出**，以及 `Steer`、`Interrupt Tool`（只打断当前命令）与二次确认的 `Stop`；点击任一步骤则抽屉切换为检视器（`Esc` 退回）。
- **`Traces`（`/traces`、`/trace/:id`）**：左侧为全部因果链（搜索与异常快筛：运行中、错误、重试、超过 30 秒、缓存命中低于 50%、未验证修改、用户发起、自主发起），右侧为同一时钟上的瀑布图（按平面着色、并行工人并排、重试段斜纹；运行中的激活或任务会多出一行当前步骤——正在运行的工具或正在等待的模型调用——一直延伸到此刻）与选中步骤的检视（Chat 的查询与工具输入输出；Principal 的触发、`Briefing Pack` 逐条与步骤；Worker 的 `report.md` 与宿主 `Evidence Manifest` 并排核对、`[tN]` 双向高亮、未验证修改警告），另有 `Raw Events` 原始事件页。
- **`Work`（`/work`、`/task/:id`）**：运行中的任务池（含全部控制）、目标与战役（任务树并排预览 `plan.md`）、全部日程（下次触发时间，链接到上次触发的轨迹）；任务页运行时只有一张运行卡片，紧贴页头，是操控该任务（`Steer`、`Interrupt Tool`、`Stop`）的唯一位置；`report.md` 以完整 Markdown（列表、表格、链接）显示，`[tN]` 引用与 `Evidence Manifest` 双向高亮。
- **`Brain`（`/brain`）**：`Vault`（双栏笔记树与 `[[wikilink]]` 跳转；宽屏未指定笔记时打开列表中最近修改的一篇）、`Memory`（搜索，按时间/重要性/召回次数排序，敏感记忆不显示正文）、`Portrait`（按类别分组，可展开用户原话引证）、`Self & Reflections`、履职复盘（当日次数与花费，仅为记录、没有上限，每次复盘的原因、结果与所属轨迹）、资产（凭据只显示 `cred://` 句柄，从不读取密钥库）；手机上各标签在一行内横向滚动。
- **`Health`（`/health`）**：经济与缓存（按天分平面堆叠费用柱图、各平面与各模型的缓存命中率，低于 50% 标琥珀色；工具健康表：调用数、错误率、超时率、P50/P95；可靠性：重试恢复率、压缩次数、Principal 提醒次数、审阅打回、未验证修改、事件丢弃）、发件箱（`?tab=outbox`：待送达通知及每条的送达、失败与重试次数）、设备与节点、系统拓扑图。
- **`Settings`（`/settings`）**：D106 的模型槽位、思考等级与提示词编辑（`⌘S` 保存、查看内置原文、二次确认恢复默认），以及只读的 Specialists 列表（各自的模型与工具）。
- **后端可观测性（D107）**：`chat/turns.jsonl`、`Principal` 的每轮与每次激活、决策日志都记录所用模型、耗时，以及按缓存拆分的 Token（未命中缓存的输入、缓存读、缓存写、输出），旧日志照常读取；因果轨迹 `/api/traces`、`/api/trace/:id` 只从已有日志拼接（Chat 的信号 → 激活 → 任务 → 子任务 → 审阅激活 → 告诉用户的回复；`direct` 任务的直达交付挂在其工人之下；日程、外部来料、空闲巡检与终端直跑任务各自成根），不另建存储，也不保存完整提示词；另有 `/api/brain/*`、`/api/schedules`、`/api/telemetry?days=1|7|30` 只读接口，全部经 `Board::scrub` 脱敏，运行中命令的输出尾（最后 24 行、2 KB 以内）在看板端整体脱敏后才保存或发送。
- **深链接**：`/?approval=<id>`、`/?join=<code>`、`/?turn=<id>`、`/task/<id>`、`/activation/<id>`、`/trace/<id>` 直达某一项；旧地址 `/chat`、`/vault`（含 `?goal=`）、`/notes?path=`、`/principal`、`/activity`、`/devices`、`/system` 自动跳转到新位置。再次运行 `nypi board` 时若已有看板在运行，会直接用 `NyPi.app`（若已安装）或默认浏览器打开它。

### 2a. macOS 原生应用 `NyPi.app`（D103）
在 Mac 上 NyPi 以单个应用包 `dev.nypi.app` 发布：`apps/macos/` 中零第三方依赖的 Swift/AppKit 外壳（可执行文件 `NyPiApp`，因为大小写不敏感的磁盘无法同时容纳 `NyPi` 与 `nypi`）加上包内的 Rust 二进制 `Contents/MacOS/nypi`。它常驻菜单栏（有待办时图标出现橙色圆点），打开窗口时出现在 Dock 与 ⌘Tab 中，关闭窗口退回菜单栏而不停止任何工作；⌃⌥Space 全局快捷键唤出；窗口即工作台页面（只用一次 Token 登录，之后靠 HttpOnly Cookie），标题栏透明并与页面融为一体，窗口底色与页面画布一致，加载时不闪白。原生通知可直接在横幅上"批准/拒绝"某一步、"准入（个人）/准入（仅执行）/拒绝"新机器，点击横幅打开对应深链接；窗口在前台时不重复提醒。桌面通知改由应用发出（`run/app-notices/` 交接），不再借用 Script Editor 的 `osascript`。`supervisor` 的 LaunchAgent 直接运行应用包内的 `nypi` 并声明 `AssociatedBundleIdentifiers`，系统设置的"允许在后台"中显示 NyPi 图标而非 `exec`；`~/.nypi/bin/nypi` 与 `~/.local/bin/nypi` 改为指向包内二进制的链接。应用目录列入 `Protected`。发布包、安装脚本与 `nypi update` 在 macOS 上整体替换应用并可回滚（`NyPi.app.prev`），Linux 仍为单一二进制。

### 2b. 实测后的可靠性与缓存修正（D104）
- **笔记密钥检查**：`vault_write` 拒绝疑似密钥时给出行号与打码片段（最多前 3 后 2 个字符加长度）；URL 的协议、主机与路径、短段组成的路径（如 `org/model-name`）不再被误判，但 URL 中的密码、查询参数与片段值仍会检查。
- **前缀缓存**：Gemini 的 `systemInstruction` 在一次运行中保持不变，中途的段落更新以 `[System update]` 用户片段放入对话；`<portrait>` 不再带"出现次数"计数；`MALFORMED_FUNCTION_CALL` / `MALFORMED_RESPONSE` 自动重试；`thinking: off` 不再请求思考摘要。
- **任务隔离与审阅**：`Principal` 派发的任务一律在独立会话中运行，不继承其他任务的上下文；`Principal` 激活内的瞬时错误自动重试；审阅出错时任务不会被当作已接受，先短暂等待后重新审阅一次，再失败则释放任务并通过 `Chat` 告诉用户任务状态与错误；同批任务中仍有进展的兄弟任务会延长批量等待；以 `conclude_activation` 结束的审阅不再原样转发工人报告。
- **Chat 历史**：失败的回复绝不写入 `chat/<session>.json`，也不会再发给模型。
- **审计与观测**：审计日志每条记录一次写入，与其他日志一样走 `nypi-vault` 中该文件的写锁（D150：`jsonl::append_unsynced`，权限 0600，不逐条同步磁盘），不记录工具的中间输出；`task_status` / `inspect_task`（D114 前为 `tasks_inspect`）显示运行中命令的已用时间与最新几行输出；`steer_task` 可加 `interrupt_current_tool` 只打断当前命令而不取消任务。
- **入口与通知**：通过入口只是"看一眼"（`GET`/`HEAD`）的浏览器只得到静态门页，不产生加入请求也不占配额，点击"Request access"（`POST /pair`）才发起，且浏览器的请求必须来自门页本身（`Sec-Fetch-Site: same-origin`/`none`，或 `Origin` 与请求主机一致），他站无法耗尽加入配额；看板或 `NyPi.app` 正在观看时，对话回复不再作为"你不在时"的通知推送。带 `passive=1` 打开的 `/api/live` 流收到同样的事件但不算"有人在看"（D125）：`NyPi.app` 菜单栏的后台流始终是被动的，页面隐藏 20 秒后（隐藏时新开的流立即）切换为被动，重新可见时恢复，因此窗口关闭、最小化或被遮挡时，Telegram、Webhook 与发件箱照常送达。资产管理者在线上统一写作 `"user"`（仍可读旧的 `"owner"`）。

### 2c. 按分量做事（D105，"苦涩的教训"）
安全、隔离、脱敏与审计继续由 Rust 代码强制；任务该有多少仪式交给模型判断：
- **工作区按需**：只有 `start_task` 指定 `workspace: true`，或写明 `done_when` 且未设 `workspace: false` 时，才在金库建 `10-workspaces/`；`brief.md` 不再强制补写 `## Done when`。`<conversation_context>` 默认只随仅给 `topic` 的任务附带（`include_conversation` 可改）。
- **不再强制报告与状态行**：`tasks.requireReport` 与 `enforceStatusLine` 默认关闭；普通回复直接视为 `Done`，不追加模型轮次也不告警；只有受阻、失败或待续时才需要状态行。
- **直达交付**：`review_policy: "direct"` 的任务完成（Done）后直接把（脱敏、截断到 6,000 字的）结果交给 `Chat` 告诉用户，不再唤醒 `Principal` 审阅；受阻或失败仍立即唤醒 `Principal`。
- **Chat 的 `web_fetch`**：只读查询公共网页/API（天气、文档、包信息）：仅 `GET` 与 `https://`，URL 不得含凭证，解析出的每个地址都必须是公网单播（拒绝回环、私网、链路本地/云元数据、CGNAT、文档与保留段，IPv6 同理；若本机透明代理 TUN 对域名返回 `198.18.0.0/15` Fake-IP，则先经公共 DoH 核验其真实 A/AAAA 记录全为公网单播），并把校验过的地址钉死用于连接，最多 3 次重定向且每跳重验，不带 Cookie 与认证，Chat 中 3.5 秒、6,000 字上限（工人 15 秒、24,000 字），最多读 256 KB，HTML 转纯文本并脱敏；需审批的调用在 Chat 中直接拒绝而不等待。
- **记忆与 `bash`**：`memory` 的 `remember` / `update` 最多等嵌入 250 毫秒，超时先写入（可按词、标签、时间检索），嵌入稍后在后台补上；`bash` 只在输出增长时才上报进度。

### 2d. 提示词与模型集中配置、全量外置热更新与占位符校验（D106 / D108）
- **全部提示词零硬编码、热更新并校验占位符**：模型读到的全部 56 份提示词均作为独立 Markdown 文件存放在 `crates/nypi-core/prompts/<名称>.md`，统一注册于 `prompt_book.rs`（包括 `chat`、`principal`、`worker` 三份主提示词——原 `core.md` 已更名为 `worker.md`——工人通用与工具规则、任务简报/工作区/项目计划/专家/段落导语、三平面间通信与 Principal 各触发开场白及审阅准则、入站 Webhook 归档任务、目标复盘、反思、用户画像、全局履职复盘的开场与知识库整理说明、旁观者、三段摘要提示词及全部宿主提醒）。用户版本存为 `~/.nypi/prompt/<名称>.md`，在每次使用处热读取，下一轮/下一次规划或任务即生效且不影响进行中的运行。保存与磁盘热加载都会严格校验必填 `{{...}}` 占位符是否齐全（缺失则在保存时拒收、磁盘手改缺项时安全回退内置文本并向 Inspector 告警），模板替换采用单遍扫描防止用户输入或工具输出中的字面 `{{...}}` 被二次展开；单份上限 128 KB，与内置一致即恢复默认。
- **全部模型一处可选**：`live_settings.rs` 跟踪 `settings.json` 中各模型槽位（`chat.model`、`principal.model`、`defaultModel`、`reflection.model`、`portrait.model`、`thinking.model`、`approval.guardian.model`；全局履职复盘没有自己的槽位，它运行在 `Principal` 上，D149）与各自的思考等级；文件变化（长度或修改时间）时才重读，写了一半的文件不算数。`Chat` 在下一轮、`Principal` 在下一次规划、工人在下一次运行或新任务、单次调用的旁路（画像等）在下一次调用时换用新模型，无需重启 Hub。进程启动后文件未改动的键不会覆盖 `--model` 等命令行选择；每个平面对同一次修改只采纳一次，之后用户用 `/model` 另选也不会被改回。未知模型会告警并保持原模型；开关 `Chat` 平面仍需重启。
- **工作台 `Settings` 页（`/settings`）**：列出每个模型槽位（可选已有密钥的模型，也可显示无密钥的模型）与思考等级，以及每段提示词（可编辑、撤销、查看内置文本、恢复默认）。`Principal` 卡片还可选择由谁运行 `Principal` 以及是否自动回退（D137，见 2ac）；卡片按槽位由页面自己命名与说明（D148，见 2am）。读写经 `/api/settings` 与 `setModel`、`setThinking`、`setPrincipalRunner`、`setPrincipalFallback`、`savePrompt`、`resetPrompt` 六个动作，只能改这些具名的键与文件。

### 2e. 延迟与前缀缓存优化（D113）
依据生产日志（简单请求端到端 4–6 分钟，而工具实际只运行几秒）所做的修正：
- **Chat 系统提示词缓存稳定**：系统提示词只含 `chat.md`、`<self>` 与 `<portrait>`；日期、`## Where`、`<devices>`、`## Tasks`、`## Principal` 改为每轮附在用户消息（或 `Principal` 转述请求）末尾的 `<runtime_status>` 块，上交 `Principal` 的对话只读每条消息的第一块，不含状态与召回记忆。历史超过 `chat.historyMessages` 时一次裁到三分之二，此后三分之一条消息内开头不变，前缀缓存得以命中。
- **Gemini 思考等级**：`thinkingLevel` 型模型（Gemini 3/4）在 `off` 时发送其最低等级（无等级映射时为 `MINIMAL`，不带 `includeThoughts`），只有模型目录明确映射了 `off` 时才发 `thinkingBudget: 0`；Gemini 2.5 不变。这与 Pi 不同：实测 `gemini-4-hydrogen` 收到 `thinkingBudget: 0` 时首轮约 75% 返回 `MALFORMED_RESPONSE`。
- **`vault_search` 不等嵌入**：搜索只同步刷新索引，新笔记的嵌入在后台补（每次一个作业，单次请求 64 段），查询向量最多等 3 秒，超时或出错即按词检索。
- **短消息不嵌入**：12 个字符以内的消息（如“现在呢，可以调用了么”）只按词召回记忆（若草稿向量已缓存则照用），不再为嵌入等 1–2 秒。
- **Principal 一步收尾**：一批工具结果中只要有一个要求结束且无任何失败，智能体循环即结束；`conclude_activation` 成功即结束激活，`start_task` / `stimulate_chat` 带 `done: true` 也一样，不再多一次模型调用。决策摘要依次取收尾调用自带的文字、`处置: 理由`、或所做之事（告知用户的标题、启动的任务）。同批有失败时照常继续，让模型看到失败并补救。
- **轻量查询更轻**：`start_task` 未写 `review_policy` 时，`workspace: false`、无 `done_when`、无目标的任务默认 `direct`，其余仍为 `immediate`；新增 `thinking`（`off`…`xhigh`）只对该任务的原生工人本次运行生效、结束后恢复；未指定时轻量直达任务的思考最多 `low`（原本更低则不提高；D144 起只限没有 `done_when` 的查询，带 `done_when` 的快速通道改动按设置的级别思考）。

### 2f. Chat 两段式应答与清爽气泡（D114）
- **第一段：即时应答**：回复用户的第一段不带任何工具；记忆召回只按词检索（`MemoryValve::consider_now`，若打字时已缓存草稿向量则一并使用），绝不等远程向量；`<runtime_status>` 另含等待用户批准的请求与近一小时的告警；回复边写边流式输出，`chat/turns.jsonl` 记录首字时间 `ttftMs`。
- **结尾标记而非工具**：回复最后一行可带标记，由代码在任何显示、记录（`chat/turns.jsonl`）、发往看板或转交给 `Principal` / 查询子环之前去掉（`MarkerFilter` 与 `conversation_slice`：普通文字零延迟原样放出，只有可能成为标记的结尾如换行或 `[[PRIN` 才等下一片）；仅在第一段自身的私有对话历史里保留 `[[PRINCIPAL]]` / `[[INTERRUPT]]` 尾标（并剔除任何工具调用/结果），避免历史全变成无尾标回复而导致模型模仿漏写。无标记即答完；`[[LOOKUP]]` 表示随后做一次只读查询；`[[PRINCIPAL]]` / `[[INTERRUPT]]` 取代原 `signal_principal` 工具，交给 `Principal`（普通或打断）。上交时 `Trigger::UserSignal` 带用户原话 `user_text`，`topic` 由宿主取原话前 80 字，资料包按原话检索，`principal-user-signal.md` 不再有 `Topic:` 行。
- **第二段：只读查询**：在独立的智能体上运行（模型槽 `chat.lookupModel` / `chat.lookupThinking`，未设则沿用 Chat 的，热更新），所有只读工具并行（只读包装统一为 `Parallel`，`memory` 的 `recall` 不再拖慢整批），使用独立且缓存稳定的 `chat-lookup.md`；开场消息含对话、当前 `<runtime_status>` 与第一段已说的话。答案作为第二个气泡（`origin: "chatLookup"`，`parentTurnId` 指向第一段）流式发出，只把答案文字并入第一段的助手消息，Chat 历史保持一问一答、不含任何工具调用。查询以 `[[PRINCIPAL]]` 结尾时连同所读内容（`gathered`）上交；查询失败时把原话上交并发 `chat_failed`；用户在查询途中发话则立即取消（已显示部分以 `chat_cancelled` 撤回），先回答新消息、不再重跑旧查询。`chat_settled` 在后面还有查询或交给 `Principal` 时标 `working: true`，TUI、Telegram、`nypi -p`、`nypi send` 与评测都会等第二个气泡。
- **观察 NyPi 自身（`observe.rs`）**：`inspect_task`（概览：任务池及运行中命令的最新输出、账本最近 10 个任务、`Principal` 栈与最近决策；指定任务：`summary`、`report`、`findings`、`evidence`、`steps`）与 `inspect_system`（`activation`、`health`、`economics`、`traces`、`config` 五个视图），取代 `tasks_inspect`；只读各平面已记录的数据，其中健康、费用与因果链来自统一读取模型（D121，与看板同一套计算，经对话持有的 `ReadCache` 读取），重活在阻塞线程上做，输出上限 6,000 字并经 `LiveScrubber` 脱敏。Chat 的 `vault_search` 与 `memory(recall)` 等查询向量最多 800 毫秒，超时按词检索。
- **清爽气泡与附件条**：`Stimulus` 新增 `taskIds`（宿主自动填入本次激活审阅、启动或退回的账本任务 ID，直达交付同样填入）与 `artifacts`（`vault` / `file` / `url`）；直达交付以 `report.md` 为 `vaultRef`，不再在要点里塞 `nypi tasks show`。交给 Chat 的要点会去掉 `[tN]`（Worker 与 `Principal` 之间的 `[tN]` 与证据清单核验不变）。看板在气泡下方显示可点开的附件（报告、证据、笔记、链接、查询次数），在检视抽屉中打开；第二个气泡紧贴在第一个下方，同一轨迹只显示一次轨迹卡；`board/traces.rs` 把第一段、查询、`Principal` 激活、任务与最终转述串成一条因果链。

### 2g. 看板流畅与清晰（D115）
- **审计日志缓存**：看板持有的 `ReadCache`（`nypi-core/src/read_model/`，D121）把审计日志按文件裁剪为轨迹与遥测扫描所需的部分并常驻内存，之后只读新追加的行；在 117 MB 的真实日志上，Live 视图 30 天的 `/api/traces` 从 11 秒降到首次 1.5 秒、之后 0.6 秒，`/api/chat` 不再被它拖住。Live 只请求屏幕上最早一轮以来的时间窗，此后跟随实时流推送的变化轨迹（D122）。任务标题取简报的主题，而非编码代理固定的开场白。
- **页面数据层**：直播流事件按动画帧合批，回复逐字流出时不再重绘整段对话；未变的轮次保持同一对象；飞行状态只由自身事件改变（`now` 快照不能清掉或复活回复），丢片时重新读取而非拼接；回复结束后保留到对应轮次到达，不再闪没或跳动；轮询不会中断尚未返回的请求，标签页隐藏时暂停，刷新失败时保留已显示的内容。
- **交互**：抽屉只由用户打开或关闭（D138）；手机上是可从把手拖动的模态面板；发送的消息依次显示“发送中”“已发送”（或“没有聊天模型”），失败的回复显示为简短说明而不是原始 JSON；已批准的卡片立即显示结果、不能重复点击，加入请求倒计时并在过期后禁用；草稿与地点在切换视图后保留；窄屏与宽屏共用一棵布局树，跨 900px 调整窗口不丢视图与草稿。
- **各视图**：系统图状态点恢复颜色；有数据时出错只显示“未能刷新”而不覆盖内容；轨迹筛选可组合且保存在地址里；时长、Token、费用格式统一；Vault 按工作区分组；仅悬停可见的操作在触屏上常显；暗色下的低对比文字改为可读。

### 2h. 简短任务名与更轻的页面（D116）
- **任务名**：账本为每个任务记一条 `titled`：总控（Principal）在 `start_task` 里给的 `title`（两到六个词），没有时由 `ledger::short_title` 从任务文本取一行（跳过编码代理与定时任务的固定开场白，路径只留最后一段，最长一行）。看板的列表、卡片、轨迹与任务页都用它；定时任务的激活名为“Scheduled: ”加它要做的事。
- **页面开销**：呼吸点只动透明度与缩放，转圈改为 HTML 圆环，流式文字的淡出改为同色遮罩而非 `mask-image`，运行条的光泽用位移，计时只重绘自身那一小段；页面不可见时所有动画暂停。NyPi.app 的 WebView 改为不透明，首页加载完再显示（被下一次加载取代的加载，如 401 后的重试，不算首次加载完成），窗口关闭或最小化时隐藏；仅被遮挡时不隐藏，由 WebKit 自行将页面标为隐藏，以免调度中心中的窗口缩略图变空白。
- **细节**：运行卡片每项一行不再折行；任务简报默认折叠；报告不再把 YAML 头当正文；被阻塞任务的问题按 Markdown 显示；工具调用按命令或路径命名（兼容编码代理的 `CommandLine` 等参数名）；轨迹瀑布图的标签列随宽度伸展。

### 2i. 平稳的流式输出、可观测的总控与可处理的 Needs You（D117）
- **流式显示**：回复按到达的文字每帧绘制一次，不再有打字机光标；D117 的逐词淡入与阅读节奏缓冲已由 D138 取消。每个段落单独解析，已完成的段落保持不变，只重新解析正在写的最后一段。
- **总控可观测**：总控（Principal）有与 Worker 同样形态的卡片（`PrincipalCard`），位于 Live Flight 与 Active Pool 顶部：当前激活、步骤、思考与输出、工具调用和排队；空闲时显示“激活之间”及今日决策数与花费。点击顶部的 Principal 进入 Active Pool 并定位到它。
- **页面加载**：任务故事、轨迹详情与原始事件只读取自己时间窗内的审计日志，并按原始行的时间与 cause 判断，只解析需要的行（`ReadCache::load_window`）；任务页不再每次加载、每次变化都解析自任务开始以来的全部日志（最多 148 MB）。长列表先画前 30 项，其余在空闲时分批补齐，屏幕外的项不排版（`.cv-auto`）。
- **卡片高度**：Worker 与总控卡片把当前产出（命令输出、正在写的话或思考）放进一个固定高度的框，内容切换或增长时卡片高度不变。
- **Needs You**：被阻塞或停滞的任务条目带有“回答”（把任务名与编号放进输入框，经对话交给总控）和“忽略”（`acknowledge`）；键里带上阻塞时间，任务再次提问时会重新出现。自 D146 起，这类条目只在未配置 Chat 模型时出现，并且画在对话流里而不是单独的卡片区（见 2ak）。

### 2j. 统一的视觉尺度（D118）
- 页面只用一套尺度：十级字号（`2xs`–`4xl`）、五种圆角（`xs` 小标记、`sm` 标签、`md` 控件与内嵌面板、`lg` 卡片、`xl` 面板与弹层），标题按角色命名（`.h-page` 页标题、`.h-pane` 详情标题、`.h-card` 卡片标题、`.figure` 数字，D138 起与正文同为无衬线字体）；视图只引用尺度，不再自定尺寸。原先散落的 30 种字号、20 种圆角已归并。
- 细节：章节标题统一；轨迹筛选改为搜索、来源分段控件与时间范围、状态小标签三行；目标计划不再重复标题；记忆不显示会话编号；条件触发的定时任务显示为“检查通过时”并在下方给出命令；设置里的模型名不再重复、复选框改为标签；任务说明与运行预览按 Markdown 显示行内代码；页面导语平衡换行。

### 2k. 更轻的页面（D119）
- 去掉 framer-motion，改为 CSS 关键帧与过渡（`lib/presence.ts` 为关闭中的元素保留退场时间），脚本从 609 KB 降到 495 KB，动画不再逐帧测量页面。
- 对话先画最新的轮次，较早的在空闲时分批补上，并保持阅读位置（WebKit 不会自动锚定滚动）；打开 Live 从 115 ms + 59 ms 两个长帧降为一个 52 ms 帧。
- 实时流按下一帧接收，若帧不来（窗口被遮挡或在后台）改由计时器兜底；轨迹摘要未变时保持同一对象，刷新只重绘变化的轮次；全页的时钟共用一个计时，且只在有读者时运行；渐进绘制的列表追上之后新增几项即一次画出，不会先少画一项；初始即折叠的行不设定时器；去掉 backdrop 模糊与 `transition: all`；瀑布图屏幕外的行不排版。

### 2l. 全局性能复查（D120）
- **聊天首个回复**：记忆召回的计数改在回复之后、作为一次写入完成，首个请求前不再等待磁盘同步；模型连接保持十分钟，用户打字时（看板输入框停顿时发出 `typing`）提前建立到最近用过的服务器的连接，免去 TLS 握手。
- **中枢**：任务启动的账本事件合为一次写入一次同步；同一进程的运行时共用一个已打开的 Vault 与一份解析好的模型目录；审计日志每条消息只记一次（开始、轮次结束、运行结束不再重复整段内容）。
- **看板服务**：首页快照只写各平面在飞的身份与步骤，不再携带正在写的全文；聊天视图和任务故事按其读取文件的状态构建一次、同一 NyPi 主目录的所有页面共用（作为看板 `ReadCache` 中的视图，D121：构建时逐一记下读过的文件，包括工人直接写入的 `report.md`、工作区笔记与会话文件；不同主目录互不共享）；会话按文件状态只解析一次；审计时间窗按读取时记下的偏移直接定位（每 256 行一个标记，行数跨追加累计，标记记的是其前最新的时间，乱序写入的行也不会漏读）；页面持有的在飞回复不会被首页快照里的简要信息覆盖，而聊天视图带来的完整回复会补全简要占位；`typing` 草稿截到 2000 字、250 毫秒内至多转发一次；原始事件只解析需要的来源；当日记录精简保存，周成本对每个过去的文件的模型调用只读一次。

### 2m. 统一读取模型与因果追踪（D121）
- **写入时传递 `trace_id`**：用户的一轮对话以自己的 `turn_id` 开启一条因果链；随后的 `chatLookup`、它唤起的 `Principal` 激活、激活启动的任务（`TaskBrief` 与账本的 `campaign` 事件）、对任务的复核激活、以及告诉用户结果的 `Stimulus` 与 `principalStimulus` 轮次都带上同一个 `trace_id`。定时任务、Webhook 材料、空闲时段与目标复核唤起的激活以自己的激活编号为根；批量复核以第一个任务的链为准，每个任务仍保留自己的链。所有新字段都是 `serde(default)`，旧日志照常读取。
- **直接交付显式标记**：`review_policy: "direct"` 的任务完成后，交给 Chat 的 `Stimulus` 带 `direct`（其在决策日志中那一行的编号）与账本任务号，读取模型按编号把这一轮挂到任务下；按时间窗与标题匹配只保留给 D121 之前、没有 `trace_id` 的旧日志。
- **一个读取模型**（`nypi-core/src/read_model/`）：看板、`inspect_system`、记分卡与 `nypi trace` 共用同一套因果图（`traces.rs`：先按记录写明的链接，链接缺失时按记录自己的 `trace_id` 归链）、同一套费用统计（`economics.rs`：Chat 取轮次日志，`Principal` 取决策日志，Worker 取审计日志中 `agent` 来源的模型调用）与同一个缓存命中率定义：`cache_read / (input + cache_read + cache_write)`（`usage.rs`；`nypi-board-proto` 与页面的 `cacheHit` 写法相同，并有测试保证一致）。`nypi trace c-…|a-…|t-…` 打印该轮、激活或任务所在的整条链。
- **`ReadCache` 由调用者持有**：审计文件的裁剪记录、时间窗标记、各文件的模型调用、从整个文件得出的结果（如会话步骤）与看板共享视图不再是进程级全局缓存，而是看板、对话（Chat 的查询与 `Principal` 的复核）或命令各自持有的实例，随其释放；按主目录、类型与名称隔离，文件消失或两小时未用即释放，每类最多 96 个文件或 64 个视图（最久未用先出），从文件得出的结果按保留内容以 48 MB 为上限（D135）。
- **页面**：任务与激活页只有运行卡片跟随实时流，故事中未变的步骤保持同一对象；瀑布图的提示框随鼠标移动时不重绘各行；Live 的轨迹刷新键改用最新轮次的编号（原先在满 200 轮后不再变化）。

### 2n. 独立看板包与事件驱动同步（D122）
- **独立的 `nypi-board` 包**：看板服务（约 1 万行）从 `nypi-cli` 移入独立库，依赖顺序为 `nypi-hub` <- `nypi-board` <- `nypi-cli`。`nypi-cli` 只负责运行它：页面文件仍由 `nypi-cli/build.rs` 从 `crates/nypi-cli/assets/board/` 内嵌，连同 supervisor 是否安装与存活的探测，以 `Host` 交给看板；Hub 心跳由看板直接从 `nypi-hub` 读取。各常驻进程的属主专用套接字统一由 `nypi_hub::owner_socket::bind` 绑定。构建脚本无需改动。
- **写入提示代替轮询**：各平面写下看板展示的记录（Chat 轮次、激活步骤与索引、`principal/status.json`、决策、账本事件）后调用 `board_link::committed`，经该主目录 `Desk` 的有界队列发出 `Report::Committed { log, ids }`（D127）；队列满即丢弃，绝不阻塞运行。看板据此立刻刷新相关的实时流（聊天、该激活、该任务的故事）与首页；实时流自己的文件检查只为其他进程所写或提示丢失兜底：由 Hub 托管时每 30 秒，独立运行时每 5 秒。
- **增量轨迹推送**：带 `traces=1` 的实时流会收到 `traces` 事件，只含变化的轨迹摘要（完整、经 `Board::scrub` 脱敏），以及已消失但未过期的轨迹 ID（如在飞的轮次变成正式记录）。看板为所有页面只读取一次（168 小时窗口，提示、Chat 轮次起止或文件变化后 250 毫秒），与上次比较后只发差异；流落后时发 `resync`。
- **页面不再整表重取**：Live 视图去掉 `tracePace`，打开时读取一次轨迹列表，此后在页面的轨迹索引（`lib/traceIndex.ts`）中按 ID 与轮次原地更新，未变的摘要保持同一对象；仅在实时流重连或 `resync` 时重读。Traces 页把同样的变化叠加到按筛选读到的列表上（不再满足筛选的移出、新的按时间插入），只有在搜索词可能匹配新轨迹时才重读。
- **看板的话直达会话**：看板的 `say` 与 `typing` 起初走看板持有的一条 Hub 连接，D127 起在 Hub 进程内经 `Voice` 直接进入 `PrimaryStream`，不算作“有人在看”，因此无人看到的结果仍会通过通知箱送达。

### 2o. 统一协议外壳与看板契约校验（D123）
- **一个协议外壳**：`nypi-hub/src/shell/` 取代原来各约 600 行、彼此重复的 `rpc.rs` 与 `chat_loop.rs` 两个循环。命令解析与响应格式（仅在有数据时带 `data`）、审批的显示与关闭、提醒与记忆提示、草稿（按线程的前端发布）、加入应答、斜杠与 `!` 命令的结果、反思与非用户提示的排队，都只在 `shell/mod.rs` 实现一次；随平面而异的部分在 `Planes` 之后：单 worker（`worker_only.rs`，运行期间由运行持有 runtime，结束后交回，运行中拒绝的命令沿用原话）与三平面（`three_planes.rs`）。`rpc.rs` 只剩 stdio。一个测试把外壳的命令同时发给两种平面，要求回答完全一致。
- **生成的看板类型**：`nypi-board-proto` 只在测试中派生 `ts-rs`（发布依赖仍只有 serde 与 serde_json），`cargo test` 生成 `nypi-board-ui/src/api/generated.ts` 并在其过期时失败（`NYPI_BLESS_CONTRACT=1` 重新写出）；`types.ts` 只做转出口，不再手写镜像。
- **黄金样例**：`contract/golden.json` 覆盖 `Now`（全部收件箱类型）、全部 `LiveEvent`、`Action`、`Step`、`StoryStep`、轨迹与聊天轮次等；Rust 必须原样读写并覆盖每个枚举标签，`golden.ts` 经 `satisfies` 交给 `tsc` 检查，vitest 用页面自己的代码处理它，`scripts/check-macos-contract.sh` 让 NyPi.app 的 `BoardWire.swift`（仅 Foundation）读写它。
- **收件箱键由 Rust 给出**：每个收件箱项携带 `key`（来自 `InboxItem::key`，缺失时仍可读取），页面确认与 NyPi.app 通知都用它；告警自身的记录号改名为 `record`。

### 2p. 核心模块拆分与进程级状态回收（D124）
- **Inspector 拆为门面加四个部件**：`inspector/` 下审计写入 `audit.rs`、提醒与最近提醒 `alerts.rs`、判定位置 `judge.rs`（本地场所与路由目标各自的 `guard.rs` 守卫与 `policy.rs` 审批策略）、审批门 `approval.rs`（审核员与用户提问），各持自己的状态；守卫、审核员、用户的唯一顺序仍集中在 `mod.rs`，`nypi_core::inspector::*` 对外不变。
- **Chat 按信息隐藏拆分**：`chat/` 下纯逻辑独立成模块：`marker.rs`（交接标记与流式过滤）、`history.rs`（Chat 自己的历史、去工具轮、分段裁剪、交给 Principal 的对话切片）、`log.rs`（`chat/turns.jsonl` 记录与读取）、`render.rs`（系统提示、`<runtime_status>`、转达内容）；`turn.rs` 负责两段式回复、查询与转达，`mod.rs` 只留 `ChatHandle` 与输入排序循环。D114 的各项不变式不变。
- **Runtime 装配两条显式路径**：压缩 `compactor.rs`、每轮准备与提示来源 `preparation.rs` 独立；`assembly.rs` 先搭共同底座（设置、会话、Inspector、沙箱、账本、场所），再按 `Engine` 装配：`Model` 拿到全部工具、技能、命令工具、专家与 MCP；`Acp` 只装 Fabric 会提供的设备工具、`on_device`、金库与 `http_request`，沿用会话 runtime 的模型目录（`ModelRegistry` 克隆共享同一份目录，修改时才复制），不带 MCP、技能、专家与记忆，也不压缩。任务池不再靠 `connect_mcp` 之类的旗标跳过。
- **进程级表只留在用的条目**：按主目录或路径分的锁与连接改由 `shared::SharedByKey` 持有（弱引用，最后一个持有者释放即清除）：审计目录锁、文件编辑锁、打开的金库、看板连接。最后一个 `BoardLink` 释放时，排队的 `bye` 写出后连接关闭、后台任务退出、socket 移出表；无人持有的 JSONL 折叠在其目录消失时释放，超过 64 个按最近使用淘汰；预热的模型服务器 30 分钟未用即移除。其余 static 均为构建后不变的内容（正则、内置目录、发布公钥、探测结果）。每个主目录也只共用一个 `LiveScrubber`（`shared::live_scrubber(home)`），不再各处自建。

### 2q. 安全边界加固与在线正确性修复（D125，Wave 0）
- **远端管理命令按解析后的命令判定**：`protocol::admin_allowed` 只是按词的初筛；真正的关口是 `nypi-cli/src/admin.rs` 的 `carried`：`hub_use` 对每个命令与子命令穷举分类，命令行不得带任何运行类旗标（`--no-session`、`--all`、`--model`、提示词……），`secrets set` 必须带上在节点上读取的值，绝不读取 Hub 的标准输入；错误经 `errln!` 输出。`specialists --no-session run`、`schedule --all tick` 这类夹带被拒绝（退出码 2）。
- **脱敏收口**：`Inspector::after_tool_call`（D129 起为 Inspector 的观察者 `ToolObserver::finished`）作为每次运行的第一个钩子，对每个工具结果（文本与 `details`）脱敏，`bash`、`read`、`mcp__*`、命令工具一视同仁；`AuditWriter::write` 与 `SessionStore`（`scrub_with`）写盘前脱敏；外部专家的进度、答案与 `runs/<id>.log` 流式脱敏（外部专家已于 D129 退役）；无凭证的 `http_request` 响应同样脱敏。记录在序列化之前按值脱敏（`scrub_value`/`scrub_json`、`Board::scrub`），含换行、引号、反斜杠的机密（如 PEM 私钥）不会因 JSON 转义而漏网，也不会把记录弄坏成 `null`。`memory`、`self_prompt`、`goals` 与 `http_request` 的 URL/请求体拒绝原始机密；`find_secret_hit` 检查每一处 "bearer"；Bedrock 的 AWS 密钥加入提供方凭证表（D126 起为 `auth::provider_env_vars`），不再传给子进程与编码代理。
- **审批只按自己的 ID 关闭**：主 Worker 结束不再批量清空 Shell、泵、Telegram、终端与 TUI 中的待答审批，`Beside` 任务与后台专家的问题照常可答，只有 `Approval::Closed`（作答、超时或提问方停止）才关闭它。
- **Principal 状态与迁移、更新**：`supervisor` 与 Hub 迁移都通过 `principal::saved_status` 读取（只认存活进程的活跃/挂起/排队激活）；迁移在目标回复 `Have` 之前不做任何改变；节点把进行中的 ACP 会话计入运行中（`acp:<id>`）；`supervisor` 后台异步检查更新、停止子进程 10 秒后 SIGKILL、`down` 按 PID 文件停掉看板与中继、刚启动的 Hub 宽限期内不跑兜底轮次；`NyPi.app` 在 `run/update-pending.json` 十分钟内不自启服务。
- **其余修复**：Briefing Pack 读尾部时切在多字节字符中间不再丢光；新主目录首个 `chat` 视图立即发送；路径段不再把 `+` 解为空格；令牌链接跳转只到看板自身路径；看板读取失败返回 500；任务故事的调用下标与批量审阅的退回归属修正，任务故事按 D121 拆分用量（`usage`）；合并批次保留账本 ID；三层 Shell 的提醒都带 `at`、`!` 命令带焦点、审阅后释放暂存报告；中继按 16 KiB 分片转发、WebSocket 分片间允许 Ping/Pong；评测 `--three-planes` 计算真实引用并强制 `tasks.defaultRunner: native`；`NYPI_GIT_SHA` 随每次提交更新；CI 增加看板页面检查与 `NyPi.app` 契约检查。

### 2r. 基础层统一（D126，Wave 1）
- **`nypi-vault` 成为纯存储层**：不再依赖 `nypi-agent` 与 `nypi-ai`。`vault_*` 与 `asset_manage` 工具移到 `nypi-core/src/tools/`（`vault.rs`、`assets.rs`），直接持有 `Protected`，去掉 `ReadGuard` 回调；Chat 查询缩短等待改由 `ToolContext::wait_at_most` 传递，不再把 `queryWaitMs` 塞进模型参数；存储层只通过自己的 `Embed` trait 使用向量来源（`nypi_core::embedding` 适配 `nypi-ai`）；记忆与金库索引共用 `ranking.rs` 的 BM25 + 语义混合；删除无人调用的 `VaultIndex::embed_missing`。居中校准成为可组合的 `Centered` 包装，Gemini 与 OpenAI 兼容端点一视同仁（端点向量也归一化），校准语句归存储层所有；引用带 `/centered`，居中与未居中的向量永不互比。
- **JSONL 统一且崩溃安全**：折叠器由状态类型的 `LogFold` 决定，缓存键为规范化路径；每次追加都持有该文件在进程内唯一的写锁（`SharedByKey`，随最后持有者释放），删除各存储无效的实例锁；`Folded::append_with` 在锁内读后追加（决策日志序号、资产 upsert）；`chat/turns.jsonl`、`stores/activations.jsonl`、`portrait.jsonl`、`dmn/passes.jsonl` 改为折叠读取（`Records<T>` 共享快照），`DecisionJournal::last_seq` 零拷贝；按行切分后再解码，被截断的多字节字符只损失本行；`Position`（偏移、inode、末尾 64 字节）同时用于读模型缓存与审计尾随；设置、信任、设备注册表、对话历史、Principal 状态改用唯一临时文件名原子写（`atomic.rs`，读改写用 `atomic::update`）。
- **`nypi-ai` 单一请求管线与单一重试**：五个适配器都经 `transcript::prepare`：领头系统提示永不改写；中途更新只在有对应角色的线路（Chat Completions 的 `system`、Responses 的 `developer`）且目录标明支持时原地发送，其余（Anthropic、Bedrock、Gemini 与未验证模型）作为 `[System update]` 用户轮，且绝不插入工具调用与结果之间。`post_json` 只发一次，不再暗中重试；`Retry-After`/`retry-after-ms` 以统一格式带出，由 `retry::retry_delay`（`RetryState` 与 `retry_assistant_call` 共用，含溢出保护）按上限采纳；溢出判断计入缓存写入；`supportsTemperature` 统一执行；Bedrock 的 Claude 模型从 Anthropic 目录继承 `Compat`，思考预算统一为 Pi 的表；SSE 读取、失败收尾、工具 ID 规范化合并到 `providers/common.rs`。`AuthSnapshot` 一次读取 `auth.json`（变更才重读），环境文件按主目录登记并在修改后生效，不再跨主目录串值；`PROVIDER_ENV_VARS` 为唯一表；合并后的模型目录按文件路径、修改时间与长度缓存（至多 4 份）；预热只针对最近一次请求的服务器。
- **`SlotId` 实时模型解析**：八个模型槽位（D149 去掉了手动复盘的槽位）由 `LiveSettings::resolve(slot, registry)` 沿同一回退链解析（查询→对话，审查员→规划，规划与各类旁路→工作）；Chat、查询、Principal、审批审查员（不再冻结回退模型）、画像、观察者（实时跟随 `thinking.model`）与 `refresh_live`（覆盖全部槽位）都走它。
- **`ProcessStatus<T>`**：`run/` 下的 `hub.json`、`supervisor.json`、`board.json`、`node.json`、`relay.json`（旧 `relay.pid` 仍可读以便停止）统一为 `{ pid, started, …}`，经唯一临时文件原子写入且仅本人可读，进程在内存中修改自己的记录再整体写出，修复 `node.json` 读改写竞争导致 supervisor 误启第二个节点；`NyPi.app` 按 `supervisor.json` 内的 `lastRound` 判断存活，与 Rust 一致；仍兼容 D100 之前的 `daemon.json` 停止回退。
- **模块归位**：`update.rs`（现 `nypi-cli/src/release.rs`）与 `scorecard.rs`（现 `nypi-cli/src/scorecard/`）移出 `nypi-core`，默认仓库随 `UpdateSettings::default_repo`，`ScorecardSettings` 留在 `config.rs`；`export_html.rs` 由运行时调用，留在核心；`nypi-node` 只启用实际用到的 Tokio 特性；`nypi-cli` 去掉未用的 `nypi-hub-proto`。

### 2s. 看板内嵌托管与读模型/实时流收敛（D127，Wave 2A）
- **方案 B 内嵌托管**：`nypi hub run` 启动时在独立的 Tokio Runtime 上同进程托管 `nypi-board`（`nypi-hub` 声明 `board_host::HostedBoard` / `Voice` 特征，`nypi-board` 实现，`nypi-cli` 注入，保持严格单向分层且隔离重查询 CPU 负载）；彻底取消同机进程间的 `board.sock`、`talk.rs`（`hub.sock` 发言连接）、`board-public.sock`（入口浏览器由 `HostedBoard::serve_public` 进程内直交）与 `supervisor` 的第四个独立 `BOARD` 子进程。无 Hub 时运行 `nypi board` 仍可作为只读与设置/提示词恢复兜底。
- **结构化 Flight 与统一追踪器**：新增 `nypi-core/src/flight.rs`（`FlightTracker` + `FlightMeta` 显式携带 `turn_id`、`task_id`、`activation_id`、`trace_id`、`origin_kind`、`brief`），Chat、Principal、Worker 共用同一追踪器；删除 `nypi-board/src/hub.rs` 原始 `RuntimeEvent` 二次解析、旧 `LinkUp::Plane` 与死事件 `LiveEvent::Delta`。
- **读模型去重与增量推送**：删除 `Board.day`/`day_slim`/`Board.slow`，首页与拓扑统计统一走 `ReadCache::audit_scan` + `Economics::over`（首页的当日统计已由 D147 删除，只按行取告警，见 2al）；`traces::detail` 复用 `Store`/`Act` 与 `kept_story` 消除 O(A×N) 重扫；`feed::follow` 按变更 ID 增量重算轨迹；`TaskRecord::standing` 与 `Schedule::next_fire` 统一状态与下次触发计算；SSE 新增增量 `LiveEvent::ChatTurns`，页面专属流过滤无关广播，磁盘/节点鉴权下沉至 blocking 池并增加 HTTP 请求头超时。
- **前端与 NyPi.app 瘦身**：移除 60fps `JSON.stringify` Zustand 选择器，改用结构化 ID 衔接在飞回复与落盘轮次，按 HTTP 403 判定 CSRF 过期并补齐 worker/tool 序号缺口检测；`BoardWire.swift` 移除旧 `derivedKey()` 手算兜底，`Notifications.swift` 增加断连重连防重发迟滞。

### 2t. 记录类型化、终端状态统一与 Hub 隐式状态收口（D128，Wave 2B）
- **Hub 出站记录全面类型化**：`nypi-hub-proto` 成为 Hub 发出的全部记录的完整模式（`Record` 携带 `module`/`lane`，`FromHub` 覆盖 `response`、`agent_settled`、`chat_settled`、`approval_request`、`join_request` 等全部协议记录，运行事件由读取方定型，未知记录保留为 `Unknown`；仍兼容旧的 `daemon_refused` 与显式 `data: null`）。shell 直接产出类型化记录，pump、jobs 与 Telegram 频道在进程内按枚举匹配，记录只在离开进程处序列化一次（`records::Outgoing`），运行结束时携带 `RunOutcome`，`Jobs::job` 不再对序列化行做子串扫描；`link.rs` 在边界一次解析并统一用 `ToHub` 发送；只发言的连接（`follows: false`）不再订阅记录流；`tool_summary` 合并到 `inspector::call_summary`。
- **CLI/TUI 共用对话状态**：新增 `nypi-cli/src/conversation.rs`，行模式与全屏 UI 共用同一个 `Conversation`（回显抑制、审批队列、回复中/工作中/审阅中状态、斜杠命令解析）：TUI 现在识别 `review: pending`、显示旁路任务的答复、审批等待时斜杠命令照常生效；`/admit`、`/refuse` 在任务运行中也立即生效（Hub shell 同步修正）。`nypi`、`nypi send`、`nypi attach`（支持 `--tui`/`settings.tui`）与 `--on` 统一走 `Link::reach`（本机 Hub 优先，否则经个人节点连接所属 Hub）；`needs_own_runtime` 纳入 `-c/--continue`、不再误判 `--mode text`；`.env` 加载集中为 `settings_with_keys`；删除 `run_once.rs` 中无用的 `_show_thinking`。
- **去除进程级隐式通道**：`ADMIN_RUNNER` 改为显式传入的 `protocol::Admin`（本机套接字与个人节点共用 `Admin::answer`），`channels::RUNNING` 改为 Hub 交给各通知器的 `notify::Outlets`（Hub 内不再另建只发不收的 Telegram 通道，聊天列表每次发送时读取，删除无用的 `Channel::ask_approval`，Telegram 通知在主循环之外发送），`HANDING_OVER` 改为 Hub 与其全部运行时共享的 `runtime::HandingOver`。
- **并发与轮询修正**：频道转述按交换逐一跟踪（由 `Port` 发出的命令识别，不再依赖 `"ch:"` 前缀和单一布尔量），修复频道会话吞掉定时任务结果的竞态；`bridge::available` 以真实连接判断，不再被残留套接字误导；去掉 `std::mem::forget`；定时目标回顾并入 `scheduler.rs`（`Order::GoalReview`）；终端内 Hub 关闭时终止 watchdog/scheduler 任务；`pairing::locked` 改为进程内轮次锁加限时记录锁，超时拒绝写入而非无锁写入，Hub 在 `spawn_blocking` 中执行；加入请求等待、浏览器请求告知、注册表变化与备用副本同步改为进程内信号驱动（仅保留针对其他进程写入的低频兜底）；`direct.rs` 的网关查询移入 `spawn_blocking`；Principal 的唤醒策略移入 `nypi-core/src/principal/handed.rs` 并实时读取设置，`Sourced` 完整解析 `note`/`why`，来源名称随 `RunSetup` 按次传递，重叠的用户 shell 命令各自保留取消令牌。
- **节点重连与 MCP**：等待设备回应的请求（取消、目录上下文、更新）登记在节点注册表并经设备当前链路收发（Hub 与节点两侧），中继→直连切换不再丢失；探测等待改为信号；`nypi-node-proto` 的 `mcp_server` 改为类型化的 `McpServerConfig`（线上 JSON 不变）；`nypi mcp-bridge` 改用 `reqwest` 正确解码分块传输与数字状态码，仍只访问 `http://127.0.0.1:<port>/mcp`。

### 2u. 执行模型收敛（D129，Wave 3A）
- **代理内核纯化**：`nypi-agent::Agent` 只保留 NyPi 自己的进程内回合循环，删除 `ExternalLoop`/`is_external`；工具调用前后两种角色分开：门（`ToolGate`，即 Inspector 的守卫、审查员与用户）在调用前可拒绝，观察者（`ToolObserver`：Inspector 脱敏、账本记录、`[tN]` 引用）只跟踪已放行的调用并可改写结果，ACP 不再靠比较指针剔除 Inspector。每次运行在一个 `RunScope` 内进行：取消范围由准备者通过 `AgentHandle::begin_scope` 开启，从运行前的压缩一直覆盖到所有请求、重试与催促（删除 `new_abort_scope`/`abort_next_run`），同时携带运行的焦点，经每次调用的 `ToolContext` 与每道门传递；同时打开的工具调用共用一个批次令牌。`ToolOutput::terminate` 的注释与 `batch_terminates` 一致。
- **运行时驱动与单次运行请求**：`Runtime` 的回合由 `Driver` 驱动（`Model` 或 `Acp(AcpWorker)`，后者驱动同一个句柄、记录与观察者，自行开闭回合）；一次运行的全部参数（任务 id 与返工轮次、标题、工作区、目标、激活、追踪、焦点、思考级别、来源）改为随运行传入的 `RunRequest`，运行结束即清空，运行期间对运行时的临时改动（受信设备目录的技能、专家与设置，请求的思考级别）结束时还原，删除 `set_focus`/`set_workspace`/`set_campaign`/`set_trace`/`set_run_thinking`/`preassign_task`/`preassign_title`/`set_origin` 八个设置器。
- **任务池与稳定任务 id**：`WorkerEvent` 扁平化（`Runtime`/`Started`/`Settled` 各自标明所属任务池任务），任务池的每个任务都在会话旁的独立运行时中执行（去掉“自有通道”与换项目新会话规则）；一个任务在 `continue_task` 的各轮返工中保持同一个 `TaskId`（账本新增 `reopened` 事件与 `round` 字段），删除 `key_of`/`ledger_task` 双 id 换算，旧账本与旧激活记录中的 `ledgerTask` 仍可读取。
- **单一本机节点与按调用的焦点**：每个运行时只建一个本机节点（`device::local_node`），同时服务本目录与本机其他目录，按调用所在目录创建工具（`create_device_tools` 与 `create_own_tools` 分开），守卫缓存只保留最近 32 个目录；`Place` 不再持有焦点，`Chat` 的只读查询携带用户焦点并在目标处判定，不再改写参数；`Inspector::allowed_unasked` 与正常放行走同一条判定路径（含 `on_device` 解包）。
- **Chat 状态枚举与死代码清理**：`Chat` 的七个标志合并为一把锁下的一个状态（空闲、回答中、查询待发或进行中、转述中，以及用户焦点）；删除后台委派与竞速（`Background`、`Race`、`WaitPredicate::AnyOf`、`reported` 脉冲、`allow_background_delegation` 与看门狗相关分支；D150 起等待只认定时任务，旧行里的 `on` 不再读取），删除无订阅者的 `thought` 脉冲（观察者的提醒写入审计记录，看板同时读取新旧两种形式），删除无限增长的 `Started` 集合与 `Chat` 的 `RunSettled` 回退订阅；守卫与审批策略共用一份 shell 写入判定（`inspector/shell.rs`）；`http_request` 每个工具复用一个客户端并用 `reqwest::Url` 解析主机。

### 2v. 组网层独立与 Hub 大模块拆分（D130，Wave 3B）
- **独立的 `nypi-mesh` 包**：本机身份、配对与加入、直连选路、直连地址与端口映射、mDNS、WebSocket 传输、中继、Hub 状态差量复制与热备提升、属主专用套接字从 `nypi-hub` 移入 `nypi-mesh`。它只依赖 `nypi-vault` 与 `nypi-node`（`cargo tree -p nypi-mesh` 中没有 `nypi-ai`、`nypi-agent`、`nypi-core`），只声明自己用到的 Tokio 特性；中继、节点与热备不再与运行时一起编译。`nypi-hub`、`nypi-board`、`nypi-cli` 直接使用 `nypi_mesh::…`，`nypi-hub` 不做转发导出，并去掉了只为这些模块引入的依赖（`httparse`、`ring`、`webpki-roots`）。
- **设置边界**：`nypi-mesh` 不读设置文件，所需的值由 Hub 在一处传入（`nypi_hub::mesh`）：`MeshSettings`（入口、`envFiles`、强制接管前的等待时间；节点每次连接前重新读取）与 `RelayConfig`（逐一列出 `RelaySettings` 的每个字段）。`promote` 与 `force` 显式接收本机设置；判断 D93 之前的旧 Hub 改为看 `run/hub.json` 是否存在。
- **底层下沉到 `nypi-vault`**：`Paths`、`expand_home`、`real_path`、`lexical_path`（`home.rs`），`ProcessStatus` 与 `process_alive`（`process_status.rs`），以及 `RoundLock`（`round_lock.rs`）移入 `nypi-vault`，`nypi-core` 原路径再导出，运行时与组网层指向同一份文件布局，`Protected` 的判断不变。
- **`nodes.rs` 拆分**：设备注册表拆为 `nodes/mod.rs`（已知设备、当前链路、`DeviceLookup`）、`link.rs`（一条节点链路从问候到结束、节点套接字）、`routing.rs`（调用、取消、目录询问与更新都经设备当前链路收发，按名称持有设备的 `ByName`）、`acp.rs`（ACP 会话与 Fabric 请求，会话属于注册表、跨链路保留、未知会话回 `acp_close`），测试按同样边界分为 `nodes/tests/`。
- **`daemon/` 整理与结构化停止**：机器与浏览器接入的接线（直连监听、直连地址、mDNS、入口注册、浏览器加入请求）移入 `daemon/network.rs`，作为一个任务整体随服务丢弃；内联测试移入 `daemon/tests.rs`。Hub 服务启动的一切都随服务结束（无论停止还是移交）：频道改用服务自己的令牌（移交不会取消 `shutdown`，此前 Webhook 端口与 Telegram 轮询会在移交后继续运行），界面连接与 `run/nodes.sock` 上的节点连接由接收它们的任务持有，节点链路的写入/心跳与入口注册的心跳写入随所服务的对象一起丢弃；只有机器已建立的链路仍由 `LivePeers` 关闭，因为迁移自身的链路必须在服务结束后送出 `released`。新增测试覆盖停止后界面与节点被释放、移交后频道停止。

### 2w. 底层、核心与三平面加固（D131，Wave 4A）
- **P0：Chat 查询结果脱敏**：第二阶段查询代理（`lookup_agent`）以 Inspector 作为观察者（仍然没有门，读取照旧不等待审批），每次读取的结果先经脱敏，再交给查询模型、看板的在飞流与上交 Principal 的材料；新增回归测试覆盖机密库中的机密出现在本地文件时的三条去路。
- **组网层（`nypi-mesh`）**：`.jsonl` 只有在仍是同一个文件（同一 inode、旧末尾字节一致、副本为其前缀）时才按尾部追加同步，否则整文件同步，整体重写的 `vault/.index.jsonl` 永远整文件，热备副本不再被“变长的重写”损坏；提升时 `settings.json` 原子写入、先保存 `instance.json` 再删除热备，追加先 `sync_data` 再写清单，单批最多 1,000,000 个文件、4 GiB；已答复的加入请求保留到加入方取走或过期，只有未答复的计入三个等待名额；UPnP 改用普通 TCP + `ws::read_head`，只接受私有 IPv4 路由器（不跟随重定向、256 KB、3 秒），`reqwest`、`hyper`、`h2` 从 `nypi-mesh` 移除（`cargo tree -p nypi-mesh -e normal` 从 343 行降到 158 行）；`ws::into_stream` 的读取任务随写入端结束；中继 `relay/state.json` 原子写入，`/_nypi/hub` 计入按地址限流且最多同时验证 4 个注册，随机源失败时直接停止而不是发出可预测的令牌。
- **存储与节点（`nypi-vault`、`nypi-node`）**：`process_alive` 不再把 pid 0 或溢出为负数的 pid 当作存活；机密库、笔记、附件与 vault 索引统一经 `atomic` 在文件写锁下整写，首个主密钥用硬链接发布、并发首次使用得到同一把钥匙，安装新密钥以改名替换而非先删后写，`LiveScrubber` 打不开机密库时保留上一份脱敏器并在 5 秒后重试；日志写锁、轮次锁、`Devices::of`、实时脱敏器、看板 `Desk`、已打开的 vault 与审计锁都按 `real_path` 作键（`nypi-ai` 位于 vault 之下，用同规则的本地函数）。节点：被丢弃的调用移出运行表，重复的运行中调用 id 直接拒绝且不写日志，日志文件权限 0o600 且每条同步；链路编号与“当前链路”在同一把锁下设置，服务被丢弃时也会清理；同一 ACP 会话 id 再次打开会停止先前的代理；Fabric 端点销毁时结束其连接（空闲 120 秒上限），会话随机数不再回退到可预测值。
- **代理内核与模型适配（`nypi-agent`、`nypi-ai`）**：必填参数传 `null` 视为缺失；丢弃运行中的 `Agent::run` 会清除 `running` 并结束工具批次；带服务器等待时间的 413 仍判为上下文溢出；Bedrock 拒绝超过 16 MiB 的事件帧并按模型能力钳制思考级别；Gemini 3 之前的工具图片留在函数结果所在的用户回合；OpenAI 兼容服务器是否本地按解析后的主机判断；两个包只声明用到的 Tokio 特性。
- **核心与三平面（`nypi-core`、`nypi-eval`）**：任务池先登记任务再启动运行，瞬间结束的任务不会丢失复核或永久占用 `tasks.maxConcurrent` 名额；批量复核中途失败时，未处理的兄弟任务重新复核而不是当作已接受，Principal 队列满时被挤掉的结算任务会释放并告知用户；审查员的任务上下文在 `begin_run` 设置（续跑也一样）、`end_run` 清空；本机另一目录中的编码代理按其工作目录判定；ACP 并行工具调用在全部结束后一起收束回合，未完成调用经观察者结束，未经询问即被拒绝的调用立即取消 Fabric；递归删除的路径加引号也会触发审批；为其他位置保留的判定器最多 32 个；迟到并入的消息保留各自的焦点，中止的首条回复或转述不再保留或当作正常回复；`self.md` 每轮重新读取；委派的子运行时继承模型目录、实时设置、代理宿主与迁移标志；任务池运行时不再启动画像维护；ACP 运行不再同步 NyPi 的转录；落盘前先释放热锁；评测的三平面状态在任一任务失败时判为失败，小上下文场景不再重复构造运行时。

### 2x. Hub、命令行、看板与 macOS 应用加固（D132，Wave 4B）
- **P0：加入等待限长**：机器在等待用户答复加入请求期间发来的数据只读入 512 字节的固定缓冲并丢弃，累计超过 4 KB 或链路结束即放弃该请求，未准入的对端不能再用一行不换行的数据耗尽 Hub 内存；新增回归测试。
- **Hub 迁移与停止**：迁移与退位由一个移交状态（空闲、迁移中、退位中、已迁移）在同一把锁下串行化：退位期间不开始迁移，迁移中听到更高的纪元会放弃迁移（告知目标 `abandoned`）并只退位一次，在工作停止后与发送 `released` 前各检查一次；迁移遵守其链路的停止令牌，热备复制等待应答最多 10 分钟。正常停止也会停下会话线程与作业，除迁移自身外的机器链路随服务结束，`run/links.json` 在锁内整写，Telegram 桥接套接字随频道关闭；节点注册表中等待的调用、询问、更新与 ACP 打开在其 future 被丢弃时清理，被并发替换的链路会收到“已断开”。线程结束前先停止用户正在运行的 shell 命令；Principal 已不再持有的空闲激活一分钟后释放；`/skill:` 与 `/mcp:` 展开保留消息的焦点。
- **记录与终端**：不区分事件类型的读取方以 `PlainEvent` 读事件，解析失败的协议记录仍归为 `Unknown`；`chat_settled` 增加 `lookup`，终端在两阶段查询期间保持“回复中”；行终端与全屏界面实时显示加入请求及其结果，不带代码的 `/admit`、`/refuse` 答复最早的一条；自己发出的提示按去空白后的文本匹配、最多保留 32 条，被拒绝或越过的不再卡住回显队列。
- **频道与通知**：跟随会话的频道（Telegram）独占查询的第二条回复与它已流式发送的转述，不再重复作为通知发送；Telegram 通知只有在 Bot API 接受后才算送达，否则留在发件箱重试；`chat.review: "off"` 时任务池任务的结算即为结果，`nypi send` 与 Telegram 的输入状态得以结束；所有通知写入发件箱前先经该主目录的 `LiveScrubber` 脱敏，通知器复用一个 HTTP 客户端，入站 Webhook 的解码与写入在阻塞线程池执行，其连接随频道结束。
- **程序与常驻服务**：Hub 的日志在其内置看板启动前打开；内置看板在 `run/board.json` 中标记 `hosted`，另一个正在启动的 Hub 或一次迁移都不会把它的 pid（即 Hub 本身）当作独立看板去终止；监管进程在用 SIGKILL 结束卡住的服务后先回收或等待（最多 5 秒）再启动替代者，避免套接字与端口冲突。
- **看板服务**：飞行结束却没有写入记录的用户回合不再在追踪中显示为“运行中”，落后的追踪流整体重发；Principal 转述的飞行按来源类型与激活 id 归位；被丢弃的 `PlaneReporter` 以取消结束其飞行；没有流在跟随时不再每 2 秒读盘计算首页快照（首次读取时现算）；看板停止或读者离开时实时流立即结束并释放观看者，报告任务随看板结束；不存在的 `/assets/` 文件返回 404；准入、确认与加入答复中的文件读写移出异步线程；随机源失败时拒绝建立会话；`board.token` 始终为 0o600；按 `Contents/MacOS/NyPiApp` 查找 NyPi.app；`nypi-board` 去掉未用的 `nypi-hub-proto` 并收窄 Tokio 特性。
- **页面、NyPi.app 与 CI**：用户停止的回复立即消失而不是显示 8 秒“完成”；根实时流与页面流不再泄漏或重复打开 `EventSource`；协议相对链接按外链处理；首页快照的设备、目标与平面数据复用不变部分；隐藏页面转为被动流时不再重读追踪。NyPi.app 只允许 `http`、`https`、`mailto` 在外部打开（含新窗口链接），不再导航到 `data:` 地址，忽略已停止流的迟到回调，通知记录未变化时不写 `UserDefaults`，从通知横幅发出的答复在退出前最多有 1 分钟完成。CI 构建看板页面；pre-commit 钩子按暂存内容分别运行页面、契约与 NyPi.app 的检查。

### 2y. 安全、密钥、进程与防丢失加固（D133，Wave 5A）
- **Hub 退位只认密码学证明**：纪元随 `EpochProof`（Hub 私钥对其指纹与纪元的签名）传递，`Handover::step_down` 只接受 `ProvenEpoch`，它只能由该签名或固定密钥链路上的应答得到；mDNS 报文、中继的拒绝帧、未准入机器的 hello 都只是“去问一下那个地址”的理由，且次数有限。
- **一次解析、两处使用**：`Place::resolve` 统一给出设备、目录、去空白后的工具名与参数，裁决与执行读同一个结果，`" bash "` 这类写法（含经 Fabric）不再能绕过；`approval.tools` 同时匹配外层与内层工具名。
- **项目程序的信任钉扎**：`.nypi/settings.json` 中的 `commandTools` 与 `mcpServers` 只有在用户对**该目录本身**、以**当前文件内容**（SHA-256）说过 yes 时才启动，否则略去并提示运行 `nypi trust yes`；stdio MCP 服务器一律在工具沙盒内运行；任何磁盘上的 `.nypi` 都不可写，Linux 的 `bwrap` 使用真实路径、覆盖受信任目录并带 `--new-session`；`ls`、`find` 检查实际打开的目录并可随时停止。
- **机密库**：只有保存第一个机密时才会生成主密钥；钥匙串“不可用”绝不当作“没有”，密钥丢失的机密库也不会得到新密钥；条目打不开时不会清空实时脱敏器；脱敏改为单遍匹配，并识别 JSON 转义与百分号编码形式；`real_path` 正确处理缺失目录之后的链接；NyPi 写入的文件为 0600、目录为 0700。
- **更新器与进程**：清单必须就是所请求的版本，后台更新与由其他机器带来的更新只会更新、不会降级；文件名、重定向、下载与解包大小都有上限；同一时间只有一个进程改动安装（`run/update.lock`），未确认的更新不会成为回滚目标，回滚后仍在运行旧版本的进程会重启一次；`run/` 记录写明进程启动时间，绝不只凭 pid 判活或发信号。
- **节点与设备工具**：超过链路单行上限的结果在写入日志前换成有界的错误；文件工具只打开普通文件、内存有界、整写后改名；`bash` 的输出在内存与临时文件中都有上限，命令结束即返回，被丢弃的调用会结束整个进程组。
- **三平面与看板**：`Principal` 要 `Chat` 转述的内容先写入 `chat/stimuli.json`，告知用户后才移除，停止、崩溃或迁移后在下次启动补述；转述失败或对必须告知的内容答 `SKIP` 时，直接使用 `Principal` 的原话；任务简报、画像、反思、专家经验、聊天历史与用户自己的 `!command` 输出均经脱敏并以私有权限整写；看板在已有 Cookie 时也会从地址栏去掉 `?token=`。

### 2z. 协议分帧、MCP/ACP 拆分、模型传输、运行守卫与中继加固（D134，Wave 5B）
- **统一的有界读取**：`nypi_node::lines` 是唯一的按行读取实现（可在 `select!` 中取消而不丢数据的 `Lines`、一次性 `read_line`、保留 stderr 末尾的 `Tail`），用于节点链路、代理、MCP 服务器与终端（RPC 的阻塞式标准输入自行遵守同一上限）；响应体经 `tools/body.rs` 流式限量读取；`accept::accepted` 在瞬时错误后继续接受连接；未识别的机器连接总数 128、单地址 16（`daemon/door.rs`），Webhook 32，Fabric 端点 64。`child::GroupChild` 让 `npx`、`uvx` 之类包装启动的 MCP 服务器连同子进程一起结束；`AcpClient` 直接使用节点会话的行通道；`Node::update` 同一时间只有一次，且绝不打断正在进行的调用。
- **MCP（`mcp/`）**：旧式 SSE 的 `endpoint` 必须同源，重定向只在同源内跟随，密钥请求头不会外泄；响应体、SSE 事件、列表页数（32）与 `retry:` 都有上限；被放弃的请求会从等待表移除并向服务器发送 `notifications/cancelled`。`http_request` 在读取时即限量，先脱敏再截断。
- **ACP（`acp_worker/`）**：拆为驱动、同步翻译、启动与检查；应答之后才读到的、失败的、参数后到的未询问调用同样按 `Guard` 判断并停止任务；运行被丢弃时撤回问题与织网调用并释放代理会话。
- **模型传输**：`post_bytes` 对等待响应头也有 300 秒上限，错误正文与 SSE 事件有界；Bedrock 请求只序列化一次，窗口用尽按溢出处理并触发压缩；孤立或重复的工具结果被去除，工具调用 id 以哈希区分而不再相撞，用量统一由两个 `Usage` 构造函数归一。`web_fetch` 复用一个只认公网地址解析器（`PublicOnlyResolver`）的客户端。
- **审批分级与命令解析**：`Ask::User` 的问题审查员看不到：把凭证用于未信任的主机只由用户本人回答，无论经由哪条路径。`inspector/shell.rs` 把命令解析为真正会运行的程序再判断；`*_TOKEN`、`*_SECRET` 与 `apiKeyEnv` 指定的变量不再传给子进程；受信目录的压缩与重试数值有界。
- **会话、运行与 Chat**：会话文件经 `nypi_vault::jsonl` 读写，撕裂的一行只损失自身，压缩摘要保留原时间；`ActiveRun` 与工人的 `Reporting` 守卫保证运行被丢弃或 panic 后恢复运行时、停止心跳、结算任务并释放任务池名额（移交或停机时保持 `Running` 以便续跑）；Chat 的中止范围与回合同时开始，`Reset` 携带会话 id，旧会话的话不会写进新会话的文件。
- **中继与热备**：中继每 25 秒 ping 两端，75 秒无响应即放弃，一端结束后另一端最多再有 30 秒；文本帧断开链路，控制帧计入速率；热备文件随到随存；迁移后 `sandbox`、`relay`、`update`、本机编码代理等属于机器自身的设置保持本机原样，其余随 Hub 迁移。

### 2aa. 审计归属、多轮账本、读模型合一与看板/页面/NyPi.app 加固（D135，Wave 5C）
- **写入时即归属**：一次运行自己的审计记录（循环、线束、审批、告警、织网、看板动作、观察者思考，以及该运行引发或被递交的脉冲）在写入时带上 `taskId`、`round`、`traceId`；同一 Inspector 上 Chat、`Principal`、频道的记录不带。按会话与一分钟时间窗的猜测只用于旧日志。
- **多轮账本与报告**：`TaskRecord` 保存每次开始、续跑、返工的脉冲（`pulses`）、`review_policy` 与 `resumes`；返工时重新计数尝试次数。上一轮的 `report.md` 在下一轮开始前改名为 `report.round-<r>.md`，ACP 一轮以空答复结束时也会改名，旧报告不会再被当作新一轮的报告；返工未能开始则改回原名。`inspect_task`、`inspect_system`、轨迹与看板都以 `standing` 说明任务状态，进程已消失的任务处处显示为中断。
- **稳定的 `<portrait>`**：按类别、首次出现时间、id 排序，强化已有特征不再改变系统提示，保住前缀缓存。
- **一个读模型**：工人的故事（`story.rs`）与 `Principal` 的激活（`activations.rs`）只在 `nypi-core::read_model` 里读一次，`nypi-board` 只负责呈现；轨迹详情只扫描一次时间窗；`Principal` 的花费与调用次数按其日志中的每次模型调用计算，旧日志回退到决策日志。
- **`ReadCache`**：文件状态含设备号与 inode，等长原子替换立即可见；只保留从文件得出的结果（会话步骤、是否有未检查的改动）而非整段消息，48 MB 预算按保留内容计；小块追加合并，闲置或已删除的条目被清理；会话逐行读取，超过 256 MB 视为未读。
- **知识库只读访问**：`Vault::open_existing` 绝不创建目录，列表统一用 `note_files`，工作区笔记一律经 `Vault::read`。
- **看板服务**：读取失败按其本意作答（无法读取 500、不允许 400、不存在 404），损坏的 `settings.json` 绝不返回默认值而被“保存”覆盖，首页沿用上次读到的设置并在收件箱说明原因；`?limit=` 有上限；动作须来自看板自己的页面（`Sec-Fetch-Site` 或 `Origin`，NyPi.app 的原生请求两者皆无）；`acknowledged.json` 私有整写；连接由服务持有并随看板结束，未出示令牌的连接最多 64 个；系统图只读看板自己的主目录。
- **页面、NyPi.app 与脚本**：旧地址保留查询参数（`/activity` 到原始事件），深链接不再被滚走，空链接显示为文字、`#片段` 留在页内、`[[路径|标签]]` 内的 `[tN]` 不被改写；快捷键不泄漏处理器且只响应自己的 id，`app.json` 以独占私有草稿加改名写入，通知回调不再同步等待主队列，网页视图不打开文件面板、非 http(s) 只允许 `about:blank`；pre-commit 钩子可处理任意文件名并按本机架构编译，安装脚本精确匹配自己的路径。

### 2ab. 按因果链归属的记录、统一的请求跟踪与命令行/守护/设置模块化（D136，Wave 5D）
- **记录自带 `trace_id`**：从命令的 `response` 到最后一句话，同一件工作的每条记录（`chat_settled`、`chat_failed`、`activation_queued`、`activation_finished`、`task_started`、`agent_settled`、`task_reviewed`、`task_report` 及各任务的事件）在信封上带同一个 `trace_id`，与 `module`、`lane` 并列；没有时报文与从前一致。`ChatSettled.working` 只表示这一条回复是否交给了 `Principal` 或承诺了查询，`ChatFailed.working` 只表示这一轮是否上交，与任务池里其他任务无关。
- **一个 `ExchangeTracker`**：`nypi-hub-proto` 中的纯状态机取代了泵、Telegram、终端与 `nypi send` 各自的四套判断：一条记录属于哪次请求、哪次请求随之结束，都由它回答。定时或后台任务不再提前结束 `nypi send`、抢占 Telegram 或算错并行请求；旧 Hub 没有 `trace_id` 时按先后顺序处理；漏掉记录时放弃等待而不是永远等下去。
- **任务池处处可见、可停**：`Hello.lanes` 列出正在工作的任务，`busy` 计入它们；行终端与全屏界面的 Ctrl-C、`/abort`、Telegram 的 `/stop` 都能停掉 `Principal` 启动的任务；全屏界面的任务面板与 `/task` 显示每个任务及其工具调用。提示符不因后台任务而被扣住。
- **协议外壳**：`/abort`、`/stop`、`/task`、`/quit` 以及异步执行的命令由 `shell/mod.rs` 统一处理，两种 `Planes` 只说明“停什么、在做什么”。
- **模块化**：`nypi-cli` 拆为 `main.rs`、`cli.rs`、`admin.rs`、`dispatch.rs`；可由个人机器转交的命令只有一张表（`ADMIN_COMMANDS` / `NOT_CARRIED`）；守护进程以 `Managed` 统一管理 Hub、节点与中继，并行停止，总时长不超过一次 10 秒等待；`config.rs` 拆出 `config/{project,surfaces,tests}.rs`，远端受信文件夹的设置按 `REMOTE_TRUSTED_SETTINGS` 白名单读取。
- **日程与评测**：夏令时跳过的时刻取跳变后的第一个有效时刻；显示的下次触发与实际触发同源（`due_at`）；有 Chat 时不再发“已启动定时任务”的通知；定时任务的包装文字成为提示词 `scheduled-task`；三平面评测等到 Chat 不再欠任何话（`is_busy`），工具失败按 `tool_call_id` 归属。
- **终端、通知与文件**：`30分` 之类的时长不再崩溃，五行以下的终端可以绘制，SIGTERM/SIGHUP 时恢复终端，表情、旗帜与组合字符整体移动、删除和换行；Webhook 不跟随重定向；桌面通知在 NyPi.app 取走文件后才算送达，否则收回并改用 `osascript`；发件箱过大时压缩早已送达的旧通知；`telegram.code` 与 `telegram.json` 以 0600 整写。

### 2ac. `Principal` 运行在编码代理上，并自动回退到 NyPi 自己的循环（D137）
- **由谁运行**：`principal.runner` 默认为 `agy`，也可以是 `tasks.acpAgents` 下的其他代理、`native`（NyPi 自己的循环）或 `auto`（与 `tasks.defaultRunner` 相同）；每次激活开始时读取，改动无需重启。`principal.acpModel` 是代理自己的模型，`principal.model` 始终是 NyPi 自己循环的模型，也就是回退模型（未设则用 Work 模型）。这四项设置（`runner`、`fallbackToNative`、`fallbackCooldownSeconds`、`acpModel`）只取自用户自己的设置（`USER_ONLY_SETTINGS`）。
- **常驻程序、每次激活一个会话**（`principal/acp.rs`）：由本机 Node 在沙箱内、空的临时文件夹中启动，程序在激活之间保持运行；每次激活各开一个会话，结束即关闭，被挂起的激活保留自己的会话并在其中继续。
- **只有 `Principal` 自己的工具**（D84，`lockdown.rs`）：工具经仅限本机回环的 MCP 服务提供（随机令牌、无法猜测的服务名），每次调用都由 `AgentConfig::carry_out` 执行，先过 Inspector 的门禁，再经脱敏。代理自带工具的请求一律立即拒绝且不打扰用户；未经询问就运行的，立即停止该轮。agy 1.5.26 经 `call_mcp_tool` 调用本会话工具、以及调用前读取其 schema 文件也被认作自己的（D140，见下文 2af）。
- **不重复副作用的自动回退**（`fallback.rs`）：代理无法启动、登录、完成或违规时，尚未改变任何东西的激活在 NyPi 自己的循环中从头开始；已经做过事的则带着全部调用与结果继续，不重复执行；已由最后一次调用结束的就此结束。之后代理进入冷却（默认 300 秒，连续失败逐次翻倍，最长一小时），故障开始与恢复时各通知用户一次。关闭 `fallbackToNative` 时，该次激活失败并告知用户。
- **看板**：`Settings` 的 `Principal` 卡片（D148 之前名为 “Planning”）可切换运行者与自动回退，并说明所选模型此时是回退模型还是直接运行每次激活；服务端只接受已配置且未关闭的名称，`settings.json` 读不出来时拒绝写入。系统拓扑图与 `Principal` 卡片显示实际配置的运行者。
- **评测**：`nypi eval` 的临时主目录固定 `principal.runner` 与 `tasks.defaultRunner` 为 `native`，只测量指定的模型。

### 2ad. 看板界面整理（D138）
- **字体与文字**：全页一种无衬线字体（Inter 加系统中文字体），不再用 Newsreader 衬线体；界面文字为简洁的中文，`Chat`、`Principal`、`Worker`、`P0/P1/P2`、`Briefing Pack`、`Evidence Manifest`、`Cache Hit`、`Vault`、`Memory`、`Portrait` 等系统术语保留原名（全局履职复盘用中文名）；浅色与深色的层次重新调整。
- **安静的顶栏与手动抽屉**：顶栏只在 `Principal` 工作、`Worker` 运行或有事待处理时出现胶囊，不再有 `Chat` 胶囊与当日花费；抽屉只由用户打开，取代 D115 的自动打开与自动收起，阅读中的对话不会因此重排。
- **对话**：回复下的轨迹收为一行无边框的摘要，费用、缓存与 `Waterfall` 只在展开后出现；流式回复按到达每帧绘制、只重新解析最后一段，取代 D117 的逐词节流与淡入；发送中的气泡与对话记录一一对应；只有正在写出的内容会让视图跟随到底部，读者自己展开的内容不会，读者造成的增长会解除跟随；Live 底部不再有规划提示行。
- **任务页与分区**：任务页的 SteerBar 去掉，唯一的运行卡片紧贴页头；发件箱移到 `Health`，Specialists 移到 `Settings`；`Evidence` 中的 `report.md` 以完整 Markdown 显示并在其中标出 `[tN]`。
- **页面内部**：`useApi` 直接给出 `stale`（保留的旧答案属于之前的地址、新答案还在路上），各列表不再各自记录；Trace 与原始事件的搜索框共用一个防抖写入地址的 hook（`useDebouncedParam`）；列表滚动位置按列表与筛选保存在本标签页的会话存储中（`lib/scroll.ts`）；“何时收到、何时结束”的飞行记录归 store 所有（`FlightTimes`），重置 store 即清空。

### 2ae. ACP 会话的模型、思考级别与开启重试（D139）
- **任务也能指定模型**：编码代理的配置（`tasks.agy`、`tasks.acpAgents.<名称>`）新增 `model` 与 `thinking`，只取自用户自己的设置（随整个代理配置属于 `USER_ONLY_SETTINGS`，受信项目与远端设备都不能设置）；未设置时沿用代理自己的选择。`Principal` 只读自己的 `principal.acpModel` 与 `principal.thinking`，不读任务的配置。
- **一处设置，两种写法都认**（`acp_worker/session.rs`，任务与 `Principal` 共用）：模型若在代理 `configOptions` 的 `model` 选项中（如 `gemini-4-neon`），用 `session/set_config_option` 设置，再按最接近的级别设 `thought_level`（如 `xhigh`）；若只在 `models.availableModels` 中（如 `agy models` 列出的 `gemini-4-neon-xhigh`），用 `session/set_model` 整体设置，ID 末尾已带的级别优先，不被思考设置改回。会话名称取设置之后的实际状态（`gemini-4-neon` 加 `xhigh` 显示为 `gemini-4-neon-xhigh`），看板与日志不再显示开启时的 `-high`。代理不提供的选项只发一条警告，不中断任务（任务在运行开始时告知一次，`Principal` 每进程一次）。
- **`session/new` 短暂失败自动重试**：代理仍在运行且错误可能是暂时的（如 agy 新建数据库时被其他程序抢占导致的 `Failed to start Antigravity conversation`），最多共发送三次，间隔 250 ms、500 ms，全部计入启动超时；请求本身有误（`-32600`/`-32601`/`-32602`）、需要登录（`-32000` 或提及登录）或代理已退出时不重试。重试经过记入审计（`acpSessionRetried`）与 `Principal` 的 `acpSession` 记录（`retried`），不再因此回退到原生循环并进入冷却。

### 2af. agy 1.5.26 的延迟加载 MCP 调用，以及代理权限请求遵循 NyPi 自己的审批策略（D140）
- **两种写法一处读取**（`acp_worker/mcp_call.rs`）：代理调用 MCP 工具，或用即时名称（`mcp_<服务>_<工具>`、`mcp__<服务>__<工具>`），或像 agy 1.5.26 那样先未经询问读取工具的 schema 文件（`.../mcp/<服务>/<工具>.json`），再经包装工具 `call_mcp_tool` 调用，其输入写明 `ServerName`、`ToolName` 与 `Arguments`（大小写与分隔符不限，位于 `rawInput` 或 `arguments`；两种拼写取值不一致即视为不明）。
- **`Principal` 的锁定**（`lockdown.rs`）：`call_mcp_tool` 只有在服务名恰为本会话的随机服务名、工具在本会话列出的工具中时才算自己的工具；指向用户在 agy 中配置的其他 MCP 服务器、未列出的工具或写法不明的一律视为代理自带工具，照旧拒绝并在未经询问运行时停止该轮。schema 读取只有在类型为 `read`、所含每条路径（输入与 `locations`）都是本会话服务器下已列出工具的 `.../mcp/<服务>/<工具>.json` 且不含 `..` 时才放行，无论是否询问；其他任何读取都算违规。每次调用按其全部报告合并后的样子判断：后续更新省略的输入沿用先前所说，新给出的名称、类型、输入或路径则重新判断。
- **任务的 Fabric**（`fabric::fabric_call`）：指向本会话 Fabric 服务器、工具以 `nypi_` 开头的 `call_mcp_tool` 与即时名称一样视为 Fabric 调用——权限请求直接 `allow_once`（由 Hub 的 `FabricSession` 作为唯一闸门），完成时不按代理自己的调用检查；证据按包装内的工具与参数匹配 `FabricCallLog`，回填输出、`fabricTool`、`fabricDevice`，并把内层参数存入 `acpArguments` 供证据清单显示。指向其他服务器的照常审批。
- **代理的权限请求遵循审批模式**（`Inspector::approve_external`、`policy::external`）：Guard 先行（各模式都拒绝禁止的操作），不受信任主机上的 `cred://` 在各模式下都只问用户（包装的 `Arguments` 内也一样），且从不交给审查员。之后按 NyPi 自己的策略与 `approval.mode` 判断，与原生工人一致：`off` 立即批准；`risky` 下命中 NyPi 规则或 `approval.tools`（也按包装所调用的工具名及 `mcp__<服务>__<工具>` 匹配）的才询问，策略读得懂且判为无风险的文件或命令操作直接放行，读不懂的（其他 MCP 服务器的工具、`fetch`、其他类型、无路径或命令）交给审查员再到用户；`all` 只放行策略读过路径的 `read`/`search`。直接批准记入审计日志（`stage: "policy"`，附模式）。从不向代理传入跳过询问的参数。

### 2ag. 用户的图片与文件贯穿三个平面（D141，Stage 1A 与 1B）
- **只存一份，处处只记引用**：用户附上的图片与文件只保存在 vault 的 `attachments/` 中，其他地方一律只记小记录 `UserAttachment { path, name, mimeType, bytes }`（vault 路径、用户给的名字、按字节判断的类型、大小）。`chat/turns.jsonl`（`userAttachments`）、`chat/<会话>.json`、`Principal` 的日志、账本与看板的实时流都不含 base64。检查、判型与呈现只在一个模块里（`nypi_core::attachments`）。
- **严格校验**：任何客户端给出的路径都要重新对照 vault 检查（`attachments::check`）：每条消息最多 8 个，只能是 `attachments/` 下直接的普通文件（`Vault::read_attachment`/`attachment_head`：不允许 `..`、绝对路径、符号链接或超出大小）；类型与大小从磁盘重新读取。类型只看字节（`sniff`）：PNG、JPEG、GIF、WebP、BMP 与 PDF 按文件签名，UTF-8 且无 NUL 的按扩展名定为文本类，其余为 `application/octet-stream`。浏览器声明的类型与扩展名都不采信。
- **模型看到什么**（`materialize`，提示词 `user-attachments`）：用户原话之后每个文件一行（名称、类型、大小、vault 路径；任务在本机运行时附上磁盘上的位置，在其他设备上只给 vault 路径）；32 KB 以内的文本文件附上经 `LiveScrubber` 脱敏的全文；8 MB 以内的位图作为图片块（前有一行标签），更大的只注明大小，不让本轮失败。Chat 的第一段回复与查询、原生循环中的 `Principal`、任务的工人都这样看到附件。
- **编码代理看到什么**（`acp_prompt`）：代理在 `initialize` 中声明 `promptCapabilities.image`（如 agy 1.5.26）时，图片以 ACP 的 `image` 块发送，否则只发文本（文本中已列出每个文件）。运行在代理上的 `Principal` 由此直接看到截图，锁定规则不变，无需读取任何文件。
- **一路传递**：Chat 交给 `Principal` 的请求带着附件（`Trigger::UserSignal { attachments }`，回复失败时也带；没有文字时主题列出文件名）；`start_task` 默认把本次激活的附件交给任务，也可指定 vault 路径（同样校验，空列表表示不带）；任务简报（`TaskBrief::attachments`）与 `RunRequest::attachments` 把它们放上工人的第一条提示。
- **不留重量**：一轮结束后，图片字节从 Chat 的历史中移除，只留标签 `[Attached image: <名称> (<路径>)]`，历史文件不含 base64，也不会每轮重发旧图片。
- **入口**：看板先上传（`POST /api/attachments`，与动作相同的令牌、CSRF 与同源检查，最多 20 MB，超出 413、空体 400），再以 `Action::Say { text, attachments }` 发送，可以只有附件；`GET /api/attachment?path=` 只把位图以原类型内联返回（`nosniff`、`Cache-Control: private, max-age=31536000, immutable`），SVG、HTML、XML、脚本、PDF、文本与其他文件一律以 `application/octet-stream` 加 `Content-Disposition: attachment` 下载，用户的文件不会在看板的源上运行。Hub 的 `prompt` 行可带 `attachments`；斜杠或 `!` 命令不带附件。Telegram 已配对的聊天发来的照片（取最大尺寸）或文档（可带说明文字）在流式下载时计数限额（最多 20 MB），存入 vault 后连同说明文字一起说出；未配对的聊天不下载。NyPi.app 只为看板自己页面的主框架弹出原生 `NSOpenPanel` 选择文件。
- **看板的输入框**（Stage 1B，`views/live/`）：文件可从 `Place` 旁的回形针按钮、粘贴或拖到 Live 视图任意位置加入（按进入深度计数，划过各轮对话不闪烁；拖动文字仍交给输入框；拖到页面其他地方的文件被拒绝，而不是被浏览器打开）。每个文件立即上传（`uploadAttachment`：原样作为请求体，403 时重新取 CSRF 再试一次，401 按动作处理，最长两分钟），在文字上方的附件条中显示：图片为小方块（上传中显示转圈），其他文件为带大小的胶囊，上传失败的标出原因，可重试或移除。每条消息最多 8 个、每个不超过 20 MB、不收空文件，超出时一条提示说明。没有名字的粘贴截图命名为 `screenshot-<本地时间>`；看板不显示的类型（macOS 粘贴的 TIFF）在浏览器能绘制时经 canvas 转为 PNG，标准格式不重新编码；表格单元格附带的图片按文字粘贴。超过 3000 字或 50 行的粘贴折叠为 `pasted-text.txt`，显示为「粘贴文本 · N 行」，「展开」把原文放回输入框（页面已不持有原文时从看板读回）。页面不使用任何 `blob:` 地址：上传中的缩略图是 `data:` 预览，之后使用看板的 `/api/attachment`。有文字或已上传的附件、且没有仍在上传的文件时才可发送；发送失败时文字与附件放回（除非期间已输入或附加新内容）；已上传的附件随文字与位置保存在草稿（`sessionStorage`）中。气泡中附件在文字上方（或单独显示）：单张图片完整显示（最大 300×240），多张为方块网格，其他文件为可下载的小卡片；图片可在查看器（`Lightbox.tsx`）中查看原图：Esc、点击背景或关闭按钮关闭，方向键切换，焦点留在其中并在关闭后归还，显示名称、大小与下载链接。已发送的消息按附件路径（每次上传各不相同）与文字一一对应到记录的轮次（`lib/pending.ts`），只有附件、文字加附件、被 Hub 合并的多条消息、同一张图发两次都不会重复或提前消失。

### 2ah. 笔记本睡眠不等于卡死（D143）
- **两只时钟一起看**（`nypi_core::awake::AwakeClock`）：macOS 睡眠时单调时钟（`Instant` 及所有 Tokio 定时器）停走，墙钟（`Utc::now()`）照走。每次查看同时读两只时钟，墙钟比单调时钟多走的部分（超过 5 秒）就是一次睡眠，记为一段空档（放在该区间末尾，因此区间内写下的时间绝不会被看得更旧）；墙钟被往回调也算一次跳变，但不算睡眠。
- **supervisor 不再在唤醒后杀掉健康的 Hub**：每轮都看两只时钟。心跳超过 90 秒的 Hub 进程只有在之后又持续 60 秒清醒时间（`HUNG_CONFIRM`，约四次心跳、三轮查看）、PID 与心跳都不变且期间没有唤醒时才会被杀掉重启；看到唤醒的一轮会让确认重新计时，也不对待确认的更新下结论。进程已经退出的 Hub 仍立即重启（启动宽限与反复崩溃暂停的规则不变）。正在追赶心跳的 Hub 算作在场，supervisor 不会同时跑兜底的调度与看门狗轮次。
- **Hub 唤醒后立刻心跳**：心跳循环每 5 秒看一次时钟（`MissedTickBehavior::Skip`），每 15 秒清醒时间写一次 `run/hub.json`，时钟一跳变就立即写。
- **看门狗按清醒时间判断停滞**：运行中任务的静默时长扣除期间的睡眠，唤醒（或调钟）后 90 秒内（`WAKE_GRACE`，三次任务心跳）不判停滞；进程已死的任务仍按墙钟续跑或放弃。Hub 的看门狗循环与 supervisor 各持一只时钟，单次的 `nypi watchdog` 没有睡眠记录，照墙钟判断。
- **提醒用任务标题**：看门狗的提醒用 `TaskRecord::title()`（`Principal` 给的标题，或跳过编码代理固定开场白后从任务文字生成的标题），单行、最多 160 个字符且不截断字符，不再出现“Goal: You are carrying out a task…”。

### 2ai. 精确的运行模型、快速通道、草稿优先与一键决策（D144，Stage 1 与 2）
- **状态写明跑在什么上**（`runtime::RunsOn`）：运行时在每次运行的模型与思考级别确定时记下它——原生循环写作 `provider/model, thinking <级别>`，ACP 代理在会话报出模型后写作 `agy/<模型>`（之前只有代理名）。工人句柄与任务池读同一个值，所以 `TaskPool::describe`（Chat 的 `<runtime_status>` 中的 `## Tasks`、`Principal` 看到的任务）、`inspect_task` 与 `inspect_system` 都说出每个任务跑在什么上；`PrincipalStatus::runs_on` 说明 `Principal` 此刻跑在什么上（代理及其模型，或回退后的原生循环），在查询状态时从回退状态读出，从不落盘。
- **快速通道**：用户此刻提出、一次工人运行就能做完并验证的请求（查询、诊断、解释、一两个文件内的小改动）由 `Principal` 开成一个任务：`workspace: false`、`review_policy: "direct"`、`done: true`，改动时在 `done_when` 写明必须通过的检查；Done 的回答直接交给 Chat。只有不带 `done_when` 的查询受 `LEAN_THINKING`（`low`）限制。
- **草稿优先，不再反复审计**：用户没有当场要求的工作（全局履职复盘、定时任务）只有留下完成并验证过的成果才算推进里程碑。在 git 仓库里，工人在用户检出目录旁另建 git worktree，在自己的分支（`nypi/<短名>`）上改动并跑完整的构建、lint 与测试，从不动用户检出的分支、工作区或 `main`，也从不 push 或合并；其他文件写成同目录的草稿（`<名>.draft.<扩展名>` 或 `drafts/`）。完成后用 `choices` 请用户决定合并、保留或丢弃。自上次检查以来没有变化（无新提交、无改动文件）的工作不重做，已在等用户决定的事项不再追问；但这两者都不是复盘停下的理由（D146）：改做别的里程碑、别的目标，或转入更深一层的工作。`worker-rules` 从工人一侧写明同样的边界，报告完成前必须给出证明改动有效的检查结果。
- **一键决策**：`stimulate_chat` 可带两到四个 `choices`（`{ label, reply, description?, recommended? }`，经 `DecisionChoice::from_args` 整理：去空白、丢弃无标签与重复标签、未给 `reply` 时用标签、最多一个推荐、最多四个；只有一个视为没有选择并报错）。带选项的消息一定会说出（`must_be_told`）。选项随 `Stimulus` 写入 `chat/turns.jsonl`，看板上为 `StimulusView.choices`（没有时省略）。Chat 收到的说明（`chat-stimulus` 的 `{{ask}}`）列出各选项，并要求它的文字独立成立：看板会在回复下方显示选项卡片，但终端和 Telegram 只看到文字，所以 Chat 按标签说出每个选项，从不写“点击”“轻点”或“下面的按钮”；无法措辞时的原文兜底（`stimulus_text`）也列出选项。选中某项只是发出用户的一条消息（`reply`），与手打的话完全一样，没有另外的记录。
- **看板的决策卡片**（`views/live/DecisionCards.tsx`）：决策未答时，回复下方显示卡片（标签、一行说明，推荐项带「推荐」标记与强调色边框）；点一下即把该项的 `reply` 作为用户消息发出，走输入框自己的发送路径（`ComposerHandle::say`：先显示待发送气泡、带上当前位置、受输入框防重发保护，`decide.ts` 的 `choiceSender` 保证同一时间只发一个，连点只发一次）；每张卡片旁的铅笔把 `reply` 放进输入框（已有草稿时接在其后）供修改后再发。用户在该回复之后说过任何话（已记录的一轮，或回复到达后发出、尚未记录的消息）后，选项收成一行安静的小标签，标出用户所选的那一项（`lib/decisions.ts`），点击仍可放入输入框，回看历史时不再显得需要操作。
- **位置跨重启保留**（`lib/stickyPlace.ts`）：输入框的位置（设备与文件夹）在用户更改时写入 `localStorage`，草稿仍在本标签页的 `sessionStorage` 中；标签页内以自己的草稿为准，新开标签页或重启 NyPi.app 时取最后一次选择的位置，而不是「不限位置」；打开标签页本身从不写入，两个标签页可各用各的位置。设定了位置时，位置标签旁有一个独立的 `×` 按钮（不会误开选择器），一键回到「不限位置」。位置选择器在「最近位置」之下列出未完成目标的项目文件夹（「目标项目」，`GoalCard.spot`：目标自己写的 `dir:`，否则为服务它的最新任务所在的项目文件夹，不含用户主目录、根目录与 NyPi 自己的目录），先用快照中的 campaigns，读到 vault 的目标后补全。
- **输入框的 `@` 引用**（`lib/mentions.ts`）：在输入框开头或空格、换行之后输入 `@`（`user@example.com` 这样的词中 `@` 不触发）会在输入框上方打开菜单，列出目标、项目文件夹（最近位置与目标的位置）、任务（`now.graph`，进行中的在前）与 vault 笔记，按 `@` 后文字的匹配程度排序（标签或编号以其开头、其中某个词以其开头、包含、字母依次出现），再按类别。只有菜单或位置选择器打开时才读取 `/api/vault`，并缓存一分钟（`useVaultIndex.ts`），输入时不发请求。方向键选择，Enter 或 Tab 插入，Esc 关闭（直到开始另一个 `@词`），输入法选词时这些键都不拦截；鼠标点选不夺走输入框焦点。目标插入为 `「文字」(g-…)`，任务插入编号，笔记插入路径，文件夹插入本身，后接一个空格；若当前没有设定文件夹，选中带磁盘位置的目标或文件夹会同时把它设为位置。

### 2aj. 三套自主引擎合并为一个全局履职复盘（D145）
- **为什么合并**：空闲巡视（DMN）、定时目标巡检（`goals.reviewEveryHours`）与 Autopilot 都以同一个 `P2` `idle` 激活唤醒 `Principal`，却有三处触发、三个每日预算池、设置页三张卡片共十三个数字；而且旧规则在有任务运行时不巡视，长时间运行或卡住的任务恰恰没人看。
- **一个引擎**：`nypi-core/src/global_review.rs` 持有开关与两只时钟（D145 当时还有代码内置的每日上限，已由 D146 取消）；`Principal` 的运行循环是唯一的触发者，只在没有排队、没有运行中的激活时询问时钟，所以同一时刻最多一个复盘，且永远排在 `P0`/`P1` 之后。时钟所用的每个时刻都由调用方传入，测试注入时间、不做真实等待。同一个主目录（`~/.nypi`）里只有一个 `Principal` 按时钟复盘：它第一次询问时钟时取得 `run/review.lock` 并一直持有；与 Hub 并存的终端自带会话也有自己的 `Principal`，发现锁已被占用就不发起复盘（手动要求的复盘照常执行），只有持有者进程结束后才接手，并从接手时刻重新计时。Hub 的调度器、`supervisor` 的兜底轮次与 `nypi schedule tick` 都不再发起复盘；正在迁移的 Hub 不发起复盘（`HandingOver::begin`）；`nypi eval` 在隔离设置中关闭复盘。
- **两只时钟**：安静时钟为「最后一个任务停下、上次复盘、进程启动」三者最晚时刻加 10 分钟，只在没有任务运行时生效；周期时钟为上次复盘（或启动）加 1 小时，只在有任务运行时生效。D145 当时还让「没做事的复盘」使安静时钟休息、直到有事发生才恢复，D146 已取消：时钟不再被告知复盘的结果，空闲期间固定每 10 分钟一次。复盘发起了任务时，下一次在该任务停下 10 分钟后，或任务仍在运行时满 1 小时后。
- **开关即时生效**：看板的 `setGlobalReview { enabled }` 写入用户自己的 `settings.json` 并立刻唤醒运行循环，无需重启 Hub；重新开启时时钟从此刻重新计时。`globalReview` 在 `USER_ONLY_SETTINGS` 中，项目级设置既不能开也不能关。
- **旧配置与旧记录兼容**：旧的 `dmn`、`autopilot`、`goals.reviewEveryHours` 仍可解析并折叠为这一个开关（`fold_review`）：显式写了 `globalReview.enabled` 以它为准；否则任一旧引擎开着即开启；否则有旧引擎被显式关闭（`"enabled": false`）即关闭；其余情况（包括全新的设置文件）默认开启。旧文件里为手动复盘指定的模型（`dmn.model`、`globalReview.model`）仍可解析，但不再起任何作用，也不会被改写（D149）。`dmn/passes.jsonl` 中的旧记录（无 `kind`，或 `dmn`/`goalReview`/`autopilot`）照常读取，Token 与花费不丢，并计入当日统计；新记录为 `globalReview`，原因是 `quiet`、`periodic` 或 `manual`，并写明所属激活。
- **手动发起**：`nypi review run` 立即复盘一次，`nypi goals review` 让复盘先看目标（`goal-review` 提示词紧跟在复盘开场的第一行之后）。命令把请求交给 Hub 的 `Principal`（同一个 `P2` 激活）；没有 Chat 模型、Hub 没有运行、Hub 前面没有 Chat 或使用 `--standalone` 时不会运行任何复盘，命令会说明复盘由 `Principal` 执行以及需要什么（首先是 Chat 模型，D149）。没有 Chat 的 Hub 不会自动复盘，收到复盘请求时直接拒绝。`nypi review` 显示开关、时钟、当日次数与 Token（`Today: N reviews, M tokens`，只是统计）与最近的复盘；旧名 `nypi dmn` 仍可用。
- **提示词**：`principal.md`、`principal-idle`、`goal-review` 统一为「幕僚长逐项履行五项职责」的说法：进行中的任务、承诺与后续、目标（草稿优先：在自己的 git worktree 与 `nypi/<短名>` 分支上完成并验证，或写成同目录草稿，不动用户的分支与文件，没有变化不重做）、更深一层的工作（D146 起取代原来单列的「收件箱与知识库」，并把它包含在内）、不打扰。
- **看板**：设置接口只有一个 `GlobalReviewSetting`（`enabled`，以及只读的现状 `standing`、两只时钟的分钟数、当日次数、上次复盘）与一个动作 `setGlobalReview`，取代原来的三个类型与三个动作；设置页是一张安静的卡片，一个两态开关（关闭 / 开启）按下即保存，一句话说明「没有任务运行时，每 10 分钟复盘一次；任务持续运行时，每 1 小时复盘一次。」（D146 的措辞）。`Brain` 的履职复盘标签统计当日全部记录（只是统计，没有上限），每条记录按它写明的激活关联到轨迹；系统拓扑图中该节点改为「Global Duty Review」，不再有调度器指向它的连线。

### 2ak. 复盘不设上限也不休息、幕僚长自行决断、「待你处理」并入对话（D146）
- **取消每日上限与休息**：删除 `MAX_PASSES_PER_DAY`、`MAX_TOKENS_PER_DAY`、`capped`、`ReviewStanding::Capped`、看板的 `budgetPerDay` / `dmnBudget`，以及「没做事的复盘让安静时钟休息」的整套机制（`resting`、`Seen`、`look`、`stir`）。`Clocks` 只剩「启动或开关打开的时刻、上次复盘结束的时刻、是否有任务在运行、工作上次停下的时刻」，不知道复盘做了什么。没有任务运行时每 10 分钟一次，有任务运行时每小时一次；节奏只由这两只时钟、同一时刻最多一个复盘、`P0`/`P1` 优先决定。当日次数与 Token 仍如实显示（`nypi review`、设置页、`Brain`），只是记录。
- **五项职责，逐项往下做**：`principal.md` 第 8 条、`principal-idle`、`goal-review` 写明——用户的目标永远推不完，复盘不会因为清单做完了、或每一项都在等用户而结束：这时转入第四项「更深一层的工作」，从用户的目标、`<portrait>`、活跃的代码库与工作区、知识库里挑出最能让用户领先的可逆工作，以草稿方式做完（深入排查并在补丁分支上修好测好、更难的演练与反问、文献核对、沉淀 playbook 与实体页、下一阶段的方案草稿），每次选新的事。只有运行中的任务已是最有价值的工作、并发名额已满、每项职责都在正轨时才回答 `NOTHING`。
- **四条边界，其余自行决断**：工人一侧（`worker-rules.md`）——`Blocked` 只用于只有用户能做的事；主检出目录有未提交改动、正在进行的重构让任务过时、临时 worktree 或分支陈旧、普通的工具或构建错误，都属于可撤销、可绕开的本地问题：换一种办法绕开，任务不再适用时清理自己建的、没有改动的临时 worktree / 分支，并把事实作为 `Done` 报告，交给 `Principal` 决定。`Principal` 一侧（`principal.md` 工作方法第 10 条、`principal-review-task`、`principal-review-verdict`、`principal-review-batch`）——工人报告 `Blocked`、冲突或提问时，那是需要核实的说法，不是要转达的消息：只有触及花钱、凭据或两步验证码、证明身份、不可撤销的对外动作或覆盖用户自己的文件这四条边界，或是无法先用草稿试出来的、利害重大的个人偏好选择，才在做完此前一切准备后问用户一次（附选项与建议）；其余（推迟或放弃已过时的任务、清理 Lucia 自己的干净临时 worktree、常规工程取舍、出错后换一种做法）一律自行决定并处置，不调用 `stimulate_chat` 提问，也不包装成 `choices`。这些是提示词的规则，由 `prompt_book` 的测试约束，代码里没有计数器或过滤器（D78）。
- **收件箱是唯一的计数来源**（`nypi-board/src/records.rs`、`nypi-board-proto/src/inbox.rs`）：`Now.inbox` 是「待你处理」的唯一列表与唯一计数。配置了 Chat 模型（三平面）时，受阻、停滞或进程已死的任务不再以 `InboxItem::Blocked` / `Stuck` 把工人的原话放进收件箱；新增 `InboxItem::Decision`（键 `decision:<turn_id>`，带标题、问题、选项标签与提出时间）：`chat/turns.jsonl` 中已说出的 `principalStimulus` 轮次，带 `choices` 或 `ask_user`，且在页面会收到的最近若干轮（`planes::CHAT_TURNS`）之内。此后任何一轮出现用户的话或文件（与页面 `lib/decisions.ts` 同一条规则），或用户确认（`acknowledge`）了该键，它就从收件箱消失。没有 Chat 模型时（单工人模式）没有 `Principal` 可问可答，仍列出 `Blocked` / `Stuck`，不列决策。
- **页面：一个对话实体，不重复**（`views/live/`、`lib/needs.ts`、`components/needs/Needs.tsx`）：删除 `NeedsYou.tsx` 与输入框上方的卡片区。决策就是提出它的那一轮气泡（头部「待你处理」橙点标记与「忽略」，选项卡片在正文下方）；审批、设备加入、告警（以及单工人模式下的任务）是对话末尾的 Lucia 条目（`Waiting.tsx`：名字、类别标签、同样的标记、就地的按钮），顺序为告警、任务、审批、加入，越需要立刻回应的越靠近输入框。每个条目的 DOM id 由 `needAnchor` 给出（决策为 `turn-<id>`，其余为 `need-<key>`），`/?turn=`、`/?approval=`、`/?join=` 与顶部胶囊（手机上为带角标的「实时」标签）都平滑滚动到该条目并高亮片刻，胶囊多次点击按从上到下的顺序轮转（`nextNeed`）。页面已经知道处理完的条目（在此忽略的、已点选或已回复的决策）立即就地消失并从所有角标中扣除，不等看板的下一次快照（`settledNeeds`，存于 store）；页面从不自己判断「什么在等」，只决定画在哪里。「健康 → 设备与节点」的加入卡片沿用同一个组件。新组件只用 CSS 类，不写 `style` 属性。
- **NyPi.app**：菜单栏的数字是收件箱的条数（每一类都计入，与页面角标一致）；决策不单独发通知，因为提出它的那条回复本来就是 Lucia 主动发出的回复，已有通知。`BoardWire.swift` 读取 `decision`（`.decision(turn:)`），`scripts/check-macos-contract.sh` 对照 golden 夹具校验。
- **契约与测试**：`contract/golden.json` 与 `src/api/golden.ts` 增加两种 `decision` 示例并去掉 `capped`；Rust 测试覆盖时钟（空闲时两天内每 10 分钟一次、从不退到一小时）、收件箱（三平面不出现任务原话、出现未答决策、有后续用户轮次或确认后消失、单工人模式保留 `Blocked`）、`nypi review` 的输出与提示词中的规则；页面测试覆盖条目的排序与跳转、决策的未答 / 已答 / 已忽略状态、设置卡片。

### 2al. 看板只发送有人读取的内容（D147）
- **规则**：看板接口的每个字段、类型与端点都必须有读者（页面或 NyPi.app），最后一个读者消失时随之删除；新增或保留之前，先在两个客户端里查清谁在读。首页快照 `Now` 在有实时流跟随时每 2 秒重算一次（节奏未变），要求最严：只保留收件箱、上报的运行时、任务树与目标分组、设备，以及两个平面的简况（Chat 是否启用；`Principal` 的栈、队列、当日决策数与花费；各自的飞行简况）。只有一个视图用到的内容由该视图自己读取。
- **删除的接口面**：`Now.today`（当日条带）、`Now.upcoming`（下次触发）、`Now.vault`（最近笔记）及类型 `Today`、`Upcoming`；`ChatCard` 只剩 `on` 与 `live`；`GET /api/principal` 与 `PrincipalView`（全部激活的列表）；`/api/system` 别名（`/api/topology` 保留）；以及两个客户端都不读的字段：`BrainSummary` 的各 `*Updated`、`selfBytes`、`outboxPending` / `outboxSent`、`specialists`、`schedules`，`DailyBucket.activations`，`GoalCard.lastTask`，`Process.sessionId`（连同运行时向看板上报会话编号的那条链路），`StimulusView.vaultRef` / `artifacts`（及类型 `ArtifactView`），`TaskDetail.owner` / `workspace`。为它们服务的计算一并删除（当日统计、下次触发、最近笔记、Chat 卡片的计数、全部激活的列表）。
- **首页不再每次重扫审计日志**：告警在审计日志的行被读入时就取出，随该文件的记录一起由看板的 `ReadCache` 保存；日志没有新增内容时，一次查看只核对文件的长度与末尾指纹，不读任何一行，也不再遍历当天的记录；新写入的告警在下一次查看时就进入收件箱。加入请求仍排在最前，`settings.json` 读不出时的告警照旧。
- **系统拓扑图**：Chat 当日的轮次、查询与信号数由拓扑图自己从对话轮次统计，不再依赖 `ChatCard`；Inspector 节点只说明「有审批在等」，数量以收件箱为准（D146），不再另数一遍；删除「核心 crate 的每个源文件都必须在图上或在豁免名单里」的测试与那份 36 项的名单，保留「每个模块的源文件存在、每条连线连接两个模块」的检查。
- **页面清理**：`Vault` 视图在没有指定笔记时，从自己已经读取的 `/api/vault` 列表里按修改时间选最新的一篇（该列表每个文件夹 200 篇的上限改为保留最近修改的 200 篇，仍按路径排列）；删除针对「另一个版本的看板」的兼容分支（页面与看板在同一个二进制里，不存在版本差）：`shareNow` 对缺失字段的判断、按时间匹配回复与轮次的退路、`PrincipalCard` 以飞行编号代替激活编号的退路；`api/live.ts` 中「没有任务编号的 Worker 飞行」的判断保留（终端自己的会话确实不属于任何任务），只更正了注释；删除未使用的 `Fact` 组件、`durationShort` 别名与 `@fontsource-variable/newsreader` 依赖。
- **契约与测试**：`contract/golden.json`、`generated.ts`、`golden.ts` 同步精简，变体覆盖不变，`scripts/check-macos-contract.sh` 照常通过；新增测试覆盖：追加的告警在下一次查看时进入收件箱、无追加时不读审计日志且不丢告警、加入请求排最前、损坏的 `settings.json` 仍有告警；遥测测试改为直接断言各平面的精确数值，并继续与 `inspect_system` 逐行对照。

### 2am. 线上传事实，页面写文字（D148）
- **规则**：看板接口说一个状态时，发的是有类型的事实（`nypi-board-proto` 中的枚举，经 `ts-rs` 生成 TypeScript 联合类型），而不是一句描述它的英文；页面在唯一的词汇模块 `crates/nypi-board-ui/src/lib/words.ts` 里用以联合类型为键的穷尽表（`Record<Union, string>` 或对它的 `switch`）把每个事实写成中文。线上多出一个枚举成员而页面没有对应的词，`npm run typecheck` 直接失败；任何视图不再自带词表，也不再有把句子解析回状态的正则。
- **上线的类型**：平面 `Plane`；飞行步骤改用任务进程已有的 `Step`（`flight::step_of` 返回类型化的 `FlightStep`，飞行结束即 `Step::Idle`，取代原先的 `"Reading <tool>"` / `"Calling <tool>"` 句子与 `"idle"` 哨兵值）；任务状态 `TaskStanding` 与运行结局 `RunEnd`；Trace 的起因、状态与 Span 种类；激活的种类、状态、优先级与对话轮次的来源；定时任务的触发条件 `ScheduleTrigger`（种类加结构化的各部分：时刻、间隔、每日时间与星期、文件路径、命令及检查间隔与判定方式）与动作；模型槽位 `ModelSlot`、回退到哪个槽位、修改何时生效 `AppliesFrom`。同一批视图原样显示的其余标签一并类型化：工具调用状态、发件箱状态、原始事件种类、目标期限、Briefing Pack 条目种类、专家种类、审批的决定（与用户所说的话分开）、编码代理为何不能运行 `RunnerProblem`。
- **兼容**：JSON 标签与磁盘上、地址里已有的完全一致（`P2 Idle`、`idle`、`dmn` 等），不改写任何已存内容。从历史日志读出的集合以兜底成员收尾（`#[serde(other)]`，经 `read_tag` 读取），旧版本写下的未知种类照常显示为「其他」「未知」；看板自己算出的集合是封闭的；地址里的筛选条件（`?origin=`、`?kind=`、`?state=`）若不是已知标签，则不匹配任何条目。
- **页面的一套词**：`words.ts` 取代 `STATUS_LABEL`、两份 Trace 起因表、激活种类表、轮次标题表、`@` 菜单的状态表与 `flightStepWords`；`interrupted`（已中断）、`planned`（待开始）、`taskSettledBatch`（多个任务已结束）有了中文；同一事物只用一个名字：审批、警报、全局履职复盘、定时任务。定时任务一行直接由触发条件的各部分绘制（如「每周一、周五 08:00」「检查通过时」加下方的命令原文），修复了命令里的反引号被截断的问题；`repeat` 现在表示「触发后是否还会再触发」，一次性的条目标「单次」。
- **在 Rust 里只裁剪一次**：任务备注去掉状态前缀（`Blocked:` / `Done:` / `Failed:` / `Continuing:`，`status::note_text`），任务简报去掉编码代理固定的首段（`ledger::own_brief`），页面上对应的正则随之删除。
- **Settings**：每张模型卡片由页面按槽位命名与说明，三个平面用自己的名字（`Chat`、`Principal`、`Worker`），其余为 Chat 查询、反思、Portrait、任务观察、审批审核员；没有自己模型的部分写作「与 Worker 相同」这样的说法。`ModelSetting` 去掉 `title`、`about` 与回退说明文字（`nypi-core` 的 `MODEL_SLOTS` 仍保留英文说明供 `inspect_system` 使用），改带回退槽位与 `appliesFrom`，保存后的提示据此说明确切的生效时机（下一轮对话、下一次查询、下一次激活、下一个任务、下一次审批请求等），看板端无人使用的那段生效说明被删除。提示词以文件名为标题（`chat.md`），英文说明单独作为一行技术文字显示，不再加中文前缀。每张卡片有自己的地址（`/settings#model-<槽位>`），打开后滚动到该卡片并高亮；「Chat 还没有模型」的提示（空对话页与未获回复的消息下方）直接链接到 Chat 卡片。
- **仍为英文、留待后续**：看板拼出的句子（Span 标签、原始事件的行文、激活的主题、动作的回应、系统拓扑图的名称与状态）、告警与审批理由等自由诊断文字，以及 NyPi.app 的菜单与通知；它们需要先把各部分作为类型化参数放到线上。
- **契约与测试**：`contract/golden.json` 覆盖每个新枚举的每个成员，`generated.ts` / `golden.ts` 重新生成，`scripts/check-macos-contract.sh` 照常通过；Rust 测试覆盖未知标签读作兜底成员、飞行步骤的推进与结束、审批的决定与备注、定时任务的各部分与是否重复、编码代理不能运行的原因；页面测试让契约样例里的每个标签都经过词表，并在无头 Chrome 中检查了 Live、工作、Trace、设置等页面（无内容安全策略违规，无原始标签外露）。

### 2an. 一个全局履职复盘：一个开场、一个实现、一个名字（D149）
- **为什么改**：全局履职复盘是最频繁的激活（空闲时每 10 分钟一次，D146 起不设上限），开场上下文从不命中缓存，却把同一批事实说了好几遍：目标出现三到四次（雷达、`goal_digest`、状态摘要里的「Open goals」），近期定时任务两次，收件箱两次；简报包还要在摘要的行文里找「(the urgent clock)」之类的字样来决定要不要再加一遍目标。摘要在「请求复盘」时生成而不是在「复盘开始」时生成，被丢弃的重复请求也会先归档工作区。复盘还有第二套实现：没有 `Principal` 时，`nypi dmn run` 把它当作工人任务跑在 `idle` 提示词上，五项职责写了两遍，而工人没有任务池的工具（`task_status`、`steer_task`、`start_task` 都只在 `Principal` 手里），看不到也引导不了正在运行的任务。
- **一个开场**：雷达不变；复盘自己的材料只在简报包的 `Idle` 分支生成一次（条目种类 `tasks`、`memory`、`inbox`、`upkeep`、`reviews`），看板的 Briefing 视图直接显示（页面词汇：近期任务、Memory、收件箱、Vault 整理、近期复盘）。删除 `state_digest`、`review_digest`、`campaign::goal_digest` 与简报包里对行文的嗅探。`Trigger::Idle` 只带 `why` 与手动发起时附带的话；`digest` 字段保留 `#[serde(default)]`，旧的激活记录照常读取；`principal-idle` 仍有 `{{why}}` 与 `{{digest}}` 两个占位符，用户已保存的版本继续通过校验。归档整理只在复盘真正开始时执行。
- **省了多少**：同一个脚本化场景（三个目标、两个定时任务、收件箱、已结束的任务）下，复盘的开场从 8,307 字节降到 7,120 字节，其中状态部分从 3,150 降到 1,964（其余是 `principal-idle` 与 `idle-notes` 的指令文字）；每个目标、近期定时任务、收件箱条目都只出现一次。`tests/global_review.rs` 里的测试守住这个数字。
- **一个实现**：复盘只属于 `Principal`。删除工人版的整条路径（`nypi-cli` 的 `run` / `record` / `use_own_model`、`build_prompt*`、`read_answer`、它解析的 `NOTHING`、`idle` 提示词、`SlotId::Idle` 与设置页的「手动复盘」卡片、线上的 `ModelSlot::Idle`、`GlobalReviewSettings.model`、系统拓扑图里「复盘到工人」的连线）。手动发起而没有 `Principal` 可问时，命令明确告知：全局履职复盘运行在 `Principal` 上，需要 Chat 模型（或需要启动 Hub、去掉 `--standalone`）。
- **一个名字**：命令是 `nypi review` 与 `nypi review run`（`dmn` 保留为隐藏别名，Hub 的命令白名单经 `OLDER_NAMES` 认旧名）；核心模块 `dmn.rs` 改名为 `review_log.rs`（复盘记录与知识库整理）；看板 `Brain` 的标签页是「全局履职复盘」（`?tab=review`，旧地址 `?tab=dmn` 自动跳转），接口为 `/api/brain/review`；复盘的原因与结果成为线上的类型（`ReviewWhy`、`ReviewOutcome`），文字统一放进 `lib/words.ts`，原先 `lib/review.ts` 里以字符串为键、找不到就原样显示的词表删除；设置页不再提示 `nypi dmn run`；激活主题为 "Global Duty Review (…)"；命令行帮助里描述 Hub 的地方不再写 daemon。
- **契约与测试**：`nypi-board-proto` 的契约样例新增 `ReviewWhy`、`ReviewOutcome` 与简报条目种类 `tasks`、`upkeep`，去掉 `ModelSlot` 的 `idle`；NyPi.app 的契约检查通过。测试覆盖：复盘开场里每样东西只出现一次及其字节数、被丢弃的复盘不动知识库、旧的激活记录与用户自己的 `principal-idle` 照常读取、旧设置文件与旧复盘记录、`nypi dmn` 作为 `nypi review` 转发、没有 `Principal` 可问时命令的四种说明（没有 Chat 模型、`--standalone`、Hub 未运行、Hub 前面没有 Chat）。构建后的页面在无头 Chrome 中检查过（宽屏与手机尺寸：`?tab=dmn` 跳转、新旧复盘记录的原因与结果、复盘激活的 Briefing Pack、设置页、Trace 来源、系统拓扑图；无原始标签外露，无内容安全策略违规）。尚未用真实模型跑过复盘。
- **保持不变**：两只时钟、开关 `globalReview.enabled`、`run/review.lock`、D146 的「不设上限、不休息」；磁盘上的 `dmn/passes.jsonl` 路径与其中所有旧的种类和原因；激活种类 `idle`、优先级 `P2 Idle`、协议与账本里的来源 `dmn`、`PulseSource::Dmn`；写有 `globalReview.model` 或 `dmn.model` 的设置文件照常加载（忽略该键，文件不改写）；`nypi eval` 仍关闭复盘。

### 2ao. 核心里事实保持类型化，没有写入者的东西不保留（D150）
- **为什么改**：平面之间有几处靠「把事实写成一句话、再从这句话里认回来」传递。改一个提示词或一句回复的措辞，行为就变了，编译器却不会报错：`conversation_slice` 靠 `chat-stimulus.md` 的第一行（用户可在设置页编辑）区分「系统便条」与「用户的话」，第一行一改，`Principal` 就会把自己发出的便条当成用户说的话读回来；任务是否完成靠状态文字是否以 `Done` 开头判断；定时任务、目标、任务的 id 靠 `strip_prefix("Scheduled ")`、`"Added goal "`、`"Started task "` 从回复里切出来；查询是否超时、是否需要审批靠在结果里找 `"Read timed out"`、`"requires approval"`。
- **事实带类型**：`Settled` 在状态文字旁多了类型化的种类（`status_kind`，日志里是 `statusKind`），`done()`、免审直达与合并审阅都读它；旧的激活记录没有这个字段，反序列化时按文字的第一个词补上。`schedule add`、`goals` 的增改、`start_task` 把 id 放进 `ToolOutput.details`（`schedule`、`goal`、`task`），`principal/tools.rs` 的归属登记从这里读；激活记录的 `toolResult` 多了 `task`，看板的 `task_of` 按它链接任务，旧记录里的「Started task t-…」只在 `ActivationEvent::read_older` 一处读取。查询超时是结果自带的事实（`ToolOutput::timed_out`，对话记录里的 `timedOut` 读它，`web_fetch` 超时同样标记），「需要审批」是 `Inspector::allowed_unasked` 返回的类型化拒绝（`Unasked::NeedsApproval`）。任务池是否持有某个任务由 `TaskPool::doing` 直接回答（`inspect_task` 原先看任务池那句话是否以 `No task` 开头）；账本备注开头的状态种类只在 `status.rs` 里读（`StatusKind::leading`，看门狗原先自己匹配 `Continuing`）。
- **系统便条由代码自己的一行标记**：写入 Chat 历史的便条（任务结果、`Principal` 让 Chat 转述的内容）第一行固定为 `[internal note: not the user speaking]`，由 `chat/history.rs` 写、也只由它认；所有提示词的占位符都没有变，`chat-stimulus.md` 一字未改，只有 `chat.md` 的第 5 条改为按这一行识别便条。旧版本留下的历史文件在读入时给其中的便条补上这一行。测试证明：把 `chat-stimulus.md` 的第一行改成别的话，交给 `Principal` 的对话仍然不含便条；用户自己说的、恰好以内置第一行开头的话，仍算用户的话（历史文件不记录是哪个版本写的，所以重启后读回时，以三种旧开头之一起始的消息仍按旧规则算作便条）。
- **等待只有一条规则**：等待中的任务只等定时任务（`schedules`）：有一个触发了，任务算已由它接续；一个待触发的都没有，任务算被放弃，交给用户。删除 `Awaited`、`WaitToken`、`WaitPredicate`、`Wake`、`Waited`、`of_wakes`、`tokens`、`judge`，`nypi-core/src/watchdog.rs` 里按谓词和按 id 的两套判断，`nypi-hub/src/watchdog.rs` 里无人触发的分支，以及委派等待的备注；自 D129 起，除了「只等一个定时任务」这一种谓词，其余的只有测试在构造。旧账本里带 `on` 的 `Waiting` 行照常读入（`on` 被忽略，按其中的 id 判断；指向任务或后台专家的 id 不是定时任务，按「已不存在」处理）。看板的 `TaskNode.waits` 从英文短语（`"schedule s-1"`、`"all of 3"`）改为定时任务 id 的数组，页面用 `lib/words.ts` 的 `waitsOn` 写成「等待定时任务 s-1、s-2」。
- **写文件只有一条路**：`nypi-vault` 新增 `atomic::replace_with_history`：在该文件的写锁下读出、修改、写回，先把上一版存进历史目录（文件名与 `<!-- replaced at … | reason: … -->` 头部保持原样），两次写入都是「草稿加改名」、权限 0600；读不出来的文件不会被覆盖。`goals.md`（原先 `std::fs::write`，无锁、非原子、默认权限）、`self.md`（`self_prompt` 工具与反思各写一套）都改走它，三份版本保存代码合为一份；工具在 `spawn_blocking` 里调用它，不跨 `await` 持锁。并发测试：6 个线程同时增改目标，一条不丢。审计日志改走 `jsonl::append_unsynced`（同一把文件写锁、0600、私有目录、撕裂行之后另起一行，只是不逐条同步磁盘），删除它自己的 `static LOCKS` 锁表与手写的 `OpenOptions`。
- **Hub 的记录**：提示的应答数据由类型 `Taken` 表达（`Disposition`、已处理提示的输出、交给 `Principal` 时的激活 id），八处应答都构造它，不再手写 `json!({ "disposition": … })`；`activation_finished` 由 `Principal` 的决定逐字段构造（`shell/records.rs`），不再「序列化后再解析」，原先解析失败就悄悄丢掉这条记录的路径随之消失。线上的 JSON 与原来完全一样。
- **删掉的死代码**：`audit_log::load` 与 `AuditTail`（以及只有它用的 `Position::at`）；`TaskBrief::for_worker`、`status::continue_nudge` 不经 `PromptBook` 的旧形式，`STATUS_NUDGE`、`goals::REVIEW_PROMPT`；`Specialist::native` 与 `native_options` 的 `Result`（`external` 档案在加载时就被拒绝）；`build_system_prompt`、`bubblewrap_args`、`observer_prompt`、`create_command_tools`、`Link::refocus`、`Inspector::approval_timeout`、`Place::device_name_at`、`FlightTracker::meta_mut`、`StatusKind::needs_user`、Trace `Store` 的 `time_of`、`Identity::public_key_info`；`fabric.rs` 不再自己读调用参数里的 `device`，改问 `Place::device_named`（D133：只有 `Place::resolve` 读它）。
- **保持不变**：脉冲总线与发往 Hub 的命令（类型化的命令枚举留给后续）；磁盘上的一切旧内容照常可读（旧 `Waiting` 行、旧激活记录、旧 Chat 历史、已有的历史文件名）；所有提示词的占位符。
- **还没改的**（roadmap 待办第 10 项）：没有 Chat 的线程上，`records::said` 仍按提示词开头的 `[NyPi harness]` 区分系统提醒与别人说的话（只影响终端的显示，不影响任何模型读到的内容）；`Principal` 日志里激活的优先级、触发类型与处置方式仍是字符串。

### 3. 双重质量评估体系
- **日常主观记分卡（`nypi rate` / `nypi scorecard`）**：支持一键给历史任务打分（`good` / `fixed` / `wrong` / `silent`），按周统计四大硬指标：**静默中断数（硬标准为 0）、一次做对率、虚假报完率、主动发起工作的有效率**。
- **离线故障沙盒基准评测（`nypi eval`）**：在临时隔离目录与本地 `FaultServer` 上运行 16 道故障与协作考题（12 道执行阻碍题 + 4 道三层配合题：模糊目标预探、未验证修改拦截、并行检查汇总、快速查询留存 `Chat`），支持单层 Worker 与 `--three-planes` 三层全链路模式，不听模型自报状态，只按磁盘与服务端真实结果打分。

---

## 七、 常用命令速查与规范文档索引

### 1. 常用命令分组速查

| 类别 | 常用命令 | 说明 |
| :--- | :--- | :--- |
| **日常交互** | `nypi` / `nypi --tui` / `nypi -p "..."` | 进入行终端 / 全屏终端对话，或单次非交互执行（常驻 `hub` 在运行时自动连上它） |
| **实例与看板** | `nypi hub up` / `nypi status` / `nypi board --link` | 把本机设为 Hub 并安装常驻服务（保活 `hub` 与 `board`）；查看本机是 Hub 还是节点及连接情况；打印 Web 看板访问链接 |
| **跨设备协同** | `nypi node up` / `nypi devices pending\|admit\|refuse\|invite\|remove` | 在另一台机器发起加入（显示六位确认码）；在 Hub 上答复加入请求、发邀请码、移除机器或浏览器 |
| **入口中继** | `nypi relay up --hub-key <指纹>` / `nypi relay down` | 在入口背后的 VPS 上运行中继（置于 Cloudflare Tunnel 或反向代理之后），只接受该 Hub 公钥 |
| **迁移 Hub** | `nypi hub here` / `nypi hub here --force` | 在个人节点上把 Hub 计划迁移到本机；或在 Hub 失联后从热备副本强制接管 |
| **更新** | `nypi update --check` / `nypi update` / `nypi update rollback` / `nypi update --all` | 检查并安装经签名验证的新版本、手动回滚、在 Hub 上滚动更新所有机器 |
| **目标与任务** | `nypi goals` / `nypi review` / `nypi review run` / `nypi tasks --all` / `nypi specialists` | 查看管理目标清单、查看全局履职复盘的开关与近期记录、请 `Principal` 立即复盘一次（需要 Chat 模型与运行中的 Hub）、查看历史任务账本、列出原生专家（编程代理改用 `nypi acp check`） |
| **记忆与机密** | `nypi memory` / `nypi portrait` / `nypi secrets set <scope/name>` | 查看检索长期记忆与用户画像；向加密机密库录入凭证（返回 `cred://` 句柄） |
| **审计与评估** | `nypi trace <pulse\|c-…\|a-…\|t-…>` / `nypi rate` / `nypi scorecard` / `nypi eval --three-planes` | 追踪任意事件的完整因果链，或一轮对话、一次激活、一个任务所在的跨平面因果链；给任务打分、查看周度记分卡、运行全链路离线评测 |

### 2. 仓库文档索引
- **核心规范**：[principles.md](principles.md)（设计原则）、[vision.md](vision.md)（演进目标）、[architecture.md](architecture.md)（架构与决策记录）、[devices.md](devices.md)（多设备协议）、[board.md](board.md)（Web 看板设计）、[usage.md](usage.md)（完整配置与 CLI 手册）、[roadmap.md](roadmap.md)（里程碑状态）。
- **历史施工单归档**：`docs/plans/`（历次重构与精细化迭代的阶段任务书）。
