import type { MachineConnection } from './connection';
import type { Machine } from './types';

export type Dispose = () => void | Promise<void>;

/** A sidebar tab the window opens for a plugin: what it is called, and what it draws. */
export interface TabOptions { id: string; title: string; tooltip?: string; workspaceId?: string; onClose?(): void; mount(container: HTMLElement): TabContent }
export interface TabContent { dispose: Dispose; onSelect?(): void }
/** A tab the window remembers from the last run, so the plugin can open it again. */
export interface TabRecord { plugin: string; id: string; workspaceId?: string }

/** The bus every plugin shares: what one publishes reaches the others, in either realm. The global bus reaches
 * every window, while the window bus stays in the window that made the request or key press. */
export interface Bus {
  publish(topic: string, data: unknown): Promise<void>;
  subscribe<T>(topic: string, callback: (data: T) => void | Promise<void>): () => void;
}

/** The severity a log line or a notification carries. */
export type LogLevel = 'info' | 'warn' | 'error';

/** Writes lines to a log file under the app's logs directory. */
export interface Logger {
  info(message: string): void;
  warn(message: string): void;
  error(message: string): void;
}

/** A plugin's log: its own file, and named files beside it for streams kept apart, like an LSP server's. */
export interface Log extends Logger {
  /** A logger writing `<plugin>.<name>.log`; the name is letters, digits, '-' and '_'. */
  file(name: string): Logger;
}

/** Cards in the window's corner, each also written to the plugin's log. */
export interface Notify {
  info(message: string): void;
  warn(message: string): void;
  error(message: string): void;
}

/** What a main.cjs gets: the methods its own ui.js calls, and the machine it runs on. */
export interface MainContext {
  global: Bus;
  // The same bus over the window channel: publishing reaches the window that made the current request or key
  // press, and a subscription runs with the publishing window as its current window.
  window: Bus;
  ui: {
    handle<T = unknown>(method: string, handler: (params: T) => unknown): Dispose;
    // Reaches this plugin's own ui.
    publish(topic: string, data: unknown): void;
  };
  // Calls another plugin's method by its plugin id. The reserved `workspaceAlias` id reaches whichever
  // provider owns the workspace in front, so a caller need not know which plugin that is.
  request<T = unknown>(pluginId: string, method: string, params?: unknown): Promise<T>;
  log: Log;
  notify: Notify;
  // A machine is what the plugin knows of it: `host` names an SSH one, nothing means the app's own, and
  // `env` is the environment its node starts with. Which way one is reached, and the connection kept for it
  // belongs to the app.
  connect(machine: Pick<Machine, 'host' | 'env'>, signal?: AbortSignal): Promise<MachineConnection>;
  host: {
    dataDirectory: string;
    // The app's profile with this plugin's settings resolved on top: its schema says what is in it.
    config: any;
  };
}

/** What a ui.js gets: its plugin's methods, and the window it is drawn in. */
export interface UiContext {
  global: Bus;
  // The same bus over the window this ui is drawn in.
  window: Bus;
  ui: {
    request<T = unknown>(method: string, params?: unknown): Promise<T>;
    // The topics this plugin's main.cjs publishes to its own ui.
    subscribe<T>(topic: string, callback: (data: T) => void | Promise<void>): () => void;
  };
  log: Log;
  notify: Notify;
  host: {
    config: any;
    preview: { url: string; message: string };
    tabs(options: TabOptions): void;
    // Opens a web address in the browser of the computer the app runs on; only http and https reach it.
    open(url: string): Promise<void>;
  };
}
