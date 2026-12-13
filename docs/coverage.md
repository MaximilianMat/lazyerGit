# What lazygit still waits for git on

Measured with `scripts/lazygit_coverage.py` on the `work` fixture, lazygit
v0.68.0, Linux, 2 cores, median of 3. Each action is driven through lazygit
twice: as stock lazygit (`LAZYER=0`) and with the daemon. "Left to git" lists
the git processes that still ran with the daemon, with their summed run time.

How to read the times:

- They run from the last key until lazygit is idle, and land on steps of
  about 180 ms (183, 365, 545, 727, ...), so two actions one step apart may
  differ by much less. The git times in the last column are exact.
- A command that "streams into the view" feeds the main view, is read only
  as far as the view shows and never finishes. For "select next branch" and
  "select next tag" the time is how long the script took to notice that, not
  what a person waits for.

| action | stock ms | fork ms | left to git |
|---|---|---|---|
| select next file (diff) | 19 | 19 | diff ×1 11ms |
| select next commit (show) | 47 | 45 | show ×1 33ms |
| open a commit's files | 24 | 21 | diff ×1 6ms |
| select next branch (log) | 227 | 408 | log ×1 (streams into the view) |
| open a branch's commits | 253 | 115 | show ×1 26ms |
| select next stash (show) | 20 | 19 | stash ×1 9ms |
| select next tag | 746 | 740 | cat-file ×1 2ms, log ×1 (streams into the view) |
| discard a file's changes | 230 | 240 | diff ×2 32ms |
| stash all changes | 727 | 365 | diff ×2 28ms |
| apply a stash | 546 | 272 | stash ×1 4ms, diff ×1 2ms |
| pop a stash | 549 | 253 | stash ×1 9ms, diff ×1 1ms |
| new branch | 1107 | 219 | log ×3 (streams into the view) |
| delete a branch | 716 | 183 | log ×2 (streams into the view), branch ×1 8ms |
| rename a branch | 284 | 222 | log ×3 (streams into the view), branch ×1 7ms |
| merge a branch | 736 | 740 | log ×3 (streams into the view) |
| rebase onto a branch | 904 | 738 | log ×3 (streams into the view) |
| fetch | 641 | 368 | fetch ×1 208ms, log ×1 21ms |
| check out a commit | 549 | 342 | log ×3 (streams into the view), branch ×1 7ms, symbolic-ref ×1 1ms |
| reword HEAD | 726 | 203 | show ×2 80ms, log ×1 20ms |
| reword commit 3 below | 1268 | 203 | show ×2 65ms, log ×1 21ms |
| drop commit 3 below | 914 | 365 | show ×2 60ms, log ×2 (streams into the view) |
| fixup commit into the one below | 1086 | 206 | show ×2 87ms, log ×2 (streams into the view) |
| squash commit into the one below | 1557 | 365 | show ×2 98ms, log ×1 17ms |
| move commit down | 919 | 212 | show ×1 19ms, log ×1 18ms |
| revert a commit | 560 | 366 | show ×2 55ms, log ×1 27ms |
| cherry-pick a commit | 559 | 223 | show ×2 61ms, log ×2 (streams into the view) |
| reset to a commit (mixed) | 547 | 183 | show ×2 54ms, log ×2 (streams into the view) |
| create a tag | 372 | 187 | show ×2 77ms, log ×1 38ms, show-ref ×1 2ms |
| undo a commit | 367 | 361 | diff ×2 28ms, log ×1 24ms |

The actions measured since the first versions of the engine (commit, amend,
stage, switch, pull, move a patch out of a commit) are in
`scripts/lazygit_e2e.py`.

## What changed since the first run of this table

The first run listed, largest first: rewriting older commits, the stash,
rebase onto and merge of a branch, reword HEAD, checking out a commit, revert
and cherry-pick. The engine does all of them now, whenever the result does
not need git's content merge or rename detection:

| action | fork before | fork now | git process that is gone |
|---|---|---|---|
| reword commit 3 below | 1101 | 203 | `rebase` ×2, `commit` |
| squash into the commit below | 907 | 365 | `rebase` 671 ms |
| fixup into the commit below | 740 | 206 | `rebase` 557 ms |
| drop commit 3 below | 727 | 365 | `rebase` 503 ms |
| move commit down | 727 | 212 | `rebase` 489 ms |
| rebase onto a branch | 727 | 738 | `rebase` 425 ms |
| merge a branch | 736 | 740 | `merge` 182 ms |
| stash all changes | 545 | 365 | `stash` 445 ms |
| apply / pop a stash | 365 | 272 / 253 | `stash` 380 ms |
| reword HEAD | 365 | 203 | `commit` 181 ms |
| check out a commit | 442 | 342 | `checkout` 116 ms |
| cherry-pick a commit | 364 | 223 | `cherry-pick` 128 ms |
| revert a commit | 365 | 366 | `revert` 108 ms |

"Merge a branch" and "rebase onto a branch" show no gain in their totals
although their git process is gone: both end in the branches panel, whose
main view starts a `git log --graph` that never finishes, and the time is
how long the script takes to notice that. Revert sits on the same 180 ms
step as before.

## What is left

1. **What the main view shows for the selection**: `git diff`, `git show`,
   `git stash show`, `git log --graph`. 10 to 30 ms each, but run on every
   move of the cursor, and `git show` runs twice after most actions. They are
   the only git processes left in most rows. Answering them means producing
   git's patch and graph output byte for byte, colours and pager included.
2. **Whatever the engine declines**: a rewrite, merge, pick or stash that
   touches the same path on both sides, anything with staged changes during a
   rewrite, stashes with untracked files, merges and signed commits in a
   rewritten range, hooks. These run with git exactly as before.
3. **The other kinds of merge and stash**: `--no-ff` and `--squash` merges,
   stashing only staged or only unstaged changes, stashing untracked files.
4. **After every action**, lazygit 0.68 lets one `git log` run on for the
   commits beyond the first 300 (the daemon serves the first page). It does
   not hold up the display.

Fetch and push are the network's (see the README).

## Not measured

Submodules, bisect, creating and removing worktrees, remotes, filtering the
log by path or author, blame, the diffing mode, custom patch actions other
than "move out into index", and anything that stops for a conflict.
