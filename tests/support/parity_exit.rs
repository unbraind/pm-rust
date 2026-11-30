//! Exit status contract for native/oracle parity checks.
use std::process::ExitStatus;

/// A completed command may report a refusal. A signal supplies no comparable exit code.
#[track_caller]
pub fn completed(status: ExitStatus) -> ExitStatus {
    assert!(
        status.code().is_some(),
        "parity participant terminated without an exit code: {status}"
    );
    status
}

/// Construct a wait status without sending any process a signal.
#[cfg(unix)]
#[test]
#[should_panic(expected = "parity participant terminated without an exit code")]
fn signal_is_never_a_completed_refusal() {
    use std::os::unix::process::ExitStatusExt as _;
    completed(ExitStatus::from_raw(15));
}
