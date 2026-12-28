# Issue tracker: Gitea

Issues and specs for this repo live as Gitea issues in `alvesfc/rmt`, at <https://github.com/bcgov/rmt/issues>. Use the [`gt` CLI](https://gitea.com/gitea/cli) for all operations.

## Conventions

Every command below also needs `--repo alvesfc/rmt`. Each machine has its own agent user in Gitea, so never assume a name: use the account that `gt auth status` shows for <https://gitea.example.invalid>. If there is none, or more than one, ask which to use instead of creating one. `--user` selects an account, and `--host` an instance.

- **Create an issue**: `gt issue create --title "..." --body "..." --label "..."`. For a multi-line body, write it to a file and pass `--body-file <file>`.
- **Read an issue**: `gt issue view <n> --comments`. For machine-readable output, pass `--json number,title,body,labels,assignees` instead. `comments` in JSON is only their number.
- **List issues**: `gt issue list --state open --label "..."`. Returns 30; use `--limit` and `--page` for more. For machine-readable output, add `--json number,title,labels,assignees,body`: `--json` needs a list of fields.
- **Comment on an issue**: `gt issue comment <n> --body "..."`.
- **Add or remove labels**: `gt issue edit <n> --add-label "..."` / `--remove-label "..."`. Separate multiple labels with commas.
- **Close**: `gt issue close <n> --comment "<reason>"`.
- **Open a pull request**: push the branch, then `gt pr create --base main --head <branch> --title "..." --body "..."`.

Label names must already exist in the repo: `gt` fails on an unknown one, when listing, creating or editing. Check with `gt label list`; create one with `gt label create <name> --color rrggbb --description "..."`.

Issues and pull requests share one number sequence, so `#42` is one or the other, never both.

## Blocking

Record blockers as a `Blocked by: #<n>, #<n>` line at the top of the issue description. A ticket is unblocked when every blocker is closed.

## Closing keywords

A closing keyword before an issue number (`Closes #<n>`) in a pull request closes that issue on merge. Gitea ignores negation: "doesn't close #5" still closes it. For partial work, write `Refs #<n>`.

## Pull requests as a triage surface

**PRs as a request surface: no.** `/triage` reads this flag.

## When a skill says "publish to the issue tracker"

Create a Gitea issue.

## When a skill says "fetch the relevant ticket"

Run `gt issue view <n> --comments`.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single issue with **child** issues as tickets. Create the `wayfinder:` labels before first use.

- **Map**: a single issue labelled `wayfinder:map`, holding the Notes / Decisions-so-far / Fog body.
- **Child ticket**: an issue with `Part of #<map>` at the top of its description and a `wayfinder:<type>` label (`research`/`prototype`/`grilling`/`task`).
- **Blocking**: the `Blocked by:` line described above.
- **Frontier query**: list open issues as JSON and keep those whose body has `Part of #<map>`. Drop any with an open blocker or an assignee; first in map order wins.
- **Claim**: `gt issue edit <n> --add-assignee <username>` for the driving dev, the session's first write.
- **Resolve**: comment with the answer, close the ticket, then append a context pointer (gist + link) to the map's Decisions-so-far. `gt issue edit <map> --body-file <file>` replaces the whole body, so read it first and send it back in full.
