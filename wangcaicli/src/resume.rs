//! OSC 7577 reports belong to the node that owns the PTY, including when it has no viewer.

use crate::lock;
use crate::protocol::{MAX_COLS, MAX_ROWS, MIN_COLS, MIN_ROWS};
use anyhow::Result;
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use nix::{
    dir::Dir,
    errno::Errno,
    fcntl::{OFlag, openat, renameat},
    sys::stat::{Mode, mkdirat},
    unistd::{UnlinkatFlags, unlinkat},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::Path,
    str,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const TOKEN_ENV: &str = "OSC7577_TOKEN";
pub const PREFIX: &[u8] = b"\x1b]7577;";
pub const MAX_SEQUENCE: usize = 4096;
const MAX_ARGS: usize = 64;
const TIME_WINDOW: u64 = 60;
const EXIT_GRACE: Duration = Duration::from_secs(1);

#[derive(Deserialize, Serialize)]
enum Directory {
    Reported(String),
    Observed(Vec<u8>),
}

#[derive(Deserialize, Serialize)]
pub struct Record {
    pub argv: Vec<String>,
    cwd: Option<Directory>,
    pub rows: u16,
    pub cols: u16,
    pub label: Option<String>,
    pub env: HashMap<String, String>,
    uid: u32,
    boot: String,
    owner: Owner,
}

impl Record {
    pub fn directory(&self) -> Option<&Path> {
        match self.cwd.as_ref()? {
            Directory::Reported(path) => Some(Path::new(path)),
            Directory::Observed(bytes) => {
                let path = Path::new(OsStr::from_bytes(bytes));
                path.is_dir().then_some(path)
            }
        }
    }
}

pub struct Store {
    directory: Arc<File>,
    boot: String,
    pending_removals: Mutex<Vec<Pane>>,
}

impl Store {
    pub fn open(data: &Path) -> Option<Self> {
        let uid = unsafe { libc::geteuid() };
        if uid == 0 || uid != unsafe { libc::getuid() } {
            return None;
        }
        let machine = machine_id().filter(|id| !id.is_nil())?;
        let boot = boot_id()?;
        let directory = (|| {
            let profile = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY)
                .open(data)?;
            let root = private_directory(&profile, "program-resume")?;
            private_directory(&root, &machine.simple().to_string())
        })();
        match directory {
            Ok(directory) => Some(Self {
                directory: Arc::new(directory),
                boot,
                pending_removals: Mutex::new(Vec::new()),
            }),
            Err(error) => {
                eprintln!("Program resume storage: {error}");
                None
            }
        }
    }

    pub fn pane(&self, id: &str, env: &HashMap<String, String>) -> Pane {
        let mut env = env.clone();
        env.remove(TOKEN_ENV);
        Pane {
            directory: self.directory.clone(),
            name: format!("{id}.json"),
            boot: self.boot.clone(),
            token: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
            env,
            saved: None,
            accepted: HashMap::new(),
        }
    }

    pub fn take_records(&self) -> Result<impl Iterator<Item = (String, Record)>> {
        let entries = Dir::openat(
            Some(self.directory.as_raw_fd()),
            ".",
            OFlag::O_DIRECTORY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )?;
        // Restoring terminals writes new records into this directory.
        let ids: Vec<_> = entries
            .into_iter()
            .filter_map(|entry| {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) => {
                        eprintln!("Program resume storage: {error}");
                        return None;
                    }
                };
                let id = entry.file_name().to_str().ok()?.strip_suffix(".json")?;
                (Uuid::parse_str(id).ok()?.to_string() == id).then(|| id.to_owned())
            })
            .collect();
        Ok(ids.into_iter().filter_map(|id| {
            match take_record(&self.directory, &format!("{id}.json"), &self.boot) {
                Ok(record) => record.map(|record| (id, record)),
                Err(error) => {
                    eprintln!("Program resume storage: {error}");
                    None
                }
            }
        }))
    }

    pub fn discard(&self, mut pane: Pane) -> Result<()> {
        let result = pane.clear();
        if result.is_err() {
            lock(&self.pending_removals).push(pane);
        }
        result
    }

    pub fn retry_removals(&self) {
        // Node shutdown waits for a retry already writing to disk.
        lock(&self.pending_removals).retain_mut(|pane| pane.clear().is_err());
    }
}

