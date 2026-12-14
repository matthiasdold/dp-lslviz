//! End-to-end tests against the real liblsl (installed by `cargo fetch-liblsl`).
//!
//! Ignored by default so `cargo test` works without liblsl. Run them with:
//! `cargo test -p lslviz-lsl -- --ignored`

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lslviz_lsl::{ChannelFormat, Inlet, Lsl, Outlet, StreamInfo, postprocessing, resolve_all};
use lslviz_testutil::{CountingAlloc, assert_no_alloc};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

/// The copy `cargo fetch-liblsl` put into target/debug.
fn lsl() -> Lsl {
    let name = match std::env::consts::OS {
        "windows" => "lsl.dll",
        "macos" => "liblsl.dylib",
        _ => "liblsl.so",
    };
    let path: PathBuf = [
        env!("CARGO_MANIFEST_DIR"),
        "..",
        "..",
        "target",
        "debug",
        name,
    ]
    .iter()
    .collect();
    Lsl::load(Some(&path)).expect("liblsl not found: run `cargo fetch-liblsl`")
}

#[test]
#[ignore = "needs liblsl: run `cargo fetch-liblsl`, then `cargo test -p lslviz-lsl -- --ignored`"]
fn loads_and_reports_versions() {
    let lsl = lsl();
    assert!(
        lsl.library_version() >= 114,
        "liblsl too old: {}",
        lsl.library_version()
    );
    let (a, b) = (lsl.local_clock(), lsl.local_clock());
    assert!(b >= a && a > 0.0);
}

#[test]
#[ignore = "needs liblsl: run `cargo fetch-liblsl`, then `cargo test -p lslviz-lsl -- --ignored`"]
fn publish_resolve_subscribe_roundtrip() {
    let lsl = lsl();
    let source_id = format!("lslviz-roundtrip-{}", std::process::id());
    let mut info = StreamInfo::new(
        &lsl,
        "lslviz-test",
        "EEG",
        4,
        1000.0,
        ChannelFormat::Float32,
        &source_id,
    )
    .expect("info");
    info.set_channel_labels(&["A", "B", "C", "D"])
        .expect("labels");
    let outlet = Outlet::new(&info, 0, 10).expect("outlet");

    // Discover our own stream among whatever else is on the network.
    let deadline = Instant::now() + Duration::from_secs(5);
    let found = loop {
        let all = resolve_all(&lsl, 1.0).expect("resolve");
        if let Some(i) = all.into_iter().find(|i| i.source_id() == source_id) {
            break i;
        }
        assert!(
            Instant::now() < deadline,
            "own stream not discovered (network blocked?)"
        );
    };
    assert_eq!(found.name(), "lslviz-test");
    assert_eq!(found.channel_count(), 4);
    assert_eq!(found.nominal_srate(), 1000.0);
    assert_eq!(found.channel_format(), ChannelFormat::Float32);

    let mut inlet = Inlet::new(&found, 5, true).expect("inlet");
    inlet
        .set_postprocessing(postprocessing::CLOCKSYNC)
        .expect("postprocessing");
    inlet.open(5.0).expect("open");

    // Channel labels travel only in the full metadata, not in discovery.
    assert!(found.channels().is_empty(), "resolved infos are short");
    let labels: Vec<String> = inlet
        .full_info(5.0)
        .expect("full info")
        .channels()
        .into_iter()
        .map(|c| c.label)
        .collect();
    assert_eq!(labels, ["A", "B", "C", "D"]);

    // 10 chunks of 100 samples; value = sample index * 10 + channel.
    let t0 = lsl.local_clock();
    let mut chunk = vec![0.0f32; 100 * 4];
    let (mut data, mut ts) = (vec![0.0f32; 4 * 500], vec![0.0f64; 500]);
    let mut received: Vec<f32> = Vec::with_capacity(4 * 1000);
    let mut stamps: Vec<f64> = Vec::with_capacity(1000);
    for k in 0..10usize {
        for (i, v) in chunk.iter_mut().enumerate() {
            *v = ((k * 100 + i / 4) * 10 + i % 4) as f32;
        }
        let last_ts = t0 + (k * 100 + 99) as f64 / 1000.0;
        assert_no_alloc(|| outlet.push_chunk_f32(&chunk, last_ts)).expect("push");
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while stamps.len() < 1000 && Instant::now() < deadline {
        let n = assert_no_alloc(|| inlet.pull_chunk_f32(&mut data, &mut ts, 0.5)).expect("pull");
        received.extend_from_slice(&data[..n * 4]);
        stamps.extend_from_slice(&ts[..n]);
    }
    assert_eq!(stamps.len(), 1000, "not all samples arrived");
    for (i, v) in received.iter().enumerate() {
        assert_eq!(*v, ((i / 4) * 10 + i % 4) as f32, "value {i}");
    }
    // Timestamps: first = t0, spaced by 1 ms (same machine: offset ≈ 0).
    assert!(
        (stamps[0] - t0).abs() < 1e-3,
        "first timestamp {} vs {t0}",
        stamps[0]
    );
    assert!((stamps[999] - stamps[0] - 0.999).abs() < 1e-6);
    assert!(inlet.time_correction(2.0).expect("time correction").abs() < 0.01);

    // Errors are values, not crashes.
    assert!(
        outlet.push_chunk_f32(&[1.0, 2.0, 3.0], 0.0).is_err(),
        "3 values for 4 channels"
    );
}

#[test]
fn missing_library_gives_a_helpful_error() {
    // Runs without liblsl too: a bogus explicit path is reported first.
    if let Err(e) = Lsl::load(Some(std::path::Path::new("/definitely/not/here/liblsl.so"))) {
        let msg = e.to_string();
        assert!(
            msg.contains("/definitely/not/here/liblsl.so: not found"),
            "{msg}"
        );
        assert!(msg.contains("cargo fetch-liblsl"), "{msg}");
    }
    // (If a system-wide liblsl exists, loading succeeds through the fallback,
    // which is also correct behaviour.)
}

#[test]
#[ignore = "needs liblsl: run `cargo fetch-liblsl`, then `cargo test -p lslviz-lsl -- --ignored`"]
fn string_markers_roundtrip() {
    let lsl = lsl();
    let source_id = format!("lslviz-markers-{}", std::process::id());
    let info = StreamInfo::new(
        &lsl,
        "lslviz-test-markers",
        "Markers",
        1,
        0.0,
        ChannelFormat::String,
        &source_id,
    )
    .expect("info");
    let outlet = Outlet::new(&info, 0, 10).expect("outlet");
    let deadline = Instant::now() + Duration::from_secs(5);
    let found = loop {
        let all = resolve_all(&lsl, 1.0).expect("resolve");
        if let Some(i) = all.into_iter().find(|i| i.source_id() == source_id) {
            break i;
        }
        assert!(Instant::now() < deadline, "own stream not discovered");
    };
    let mut inlet = Inlet::new(&found, 5, true).expect("inlet");
    inlet.open(5.0).expect("open");
    let mut out = Vec::new();
    assert_eq!(
        inlet.pull_sample_strings(&mut out, 0.0).expect("pull"),
        None
    );
    let t = lsl.local_clock();
    outlet.push_strings(&["stim ü"], t).expect("push");
    let deadline = Instant::now() + Duration::from_secs(5);
    let ts = loop {
        if let Some(ts) = inlet.pull_sample_strings(&mut out, 0.2).expect("pull") {
            break ts;
        }
        assert!(Instant::now() < deadline, "marker not received");
    };
    assert_eq!(out, ["stim ü"]);
    assert!((ts - t).abs() < 1e-6, "timestamp {ts} vs {t}");
}
