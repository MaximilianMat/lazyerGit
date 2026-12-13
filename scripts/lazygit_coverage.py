#!/usr/bin/env python3
"""Which lazygit actions still wait for git.

Drives lazygit through a list of everyday actions on a benchmark fixture,
once as stock lazygit (`LAZYER=0`) and once with the daemon, and reports for
each action the time from the last key until lazygit is idle and the git
processes that still ran with the daemon: those are the commands the engine
does not answer.

    LAZYER_BIN=$PWD/target/release/lazyer python3 scripts/lazygit_coverage.py \\
        [--bin target/lazygit-lazyer] [--profile work] [--iters 3] [--filter text]

Needs target/release/lazyer-bench and the fork (fork/build.sh).
"""
import argparse
import hashlib
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import lazygit_e2e as e2e  # noqa: E402
from lazygit_e2e import bench, git  # noqa: E402

ENTER, ESC, CTRL_J = "\r", "\x1b", "\n"


def state(wt):
    """Everything an action can change, cheaply."""
    refs = hashlib.sha1(git(wt, "for-each-ref").encode()).hexdigest()
    head = subprocess.run(["git", "symbolic-ref", "-q", "HEAD"], cwd=wt, capture_output=True, text=True).stdout
    return "|".join([git(wt, "rev-parse", "HEAD"), head, git(wt, "status", "--porcelain"), refs, git(wt, "stash", "list", "--format=%H")])


def branch_at_head(name):
    def setup(wt):
        git(wt, "branch", "-f", name, "HEAD~3")
    return setup


def side_branch(wt):
    """A branch with one commit that main lacks, touching a file of its own."""
    git(wt, "checkout", "-q", "-b", "scenario/cov-side", "HEAD~2")
    with open(os.path.join(wt, "cov-side.txt"), "w") as f:
        f.write("side\n")
    git(wt, "add", "cov-side.txt")
    git(wt, "-c", "user.name=cov", "-c", "user.email=cov@lazyer.invalid", "commit", "-q", "-m", "side commit")
    git(wt, "checkout", "-q", "-")


def tracked_stash(wt):
    """A stash entry holding a change to one tracked file."""
    path = git(wt, "ls-files", "--", "*.java").split("\n")[0]
    with open(os.path.join(wt, path), "a") as f:
        f.write("stashed by the coverage run\n")
    git(wt, "stash", "push", "-q", "-m", "cov")


def remote(wt):
    e2e.setup_pull(0)(wt)
    # Something for the fetch to find: the remote's main one commit back is
    # what we know, its real position is news.
    git(wt, "update-ref", "refs/remotes/origin/main", "HEAD~1")


def drop_new_stash(before):
    def cleanup(wt):
        if git(wt, "stash", "list", "--format=%H").split("\n")[0] not in before(wt):
            git(wt, "stash", "drop", "-q")
    return cleanup


# name, fixture scenario for the start state, extra setup, keys that lead up to
# the action (each waited for), the key that is timed, cleanup.
# `changes` says whether the repository must look different afterwards.
ACTIONS = [
    # ---- looking around: what the main view shows for the selection
    dict(name="select next file (diff)", prep="status_dirty", keys=["2"], go="j", changes=False),
    dict(name="select next commit (show)", prep="status_clean", keys=["4"], go="j", changes=False),
    dict(name="open a commit's files", prep="status_clean", keys=["4"], go=ENTER, changes=False),
    dict(name="select next branch (log)", prep="status_clean", keys=["3"], go="j", changes=False),
    dict(name="open a branch's commits", prep="status_clean", keys=["3", "j"], go=ENTER, changes=False),
    dict(name="select next stash (show)", prep="status_clean", keys=["5"], go="j", changes=False),
    dict(name="select next tag", prep="status_clean", keys=["3", "]", "]"], go="j", changes=False),
    # ---- files
    dict(name="discard a file's changes", prep="status_dirty", keys=["2", "d"], go=ENTER),
    dict(name="stash all changes", prep="status_dirty", keys=["2", "s", "cov stash"], go=ENTER,
         cleanup=lambda wt: git(wt, "stash", "drop", "-q")),
    dict(name="apply a stash", prep="status_clean", setup=tracked_stash,
         keys=["5", " "], go=ENTER, cleanup=lambda wt: git(wt, "stash", "drop", "-q")),
    dict(name="pop a stash", prep="status_clean", setup=tracked_stash,
         keys=["5", "g"], go=ENTER),
    # ---- branches
    dict(name="new branch", prep="status_clean", keys=["3", "n", "scenario/cov-new"], go=ENTER),
    dict(name="delete a branch", prep="status_clean", setup=branch_at_head("scenario/cov-del"),
         keys=["3", "/", "scenario/cov-del", ENTER, "d"], go=ENTER),
    dict(name="rename a branch", prep="status_clean", setup=branch_at_head("scenario/cov-ren"),
         keys=["3", "/", "scenario/cov-ren", ENTER, "R", "x"], go=ENTER),
    dict(name="merge a branch", prep="status_clean", setup=side_branch,
         keys=["3", "/", "scenario/cov-side", ENTER, "M"], go=ENTER),
    dict(name="rebase onto a branch", prep="move_patch_d3", setup=side_branch,
         keys=["3", "/", "scenario/cov-side", ENTER, "r"], go=ENTER),
    dict(name="fetch", prep="status_clean", setup=remote, keys=["2"], go="f",
         cleanup=e2e.restore_origin_main),
    # ---- commits
    dict(name="check out a commit", prep="status_clean", keys=["4", "jjj", " "], go=ENTER),
    dict(name="reword HEAD", prep="move_patch_d3", keys=["4", "r", " reworded"], go=ENTER),
    dict(name="reword commit 3 below", prep="move_patch_d3", keys=["4", "jjj", "r", " reworded"], go=ENTER),
    dict(name="drop commit 3 below", prep="move_patch_d3", keys=["4", "jjj", "d"], go=ENTER),
    dict(name="fixup commit into the one below", prep="move_patch_d3", keys=["4", "jj", "f"], go=ENTER),
    dict(name="squash commit into the one below", prep="move_patch_d3", keys=["4", "jj", "s"], go=ENTER),
    dict(name="move commit down", prep="move_patch_d3", keys=["4", "j"], go=CTRL_J),
    dict(name="revert a commit", prep="move_patch_d3", keys=["4", "j", "t"], go=ENTER),
    dict(name="cherry-pick a commit", prep="status_clean", setup=side_branch,
         keys=["3", "/", "scenario/cov-side", ENTER, ENTER, "C", ESC, "4", "V"], go=ENTER),
    dict(name="reset to a commit (mixed)", prep="move_patch_d3", keys=["4", "jj", "g"], go=ENTER),
    dict(name="create a tag", prep="status_clean", keys=["4", "T", "cov-tag"], go=ENTER,
         cleanup=lambda wt: git(wt, "tag", "-d", "cov-tag")),
    # Commit, then undo it: the state afterwards is the one before.
    dict(name="undo a commit", prep="commit_staged", keys=["2", "c", "cov commit", ENTER, "z"], go=ENTER, changes=False),
]


