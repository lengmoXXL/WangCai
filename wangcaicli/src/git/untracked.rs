//! Reuses the last untracked-file check while no directory, index entry or ignore rule it depends on changed.

use super::{FileStamp, stamp, stamp_meta};
use anyhow::Result;
use gix::{
    bstr::{BString, ByteSlice},
    index::entry::Mode,
};
use std::{
    ffi::OsString,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::{Duration, SystemTime},
};

const RACY_WINDOW: Duration = if cfg!(debug_assertions) {
    Duration::from_millis(300)
} else {
    Duration::from_secs(2)
};

type Stamp = Option<FileStamp>;

fn dir_stamp(path: &Path) -> Option<FileStamp> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() {
        return None;
    }
    stamp_meta(&meta)
}

fn is_racy(stamp: Option<FileStamp>, now: SystemTime) -> bool {
    stamp.is_none_or(|stamp| stamp.modified + RACY_WINDOW > now)
}

struct Dir {
    name: OsString,
    stamp: Option<FileStamp>,
    racy: bool,
    stale: bool,
    fresh: bool,
    gitignore: Stamp,
    subdirs: Vec<Dir>,
}

impl Dir {
    fn new(name: OsString, path: &Path, now: SystemTime) -> Self {
        let stamp = dir_stamp(path);
        Self {
            name,
            stamp,
            racy: is_racy(stamp, now),
            stale: true,
            fresh: true,
            gitignore: None,
            subdirs: Vec::new(),
        }
    }

    /// Returns `None` when a `.gitignore` changed and every directory below it must be listed again.
    fn check(&mut self, path: &mut PathBuf, now: SystemTime) -> Option<bool> {
        let current = dir_stamp(path);
        let mut changed = self.stale || self.racy || current != self.stamp;
        if changed {
            self.stale = true;
            self.stamp = current;
            self.racy = is_racy(current, now);
        }
        if self.gitignore.is_some() && stamp(&path.join(".gitignore")) != self.gitignore {
            return None;
        }
        for dir in &mut self.subdirs {
            path.push(&dir.name);
            let child_changed = dir.check(path, now);
            path.pop();
            changed |= child_changed?;
        }
        Some(changed)
    }

    /// Lists stale directories again. Returns false if ignore rules changed in a way that invalidates the whole tree.
    fn refresh(
        &mut self,
        path: &mut PathBuf,
        rela: &mut BString,
        excludes: &mut gix::AttributeStack<'_>,
        now: SystemTime,
    ) -> bool {
        if self.stale {
            let is_root = rela.is_empty();
            let mut names: Vec<OsString> = Vec::new();
            let mut has_gitignore = false;
            let mut has_dot_git = false;
            // Unreadable directories are treated as empty, matching what the directory walk reports.
            for entry in std::fs::read_dir(&*path).into_iter().flatten().flatten() {
                let name = entry.file_name();
                if name == ".git" {
                    has_dot_git = true;
                } else if name == ".gitignore" {
                    has_gitignore = true;
                } else if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    names.push(name);
                }
            }

            let gitignore = if has_gitignore {
                stamp(&path.join(".gitignore"))
            } else {
                None
            };
            if gitignore != self.gitignore && !self.fresh {
                return false;
            }
            self.gitignore = gitignore;

            // A repository inside the worktree is not traversed: adding or removing its contents
            // does not change which files the parent repository sees as untracked.
            if has_dot_git && !is_root {
                names.clear();
            }
            self.subdirs.retain(|dir| names.contains(&dir.name));
            for name in names {
                if self.subdirs.iter().any(|dir| dir.name == name) {
                    continue;
                }
                let len = rela.len();
                rela.extend_from_slice(name.as_bytes());
                let excluded = excludes
                    .at_entry(rela.as_bstr(), Some(Mode::DIR))
                    .is_ok_and(|platform| platform.is_excluded());
                rela.truncate(len);
                if !excluded {
                    path.push(&name);
                    self.subdirs.push(Dir::new(name, path, now));
                    path.pop();
                }
            }
            self.stale = false;
            self.fresh = false;
        }

        for dir in &mut self.subdirs {
            let len = rela.len();
            rela.extend_from_slice(dir.name.as_bytes());
            rela.push(b'/');
            path.push(&dir.name);
            let ok = dir.refresh(path, rela, excludes, now);
            path.pop();
            rela.truncate(len);
            if !ok {
                return false;
            }
        }
        true
    }
}

struct Counted {
    index: gix::worktree::Index,
    has_untracked: bool,
}

pub(super) enum Plan {
    Reuse(bool),
    Walk,
}

#[derive(Default)]
pub(super) struct UntrackedCache {
    root: Option<Dir>,
    globals: Vec<(PathBuf, Stamp)>,
    counted: Option<Counted>,
}

