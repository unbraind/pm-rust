//! Contract tests for the release pipeline in `.github/workflows/`.
//!
//! The four defects these tests lock out were all invisible to `cargo test`
//! on a working copy, because they lived entirely in workflow YAML or in the
//! relationship between a workflow and the repository's other pinned files:
//!
//! * **pm-rust-b9yi** — the release workflow pushed the version bump straight
//!   to protected `main` (`git push origin HEAD:main`), so GitHub rejected
//!   the push with `GH006` and `set -e` killed the job before the tag push:
//!   a partial release. The tag can only ever land after the protected merge.
//! * **pm-rust-wbvn** — the release job stamped the zero-padded git tag
//!   (`v2026.08.08`) verbatim into `Cargo.toml`, which Cargo rejects with
//!   `invalid leading zero in minor version number`, and it ran
//!   `just release-check` while installing only `just`.
//! * **pm-rust-cu3d** — workflow checkouts were depth-1 clones, so the
//!   identity audit walked almost no history (passing vacuously) and the
//!   changelog gate could not see the tag refs it derives its window from.
//! * **pm-rust-r9r2** — the release commit's GitHub Actions bot identity was
//!   missing from the approved allowlist, so the first release would have
//!   written a commit that this repository's own audit rejects on every
//!   subsequent run.
//! * **pm-rust-1ps2** — the changelog gate verified against whatever
//!   `CHANGELOG_DATE` happened to reach it, so a contributor who regenerated
//!   with a private override got a green gate locally and a red gate in CI
//!   with byte-identical inputs. The check now always verifies against the
//!   canonical pinned constant, and the release flow rewrites that constant
//!   before generating, so the committed state is self-consistent everywhere.
//!
//! The workflows themselves are parsed as YAML — not grepped as text — so the
//! assertions survive comment edits and reformatting but fail when any of the
//! structural guarantees above is reverted. Where a guarantee spans files
//! (the justfile's nightly, the in-tree toolchain pin, the identity
//! allowlist), both sides of the relationship are read from disk so the test
//! fails on a divergence in either direction.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use serde_yaml_ng::Value;

/// A boxed dynamic error used by these tests.
type BoxError = Box<dyn std::error::Error>;

/// One workflow step with the fields the contract tests inspect.
struct Step {
    /// The step's `name`, falling back to its `uses` action reference.
    label: String,
    /// The action the step `uses`, when it is a composite-action step.
    uses: Option<String>,
    /// The inline `run` script, when the step runs shell commands.
    run: Option<String>,
    /// The step's `with` mapping, when present.
    with: Option<Value>,
}

/// Reads a repository file, anchored at the crate manifest directory.
fn read_repo_file(relative: &str) -> Result<String, BoxError> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path)
        .map_err(|e| -> BoxError { format!("{}: {e}", path.display()).into() })
}

/// Parses a workflow file into a YAML value.
fn parse_workflow(relative: &str) -> Result<Value, BoxError> {
    serde_yaml_ng::from_str(&read_repo_file(relative)?)
        .map_err(|e| -> BoxError { format!("{relative}: {e}").into() })
}

/// Looks up a key in a YAML mapping value.
fn map_get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_mapping()?.get(Value::String(key.to_owned()))
}

/// Collects every job of a workflow with its ordered steps.
///
/// Step order is preserved because a YAML sequence is a list; the release
/// transaction tests depend on that ordering being observable.
fn workflow_jobs(workflow: &Value) -> Result<Vec<(String, Vec<Step>)>, BoxError> {
    let jobs = map_get(workflow, "jobs")
        .ok_or("workflow declares no jobs")?
        .as_mapping()
        .ok_or("jobs is not a mapping")?;
    let mut collected = Vec::new();
    for (key, job) in jobs {
        let job_name = key.as_str().ok_or("job key is not a string")?.to_owned();
        let steps_yaml = map_get(job, "steps")
            .ok_or_else(|| format!("job {job_name} declares no steps"))?
            .as_sequence()
            .ok_or_else(|| format!("job {job_name} steps is not a sequence"))?;
        let mut steps = Vec::new();
        let mut expanded = Vec::new();
        for step in steps_yaml {
            if map_get(step, "uses").and_then(Value::as_str) == Some("./.github/actions/rust-setup")
            {
                let action = parse_workflow(".github/actions/rust-setup/action.yml")?;
                let nested = map_get(&action, "runs")
                    .and_then(|runs| map_get(runs, "steps"))
                    .and_then(Value::as_sequence)
                    .ok_or("Rust setup composite declares no steps")?;
                expanded.extend(nested.iter().cloned());
            } else {
                expanded.push(step.clone());
            }
        }
        for step in &expanded {
            let uses = map_get(step, "uses")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let run = map_get(step, "run")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let with = map_get(step, "with").cloned();
            let label = map_get(step, "name")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| uses.clone())
                .unwrap_or_else(|| "<unnamed step>".to_owned());
            steps.push(Step {
                label,
                uses,
                run,
                with,
            });
        }
        collected.push((job_name, steps));
    }
    Ok(collected)
}

/// Returns the ordered steps of a single named job.
fn job_steps(workflow: &Value, job_name: &str) -> Result<Vec<Step>, BoxError> {
    workflow_jobs(workflow)?
        .into_iter()
        .find(|(name, _)| name == job_name)
        .map(|(_, steps)| steps)
        .ok_or_else(|| format!("job {job_name} not found").into())
}

/// Returns the `run` script of the step with the given name.
fn step_run<'a>(steps: &'a [Step], step_name: &str) -> Result<&'a str, BoxError> {
    steps
        .iter()
        .find(|step| step.label == step_name)
        .and_then(|step| step.run.as_deref())
        .ok_or_else(|| format!("step '{step_name}' has no run script").into())
}

/// Folds shell backslash continuations so each element is one logical command.
///
/// The release workflow already writes `git push` across continuation lines,
/// so scanning physical lines would let `git push \` followed by
/// `origin HEAD:main` pass every refspec check: the first physical line
/// carries no refspec and the second carries no `git push`. Folding first is
/// what keeps [`line_pushes_to_main`] from holding vacuously.
fn logical_lines(script: &str) -> Vec<String> {
    let mut folded: Vec<String> = Vec::new();
    let mut pending = String::new();
    for line in script.lines() {
        let trimmed = line.trim_end();
        if let Some(head) = trimmed.strip_suffix('\\') {
            pending.push_str(head);
            pending.push(' ');
            continue;
        }
        pending.push_str(trimmed);
        folded.push(std::mem::take(&mut pending));
    }
    if !pending.is_empty() {
        folded.push(pending);
    }
    folded
}

/// Whether one logical script line is a `git push` that writes to `main`
/// directly.
///
/// Matches both refspec forms (`HEAD:main`, `HEAD:refs/heads/main`) and the
/// bare branch-name form (`git push origin main`). Pushing `HEAD` to a
/// release branch or pushing a tag refspec is deliberately not a match.
/// Callers must pass output of [`logical_lines`], never a raw physical line.
fn line_pushes_to_main(line: &str) -> bool {
    if !line.contains("git push") {
        return false;
    }
    let tokens: Vec<&str> = line.split_whitespace().collect();
    tokens
        .iter()
        .any(|token| matches!(*token, "HEAD:main" | "HEAD:refs/heads/main"))
        || tokens.iter().any(|token| token.trim_matches('"') == "main")
}