def summarise(commands):
    """`rebase ×1 812ms, diff ×2 40ms`, slowest first."""
    groups = {}
    for argv, ms in commands:
        words = [a for a in argv[1:] if not a.startswith("-")]
        # Skip the values of `-c key=value` and `-C dir`.
        name = next((w for w in words if "=" not in w and "/" not in w), "?")
        n, total, streaming = groups.get(name, (0, 0.0, False))
        groups[name] = (n + 1, total + (ms or 0), streaming or ms is None)
    parts = sorted(groups.items(), key=lambda kv: -kv[1][1])
    return ", ".join(f"{name} ×{n} " + ("(streams into the view)" if streaming else f"{total:.0f}ms") for name, (n, total, streaming) in parts) or "-"


def run_once(action, profile, debug):
    bench("restore", "--profile", profile)
    wt = bench("prepare", action["prep"], "--profile", profile)[0]
    if action.get("setup"):
        action["setup"](wt)
    time.sleep(1.1)
    git(wt, "update-index", "-q", "--refresh", "--force-write-index")
    before = state(wt)
    lg = e2e.Lazygit(wt)
    try:
        lg.settle(after_bytes=0)
        for keys in action["keys"]:
            lg.keys(keys)
        first, first_start = len(lg.commands), lg.start_count
        ms, procs, git_ms = lg.measure(action["go"])
        commands = lg.commands[first:]
        # Commands that feed the main view are read only as far as the view
        # shows and never finish; they count as well.
        commands += [(argv, None) for sid, argv in lg.started_argv.items() if lg.start_order.get(sid, 0) > first_start]
        if debug:
            print(lg.text()[-2500:], file=sys.stderr)
    finally:
        lg.close()
    changed = state(wt) != before
    if action.get("cleanup"):
        try:
            action["cleanup"](wt)
        except subprocess.CalledProcessError:
            pass
    for extra in ("cov-stashed.txt", "cov-side.txt"):
        try:
            os.remove(os.path.join(wt, extra))
        except OSError:
            pass
    return ms, commands, changed


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--profile", default="work")
    ap.add_argument("--iters", type=int, default=3)
    ap.add_argument("--filter", default="")
    ap.add_argument("--debug", action="store_true", help="print the terminal text after each run")
    ap.add_argument("--bin", default="target/lazygit-lazyer", help="the lazygit fork to drive")
    a = ap.parse_args()
    e2e.LAZYGIT_BIN = os.path.abspath(a.bin) if os.sep in a.bin else a.bin

    print(f"binary: {a.bin}   profile: {a.profile}   iterations: {a.iters}")
    print("ms = last key until lazygit is idle (median); left to git = git processes that still ran with the daemon\n")
    print(f"| {'action':<34} | {'stock ms':>8} | {'fork ms':>8} | left to git |")
    print(f"|{'-'*36}|{'-'*10}|{'-'*10}|{'-'*13}|")
    wt = None
    for action in ACTIONS:
        if a.filter and a.filter not in action["name"]:
            continue
        cells, note, left = [], "", "-"
        for lazyer in ("0", "1"):
            os.environ["LAZYER"] = lazyer
            runs = []
            for _ in range(a.iters):
                try:
                    runs.append(run_once(action, a.profile, a.debug))
                except TimeoutError:
                    note = " (timed out)"
            if not runs:
                cells.append("-")
                continue
            runs.sort(key=lambda r: r[0])
            ms, commands, changed = runs[len(runs) // 2]
            cells.append(f"{ms:.0f}")
            if action.get("changes", True) and not changed:
                note = " (NO EFFECT: the keys did not do it)"
            if lazyer == "1":
                left = summarise(commands)
        print(f"| {action['name']:<34} | {cells[0]:>8} | {cells[1]:>8} | {left}{note} |", flush=True)
    bench("restore", "--profile", a.profile)


if __name__ == "__main__":
    main()
