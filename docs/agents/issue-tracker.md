# Issue tracker: Gitea

Issues and specs for this repo live as Gitea issues in `alvesfc/rmt`, at <https://github.com/bcgov/rmt/issues>. Use the `tea` CLI for all operations.

## Conventions

Every command below also needs `--repo alvesfc/rmt` and `--login <login>`. Each machine has its own agent user in Gitea, so never assume a name: use the login that `tea login list` shows for <https://gitea.example.invalid>. If there is none, or more than one, ask which to use instead of creating one.

- **Create an issue**: `tea issues create --title "..." --description "..." --labels "..."`. For a multi-line description, write it to a file and pass `--description "$(cat <file>)"`.
- **Read an issue**: `tea issues <n> --comments`. Add `--output json` for machine-readable output.
- **List issues**: `tea issues list --state open --labels "..."`. Returns 30 per page; use `--limit` and `--page` for more. For machine-readable output, add `--output json --fields index,title,labels,assignees,body`.
- **Comment on an issue**: `tea comment <n> "..."`.
- **Add or remove labels**: `tea issues edit <n> --add-labels "..."` / `--remove-labels "..."`. Separate multiple labels with commas.
- **Close**: comment with the reason, then `tea issues close <n>`.
- **Open a pull request**: `tea pulls create --base main --head <branch> --title "..." --description "..."`.

Label names must already exist in the repo, spelled exactly. `tea` reports no error for an unknown label: creating or editing skips it, and `tea issues list` ignores the filter and returns every issue. Check with `tea labels list`; create one with `tea labels create --name "..." --color "#rrggbb" --description "..."`.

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

Run `tea issues <n> --comments`.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single issue with **child** issues as tickets. Create the `wayfinder:` labels before first use.

- **Map**: a single issue labelled `wayfinder:map`, holding the Notes / Decisions-so-far / Fog body.
- **Child ticket**: an issue with `Part of #<map>` at the top of its description and a `wayfinder:<type>` label (`research`/`prototype`/`grilling`/`task`).
- **Blocking**: the `Blocked by:` line described above.
- **Frontier query**: list open issues as JSON and keep those whose body has `Part of #<map>`. Drop any with an open blocker or an assignee; first in map order wins.
- **Claim**: `tea issues edit <n> --add-assignees <username>` for the driving dev, the session's first write.
- **Resolve**: comment with the answer, close the ticket, then append a context pointer (gist + link) to the map's Decisions-so-far. `tea issues edit <map> --description` replaces the whole body, so read it first and send it back in full.