/// Extracts the awk program that strips leading zeroes from a version.
///
/// Both the stamp step and the verify step embed the same `awk -F- '...'`
/// program; `None` means the step lost its conversion entirely.
fn leading_zero_awk_program(script: &str) -> Option<&str> {
    let marker = "awk -F- '";
    let start = script.find(marker)? + marker.len();
    let rest = &script[start..];
    let end = rest.find('\'')?;
    Some(&rest[..end])
}

/// Whether Cargo accepts a crate whose manifest carries the given version.
///
/// Runs the real `cargo verify-project` against a throwaway manifest, so the
/// tests assert Cargo's own version rules rather than a restatement of them.
fn cargo_accepts_version(version: &str) -> Result<bool, BoxError> {
    let dir = tempfile::tempdir()?;
    std::fs::create_dir_all(dir.path().join("src"))?;
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n")?;
    let manifest = format!(
        "[package]\nname = \"release-contract-probe\"\nversion = \"{version}\"\nedition = \"2021\"\n"
    );
    std::fs::write(dir.path().join("Cargo.toml"), manifest)?;
    let output = Command::new("cargo")
        .arg("verify-project")
        .arg("--manifest-path")
        .arg(dir.path().join("Cargo.toml"))
        .output()
        .map_err(|e| -> BoxError { format!("failed to run cargo: {e}").into() })?;
    Ok(output.status.success())
}

/// pm-rust-b9yi: no step in the release workflow may push directly to the
/// protected `main` branch.
///
/// `main` is protected across the fleet (required checks, enforce-admins,
/// required conversation resolution), so any such push is rejected with
/// `GH006` and `set -e` kills the job mid-transaction — the exact failure
/// that killed every daily release on 2026-08-10.
#[test]
fn release_workflow_never_pushes_to_protected_main() -> Result<(), BoxError> {
    let workflow = parse_workflow(".github/workflows/release.yml")?;
    for (job_name, steps) in workflow_jobs(&workflow)? {
        for step in &steps {
            let Some(run) = step.run.as_deref() else {
                continue;
            };
            let offending = offending_push_lines(run);
            assert!(
                offending.is_empty(),
                "job '{job_name}' step '{}' pushes directly to protected main, which branch protection rejects with GH006 (pm-rust-b9yi):\n  {}",
                step.label,
                offending.join("\n  ")
            );
        }
    }
    Ok(())
}

/// Every logical line of `script` that pushes directly to protected `main`.
///
/// The single scan path shared by the workflow contract and its own
/// regression test, so the two cannot disagree: if this stops folding
/// continuations, both fail.
fn offending_push_lines(script: &str) -> Vec<String> {
    logical_lines(script)
        .into_iter()
        .filter(|line| line_pushes_to_main(line))
        .collect()
}

/// pm-rust-b9yi: the push scanner must survive the continuation form the
/// release workflow already uses.
///
/// Without folding, `git push \\` and `origin HEAD:main` are two physical
/// lines and neither matches on its own — the first carries no refspec, the
/// second carries no `git push` — so the contract above would report a clean
/// workflow while it pushed straight to protected `main`. This test fails if
/// the fold is removed, which is the only thing that makes the guard real.
#[test]
fn split_push_to_main_is_still_detected() {
    let split = "git push \\\n  origin HEAD:main\n";
    assert!(
        !split.lines().any(line_pushes_to_main),
        "precondition: neither physical line matches on its own, which is why folding is required"
    );
    assert_eq!(
        offending_push_lines(split).len(),
        1,
        "the shared scan must expose a push to main written across continuation lines"
    );

    let branch = "git push \\\n  --force-with-lease=\"refs/heads/release:abc\" \\\n  origin \"HEAD:refs/heads/release\"\n";
    assert!(
        offending_push_lines(branch).is_empty(),
        "a folded push to a release branch must not be mistaken for a push to main"
    );

    let tag = "git push \\\n  origin \"refs/tags/v1.2.3\"\n";
    assert!(
        offending_push_lines(tag).is_empty(),
        "a folded tag push must not be mistaken for a push to main"
    );
}

/// Every history-dependent checkout defect in one job's steps.
///
/// Checks **every** `actions/checkout` step, not only the first: a job that
/// re-checks out the source after another step, or checks out a second
/// repository, would otherwise keep the contract green while the effective
/// working tree is shallow. An empty result means every checkout in the job
/// fetches full history and tags.
///
/// This is the single scan path shared by the workflow contract and its own
/// regression test, so the two cannot disagree.
fn shallow_checkout_problems(steps: &[Step]) -> Vec<String> {
    let checkouts: Vec<&Step> = steps
        .iter()
        .filter(|step| {
            step.uses
                .as_deref()
                .is_some_and(|uses| uses.starts_with("actions/checkout"))
        })
        .collect();
    if checkouts.is_empty() {
        return vec!["has no checkout step".to_owned()];
    }
    let mut problems = Vec::new();
    for checkout in checkouts {
        let with = checkout.with.as_ref();
        let fetch_depth = with
            .and_then(|with| map_get(with, "fetch-depth"))
            .and_then(Value::as_u64);
        let fetch_tags = with
            .and_then(|with| map_get(with, "fetch-tags"))
            .and_then(Value::as_bool);
        if fetch_depth != Some(0) {
            problems.push(format!(
                "checkout '{}' uses fetch-depth {fetch_depth:?}; a shallow clone makes the identity audit vacuous and breaks the changelog gate",
                checkout.label
            ));
        }
        if fetch_tags != Some(true) {
            problems.push(format!(
                "checkout '{}' sets no fetch-tags; pm-changelog --all-release-tags derives its release window from tag refs",
                checkout.label
            ));
        }
    }
    problems
}

/// pm-rust-cu3d: a second, shallower checkout in the same job must be caught.
///
/// The scan originally inspected only the first `actions/checkout` step, so a
/// job that re-checked out the source shallowly after its first full checkout
/// kept the contract green with the effective tree shallow. Reverting the scan
/// to the first step only makes this test fail.
#[test]
fn a_later_shallow_checkout_in_the_same_job_is_caught() {
    let deep = |label: &str| Step {
        label: label.to_owned(),
        uses: Some("actions/checkout@v7".to_owned()),
        run: None,
        with: serde_yaml_ng::from_str("fetch-depth: 0\nfetch-tags: true\n").ok(),
    };
    let shallow = Step {
        label: "re-checkout".to_owned(),
        uses: Some("actions/checkout@v7".to_owned()),
        run: None,
        with: serde_yaml_ng::from_str("fetch-depth: 1\nfetch-tags: true\n").ok(),
    };

    assert!(
        shallow_checkout_problems(&[deep("checkout")]).is_empty(),
        "a single full checkout must report no problem"
    );
    let problems = shallow_checkout_problems(&[deep("checkout"), shallow]);
    assert_eq!(
        problems.len(),
        1,
        "the later shallow checkout must be reported, got {problems:?}"
    );
    assert!(
        problems[0].contains("re-checkout"),
        "the report must name the offending step, got {problems:?}"
    );
    assert!(
        shallow_checkout_problems(&[]).len() == 1,
        "a job with no checkout at all is itself a problem"
    );
}

