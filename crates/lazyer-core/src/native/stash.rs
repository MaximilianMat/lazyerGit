//! The stash: `git stash push -m`, `apply`, `pop` and `drop`.
//!
//! A stash entry is two commits on top of HEAD: one with the tree of the
//! index, and one with the tracked files as they are in the worktree, whose
//! parents are HEAD and the index commit. `refs/stash` points at the second
//! one and its reflog is the list of entries.
//!
//! Applying an entry merges "HEAD at the time -> stashed worktree" into the
//! current state. Here that is done only when no path was changed on both
//! sides; git does everything else, and stashes that hold untracked files.

use super::checkout::{apply_switch, plan_switch, worktree_blob_id};
use super::commitobj::{ident_line, RawCommit};
use super::index::{MODE_EXEC, MODE_FILE, MODE_LINK};
use super::ops::Repo;
use super::refs::{self, Head, IndexLock};
use super::stage::ResetMode;
use super::tree::{diff_trees, hex, unhex, with_path, write_index_tree, Kind, Oid};
use super::{Native, Shared};
use crate::api::{unsupported, Ident, Result};
use anyhow::{bail, Context};
use gix::prelude::ObjectIdExt;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// A tree entry: mode and object, or nothing at that path.
type Slot = Option<(u32, Oid)>;

impl Native {
    /// `git stash push -m <message>`: record staged and unstaged changes of
    /// tracked files as a stash entry and go back to HEAD.
    pub fn stash_push(&self, wt: &Path, message: &str, who: &Ident) -> Result<()> {
        self.with_shared(wt, |r, shared| self.stash_push_in(r, shared, message, who))
    }

    pub(super) fn stash_push_in(&self, r: &Repo, shared: &Shared, message: &str, who: &Ident) -> Result<()> {
        r.nothing_in_progress()?;
        r.no_hooks(&["reference-transaction", "post-checkout", "post-index-change"])?;
        let head = refs::read_head(&r.l)?;
        let Some(tip) = head.oid() else { return unsupported("unborn branch") };
        let (status, _) = self.status_in(r, shared)?;
        let (mut index, _) = r.load_index()?;
        // Everything the reset at the end needs is checked before anything
        // is written.
        r.content_guard(&index)?;
        if index.entries.iter().any(|e| e.xflags != 0) {
            return unsupported("skip-worktree or intent-to-add entries");
        }
        let head_commit = r.commit_of(&tip)?;
        let head_tree = unhex(&head_commit.tree)?;
        let index_tree = write_index_tree(r.odb, &mut index)?;

        // The tracked files as they are on disk.
        let mut worktree_tree = Some(index_tree);
        for e in status.entries.iter().filter(|e| e.index != '?' && e.worktree != ' ') {
            let path = e.path.as_bytes();
            let slot: Slot = match e.worktree {
                'D' => None,
                'M' | 'T' => {
                    let file = r.l.worktree.join(OsStr::from_bytes(path));
                    let meta = std::fs::symlink_metadata(&file)?;
                    let is_link = meta.file_type().is_symlink();
                    if !meta.is_file() && !is_link {
                        return unsupported("a tracked path is not a file any more");
                    }
                    let data = if is_link { std::fs::read_link(&file)?.as_os_str().as_bytes().to_vec() } else { std::fs::read(&file)? };
                    debug_assert_eq!(worktree_blob_id(&file, &meta)?, super::odb::hash_object(Kind::Blob, &data));
                    let mode = if is_link {
                        MODE_LINK
                    } else if meta.permissions().mode() & 0o100 != 0 {
                        MODE_EXEC
                    } else {
                        MODE_FILE
                    };
                    Some((mode, r.odb.write(Kind::Blob, &data)?))
                }
                _ => return unsupported("a change the stash is git's to record"),
            };
            worktree_tree = with_path(r.odb, worktree_tree.as_ref(), path, slot)?;
        }
        let worktree_tree = worktree_tree.unwrap_or(super::tree::EMPTY_TREE);
        if index_tree == head_tree && worktree_tree == head_tree {
            return unsupported("no local changes to save");
        }

        let branch = match &head {
            Head::Branch(name, _) => name.strip_prefix("refs/heads/").unwrap_or(name).to_string(),
            Head::Detached(_) => "(no branch)".to_string(),
        };
        // `<abbreviated id> <subject>` of HEAD, the way git abbreviates.
        let repo = shared.repo.to_thread_local();
        let short = gix::hash::ObjectId::from_bytes_or_panic(&tip).attach(&repo).shorten().map_err(|e| anyhow::anyhow!("abbreviating HEAD: {e}"))?;
        if repo.config_snapshot().string("core.abbrev").is_some() {
            return unsupported("core.abbrev");
        }
        let ident = ident_line(who);
        let index_commit = RawCommit {
            tree: hex(&index_tree),
            parents: vec![hex(&tip)],
            author: ident.clone(),
            committer: ident.clone(),
            extra: Vec::new(),
            message: format!("index on {branch}: {short} {}\n", super::view::subject(&head_commit.message)).into_bytes(),
        };
        let index_commit = r.odb.write(Kind::Commit, &index_commit.serialize())?;
        let title = format!("On {branch}: {message}");
        let stash = RawCommit {
            tree: hex(&worktree_tree),
            parents: vec![hex(&tip), hex(&index_commit)],
            author: ident.clone(),
            committer: ident,
            extra: Vec::new(),
            // Git writes this message without a final newline.
            message: title.clone().into_bytes(),
        };
        let stash = r.odb.write(Kind::Commit, &stash.serialize())?;
        let previous = refs::resolve(&r.l, "refs/stash")?;
        refs::update_ref(&r.l, "refs/stash", &stash, previous.as_ref(), who, &title)?;
        if let Err(e) = r.reset(ResetMode::Hard, &tip, "HEAD") {
            // The changes are still in the worktree: take the entry back, so
            // that git, which is asked next, does not stash them twice.
            let _ = refs::drop_reflog_entry(&r.l, "refs/stash", 0);
            return Err(e.context("could not go back to HEAD after stashing"));
        }
        Ok(())
    }
}

