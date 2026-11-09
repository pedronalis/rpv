fn function(source: &str, name: &str) -> String {
    let start = source.find(&format!("fn {name}(")).unwrap();
    let open = start + source[start..].find('{').unwrap();
    let mut depth = 1;
    let mut end = open + 1;
    while depth > 0 {
        match source.as_bytes()[end] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => (),
        }
        end += 1;
    }
    source[start..end].to_owned()
}
pub fn production(kernels: &str, template: &str) -> String {
    let common = [
        "matrix_sample",
        "pf",
        "pq_decode",
        "pq_encode",
        "srgb_decode",
        "decode",
        "encode",
        "hlg_gamma",
        "color_sample",
        "hermite",
        "tone_sample",
        "pcg",
        "noise_hash",
        "noise_lsb",
    ]
    .map(|name| function(kernels, name))
    .join("\n")
    .replace("p[", "params[parameter_base + ");
    let common=common.replace("fn pf(i:u32)->f32 {", "fn pf(i:u32)->f32 {if parameter_base==192u&&params[50u]!=0u {return bitcast<f32>(peak_state[16u+i]);}");
    template.replace("COMMON_MATH", &common)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn offsets_are_global(source: &str) -> bool {
        use naga::{Expression as E, Function, GlobalVariable, Handle};
        let module = naga::front::wgsl::parse_str(source).unwrap();
        let params = module
            .global_variables
            .iter()
            .find(|(_, v)| v.name.as_deref() == Some("params"))
            .unwrap()
            .0;
        let offset = module
            .global_variables
            .iter()
            .find(|(_, v)| matches!(v.name.as_deref(), Some("base" | "parameter_base")))
            .unwrap()
            .0;
        fn depends(f: &Function, e: Handle<E>, offset: Handle<GlobalVariable>) -> bool {
            match f.expressions[e] {
                E::GlobalVariable(h) => h == offset,
                E::Load { pointer } => depends(f, pointer, offset),
                E::Binary { left, right, .. } => {
                    depends(f, left, offset) || depends(f, right, offset)
                }
                _ => false,
            }
        }
        for name in ["matrix_sample", "color_sample", "pf"] {
            let f = module
                .functions
                .iter()
                .find(|(_, f)| f.name.as_deref() == Some(name))
                .unwrap()
                .1;
            let mut n = 0;
            for (_, e) in f.expressions.iter() {
                if let E::Access { base, index } = e
                    && matches!(f.expressions[*base],E::GlobalVariable(h) if h==params)
                {
                    n += 1;
                    if !depends(f, *index, offset) {
                        return false;
                    }
                }
            }
            if n == 0 {
                return false;
            }
        }
        true
    }
    #[test]
    fn shared_job_parameters_cannot_be_shadowed_by_pixel_base() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        )
        .replace("FORMAT", "rgba32float");
        assert!(
            offsets_are_global(&source),
            "matrix/color params must depend on global Job block offset, never the local pixel base"
        );
        let buggy = source.replace("parameter_base", "base");
        assert!(
            !offsets_are_global(&buggy),
            "negative control must detect local shadowing"
        );
    }
}