/// pm-rust-b9yi: the release transaction is ordered so the tag can only land
/// after `main` has already advanced through the protected PR merge.
///
/// The invariant, in the order the steps must appear: the merge step cannot
/// run after the verify step, the verify step cannot run after the tag push,
/// and the tag push cannot run after the GitHub release is created. Reversing
/// any pair reintroduces a state where the workflow tags or releases a
/// commit that protected `main` never accepted.
#[test]
fn release_tag_cannot_precede_the_protected_merge() -> Result<(), BoxError> {
    let workflow = parse_workflow(".github/workflows/release.yml")?;

    // The merge route needs pull-request write access and the tag push needs
    // contents write; the GH006 version of the workflow had neither.
    let permissions = map_get(&workflow, "permissions")
        .and_then(Value::as_mapping)
        .ok_or("release workflow declares no permissions mapping")?;
    assert_eq!(
        permissions
            .get(Value::String("contents".into()))
            .and_then(Value::as_str),
        Some("write"),
        "the tag push requires contents: write"
    );
    assert_eq!(
        permissions
            .get(Value::String("pull-requests".into()))
            .and_then(Value::as_str),
        Some("write"),
        "the protected-PR merge requires pull-requests: write"
    );

    let steps = job_steps(&workflow, "release")?;
    let index_of = |name: &str| -> Result<usize, BoxError> {
        steps
            .iter()
            .position(|step| step.label == name)
            .ok_or_else(|| -> BoxError { format!("release job lost its '{name}' step").into() })
    };
    let merge = index_of("Merge release metadata through protected PR")?;
    let verify = index_of("Verify merged release")?;
    let tag = index_of("Push release tag")?;
    let github_release = index_of("Create GitHub release")?;
    assert!(
        merge < verify && verify < tag && tag < github_release,
        "release transaction order must be merge({merge}) -> verify({verify}) -> tag({tag}) -> release({github_release}); the tag push may only run after the protected merge is verified (pm-rust-b9yi)"
    );

    // The tag step must be tag-only: it references a tag refspec and pushes
    // nothing else.
    let tag_run = step_run(&steps, "Push release tag")?;
    assert!(
        tag_run.contains("refs/tags/"),
        "Push release tag no longer pushes a tag refspec"
    );
    for line in tag_run.lines() {
        assert!(
            !line.contains("git push") || line.contains("refs/tags/"),
            "Push release tag must only push tag refspecs, never a branch:\n  {line}"
        );
    }
    Ok(())
}

/// pm-rust-wbvn (version half): the stamp step and the merged-release
/// verification must apply the same leading-zero-stripping conversion.
///
/// If the two copies drift, verification compares the padded tag form against
/// a stripped manifest (or the reverse) and rejects every release.
#[test]
fn stamp_and_verify_share_one_leading_zero_conversion() -> Result<(), BoxError> {
    let workflow = parse_workflow(".github/workflows/release.yml")?;
    let steps = job_steps(&workflow, "release")?;
    let stamp = leading_zero_awk_program(step_run(
        &steps,
        "Stamp crate version in Cargo.toml",
    )?)
    .ok_or("the stamp step lost its leading-zero strip; Cargo rejects padded versions (pm-rust-wbvn)")?;
    let verify = leading_zero_awk_program(step_run(&steps, "Verify merged release")?)
        .ok_or("the verify step lost its leading-zero strip; it would compare mismatched forms and reject every release (pm-rust-wbvn)")?;
    assert_eq!(
        stamp, verify,
        "the stamp and verify steps must convert the tag identically"
    );
    Ok(())
}

/// pm-rust-wbvn (version half, against real Cargo): the strip is necessary,
/// not cosmetic — Cargo itself must still reject the padded form the git tag
/// carries and accept the stripped form the workflow stamps.
#[test]
fn cargo_rejects_padded_versions_and_accepts_stripped_ones() -> Result<(), BoxError> {
    assert!(
        !cargo_accepts_version("2026.08.08")?,
        "Cargo accepts the padded form 2026.08.08; the strip and this contract can both be deleted"
    );
    assert!(
        cargo_accepts_version("2026.8.8")?,
        "Cargo rejects the stripped form 2026.8.8 the workflow stamps"
    );
    assert!(
        cargo_accepts_version("2026.8.8-2")?,
        "Cargo rejects the stripped suffixed form 2026.8.8-2 the workflow stamps on re-releases"
    );
    Ok(())
}

/// pm-rust-wbvn (version half, behavioural): runs the awk program extracted
/// from the live workflow YAML over representative tags and checks every
/// output against real Cargo.
///
/// Unix-only: it executes `awk`, which is not part of the Windows runner
/// image; the workflow itself only ever runs on `ubuntu-latest`.
#[cfg(unix)]
#[test]
fn workflow_awk_strips_padding_the_way_cargo_requires() -> Result<(), BoxError> {
    let workflow = parse_workflow(".github/workflows/release.yml")?;
    let steps = job_steps(&workflow, "release")?;
    let awk_program =
        leading_zero_awk_program(step_run(&steps, "Stamp crate version in Cargo.toml")?)
            .ok_or("the stamp step lost its leading-zero strip (pm-rust-wbvn)")?;

    let cases = [
        ("2026.08.08", "2026.8.8"),
        ("2026.12.05", "2026.12.5"),
        ("2026.8.8", "2026.8.8"),
        ("2026.8.8-2", "2026.8.8-2"),
    ];
    for (tag_version, expected) in cases {
        let dir = tempfile::tempdir()?;
        let input_path = dir.path().join("version.txt");
        std::fs::write(&input_path, tag_version)?;
        let output = Command::new("awk")
            .arg("-F-")
            .arg(awk_program)
            .arg(&input_path)
            .output()
            .map_err(|e| -> BoxError { format!("failed to run awk: {e}").into() })?;
        assert!(
            output.status.success(),
            "the workflow's awk program exited with {} on input {tag_version}",
            output.status
        );
        let converted = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert_eq!(
            converted, expected,
            "the workflow's conversion of {tag_version} produced {converted}"
        );
    }

    // On the padded inputs the direction matters: the converted form must be
    // accepted by Cargo while the padded form still is not.
    for padded in ["2026.08.08", "2026.12.05"] {
        let dir = tempfile::tempdir()?;
        let input_path = dir.path().join("version.txt");
        std::fs::write(&input_path, padded)?;
        let output = Command::new("awk")
            .arg("-F-")
            .arg(awk_program)
            .arg(&input_path)
            .output()
            .map_err(|e| -> BoxError { format!("failed to run awk: {e}").into() })?;
        let converted = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(
            cargo_accepts_version(&converted)?,
            "Cargo must accept the workflow's conversion of {padded} ({converted})"
        );
        assert!(
            !cargo_accepts_version(padded)?,
            "Cargo must still reject the padded tag form {padded}"
        );
    }
    Ok(())
}

/// pm-rust-wbvn (toolchain half): the release job must install every gate
/// tool the CI release-check job installs.
///
/// The release job may install a superset, never a subset: it runs the same
/// `just release-check` aggregate, so a missing tool there fails inside the
/// gate rather than before it — the exact failure this item records.
#[test]
fn release_job_installs_every_gate_tool_ci_installs() -> Result<(), BoxError> {
    let ci = parse_workflow(".github/workflows/ci-deep.yml")?;
    let release = parse_workflow(".github/workflows/release.yml")?;
    let ci_steps = job_steps(&ci, "release-check")?;
    let release_steps = job_steps(&release, "release")?;

    let tools_of = |steps: &[Step]| -> Result<BTreeSet<String>, BoxError> {
        let mut tools = BTreeSet::new();
        for step in steps {
            let Some(uses) = step.uses.as_deref() else {
                continue;
            };
            if !uses.starts_with("taiki-e/install-action") {
                continue;
            }
            let tool = step
                .with
                .as_ref()
                .and_then(|with| map_get(with, "tool"))
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    format!("install-action step '{}' declares no tool list", step.label)
                })?;
            for name in tool.split(',') {
                // This contract compares required tools; their version pins are checked separately.
                let name = name
                    .trim()
                    .split_once('@')
                    .map_or(name.trim(), |(name, _)| name);
                tools.insert(name.to_owned());
            }
        }
        Ok(tools)
    };
    let ci_tools = tools_of(&ci_steps)?;
    let release_tools = tools_of(&release_steps)?;
    assert!(
        !ci_tools.is_empty(),
        "the CI release-check job installs no taiki-e tools; this parity check would be vacuous"
    );
    for tool in &ci_tools {
        assert!(
            release_tools.contains(tool),
            "the release job runs `just release-check` but does not install `{tool}` (pm-rust-wbvn)"
        );
    }

    Ok(())
}

