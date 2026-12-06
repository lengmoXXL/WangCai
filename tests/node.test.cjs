const { test } = require('node:test');
const assert = require('node:assert/strict');
const { chmodSync, mkdtempSync, readdirSync, readFileSync, writeFileSync, mkdirSync, renameSync, rmSync, existsSync, realpathSync, statSync, symlinkSync, utimesSync } = require('node:fs');
const { setTimeout: delay } = require('node:timers/promises');
const { tmpdir } = require('node:os');
const { basename, join, resolve } = require('node:path');
const { execFile, execFileSync } = require('node:child_process');
const { randomUUID } = require('node:crypto');
const { once } = require('node:events');
const { promisify } = require('node:util');
const WebSocket = require('ws');
const { Terminal } = require('@xterm/headless');

const binary = resolve('wangcaicli/dist/debug/wangcai');
const { testEnv } = require('./init.cjs');
async function until(check, message) {
  const deadline = Date.now() + 6000;
  while (Date.now() < deadline) { if (await check()) return; await delay(30); }
  throw new Error(`Timed out waiting for ${message}`);
}

class Client {
  pending = new Map();
  events = [];
  terminals = new Map();
  writes = Promise.resolve();
  serial = 0;
  constructor(port) {
    this.ws = new WebSocket(`ws://127.0.0.1:${port}`);
    this.ws.on('message', (data, binary) => {
      if (binary) {
        const length = data.readUInt32BE(0);
        const event = JSON.parse(data.subarray(4, 4 + length));
        event.data = data.subarray(4 + length);
        this.events.push(event);
        this.writes = this.writes.then(() => new Promise((resolve) => {
          let term = this.terminals.get(event.session_id);
          if (!term) { term = new Terminal({ cols: event.cols, rows: event.rows, allowProposedApi: true, scrollback: 10000 }); this.terminals.set(event.session_id, term); }
          if (event.event === 'snapshot') { term.reset(); term.resize(event.cols, event.rows); }
          term.write(event.data, resolve);
        }));
      } else {
        const event = JSON.parse(data);
        if (event.id) {
          const pending = this.pending.get(event.id);
          if (!pending) return;
          clearTimeout(pending.timer);
          this.pending.delete(event.id);
          event.error ? pending.reject(new Error(event.error)) : pending.resolve(event.result);
        } else this.events.push(event);
      }
    });
    this.ws.on('error', () => {});
  }
  async connect() { await once(this.ws, 'open'); return this; }
  rpc(op, params = {}) {
    const id = String(++this.serial);
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending.delete(id); reject(new Error(`${op} timed out`)); }, 5000);
      this.pending.set(id, { resolve, reject, timer });
      this.ws.send(JSON.stringify({ id, op, ...params }));
    });
  }
  raw(id) { return this.events.filter((e) => e.session_id === id && e.data).map((e) => e.data.toString()).join(''); }
  async text(id) {
    await this.writes;
    const buffer = this.terminals.get(id)?.buffer.active;
    return buffer ? Array.from({ length: buffer.length }, (_, index) => buffer.getLine(index).translateToString(true)).join('\n') : '';
  }
  async close() {
    if (this.ws.readyState === WebSocket.CLOSED) return;
    const closed = once(this.ws, 'close'); this.ws.close(); await closed;
    await this.writes;
    for (const term of this.terminals.values()) term.dispose();
  }
}

