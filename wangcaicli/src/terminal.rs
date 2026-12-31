use crate::lock;
use crate::program_status::{ProgramStatus, Record as ProgramStatusRecord};
use crate::protocol::Summary;
use crate::resume::{self, Pane, Record, Store};
use anyhow::{Context, Result, bail};
use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::sync::{broadcast, mpsc};

// Writes waiting for the pty to take them. A terminal that stops reading its input fills this queue, and the
// next write waits for room in it, which is backpressure rather than a stalled node.
const WRITE_QUEUE: usize = 32;

#[derive(Clone)]
pub struct Output {
    pub seq: u64,
    pub data: Arc<[u8]>,
    // The queries only the viewer that answers for this pane may see.
    pub queries: Arc<[u8]>,
}

pub struct Snapshot {
    pub seq: u64,
    pub rows: u16,
    pub cols: u16,
    pub data: Vec<u8>,
    pub program_status: Option<Vec<ProgramStatusRecord>>,
}

pub struct Terminal {
    id: String,
    title: String,
    label: Option<String>,
    pid: u32,
    master: Box<dyn MasterPty + Send>,
    // The terminal's input belongs to its writer thread rather than to this struct.
    input: mpsc::Sender<Vec<u8>>,
    parser: vt100::Parser,
    program_status: ProgramStatus,
    resume: Option<Pane>,
    shutting_down: bool,
    seq: u64,
    exit_code: Option<u32>,
    output: broadcast::Sender<Output>,
}

pub struct Input(mpsc::Sender<Vec<u8>>);

impl Input {
    pub async fn write(&self, data: &str) -> Result<()> {
        if data.len() > 65_536 {
            bail!("Input chunk is too large");
        }
        // A queue whose receiver is gone belongs to a terminal that has ended, which its exit event tells.
        self.0
            .send(data.as_bytes().to_vec())
            .await
            .context("Shell has exited")
    }
}

impl Terminal {
    pub fn summary(&self) -> Summary {
        let (rows, cols) = self.parser.screen().size();
        Summary {
            id: self.id.clone(),
            title: self.title.clone(),
            label: self.label.clone(),
            pid: self.pid,
            rows,
            cols,
            exit_code: self.exit_code,
        }
    }

    pub fn input(&self) -> Result<Input> {
        if self.exit_code.is_some() {
            bail!("Shell has exited");
        }
        Ok(Input(self.input.clone()))
    }

    pub fn cwd(&self) -> Result<std::path::PathBuf> {
        if self.exit_code.is_some() {
            bail!("Shell has exited");
        }
        process_cwd(self.pid)
    }

    pub fn snapshot(&self) -> Snapshot {
        let screen = self.parser.screen();
        let (rows, cols) = screen.size();
        let mut normal = vt100::Parser::new(rows, cols, 0);
        *normal.screen_mut() = screen.clone();
        if screen.alternate_screen() {
            normal.process(b"\x1b[?1049l");
        }
        let normal = normal.screen_mut();
        normal.set_scrollback(usize::MAX);
        let history = normal.scrollback();
        let mut bytes = b"\x1bc".to_vec();
        for offset in (1..=history).rev() {
            normal.set_scrollback(offset);
            // Each row is replayed with the attributes it was drawn with; a row's codes are measured from the default
            // attributes, so the row before it does not leave its own behind.
            bytes.extend(b"\x1b[0m");
            if let Some(line) = normal.rows_formatted(0, cols).next() {
                bytes.extend(line);
            }
            bytes.extend(b"\r\n");
        }
        if history > 0 {
            for _ in 1..rows {
                bytes.extend(b"\r\n");
            }
        }
        normal.set_scrollback(0);
        bytes.extend(normal.state_formatted());
        if screen.alternate_screen() {
            bytes.extend(b"\x1b[?1049h");
            bytes.extend(screen.state_formatted());
        }
        Snapshot {
            seq: self.seq,
            rows,
            cols,
            data: bytes,
            program_status: self.program_status.snapshot(),
        }
    }

    pub fn close(&mut self) -> Option<Pane> {
        let pane = self.resume.take();
        self.terminate();
        pane
    }

