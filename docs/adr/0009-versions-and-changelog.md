# Version at 0.x as Cargo does, support one version, and draft notes from Git history

RMT and the services built from it follow Semantic Versioning, with the rules in the [README](../../README.md#releases). At `0.x`, a [breaking change](../../GLOSSARY.md) raises the middle number, and everything else, features included, raises the last one. Cargo reads `0.x` versions this way, and it gives the middle number one meaning: there is something to read before an upgrade. If features raised it too, a user could not tell from the version whether anything broke.

Only the latest version gets fixes. A service starts from a copy of the template rather than depending on it, so it takes over a change by hand, whichever version the change is in. Fixing older versions would need release branches and backports, which nothing asks for.

The draft of the notes comes from the titles of merged pull requests, which the merge commits in the local history hold together with their numbers. A person then edits it.

## Considered Options

- **A tool such as git-cliff**: does more than is needed, and every developer of every service would have to install it and keep its configuration.
- **Gitea's API**: has the titles, but needs a network and a token, and ties the draft to one host.
- **Every commit**: some commits fix a feature within its own pull request, so the notes would report fixes of things that nobody had.

## Consequences

- Pull requests must be merged with a merge commit. A squash or a rebase leaves no merge commit for the draft to find.
- The titles decide where an entry goes, so a breaking change without `!` in its title is filed wrongly. No tool can detect that: a reviewer has to.
- At `0.x`, the version does not say whether a release added a feature.
