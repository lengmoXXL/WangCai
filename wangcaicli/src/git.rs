use anyhow::{Result, bail};
use gix::{
    ObjectId, bstr::ByteSlice, progress::Discard, remote::Direction, status::Submodule,
    status::UntrackedFiles,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use tokio::sync::OwnedSemaphorePermit;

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

/// Takes one batch of workspace directories so a caller can poll every workspace on a machine in one request.
/// The permit is held inside the blocking scan so it stays held even if the requesting connection goes away.
pub async fn status(request: &Value, permit: OwnedSemaphorePermit) -> Result<Value> {
    let Request { paths } = serde_json::from_value(request.clone())?;
    if paths.iter().any(|path| !Path::new(path).is_absolute()) {
        bail!("Git paths must be absolute");
    }
    let statuses = tokio::task::spawn_blocking(move || -> Vec<Entry> {
        let _permit = permit;
        paths
            .iter()
            .map(|path| match status_of(path) {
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

fn status_of(path: &str) -> Result<Option<Status>> {
    let repo = match gix::discover(path) {
        Ok(repo) => repo,
        Err(error) if error.is_not_found() => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    if repo.workdir().is_none() {
        return Ok(None);
    }
    let branch = match repo.head_name()? {
        Some(name) => name.shorten().to_str_lossy().into_owned(),
        None => "(detached)".to_owned(),
    };
    let (ahead, behind) = ahead_behind(&repo)?;
    let mut changes = repo
        .status(Discard)?
        .untracked_files(UntrackedFiles::Collapsed)
        .index_worktree_submodules(Submodule::AsConfigured { check_dirty: true })
        .into_iter(Vec::new())?;
    let dirty = match changes.next() {
        Some(item) => {
            item?;
            true
        }
        None => false,
    };
    Ok(Some(Status {
        branch,
        ahead,
        behind,
        dirty,
    }))
}

fn ahead_behind(repo: &gix::Repository) -> Result<(usize, usize)> {
    let head = match repo.head_id() {
        Ok(id) => id.detach(),
        Err(error) if error.is_not_found() => return Ok((0, 0)),
        Err(error) => return Err(error.into()),
    };
    let Some(head_ref) = repo.head_ref()? else {
        return Ok((0, 0));
    };
    let Some(tracking) = head_ref.remote_tracking_ref_name(Direction::Fetch) else {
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
    Ok((
        count(repo, head, upstream_id)?,
        count(repo, upstream_id, head)?,
    ))
}

fn count(repo: &gix::Repository, tip: ObjectId, hidden: ObjectId) -> Result<usize, gix::Error> {
    let mut count = 0;
    for info in repo.rev_walk([tip]).with_hidden([hidden]).all()? {
        info?;
        count += 1;
    }
    Ok(count)
}

#[cfg(test)]
mod tests {
    use super::{Status, status_of};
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

        let clean = status_of(repo.to_str().unwrap()).unwrap().unwrap();
        assert_eq!(requirement(clean), ("main".into(), 1, 1, false));

        fs::write(repo.join("ignored"), "ignored").unwrap();
        assert!(!status_of(repo.to_str().unwrap()).unwrap().unwrap().dirty);
        fs::write(repo.join("untracked"), "new").unwrap();
        assert!(status_of(repo.to_str().unwrap()).unwrap().unwrap().dirty);
        fs::remove_file(repo.join("untracked")).unwrap();
        fs::write(repo.join("a.txt"), "changed").unwrap();
        assert!(status_of(repo.to_str().unwrap()).unwrap().unwrap().dirty);
        fs::remove_file(repo.join("ignored")).unwrap();
        fs::write(repo.join("a.txt"), "a").unwrap();
        assert!(!status_of(repo.to_str().unwrap()).unwrap().unwrap().dirty);
        fs::write(repo.join("staged"), "staged").unwrap();
        git(&repo, &["add", "staged"]);
        assert!(status_of(repo.to_str().unwrap()).unwrap().unwrap().dirty);
        git(&repo, &["reset", "-q"]);
        fs::remove_file(repo.join("staged")).unwrap();
        assert!(!status_of(repo.to_str().unwrap()).unwrap().unwrap().dirty);

        git(&repo, &["checkout", "-q", "--detach"]);
        assert_eq!(
            requirement(status_of(repo.to_str().unwrap()).unwrap().unwrap()),
            ("(detached)".into(), 0, 0, false)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn directories_outside_a_repository_have_no_status() {
        let root = fixture("outside");
        assert!(status_of(root.to_str().unwrap()).unwrap().is_none());
        fs::remove_dir_all(root).unwrap();
    }
}
