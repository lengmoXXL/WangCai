# @lengmoxxl/sdk：接口参考

SDK（软件开发工具包）连接本机或 SSH（安全外壳协议）机器上的旺财后台进程，提供终端、文件与子进程操作。插件入口与生命周期见
[插件开发手册](../docs/plugins.md)，进程关系见 [架构说明](../docs/architecture.md)。

## 插件上下文

插件上下文包含前后端共用的总线、UI（用户界面）调用、机器连接与宿主能力，各成员如下：

| 成员 | 说明 |
| --- | --- |
| `global` | 公共 `Bus`，广播到所有窗口与前后端 |
| `window` | 窗口 `Bus`，只在当前窗口（及其插件）之间收发 |
| `ui.handle<T>(method, handler)` | 后端注册方法，返回取消注册的 `Dispose` |
| `ui.publish(topic, data)` | 后端向本插件 UI 发事件，对应前端 `ui.subscribe` |
| `ui.subscribe<T>(topic, callback)` | 前端订阅本插件后端事件，返回取消订阅的函数 |
| `ui.request<T>(method, params?)` | 前端调用本插件后端方法，返回 `Promise<T>` |
| `connect(machine, signal?)` | 后端借用机器连接：`{ host?, env? }`，可带 `AbortSignal` |
| `request<T>(pluginId, method, params?)` | 后端跨插件调用方法，返回 `Promise<T>`；保留 id `workspaceAlias` 路由到当前工作区的 workspace provider（工作区提供方） |
| `host.dataDirectory` / `host.config` | 插件私有数据目录 / 本插件设置 |
| `host.tabs(options)` / `host.open(url)` | 前端打开右侧边栏标签页 / 用系统浏览器打开 http、https |
| `host.preview` | `{ url, message }`，HTML（超文本标记语言）预览 iframe（内嵌框架）的地址与握手消息 |
| `log` | 插件日志：`info`、`warn`、`error`；`file(name)` 另写 `<插件>.<name>.log` |
| `notify` | 窗口角落通知：`info`、`warn`、`error`，同时写入插件日志 |

请求与事件传可结构化克隆的数据，不传函数、DOM（文档对象模型）、PTY（伪终端）或连接实例。

`ui.handle` 注册的方法名不能包含 `:`；`ui.publish` 与 `ui.subscribe` 的主题由宿主添加插件 id 前缀，
`global` 与 `window` 使用原始主题，插件需为自定义主题添加命名空间（如 `directory-demo:opened`）。

`global` 和 `window` 是两个独立通道，同一主题名互不影响：

- `global` 发给所有窗口的插件与前后端，用于跨窗口共享状态（工作区列表、状态、主题等）。
- `window` 仅发给事件来源窗口及其插件。后端从 `ui.handle`、`keys` 或窗口订阅回调中发布时，目标为当前窗口；
  这些回调安排的异步任务沿用来源窗口。窗口订阅回调执行时，当前窗口就是事件来源窗口。在 `activate` 中启动、
  没有来源窗口的后台任务不能在 `window` 上发布。

`workspaceAlias` 是导出常量，值为 `@workspace`；没有当前工作区时 `request` 抛出错误。workspace provider
约定实现 `cwd({ workspaceId })` 返回该工作区目录，调用方通过它获取工作目录（cwd），不必关心工作区由哪个插件、
哪种终端实现承载。

`Bus`：`publish(topic, data): Promise<void>`、`subscribe<T>(topic, callback): () => void`。

`Dispose = () => void | Promise<void>`，用于在卸载时清理资源，不关闭用户仍需保留的 PTY。

`connect({})` 连接本机，`connect({ host })` 连接 SSH；`env` 由 Core（业务内核）叠加到该机器的终端与子进程，
`$NAME` 使用节点环境展开。宿主为相同机器复用连接并计数，每次取得连接对应一次 `disconnect()`。

`host.dataDirectory` 默认 `~/.local/share/wangcai/data/<plugin-id>`。

## 标签页

右侧边栏为每个导出 `open` 的插件保留一个标签页，所有工作区共享同一组标签页，每个工作区在标签页内各有一份内容。
`host.tabs({ id, title, tooltip?, workspaceId?, onClose?, mount })` 设置当前工作区在该标签页中的内容：
`id`、`title` 必填，`tooltip` 是标签上的悬停提示，缺省用 `title`；`workspaceId` 缺省使用当前工作区。
没有工作区时调用会被丢弃，插件的 `open` 只在有工作区后才会被调用。

