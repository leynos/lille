//! Compiler-cache and resource-sampling contracts.
//!
//! sccache is the only owner of compiler output here, and it fails silently
//! when it is wired wrongly: a misconfigured backend reports a plausible
//! `Cache location` and caches nothing. These contracts pin the wiring that
//! makes it work, and the sampling that lets the runner shape be argued from
//! measurement rather than habit.

use rstest::rstest;

use crate::shared_action;
use crate::shell_reading::{samples, Measure};
use crate::workflow_assertions::{assert_input, job_named, step_using, workflows};
use crate::workflow_estate::{Workflow, BUILD_JOB_IDS, HOSTED_COVERAGE_JOB_ID, SAMPLED_JOB_IDS};

/// The `expect-cache` each build job must declare. `build-test` has a fork
/// arm on a GitHub-hosted runner, so it takes whichever backend the runner
/// offers; `coverage-upload` runs only on a hosted runner with sccache off, so
/// its entry is never read; `coverage-warmup` runs on Ubicloud and must get its
/// proxy, unless `UBICLOUD_RUNNERS` is `off` and sends it to a hosted runner.
const EXPECTED_CACHE: [(&str, &str); 3] = [
    ("build-test", "any"),
    ("coverage-upload", "unused"),
    (
        "coverage-warmup",
        "${{ vars.UBICLOUD_RUNNERS == 'off' && 'any' || 'ubicloud' }}",
    ),
];

/// The id the report step reads `setup-rust`'s outputs through.
const SETUP_RUST_ID: &str = "setup-rust";

/// Env that only a job which owns sccache by hand sets. `setup-rust` exports
/// the wrapper and selects the backend itself, so either surviving means the
/// job still carries a second owner.
const RETIRED_JOB_ENV: [&str; 3] = ["RUSTC_WRAPPER", "SCCACHE_GHA_ENABLED", "SCCACHE_CONF"];

/// `setup-rust` owns the compiler cache: it installs sccache, chooses the
/// backend by runner, starts the server with a 60 s startup timeout, falls
/// back to an uncached build if the server will not start, and names sccache
/// as the wrapper. Turning that off, or dropping the id the report reads its
/// outputs through, leaves the job compiling uncached or unreported.
#[rstest]
fn setup_rust_owns_the_compiler_cache(workflows: Vec<Workflow>) {
    for (id, expected) in EXPECTED_CACHE {
        let job = job_named(&workflows, id);
        let step = step_using(job, &shared_action("setup-rust"));
        assert_input(id, step, "cache-provider", "github");
        let sccache = step.input("use-sccache");
        if id == HOSTED_COVERAGE_JOB_ID {
            // A hosted runner only reaches GitHub's throttled store, which no
            // Ubicloud lane reads, so the job compiles without sccache.
            assert_eq!(sccache, "false", "`{id}` must run with sccache off");
        } else {
            assert_input(id, step, "expect-cache", expected);
            assert!(
                sccache.is_empty() || sccache == "true",
                "`{id}` must leave sccache to `setup-rust` (`use-sccache` is `{sccache}`)"
            );
        }
        assert_eq!(
            step.id, SETUP_RUST_ID,
            "`{id}` `setup-rust` must carry the id `{SETUP_RUST_ID}`"
        );
    }
}

/// Only what `setup-rust` does not do stays at job level: sccache cannot cache
/// incremental compilation, and an incremental build would defeat every hit.
#[rstest]
fn the_job_disables_incremental_compilation(workflows: Vec<Workflow>) {
    for id in BUILD_JOB_IDS {
        assert_eq!(
            job_named(&workflows, id).env("CARGO_INCREMENTAL"),
            "0",
            "`{id}` must export `CARGO_INCREMENTAL: 0` at job level"
        );
    }
}

/// The pieces `setup-rust` replaced must not survive beside it. Two owners
/// would start two servers, and the older one, which binds the wrong backend,
/// would win the race.
#[rstest]
fn no_hand_rolled_compiler_cache_survives_beside_setup_rust(workflows: Vec<Workflow>) {
    for id in BUILD_JOB_IDS {
        let job = job_named(&workflows, id);
        for variable in RETIRED_JOB_ENV {
            assert!(
                !job.env.contains_key(variable),
                "`{id}` must not set `{variable}` at job level, even to an empty value: \
                 `setup-rust` treats any present `RUSTC_WRAPPER` as the caller's own and \
                 skips its export; it owns this"
            );
        }
        for (retired, needle) in [
            ("a hand-started server", "sccache --zero-stats"),
            ("a hand-started server", "sccache --start-server"),
        ] {
            assert!(
                job.first_step_containing(needle).is_none(),
                "`{id}` must not carry {retired} (`{needle}`); `setup-rust` owns it"
            );
        }
        // Only the cache-specific uses of these two actions are retired: a job
        // may still use either for unrelated work.
        for step in &job.steps {
            let exports_proxy = step.uses.starts_with("actions/github-script")
                && step.input("script").contains("ACTIONS_CACHE_URL");
            let installs_sccache = step.uses.starts_with("taiki-e/install-action")
                && step.input("tool").contains("sccache");
            assert!(
                !exports_proxy,
                "`{id}` must not export the cache proxy by hand (`{}`); `setup-rust` owns it",
                step.label()
            );
            assert!(
                !installs_sccache,
                "`{id}` must not install sccache by hand (`{}`); `setup-rust` owns it",
                step.label()
            );
        }
    }
}