test('OSC 7577 resumes a recorded program in its original terminal after a node restart', { timeout: 45000, skip: process.getuid() === 0 }, async () => {
  const home = mkdtempSync(join(tmpdir(), 'wangcai-resume-test-'));
  const zsh = process.platform === 'darwin';
  const env = { ...testEnv(home), SHELL: zsh ? '/bin/zsh' : '/bin/bash', ZDOTDIR: home, OSC7577_TOKEN: 'from-outer-pane' };
  const cli = (...args) => execFileSync(binary, ['server', ...args], { env, encoding: 'utf8', timeout: 10000, stdio: ['ignore', 'pipe', 'pipe'] });
  const script = join(home, 'report.cjs');
  const cwd = join(home, 'project space');
  const link = join(home, 'project link');
  const reportedCwd = link + '/..';
  const removed = join(home, 'removed directory');
  const stores = join(home, '.local/share/wangcai/program-resume');
  const profile = join(home, 'pane profile');
  const program = 'eval';
  const setting = 'from the terminal options';
  const wanted = ['two words', '', '中文', '$(printf literal)'];
  const label = 'Workbench' + '.'.repeat(17 * 1024);
  const clients = [];
  mkdirSync(join(cwd, 'child'), { recursive: true });
  symlinkSync(join(cwd, 'child'), link);
  mkdirSync(removed);
  const bin = join(profile, 'resume-bin');
  mkdirSync(bin, { recursive: true });
  symlinkSync(process.execPath, join(bin, program));
  writeFileSync(join(profile, zsh ? '.zprofile' : '.bash_profile'), `
export PATH="${zsh ? '$ZDOTDIR' : '$HOME'}/resume-bin:$PATH"
cd "$HOME"
exec() { printf 'shell function should stay unused\\n'; }
${zsh ? 'setopt POSIX_BUILTINS; export ARGV0=from-profile' : ''}
if [ "$0" = wangcai ]; then sleep 0.3; fi
`);
  writeFileSync(script, `
const { createHash } = require('node:crypto');
const [mode, directory, ...args] = process.argv.slice(2);
if (mode === 'resume') {
  console.log('RESUMED ' + JSON.stringify([process.argv0, process.env.WANGCAI_RESUME_FIXTURE, ...args]));
  process.stdin.resume();
} else {
  const token = process.env.OSC7577_TOKEN;
  if (!/^[A-Za-z0-9_-]{22,64}$/.test(token ?? '')) throw new Error('missing pane token');
  const encode = (value) => Buffer.from(value).toString('base64');
  const executable = mode === 'unavailable' ? __filename + '.missing' : '${program}';
  const argv = [executable, __filename, 'resume', directory, ...args].map(encode);
  if (mode === 'bad-padding') argv[argv.length - 1] = 'eA=';
  const age = mode === 'stale' ? 120 : mode === 'older' ? 30 : 0;
  const body = 'pid=' + process.ppid + ':time=' + (Math.floor(Date.now() / 1000) - age)
    + (mode === 'clear' ? ':clear=1' : ':argv=' + argv.join(','))
    + (mode === 'clear' || mode === 'observe' ? '' : ':cwd=' + encode(directory))
    + (mode === 'reject' ? ':need=unknown' : '');
  const mac = createHash('sha256').update(body + ':' + (mode === 'forged' ? 'wrong-token' : token)).digest('hex');
  process.stdout.write('\\x1b]7577;' + body + ':mac=' + mac + '\\x1b\\\\');
  console.log('PROGRAM_REPORTED');
}
`);
  const connect = async () => {
    const client = await new Client(JSON.parse(cli('start', '--json')).port).connect();
    clients.push(client);
    return client;
  };
  try {
    const client = await connect();
    const records = join(stores, readdirSync(stores)[0]);
    const create = (options) => client.rpc('create', {
      ...options,
      env: {
        ...(zsh ? { ZDOTDIR: profile } : { HOME: profile }),
        OSC7577_TOKEN: 'from-the-create-request',
        WANGCAI_RESUME_FIXTURE: setting,
      },
    });
    const unreported = await create();
    chmodSync(records, 0o500);
    try {
      await client.rpc('close', { session_id: unreported.id });
    } finally {
      chmodSync(records, 0o700);
    }

    const first = await create({ rows: 29, cols: 94, label });
    const cleared = await create();
    const closed = await create();
    const rejected = await create();
    const observed = await create({ cwd: removed });
    const explicit = await create();
    const failed = await create();
    const record = (session) => join(records, `${session.id}.json`);
    for (const session of [first, cleared, closed, rejected, observed, explicit, failed]) {
      await client.rpc('attach', { session_id: session.id });
    }
    const report = async (session, mode, args = wanted, directory = reportedCwd) => {
      const offset = client.raw(session.id).length;
      const quote = (word) => "'" + word.replaceAll("'", "'\\''") + "'";
      const command = [process.execPath, script, mode, directory, ...args].map(quote).join(' ');
      const input = mode === 'observe' ? `cd ${quote(directory)} && ${command}` : command;
      await client.rpc('input', { session_id: session.id, data: input + '\r' });
      await until(() => client.raw(session.id).slice(offset).includes('PROGRAM_REPORTED'), 'program report');
    };
    for (const session of [first, cleared, closed, rejected]) {
      await report(session, 'record');
      assert.equal(existsSync(record(session)), true);
      assert.equal(statSync(record(session)).mode & 0o777, 0o600);
      assert.ok(!client.raw(session.id).includes('\x1b]7577;'));
    }
    await report(first, 'forged', ['changed']);
    await report(first, 'stale', ['changed']);
    await report(first, 'older', ['changed']);
    await report(cleared, 'clear');
    await report(rejected, 'reject');
    assert.equal(existsSync(record(rejected)), false);
    await report(rejected, 'record');
    await report(rejected, 'bad-padding');
    const moved = records + '.moved';
    renameSync(records, moved);
    try {
      mkdirSync(records, { mode: 0o700 });
      await report(observed, 'observe', wanted, removed);
      assert.equal(existsSync(record(observed)), false);
      assert.equal(existsSync(join(moved, basename(record(observed)))), true);
    } finally {
      rmSync(records, { recursive: true, force: true });
      renameSync(moved, records);
    }
    await report(explicit, 'record', wanted, removed);
    await report(failed, 'unavailable');
    rmSync(removed, { recursive: true });
    chmodSync(records, 0o500);
    try {
      await client.rpc('close', { session_id: closed.id });
    } finally {
      chmodSync(records, 0o700);
    }
    assert.equal(statSync(record(closed)).size, 0);
    for (const session of [cleared, rejected]) {
      assert.equal(existsSync(record(session)), false);
    }
    await report(rejected, 'record');
    await client.rpc('input', { session_id: rejected.id, data: 'exit 0\r' });
    await until(() => !existsSync(record(rejected)), 'ordinary exit to expire its record');
    const saved = JSON.parse(readFileSync(record(first), 'utf8'));
    assert.equal(saved.env.OSC7577_TOKEN, undefined);
    writeFileSync(record({ id: randomUUID() }), JSON.stringify({ ...saved, uid: process.getuid() + 1 }), { mode: 0o600 });
    const anotherMachine = join(stores, randomUUID().replaceAll('-', ''));
    mkdirSync(anotherMachine, { mode: 0o700 });
    const foreign = join(anotherMachine, `${randomUUID()}.json`);
    writeFileSync(foreign, JSON.stringify(saved), { mode: 0o600 });
    await client.rpc('input', { session_id: observed.id, data: 'exit 0\r' });
    await until(
      async () => (await client.rpc('list')).find((session) => session.id === observed.id)?.exit_code === 0,
      'the reporting shell to exit ahead of the node',
    );

    let previousPid = first.pid;
    for (let restart = 0; restart < 2; restart += 1) {
      cli('stop');
      const restarted = await connect();
      await restarted.rpc('attach', { session_id: first.id });
      await until(
        () => restarted.raw(first.id).includes('RESUMED ' + JSON.stringify([program, setting, ...wanted])),
        'literal resume arguments and the terminal environment',
      );
      if (restart === 0) {
        await until(() => !existsSync(record(failed)), 'the missing program to drop its record');
        assert.equal((await restarted.rpc('list')).find((session) => session.id === failed.id)?.exit_code, null);
      }
      const sessions = await restarted.rpc('list');
      const expected = restart === 0 ? [first.id, observed.id, failed.id] : [first.id, observed.id];
      assert.deepEqual(sessions.map((session) => session.id).sort(), expected.sort());
      const running = sessions.find((session) => session.id === first.id);
      assert.notEqual(running.pid, previousPid);
      previousPid = running.pid;
      assert.equal(running.title, `${basename(env.SHELL)} · ${running.pid}`);
      assert.equal(running.rows, 29);
      assert.equal(running.cols, 94);
      assert.ok(running.label === label);
      assert.equal(await restarted.rpc('cwd', { session_id: first.id }), realpathSync(cwd));
      assert.equal(await restarted.rpc('cwd', { session_id: observed.id }), realpathSync(home));
      assert.equal(existsSync(record(explicit)), false);
      assert.equal(existsSync(record(closed)), false);
      assert.equal(existsSync(foreign), true);
    }
    const running = clients.at(-1);
    await running.rpc('close', { session_id: first.id });
    await running.rpc('close', { session_id: observed.id });
    assert.equal(existsSync(record(first)), false);
  } finally {
    for (const client of clients) await client.close();
    try { cli('stop'); } catch {}
    rmSync(home, { recursive: true, force: true });
  }
});

