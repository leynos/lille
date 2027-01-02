//! The shape of a `runs-on` declaration that chooses between two runners.
//!
//! Which runner each lane names is read by Concordat's `ubicloud-runner-toggle`
//! rule. This module keeps the one thing a green run cannot show: that the
//! expression arrives on a single line.

use rstest::rstest;

use crate::workflow_assertions::{jobs, workflows};
use crate::workflow_estate::Workflow;

/// A `runs-on` that parses to more than one line is a defect the run hides.
///
/// A folded scalar whose continuation is indented deeper than its key keeps
/// the break, so the expression arrives with a newline inside it. GitHub
/// evaluates the value regardless and the lane runs, so a green run is not
/// evidence that the declaration is well formed. This is the only place that
/// reads it.
#[rstest]
fn no_runs_on_declaration_carries_a_line_break(workflows: Vec<Workflow>) {
    let broken: Vec<String> = jobs(&workflows)
        .into_iter()
        .filter(|(_, job)| {
            job.runs_on
                .labels()
                .iter()
                .any(|label| label.as_str().contains('\n'))
        })
        .map(|(file, job)| format!("{file}:{}", job.id))
        .collect();
    assert!(
        broken.is_empty(),
        "a `runs-on` must parse to one line; keep a folded scalar's \
         continuation at the same indent as its first line: {broken:?}"
    );
}
