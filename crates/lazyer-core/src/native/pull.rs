//! The local half of `git pull`.
//!
//! A pull is a fetch followed by a merge or a rebase. The fetch talks to the
//! remote and stays git's. What follows is, most of the time, a fast-forward:
//! git starts `git merge`, which reads the whole index, stats every tracked
//! file and prints a diffstat. Here only the paths that differ between the
//! two commits are looked at.
//!
//! Two requests frame the caller's `git fetch --update-head-ok <remote args>`:
//!
//!   lazyer-pull-check <pull args>          before it
//!   lazyer-pull-finish <HEAD> <pull args>  after it
//!
//! where `<pull args>` is what follows `git pull` on the command line being
//! replaced. A caller may also fetch only the branch the pull merges (the
//! check names it): the pull then ends the same for the checked-out branch,
//! but the other remote-tracking branches wait for the next fetch. The check answers (with the commit HEAD is at) only when the
//! configuration makes a fast-forward pull exactly "fetch, then move the
//! branch" and when the branch has nothing its upstream lacks, so that a
//! fast-forward is what to expect. Declined, the caller runs `git pull` and
//! nothing was done. The finish reads the fetch's FETCH_HEAD and either
//! completes the pull or declines; the caller then runs `git pull` as well,
//! which fetches a second time. That is why the check is strict: declining
//! after the fetch is meant to be rare (the upstream was rewritten, or a
//! local change is in the way).

use super::ops::Repo;
use super::refs::{self, Head};
use super::tree::{hex, unhex, Oid};
use super::view::Commits;
use super::{Native, Shared};
use crate::api::{unsupported, Result};

/// The command line of a pull, as far as it is understood.
struct PullArgs {
    ff_only: bool,
    /// Remote and branch (`refs/heads/<name>`), when given.
    explicit: Option<(String, String)>,
    /// What git records as the cause in the reflog: `pull <args>`.
    action: String,
}

impl PullArgs {
    /// `--no-edit [--ff-only] [<remote> refs/heads/<branch>]`: the forms
    /// lazygit uses.
    fn parse(args: &[&str]) -> Result<PullArgs> {
        let Some(rest) = args.strip_prefix(&["--no-edit"]) else { return unsupported("pull form") };
        let (ff_only, rest) = match rest.strip_prefix(&["--ff-only"]) {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let explicit = match rest {
            [] => None,
            [remote, branch] if !remote.starts_with('-') && !remote.contains(['/', ':', '.']) && branch.starts_with("refs/heads/") => {
                Some((remote.to_string(), branch.to_string()))
            }
            _ => return unsupported("pull form"),
        };
        Ok(PullArgs { ff_only, explicit, action: format!("pull {}", args.join(" ")) })
    }
}

/// What both requests establish first.
struct Start {
    head: Head,
    old: Oid,
    /// The remote-tracking ref the pull is expected to bring forward.
    upstream: String,
    /// The pull is configured to rebase; git then insists on a clean worktree.
    rebase: bool,
    /// Remote and branch (`refs/heads/<name>`) the pull merges from, when the
    /// command line leaves them to the configuration and they are plain.
    source: Option<(String, String)>,
}

fn falsy(v: &str) -> bool {
    matches!(v.to_ascii_lowercase().as_str(), "false" | "no" | "off" | "0")
}

impl Native {
    fn pull_start(&self, r: &Repo, shared: &Shared, args: &PullArgs) -> Result<Start> {
        if let Some(why) = &r.settings.content_needs_git {
            return unsupported(why.clone());
        }
        r.no_hooks(&["post-merge", "reference-transaction"])?;
        r.nothing_in_progress()?;
        if r.l.common_dir.join("shallow").exists() {
            return unsupported("shallow clone");
        }
        if r.l.worktree.join(".gitmodules").exists() {
            return unsupported("submodules");
        }
        let head = refs::read_head(&r.l)?;
        let Head::Branch(name, Some(old)) = &head else { return unsupported("detached or unborn HEAD") };
        let (name, old) = (name.clone(), *old);
        let short = name.strip_prefix("refs/heads/").unwrap_or(&name);

        let repo = shared.repo.to_thread_local();
        let cfg = repo.config_snapshot();
        // Anything that makes git do more than move the branch, or that asks
        // for a merge commit where a fast-forward is possible.
        for key in ["merge.autoStash", "merge.verifySignatures", "pull.twohead", "submodule.recurse", "fetch.recurseSubmodules"] {
            if cfg.string(key).is_some() {
                return unsupported(key);
            }
        }
        if cfg.string(format!("branch.{short}.mergeOptions").as_str()).is_some() {
            return unsupported("branch.<name>.mergeOptions");
        }
        let mut ff_only = args.ff_only;
        for key in ["pull.ff", "merge.ff"] {
            match cfg.string(key).map(|v| v.to_string().to_ascii_lowercase()) {
                None => {}
                Some(v) if v == "only" => ff_only |= key == "pull.ff",
                Some(v) if matches!(v.as_str(), "true" | "yes" | "on" | "1") => {}
                Some(_) => return unsupported(key),
            }
        }
        // `--ff-only` takes precedence over a configured rebase.
        let rebase_setting = cfg.string(format!("branch.{short}.rebase").as_str()).or_else(|| cfg.string("pull.rebase"));
        let rebase = !ff_only && rebase_setting.is_some_and(|v| !falsy(&v.to_string()));
        if rebase && cfg.string("rebase.autoStash").is_some() {
            return unsupported("rebase.autoStash");
        }

        let upstream = match &args.explicit {
            Some((remote, branch)) => format!("refs/remotes/{remote}/{}", branch.strip_prefix("refs/heads/").unwrap_or(branch)),
            None => match shared.memo.upstream(&name, || Self::upstream_of(&repo, &name)) {
                Some(up) if up.starts_with("refs/remotes/") => up,
                _ => return unsupported("no remote upstream"),
            },
        };
        // What a caller may fetch instead of everything: the one branch the
        // pull merges. Only when it lands in the upstream found above, that
        // is, with the remote's default refspec.
        let source = match &args.explicit {
            Some(_) => None,
            None => {
                let remote = cfg.string(format!("branch.{short}.remote").as_str()).map(|v| v.to_string());
                let merge = cfg.string(format!("branch.{short}.merge").as_str()).map(|v| v.to_string());
                match (remote, merge) {
                    (Some(remote), Some(merge)) => {
                        let plain = !remote.is_empty() && !remote.starts_with('-') && !remote.contains(['/', ':', '.', ' ']);
                        let branch = merge.strip_prefix("refs/heads/").unwrap_or("");
                        (plain && !branch.is_empty() && upstream == format!("refs/remotes/{remote}/{branch}")).then_some((remote, merge))
                    }
                    _ => None,
                }
            }
        };
        Ok(Start { head, old, upstream, rebase, source })
    }

