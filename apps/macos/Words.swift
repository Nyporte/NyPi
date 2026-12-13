// NyPi.app's words (decision D158): every sentence, title, menu item, and banner the app shows,
// in one place and in the board page's language (crates/nypi-board-ui/src/lib/words.ts). The
// planes and parts keep their own names (NyPi, Lucia, Hub, Node); an approval is 审批, the board
// 看板, a machine that joined as the user's own 我的电脑, one that only carries out calls 仅执行任务,
// as the page's join card says them. What NyPi or the board said in its own words (a command's
// output, an outcome's `detail`) is shown as it came, on a line of its own, never inside a sentence.
import Foundation

enum Words {
    static let lucia = "Lucia"
    static let notificationsDisabled = "系统通知未开启"
    static let enableNotifications = "开启系统通知…"

    // MARK: Banners turned off (said once in the menu bar)

    static let bannersOffHint = "系统通知未开启，NyPi 的提醒不会弹出。"
    static let openNotificationSettings = "打开通知设置…"
    static let dismissHint = "知道了"

    /// The menu-bar item's accessibility label: what waits, and banners that are off while the
    /// menu bar still says so.
    static func statusLabel(attention: Bool, bannersHint: Bool) -> String {
        switch (attention, bannersHint) {
        case (true, true): return "\(attentionLabel) · \(notificationsDisabled)"
        case (true, false): return attentionLabel
        case (false, true): return "NyPi：\(notificationsDisabled)"
        case (false, false): return "NyPi"
        }
    }

    static func statusTip(bannersHint: Bool) -> String { bannersHint ? "NyPi · \(notificationsDisabled)" : "NyPi" }
    // MARK: What this Mac is (the menu bar's summary)

    static let notSetUp = "尚未设置"
    static let running = "运行中"
    static let starting = "启动中"
    static let stopped = "已停止"

    /// The trust a node was admitted with (`personal` or `exec-only`), as the page's join card says it.
    static func trust(_ trust: String) -> String {
        switch trust {
        case "", "personal": return "我的电脑"
        case "exec-only": return "仅执行任务"
        default: return trust
        }
    }

    static func hub(_ name: String, state: String) -> String {
        "Hub\(name.isEmpty ? "" : " \(name)") · \(state)"
    }

    static func node(_ name: String, trust: String, state: String) -> String {
        "Node\(name.isEmpty ? "" : " \(name)")（\(Words.trust(trust))）· \(state)"
    }

    static func devicesLinked(_ count: Int) -> String { "已连接 \(count) 台设备" }

    static func waiting(_ count: Int) -> String {
        count == 0 ? "没有等你处理的事" : "\(count) 件事等你处理"
    }

    static let attentionLabel = "NyPi：有事等你处理"

    // MARK: Menus

    static let openNyPi = "打开 NyPi"
    static let newMessage = "新消息"
    static func globalShortcut(_ keys: String) -> String { "全局快捷键（\(keys)）" }
    static let checkForUpdates = "检查更新…"
    static let closeWindow = "关闭窗口"
    static let quitMenuBar = "退出菜单栏"
    static let stopServices = "停止所有 NyPi 服务…"

    static let aboutNyPi = "关于 NyPi"
    static let hideNyPi = "隐藏 NyPi"
    static let hideOthers = "隐藏其他"
    static let showAll = "全部显示"
    static let fileMenu = "文件"
    static let editMenu = "编辑"
    static let undo = "撤销"
    static let redo = "重做"
    static let cut = "剪切"
    static let copy = "拷贝"
    static let paste = "粘贴"
    static let selectAll = "全选"
    static let viewMenu = "显示"
    static let reload = "重新载入"
    static let actualSize = "实际大小"
    static let zoomIn = "放大"
    static let zoomOut = "缩小"
    static let windowMenu = "窗口"
    static let minimize = "最小化"
    static let zoom = "缩放"

    // MARK: Updates and stopping

    static let updatesTitle = "NyPi 更新"
    static let updateCheckFailed = "检查更新没有成功"
    static let updateCheckSaidNothing = "nypi update --check 没有输出。"
    static let updateNow = "立即更新"
    static let later = "稍后"
    static let updated = "NyPi 已更新"
    static let updateFailed = "更新没有成功"

    static let stopQuestion = "停止这台 Mac 上的所有 NyPi 服务？"
    static let stopHub = "Hub 将停止：再次启动前，Lucia 不做任何工作，也不回应任何人。数据会保留。"
    static let stopNode = "Node 将停止：再次启动前，Hub 无法使用这台 Mac。数据会保留。"
    static let stop = "停止"
    static let cancel = "取消"
    static let ok = "好"
    static let stopFailed = "NyPi 未能停止服务"

    // MARK: The window

    /// `hub` or `node`, as `nypi` names the command, by the part's own name.
    static func part(_ command: String) -> String { command == "node" ? "Node" : "Hub" }

