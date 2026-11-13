use std::{fs::File, io::BufReader, process::ExitCode};

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!(
            "uso: rpv-timing-check <csv> [--fps <fonte>] [--isolated] [--source-pts <microseconds.txt>] [--exact] [--interp <perfil.csv>]"
        );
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
    // Exact pacing under VRR has no refresh grid: the grid's rules (refreshes without a new
    // frame, cadence against the vblank) do not apply; the frame changes are measured instead.
    let vrr =
        args.iter().any(|s| s == "--exact") && rpv::timing::variable_refresh(&rows, r.refresh_ns);
    if vrr {
        println!("VRR: sim · as réguas da grade fixa não se aplicam");
    }
    let mut fps_arg = None;
    let isolated = args.iter().any(|s| s == "--isolated");
    if (isolated || args.iter().any(|s| s == "--source-pts")) && !args.iter().any(|s| s == "--fps")
    {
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
        fps_arg = Some(fps);
        let source = if let Some(i) = args.iter().position(|s| s == "--source-pts") {
            let Some(path) = args.get(i + 1) else {
                return ExitCode::from(2);
            };
            let parsed = std::fs::read_to_string(path).and_then(|s| {
                s.lines()
                    .map(|line| {
                        line.parse::<i64>()
                            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
                    })
                    .collect::<Result<Vec<_>, _>>()
            });
            match parsed {
                Ok(pts) => Some(pts),
                Err(e) => {
                    eprintln!("source PTS: {e}");
                    return ExitCode::from(2);
                }
            }
        } else {
            None
        };
        let media = if let Some(source) = source.as_deref() {
            println!(
                "referência de cadência: {} PTS do arquivo-fonte",
                source.len()
            );
            match rpv::timing::analyze_media_with_source_pts(&rows, fps, source) {
                Ok(report) => report,
                Err(e) => {
                    eprintln!("source PTS: {e}");
                    return ExitCode::from(2);
                }
            }
        } else {
            rpv::timing::analyze_media(&rows, fps)
        };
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
            && (vrr || media.bad_cadence == 0)
            && media.max_av_error_ns <= 10_000_000;
    }
    let mut interp_ok = true;
    if let Some(i) = args.iter().position(|s| s == "--interp") {
        let profile = args.get(i + 1).map(std::fs::read_to_string);
        let Some(Ok(profile)) = profile else {
            eprintln!("--interp precisa do perfil (RPV_INTERP_PROFILE)");
            return ExitCode::from(2);
        };
        let profile: Vec<(u64, String)> = profile
            .lines()
            .skip(1)
            .filter_map(|l| {
                let mut f = l.split(',');
                Some((f.next()?.parse().ok()?, f.next()?.to_owned()))
            })
            .collect();
        let e = rpv::timing::analyze_interp(&rows, &profile, r.refresh_ns);
        println!(
            "interpolação: {} de {} quadros construídos · pares atrasados: {} · desvio do áudio: {:.3} ms · passo do instante: {:.3} ms",
            e.built,
            e.shown,
            e.late,
            e.max_av_error_ns as f64 / 1e6,
            e.max_step_error_ns as f64 / 1e6
        );
        interp_ok = e.passed();
    }
    let mut exact_ok = true;
    if args.iter().any(|s| s == "--exact") {
        let e = rpv::timing::analyze_exact(&rows);
        println!(
            "erro de horário p99/p99,9/máx: {:.3}/{:.3}/{:.3} ms · antes do horário: {} (pior {:.3} ms) · com horário: {}",
            e.p99_error_ns as f64 / 1e6,
            e.p999_error_ns as f64 / 1e6,
            e.max_error_ns as f64 / 1e6,
            e.early,
            e.most_early_ns as f64 / 1e6,
            e.presents
        );
        println!(
            "irregularidade dentro do quadro: {:.3} ms (seq={}) em {} quadros",
            e.max_irregularity_ns as f64 / 1e6,
            e.worst_seq,
            e.frames
        );
        exact_ok = e.passed();
        if vrr {
            let v = rpv::timing::analyze_vrr(&rows, fps_arg.map(|f| (1e9 / f).round() as u64));
            println!(
                "trocas de quadro a ±2 ms do passo ({:.3} ms): {} de {} · pior {:.3} ms (seq={}) · quadros pulados: {} · apresentações por quadro: {}–{}",
                v.step_ns as f64 / 1e6,
                v.within,
                v.changes,
                v.max_error_ns as f64 / 1e6,
                v.worst_seq,
                v.skipped,
                v.min_presents,
                v.max_presents
            );
            exact_ok = v.passed();
        }
    }
    if r.frames < 2
        || (r.missed > 0 && !vrr)
        || r.unreported > 0
        || !media_ok
        || !exact_ok
        || !interp_ok
    {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
