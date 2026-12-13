use rpv_vkvideo::bench::{
    BenchConfig, compare_reports, format_summary, from_json, run_benchmark, to_json,
};
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut cfg = BenchConfig::default();
    let mut out_json: Option<PathBuf> = None;
    let mut out_txt: Option<PathBuf> = None;
    let mut compare: Option<(PathBuf, PathBuf)> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--native-only" => cfg.native_only = true,
            "--quick" => cfg.quick = true,
            "--with-cold" => cfg.with_cold = true,
            "--out" => {
                let Some(p) = args.next() else {
                    eprintln!("rpv-motion-bench: --out requires a path");
                    return ExitCode::from(2);
                };
                out_json = Some(PathBuf::from(p));
            }
            "--txt" => {
                let Some(p) = args.next() else {
                    eprintln!("rpv-motion-bench: --txt requires a path");
                    return ExitCode::from(2);
                };
                out_txt = Some(PathBuf::from(p));
            }
            "--compare" => {
                let (Some(a), Some(b)) = (args.next(), args.next()) else {
                    eprintln!("rpv-motion-bench: --compare requires <before.json> <after.json>");
                    return ExitCode::from(2);
                };
                compare = Some((PathBuf::from(a), PathBuf::from(b)));
            }
            other => {
                eprintln!("rpv-motion-bench: unknown flag {other}");
                return ExitCode::from(2);
            }
        }
    }

    if let Some((before_path, after_path)) = compare {
        let before_str = match std::fs::read_to_string(&before_path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("rpv-motion-bench: reading {}: {e}", before_path.display());
                return ExitCode::FAILURE;
            }
        };
        let after_str = match std::fs::read_to_string(&after_path) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("rpv-motion-bench: reading {}: {e}", after_path.display());
                return ExitCode::FAILURE;
            }
        };
        let before = match from_json(&before_str) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("rpv-motion-bench: parsing {}: {e}", before_path.display());
                return ExitCode::FAILURE;
            }
        };
        let after = match from_json(&after_str) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("rpv-motion-bench: parsing {}: {e}", after_path.display());
                return ExitCode::FAILURE;
            }
        };
        let res = compare_reports(&before, &after);
        println!("{}", res.summary);
        return if res.passed {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }

    let report = match run_benchmark(&cfg) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("rpv-motion-bench: {e}");
            return ExitCode::FAILURE;
        }
    };
    let summary = format_summary(&report);
    println!("{summary}");
    if let Some(path) = out_json {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&path, to_json(&report)) {
            eprintln!("rpv-motion-bench: writing {}: {e}", path.display());
            return ExitCode::FAILURE;
        }
        let txt_path = out_txt.unwrap_or_else(|| path.with_extension("txt"));
        let _ = std::fs::write(&txt_path, &summary);
    } else if let Some(txt_path) = out_txt {
        if let Some(parent) = txt_path.parent()
            && !parent.as_os_str().is_empty()
        {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&txt_path, &summary);
    }
    ExitCode::SUCCESS
}
