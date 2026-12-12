# NyPi 项目概览

这是一份中文摘要：用一篇短文看清 NyPi 现在是什么、由哪些部分组成、怎样运转。它只写当前生效的系统，不写历史，
细节一律以下列文档为准：

- [principles.md](principles.md)：设计原则；[architecture.md](architecture.md)：系统现状（§2 是 crate 与文件地图）；
- [decisions.md](decisions.md)：决策日志（D1 起，每条决策的内容、理由与何时重议）；
- [devices.md](devices.md)：多设备设计；[board.md](board.md)：看板；[usage.md](usage.md)：使用手册；
  [roadmap.md](roadmap.md)：计划与状态；[../AGENTS.md](../AGENTS.md)：开发规则。

规模（含测试）：13 个 Rust crate 约 15 万行，看板页面（React + TypeScript）约 1.7 万行，NyPi.app（Swift）约 2 千行。

## 一、定位与五条底线

NyPi 是用 Rust（2024 Edition，Tokio）写的个人常驻智能体框架，编译成一个无运行时依赖的二进制 `nypi`，默认智能体名为
**Lucia**。上游参考项目 `../Pi`（TypeScript，只读）解决“人在终端前让模型改一次代码”；NyPi 要的是一个全天在线、跨多台
设备、能长期推进目标并替用户把关风险的个人智能体。用户的事务当作一家公司来经营：用户是**董事长**（Chairman），
定使命、目标、方向与重大资源投入；Lucia 是**总经理**（General Manager），端到端负责其余一切日常运营（D154）。

1. **行动链不静默中断**（B6）：每次运行以 `Done`、`Blocked`、`Failed`、`Continuing` 之一收尾，每次激活都有明确处置；
   进程崩溃由看门狗恢复，无人在场时的结果进发件箱重试投递。
2. **说话、决策、执行分离**（D84）：`Chat` 只说话与只读查询；`Principal` 规划、派任务、验收，不直接对用户说话；
   `Worker` 动文件、跑命令、联网。对外是同一个身份。
3. **监管在模型之外**（A1、R5）：审计、审批与受保护路径都在宿主代码里，智能体改不了自己的规则、日志、账本与密钥。
4. **机密可用不可见**（D76、D77）：模型只看到句柄 `cred://scope/name`，由宿主代填；工具结果、日志与看板输出一律先脱敏。
5. **一个中枢、多台节点、薄界面**（D66、D79）：只有 Hub 持有对话、密钥与状态；每台设备上的节点只执行调用，界面只负责
   说和看。

## 二、仓库分层

依赖方向只能自左向右：`nypi-ai` ← `nypi-agent` ← `nypi-vault` ← `nypi-core` ← `nypi-hub` ← `nypi-board` ← `nypi-cli`。

| Crate | 职责 |
| :--- | :--- |
| `nypi-ai` | 统一的消息与流事件、各模型协议适配（不用厂商 SDK）、文本向量接口、测试用 `faux`、统一的重试与密钥读取 |
| `nypi-agent` | NyPi 自己的进程内智能体循环：请求模型、执行工具、工具调用前的门（gate）与调用后的观察者（observer） |
| `nypi-vault` | NyPi 保存的一切及其底座，不依赖任何 NyPi crate：情景记忆、Markdown 金库与索引、资产台账、机密库、追加日志与原子写、主目录布局、`run/` 进程文件、轮次锁 |
| `nypi-core` | 运行时与三个平面（`chat/`、`principal/`、任务池与 worker）、工具、`Inspector` 与沙盒、提示词库、ACP 驱动、读模型 |
| `nypi-mesh` | 组网层，位于 `nypi-core` 旁：发现、加入与连到 Hub，中继，Hub 状态的复制与迁移，属主专用套接字；只依赖 `nypi-vault` 与 `nypi-node` |
| `nypi-node` / `nypi-node-proto` | 设备节点及其协议：在一台设备上执行调用；不含模型、会话与存储代码，可编译到手机 |
| `nypi-hub` / `nypi-hub-proto` | 中枢：唯一主对话、统一协议外壳、设备注册表、渠道（Telegram、微信 ClawBot、入站 Webhook）、定时与看门狗；proto 是界面与 Hub 之间往来的类型化命令与记录（D128、D155） |
| `nypi-board` / `nypi-board-proto` | 看板服务（HTTP 接口、实时流、操作）及其线上类型；页面的 TypeScript 类型由 proto 生成并做契约检查（D123） |
| `nypi-eval` | 离线基准评测，位于 `nypi-hub` 旁，只被 `nypi-cli` 依赖 |
| `nypi-cli` | `nypi` 程序本身：命令行、全屏终端界面、supervisor、自我更新；把页面文件内嵌后交给看板 |

