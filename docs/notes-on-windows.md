# Notes links on Windows

Hyprlayer links your notes into each project's `thoughts/` folder, and into every workstream's.

With Developer Mode on (Settings > System > For developers) those links are real symlinks, and Git leaves the
notes behind them alone. This is the safest setup.

Without it, Windows refuses symlinks and Hyprlayer makes junctions. Git takes a junction for an ordinary
folder, so some Git commands can reach the notes behind it. Hyprlayer lowers that risk. It doesn't remove it.

- It adds `/thoughts/` to the project's `.git/info/exclude`.
- It makes `thoughts/` an empty Git repository with a permanent `index.lock`. Leave that file in place, even
  when Git calls it stale or suggests deleting it. Deleting it takes that protection away.
- It makes no junctions, and says why, when Git is older than 2.54, when the project's index or any commit
  holds something named `thoughts`, when an ignore rule brings `thoughts/` back, when `thoughts/` is a
  repository of your own, when the worktree is inside another Git checkout, or when the notes aren't on a
  local drive.
- It looks at every project and worktree it knows when it starts, after each fetch, pull and sync it runs,
  and when the notes settings change. Links made by an older version get the same protection then, also with
  a Git older than 2.54. If Developer Mode is on by that time and nothing is running in the checkout, it swaps
  the junctions for symlinks.
- When it can't protect a checkout it leaves the links alone. The project's settings say what is wrong.
- A worktree inside another Git checkout that already has junctions keeps them. Hyprlayer also adds that
  worktree's `thoughts/` folder to the `.git/info/exclude` of each checkout around it, because
  `git worktree remove` leaves the junctions behind there. A bare repository doesn't count as a checkout.
  Hyprlayer then asks Git whether that line works. A `.gitignore` there can undo it, for example with
  `!thoughts/`. The project's settings name the folder when that happens, or when Git can't be asked.

## What can still go wrong

- **A branch that holds files under `thoughts/`.** Checking it out, merging it or pulling it overwrites a note
  with the same name without asking, and switching back deletes that note. Hyprlayer's own buttons refuse to,
  but it learns of a branch you fetched by hand only at its next look.
- **An old commit that no branch, tag or stash points to.** The check doesn't cover those.
- **Removing a worktree with a Git older than 2.54.** `git worktree remove` deletes the notes behind the
  links, with or without `--force`. Update Git first, or archive the workstream in Hyprlayer, which never
  deletes what is behind a link.
- **A command that names a folder or file behind the links.** Examples are `git clean -fdx shared/plans` run
  inside `thoughts/`, the same on what is left of a removed worktree, and `rm -rf thoughts/shared/` in Git
  Bash, with the slash at the end.
- **What `git worktree remove` leaves behind.** That folder still has its links. `git init` there or in the
  folder above, then `git add -A` and `git reset --hard`, deletes the notes. Delete the leftover folder in
  File Explorer, which removes the links and not the notes.
- **A worktree inside another Git checkout.** After `git worktree remove`, its junctions stay in that folder.
  Your notes can then be lost if:
  - you run `git add -f` on what is left,
  - you moved the worktree or that folder first,
  - you made the worktree somewhere else, moved it in and removed it before Hyprlayer looked again, or
  - a `.gitignore` there brings `thoughts/` back. That can come with a branch you check out there later, and
    then nothing warns you first.

  Move such a worktree out of the other checkout, then remove it.
- **`git clean -ffdx`.** It removes `thoughts/`, though not your notes. The next look brings the links back,
  unless Git is older than 2.54.

Keep your notes repository pushed to a remote, so anything lost can be recovered.
