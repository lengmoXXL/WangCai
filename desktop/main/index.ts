import { app, BrowserWindow, dialog, ipcMain, Menu, net, protocol, shell } from 'electron';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { contractVersion, coreId, coreScheme, installStatusesTopic, pluginScheme, previewScheme, type InstallStage, type InstallStatus, type Network } from '@lengmoxxl/sdk/bridge';
import { coreDirectory, coreReady, installCore, loadCore, type Core, type CoreHost } from './core';
import { bootstrap } from './bootstrap';
import { bootstrapNetwork, networkOf } from './network';
import { pluginInstaller } from './plugins';

// The app is a shell: it prepares Core, installs the plugins init.ts lists, and lends Electron's capabilities.
// The windows, what a plugin is and where a workspace comes from all live in the Core it loads.
app.setName('旺财');
protocol.registerSchemesAsPrivileged([
  // The page the window draws comes out of one of these; Core answers for all three.
  { scheme: coreScheme, privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: true } },
  { scheme: pluginScheme, privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: true } },
  { scheme: previewScheme, privileges: { standard: true, secure: true } },
]);
let running: Core | undefined;
const pendingSends: Array<{ topic: string; data?: unknown; windowId?: string }> = [];
const send = (topic: string, data?: unknown, windowId?: string) => {
  if (running) running.send?.(topic, data, windowId);
  else pendingSends.push({ topic, data, windowId });
};

// Where this run keeps the files it writes. A development run can be pointed somewhere else, so it cannot
// change the files an installed app is using.
const homeOverride = process.env.WANGCAI_HOME || undefined;
const home = homeOverride ?? homedir();
const configDirectory = join(home, '.config/wangcai');
const storageDirectory = join(home, '.local/share/wangcai');
const userDataDirectory = join(home, 'electron');