仓库里还有两个非 Cargo 的部分：看板页面 `crates/nypi-board-ui`（React + TypeScript，只通过看板的 HTTP 接口与实时流
通信，D107）与 `apps/macos`（NyPi.app，无依赖的 Swift/AppKit 外壳，只通过看板的操作行事，D103）。

## 三、进程与设备

```mermaid
flowchart LR
    UI["界面：终端 / 全屏终端 / 看板页面 / NyPi.app / Telegram"] --> HUB
    WH["渠道：入站 Webhook（素材，不是用户指令）"] --> HUB
    subgraph HUB["Hub（nypi hub run）：唯一的对话、状态与决策"]
        PS["主对话：Chat ⇄ Principal ⇄ 任务池"]
        BRD["看板（同进程，独立 Tokio 运行时）"]
    end
    HUB --> LOCAL["本机节点"]
    HUB <-->|"固定公钥的 TLS：直连优先，中继兜底"| REMOTE["其他设备的节点（nypi node run）"]
    SUP["nypi supervisor：保活、更新确认与回滚"] -.-> HUB
    RELAY["nypi relay：入口后的中继，不读帧内容"] -.-> HUB
```

- **一条对话**（D79）：无论从哪个目录、哪台设备、哪个界面说话，接入的都是同一条主对话；消息只附带当时的焦点
  （设备与目录）。
- **一个主目录只有一个 Hub**（D153）：谁持有 `run/hub.sock` 谁就是 Hub。常驻的是 `nypi hub run`；没有 Hub 在运行时，
  开启对话的那个终端在自己进程里持有 Hub，直到退出：同一套服务、同一个 socket 与心跳，其他终端、`nypi send` 和 Hub 的
  命令都连到它，但它不跑渠道、不接其他机器、不托管看板，`-p` 只为一次回答而持有时也不跑定时与看门狗。Hub 运行时，
  命令行上的模型、思考级别、工具、会话与 `--chat-model` 一律拒绝；`--standalone` 已删除。定时触发、全局履职复盘与
  看门狗的接续只在 Hub 里进行；Hub 不在时 supervisor 只发告警、重发发件箱，不触发定时、不接续任务、不发起复盘。
- **命令与记录都有类型**（D128、D155）：发给 Hub 的每条命令都是 `nypi-hub-proto` 里的 `Command`（沿用 Pi 的字段名与
  各界面原有的 JSON 形状，Pi 的运行时命令原样转交），进程内直接传类型化的值，从连接读入的一行只解析一次；提示的来源
  是枚举 `Origin`，Principal 拿到的是它的类型 `Kind`，不再比对字符串。一条记录说什么只由 `records::said_of` 措辞一次，
  终端、`nypi send`、全屏界面与 Telegram 只加各自的括号、颜色或首字母大写。
- **调用去哪里**：设备工具每次调用都可指定设备与目录；先由 Hub 的 `Inspector` 按目标位置判断并审批，再交给那台设备的
  节点，由它自己的 guard 与沙盒再把一道关。
- **加入**（D93）：新机器执行 `nypi node up`，局域网用 mDNS、异地用用户自己保存的入口找到 Hub，双方算出同一个六位
  确认码，用户确认后才准入，信任级别为 `personal` 或 `exec-only`。仓库里没有内置入口（D97）。
- **只信固定的 Hub 公钥**（D94）：mDNS、地址列表与中继都只是线索，TLS 握手出示固定的公钥才算数；同钥多个 Hub 取最高
  任期（epoch）。
