# 发布流程

一次发布涉及三类产物，版本来源与发布方式各不相同：

| 产物 | 版本来源 | 发布方式 |
| --- | --- | --- |
| App（本仓库） | `desktop/package.json` 的 `version` | 推送 `v<version>` tag（标签）；GitHub Actions 工作流（workflow）在 `macos-latest` 上构建 x64 与 arm64 的 dmg、zip，上传到同名 GitHub release（发布页）并标记为 latest（最新版本） |
| agent（`wangcaicli`，运行在机器上的 `wangcai` 节点） | `wangcaicli/Cargo.toml` 的 `version` | 工作流按 `agent-v<version>` 创建独立 release，只上传二进制与 `.sha256`，不标记为 latest |
| Core（[WangCai-Core](https://github.com/lengmoXXL/WangCai-Core)） | 仓库本身，无版本号 | 不进入该 release：推送到 main 后，用户端的首次安装、App 升级与插件页「更新」会克隆或拉取并重建 |

`workflow_dispatch` 在分支上触发时会执行 `app` 作业构建安装包，但不上传到 release，只将安装包保留为该工作流的 artifact（构建产物）；在 `v*` tag 上触发时则与推送 tag 一样上传到对应 release。

`app` 作业的两个架构分支都执行以下校验：

- 两个二进制（`Contents/MacOS/旺财`、`Contents/Resources/node/bin/node`）的架构必须与本次构建的目标架构一致，由 `lipo -archs` 读取；
- 安装包不能携带 Core（启动时由 App 安装）。

arm64 分支还会先 `git clone` 一份 Core 并构建，再运行打包校验（`node --test tests/package.cjs`）：启动打包后的 app，验证它能加载 `init.ts` 指定的预构建目录插件、携带构建所需 Node 与 npm，并在缺少入口时生成默认 `init.ts`。

## App 发布步骤

1. **先推送 Core。** 校验使用的 Core 来自默认分支；未推送 Core 时，校验的是旧版本。
2. **在本地执行测试。** 运行 `npm test`（构建并执行 `tests/*.test.cjs`；构建步骤已包含 SDK（软件开发工具包）与 App 的类型检查）。
3. **升级版本并提交。** 修改 `desktop/package.json` 的 `version`，提交 `chore: release <version>`。工作流只读取该字段，tag 名与它不一致会直接失败。
4. **创建并推送 tag。**

   ```sh
   git tag v<version>
   git push origin main
   git push origin v<version>
   ```

5. **查看运行结果。** 在 `gh run list` 中确认出现 `release … v<version>`。
6. **核对 release。** latest 应指向该版本；变更说明由 `--generate-notes` 自动生成；应包含四个资产：`wangcai-<version>-arm64.dmg`、`-arm64.zip`、`-x64.dmg`、`-x64.zip`。

## agent 的发布条件

`versions` 作业根据 `wangcaicli` 相对上一个 `v*` tag 是否有变化决定是否发布 agent：

- 有变化：要求 `wangcaicli/Cargo.toml` 的版本同时变更，然后发布 `agent-v<version>` 的三个构建目标（`x86_64`/`aarch64` 的 macOS、`x86_64-unknown-linux-musl`）。
- 无变化：要求 `agent-v<version>` 已存在（Core 固定的即该版本），本次不重新发布。

需要绕过判据、对同一检出强制重新发布时，使用 `workflow_dispatch` 并勾选 `agent=true`。

如果 `wangcaicli` 的改动发生在某个 `v*` tag 之后，并且已经单独发布过 agent，下一个 App tag 仍会判定需要发布 agent，并重新上传同一版本（`gh release upload --clobber`）。版本号不变，但二进制会重新构建，旧文件与旧 `.sha256` 均被覆盖且不留档；代价是额外执行一次三平台构建。`v0.1.23` 即如此。

## 本地打包

本地打包提供以下命令：

| 命令 | 产物 | 用途 |
| --- | --- | --- |
| `npm run package` | `desktop/dist/package/mac*/旺财.app`（`--mac dir`，目录名随宿主架构，arm64 为 `mac-arm64`） | 在本机启动查看效果；ad-hoc（临时）签名，未公证 |
| `npm run package:mac:x64` / `npm run package:mac:arm64` | `desktop/dist/package/*.dmg`、`*.zip` | 需要分架构的 dmg、zip 时使用（与工作流同一条命令）；本地验证效果使用 `npm run package` |
| `npm run test:package` | `WANGCAI_APP_DIR` 指向的 `旺财.app`（默认 `desktop/dist/package/mac`） | 发布前在本地验证：先执行 `npm run package`，再启动打包后的 app 并加载 `init.ts` 中预构建的目录插件（不执行插件仓库克隆与构建）。在 Apple Silicon 上，`WANGCAI_APP_DIR=desktop/dist/package/mac-arm64 npm run test:package` 会重新打包并测试；已有打包产物时可直接执行 `WANGCAI_APP_DIR=desktop/dist/package/mac-arm64 node --test tests/package.cjs` |

Developer ID 签名与公证不在工作流中：日志会出现 `identityName=-`、`skipped macOS notarization`；发布签名版需要在打包机上为 electron-builder 提供证书，并将 `desktop/package.json` 的 `mac.identity` 改为签名身份、启用 `hardenedRuntime` 并配置公证（notarization）凭据。

## 发布异常处理

| 情况 | 做法 |
| --- | --- |
| 某个资产损坏 | 执行 `gh release upload v<version> <文件> --clobber`，或在 Actions 中重新运行对应工作流 |
| 打包失败且 tag 已推送 | 修复代码后推送新 tag；不要将同一 tag 移动到其他提交，否则已发布的资产与 tag 指向的代码不一致 |
