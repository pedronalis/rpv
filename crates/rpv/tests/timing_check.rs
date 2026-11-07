use std::{
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

const CSV: &str = include_str!("fixtures/vblank-jitter.csv");
static ID: AtomicUsize = AtomicUsize::new(0);

fn check(csv: &str, isolated: bool) -> std::process::Output {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/timing-check-tests");
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join(format!(
        "rpv-timing-{}-{}.csv",
        std::process::id(),
        ID.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&path, csv).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rpv-timing-check"));
    cmd.arg(&path).args(["--fps", "25"]);
    if isolated {
        cmd.arg("--isolated");
    }
    let output = cmd.output().unwrap();
    std::fs::remove_file(path).unwrap();
    output
}

#[test]
fn measured_jitter_never_exempts_the_total_limit_in_either_mode() {
    // First transition at seq 4: total 11 ms = choice 8 ms + jitter 3 ms.
    assert!(!check(CSV, false).status.success());
    let isolated = check(CSV, true);
    assert!(
        !isolated.status.success(),
        "{}",
        String::from_utf8_lossy(&isolated.stdout)
    );
}

#[test]
fn isolated_rejects_unexplained_phase_error() {
    let csv = CSV.replace(
        "1051000000,16000000,51000000",
        "1048000000,16000000,51000000",
    );
    assert!(!check(&csv, true).status.success());
}

#[test]
fn isolated_limit_includes_exactly_ten_milliseconds() {
    let csv = CSV.replace("16000000,51000000", "16000000,50000000");
    let rows = rpv::timing::read(csv.as_bytes()).unwrap();
    let r = rpv::timing::analyze_media(&rows, 25.0);
    assert_eq!(r.max_av_error_ns, 10_000_000);
    assert!(check(&csv, true).status.success());
    assert!(check(&csv, false).status.success());
}

#[test]
fn missing_timing_report_fails_both_gates() {
    let steady = CSV.replace(
        "1051000000,16000000,51000000",
        "1048000000,16000000,48000000",
    );
    assert!(check(&steady, false).status.success());
    let csv = steady
        .lines()
        .filter(|line| !line.starts_with("2,"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!check(&csv, false).status.success());
    assert!(!check(&csv, true).status.success());
}

#[test]
fn jitter_decomposition_preserves_signed_nanoseconds_from_csv() {
    let rows = rpv::timing::read(CSV.as_bytes()).unwrap();
    let r = rpv::timing::analyze_media(&rows, 25.0);
    assert_eq!(r.choice_presentations, 12);
    assert_eq!(r.vblank_interval_ns, 16_000_000);
    assert_eq!(r.vblank_jitter_over_ms, [2, 2, 0]);
    assert_eq!(r.max_av_error_ns, 11_000_000);
    assert_eq!(r.max_residual_phase_ns, 8_000_000);
    assert_eq!(r.max_choice_error_ns, 0);
    assert_eq!(r.total_excesses.len(), 1);
    let e = &r.total_excesses[0];
    assert_eq!(
        (e.seq, e.total_ns, e.jitter_ns, e.residual_ns),
        (4, 11_000_000, 3_000_000, 8_000_000)
    );
    assert!(e.explained());
}

#[test]
fn early_vblank_keeps_negative_jitter_sign() {
    let csv = CSV
        .replace(
            "3,0,1032000000,1032000000,16000000,32000000",
            "3,40000,1032000000,1029000000,16000000,29000000",
        )
        .replace(
            "1051000000,16000000,51000000",
            "1048000000,16000000,48000000",
        );
    let rows = rpv::timing::read(csv.as_bytes()).unwrap();
    let r = rpv::timing::analyze_media(&rows, 25.0);
    let e = &r.total_excesses[0];
    assert_eq!(
        (e.seq, e.total_ns, e.jitter_ns, e.residual_ns),
        (3, -11_000_000, -3_000_000, -8_000_000)
    );
    assert!(!check(&csv, true).status.success());
    assert!(!check(&csv, false).status.success());
}

#[test]
fn repeated_frame_is_checked_at_its_actual_presentation_time() {
    // Keep the same PTS/run lengths, but make a repeat arrive 20 ms too late for this frame.
    let csv = CSV.replace(
        "1064000000,16000000,64000000",
        "1064000000,16000000,92000000",
    );
    let rows = rpv::timing::read(csv.as_bytes()).unwrap();
    let r = rpv::timing::analyze_media(&rows, 25.0);
    assert_eq!(r.bad_cadence, 0);
    assert_eq!(r.max_choice_error_ns, 20_000_000);
    assert!(!check(&csv, true).status.success());
}

#[test]
fn final_frame_can_remain_visible_after_source_eof() {
    // No later source frame exists, so displaying the last frame is still the right choice.
    let csv = CSV
        .replace(
            "1176000000,16000000,176000000",
            "1176000000,16000000,276000000",
        )
        .replace(
            "1051000000,16000000,51000000",
            "1048000000,16000000,48000000",
        );
    let rows = rpv::timing::read(csv.as_bytes()).unwrap();
    let r = rpv::timing::analyze_media(&rows, 25.0);
    assert_eq!(r.max_choice_error_ns, 0);
    assert!(check(&csv, true).status.success());
}