- **任何时刻只有一个 Hub**（D95）：`personal` 节点保留一份热备，可以接管或迁移；低任期的 Hub 见到同钥更高任期即让位，
  状态另存到 `diverged/`，不做合并。源文件读取失败会取消整批同步。迁移前，目标节点核对全部文件的路径、长度与
  SHA-256；旧 Hub 将指定目标、任期和清单摘要随节点身份一并落盘。确认帧丢失时，目标通过直连或中继查询该记录，再次
  核对副本后接管（D164）。
- **后台进程与工具**（D164）：NyPi.app 用内核记录的启动时间核对看板及 supervisor 的 PID。后台服务补全用户与系统的
  可执行目录；仅配置程序名的编码工具会在 PATH 之后查找 `~/.local/bin`、`/opt/homebrew/bin` 和 `/usr/local/bin`。
- **在个人机器上执行 Hub 的命令**（D96）：`tasks`、`goals`、`memory`、`schedule`、`review`、`notices`、`trace`、
  `secrets` 等在 `personal` 节点上执行时送到 Hub 运行，结果传回；在 Hub 所在机器上输入时，若 Hub 正在运行，也连同当前
  目录送到它那里执行（D153）。
- **自我更新**（D98）：发布清单经 Ed25519 签名；签名、大小、SHA-256 与新二进制的 `--version` 全部通过后才用重命名
  替换，supervisor 负责确认与回滚。
- **断网不丢结果**：远端节点为每个调用记日志，至多执行一次，重连后补交结果。

## 四、三个平面

每一次对话恒为三个平面（D84、D152）：Hub 的对话（无论由常驻进程还是终端持有）、Telegram 与 Webhook 带来的消息、到点的定时任务和
全局履职复盘都走 Chat → Principal → Worker，没有只有 Worker 的对话。只配置一个模型就够：`chat.model` 与
`principal.model` 未设置时沿用 Worker 的模型（`defaultModel`），它们只是可选的专用模型，不是开关。不经过对话的才是
单独的 Worker：`nypi rpc`（Pi 的 RPC 协议）、打印即结束的运行（`--json`）、无人对话的后台作业和 `nypi eval` 的 worker
模式。

- **Chat**（`nypi-core/src/chat/`）：唯一对用户说话的模块，读一切、改不了任何东西。第一段回复不带工具、从不等待；
  回复以 `[[LOOKUP]]` 结尾时再做一次只读查询（任务与系统状态、金库、记忆、限时的设备读取、`web_fetch`），答案追加在
  后（D114）。需要改动、执行或深入权衡时，回复以 `[[PRINCIPAL]]` 或 `[[INTERRUPT]]` 结尾，把用户原话交给
  Principal；这些标记由代码剥离，不会出现在气泡或日志里。
- **Principal**（`nypi-core/src/principal/`）：按激活工作，优先级 `P0`（用户请求）、`P1`（任务结项等）、`P2`（复盘）。
  它持有存储类工具、任务池工具和唯一通向用户的 `stimulate_chat`。默认运行在 ACP
  编码代理（内置 `agy` 和 `codex`）上，在本地焦点目录或 Hub 工作目录里使用代理的文件、命令、搜索与插件工具处理小改动。
  长任务和并行工作交给 Worker。原生工具与 Worker 共用 Inspector，调用结果记入激活记录；发出提示前持久记录交付，崩溃后按可能已执行处理。
  代理失败时可由 NyPi 自己的循环接手（D137、D166）。每次激活的上下文是四层：系统提示词、态势雷达、
  简报包、对话记录（D88）。
- **Worker**：任务池里的执行者，持有设备与网络工具；可以是 NyPi 自己的循环（含原生专家 specialist），也可以是经 ACP
  接入的编码代理（D109、D110），后者只能通过任务的 Fabric MCP 服务访问用户的其他设备、只读金库与 `cred://` 请求。
  任务池默认最多同时运行 32 个任务，同一目标下先完成的任务最多等 900 秒再一起验收；最后一个兄弟任务结束、或有任务
  以 Blocked/Failed 结束时，被扣住的任务立即一起验收（D159）。设备上的用户把 `approval.mode` 设为 `off` 或给该代理设
  `skipPermissions` 时，任务的编码代理带 `skipPermissionsFlag`（agy 为 `--dangerously-skip-permissions`）启动，不再因
  自己的权限询问停下；Principal 的代理与 `nypi acp check` 永远不跳过询问（D137）。用户关闭沙盒时，也不再给 agy 加
  `--sandbox`。
  任务池里的专家与 `delegate` 委派出的专家用同一个模板（`Beside` + `with_profile`，D156）共享设置、模型表与 Hub 的
  迁移标志；没有自带模型时，用创建那一刻设置里的工作模型。任务与 Principal 的 ACP 会话用同一次 `initialize` 握手。
