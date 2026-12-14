//! For tests that need something of the machine they run on (a Docker engine, an X server, root,
//! bind mounts, systemd): one place that decides whether such a test that cannot run skips or
//! fails, and that records what ran.
//!
//! Without its precondition a test skips (passes without testing) and says so on the terminal,
//! also in a normal `cargo test` run, which hides what passing tests print: the line is written
//! to stderr directly, past the harness's capture. Where a test is meant to really run (a CI
//! job), the job sets the group's `TMOP_TEST_REQUIRE_*` variable and a missing precondition is a
//! failure instead. With `TMOP_TEST_REPORT` set to a file, every outcome is appended to it as one
//! line, `ran <group> <test>` or `skipped <group> <test>: <why>`, for the job summary
//! (`scripts/test-report.sh`).
//!
//! Part of the library (not `#[cfg(test)]`) so the integration tests in `tests/` can use it too.

use std::io::Write;

/// A kind of precondition and the variable that makes its absence a failure.
#[derive(Clone, Copy, Debug)]
pub struct Group {
    /// Short name in the report, e.g. `docker`.
    pub name: &'static str,
    /// Set (to anything) where the tests of this group must not skip.
    pub require: &'static str,
}

/// A reachable Docker engine running Linux containers (`tests/docker_*.rs`).
pub const DOCKER: Group = Group { name: "docker", require: "TMOP_TEST_REQUIRE_DOCKER" };
/// Bind mounts, so root or a mount namespace (the delete and Trash safety tests).
pub const MOUNT: Group = Group { name: "mount", require: "TMOP_TEST_REQUIRE_MOUNT" };
/// Running as root (tests that give files away).
pub const ROOT: Group = Group { name: "root", require: "TMOP_TEST_REQUIRE_ROOT" };
/// An X server named by `TMOP_TEST_X11_DISPLAY`.
pub const X11: Group = Group { name: "x11", require: "TMOP_TEST_REQUIRE_X11" };
/// `/dev/shm` as a writable file system of its own (a tmpfs).
pub const SHM: Group = Group { name: "shm", require: "TMOP_TEST_REQUIRE_SHM" };
/// `/` on a block device (not an overlay, as in a container).
pub const BLOCK_ROOT: Group = Group { name: "block-root", require: "TMOP_TEST_REQUIRE_BLOCK_ROOT" };
/// systemd as PID 1 and a manager this user may start units with (root, or a user manager).
pub const SYSTEMD: Group = Group { name: "systemd", require: "TMOP_TEST_REQUIRE_SYSTEMD" };
/// An elevated Windows process and an allow-listed service it may stop and start.
pub const WINDOWS_SERVICE: Group = Group { name: "windows-service", require: "TMOP_TEST_REQUIRE_WINDOWS_SERVICE" };
/// launchd that lets this user disable, bootstrap and kickstart a job of its own (macOS).
pub const LAUNCHD: Group = Group { name: "launchd", require: "TMOP_TEST_REQUIRE_LAUNCHD" };
/// The Windows Restart Manager, which names the processes that hold a file.
pub const RESTART_MANAGER: Group = Group { name: "restart-manager", require: "TMOP_TEST_REQUIRE_RESTART_MANAGER" };

/// The name of the running test: libtest names each test's thread after it.
fn test_name() -> String {
    std::thread::current().name().unwrap_or("?").to_string()
}

/// True when `group`'s tests must not skip here.
pub fn required(group: Group) -> bool {
    std::env::var_os(group.require).is_some_and(|v| !v.is_empty())
}

/// The running test found its precondition and really runs.
pub fn ran(group: Group) {
    report(&format!("ran {} {}", group.name, test_name()));
}

/// The running test cannot run here because `why`. Fails the test when `group` is required,
/// else notes the skip on the terminal and in the report; the caller then returns.
#[track_caller]
pub fn skipped(group: Group, why: &str) {
    let test = test_name();
    if required(group) {
        report(&format!("failed {} {test}: {why}", group.name));
        panic!("{test} cannot run: {why}; {} is set, so it must not skip", group.require);
    }
    // Straight to stderr: eprintln! would be captured and hidden, as the test passes.
    let _ = writeln!(std::io::stderr(), "skipped {test} ({}): {why}", group.name);
    report(&format!("skipped {} {test}: {why}", group.name));
}

/// `ran` when `missing` is `None`, else `skipped` with that reason. True when the test runs.
#[track_caller]
pub fn check(group: Group, missing: Option<&str>) -> bool {
    match missing {
        None => {
            ran(group);
            true
        }
        Some(why) => {
            skipped(group, why);
            false
        }
    }
}

/// Appends one line to the file named by `TMOP_TEST_REPORT`, if set. One `write` per line, in
/// append mode, so tests running in parallel (or in other processes) do not mix their lines.
fn report(line: &str) {
    let Some(path) = std::env::var_os("TMOP_TEST_REPORT").filter(|p| !p.is_empty()) else { return };
    let line = format!("{}\n", line.replace('\n', " "));
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEVER: Group = Group { name: "never", require: "TMOP_TEST_REQUIRE_NEVER_SET_ANYWHERE" };

    #[test]
    fn a_group_is_required_only_with_its_variable() {
        assert!(!required(NEVER));
        assert!(required(Group { name: "path", require: "PATH" }));
    }

    #[test]
    fn the_test_name_is_the_threads() {
        assert!(test_name().ends_with("the_test_name_is_the_threads"), "{}", test_name());
    }
}
