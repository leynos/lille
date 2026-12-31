//! Loading-facing and contract-facing workflow support.
//!
//! The estate's pinned commits and runner labels, the errors and locations
//! parsing reports, and the whole-file `Workflow` type. `workflow_model.rs`
//! holds the job and step shapes these are built from, which the property
//! tests share.
//!
//! # Examples
//!
//! ```no_run
//! let at = workflow_estate::Location::file("ci.yml");
//! assert!(at.shape("bad").to_string().contains("ci.yml"));
//! ```

use std::fmt;

use crate::workflow_model::Job;

/// Directory holding the repository's workflow definitions.
pub const WORKFLOW_DIR: &str = ".github/workflows";

/// Commit that every `actions/cache` reference must pin (v6.1.0).
pub const CACHE_ACTION_SHA: &str = "55cc8345863c7cc4c66a329aec7e433d2d1c52a9";

/// Whether a `uses:` coordinate ends in a full 40-digit commit SHA.
///
/// Every `leynos/shared-actions` reference must; which commit it names is
/// Dependabot's to move. Lower bounds worth knowing when reviewing a bump:
/// `setup-rust` needs shared-actions #546 (compiler-cache fallback), the
/// uploader rejects `installer-checksum` from `a5765019`, and
/// `install-whitaker` needs `6dea5677` (#522).
#[must_use]
pub fn is_pinned_to_commit(uses: &str) -> bool {
    uses.rsplit_once('@').is_some_and(|(_, revision)| {
        revision.len() == 40 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

/// Runner label used by this repository's Ubicloud build and test jobs.
pub const UBICLOUD_LABEL: &str = "ubicloud-standard-4";

/// The one GitHub-hosted label every job that is not a build may use.
///
/// The developers' guide names this label rather than the family: an API-bound
/// job on `ubuntu-24.04` is not wrong about hosting, but it has pinned an image
/// nobody decided to pin, and the fleet then drifts one job at a time.
pub const HOSTED_UBUNTU_LABEL: &str = "ubuntu-latest";

/// Publisher whose composite actions this repository is allowed to call.
pub const SHARED_ACTIONS_OWNER: &str = "leynos/shared-actions";

/// Jobs that build or test the crate. Each owns the compiler cache and its
/// resource shape; where it runs is [`job_runner_label`]'s question, because
/// the main-branch measurement runs on a hosted runner and the rest on Ubicloud.
pub const BUILD_JOB_IDS: [&str; 3] = ["build-test", "coverage-upload", "coverage-warmup"];

/// Build jobs that sample memory and disk, and report the peaks. The warm-up
/// only compiles on the lane's runner shape, so the lane's samples stand for it.
pub const SAMPLED_JOB_IDS: [&str; 2] = ["build-test", "coverage-upload"];

/// The main-branch coverage job. It measures and uploads on a GitHub-hosted
/// runner, where compute is free, and saves no cache the Ubicloud lanes read.
pub const HOSTED_COVERAGE_JOB_ID: &str = "coverage-upload";

/// The runner image the hosted coverage job pins.
pub const HOSTED_COVERAGE_LABEL: &str = "ubuntu-24.04";

/// The job that checks and saves the ratchet baseline on the Ubicloud cache
/// store the pull-request lanes read. It compiles nothing.
pub const BASELINE_JOB_ID: &str = "coverage-baseline";

/// The smallest Ubicloud size, which is all the baseline job needs.
pub const BASELINE_LABEL: &str = "ubicloud-standard-2";

/// The runner label a build job must name for this repository's own branches.
#[must_use]
pub fn job_runner_label(id: &str) -> &'static str {
    if id == HOSTED_COVERAGE_JOB_ID {
        HOSTED_COVERAGE_LABEL
    } else {
        UBICLOUD_LABEL
    }
}

/// Failure encountered while reading or parsing the workflow estate.
#[derive(Debug)]
pub enum WorkflowError {
    /// A workflow file or the workflow directory could not be read.
    Read(String, std::io::Error),
    /// A workflow file was not valid YAML.
    Parse(String, serde_norway::Error),
    /// A workflow file was structurally unusable.
    Shape(String, String),
}

impl fmt::Display for WorkflowError {
    /// Renders the failure with the workflow name that produced it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(name, err) => write!(f, "cannot read {name}: {err}"),
            Self::Parse(name, err) => write!(f, "cannot parse {name}: {err}"),
            Self::Shape(name, msg) => write!(f, "unexpected shape in {name}: {msg}"),
        }
    }
}

impl std::error::Error for WorkflowError {}

/// Where in the estate a value was read, carried instead of a bare string so
/// the parsing helpers take one string argument rather than several.
#[derive(Debug, Clone)]
pub struct Location(String);

impl Location {
    /// Locates a whole workflow file.
    #[must_use]
    pub fn file(name: &str) -> Self {
        Self(name.to_owned())
    }

    /// Locates one job within this file.
    #[must_use]
    pub fn job(&self, id: &str) -> Self {
        Self(format!("{}: job `{id}`", self.0))
    }

    /// Builds a shape error reported at this location.
    #[must_use]
    pub fn shape(&self, message: &str) -> WorkflowError {
        WorkflowError::Shape(self.0.clone(), message.to_owned())
    }
}

/// A workflow document paired with the file name it came from.
#[derive(Debug, Clone, Copy)]
pub struct WorkflowSource<'a> {
    /// File name within [`WORKFLOW_DIR`].
    pub file: &'a str,
    /// The document's YAML text.
    pub text: &'a str,
}

/// One workflow file.
#[derive(Debug, Clone)]
pub struct Workflow {
    /// File name within [`WORKFLOW_DIR`].
    pub file: String,
    /// Event names under `on`, in declaration order.
    pub triggers: Vec<String>,
    /// Jobs in declaration order.
    pub jobs: Vec<Job>,
}

impl Workflow {
    /// Reports whether the workflow declares the named trigger.
    #[must_use]
    pub fn has_trigger(&self, event: &str) -> bool {
        self.triggers.iter().any(|name| name == event)
    }
}
