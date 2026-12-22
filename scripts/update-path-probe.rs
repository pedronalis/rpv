#![allow(dead_code, non_camel_case_types)]

// The probe compiles the updater from an actual Git tag, without building the player.
mod ed25519;
mod update;

mod controls {
    pub fn state_path() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var_os("XDG_STATE_HOME").expect("isolated state"))
            .join("rpv/posicoes.tsv")
    }
}

mod settings {
    pub fn atomic_rename(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
        std::fs::rename(from, to)
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mode = args.next().expect("mode");
    if mode == "offer" {
        let current = args.next().expect("current tag");
        let asset = args.next().expect("asset");
        let json = std::fs::read_to_string(args.next().expect("release response"))
            .expect("read release response");
        match update::parse_release_json_with(&json, &asset, false) {
            Ok(release) => println!("{}", update::is_newer(&current, &release.version)),
            Err(error) => {
                eprintln!("{error}");
                std::process::exit(2);
            }
        }
        return;
    }
    #[cfg(appimage_proof)]
    if mode == "check" || mode == "apply" {
        let current = update::current_version().expect("compiled release version");
        let release = update::check_latest(&current).expect("query loopback release");
        if mode == "check" {
            assert!(release.is_none());
            return;
        }
        let release = release.expect("expected available release");
        let expected_version = args.next().expect("expected version");
        assert_eq!(release.version, expected_version);
        let outcome = update::download_and_apply(&release, |_| {}, || {})
            .expect("verify signed manifest and update AppImage");
        let update::ApplyOutcome::ReadyToRelaunch(path) = outcome else {
            panic!("expected AppImage replacement");
        };
        assert_eq!(
            path,
            std::path::PathBuf::from(std::env::var_os("APPIMAGE").unwrap())
        );
        return;
    }
    panic!("unknown probe mode: {mode}");
}
