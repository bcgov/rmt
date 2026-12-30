# Issue tracker: GitHub

Issues and specs for this repo live as GitHub issues in `bcgov/rmt`, at <https://github.com/bcgov/rmt/issues>. Use the [`gh` CLI](https://cli.github.com) for all operations.

Issues up to the move from Gitea keep their number there. A pull request from before the move is an issue here, and its first line says so.

## Conventions

Every command below also needs `--repo bcgov/rmt` outside a clone of it. Use the active account that `gh auth status` shows for `github.com`. If there is none, ask instead of logging in.

- **Create an issue**: `gh issue create --title "..." --body "..." --label "..."`. For a multi-line body, write it to a file and pass `--body-file <file>`.
- **Read an issue**: `gh issue view <n> --json number,title,state,body,labels,assignees,comments`. Without `--json`, older versions of `gh` fail with an error about Projects (classic).
- **List issues**: `gh issue list --state open --label "..."`. Returns 30; use `--limit` for more. For machine-readable output, add `--json number,title,labels,assignees,body`: `--json` needs a list of fields.
- **Comment on an issue**: `gh issue comment <n> --body "..."`.
- **Add or remove labels**: `gh issue edit <n> --add-label "..."` / `--remove-label "..."`. Separate multiple labels with commas.
- **Close**: `gh issue close <n> --comment "<reason>"`. Add `--reason "not planned"` if it will not be done.
- **Open a pull request**: push the branch, then `gh pr create --base main --head <branch> --title "..." --body "..."`.

Label names must already exist in the repo. When listing, an unknown one gives an empty list and no error. Check with `gh label list`; create one with `gh label create <name> --color rrggbb --description "..."`.

Issues and pull requests share one number sequence, so `#42` is one or the other, never both.

## Blocking

Record blockers as a `Blocked by: #<n>, #<n>` line at the top of the issue description. A ticket is unblocked when every blocker is closed.

## Closing keywords

A closing keyword before an issue number (`Closes #<n>`) in a pull request closes that issue on merge into `main`. GitHub ignores negation: "doesn't close #5" still closes it. For partial work, write `Refs #<n>`.

## Pull requests as a triage surface

**PRs as a request surface: no.** `/triage` reads this flag.

## When a skill says "publish to the issue tracker"

Create a GitHub issue.

## When a skill says "fetch the relevant ticket"

Run `gh issue view <n> --json number,title,state,body,labels,assignees,comments`.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single issue with **child** issues as tickets. Create the `wayfinder:` labels before first use.

- **Map**: a single issue labelled `wayfinder:map`, holding the Notes / Decisions-so-far / Fog body.
- **Child ticket**: an issue with `Part of #<map>` at the top of its description and a `wayfinder:<type>` label (`research`/`prototype`/`grilling`/`task`).
- **Blocking**: the `Blocked by:` line described above.
- **Frontier query**: list open issues as JSON and keep those whose body has `Part of #<map>`. Drop any with an open blocker or an assignee; first in map order wins.
- **Claim**: `gh issue edit <n> --add-assignee <username>` for the driving dev, the session's first write.
- **Resolve**: comment with the answer, close the ticket, then append a context pointer (gist + link) to the map's Decisions-so-far. `gh issue edit <map> --body-file <file>` replaces the whole body, so read it first and send it back in full.