    static let startingNyPi = "正在启动 NyPi…"
    static func boardNotServed(log: String) -> String { "Hub 还没有开始提供看板。它的日志在 \(log)。" }
    static let makingHub = "正在把这台 Mac 设为你的 Hub…"
    static let askingToJoin = "正在请你的 Hub 接纳这台 Mac…"
    static func commandEnded(_ code: Int32) -> String { "（命令结束，状态 \(code)）" }
    static func cannotStart(_ path: String) -> String { "无法启动 \(path)：" }
    static let back = "返回"

    static let welcome = "欢迎使用 NyPi"
    static let welcomeAbout = "Lucia 把一段对话和她的全部工作放在一台机器上，这台机器就是 Hub。其他机器作为 Node 加入，在本机执行 Hub 的调用。"
    static let useAsHub = "将这台 Mac 设为 Hub"
    static let joinExisting = "加入已有的 Hub"
    static let joinHub = "加入 Hub"
    static let join = "加入"
    static let entryPlaceholder = "入口（Hub 不在这个网络时填写，如 nypi.example.com:443）"
    static let codePlaceholder = "邀请码（选填）"

    static let stoppedTitle = "NyPi 已在这台 Mac 上停止"
    static func stoppedAbout(_ command: String) -> String { "\(part(command)) 和它的数据都保留着；再次启动前什么也不会运行。" }
    static func start(_ command: String) -> String { "启动 \(part(command))" }

    static let nodeTitle = "这台 Mac 是你 Hub 的 Node"
    static func nodeAbout(_ name: String, trust: String) -> String {
        let can = trust == "exec-only"
            ? "它在这里执行 Hub 的调用，不能与 Hub 对话。"
            : "它在这里执行 Hub 的调用。在 Hub 的看板上，或在终端里用 nypi 与 Lucia 对话。"
        return "\(name.isEmpty ? "这台 Mac" : name)（\(Words.trust(trust))）。\(can)"
    }
    static let nodeNotices = "这台 Mac 自己的通知仍会在这里提醒你。"

    // MARK: Banners

    static let approve = "允许"
    static let deny = "拒绝"
    static let admitPersonal = "作为我的电脑接纳"
    static let admitExecOnly = "仅执行任务"
    static let admitBrowser = "允许访问"
    static let refuse = "拒绝"
    /// A decision Lucia asks for: opens the window at her question.
    static let decide = "去拍板"

    static func approveTitle(_ tool: String) -> String { tool.isEmpty ? "允许调用工具？" : "允许 \(tool)？" }

    static func joinTitle(browser: Bool, name: String) -> String {
        if browser { return "有浏览器请求访问" }
        return name.isEmpty ? "有电脑请求加入" : "\(name) 请求加入"
    }

    /// The code as the page shows it (`123 456`), where it came from, and when to admit it.
    static func joinBody(code: String, from: String) -> String {
        let shown = code.count == 6 ? "\(code.prefix(3)) \(code.suffix(3))" : code
        return "验证码 \(shown)" + (from.isEmpty ? "" : " · 来自 \(from)") + "\n仅当对方屏幕显示此验证码时才允许。"
    }

    static let answerFailed = "这个答复没有送达"

    // MARK: The board's answers

    static let boardSilent = "看板没有响应。"
    static let answerNotSent = "答复无法发送。"
    static let boardChanged = "答复发送时看板变了，请重试。"
    static let noBoard = "这台 Mac 上没有运行看板。"
    static func boardAnswered(_ status: Int) -> String { "看板返回了 \(status)。" }

    /// What came of an answer sent from a banner (`ActionAnswer`): the outcome in the page's words
    /// (`outcomeWords` in the board page's `src/lib/words.ts`, said the same here), and the board's
    /// own words for why on a line of their own. Only the outcomes the app's actions can get are
    /// worded; any other says whether it worked.
    static func answer(_ answer: ActionAnswer) -> String {
        let said: String
        switch answer.code {
        case "approved": said = "已允许"
        case "denied": said = "已拒绝"
        case "gone": said = "已不在等待：进程已继续或已结束"
        case "admitted": said = answer.execOnly ? "已接纳 \(answer.name)（仅执行任务）" : "已接纳 \(answer.name)"
        case "turnedAway": said = "已拒绝 \(answer.name)"
        case "joinFailed": said = "未能答复这个加入请求"
        case "staleCsrf": said = "请重新载入看板后再试"
        case "failed": said = "看板处理时出错，可能什么都没有改变"
        case "notOwnPage": said = "只有看板自己的页面可以这样操作"
        case "tooLong": said = "内容太长"
        case "notAnAction": said = "看板不认识这个操作"
        default: said = answer.ok ? "完成" : "看板没有完成这个操作。"
        }
        return answer.detail.isEmpty ? said : "\(said)\n\(answer.detail)"
    }
}
