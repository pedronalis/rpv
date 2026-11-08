fn main() {
    let run = || -> rpv_image_vk::Result<()> {
        let permit = rpv_image_vk::Permit::from_env()?;
        let ctx = rpv_image_vk::Context::new(permit)?;
        let report = serde_json::to_string_pretty(&ctx.capabilities()?)?;
        ctx.check()?;
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        match args.as_slice() {
            [] => println!("{report}"),
            [flag, path] if flag == "--output" => {
                use std::io::Write;
                // Proofs never overwrite evidence from an earlier candidate.
                let mut file = std::fs::File::options()
                    .write(true)
                    .create_new(true)
                    .open(path)?;
                writeln!(file, "{report}")?;
            }
            _ => return Err(rpv_image_vk::Error::Invalid("expected [--output PATH]")),
        }
        Ok(())
    };
    if let Err(error) = run() {
        eprintln!("{error}");
        std::process::exit(if matches!(error, rpv_image_vk::Error::Guard(_)) {
            75
        } else {
            1
        });
    }
}
