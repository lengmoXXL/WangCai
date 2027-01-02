const { createHash } = require('node:crypto');
const {
  lstatSync, mkdirSync, readFileSync, readdirSync, readlinkSync, rmSync, symlinkSync, writeFileSync,
} = require('node:fs');
const { dirname, join, resolve } = require('node:path');

// Shares one app instance across cases in a process: cases with the same plugin table reuse the app, resetting their
// files and persisted state between cases. Takes the caller's testkit so `configure` applies to the same module.
module.exports = (testkit) => {
  // Only an entry vanishing while its owner rewrites the tree is transient; permission and I/O failures must surface.
  const vanished = (error) => ['ENOENT', 'ENOTDIR', 'ESTALE'].includes(error?.code);
  const statOrNull = (path) => {
    try { return lstatSync(path); } catch (error) { if (vanished(error)) return null; throw error; }
  };

  const snapshotTree = (root) => {
    if (!statOrNull(root)) return null;
    const entries = [];
    const walk = (directory, relative) => {
      let names;
      // A socket, lock or temporary entry can vanish while its owner rewrites it; the next snapshot attempt sees the settled tree.
      try { names = readdirSync(directory).sort(); } catch (error) { if (vanished(error)) return; throw error; }
      for (const name of names) {
        const path = join(directory, name);
        const rel = relative ? `${relative}/${name}` : name;
        let stat;
        try { stat = lstatSync(path); } catch (error) { if (vanished(error)) continue; throw error; }
        if (stat.isDirectory()) { entries.push(['d', rel]); walk(path, rel); }
        else if (stat.isSymbolicLink()) {
          try { entries.push(['l', rel, readlinkSync(path)]); } catch (error) { if (vanished(error)) continue; throw error; }
        } else if (stat.isFile()) {
          try { entries.push(['f', rel, readFileSync(path)]); } catch (error) { if (vanished(error)) continue; throw error; }
        }
        // Sockets and other special entries do not hold state to restore.
      }
    };
    walk(root, '');
    return entries;
  };

  const restoreTree = (root, entries) => {
    rmSync(root, { recursive: true, force: true });
    if (entries === null) return;
    mkdirSync(root, { recursive: true });
    for (const [kind, rel, data] of entries) {
      const path = join(root, rel);
      if (kind === 'd') mkdirSync(path, { recursive: true });
      else if (kind === 'l') { mkdirSync(dirname(path), { recursive: true }); symlinkSync(data, path); }
      else { mkdirSync(dirname(path), { recursive: true }); writeFileSync(path, data); }
    }
  };

  const removeChildrenExcept = (directory, keep) => {
    if (!statOrNull(directory)) return;
    for (const name of readdirSync(directory)) {
      if (!keep.includes(name)) rmSync(join(directory, name), { recursive: true, force: true });
    }
  };

  const waitFor = (holds) => testkit.until(holds, { interval: 20 });

  const settleState = async (roots) => {
    const shape = () => JSON.stringify(roots.map(snapshotTree));
    let previous = shape();
    for (let attempt = 0; attempt < 100; attempt++) {
      await new Promise((resolveWait) => setTimeout(resolveWait, 15));
      const next = shape();
      if (next === previous) return true;
      previous = next;
    }
    return false;
  };

  const providerIds = (lists) => (lists?.workspaces ?? []).map((entry) => typeof entry === 'string' ? entry : entry?.id).filter(Boolean);

  // Only a plugin's own log file (`<id>.log`) carries notifications; a named stream such as `editor.lsp.log` is not
  // sent to the window and must not force a fresh app.
  const isNotifyLog = (rel) => /^[^./]+\.log$/.test(rel);
  const notifyLogs = (entries) => (entries ?? []).filter(([kind, rel]) => kind === 'f' && isNotifyLog(rel));

  const keyOf = (lists) => {
    const entries = [];
    for (const collection of ['workspaces', 'tabs']) {
      for (const item of lists?.[collection] ?? []) {
        const spec = typeof item === 'string' ? { id: item } : item ?? {};
        let digest = '';
        const directory = spec.directory ?? (spec.id ? resolve(process.cwd(), `../WangCai-${spec.id}`) : undefined);
        if (directory && statOrNull(directory)) {
          // Plugin entry files live at the directory root; hashing only those avoids walking node_modules.
          // A provider's files can be rewritten under the same path between cases, and a sibling plugin build can change too.
          const hash = createHash('sha256');
          let names = [];
          // A temporary directory can vanish while it is being replaced; skip its files until the next launch hashes the settled one.
          try { names = readdirSync(directory).sort(); } catch (error) { if (!vanished(error)) throw error; }
          for (const name of names) {
            if (name.startsWith('.') || name.endsWith('.map') || name === 'package-lock.json') continue;
            const path = join(directory, name);
            let stat;
            // A temporary entry can vanish while the directory is hashed; skip it for the next launch to hash the settled file.
            try { stat = lstatSync(path); } catch (error) { if (vanished(error)) continue; throw error; }
            if (stat.isFile()) {
              try { hash.update(name).update('\0').update(readFileSync(path)); }
              catch (error) { if (vanished(error)) continue; throw error; }
            }
          }
          digest = hash.digest('hex');
        }
        entries.push({ collection, spec, digest });
      }
    }
    return JSON.stringify({ lists: lists ?? {}, entries });
  };

  // Playwright's clock, media emulation, routing and other page-level settings survive a reload, so a case that
  // changes any of them asks for a fresh app instead of a reset. Page listeners are tracked so they can be removed.
  const persistentPageCalls = new Set([
    'addInitScript', 'addLocatorHandler', 'emulateMedia', 'exposeBinding', 'exposeFunction',
    'route', 'setDefaultNavigationTimeout', 'setDefaultTimeout', 'setExtraHTTPHeaders',
    'setViewportSize', 'unroute', 'unrouteAll',
  ]);
  const pageView = (page, onPersistentState) => {
    const tracked = [];
    const clock = new Proxy(page.clock, {
      get(target, prop) {
        const value = Reflect.get(target, prop, target);
        if (typeof value !== 'function') return value;
        return (...args) => { onPersistentState(); return value.apply(target, args); };
      },
    });
    const view = new Proxy(page, {
      get(target, prop) {
        if (prop === 'on' || prop === 'addListener' || prop === 'once' || prop === 'prependListener' || prop === 'prependOnceListener') {
          return (event, listener) => { tracked.push([event, listener]); target[prop](event, listener); return view; };
        }
        if (prop === 'off' || prop === 'removeListener') return (event, listener) => { target[prop](event, listener); return view; };
        if (prop === 'clock') return clock;
        if (persistentPageCalls.has(prop)) {
          return (...args) => {
            onPersistentState();
            return Reflect.apply(Reflect.get(target, prop, target), target, args);
          };
        }
        const value = Reflect.get(target, prop, target);
        return typeof value === 'function' ? value.bind(target) : value;
      },
      set(target, prop, value) { return Reflect.set(target, prop, value, target); },
    });
    const dispose = () => { for (const [event, listener] of tracked.splice(0)) page.off(event, listener); };
    return { page: view, dispose };
  };

  const listWorkspaces = (page, lists) => page.evaluate(async (ids) => {
    const found = [];
    for (const id of ids) {
      // A provider that cannot list its workspaces has no rows; callers treat that as empty.
      try {
        const list = await window.wangcai.call('request', id, 'workspaces');
        if (Array.isArray(list)) for (const row of list) if (row && typeof row.id === 'string') found.push([id, row.id]);
      } catch {}
    }
    return found;
  }, providerIds(lists));

  const closeWorkspaces = async (page, lists) => {
    const rows = await listWorkspaces(page, lists);
    for (const [provider, id] of rows) {
      // A failed close leaves its row for the wait below, which then forces a fresh app.
      await page.evaluate(([p, i]) => window.wangcai.call('request', p, 'workspace-close', { id: i }), [provider, id]).catch(() => {});
    }
    if (rows.length) await waitFor(async () => (await page.locator('.workspaces [role="tab"]').count()) === 0);
  };

  // A dead or unresponsive extra window can leave close hanging the serialized case queue.
  const closeExtraWindow = async (windowPage) => {
    let timer;
    try {
      return await Promise.race([
        windowPage.close().then(() => true, () => false),
        new Promise((resolve) => { timer = setTimeout(() => resolve(false), 10000); }),
      ]);
    } finally {
      clearTimeout(timer);
    }
  };

  const resetNotifications = async (instance) => {
    try {
      await instance.page.evaluate(() => window.wangcai.call('notify-reset'));
      instance.canResetNotify = true;
    } catch {
      // An older Core without the test-only hook leaves notification-log changes to force a fresh app.
      instance.canResetNotify = false;
    }
  };

  const resetInstance = async (instance) => {
    const { desktop, page, home, lists, snapshot } = instance;
    const storage = join(home, '.local/share/wangcai');
    const logs = join(storage, 'logs');
    const logsChanged = () => JSON.stringify(notifyLogs(snapshotTree(logs))) !== JSON.stringify(notifyLogs(snapshot.logs));
    const extra = desktop.windows().filter((candidate) => candidate !== page);
    for (const other of extra) {
      // A window that will not close may also hang page calls on it; the next case gets a fresh app.
      if (!await closeExtraWindow(other)) {
        instance.needsFresh = true;
        return;
      }
    }
    await closeWorkspaces(page, lists);
    // Let plugin disposers finish before their files and state are replaced; a tree that keeps moving needs a fresh app.
    if (!await settleState([join(storage, 'data'), logs])) {
      instance.needsFresh = true;
      return;
    }
    // Without the test reset hook, any notification log written by the case asks for a fresh app rather than
    // suppressing the same news in the next case.
    if (logsChanged() && !instance.canResetNotify) {
      instance.needsFresh = true;
      return;
    }
    const menuErrors = await page.evaluate(async (ids) => {
      let failed = false;
      for (const id of ids) {
        // A provider that cannot answer its menu is not evidence that it kept a failure.
        try {
          const menu = await window.wangcai.call('request', id, 'workspace-menu');
          if (Array.isArray(menu) && menu.some((item) => item && item.error)) failed = true;
        } catch {}
      }
      return failed;
    }, providerIds(lists));
    if (menuErrors) instance.needsFresh = true;
    const themePath = join(storage, 'data/core/theme.json');
    if (statOrNull(themePath)) {
      try {
        const theme = JSON.parse(readFileSync(themePath, 'utf8'));
        // Restoring the file does not restore the palette already chosen in the main process.
        if (theme && theme !== 'WangCai') instance.needsFresh = true;
      } catch {
        // An unreadable theme file also needs a fresh app to rebuild the palette.
        instance.needsFresh = true;
      }
    }
    if (instance.needsFresh) return;
    const sessions = join(storage, 'data/terminal/sessions.json');
    if (statOrNull(sessions)) {
      try {
        await waitFor(() => {
          try { return Object.keys(JSON.parse(readFileSync(sessions, 'utf8'))).length === 0; }
          catch (error) {
            if (error.code === 'ENOENT') return true;
            // A file caught mid-write is read again until it settles.
            return false;
          }
        });
      } catch {
        // Session state that never settles leaves the next case a fresh app.
        instance.needsFresh = true;
        return;
      }
    }
    // Clear renderer storage before reloading so layout and editor preferences start fresh.
    await page.evaluate(() => {
      // A case that replaced the document with `setContent` may have no storage to clear; reload still rebuilds the page.
      try { localStorage.clear(); sessionStorage.clear(); } catch {}
    });

    removeChildrenExcept(home, ['.config', '.local', 'electron']);
    removeChildrenExcept(join(home, '.local'), ['share']);
    removeChildrenExcept(join(home, '.local/share'), ['wangcai']);
    removeChildrenExcept(join(home, '.config'), ['wangcai']);
    restoreTree(join(storage, 'data'), snapshot.data);
    restoreTree(logs, snapshot.logs);

    await page.reload({ waitUntil: 'load' });
    await page.locator('.workspaces').waitFor({ state: 'attached' });
    if (!await settleState([join(storage, 'data'), logs])) {
      instance.needsFresh = true;
      return;
    }
    // Startup during reload can write notification lines after the earlier check; capture that before restoring the baseline.
    const startupLogsChanged = logsChanged();
    restoreTree(logs, snapshot.logs);
    if (instance.canResetNotify) {
      try { await page.evaluate(() => window.wangcai.call('notify-reset')); }
      catch {
        // The reloaded window lost the test hook; let the next case start a fresh app.
        instance.canResetNotify = false;
        instance.needsFresh = true;
      }
    } else if (startupLogsChanged) instance.needsFresh = true;
  };

  const launchShared = async (prefix, lists, key) => {
    const ready = Promise.withResolvers();
    const finish = Promise.withResolvers();
    let instance;
    const session = testkit.withHome(prefix, lists, async ({ home, env, open }) => {
      try {
        const { desktop, page } = await open();
        await page.locator('.workspaces').waitFor({ state: 'attached' });
        const storage = join(home, '.local/share/wangcai');
        // Let the plugins finish their initial files before the snapshot becomes the reset baseline.
        if (!await settleState([join(storage, 'data'), join(storage, 'logs')])) {
          throw new Error('Shared app state did not settle after launch');
        }
        const logs = snapshotTree(join(storage, 'logs'));
        // Seeded workspaces would be lost by closing them, so they start every case with a fresh app.
        const freshEachCase = (await listWorkspaces(page, lists)).length > 0;
        instance = {
          key, lists, home, env, desktop, page, freshEachCase,
          snapshot: { data: snapshotTree(join(storage, 'data')), logs },
          used: false, needsFresh: false, canResetNotify: false,
        };
        await resetNotifications(instance);
        if (!instance.canResetNotify && Boolean(logs?.some(([kind, rel, data]) => kind === 'f' && isNotifyLog(rel) && data.length > 0))) {
          instance.freshEachCase = true;
        }
        ready.resolve(instance);
        await finish.promise;
      } catch (error) {
        ready.reject(error);
        throw error;
      }
    });
    // A failure before the withHome body runs rejects the session; surface it through ready.
    session.catch((error) => ready.reject(error));
    const launched = await ready.promise;
    launched.finish = finish;
    launched.session = session;
    return launched;
  };

  let current;
  let queue = Promise.resolve();

  const releaseShared = async () => {
    if (!current) return;
    const instance = current;
    current = undefined;
    instance.finish.resolve();
    await instance.session;
  };

  const acquire = async (prefix, lists) => {
    const key = keyOf(lists);
    if (current && (current.key !== key || current.needsFresh || (current.used && current.freshEachCase))) await releaseShared();
    if (!current) current = await launchShared(prefix, lists, key);
    else if (current.used) {
      try { await resetInstance(current); }
      catch (error) {
        console.warn('Shared app reset failed; launching a fresh app:', error);
        await releaseShared();
        current = await launchShared(prefix, lists, key);
      }
    }
    if (current.needsFresh) {
      await releaseShared();
      current = await launchShared(prefix, lists, key);
    }
    current.used = true;
    return current;
  };

  const withWindow = (prefix, lists, body) => {
    const run = async () => {
      const instance = await acquire(prefix, lists);
      const { page, dispose } = pageView(instance.page, () => { instance.needsFresh = true; });
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()); });
      try {
        return await body({ home: instance.home, env: instance.env, page, errors });
      } catch (error) {
        // A failed case may have left plugin main-process memory half changed; the next case starts fresh.
        instance.needsFresh = true;
        throw error;
      } finally {
        dispose();
      }
    };
    const result = queue.then(run, run);
    // Keep the queue alive after a failed case; the caller still receives that failure through result.
    queue = result.catch(() => {});
    return result;
  };

  const withHome = (prefix, lists, body, focused) => {
    const run = async () => {
      await releaseShared();
      return testkit.withHome(prefix, lists, body, focused);
    };
    const result = queue.then(run, run);
    // Keep the queue alive after a failed case; the caller still receives that failure through result.
    queue = result.catch(() => {});
    return result;
  };

  require('node:test').after(async () => {
    // Case failures are already reported by the test runner; wait for the shared app to close.
    await queue.catch(() => {});
    await releaseShared();
  });

  return { withHome, withWindow };
};
