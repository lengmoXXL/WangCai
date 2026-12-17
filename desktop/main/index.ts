import { app, BrowserWindow, dialog, ipcMain, Menu, net, protocol, shell } from 'electron';
import { existsSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { homedir } from 'node:os';
import { isAbsolute, join, relative, resolve, sep } from 'node:path';
import { pathToFileURL } from 'node:url';
import type { Profile } from '@lengmoxxl/sdk';
import { contractVersion, coreId, coreScheme, fullscreenTopic, installStatusesTopic, link, pluginPageTopic, pluginScheme, previewScheme, type InstallStage, type InstallStatus, type Network } from '@lengmoxxl/sdk/bridge';
import { coreDirectory, coreReady, installCore, loadCore, type CoreHost, type WindowOpenRequest } from './core';
import { bootstrap } from './bootstrap';
import { bootstrapNetwork, networkOf } from './network';
import { pluginInstaller } from './plugins';

// The app is a shell: it draws the window, installs the plugins init.ts lists, and is the only thing that can
// replace Core. What the window is made of, what a plugin is and where a workspace comes from all live in the
// Core it loads.
app.setName('旺财');
protocol.registerSchemesAsPrivileged([
  // The page the window draws comes out of one of these; Core answers for the other two.
  { scheme: coreScheme, privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: true } },
  { scheme: pluginScheme, privileges: { standard: true, secure: true, supportFetchAPI: true, corsEnabled: true } },
  { scheme: previewScheme, privileges: { standard: true, secure: true } },
]);
const windows = new Map<string, BrowserWindow>();
const windowIds = new Map<number, string>();
const fullscreenStates = new Map<string, boolean>();
// A Core event can outlive a window, or belong to just one of them.
const send = (topic: string, data?: unknown, windowId?: string) => {
  if (windowId !== undefined) {
    const win = windows.get(windowId);
    if (win && !win.isDestroyed()) win.webContents.send(link.channel, topic, data);
    return;
  }
  for (const win of windows.values()) if (!win.isDestroyed()) win.webContents.send(link.channel, topic, data);
};

// Where this run keeps the files it writes. A development run can be pointed somewhere else, so it cannot
// change the files an installed app is using.
const homeOverride = process.env.WANGCAI_HOME || undefined;
const home = homeOverride ?? homedir();
const configDirectory = join(home, '.config/wangcai');
const storageDirectory = join(home, '.local/share/wangcai');
const userDataDirectory = join(home, 'electron');
const windowStatePath = join(storageDirectory, 'window-state.json');

