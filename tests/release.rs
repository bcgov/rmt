//! `scripts/check-release.sh` and `scripts/create-release.sh`, which the release workflow runs for a
//! version tag. They run in a temporary clone of a temporary repository, against a fake GitHub.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const TOKEN: &str = "not-a-real-token";

const CARGO_TOML: &str = "[package]\nname = \"sample\"\nversion = \"0.2.0\"\n";

const CHANGELOG: &str = "# Changelog

## 0.2.0 - 2026-02-01

### Added

- Something (#2)

## 0.1.0 - 2026-01-01

- The first version
";

/// A clone of a repository, with version 0.2.0 in both files. `main` is pushed, and no tag exists.
struct Checkout(PathBuf);

impl Checkout {
    /// `test` must be unique, because tests run in parallel.
    fn new(test: &str) -> Self {
        Self::with_changelog(test, CHANGELOG)
    }

    fn with_changelog(test: &str, changelog: &str) -> Self {
        let parent = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("release-{test}"));
        // What an earlier run left behind.
        let _ = fs::remove_dir_all(&parent);
        let path = parent.join("checkout");
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join("Cargo.toml"), CARGO_TOML).unwrap();
        fs::write(path.join("CHANGELOG.md"), changelog).unwrap();
        let checkout = Self(path);
        checkout.git(&["init", "--quiet", "--bare", "../origin.git"]);
        checkout.git(&["init", "--quiet"]);
        checkout.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        checkout.git(&["remote", "add", "origin", "../origin.git"]);
        checkout.git(&["add", "."]);
        checkout.commit("first commit");
        checkout.git(&["push", "--quiet", "origin", "main"]);
        checkout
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
            .env("GIT_CONFIG_NOSYSTEM", "1")
            // curl prefers the lower-case name.
            .env("NO_PROXY", "*")
            .env("no_proxy", "*");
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

    fn commit(&self, message: &str) {
        self.git(&["commit", "--quiet", "--allow-empty", "--message", message]);
    }

    fn head(&self) -> String {
        let output = self
            .command("git")
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Tags the current commit, and pushes the tag.
    fn tag(&self, tag: &str) {
        self.git(&["tag", tag]);
        self.git(&["push", "--quiet", "origin", tag]);
    }

    fn run(&self, script: &str, tag: &str, github: &MockServer) -> Output {
        let output = self
            .command("sh")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("scripts")
                    .join(script),
            )
            .arg(tag)
            .env("GITHUB_API_URL", github.uri())
            .env("GITHUB_REPOSITORY", "owner/sample")
            .env("GITHUB_TOKEN", TOKEN)
            .output()
            .unwrap();
        let text = format!("{output:?}");
        assert!(!text.contains(TOKEN), "{text}");
        output
    }

    fn check(&self, tag: &str, github: &MockServer) -> Output {
        self.run("check-release.sh", tag, github)
    }
}

/// A GitHub that answers whether v0.2.0 has a release with `status`.
async fn github(status: u16) -> MockServer {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/owner/sample/releases/tags/v0.2.0"))
        .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message": "an answer"})))
        .mount(&server)
        .await;
    server
}

fn assert_passes(output: &Output) {
    assert!(output.status.success(), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

/// The script fails and says `message`, and nothing else.
fn assert_fails(output: &Output, message: &str) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        format!("{message}\n")
    );
}

const NOT_ON_MAIN: &str = "The tag v0.2.0 is not on a commit of main. Delete it, and tag the merge \
                           commit of the release pull request.";

#[tokio::test]
async fn a_tag_on_main_without_a_release_passes() {
    let checkout = Checkout::new("passes");
    checkout.tag("v0.2.0");
    // A later merge does not matter.
    checkout.commit("another commit");
    checkout.git(&["push", "--quiet", "origin", "main"]);
    checkout.git(&["switch", "--quiet", "--detach", "v0.2.0"]);

    assert_passes(&checkout.check("v0.2.0", &github(404).await));
}

#[tokio::test]
async fn an_annotated_tag_passes() {
    let checkout = Checkout::new("annotated");
    checkout.git(&["tag", "--annotate", "--message", "Version", "v0.2.0"]);
    checkout.git(&["push", "--quiet", "origin", "v0.2.0"]);

    assert_passes(&checkout.check("v0.2.0", &github(404).await));
}