// Electron keeps the instance lock in its user data, which an installed app is holding, so a development run
// takes its own.
if (homeOverride) app.setPath('userData', userDataDirectory);
if (!app.requestSingleInstanceLock()) app.quit();
else {
  app.on('second-instance', () => { running?.focusWindow?.('main'); });
  void app.whenReady().then(async () => {
    if (!app.isPackaged) app.dock?.setIcon(join(app.getAppPath(), 'build/icon.png'));
    // The tests launch the app with --unfocused, so that driving its window never takes the focus of whoever
    // works at the machine.
    const unfocused = process.argv.includes('--unfocused');
    // An unfocused window belongs to an app that never comes to the front, so it holds no dock icon either.
    if (unfocused) app.dock?.hide();
    // The node a packaged run carries among its resources, and the one a development run builds next to this
    // checkout. The agent a machine runs is Core's to install, not the app's to carry.
    const node = app.isPackaged ? join(process.resourcesPath, 'node/bin/node') : join(app.getAppPath(), 'node/bin/node');
    let network: Network | undefined;
    let rebuilding = false;
    // What the shell says about installing Core before there is a page of Core's to say it in.
    let bootstrapWindow: ReturnType<typeof bootstrap> | undefined;
    // The page draws one list of rows, and these two report into it: the Core this app installs itself, under the
    // id the bridge names, and the plugins init.ts lists. The plugin rows are held here because the installer that
    // owns them is made only once a Core is loaded — which a run that starts without one installs first.
    // Nothing about installing or replacing a Core runs through Core: the app fetches the repository and builds it
    // with the Node it carries, and what it writes is read by a run that starts after it.
    const coreRow: InstallStatus = { id: coreId, stage: 'ready' };
    let pluginRows: InstallStatus[] = [];
    const statuses = () => [coreRow, ...pluginRows];
    const report = (stage: InstallStage, message?: string) => {
      Object.assign(coreRow, { stage, message });
      send(installStatusesTopic, statuses());
      bootstrapWindow?.report(stage, message);
    };
    const install = async (follow: boolean) => {
      network ??= await bootstrapNetwork(configDirectory);
      return installCore({ storage: storageDirectory, node, network, report, follow });
    };
    const rebuild = async () => {
      if (rebuilding) return;
      rebuilding = true;
      try {
        const changed = await install(true);
        report('ready', changed ? '已重建，正在重启' : '已是最新');
        if (changed) { app.relaunch(); app.quit(); }
      } catch (error) {
        report('failed', error instanceof Error ? error.message : String(error));
      } finally {
        rebuilding = false;
      }
    };
    // The window is Core's to draw, so a Core that will not run is answered by the app itself: there is no menu
    // yet, and rebuilding it is the way back.
    const refuse = async (title: string, detail: string) => {
      // A Core that will not run is not something the install window can say anything more about, and the dialog
      // needs the app alive: the window is hidden rather than destroyed, since a run with no window quits.
      bootstrapWindow?.hide();
      const { response } = await dialog.showMessageBox({ type: 'error', message: title, detail, buttons: ['更新核心组件', '退出'], defaultId: 0, cancelId: 1 });
      if (response === 0) await rebuild();
      app.quit();
    };
    // A Core is not carried by the app: a run that finds none installs one before there is a page to report it in, so
    // a window of the shell's own says what the install is doing until Core's page takes the window over. A failure
    // is still the app's to answer, since a run that cannot install a Core has nothing to draw.
    // A cached Core is not refreshed on start, but an app upgrade can change the contract a Core must answer: pull
    // the Core this app version ships against before loading it, so a new app never drives an old Core.
    const versionStamp = join(storageDirectory, 'app-version');
    const upgraded = !existsSync(versionStamp) || readFileSync(versionStamp, 'utf8').trim() !== app.getVersion();
    const missing = !coreReady(storageDirectory);
    if (missing || upgraded) {
      bootstrapWindow = bootstrap(unfocused);
      try {
        await install(!missing);
        report('ready');
      } catch (error) {
        await refuse('Core 安装失败', error instanceof Error ? error.message : String(error));
        return;
      }
    }
    writeFileSync(versionStamp, app.getVersion());
    const directory = coreDirectory(storageDirectory);
    const core = await loadCore(directory).catch(async (error: Error) => {
      await refuse('Core 加载失败', error.message);
      return undefined;
    });
    if (!core) return;
    if (typeof core.prepare !== 'function') {
      await refuse('Core 版本过旧', '当前 Core 缺少配置加载入口。');
      return;
    }
    const prepared = await core.prepare({ config: configDirectory, storage: storageDirectory }, networkOf).catch(async (error: Error) => {
      await refuse('Core 配置加载失败', error.message);
      return undefined;
    });
    if (!prepared) return;
    network = prepared.network;
    const installer = pluginInstaller(prepared.plugins, {
      storage: storageDirectory, node, network,
      report: (rows) => { pluginRows = rows; send(installStatusesTopic, statuses()); },
    });
    const host: CoreHost = {
      paths: { storage: storageDirectory },
      version: app.getVersion(),
      sources: app.isPackaged ? join(process.resourcesPath, 'src') : join(app.getAppPath(), '..'),
      plugins: installer.plugins,
      statuses,
      install: async (ids: string[]) => {
        // What a plugin install built is answered back, since Core is what reloads the page a plugin runs in; a Core
        // is read by the next start instead, so a rebuild goes last — it is the one that takes the app away.
        const wanted = ids.filter((id) => id !== coreId);
        const changed = wanted.length > 0 && await installer.install(wanted);
        if (ids.includes(coreId)) await rebuild();
        return changed;
      },
      protocol: { handle: (scheme, handler) => protocol.handle(scheme, handler) },
      fetch: (url) => net.fetch(url),
      send,
      openExternal: async (url) => {
        // A plugin hands the app a link, not a program.
        const address = new URL(String(url));
        if (address.protocol !== 'http:' && address.protocol !== 'https:') throw new Error(`Only http and https links open in a browser: ${url}`);
        await shell.openExternal(address.toString());
      },
      browser: {
        BrowserWindow,
        Menu,
        ipcMain,
        preload: join(__dirname, '../preload/preload.js'),
        unfocused,
      },
    };
    running = await prepared.activate(host).catch(async (error: Error) => {
      await refuse('Core 启动失败', error.message);
      return undefined;
    });
    if (!running) return;
    if (running.contract === undefined || running.contract < contractVersion) {
      await refuse('Core 版本过旧', `这个 Core 面向的契约是 ${running.contract ?? '更早的版本'}，当前是 ${contractVersion}。`);
      return;
    }
    // Contract 3 also covers older Cores that predate Core owning the window; those do not return the window hooks.
    if (typeof running.send !== 'function' || typeof running.focusWindow !== 'function') {
      await refuse('Core 版本过旧', '这个 Core 还不支持由自己管理窗口，请更新核心组件。');
      return;
    }
    for (const { topic, data, windowId } of pendingSends.splice(0)) running.send?.(topic, data, windowId);
    bootstrapWindow?.destroy();
    bootstrapWindow = undefined;
    let cleaned = false;
    let cleanup: Promise<void> | undefined;
    app.on('before-quit', (event) => {
      if (cleaned) return;
      event.preventDefault();
      cleanup ??= (async () => {
        await Promise.resolve(running?.windowClosing?.('main')).catch((error: unknown) => console.error('Window close:', error));
        try { await running?.dispose(); } catch {}
        cleaned = true;
        app.quit();
      })();
    });
  }).catch((error) => { console.error(error); app.quit(); });
  app.on('window-all-closed', () => app.quit());
}