`mount(container)` 返回 `TabContent` 对象，其中 `dispose` 必填，用于清理标签页资源；`onSelect?` 可选。
`host.tabs` 选项中的 `onClose?` 在移除标签页时先于 `dispose` 调用。
选中标签页、工作区刷新或右侧边栏重新显示时，宿主都可能调用 `TabContent.onSelect?`。

相同插件 id、工作区 id、标签 id 再次调用 `host.tabs` 会复用并选中。

`TabRecord = { plugin, id, workspaceId? }` 用于记录插件的标签页；当前 Core 调用 `open(context)` 时不传入
`record`，每个工作区的内容由 `host.tabs` 创建。

## 预览

插件使用 `host.preview.url` 创建 iframe，设置 `sandbox="allow-scripts"`，不得添加
`allow-same-origin`；插件在收到来源为该 iframe、`event.data === host.preview.message` 的消息后，
向该 iframe 的 `contentWindow` 调用 `postMessage(html, '*')`。预览会执行其中脚本。

## 快捷键

`@lengmoxxl/sdk/keys` 提供前端键位绑定：声明按键序列及其动作，窗口级键位通过前缀树（trie）复用同一套匹配逻辑。

```ts
import { bindKeys } from '@lengmoxxl/sdk/keys';

bindKeys(panel, [
  { keys: 'j', run: () => move(1) },
  { keys: 'gg', run: () => move(-Infinity) },
  { keys: '<C-l>', run: open },
]);
```

- 序列按 Neovim 记法写：`gg`、`<C-l>`、`<Enter>`、`<Down>`；字母区分大小写，字母上的 Shift 体现为大写（`<S-x>` 与 `X` 同一个键），只有具名键（如 `<S-Tab>`）才把 Shift 当作修饰符。
- 绑定只在焦点位于 `element` 内时生效；按下没有对应动作的键不拦截，页面仍正常接收。
- 一个既能结束又能继续的前缀（`g` 与 `gg`）会等待 800ms（可用 `timeout` 修改）后执行；等待期间再次按键则继续匹配，按其他键则结束等待并用该按键重新匹配（该按键的绑定仍正常执行）。点击页面也会取消等待。
- 元素内有输入框时，默认只有写了 `insert: true` 的绑定在框内生效（输入框内的字符由输入框自身处理）；页面本身为编辑器时，`bindKeys` 使用 `{ fields: 'all' }`。
- `repeat: true` 让绑定在按住时也响应：系统产生的每次重复按键都会再次执行，`j`、`<Down>` 等移动键依赖它连续移动；
  未写 `repeat` 的绑定按住时只执行一次，重复按键留给元素自身；只有单次按下即可完成的绑定可以使用 `repeat`，等待前缀期间的重复按键不计入。
- `ignore(event)` 直接放行某些按键。
- 返回值为解绑函数，可作为 React `useEffect(() => bindKeys(...))` 的返回值；序列的中间状态按元素保存，重新绑定不会打断已输入一半的 `gg`。

窗口级键位（`init.ts` 的 `keys`、插件的 `keys` 导出、leader（前缀键）与 which-key（按键提示））与插件页使用同一套匹配：Core 通过
`bindTries` 传入按页面选择的 trie、显示提示与离开焦点的回调，绑定本身仍由主进程执行。

## 插件配置