/// Check every quick/local nightly reference, including shell and JavaScript tokens.
fn assert_ci_nightly_pins(nightly: &str) -> Result<(), BoxError> {
    // Scan all tokens, including quoted shell/JS arguments and bare YAML values.
    let nightly_tokens = |source: &str| -> Vec<String> {
        source
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '-')
            .filter(|token| token.starts_with("nightly-"))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(
        nightly_tokens("+nightly-2026-08-06 'nightly-2026-08-06'\nnightly-2026-08-06"),
        vec!["nightly-2026-08-06"; 3]
    );
    for path in [
        ".github/workflows/ci.yml",
        "scripts/ci-targets.mts",
        ".github/scripts/setup-local-rust.sh",
        ".github/actions/rust-setup/action.yml",
    ] {
        let source = read_repo_file(path)?;
        let tokens = nightly_tokens(&source);
        assert!(!tokens.is_empty(), "{path} must retain a nightly pin");
        for token in tokens {
            assert_eq!(token, nightly, "{path} nightly must match the justfile");
        }
    }
    Ok(())
}

/// pm-rust-wbvn (toolchain half, pins): the toolchains both gate jobs install
/// must match the ones the repository itself pins.
///
/// This enforces the lockstep note recorded in `rust-toolchain.toml` ("nothing
/// enforces that today"): the stable channel both workflows install equals
/// the in-tree pin, and the nightly used for branch coverage equals the one
/// the justfile names. A divergence in either direction fails here instead of
/// inside a release job.
#[test]
fn workflow_toolchains_match_the_repository_pins() -> Result<(), BoxError> {
    let ci = parse_workflow(".github/workflows/ci-deep.yml")?;
    let release = parse_workflow(".github/workflows/release.yml")?;
    let ci_steps = job_steps(&ci, "release-check")?;
    let release_steps = job_steps(&release, "release")?;

    // The nightly that measures branch coverage is named by the justfile;
    // both workflows must install exactly it, with llvm-tools-preview.
    let justfile = read_repo_file("justfile")?;
    let mut nightlies = Vec::new();
    for line in justfile.lines() {
        // A justfile comment naming a superseded nightly must not count as a
        // second pin, or this assertion fails on a recipe that pins exactly one.
        if line.trim_start().starts_with('#') {
            continue;
        }
        if let Some(at) = line.find("+nightly-") {
            let rest = &line[at + 1..];
            let token = rest.split_whitespace().next().unwrap_or(rest);
            nightlies.push(token.to_owned());
        }
    }
    let unique_nightlies: BTreeSet<&str> = nightlies.iter().map(String::as_str).collect();
    assert_eq!(
        unique_nightlies.len(),
        1,
        "the justfile must pin exactly one nightly for coverage, found {unique_nightlies:?}"
    );
    let nightly = unique_nightlies
        .iter()
        .next()
        .copied()
        .ok_or("the justfile pins no nightly")?;

    assert_ci_nightly_pins(nightly)?;

    let toolchains_of = |steps: &[Step]| -> Result<Vec<(String, Vec<String>)>, BoxError> {
        let mut installed = Vec::new();
        for step in steps {
            let Some(uses) = step.uses.as_deref() else {
                continue;
            };
            if !uses.starts_with("dtolnay/rust-toolchain") {
                continue;
            }
            let with = step
                .with
                .as_ref()
                .ok_or_else(|| format!("toolchain step '{}' declares no with", step.label))?;
            let toolchain = map_get(with, "toolchain")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("toolchain step '{}' pins no toolchain", step.label))?;
            let components = map_get(with, "components")
                .and_then(Value::as_str)
                .map(|list| {
                    list.split(',')
                        .map(|component| component.trim().to_owned())
                        .collect()
                })
                .unwrap_or_default();
            installed.push((toolchain.to_owned(), components));
        }
        Ok(installed)
    };
    for (workflow_name, steps) in [("ci-deep.yml", &ci_steps), ("release.yml", &release_steps)] {
        let installed = toolchains_of(steps)?;
        assert!(
            installed.iter().any(|(toolchain, components)| {
                toolchain == nightly && components.iter().any(|c| c == "llvm-tools-preview")
            }),
            "{workflow_name} must install {nightly} with llvm-tools-preview: `just release-check` measures branch coverage with it"
        );
    }

    // Stable lockstep with the in-tree toolchain pin.
    let toolchain_file = read_repo_file("rust-toolchain.toml")?;
    let channel = toolchain_file
        .lines()
        .find_map(|line| line.strip_prefix("channel = "))
        .ok_or("rust-toolchain.toml declares no channel")?
        .trim()
        .trim_matches('"');
    for (workflow_name, steps) in [("ci-deep.yml", &ci_steps), ("release.yml", &release_steps)] {
        let installed = toolchains_of(steps)?;
        assert!(
            installed.iter().any(|(toolchain, components)| {
                toolchain == channel
                    && components.iter().any(|c| c == "clippy")
                    && components.iter().any(|c| c == "rustfmt")
            }),
            "{workflow_name} must install stable {channel} with clippy and rustfmt, matching rust-toolchain.toml"
        );
    }
    Ok(())
}

/// pm-rust-cu3d: every workflow job that runs the identity audit or the
/// changelog gate must check out the complete history with tag refs.
///
/// A depth-1 clone makes the audit pass without inspecting history and makes
/// `pm-changelog --all-release-tags` fail with `E_MISSING_TAG_HISTORY`.
#[test]
fn auditing_and_changelog_jobs_checkout_full_history() -> Result<(), BoxError> {
    let workflow_names = [
        ".github/workflows/ci.yml",
        ".github/workflows/ci-deep.yml",
        ".github/workflows/release.yml",
    ];
    for workflow_name in workflow_names {
        let workflow = parse_workflow(workflow_name)?;
        for (job_name, steps) in workflow_jobs(&workflow)? {
            let needs_history = steps.iter().any(|step| {
                step.run.as_deref().is_some_and(|run| {
                    run.contains("cargo test")
                        || run.contains("release-check")
                        || run.contains("pm-changelog")
                })
            });
            if !needs_history {
                continue;
            }
            let problems = shallow_checkout_problems(&steps);
            assert!(
                problems.is_empty(),
                "{workflow_name} job {job_name} runs history-dependent gates but {} (pm-rust-cu3d)",
                problems.join("; ")
            );
        }
    }
    Ok(())
}