// Electron keeps the instance lock in its user data, which an installed app is holding, so a development run
// takes its own.
if (homeOverride) app.setPath('userData', userDataDirectory);
if (!app.requestSingleInstanceLock()) app.quit();
else {
  app.on('second-instance', () => { const main = windows.get('main'); main?.show(); main?.focus(); });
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
    // What the window tells the page about its chrome, and what it is asked when a page loads again. Remembered
    // rather than read back from the window: the window a test runs never comes to the front, and the system
    // refuses to put that one in full screen at all.
    let frameBackground = '#191a1b';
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
      bootstrapWindow = bootstrap();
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
    const registerWindow = (id: string, win: BrowserWindow) => {
      windows.set(id, win);
      windowIds.set(win.webContents.id, id);
      fullscreenStates.set(id, false);
    };
    const attachWindow = (id: string, win: BrowserWindow) => {
      win.on('enter-full-screen', () => { fullscreenStates.set(id, true); send(fullscreenTopic, true, id); });
      win.on('leave-full-screen', () => { fullscreenStates.set(id, false); send(fullscreenTopic, false, id); });
      // The menu bar holds no clipboard roles, so the app serves those shortcuts itself.
      const editing: Record<string, () => void> = {
        c: () => win.webContents.copy(),
        v: () => win.webContents.paste(),
        a: () => win.webContents.selectAll(),
      };
      win.webContents.on('before-input-event', (event, input) => {
        if (!input.meta || input.control || input.alt || input.type !== 'keyDown') return;
        const command = editing[input.key.toLowerCase()];
        if (!command) return;
        event.preventDefault();
        command();
      });
      win.webContents.setWindowOpenHandler(() => ({ action: 'deny' }));
      win.webContents.on('will-navigate', (event) => event.preventDefault());
    };
    let openDetachedWindow: (request: WindowOpenRequest) => Promise<void>;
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
      reload: () => {
        for (const win of windows.values()) if (!win.isDestroyed()) win.webContents.reload();
      },
      fullscreen: (windowId = 'main') => fullscreenStates.get(windowId) ?? false,
      window: {
        open: (request) => openDetachedWindow(request),
        focus: (id) => {
          const win = windows.get(id);
          if (!win || win.isDestroyed()) return;
          if (win.isMinimized()) win.restore();
          win.show();
          win.focus();
        },
        close: (id) => { windows.get(id)?.close(); },
      },
    };
    const running = await prepared.activate(host).catch(async (error: Error) => {
      await refuse('Core 启动失败', error.message);
      return undefined;
    });
    if (!running) return;
    if (running.contract === undefined || running.contract < contractVersion) {
      await refuse('Core 版本过旧', `这个 Core 面向的契约是 ${running.contract ?? '更早的版本'}，当前是 ${contractVersion}。`);
      return;
    }
    openDetachedWindow = async (request) => {
      if (windows.has(request.id)) return;
      const options = request.options ?? {};
      const offset = options.offset ?? {};
      const mainWindow = windows.get('main');
      const at = mainWindow && !mainWindow.isDestroyed() ? mainWindow.getBounds() : undefined;
      const parent = options.parent && mainWindow && !mainWindow.isDestroyed() ? mainWindow : undefined;
      const detached = new BrowserWindow({
        width: options.width ?? 980, height: options.height ?? 720,
        x: at ? at.x + (offset.x ?? 32) : undefined, y: at ? at.y + (offset.y ?? 32) : undefined,
        minWidth: options.minWidth ?? 740, minHeight: options.minHeight ?? 460,
        parent,
        backgroundColor: frameBackground,
        title: request.title ? `旺财 — ${request.title}` : '旺财', titleBarStyle: 'hiddenInset',
        show: !unfocused, focusable: !unfocused,
        webPreferences: { preload: join(__dirname, '../preload/preload.js') },
      });
      const contentId = detached.webContents.id;
      registerWindow(request.id, detached);
      attachWindow(request.id, detached);
      detached.on('page-title-updated', (event) => event.preventDefault());
      if (unfocused) detached.showInactive();
      detached.on('closed', () => {
        windows.delete(request.id);
        windowIds.delete(contentId);
        fullscreenStates.delete(request.id);
        running.windowClosed?.(request.id);
      });
      try {
        const page = request.path ?? `index.html?detached=${encodeURIComponent(request.workspaceId)}`;
        await detached.loadURL(`${coreScheme}://core/${page.replace(/^\/+/, '')}`);
      } catch (error) {
        if (!detached.isDestroyed()) detached.destroy();
        throw error;
      }
    };
    // The page the window draws is Core's own bundle, out of the directory this run picked.
    const ui = join(directory, 'ui');
    protocol.handle(coreScheme, async (request) => {
      const url = new URL(request.url);
      const path = resolve(ui, decodeURIComponent(url.pathname).replace(/^\/+/, '') || 'index.html');
      const local = relative(ui, path);
      if (!local || local.startsWith(`..${sep}`) || isAbsolute(local)) return new Response('Not found', { status: 404 });
      return net.fetch(pathToFileURL(path).toString());
    });
    // The window's own ground comes from the theme Core merged, now that a Core is running to answer for it.
    const { theme: mergedTheme } = await running.dispatch('config') as Profile;
    frameBackground = mergedTheme.background;
    const { maximized, ...bounds } = existsSync(windowStatePath) ? JSON.parse(readFileSync(windowStatePath, 'utf8')) : { width: 1180, height: 780 };
    const win = new BrowserWindow({
      ...bounds, minWidth: 740, minHeight: 460,
      backgroundColor: mergedTheme.background, title: '旺财', titleBarStyle: 'hiddenInset',
      show: !unfocused, focusable: !unfocused,
      webPreferences: { preload: join(__dirname, '../preload/preload.js') },
    });
    const winContentId = win.webContents.id;
    registerWindow('main', win);
    attachWindow('main', win);
    // The window that said what the install was doing goes away now that this one exists: a run whose windows are
    // all gone quits, which is why it is not destroyed the moment the install ends.
    bootstrapWindow?.destroy();
    bootstrapWindow = undefined;
    if (unfocused) win.showInactive();
    if (maximized) win.maximize();
    const closeDetachedWindows = async () => {
      if (running.windowClosing) {
        await running.windowClosing('main');
        return;
      }
      // Older Core builds have no close hook; close the windows they left with the main window.
      const detachedWindows = [...windows.values()].filter((opened) => opened !== win && !opened.isDestroyed());
      await Promise.all(detachedWindows.map((detached) => new Promise<void>((resolve) => {
        detached.once('closed', () => resolve());
        detached.close();
      })));
    };
    let closingMain = false;
    let readyToCloseMain = false;
    win.on('close', (event) => {
      if (!readyToCloseMain) {
        event.preventDefault();
        if (closingMain) return;
        closingMain = true;
        void closeDetachedWindows().catch((error) => console.error('Window close:', error)).finally(() => {
          readyToCloseMain = true;
          if (!win.isDestroyed()) win.close();
        });
        return;
      }
      if (!win.isDestroyed()) {
        writeFileSync(`${windowStatePath}.tmp`, JSON.stringify({ ...win.getNormalBounds(), maximized: win.isMaximized() }));
        renameSync(`${windowStatePath}.tmp`, windowStatePath);
      }
    });
    win.on('closed', () => {
      windows.delete('main');
      windowIds.delete(winContentId);
      fullscreenStates.delete('main');
      running.windowClosed?.('main');
    });
    // One name comes over the wire, and one table answers it: Core's, which the app only forwards to.
    ipcMain.handle(link.invoke, (event, method: string, ...args: unknown[]) => {
      const id = windowIds.get(event.sender.id) ?? 'main';
      return running.dispatchFrom ? running.dispatchFrom(id, method, ...args) : running.dispatch(method, ...args);
    });
    Menu.setApplicationMenu(Menu.buildFromTemplate([
      { label: '旺财', submenu: [
        { role: 'about' },
        { type: 'separator' },
        { role: 'quit' },
      ] },
      { label: '视图', submenu: [
        { label: '插件', click: () => send(pluginPageTopic, undefined, 'main') },
      ] },
    ]));
    let cleaned = false;
    let cleanup: Promise<void> | undefined;
    app.on('before-quit', (event) => {
      if (cleaned) return;
      event.preventDefault();
      cleanup ??= (async () => {
        await closeDetachedWindows().catch((error) => console.error('Window close:', error));
        try { await running.dispose(); } catch {}
        readyToCloseMain = true;
        cleaned = true;
        app.quit();
      })();
    });
    await win.loadURL(`${coreScheme}://core/index.html`);
  }).catch((error) => { console.error(error); app.quit(); });
  app.on('window-all-closed', () => app.quit());
}