`host.config` 是浅合并，自定义字段不应命名为 `theme`，配色键见
[README 主题参数](../README.md#主题参数)。

插件 `config` 是嵌套对象，叶子声明 `type` 与可选的 `default`。宿主只保留 schema（配置结构）声明的键。
插件配置缺失或类型不符时，字体字段先尝试继承 `init.ts` 顶层的 `font`，再取 schema 默认值；其他字段直接取 schema 默认值。
`array` 内部条目由插件验证。

## 工作区协议

在 `init.ts` 的 `workspaces` 中列出的插件通过 `ui.handle` 提供以下方法：

| 方法 | 返回值或约定 |
| --- | --- |
| `workspaces()` | 返回 `WorkspaceRow[]`，按显示顺序；宿主分组后，组内仍保持此顺序 |
| `workspace-menu()` | 返回 `WorkspaceMenuItem[]` |
| `workspace-create({ key, after? })` | 返回 `{ id }`；`after` 是工作区 id，新工作区排在它后面；它属于分组时，新工作区也加入同一分组 |
| `workspace-select({ id })` | 选中工作区 |
| `workspace-close({ id })` | 关闭工作区 |
| `workspace-rename({ id, name })` | 名字为空时，provider 使用其跟随的名称 |
| `workspace-move({ id, before? })` | `before` 是目标工作区 id，不是索引；省略为末尾，只允许同一 provider 内拖动 |

provider 要保证工作区 id 在来自所有 provider 的行中唯一。

`error` 由 provider 给出并在重试成功后清除，宿主不禁用带 `error` 的菜单项。

`WorkspaceRow.status` 是工作区中编码 agent（智能体）的状态，取 `'idle'`、`'working'` 或 `'finished'`，
缺省为 `'idle'`。宿主在行的左端（名字前的图标）显示状态，行的右端在有内容时显示仓库摘要。

点击已完成的工作区行（包括其状态图标）会选中该工作区，并将窗口中该行的状态清为 `'idle'`；
该操作不修改 provider 的状态。该工作区报告其他状态后，再次报告 `'finished'` 才会重新显示完成状态。

公共主题约定如下：

| 主题 | 通道 | 数据或约定 |
| --- | --- | --- |
| `workspaces` | `global` | provider 在行变化时发布，宿主重新请求列表 |
| `workspace:active` | `global` | provider 发布 `WorkspaceActive \| null` |
| `workspace:query` | `global` | 视图请求 provider 再发布当前工作区 |
| `workspace-status` | `global` | provider 发布 `{ id, status }`，`status` 与 `WorkspaceRow.status` 同义，宿主直接更新该行 |
| `workspace-git` | `global` | provider 发布 `{ id, git }`，`git` 是 `{ branch, ahead, behind, dirty }`：分支名、待推送与待拉取的提交数、工作区是否有未提交改动；`null` 表示该工作区不是 Git 仓库 |
| `onclick` | `window` | `FileClick` |

表中按 `{ id, … }` 直接写出的载荷结构由主题定义，不由 SDK 导出类型描述。

字段类型见 SDK 导出的 `WorkspaceRow`、`WorkspaceStatus`、`WorkspaceMenuItem`、`Machine`、
`WorkspaceActive` 与 `FileClick`，定义在 `sdk/types.ts`。

## 机器接口

机器接口由连接与重连、终端、文件、短期命令和长期进程五部分组成。

### 连接与重连

`MachineConnection`：`ready`（首次连接就绪的 `Promise`）、`state`、`port`（loopback 端口，即本地回环端口；
SSH 连接中为本地转发端口）、`onState(callback)`、`retain()`（连接层使用）、`disconnect()`，以及 `pty`、`fs`、`subprocess`。

`MachineState` 含 `status`、`error?`、`sessions`、`generation`。

断线会自动重连，为已挂载的终端与进程重新执行 attach，并恢复文件订阅；失败的请求与输入不会自动重放，
后台进程重启后旧 PTY 与进程失效。

### 终端（PTY）

`connection.pty` 提供以下方法：

| 方法 | 作用 |
| --- | --- |
| `list()` | 列出会话 |
| `cwd(id)` | 查询会话工作目录 |
| `create(size?, options?)` | 创建终端会话 |
| `attach(id)` | 挂载会话，复用句柄 |
| `close(id)` | 结束 shell 与后台子孙进程 |

`create` 默认使用 24 行 80 列。`size` 使用 `Size`，字段为整数：rows 2–300，cols 2–500。

`options.cwd` 使用绝对目录，省略时在后台进程的 HOME 下启动；
`options.env` 是额外提供给该 shell 的环境变量，值均为字符串；
`options.label` 是调用方给该会话指定的名称。

`Session` 有 `id, title, label`、`pid, rows, cols`、`exit_code: number | null`；
`title` 是后台按 shell 与 pid 生成的默认名，显示时使用 `label ?? title`。

`Pty`：`id`、`onSnapshot(callback)`、`onData(callback)`、`write(data)`、`resize(size)`、
`detach()`（停止挂载，不关闭 shell）。

`Output = { data: Uint8Array; seq: number }`，`Snapshot` 额外有 `rows, cols`,
以及可选的 `program_status`：node 维护的当前 OSC 7501 记录 `{ id?, state }[]`（从未收到过为 `null`，清空后为 `[]`）。

字节包含终端控制序列，应交由终端模拟器处理；快照不能作为键盘输入重新发送。

`receive` 与 `release(error?)` 由连接层使用。

### 文件

`connection.fs`：`stat(path)` 返回 `{ isDirectory: boolean } | null`、`readDirectory(path)` 返回
`DirectoryEntry[]`（`{ name, isDirectory }`）、`readFile(path)` 返回原始字节、`writeFile(path, bytes)`
写入完整内容（先写入同目录临时文件再替换，读取结果要么是旧内容，要么是新内容）。

路径为绝对路径，`readFile` 与 `writeFile` 上限 16 MiB；SDK 不提供删除或上传接口。

`connection.fs.watch(path, options, callback)` 订阅该路径的变化，`options.recursive` 决定是否含子目录。
返回 `Promise<() => void>`：等待该 Promise 完成后得到关闭订阅的函数；连接彻底关闭（最后一个持有者 `disconnect()`）时，订阅也随之结束。

回调收到 `FileChanges = { created, modified, removed }`，路径以订阅时给的根路径开头。
事件在静默约 200ms 后批量投递，最长等待 2 秒。

macOS 使用 FSEvents，创建与删除多数时候报成 `modified`；Linux 使用 inotify，三类事件齐全。

### 短期命令（exec）

`connection.subprocess.exec(program, args, options)`：`args` 是独立 argv，不经 shell 展开；
`options.cwd` 是绝对工作目录，`options.env` 覆盖继承的环境变量。

返回 `{ stdout: Uint8Array; stderr: Uint8Array; code: number }`，非零退出码仍返回结果。
无法启动、超时、输出超限或被信号终止时 reject。

stdin 关闭，执行上限 15 秒，SDK 等待响应上限 20 秒，stdout 与 stderr 各最多 8 MiB；
断线取消未完成的 exec。长时间或交互操作应使用 `subprocess.spawn` 或 PTY。

### 长期进程（spawn）

`connection.subprocess.spawn(program, args, options)`（`options` 同 `exec`）启动一个
长期存活的进程，stdin、stdout、stderr 都是管道，返回 `ProcessInfo = { id, pid, exit_code }`。

`attach(id)` 复用句柄，未 attach 前不接收输出；`close(id)` 结束进程及其进程组。

进程由后台进程持有。除显式 `close` 外，仅当启动该进程或最后 attach 该进程的连接已断开，
且 60 秒内没有其他连接再次 attach 时，节点才会自动回收该进程。

`Process`：`id`、`onData(callback)`、`onExit(callback)`、`write(data)`。

`ProcessOutput = { data: Uint8Array; seq: number; stream: 'stdout' | 'stderr' }`，两路输出各自按序到达，
`seq` 单调递增，跨两路的先后以 `seq` 为准。

`onExit` 给出退出码（被信号结束时按 shell 的 128+signal），节点来不及投递时给出 `undefined`，此时
输出流已不可信，进程可能仍在运行，需要重新 `spawn`。

`write` 按 32 KiB 分片、按序应用，进程退出后 reject；写入前需先 `attach`。

`receive` 与 `release(error?)` 由连接层使用。

## 独立 Node 客户端

插件使用 `context.connect`；插件之外的代码使用 `openMachine`：

```ts
import { openMachine } from '@lengmoxxl/sdk';

const connection = await openMachine({ type: 'local', binary: '/path/to/wangcai' });
await connection.fs.readDirectory('/');
connection.disconnect();
```

`openMachine` 返回 `Promise<MachineConnection>`。连接选项包含 `type`、`host`、`binary`、`agent`、`env` 与 `signal`：

- `type`：`'local'` 或 `'ssh'`。
- 本机连接可提供 `binary`；SSH 连接必须提供 `host`（系统 ssh 目标或别名），并可选提供 `agent`（`InstallAgent`）。不传 `agent` 时 SDK 不下载二进制。
- 本机与 SSH 连接都支持 `env`（节点启动时携带的环境；值中的 `$NAME` 使用运行节点所在机器的环境展开）与 `signal`。

SSH 连接使用 BatchMode（非交互认证模式）。

`agentCommand(command, env)` 返回拼接后的 shell 命令：在 PATH 前加入远端 `$HOME/.local/bin`，
并附带当前进程的 WANGCAI_HOME 与 `env` 参数中的环境变量；值中的 `$NAME` 留给远端 shell 展开。命令本身
不做转义，只能传入可信内容。

## 壳与 Core 的约定

`@lengmoxxl/sdk/bridge` 是壳（桌面应用 App）与 Core 共享的契约：窗口使用的三个 scheme（协议）、桥的两个 channel（通道）、
壳向窗口发送的 topic（主题）、界面字体、安装阶段、跨桥类型，以及 `contractVersion`。Core 启动时向壳报告
`contractVersion`，壳据此拒绝按旧契约构建的版本。壳与 Core 各自使用一份 SDK，因此修改该契约需要
发布新版本。插件不需要此模块，插件使用的接口即插件上下文列出的成员。