/// pm-rust-r9r2: every commit identity the release workflow configures must
/// be allowlisted, and the allowlist must carry the justification comment.
#[test]
fn release_commit_identity_is_allowlisted_and_justified() -> Result<(), BoxError> {
    let allowlist_raw = read_repo_file(".github/approved-git-identities.txt")?;
    let allowlist: BTreeSet<&str> = allowlist_raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect();

    let workflow = parse_workflow(".github/workflows/release.yml")?;
    let steps = job_steps(&workflow, "release")?;
    let mut configured = Vec::new();
    for step in &steps {
        let Some(run) = step.run.as_deref() else {
            continue;
        };
        for line in logical_lines(run) {
            // `git config user.email`, its --global/--local/--system forms, and
            // `git -c user.email=` all set the identity the release commit is
            // authored with. Matching only the bare form would let a scoped
            // form introduce an unallowlisted identity with this test green.
            let trimmed = line.trim();
            let email = ["git config user.email ", "git -c user.email="]
                .iter()
                .find_map(|prefix| trimmed.strip_prefix(prefix))
                .or_else(|| {
                    let rest = trimmed.strip_prefix("git config ")?;
                    ["--global ", "--local ", "--system "]
                        .iter()
                        .find_map(|scope| rest.strip_prefix(scope))
                        .and_then(|rest| rest.strip_prefix("user.email "))
                });
            if let Some(email) = email {
                let email = email
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_matches(|c| c == '"' || c == '\'');
                configured.push((step.label.clone(), email.to_owned()));
            }
        }
    }
    assert!(
        !configured.is_empty(),
        "the release job configures no commit identity; the release commit would fall back to an uncontrolled default (pm-rust-r9r2)"
    );
    for (step_label, email) in &configured {
        assert!(
            allowlist.contains(email.as_str()),
            "release step '{step_label}' commits as {email}, which is not in approved-git-identities.txt; the identity audit would reject the release commit on every subsequent run (pm-rust-r9r2)"
        );
    }
    assert!(
        allowlist_raw
            .lines()
            .any(|line| line.trim_start().starts_with('#') && line.contains("release.yml")),
        "the allowlist must explain in a comment why the release workflow's bot identity is listed (pm-rust-r9r2)"
    );
    Ok(())
}

/// Extracts the body of one justfile recipe as its ordered, trimmed lines.
///
/// A recipe starts at a line whose first word is `name` followed by `:` (with
/// optional arguments before the colon) and spans every following line that is
/// indented deeper than the recipe header. Comment-only lines between recipes
/// are skipped so they cannot terminate or extend a body. `Err` means the
/// recipe is missing entirely, which every caller treats as a contract
/// failure rather than an empty body.
fn justfile_recipe_body(justfile: &str, name: &str) -> Result<Vec<String>, BoxError> {
    let mut lines = justfile.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') || trimmed.is_empty() {
            continue;
        }
        let header = trimmed.split(':').next().unwrap_or(trimmed);
        let recipe_name = header.split_whitespace().next().unwrap_or(header);
        if recipe_name != name || !trimmed.contains(':') {
            continue;
        }
        let mut body = Vec::new();
        for line in lines.by_ref() {
            let trimmed = line.trim_start();
            if trimmed.starts_with('#') && line.starts_with("    #") {
                body.push(trimmed.to_owned());
                continue;
            }
            if trimmed.is_empty() {
                continue;
            }
            if !line.starts_with(char::is_whitespace) {
                break;
            }
            body.push(trimmed.to_owned());
        }
        return Ok(body);
    }
    Err(format!("justfile declares no recipe '{name}'").into())
}

/// pm-rust-1ps2: the changelog gate must verify against the canonical pinned
/// date, never against whatever `CHANGELOG_DATE` a caller happened to set.
///
/// The pre-fix justfile forwarded the variable into the nested check process,
/// so `just CHANGELOG_DATE=X release-check` verified a different file than CI
/// verifies with byte-identical inputs — the local-green/CI-red divergence
/// this item records. Neither `changelog-check` nor `release-check` may carry
/// that forwarding anymore.
#[test]
fn changelog_check_verifies_against_the_canonical_date_only() -> Result<(), BoxError> {
    let justfile = read_repo_file("justfile")?;

    let check = justfile_recipe_body(&justfile, "changelog-check")?;
    assert!(
        !check.iter().any(|line| line.contains("CHANGELOG_DATE=")),
        "changelog-check must not forward a CHANGELOG_DATE override into the verification; that forwarding is the divergence channel (pm-rust-1ps2):\n  {}",
        check.join("\n  ")
    );
    assert!(
        check
            .iter()
            .any(|line| *line == "just changelog-full --check"),
        "changelog-check must verify through a fresh plain `just` process, got:\n  {}",
        check.join("\n  ")
    );

    let release = justfile_recipe_body(&justfile, "release-check")?;
    assert!(
        !release.iter().any(|line| line.contains("CHANGELOG_DATE=")),
        "release-check must not forward a CHANGELOG_DATE override either (pm-rust-1ps2)"
    );
    assert!(
        release.iter().any(|line| *line == "just changelog-check"),
        "release-check must end in the canonical changelog-check recipe"
    );

    // The helper itself must stay honest: a missing recipe is an error, not a
    // silently passing empty scan.
    assert!(
        justfile_recipe_body(&justfile, "no-such-recipe").is_err(),
        "a missing recipe must be reported as an error"
    );
    Ok(())
}

/// pm-rust-1ps2: the legitimate override channel survives — generation still
/// honors an explicit date, only verification ignores it.
///
/// If someone "fixes" the divergence by hardcoding the date into the
/// generation recipes too, a release can no longer stamp its own date and
/// this test fails.
#[test]
fn generation_recipes_still_honor_an_explicit_date_override() -> Result<(), BoxError> {
    let justfile = read_repo_file("justfile")?;
    for recipe in ["changelog", "changelog-full", "release-notes"] {
        let body = justfile_recipe_body(&justfile, recipe)?;
        assert!(
            body.iter().any(|line| line.contains("{{CHANGELOG_DATE}}")),
            "recipe '{recipe}' no longer passes {{CHANGELOG_DATE}} to pm-changelog; an explicit release date could not reach generation anymore"
        );
    }
    Ok(())
}

/// pm-rust-1ps2: the justfile must not read the wall clock anywhere.
///
/// A runtime-clock default would churn the heading date once per day and fail
/// the gate on every day after the first — strictly worse clock dependence
/// than the frozen constant. The date stays a visible pin in the justfile.
#[test]
fn the_justfile_never_reads_the_wall_clock() -> Result<(), BoxError> {
    let justfile = read_repo_file("justfile")?;
    let offenders: Vec<&str> = justfile
        .lines()
        .filter(|line| !line.trim_start().starts_with('#'))
        .filter(|line| line.contains("date +") || line.contains("%Y") || line.contains("$DATE"))
        .collect();
    assert!(
        offenders.is_empty(),
        "the justfile must derive no date from the clock, found:\n  {}",
        offenders.join("\n  ")
    );
    Ok(())
}

/// pm-rust-yilr: the changelog toolchain must pin the pm CLI/SDK build, not a
/// floating range, and explicitly request the complete workspace.
///
/// pm-changelog declares its SDK as a range, so an unpinned install can resolve
/// differently from CI. Modern SDKs also bound reads by default; both output
/// controls must be disabled explicitly so regeneration cannot silently omit
/// closed items. The justfile, CI and release share the tools locked in tools/changelog.
/// Proves `just release-check` cannot pass without the published CLI present.
///
/// The differential suites skip when no published Node CLI is discoverable, so a
/// release-check that merely runs `cargo test` proves nothing about conformance
/// while reporting success. Both halves are required: a guard that refuses to run
/// without a CLI, and `PM_RUST_REQUIRE_PUBLISHED_CLI` so the suites fail rather
/// than skip if one is somehow still not found.
#[test]
fn release_check_demands_the_published_cli() -> Result<(), BoxError> {
    let justfile = read_repo_file("justfile")?;
    let recipe = justfile
        .split_once("\nrelease-check: oracle-install")
        .ok_or("the justfile must define a release-check recipe")?
        .1;
    let body = recipe.split("\n\n").next().unwrap_or(recipe);
    assert!(
        body.contains("PM_NODE_CLI") && body.contains("test -f"),
        "release-check must refuse to run without a published pm CLI, or the differential suites skip and it passes vacuously"
    );
    assert!(
        body.contains("PM_RUST_REQUIRE_PUBLISHED_CLI=1 cargo"),
        "release-check must run cargo test with PM_RUST_REQUIRE_PUBLISHED_CLI=1 so the differential suites fail rather than skip"
    );
    Ok(())
}

