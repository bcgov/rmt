//! `scripts/draft-changelog.sh`, which `make changelog` runs to add a section to `CHANGELOG.md`.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

const CARGO_TOML: &str = "[package]\nname = \"sample\"\nversion = \"0.2.0\"\n";

const CHANGELOG: &str = "# Changelog

What changed.

## 0.1.0 - 2026-01-01

- The first version
";

/// A temporary Git repository, with version 0.2.0 in `Cargo.toml` and 0.1.0 in `CHANGELOG.md`.
struct Repository(PathBuf);

impl Repository {
    /// `test` must be unique, because tests run in parallel.
    fn new(test: &str) -> Self {
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("draft-{test}"));
        // What an earlier run left behind.
        let _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        let repository = Self(path);
        repository.write("Cargo.toml", CARGO_TOML);
        repository.write("CHANGELOG.md", CHANGELOG);
        repository.git(&["init", "--quiet"]);
        repository.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        repository.git(&["add", "."]);
        repository.git(&["commit", "--quiet", "--message", "first commit"]);
        repository
    }

    /// A command that sees only this repository, not the one around it or the user's settings.
    fn command(&self, program: &str) -> Command {
        let mut command = Command::new(program);
        command
            .current_dir(&self.0)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_CEILING_DIRECTORIES", env!("CARGO_TARGET_TMPDIR"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1");
        for role in ["AUTHOR", "COMMITTER"] {
            command
                .env(format!("GIT_{role}_NAME"), "Test")
                .env(format!("GIT_{role}_EMAIL"), "test@example.invalid");
        }
        command
    }

    fn git(&self, arguments: &[&str]) {
        let output = self.command("git").args(arguments).output().unwrap();
        assert!(output.status.success(), "{arguments:?}: {output:?}");
    }

    /// Merges a branch with one commit, with the message that Gitea wrote, before the move to
    /// GitHub.
    fn merge(&self, number: u32, title: &str) {
        self.merge_with(&format!(
            "Merge pull request '{title}' (#{number}) from feat/{number}-slug into main\n\n\
             Reviewed-on: https://gitea.example.invalid/owner/sample/pulls/{number}"
        ));
    }

    /// Merges a branch with one commit, with the message that GitHub writes.
    fn merge_on_github(&self, number: u32, title: &str) {
        self.merge_with(&format!(
            "Merge pull request #{number} from owner/feat/{number}-slug\n\n{title}"
        ));
    }

    fn merge_with(&self, message: &str) {
        self.git(&["switch", "--quiet", "--create", "topic"]);
        let commit = ["commit", "--quiet", "--allow-empty", "--message"];
        self.git(&[&commit[..], &["fix: a commit of the pull request"]].concat());
        self.git(&["switch", "--quiet", "main"]);
        self.git(&["merge", "--quiet", "--no-ff", "--message", message, "topic"]);
        self.git(&["branch", "--quiet", "--delete", "topic"]);
    }

    fn write(&self, file: &str, content: &str) {
        fs::write(self.0.join(file), content).unwrap();
    }

    fn changelog(&self) -> String {
        fs::read_to_string(self.0.join("CHANGELOG.md")).unwrap()
    }

    fn run(&self, script: &str) -> Output {
        self.command("sh")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("scripts")
                    .join(script),
            )
            .output()
            .unwrap()
    }

    /// Runs the script, and returns the changelog with today's date replaced by `TODAY`.
    fn draft(&self) -> String {
        let before = self.today();
        let output = self.run("draft-changelog.sh");
        assert!(output.status.success(), "{output:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        // The date can change while the script runs.
        self.changelog()
            .replace(&before, "TODAY")
            .replace(&self.today(), "TODAY")
    }

    fn today(&self) -> String {
        let output = self.command("date").arg("+%Y-%m-%d").output().unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// The script fails, says `message` and nothing else, and leaves the repository as it was.
    fn assert_fails(&self, message: &str) {
        let before = self.changelog();
        let output = self.run("draft-changelog.sh");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("{message}\n")
        );
        assert_eq!(self.changelog(), before);
    }
}