    pub fn shutdown(&mut self) {
        self.shutting_down = true;
        self.terminate();
    }

    pub fn reap_resume(&mut self) {
        if !self.shutting_down
            && let Some(resume) = self.resume.as_mut()
        {
            resume.reap(self.exit_code.is_none());
        }
    }

    fn terminate(&mut self) {
        if self.exit_code.is_none() {
            // Background jobs may have their own process groups. Collect descendants
            // before killing the shell, while their parent links still exist.
            if let Ok(output) = std::process::Command::new("ps")
                .args(["-axo", "pid=,ppid="])
                .output()
            {
                let processes: Vec<(i32, i32)> = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .filter_map(|line| {
                        let mut fields = line.split_whitespace();
                        Some((fields.next()?.parse().ok()?, fields.next()?.parse().ok()?))
                    })
                    .collect();
                let mut descendants = vec![self.pid as i32];
                let mut index = 0;
                while index < descendants.len() {
                    let parent = descendants[index];
                    for &(pid, ppid) in &processes {
                        if ppid == parent && !descendants.contains(&pid) {
                            descendants.push(pid);
                        }
                    }
                    index += 1;
                }
                for &pid in descendants.iter().skip(1).rev() {
                    unsafe {
                        libc::kill(pid, libc::SIGKILL);
                    }
                }
            }
        }
        // The foreground job may have a different process group from its shell.
        if let Some(group) = self.master.process_group_leader()
            && group > 1
        {
            unsafe {
                libc::kill(-group, libc::SIGKILL);
            }
        }
        if self.exit_code.is_none() && self.pid > 1 {
            unsafe {
                libc::kill(-(self.pid as i32), libc::SIGKILL);
                libc::kill(self.pid as i32, libc::SIGKILL);
            }
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Output> {
        self.output.subscribe()
    }

    pub fn resize(&mut self, rows: u16, cols: u16) -> Result<()> {
        self.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        self.parser.screen_mut().set_size(rows, cols);
        Ok(())
    }
}

pub fn process_cwd(pid: u32) -> Result<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok(std::fs::read_link(format!("/proc/{pid}/cwd"))?)
    }
    #[cfg(target_os = "macos")]
    {
        let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
        let result = unsafe {
            libc::proc_pidinfo(
                pid as i32,
                libc::PROC_PIDVNODEPATHINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if result != size {
            return Err(std::io::Error::last_os_error().into());
        }
        let info = unsafe { info.assume_init() };
        let path = unsafe { std::ffi::CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr().cast()) };
        use std::os::unix::ffi::OsStrExt;
        Ok(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(
            path.to_bytes(),
        )))
    }
}

pub fn create(
    rows: u16,
    cols: u16,
    cwd: Option<&str>,
    env: &HashMap<String, String>,
    label: Option<&str>,
    changed: broadcast::Sender<()>,
    store: Option<&Store>,
) -> Result<Arc<Mutex<Terminal>>> {
    let mut command = CommandBuilder::new_default_prog();
    terminal_environment(&mut command);
    for (name, value) in env {
        command.env(name, value);
    }
    let id = uuid::Uuid::new_v4().to_string();
    let resume = store.map(|store| store.pane(&id, env));
    launch(
        Launch {
            id,
            size: (rows, cols),
            cwd: terminal_directory(cwd.map(Path::new))?,
            label: label.map(str::to_owned),
        },
        command,
        resume,
        None,
        changed,
    )
}