/// `refs/stash@{N}`, as lazygit names entries.
pub fn entry_number(selector: &str) -> Result<usize> {
    let n = selector.strip_prefix("refs/stash@{").and_then(|s| s.strip_suffix('}')).and_then(|n| n.parse().ok());
    n.ok_or_else(|| crate::api::Unsupported("stash selector".into()).into())
}

impl Repo<'_> {
    fn stash_entry(&self, n: usize) -> Result<Oid> {
        let log = std::fs::read_to_string(self.l.common_dir.join("logs/refs/stash")).context("no stash entries")?;
        let line = log.lines().rev().nth(n).with_context(|| format!("no stash entry {n}"))?;
        unhex(line.split(' ').nth(1).context("malformed stash log")?)
    }

    /// `git stash apply refs/stash@{n}`, and with `pop` also the drop that
    /// follows a clean apply.
    pub fn stash_apply(&self, n: usize, pop: bool) -> Result<()> {
        self.nothing_in_progress()?;
        self.no_hooks(&["reference-transaction", "post-index-change"])?;
        if let Some(why) = &self.settings.rewrite_needs_git {
            return unsupported(why.clone());
        }
        let stash_id = self.stash_entry(n)?;
        let stash = self.commit_of(&stash_id)?;
        if stash.parents.len() != 2 {
            return unsupported("a stash with untracked files, or not a stash");
        }
        let base_tree = self.tree_of(&unhex(&stash.parents[0])?)?;
        let stashed_tree = unhex(&stash.tree)?;

        let lock = IndexLock::acquire(&self.l)?;
        let (mut index, index_mtime) = self.load_index()?;
        self.content_guard(&index)?;
        // The merge starts from what is staged now, and so does its result.
        let current = write_index_tree(self.odb, &mut index)?;
        let result = self.apply_change(&base_tree, &current, &stashed_tree)?;
        let plan = plan_switch(&self.l, self.odb, &index, index_mtime, &current, &result)?;
        let mut changes = Vec::new();
        diff_trees(self.odb, Some(&current), Some(&result), &mut changes)?;
        if pop {
            // Fail before touching files if the entry cannot be dropped here.
            refs::check_reflog_drop(&self.l, "refs/stash", n)?;
        }
        if !plan.is_empty() {
            apply_switch(&self.l, self.odb, &mut index, &plan)?;
            // Without `--index`, only files the stash adds stay staged: every
            // other path is in the index what it was before.
            let unstage: Vec<(Vec<u8>, Slot)> = changes.iter().filter(|c| c.old.is_some()).map(|c| (c.path.clone(), c.old)).collect();
            self.set_entries(&mut index, &unstage)?;
            self.store_index(&index, lock)?;
        } else {
            drop(lock);
        }
        if pop {
            refs::drop_reflog_entry(&self.l, "refs/stash", n)?;
        }
        Ok(())
    }

    /// `git stash drop refs/stash@{n}`.
    pub fn stash_drop(&self, n: usize) -> Result<()> {
        self.no_hooks(&["reference-transaction"])?;
        if self.stash_entry(n).is_err() {
            bail!("no stash entry {n}");
        }
        refs::check_reflog_drop(&self.l, "refs/stash", n)?;
        refs::drop_reflog_entry(&self.l, "refs/stash", n)
    }
}
