//! `scripts/check-changelog.sh`, which checks that `CHANGELOG.md`, `Cargo.toml` and a version tag
//! agree.

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

/// Version 0.2.0. The other `version` is not the package's, although it comes first.
const CARGO_TOML: &str = r#"[dependencies.other]
version = "9.9.9"

[package]
name = "sample"
version = "0.2.0"
"#;

const CHANGELOG: &str = "# Changelog

## 0.2.0 - 2026-02-01

### Added

- Something (#2)

## 0.1.0 - 2026-01-01

- The first version
";

/// An empty directory for one test. `test` must be unique, because tests run in parallel.
fn directory(test: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("changelog-{test}"));
    // What an earlier run left behind.
    let _ = fs::remove_dir_all(&path);
    fs::create_dir(&path).unwrap();
    path
}

/// Runs the script in `directory`.
fn run(directory: &Path, arguments: &[&str]) -> Output {
    Command::new("sh")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/scripts/check-changelog.sh"
        ))
        .args(arguments)
        .current_dir(directory)
        .output()
        .unwrap()
}

/// Runs the script on `CARGO_TOML` and `changelog`.
fn check(test: &str, changelog: &str, arguments: &[&str]) -> Output {
    let directory = directory(test);
    fs::write(directory.join("Cargo.toml"), CARGO_TOML).unwrap();
    fs::write(directory.join("CHANGELOG.md"), changelog).unwrap();
    run(&directory, arguments)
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

#[test]
fn matching_versions_pass() {
    assert_passes(&check("matching", CHANGELOG, &[]));
}

#[test]
fn a_different_version_fails() {
    let changelog = "## 0.1.0 - 2026-01-01\n";

    assert_fails(
        &check("different", changelog, &[]),
        "CHANGELOG.md: the newest section is for 0.1.0, but Cargo.toml has 0.2.0. Add a section \
         for 0.2.0 at the top, or set the version in Cargo.toml to 0.1.0.",
    );
}

#[test]
fn a_changelog_without_a_version_section_fails() {
    for (test, changelog) in [("empty", ""), ("title-only", "# Changelog\n\n### Added\n")] {
        assert_fails(
            &check(test, changelog, &[]),
            "CHANGELOG.md: there is no version section. Add one headed `## 0.2.0 - YYYY-MM-DD`.",
        );
    }
}

#[test]
fn a_missing_changelog_fails() {
    let directory = directory("missing");
    fs::write(directory.join("Cargo.toml"), CARGO_TOML).unwrap();

    assert_fails(
        &run(&directory, &[]),
        "CHANGELOG.md: there is no version section. Add one headed `## 0.2.0 - YYYY-MM-DD`.",
    );
}

#[test]
fn a_newest_heading_without_a_version_and_date_fails() {
    for (test, heading) in [
        ("unreleased", "## Unreleased"),
        ("no-date", "## 0.2.0"),
        ("brackets", "## [0.2.0] - 2026-02-01"),
        ("short-version", "## 0.2 - 2026-02-01"),
        ("prerelease", "## 0.2.0-rc.1 - 2026-02-01"),
        ("trailing-text", "## 0.2.0 - 2026-02-01 (yanked)"),
    ] {
        assert_fails(
            &check(test, &format!("{heading}\n\n{CHANGELOG}"), &[]),
            &format!(
                "CHANGELOG.md: the newest section is headed `{heading}`. Head it \
                 `## 0.2.0 - YYYY-MM-DD`."
            ),
        );
    }
}

#[test]
fn a_todo_in_the_newest_section_fails() {
    let changelog = "## 0.2.0 - 2026-02-01

### Breaking changes

- Something (#2). TODO: say what to do.
- Another (#3)

TODO: move or delete:

## 0.1.0 - 2026-01-01
";

    assert_fails(
        &check("todo", changelog, &[]),
        "CHANGELOG.md: the section for 0.2.0 still has a TODO. Do what each one asks, then remove \
         it:\nline 5: - Something (#2). TODO: say what to do.\nline 8: TODO: move or delete:",
    );
}

#[test]
fn a_todo_in_an_older_section_passes() {
    let changelog = format!("{CHANGELOG}- TODO\n");

    assert_passes(&check("old-todo", &changelog, &[]));
}

#[test]
fn a_tag_that_agrees_passes() {
    assert_passes(&check("tag", CHANGELOG, &["v0.2.0"]));
}

#[test]
fn a_tag_that_is_not_v_and_three_numbers_fails() {
    for (index, tag) in [
        "",
        "0.2.0",
        "v0.2",
        "v0.2.0-rc.1",
        "v0.2.0.1",
        "V0.2.0",
        "v0.2.0 ",
        "refs/tags/v0.2.0",
    ]
    .into_iter()
    .enumerate()
    {
        assert_fails(
            &check(&format!("malformed-tag-{index}"), CHANGELOG, &[tag]),
            &format!("The tag `{tag}` is not vX.Y.Z. For this version, it is v0.2.0."),
        );
    }
}

#[test]
fn a_tag_for_another_version_fails() {
    assert_fails(
        &check("other-tag", CHANGELOG, &["v0.1.0"]),
        "The tag v0.1.0 does not agree with Cargo.toml and CHANGELOG.md, which have 0.2.0. Tag \
         this version v0.2.0.",
    );
}

/// What makes `make test` fail when the repository's own files disagree.
#[test]
fn the_repository_passes() {
    assert_passes(&run(Path::new(env!("CARGO_MANIFEST_DIR")), &[]));
}

#[test]
fn a_heading_in_a_code_block_does_not_end_the_newest_section() {
    for (index, (open, close)) in [
        ("```markdown", "```"),
        ("  ~~~", "  ~~~"),
        // A longer fence, around an example that has a fence of its own.
        ("````markdown\n```", "```\n````"),
    ]
    .into_iter()
    .enumerate()
    {
        let section = format!("## 0.2.0 - 2026-02-01\n\n{open}\n## Example\n{close}\n");
        let changelog = format!("{section}\n## 0.1.0 - 2026-01-01\n\n- TODO\n");
        assert_passes(&check(&format!("fence-{index}"), &changelog, &[]));

        let changelog = format!("{section}TODO\n");
        let output = check(&format!("fence-todo-{index}"), &changelog, &[]);
        assert_eq!(output.status.code(), Some(1), "{open:?}: {output:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).ends_with(": TODO\n"),
            "{open:?}: {output:?}"
        );
    }
}

#[test]
fn a_heading_in_a_code_block_is_not_the_newest() {
    let changelog = format!("```\n## Example\n```\n\n{CHANGELOG}");

    assert_passes(&check("fence-first", &changelog, &[]));
}

/// Markdown also reads these as headings, so they must not be passed over.
#[test]
fn a_newest_heading_with_other_spacing_fails() {
    for (test, heading) in [
        ("tab", "##\t0.3.0 - 2026-03-01"),
        ("indented", "  ## 0.3.0 - 2026-03-01"),
        ("bare", "##"),
    ] {
        assert_fails(
            &check(test, &format!("{heading}\n\n{CHANGELOG}"), &[]),
            &format!(
                "CHANGELOG.md: the newest section is headed `{heading}`. Head it \
                 `## 0.2.0 - YYYY-MM-DD`."
            ),
        );
    }
}

#[test]
fn other_ways_to_write_the_version_in_cargo_toml_are_read() {
    for (test, cargo_toml) in [
        ("comment", "[package] # About\nversion = \"0.2.0\" # Next\n"),
        ("single-quotes", "[package]\nversion = '0.2.0'\n"),
        ("indented", "  [package]\n  version=\"0.2.0\"\n"),
    ] {
        let directory = directory(test);
        fs::write(directory.join("Cargo.toml"), cargo_toml).unwrap();
        fs::write(directory.join("CHANGELOG.md"), CHANGELOG).unwrap();

        assert_passes(&run(&directory, &[]));
    }
}

#[test]
fn a_cargo_toml_without_a_version_of_its_own_fails() {
    let directory = directory("workspace-version");
    fs::write(
        directory.join("Cargo.toml"),
        "[package]\nversion.workspace = true\n",
    )
    .unwrap();
    fs::write(directory.join("CHANGELOG.md"), CHANGELOG).unwrap();

    assert_fails(
        &run(&directory, &[]),
        "Cargo.toml: cannot read the version. Set `version = \"X.Y.Z\"` in [package].",
    );
}
