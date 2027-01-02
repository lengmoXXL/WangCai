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

机器较慢或并发较高时，窗口启动与渲染耗时增加，默认时限可能不足：测试代码可调用
`configure({ timeout, actionTimeout })` 调大时限，该配置对本进程所有用例生效。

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

## 导出

模块导出以下成员：

| 成员 | 作用 |
| --- | --- |
| `wangcaiApp()` | 被测 App 的 checkout 路径（可通过 `WANGCAI_CHECKOUT` 更换），用于获取 `wangcaicli/dist/debug/wangcai` 这类二进制 |
| `configure({ timeout, actionTimeout })` | 修改本进程等待的默认时限：`timeout` 是 `until` 的默认时限（默认 60000 毫秒），`actionTimeout` 是窗口上单步 Playwright 操作的默认时限（默认 15000 毫秒）；单个 `until` 仍可自带 `timeout` |
| `until(holds, { act, timeout = 60000, interval = 250 })` | 等待条件成立：提供 `act` 时每轮先执行一次再等待；`timeout` 与 `interval` 以毫秒计，按给定的 `timeout` 截止，以最后一次 `holds` 的返回值为判定结果（超时未成立时断言失败） |
| `serveRenderer(env)` | 异步启动 checkout 的渲染进程（renderer）开发服务器，让之后在该 env 上打开的窗口从该服务器加载，用于查看 App 自身的界面代码而非构建产物；`await` 后返回停止该服务器的函数 |
| `withHome(prefix, lists, body, focused = false)` | 执行一次运行，准备临时 home、Core、按 `lists` 写入的插件表并负责收尾；`focused` 为 `true` 时将窗口置于前台；回调 `body` 收到 `{ home, env, open }`，`open()` 可反复调用以重开窗口 |
| `withWindow(prefix, lists, body)` | 为一个用例创建单个窗口，同时准备临时 home、Core 和按 `lists` 写入的插件表，并负责收尾；回调 `body` 收到 `{ home, env, page, errors }` |
| `holdOpen()` | 保持脚本运行，直到按 Ctrl-C 结束本次运行 |

`withHome` 的 `open()` 返回 `{ desktop, page, close }`。测试进程的 `HOME` 不变；测试进程连接该 home 的
`wangcai` 节点（例如使用 `openMachine`）时，调用方需传入 `env: { HOME: home, WANGCAI_HOME: home }`。用例环境里的
`WANGCAI_HOME` 指向该 home，Electron 的用户数据目录固定在 `<home>/electron`。