#[test]
fn titles_decide_the_part() {
    let repository = Repository::new("parts");
    repository.merge(2, "feat: add a thing");
    repository.merge(3, "fix(http): mend a thing");
    repository.merge(4, "feat!: rename a thing");
    repository.merge(5, "refactor(logs)!: drop a thing");
    repository.merge(6, "docs: explain a thing");
    repository.merge(7, "Update a thing");
    repository.merge(8, "feature: resemble a thing");

    assert_eq!(
        repository.draft(),
        "# Changelog

What changed.

## 0.2.0 - TODAY

### Breaking changes

- drop a thing (#5). TODO: say what to do.
- rename a thing (#4). TODO: say what to do.

### Added

- add a thing (#2)

### Fixed

- mend a thing (#3)

### Other

TODO: move each entry to a part above or delete it, then delete this part.

- feature: resemble a thing (#8)
- Update a thing (#7)
- docs: explain a thing (#6)

## 0.1.0 - 2026-01-01

- The first version
"
    );
}

#[test]
fn only_pull_requests_since_the_last_version_tag_are_listed() {
    let repository = Repository::new("since-tag");
    repository.merge(2, "feat: one");
    repository.git(&["tag", "v0.9.0"]);
    repository.merge(3, "feat: two");
    // Annotated, and higher than v0.9.0 as a version but not as text.
    repository.git(&["tag", "--annotate", "--message", "Version", "v0.10.0"]);
    repository.merge(4, "feat: three");
    // Not versions, and not on this branch.
    repository.git(&["tag", "v1"]);
    repository.git(&["tag", "v0.11.0-rc.1"]);
    repository.git(&["switch", "--quiet", "--create", "elsewhere"]);
    repository.git(&["commit", "--quiet", "--allow-empty", "--message", "other"]);
    repository.git(&["tag", "v3.0.0"]);
    repository.git(&["switch", "--quiet", "main"]);
    repository.merge(5, "feat: four");

    let changelog = repository.draft();

    assert!(
        changelog.contains("### Added\n\n- four (#5)\n- three (#4)\n\n## 0.1.0"),
        "{changelog}"
    );
}

#[test]
fn a_version_that_the_changelog_has_fails() {
    for (test, heading) in [
        ("has-version", "## 0.2.0 - 2026-02-01"),
        ("has-version-undated", "##\t[v0.2.0]"),
    ] {
        let repository = Repository::new(test);
        repository.merge(2, "feat: add a thing");
        // Not only the newest section counts.
        repository.write(
            "CHANGELOG.md",
            &format!("## 0.3.0 - 2026-03-01\n\n{heading}\n\n- Edited\n"),
        );

        repository.assert_fails(
            "CHANGELOG.md: line 3 already has a section for 0.2.0. Set the version in Cargo.toml \
             to the next one, or remove that section to draft it again.",
        );
    }
}

/// Such as a squash, which leaves no merge commit.
#[test]
fn no_merged_pull_requests_fails() {
    let repository = Repository::new("none");
    repository.assert_fails(
        "No merge commit of a pull request into main was found. Merge pull requests with a merge \
         commit, or write the section by hand.",
    );

    repository.merge(2, "feat: add a thing");
    repository.git(&["tag", "v0.1.0"]);
    repository.assert_fails(
        "No merge commit of a pull request into main was found since v0.1.0. Merge pull requests \
         with a merge commit, or write the section by hand.",
    );
}

#[test]
fn a_missing_changelog_fails() {
    let repository = Repository::new("missing");
    repository.merge(2, "feat: add a thing");
    fs::remove_file(repository.0.join("CHANGELOG.md")).unwrap();

    let output = repository.run("draft-changelog.sh");

    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        "CHANGELOG.md: there is no such file. Create it with the line `# Changelog`.\n"
    );
    assert!(!repository.0.join("CHANGELOG.md").exists());
}

/// It lacks older pull requests, so they would be left out without a word.
#[test]
fn a_shallow_clone_fails() {
    let repository = Repository::new("shallow-origin");
    repository.merge(2, "feat: one");
    repository.merge(3, "feat: two");
    let clone = Repository(repository.0.with_file_name("draft-shallow"));
    let _ = fs::remove_dir_all(&clone.0);
    let origin = format!("file://{}", repository.0.display());
    let path = clone.0.to_str().unwrap();
    repository.git(&["clone", "--quiet", "--depth", "2", &origin, path]);

    clone.assert_fails(
        "This clone has only part of the history. Run `git fetch --unshallow --tags` first.",
    );
}

#[test]
fn titles_are_kept_whole() {
    let repository = Repository::new("whole");
    for (number, title) in [
        (2, r#"fix: don't say "no" or 'yes'"#),
        (3, r"fix: keep \n, %s, $HOME, `code`, & and *"),
        (4, "fix: revert 'feat: a' (#1) from b into main"),
        (5, "fix: naïve: 日本"),
    ] {
        repository.merge(number, title);
    }

    let changelog = repository.draft();

    assert!(
        changelog.contains(
            r#"
- naïve: 日本 (#5)
- revert 'feat: a' (#1) from b into main (#4)
- keep \n, %s, $HOME, `code`, & and * (#3)
- don't say "no" or 'yes' (#2)
"#
        ),
        "{changelog}"
    );
}

/// A release branch can have merged `main` again, and a topic branch another topic branch.
#[test]
fn only_pull_requests_into_main_are_listed() {
    let repository = Repository::new("into-main");
    repository.merge(2, "feat: one");
    repository.git(&["switch", "--quiet", "--create", "release"]);
    repository.git(&["commit", "--quiet", "--allow-empty", "--message", "release"]);
    repository.git(&["switch", "--quiet", "main"]);
    repository.merge(3, "feat: two");
    repository.merge_with("Merge pull request 'feat: part' (#4) from part into feat/5-whole");
    repository.git(&["switch", "--quiet", "release"]);
    let message = "Merge branch 'main' into release";
    repository.git(&["merge", "--quiet", "--message", message, "main"]);

    let changelog = repository.draft();

    assert!(
        changelog.contains("TODAY\n\n### Added\n\n- two (#3)\n- one (#2)\n\n## 0.1.0"),
        "{changelog}"
    );
}

#[test]
fn a_changelog_without_a_version_gets_its_first() {
    for (test, before) in [
        ("first", "# Changelog\n\n```\n## Example\n```\n"),
        ("first-blank", "# Changelog\n\n```\n## Example\n```\n\n"),
        ("first-unended", "# Changelog\n\n```\n## Example\n```"),
    ] {
        let repository = Repository::new(test);
        repository.merge(2, "feat: add a thing");
        repository.write("CHANGELOG.md", before);

        assert_eq!(
            repository.draft(),
            "# Changelog\n\n```\n## Example\n```\n\n## 0.2.0 - TODAY\n\n### Added\n\n\
             - add a thing (#2)\n"
        );
    }
}

#[test]
fn a_draft_fails_the_check_while_it_has_a_todo() {
    for (test, title, todo) in [
        ("check-breaking", "feat!: rename", true),
        ("check-other", "docs: explain", true),
        ("check-added", "feat: add", false),
    ] {
        let repository = Repository::new(test);
        repository.merge(2, title);
        repository.draft();

        let output = repository.run("check-changelog.sh");

        assert_eq!(output.status.success(), !todo, "{output:?}");
        let message = "the section for 0.2.0 still has a TODO";
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.contains(message), todo, "{output:?}");
    }
}

#[test]
fn merges_of_github_and_gitea_are_both_listed() {
    let repository = Repository::new("github");
    repository.merge(2, "feat: from Gitea");
    repository.merge_on_github(3, "feat(http)!: from GitHub");
    let long = "word ".repeat(40) + "end";
    repository.merge_on_github(4, &format!("fix: {long}"));
    repository.merge_on_github(5, r#"feat: don't say "no" (#1) from b into main"#);
    // With a description, or edited so that nothing says the title.
    repository.merge_on_github(6, "fix: described\n\nfeat: not a title\n\nMore.");
    repository.merge_with("Merge pull request #7 from owner/untitled");

    let changelog = repository.draft();

    assert!(
        changelog.contains(&format!(
            "### Breaking changes\n\n- from GitHub (#3). TODO: say what to do.\n\n\
             ### Added\n\n- don't say \"no\" (#1) from b into main (#5)\n- from Gitea (#2)\n\n\
             ### Fixed\n\n- described (#6)\n- {long} (#4)\n\n\
             ### Other\n\nTODO: move each entry to a part above or delete it, then delete this \
             part.\n\n- Merge pull request #7 from owner/untitled\n\n## 0.1.0"
        )),
        "{changelog}"
    );
}

/// Whoever merges can edit the message, and the pull request must not be lost.
#[test]
fn merges_with_another_message_are_listed_to_sort_out() {
    let repository = Repository::new("edited-message");
    repository.merge(2, "feat: one");
    repository
        .merge_with("Merge pull request 'feat: two' (#3) from feat/3-slug into main (hotfix)");
    repository.merge_with("feat: three (#4)");
    repository.merge_with("Merge branch 'feat/5-slug' with four (#5)");
    repository.merge_with("Merge remote-tracking branch 'origin/main' with five (#6)");

    let changelog = repository.draft();

    assert!(
        changelog.contains(
            "### Added\n\n- one (#2)\n\n### Other\n\nTODO: move each entry to a part above or \
             delete it, then delete this part.\n\n\
             - Merge remote-tracking branch 'origin/main' with five (#6)\n\
             - Merge branch 'feat/5-slug' with four (#5)\n\
             - feat: three (#4)\n\
             - Merge pull request 'feat: two' (#3) from feat/3-slug into main (hotfix)\n\n## 0.1.0"
        ),
        "{changelog}"
    );
}

#[test]
fn any_type_and_scope_with_an_exclamation_mark_is_breaking() {
    let repository = Repository::new("breaking");
    repository.merge(2, "build-deps!: one");
    repository.merge(3, "ci2(a(b))!: two");
    repository.merge(4, "Feat(a, b/c)!: three");
    repository.merge(5, "fix(http::client)!: four (a): b");

    let changelog = repository.draft();

    assert!(
        changelog.contains(
            "### Breaking changes\n\n- four (a): b (#5). TODO: say what to do.\n- three (#4). TODO: say what to do.\n- two (#3). TODO: say \
             what to do.\n- one (#2). TODO: say what to do.\n\n## 0.1.0"
        ),
        "{changelog}"
    );
}

#[test]
fn titles_are_utf_8_whatever_git_is_set_to_print() {
    let repository = Repository::new("encoding");
    repository.merge(2, "feat: naïve");
    repository.git(&["config", "i18n.logOutputEncoding", "ISO-8859-1"]);

    assert!(repository.draft().contains("- naïve (#2)\n"));
}

/// Their numbers belong to the fork.
#[test]
fn pull_requests_merged_in_a_fork_are_not_listed() {
    let repository = Repository::new("fork");
    repository.merge(2, "feat: one");
    repository.git(&["switch", "--quiet", "--create", "fork"]);
    repository.git(&["branch", "--quiet", "--force", "main", "HEAD"]);
    repository.git(&["switch", "--quiet", "main"]);
    repository.merge(900, "feat: merged in the fork");
    // `main` was the fork's until here. Now it is the upstream's again, which merges the fork's.
    repository.git(&["branch", "--quiet", "--move", "main", "forks-main"]);
    repository.git(&["branch", "--quiet", "--move", "fork", "main"]);
    repository.git(&["switch", "--quiet", "main"]);
    let message = "Merge pull request 'feat: two' (#3) from fork:main into main";
    repository.git(&[
        "merge",
        "--quiet",
        "--no-ff",
        "--message",
        message,
        "forks-main",
    ]);

    let changelog = repository.draft();

    assert!(
        changelog.contains("### Added\n\n- two (#3)\n- one (#2)\n\n## 0.1.0"),
        "{changelog}"
    );
}

#[test]
fn a_file_of_another_run_is_kept() {
    let repository = Repository::new("other-run");
    repository.merge(2, "feat: add a thing");
    repository.write("CHANGELOG.md.new", "Mine\n");

    repository.assert_fails(
        "CHANGELOG.md.new exists. Another run may be writing it. If none is, delete or move the \
         file.",
    );

    let kept = fs::read_to_string(repository.0.join("CHANGELOG.md.new")).unwrap();
    assert_eq!(kept, "Mine\n");
}

#[test]
fn runs_at_the_same_time_add_one_section() {
    let repository = Repository::new("concurrent");
    repository.merge(2, "feat: add a thing");
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/draft-changelog.sh");

    let runs: Vec<_> = (0..8)
        .map(|_| {
            let mut command = repository.command("sh");
            command.arg(script).stdout(Stdio::null());
            command.stderr(Stdio::null()).spawn().unwrap()
        })
        .collect();
    let succeeded = runs
        .into_iter()
        .filter_map(|mut run| run.wait().unwrap().success().then_some(()))
        .count();

    assert_eq!(succeeded, 1);
    assert_eq!(repository.changelog().matches("## 0.2.0").count(), 1);
    assert!(!repository.0.join("CHANGELOG.md.new").exists());
}

#[test]
fn a_code_block_that_is_not_closed_fails() {
    let repository = Repository::new("unclosed");
    repository.merge(2, "feat: add a thing");
    repository.write("CHANGELOG.md", "# Changelog\n\n```\nExample\n");

    repository.assert_fails(
        "CHANGELOG.md: the last code block is not closed, so a new section would be part of it. Close \
         it.",
    );
}

/// Whatever the merges are called, `main` is the branch of that name, or the remote one.
#[test]
fn a_release_branch_that_merged_main_lists_its_pull_requests() {
    for (test, remote, tracked) in [
        ("sync-local", None, false),
        ("sync-tracked", Some("upstream"), true),
        ("sync-untracked", Some("origin"), false),
    ] {
        let repository = Repository::new(test);
        repository.merge(2, "feat: one");
        repository.git(&["switch", "--quiet", "--create", "release"]);
        repository.git(&["commit", "--quiet", "--allow-empty", "--message", "release"]);
        repository.git(&["switch", "--quiet", "main"]);
        repository.merge(3, "feat: two");
        repository.git(&["switch", "--quiet", "release"]);
        let sync = ["merge", "--quiet", "--message", "Sync before release"];
        repository.git(&[&sync[..], &["main"]].concat());
        repository.git(&["switch", "--quiet", "main"]);
        repository.merge(4, "feat: not in the release branch");
        if let Some(remote) = remote {
            // The local `main` is behind, and only the remote one has everything.
            repository.git(&["update-ref", &format!("refs/remotes/{remote}/main"), "main"]);
            repository.git(&["reset", "--quiet", "--hard", "main~2"]);
        }
        if let (Some(remote), true) = (remote, tracked) {
            repository.git(&["config", &format!("remote.{remote}.url"), "/nowhere"]);
            let fetch = format!("+refs/heads/*:refs/remotes/{remote}/*");
            repository.git(&["config", &format!("remote.{remote}.fetch"), &fetch]);
            let upstream = format!("{remote}/main");
            repository.git(&["branch", "--quiet", "--set-upstream-to", &upstream]);
        }
        repository.git(&["switch", "--quiet", "release"]);

        let changelog = repository.draft();

        assert!(
            changelog.contains("TODAY\n\n### Added\n\n- two (#3)\n- one (#2)\n\n## 0.1.0"),
            "{test}: {changelog}"
        );
    }
}

/// Every release is tagged on `main`.
#[test]
fn a_version_tag_on_a_branch_is_not_the_last_release() {
    let repository = Repository::new("branch-tag");
    repository.git(&["tag", "v0.1.0"]);
    repository.merge(2, "feat: one");
    repository.git(&["switch", "--quiet", "--create", "release"]);
    repository.git(&["commit", "--quiet", "--allow-empty", "--message", "release"]);
    repository.git(&["tag", "v0.2.0"]);

    let changelog = repository.draft();

    assert!(
        changelog.contains("TODAY\n\n### Added\n\n- one (#2)\n\n## 0.1.0"),
        "{changelog}"
    );
}

/// Neither its pull requests nor its version tags are those of this repository.
#[test]
fn a_merged_fork_adds_only_its_own_pull_request() {
    let repository = Repository::new("fork-tag");
    repository.git(&["tag", "v0.1.0"]);
    repository.merge(2, "feat: one");
    repository.git(&["switch", "--quiet", "--create", "fork"]);
    let fork = "Merge pull request 'feat: in the fork' (#900) from topic into main";
    repository.git(&["switch", "--quiet", "--create", "topic"]);
    repository.git(&["commit", "--quiet", "--allow-empty", "--message", "topic"]);
    repository.git(&["switch", "--quiet", "fork"]);
    repository.git(&["merge", "--quiet", "--no-ff", "--message", fork, "topic"]);
    repository.git(&["tag", "v9.0.0"]);
    repository.git(&["switch", "--quiet", "main"]);
    let message = "Merge remote-tracking branch 'fork/main'";
    repository.git(&["merge", "--quiet", "--no-ff", "--message", message, "fork"]);

    let changelog = repository.draft();

    assert!(
        changelog.contains(
            "### Added\n\n- one (#2)\n\n### Other\n\nTODO: move each entry to a part above or \
             delete it, then delete this part.\n\n- Merge remote-tracking branch 'fork/main'\n\n\
             ## 0.1.0"
        ),
        "{changelog}"
    );
}

#[test]
fn a_first_version_is_added_after_a_code_block_in_a_list() {
    for (index, block) in [
        "1. Text\n\n   ```\n   code\n    ```\n",
        "- ```\n  code\n  ```\n",
    ]
    .into_iter()
    .enumerate()
    {
        let repository = Repository::new(&format!("first-list-{index}"));
        repository.merge(2, "feat: add a thing");
        let before = format!("# Changelog\n\n{block}");
        repository.write("CHANGELOG.md", &before);

        assert_eq!(
            repository.draft(),
            format!("{before}\n## 0.2.0 - TODAY\n\n### Added\n\n- add a thing (#2)\n")
        );
        let output = repository.run("check-changelog.sh");
        assert!(output.status.success(), "{output:?}");
    }
}
