# App 架构与通信

旺财由 Electron 界面与插件、SDK（软件开发工具包）、CLI（命令行工具）和机器上的 Rust 后台进程组成：界面负责展示与交互，
后台进程执行终端、文件与子进程操作，SDK 连接两者。

代码中的 terminal node / Node 指 Rust 后台进程，不是 Node.js；agent 指 Core（业务内核）安装到远端的那份
`wangcai`，不是编码 agent。

## 壳与 Core

App（本仓库）负责 preload（预加载脚本）桥、打包和安装。Core 加载 `init.ts` 后把安装清单和启动入口交给壳，并负责机器连接（含远端 agent）、
工作区、标签页、窗口界面以及窗口本身（`BrowserWindow`、菜单、导航策略和窗口状态）。壳通过 `CoreHost` 提供已安装插件和 Electron
能力。双方共享的桥接契约（scheme 协议、topic 主题、channel 通道、`contractVersion` 与跨桥类型）在
[@lengmoxxl/sdk](https://www.npmjs.com/package/@lengmoxxl/sdk) 的 `bridge` 模块。

壳先确认数据目录里是否存在构建好的 Core。缺少 Core 时，若 `init.ts` 已存在，壳读取其中的代理和镜像设置，再克隆仓库并用自带的
Node.js 构建到 `plugins/core`；首次安装时入口尚未生成，克隆 Core 不读取这些设置。App 升级后的首次启动会回到仓库拉取 Core，
有变化时重建。源码和构建结果（`dist`）位于同一目录，启动时直接加载。插件页中 Core 对应行的「更新」同样会回到仓库重新拉取，
有更新时重建并重启。因此更新业务逻辑既不需要发布 App，也不需要每次启动都联网。Core 界面启动后，插件安装与 Core 重建的进度和
结果显示在插件页的对应行上，更新与重试按钮也在该行；首次安装 Core 时还没有 Core 界面，进度显示在壳自身的启动窗口里。

## 进程与通信结构

系统由壳、Core 主进程、Core 渲染进程与 Rust 后台进程组成。壳向 Core 提供 Electron 能力与已安装插件目录；
Core 主进程通过 preload 与 IPC（进程间通信）服务渲染进程；渲染进程经 SDK 连接本机或 SSH 的 Rust 后台进程；CLI 可启动
后台进程，也可经 WebSocket 连接现有后台进程。Core 通过 `CoreHost` 获取路径、协议、插件安装、消息发送与窗口能力，
Electron 的 `BrowserWindow`、`Menu` 与 `ipcMain` 由壳经 `CoreHost.browser` 提供。各部分关系如下：

```text
App 所在机器
  壳 Electron Main（preload 桥、打包、装插件、Core 加载与重建、提供 Electron 能力）
        | CoreHost：路径与版本、协议与网络请求（fetch）、插件安装与状态、消息发送、外部链接、窗口能力
  Core Main（读取 init.ts、插件 main.cjs、连接池、agent 安装、窗口管理）
        | preload + Electron IPC：请求、结果与事件
  Core Renderer（窗口内容、工作区、插件 ui.js）
        | SDK
        +-- 本机 WebSocket ------> 本机 Rust 后台进程（伪终端 / 文件 / 子进程）
        +-- 本地转发端口 -- SSH --> 远端 Rust 后台进程（伪终端 / 文件 / 子进程）
CLI：启动后台进程，或经 WebSocket 查询状态、停止服务、列出并接管终端
```

## 通信

通信分为插件前后端调用、跨插件总线、控制与终端消息，以及终端直连四类。

前端 `context.ui.request` 经 preload 与 Electron IPC 到达本插件后端的 `context.ui.handle`，
返回值或错误再传回；后端 `context.ui.publish` 对应前端 `context.ui.subscribe`。

`context.global` 是跨插件总线：工作区 provider（工作区提供方）用它发布活动工作区，文件视图等插件据此切换内容。
`context.window` 是同一套总线的窗口通道：只发给当前窗口及其插件，用于文件点击等窗口内交互。

控制请求使用 JSON，以请求 id 对应结果或错误；终端快照与输出使用二进制消息，快照重建屏幕，
后续输出按序更新终端模拟器。

终端视图也可从后端取得本地端口，直接连接 WebSocket 读取输出，不必把每块输出都经 Electron
IPC 转发；后台只监听 loopback（回环地址）。

## 本机与 SSH 机器

SDK 连接机器有两种路径：

- 本机：SDK 连接 Rust 后台进程的 loopback WebSocket 端口，后续 PTY（伪终端）、文件与子进程操作均使用该连接。
- SSH 远端：Core 安装匹配远端平台的 agent；SDK 通过 SSH 执行远端 CLI，系统 SSH 用 `-L` 把本地 loopback 端口
  转发到远端 loopback 端口，SDK 连接本地转发端口后使用与本机相同的机器 API。

## CLI 后台与终端生命周期

`wangcai` 节点同时提供 CLI 命令与后台进程，由 Core 管理，App 不随包携带：Core 按自身固定的版本从
`agent-v<版本>` release（发布页）下载，本机安装到数据目录的 `bin/wangcai`，远端经 SSH 写入
`~/.local/bin/wangcai`，两边都按发布时随附的同名 `.sha256` 校验。更换节点因此不需要发布 App，只需更新 Core。

`wangcai server start --json` 复用可用的当前版本后台，或启动独立后台进程；`status` 与
`stop` 使用发现信息连接后台服务。发现信息包含 pid、端口、实例标识与协议版本，用于定位和
校验服务，不保存 shell（命令行解释器）或 PTY 状态。

后台进程持有 shell 与 PTY，屏幕状态保存在内存中：关闭窗口或释放 SDK 连接不会结束会话，
重新连接可取得屏幕快照；关闭某个 PTY 会结束该会话并丢弃恢复记录。`server stop` 或机器重启会结束后台进程
与内存中的屏幕状态，但节点下次启动时会按终端程序留下的恢复记录（OSC 7577）恢复终端并重新启动其中的程序；
只有没有恢复记录或已被关闭的会话才会永久结束。

`wangcai terminal attach` 连接与 SDK 相同的 loopback WebSocket 端口：输入与尺寸变化送到
PTY，输出回送到本地终端。