- **持久接收与恢复**（D161）：Worker 先同步任务账本，持久化节点先同步调用 ID；写入失败就返回错误，模型与工具均不执行。
  Chat 在 Principal 持久接收请求后才报告交接成功。Hub 重启时按原激活 ID 和追踪 ID 恢复排队的请求与合并验收，
  沿用原来的等待期限。已有决定和已派发的账本任务保留原记录。工具可能已经执行、结果尚未确认时，记录中断并发出警报。
- **任务接续**（D160）：Worker 从本轮成功的 `schedule add` 工具结果记录日程 ID。`Continuing` 只等待这些日程里的后续提示。
  Hub 按日程 ID 和触发序号保存每次触发，一次性日程到点后仍可在重启时交接。Principal 持久接收提示后，看门狗才将原任务
  标为 Done；排队中的提示重启后使用同一激活 ID。通知按同一发件箱 ID 恢复。只剩通知、已取消且无待交接提示的日程，
  或没有接收凭据的历史一次性触发时，看门狗将等待任务标为阻塞并告知用户。
- **验收看卷宗**（D87）：Principal 依据 worker 的 `report.md` 与宿主从会话中提取、worker 无法改写的证据清单
  （evidence manifest）验收；没验证就打回重做，不打扰用户。看板把它叫作“核验记录”，与“执行报告”并列（D159）。
- **仪式由模型决定，安全由代码保证**（D105）：工作区、完成标准、报告与验收按任务分量选择，快速查询可以直达；不设
  “失败 N 次就如何”之类的计数规则（D78）。
- **全局履职复盘**（Global Duty Review，D145、D146、D149）：唯一会主动开始无人要求的工作的机制，是 Principal 的 `P2`
  激活，Lucia 逐项检查五项职责（在办任务、承诺、目标、服务目标的深入工作、保持安静）。只由两个写死的时钟（无任务运行
  时每十分钟；有任务运行时距上次复盘一小时）和一个开关 `globalReview.enabled` 决定，不设次数、预算或休息。命令行为
  `nypi review`。
- **总经理章程**（D159）：`principal.md` 只写 Principal 是谁、凭什么做事，不写战术手册：`<ethos>`（主动进取、
  先方法后执行、用户每句话都是信号、长期主义与专业分工、给足上下文）、`<governance>`（董事长的四类事项，其余日常运营
  自行决定、验证并落地，汇报不出题）、`<resources>`（以事实陈述资源：任务池、默认的编码代理 `agy` 的算力与 token 在
  能换来真实、经验证的产出时不设上限，并可自带子代理与多代理工作流；原生 worker 与专家；证据清单；各类存储）、
  `<duty_review>`（五项职责）与 `<operating_protocol>`。怎样探查、并行、在 worktree 里落地，由 worker 的提示词负责。
  `principal-idle` 与 `worker-agy-envelope` 同此口径；`prompt_book` 的测试守的是这些不变量，而不是原句。
- **Principal 自己决断，只把董事长级决定交给用户**（D146、D154）：worker 的阻塞、冲突与疑问由 Principal 自行决定；只有
  花钱或商业承诺、凭证/两步验证/证明身份/法律签署、以用户名义且不可撤销的对外操作（推送到远端或共享仓库、给他人发邮件
  或消息、公开发布）或永久删除无备份的不可替代文件、以及由用户本人判断的重大方向选择，才交给用户。
