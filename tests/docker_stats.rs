//! Live test of the container stats against a local Docker engine (#256, rules 63 and 64 of
//! `tmop::docker::backend`): the real stats stream of a busybox container, read the way TMOP
//! reads it (`StatsReader`, `ContainerStats`), for a few seconds.
//!
//! Skips when no engine answers (fails instead with `TMOP_TEST_REQUIRE_DOCKER`, see
//! `tests/common`). The container is named `tmop-test-stats-*` and force-removed when the test
//! ends, even on failure.

mod common;

use bollard::container::{StartContainerResult, StopContainerResult};
use bollard::models::ContainerCreateBody;
use bollard::query_parameters::{CreateContainerOptionsBuilder, StatsOptionsBuilder, StopContainerOptionsBuilder};
use bollard::Docker;
use common::{engine, ensure_image, remove_container, suffix, TEST_IMAGE};
use futures_util::StreamExt;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tmop::docker::backend::{ContainerStats, StatsReader};
use tmop::docker::model::StatsSample;

/// Keeps one CPU busy and writes now and then, so CPU and block I/O move.
const CMD: &str = "i=0; while true; do i=$((i+1)); if [ $((i % 50000)) -eq 0 ]; then echo $i > /tmp/tick; sync; fi; done";

/// Samples to read before stopping the container.
const SAMPLES: usize = 5;

/// Removes the container when dropped.
struct Cleanup<'a> {
    rt: &'a tokio::runtime::Runtime,
    docker: Docker,
    name: String,
}

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        self.rt.block_on(remove_container(&self.docker, &self.name));
    }
}

/// What the stream gave: the samples while the container ran, its history, and the samples that
/// came after it was stopped, with the time (seconds since 1970) the stop returned.
struct Read {
    running: Vec<StatsSample>,
    hist: ContainerStats,
    after_stop: Vec<StatsSample>,
    stopped_at: f64,
}

async fn read_stats(docker: &Docker, name: &str) -> Result<Read, String> {
    let opts = CreateContainerOptionsBuilder::default().name(name).build();
    let body = ContainerCreateBody { image: Some(TEST_IMAGE.into()), cmd: Some(vec!["sh".into(), "-c".into(), CMD.into()]), ..Default::default() };
    docker.create_container(Some(opts), body).await.map_err(|e| e.to_string())?;
    docker.start_container(name, None).await.map_err(|e| e.to_string())?;
    // Rule 71: a second start answers "already started" (the engine's 304), which TMOP shows as
    // information, not as a failure.
    match docker.start_container(name, None).await.map_err(|e| e.to_string())? {
        StartContainerResult::AlreadyStarted => {}
        other => return Err(format!("a second start of a running container answered {other:?}")),
    }

    let mut stream = docker.stats(name, Some(StatsOptionsBuilder::default().stream(true).one_shot(false).build()));
    let mut reader = StatsReader::default();
    let mut hist = ContainerStats::default();
    let mut running = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(40);
    while running.len() < SAMPLES {
        let left = deadline.saturating_duration_since(Instant::now());
        let resp = match tokio::time::timeout(left, stream.next()).await {
            Err(_) => return Err(format!("only {} samples in 40 s", running.len())),
            Ok(None) => return Err(format!("the stream ended after {} samples", running.len())),
            Ok(Some(r)) => r.map_err(|e| e.to_string())?,
        };
        let now = Instant::now();
        if let Some((sample, arrival)) = reader.read(&resp, now, tmop::metrics::sample_time::now().as_secs_f64()) {
            hist.push(sample, arrival, now);
            running.push(sample);
        }
    }

    let stop = || docker.stop_container(name, Some(StopContainerOptionsBuilder::default().t(1).build()));
    stop().await.map_err(|e| e.to_string())?;
    match stop().await.map_err(|e| e.to_string())? {
        StopContainerResult::AlreadyStopped => {}
        other => return Err(format!("a second stop of a stopped container answered {other:?}")),
    }
    let stopped_at = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    // What the stream sends for the next few seconds, until it ends.
    let mut after_stop = Vec::new();
    let until = Instant::now() + Duration::from_secs(4);
    loop {
        let left = until.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, stream.next()).await {
            Err(_) | Ok(None) | Ok(Some(Err(_))) => break,
            Ok(Some(Ok(resp))) => {
                if let Some((sample, _)) = reader.read(&resp, Instant::now(), tmop::metrics::sample_time::now().as_secs_f64()) {
                    after_stop.push(sample);
                }
            }
        }
    }
    Ok(Read { running, hist, after_stop, stopped_at })
}

