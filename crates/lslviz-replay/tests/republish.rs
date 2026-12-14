//! End to end against the real liblsl: a generated XDF file is replayed and
//! received through an inlet. Ignored by default (needs liblsl); run with
//! `cargo test -p lslviz-replay -- --ignored`.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use lslviz_lsl::{Inlet, Lsl, resolve_all};
use lslviz_replay::{Command, Event, Options, Player, State};
use lslviz_xdf::XdfWriter;
use lslviz_xdf::writer::{strings, values};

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
#[ignore = "needs liblsl: run `cargo fetch-liblsl`, then `cargo test -p lslviz-replay -- --ignored`"]
fn replayed_file_arrives_with_its_values_spacing_and_metadata() {
    // 2 ch int16 @ 100 Hz, 2 s, value = sample index; a 0.5 s gap after
    // sample 99 (kept in the republished timestamps).
    let mut w = XdfWriter::new();
    w.stream_header(7, "Replayed", "EEG", "int16", 100.0, &["Fz", "Cz"]);
    w.stream_header(8, "Events", "Markers", "string", 0.0, &["m"]);
    let stamp = |i: usize| 1000.0 + i as f64 / 100.0 + if i >= 100 { 0.5 } else { 0.0 };
    for chunk in 0..20 {
        let samples: Vec<_> = (0..10)
            .map(|k| {
                let i = chunk * 10 + k;
                (Some(stamp(i)), values(&[i as i16, -(i as i16)]))
            })
            .collect();
        w.samples(7, &samples);
    }
    w.samples(8, &[(Some(1001.0), strings(&["stim"]))]);
    let path = std::env::temp_dir().join(format!("lslviz-republish-{}.xdf", std::process::id()));
    std::fs::write(&path, w.into_bytes()).expect("write");

    let lsl = lsl();
    let options = Options {
        speed: 4.0,
        ..Options::default()
    };
    let player = Player::start(&lsl, &path, options).expect("thread");
    let deadline = Instant::now() + Duration::from_secs(5);
    let info = loop {
        match player.poll_event() {
            Some(Event::Opened(i)) => break i,
            Some(Event::Failed(e)) => panic!("open failed: {e}"),
            None => {}
        }
        assert!(Instant::now() < deadline, "file not opened");
        std::thread::sleep(Duration::from_millis(5));
    };
    assert!((info.duration - 2.49).abs() < 1e-9, "{}", info.duration);
    assert_eq!(info.markers.len(), 1);
    let sid = info.streams[0].source_id.clone();
    assert!(
        sid.starts_with("dp-lslviz-replay:") && sid.ends_with(":7"),
        "{sid}"
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    let found = loop {
        let all = resolve_all(&lsl, 1.0).expect("resolve");
        if let Some(i) = all.into_iter().find(|i| i.source_id() == sid) {
            break i;
        }
        assert!(Instant::now() < deadline, "replayed stream not discovered");
    };
    assert_eq!(found.name(), "Replayed");
    let mut inlet = Inlet::new(&found, 5, true).expect("inlet");
    inlet.open(5.0).expect("open");
    let full = inlet.full_info(5.0).expect("full info");
    let labels: Vec<String> = full.channels().into_iter().map(|c| c.label).collect();
    assert_eq!(labels, ["Fz", "Cz"]);

    let started = Instant::now();
    player.send(Command::Play);
    let (mut data, mut ts) = (vec![0.0f32; 400], vec![0.0f64; 200]);
    let mut got = 0;
    while got < 200 {
        got += inlet
            .pull_chunk_f32(&mut data[got * 2..], &mut ts[got..], 0.2)
            .expect("pull");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "only {got} samples"
        );
    }
    let took = started.elapsed().as_secs_f64();
    // 2.49 s of file at 4×: about 0.62 s.
    assert!((0.5..1.5).contains(&took), "took {took} s");
    for (i, pair) in data[..400].as_chunks::<2>().0.iter().enumerate() {
        assert_eq!(*pair, [i as f32, -(i as f32)]);
    }
    // File pace: the recorded spacing and the gap, not wall-clock spacing.
    for i in 1..200 {
        let want = stamp(i) - stamp(i - 1);
        assert!((ts[i] - ts[i - 1] - want).abs() < 1e-6, "step {i}");
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while player.status().state() != State::Ended {
        assert!(Instant::now() < deadline, "end not reached");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(inlet);
    player.join();
    let _ = std::fs::remove_file(&path);
}
