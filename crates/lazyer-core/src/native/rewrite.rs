//! Editing the commits below HEAD: reword, drop, fixup, squash, move.
//!
//! Lazygit performs each as an interactive rebase: git checks out the commit
//! below the first one concerned and re-applies everything above it, writing
//! the worktree at every step. Here the new commits are computed from trees
//! alone, and the worktree is touched once at the end, and only where the
//! final tree differs from the one checked out (after a drop).
//!
//! Everything is declined that a rebase could answer differently: merges in
//! the range, a step that does not apply without git's content merge or
//! rename detection, a commit that would become empty, staged changes
//! (git's autostash puts them back unstaged), hooks, signing, and
//! configuration that changes what a rebase does.

use super::checkout::{apply_switch, attributes_need_git, plan_switch};
use super::commitobj::{cleanup_message, ident_line, RawCommit};
use super::ops::Repo;
use super::refs::{self, IndexLock};
use super::tree::{diff_trees, hex, merge_trees, unhex, write_index_tree, Kind, Oid, EMPTY_TREE};
use crate::api::{unsupported, Ident, Result};
use anyhow::bail;

/// What to do to the history of the checked-out branch. Commits are named by
/// their full ids and have to be on the first-parent line below HEAD.
#[derive(Clone, Debug)]
pub enum Rewrite {
    /// Give the commit a new message (`-m` text, cleaned up like git's).
    Reword { commit: String, message: String },
    /// Take the commits out of the history.
    Drop { commits: Vec<String> },
    /// Fold the commits, which are consecutive, into the commit below them.
    /// The message of that commit stays; with `squash` theirs are appended.
    Fixup { commits: Vec<String>, squash: bool },
    /// Take the commits out and put them back directly on top of `onto`.
    Move { commits: Vec<String>, onto: String },
}

enum Step {
    Pick(Oid),
    Reword(Oid, Vec<u8>),
    /// Fold into the result of the step before; `true` keeps the message too.
    Fold(Oid, bool),
}

