# Releases

RMT, and each service built from it, follows [Semantic Versioning](https://semver.org). The version is in `Cargo.toml`, and [`CHANGELOG.md`](../CHANGELOG.md) says what changed in each one. [ADR 0009](adr/0009-versions-and-changelog.md) explains these rules.

## Breaking changes

A [breaking change](../GLOSSARY.md) breaks anything that the [README](../README.md) promises, or a guide that it lists:

| Breaking | Not breaking |
|---|---|
| A change that breaks the HTTP API, environment variables, log fields or messages, metrics or exit codes | An addition, such as an optional variable, a log field or an endpoint |
| A change that breaks `make` targets, the Rust items that they document, or defaults, such as a timeout | Updates of dependencies or of the Rust version, and internals that are not documented |

A security fix that breaks a promise is still breaking. A service applies the same rule to what its own documents promise.

## Version numbers

| Change | Number to raise at `0.x` | From `1.0.0` |
|---|---|---|
| Breaking | Middle, such as 0.1.3 to 0.2.0 | First |
| A feature | Last, such as 0.1.3 to 0.1.4 | Middle |
| A fix, or anything else | Last | Last |

At `0.x`, a new middle number therefore always means that there are breaking changes to read, which is how Cargo treats such versions too. `1.0.0` is a decision of the maintainer, tied to no milestone.

## Supported version

Only the latest version gets fixes. Every release is tagged on `main`, and there are no release branches or prereleases.

## Changelog

`CHANGELOG.md` has one section for each version, newest first, headed `## X.Y.Z - YYYY-MM-DD`. A section has the parts **Breaking changes**, **Added** and **Fixed**, and leaves out empty ones. Each entry keeps the number of its pull request, except in the first section, which summarises the template. A breaking change says what to do.

`make test` fails, and says what to change, if:

- there is no version section, or the newest heading does not have that form;
- the newest version is not the one in `Cargo.toml`;
- the newest section still has a `TODO`;
- the changelog has an HTML comment (`<!--`), which could hide a section;
- `Cargo.toml` has a multi-line string before the package's version, which the check cannot read reliably.

Between releases, both files keep the last released version. The check is `scripts/check-changelog.sh`. Given a tag, as in `sh scripts/check-changelog.sh v0.1.0`, it also checks that the tag is exactly `vX.Y.Z` with that version.

## Prepare a release

A release starts with a pull request that raises the version. Anyone can prepare it, and a person reviews it:

1. From an up-to-date `main`, with the version tags, create a branch:

   ```sh
   git switch main && git pull --tags
   git switch -c chore/ISSUE-release-X.Y.Z
   ```

2. Choose the [version](#version-numbers) from what was merged since the last one, and set it in `Cargo.toml`.
3. Bring the other files up to date with it, in this order. `openapi.json` has the version too:

   ```sh
   cargo check
   make openapi
   make changelog
   ```

4. Edit the new section of `CHANGELOG.md`, as described below.
5. Run `make check`, which fails while a `TODO` is left. Commit `Cargo.toml`, `Cargo.lock`, `openapi.json` and `CHANGELOG.md`, and open the pull request.
6. Just before the merge, check these again, because the tag will cover everything on `main` by then:
   - No other pull request was merged since the draft. Otherwise merge `main` into the release branch, and add an entry by hand for each one, or the notes of no version will have it. Check that the version number still fits.
   - The date in the heading is the day of the merge.

`make changelog` adds a section for the version in `Cargo.toml`, above the others. It lists the pull requests merged into `main` since the last version tag on `main`, or all of them if there is none. It reads them from the local Git history, so it needs no network or token, and sees only what you have fetched:

| Title of the pull request | Part |
|---|---|
| Any type with `!`, such as `feat!:` or `fix(http)!:` | **Breaking changes**, with a `TODO`: say what a user has to do |
| `feat` | **Added** |
| `fix` | **Fixed** |
| Anything else, also if it follows no convention | **Other**, with a `TODO`: move each entry to another part or delete it, then delete this part |

- An entry in the first three parts is the title without its type and scope. Rewrite it for the people who use the service, who have not seen the pull request.
- If the changelog already has the version, the command fails and changes nothing.
- While it runs, it writes `CHANGELOG.md.new`. If that file exists already, the command fails and leaves it alone.
- **Merge pull requests with a merge commit, and keep the first line that Gitea suggests for it.** The titles and numbers come from that line. A merge commit with another text is listed as it is under **Other**, but a squash or a rebase leaves the pull request out.

## Release a version

Once the release pull request is merged, the maintainer tags its merge commit and pushes the tag. Nobody else pushes version tags. Name the commit, because `main` can have moved on since: the notes would lack what was merged later, and so would the next draft.

```sh
git switch main && git pull
git log --first-parent --oneline   # Find the merge commit of the release pull request
git tag vX.Y.Z MERGE_COMMIT && git push origin vX.Y.Z
```

Keep the `&&`: if the tag already exists on your machine, perhaps on another commit, the first command fails and nothing is pushed.

The tag starts `.gitea/workflows/release.yaml`. It stops at the first step that fails, and creates the release only as the last one:

1. **Check the tag**, in seconds. It is exactly `vX.Y.Z`, agrees with `Cargo.toml` and the changelog, is on a commit of `main`, and has no release yet. A commit of a merged pull request does not count: only those that `main` itself was at do.
2. **Run the checks of a pull request** on the tagged commit: `make check`, the integration tests and the `arm64` build.
3. **Create the Gitea release.** Its title is the tag, and its notes are that version's section of the changelog, with its heading. No files are attached.

The logic is in `scripts/check-release.sh` and `scripts/create-release.sh`, which `make test` tests. The workflow uses the job's own token, which can read the code and write releases, and nothing else. If Gitea answers with status 403 when the release is created, the maximum permissions for job tokens are too low. They are in the Actions settings of the repository or its owner, and must allow writing releases.

### When something goes wrong

| What happened | What to do |
|---|---|
| The run failed for a temporary reason, such as a download, and there is no release | Run it again in Gitea |
| The last step failed without an answer from Gitea | Look in Gitea: the release may exist. If it does, nothing is left to do. Otherwise run it again. |
| The tag is wrong or a check fails, and there is no release | Cancel the run if it is still going, because it could create the release just after you delete the tag. Delete the tag with `git push --delete origin vX.Y.Z` and `git tag --delete vX.Y.Z`. Fix the cause, then tag again. |
| The version has a release, but something in it is wrong | Release the fix as a new version |
| Only the notes of a release are wrong | Correct them in both Gitea and the changelog |

**A published version is never moved, reused or overwritten**, because people may already use it. The workflow never changes an existing release either.

## Repository settings

Git does not keep these, so an administrator sets them in Gitea once for each repository:

| Setting | Value | Why |
|---|---|---|
| Merge styles of pull requests | Only "Create merge commit" | The [changelog draft](#prepare-a-release) misses a squash or a rebase |
| Protected tags | `v*`, which only the maintainer may push | A version tag starts a release |
| Maximum token permissions for Actions, only if they are customised here or for the owner | Releases: Write | Otherwise, creating the release fails with status 403 |

## In a new service

A service built from RMT starts its own history:

1. Set the version in `Cargo.toml` to `0.1.0`, run `cargo check`, then `make openapi`.
2. Replace `CHANGELOG.md` with your own. Its first section names the RMT version that the service started from:

   ```markdown
   # Changelog

   ## 0.1.0 - 2027-01-15

   Started from RMT 0.1.0.
   ```

3. Change the [repository settings](#repository-settings) in Gitea. A new repository allows every merge style and protects no tag.
