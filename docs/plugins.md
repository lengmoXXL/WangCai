# 插件开发手册

插件是一个目录：App（桌面应用）负责安装与更新，Core（业务内核）负责加载、布局与机器连接，插件只负责自身功能。

完整进程图、CLI（命令行工具）后台进程与通信方式见 [架构说明](architecture.md)。

## 插件入口与生命周期

插件入口由后端 `main.cjs` 与可选的前端 `ui.js`、`ui.css` 组成。各文件与导出项的职责如下：

| 文件 / 导出 | 要求 | 作用 |
| --- | --- | --- |
| `main.cjs` 的 `activate(context)` | 必须 | 接收 MainContext，注册后端功能 |
| `main.cjs` 的 `config` | 可选 | 声明插件配置 schema（结构定义） |
| `main.cjs` 的 `keys` | 可选 | 插件自带的快捷键，见 [Core README 的「快捷键」](https://github.com/lengmoXXL/WangCai-Core#快捷键) |
| `ui.js` 的 `mount(container, context)` | 有界面时必须 | 接收 UiContext，挂载主视图或初始化右侧边栏插件 |
| `ui.js` 的 `open(context)` | 可选 | 为每个工作区的右侧边栏标签页创建内容时调用 |
| `ui.js` 的 `title` | 可选 | 右侧边栏标签页名称，缺省使用插件 id |
| `ui.css` | 可选 | 插件样式；由宿主加载，需限定 CSS（层叠样式表）作用范围 |

完整参数、返回值和事件约定见 [SDK（软件开发工具包）参考](../sdk/README.md)。

快捷键触发 `core:show-view` 显示视图时，宿主先把焦点移到该视图，再在其元素上派发 DOM（文档对象模型）事件 `wangcai:shown`。
界面据此让自绘输入组件（例如终端）获得键盘焦点；新视图的内容可能尚未挂载，界面需要在挂载后再次绑定。

`open` 存在时，宿主隐藏该插件的主视图容器，并在右侧边栏为该插件保留一个标签页。

右侧边栏标签页插件仍需导出 `mount`；仅通过 `open` 展示内容时，`mount` 可以为空。

`context` 由宿主传入：

- **后端 MainContext**：注册 `ui.handle`，访问 Node.js API（接口）、机器连接及数据目录，订阅机器上的文件变化。
- **前端 UiContext**：调用 `ui.request`、订阅事件、创建右侧边栏标签页。
- **两端 global / window**：跨插件的公共事件总线。`global` 广播到所有窗口，适合工作区状态等共享数据；
  `window` 仅发往当前窗口及其插件，适合 `onclick` 等窗口内交互。

后端插件是可信代码，拥有 Node.js 权限，不是隔离沙箱。

`activate` 与 `mount` 可以返回清理函数，也可以异步返回清理函数。清理函数在插件卸载时由宿主调用，
负责注销 handler（处理函数）、取消订阅、清理计时器与界面，并归还插件取得的机器连接。这些资源必须在插件卸载时释放，
不能依赖关闭 App 回收。

## 示例：目录浏览插件

示例位于 [examples/directory-plugin](../examples/directory-plugin)。

### 1. 准备与构建

开发环境需要 Node.js 22+ 与 npm。

```sh
cd examples/directory-plugin
npm install
npm run typecheck
npm run build
```

构建产物直接输出到插件目录顶层。

### 2. 后端：schema、请求与 SDK

[main.ts](../examples/directory-plugin/main.ts) 声明 `config` schema，并在 `activate` 中通过
`context.ui.handle<{ path: string }>('list', …)` 响应请求：`context.connect` 取得机器，
`machine.fs.readDirectory` 读取目录，`context.ui.publish('listed', …)` 通知前端。`config` 中
`host` 留空表示本机，填写 SSH 别名表示远端；`directory` 是该机器上的绝对路径。

`handle<{ path: string }>` 描述传入参数，handler 的返回值成为
`context.ui.request` 的结果。泛型只提供 TypeScript 检查，
不会对运行时数据做校验；输入不可信时需由插件验证。

### 3. 前端：请求、事件与标签页

前端只使用 `import type` 引入 SDK 类型，不把 Node SDK 打包到浏览器。

[ui.ts](../examples/directory-plugin/ui.ts) 导出 `title`、空的 `mount` 与 `open`；`open` 使用 `context.host.tabs` 为当前工作区
注册标签页内容，标签页的 `mount(panel)` 绘制按钮与输出区；`context.ui.subscribe` 订阅后端事件，按钮通过 `context.ui.request('list', …)` 获取结果。

### 4. 构建方式

宿主以 CommonJS 格式加载 `main.cjs`，以 ES module 格式加载 `ui.js`。[build.mjs](../examples/directory-plugin/build.mjs)
用 esbuild 分别产出这两份，`platform` 分别设为 `node` 与 `browser`。

浏览器依赖、worker（工作线程）、字体等资源必须留在插件目录中，并能用相对路径引用。

### 5. 接入 App

在 [init.ts 的 `tabs`](../README.md#配置) 中保留原有条目，再添加：

```ts
{
  id: 'directory-demo',
  directory: '/absolute/path/WangCai/examples/directory-plugin',
  config: { host: '', directory: '/' },
}
```

将条目中的 `directory` 改为实际克隆目录的绝对路径。

重新构建插件并重启 App，然后在右侧边栏点击 **Directory** 标签页，
点击 **Read directory** 后应出现目录条目。

验证远端时，将 `config.host` 改为已配置免交互认证的 SSH 别名，
`config.directory` 也需改为远端存在的绝对目录。

若要从本仓库运行 App（宿主），还需要 Rust 与 Cargo 工具链（根目录 `npm run build` 会执行 `cargo build`），
然后在仓库根目录执行：

```sh
npm ci
npm run build
WANGCAI_HOME=/tmp/wangcai-plugin-demo npm start
```

首次启动会在 `/tmp/wangcai-plugin-demo/.config/wangcai/init.ts` 生成入口。该次启动还需要安装 Core
（见 [壳与 Core](architecture.md#壳与-core)），因此需要联网，耗时也更长。将示例条目加入入口并重启 App
后，即可看到该插件。

## 发布与扩展

发布到 Git 仓库时，提供能写出 `main.cjs` 的 `npm run build`，
再以 `{ id, repo }` 接入。首次安装执行 clone、npm install 与 build；
更新产生新构建时，宿主安装插件后由 Core 重新加载。

也可以分发预构建目录，用户通过仅含 `id` 与 `directory` 的条目接入。
