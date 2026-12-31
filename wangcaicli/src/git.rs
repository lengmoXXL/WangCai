mod staged;
mod untracked;

use anyhow::{Result, bail};
use gix::{
    ObjectId, bstr::ByteSlice, progress::Discard, remote::Direction, status::Submodule,
    worktree::IndexPersistedOrInMemory,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};
use tokio::sync::OwnedSemaphorePermit;

const REPO_TTL: Duration = Duration::from_secs(3600);

#[derive(Deserialize)]
struct Request {
    paths: Vec<String>,
}

#[derive(Serialize)]
pub struct Status {
    branch: String,
    ahead: usize,
    behind: usize,
    dirty: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Entry {
    Status(Option<Status>),
    Error { error: String },
}

#[derive(Default)]
pub struct Cache {
    repos: HashMap<PathBuf, Repo>,
}

struct Repo {
    repo: gix::Repository,
    workdir: PathBuf,
    staged: Option<Staged>,
    untracked: untracked::UntrackedCache,
    last_used: Instant,
    config_files: Vec<PathBuf>,
    config_stamps: Vec<Option<FileStamp>>,
}

struct Staged {
    head: Option<ObjectId>,
    index: gix::worktree::Index,
    dirty: bool,
}

// ctime and identity catch permission changes and same-mtime replacement in addition to edits.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    modified: SystemTime,
    changed: i64,
    changed_nsec: i64,
    len: u64,
    inode: u64,
    device: u64,
}

pub(super) fn stamp_meta(meta: &std::fs::Metadata) -> Option<FileStamp> {
    Some(FileStamp {
        modified: meta.modified().ok()?,
        changed: meta.ctime(),
        changed_nsec: meta.ctime_nsec(),
        len: meta.len(),
        inode: meta.ino(),
        device: meta.dev(),
    })
}

pub(super) fn stamp(path: &Path) -> Option<FileStamp> {
    stamp_meta(&std::fs::metadata(path).ok()?)
}

fn config_files(repo: &gix::Repository) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for source in [
        gix::config::Source::GitInstallation,
        gix::config::Source::System,
        gix::config::Source::Git,
        gix::config::Source::User,
        gix::config::Source::Local,
        gix::config::Source::Worktree,
    ] {
        // Sources disabled by the repository's permissions or missing on this platform have no path.
        if let Ok(path) = repo.config_path(source) {
            roots.push(path);
        }
    }
    let mut files = roots.clone();
    // HEAD changes when switching branches, which can activate another `includeIf`.
    files.push(repo.git_dir().join("HEAD"));

    let mut seen: HashSet<PathBuf> = roots.iter().cloned().collect();
    let mut pending: Vec<(PathBuf, u8)> = roots.into_iter().map(|path| (path, 0)).collect();
    while let Some((path, depth)) = pending.pop() {
        if depth >= 10 || !path.is_file() {
            continue;
        }
        // Only resolved include paths are collected; parse failures stay covered by the parent stamp.
        let Ok(config) =
            gix::config::File::from_path_no_includes(path.clone(), gix::config::Source::Local)
        else {
            continue;
        };
        for section in config.sections() {
            let name = section.header().name();
            if name != "include" && name != "includeIf" {
                continue;
            }
            for value in section.values("path") {
                let Ok(mut include) = repo.interpolate_path(value) else {
                    continue;
                };
                if include.is_relative() {
                    let Some(parent) = path.parent() else {
                        continue;
                    };
                    include = parent.join(include);
                }
                if seen.insert(include.clone()) {
                    files.push(include.clone());
                    pending.push((include, depth + 1));
                }
            }
        }
    }
    files.sort();
    files.dedup();
    files
}

fn open_options() -> gix::open::Options {
    // Nanosecond timestamps avoid treating freshly checked-out files as racy-clean. Skipping the
    // index checksum avoids hashing the whole index on every read; the index is re-read whenever
    // its metadata changes.
    gix::open::Options::default().config_overrides([
        "gitoxide.core.useNsec=true",
        "index.skipHash=true",
        "index.threads=true",
    ])
}