pub fn restore(
    id: String,
    record: Record,
    changed: broadcast::Sender<()>,
    store: &Store,
) -> Result<Arc<Mutex<Terminal>>> {
    let mut command = CommandBuilder::new_default_prog();
    terminal_environment(&mut command);
    for (name, value) in &record.env {
        command.env(name, value);
    }
    let shell = command.get_shell();
    let cwd = terminal_directory(record.directory())?;
    let pane = store.pane(&id, &record.env);
    let mut argv = Vec::new();
    let quote = |word: &str| format!("'{}'", word.replace('\'', r"'\''"));
    // Login startup can change both PATH and cwd. The cwd and argv travel as positional arguments.
    // The program takes a subshell rather than the shell, which then becomes the terminal's interactive shell. A program
    // the shell cannot run is reported, so the record goes with it.
    let run = match shell.rsplit('/').next() {
        // Zsh startup options can enable builtin resolution and override argv[0].
        Some("zsh") => Some(format!(
            r#"\builtin cd -q -P -- "$1" || \builtin exit 126
               \builtin shift
               \builtin unsetopt POSIX_BUILTINS
               ( \builtin exec -a "$1" \command "$@" )
               case $? in 126|127) \builtin printf '{report}';; esac
               \builtin exec {shell} -i"#,
            report = pane.failed_launch(),
            shell = quote(&shell),
        )),
        Some("bash" | "sh" | "dash") => Some(format!(
            r#"\command cd -P -- "$1" || \command exit 126
               \command shift
               ( \command exec "$@" )
               case $? in 126|127) \command printf '{report}';; esac
               \command exec {shell} -i"#,
            report = pane.failed_launch(),
            shell = quote(&shell),
        )),
        _ => None,
    };
    if let Some(run) = run {
        argv.extend([shell.as_str(), "-ilc", run.as_str(), "wangcai"].map(Into::into));
        argv.push(cwd.as_os_str().to_owned());
    }
    argv.extend(record.argv.iter().map(Into::into));
    *command.get_argv_mut() = argv;
    launch(
        Launch {
            id,
            size: (record.rows, record.cols),
            cwd,
            label: record.label.clone(),
        },
        command,
        Some(pane),
        Some(record),
        changed,
    )
}

fn terminal_environment(command: &mut CommandBuilder) {
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    command.env("TERM_PROGRAM", "Wangcai");
}

fn terminal_directory(cwd: Option<&Path>) -> Result<PathBuf> {
    let Some(cwd) = cwd else {
        // The profile sets storage, and new terminals still begin in the real home.
        return Ok(std::env::var_os("HOME").context("HOME is not set")?.into());
    };
    if !cwd.is_dir() {
        bail!("Not a directory: {}", cwd.display());
    }
    Ok(cwd.to_path_buf())
}

struct Launch {
    id: String,
    size: (u16, u16),
    cwd: PathBuf,
    label: Option<String>,
}