#[test]
fn stats_of_a_live_container_follow_the_rules() {
    let Some((rt, docker)) = engine() else { return };
    rt.block_on(ensure_image(&docker)).expect("pull test image");
    let name = format!("tmop-test-stats-{}", suffix());
    let cleanup = Cleanup { rt: &rt, docker: docker.clone(), name: name.clone() };
    let read = rt.block_on(read_stats(&docker, &name));
    drop(cleanup);
    let Read { running, hist, after_stop, stopped_at } = read.expect("read the stats of a running container");

    // The first message: no CPU share and no rates (no reading, never 0); what one message holds
    // is there.
    let first = &running[0];
    assert_eq!((first.cpu_pct, first.net_rx_bps, first.net_tx_bps, first.blk_read_bps, first.blk_write_bps), (None, None, None, None, None), "first sample: {first:?}");
    assert!(first.mem_used.is_some(), "memory in use is read from one message: {first:?}");

    // Every sample carries the engine's time, and it rises.
    let reads: Vec<f64> = running.iter().map(|s| s.read.expect("the engine stamps every message")).collect();
    assert!(reads.windows(2).all(|w| w[1] > w[0]), "read stamps rise: {reads:?}");
    // For the CI log: the engine's intervals and which figures it sends (a figure it leaves out
    // is no reading in TMOP, see rule 65 on totals).
    // In CI it goes to the job summary as well, since a passing test's output is not shown.
    let gaps: Vec<String> = reads.windows(2).map(|w| format!("{:.3}", w[1] - w[0])).collect();
    let mut log = format!("docker stats: intervals between read stamps {gaps:?} s; axis gaps {:?}\n", hist.times.iter().map(|s| s.gap).collect::<Vec<_>>());
    for s in &running {
        log.push_str(&format!("docker stats: cpu {:?} mem {:?}/{:?} net {:?}/{:?} blk {:?}/{:?} pids {:?}\n", s.cpu_pct, s.mem_used, s.mem_limit, s.net_rx_bps, s.net_tx_bps, s.blk_read_bps, s.blk_write_bps, s.pids));
    }
    eprint!("{log}");
    if let Ok(summary) = std::env::var("GITHUB_STEP_SUMMARY") {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(summary) {
            let _ = writeln!(f, "\n```text\n{log}```");
        }
    }
    // The engine's clock is this machine's (a local engine on Linux): its stamps are now-ish.
    assert!((reads[SAMPLES - 1] - stopped_at).abs() < 60.0, "read {} vs now {stopped_at}", reads[SAMPLES - 1]);
    // The axis of the graphs rises too.
    let ts: Vec<f64> = hist.times.iter().map(|s| s.t).collect();
    assert_eq!(ts.len(), SAMPLES);
    assert!(ts.windows(2).all(|w| w[1] > w[0]), "the graph axis rises: {ts:?}");

    // After the first: a CPU share for the busy container; every figure there is finite and not
    // negative.
    for s in &running[1..] {
        let cpu = s.cpu_pct.unwrap_or_else(|| panic!("a CPU share from the second message on: {s:?}"));
        assert!(cpu.is_finite() && cpu >= 0.0, "{s:?}");
        for r in [s.net_rx_bps, s.net_tx_bps, s.blk_read_bps, s.blk_write_bps].into_iter().flatten() {
            assert!(r.is_finite() && r >= 0.0, "rates finite and not negative: {s:?}");
        }
        assert!(s.mem_pct.is_none_or(|p| p.is_finite() && p >= 0.0), "{s:?}");
    }
    assert!(running[1..].iter().any(|s| s.cpu_pct.is_some_and(|c| c > 1.0)), "the busy loop shows: {running:?}");

    // A stopped container yields no further samples: what the stream sends after the stop
    // carries no stats (or the stream ends). One taken just before the stop may still come.
    assert!(after_stop.iter().all(|s| s.read.is_some_and(|r| r <= stopped_at + 1.0)), "samples after the stop at {stopped_at}: {after_stop:?}");
}
