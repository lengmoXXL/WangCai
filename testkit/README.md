# @lengmoxxl/wangcai-testkit

该包用于测试插件：使用独立的用户主目录（home）、列出被测插件构建目录的 `init.ts` 与预装好的 Core（业务内核）
启动一个真实的旺财窗口；面板 DOM（文档对象模型）与插件自身的约定留在插件仓库中。

## 前提

运行测试的仓库旁需要两个已构建的 checkout（检出目录），默认从 `process.cwd()` 解析：

- `../WangCai`：App（桌面应用；`desktop/dist`、`desktop/node/bin/node`、`wangcaicli/dist/debug/wangcai`）
- `../WangCai-Core`：Core（`dist/main.cjs`）

`WANGCAI_CHECKOUT` 与 `WANGCAI_CORE_SOURCE` 可指向其他 checkout，例如某个 worktree（工作树）。

被测插件需要先构建出 `main.cjs`。`init.ts` 条目只写 `id` 时，该包从相邻的 `../WangCai-<id>` 读取，缺少构建时抛出错误；
条目写了 `directory`（如示例）时，该包直接读取该目录，是否已构建由调用方负责。

`harness.cjs` 直接 `require('playwright-core')`；`playwright-core` 是本包唯一的运行时依赖（peerDependency，对等依赖），
从 npm registry（注册表）安装时会自动安装。

## 用法

```js
const { test } = require('node:test');
const assert = require('node:assert/strict');
const { withWindow } = require('@lengmoxxl/wangcai-testkit');

test('the Git tab follows the terminal', { timeout: 180000 }, () => withWindow('wangcai-git', {
  workspaces: ['terminal-agent'],
  tabs: ['files', { id: 'git', directory: __dirname + '/..' }],
}, async ({ page, errors }) => {
  // …在右侧边栏打开 Git 视图，驱动面板…
  assert.deepEqual(errors, []);
}));
```

回调 `body` 收到 `{ home, env, page, errors }`：本次用例的临时 home 及其环境变量、窗口页面，以及页面报告的错误
（`pageerror` 与 `console.error`；插件抛错时该数组非空）。

`node --test` 为每个文件启动一个进程，文件内用例依次执行，文件之间按机器默认并发数执行；每个用例自行启动窗口。
同一进程内也可以用 `describe(..., { concurrency })` 并行运行用例：每个用例使用独立的 home、Electron 用户数据目录与窗口。
用例之间共享系统剪贴板；同一进程内的用例还共享 `configure` 设置的默认时限。

### 共享实例

同一进程内用例较多时，可以让插件表相同的用例复用一份 app 实例。每个用例结束后会关闭旧工作区、删除 home 下的测试文件、恢复 `data` 与 `logs` 快照、清空页面存储并重新加载页面；已安装的 Core、Electron 用户数据目录与插件主进程内存继续保留。
测试文件入口把本进程已加载的 testkit 交给 `shared.cjs`，即可沿用同一份 `configure` 设置：

```js
const testkit = require('@lengmoxxl/wangcai-testkit');
const { withWindow } = require('@lengmoxxl/wangcai-testkit/shared.cjs')(testkit);
```

`shared.cjs` 导出 `withHome` 与 `withWindow`；同一进程内通过它调用的用例按顺序运行。`withHome` 每次启动全新实例；`withWindow` 在插件表或入口文件内容变化、启动时已有工作区、没有测试重置钩子且启动时已有非空通知日志、改了主题、留下 provider 错误、开了无法关闭的额外窗口，或调用了会在重载后保留页面状态的设置（`page.clock`、`page.emulateMedia`、`page.route`、`page.unroute`、`page.unrouteAll`、`page.addInitScript`、`page.setExtraHTTPHeaders`、`page.exposeFunction`、`page.exposeBinding`、`page.addLocatorHandler`、`page.setViewportSize`、`page.setDefaultTimeout`、`page.setDefaultNavigationTimeout`）时，自动改用全新实例。用例写的通知日志在 Core 支持测试重置钩子时随页面重载恢复并重置，否则也会改用全新实例。重置失败时会输出原因并改用全新实例。

机器较慢或并发较高时，窗口启动与渲染耗时增加，默认时限可能不足：未设置对应环境变量时，测试代码可调用
`configure({ timeout, actionTimeout })` 调大时限，该配置对本进程所有用例生效；设置了 `WANGCAI_TEST_UNTIL_TIMEOUT` 或
`WANGCAI_TEST_ACTION_TIMEOUT` 时以环境变量为准（例如 `test/run.cjs` 用它统一收紧等待），需要更长等待时调整环境变量，或在单个等待显式传 `timeout`
（超过 `WANGCAI_TEST_MAX_WAIT` 时还需传 `unbounded: true`）。