#[test]
fn changelog_toolchain_pins_the_sdk_exactly() -> Result<(), BoxError> {
    let manifest: serde_json::Value =
        serde_json::from_str(&read_repo_file("tools/changelog/package.json")?)?;
    let lock: serde_json::Value =
        serde_json::from_str(&read_repo_file("tools/changelog/package-lock.json")?)?;
    for name in ["pm-changelog", "@unbrained/pm-cli"] {
        let version = manifest["dependencies"][name]
            .as_str()
            .ok_or_else(|| format!("tools/changelog must pin {name}"))?;
        assert!(
            version.split('.').count() == 3
                && version
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'.'),
            "{name} must be pinned exactly; a floating range resolves to latest and changes tracker reads (pm-rust-yilr): {version}"
        );
        assert_eq!(
            lock["packages"][format!("node_modules/{name}")]["version"].as_str(),
            Some(version),
            "the lockfile must install the pinned {name}"
        );
    }
    let updates = parse_workflow(".github/dependabot.yml")?;
    assert!(
        updates["updates"]
            .as_sequence()
            .is_some_and(|entries| entries.iter().any(|entry| {
                entry["package-ecosystem"].as_str() == Some("npm")
                    && entry["directory"].as_str() == Some("/tools/changelog")
                    && entry["groups"]["pm-toolchain"].is_mapping()
            })),
        "Dependabot must lift the changelog tools in the group that merges calendar versions unattended; an unwatched pin stayed three months behind"
    );

    let justfile = read_repo_file("justfile")?;
    let wrapper = read_repo_file("scripts/changelog.mts")?;
    assert!(
        justfile_recipe_body(&justfile, "_pm-changelog")?
            .iter()
            .any(|line| line == "node scripts/changelog.mts {{flags}}"),
        "the shared recipe must delegate to the npm-compatible wrapper"
    );
    assert!(
        wrapper.contains("'--pm-arg=--output-budget', '--pm-arg=unbounded'")
            && wrapper.contains("'--pm-arg=--output-limit', '--pm-arg=unbounded'"),
        "the shared pm-changelog recipe must request an unbounded, untruncated workspace read"
    );

    let workflow = parse_workflow(".github/workflows/release.yml")?;
    let mut generations = 0;
    for (job_name, steps) in workflow_jobs(&workflow)? {
        for step in &steps {
            let Some(run) = step.run.as_deref() else {
                continue;
            };
            for line in logical_lines(run) {
                assert!(
                    !line.contains("--package=pm-changelog"),
                    "{job_name} step '{}' must use the locked tools through scripts/changelog.mts:\n  {line}",
                    step.label
                );
                generations += usize::from(line.contains("node scripts/changelog.mts"));
            }
        }
    }
    assert_eq!(
        generations, 3,
        "the release generates, checks and renders its notes through the shared wrapper"
    );
    Ok(())
}

/// Gated tracker mutations must regenerate through the same recipe as local just.
#[test]
fn gated_tracker_changes_share_the_npm_changelog_wrapper() -> Result<(), BoxError> {
    let package: serde_json::Value =
        serde_json::from_str(&read_repo_file("tests/oracle/package.json")?)?;
    assert_eq!(
        package["scripts"]["changelog:full"],
        "node ../../scripts/changelog.mts full"
    );
    for (file, job, input) in [
        ("pm-github-sync.yml", "gated-sync", "post-import-script"),
        (
            "pm-github-closeout.yml",
            "gated-closeout",
            "post-closeout-script",
        ),
    ] {
        let workflow = parse_workflow(&format!(".github/workflows/{file}"))?;
        let inputs = &workflow["jobs"][job]["with"];
        assert_eq!(inputs["npm-project-dir"].as_str(), Some("tests/oracle"));
        assert_eq!(inputs[input].as_str(), Some("changelog:full"));
    }
    let justfile = read_repo_file("justfile")?;
    assert!(
        justfile_recipe_body(&justfile, "changelog-full")?
            .iter()
            .any(|line| line
                == "node scripts/changelog.mts full --date {{CHANGELOG_DATE}} {{extra}}"),
        "just and npm must share the full-generation wrapper"
    );
    Ok(())
}

/// pm-rust-1ps2: the release workflow must keep the canonical date and the
/// generated changelog in one atomic, self-consistent commit.
///
/// The generate step rewrites the justfile constant before generating and
/// proves the rewrite landed; both check invocations run plain because the
/// constant already names the release date; the commit step includes the
/// justfile so main never carries a heading date the constant disagrees with.
#[test]
fn release_workflow_keeps_the_pin_and_the_generation_atomic() -> Result<(), BoxError> {
    let workflow = parse_workflow(".github/workflows/release.yml")?;
    let steps = job_steps(&workflow, "release")?;

    let generate = step_run(&steps, "Generate changelog and release notes")?;
    assert!(
        generate.contains("sed -i \"s/^CHANGELOG_DATE := "),
        "the generate step must rewrite the canonical CHANGELOG_DATE constant before generating (pm-rust-1ps2)"
    );
    assert!(
        generate.contains("grep -qx \"CHANGELOG_DATE := "),
        "the generate step must verify the constant rewrite landed instead of trusting sed's exit code"
    );

    let checks = step_run(&steps, "Run release checks")?;
    assert_eq!(
        checks.trim(),
        "just release-check",
        "the release job must run the gate without a CHANGELOG_DATE override; the constant was pinned one step earlier (pm-rust-1ps2)"
    );

    let commit = step_run(&steps, "Commit release files")?;
    assert!(
        commit
            .lines()
            .any(|line| line.trim() == "git add Cargo.toml Cargo.lock CHANGELOG.md justfile"),
        "the release commit must include the justfile so the pinned date and the heading date land atomically (pm-rust-1ps2)"
    );

    let verify = step_run(&steps, "Verify merged release")?;
    assert!(
        verify.contains("just release-check") && !verify.contains("CHANGELOG_DATE="),
        "the merged-release verification must run the plain gate with no override (pm-rust-1ps2)"
    );
    Ok(())
}

