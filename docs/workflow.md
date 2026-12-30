# Milestone workflow

The steps to type, in order. The skills run only when you type them.

**Grill → Spec → Tickets → then for each ticket: Branch → Implement → Review → Merge**

For a small, clear issue, skip planning and start at [Build](#build-once-per-ticket).

## Where am I?

| What you see on GitHub | Next step |
|---|---|
| No spec issue for the milestone | 1. Grill |
| A spec issue, but no tickets | 3. Tickets |
| Open tickets and no open pull request | 4. Branch, for the first unblocked ticket |
| An open pull request | 6. Review |
| All tickets closed | Check that the spec issue is closed and the [roadmap](roadmap.md) is ticked, then [release](#release-when-there-is-something-to-publish) or start the next milestone |

## Plan: once per milestone

Use one session for all three steps, because each builds on the conversation.

| Step | Type | Your part |
|---|---|---|
| 1. Grill | `/mattpocock-skills:grill-with-docs <milestone> milestone in docs/roadmap.md` | Answer the questions. Change any recommendation you disagree with. |
| 2. Spec | `/mattpocock-skills:to-spec` | Confirm how it will be tested. It publishes the spec as an issue. |
| 3. Tickets | `/mattpocock-skills:to-tickets` | Check the size and order before you approve. It publishes one issue per ticket. |

Before you close the session:

- Remove `ready-for-agent` from the spec issue. Only tickets should have it.
- Check that any new ADR or glossary entry is either written in a ticket or will be committed with the first one.

## Build: once per ticket

Use a new session for each ticket. Finish and merge one before starting the next.

**4. Branch.** `/implement` commits to the current branch, so create it first:

```sh
git switch main && git pull
git switch -c feat/42-short-name   # The ticket is 42
claude
```

**5. Implement.** Always give the ticket link, not the spec link:

```text
/mattpocock-skills:implement <ticket link>
```

It writes the tests and code, reviews its own work and commits. If it stops before opening the pull request, ask it to open one.

**6. Review.** Run Codex on the ticket's branch, even though `/implement` has already reviewed the work:

```sh
codex review --base main
```

Paste the findings into the ticket's session and have it fix the important ones.

**7. Merge.** Always use a merge commit, because the [changelog draft](releases.md#prepare-a-release) reads it. Check that a pull request with a [breaking change](releases.md#breaking-changes) has `!` in its title, because no tool can tell. Once continuous integration passes, merge the pull request on GitHub, and keep the message that it suggests. A pull request that changes only Markdown files has no run to wait for, unless one of them is `CHANGELOG.md`, or a new file at the root. Then go back to step 4 for the next ticket.

The last ticket's pull request also ticks the milestone in the [roadmap](roadmap.md) and closes the spec issue.

## Release: when there is something to publish

A release fits between two tickets, or after the last one of a milestone: when `main` has changes that users should get, and no pull request is open that belongs with them. It is not a step of every milestone.

Give it an issue and a branch like any other change, and follow [Prepare a release](releases.md#prepare-a-release). An agent can do this up to the pull request. When you review it, check that the version number fits the changes, that each breaking change says what to do, and that nothing else was merged since the draft. After the merge, [release the version](releases.md#release-a-version) by pushing its tag. Only you do this, never an agent.
