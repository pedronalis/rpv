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
        "bt2020_oetf",
        "bt2020_oetf_inv",
        "matrix_sample",
        "pf",
        "wide",
        "wide_add",
        "wide_mul",
        "wide_div",
        "wide_log",
        "wide_exp",
        "wide_pq_decode",
        "wide_pack",
        "wide_unpack",
        "pq_decode",
        "pq_encode",
        "srgb_decode",
        "decode",
        "encode",
        "hlg_gamma",
        "color_encode_rgb_precomputed",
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
    let common = common.replace(
        &function(kernels, "pq_decode"),
        "fn pq_decode(v:f32)->f32 {return tone_pq_decode(v); }",
    );
    let grain = include_str!("../rpv-vkvideo/src/grain.wgsl");
    let mut grain_math = [
        "round2",
        "clipgrain",
        "base",
        "gw",
        "templ",
        "blockgrain",
        "stripe",
        "noise",
        "scale",
    ]
    .map(|name| function(grain, name))
    .join("\n");
    for name in [
        "round2",
        "clipgrain",
        "base",
        "gw",
        "templ",
        "blockgrain",
        "stripe",
        "noise",
        "scale",
    ] {
        grain_math = grain_math.replace(&format!("{name}("), &format!("grain_{name}("));
    }
    // Both arrays use the original AV1 integer ABI; they now live in params.
    while let Some(at) = grain_math.find("p[") {
        let end = at + grain_math[at..].find(']').unwrap();
        let index = grain_math[at + 2..end].to_owned();
        grain_math.replace_range(at..=end, &format!("grain_param({index})"));
    }
    while let Some(at) = grain_math.find("s[") {
        let end = at + grain_math[at..].find(']').unwrap();
        let index = grain_math[at + 2..end].to_owned();
        grain_math.replace_range(at..=end, &format!("grain_scratch({index})"));
    }
    template
        .replace("COMMON_MATH", &common)
        .replace("GRAIN_MATH", &grain_math)
}
/// Only loaded on a device with VK_KHR_shader_fma/float32 explicitly enabled.
pub fn native_source(source: &str) -> String {
    source.replace(&function(source, "wide_mul"), "fn wide_mul(a:vec2<f32>,b:vec2<f32>)->vec2<f32>{let p=a.x*b.x;let e=fma(a.y,b.x,fma(a.x,b.y,fma(a.x,b.x,-p)));let hi=p+e;return vec2(hi,e-(hi-p));}")
}
pub fn native_fma(words: &[u32]) -> Vec<u32> {
    assert!(words.len() >= 5 && words[0] == 0x07230203);
    let mut operations = vec![];
    let mut at = 5;
    while at < words.len() {
        let n = (words[at] >> 16) as usize;
        assert!(n > 0 && at + n <= words.len(), "invalid SPIR-V instruction");
        operations.push(words[at..at + n].to_vec());
        at += n;
    }
    let sets = operations
        .iter()
        .filter(|op| op[0] & 65535 == 11 && op.len() >= 3)
        .filter(|op| {
            op[2..]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .take_while(|b| *b != 0)
                .collect::<Vec<_>>()
                == b"GLSL.std.450"
        })
        .map(|op| op[1])
        .collect::<Vec<_>>();
    let mut changed = false;
    for op in &mut operations {
        if op[0] & 65535 == 12 && op.len() == 8 && sets.contains(&op[3]) && op[4] == 50 {
            *op = vec![(6 << 16) | 4427, op[1], op[2], op[5], op[6], op[7]];
            changed = true;
        }
    }
    if !changed {
        return words.to_vec();
    }
    let at = operations
        .iter()
        .position(|op| op[0] & 65535 != 17)
        .unwrap_or(operations.len());
    operations.insert(at, vec![(2 << 16) | 17, 6030]);
    operations.insert(at + 1, vec![(2 << 16) | 17, 4467]); // RoundingModeRTE
    let extension = |name: &[u8]| {
        let mut name = name.to_vec();
        name.resize(name.len().next_multiple_of(4), 0);
        let mut op = vec![(((1 + name.len() / 4) as u32) << 16) | 10];
        op.extend(
            name.as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_le_bytes(*w)),
        );
        op
    };
    operations.insert(at + 2, extension(b"SPV_KHR_fma\0"));
    operations.insert(at + 3, extension(b"SPV_KHR_float_controls\0"));
    let entries = operations
        .iter()
        .filter(|op| op[0] & 65535 == 15)
        .map(|op| op[2])
        .collect::<Vec<_>>();
    assert!(!entries.is_empty(), "fused module has no entry point");
    let after = operations
        .iter()
        .rposition(|op| matches!(op[0] & 65535, 15 | 16 | 331))
        .unwrap()
        + 1;
    for entry in entries {
        operations.insert(after, vec![(4 << 16) | 16, entry, 4462, 32]);
    }
    let mut output = words[..5].to_vec();
    output.extend(operations.into_iter().flatten());
    output
}
/// The production shader for the noise-reducer and grain-guard stages (modes 11, 12 and 17): the same text
/// plus the denoise module, with the restore entry also taking those modes. Every other
/// mode is built from the unmodified text, so its code is byte-for-byte what it was.
#[allow(dead_code)]
pub fn with_deblock(production: &str) -> String {
    let preload = "if dispatch.mode==1u {polar_preload_rgb(gid.xy,local);}";
    let entry = "if dispatch.mode==8u {restore_planes(at);return;}";
    assert_eq!(production.matches(preload).count(), 1);
    assert_eq!(production.matches(entry).count(), 1);
    format!(
        "{}\n{}",
        production
            .replace(
                preload,
                &format!("{preload}\n if dispatch.mode==20u {{deblock_preload(gid.xy,local);}}"),
            )
            .replace(
                entry,
                &format!("if dispatch.mode==20u {{restore_deblock_planes(at);return;}}\n {entry}"),
            ),
        include_str!("src/deblock.wgsl"),
    )
}
pub fn with_denoise(production: &str) -> String {
    let preload = "if dispatch.mode==1u {polar_preload_rgb(gid.xy,local);}";
    let entry = "if dispatch.mode==8u {restore_planes(at);return;}";
    assert_eq!(production.matches(preload).count(), 1);
    assert_eq!(production.matches(entry).count(), 1);
    format!(
        "{}\n{}",
        production
            .replace(
                preload,
                &format!(
                    "{preload}\n if dispatch.mode==17u {{guard_preload(gid.xy,local);}}\n if dispatch.mode==11u {{denoise_preload(gid.xy,local);}}\n if dispatch.mode==12u {{dering_preload(gid.xy,local);}}"
                ),
            )
            .replace(
                entry,
                &format!("if dispatch.mode>=11u {{restore_extra_planes(at);return;}}\n {entry}"),
            ),
        include_str!("src/denoise.wgsl"),
    )
}
/// The production shader for the network stage (modes 15 and 16): the same text plus the neural
/// module, with the entry also taking those modes. Every other mode is built from the unmodified
/// text, so its code is byte-for-byte what it was.
pub fn with_neural(production: &str) -> String {
    let preload = "if dispatch.mode==1u {polar_preload_rgb(gid.xy,local);}";
    let entry = "if dispatch.mode==8u {restore_planes(at);return;}";
    assert_eq!(production.matches(preload).count(), 1);
    assert_eq!(production.matches(entry).count(), 1);
    format!(
        "{}\n{}",
        production
            .replace(
                preload,
                &format!(
                    "{preload}\n if dispatch.mode==15u {{neural_pre(gid.xy,local);return;}}\n if dispatch.mode==16u {{neural_post_preload(gid.xy,local);}}"
                ),
            )
            .replace(
                entry,
                &format!(
                    "if dispatch.mode==16u {{neural_post(at);return;}}\n {entry}"
                ),
            ),
        include_str!("src/neural.wgsl"),
    )
}
/// The 2x network's conversion: `with_neural(with_edge(production))` with mode 14 taking the
/// network's picture instead of the edge stage's. Only the `production-neural-convert-*` shaders
/// are built from it; the edge and network shaders keep their own text.
pub fn with_neural_upscale(neural_and_edge: &str) -> String {
    let preload = "if dispatch.mode==1u {polar_preload_rgb(gid.xy,local);}";
    let entry = "if dispatch.mode==14u {edge_convert(at);return;}";
    assert_eq!(neural_and_edge.matches(preload).count(), 1);
    assert_eq!(neural_and_edge.matches(entry).count(), 1);
    let tiled = precomputed_scale_tile(neural_and_edge);
    format!(
        "{}\n{}",
        tiled
            .replace(
                preload,
                &format!("{preload}\n if dispatch.mode==21u {{neural_convert_scale_h_preload(gid.xy,local);}}"),
            )
            .replace(
                entry,
                "if dispatch.mode==14u {neural_convert(at);return;}\n if dispatch.mode==19u {neural_convert_encode(at);return;}\n if dispatch.mode==21u {neural_convert_scale_h(at);return;}",
            ),
        include_str!("src/neural_upscale.wgsl"),
    )
}
/// The production shader for the edge-directed stage (modes 13 and 14): the same text plus the
/// edge module, with the entry also taking those modes. Every other mode is built from the
/// unmodified text, so its code is byte-for-byte what it was.
pub fn with_edge(production: &str) -> String {
    let preload = "if dispatch.mode==1u {polar_preload_rgb(gid.xy,local);}";
    let entry = "if dispatch.mode==8u {restore_planes(at);return;}";
    assert_eq!(production.matches(preload).count(), 1);
    assert_eq!(production.matches(entry).count(), 1);
    format!(
        "{}\n{}",
        production
            .replace(
                preload,
                &format!("{preload}\n if dispatch.mode==13u {{edge_preload(gid.xy,local);}}"),
            )
            .replace(
                entry,
                &format!(
                    "if dispatch.mode==13u {{edge_luma(at);return;}}\n if dispatch.mode==14u {{edge_convert(at);return;}}\n {entry}"
                ),
            ),
        include_str!("src/edge.wgsl"),
    )
}
/// Freezes whether a conversion guides the chroma by the luma; a guided one reads no preloaded tile.
pub fn with_guided_chroma(source: &str, guided: bool) -> String {
    let source = source
        .replace("params[837u]!=0u", if guided { "true" } else { "false" })
        .replace("params[837u]==0u", if guided { "false" } else { "true" });
    if guided {
        source
            .replace(
                "{wide_preload_uv(gid.xy,local);}",
                "{guided_preload_uv(gid.xy,local);}",
            )
            .replace(
                "fn guided_tiled()->bool {return false;}",
                "fn guided_tiled()->bool {return true;}",
            )
    } else {
        source
    }
}
/// Empties the side of every branch whose condition the frontend folded to a constant (the frozen
/// pass, transfer and chroma selectors), then drops what no entry point reaches. The driver
/// compiles only the live pass, so a cold start no longer waits for every other pass of the
/// uber-shader; the kept statements and their order are untouched.
// Only the build script prunes; the library shares this file for its tests.
#[cfg_attr(not(test), allow(dead_code))]
pub fn without_dead_branches(module: &mut naga::Module) {
    use naga::{Block, Expression, Handle, Literal, Statement, SwitchValue};
    use std::collections::HashSet;
    type Dead = HashSet<Handle<Expression>>;
    // Expressions a removed block defines: none of them can be used outside it.
    fn defined_stmt(statement: &Statement, dead: &mut Dead) {
        match statement {
            Statement::Emit(range) => dead.extend(range.clone()),
            Statement::Call {
                result: Some(r), ..
            }
            | Statement::Atomic {
                result: Some(r), ..
            } => {
                dead.insert(*r);
            }
            Statement::WorkGroupUniformLoad { result, .. } => {
                dead.insert(*result);
            }
            Statement::If { accept, reject, .. } => {
                defined(accept, dead);
                defined(reject, dead);
            }
            Statement::Switch { cases, .. } => cases.iter().for_each(|c| defined(&c.body, dead)),
            Statement::Block(inner) => defined(inner, dead),
            Statement::Loop {
                body, continuing, ..
            } => {
                defined(body, dead);
                defined(continuing, dead);
            }
            _ => {}
        }
    }
    fn defined(b: &Block, dead: &mut Dead) {
        for statement in b.iter() {
            defined_stmt(statement, dead);
        }
    }
    fn remove(b: &mut Block, dead: &mut Dead) {
        defined(b, dead);
        *b = Block::new();
    }
    fn eval_const_u32(h: Handle<Expression>, expressions: &naga::Arena<Expression>) -> Option<u64> {
        match expressions[h] {
            Expression::Literal(Literal::U32(v)) => Some(u64::from(v)),
            Expression::Literal(Literal::AbstractInt(v)) if v >= 0 => Some(v as u64),
            _ => None,
        }
    }
    fn eval_const_i32(h: Handle<Expression>, expressions: &naga::Arena<Expression>) -> Option<i64> {
        match expressions[h] {
            Expression::Literal(Literal::I32(v)) => Some(i64::from(v)),
            Expression::Literal(Literal::AbstractInt(v)) => Some(v),
            _ => None,
        }
    }
    fn eval_const_bool(
        h: Handle<Expression>,
        expressions: &naga::Arena<Expression>,
    ) -> Option<bool> {
        use naga::{BinaryOperator as B, UnaryOperator as U};
        match expressions[h] {
            Expression::Literal(Literal::Bool(b)) => Some(b),
            Expression::Unary {
                op: U::LogicalNot,
                expr,
            } => eval_const_bool(expr, expressions).map(|b| !b),
            Expression::Binary {
                op: B::LogicalAnd,
                left,
                right,
            } => match eval_const_bool(left, expressions) {
                Some(false) => Some(false),
                Some(true) => eval_const_bool(right, expressions),
                None => match eval_const_bool(right, expressions) {
                    Some(false) => Some(false),
                    _ => None,
                },
            },
            Expression::Binary {
                op: B::LogicalOr,
                left,
                right,
            } => match eval_const_bool(left, expressions) {
                Some(true) => Some(true),
                Some(false) => eval_const_bool(right, expressions),
                None => match eval_const_bool(right, expressions) {
                    Some(true) => Some(true),
                    _ => None,
                },
            },
            Expression::Binary { op, left, right } => {
                if let (Some(a), Some(b)) = (
                    eval_const_u32(left, expressions),
                    eval_const_u32(right, expressions),
                ) {
                    match op {
                        B::Equal => Some(a == b),
                        B::NotEqual => Some(a != b),
                        B::Less => Some(a < b),
                        B::LessEqual => Some(a <= b),
                        B::Greater => Some(a > b),
                        B::GreaterEqual => Some(a >= b),
                        _ => None,
                    }
                } else if let (Some(a), Some(b)) = (
                    eval_const_i32(left, expressions),
                    eval_const_i32(right, expressions),
                ) {
                    match op {
                        B::Equal => Some(a == b),
                        B::NotEqual => Some(a != b),
                        B::Less => Some(a < b),
                        B::LessEqual => Some(a <= b),
                        B::Greater => Some(a > b),
                        B::GreaterEqual => Some(a >= b),
                        _ => None,
                    }
                } else {
                    None
                }
            }
            _ => None,
        }
    }
    fn block_returns(b: &Block) -> bool {
        b.iter().any(stmt_returns)
    }
    fn stmt_returns(statement: &Statement) -> bool {
        match statement {
            Statement::Return { .. } => true,
            Statement::Block(inner) => block_returns(inner),
            Statement::If { accept, reject, .. } => block_returns(accept) && block_returns(reject),
            Statement::Switch { cases, .. } => {
                !cases.is_empty()
                    && cases
                        .iter()
                        .all(|c| c.fall_through || block_returns(&c.body))
            }
            _ => false,
        }
    }
    fn block(b: &mut Block, expressions: &naga::Arena<Expression>, dead: &mut Dead) {
        let mut cut_after = None;
        for (idx, (statement, _)) in b.span_iter_mut().enumerate() {
            match statement {
                Statement::If {
                    condition,
                    accept,
                    reject,
                } => match eval_const_bool(*condition, expressions) {
                    Some(true) => {
                        remove(reject, dead);
                        block(accept, expressions, dead);
                        *statement = Statement::Block(std::mem::take(accept));
                    }
                    Some(false) => {
                        remove(accept, dead);
                        block(reject, expressions, dead);
                        *statement = Statement::Block(std::mem::take(reject));
                    }
                    None => {
                        block(accept, expressions, dead);
                        block(reject, expressions, dead);
                    }
                },
                Statement::Switch { selector, cases } => {
                    let value = match expressions[*selector] {
                        Expression::Literal(Literal::U32(v)) => Some(SwitchValue::U32(v)),
                        Expression::Literal(Literal::I32(v)) => Some(SwitchValue::I32(v)),
                        _ => None,
                    };
                    if let Some(value) = value {
                        let taken = cases
                            .iter()
                            .position(|c| c.value == value)
                            .or_else(|| cases.iter().position(|c| c.value == SwitchValue::Default));
                        // The taken case and every case it falls through into stay.
                        let mut live = taken;
                        for (i, case) in cases.iter_mut().enumerate() {
                            if live == Some(i) {
                                live = case.fall_through.then_some(i + 1);
                            } else {
                                remove(&mut case.body, dead);
                            }
                        }
                    }
                    for case in cases {
                        block(&mut case.body, expressions, dead);
                    }
                }
                Statement::Block(inner) => block(inner, expressions, dead),
                Statement::Loop {
                    body, continuing, ..
                } => {
                    block(body, expressions, dead);
                    block(continuing, expressions, dead);
                }
                _ => {}
            }
            if stmt_returns(statement) {
                cut_after = Some(idx);
                break;
            }
        }
        if let Some(idx) = cut_after
            && idx + 1 < b.len()
        {
            for statement in &b[idx + 1..] {
                defined_stmt(statement, dead);
            }
            b.cull(idx + 1..);
        }
    }
    let functions = module.functions.iter_mut().map(|(_, f)| f);
    for f in functions.chain(module.entry_points.iter_mut().map(|e| &mut e.function)) {
        let mut dead = Dead::new();
        block(&mut f.body, &f.expressions, &mut dead);
        f.named_expressions.retain(|h, _| !dead.contains(h));
    }
    naga::compact::compact(module, naga::compact::KeepUnused::No);
}
/// Freeze immutable pass/transfer selectors before the driver allocates registers.
pub fn specialized(source: &str, mode: u32, transfer: u32) -> String {
    assert!(mode < 18 || matches!(mode, 19 | 20 | 21 | 22 | 24 | 25 | 26 | 28 | 29));
    assert!([1, 4, 5, 6, 8, 13, 14, 15, 16, 18].contains(&transfer));
    let source = source
        .replace("dispatch.mode", &format!("{mode}u"))
        .replace("params[130u]", &format!("{transfer}u"))
        .replace(
            "if MODE_FUSES_HIST",
            if matches!(mode, 0..=2) {
                "if true"
            } else {
                "if false"
            },
        );
    // Histogram reduces fewer global atomics; conversion shares reconstructed
    // chroma over sixteen luma rows. Both keep all lanes at both barriers.
    if mode == 0 {
        source
            .replace("@workgroup_size(8,8)", "@workgroup_size(8,16)")
            .replace("const HIST_WG:u32=64u;", "const HIST_WG:u32=128u;")
            .replace("(gid.y/8u)*8u", "(gid.y/16u)*16u")
            .replace("first+7u", "first+15u")
            .replace("tile_u:array<vec2<f32>,128>", "tile_u:array<vec2<f32>,256>")
            .replace("tile_v:array<vec2<f32>,128>", "tile_v:array<vec2<f32>,256>")
            .replace("i+=64u", "i+=128u")
    } else if mode == 22 {
        source
            .replace("@workgroup_size(8,8)", "@workgroup_size(8,16)")
            .replace("(gid.y/8u)*8u", "(gid.y/16u)*16u")
            .replace("first+7u", "first+15u")
            .replace("tile_u:array<vec2<f32>,128>", "tile_u:array<vec2<f32>,256>")
            .replace("tile_v:array<vec2<f32>,128>", "tile_v:array<vec2<f32>,256>")
            .replace("i+=64u", "i+=128u")
    } else if mode == 6 {
        source
            .replace("@workgroup_size(8,8)", "@workgroup_size(8,16)")
            .replace("const HIST_WG:u32=64u;", "const HIST_WG:u32=128u;")
    } else if mode == 21 {
        source.replace("@workgroup_size(8,8)", "@workgroup_size(16,8)")
    } else {
        source
    }
}
#[cfg_attr(not(test), allow(dead_code))]
pub fn specialized_pass1_polar(production: &str) -> String {
    specialized(production, 1, 1)
        .replace("params[16u]", "1u")
        .replace("@workgroup_size(8,8)", "@workgroup_size(16,16)")
        .replace("const HIST_WG:u32=64u;", "const HIST_WG:u32=256u;")
        .replace("const POLAR_WG:u32=8u;", "const POLAR_WG:u32=16u;")
        .replace(
            "const POLAR_TILE_SIDE:u32=16u;",
            "const POLAR_TILE_SIDE:u32=24u;",
        )
        .replace(
            "polar_tile:array<vec4<f32>,256>",
            "polar_tile:array<vec4<f32>,576>",
        )
}
#[allow(dead_code)]
pub fn specialized_pass1_polar_encode(production: &str) -> String {
    specialized(production, 24, 1)
        .replace("params[16u]", "1u")
        .replace("@workgroup_size(8,8)", "@workgroup_size(16,16)")
        .replace("const POLAR_WG:u32=8u;", "const POLAR_WG:u32=16u;")
        .replace(
            "const POLAR_TILE_SIDE:u32=16u;",
            "const POLAR_TILE_SIDE:u32=24u;",
        )
        .replace(
            "polar_tile:array<vec4<f32>,256>",
            "polar_tile:array<vec4<f32>,576>",
        )
}
// Keep unrelated shader programs on the common source. Only these two
// separable workgroup layouts use the precomputed tap bounds.
fn precomputed_scale_tile(production: &str) -> String {
    let start = production.find("fn scale_tiled(").unwrap();
    let end = start + production[start..].find("fn wide_scaled(").unwrap();
    let mut source = production.to_owned();
    source.replace_range(start..end, include_str!("src/scale_tile.wgsl"));
    source
}
#[cfg_attr(not(test), allow(dead_code))]
pub fn specialized_pass1_sep(production: &str) -> String {
    specialized(&precomputed_scale_tile(production), 1, 1)
        .replace("params[16u]", "0u")
        .replace(
            "fn scale_tiled()->bool {return false;}",
            "fn scale_tiled()->bool {return true;}",
        )
        .replace("@workgroup_size(8,8)", "@workgroup_size(16,8)")
        .replace("const HIST_WG:u32=64u;", "const HIST_WG:u32=128u;")
}
#[cfg_attr(not(test), allow(dead_code))]
pub fn specialized_pass2(production: &str) -> String {
    specialized(&precomputed_scale_tile(production), 2, 1)
        .replace(
            "fn scale_tiled()->bool {return false;}",
            "fn scale_tiled()->bool {return true;}",
        )
        .replace("@workgroup_size(8,8)", "@workgroup_size(8,16)")
        .replace("const HIST_WG:u32=64u;", "const HIST_WG:u32=128u;")
}
#[allow(dead_code)]
pub fn specialized_pass2_encode(production: &str) -> String {
    specialized(&precomputed_scale_tile(production), 25, 1)
        .replace(
            "fn scale_tiled()->bool {return false;}",
            "fn scale_tiled()->bool {return true;}",
        )
        .replace("@workgroup_size(8,8)", "@workgroup_size(8,16)")
}
#[cfg_attr(not(test), allow(dead_code))]
pub fn specialized_neural_pre(neural: &str) -> String {
    specialized(neural, 15, 1).replace("@workgroup_size(8,8)", "@workgroup_size(16,16)")
}
/// Naga 29 emits ArrayStride on workgroup arrays. Vulkan forbids explicit
/// layout on these non-Block allocations (StandaloneSpirv-None-10684).
/// Keep all interface layouts intact and refuse shared interface/workgroup types.
pub fn workgroup_layout(words: &[u32]) -> Vec<u32> {
    use std::collections::{BTreeMap, BTreeSet};
    assert!(words.len() >= 5 && words[0] == 0x07230203);
    let mut instructions = vec![];
    let mut at = 5;
    while at < words.len() {
        let size = (words[at] >> 16) as usize;
        assert!(
            size > 0 && at + size <= words.len(),
            "invalid SPIR-V instruction"
        );
        instructions.push(&words[at..at + size]);
        at += size;
    }
    let mut children = BTreeMap::<u32, Vec<u32>>::new();
    let mut arrays = BTreeSet::new();
    let mut shared = vec![];
    let mut external = vec![];
    for op in &instructions {
        match op[0] & 0xffff {
            28 | 29 => {
                // OpTypeArray / OpTypeRuntimeArray
                arrays.insert(op[1]);
                children.insert(op[1], vec![op[2]]);
            }
            30 => {
                children.insert(op[1], op[2..].to_vec());
            } // OpTypeStruct
            32 => {
                // OpTypePointer; Workgroup(4), Private(6) and Function(7) are non-interface.
                if op[2] == 4 {
                    shared.push(op[3]);
                } else if !matches!(op[2], 6 | 7) {
                    external.push(op[3]);
                }
            }
            _ => (),
        }
    }
    fn reachable(mut roots: Vec<u32>, children: &BTreeMap<u32, Vec<u32>>) -> BTreeSet<u32> {
        let mut seen = BTreeSet::new();
        while let Some(id) = roots.pop() {
            if seen.insert(id) {
                roots.extend(children.get(&id).into_iter().flatten());
            }
        }
        seen
    }
    let shared = reachable(shared, &children);
    let external = reachable(external, &children);
    let targets = shared
        .intersection(&arrays)
        .copied()
        .collect::<BTreeSet<_>>();
    assert!(
        targets.is_disjoint(&external),
        "workgroup array aliases an interface type"
    );
    let mut result = words[..5].to_vec();
    for op in instructions {
        // OpDecorate 71, ArrayStride 6. No IDs, instructions, binding offsets,
        // memory barriers or mathematical operations are rewritten.
        if op[0] & 0xffff == 71 && op.len() == 4 && op[2] == 6 && targets.contains(&op[1]) {
            continue;
        }
        result.extend_from_slice(op);
    }
    result
}