impl Repo<'_> {
    /// The first-parent line from `tip` down to `stop` (exclusive), oldest
    /// first, with ids.
    fn line_above(&self, stop: &Oid, tip: &Oid) -> Result<Vec<(Oid, RawCommit)>> {
        let mut line = Vec::new();
        let mut at = *tip;
        while at != *stop {
            let c = self.commit_of(&at)?;
            if c.parents.len() != 1 {
                return unsupported("a merge or root commit in the range");
            }
            if c.is_signed() || !c.extra.is_empty() {
                return unsupported("commit with extra headers");
            }
            let parent = unhex(&c.parents[0])?;
            line.push((at, c));
            at = parent;
            if line.len() > 5000 {
                bail!("{} is not below HEAD", hex(stop));
            }
        }
        line.reverse();
        Ok(line)
    }

    /// Applying a commit's change to another parent is a three-way merge of
    /// trees. Git's merge also follows renames: a file added on one side in a
    /// directory the other side moved is a conflict for git. So when one side
    /// both adds and removes paths (which may be a rename) and the other adds
    /// any, the step is git's.
    pub(crate) fn apply_change(&self, base: &Oid, ours: &Oid, theirs: &Oid) -> Result<Oid> {
        if ours == base {
            return Ok(*theirs);
        }
        let shape = |to: &Oid| -> Result<(bool, bool)> {
            let mut changes = Vec::new();
            diff_trees(self.odb, Some(base), Some(to), &mut changes)?;
            Ok((changes.iter().any(|c| c.old.is_none()), changes.iter().any(|c| c.new.is_none())))
        };
        let ((our_adds, our_dels), (their_adds, their_dels)) = (shape(ours)?, shape(theirs)?);
        if (our_adds && our_dels && their_adds) || (their_adds && their_dels && our_adds) {
            return unsupported("a possible rename meets an added file");
        }
        Ok(merge_trees(self.odb, Some(base), Some(ours), Some(theirs))?.unwrap_or(EMPTY_TREE))
    }

    /// Carry out `steps` on top of `base`. Returns the new tip and its tree.
    fn run_steps(&self, base: &Oid, steps: &[Step], committer: &Ident) -> Result<(Oid, Oid)> {
        let mut tip = *base;
        let mut tip_tree = self.tree_of(base)?;
        // Messages folded into the commit at `tip` so far, its own first.
        let mut folded: Vec<Vec<u8>> = Vec::new();
        for step in steps {
            let (oid, fold) = match step {
                Step::Pick(o) | Step::Reword(o, _) => (o, None),
                Step::Fold(o, keep_message) => (o, Some(*keep_message)),
            };
            let c = self.commit_of(oid)?;
            let parent = unhex(&c.parents[0])?;
            let own_tree = unhex(&c.tree)?;
            let parent_tree = self.tree_of(&parent)?;
            let tree = if parent == tip { own_tree } else { self.apply_change(&parent_tree, &tip_tree, &own_tree)? };
            match (step, fold) {
                (Step::Pick(_), _) if parent == tip => {
                    // Nothing below changed: the commit stays what it is.
                    tip = *oid;
                    folded.clear();
                }
                (Step::Pick(_), _) | (Step::Reword(..), _) => {
                    if tree == tip_tree && own_tree != parent_tree {
                        return unsupported("a commit would become empty");
                    }
                    let message = match step {
                        Step::Reword(_, m) => m.clone(),
                        _ => c.message.clone(),
                    };
                    let new = RawCommit { tree: hex(&tree), parents: vec![hex(&tip)], committer: ident_line(committer), message, ..c };
                    tip = self.odb.write(Kind::Commit, &new.serialize())?;
                    folded.clear();
                }
                (Step::Fold(..), Some(keep_message)) => {
                    let below = self.commit_of(&tip)?;
                    if below.parents.len() != 1 || below.is_signed() || !below.extra.is_empty() {
                        return unsupported("folding into a root, merge or signed commit");
                    }
                    if tree == self.tree_of(&unhex(&below.parents[0])?)? {
                        return unsupported("a commit would become empty");
                    }
                    if folded.is_empty() {
                        folded.push(below.message.clone());
                    }
                    if keep_message {
                        folded.push(c.message.clone());
                    }
                    let new = RawCommit { tree: hex(&tree), committer: ident_line(committer), message: combined_message(&folded)?, ..below };
                    tip = self.odb.write(Kind::Commit, &new.serialize())?;
                }
                (Step::Fold(..), None) => unreachable!(),
            }
            tip_tree = tree;
        }
        Ok((tip, tip_tree))
    }

    pub fn rewrite(&self, what: &Rewrite, committer: &Ident) -> Result<()> {
        self.rewrite_preconditions()?;
        if let Some(why) = &self.settings.rewrite_needs_git {
            return unsupported(why.clone());
        }
        let head = refs::read_head(&self.l)?;
        let Some(tip) = head.oid() else { bail!("no commits yet") };
        let head_tree = self.tree_of(&tip)?;

        let ids = |names: &[String]| -> Result<Vec<Oid>> { names.iter().map(|n| unhex(n)).collect() };
        let parent_of = |oid: &Oid| -> Result<Oid> {
            let c = self.commit_of(oid)?;
            if c.parents.len() != 1 {
                return unsupported("a merge or root commit in the range");
            }
            unhex(&c.parents[0])
        };
        // The line down to the lowest commit concerned; `base` stays as it is.
        let line_from = |lowest: &Oid| -> Result<(Oid, Vec<(Oid, RawCommit)>)> {
            let base = parent_of(lowest)?;
            Ok((base, self.line_above(&base, &tip)?))
        };
        let position = |line: &[(Oid, RawCommit)], oid: &Oid| line.iter().position(|(o, _)| o == oid);
        // The lowest of `set` on the line below HEAD.
        let lowest_of = |set: &[Oid]| -> Result<Oid> {
            if set.is_empty() {
                bail!("no commits given");
            }
            let mut at = tip;
            let mut left = set.len();
            for _ in 0..5000 {
                if set.contains(&at) {
                    left -= 1;
                    if left == 0 {
                        return Ok(at);
                    }
                }
                at = parent_of(&at)?;
            }
            bail!("the commits are not below HEAD")
        };

        let (base, steps) = match what {
            Rewrite::Reword { commit, message } => {
                let commit = unhex(commit)?;
                let message = cleanup_message(message);
                if message.is_empty() {
                    bail!("aborting due to empty commit message");
                }
                let (base, line) = line_from(&commit)?;
                let steps = line.iter().map(|(o, _)| if *o == commit { Step::Reword(*o, message.clone().into_bytes()) } else { Step::Pick(*o) }).collect();
                (base, steps)
            }
            Rewrite::Drop { commits } => {
                let set = ids(commits)?;
                let (base, line) = line_from(&lowest_of(&set)?)?;
                (base, line.iter().filter(|(o, _)| !set.contains(o)).map(|(o, _)| Step::Pick(*o)).collect::<Vec<_>>())
            }
            Rewrite::Fixup { commits, squash } => {
                let set = ids(commits)?;
                let target = parent_of(&lowest_of(&set)?)?;
                let (base, line) = line_from(&target)?;
                // The commits have to sit directly on the one they fold into.
                if line.len() <= set.len() || !line[1..=set.len()].iter().all(|(o, _)| set.contains(o)) {
                    return unsupported("the commits to fold are not consecutive");
                }
                let steps =
                    line.iter().enumerate().map(|(i, (o, _))| if (1..=set.len()).contains(&i) { Step::Fold(*o, *squash) } else { Step::Pick(*o) }).collect();
                (base, steps)
            }
            Rewrite::Move { commits, onto } => {
                let set = ids(commits)?;
                let onto = unhex(onto)?;
                if set.contains(&onto) {
                    bail!("cannot move commits onto one of themselves");
                }
                let lowest = lowest_of(&set)?;
                // `onto` below the commits: it is the base. Above: it is on the line.
                let above = self.line_above(&parent_of(&lowest)?, &tip)?;
                let (base, line) = match position(&above, &onto) {
                    Some(_) => (parent_of(&lowest)?, above),
                    None => (onto, self.line_above(&onto, &tip)?),
                };
                let moved: Vec<Step> = line.iter().filter(|(o, _)| set.contains(o)).map(|(o, _)| Step::Pick(*o)).collect();
                if moved.len() != set.len() {
                    bail!("the commits are not below HEAD");
                }
                let mut steps = Vec::new();
                let mut moved = Some(moved);
                if base == onto {
                    steps.extend(moved.take().unwrap());
                }
                for (o, _) in line.iter().filter(|(o, _)| !set.contains(o)) {
                    steps.push(Step::Pick(*o));
                    if *o == onto {
                        steps.extend(moved.take().unwrap());
                    }
                }
                (base, steps)
            }
        };

        let (new_tip, final_tree) = self.run_steps(&base, &steps, committer)?;
        if new_tip == tip {
            return Ok(());
        }

        let pending = self.prepare_tree_change(&head_tree, &final_tree)?;
        refs::set_orig_head(&self.l, &tip)?;
        pending.apply(self)?;
        self.finish_rebase(&head, &tip, &base, &new_tip, committer)
    }
}

