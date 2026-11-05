use std::{fs::File, io::BufReader, process::ExitCode};

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("uso: rpv-timing-check <csv>");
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
    let hz = if r.refresh_ns > 0 { 1e9 / r.refresh_ns as f64 } else { 0.0 };
    println!(
        "quadros: {} · atualização: {:.3} Hz · atualizações sem quadro novo: {} · sem relatório: {} · pior intervalo: {:.3} ms",
        r.frames,
        hz,
        r.missed,
        r.unreported,
        r.worst_interval_ns as f64 / 1e6
    );
    if r.frames < 2 || r.missed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}
