import { MachineConnection } from './connection';
import type { ConnectionOptions } from './types';
export { agentCommand } from './agent';
export type { ConnectionOptions, FileClick, Machine, MachineState, Session, Size, PtyOptions, Output, ProgramStatusRecord, Snapshot, TerminalEvent, DirectoryEntry, FileChanges, WatchOptions, ExecOptions, ExecResult, ProcessEvent, ProcessInfo, ProcessOutput, InstallAgent, Profile, Theme, WorkspaceActive, WorkspaceRow, WorkspaceStatus, WorkspaceMenuItem } from './types';
export type { MachineConnection } from './connection';
export type { Process } from './process';
export type { Pty } from './pty';

/** The reserved plugin id that reaches the provider of the workspace in front, for `MainContext.request`. */
export const workspaceAlias = '@workspace';

/** Opens one connection to a machine and waits for it to be ready. */
export async function openMachine(options: ConnectionOptions) {
  options.signal?.throwIfAborted();
  const machine = new MachineConnection(options);
  const aborted = new Promise<never>((_, reject) => {
    options.signal?.addEventListener('abort', () => reject(new Error('Connection cancelled')), { once: true });
  });
  try {
    await Promise.race([machine.ready, aborted]);
    return machine;
  } catch (error) {
    machine.disconnect();
    throw error;
  }
}