fn launch(
    Launch {
        id,
        size: (rows, cols),
        cwd,
        label,
    }: Launch,
    mut command: CommandBuilder,
    mut resume: Option<Pane>,
    previous: Option<Record>,
    changed: broadcast::Sender<()>,
) -> Result<Arc<Mutex<Terminal>>> {
    let pty = native_pty_system().openpty(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })?;
    let shell = command.get_shell();
    command.cwd(cwd);
    command.env_remove(resume::TOKEN_ENV);
    if let Some(resume) = &resume {
        command.env(resume::TOKEN_ENV, &resume.token);
    }
    let mut child = pty.slave.spawn_command(command)?;
    drop(pty.slave);
    let pid = child.process_id().context("Shell has no PID")?;
    let mut reader = pty.master.try_clone_reader()?;
    let writer = pty.master.take_writer()?;
    let restoring = previous.is_some();
    if let Some(record) = previous
        && let Some(pane) = resume.as_mut()
    {
        pane.transfer(record, pid);
    }
    // A viewer this far behind is handed a fresh snapshot instead of the frames it missed, so the queue is
    // long enough that an ordinary burst of output does not cost one.
    let (output, _) = broadcast::channel(1024);
    let (input, queue) = mpsc::channel(WRITE_QUEUE);
    let terminal = Arc::new(Mutex::new(Terminal {
        id,
        title: format!("{} · {}", shell.rsplit('/').next().unwrap(), pid),
        label,
        pid,
        master: pty.master,
        input,
        parser: vt100::Parser::new(rows, cols, 10_000),
        program_status: ProgramStatus::default(),
        resume,
        shutting_down: false,
        seq: 0,
        exit_code: None,
        output,
    }));
    std::thread::spawn(move || write_input(writer, queue));
    let read_terminal = terminal.clone();
    let reader_thread = std::thread::spawn(move || {
        let mut bytes = [0; 8192];
        let mut pending = Pending::default();
        loop {
            match reader.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => {
                    let mut terminal = lock(&read_terminal);
                    let Terminal {
                        resume,
                        parser,
                        program_status,
                        pid,
                        label,
                        shutting_down,
                        ..
                    } = &mut *terminal;
                    let (drawn, queries) = split_output(
                        &bytes[..n],
                        &mut pending,
                        |report| {
                            if !*shutting_down && let Some(resume) = resume {
                                resume.report(
                                    report,
                                    *pid,
                                    parser.screen().size(),
                                    label.as_deref(),
                                );
                            }
                        },
                        program_status,
                    );
                    terminal.parser.process(&drawn);
                    terminal.seq += 1;
                    let _ = terminal.output.send(Output {
                        seq: terminal.seq,
                        data: Arc::from(drawn),
                        queries: Arc::from(queries),
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    });
    let exited = terminal.clone();
    std::thread::spawn(move || {
        let code = child.wait().map(|status| status.exit_code()).unwrap_or(1);
        // Consume trailing output before announcing exit.
        let _ = reader_thread.join();
        let mut terminal = lock(&exited);
        terminal.exit_code = Some(code);
        if restoring && matches!(code, 126 | 127) {
            // A launch that cannot run leaves a record worth dropping rather than preserving. A restored pane's shell
            // becomes the terminal's shell once its program ends, so an `exit 126` typed there drops the record too.
            if let Some(pane) = &mut terminal.resume
                && let Err(error) = pane.clear()
            {
                eprintln!("Program resume record: {error}");
            }
        } else {
            terminal.reap_resume();
        }
        let _ = changed.send(());
    });
    Ok(terminal)
}

fn write_input(mut writer: Box<dyn Write + Send>, mut queue: mpsc::Receiver<Vec<u8>>) {
    while let Some(bytes) = queue.blocking_recv() {
        // A pty that refuses the bytes belongs to a terminal that has ended, which its exit event tells.
        if writer.write_all(&bytes).is_err() {
            break;
        }
    }
}

#[derive(Default)]
struct Pending {
    bytes: Vec<u8>,
    discarding_resume: bool,
}

const STRING_TERMINATOR: &[u8] = b"\x1b\\";

/// Draw output in every viewer, route queries to one viewer, and keep resume reports and OSC 7501 records in the node.
fn split_output(
    chunk: &[u8],
    pending: &mut Pending,
    mut report: impl FnMut(&[u8]),
    program_status: &mut ProgramStatus,
) -> (Vec<u8>, Vec<u8>) {
    let mut bytes = std::mem::take(&mut pending.bytes);
    bytes.extend_from_slice(chunk);
    let mut drawn = Vec::with_capacity(bytes.len());
    let mut queries = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if !pending.discarding_resume && bytes[index] != 0x1b {
            let end = bytes[index..]
                .iter()
                .position(|byte| *byte == 0x1b)
                .map_or(bytes.len(), |offset| index + offset);
            drawn.extend_from_slice(&bytes[index..end]);
            index = end;
            continue;
        }
        let rest = &bytes[index..];
        // Waiting for the rest of it beats drawing or answering half a sequence.
        if !pending.discarding_resume && rest.len() == 1 {
            break;
        }
        if !pending.discarding_resume && rest[1] == b'[' {
            // CSI parameter bytes, then intermediate bytes, then the final byte.
            let mut end = 2;
            while end < rest.len() && (0x30..=0x3f).contains(&rest[end]) {
                end += 1;
            }
            while end < rest.len() && (0x20..=0x2f).contains(&rest[end]) {
                end += 1;
            }
            if end == rest.len() {
                break;
            }
            if rest[end] == 0x1b {
                index += end;
                continue;
            }
            let sequence = &rest[..=end];
            if is_device_query(&rest[2..end], rest[end]) {
                queries.extend_from_slice(sequence);
            } else {
                drawn.extend_from_slice(sequence);
            }
            index += end + 1;
            continue;
        }
        if pending.discarding_resume || rest[1] == b']' {
            let is_resume = pending.discarding_resume || rest.starts_with(resume::PREFIX);
            // An OSC runs to its BEL or ST terminator.
            let mut end = if pending.discarding_resume { 0 } else { 2 };
            while end < rest.len() {
                if rest[end] == 0x07 || rest[end..].starts_with(STRING_TERMINATOR) {
                    break;
                }
                if matches!(rest[end], 0x18 | 0x1a) || (rest[end] == 0x1b && end + 1 < rest.len()) {
                    break;
                }
                end += 1;
            }
            if end == rest.len() {
                if is_resume && (pending.discarding_resume || rest.len() >= resume::MAX_SEQUENCE) {
                    pending.discarding_resume = true;
                    if rest.last() == Some(&0x1b) {
                        pending.bytes.push(0x1b);
                    }
                    return (drawn, queries);
                }
                break;
            }
            // The intercepted ESC could be what ends a sequence already seen by the viewer.
            if is_resume {
                drawn.extend_from_slice(STRING_TERMINATOR);
            }
            let length = match rest[end] {
                0x07 => end + 1,
                0x1b if rest[end..].starts_with(STRING_TERMINATOR) => end + 2,
                0x1b if !is_resume => end,
                byte => {
                    if !is_resume {
                        drawn.extend_from_slice(&rest[..=end]);
                    }
                    pending.discarding_resume = false;
                    index += end + usize::from(byte != 0x1b);
                    continue;
                }
            };
            let sequence = &rest[..length];
            if pending.discarding_resume {
                pending.discarding_resume = false;
            } else if is_resume {
                if length <= resume::MAX_SEQUENCE {
                    report(&rest[resume::PREFIX.len()..end]);
                }
            } else {
                if let Some(body) = rest[2..end].strip_prefix(b"7501;") {
                    program_status.apply(body);
                }
                let output = if is_color_query(&rest[2..end]) {
                    &mut queries
                } else {
                    &mut drawn
                };
                output.extend_from_slice(sequence);
                // A new ESC ends a normal OSC even when the next sequence stays in the node.
                if length == end {
                    output.extend_from_slice(STRING_TERMINATOR);
                }
            }
            index += length;
            continue;
        }
        drawn.push(0x1b);
        index += 1;
    }
    pending.bytes.extend_from_slice(&bytes[index..]);
    (drawn, queries)
}

/// Whether a CSI asks about the terminal: its attributes (primary, secondary or tertiary), its
/// status or its cursor.
fn is_device_query(parameters: &[u8], final_byte: u8) -> bool {
    match final_byte {
        b'c' => matches!(parameters, b"" | b"0" | b">" | b">0" | b"=" | b"=0"),
        b'n' => matches!(parameters, b"5" | b"6"),
        _ => false,
    }
}

/// Whether an OSC asks for a colour: 4 is a palette entry, 10 to 12 the text, background and cursor.
fn is_color_query(parameters: &[u8]) -> bool {
    parameters.ends_with(b";?")
        && (parameters.starts_with(b"4;")
            || parameters.starts_with(b"10;")
            || parameters.starts_with(b"11;")
            || parameters.starts_with(b"12;"))
}

#[cfg(test)]
mod tests {
    use super::{Pending, split_output};
    use crate::lock;
    use crate::program_status::ProgramStatus;
    use std::time::{Duration, Instant};
    use tokio::sync::broadcast;

    fn split(chunk: &[u8]) -> (Vec<u8>, Vec<u8>) {
        split_output(
            chunk,
            &mut Pending::default(),
            |_| {},
            &mut ProgramStatus::default(),
        )
    }

    #[test]
    fn device_queries_are_kept_for_one_viewer() {
        let (drawn, queries) = split(b"\x1b[c\x1b[>c\x1b[=c\x1b[5n\x1b[6n");
        assert_eq!(drawn.len(), 0);
        assert_eq!(queries.as_slice(), b"\x1b[c\x1b[>c\x1b[=c\x1b[5n\x1b[6n");
    }

    #[test]
    fn a_query_split_across_reads_waits_for_the_rest_of_itself() {
        let mut pending = Pending::default();
        let (drawn, queries) = split_output(
            b"abc\x1b[",
            &mut pending,
            |_| {},
            &mut ProgramStatus::default(),
        );
        assert_eq!(drawn.as_slice(), b"abc");
        assert_eq!(queries.len(), 0);
        assert_eq!(pending.bytes.as_slice(), b"\x1b[");
        let (drawn, queries) =
            split_output(b"c", &mut pending, |_| {}, &mut ProgramStatus::default());
        assert_eq!(drawn.len(), 0);
        assert_eq!(queries.as_slice(), b"\x1b[c");
        assert_eq!(pending.bytes.len(), 0);
    }

    #[test]
    fn osc7501_records_survive_read_boundaries() {
        let mut pending = Pending::default();
        let mut status = ProgramStatus::default();
        split_output(b"x\x1b]7501;state=work", &mut pending, |_| {}, &mut status);
        assert_eq!(status.snapshot(), None);
        split_output(
            b"ing:id=subagents/one\x07",
            &mut pending,
            |_| {},
            &mut status,
        );
        let records = status.snapshot().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].id.as_deref(), Some("subagents/one"));
        assert_eq!(records[0].state, "working");
    }

    #[test]
    fn everything_else_is_drawn_as_it_is() {
        let text = b"\x1b[31mred\x1b[0m\x1b[?25l\x1b[2;3H\x1b]11;#1e1e1e\x07\x1b]2;title\x1b\\";
        let (drawn, queries) = split(text);
        assert_eq!(drawn.as_slice(), text);
        assert_eq!(queries.len(), 0);
    }

    #[test]
    fn color_queries_are_kept_for_one_viewer() {
        let (drawn, queries) = split(b"\x1b]11;?\x07\x1b]10;?\x1b\\\x1b]4;1;?\x07");
        assert_eq!(drawn.len(), 0);
        assert_eq!(
            queries.as_slice(),
            b"\x1b]11;?\x07\x1b]10;?\x1b\\\x1b]4;1;?\x07"
        );
    }

    #[test]
    fn a_color_query_split_across_reads_waits_for_its_terminator() {
        let mut pending = Pending::default();
        let (drawn, queries) = split_output(
            b"abc\x1b]11;?",
            &mut pending,
            |_| {},
            &mut ProgramStatus::default(),
        );
        assert_eq!(drawn.as_slice(), b"abc");
        assert_eq!(queries.len(), 0);
        assert_eq!(pending.bytes.as_slice(), b"\x1b]11;?");
        let (drawn, queries) =
            split_output(b"\x07", &mut pending, |_| {}, &mut ProgramStatus::default());
        assert_eq!(drawn.len(), 0);
        assert_eq!(queries.as_slice(), b"\x1b]11;?\x07");
        assert_eq!(pending.bytes.len(), 0);
    }

    #[test]
    fn resume_reports_stop_at_their_terminator_across_reads() {
        let mut pending = Pending::default();
        let mut reports = Vec::new();
        let mut report = |body: &[u8]| reports.push(body.to_vec());
        assert_eq!(
            split_output(
                b"before\x1b]75",
                &mut pending,
                &mut report,
                &mut ProgramStatus::default()
            )
            .0,
            b"before"
        );
        assert!(
            split_output(
                b"77;first\x1b",
                &mut pending,
                &mut report,
                &mut ProgramStatus::default()
            )
            .0
            .is_empty()
        );
        assert_eq!(
            split_output(
                b"\\\x1b]7577;second\x07after",
                &mut pending,
                report,
                &mut ProgramStatus::default(),
            )
            .0,
            b"\x1b\\\x1b\\after"
        );
        assert_eq!(reports, [b"first".to_vec(), b"second".to_vec()]);
    }

    #[test]
    fn interrupted_control_sequences_leave_the_following_report_reachable() {
        for (prefix, drawn_prefix) in [
            (&b"\x1b]0;discard\x18"[..], &b"\x1b]0;discard\x18"[..]),
            (&b"\x1b]0;title"[..], &b"\x1b]0;title\x1b\\"[..]),
            (&b"\x1b[3"[..], &b""[..]),
        ] {
            let mut pending = Pending::default();
            let mut count = 0;
            let (mut drawn, queries) = split_output(
                prefix,
                &mut pending,
                |_| count += 1,
                &mut ProgramStatus::default(),
            );
            assert!(queries.is_empty());
            let (next, queries) = split_output(
                b"\x1b]7577;report\x07visible",
                &mut pending,
                |body| {
                    assert_eq!(body, b"report");
                    count += 1;
                },
                &mut ProgramStatus::default(),
            );
            drawn.extend(next);
            let mut expected = drawn_prefix.to_vec();
            expected.extend_from_slice(super::STRING_TERMINATOR);
            expected.extend_from_slice(b"visible");
            assert_eq!(drawn, expected);
            assert!(queries.is_empty());
            assert_eq!(count, 1);
        }
    }

    #[test]
    fn a_filtered_report_resets_the_viewers_escape_state() {
        for prefix in [
            &b"\x1b[3\x07"[..],
            &b"\x1bP+qabc"[..],
            &b"\x1bXabc"[..],
            &b"\x1b( "[..],
        ] {
            let mut pending = Pending::default();
            let mut viewer = vt100::Parser::new(2, 12, 0);
            viewer.process(
                &split_output(prefix, &mut pending, |_| {}, &mut ProgramStatus::default()).0,
            );
            viewer.process(
                &split_output(
                    b"\x1b]7577;report\x07mvisible",
                    &mut pending,
                    |_| {},
                    &mut ProgramStatus::default(),
                )
                .0,
            );
            assert_eq!(viewer.screen().contents(), "mvisible");
        }
    }

    #[test]
    fn an_oversized_resume_report_stays_bounded_and_does_not_eat_later_output() {
        let mut pending = Pending::default();
        let mut oversized = super::resume::PREFIX.to_vec();
        oversized.resize(super::resume::MAX_SEQUENCE * 2, b'x');
        let mut report = |_: &[u8]| panic!("oversized resume report dispatched");
        assert!(
            split_output(
                &oversized,
                &mut pending,
                &mut report,
                &mut ProgramStatus::default()
            )
            .0
            .is_empty()
        );
        assert!(pending.bytes.is_empty());
        assert!(
            split_output(
                b"trailing\x1b",
                &mut pending,
                &mut report,
                &mut ProgramStatus::default()
            )
            .0
            .is_empty()
        );
        assert_eq!(pending.bytes, b"\x1b");
        assert_eq!(
            split_output(
                b"\\visible",
                &mut pending,
                report,
                &mut ProgramStatus::default(),
            )
            .0,
            b"\x1b\\visible"
        );
    }

    fn run(command: &str) -> (Vec<u8>, Vec<u8>) {
        let (changed, _) = broadcast::channel(8);
        let terminal = super::create(
            6,
            40,
            Some("/tmp"),
            &Default::default(),
            None,
            changed,
            None,
        )
        .expect("a pane");
        let mut output = lock(&terminal).subscribe();
        lock(&terminal)
            .input
            .try_send(command.as_bytes().to_vec())
            .expect("input");
        let deadline = Instant::now() + Duration::from_millis(1500);
        let mut drawn = Vec::new();
        let mut queries = Vec::new();
        while Instant::now() < deadline {
            match output.try_recv() {
                Ok(frame) => {
                    drawn.extend_from_slice(&frame.data);
                    queries.extend_from_slice(&frame.queries);
                }
                Err(broadcast::error::TryRecvError::Empty) => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(_) => break,
            }
        }
        lock(&terminal).terminate();
        (drawn, queries)
    }

    fn drew(bytes: &[u8], needle: &[u8]) -> bool {
        bytes.windows(needle.len()).any(|window| window == needle)
    }

    #[test]
    fn a_query_from_the_pane_goes_to_one_viewer_only() {
        let (drawn, queries) = run("printf '\\033[c'\r");
        assert!(
            drew(&queries, b"\x1b[c"),
            "{}",
            String::from_utf8_lossy(&queries)
        );
        assert!(!drew(&drawn, b"\x1b[c"), "the query reached every viewer");
    }

    #[test]
    fn a_color_query_from_the_pane_goes_to_one_viewer_only() {
        let (drawn, queries) = run("printf '\\033]11;?\\007'\r");
        assert!(
            drew(&queries, b"\x1b]11;?\x07"),
            "{}",
            String::from_utf8_lossy(&queries)
        );
        assert!(
            !drew(&drawn, b"\x1b]11;?\x07"),
            "the query reached every viewer"
        );
    }
}
