//! Placement, cache-ownership, and job-shape contracts.
//!
//! Which runner a job uses, what it is allowed to bill, who owns each cached
//! path, and that the suite runs once rather than twice. These are the rules
//! that decide what the estate costs and whether a cache miss is explainable.

use std::collections::BTreeSet;

use rstest::rstest;

use crate::runner_selection::{is_github_hosted_label, RunnerLabel};
use crate::shared_action;
use crate::workflow_assertions::{assert_input, job_named, jobs, step_using, workflows};
use crate::workflow_cache_owners;
use crate::workflow_config::{registered_runner_labels, registry_mismatches};
use crate::workflow_estate::{Workflow, BUILD_JOB_IDS};
use crate::workflow_loader::all_steps;

/// Commands that would run the test suite a second time in a build job.
const REPEAT_TEST_COMMANDS: [&str; 4] = ["cargo test", "cargo nextest", "make test", "make all"];

/// Expression fragments the uv tool-layer cache key must carry.
const UV_CACHE_KEY_FRAGMENTS: [&str; 4] = [
    "runner.os",
    "runner.arch",
    "runner.environment",
    "hashFiles(",
];

#[rstest]
fn each_cached_path_has_exactly_one_owner(workflows: Vec<Workflow>) {
    let clashes: Vec<String> = jobs(&workflows)
        .into_iter()
        .flat_map(|(file, job)| {
            workflow_cache_owners::duplicated_paths(&job)
                .into_iter()
                .map(move |(path, owners)| format!("{file}:{}: {path} owned by {owners:?}", job.id))
        })
        .collect();
    assert!(
        clashes.is_empty(),
        "each cached path must have one owner: {clashes:?}"
    );
}

/// A rule about a job is a statement about a job that runs.
///
/// Every placement, budget and cache rule in this module reads a job's
/// declared configuration. None of them reads whether the job executes, so
/// `if: false` on a build lane, or `continue-on-error: true`, leaves every one
/// of them satisfied while the lane runs nothing or reports success whatever
/// it found. The same holds one scope down, where a step whose `if` never
/// holds is a step the supply-chain and cache rules describe and the runner
/// never reaches.
///
/// Only a constant is refused. A condition that depends on the event is what
/// `if` is for, and `dependabot-automerge` declares one; the rule is that a
/// scope must be able to run, not that it must always run.
#[rstest]
fn no_scope_is_dead_or_advisory(workflows: Vec<Workflow>) {
    let dead: Vec<String> = jobs(&workflows)
        .into_iter()
        .flat_map(|(file, job)| {
            let mut offences = Vec::new();
            if job.never_runs() {
                offences.push(format!("{file}:{}: job `if` never holds", job.id));
            }
            if job.result_is_advisory() {
                offences.push(format!("{file}:{}: job failures do not count", job.id));
            }
            for step in &job.steps {
                if step.never_runs() {
                    offences.push(format!(
                        "{file}:{}: step `{}` has an `if` that never holds",
                        job.id,
                        step.label()
                    ));
                }
                if step.result_is_advisory() {
                    offences.push(format!(
                        "{file}:{}: step `{}` failures do not count",
                        job.id,
                        step.label()
                    ));
                }
            }
            offences
        })
        .collect();
    assert!(
        dead.is_empty(),
        "a scope that cannot run, or whose failure cannot fail the gate, \
         satisfies every rule written about it while enforcing none: {dead:?}"
    );
}

/// The measured bounds for each build job's `timeout-minutes`.
///
/// The lower bound keeps the timeout above the observed median so a normal run
/// cannot be killed; the upper bound keeps a hung run from billing for hours.
#[rstest]
#[case::build_test("build-test", 45, 120)]
#[case::coverage_upload("coverage-upload", 30, 120)]
#[case::coverage_warmup("coverage-warmup", 30, 120)]
fn build_jobs_keep_a_bounded_timeout(
    workflows: Vec<Workflow>,
    #[case] id: &str,
    #[case] lowest: u64,
    #[case] highest: u64,
) {
    let job = job_named(&workflows, id);
    let timeout = job
        .timeout_minutes
        .unwrap_or_else(|| panic!("`{id}` bills by the minute and must declare timeout-minutes"));
    assert!(
        (lowest..=highest).contains(&timeout),
        "`{id}` timeout-minutes {timeout} must lie between {lowest} and {highest}"
    );
}

/// A warm run has to be triggerable without pushing a commit, so the runner
/// and cache changes can be measured on an unchanged tree.
#[rstest]
fn the_pull_request_workflow_accepts_a_warm_run_dispatch(workflows: Vec<Workflow>) {
    let Some(ci) = workflows.iter().find(|workflow| workflow.file == "ci.yml") else {
        panic!("the estate must define ci.yml")
    };
    assert!(
        ci.has_trigger("workflow_dispatch"),
        "ci.yml must accept `workflow_dispatch` so a warm run can be measured \
         on demand; it declares {:?}",
        ci.triggers
    );
}

