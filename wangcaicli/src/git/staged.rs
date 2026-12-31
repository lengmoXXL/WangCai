//! Finds staged changes by comparing the HEAD tree with the index.
//!
//! The index usually carries a cache tree whose nodes hold the tree hash of every directory. A
//! clean directory can be skipped by comparing that hash with HEAD; only directories changed by
//! `git add`, commit or checkout need their entries and tree objects inspected.

use anyhow::Result;
use gix::{
    ObjectId,
    index::{
        entry::{Flags, Mode, Stage},
        extension::Tree as CacheTree,
    },
    objs::tree::EntryKind,
};
use std::collections::{HashMap, HashSet};

pub(super) fn dirty(
    repo: &gix::Repository,
    head: Option<ObjectId>,
    index: &gix::index::State,
) -> Result<bool> {
    if index
        .entries()
        .iter()
        .any(|entry| entry.stage() != Stage::Unconflicted)
    {
        return Ok(true);
    }
    let Some(head) = head else {
        return Ok(index
            .entries()
            .iter()
            .any(|entry| !entry.flags.contains(Flags::INTENT_TO_ADD)));
    };
    let tree = repo.find_commit(head)?.tree_id()?.detach();
    let fast = Diff { repo, index }.dir(tree, index.tree(), index.entries(), 0)?;
    #[cfg(test)]
    if !index.is_sparse() {
        let expected = slow(repo, tree, index)?;
        assert_eq!(fast, expected, "fast staged diff disagrees with gix");
    }
    Ok(fast)
}

#[cfg(test)]
fn slow(repo: &gix::Repository, tree: ObjectId, index: &gix::index::State) -> Result<bool> {
    use gix::status::tree_index::TrackRenames;

    let mut changed = false;
    repo.tree_index_status(&tree, index, None, TrackRenames::Disabled, |_, _, _| {
        changed = true;
        Ok(std::ops::ControlFlow::Break(()))
    })?;
    Ok(changed)
}

struct Diff<'a> {
    repo: &'a gix::Repository,
    index: &'a gix::index::State,
}

struct TreeItem {
    kind: EntryKind,
    id: ObjectId,
}

fn index_mode(kind: EntryKind) -> Option<Mode> {
    match kind {
        EntryKind::Blob => Some(Mode::FILE),
        EntryKind::BlobExecutable => Some(Mode::FILE_EXECUTABLE),
        EntryKind::Link => Some(Mode::SYMLINK),
        EntryKind::Commit => Some(Mode::COMMIT),
        EntryKind::Tree => None,
    }
}

impl Diff<'_> {
    fn read_tree(&self, id: ObjectId) -> Result<Vec<(Vec<u8>, TreeItem)>> {
        let tree = self.repo.find_tree(id)?;
        let mut entries = Vec::new();
        for entry in tree.iter() {
            let entry = entry?;
            entries.push((
                entry.filename().to_vec(),
                TreeItem {
                    kind: entry.mode().kind(),
                    id: entry.object_id(),
                },
            ));
        }
        Ok(entries)
    }

    fn dir(
        &self,
        tree_id: ObjectId,
        cache: Option<&CacheTree>,
        entries: &[gix::index::Entry],
        prefix: usize,
    ) -> Result<bool> {
        if cache.is_some_and(|node| node.num_entries.is_some() && node.id == tree_id) {
            return Ok(false);
        }
        let tree = self.read_tree(tree_id)?;
        let by_name: HashMap<&[u8], &TreeItem> = tree
            .iter()
            .map(|(name, item)| (name.as_slice(), item))
            .collect();
        let cache_children: HashMap<&[u8], &CacheTree> = cache
            .map(|node| {
                node.children
                    .iter()
                    .map(|child| (child.name.as_slice(), child))
                    .collect()
            })
            .unwrap_or_default();
        let mut seen: HashSet<&[u8]> = HashSet::new();
        let index = self.index;
        let rest = |entry: &gix::index::Entry| -> &[u8] { &entry.path(index)[prefix..] };

        let mut cursor = 0;
        while cursor < entries.len() {
            let path = rest(&entries[cursor]);
            match path.iter().position(|byte| *byte == b'/') {
                Some(slash) => {
                    let name = &path[..slash];
                    let count = entries[cursor..]
                        .iter()
                        .take_while(|entry| {
                            let other = rest(entry);
                            other.len() > slash && other[slash] == b'/' && &other[..slash] == name
                        })
                        .count();
                    let group = &entries[cursor..cursor + count];
                    cursor += count;
                    if group.len() == 1 && group[0].mode.is_sparse() && path.len() == slash + 1 {
                        match by_name.get(name) {
                            Some(item) if item.kind == EntryKind::Tree => {
                                seen.insert(name);
                                if item.id != group[0].id {
                                    return Ok(true);
                                }
                            }
                            _ => return Ok(true),
                        }
                        continue;
                    }
                    match by_name.get(name) {
                        Some(item) if item.kind == EntryKind::Tree => {
                            seen.insert(name);
                            if self.dir(
                                item.id,
                                cache_children.get(name).copied(),
                                group,
                                prefix + slash + 1,
                            )? {
                                return Ok(true);
                            }
                        }
                        _ => {
                            if group
                                .iter()
                                .any(|entry| !entry.flags.contains(Flags::INTENT_TO_ADD))
                            {
                                return Ok(true);
                            }
                        }
                    }
                }
                None => {
                    let name = path;
                    let count = entries[cursor..]
                        .iter()
                        .take_while(|entry| rest(entry) == name)
                        .count();
                    let group = &entries[cursor..cursor + count];
                    cursor += count;
                    if group
                        .iter()
                        .any(|entry| entry.stage() != Stage::Unconflicted)
                    {
                        return Ok(true);
                    }
                    let entry = &group[0];
                    if entry.mode.is_sparse() {
                        match by_name.get(name) {
                            Some(item) if item.kind == EntryKind::Tree => {
                                seen.insert(name);
                                if item.id != entry.id {
                                    return Ok(true);
                                }
                            }
                            _ => return Ok(true),
                        }
                        continue;
                    }
                    if entry.flags.contains(Flags::INTENT_TO_ADD) {
                        continue;
                    }
                    match by_name.get(name) {
                        Some(item) if item.kind != EntryKind::Tree => {
                            seen.insert(name);
                            if item.id != entry.id || index_mode(item.kind) != Some(entry.mode) {
                                return Ok(true);
                            }
                        }
                        _ => return Ok(true),
                    }
                }
            }
        }
        for (name, _) in &tree {
            if !seen.contains(name.as_slice()) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