fn private_directory(parent: &File, name: &str) -> Result<File> {
    match mkdirat(Some(parent.as_raw_fd()), name, Mode::S_IRWXU) {
        Ok(()) => parent.sync_all()?,
        Err(Errno::EEXIST) => {}
        Err(error) => return Err(error.into()),
    }
    let directory = open_entry(parent, name, OFlag::O_DIRECTORY, Mode::empty())?;
    if private_metadata(&directory)?.is_none() {
        anyhow::bail!("must be a directory private to the current user");
    }
    Ok(directory)
}

fn private_metadata(file: &File) -> Result<Option<fs::Metadata>> {
    let info = file.metadata()?;
    if info.uid() != unsafe { libc::geteuid() } || info.mode() & 0o077 != 0 {
        return Ok(None);
    }
    #[cfg(target_os = "macos")]
    if !acl_is_private(file)? {
        return Ok(None);
    }
    Ok(Some(info))
}

#[cfg(target_os = "macos")]
fn acl_is_private(file: &File) -> std::io::Result<bool> {
    use std::{io::Error, ptr};
    const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
    const ACL_FIRST_ENTRY: libc::c_int = 0;
    const ACL_NEXT_ENTRY: libc::c_int = -1;
    const ACL_EXTENDED_DENY: libc::c_int = 2;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut libc::c_void;
        fn acl_get_entry(
            acl: *mut libc::c_void,
            which: libc::c_int,
            entry: *mut *mut libc::c_void,
        ) -> libc::c_int;
        fn acl_get_tag_type(entry: *mut libc::c_void, tag: *mut libc::c_int) -> libc::c_int;
        fn acl_free(acl: *mut libc::c_void) -> libc::c_int;
    }
    let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENOATTR) => Ok(true),
            _ => Err(error),
        };
    }
    let private = (|| {
        let mut which = ACL_FIRST_ENTRY;
        loop {
            let mut entry = ptr::null_mut();
            if unsafe { acl_get_entry(acl, which, &mut entry) } != 0 {
                let error = Error::last_os_error();
                return if error.raw_os_error() == Some(libc::EINVAL) {
                    Ok(true)
                } else {
                    Err(error)
                };
            }
            let mut tag = 0;
            if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
                return Err(Error::last_os_error());
            }
            // Deny-only entries cannot grant access beyond the mode checked above.
            if tag != ACL_EXTENDED_DENY {
                return Ok(false);
            }
            which = ACL_NEXT_ENTRY;
        }
    })();
    unsafe { acl_free(acl) };
    private
}

fn machine_id() -> Option<Uuid> {
    #[cfg(target_os = "linux")]
    {
        ["/etc/machine-id", "/var/lib/dbus/machine-id"]
            .into_iter()
            .find_map(|path| Uuid::parse_str(fs::read_to_string(path).ok()?.trim()).ok())
    }
    #[cfg(target_os = "macos")]
    {
        let mut id = [0; 16];
        let timeout = libc::timespec {
            tv_sec: 1,
            tv_nsec: 0,
        };
        (unsafe { libc::gethostuuid(id.as_mut_ptr(), &timeout) } == 0).then(|| Uuid::from_bytes(id))
    }
}

fn boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    let value = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    #[cfg(target_os = "macos")]
    let value = {
        let output = std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout).ok()?
    };
    Uuid::parse_str(value.trim())
        .ok()
        .filter(|id| !id.is_nil())
        .map(|id| id.to_string())
}

