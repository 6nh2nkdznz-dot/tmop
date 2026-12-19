# Testing

## Kinds of tests

- **Pure unit tests.** Small `#[cfg(test)] mod tests` blocks at the bottom of the source file they
  test, for formatting, unit conversion, rate and percentage maths, settings and so on (for
  example `src/alerts.rs`, `src/settings.rs`, `src/metrics/cost.rs`). Most of the suite is this.
- **Property tests.** Rules that must hold for every input, checked with generated inputs
  ([proptest](https://docs.rs/proptest)); see [Property tests](#property-tests) below.
- **Parser tests on captured output.** The text a system tool or file produces is pasted into the
  test as a string and parsed, so no real system is needed (for example `src/metrics/mac_parse.rs`,
  `src/metrics/procfs.rs`, `src/pro/plist.rs`, `src/pro/drivers/linux.rs`, `src/process/netio.rs`).
- **Headless UI and graph tests.** They build an `egui::Context` without a window, run a frame and
  check what was drawn or what state changed (for example in `src/ui/kit.rs`, `src/ui/hardware.rs`,
  `src/ui/drivers_page.rs`, `src/ui/diskspace_page.rs`). Nothing is shown on screen.
- **Live tests.** They use the real machine: the real file system, processes, services, a Docker
  engine. The Docker suites are in `tests/docker_*.rs` (shared helpers in `tests/common/`); they
  connect the way TMOP does and skip when no engine with Linux containers answers.
  `tests/cli.rs` and `tests/dump_pipe.rs` run the built program. Some live tests are OS-specific
  (`tests/startup_toggle_linux.rs`, `src/tray/win.rs`).
- **Tests with a precondition.** Some tests need something a laptop may not have: a Docker
  engine, an X server (`TMOP_TEST_X11_DISPLAY`), root, bind mounts, systemd, `/dev/shm` as a
  file system of its own, `/` on a block device, launchd, an elevated Windows service, the
  Restart Manager. They go through `src/testenv.rs`: without the precondition the test skips and
  prints a `skipped <test> (<group>): <why>` line, which shows in a normal `cargo test` run. Where
  a CI job provides the precondition it sets the group's variable, and a skip there is a failure
  instead:

  | Group | Variable | Required in |
  |---|---|---|
  | docker | `TMOP_TEST_REQUIRE_DOCKER` | Linux x86_64 (Test), Coverage Linux |
  | x11 | `TMOP_TEST_REQUIRE_X11` | Linux x86_64 (Test), Coverage Linux |
  | mount | `TMOP_TEST_REQUIRE_MOUNT` | Linux x86_64 (as root) |
  | root | `TMOP_TEST_REQUIRE_ROOT` | Linux x86_64 (as root) |
  | systemd | `TMOP_TEST_REQUIRE_SYSTEMD` | Linux x86_64 (Test and as root), Linux aarch64 |
  | shm | `TMOP_TEST_REQUIRE_SHM` | Linux x86_64 (Test), Linux aarch64 |
  | block-root | `TMOP_TEST_REQUIRE_BLOCK_ROOT` | Linux x86_64 (Test), Linux aarch64 |
  | launchd | `TMOP_TEST_REQUIRE_LAUNCHD` | macOS |
  | windows-service | `TMOP_TEST_REQUIRE_WINDOWS_SERVICE` | Windows x86_64 |
  | restart-manager | `TMOP_TEST_REQUIRE_RESTART_MANAGER` | Windows x86_64 |

  The Docker suites skip on Windows and macOS: the Windows runner's engine runs Windows
  containers and the macOS runner has none.

  With `TMOP_TEST_REPORT` set to a file, each such test appends `ran`, `skipped` or `failed`
  with its group and name; every CI test job sets it and shows the counts per group in its
  summary (`scripts/test-report.sh`), so a test that stopped running is visible. The Linux CI job
  runs the root ones a second time under `sudo`.
- **Smoke steps.** The Linux CI job also starts the built program with `--screenshot` once on a
  headless Wayland compositor (weston) and once on Xvfb (X11), and fails if the window does not
  open (`.github/workflows/ci.yml`). They are not cargo tests and are not part of the coverage
  figures.
- `install.sh` end to end: `packaging/linux/test-install.sh`, run from CI.

## Running them

```sh
cargo test --locked                # everything for this OS
cargo test --locked --lib          # unit tests only, no Docker needed
cargo test --locked metrics::      # a single module
```

Code under `#[cfg(windows)]`, `#[cfg(target_os = "linux")]` or `#[cfg(target_os = "macos")]` only
compiles, and so only runs, on that OS.

## Property tests

`src/metrics/props.rs` states the rules of the time and rate core in plain English at its top
(rates from counters, CPU shares from ticks, watts from energy counters, the history, its time
stamps and gaps) and checks each one with a few hundred generated inputs, the awkward ones
included: counters that go back or wrap, no time or days between readings, equal time stamps,
NaN and infinite values, capacities of 0 and 1, very long histories. That list is the start of
TMOP's written specification; a change to the core that breaks a rule fails here.

```sh
cargo test --locked --lib metrics::props                      # the rules, about half a second
PROPTEST_RNG_SEED=7 PROPTEST_CASES=5000 cargo test --locked --lib metrics::props   # search further
```

The runs are deterministic: a fixed seed and a fixed number of cases, unless the two variables
above are set. When a rule fails, proptest prints the smallest input that breaks it and writes
its seed to `proptest-regressions/metrics/props.txt`. Commit that file with the fix (every run
replays it first), and keep the smallest case as a named `#[test]` beside the code it concerns
(as `an_interface_that_comes_back_up_is_no_burst` in `src/metrics/common.rs`). An input that
cannot occur is left out of the generator, with a comment saying why; a rule is never weakened to
make it pass.

### Nightly run with a random seed

The gating runs use a fixed seed, so they try the same cases every time. To look elsewhere, the
workflow `.github/workflows/nightly-properties.yml` runs the property tests once a night (02:47
UTC) on Linux and on Windows with a random seed and 50,000 cases per property (about 3 minutes of
test time on a laptop, the whole job under 15 minutes). It never gates a pull request. It can also
be started by hand (Actions, Nightly properties, Run workflow) with a seed and a number of cases.

- **Which tests.** `scripts/property-tests.sh` runs every test whose path contains `props::` (the
  `props` modules: `metrics::props`, `metrics::reading::props`, `ui::graph_map::props`, `ui::health::props`) plus the
  four property tests that sit in the `tests` module of `alerts.rs`, `pro/recorder.rs` and
  `ui/mod.rs` (listed by name in the script). Put a new property test in a module named `props`
  and it is picked up; the script warns when a file with a `proptest!` block is not known to it.
- **The seed** is printed in a banner at the top of the log and written to the job summary, with
  the case count and the run time.
- **When it fails** the job fails, its summary lists the failing tests, proptest's minimal failing
  input and the command to reproduce, and one issue titled "Nightly property run failed" (label
  `nightly`, created on first use) is opened, or, when one is open already, gets a comment per
  night. The issue step runs only on the default branch, for the schedule or a manual run, with
  only `issues: write`. The artifacts `property-failure-Linux` / `-Windows` hold the saved
  regression file and the log.
- **Reproduce** a failure on your machine with the seed from the summary:

  ```sh
  scripts/property-tests.sh 1737059175 50000     # seed, cases (needs a bash, Git Bash on Windows)
  PROPTEST_RNG_SEED=1737059175 PROPTEST_CASES=50000 cargo test --locked --lib -- props::   # one module group
  ```

  The seed fixes the cases for one OS and one build; a failure found on Windows may need Windows.
- **Commit the case.** The failing run wrote its case into `proptest-regressions/<module path>.txt`
  (a `cc <hash>` line). Download it from the artifact, put it at the same path in the repository,
  commit it with the fix and add the smallest input as a named `#[test]` (see above). Every run
  replays that file first, so the case stays covered.
- **Two limits of GitHub.** Scheduled workflows run only from the default branch (a change to the
  schedule takes effect when it is on `main`), and GitHub disables them after 60 days without
  repository activity: if nightly runs stop, open the Actions tab and enable the workflow again.

## Graphs

Every graph turns stored samples into screen points through one pure module,
`src/ui/graph_map.rs`: values, sample times, a rectangle and a value scale in; runs of points,
dots, the sample under the pointer and the top of the axis out. It reads no clock, takes no lock
and does not touch egui's `Ui`, `Painter` or `Context`, so it can be tested without a window. The
painting functions in `src/ui/widgets.rs` only hand its points to the painter.

Its rules continue the numbered list of `src/metrics/props.rs` (rules 24-32, written out at the
top of `graph_map.rs`): x by capture time and never by index, the newest sample at the right edge,
old samples clipped and never squeezed, no line across a gap or a sample without a reading (NaN,
never drawn as 0), a dot for an isolated sample, every point inside the rectangle, resizing as an
affine map, an axis top that is never below the values and stays put when a smaller value is
appended, the printed current value equal to the newest drawn sample, and the hover readout
naming the point nearest on screen. `src/ui/graph_map/props.rs` checks them with generated
inputs, against the answer worked out another way (a sample's age from its time stamp, the
nearest point by trying every one), and with metamorphic checks (leave samples out, move or
resize the rectangle). The last rule is a test of the whole chain: fixed readings go through the
real sampler thread (`Sampler::start_with` with a fake source) and the history to exact points
and text, for CPU and a network rate.

```sh
cargo test --locked --lib ui::graph_map                       # the graph rules, about a second
PROPTEST_RNG_SEED=7 PROPTEST_CASES=5000 cargo test --locked --lib ui::graph_map   # search further
```

Rules 60-62 (#256) extend the list to samples taken on other clocks. A recording's rows are
placed by the local time written in each row: the rows of one second spread over it, a gap where
the spacing is more than twice the usual one plus a second (TMOP closed, the PC asleep,
recording paused), a clock set back (the end of summer time) is a gap but never moves the axis
back, and the time labels and the readout print the recorded time of the nearest row. A long
recording is drawn dense: per pixel column at most four points (first, lowest, highest, last), so
the drawing cost does not grow with the number of rows and no peak is lost. Rules 63-65, written
out at the top of `src/docker/backend.rs`, cover the container stats: rates over the engine's own
`read` stamps, the first message of a stream without a rate, a gap where a message was missed or
came late (against the container's own typical interval, so Podman's 5 s stream or a busy engine
is one line) or a new stream began, and totals over the containers that have the figure (a
container without networking does not make the network total "—"). They are checked in `src/ui/graph_map/props.rs`, `src/docker/backend.rs`,
`src/docker/model.rs` and `src/ui/recorder_page.rs` (a recording in the 0.24.0 format), and
against a real engine in `tests/docker_stats.rs` (a Docker suite, see above).

```sh
cargo test --locked --lib -- ui::graph_map docker:: recorder_page   # rules 60-65
```

Settings, the regression file (`proptest-regressions/ui/graph_map/props.txt`) and the named
regression tests work as for the core's rules above. What these tests do not see is the
painting itself (line width, glow, fill, the easing of an auto-scaled top); for a change there,
compare headless renders before and after (run a frame, tessellate, rasterise on the CPU) or look
at the running program.

Rules 66-72 (#269, written out at the top of `src/docker/backend.rs`) say what a missing Docker value is.
A Windows container's CPU share, memory and block I/O are read as `docker stats` reads them, from the
fixture `src/docker/fixtures/stats_windows.json` (shaped after the engine's source; no Windows engine
produced it); the Flight Recorder's Docker columns are empty for no reading, and the reader accepts
that (and files from before); an engine count, size or time, a tar header field, a pull layer's
bytes and a star count that is not there is no reading ("—"), a prune says only what the engine said; a
stats stream that stalls (the gap rule's lateness) stops being the current value of the table,
the tiles and the totals; a start or stop of a container already in that state is information; a
recording is read on a worker with a "Loading" card. The time is passed in (the sample clock's
seconds), so no test sleeps. The property tests are in `src/docker/props.rs`.

```sh
cargo test --locked --lib -- docker:: ui::docker pro::recorder recorder_page   # rules 66-72
```

## Readings

A value TMOP shows, records or prints is measured, estimated or not there at all (#243). The
snapshot holds a value that can be missing as an `Option`, never as 0; whether a field is
measured or estimated is fixed per field, in its accessor (`CpuSample::total`, ...), which wraps
it in a `Reading` (`src/metrics/reading.rs`). That type is the one way from such a field to text
("—" for no reading, " (est.)" after an estimate), to `--dump` ("n/a"), to a CSV cell (empty) and
to a graph value (NaN, which the graphs never draw). The CPU shares, the current CPU clock and
the disk and network figures and every GPU figure go this way; the others follow in later steps.

Rules 33-37, written out at the top of `reading.rs`, continue the numbered list: no reading is
never shown as a number, a value shows as itself, an estimate is always marked (by its label or
beside its value), a CSV cell (and a Flight Recorder row) reads back as written, and an
alert takes no input from no reading and fires only on a stretch its values stand for (no more
than three samples in a row without one). Rules 38-41 add: the base clock is never shown as the current clock (it has its
own label, "Base speed"); a rate needs two readings, so the first sample, unreadable counters or
a disk that is gone give no reading, never 0; network utilisation exists only with a known link
speed; and the health verdict speaks only of the readings it has. Rules 42-44 cover the GPUs: a
figure the system does not report is no reading (never 0 or "0 B") and a machine without a GPU
shows no GPU panel; Apple Silicon's memory is "Unified memory"; a held reading and a GPU asleep
are marked. Rule 45: the estimate mark goes in a label ("CPU package power (est.)", "Battery
health (est.)", "Power (est.)") or after the value in running text ("1 h 30 min left (est.)"),
never into a unit slot. Rules 46-48 cover the processes: a figure of one process TMOP could not
read (another user's process: on Linux its I/O and open files, on macOS nearly all its figures) is
no reading and never names a process as the busiest; a figure of several processes (a group row,
an app, a user) is the sum of the members with a reading (GPU use: the busiest member's, a lower bound when the others used enough to raise it; a peak, as App history's peak memory, is exact), marked "≥" when some member has none
(`Total`); and sorting puts no reading after every figure in either direction, in a total
order. Rule 49: every battery figure the system gives as "unknown" (or out of range) is no
reading, a rate of 0 only where the system reported it, and the low-power mode follows the power
source alone, an unknown one counting as mains. Rule 50: one wording for no reading: "—" in a
value slot (`NONE_TEXT`), "No reading" as a caption (`NONE_CAPTION`), `n/a` in `--dump`, an empty
CSV cell; a figure the system never gives is hidden. `reading::wording` scans the source for the
spellings it replaced ("N/A" anywhere in a literal, "no sensor", "not reported", ...) and lists each exception, counted, with its
reason. Rule 51: the placeholder before the first sample (sample 0) carries no readings: memory in
use, the up time and the process and thread counts are `None` there (and after a failed read),
so no page shows "RAM 0%", "0 B" or "0 processes" (`the_placeholder_carries_no_readings`;
how the pages draw it is not tested, only looked at in renders). Rules 33-51 are checked with
generated inputs in `reading.rs`, `src/metrics/props.rs`, `src/ui/mod.rs`, `src/ui/health.rs`,
`src/ui/processes.rs`, `src/pro/recorder.rs`, `src/pro/power/parse.rs`, `src/alerts.rs` and
`src/dump.rs`.

Rule 52 (#253), written out in the doc comment of `Stretch` in `src/ui/health.rs`: how long a
level has lasted ("This has lasted 3 min", "Elevated · 3 min", and the 30 s CPU or disk must stay
critical before the verdict says Critical) is timed by the stamps of the samples (`Stretch`,
`Pressure`), never by the frame clock. A stretch starts at the first sample with its level and
ends at a sample taken more than `MAX_GAP` (30 s, the alerts' limit) after its newest sample with
a reading (a sleep, a long pause, a stalled sampler), at a sample earlier than that one (a clock
that went back), at a different level, and at more than `MAX_MISSING` samples in a row without a
reading (fewer change nothing: a missing reading is neither busy nor calm). A late sample, a short
pause, a changed refresh interval and the slow samples of low-power mode do not end it. Its length
is the time from its first sample to the newest one with a reading, so it never exceeds the time
since its first sample and never goes down while it continues. Samples the history dropped before
the page read them are not guessed at: the stretch starts again at the oldest sample still there,
so it can come out shorter than it was, never longer. At start-up the sampler takes its second
sample 250 ms after the first (or one interval, when that is shorter), so the first rates show
soon and are measured over a span long enough; then one per interval (`next_sample` in
`src/metrics/mod.rs`, tested without a clock). The property tests are in `src/ui/health/props.rs`.

`TMOP --dump` is written by a pure function of one sample (`src/dump.rs`). Its golden tests print
a fixed sample with measured values, an estimate and values without a reading, and each GPU case
(none, no memory figures, asleep or held, unified memory), and compare the
text line for line, so a change in what is printed is always deliberate: change the expected
text in the same commit.

```sh
cargo test --locked --lib -- metrics::reading dump:: pro::recorder pro::power alerts:: ui::processes::props   # the readings
```

## Measuring coverage

CI measures it (`.github/workflows/coverage.yml`): the same tests as `cargo test --locked`, on
Windows and Linux, on pushes to main and on pull requests that touch code. It is report only: it
has no target and never fails a pull request, not even when the coverage tooling itself fails (a
download error, say): the job stays green and its summary and a warning say that coverage was not
measured in that run. The job summary has line coverage per module, and
the lcov and HTML reports are attached as an artifact (`coverage-Windows`, `coverage-Linux`).
The tests that need root (see above) are not part of the coverage run.

Locally (needs `cargo install cargo-llvm-cov --locked` and `rustup component add llvm-tools-preview`):

```sh
cargo llvm-cov --locked --html --open                     # run the tests, open the HTML report
cargo llvm-cov --locked --lcov --output-path lcov.info    # lcov file
pwsh scripts/coverage-summary.ps1 -Lcov lcov.info         # the per-module table CI shows
```

Numbers are per OS and must not be added together: a line behind `#[cfg(windows)]` is only
counted on Windows.

## Baseline

There is no coverage target yet. These are the starting figures, line coverage from the first CI
run (2026-12-13, commit `4307061`).


| Module | Windows | Linux |
|---|--:|--:|
| src/docker/ | 56.2 % | 72.8 % |
| src/engine/ | 70.4 % | 89.0 % |
| src/fonts/ | 91.7 % | 97.8 % |
| src/metrics/ | 89.2 % | 92.8 % |
| src/platform/ | 85.0 % | 76.4 % |
| src/pro/ | 87.4 % | 86.9 % |
| src/process/ | 92.2 % | 92.4 % |
| src/terminal/ | 95.4 % | 95.4 % |
| src/tray/ | 79.7 % | 94.3 % |
| src/ui/ | 42.4 % | 42.6 % |
| src/alerts.rs | 95.3 % | 95.3 % |
| src/cli.rs | 86.8 % | 99.2 % |
| src/fonts.rs | 97.7 % | 99.4 % |
| src/icon.rs | 75.4 % | 75.4 % |
| src/launch.rs | 95.5 % | 98.4 % |
| src/lowpower.rs | 99.3 % | 99.3 % |
| src/main.rs | 13.6 % | 43.9 % |
| src/palette.rs | 94.9 % | 94.9 % |
| src/screensaver.rs | 100.0 % | 100.0 % |
| src/settings.rs | 92.0 % | 92.0 % |
| src/shot.rs | 70.5 % | 70.1 % |
| src/skin.rs | 87.9 % | 88.4 % |
| src/startup.rs | 67.8 % | 72.7 % |
| src/taskmgr.rs | 57.8 % | 47.3 % |
| src/update.rs | 75.8 % | 82.2 % |
| **Total** | **64.7 %** | **66.9 %** |

Lines are lines the compiler produced code for (`DA` records in the lcov file); `cargo llvm-cov`'s
own line total differs by a few tenths of a percent. Why the OSes differ: the Windows runner's
Docker engine runs Windows containers, so the live Docker tests skip there (`src/docker/`); on
Linux they really run, and the Linux figure for `src/docker/` counts them (checked for #264: the
18 Docker tests ran in every Linux run on main, and since then the coverage job requires them;
72.9 % on Linux and 56.5 % on Windows on 2026-12-14, commit `12e0a59`); `src/engine/`,
`src/tray/` and `src/taskmgr.rs` have large Windows-only or Linux-only parts; `src/ui/` is about
42 % on both. The three large modules with the lowest coverage are `src/ui/` (about 23,000
lines), `src/docker/` (4,100 lines; 56 % on Windows, 73 % on Linux) and, on Windows,
`src/engine/` (70 %).