impl Cache {
    fn expire(&mut self) {
        self.repos
            .retain(|_, repo| repo.last_used.elapsed() <= REPO_TTL);
    }

    fn open(&mut self, path: &Path) -> Result<Option<&mut Repo>> {
        let (found, _) = match gix::discover::upwards(path) {
            Ok(found) => found,
            Err(error) if error.is_not_found() => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let (git_dir, worktree) = found.into_repository_and_work_tree_directories();
        let open_from = worktree.unwrap_or_else(|| git_dir.clone());
        let git_dir = match std::fs::canonicalize(git_dir) {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if !self.repos.contains_key(&git_dir) {
            let repo = gix::open_opts(open_from, open_options())?;
            let Some(workdir) = repo.workdir() else {
                return Ok(None);
            };
            let workdir = std::fs::canonicalize(workdir)?;
            let files = config_files(&repo);
            let stamps = files.iter().map(|path| stamp(path)).collect();
            self.repos.insert(
                git_dir.clone(),
                Repo {
                    repo,
                    workdir,
                    staged: None,
                    untracked: untracked::UntrackedCache::default(),
                    last_used: Instant::now(),
                    config_files: files,
                    config_stamps: stamps,
                },
            );
        }

        let bare = {
            let repo = self.repos.get_mut(&git_dir).expect("just inserted");
            repo.last_used = Instant::now();
            let stamps: Vec<Option<FileStamp>> =
                repo.config_files.iter().map(|path| stamp(path)).collect();
            if stamps != repo.config_stamps {
                repo.repo.reload()?;
                match repo.repo.workdir().map(Path::to_owned) {
                    Some(workdir) => {
                        repo.workdir = std::fs::canonicalize(workdir)?;
                        repo.staged = None;
                        repo.untracked.clear();
                        repo.config_files = config_files(&repo.repo);
                        repo.config_stamps =
                            repo.config_files.iter().map(|path| stamp(path)).collect();
                        false
                    }
                    None => true,
                }
            } else {
                false
            }
        };
        if bare {
            self.repos.remove(&git_dir);
            return Ok(None);
        }
        Ok(self.repos.get_mut(&git_dir))
    }
}

/// Takes one batch of workspace directories so a caller can poll every workspace on a machine in one request.
/// The permit is held inside the blocking scan so it stays held even if the requesting connection goes away.
pub async fn status(
    request: &Value,
    permit: OwnedSemaphorePermit,
    cache: Arc<Mutex<Cache>>,
) -> Result<Value> {
    let Request { paths } = serde_json::from_value(request.clone())?;
    if paths.iter().any(|path| !Path::new(path).is_absolute()) {
        bail!("Git paths must be absolute");
    }
    let statuses = tokio::task::spawn_blocking(move || -> Vec<Entry> {
        let _permit = permit;
        let mut cache = crate::lock(&cache);
        cache.expire();
        paths
            .iter()
            .map(|path| match status_of(&mut cache, path) {
                Ok(status) => Entry::Status(status),
                Err(error) => Entry::Error {
                    error: error.to_string(),
                },
            })
            .collect()
    })
    .await?;
    Ok(json!(statuses))
}

fn status_of(cache: &mut Cache, path: &str) -> Result<Option<Status>> {
    let Some(entry) = cache.open(Path::new(path))? else {
        return Ok(None);
    };
    let (branch, head, ahead, behind) = {
        let head = entry.repo.head()?;
        let branch = match head.referent_name() {
            Some(name) => name.shorten().to_str_lossy().into_owned(),
            None => "(detached)".to_owned(),
        };
        let head_id = head.id().map(|id| id.detach());
        let (ahead, behind) = match (head_id, head.referent_name()) {
            (Some(head), Some(name)) => ahead_behind(&entry.repo, head, name)?,
            _ => (0, 0),
        };
        (branch, head_id, ahead, behind)
    };
    let dirty = dirty(entry, head)?;
    Ok(Some(Status {
        branch,
        ahead,
        behind,
        dirty,
    }))
}

fn ahead_behind(
    repo: &gix::Repository,
    head: ObjectId,
    name: &gix::refs::FullNameRef,
) -> Result<(usize, usize)> {
    let Some(tracking) = repo.branch_remote_tracking_ref_name(name, Direction::Fetch) else {
        return Ok((0, 0));
    };
    let Some(upstream) = repo.try_find_reference(tracking?.as_ref())? else {
        return Ok((0, 0));
    };
    let Some(upstream_id) = upstream.try_id().map(|id| id.detach()) else {
        return Ok((0, 0));
    };
    if head == upstream_id {
        return Ok((0, 0));
    }
    let counts = repo.ahead_behind_counts(head, upstream_id)?;
    Ok((counts.ahead, counts.behind))
}

fn dirty(entry: &mut Repo, head: Option<ObjectId>) -> Result<bool> {
    let index = entry.repo.index_or_empty()?;
    if staged_dirty(&entry.repo, &mut entry.staged, head, &index)? {
        return Ok(true);
    }
    let now = SystemTime::now();
    match entry
        .untracked
        .plan(&entry.repo, &entry.workdir, &index, now)
    {
        untracked::Plan::Reuse(true) => return Ok(true),
        untracked::Plan::Reuse(false) => return tracked_dirty(&entry.repo, &index),
        untracked::Plan::Walk => {}
    }
    let repo = &entry.repo;
    let workdir = &entry.workdir;
    let untracked = &mut entry.untracked;
    let untracked_repo = repo.clone();
    let untracked_index = index.clone();
    let (tracked, untracked) = std::thread::scope(|scope| {
        let untracked = scope.spawn(move || {
            untracked::scan(&untracked_repo, untracked, workdir, &untracked_index, now)
        });
        let tracked = tracked_dirty(repo, &index);
        let untracked = untracked
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (tracked, untracked)
    });
    let tracked = tracked?;
    let untracked = untracked?;
    Ok(tracked || untracked)
}

fn staged_dirty(
    repo: &gix::Repository,
    cache: &mut Option<Staged>,
    head: Option<ObjectId>,
    index: &gix::worktree::Index,
) -> Result<bool> {
    if let Some(cached) = cache.as_ref()
        && cached.head == head
        && Arc::ptr_eq(&cached.index, index)
    {
        return Ok(cached.dirty);
    }
    let dirty = staged::dirty(repo, head, index)?;
    *cache = Some(Staged {
        head,
        index: index.clone(),
        dirty,
    });
    Ok(dirty)
}

fn tracked_dirty(repo: &gix::Repository, index: &gix::worktree::Index) -> Result<bool> {
    let mut changes = repo
        .status(Discard)?
        .index(IndexPersistedOrInMemory::Persisted(index.clone()))
        .index_worktree_rewrites(None)
        .index_worktree_submodules(Submodule::AsConfigured { check_dirty: true })
        .index_worktree_options_mut(|options| {
            options.dirwalk_options = None;
            options.sorting = None;
            if let Some(threads) = preferred_scan_threads() {
                options.thread_limit = Some(threads);
            }
        })
        .into_index_worktree_iter(Vec::new())?;
    match changes.next() {
        Some(item) => {
            item?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// On Apple silicon, scanning on the performance cores is faster than using every core.
fn preferred_scan_threads() -> Option<usize> {
    #[cfg(target_os = "macos")]
    {
        use std::sync::OnceLock;

        static CORES: OnceLock<Option<usize>> = OnceLock::new();
        *CORES.get_or_init(|| {
            let mut cores: libc::c_int = 0;
            let mut size = std::mem::size_of_val(&cores);
            let ok = unsafe {
                libc::sysctlbyname(
                    c"hw.perflevel0.physicalcpu".as_ptr(),
                    (&mut cores as *mut libc::c_int).cast(),
                    &mut size,
                    std::ptr::null_mut(),
                    0,
                )
            } == 0;
            (ok && cores > 0).then_some(cores as usize)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Cache, Status, status_of};
    use std::{fs, path::Path, process::Command};
    use uuid::Uuid;

    fn git(cwd: &Path, args: &[&str]) {
        let output = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .current_dir(cwd)
            .output()
            .expect("start git");
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn fixture(prefix: &str) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("wangcai-git-{prefix}-{}", Uuid::new_v4()));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn requirement(status: Status) -> (String, usize, usize, bool) {
        (status.branch, status.ahead, status.behind, status.dirty)
    }

    #[test]
    fn reads_branch_ahead_behind_and_dirty_state() {
        let root = fixture("status");
        let origin = root.join("origin.git");
        let repo = root.join("repo");
        let other = root.join("other");
        git(&root, &["init", "-q", "--bare", origin.to_str().unwrap()]);
        git(&root, &["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        fs::write(repo.join(".gitignore"), "ignored\n").unwrap();
        fs::write(repo.join("a.txt"), "a").unwrap();
        git(&repo, &["add", ".gitignore", "a.txt"]);
        git(&repo, &["commit", "-qm", "one"]);
        git(&repo, &["push", "-q", "-u", "origin", "main"]);
        fs::write(repo.join("b.txt"), "b").unwrap();
        git(&repo, &["add", "b.txt"]);
        git(&repo, &["commit", "-qm", "two"]);
        git(
            &root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                other.to_str().unwrap(),
            ],
        );
        fs::write(other.join("c.txt"), "c").unwrap();
        git(&other, &["add", "c.txt"]);
        git(&other, &["commit", "-qm", "three"]);
        git(&other, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);

        let mut cache = Cache::default();
        let status = |cache: &mut Cache| status_of(cache, repo.to_str().unwrap()).unwrap().unwrap();
        let clean = status(&mut cache);
        assert_eq!(requirement(clean), ("main".into(), 1, 1, false));

        fs::write(repo.join("ignored"), "ignored").unwrap();
        assert!(!status(&mut cache).dirty);
        fs::write(repo.join("untracked"), "new").unwrap();
        assert!(status(&mut cache).dirty);
        fs::remove_file(repo.join("untracked")).unwrap();
        fs::write(repo.join("a.txt"), "changed").unwrap();
        assert!(status(&mut cache).dirty);
        fs::remove_file(repo.join("ignored")).unwrap();
        fs::write(repo.join("a.txt"), "a").unwrap();
        assert!(!status(&mut cache).dirty);
        fs::write(repo.join("staged"), "staged").unwrap();
        git(&repo, &["add", "staged"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "-q"]);
        fs::remove_file(repo.join("staged")).unwrap();
        assert!(!status(&mut cache).dirty);

        git(&repo, &["checkout", "-q", "--detach"]);
        assert_eq!(
            requirement(status(&mut cache)),
            ("(detached)".into(), 0, 0, false)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directories_outside_a_repository_have_no_status() {
        let root = fixture("outside");
        let mut cache = Cache::default();
        assert!(
            status_of(&mut cache, root.to_str().unwrap())
                .unwrap()
                .is_none()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn empty_repository_reports_untracked_and_staged_files() {
        let root = fixture("empty");
        let repo = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        let mut cache = Cache::default();
        let status = |cache: &mut Cache| status_of(cache, repo.to_str().unwrap()).unwrap().unwrap();
        assert_eq!(
            requirement(status(&mut cache)),
            ("main".into(), 0, 0, false)
        );
        fs::write(repo.join("a.txt"), "a").unwrap();
        assert!(status(&mut cache).dirty);
        git(&repo, &["add", "a.txt"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["commit", "-qm", "one"]);
        assert_eq!(
            requirement(status(&mut cache)),
            ("main".into(), 0, 0, false)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn staged_changes_match_the_head_tree_for_each_entry_kind() {
        let root = fixture("staged");
        let repo = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        fs::create_dir(repo.join("dir")).unwrap();
        fs::write(repo.join("a.txt"), "a").unwrap();
        fs::write(repo.join("dir/b.txt"), "b").unwrap();
        fs::write(repo.join("script.sh"), "#!/bin/sh\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "one"]);

        let mut cache = Cache::default();
        let status = |cache: &mut Cache| status_of(cache, repo.to_str().unwrap()).unwrap().unwrap();
        assert!(!status(&mut cache).dirty);

        fs::write(repo.join("a.txt"), "changed").unwrap();
        git(&repo, &["add", "a.txt"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "--hard", "-q", "HEAD"]);
        assert!(!status(&mut cache).dirty);

        git(&repo, &["rm", "-q", "dir/b.txt"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "--hard", "-q", "HEAD"]);
        assert!(!status(&mut cache).dirty);

        fs::write(repo.join("dir/new.txt"), "new").unwrap();
        git(&repo, &["add", "dir/new.txt"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "--hard", "-q", "HEAD"]);
        assert!(!status(&mut cache).dirty);

        git(&repo, &["update-index", "--chmod=+x", "script.sh"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "--hard", "-q", "HEAD"]);
        assert!(!status(&mut cache).dirty);

        git(&repo, &["mv", "a.txt", "renamed.txt"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "--hard", "-q", "HEAD"]);
        assert!(!status(&mut cache).dirty);

        fs::write(repo.join("new.txt"), "new").unwrap();
        git(&repo, &["add", "-N", "new.txt"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "--hard", "-q", "HEAD"]);
        if repo.join("new.txt").exists() {
            fs::remove_file(repo.join("new.txt")).unwrap();
        }
        assert!(!status(&mut cache).dirty);

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn included_config_changes_reload_the_repository() {
        let root = fixture("config");
        let repo = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        fs::write(repo.join("a.txt"), "a").unwrap();
        git(&repo, &["add", "a.txt"]);
        git(&repo, &["commit", "-qm", "one"]);

        let mut cache = Cache::default();
        let status = |cache: &mut Cache| status_of(cache, repo.to_str().unwrap()).unwrap().unwrap();
        assert!(!status(&mut cache).dirty);
        fs::write(repo.join("scratch.tmp"), "scratch").unwrap();
        assert!(status(&mut cache).dirty);

        let excludes = root.join("excludes");
        fs::write(&excludes, "*.tmp\n").unwrap();
        let included = root.join("included.cfg");
        git(
            &repo,
            &["config", "include.path", included.to_str().unwrap()],
        );
        assert!(status(&mut cache).dirty);

        fs::write(
            &included,
            format!("[core]\n\texcludesFile = {}\n", excludes.display()),
        )
        .unwrap();
        assert!(!status(&mut cache).dirty);

        fs::write(&included, "# removed\n").unwrap();
        assert!(status(&mut cache).dirty);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn sparse_index_reports_head_and_worktree_changes() {
        let root = fixture("sparse");
        let repo = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        fs::create_dir(repo.join("keep")).unwrap();
        fs::create_dir(repo.join("skip")).unwrap();
        fs::write(repo.join("keep/a.txt"), "a").unwrap();
        fs::write(repo.join("skip/b.txt"), "b").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "one"]);
        git(&repo, &["config", "index.sparse", "true"]);
        git(&repo, &["sparse-checkout", "init", "--cone"]);
        git(&repo, &["sparse-checkout", "set", "keep"]);

        let mut cache = Cache::default();
        let status = |cache: &mut Cache| status_of(cache, repo.to_str().unwrap()).unwrap().unwrap();
        assert!(!status(&mut cache).dirty);

        fs::write(repo.join("keep/a.txt"), "changed").unwrap();
        assert!(status(&mut cache).dirty);
        git(&repo, &["add", "keep/a.txt"]);
        assert!(status(&mut cache).dirty);
        git(&repo, &["reset", "--hard", "-q", "HEAD"]);
        assert!(!status(&mut cache).dirty);

        fs::create_dir_all(repo.join("skip")).unwrap();
        fs::write(repo.join("skip/new.txt"), "new").unwrap();
        assert!(status(&mut cache).dirty);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn nested_sparse_directory_matches_its_head_tree() {
        let root = fixture("nested-sparse");
        let repo = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        fs::create_dir_all(repo.join("top/keep")).unwrap();
        fs::create_dir_all(repo.join("top/skip")).unwrap();
        fs::write(repo.join("top/keep/a.txt"), "a").unwrap();
        fs::write(repo.join("top/skip/b.txt"), "b").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "one"]);
        git(&repo, &["config", "index.sparse", "true"]);
        git(&repo, &["sparse-checkout", "init", "--cone"]);
        git(&repo, &["sparse-checkout", "set", "top/keep"]);
        git(&repo, &["rm", "-r", "-q", "--cached", "top/keep"]);
        git(&repo, &["commit", "-qm", "two"]);
        fs::remove_dir_all(repo.join("top/keep")).unwrap();

        let mut cache = Cache::default();
        let status = status_of(&mut cache, repo.to_str().unwrap())
            .unwrap()
            .unwrap();
        assert!(!status.dirty);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn untracked_cache_rechecks_ignore_and_directory_changes() {
        let root = fixture("untracked");
        let repo = root.join("repo");
        git(&root, &["init", "-q", "-b", "main", repo.to_str().unwrap()]);
        fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        fs::create_dir(repo.join("src")).unwrap();
        fs::write(repo.join("src/main.txt"), "a").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "one"]);

        let mut cache = Cache::default();
        let status = |cache: &mut Cache| status_of(cache, repo.to_str().unwrap()).unwrap().unwrap();
        assert!(!status(&mut cache).dirty);

        fs::write(repo.join("ignored.log"), "ignored").unwrap();
        assert!(!status(&mut cache).dirty);
        fs::write(repo.join("src/new.txt"), "new").unwrap();
        assert!(status(&mut cache).dirty);
        fs::remove_file(repo.join("src/new.txt")).unwrap();
        assert!(!status(&mut cache).dirty);

        fs::write(repo.join("notes.log"), "notes").unwrap();
        assert!(!status(&mut cache).dirty);
        fs::write(repo.join(".gitignore"), "").unwrap();
        assert!(status(&mut cache).dirty);
        fs::write(repo.join(".gitignore"), "*.log\n").unwrap();
        assert!(!status(&mut cache).dirty);

        fs::write(repo.join("local.tmp"), "local").unwrap();
        assert!(status(&mut cache).dirty);
        fs::write(repo.join(".git/info/exclude"), "local.tmp\n").unwrap();
        assert!(!status(&mut cache).dirty);
        fs::remove_file(repo.join("local.tmp")).unwrap();

        fs::write(repo.join("scratch.tmp"), "scratch").unwrap();
        assert!(status(&mut cache).dirty);
        let excludes = root.join("excludes");
        fs::write(&excludes, "*.tmp\n").unwrap();
        git(
            &repo,
            &["config", "core.excludesFile", excludes.to_str().unwrap()],
        );
        assert!(!status(&mut cache).dirty);
        fs::remove_file(repo.join("scratch.tmp")).unwrap();

        fs::create_dir(repo.join("nested")).unwrap();
        git(
            &repo,
            &["init", "-q", repo.join("nested").to_str().unwrap()],
        );
        fs::write(repo.join("nested/file.txt"), "nested").unwrap();
        assert!(status(&mut cache).dirty);
        fs::remove_dir_all(repo.join("nested")).unwrap();
        assert!(!status(&mut cache).dirty);

        fs::remove_dir_all(root).unwrap();
    }
}