fn take_record(directory: &File, name: &str, boot: &str) -> Result<Option<Record>> {
    let file = open_entry(directory, name, OFlag::O_NONBLOCK, Mode::empty())?;
    let Some(info) = private_metadata(&file)?.filter(|info| info.is_file()) else {
        return Ok(None);
    };
    let record = match serde_json::from_reader::<_, Record>(std::io::BufReader::new(file)) {
        Ok(record) => Some(record),
        Err(error) if error.is_io() => return Err(error.into()),
        Err(_) => None,
    };
    // Consume the record before trying to launch it, so a failed launch is only tried once.
    if !remove_record(directory, name)? {
        return Ok(None);
    }
    Ok(record.filter(|record| {
        record.uid == info.uid()
            && (MIN_ROWS..=MAX_ROWS).contains(&record.rows)
            && (MIN_COLS..=MAX_COLS).contains(&record.cols)
            && record
                .argv
                .first()
                .is_some_and(|program| valid_program(program))
            && (record.boot != boot || !record.owner.is_live())
    }))
}

fn open_entry(directory: &File, name: &str, flags: OFlag, mode: Mode) -> Result<File> {
    let fd = openat(
        Some(directory.as_raw_fd()),
        name,
        flags | OFlag::O_NOFOLLOW | OFlag::O_CLOEXEC,
        mode,
    )?;
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn remove_record(directory: &File, name: &str) -> Result<bool> {
    let removed = match unlinkat(
        Some(directory.as_raw_fd()),
        name,
        UnlinkatFlags::NoRemoveDir,
    ) {
        Ok(()) => true,
        Err(Errno::ENOENT) => false,
        Err(error) => return Err(error.into()),
    };
    directory.sync_all()?;
    Ok(removed)
}

pub struct Pane {
    directory: Arc<File>,
    name: String,
    boot: String,
    pub token: String,
    env: HashMap<String, String>,
    saved: Option<Saved>,
    // A PID can be reused while earlier reports signed with this token are still fresh.
    accepted: HashMap<i32, u64>,
}

struct Saved {
    owner: Owner,
    file: File,
    state: SavedState,
}

enum SavedState {
    Active,
    Exited(Instant),
    Deleting,
}

impl Pane {
    pub fn report(&mut self, bytes: &[u8], session: u32, size: (u16, u16), label: Option<&str>) {
        if let Err(error) = self.update(bytes, session as i32, size, label) {
            eprintln!("Program resume record: {error}");
        }
    }

    /// The report the shell of a restored program prints when it cannot run the program, which drops the record.
    pub fn failed_launch(&self) -> String {
        let body = "clear=1";
        format!(
            r"\033]7577;{body}:mac={}\033\\",
            mac(body.as_bytes(), &self.token)
        )
    }

    fn update(
        &mut self,
        bytes: &[u8],
        session: i32,
        size: (u16, u16),
        label: Option<&str>,
    ) -> Result<()> {
        let Some(body) = authenticated(bytes, &self.token) else {
            return Ok(());
        };
        let report = parse(body);
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let Some(time) = number(body, b"time=") else {
            // The shell of a restored program reports a program it cannot run without a time.
            return match report {
                Some(Report::Clear) => self.clear(),
                _ => Ok(()),
            };
        };
        if now.abs_diff(time) > TIME_WINDOW {
            return Ok(());
        }
        let Some(pid) = number(body, b"pid=") else {
            return Ok(());
        };
        if self.accepted.get(&pid).is_some_and(|last| time < *last) {
            return Ok(());
        }

        match (report, Owner::find(pid, session)) {
            (Some(Report::Command { argv, cwd }), Some(owner)) => {
                let cwd = cwd.map(Directory::Reported).or_else(|| {
                    let observed = crate::terminal::process_cwd(pid as u32).ok()?;
                    Some(Directory::Observed(observed.into_os_string().into_vec()))
                });
                let record = Record {
                    argv,
                    cwd,
                    rows: size.0,
                    cols: size.1,
                    label: label.map(str::to_owned),
                    env: self.env.clone(),
                    uid: unsafe { libc::geteuid() },
                    boot: self.boot.clone(),
                    owner,
                };
                if let Err(error) = self.write(&record) {
                    if self
                        .saved
                        .as_ref()
                        .is_some_and(|saved| saved.owner.pid == pid)
                    {
                        self.clear()?;
                    }
                    return Err(error);
                }
                self.accepted.insert(pid, time);
            }
            (report, owner) => {
                let saved = self
                    .saved
                    .as_ref()
                    .is_some_and(|saved| saved.owner.pid == pid);
                if matches!(report, Some(Report::Clear)) && (saved || owner.is_some()) {
                    self.accepted.insert(pid, time);
                }
                if saved {
                    self.clear()?;
                }
            }
        }
        Ok(())
    }

    pub fn transfer(&mut self, mut record: Record, pid: u32) {
        let Some(owner) = Owner::find(pid as i32, pid as i32) else {
            return;
        };
        record.owner = owner;
        record.boot.clone_from(&self.boot);
        if let Err(error) = self.write(&record) {
            eprintln!("Program resume record: {error}");
        }
    }

    fn write(&mut self, record: &Record) -> Result<()> {
        let temp = Uuid::new_v4().simple().to_string();
        let directory = Some(self.directory.as_raw_fd());
        let result = (|| {
            let mut file = open_entry(
                &self.directory,
                &temp,
                OFlag::O_WRONLY | OFlag::O_CREAT | OFlag::O_EXCL,
                Mode::S_IRUSR | Mode::S_IWUSR,
            )?;
            if private_metadata(&file)?.is_none() {
                anyhow::bail!("record file must be private to the current user");
            }
            file.write_all(&serde_json::to_vec(record)?)?;
            file.sync_all()?;
            renameat(directory, temp.as_str(), directory, self.name.as_str())?;
            self.saved = Some(Saved {
                file,
                owner: record.owner,
                state: SavedState::Active,
            });
            self.directory.sync_all()?;
            Ok(())
        })();
        if result.is_err() {
            let _ = unlinkat(directory, temp.as_str(), UnlinkatFlags::NoRemoveDir);
        }
        result
    }

    pub fn clear(&mut self) -> Result<()> {
        let Some(saved) = &mut self.saved else {
            return Ok(());
        };
        saved.state = SavedState::Deleting;
        if remove_record(&self.directory, &self.name).is_err() {
            // An open file can still be invalidated if its directory lost write or search permission.
            saved.file.set_len(0)?;
            saved.file.sync_all()?;
        }
        self.saved = None;
        Ok(())
    }

    pub fn reap(&mut self, session_alive: bool) {
        let Some(saved) = &mut self.saved else {
            return;
        };
        match saved.state {
            SavedState::Deleting => {}
            // A restart can kill the program before its terminal goes; the record stays while the session lives.
            SavedState::Active if session_alive => return,
            SavedState::Active => {
                saved.state = SavedState::Exited(Instant::now());
                return;
            }
            // The node can restart right after its shell exits; the grace keeps the record so that restart still resumes it.
            SavedState::Exited(at) if at.elapsed() < EXIT_GRACE => return,
            SavedState::Exited(_) => {}
        }
        if let Err(error) = self.clear() {
            eprintln!("Program resume record: {error}");
        }
    }
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
struct Owner {
    pid: i32,
    session: i32,
    started: (u64, u64),
}

impl Owner {
    fn find(pid: i32, session: i32) -> Option<Self> {
        if pid <= 0 || session <= 0 || unsafe { libc::getsid(pid) } != session {
            return None;
        }
        Some(Self {
            pid,
            session,
            started: process_start(pid)?,
        })
    }

    fn is_live(self) -> bool {
        Self::find(self.pid, self.session) == Some(self)
    }
}

fn process_start(pid: i32) -> Option<(u64, u64)> {
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read(format!("/proc/{pid}/stat")).ok()?;
        let mut fields =
            str::from_utf8(stat.get(stat.iter().rposition(|byte| *byte == b')')? + 1..)?)
                .ok()?
                .split_ascii_whitespace();
        if matches!(fields.next()?, "Z" | "X") {
            return None;
        }
        // starttime is field 22, after the parenthesized comm and state.
        Some((fields.nth(18)?.parse().ok()?, 0))
    }
    #[cfg(target_os = "macos")]
    {
        let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::uninit();
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
        if unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        } != size
        {
            return None;
        }
        let info = unsafe { info.assume_init() };
        (info.pbi_status != libc::SZOMB).then_some((info.pbi_start_tvsec, info.pbi_start_tvusec))
    }
}