fn global_ignores(repo: &gix::Repository) -> Vec<PathBuf> {
    let mut files = vec![repo.common_dir().join("info/exclude")];
    // An unresolvable configured path falls back to the default, like gix's exclude stack does.
    let configured = repo
        .config_snapshot()
        .trusted_path("core.excludesFile")
        .ok()
        .flatten();
    let default = || {
        let xdg = std::env::var_os("XDG_CONFIG_HOME").filter(|path| !path.is_empty());
        let home = std::env::var_os("HOME").filter(|path| !path.is_empty());
        xdg.map(PathBuf::from)
            .or_else(|| home.map(|home| PathBuf::from(home).join(".config")))
            .map(|config| config.join("git/ignore"))
    };
    files.extend(configured.or_else(default));
    files
}

impl UntrackedCache {
    pub(super) fn plan(
        &mut self,
        repo: &gix::Repository,
        workdir: &Path,
        index: &gix::worktree::Index,
        now: SystemTime,
    ) -> Plan {
        let globals: Vec<(PathBuf, Stamp)> = global_ignores(repo)
            .into_iter()
            .map(|path| {
                let stamp = stamp(&path);
                (path, stamp)
            })
            .collect();
        if globals != self.globals {
            self.globals = globals;
            self.root = None;
            self.counted = None;
        }

        let changed = match &mut self.root {
            Some(root) => root.check(&mut workdir.to_owned(), now),
            None => None,
        };
        let Some(changed) = changed else {
            self.root = Some(Dir::new(OsString::new(), workdir, now));
            self.counted = None;
            return Plan::Walk;
        };
        let Some(counted) = self
            .counted
            .as_ref()
            .filter(|counted| Arc::ptr_eq(&counted.index, index))
        else {
            self.root = Some(Dir::new(OsString::new(), workdir, now));
            self.counted = None;
            return Plan::Walk;
        };
        if changed {
            Plan::Walk
        } else {
            Plan::Reuse(counted.has_untracked)
        }
    }

    fn refresh(
        &mut self,
        repo: &gix::Repository,
        workdir: &Path,
        index: &gix::worktree::Index,
        now: SystemTime,
    ) {
        let Some(root) = &mut self.root else {
            return;
        };
        let result = (|| -> Result<bool> {
            let mut excludes = repo.excludes(
                index,
                None,
                gix::worktree::stack::state::ignore::Source::WorktreeThenIdMappingIfNotSkipped,
            )?;
            Ok(root.refresh(
                &mut workdir.to_owned(),
                &mut BString::default(),
                &mut excludes,
                now,
            ))
        })();
        if !matches!(result, Ok(true)) {
            // The walk still produced the answer for this request. Losing the directory tree only
            // means the next request lists the worktree again.
            self.root = None;
            self.counted = None;
        }
    }

    fn store(&mut self, index: &gix::worktree::Index, has_untracked: bool) {
        self.counted = self.root.as_ref().map(|_| Counted {
            index: index.clone(),
            has_untracked,
        });
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

struct FindUntracked {
    found: bool,
}

impl gix::dir::walk::Delegate for FindUntracked {
    fn emit(
        &mut self,
        entry: gix::dir::EntryRef<'_>,
        _collapsed_directory_status: Option<gix::dir::entry::Status>,
    ) -> gix::dir::walk::Action {
        if matches!(entry.status, gix::dir::entry::Status::Untracked)
            && entry.disk_kind != Some(gix::dir::entry::Kind::Untrackable)
        {
            self.found = true;
            return std::ops::ControlFlow::Break(());
        }
        std::ops::ControlFlow::Continue(())
    }
}

fn walk(repo: &gix::Repository, index: &gix::worktree::Index) -> Result<bool> {
    let options = repo
        .dirwalk_options()?
        .emit_untracked(gix::dir::walk::EmissionMode::CollapseDirectory);
    let mut delegate = FindUntracked { found: false };
    let never = AtomicBool::new(false);
    repo.dirwalk(
        index,
        None::<&gix::bstr::BStr>,
        &never,
        options,
        &mut delegate,
    )?;
    Ok(delegate.found)
}

pub(super) fn scan(
    repo: &gix::Repository,
    cache: &mut UntrackedCache,
    workdir: &Path,
    index: &gix::worktree::Index,
    now: SystemTime,
) -> Result<bool> {
    let cache_repo = repo.clone();
    let cache_ref = &mut *cache;
    let result = std::thread::scope(|scope| {
        let refresher = scope.spawn(move || cache_ref.refresh(&cache_repo, workdir, index, now));
        let found = walk(repo, index);
        refresher
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        found
    });
    let has_untracked = match result {
        Ok(found) => found,
        Err(error) => {
            cache.clear();
            return Err(error);
        }
    };
    cache.store(index, has_untracked);
    Ok(has_untracked)
}