    /// `lazyer-pull-check`: prints the commit HEAD is at when the pull can be
    /// split into the caller's fetch and `lazyer-pull-finish`.
    pub(super) fn pull_check(&self, r: &Repo, shared: &Shared, args: &[&str]) -> Result<String> {
        let args = PullArgs::parse(args)?;
        let start = self.pull_start(r, shared, &args)?;
        // With commits of its own the branch cannot be fast-forwarded,
        // whatever the fetch brings.
        let Some(known) = refs::resolve(&r.l, &start.upstream)? else { return unsupported("upstream not fetched yet") };
        let commits = Commits::new(r.odb, &r.l.common_dir).with_memo(&shared.memo);
        if commits.ahead_behind(&start.old, &known)?.0 != 0 {
            return unsupported("the branch has commits its upstream lacks");
        }
        // A rebasing pull stops before it fetches when tracked files are
        // changed or staged; that message is git's to give.
        if start.rebase && self.status_in(r, shared)?.0.entries.iter().any(|e| e.index != '?') {
            return unsupported("pull with rebase needs a clean worktree");
        }
        // The commit HEAD is at; then, if known, the remote and the branch
        // the pull merges, for a caller that wants to fetch only that.
        Ok(match &start.source {
            Some((remote, merge)) => format!("{}\n{remote}\n{merge}\n", hex(&start.old)),
            None => format!("{}\n", hex(&start.old)),
        })
    }

    /// `lazyer-pull-finish`: after the fetch, fast-forward to what it marked
    /// for merging. Prints what happened.
    pub(super) fn pull_finish(&self, r: &Repo, shared: &Shared, expected_head: &str, args: &[&str]) -> Result<String> {
        let args = PullArgs::parse(args)?;
        let start = self.pull_start(r, shared, &args)?;
        if hex(&start.old) != expected_head {
            return unsupported("HEAD moved during the fetch");
        }
        // FETCH_HEAD: `<oid> TAB <not-for-merge or nothing> TAB <description>`.
        let fetched = std::fs::read_to_string(r.l.git_dir.join("FETCH_HEAD"))?;
        let mut for_merge = fetched.lines().filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            let (oid, flag) = (fields.next()?, fields.next()?);
            flag.is_empty().then_some(oid)
        });
        let (Some(target), None) = (for_merge.next(), for_merge.next()) else { return unsupported("not exactly one branch to merge") };
        let target = unhex(target)?;

        let commits = Commits::new(r.odb, &r.l.common_dir).with_memo(&shared.memo);
        let (ahead, behind) = commits.ahead_behind(&start.old, &target)?;
        if ahead != 0 {
            return unsupported("not a fast-forward");
        }
        if behind == 0 {
            refs::set_orig_head(&r.l, &start.old)?;
            return Ok("Already up to date.\n".into());
        }
        let who = super::emu::current_ident(shared).unwrap_or_else(|_| r.reflog_ident(super::ops::now()));
        let files = r.fast_forward(&start.head, &start.old, &target, &who, &args.action)?;
        Ok(format!(
            "Updating {}..{}\nFast-forward\n {behind} commit{}, {files} file{} changed\n",
            &hex(&start.old)[..7],
            &hex(&target)[..7],
            if behind == 1 { "" } else { "s" },
            if files == 1 { "" } else { "s" }
        ))
    }
}
