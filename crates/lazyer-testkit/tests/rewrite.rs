//! Editing commits below HEAD (reword, drop, fixup, squash, move): the
//! interactive rebase lazygit drives on one fixture, the engine on its twin.
//! Both have to end in the same state, with the same commit ids.

use lazyer_core::native::rewrite::Rewrite;
use lazyer_core::{Native, Unsupported};
use lazyer_testkit::differential::compared_worktrees;
use lazyer_testkit::git::{git, output, run};
use lazyer_testkit::scenario::committer;
use lazyer_testkit::snapshot::{differences, fsck, snapshot};
use lazyer_testkit::{Fixture, Profile};
use std::path::Path;
use std::process::Command;

/// Six commits on a new branch. Commit `k` (0 is the oldest) changes three
/// files of its own; commit 5 also changes a file of commit 2, so commit 2
/// cannot be taken out from under it.
fn history(fx: &Fixture) -> Vec<String> {
    let wt = &fx.repo;
    run(wt, &["checkout", "-q", "-b", "scenario/rewrite"]).unwrap();
    let files: Vec<String> = run(wt, &["ls-files", "--", "*.java"]).unwrap().lines().take(18).map(str::to_string).collect();
    for k in 0..6 {
        let mut set: Vec<&String> = files[k * 3..k * 3 + 3].iter().collect();
        if k == 5 {
            set.push(&files[6]);
        }
        for f in &set {
            let text = std::fs::read_to_string(wt.join(f)).unwrap();
            std::fs::write(wt.join(f), format!("rewrite commit {k}\n{text}")).unwrap();
        }
        run(wt, &["add", "-A", "--", "*.java"]).unwrap();
        if k == 1 {
            std::fs::write(wt.join("added-by-1.txt"), "a new file\n").unwrap();
            run(wt, &["add", "--", "added-by-1.txt"]).unwrap();
        }
        let message = if k == 3 { "rewrite commit 3\n\nWith a body\nof two lines.".to_string() } else { format!("rewrite commit {k}") };
        run(wt, &["commit", "-q", "-m", &message]).unwrap();
    }
    // Newest first, as lazygit lists them: `c[0]` is HEAD.
    run(wt, &["rev-list", "-6", "HEAD"]).unwrap().lines().map(str::to_string).collect()
}

fn committing(wt: &Path) -> Command {
    let who = committer();
    let mut c = git(wt);
    c.env("GIT_COMMITTER_NAME", &who.name).env("GIT_COMMITTER_EMAIL", &who.email).env("GIT_COMMITTER_DATE", who.git_date()).env("GIT_EDITOR", "true");
    c
}

/// `git rebase --interactive` with lazygit's options and the given todo list.
fn rebase(wt: &Path, base: &str, todo: &[String]) -> anyhow::Result<()> {
    let file = wt.parent().unwrap().join("todo");
    std::fs::write(&file, todo.join("\n") + "\n")?;
    output(committing(wt).env("GIT_SEQUENCE_EDITOR", format!("cp '{}'", file.display())).args([
        "rebase",
        "--interactive",
        "--autostash",
        "--keep-empty",
        "--no-autosquash",
        "--rebase-merges",
        base,
    ]))
    .map(|_| ())
}