#[cfg(test)]
fn built_shaders() -> Vec<Vec<u8>> {
    [
        include_bytes!(concat!(env!("OUT_DIR"), "/kernels.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production32.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production8.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production16.spv.z")).as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-1.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-1.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-4.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-4.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-5.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-5.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-6.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-6.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-8.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-8.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-13.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-13.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-14.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-14.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-15.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-15.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-16.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-16.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-18.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-18.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-1.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-1-polar.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-2.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-15.spv.z")).as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-scale-h-1.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-3.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-5.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-6.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-7.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-8.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-9.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-encode-8.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-encode-16.spv.z")).as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-1.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-4.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-5.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-6.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-8.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-13.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-14.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-15.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-1.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-4.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-5.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-6.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-8.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-13.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-14.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-15.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-encode-plain-1.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-encode-guided-1.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-encode-plain-13.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-pass-1-polar-encode.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-2-encode.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-3-encode.spv.z")).as_slice(),
    ]
    .into_iter()
    .map(|b| crate::decompress_spv_bytes(b).unwrap())
    .collect()
}
#[cfg(test)]
fn built_fused_shaders() -> Vec<Vec<u8>> {
    [
        include_bytes!(concat!(env!("OUT_DIR"), "/kernels-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production32-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production8-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production16-fma.spv.z")).as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-1-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-1-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-4-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-4-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-5-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-5-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-6-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-6-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-8-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-8-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-13-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-13-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-14-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-14-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-15-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-15-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-16-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-16-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-plain-18-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-guided-18-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-1-fma.spv.z")).as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-pass-1-polar-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-2-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-15-fma.spv.z")).as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-scale-h-1-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-3-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-5-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-6-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-7-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-8-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-9-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-encode-8-fma.spv.z")).as_slice(),
        include_bytes!(concat!(env!("OUT_DIR"), "/production-encode-16-fma.spv.z")).as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-1-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-4-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-5-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-6-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-8-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-13-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-14-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-8-15-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-1-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-4-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-5-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-6-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-8-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-13-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-14-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-neural-convert-encode-16-15-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-encode-plain-1-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-encode-guided-1-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-convert-encode-plain-13-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-pass-1-polar-encode-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-pass-2-encode-fma.spv.z"
        ))
        .as_slice(),
        include_bytes!(concat!(
            env!("OUT_DIR"),
            "/production-pass-3-encode-fma.spv.z"
        ))
        .as_slice(),
    ]
    .into_iter()
    .map(|b| crate::decompress_spv_bytes(b).unwrap())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_frozen_chroma_leaves_no_selector_to_the_driver() {
        let production = include_str!("src/production.wgsl");
        assert!(production.contains("if dispatch.mode==0u {wide_preload_uv(gid.xy,local);}"));
        let source = specialized(production, 0, 1);
        assert!(source.contains("params[837u]"));
        for guided in [false, true] {
            let frozen = with_guided_chroma(&source, guided);
            assert!(!frozen.contains("params[837u]"));
            assert_eq!(frozen.contains("{wide_preload_uv(gid.xy,local);}"), !guided);
        }
    }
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
    fn pruning_keeps_only_the_frozen_branch() {
        // The selectors as `specialized` leaves them: literals the frontend folds.
        let source = "
            @group(0) @binding(0) var<storage, read_write> out: array<u32>;
            fn only_if(x: u32) -> u32 { return x * 3u; }
            fn only_case_1(x: u32) -> u32 { return x + 7u; }
            fn kept(x: u32) -> u32 { return x + 11u; }
            @compute @workgroup_size(1)
            fn main(@builtin(global_invocation_id) id: vec3<u32>) {
                var v = id.x;
                if 2u == 3u { let t = only_if(v); v = t; } else { v = v + 1u; }
                switch 2u {
                    case 1u: { v = only_case_1(v); }
                    case 2u: { v = kept(v); }
                    default: { v = 0u; }
                }
                out[id.x] = v;
            }";
        let mut module = naga::front::wgsl::parse_str(source).unwrap();
        without_dead_branches(&mut module);
        let names: Vec<_> = module
            .functions
            .iter()
            .filter_map(|(_, f)| f.name.clone())
            .collect();
        assert_eq!(names, ["kept"]);
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap();
    }
    #[test]
    fn fused_source_and_actual_modules_use_only_the_guaranteed_fma() {
        let source = native_source(include_str!("src/kernels.wgsl"));
        naga::front::wgsl::parse_str(&source).unwrap();
        // (native FMA, its capability, RTE mode, GLSL Fma) of one built module.
        let scan = |bytes: &[u8]| {
            let words = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_le_bytes(*w))
                .collect::<Vec<_>>();
            let mut at = 5;
            let (mut native, mut capability, mut rte, mut glsl) = (false, false, false, false);
            while at < words.len() {
                let n = (words[at] >> 16) as usize;
                let op = words[at] & 65535;
                native |= op == 4427;
                capability |= op == 17 && words[at + 1] == 6030;
                rte |= op == 16 && n == 4 && words[at + 2] == 4462 && words[at + 3] == 32;
                glsl |= op == 12 && n == 8 && words[at + 4] == 50;
                at += n;
            }
            (native, capability, rte, glsl)
        };
        let (plain, fused) = (built_shaders(), built_fused_shaders());
        assert_eq!(plain.len(), fused.len());
        let mut fused_stages = 0;
        for (i, (plain, fused)) in plain.iter().zip(fused.iter()).enumerate() {
            let plain = scan(plain);
            let fused = scan(fused);
            assert_eq!(
                (plain.0, plain.1, plain.2),
                (false, false, false),
                "module {i}"
            );
            assert!(
                !fused.3,
                "unfused GLSL Fma leaked into guaranteed shader {i}"
            );
            // The capability and RTE come exactly with native FMA. A stage module keeps only its
            // own pass, which may hold no FMA at all; the whole modules (first four) must.
            assert_eq!((fused.1, fused.2), (fused.0, fused.0), "module {i}");
            assert!(fused.0 || !plain.3, "module {i} lost its native FMA");
            if i < 4 {
                assert!(plain.3 && fused.0, "whole module {i} lost its FMA");
            } else if fused.0 {
                fused_stages += 1;
            }
        }
        assert!(
            fused_stages > 0,
            "no stage module was checked for native FMA"
        );
    }
    #[test]
    fn native_fma_requires_its_capability_and_preserves_ids_and_precision() {
        let mut words = vec![0x07230203, 0x10000, 0, 8, 0, (2 << 16) | 17, 1];
        let mut name = b"GLSL.std.450\0".to_vec();
        name.resize(name.len().next_multiple_of(4), 0);
        words.extend([((2 + name.len() as u32 / 4) << 16) | 11, 1]);
        words.extend(
            name.as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_le_bytes(*w)),
        );
        words.extend([
            (3 << 16) | 14,
            0,
            1,
            (3 << 16) | 71,
            3,
            42,
            (8 << 16) | 12,
            2,
            3,
            1,
            50,
            4,
            5,
            6,
        ]);
        words.extend([(5 << 16) | 15, 5, 7, 0x6e69616d, 0]);
        let actual = native_fma(&words);
        let mut operations = vec![];
        let mut at = 5;
        while at < actual.len() {
            let n = (actual[at] >> 16) as usize;
            operations.push(actual[at..at + n].to_vec());
            at += n;
        }
        assert!(
            operations.contains(&vec![(6 << 16) | 4427, 2, 3, 4, 5, 6]),
            "Fma must be the guaranteed fused core instruction"
        );
        assert!(operations.contains(&vec![(2 << 16) | 17, 6030]));
        assert!(operations.contains(&vec![(2 << 16) | 17, 4467]));
        assert!(operations.contains(&vec![(4 << 16) | 16, 7, 4462, 32]));
        assert!(operations.contains(&vec![(3 << 16) | 71, 3, 42]));
        assert!(operations.iter().any(|op| op[0] & 65535 == 10));
        assert_eq!(actual[3], words[3]);
        assert_eq!(native_fma(&actual), actual);
    }
    #[test]
    fn immutable_pass_and_source_transfer_have_no_dynamic_selector() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        );
        for mode in 0..10 {
            for transfer in [1, 4, 5, 6, 8, 13, 14, 15, 16, 18] {
                let frozen = specialized(&source, mode, transfer).replace("FORMAT", "rgba32float");
                assert!(
                    !frozen.contains("dispatch.mode"),
                    "pass must be a compile-time constant"
                );
                assert!(
                    !frozen.contains("params[130u]"),
                    "source transfer must be immutable"
                );
                let module = naga::front::wgsl::parse_str(&frozen).unwrap();
                naga::valid::Validator::new(
                    naga::valid::ValidationFlags::all(),
                    naga::valid::Capabilities::all(),
                )
                .validate(&module)
                .unwrap();
            }
        }
    }
    #[test]
    fn noise_reducer_modes_are_constants_and_no_other_mode_sees_their_code() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        );
        let extra = with_denoise(&source);
        for mode in 0..11 {
            let frozen = specialized(&source, mode, 1);
            assert!(!frozen.contains("denoise") && !frozen.contains("restore_extra_planes"));
            assert!(!frozen.contains("guard"));
        }
        for mode in [11, 12, 17] {
            let frozen = specialized(&extra, mode, 1).replace("FORMAT", "rgba32float");
            assert!(!frozen.contains("dispatch.mode"));
            assert!(frozen.contains("restore_extra_planes(at)"));
            let module = naga::front::wgsl::parse_str(&frozen).unwrap();
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
    }
    #[test]
    fn edge_modes_are_constants_and_no_other_mode_sees_their_code() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        );
        let extra = with_edge(&source);
        for mode in 0..13 {
            let frozen = specialized(&source, mode, 1);
            assert!(!frozen.contains("edge_luma") && !frozen.contains("edge_convert"));
        }
        for (mode, entry) in [(13, "edge_luma(at)"), (14, "edge_convert(at)")] {
            let frozen = specialized(&extra, mode, 1).replace("FORMAT", "rgba32float");
            assert!(!frozen.contains("dispatch.mode"));
            assert!(frozen.contains(entry));
            let module = naga::front::wgsl::parse_str(&frozen).unwrap();
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
    }
    #[test]
    fn neural_modes_are_constants_and_no_other_mode_sees_their_code() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        );
        let extra = with_neural(&source);
        for mode in 0..15 {
            let frozen = specialized(&source, mode, 1);
            assert!(!frozen.contains("neural_") && !frozen.contains("nn_in"));
        }
        for (mode, entry, expected_wg) in [
            (15, "neural_pre(gid.xy,local)", [16, 16, 1]),
            (16, "neural_post(at)", [8, 8, 1]),
        ] {
            let frozen = if mode == 15 {
                specialized_neural_pre(&extra)
            } else {
                specialized(&extra, mode, 1)
            }
            .replace("FORMAT", "rgba32float");
            assert!(!frozen.contains("dispatch.mode"));
            assert!(frozen.contains(entry));
            let module = naga::front::wgsl::parse_str(&frozen).unwrap();
            assert_eq!(module.entry_points[0].workgroup_size, expected_wg);
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
        for (frozen, expected_wg) in [
            (
                specialized_pass1_polar(&source).replace("FORMAT", "rgba32float"),
                [16, 16, 1],
            ),
            (
                specialized_pass1_sep(&source).replace("FORMAT", "rgba32float"),
                [16, 8, 1],
            ),
            (
                specialized_pass2(&source).replace("FORMAT", "rgba32float"),
                [8, 16, 1],
            ),
            (
                specialized(
                    &with_neural_upscale(&with_neural(&with_edge(&source))),
                    21,
                    1,
                )
                .replace("FORMAT", "rgba32float"),
                [16, 8, 1],
            ),
        ] {
            let module = naga::front::wgsl::parse_str(&frozen).unwrap();
            assert_eq!(module.entry_points[0].workgroup_size, expected_wg);
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
    }
    #[test]
    fn the_2x_conversion_is_its_own_text_and_the_edge_text_never_sees_it() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        );
        let edge = with_edge(&source);
        let upscale = with_neural_upscale(&with_neural(&edge));
        for transfer in [1, 4, 5, 6, 8, 13, 14, 15] {
            let own = specialized(&edge, 14, transfer);
            assert!(own.contains("edge_convert(at)") && !own.contains("neural_"));
            let frozen = specialized(&upscale, 14, transfer).replace("FORMAT", "rgba32float");
            assert!(frozen.contains("neural_convert(at)") && !frozen.contains("{edge_convert(at)"));
            let module = naga::front::wgsl::parse_str(&frozen).unwrap();
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
        }
    }
    #[test]
    fn conversion_and_histogram_use_128_threads() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        );
        for mode in 0..10 {
            let frozen = specialized(&source, mode, 1).replace("FORMAT", "rgba32float");
            let module = naga::front::wgsl::parse_str(&frozen).unwrap();
            if mode == 0 {
                for name in ["tile_u", "tile_v"] {
                    let v = module
                        .global_variables
                        .iter()
                        .find(|(_, v)| v.name.as_deref() == Some(name))
                        .unwrap()
                        .1;
                    match module.types[v.ty].inner {
                        naga::TypeInner::Array {
                            size: naga::ArraySize::Constant(n),
                            ..
                        } => assert_eq!(n.get(), 256),
                        _ => panic!("unbounded conversion tile"),
                    }
                }
            }
            assert_eq!(
                module.entry_points[0].workgroup_size,
                if matches!(mode, 0 | 6) {
                    [8, 16, 1]
                } else {
                    [8, 8, 1]
                }
            );
        }
        for bytes in [
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-convert-plain-16.spv.z"
            ))
            .as_slice(),
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-convert-guided-16.spv.z"
            ))
            .as_slice(),
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-convert-plain-16-fma.spv.z"
            ))
            .as_slice(),
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-convert-guided-16-fma.spv.z"
            ))
            .as_slice(),
            include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-6.spv.z")).as_slice(),
            include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-6-fma.spv.z")).as_slice(),
        ] {
            let words = crate::decompress_spv(bytes).unwrap();
            let mut at = 5;
            let mut found = false;
            while at < words.len() {
                let n = (words[at] >> 16) as usize;
                if words[at] & 65535 == 16 && n == 6 && words[at + 2] == 17 {
                    assert_eq!(&words[at + 3..at + 6], &[8, 16, 1]);
                    found = true;
                }
                at += n;
            }
            assert!(found, "actual histogram module omitted LocalSize");
        }
    }
    #[test]
    fn workgroup_histogram_has_no_explicit_layout_but_storage_does() {
        let source = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        )
        .replace("FORMAT", "rgba32float");
        let module = naga::front::wgsl::parse_str(&source).unwrap();
        assert_eq!(
            module.entry_points[0].workgroup_size,
            [8, 8, 1],
            "host dispatch and chroma tiles require8x8 groups"
        );
        for name in ["tile_u", "tile_v"] {
            let variable = module
                .global_variables
                .iter()
                .find(|(_, v)| v.name.as_deref() == Some(name))
                .unwrap()
                .1;
            match module.types[variable.ty].inner {
                naga::TypeInner::Array {
                    size: naga::ArraySize::Constant(length),
                    ..
                } => assert_eq!(length.get(), 8 * 16, "chroma tile storage bound changed"),
                _ => panic!("chroma tile is not a bounded array"),
            }
        }
        let info = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        )
        .validate(&module)
        .unwrap();
        let raw = naga::back::spv::write_vec(
            &module,
            &info,
            &Default::default(),
            Some(&naga::back::spv::PipelineOptions {
                shader_stage: naga::ShaderStage::Compute,
                entry_point: "main".into(),
            }),
        )
        .unwrap();
        fn strides(words: &[u32]) -> Vec<u32> {
            let mut ids = vec![];
            let mut at = 5;
            while at < words.len() {
                let n = (words[at] >> 16) as usize;
                if words[at] & 65535 == 71 && n == 4 && words[at + 2] == 6 {
                    ids.push(words[at + 1]);
                }
                at += n;
            }
            ids
        }
        let normalized = workgroup_layout(&raw);
        assert_eq!(
            strides(&raw).len(),
            // Two storage arrays plus seven workgroup arrays (chroma/scale/polar/dering tiles).
            9,
            "negative control no longer reproduces Naga workgroup decoration"
        );
        assert_eq!(
            strides(&normalized).len(),
            2,
            "illegal workgroup stride survived; storage strides must remain"
        );
        assert_eq!(
            workgroup_layout(&normalized),
            normalized,
            "normalization is not idempotent"
        );
        for (i, bytes) in built_shaders()
            .into_iter()
            .enumerate()
            .skip(1)
            .chain(built_fused_shaders().into_iter().enumerate().skip(1))
        {
            let built = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_le_bytes(*w))
                .collect::<Vec<_>>();
            assert_eq!(
                workgroup_layout(&built),
                built,
                "actual build artifact {i} has an illegal workgroup layout"
            );
            // Whole modules keep both legacy runtime arrays (plus nn_in when present); a stage
            // module keeps only the runtime arrays it reads (up to 3: u32, atomic<u32>, vec4<f32>).
            assert!(
                strides(&built).len() == 2 || i >= 4 && strides(&built).len() <= 3,
                "actual build artifact {i} has an illegal workgroup layout"
            );
        }
    }
    #[test]
    #[should_panic(expected = "workgroup array aliases an interface type")]
    fn layout_normalization_refuses_shared_interface_types() {
        let words = [
            0x07230203,
            0x10000,
            0,
            100,
            0,
            (4 << 16) | 28,
            10,
            1,
            2,
            (4 << 16) | 32,
            11,
            4,
            10,
            (4 << 16) | 32,
            12,
            12,
            10,
            (4 << 16) | 71,
            10,
            6,
            4,
        ];
        workgroup_layout(&words);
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
    #[test]
    fn patched_rgba16f_shaders_validate_with_spirv_val() {
        for compressed in [
            include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-1-fma.spv.z")).as_slice(),
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-pass-1-polar-fma.spv.z"
            ))
            .as_slice(),
            include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-2-fma.spv.z")).as_slice(),
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-convert-guided-1-fma.spv.z"
            ))
            .as_slice(),
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-neural-convert-1-fma.spv.z"
            ))
            .as_slice(),
            include_bytes!(concat!(
                env!("OUT_DIR"),
                "/production-neural-convert-scale-h-1-fma.spv.z"
            ))
            .as_slice(),
        ] {
            let mut words = crate::decompress_spv(compressed).unwrap();
            assert_eq!(crate::patch_storage_format_rgba16f(&mut words), 1);
            if let Ok(mut child) = std::process::Command::new("spirv-val")
                .args(["--target-env", "vulkan1.3", "-"])
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                use std::io::Write;
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                child.stdin.take().unwrap().write_all(&bytes).unwrap();
                let out = child.wait_with_output().unwrap();
                assert!(
                    out.status.success(),
                    "spirv-val failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
        for compressed in [
            include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-15.spv.z")).as_slice(),
            include_bytes!(concat!(env!("OUT_DIR"), "/production-pass-15-fma.spv.z")).as_slice(),
        ] {
            let words = crate::decompress_spv(compressed).unwrap();
            if let Ok(mut child) = std::process::Command::new("spirv-val")
                .args(["--target-env", "vulkan1.3", "-"])
                .stdin(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
            {
                use std::io::Write;
                let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
                child.stdin.take().unwrap().write_all(&bytes).unwrap();
                let out = child.wait_with_output().unwrap();
                assert!(
                    out.status.success(),
                    "spirv-val failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }
    }
}

/// Strips SPIR-V debug instructions (`OpSource*`, `OpString`, `OpLine`, `OpNoLine`, `OpMemberName`,
/// and non-`wide_*` `OpName`) AFTER `precise_pairs` so shader blobs shrink without breaking precision checks.
#[allow(dead_code)]
pub fn strip_debug_info(words: &[u32]) -> Vec<u32> {
    assert!(words.len() >= 5 && words[0] == 0x07230203);
    let mut out = Vec::with_capacity(words.len());
    out.extend_from_slice(&words[..5]);
    let mut at = 5;
    while at < words.len() {
        let size = (words[at] >> 16) as usize;
        assert!(size > 0 && at + size <= words.len());
        let op = &words[at..at + size];
        at += size;
        let opcode = op[0] & 0xffff;
        let keep = match opcode {
            2 | 3 | 4 | 6 | 7 | 8 | 317 => false,
            5 => {
                let bytes: Vec<u8> = op[2..]
                    .iter()
                    .flat_map(|w| w.to_le_bytes())
                    .take_while(|&b| b != 0)
                    .collect();
                std::str::from_utf8(&bytes).is_ok_and(|n| n.starts_with("wide_"))
            }
            _ => true,
        };
        if keep {
            out.extend_from_slice(op);
        }
    }
    out
}

/// Preserve the rounding steps used to carry the FP32 residuals. Naga has no
/// WGSL `precise` qualifier; SPIR-V NoContraction provides that arithmetic ABI.
pub fn precise_pairs(words: &[u32]) -> Vec<u32> {
    use std::collections::BTreeSet;
    let mut instructions = vec![];
    let mut at = 5;
    while at < words.len() {
        let size = (words[at] >> 16) as usize;
        assert!(size > 0 && at + size <= words.len());
        instructions.push(&words[at..at + size]);
        at += size;
    }
    let functions = instructions
        .iter()
        .filter_map(|op| {
            if op[0] & 0xffff != 5 {
                return None;
            }
            let bytes: Vec<_> = op[2..]
                .iter()
                .flat_map(|w| w.to_le_bytes())
                .take_while(|&b| b != 0)
                .collect();
            String::from_utf8(bytes)
                .ok()
                .filter(|name| name.starts_with("wide_"))
                .map(|_| op[1])
        })
        .collect::<BTreeSet<_>>();
    assert!(
        !functions.is_empty(),
        "precise function debug names are required"
    );
    let mut targets = BTreeSet::new();
    let mut precise = false;
    for op in &instructions {
        match op[0] & 0xffff {
            54 => precise = functions.contains(&op[2]),
            56 => precise = false,
            127 | 129 | 131 | 133 | 136 | 4427 if precise => {
                targets.insert(op[2]);
            }
            12 if precise && op.len() >= 5 && op[4] == 50 => {
                targets.insert(op[2]);
            }
            _ => (),
        }
    }
    assert!(!targets.is_empty());
    for op in &instructions {
        if op[0] & 0xffff == 71 && op.len() == 3 && op[2] == 42 {
            targets.remove(&op[1]);
        }
    }
    let mut out = words[..5].to_vec();
    let mut inserted = false;
    for op in instructions {
        if !inserted && op[0] & 0xffff == 19 {
            for id in &targets {
                out.extend_from_slice(&[(3 << 16) | 71, *id, 42]);
            }
            inserted = true;
        }
        out.extend_from_slice(op);
    }
    assert!(inserted);
    out
}

#[cfg(test)]
mod precise_tests {
    use super::*;
    #[test]
    fn built_pair_arithmetic_including_negation_keeps_rounding_steps() {
        use std::collections::BTreeSet;
        let (plain, fused) = (built_shaders(), built_fused_shaders());
        let whole = plain.len();
        let mut stages_checked = 0;
        for (i, bytes) in plain.into_iter().chain(fused).enumerate() {
            let words: Vec<_> = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|w| u32::from_le_bytes(*w))
                .collect();
            let mut operations = vec![];
            let mut at = 5;
            while at < words.len() {
                let n = (words[at] >> 16) as usize;
                operations.push(&words[at..at + n]);
                at += n;
            }
            let functions = operations
                .iter()
                .filter_map(|op| {
                    if op[0] & 65535 != 5 {
                        return None;
                    }
                    let name = op[2..]
                        .iter()
                        .flat_map(|w| w.to_le_bytes())
                        .take_while(|&b| b != 0)
                        .collect::<Vec<_>>();
                    String::from_utf8(name)
                        .ok()
                        .filter(|n| n.starts_with("wide_"))
                        .map(|_| op[1])
                })
                .collect::<BTreeSet<_>>();
            let marked = operations
                .iter()
                .filter(|op| op[0] & 65535 == 71 && op.len() == 3 && op[2] == 42)
                .map(|op| op[1])
                .collect::<BTreeSet<_>>();
            let mut inside = false;
            let mut negations = 0;
            for op in &operations {
                match op[0] & 65535 {
                    54 => inside = functions.contains(&op[2]),
                    56 => inside = false,
                    127 | 129 | 131 | 133 | 136 | 4427 if inside => {
                        assert!(
                            marked.contains(&op[2]),
                            "residual arithmetic can be reassociated: opcode{} id{}",
                            op[0] & 65535,
                            op[2]
                        );
                        negations += usize::from(op[0] & 65535 == 127);
                    }
                    _ => (),
                }
            }
            stages_checked += usize::from(i % whole >= 4 && !functions.is_empty());
            // Stage modules may keep no negated pair; the whole modules (first four) must.
            assert!(
                negations > 0 || i % whole >= 4,
                "negative residual control is absent in module {i}"
            );
            // A pruned stage whose live pass calls no `wide_` helper is left unnormalized (the
            // build checks that from the module); the whole modules (first four) must have them.
            assert!(
                !functions.is_empty() || i % whole >= 4,
                "precise helpers are absent in whole module {i}"
            );
            if !functions.is_empty() {
                assert_eq!(
                    precise_pairs(&words),
                    words,
                    "precision normalization must be idempotent"
                );
            }
        }
        assert!(
            stages_checked > 0,
            "no stage module kept a precise helper to check"
        );
    }
    #[test]
    fn pruned_passes_strip_dead_workgroup_memory_and_histogram() {
        let base = production(
            include_str!("src/kernels.wgsl"),
            include_str!("src/production.wgsl"),
        );
        let deblock = with_deblock(&base);
        let denoise = with_denoise(&base);
        let edge = with_edge(&base);
        let wg_names = |wgsl: &str| -> Vec<String> {
            let mut module = naga::front::wgsl::parse_str(wgsl).unwrap();
            without_dead_branches(&mut module);
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::all(),
            )
            .validate(&module)
            .unwrap();
            module
                .global_variables
                .iter()
                .filter(|(_, v)| v.space == naga::AddressSpace::WorkGroup)
                .filter_map(|(_, v)| v.name.clone())
                .collect()
        };
        for (mode, format) in [
            (3, "rgba32float"),
            (4, "rgba8unorm"),
            (5, "rgba32float"),
            (7, "rgba32float"),
            (26, "rgba8unorm"),
        ] {
            let names = wg_names(&specialized(&base, mode, 1).replace("FORMAT", format));
            assert!(
                names.is_empty(),
                "mode {mode} leaked workgroup globals: {names:?}"
            );
        }
        let pass8 = wg_names(&specialized(&base, 8, 1).replace("FORMAT", "rgba32float"));
        assert!(
            !pass8
                .iter()
                .any(|n| n == "local_histogram" || n == "scale_tile")
        );
        let pass9 = wg_names(&specialized(&base, 9, 1).replace("FORMAT", "rgba32float"));
        assert!(
            !pass9
                .iter()
                .any(|n| matches!(n.as_str(), "local_histogram" | "scale_tile" | "dering_grad"))
        );
        assert!(pass9.iter().any(|n| n == "dering_tile"));
        let pass10 = wg_names(&specialized(&base, 10, 1).replace("FORMAT", "rgba32float"));
        assert!(
            !pass10
                .iter()
                .any(|n| matches!(n.as_str(), "local_histogram" | "scale_tile"))
        );
        let pass11 = wg_names(&specialized(&denoise, 11, 1).replace("FORMAT", "rgba32float"));
        assert_eq!(pass11, ["denoise_tile"]);
        let pass12 = wg_names(&specialized(&denoise, 12, 1).replace("FORMAT", "rgba32float"));
        assert!(!pass12.iter().any(|n| matches!(
            n.as_str(),
            "local_histogram" | "scale_tile" | "denoise_tile" | "guard_diff"
        )));
        let pass17 = wg_names(&specialized(&denoise, 17, 1).replace("FORMAT", "rgba32float"));
        for forbidden in [
            "local_histogram",
            "scale_tile",
            "dering_tile",
            "dering_grad",
        ] {
            assert!(
                !pass17.iter().any(|n| n == forbidden),
                "pass-17 kept {forbidden}: {pass17:?}"
            );
        }
        let pass13 = wg_names(&specialized(&edge, 13, 1).replace("FORMAT", "rgba32float"));
        for forbidden in [
            "local_histogram",
            "scale_tile",
            "dering_tile",
            "dering_grad",
        ] {
            assert!(
                !pass13.iter().any(|n| n == forbidden),
                "pass-13 kept {forbidden}: {pass13:?}"
            );
        }
        let pass20 = wg_names(&specialized(&deblock, 20, 1).replace("FORMAT", "rgba32float"));
        for forbidden in [
            "local_histogram",
            "scale_tile",
            "dering_tile",
            "dering_grad",
        ] {
            assert!(
                !pass20.iter().any(|n| n == forbidden),
                "pass-20 kept {forbidden}: {pass20:?}"
            );
        }
        let polar_enc =
            wg_names(&specialized_pass1_polar_encode(&base).replace("FORMAT", "rgba8unorm"));
        assert_eq!(polar_enc, ["polar_tile"]);
        let scale_v_enc =
            wg_names(&specialized_pass2_encode(&base).replace("FORMAT", "rgba8unorm"));
        assert_eq!(scale_v_enc, ["scale_tile"]);
        let convert_enc = wg_names(
            &with_guided_chroma(&specialized(&base, 22, 1), false).replace("FORMAT", "rgba8unorm"),
        );
        for forbidden in [
            "local_histogram",
            "scale_tile",
            "dering_tile",
            "dering_grad",
        ] {
            assert!(
                !convert_enc.iter().any(|n| n == forbidden),
                "convert-encode kept {forbidden}: {convert_enc:?}"
            );
        }
        let upscale = with_neural_upscale(&with_neural(&edge));
        let pass21_src = specialized(&upscale, 21, 1).replace("FORMAT", "rgba32float");
        let preload21 = pass21_src
            .split("fn neural_convert_scale_h_preload(")
            .nth(1)
            .expect("mode 21 preload")
            .split("fn neural_convert_scale_h(")
            .next()
            .expect("mode 21 preload body");
        assert!(preload21.contains("scale_group_range"));
        assert!(!preload21.contains("tile_bounds"));
        assert_eq!(wg_names(&pass21_src), ["scale_tile"]);
        for mode in [14, 19] {
            let names = wg_names(&specialized(&upscale, mode, 1).replace("FORMAT", "rgba32float"));
            for forbidden in ["scale_tile", "tile_bounds"] {
                assert!(
                    !names.iter().any(|n| n == forbidden),
                    "mode {mode} kept {forbidden}: {names:?}"
                );
            }
        }
    }
}