test('OSC 7577 keeps a record whose program is killed while its terminal lives, so a restart resumes it', { timeout: 45000, skip: process.getuid() === 0 }, async () => {
  const home = mkdtempSync(join(tmpdir(), 'wangcai-resume-kill-'));
  const zsh = process.platform === 'darwin';
  const env = { ...testEnv(home), SHELL: zsh ? '/bin/zsh' : '/bin/bash', ZDOTDIR: home };
  const cli = (...args) => execFileSync(binary, ['server', ...args], { env, encoding: 'utf8', timeout: 10000, stdio: ['ignore', 'pipe', 'pipe'] });
  const stores = join(home, '.local/share/wangcai/program-resume');
  const program = 'eval';
  const bin = join(home, 'resume-bin');
  mkdirSync(bin, { recursive: true });
  symlinkSync(process.execPath, join(bin, program));
  writeFileSync(join(home, zsh ? '.zprofile' : '.bash_profile'), `export PATH="${zsh ? '$ZDOTDIR' : '$HOME'}/resume-bin:$PATH"\n`);
  const cwd = join(home, 'project');
  mkdirSync(cwd, { recursive: true });
  const script = join(home, 'report.cjs');
  writeFileSync(script, `
const { createHash } = require('node:crypto');
const [mode, directory, ...args] = process.argv.slice(2);
if (mode === 'resume') {
  console.log('RESUMED ' + JSON.stringify([process.argv0, ...args]));
  console.log('RESUMED_PID=' + process.pid);
  process.stdin.resume();
} else {
  const token = process.env.OSC7577_TOKEN;
  const encode = (value) => Buffer.from(value).toString('base64');
  const argv = ['${program}', __filename, 'resume', directory, ...args].map(encode);
  const body = 'pid=' + process.pid + ':time=' + Math.floor(Date.now() / 1000)
    + ':argv=' + argv.join(',') + ':cwd=' + encode(directory);
  const mac = createHash('sha256').update(body + ':' + token).digest('hex');
  process.stdout.write('\\x1b]7577;' + body + ':mac=' + mac + '\\x1b\\\\');
  console.log('REPORTER_PID=' + process.pid);
  setTimeout(() => {}, 60000);
}
`);
  const clients = [];
  const connect = async () => {
    const client = await new Client(JSON.parse(cli('start', '--json')).port).connect();
    clients.push(client);
    return client;
  };
  try {
    const client = await connect();
    const records = join(stores, readdirSync(stores)[0]);
    const session = await client.rpc('create', { rows: 24, cols: 80, env: { ...(zsh ? { ZDOTDIR: home } : { HOME: home }) } });
    await client.rpc('attach', { session_id: session.id });
    const record = join(records, `${session.id}.json`);
    const quote = (word) => "'" + word.replaceAll("'", "'\\''") + "'";
    const command = [process.execPath, script, 'record', cwd, 'kept'].map(quote).join(' ');
    const offset = client.raw(session.id).length;
    await client.rpc('input', { session_id: session.id, data: command + '\r' });
    await until(() => client.raw(session.id).slice(offset).includes('REPORTER_PID='), 'reporter pid');
    await until(() => existsSync(record), 'record written');
    const pid = Number(client.raw(session.id).match(/REPORTER_PID=(\d+)/)[1]);
    // A restart kills the program before its terminal goes; the program keeps its record (no Clear) and the shell lives on.
    process.kill(pid, 'SIGTERM');
    await delay(2000);
    assert.equal(existsSync(record), true, 'record survives the program being killed while its terminal lives');
    cli('stop');
    const restarted = await connect();
    await restarted.rpc('attach', { session_id: session.id });
    await until(() => restarted.raw(session.id).includes('RESUMED ' + JSON.stringify([program, 'kept'])), 'resume after restart');
    assert.equal((await restarted.rpc('list')).find((item) => item.id === session.id)?.exit_code, null);
    // The resumed program ends; the shell it ran in stays, and keeps the record a restart resumes it from.
    const resumed = Number(restarted.raw(session.id).match(/RESUMED_PID=(\d+)/)[1]);
    process.kill(resumed, 'SIGTERM');
    await until(() => { try { process.kill(resumed, 0); return false; } catch { return true; } }, 'the resumed program to end');
    await restarted.rpc('input', { session_id: session.id, data: "printf 'ALIVE\\nALIVE\\n'\r" });
    await until(() => restarted.raw(session.id).includes('ALIVE\r\nALIVE'), 'the shell to outlive the resumed program');
    assert.equal(existsSync(record), true);
    cli('stop');
    const again = await connect();
    await again.rpc('attach', { session_id: session.id });
    await until(() => again.raw(session.id).includes('RESUMED ' + JSON.stringify([program, 'kept'])), 'resume after the program ended');
    assert.equal((await again.rpc('list')).find((item) => item.id === session.id)?.exit_code, null);
    await again.rpc('close', { session_id: session.id });
  } finally {
    for (const client of clients) await client.close();
    try { cli('stop'); } catch {}
    rmSync(home, { recursive: true, force: true });
  }
});

