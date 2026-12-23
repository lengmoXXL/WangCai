<p align="center"><img src="desktop/build/icon.png" width="120" alt=""></p>

# 旺财 WangCai

旺财是一个面向本地与 SSH（安全外壳协议）远程机器的 macOS 桌面终端工作台：工作区、持久终端和文件视图
在同一个窗口里，窗口提供布局与插件管理，具体功能由插件实现。

业务逻辑位于 [WangCai-Core](https://github.com/lengmoXXL/WangCai-Core)；壳与 Core（业务内核）的职责划分、Core 的
来源见 [App 架构与通信](docs/architecture.md#壳与-core)。

<p align="center"><a href="#用键盘审查-codex-的改动"><img src="docs/assets/editor-refine/comparison.png" width="960" alt="旺财的 editor 工作区，左侧是 Codex 的 refine 会话，右侧并排对照 LSP（语言服务器协议）消息类型的改动。点击跳到全键盘操作录像"></a></p>

## 设计目标

- 旺财支持在远端机器上运行编码 agent（智能体，如 Claude Code），同时保持本机开发体验；因此采用远端后台进程，而不是把远程工作区当作 SSH 会话。
- 复用 Node.js 生态，获得优于终端渲染的显示效果。
- 把 Neovim 的扩展能力引入开发工作台应用。

## 交互演示

### 用键盘审查 Codex 的改动

https://github.com/user-attachments/assets/5468408d-af88-4fd7-a990-9cb33ba7e869

在 `editor` 工作区，左侧的 Codex 正在运行 `refine`。`Ctrl+Space`、`g`、`g` 在右侧打开 Git；`j`、`k` 用于选择文件，`Enter` 用于查看补丁。在新增行再次按 `Enter` 时，编辑器将并排显示修改前后的代码。

视频中，`gf` 打开工作区文件，`gd` 跳到 `LspProcess` 的定义，`gr` 列出项目里的引用。在引用列表中按 `Enter` 后，编辑器会显示编辑器插件启动语言服务时递增 `generation` 的那行代码。[MP4 原文件（57 秒，含同步按键）](docs/assets/editor-refine/keyboard-review.mp4)

[快捷键提示](docs/assets/editor-refine/shortcuts.png) · [Git 中的新增依赖](docs/assets/editor-refine/git.png) · [双栏差异](docs/assets/editor-refine/comparison.png) · [LSP 引用](docs/assets/editor-refine/references.png)

## 安装

1. 从 [Releases](https://github.com/lengmoXXL/WangCai/releases) 下载 macOS 包：
   Intel 机型选择 `x64`，Apple Silicon 机型选择 `arm64`。
2. 当前包是 ad-hoc（临时）签名；若 macOS 阻止打开，确认来源后在
   “系统设置 → 隐私与安全性”中允许打开。
3. 首次启动会先克隆并构建 Core（需要系统 `git` 与网络，见
   [壳与 Core](docs/architecture.md#壳与-core)），再安装官方工作区、文件和终端插件；App 自带构建这些
   插件所需的 Node 与 npm。本机与远端使用的 `wangcai` 节点由 Core 从 release 下载，App 不随包携带。
   同一版本的后续启动直接使用已安装的版本，不再联网；App 升级后的首次启动会重新拉取 Core，有更新时重建。

## 配置

入口是 `~/.config/wangcai/init.ts`，数据目录是 `~/.local/share/wangcai`。

启动时若入口不存在，Core 会生成该文件；修改该文件后需重启 App 生效。

入口用 `export default` 导出配置对象，无需构建：

```ts
export default {
  font: { family: 'Menlo, monospace', size: 13 },
  theme: {
    WangCai: { background: '#121314', accent: '#3994bc' },
    Midnight: { background: '#0d1117', surface: '#161b22', border: '#30363d' },
  },
  workspaces: [
    {
      id: 'terminal-agent',
      config: {
        machines: [
          { host: 'local', env: { PATH: '$HOME/.local/bin:$PATH', GOPATH: '$HOME/go' } },
          { name: '开发机', host: 'dev-box', env: { PATH: '$HOME/.local/bin:$PATH' } },
          { name: '测试机', host: 'test-box' },
        ],
      },
    },
  ],
  tabs: [
    { id: 'files' },
    { id: 'terminal', config: { font: { size: 15 } } },
  ],
};
```

顶层字段包括 `theme`、`font`、`network`、`workspaces`、`tabs`、`leader`、`timeout`、`keys`、`commands`。省略 `network` 表示直连，省略 `workspaces` 与 `tabs` 表示对应列表为空。`leader`、`timeout`、`keys`、`commands` 四项的写法见 [Core README 的「快捷键」](https://github.com/lengmoXXL/WangCai-Core#快捷键)。

`font` 为窗口和插件声明的字体字段提供默认值。`family` 是 CSS 字体列表，`size` 用像素，`lineHeight` 是字号的倍数。插件的 `config.font` 逐项覆盖全局值，两处都省略的字段使用插件默认值。

### 插件配置

工作区条目提供工作区列表与创建菜单，标签页条目提供右侧边栏视图，两者条目格式相同：

| 条目参数 | 说明 |
| --- | --- |
| `id` | 必填；插件标识，默认也用作插件目录名 |
| `repo` | Git 仓库 URL；不写 `repo`、也没有 `directory` 时使用官方 `WangCai-<id>` 仓库；`https://github.com/` 开头的链接按「网络访问（network）」配置访问 |
| `commit` | 交给 Git 检出的提交或引用，推荐完整 commit SHA |
| `directory` | 插件目录；相对路径从 `init.ts` 所在目录解析 |
| `config` | 插件自身配置 |

- 条目只写 `directory` 时，App 加载该目录的现成产物，不安装依赖，也不构建。
- 条目同时提供 `repo` 与 `directory` 时，App 将仓库安装到指定目录。
- 默认安装到 `~/.local/share/wangcai/plugins/<id>`。
- 条目未固定 `commit` 时，App 启动时复用已有构建，仅在点击插件更新后才拉取默认分支；
  固定 `commit` 时，App 按指定引用检出，因此写分支名并不表示始终跟随远端。
- 同一 `id` 重复出现时，先出现的条目生效（先读 `workspaces` 再读 `tabs`）；
  已安装的 `id` 不能换成另一个仓库。

### 主题参数

`theme` 按名字给出主题，值是配色片段（patch），颜色写 `'#rrggbb'`：`background`、`foreground`、
`cursor`、`selection`、`surface`、`overlay`、`border`、`muted`、`accent`，
以及 `black` 到 `brightWhite` 的 ANSI 调色板。

内置 `WangCai`（深色）与 `GitHub`（浅色，取自 GitHub 官方 Primer 色板）。
使用内置名称表示修改该主题，使用新名称表示新增主题。未指定的 token（配色项）保留基底值；
新主题以 `WangCai` 为基底，因此浅色自定义主题需要写出全部 token。

`<leader>ut` 列出所有主题供切换；选中的主题名称记录在 `~/.local/share/wangcai/data/core/theme.json`，下次启动沿用。
切换立即生效，终端、编辑器、预览与浮层同步换色，正在运行的程序不受影响。

### 网络访问（network）

```ts
network: {
  proxy: 'socks5://127.0.0.1:7890',
  mirror: 'https://ghfast.top/',
},
```

壳在安装或重建 Core 前，若 `init.ts` 已存在，会读取其中的 `network` 配置；首次安装时入口尚未生成，
因此克隆 Core 不会读取这些代理与镜像设置。正常启动时由 Core 加载配置：壳的 git 与 npm 从环境变量取得代理，
Core 下载 `wangcai` 节点时把同一份代理传给 curl。
`proxy` 写 `http://`、`https://` 或 `socks5://`。省略 scheme（协议前缀）时使用 `http://`，写 `socks://` 时使用 `socks5://`。socks5 使用远端域名解析。

`mirror` 是 GitHub 加速前缀：以 `https://github.com/` 开头的链接拼在它后面请求，其他 URL（含
`git@github.com:` 形式的仓库）保持原样。

### 官方插件配置

[terminal-agent](https://github.com/lengmoXXL/WangCai-terminal-agent)、
[terminal](https://github.com/lengmoXXL/WangCai-terminal)、
[files](https://github.com/lengmoXXL/WangCai-files)、
[git](https://github.com/lengmoXXL/WangCai-git)、
[editor](https://github.com/lengmoXXL/WangCai-editor)、
[preview](https://github.com/lengmoXXL/WangCai-preview) 均支持 `config.font`。terminal-agent 还有 `machines`、`images.maxCount` 等配置，
editor 还有 `fontSizes` 与 `lsp`，具体字段见各仓库的配置 schema（结构定义）。

### 机器配置

terminal-agent 的 `config.machines` 列出可用机器。`env` 由 Core 叠加到该机器上创建的终端、编码 agent
与语言服务等子进程；值中的 `$NAME` 在对应机器上用节点环境展开，名字只能是 shell 标识符。
`env` 不改变节点进程自身的启动环境。

本机无需声明，创建菜单始终包含“本机”。修改本机名称或添加环境变量时，使用
`{ name: '本机', host: 'local', env: { … } }`（`name` 可省略）。

### 连接 SSH 机器

SSH 机器需要预先配置免交互认证与主机指纹；App 不提供 SSH 密码输入框：

```sh
ssh -o BatchMode=yes dev-box 'uname -s -m'
```

远端需要可用的 SSH 服务和可写的安装目录，支持 macOS `x86_64 / arm64` 与 Linux `x86_64`。
下载在 App 所在机器完成，远端不需要 Node、npm、curl，也不需要访问 GitHub。

SSH 机器通过 `terminal-agent.config.machines` 中的 `{ name, host, env }` 条目配置；`host` 由系统 `ssh` 解析，
可填写 `~/.ssh/config` 中的别名。

首次连接会按平台安装或更新远端 `~/.local/bin/wangcai`；本机节点安装在本机数据目录的
`bin/wangcai` 下，同样由 Core 按版本下载。

## 开发文档

- [插件开发手册与示例](docs/plugins.md)
- [App 架构与通信](docs/architecture.md)
- [发布流程](docs/release.md)
- [SDK 接口参考](sdk/README.md)
- [插件测试工具参考](testkit/README.md)
