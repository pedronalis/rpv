use std::{fs::File, io::BufReader, process::ExitCode};

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("uso: rpv-timing-check <csv> [--fps <fonte>] [--isolated]");
        return ExitCode::from(2);
    };
    let rows = match File::open(&path).and_then(|f| rpv::timing::read(BufReader::new(f))) {
        Ok(rows) => rows,
        Err(e) => {
            eprintln!("{path}: {e}");
            return ExitCode::from(2);
        }
    };
    let r = rpv::timing::analyze(&rows);
    let hz = if r.refresh_ns > 0 {
        1e9 / r.refresh_ns as f64
    } else {
        0.0
    };
    println!(
        "quadros: {} · atualização: {:.3} Hz · atualizações sem quadro novo: {} · sem relatório: {} · pior intervalo: {:.3} ms",
        r.frames,
        hz,
        r.missed,
        r.unreported,
        r.worst_interval_ns as f64 / 1e6
    );
    let args: Vec<_> = std::env::args().collect();
    let isolated = args.iter().any(|s| s == "--isolated");
    if isolated && !args.iter().any(|s| s == "--fps") {
        eprintln!("--isolated exige --fps");
        return ExitCode::from(2);
    }
    let mut media_ok = true;
    if let Some(i) = args.iter().position(|s| s == "--fps") {
        let Some(fps) = args
            .get(i + 1)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|f| f.is_finite() && *f > 0.0)
        else {
            return ExitCode::from(2);
        };
        let media = rpv::timing::analyze_media(&rows, fps);
        println!(
            "trocas: {} · repetições: {}–{} · cadência incorreta: {} · desvio máximo: {:.3} ms",
            media.transitions,
            media.min_repeats,
            media.max_repeats,
            media.bad_cadence,
            media.max_av_error_ns as f64 / 1e6
        );
        println!(
            "vblank mediano: {:.6} ms · fase residual nas trocas: {:.6} ms · desvio da escolha ({} apresentações): {:.6} ms",
            media.vblank_interval_ns as f64 / 1e6,
            media.max_residual_phase_ns as f64 / 1e6,
            media.choice_presentations,
            media.max_choice_error_ns as f64 / 1e6
        );
        println!(
            "intervalos com jitter > 1/2/3 ms: {}/{}/{}",
            media.vblank_jitter_over_ms[0],
            media.vblank_jitter_over_ms[1],
            media.vblank_jitter_over_ms[2]
        );
        for e in &media.total_excesses {
            println!(
                "seq={} · fonte={:.6} s · total={:.6} ms · jitter={:.6} ms · residual={:.6} ms · explicado={}",
                e.seq,
                e.source_pts_us as f64 / 1e6,
                e.total_ns as f64 / 1e6,
                e.jitter_ns as f64 / 1e6,
                e.residual_ns as f64 / 1e6,
                e.explained()
            );
        }
        media_ok = media.transitions > 1
            && media.bad_cadence == 0
            && if isolated {
                media.vblank_interval_ns > 0
                    && media.max_choice_error_ns <= 10_000_000
                    && media.choice_presentations == r.frames
                    && media.total_excesses.iter().all(|e| e.explained())
            } else {
                media.max_av_error_ns <= 10_000_000
            };
    }
    if r.frames < 2 || r.missed > 0 || r.unreported > 0 || !media_ok {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
