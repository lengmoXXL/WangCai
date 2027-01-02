const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { join, resolve } = require('node:path');
const { pathToFileURL } = require('node:url');
const { _electron: electron } = require('playwright-core');

// The waits a case is given, which a caller on a slow or loaded machine raises once for all its cases; a single wait may
// still name its own. `timeout` budgets an `until`, `actionTimeout` budgets one Playwright step on a window.
const waits = { timeout: 60000, actionTimeout: 15000 };
const configure = (opts = {}) => { Object.assign(waits, opts); };
// Test runs can bound or widen waits through the environment without editing every case; these take precedence over configure defaults.
const envNumber = (name) => {
  const value = Number(process.env[name]);
  return Number.isFinite(value) && value > 0 ? value : undefined;
};
const actionTimeout = () => envNumber('WANGCAI_TEST_ACTION_TIMEOUT') ?? waits.actionTimeout;

// Where the app keeps the agent it would download, relative to its own checkout.
const AGENT = 'wangcaicli/dist/debug/wangcai';

/**
 * The built app checkout, which runs in place and loads a plugin's files from where the case points init.ts.
 * WANGCAI_CHECKOUT names another, for a worktree of the app.
 */
const wangcaiApp = () => {
  const root = resolve(process.cwd(), process.env.WANGCAI_CHECKOUT ?? '../WangCai');
  const built = ['desktop/dist/main/index.js', 'desktop/node/bin/node', AGENT];
  if (!built.every((name) => existsSync(join(root, name)))) throw new Error(`build the WangCai checkout at ${root}`);
  return root;
};

/**
 * A case gets its own home and none of the variables a dev run exports; WANGCAI_HOME also keeps Electron's user
 * data and single-instance lock inside that home so parallel launches do not contend for them.
 */
const testEnv = (home) => {
  const env = { ...process.env, HOME: home, WANGCAI_HOME: home, SHELL: '/bin/bash', ELECTRON_RENDERER_URL: '' };
  delete env.ELECTRON_RUN_AS_NODE;
  // The agent Core would download is this checkout's, so no case needs a network for one.
  env.WANGCAI_AGENT_SOURCE = join(wangcaiApp(), AGENT);
  return env;
};

/**
 * Puts a Core where the app would have installed one, under `plugins` beside the clone it expects: a home without
 * one opens the window that installs a Core first, which is a clone and a build no case wants to wait for.
 * WANGCAI_CORE_SOURCE names another build.
 */
const installCore = (home) => {
  const storage = join(home, '.local/share/wangcai');
  const core = join(storage, 'plugins/core');
  const source = resolve(process.cwd(), process.env.WANGCAI_CORE_SOURCE ?? '../WangCai-Core');
  if (!existsSync(join(source, 'dist/main.cjs'))) throw new Error(`build the Core checkout at ${source}`);
  mkdirSync(core, { recursive: true });
  cpSync(join(source, 'dist'), join(core, 'dist'), { recursive: true });
  // What a Core reads of its own sources: the snapshot an agent is set up from.
  for (const entry of ['main', 'ui']) cpSync(join(source, entry), join(core, entry), { recursive: true });
  // The app opens its install window before Core when this stamp is missing, racing the app's first window.
  const app = wangcaiApp();
  const version = JSON.parse(readFileSync(join(app, 'desktop/package.json'), 'utf8')).version;
  writeFileSync(join(storage, 'app-version'), version);
};

/**
 * The app loads only what init.ts lists, so a case names the plugins and where to read them from: a sibling checkout
 * for an id alone, or whatever `directory` says.
 */
const writeInit = (home, lists) => {
  const { workspaces = [], tabs = [] } = lists ?? {};
  const entry = (item) => {
    const spec = typeof item === 'string' ? { id: item } : { ...item };
    if (!spec.directory) {
      spec.directory = resolve(process.cwd(), `../WangCai-${spec.id}`);
      if (!existsSync(join(spec.directory, 'main.cjs'))) throw new Error(`build the WangCai-${spec.id} checkout at ${spec.directory}`);
    }
    return JSON.stringify(spec);
  };
  const list = (entries) => entries.map(entry).join(', ');
  mkdirSync(join(home, '.config/wangcai'), { recursive: true });
  writeFileSync(join(home, '.config/wangcai/init.ts'), `export default { workspaces: [${list(workspaces)}], tabs: [${list(tabs)}] };\n`);
};

/** The homes a case has launched and not yet cleaned up. */
const running = new Set();

const launchApp = async (home, env, focused) => {
  const app = wangcaiApp();
  mkdirSync(join(home, 'electron'), { recursive: true });
  const desktop = await electron.launch({
    executablePath: require(join(app, 'node_modules/electron')),
    // Electron throttles timers and rendering in unfocused or occluded windows, which turns a case's short waits into
    // full seconds once several windows share the machine; the test windows are driven in the background, so stay live.
    args: [
      join(app, 'desktop'), ...(focused ? [] : ['--unfocused']),
      '--disable-background-timer-throttling', '--disable-renderer-backgrounding', '--disable-backgrounding-occluded-windows',
      `--user-data-dir=${join(home, 'electron')}`,
    ],
    cwd: app,
    env,
  });
  // A step is given a short default so a stuck run does not hold the window on screen; configure raises it for a loaded machine.
  desktop.context().setDefaultTimeout(actionTimeout());
  running.add(home);
  return desktop;
};