test('OSC 7577 is disabled for a macOS store with inherited access grants', {
  timeout: 30000, skip: process.platform !== 'darwin' || process.getuid() === 0,
}, async () => {
  const home = mkdtempSync(join(tmpdir(), 'wangcai-resume-acl-'));
  const env = { ...testEnv(home), OSC7577_TOKEN: 'from-outer-pane' };
  const cli = (...args) => execFileSync(binary, ['server', ...args], { env, encoding: 'utf8', timeout: 10000, stdio: ['ignore', 'pipe', 'pipe'] });
  const state = join(home, '.local/share/wangcai');
  mkdirSync(state, { recursive: true });
  execFileSync('/bin/chmod', ['+a', 'everyone allow list,search,directory_inherit', state]);
  let client;
  try {
    client = await new Client(JSON.parse(cli('start', '--json')).port).connect();
    assert.equal(statSync(join(state, 'program-resume')).mode & 0o777, 0o700);
    const pane = await client.rpc('create');
    await client.rpc('attach', { session_id: pane.id });
    await client.rpc('input', { session_id: pane.id, data: "printf 'RESUME_TOKEN_%s.\\n' \"${OSC7577_TOKEN:+present}\"\r" });
    await until(() => client.raw(pane.id).includes('RESUME_TOKEN_.'), 'resume is disabled');
    await client.rpc('close', { session_id: pane.id });
  } finally {
    await client?.close();
    try { cli('stop'); } catch {}
    rmSync(home, { recursive: true, force: true });
  }
});

