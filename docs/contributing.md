# Contributing

How to change RMT. AI agents also follow [`AGENTS.md`](../AGENTS.md). For planning and building a whole milestone, see the [milestone workflow](workflow.md).

## Before you start

1. Install the [prerequisites](../README.md#prerequisites).
2. Find or open an [issue](https://github.com/bcgov/rmt/issues) that describes the work. For a bug, say what you did, what happened and what you expected.
3. Read the [guide](../README.md#documentation) of each topic that you change, and the [design principles](../README.md#design-principles).

## Make the change

1. From an up-to-date `main`, create a branch named `<type>/<issue>-<slug>`, such as this one for issue 42:

   ```sh
   git switch main && git pull
   git switch -c fix/42-handle-timeout
   ```

2. Write a test that fails for the expected reason, then the code that makes it pass.
3. Update the documentation in the same pull request:
   - Put explanations in the guide of the topic, and keep the README short.
   - Use the terms of the [glossary](../GLOSSARY.md).
   - Record a decision that is hard to reverse, or that would surprise a reader, as a new file in [`docs/adr`](adr).
4. Leave `CHANGELOG.md` and the version alone. They change in a [release pull request](releases.md#prepare-a-release). The only other reason to edit the changelog is to [correct the notes](releases.md#when-something-goes-wrong) of a published version, on GitHub too.
5. Run `make check`, and the [other checks](development.md#checks) that apply.

Never commit passwords, tokens or other secrets. Name the variable or file that holds one instead.

## Open a pull request

- Write the title as a [Conventional Commit](https://www.conventionalcommits.org), such as `feat: add a thing` or `fix(http): mend a thing`. The [changelog draft](releases.md#prepare-a-release) reads it, and lists `feat` and `fix` for users.
- For a [breaking change](releases.md#breaking-changes), add `!`, such as `feat!: rename a thing`, and say in the description what users have to do.
- Reference the issue in the description: `Closes #<issue>`, or `Refs #<issue>` if some work is left.
- Paste the output of the checks that you ran.

A maintainer reviews the pull request and merges it with a merge commit, never a squash or a rebase. The [repository settings](releases.md#repository-settings) allow only that merge style, but they do not require a review: that is up to the people who can merge. Only the maintainer [releases a version](releases.md#release-a-version).