/** Tears a home down: the agent it started, the Electron on it, and the files themselves. */
const cleanup = (home) => {
  // The agent outlives the window that asked for it, so the home it ran on is what stops it here.
  const agent = join(wangcaiApp(), AGENT);
  try { execFileSync(agent, ['server', 'stop'], { env: testEnv(home), stdio: 'ignore', timeout: 15000 }); } catch {}
  try { execFileSync('pkill', ['-f', join(home, 'electron')]); } catch {}
  rmSync(home, { recursive: true, force: true });
  running.delete(home);
};

// A run that is interrupted never reaches its own teardown, so the windows it left are stopped here instead of being
// left for the next run to meet.
const stopAll = () => { for (const home of running) cleanup(home); };
process.once('exit', stopAll);
for (const signal of ['SIGINT', 'SIGTERM']) {
  process.once(signal, () => { stopAll(); process.exit(signal === 'SIGINT' ? 130 : 143); });
}

/**
 * A window that died under the case leaves its close waiting on a connection nothing answers, so a run gives it a
 * moment and then leaves the window to the teardown that stops it by hand.
 */
const closeWindow = async (desktop) => {
  let timer;
  try {
    await Promise.race([
      desktop.close().catch(() => {}),
      new Promise((resolve) => { timer = setTimeout(resolve, 10000); }),
    ]);
  } finally {
    clearTimeout(timer);
  }
};

/**
 * A wait is given time rather than attempts, since a loaded machine makes one attempt cost seconds. The answer that
 * ends the wait is the one it is judged by: asking again would read a state that moved on since.
 */
const until = async (holds, { act, timeout = envNumber('WANGCAI_TEST_UNTIL_TIMEOUT') ?? waits.timeout, interval = 50, unbounded = false } = {}) => {
  const max = envNumber('WANGCAI_TEST_MAX_WAIT');
  const budget = max !== undefined && !unbounded ? Math.min(timeout, max) : timeout;
  const deadline = Date.now() + budget;
  let held = false;
  while (!(held = await holds()) && Date.now() < deadline) {
    if (act) await act();
    await new Promise((resolve) => setTimeout(resolve, interval));
  }
  assert.ok(held, 'the app did not react');
};

/**
 * Runs the checkout's renderer from a dev server instead of the built bundle, so a window opened on this env shows the
 * app's renderer code as it is now. Returns what stops the server.
 */
const serveRenderer = async (env) => {
  const checkout = wangcaiApp();
  const { resolveConfig } = await import(pathToFileURL(require.resolve('electron-vite', { paths: [checkout] })).href);
  const { createServer } = await import(pathToFileURL(require.resolve('vite', { paths: [checkout] })).href);
  const { config } = await resolveConfig({ root: join(checkout, 'desktop') }, 'serve');
  const server = await createServer({ ...config.renderer, configFile: false, server: { port: 0, host: '127.0.0.1' } });
  await server.listen();
  env.ELECTRON_RENDERER_URL = `http://127.0.0.1:${server.httpServer.address().port}`;
  return () => server.close();
};

/**
 * One case on a home of its own: the Core and the plugins it lists, the windows opened on it, and the teardown that
 * follows whatever the body did. `open` may be called again, for what a case learns by launching a second window.
 * Only the windows see this home: the test process keeps its own, so cases may run beside each other.
 * `focused` puts the window in front for a case someone is watching; by default it stays away, so a case does not take
 * the focus of whoever is at the machine.
 */
const withHome = async (prefix, lists, body, focused = false) => {
  const home = realpathSync(mkdtempSync(join(tmpdir(), `${prefix}-`)));
  const env = testEnv(home);
  installCore(home);
  writeInit(home, lists);
  const windows = new Set();
  try {
    const open = async () => {
      const desktop = await launchApp(home, env, focused);
      windows.add(desktop);
      const page = await desktop.firstWindow();
      const close = async () => { windows.delete(desktop); await closeWindow(desktop); };
      return { desktop, page, close };
    };
    return await body({ home, env, open });
  } finally {
    for (const desktop of windows) await closeWindow(desktop);
    cleanup(home);
  }
};

/** One case with a single window on it, which hands the body the page and whatever the page reported as errors. */
const withWindow = async (prefix, lists, body) => withHome(prefix, lists, async ({ home, env, open }) => {
  const { page } = await open();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('console', (message) => { if (message.type() === 'error') errors.push(message.text()); });
  return body({ home, env, page, errors });
});

/**
 * Parks a script for a person to look at: it never returns.
 */
const holdOpen = () => new Promise(() => {});

module.exports = { wangcaiApp, configure, until, serveRenderer, withHome, withWindow, holdOpen };
