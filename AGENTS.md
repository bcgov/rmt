# RMT Agent Instructions

Read [README.md](README.md) before planning or implementing: it holds the design principles and the commands, and lists the guides in `docs/`. Read the guide of each topic that you change, and [the roadmap](docs/roadmap.md) for a milestone. Put explanations in the guides, and keep the README short.

## Workflow

For the commands a person types to plan and build a milestone, see [`docs/workflow.md`](docs/workflow.md).

1. **Issue**: start from a Gitea issue that describes the work.
2. **Branch**: from an up-to-date `main`, create `<type>/<issue>-<slug>`, such as `feat/7-http-service`. Do this before running `/implement`, which commits to the current branch. Never commit to `main`.
3. **Failing test first**: see it fail for the expected reason, then write the code that passes it.
4. **Verify**: run `make check`, and the [other checks](docs/development.md#checks) that apply, and keep their output.
5. **Pull request**: reference the issue and paste the real verification output. Stop there: a person reviews and merges.

Use Conventional Commits for commit messages and pull request titles. A pull request with a [breaking change](docs/releases.md#breaking-changes) has `!` in its title, such as `feat!:`, and says in its description what to do.

You may prepare a [release pull request](docs/releases.md#prepare-a-release), but never push a version tag or create a release: only the maintainer does.

Never print or commit credentials. Name the variable or file that holds one instead of showing its value.

## Agent skills

### Issue tracker

Issues live in Gitea (`alvesfc/rmt`), through the `gt` CLI. See [`docs/agents/issue-tracker.md`](docs/agents/issue-tracker.md) before any issue or pull request operation.

### Triage labels

The five default labels, unchanged. See [`docs/agents/triage-labels.md`](docs/agents/triage-labels.md).

### Domain docs

Single-context. See [`docs/agents/domain.md`](docs/agents/domain.md).