一次运行结束或按 Ctrl-C 终止后，该包启动的 Electron 进程与 `wangcai` 节点（agent）进程不会残留。

### 手动试用

手动试用的脚本通过 `node` 运行，不做断言，并在结尾调用 `holdOpen()`。

`holdOpen()` 返回的 Promise（异步结果对象）永不兑现，因此 `await holdOpen()` 不会返回，该脚本不能放进 `test/*.test.cjs`，
否则该文件会一直不结束。

```js
const { holdOpen, withHome } = require('@lengmoxxl/wangcai-testkit');

withHome('wangcai-play', {
  workspaces: ['terminal-agent'],
  tabs: ['files', 'terminal-agent'],
}, async ({ home, open }) => {
  const { page } = await open();
  console.log(`${await page.title()} is up on ${home}; Ctrl-C ends it`);
  await holdOpen();
}, true);   // 窗口置于前台
```

### 环境变量

测试运行时可用环境变量统一收紧等待，避免失败用例长时间占住并发槽位：

以下由本包直接读取：

- `WANGCAI_TEST_UNTIL_TIMEOUT`：`until` 的默认等待上限
- `WANGCAI_TEST_ACTION_TIMEOUT`：窗口单步操作默认超时
- `WANGCAI_TEST_MAX_WAIT`：`until` 的硬上限；个别需要更长等待的用例可传 `{ unbounded: true }`

单测超时缩放不由本包实现：需要测试入口的 preload（例如 `--require` 包装 `node:test` 的 `test`）读取以下变量并改写 `test(..., { timeout })` 声明：

- `WANGCAI_TEST_TIMEOUT_SCALE`：按此比例缩放声明的超时
- `WANGCAI_TEST_MIN_TEST_TIMEOUT`：缩放后的测试超时下限，不低于该值

## 导出

模块导出以下成员：

| 成员 | 作用 |
| --- | --- |
| `wangcaiApp()` | 被测 App 的 checkout 路径（可通过 `WANGCAI_CHECKOUT` 更换），用于获取 `wangcaicli/dist/debug/wangcai` 这类二进制 |
| `configure({ timeout, actionTimeout })` | 修改本进程等待的默认时限：`timeout` 是 `until` 的默认时限（默认 60000 毫秒），`actionTimeout` 是窗口上单步 Playwright 操作的默认时限（默认 15000 毫秒）；单个 `until` 仍可自带 `timeout`；对应环境变量优先于这里的默认值 |
| `until(holds, { act, timeout, interval = 50, unbounded = false })` | 等待条件成立：提供 `act` 时每轮先执行一次再等待；`timeout` 与 `interval` 以毫秒计，按给定的 `timeout` 截止，以最后一次 `holds` 的返回值为判定结果（超时未成立时断言失败）；`unbounded: true` 跳过 `WANGCAI_TEST_MAX_WAIT` 的上限 |
| `serveRenderer(env)` | 异步启动 checkout 的渲染进程（renderer）开发服务器，让之后在该 env 上打开的窗口从该服务器加载，用于查看 App 自身的界面代码而非构建产物；`await` 后返回停止该服务器的函数 |
| `withHome(prefix, lists, body, focused = false)` | 执行一次运行，准备临时 home、Core、按 `lists` 写入的插件表并负责收尾；`focused` 为 `true` 时将窗口置于前台；回调 `body` 收到 `{ home, env, open }`，`open()` 可反复调用以重开窗口 |
| `withWindow(prefix, lists, body)` | 为一个用例创建单个窗口，同时准备临时 home、Core 和按 `lists` 写入的插件表，并负责收尾；回调 `body` 收到 `{ home, env, page, errors }` |
| `holdOpen()` | 保持脚本运行，直到按 Ctrl-C 结束本次运行 |

`withHome` 的 `open()` 返回 `{ desktop, page, close }`。测试进程的 `HOME` 不变；测试进程连接该 home 的
`wangcai` 节点（例如使用 `openMachine`）时，调用方需传入 `env: { HOME: home, WANGCAI_HOME: home }`。用例环境里的
`WANGCAI_HOME` 指向该 home，Electron 的用户数据目录固定在 `<home>/electron`。