fn authenticated<'a>(report: &'a [u8], token: &str) -> Option<&'a [u8]> {
    let (prefix, reported) = report.split_last_chunk::<64>()?;
    let body = prefix.strip_suffix(b":mac=")?;
    let mismatch = mac(body, token)
        .bytes()
        .zip(reported)
        .fold(0, |diff, (a, b)| diff | (a ^ b));
    (mismatch == 0).then_some(body)
}

fn mac(body: &[u8], token: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(body);
    digest.update(b":");
    digest.update(token);
    format!("{:x}", digest.finalize())
}

fn number<T: str::FromStr>(body: &[u8], key: &[u8]) -> Option<T> {
    let value = body
        .split(|byte| *byte == b':')
        .find_map(|pair| pair.strip_prefix(key))?;
    if !matches!(value.first(), Some(b'1'..=b'9')) || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    str::from_utf8(value).ok()?.parse().ok()
}

enum Report {
    Command {
        argv: Vec<String>,
        cwd: Option<String>,
    },
    Clear,
}

fn parse(body: &[u8]) -> Option<Report> {
    let mut fields = HashMap::new();
    for pair in str::from_utf8(body).ok()?.split(':') {
        let (key, value) = pair.split_once('=')?;
        if key.is_empty()
            || !key.bytes().all(|byte| byte.is_ascii_lowercase())
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.,+/=-".contains(&byte))
            || key == "mac"
            || fields.insert(key, value).is_some()
        {
            return None;
        }
    }
    if fields.get("need").is_some_and(|need| {
        need.split(',').any(|key| {
            !matches!(
                key,
                "pid" | "time" | "mac" | "argv" | "cwd" | "clear" | "need"
            )
        })
    }) {
        return None;
    }
    let cwd = match fields.get("cwd") {
        Some(value) => {
            let decoded = decode(value)?;
            if !Path::new(&decoded).is_absolute() {
                return None;
            }
            Some(decoded)
        }
        None => None,
    };
    match (fields.get("argv"), fields.get("clear")) {
        (None, Some(&"1")) => Some(Report::Clear),
        (Some(value), None) => {
            let argv: Vec<_> = value
                .split(',')
                .take(MAX_ARGS + 1)
                .map(decode)
                .collect::<Option<_>>()?;
            if argv.len() > MAX_ARGS || !valid_program(&argv[0]) {
                return None;
            }
            Some(Report::Command { argv, cwd })
        }
        _ => None,
    }
}

fn decode(value: &str) -> Option<String> {
    let encoding = if value.ends_with('=') {
        STANDARD
    } else {
        STANDARD_NO_PAD
    };
    let decoded = String::from_utf8(encoding.decode(value).ok()?).ok()?;
    (!decoded.chars().any(char::is_control)).then_some(decoded)
}

fn valid_program(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && (!value.contains('/') || Path::new(value).is_absolute())
}

#[cfg(test)]
mod tests {
    use super::Owner;

    #[test]
    fn a_reused_pid_does_not_keep_the_previous_owner_alive() {
        let pid = std::process::id() as i32;
        let session = unsafe { libc::getsid(pid) };
        let mut owner = Owner::find(pid, session).expect("test process");
        assert!(owner.is_live());
        owner.started.0 += 1;
        assert!(!owner.is_live());
    }
}