/// Base, todo list and, for a reword, the new message.
type GitTodo = (String, Vec<String>, Option<&'static str>);

struct Case {
    name: &'static str,
    /// Extra preparation after the history exists.
    dirty: fn(&Path),
    /// The edit, given the commits newest first.
    what: fn(&[String]) -> Rewrite,
    /// The same with git: base and todo list; for a reword also the message.
    todo: fn(&[String]) -> GitTodo,
    /// Git does it, the engine has to decline.
    declined: bool,
}

fn pick(c: &str) -> String {
    format!("pick {c}")
}

fn clean(_: &Path) {}

fn unstaged(wt: &Path) {
    let file = run(wt, &["ls-files", "--", "*.ts"]).unwrap().lines().next().unwrap().to_string();
    std::fs::write(wt.join(file), "unstaged work in progress\n").unwrap();
    std::fs::write(wt.join("untracked-wip.txt"), "untracked\n").unwrap();
}

fn staged(wt: &Path) {
    let file = run(wt, &["ls-files", "--", "*.ts"]).unwrap().lines().next().unwrap().to_string();
    std::fs::write(wt.join(&file), "staged work in progress\n").unwrap();
    run(wt, &["add", "--", &file]).unwrap();
}

fn parent(c: &str) -> String {
    format!("{c}^")
}

fn cases() -> Vec<Case> {
    let case = |name, what, todo| Case { name, dirty: clean, what, todo, declined: false };
    vec![
        case(
            "reword the commit 3 below",
            |c| Rewrite::Reword { commit: c[3].clone(), message: "reworded  \n\n\nnew body \n".into() },
            |c| (parent(&c[3]), vec![format!("edit {}", c[3]), pick(&c[2]), pick(&c[1]), pick(&c[0])], Some("reworded  \n\n\nnew body \n")),
        ),
        case(
            "reword HEAD through the rebase",
            |c| Rewrite::Reword { commit: c[0].clone(), message: "reworded head".into() },
            |c| (parent(&c[0]), vec![format!("edit {}", c[0])], Some("reworded head")),
        ),
        Case {
            name: "reword with unstaged changes",
            dirty: unstaged,
            what: |c| Rewrite::Reword { commit: c[2].clone(), message: "reworded".into() },
            todo: |c| (parent(&c[2]), vec![format!("edit {}", c[2]), pick(&c[1]), pick(&c[0])], Some("reworded")),
            declined: false,
        },
        case("drop the commit 2 below", |c| Rewrite::Drop { commits: vec![c[2].clone()] }, |c| (parent(&c[2]), vec![pick(&c[1]), pick(&c[0])], None)),
        case("drop HEAD", |c| Rewrite::Drop { commits: vec![c[0].clone()] }, |c| (parent(&c[0]), vec!["noop".to_string()], None)),
        case(
            "drop two commits, one adding a file",
            |c| Rewrite::Drop { commits: vec![c[4].clone(), c[2].clone()] },
            |c| (parent(&c[4]), vec![pick(&c[3]), pick(&c[1]), pick(&c[0])], None),
        ),
        Case {
            name: "drop with unstaged changes elsewhere",
            dirty: unstaged,
            what: |c| Rewrite::Drop { commits: vec![c[1].clone()] },
            todo: |c| (parent(&c[1]), vec![pick(&c[0])], None),
            declined: false,
        },
        case(
            "fixup into the commit below",
            |c| Rewrite::Fixup { commits: vec![c[1].clone()], squash: false },
            |c| (parent(&c[2]), vec![pick(&c[2]), format!("fixup {}", c[1]), pick(&c[0])], None),
        ),
        case(
            "fixup a range",
            |c| Rewrite::Fixup { commits: vec![c[1].clone(), c[2].clone(), c[3].clone()], squash: false },
            |c| (parent(&c[4]), vec![pick(&c[4]), format!("fixup {}", c[3]), format!("fixup {}", c[2]), format!("fixup {}", c[1]), pick(&c[0])], None),
        ),
        case(
            "squash into the commit below",
            |c| Rewrite::Fixup { commits: vec![c[2].clone()], squash: true },
            |c| (parent(&c[3]), vec![pick(&c[3]), format!("squash {}", c[2]), pick(&c[1]), pick(&c[0])], None),
        ),
        case(
            "squash a range up to HEAD",
            |c| Rewrite::Fixup { commits: vec![c[0].clone(), c[1].clone(), c[2].clone()], squash: true },
            |c| (parent(&c[3]), vec![pick(&c[3]), format!("squash {}", c[2]), format!("squash {}", c[1]), format!("squash {}", c[0])], None),
        ),
        case(
            "move a commit down by one",
            |c| Rewrite::Move { commits: vec![c[1].clone()], onto: c[3].clone() },
            |c| (c[3].clone(), vec![pick(&c[1]), pick(&c[2]), pick(&c[0])], None),
        ),
        case(
            "move a commit up by one",
            |c| Rewrite::Move { commits: vec![c[2].clone()], onto: c[1].clone() },
            |c| (parent(&c[2]), vec![pick(&c[1]), pick(&c[2]), pick(&c[0])], None),
        ),
        case(
            "move two commits to the top",
            |c| Rewrite::Move { commits: vec![c[4].clone(), c[5].clone()], onto: c[0].clone() },
            |c| (parent(&c[5]), vec![pick(&c[3]), pick(&c[2]), pick(&c[1]), pick(&c[0]), pick(&c[5]), pick(&c[4])], None),
        ),
        Case {
            name: "drop a commit a later one builds on",
            dirty: clean,
            what: |c| Rewrite::Drop { commits: vec![c[3].clone()] },
            todo: |_| (String::new(), Vec::new(), None),
            declined: true,
        },
        Case {
            name: "reword with staged changes",
            dirty: staged,
            what: |c| Rewrite::Reword { commit: c[2].clone(), message: "reworded".into() },
            todo: |_| (String::new(), Vec::new(), None),
            declined: true,
        },
    ]
}

fn check(case: &Case) -> Option<String> {
    let profile = Profile::small();
    let (fa, fb) = (Fixture::temp(&profile).unwrap(), Fixture::temp(&profile).unwrap());
    let (ca, cb) = (history(&fa), history(&fb));
    assert_eq!(ca, cb, "the two fixtures differ before the edit");
    (case.dirty)(&fa.repo);
    (case.dirty)(&fb.repo);
    let old_tip = ca[0].clone();

    let before = snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap();
    let ours = Native::isolated().rewrite(&fb.repo, &(case.what)(&cb), &committer());
    if case.declined {
        let unchanged = differences(&before, &snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap());
        return match ours {
            Err(e) if e.downcast_ref::<Unsupported>().is_some() && unchanged.is_empty() => None,
            Err(e) if unchanged.is_empty() => Some(format!("{}: failed instead of declining: {e:#}", case.name)),
            Err(_) => Some(format!("{}: declined, but changed the repository: {unchanged:?}", case.name)),
            Ok(()) => Some(format!("{}: was expected to decline", case.name)),
        };
    }
    if let Err(e) = ours {
        return Some(format!("{}: the engine did not do it: {e:#}", case.name));
    }

    let (base, todo, reword) = (case.todo)(&ca);
    let reference = (|| -> anyhow::Result<()> {
        rebase(&fa.repo, &base, &todo)?;
        if let Some(message) = reword {
            output(committing(&fa.repo).args(["commit", "--allow-empty", "--amend", "--only", "-m", message]))?;
            output(committing(&fa.repo).args(["rebase", "--continue"]))?;
        }
        Ok(())
    })();
    if let Err(e) = reference {
        return Some(format!("{}: the case is broken, git failed: {e:#}", case.name));
    }

    let a = snapshot(&fa.repo, &compared_worktrees(&profile, &fa)).unwrap();
    let b = snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap();
    let mut problems = differences(&a, &b);
    let orig = |wt: &Path| std::fs::read_to_string(wt.join(".git/ORIG_HEAD")).unwrap_or_default();
    if orig(&fa.repo) != orig(&fb.repo) {
        problems.push(format!("ORIG_HEAD: git {} engine {}", orig(&fa.repo).trim(), orig(&fb.repo).trim()));
    }
    // What lazygit's undo relies on: a finish entry, a start entry, and below
    // the start entry the commit HEAD was at before.
    let log = run(&fb.repo, &["reflog", "-3", "--format=%H %gs"]).unwrap();
    let lines: Vec<&str> = log.lines().collect();
    if !(lines.len() == 3 && lines[0].contains(" rebase (finish)") && lines[1].contains(" rebase (start)") && lines[2].starts_with(&old_tip)) {
        problems.push(format!("the reflog does not read as a rebase:\n{log}"));
    }
    if let Err(e) = fsck(&fb.repo) {
        problems.push(format!("git fsck: {e:#}"));
    }
    (!problems.is_empty()).then(|| format!("{}:\n  {}", case.name, problems.join("\n  ")))
}

#[test]
fn rewrites_match_the_interactive_rebase() {
    let mut failures = Vec::new();
    let all = cases();
    for chunk in all.chunks(6) {
        std::thread::scope(|sc| {
            let handles: Vec<_> = chunk.iter().map(|case| sc.spawn(move || check(case))).collect();
            for h in handles {
                failures.extend(h.join().unwrap());
            }
        });
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

/// `git commit --amend --only -m`: a new message for HEAD, staged changes
/// left staged.
#[test]
fn rewording_head_matches_the_amend() {
    let profile = Profile::small();
    let (fa, fb) = (Fixture::temp(&profile).unwrap(), Fixture::temp(&profile).unwrap());
    for fx in [&fa, &fb] {
        history(fx);
        staged(&fx.repo);
    }
    output(committing(&fa.repo).args(["commit", "--allow-empty", "--amend", "--only", "-m", "new summary", "-m", "new description"])).unwrap();
    Native::isolated().reword_head(&fb.repo, "new summary\n\nnew description", &committer()).unwrap();
    let a = snapshot(&fa.repo, &compared_worktrees(&profile, &fa)).unwrap();
    let b = snapshot(&fb.repo, &compared_worktrees(&profile, &fb)).unwrap();
    assert!(differences(&a, &b).is_empty(), "{:#?}", differences(&a, &b));
    let subject = |wt: &Path| run(wt, &["reflog", "-1", "--format=%gs"]).unwrap();
    assert_eq!(subject(&fa.repo), subject(&fb.repo));
}