/// CI parity, merge drivers and health must share the committed oracle closure.
#[test]
fn ci_pm_cli_pin_is_single_and_current() -> Result<(), BoxError> {
    let manifest: serde_json::Value =
        serde_json::from_str(&read_repo_file("tests/oracle/package.json")?)?;
    let lock: serde_json::Value =
        serde_json::from_str(&read_repo_file("tests/oracle/package-lock.json")?)?;
    let version = pm_rust::COMPATIBLE_PM_VERSION;
    assert_eq!(manifest["private"], true);
    assert_eq!(manifest["dependencies"]["@unbrained/pm-cli"], version);
    assert_eq!(lock["lockfileVersion"], 3);
    assert_eq!(
        lock["packages"][""]["dependencies"]["@unbrained/pm-cli"],
        version
    );
    let package = &lock["packages"]["node_modules/@unbrained/pm-cli"];
    assert_eq!(package["version"], version);
    assert_eq!(
        package["resolved"],
        format!("https://registry.npmjs.org/@unbrained/pm-cli/-/pm-cli-{version}.tgz")
    );
    assert!(
        package["integrity"]
            .as_str()
            .is_some_and(|value| value.starts_with("sha512-"))
    );
    let workflow = parse_workflow(".github/workflows/ci.yml")?;
    for (job_name, steps) in workflow_jobs(&workflow)? {
        if !steps
            .iter()
            .any(|step| step.label == "Resolve the published CLI package root")
        {
            assert!(!steps.iter().any(|step| {
                step.run
                    .as_deref()
                    .is_some_and(|run| run.contains("cargo test") || run.contains("ci-targets.mts"))
            }));
            continue;
        }
        let install = step_run(&steps, "Resolve the published CLI package root")?;
        assert!(
            install.contains("npm ci --prefix tests/oracle --ignore-scripts"),
            "{job_name} must install the committed lockfile"
        );
        assert!(
            install.contains("PM_NODE_CLI=$oracle_root")
                && install.contains(
                    "require('node:path').resolve('tests/oracle/node_modules/@unbrained/pm-cli')"
                ),
            "{job_name} must select the locked oracle"
        );
        for step in &steps {
            if let Some(run) = &step.run {
                assert!(
                    !run.contains("npm install -g")
                        && !run.contains("npm exec")
                        && !run.contains("--package=@unbrained/pm-cli"),
                    "{job_name} must never resolve another oracle"
                );
            }
        }
        if job_name == "policy" {
            for label in [
                "Install clone-local pm merge drivers",
                "Verify tracked pm project health",
            ] {
                assert!(step_run(&steps, label)?.starts_with("node tests/oracle/launch.mts "));
            }
        }
    }
    let dependabot: Value = serde_yaml_ng::from_str(&read_repo_file(".github/dependabot.yml")?)?;
    assert!(
        dependabot
            .get("updates")
            .and_then(Value::as_sequence)
            .ok_or("missing Dependabot updates")?
            .iter()
            .any(
                |update| update.get("package-ecosystem").and_then(Value::as_str) == Some("npm")
                    && update.get("directory").and_then(Value::as_str) == Some("/tests/oracle")
            )
    );
    Ok(())
}

/// Both package-manager entrypoints execute the unchanged native release gate.
#[test]
fn npm_and_bun_share_the_full_native_aggregate() -> Result<(), BoxError> {
    let package: serde_json::Value = serde_json::from_str(&read_repo_file("package.json")?)?;
    assert_eq!(package["scripts"]["release:check"], "just release-check");
    let workflow = parse_workflow(".github/workflows/ci-deep.yml")?;
    let jobs = map_get(&workflow, "jobs").ok_or("missing jobs")?;
    let release = map_get(jobs, "release-check").ok_or("missing release job")?;
    let matrix = map_get(
        map_get(release, "strategy").ok_or("missing strategy")?,
        "matrix",
    )
    .ok_or("missing matrix")?;
    let entries = map_get(matrix, "include")
        .and_then(Value::as_sequence)
        .ok_or("missing release matrix")?;
    for runtime in ["npm", "bun"] {
        assert!(
            entries
                .iter()
                .any(|entry| map_get(entry, "runtime").and_then(Value::as_str) == Some(runtime))
        );
    }
    let steps = job_steps(&workflow, "release-check")?;
    assert_eq!(
        step_run(&steps, "Run release:check aggregate gate")?,
        "${{ matrix.runtime }} run release:check"
    );
    Ok(())
}

/// Locates Cargo's active profile by its deps/build artifact directories, including custom profiles.
fn cargo_profile_directory(
    executable: &std::path::Path,
) -> Result<&std::path::Path, Box<dyn std::error::Error>> {
    executable
        .ancestors()
        .find_map(|path| {
            let name = path.file_name()?.to_str()?;
            if name == "deps" || name == "build" {
                path.parent()
            } else {
                None
            }
        })
        .ok_or_else(|| "Cargo profile directory".into())
}

/// Custom and cross-target profile names obey both stable and nightly artifact layouts.
#[test]
fn round7_custom_cargo_profile_paths() -> Result<(), Box<dyn std::error::Error>> {
    for executable in [
        "target/custom-check/deps/test-binary",
        "target/custom-check/build/pm-rust/hash/out/test-binary",
        "target/triple/custom-check/deps/test-binary",
    ] {
        let path = std::path::Path::new(executable);
        let expected = if executable.contains("triple") {
            "target/triple/custom-check"
        } else {
            "target/custom-check"
        };
        assert_eq!(
            cargo_profile_directory(path)?,
            std::path::Path::new(expected)
        );
    }
    assert!(cargo_profile_directory(std::path::Path::new("some/test-binary")).is_err());
    Ok(())
}

/// Finds this crate's build script across the stable and nightly Cargo artifact layouts.
fn own_build_scripts() -> Result<Vec<std::path::PathBuf>, Box<dyn std::error::Error>> {
    let executable = std::env::current_exe()?;
    build_scripts_for_executable(&executable)
}

/// Finds profile artifacts and adjacent host artifacts in Cargo cache directories.
fn build_scripts_for_executable(
    executable: &std::path::Path,
) -> Result<Vec<std::path::PathBuf>, Box<dyn std::error::Error>> {
    let profile = cargo_profile_directory(executable)?;
    let mut directories = std::collections::BTreeSet::from([profile.join("build")]);
    if let Some(parent) = profile.parent()
        && let Some(root) = parent
            .parent()
            .filter(|root| root.join("CACHEDIR.TAG").is_file())
        && let Some(name) = profile.file_name()
    {
        directories.insert(root.join(name).join("build"));
    }
    let mut folders = vec![];
    for directory in directories {
        let entries = match std::fs::read_dir(directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            if name == "pm-rust" {
                for hash in std::fs::read_dir(entry.path())? {
                    folders.push(hash?.path().join("out"));
                }
            } else if name.to_string_lossy().starts_with("pm-rust-") {
                folders.push(entry.path());
            }
        }
    }
    let suffix = std::env::consts::EXE_SUFFIX;
    Ok(folders
        .into_iter()
        .flat_map(|folder| {
            [
                folder.join(format!("build-script-build{suffix}")),
                folder.join(format!("build_script_build{suffix}")),
            ]
        })
        .filter(|path| path.is_file())
        .collect())
}

/// The actual build script reserves the MSVC stack and emits no linker option for other targets.
#[test]
fn build_script_stack_contract() -> Result<(), Box<dyn std::error::Error>> {
    let scripts = own_build_scripts()?;
    assert!(
        !scripts.is_empty(),
        "this crate's compiled build script must exist"
    );
    for script in scripts {
        for (target, expected) in [
            ("gnu", ""),
            ("msvc", "cargo:rustc-link-arg-bin=pm-rust=/STACK:8388608\n"),
        ] {
            let output = std::process::Command::new(&script)
                .env("CARGO_CFG_TARGET_ENV", target)
                .output()?;
            assert!(output.status.success());
            assert!(output.stderr.is_empty());
            assert_eq!(String::from_utf8(output.stdout)?, expected);
        }
    }
    Ok(())
}

/// Explicit-target layouts find host scripts even without a triple build directory.
#[test]
fn round14_host_build_script_discovery() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().join("custom-target-root");
    std::fs::create_dir_all(root.join("custom-check/build/pm-rust-hash"))?;
    std::fs::write(
        root.join("CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55
",
    )?;
    let script = root.join(format!(
        "custom-check/build/pm-rust-hash/build-script-build{}",
        std::env::consts::EXE_SUFFIX
    ));
    std::fs::write(&script, "fixture")?;
    assert_eq!(
        build_scripts_for_executable(&root.join("triple/custom-check/deps/test"))?,
        vec![script.clone()]
    );
    assert_eq!(
        build_scripts_for_executable(&root.join("custom-check/deps/test"))?,
        vec![script]
    );
    std::fs::create_dir_all(root.join("triple/custom-check/build"))?;
    // Cargo also writes a cache marker in the target-triple directory.
    std::fs::write(root.join("triple/CACHEDIR.TAG"), "cache marker")?;
    assert_eq!(
        build_scripts_for_executable(&root.join("triple/custom-check/deps/test"))?.len(),
        1
    );
    Ok(())
}