/// `setup-rust` must run before anything compiles, and the statistics must be
/// read after the build, or they measure nothing.
#[rstest]
fn the_compiler_cache_is_set_up_before_the_build_and_reported_after(workflows: Vec<Workflow>) {
    for id in BUILD_JOB_IDS {
        let job = job_named(&workflows, id);
        let stage = |needle: &str, what: &str| {
            let Some(at) = job.first_step_containing(needle) else {
                panic!("`{id}` must {what}");
            };
            at
        };
        // The action itself, by its exact `uses` coordinate: an earlier `run`
        // step that merely mentions `setup-rust` must not stand in for it.
        let setup_rust = shared_action("setup-rust");
        let Some(toolchain) = job
            .steps
            .iter()
            .position(|step| step.uses.split('@').next() == Some(setup_rust.as_str()))
        else {
            panic!("`{id}` must run `{setup_rust}` before anything compiles");
        };
        let coverage = stage("generate-coverage", "build the workspace under coverage");
        let report = stage("sccache --show-stats", "report compiler-cache statistics");
        assert!(
            toolchain < coverage && coverage < report,
            "`{id}` must set up `setup-rust` (step {toolchain}) before the build (step \
             {coverage}) and report after it (step {report})"
        );
    }
}

/// The statistics step must read what `setup-rust` reports, and say which
/// backend it chose: `Cache location` reads `ghac` for the Ubicloud proxy and
/// for GitHub's own service alike, so it cannot tell them apart.
#[rstest]
fn compiler_cache_effectiveness_is_measured_and_names_its_backend(workflows: Vec<Workflow>) {
    for id in BUILD_JOB_IDS {
        let job = job_named(&workflows, id);
        let Some((_, report)) = job.first_step_with("sccache --show-stats") else {
            panic!("`{id}` must report compiler-cache statistics");
        };
        assert_eq!(
            report.env_value("SCCACHE_STATUS"),
            "${{ steps.setup-rust.outputs.sccache-status }}",
            "`{id}` must hand `setup-rust`'s `sccache-status` to the report"
        );
        assert_eq!(
            report.env_value("SCCACHE_BACKEND"),
            "${{ steps.setup-rust.outputs.cache-backend }}",
            "`{id}` must hand `setup-rust`'s `cache-backend` to the report"
        );
        let lines: Vec<&str> = report.run.lines().map(str::trim).collect();
        let line_of = |wanted: &str| lines.iter().position(|line| *line == wanted);
        for wanted in [
            "if [[ \"${SCCACHE_STATUS}\" != started ]]; then",
            "printf 'backend: %s\\n' \"${SCCACHE_BACKEND}\"",
            "printf 'backend: %s\\n\\n' \"${SCCACHE_BACKEND}\"",
        ] {
            assert!(
                line_of(wanted).is_some(),
                "`{id}` statistics step must contain the line `{wanted}`"
            );
        }
        // The guard must come before the command it protects: present but
        // after `--show-stats`, a fallback run would still publish empty
        // statistics. A comment that names the command is not the command.
        let guard = line_of("if [[ \"${SCCACHE_STATUS}\" != started ]]; then");
        let asks = lines
            .iter()
            .position(|line| !line.starts_with('#') && line.contains("sccache --show-stats"));
        assert!(
            matches!((guard, asks), (Some(first), Some(second)) if first < second),
            "`{id}` must check `SCCACHE_STATUS` (line {guard:?}) before it runs \
             `sccache --show-stats` (line {asks:?})"
        );
        assert!(
            report.run.contains("GITHUB_STEP_SUMMARY"),
            "`{id}` must put the compiler-cache statistics in the job summary"
        );
        // The summary is not readable through the REST API, so a run whose
        // statistics went only there cannot be audited afterwards.
        assert!(
            report.run.contains("printf '%s\\n' \"$stats\""),
            "`{id}` must also print the compiler-cache statistics to the log"
        );
    }
}

/// The `ubicloud-standard-8` shape is inherited here, not measured. Sampling
/// memory and disk is what turns the next shape decision into evidence, and
/// disk is the one that has killed jobs silently elsewhere in this rollout.
#[rstest]
fn both_build_jobs_sample_and_report_their_resource_use(workflows: Vec<Workflow>) {
    for id in SAMPLED_JOB_IDS {
        let job = job_named(&workflows, id);
        let start = job
            .first_step_containing("sample-resources.sh")
            .unwrap_or_else(|| panic!("`{id}` must start a resource sampler"));
        let (report_at, report) = job
            .first_step_with("least free disk")
            .unwrap_or_else(|| panic!("`{id}` must report its peak resource use"));
        assert!(
            start < report_at,
            "`{id}` must start the sampler before it reports the peaks"
        );
        for measure in [Measure("free -m"), Measure("df -m")] {
            assert!(
                samples(job, measure),
                "`{id}` must sample `{measure}` in a form that runs; disk and \
                 memory are both needed, and a substring search alone would be \
                 satisfied by a sampler wrapped in `if false` or one whose \
                 failure is discarded with `|| true`"
            );
        }
        assert!(
            report.run.contains("peak used disk"),
            "`{id}` must report peak disk, not memory alone"
        );
    }
}