/// A checked, not yet started move of index and worktree from HEAD's tree to
/// another one.
pub(crate) struct TreeChange {
    lock: IndexLock,
    index: super::index::Index,
    plan: Option<super::checkout::Plan>,
}

impl TreeChange {
    pub(crate) fn apply(self, r: &Repo) -> Result<()> {
        let TreeChange { lock, mut index, plan } = self;
        match plan {
            Some(plan) if !plan.is_empty() => {
                apply_switch(&r.l, r.odb, &mut index, &plan)?;
                if index.entries.iter().all(|e| e.xflags == 0) {
                    write_index_tree(r.odb, &mut index)?;
                }
                r.store_index(&index, lock)
            }
            _ => Ok(()),
        }
    }
}

impl Repo<'_> {
    /// Check that index and worktree can follow HEAD from `head_tree` to
    /// `final_tree`, without changing anything yet. The index has to be
    /// HEAD's tree: git refuses to merge, pick or revert onto staged
    /// changes, and its autostash puts them back unstaged after a rebase.
    /// Unstaged changes may stay where the two trees do not differ.
    pub(crate) fn prepare_tree_change(&self, head_tree: &Oid, final_tree: &Oid) -> Result<TreeChange> {
        let lock = IndexLock::acquire(&self.l)?;
        let (mut index, index_mtime) = self.load_index()?;
        if write_index_tree(self.odb, &mut index)? != *head_tree {
            return unsupported("staged changes present");
        }
        let plan = if final_tree != head_tree {
            if let Some(why) = &self.settings.content_needs_git {
                return unsupported(why.clone());
            }
            if attributes_need_git(self.odb, &index)? {
                return unsupported(".gitattributes rules that change file content");
            }
            Some(plan_switch(&self.l, self.odb, &index, index_mtime, head_tree, final_tree)?)
        } else {
            None
        };
        Ok(TreeChange { lock, index, plan })
    }

    /// What every operation here requires of the repository.
    fn combine_preconditions(&self, hooks: &[&str]) -> Result<()> {
        self.no_hooks(hooks)?;
        self.no_hooks(&["pre-commit", "prepare-commit-msg", "commit-msg", "post-commit", "reference-transaction"])?;
        self.nothing_in_progress()?;
        if self.settings.gpg_sign {
            return unsupported("commit signing");
        }
        if let Some(why) = &self.settings.rewrite_needs_git {
            return unsupported(why.clone());
        }
        Ok(())
    }

    /// `git cherry-pick --allow-empty --empty=keep --keep-redundant-commits
    /// <commits>`: copy the commits onto HEAD, in the order given.
    pub fn cherry_pick(&self, commits: &[String], committer: &Ident) -> Result<()> {
        self.combine_preconditions(&["post-rewrite"])?;
        let head = refs::read_head(&self.l)?;
        let Some(tip) = head.oid() else { return unsupported("unborn branch") };
        let head_tree = self.tree_of(&tip)?;
        let (mut at, mut at_tree) = (tip, head_tree);
        let mut made = Vec::new();
        for name in commits {
            let c = self.commit_of(&unhex(name)?)?;
            if c.parents.len() != 1 || c.is_signed() || !c.extra.is_empty() {
                return unsupported("a root, merge or signed commit");
            }
            let message = std::str::from_utf8(&c.message).ok().filter(|m| cleanup_message(m) == *m);
            if message.is_none() {
                return unsupported("commit message that is not in git's cleaned-up form");
            }
            let tree = self.apply_change(&self.tree_of(&unhex(&c.parents[0])?)?, &at_tree, &unhex(&c.tree)?)?;
            let subject = c.subject();
            let new = RawCommit { tree: hex(&tree), parents: vec![hex(&at)], committer: ident_line(committer), ..c };
            let oid = self.odb.write(Kind::Commit, &new.serialize())?;
            made.push((oid, format!("cherry-pick: {subject}")));
            (at, at_tree) = (oid, tree);
        }
        self.finish_sequence(&head, &head_tree, &at_tree, &made, committer)
    }

    /// `git revert <commits>`: one commit per given commit that undoes it.
    pub fn revert(&self, commits: &[String], who: &Ident) -> Result<()> {
        self.combine_preconditions(&[])?;
        let head = refs::read_head(&self.l)?;
        let Some(tip) = head.oid() else { return unsupported("unborn branch") };
        let head_tree = self.tree_of(&tip)?;
        let (mut at, mut at_tree) = (tip, head_tree);
        let mut made = Vec::new();
        for name in commits {
            let c = self.commit_of(&unhex(name)?)?;
            if c.parents.len() != 1 {
                return unsupported("a root or merge commit");
            }
            let subject = c.subject();
            // Reverting a revert is worded differently ("Reapply").
            if subject.starts_with("Revert \"") || std::str::from_utf8(&c.message).is_err() {
                return unsupported("revert of a revert, or a message that is not UTF-8");
            }
            let tree = self.apply_change(&unhex(&c.tree)?, &at_tree, &self.tree_of(&unhex(&c.parents[0])?)?)?;
            if tree == at_tree {
                return unsupported("nothing to revert");
            }
            let message = format!("Revert \"{subject}\"\n\nThis reverts commit {name}.\n");
            let new = RawCommit {
                tree: hex(&tree),
                parents: vec![hex(&at)],
                author: ident_line(who),
                committer: ident_line(who),
                extra: Vec::new(),
                message: message.into_bytes(),
            };
            let oid = self.odb.write(Kind::Commit, &new.serialize())?;
            made.push((oid, format!("revert: Revert \"{subject}\"")));
            (at, at_tree) = (oid, tree);
        }
        self.finish_sequence(&head, &head_tree, &at_tree, &made, who)
    }

    /// Move index, worktree and HEAD along commits made one on another, with
    /// one reflog entry each (`(commit, message)`).
    fn finish_sequence(&self, head: &refs::Head, head_tree: &Oid, final_tree: &Oid, made: &[(Oid, String)], who: &Ident) -> Result<()> {
        if made.is_empty() {
            bail!("no commits given");
        }
        let pending = self.prepare_tree_change(head_tree, final_tree)?;
        pending.apply(self)?;
        let mut head = head.clone();
        for (to, message) in made {
            self.move_head(&head, to, who, message)?;
            head = match head {
                refs::Head::Branch(name, _) => refs::Head::Branch(name, Some(*to)),
                refs::Head::Detached(_) => refs::Head::Detached(*to),
            };
        }
        Ok(())
    }

    /// `git rebase <target>` as lazygit runs it (interactive, nothing edited):
    /// the commits HEAD has and `target` lacks, re-applied on top of `target`.
    pub fn rebase_onto(&self, target: &Oid, committer: &Ident) -> Result<()> {
        self.rewrite_preconditions()?;
        if let Some(why) = &self.settings.rewrite_needs_git {
            return unsupported(why.clone());
        }
        let head = refs::read_head(&self.l)?;
        let Some(tip) = head.oid() else { return unsupported("unborn branch") };
        let commits = super::view::Commits::new(self.odb, &self.l.common_dir);
        let bases = commits.merge_bases(&tip, target)?;
        let [base] = bases.as_slice() else { return unsupported("no single merge base") };
        if base == target || *base == tip {
            // Nothing to re-apply, or only a fast-forward: git's to say.
            return unsupported("nothing to rebase");
        }
        let line = self.line_above(base, &tip)?;

        // Git leaves out commits whose change the target already has (same
        // patch). Comparing patches is git's business: when a commit of the
        // target touches exactly the paths one of ours touches, decline.
        let paths_of = |commit: &Oid, parent: &Oid| -> Result<Vec<Vec<u8>>> {
            let mut changes = Vec::new();
            diff_trees(self.odb, Some(&self.tree_of(parent)?), Some(&self.tree_of(commit)?), &mut changes)?;
            Ok(changes.into_iter().map(|c| c.path).collect())
        };
        let mut ours = std::collections::HashSet::new();
        for (oid, c) in &line {
            ours.insert(paths_of(oid, &unhex(&c.parents[0])?)?);
        }
        let theirs = commits.only_in(target, &tip, 1000)?;
        let Some(theirs) = theirs else { return unsupported("too many commits on the target to compare") };
        for oid in &theirs {
            let c = self.commit_of(oid)?;
            if c.parents.len() == 1 && ours.contains(&paths_of(oid, &unhex(&c.parents[0])?)?) {
                return unsupported("the target may already contain one of the commits");
            }
        }

        let steps: Vec<Step> = line.iter().map(|(o, _)| Step::Pick(*o)).collect();
        let (new_tip, final_tree) = self.run_steps(target, &steps, committer)?;
        let pending = self.prepare_tree_change(&self.tree_of(&tip)?, &final_tree)?;
        refs::set_orig_head(&self.l, &tip)?;
        pending.apply(self)?;
        self.finish_rebase(&head, &tip, target, &new_tip, committer)
    }

    /// `git merge --no-edit <branch>` for a local branch: nothing to do, a
    /// fast-forward, or a merge commit when no path was changed on both sides.
    pub fn merge_branch(&self, branch: &str, who: &Ident) -> Result<&'static str> {
        self.combine_preconditions(&["post-merge", "pre-merge-commit"])?;
        if let Some(why) = &self.settings.merge_needs_git {
            return unsupported(why.clone());
        }
        let head = refs::read_head(&self.l)?;
        let refs::Head::Branch(current, Some(tip)) = &head else { return unsupported("detached or unborn HEAD") };
        let (current, tip) = (current.clone(), *tip);
        // The name has to mean the local branch and nothing else.
        let Some(theirs) = refs::resolve(&self.l, &format!("refs/heads/{branch}"))? else { return unsupported("not a local branch") };
        for other in [format!("refs/tags/{branch}"), format!("refs/remotes/{branch}"), format!("refs/{branch}")] {
            if refs::resolve(&self.l, &other)?.is_some() {
                return unsupported("ambiguous branch name");
            }
        }
        if branch.starts_with('-') || self.l.git_dir.join(branch).exists() {
            return unsupported("ambiguous branch name");
        }
        let commits = super::view::Commits::new(self.odb, &self.l.common_dir);
        let bases = commits.merge_bases(&tip, &theirs)?;
        let [base] = bases.as_slice() else { return unsupported("no single merge base") };
        if *base == theirs {
            refs::set_orig_head(&self.l, &tip)?;
            return Ok("Already up to date.\n");
        }
        if *base == tip {
            self.fast_forward(&head, &tip, &theirs, who, &format!("merge {branch}"))?;
            return Ok("Fast-forward\n");
        }
        let head_tree = self.tree_of(&tip)?;
        let tree = self.apply_change(&self.tree_of(base)?, &head_tree, &self.tree_of(&theirs)?)?;
        let short = current.strip_prefix("refs/heads/").unwrap_or(&current);
        let into = if short == "main" || short == "master" { String::new() } else { format!(" into {short}") };
        let message = format!("Merge branch '{branch}'{into}\n");
        let new = RawCommit {
            tree: hex(&tree),
            parents: vec![hex(&tip), hex(&theirs)],
            author: ident_line(who),
            committer: ident_line(who),
            extra: Vec::new(),
            message: message.into_bytes(),
        };
        let pending = self.prepare_tree_change(&head_tree, &tree)?;
        let oid = self.odb.write(Kind::Commit, &new.serialize())?;
        refs::set_orig_head(&self.l, &tip)?;
        pending.apply(self)?;
        self.move_head(&head, &oid, who, &format!("merge {branch}: Merge made by the 'ort' strategy."))?;
        Ok("Merge made by the 'ort' strategy.\n")
    }
}

/// The message of a commit other commits were folded into: all messages, a
/// blank line between them, cleaned up. Git builds it in an editor buffer
/// whose comment lines it strips afterwards, so a message with a line that
/// looks like a comment is not ours to combine.
fn combined_message(parts: &[Vec<u8>]) -> Result<Vec<u8>> {
    let mut text = String::new();
    for part in parts {
        let Ok(part) = std::str::from_utf8(part) else { return unsupported("commit message is not UTF-8") };
        if part.lines().any(|l| l.starts_with('#')) {
            return unsupported("commit message with a comment-like line");
        }
        // A message git would clean up differently than we know.
        if parts.len() == 1 && cleanup_message(part) != part {
            return unsupported("commit message that is not in git's cleaned-up form");
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(part);
    }
    Ok(cleanup_message(&text).into_bytes())
}