- **日常运营直接落地，汇报不出题**（D154）：改本地文件与笔记、跑构建与测试、本地提交并合并已验证的改动、清理临时
  worktree 与分支，都由 Lucia 自行完成；用户工作区有未提交改动时在 `nypi/<short-name>` worktree 里做，验证后工作区干净
  就本地合并，否则先停在分支上并简短告知，从不覆盖、重置或暂存用户的未提交改动，也从不推送。文档检查后直接原地更新，
  只有高风险或主观改写才留草稿。完成的工作以不带 `choices`、不带 `ask_user` 的简报告知，不进“待你处理”；禁止“保留草稿 /
  导出补丁 / 删除 worktree”之类的事务性选项。审查器（Inspector）不变：推送、`reset --hard`、`branch -D` 仍要用户批准。
- **等用户处理的事只有一份清单**（D146）：首页的 `Now.inbox`，页面徽标、窗口标题与 NyPi.app 菜单栏都读它的长度；每一项
  在对话流里各出现一次。清单里是审批、设备加入请求、警报和 Lucia 在对话中提出而尚未回答的决定；任务自己的提问或停滞
  不在其中（D152），由 Principal 决断，任务本身在结束前一直列在“工作”页。

所有给模型读的提示词都是 `crates/nypi-core/prompts/` 下的独立文件，用户可在 `~/.nypi/prompt/` 覆盖并即时生效（D106、
D108）；各平面每一轮开始时读取当前的模型与思考级别（D126）。

## 五、存储

不依赖外部数据库：Markdown 加追加写 JSONL，整文件写入先写草稿再重命名，主目录内文件权限 0600。

```text
~/.nypi/
├── settings.json、models.json、AGENTS.md   设置、自定义模型表、全局指令
├── prompt/                                 用户改写的提示词
├── secrets.enc、hub-id.key、device-id.key  加密机密库与身份私钥（工具不可读）
├── instance.json、devices/                 本机是 Hub 还是节点；已准入的机器与加入请求
├── run/                                    套接字与各进程的状态文件
├── sessions/、chat/、principal/、stores/   主对话与任务会话；Chat 每轮记录；激活故事；决策流水
├── tasks/ledger.jsonl                      任务账本
├── schedules/、goals.md、agents/、specialists/  日程；目标；智能体自述与经验；专家配置
├── memory/、portrait/、assets.jsonl        情景记忆；用户画像；资产台账（凭证只存句柄）
├── outbox/、audit/、reflections/           发件箱；审计日志；任务后的反思
├── dmn/passes.jsonl                        全局履职复盘记录（沿用旧目录名）
├── standby/、diverged/                     Hub 状态的热备与让位后另存的状态
└── vault/                                  Lucia 的 Markdown 金库：00-inbox、10-projects、10-workspaces、
                                            20-playbooks、30-entities、90-archive、attachments
```

- **记忆与画像**：记忆检索把语义相似度与词面匹配融合，再按重要性、情绪与使用频率加权；画像的每条特质必须附带能在
  用户原话中找到的引述。
- **金库**：只在进程内、通过 `vault_*` 工具读写；长期目标的计划是 `10-projects/<slug>/plan.md`（D85），任务工作区在
  `10-workspaces/`。
- **日志读取**（D161）：首次写入前文件缺失表示空；尚无换行符的尾行留待下次读取。替换或截短后从头折叠。
  读取错误保留已读位置并向调用方返回错误；记忆列表和计数在存储不可读时返回 HTTP 500。
- **旧文件照常读取**：日志与设置向后兼容。例如旧账本里的 `rated` 行、设置里的 `scorecard` 段仍能读入并被忽略（D151）。
- **读不了的设置文件只有一种含义**（D156）：只有文件不存在才用默认值；存在却读不了、不是 JSON（附行列号）或值不是
  设置时，`Settings::load` 返回带类型的 `SettingsError`，措辞里没有路径也没有值。终端命令会报错停下；必须继续运行的
  （supervisor、Hub 的定时/任务/入口/迁移、节点的连接、中继）一律经 `KeptSettings` 读取：原因只说一次，继续用上次
  读成功的设置，所以一个多余的逗号不会让通知渠道恰好在要报错时消失；supervisor 的回滚不会因此失败。写设置只有
  `save_global` 一条路。

## 六、安全、看板与评估

**安全**

- **受保护清单**（`protected.rs`）：智能体可调用的一切都不能写 `~/.nypi` 与项目的 `.nypi`，不能读密钥文件；guard 与沙盒
  共用这一份定义。
