@group(0) @binding(0) var<storage,read> dimensions:array<u32>;
@group(0) @binding(1) var<storage,read> pixels:array<vec4<f32>>;
@group(0) @binding(2) var destination:texture_storage_2d<FORMAT,write>;
@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) gid:vec3<u32>) {
 let i=gid.x;if i>=dimensions[0]*dimensions[1] {return;}
 textureStore(destination,vec2<i32>(i32(i%dimensions[0]),i32(i/dimensions[0])),pixels[i]);
}
