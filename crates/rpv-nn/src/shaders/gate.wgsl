// Copies template indirect dispatch triplets when flag_buf[flag_word] != 0, or zeroes them to skip work on bit-exact duplicate frames.
@group(0) @binding(0) var<storage, read> flag_buf: array<u32>;
@group(0) @binding(1) var<storage, read> template_buf: array<u32>;
@group(0) @binding(2) var<storage, read_write> indirect_buf: array<u32>;
struct P { flag_word: u32, count: u32 }
var<immediate> p: P;

@compute @workgroup_size(64, 1, 1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= p.count { return; }
    let on = flag_buf[p.flag_word] != 0u;
    let base = i * 3u;
    indirect_buf[base] = select(0u, template_buf[base], on);
    indirect_buf[base + 1u] = select(0u, template_buf[base + 1u], on);
    indirect_buf[base + 2u] = select(0u, template_buf[base + 2u], on);
}