#[rstest]
fn every_runner_label_is_registered_with_actionlint(workflows: Vec<Workflow>) {
    let declared = registered_runner_labels()
        .unwrap_or_else(|err| panic!("actionlint configuration must be readable: {err}"));
    // Both arms of a conditional count as in use, minus the labels GitHub
    // hosts. A fork-fallback job carries one of each, and requiring its hosted
    // arm would put `ubuntu-latest` in the self-hosted registry.
    let in_use: BTreeSet<String> = jobs(&workflows)
        .into_iter()
        .flat_map(|(_, job)| job.runs_on.labels().to_vec())
        .map(|label: RunnerLabel| label.as_str().to_owned())
        .filter(|label| !is_github_hosted_label(label))
        .collect();
    let (unregistered, unused) = registry_mismatches(&declared, &in_use);
    assert!(
        unregistered.is_empty() && unused.is_empty(),
        "`.github/actionlint.yaml` must register the self-hosted labels the \
         workflows use, and only those. An unregistered label fails actionlint; \
         a registered but unused entry hides a runner assignment that has \
         already been retired. Unregistered: {unregistered:?}; unused: {unused:?}"
    );
}

#[rstest]
#[case::rust_toolchain("setup-rust", "cargo")]
#[case::whitaker_suite("install-whitaker", "whitaker ")]
fn an_installer_precedes_the_first_use_of_its_tool(
    workflows: Vec<Workflow>,
    #[case] installer: &str,
    #[case] first_use: &str,
) {
    for id in BUILD_JOB_IDS {
        let job = job_named(&workflows, id);
        let Some(use_index) = job.first_step_containing(first_use) else {
            continue;
        };
        let install_index = job
            .first_step_containing(installer)
            .unwrap_or_else(|| panic!("`{id}` uses `{first_use}` without a `{installer}` step"));
        assert!(
            install_index < use_index,
            "`{id}` must run `{installer}` before step {use_index} uses `{first_use}`"
        );
    }
}

/// Returns whether `script` runs `command`, as a whole command.
///
/// A bare substring match read `make test-workflow-contracts` as `make test`,
/// so a contract check would have counted as a second test execution. The
/// command counts only when no word character or hyphen follows it.
fn runs_command(script: &str, command: &str) -> bool {
    script.match_indices(command).any(|(start, _)| {
        let after = script.get(start + command.len()..).unwrap_or_default();
        !after
            .chars()
            .next()
            .is_some_and(|next| next.is_alphanumeric() || matches!(next, '-' | '_'))
    })
}

/// Scenario: a script is asked whether it runs a command that would repeat the
/// suite.
///
/// Invariant: the command counts as itself, alone or with arguments, and a
/// target that merely starts with its name does not.
#[rstest]
#[case::the_command_alone("make test", "make test", true)]
#[case::with_arguments("make test JOBS=2", "make test", true)]
#[case::inside_a_pipeline("set -e\nmake test && echo done", "make test", true)]
#[case::a_longer_target("make test-workflow-contracts", "make test", false)]
#[case::an_underscored_target("make test_observers", "make test", false)]
#[case::the_second_occurrence_counts("make test-x && make test", "make test", true)]
#[case::not_present("make lint", "make test", false)]
fn a_command_counts_only_as_a_whole_command(
    #[case] script: &str,
    #[case] command: &str,
    #[case] expected: bool,
) {
    assert_eq!(runs_command(script, command), expected);
}

#[rstest]
fn coverage_is_the_only_test_execution(workflows: Vec<Workflow>) {
    let duplicates: Vec<String> = all_steps(&workflows)
        .into_iter()
        .filter(|(_, job, _)| BUILD_JOB_IDS.contains(&job.as_str()))
        .filter(|(_, _, step)| {
            REPEAT_TEST_COMMANDS
                .iter()
                .any(|command| runs_command(&step.run, command))
        })
        .map(|(file, job, step)| format!("{file}:{job}: {}", step.label()))
        .collect();
    assert!(
        duplicates.is_empty(),
        "the instrumented coverage run is the only test execution; drop the repeat: {duplicates:?}"
    );
}

#[rstest]
fn coverage_runs_the_whole_suite_once_and_owns_no_cargo_cache(workflows: Vec<Workflow>) {
    for id in BUILD_JOB_IDS {
        let job = job_named(&workflows, id);
        let step = step_using(job, &shared_action("generate-coverage"));
        for flag in ["all-features", "all-targets", "doctests"] {
            assert_input(id, step, flag, "true");
        }
        assert_input(id, step, "cache-provider", "external");
    }
}

#[rstest]
fn the_uv_cache_names_its_layers_and_keys_them_by_runner(workflows: Vec<Workflow>) {
    let job = job_named(&workflows, "build-test");
    let cache = job
        .steps
        .iter()
        .find(|step| step.cache_paths().iter().any(|path| path == ".uv-cache"));
    let Some(step) = cache else {
        panic!("`build-test` must cache the uv download layer")
    };
    assert_eq!(
        step.cache_paths(),
        vec![".uv-cache".to_owned(), ".uv-tools".to_owned()],
        "the uv cache must own both the download store and the tool store"
    );
    let key = step.input("key");
    for fragment in UV_CACHE_KEY_FRAGMENTS {
        assert!(
            key.contains(fragment),
            "the uv cache key `{key}` must vary with `{fragment}`"
        );
    }
}