- **沙盒**：智能体启动的子进程都经过 `Sandbox::command`（macOS Seatbelt、Linux bubblewrap），拿不到 NyPi 自己的密钥，
  连不上 `~/.nypi/run` 里的套接字。
- **一道审批闸**（D109）：guard → 审批审查员（只能放行风险不高于设定上限的调用，其余一律交给用户）→ 用户；超时未答
  即拒绝。审批同步到所有界面，任一处答复全端生效。
- **机密**：值不出现在提示词、工具结果、会话、日志与 URL 中；所有工具结果、审计记录、会话条目与看板输出都先脱敏。
- **外部内容不是指令**：Webhook 带来的内容存为素材，以非用户来源交给对话。
- **仓库里没有任何个人信息**（D97）：`scripts/check.sh` 的 `hygiene` 步骤检查。

**看板**（D86、D107）

看板随 Hub 同进程运行（D127），只读各平面已经写在磁盘上的东西，只通过类型化的操作行事，所有输出先脱敏；页面内嵌在
二进制里，内容安全策略只允许它自己的脚本、样式与字体。线上只传事实，文字在页面的词表里（D148）；看板不再拼写任何句子
（D158）：Span 的标签、激活的主题（由激活的触发推出）、原始事件、任务故事里的记录、Memory 的来源、操作与上传的结果都以
类型和参数上线，由 `words.ts` 说成中文，名字、ID、命令、路径与用户或模型写的内容原样保留；结果附带的错误细节保持英文，
单独一行显示。任务的核验记录以类型上线（`EvidenceManifest`，D159）：每条被引用的步骤带动作类型、一行摘要（去掉命令前
的 `export`、`cd` 等准备步骤）、完整调用与输出摘录，裁剪与脱敏都在 Rust 里完成；页面把每步画成可展开的一行，上方是
计数条，条目多时可按“全部 / 改动 / 异常”筛选。NyPi.app 的全部文案是中文，集中在 `Words.swift`，与页面用词一致；它只在 `BoardWire.swift` 里解析看板的
JSON（自己家目录的文件在 `Home.swift`），契约检查会拒绝其他文件出现 JSON 解析。页面的 manifest 以
`crossorigin="use-credentials"` 请求，带上看板的 Cookie，不再 401，锁与内容安全策略不变。只发送有人读取的内容（D147）。首页在被写到的东西变了时立即重算（D157：运行时的汇报、设备加入请求及其答复、机器登记表、目标与项目计划、
警报、设置），另有一个平静的兜底间隔（Hub 内 30 秒，独立运行 5 秒）照顾其他进程的写入；每个审计文件只读一遍、增量扫描，
账本是共享快照，Traces 的链接在来源文件变化前一直保留。

- **编码代理与运行费用**（D163）。设置显示本机编码代理的程序、可用状态和最近一次检查时间及结果。总览按平面统计 NyPi API 花费，并单列外部代理运行次数。
  `codex` 通过设备上的 app-server 运行，每个 ACP 会话对应一个线程。新任务和退回重做共用并发名额。
  远端连接恢复后在原会话补交未确认的输出；已分派且结果不明的提示以错误结束。单次激活失败保留同进程中暂停的会话（D163）。
- **实时**（`/`）：一条对话流，审批、设备加入、警报与待答的决策都在其中。每个决策以提问轮次为地址，
  选择、定向回复或忽略只关闭该项，其他项目的决策仍可从收件箱回到原卡片（D162）。
  消息分别记录设备与完整目录；同一位置、同一回复目标的连续输入可合为一轮，每轮最多八个附件。
  超出上限会另起一轮。不同位置的 P0 请求独立激活，任务默认在各自请求的目录执行。