#[tokio::test]
async fn a_tag_that_does_not_agree_fails_before_any_request() {
    let checkout = Checkout::new("disagrees");
    let github = github(404).await;

    for (tag, message) in [
        (
            "v0.2.0-rc.1",
            "The tag `v0.2.0-rc.1` is not vX.Y.Z. For this version, it is v0.2.0.",
        ),
        (
            "v0.3.0",
            "The tag v0.3.0 does not agree with Cargo.toml and CHANGELOG.md, which have 0.2.0. \
             Tag this version v0.2.0.",
        ),
    ] {
        checkout.tag(tag);
        assert_fails(&checkout.check(tag, &github), message);
    }
    assert!(github.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_tag_on_a_branch_fails() {
    let checkout = Checkout::new("branch");
    checkout.git(&["switch", "--quiet", "--create", "topic"]);
    checkout.commit("not merged");
    checkout.tag("v0.2.0");

    assert_fails(&checkout.check("v0.2.0", &github(404).await), NOT_ON_MAIN);
}

/// It is in the history of `main`, but `main` was never at it, so nothing tested it as `main`. The
/// draft of the changelog would not find the tag either.
#[tokio::test]
async fn a_tag_on_a_commit_of_a_merged_pull_request_fails() {
    let checkout = Checkout::new("merged");
    checkout.git(&["switch", "--quiet", "--create", "topic"]);
    checkout.commit("part of a pull request");
    checkout.tag("v0.2.0");
    checkout.git(&["switch", "--quiet", "main"]);
    checkout.git(&["merge", "--quiet", "--no-ff", "--message", "merge", "topic"]);
    checkout.git(&["push", "--quiet", "origin", "main"]);
    checkout.git(&["switch", "--quiet", "--detach", "v0.2.0"]);

    assert_fails(&checkout.check("v0.2.0", &github(404).await), NOT_ON_MAIN);
}

/// Without the whole history, a tag on `main` could look as if it were not.
#[tokio::test]
async fn a_checkout_without_the_history_fails() {
    let checkout = Checkout::new("shallow");
    checkout.commit("second commit");
    checkout.git(&["push", "--quiet", "origin", "main"]);
    checkout.tag("v0.2.0");
    let origin = format!(
        "file://{}",
        checkout.0.with_file_name("origin.git").display()
    );
    checkout.git(&[
        "clone",
        "--quiet",
        "--depth=1",
        "--branch=main",
        &origin,
        "../shallow",
    ]);
    let shallow = Checkout(checkout.0.with_file_name("shallow"));

    assert_fails(
        &shallow.check("v0.2.0", &github(404).await),
        "This clone has only part of the history. Run `git fetch --unshallow` first.",
    );
}

/// A tag can be deleted, and pushed again after a fix, while a run for the old one is still going.
#[tokio::test]
async fn a_tag_that_was_deleted_or_moved_fails() {
    let checkout = Checkout::new("moved");
    checkout.tag("v0.2.0");
    let old = checkout.head();
    checkout.git(&["push", "--quiet", "--delete", "origin", "v0.2.0"]);
    let github = github(404).await;
    let message = format!(
        "The tag v0.2.0 is no longer on commit {old}, which this run checks. If it was pushed \
         again, use the run that this started."
    );

    assert_fails(&checkout.check("v0.2.0", &github), &message);

    checkout.commit("a fix");
    checkout.git(&["push", "--quiet", "origin", "main"]);
    checkout.git(&["push", "--quiet", "origin", "HEAD:refs/tags/v0.2.0"]);
    checkout.git(&["switch", "--quiet", "--detach", &old]);
    assert_fails(&checkout.check("v0.2.0", &github), &message);
}

const ALREADY_RELEASED: &str = "v0.2.0 already has a release, which was not changed. A published \
                                version is never reused: release the fix as a new version.";

#[tokio::test]
async fn a_tag_that_has_a_release_fails() {
    let checkout = Checkout::new("released");
    checkout.tag("v0.2.0");

    assert_fails(
        &checkout.check("v0.2.0", &github(200).await),
        ALREADY_RELEASED,
    );
}

/// An answer that says neither yes nor no must not count as no.
#[tokio::test]
async fn a_github_that_cannot_tell_fails() {
    let checkout = Checkout::new("cannot-tell");
    checkout.tag("v0.2.0");

    assert_fails(
        &checkout.check("v0.2.0", &github(500).await),
        "Cannot tell whether v0.2.0 has a release. GitHub answered with status 500:\n\
         {\"message\":\"an answer\"}",
    );
}

/// Answers the request that creates a release with `status`.
async fn answer_create(github: &MockServer, status: u16) {
    Mock::given(method("POST"))
        .and(path("/repos/owner/sample/releases"))
        .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message": "an answer"})))
        .mount(github)
        .await;
}

/// Creates the release of v0.2.0, and returns the body of the request.
async fn create(test: &str, changelog: &str) -> Value {
    let checkout = Checkout::with_changelog(test, changelog);
    checkout.tag("v0.2.0");
    let github = github(404).await;
    answer_create(&github, 201).await;

    let output = checkout.run("create-release.sh", "v0.2.0", &github);

    assert_passes(&output);
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "Created the release v0.2.0.\n"
    );
    let requests = github.received_requests().await.unwrap();
    let request = requests.last().unwrap();
    assert_eq!(request.headers["authorization"], format!("token {TOKEN}"));
    assert_eq!(request.headers["content-type"], "application/json");
    let mut body: Value = request.body_json().unwrap();
    // If the tag is deleted just before the request, GitHub creates it again, here.
    assert_eq!(body["target_commitish"], checkout.head());
    body.as_object_mut().unwrap().remove("target_commitish");
    body
}

#[tokio::test]
async fn the_release_has_the_tag_as_its_title_and_the_section_as_its_notes() {
    assert_eq!(
        create("create", CHANGELOG).await,
        json!({
            "tag_name": "v0.2.0",
            "name": "v0.2.0",
            "body": "## 0.2.0 - 2026-02-01\n\n### Added\n\n- Something (#2)",
        })
    );
}

#[tokio::test]
async fn notes_are_sent_as_they_are() {
    // The only section, so it ends with the file.
    let section = "## 0.2.0 - 2026-02-01

- \"Quotes\", 'single' ones, `$HOME`, $(echo no), \\n, C:\\dir\\ and 100 % & more
\t- A tab, and é → 🚀

```markdown
## Not a heading
```";

    let release = create("literal", &format!("# Changelog\n\n{section}\n\n")).await;

    assert_eq!(release["body"], section);
}

/// JSON does not allow them as they are, and nobody can see them in the changelog.
#[tokio::test]
async fn control_characters_are_left_out_of_the_notes() {
    let section = "## 0.2.0 - 2026-02-01\n\n- A \u{1b}[1mpasted\u{1b}[0m title\u{8} (#2)";

    let release = create("control", section).await;

    assert_eq!(
        release["body"],
        "## 0.2.0 - 2026-02-01\n\n- A [1mpasted[0m title (#2)"
    );
}

#[tokio::test]
async fn nothing_is_created_for_a_tag_that_cannot_be_released() {
    let checkout = Checkout::new("not-created");
    checkout.tag("v0.2.0");
    let github = github(200).await;

    assert_fails(
        &checkout.run("create-release.sh", "v0.2.0", &github),
        ALREADY_RELEASED,
    );
    let requests = github.received_requests().await.unwrap();
    assert!(
        requests.iter().all(|request| request.method == "GET"),
        "{requests:?}"
    );
}

/// Another run created it after the check. GitHub refuses the request, and changes nothing.
#[tokio::test]
async fn a_release_created_in_the_meantime_fails() {
    let checkout = Checkout::new("meantime");
    checkout.tag("v0.2.0");
    let github = github(404).await;
    let answer = json!({
        "message": "Validation Failed",
        "errors": [{"resource": "Release", "code": "already_exists", "field": "tag_name"}],
    });
    Mock::given(method("POST"))
        .and(path("/repos/owner/sample/releases"))
        .respond_with(ResponseTemplate::new(422).set_body_json(answer))
        .mount(&github)
        .await;

    assert_fails(
        &checkout.run("create-release.sh", "v0.2.0", &github),
        ALREADY_RELEASED,
    );
}

#[tokio::test]
async fn a_release_that_github_refuses_fails() {
    // 422 has more than one meaning. This one does not say that the release exists.
    for status in [403, 422] {
        let checkout = Checkout::new(&format!("refused-{status}"));
        checkout.tag("v0.2.0");
        let github = github(404).await;
        answer_create(&github, status).await;

        assert_fails(
            &checkout.run("create-release.sh", "v0.2.0", &github),
            &format!(
                "The release v0.2.0 was not created. GitHub answered with status {status}:\n\
                 {{\"message\":\"an answer\"}}"
            ),
        );
    }
}