test('persistent terminal node lifecycle', { timeout: 150000 }, async (t) => {
  const home = mkdtempSync(join(tmpdir(), 'wangcai-node-test-'));
  const env = testEnv(home);
  const cli = (...args) => execFileSync(binary, ['server', ...args], { env, encoding: 'utf8', timeout: 30000, stdio: ['ignore', 'pipe', 'pipe'] });
  const clients = [];
  try {
    assert.throws(() => cli('status', '--json'), /not running/);
    assert.equal(existsSync(join(home, '.local/share/wangcai/server.json')), false);
    mkdirSync(join(home, '.local/share/wangcai'), { recursive: true });
    writeFileSync(join(home, '.local/share/wangcai/server.json'), JSON.stringify({ pid: 1, port: 1, instance_id: 'stale', protocol: 1 }));
    const started = await Promise.all(Array.from({ length: 3 }, () => promisify(execFile)(binary, ['server', 'start', '--json'], { env, timeout: 30000 })));
    const info = JSON.parse(started[0].stdout);
    for (const result of started) assert.deepEqual(JSON.parse(result.stdout), info);
    assert.deepEqual(JSON.parse(cli('start', '--json')), info);
    assert.ok(info.port > 0);
    assert.equal(info.protocol, 1);
    // The node says which agent owns it, so whoever asked can tell whether it is the one it ships.
    assert.equal(`wangcai ${info.version}`, execFileSync(binary, ['--version'], { encoding: 'utf8' }).trim());
    assert.match(cli('start'), /already running/);
    assert.equal(JSON.parse(cli('status', '--json')).instance_id, info.instance_id);
    const client = await new Client(info.port).connect(); clients.push(client);
    let first;
    await t.test('multiple PTYs preserve cwd, environment, Unicode and isolation', async () => {
      first = await client.rpc('create', { rows: 24, cols: 80 });
      const second = await client.rpc('create', { rows: 24, cols: 80 });
      await client.rpc('attach', { session_id: first.id });
      await client.rpc('attach', { session_id: second.id });
      await client.rpc('input', { session_id: first.id, data: "export WANGCAI_TEST=kept; cd /tmp; printf '你好_%s_%s\\n' \"$WANGCAI_TEST\" \"$PWD\"\r" });
      await until(async () => (await client.text(first.id)).includes('你好_kept_/tmp'), 'Unicode output');
      assert.ok(!(await client.text(second.id)).includes('你好_kept_/tmp'));
      await client.rpc('input', { session_id: second.id, data: "printf '\\033[?1049h\\033[2J\\033[H\\033[32mALT_SCREEN\\033[?2004h'; sleep 10\r" });
      await until(async () => (await client.text(second.id)).includes('ALT_SCREEN'), 'alternate screen');
      await client.rpc('detach', { session_id: second.id });
      const observer = await new Client(info.port).connect(); clients.push(observer);
      await observer.rpc('attach', { session_id: second.id });
      await until(async () => (await observer.text(second.id)).includes('ALT_SCREEN'), 'alternate snapshot');
      await observer.writes;
      assert.equal(observer.terminals.get(second.id).buffer.active.type, 'alternate');
      assert.equal(observer.terminals.get(second.id).modes.bracketedPasteMode, true);
      await observer.rpc('input', { session_id: second.id, data: '\x03' });
      await observer.rpc('input', { session_id: second.id, data: "printf '\\033[?1049l'\r" });
      await until(() => observer.terminals.get(second.id)?.buffer.active.type === 'normal', 'normal screen restored');
      await observer.rpc('close', { session_id: second.id });
      assert.equal((await client.rpc('list')).length, 1);
    });
    await t.test('a terminal starts with the environment it was created with', async () => {
      const driver = await new Client(info.port).connect(); clients.push(driver);
      const given = await driver.rpc('create', { rows: 24, cols: 80, env: { WANGCAI_CREATED_ENV: 'given' } });
      const plain = await driver.rpc('create', { rows: 24, cols: 80 });
      await driver.rpc('attach', { session_id: given.id });
      await driver.rpc('attach', { session_id: plain.id });
      await driver.rpc('input', { session_id: given.id, data: "printf 'CREATED_%s\\n' \"$WANGCAI_CREATED_ENV\"\r" });
      await until(async () => (await driver.text(given.id)).includes('CREATED_given'), 'the environment its session was created with');
      // Each session is told only what its own create named, and not what another session was told.
      await driver.rpc('input', { session_id: plain.id, data: "printf 'PLAIN_%s_\\n' \"$WANGCAI_CREATED_ENV\"\r" });
      await until(async () => (await driver.text(plain.id)).includes('PLAIN__'), 'a session that named nothing');
      await driver.rpc('close', { session_id: given.id });
      await driver.rpc('close', { session_id: plain.id });
    });
    await t.test('a terminal takes a second viewer, and dimensions are enforced', async () => {
      const viewer = await new Client(info.port).connect(); clients.push(viewer);
      await assert.rejects(viewer.rpc('input', { session_id: first.id, data: 'oops' }), /Attach/);
      // A connection that vanished without closing holds nothing: what a laptop left behind when it slept
      // does not keep the client that woke up, or anyone else, out of the shell.
      await viewer.rpc('attach', { session_id: first.id });
      await until(async () => (await viewer.text(first.id)).includes('你好_kept_/tmp'), 'a second viewer');
      await client.rpc('resize', { session_id: first.id, rows: 31, cols: 101 });
      await client.rpc('input', { session_id: first.id, data: 'stty size\r' });
      await until(() => client.raw(first.id).includes('31 101'), 'PTY resize');
      await assert.rejects(client.rpc('resize', { session_id: first.id, rows: 0, cols: 99999 }), /size/);
    });
    await t.test('process and output survive disconnect without replaying input', async () => {
      await client.rpc('input', { session_id: first.id, data: "sleep 0.4; printf 'OFFLINE_%s\\n' \"$WANGCAI_TEST\"\r" });
      await client.close();
      await delay(800);
      const reconnect = await new Client(info.port).connect(); clients.push(reconnect);
      await reconnect.rpc('attach', { session_id: first.id });
      await until(async () => (await reconnect.text(first.id)).includes('OFFLINE_kept'), 'offline output in snapshot');
      assert.equal((await reconnect.rpc('list'))[0].pid, first.pid);
      await reconnect.rpc('input', { session_id: first.id, data: "for i in {1..70}; do printf 'history_%s\\n' \"$i\"; done\r" });
      await until(() => reconnect.raw(first.id).includes('history_70'), 'history output');
      await reconnect.rpc('detach', { session_id: first.id });
      const history = await new Client(info.port).connect(); clients.push(history);
      await history.rpc('attach', { session_id: first.id });
      await until(async () => (await history.text(first.id)).includes('history_1\n'), 'scrollback restored');
      const packets = history.events.filter((e) => e.session_id === first.id && e.seq !== undefined);
      assert.equal(packets[0].event, 'snapshot');
      for (let i = 1; i < packets.length; i++) assert.ok(packets[i].seq > packets[i - 1].seq);
      await history.rpc('input', { session_id: first.id, data: 'exit 7\r' });
      await until(async () => (await history.rpc('list'))[0]?.exit_code === 7, 'exit status');
      await history.rpc('close', { session_id: first.id });
      assert.deepEqual(await history.rpc('list'), []);
    });
    await t.test('closing a terminal kills shell and background descendants', async () => {
      const driver = await new Client(info.port).connect(); clients.push(driver);
      const session = await driver.rpc('create');
      await driver.rpc('attach', { session_id: session.id });
      const pidFile = join(home, 'background.pid');
      await driver.rpc('input', { session_id: session.id, data: `sleep 60 & echo $! > '${pidFile}'\r` });
      let pid;
      await until(() => { try { pid = Number(readFileSync(pidFile, 'utf8')); return pid > 0; } catch { return false; } }, 'background pid');
      await driver.rpc('close', { session_id: session.id });
      await until(() => { try { process.kill(pid, 0); return false; } catch { return true; } }, 'background cleanup');
      await until(() => { try { process.kill(session.pid, 0); return false; } catch { return true; } }, 'shell cleanup');
    });
    await t.test('a terminal that stops reading its input holds up nothing else', async () => {
      const driver = await new Client(info.port).connect(); clients.push(driver);
      const observer = await new Client(info.port).connect(); clients.push(observer);
      const session = await driver.rpc('create');
      await driver.rpc('attach', { session_id: session.id });
      // Raw mode with no echo is a pty whose input buffer fills and stays full: the shell prints without ever
      // reading what was typed at it.
      await driver.rpc('input', { session_id: session.id, data: "stty -echo raw; printf 'RAWREADY\\r\\n'; while :; do printf 'TICK\\r\\n'; sleep 0.2; done\r" });
      await until(async () => (await driver.text(session.id)).includes('RAWREADY'), 'the shell to stop reading its input');
      const paste = Promise.all(Array.from({ length: 8 }, () => driver.rpc('input', { session_id: session.id, data: 'x'.repeat(8000) }))).catch(() => {});
      await delay(500);
      // Nothing here waits for the paste: what it waits for is the pty alone.
      assert.equal((await observer.rpc('list')).some((entry) => entry.id === session.id), true);
      const seen = driver.raw(session.id).length;
      await until(() => driver.raw(session.id).length > seen, 'output while the paste waits');
      await observer.rpc('close', { session_id: session.id });
      await paste;
    });
    await t.test('instance identity, stop and restart', async () => {
      await assert.rejects(clients.at(-1).rpc('stop', { instance_id: 'wrong' }), /instance/);
      cli('stop');
      assert.throws(() => cli('status', '--json'));
      cli('start');
      const restarted = JSON.parse(cli('status', '--json'));
      assert.notEqual(restarted.instance_id, info.instance_id);
      const fresh = await new Client(restarted.port).connect(); clients.push(fresh);
      assert.deepEqual(await fresh.rpc('list'), []);
    });
    await t.test('a node this version started is kept, whichever file started it', async () => {
      const before = JSON.parse(cli('start', '--json'));
      const built = statSync(binary).mtime;
      // An app upgrade writes the agent of the same version over the one that started the node, so the version
      // is what decides: the terminals the node holds stay where they are.
      utimesSync(binary, new Date(0), new Date(0));
      try {
        assert.deepEqual(JSON.parse(cli('start', '--json')), before);
      } finally {
        utimesSync(binary, built, built);
      }
    });
  } finally {
    for (const client of clients) await client.close().catch(() => {});
    try { cli('stop'); } catch {}
    rmSync(home, { recursive: true, force: true });
  }
});

test('the agent keeps its state where WANGCAI_HOME points, not under HOME', () => {
  const home = mkdtempSync(join(tmpdir(), 'wangcai-home-'));
  const override = mkdtempSync(join(tmpdir(), 'wangcai-override-'));
  const env = { ...process.env, HOME: home, WANGCAI_HOME: override };
  try {
    execFileSync(binary, ['server', 'start'], { env, stdio: 'ignore', timeout: 30000 });
    assert.equal(existsSync(join(override, '.local/share/wangcai/server.json')), true);
    assert.equal(existsSync(join(home, '.local/share/wangcai')), false);
  } finally {
    try { execFileSync(binary, ['server', 'stop'], { env, stdio: 'ignore', timeout: 15000 }); } catch {}
    rmSync(home, { recursive: true, force: true });
    rmSync(override, { recursive: true, force: true });
  }
});