/// Required contexts fail closed when any shard or policy component fails or skips.
#[test]
fn quick_required_checks_aggregate_all_components() -> Result<(), BoxError> {
    let workflow = parse_workflow(".github/workflows/ci.yml")?;
    let events = map_get(&workflow, "on").ok_or("events")?;
    assert!(map_get(events, "pull_request").is_some());
    assert!(map_get(events, "workflow_dispatch").is_some());
    assert!(map_get(events, "push").is_none());
    let jobs = map_get(&workflow, "jobs").ok_or("jobs")?;
    for (job, name, dependencies) in [
        (
            "test",
            "Rust ${{ matrix.os }}",
            vec!["rust-shard", "policy"],
        ),
        (
            "release-aggregate",
            "Release gate aggregate",
            vec![
                "policy",
                "release-check",
                "coverage",
                "crash-check",
                "rust-shard",
            ],
        ),
    ] {
        let value = map_get(jobs, job).ok_or("required job")?;
        assert_eq!(map_get(value, "name").and_then(Value::as_str), Some(name));
        assert_eq!(
            map_get(value, "if").and_then(Value::as_str),
            Some("always()")
        );
        // Comparing results needs no platform. A missing macOS runner must not hold a merge.
        assert_eq!(
            map_get(value, "runs-on").and_then(Value::as_str),
            Some("ubuntu-latest")
        );
        let needs = map_get(value, "needs")
            .and_then(Value::as_sequence)
            .ok_or("aggregate dependencies")?;
        assert_eq!(
            needs.iter().filter_map(Value::as_str).collect::<Vec<_>>(),
            dependencies
        );
        assert!(job_steps(&workflow, job)?.iter().any(|step| {
            step.run
                .as_deref()
                .is_some_and(|run| run.contains("success"))
        }));
    }
    for job in jobs.as_mapping().ok_or("jobs mapping")?.values() {
        assert!(
            map_get(job, "timeout-minutes")
                .and_then(Value::as_u64)
                .is_some_and(|minutes| minutes <= 22)
        );
    }
    let coverage_job = map_get(jobs, "coverage").ok_or("coverage job")?;
    assert!(
        map_get(coverage_job, "needs")
            .and_then(Value::as_sequence)
            .ok_or("coverage needs")?
            .iter()
            .any(|need| need.as_str() == Some("coverage-shard"))
    );
    let coverage = step_run(
        &job_steps(&workflow, "coverage")?,
        "Quick coverage at unchanged four-dimension thresholds",
    )?
    .to_owned();
    for dimension in ["lines", "functions", "regions", "branches"] {
        assert!(coverage.contains(&format!("totals.{dimension}.percent == 100")));
    }
    let justfile = std::fs::read_to_string("justfile")?;
    let release = justfile_recipe_body(&justfile, "release-check")?;
    let report = "jq -f scripts/coverage-gaps.jq coverage-branch.json; exit 1;";
    assert!(
        coverage.contains(report),
        "Quick CI must report gaps and still fail"
    );
    assert!(
        release.iter().any(|line| line.contains(report)),
        "Deep CI and the release gate must use the shared report"
    );
    assert!(std::path::Path::new("scripts/coverage-gaps.jq").is_file());
    Ok(())
}

/// Expanded jobs must use one hosted cache with coverage-separated keys.
#[test]
fn ci_jobs_have_one_coverage_aware_rust_cache() -> Result<(), BoxError> {
    for path in [".github/workflows/ci.yml", ".github/workflows/ci-deep.yml"] {
        for (job, steps) in workflow_jobs(&parse_workflow(path)?)? {
            let caches: Vec<_> = steps
                .iter()
                .filter(|step| {
                    step.uses
                        .as_deref()
                        .is_some_and(|uses| uses.starts_with("Swatinem/rust-cache@"))
                })
                .collect();
            let has_rust = steps.iter().any(|step| {
                step.uses
                    .as_deref()
                    .is_some_and(|uses| uses.starts_with("dtolnay/rust-toolchain@"))
            });
            assert_eq!(
                caches.len(),
                usize::from(has_rust),
                "{path} {job}: duplicate or missing Rust cache"
            );
            for cache in caches {
                let key = cache
                    .with
                    .as_ref()
                    .and_then(|with| map_get(with, "shared-key"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                assert!(
                    key.contains("runner.os") && key.contains("inputs.coverage"),
                    "{job}: coverage must have a separate shared key"
                );
            }
        }
    }
    let action = parse_workflow(".github/actions/rust-setup/action.yml")?;
    let steps = map_get(&action, "runs")
        .and_then(|runs| map_get(runs, "steps"))
        .and_then(Value::as_sequence)
        .ok_or("missing steps")?;
    let cache = steps
        .iter()
        .find(|step| {
            map_get(step, "uses")
                .and_then(Value::as_str)
                .is_some_and(|uses| uses.starts_with("Swatinem/rust-cache@"))
        })
        .ok_or("missing cache")?;
    assert_eq!(
        map_get(cache, "if").and_then(Value::as_str),
        Some("runner.environment == 'github-hosted'")
    );
    Ok(())
}

/// Bun is required only by Bun matrix jobs and stays outside shared local tools.
#[test]
fn deep_bun_setup_and_version_report_match_runtime() -> Result<(), BoxError> {
    let workflow = parse_workflow(".github/workflows/ci-deep.yml")?;
    let steps = map_get(&workflow, "jobs")
        .and_then(|jobs| map_get(jobs, "release-check"))
        .and_then(|job| map_get(job, "steps"))
        .and_then(Value::as_sequence)
        .ok_or("missing release steps")?;
    for name in [
        "Install hosted Bun",
        "Install local job Bun",
        "Report Bun version",
    ] {
        let step = steps
            .iter()
            .find(|step| map_get(step, "name").and_then(Value::as_str) == Some(name))
            .ok_or_else(|| format!("missing {name}"))?;
        let condition = map_get(step, "if")
            .and_then(Value::as_str)
            .unwrap_or_default();
        assert!(
            condition.contains("matrix.runtime == 'bun'"),
            "{name} must be Bun-only"
        );
        if name == "Install local job Bun" {
            assert!(condition.contains("runner.environment == 'self-hosted'"));
            let install = map_get(step, "env")
                .and_then(|env| map_get(env, "BUN_INSTALL"))
                .and_then(Value::as_str)
                .ok_or("missing job-local Bun directory")?;
            assert_eq!(install, "${{ runner.temp }}/bun");
            assert_eq!(
                map_get(step, "env")
                    .and_then(|env| map_get(env, "SHELL"))
                    .and_then(Value::as_str),
                Some("sh"),
                "installer must avoid changing shared shell profiles"
            );
            let run = map_get(step, "run")
                .and_then(Value::as_str)
                .ok_or("missing Bun installer")?;
            assert!(
                run.contains("https://bun.sh/install")
                    && run.contains("$BUN_INSTALL/bin")
                    && run.contains("GITHUB_PATH")
            );
            assert!(!run.contains("RUNNER_TOOL_CACHE") && !run.contains("_tool"));
        }
    }
    Ok(())
}