- **Traces**（`/traces`）：按因果链查看一件事从对话到激活、任务与回复的全过程。
- **Work**（`/work`、`/task/:id`）：任务池、目标与计划、日程；任务页可插话、中断与停止。
- **日常指挥**（D165）：Work 按目标组织任务，等待、阻塞、中断及待复核任务在历史达到上限后仍可见。归档后的报告可按任务和轮次打开。核验记录区分同一文件的成功回读、成功的检查命令和未验证的修改，超大记录显示文件大小。重新连接看板时读取当前状态；菜单栏保留近期主动回复的通知记录，并在系统关闭横幅时提供设置入口。
- **检索**（D165）：Markdown、JSON 与 JSONL 保存原始数据。金库在本机用 SQLite WAL、FTS5 索引全文与链接，按完整嵌入输入的 SHA-256 接收向量。索引可重建，数据库及其附属文件不参与备用机同步。Brain 的搜索覆盖整个金库。
- **Brain**（`/brain`）：Vault、Memory、Portrait、自省、全局履职复盘、资产。
- **总览**（`/health`，D167）：先看 Hub 本机，再看节点和已配对的界面。每台设备显示最近心跳、连接方式、系统负载、内存和可用磁盘，以及它自己报告的审批、沙箱与编码 Agent 配置。自检带时间，打开的 ACP 会话有独立计数。Hub 卡列出 Principal、Chat 和 Worker；任务与定时任务按执行设备归属。阻塞任务可直接取消，已经恢复的任务会拒绝旧操作。今日 API 开销旁列出产生调用的平面。开销与缓存、工具状况、可靠性和发件箱保留原有入口。
- **微信**（D168、D169）：在 Hub 本机运行 `nypi wechat-login` 并扫码。Hub 保持运行，确认后切换绑定，只有绑定者的私聊进入同一对话。支持文字、图片和文件，回复与任务报告回到微信。总览显示绑定、最近来信和主动推送资格。通知先发 ClawBot；未绑定、渠道离线、回复窗口关闭或发送失败时，才按配置顺序尝试企业微信群机器人或 Server酱。任一路接受后即停止。密钥保存在 NyPi 加密存储中，设置只写句柄。微信投递失败会留在发件箱，重启后继续重试。
- **Settings**（`/settings`）：模型与思考级别、谁来运行 Principal、复盘开关、专家、提示词。

**评估**

- **基准评测**（`nypi eval`，D78、D90）：在隔离的主目录里用真实模型跑场景，由程序检查磁盘与请求记录，而不是相信智能体
  的自述；`--three-planes` 让场景走完三个平面。
- **任务后反思**（D28）：值得回顾的任务结束后，一次不带工具的后台调用提炼经验写入 `self.md`，技能建议只记录不自动应用。
- 用户打分（`nypi rate`）与每周计分卡（`nypi scorecard`）已随 D151 退役。

## 七、开发与校验

```bash
scripts/check.sh              # 全部检查，顺序固定：hygiene → page → macos → rust
scripts/check.sh rust         # 只跑指定步骤
scripts/check.sh --staged     # 按暂存的文件选择步骤（pre-commit 钩子的调用方式）
```

- `scripts/check.sh` 是检查的唯一出处（D151），git 钩子与 CI 都只调用它：`hygiene`（无个人信息与密钥）、`page`（页面
  类型检查、测试与生产构建）、`macos`（NyPi.app 的契约检查与编译）、`rust`（`cargo fmt --check`、带 `-D warnings` 的
  clippy、全工作区测试）。磁盘紧张时用 `CARGO_INCREMENTAL=0 scripts/check.sh`。
- 页面在任何 cargo 步骤之前构建（`nypi` 编译时内嵌页面文件），cargo 构建或测试运行期间不要构建页面。
- 测试只用 `faux` 模型或本地模拟服务器，不联网、不花钱；任何 crate 的测试二进制都不会弹桌面通知或启动 NyPi.app（D159，
  按 cargo 放测试二进制的位置 `deps/<crate>-<hash>` 识别）。
- 改动看板的线上类型后：`NYPI_BLESS_CONTRACT=1 cargo test -p nypi-board-proto`，补全 `contract/golden.json`，再修
  `npm run typecheck` 报出的问题。
- 常用命令：`nypi`（对话）、`nypi --tui`、`nypi hub`、`nypi node`、`nypi status`、`nypi board`、`nypi tasks`、
  `nypi goals`、`nypi review`、`nypi schedule`、`nypi memory`、`nypi secrets`、`nypi devices`、`nypi trace`、
  `nypi notices`、`nypi update`、`nypi eval`；完整说明见 [usage.md](usage.md)。
