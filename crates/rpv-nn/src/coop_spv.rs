//! Runtime probe and pure-Rust SPIR-V 1.6 emitter for `VK_KHR_cooperative_matrix` INT8
//! convolutions (16x16x32 subgroup MMA in Tensor Cores). Falls back safely to the universal
//! `dot4I8Packed` shaders whenever any required Vulkan feature, property or shape is absent.

use crate::variant::{Epi, Key};
use ash::vk::{self, TaggedStructure as _};

/// Runtime support state for 16x16x32 signed INT8 cooperative matrix compute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoopMatrixSupport {
    pub enabled: bool,
    pub need_subgroup_size_control: bool,
}

/// Probes whether `pdev` supports Vulkan 1.3+, `VK_KHR_cooperative_matrix` with 16x16x32 `SINT8`
/// (`SINT32` accumulator, subgroup scope, compute stage), `vulkanMemoryModel`, `shaderInt8`,
/// `shaderIntegerDotProduct`, and a guaranteed subgroup size of 32.
///
/// # Safety
/// `instance` and `pdev` must be valid Vulkan handles associated with `entry`.
pub unsafe fn probe_coop_matrix_int8(
    entry: &ash::Entry,
    instance: &ash::Instance,
    pdev: vk::PhysicalDevice,
) -> CoopMatrixSupport {
    let denied = CoopMatrixSupport::default();
    let props = unsafe { instance.get_physical_device_properties(pdev) };
    if props.api_version < vk::API_VERSION_1_3 {
        return denied;
    }
    let Ok(exts) = (unsafe { instance.enumerate_device_extension_properties(pdev) }) else {
        return denied;
    };
    let has_khr = exts.iter().any(|e| {
        e.extension_name_as_c_str()
            .is_ok_and(|n| n == ash::khr::cooperative_matrix::NAME)
    });
    if !has_khr {
        return denied;
    }

    let mut f12 = vk::PhysicalDeviceVulkan12Features::default();
    let mut f13 = vk::PhysicalDeviceVulkan13Features::default();
    let mut f_coop = vk::PhysicalDeviceCooperativeMatrixFeaturesKHR::default();
    let mut feats = vk::PhysicalDeviceFeatures2::default()
        .push(&mut f12)
        .push(&mut f13)
        .push(&mut f_coop);
    unsafe { instance.get_physical_device_features2(pdev, &mut feats) };
    if f12.shader_int8 == 0
        || f12.vulkan_memory_model == 0
        || f12.vulkan_memory_model_device_scope == 0
        || f13.shader_integer_dot_product == 0
        || f_coop.cooperative_matrix == 0
    {
        return denied;
    }

    let mut p_sub = vk::PhysicalDeviceSubgroupProperties::default();
    let mut p13 = vk::PhysicalDeviceVulkan13Properties::default();
    let mut p_coop = vk::PhysicalDeviceCooperativeMatrixPropertiesKHR::default();
    let mut props2 = vk::PhysicalDeviceProperties2::default()
        .push(&mut p_sub)
        .push(&mut p13)
        .push(&mut p_coop);
    unsafe { instance.get_physical_device_properties2(pdev, &mut props2) };
    if !p_coop
        .cooperative_matrix_supported_stages
        .contains(vk::ShaderStageFlags::COMPUTE)
    {
        return denied;
    }

    let need_subgroup_size_control = if p13.min_subgroup_size == 32 && p13.max_subgroup_size == 32 {
        false
    } else if p13.min_subgroup_size <= 32
        && p13.max_subgroup_size >= 32
        && p13
            .required_subgroup_size_stages
            .contains(vk::ShaderStageFlags::COMPUTE)
        && f13.subgroup_size_control != 0
    {
        true
    } else {
        return denied;
    };

    let cm = ash::khr::cooperative_matrix::Instance::load(entry, instance);
    let Ok(len) = (unsafe { cm.get_physical_device_cooperative_matrix_properties_len(pdev) })
    else {
        return denied;
    };
    let mut mat_props = vec![vk::CooperativeMatrixPropertiesKHR::default(); len];
    if unsafe { cm.get_physical_device_cooperative_matrix_properties(pdev, &mut mat_props) }
        .is_err()
    {
        return denied;
    }
    let has_16x16x32 = mat_props.iter().any(|p| {
        p.m_size == 16
            && p.n_size == 16
            && p.k_size == 32
            && p.a_type == vk::ComponentTypeKHR::SINT8
            && p.b_type == vk::ComponentTypeKHR::SINT8
            && p.c_type == vk::ComponentTypeKHR::SINT32
            && p.result_type == vk::ComponentTypeKHR::SINT32
            && p.scope == vk::ScopeKHR::SUBGROUP
            && p.saturating_accumulation == vk::FALSE
    });
    if !has_16x16x32 {
        return denied;
    }

    CoopMatrixSupport {
        enabled: true,
        need_subgroup_size_control,
    }
}

/// Whether `key` is eligible for the INT8 16x16x32 cooperative-matrix path.
pub fn eligible(key: Key) -> bool {
    !key.fin
        && !matches!(key.epi, Epi::Add)
        && (1..=3).contains(&key.k)
        && (1..=2).contains(&key.stride)
        && key.cin >= 16
        && key.cout >= 16
}

/// Workgroup tile shape `(tile_w, tile_h, tile_n)` for `key`.
pub fn tile_shape(key: Key) -> (u32, u32, u32) {
    let tile_h = 4;
    let tile_w = if key.stride == 1 { 32 } else { 16 };
    let tile_n = if key.cout > 16 { 32 } else { 16 };
    (tile_w, tile_h, tile_n)
}

/// Dispatch workgroup counts `[gx, gy, gz]` for an output grid `ow x oh`.
pub fn dispatch_groups(key: Key, ow: u32, oh: u32) -> [u32; 3] {
    let (tile_w, tile_h, tile_n) = tile_shape(key);
    [
        ow.div_ceil(tile_w),
        oh.div_ceil(tile_h),
        key.cout.div_ceil(tile_n),
    ]
}

// SPIR-V 1.6 constants (from SPIRV-Headers / autogen_spirv.rs)
const MAGIC_NUMBER: u32 = 0x0723_0203;
const VERSION_1_6: u32 = 0x0001_0600;

const CAP_SHADER: u32 = 1;
const CAP_INT8: u32 = 39;
const CAP_VULKAN_MEMORY_MODEL: u32 = 5345;
const CAP_COOP_MATRIX_KHR: u32 = 6022;

const EXEC_MODEL_GLCOMPUTE: u32 = 5;
const EXEC_MODE_LOCAL_SIZE: u32 = 17;
const ADDR_LOGICAL: u32 = 0;
const MEM_VULKAN: u32 = 3;

const SC_INPUT: u32 = 1;
const SC_WORKGROUP: u32 = 4;
const SC_FUNCTION: u32 = 7;
const SC_PUSH_CONSTANT: u32 = 9;
const SC_STORAGE_BUFFER: u32 = 12;

const DEC_BLOCK: u32 = 2;
const DEC_ARRAY_STRIDE: u32 = 6;
const DEC_BUILTIN: u32 = 11;
const DEC_NON_WRITABLE: u32 = 24;
const DEC_BINDING: u32 = 33;
const DEC_DESCRIPTOR_SET: u32 = 34;
const DEC_OFFSET: u32 = 35;

const BI_WORKGROUP_ID: u32 = 26;
const BI_LOCAL_INVOCATION_INDEX: u32 = 29;

const MEM_ACCESS_NON_PRIVATE_POINTER: u32 = 0x20;
const COOP_OPERANDS_ALL_SIGNED: u32 = 0x0F;

const GLSL_ROUND_EVEN: u32 = 2;
const GLSL_UMIN: u32 = 38;
const GLSL_FMAX: u32 = 40;
const GLSL_FCLAMP: u32 = 43;
const GLSL_TANH: u32 = 21;

const OP_EXTENSION: u16 = 10;
const OP_EXT_INST_IMPORT: u16 = 11;
const OP_EXT_INST: u16 = 12;
const OP_MEMORY_MODEL: u16 = 14;
const OP_ENTRY_POINT: u16 = 15;
const OP_EXECUTION_MODE: u16 = 16;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_VOID: u16 = 19;
const OP_TYPE_BOOL: u16 = 20;
const OP_TYPE_INT: u16 = 21;
const OP_TYPE_FLOAT: u16 = 22;
const OP_TYPE_VECTOR: u16 = 23;
const OP_TYPE_ARRAY: u16 = 28;
const OP_TYPE_RUNTIME_ARRAY: u16 = 29;
const OP_TYPE_STRUCT: u16 = 30;
const OP_TYPE_POINTER: u16 = 32;
const OP_TYPE_FUNCTION: u16 = 33;
const OP_CONSTANT: u16 = 43;
const OP_CONSTANT_COMPOSITE: u16 = 44;
const OP_CONSTANT_NULL: u16 = 46;
const OP_FUNCTION: u16 = 54;
const OP_FUNCTION_END: u16 = 56;
const OP_VARIABLE: u16 = 59;
const OP_LOAD: u16 = 61;
const OP_STORE: u16 = 62;
const OP_ACCESS_CHAIN: u16 = 65;
const OP_DECORATE: u16 = 71;
const OP_MEMBER_DECORATE: u16 = 72;
const OP_COMPOSITE_CONSTRUCT: u16 = 80;
const OP_COMPOSITE_EXTRACT: u16 = 81;
const OP_CONVERT_F_TO_S: u16 = 110;
const OP_CONVERT_S_TO_F: u16 = 111;
const OP_BITCAST: u16 = 124;
const OP_IADD: u16 = 128;
const OP_ISUB: u16 = 130;
const OP_IMUL: u16 = 132;
const OP_UDIV: u16 = 134;
const OP_FADD: u16 = 129;
const OP_FMUL: u16 = 133;
const OP_FDIV: u16 = 136;
const OP_UMOD: u16 = 137;
const OP_LOGICAL_AND: u16 = 167;
const OP_SELECT: u16 = 169;
const OP_SGE: u16 = 175;
const OP_ULT: u16 = 176;
const OP_SLT: u16 = 177;
const OP_FORD_GT: u16 = 186;
const OP_SHR_U: u16 = 194;
const OP_SHR_S: u16 = 195;
const OP_SHL: u16 = 196;
const OP_BIT_OR: u16 = 197;
const OP_BIT_AND: u16 = 199;
const OP_CONTROL_BARRIER: u16 = 224;
const OP_LOOP_MERGE: u16 = 246;
const OP_SELECTION_MERGE: u16 = 247;
const OP_LABEL: u16 = 248;
const OP_BRANCH: u16 = 249;
const OP_BRANCH_CONDITIONAL: u16 = 250;
const OP_RETURN: u16 = 253;
const OP_TYPE_COOP_MATRIX_KHR: u16 = 4456;
const OP_COOP_MATRIX_LOAD_KHR: u16 = 4457;
const OP_COOP_MATRIX_STORE_KHR: u16 = 4458;
const OP_COOP_MATRIX_MUL_ADD_KHR: u16 = 4459;

fn encode_str(s: &str) -> Vec<u32> {
    let bytes = s.as_bytes();
    let mut raw = Vec::with_capacity(bytes.len() + 4);
    raw.extend_from_slice(bytes);
    raw.push(0);
    while raw.len() % 4 != 0 {
        raw.push(0);
    }
    raw.as_chunks::<4>()
        .0
        .iter()
        .map(|&c| u32::from_le_bytes(c))
        .collect()
}

fn push_inst(buf: &mut Vec<u32>, op: u16, words: &[u32]) {
    let wc = (1 + words.len()) as u32;
    buf.push((wc << 16) | u32::from(op));
    buf.extend_from_slice(words);
}

struct SpvBuilder {
    next_id: u32,
    caps: Vec<u32>,
    exts: Vec<u32>,
    ext_insts: Vec<u32>,
    mem_model: Vec<u32>,
    entry_points: Vec<u32>,
    exec_modes: Vec<u32>,
    decorates: Vec<u32>,
    types_consts: Vec<u32>,
    funcs: Vec<u32>,
}

impl SpvBuilder {
    fn new() -> Self {
        Self {
            next_id: 1,
            caps: Vec::new(),
            exts: Vec::new(),
            ext_insts: Vec::new(),
            mem_model: Vec::new(),
            entry_points: Vec::new(),
            exec_modes: Vec::new(),
            decorates: Vec::new(),
            types_consts: Vec::new(),
            funcs: Vec::new(),
        }
    }

    fn id(&mut self) -> u32 {
        let out = self.next_id;
        self.next_id += 1;
        out
    }

    fn cap(&mut self, c: u32) {
        push_inst(&mut self.caps, OP_CAPABILITY, &[c]);
    }

    fn ext(&mut self, name: &str) {
        let enc = encode_str(name);
        push_inst(&mut self.exts, OP_EXTENSION, &enc);
    }

    fn ext_inst_import(&mut self, name: &str) -> u32 {
        let r = self.id();
        let mut w = vec![r];
        w.extend(encode_str(name));
        push_inst(&mut self.ext_insts, OP_EXT_INST_IMPORT, &w);
        r
    }

    fn memory_model(&mut self, addr: u32, mem: u32) {
        push_inst(&mut self.mem_model, OP_MEMORY_MODEL, &[addr, mem]);
    }

    fn entry_point(&mut self, model: u32, func: u32, name: &str, interfaces: &[u32]) {
        let mut w = vec![model, func];
        w.extend(encode_str(name));
        w.extend_from_slice(interfaces);
        push_inst(&mut self.entry_points, OP_ENTRY_POINT, &w);
    }

    fn exec_mode(&mut self, func: u32, mode: u32, args: &[u32]) {
        let mut w = vec![func, mode];
        w.extend_from_slice(args);
        push_inst(&mut self.exec_modes, OP_EXECUTION_MODE, &w);
    }

    fn decorate(&mut self, target: u32, dec: u32, args: &[u32]) {
        let mut w = vec![target, dec];
        w.extend_from_slice(args);
        push_inst(&mut self.decorates, OP_DECORATE, &w);
    }

    fn member_decorate(&mut self, struct_ty: u32, member: u32, dec: u32, args: &[u32]) {
        let mut w = vec![struct_ty, member, dec];
        w.extend_from_slice(args);
        push_inst(&mut self.decorates, OP_MEMBER_DECORATE, &w);
    }

    fn tc(&mut self, op: u16, words: &[u32]) -> u32 {
        let r = self.id();
        let mut w = Vec::with_capacity(1 + words.len());
        w.push(r);
        w.extend_from_slice(words);
        push_inst(&mut self.types_consts, op, &w);
        r
    }

    fn tc_ty(&mut self, op: u16, ty: u32, words: &[u32]) -> u32 {
        let r = self.id();
        let mut w = Vec::with_capacity(2 + words.len());
        w.push(ty);
        w.push(r);
        w.extend_from_slice(words);
        push_inst(&mut self.types_consts, op, &w);
        r
    }

    fn type_res(&mut self, op: u16, res: u32, args: &[u32]) {
        let mut w = Vec::with_capacity(1 + args.len());
        w.push(res);
        w.extend_from_slice(args);
        push_inst(&mut self.types_consts, op, &w);
    }

    fn fn_inst(&mut self, op: u16, ty: u32, args: &[u32]) -> u32 {
        let r = self.id();
        let mut w = Vec::with_capacity(2 + args.len());
        w.push(ty);
        w.push(r);
        w.extend_from_slice(args);
        push_inst(&mut self.funcs, op, &w);
        r
    }

    fn fn_void(&mut self, op: u16, words: &[u32]) {
        push_inst(&mut self.funcs, op, words);
    }

    fn label(&mut self, id: u32) {
        push_inst(&mut self.funcs, OP_LABEL, &[id]);
    }

    fn finish(self) -> Vec<u32> {
        let total = 5
            + self.caps.len()
            + self.exts.len()
            + self.ext_insts.len()
            + self.mem_model.len()
            + self.entry_points.len()
            + self.exec_modes.len()
            + self.decorates.len()
            + self.types_consts.len()
            + self.funcs.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&[MAGIC_NUMBER, VERSION_1_6, 0, self.next_id, 0]);
        out.extend_from_slice(&self.caps);
        out.extend_from_slice(&self.exts);
        out.extend_from_slice(&self.ext_insts);
        out.extend_from_slice(&self.mem_model);
        out.extend_from_slice(&self.entry_points);
        out.extend_from_slice(&self.exec_modes);
        out.extend_from_slice(&self.decorates);
        out.extend_from_slice(&self.types_consts);
        out.extend_from_slice(&self.funcs);
        out
    }
}

/// Emits a validated SPIR-V 1.6 compute module executing packed-int8 convolution `key` using
/// `VK_KHR_cooperative_matrix` 16x16x32 subgroup matrix multiply-add instructions.
pub fn emit_conv(key: Key) -> Vec<u32> {
    assert!(eligible(key), "{key:?} is not eligible for coop_spv");
    let (tile_w, tile_h, tile_n) = tile_shape(key);
    let m_tiles = tile_w / 16;
    let n_tiles = tile_n / 16;
    let cq = key.cin.div_ceil(4);
    let oq = key.cout.div_ceil(4);
    let k_chunks = key.cin.div_ceil(32);
    let n_tiles_total = key.cout.div_ceil(16);
    let pad = key.k / 2;
    let in_h = (tile_h - 1) * key.stride + key.k;
    let in_w = (tile_w - 1) * key.stride + key.k;
    let wg_a_words = in_h * in_w * 8;
    let wg_c_words = 1024u32; // 4 subgroups * 16 * 16 i32 accumulators

    let uses_sa = matches!(key.epi, Epi::Attn | Epi::ResF);
    let uses_sb = key.epi == Epi::Attn;
    let needs_fmax = matches!(key.epi, Epi::Relu | Epi::Prelu | Epi::Res | Epi::ResF);
    let needs_lrelu = matches!(key.epi, Epi::Lrelu | Epi::ResL);
    let needs_packed_skip = matches!(key.epi, Epi::Res | Epi::ResL);

    let mut b = SpvBuilder::new();
    b.cap(CAP_SHADER);
    b.cap(CAP_INT8);
    b.cap(CAP_VULKAN_MEMORY_MODEL);
    b.cap(CAP_COOP_MATRIX_KHR);
    b.ext("SPV_KHR_cooperative_matrix");
    b.ext("SPV_KHR_vulkan_memory_model");
    let glsl = b.ext_inst_import("GLSL.std.450");
    b.memory_model(ADDR_LOGICAL, MEM_VULKAN);

    // Core types
    let t_void = b.id();
    b.type_res(OP_TYPE_VOID, t_void, &[]);
    let t_bool = b.id();
    b.type_res(OP_TYPE_BOOL, t_bool, &[]);
    let t_u32 = b.id();
    b.type_res(OP_TYPE_INT, t_u32, &[32, 0]);
    let t_i32 = b.id();
    b.type_res(OP_TYPE_INT, t_i32, &[32, 1]);
    let t_i8 = b.id();
    b.type_res(OP_TYPE_INT, t_i8, &[8, 1]);
    let t_f32 = b.id();
    b.type_res(OP_TYPE_FLOAT, t_f32, &[32]);

    let t_v3u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 3]);
    let t_v4u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 4]);
    let t_v4i32 = b.tc(OP_TYPE_VECTOR, &[t_i32, 4]);
    let t_v4f32 = b.tc(OP_TYPE_VECTOR, &[t_f32, 4]);
    let t_v4bool = b.tc(OP_TYPE_VECTOR, &[t_bool, 4]);
    let t_fn = b.tc(OP_TYPE_FUNCTION, &[t_void]);

    // Constants needed for types / descriptors
    let c_u = |b: &mut SpvBuilder, v: u32| -> u32 { b.tc_ty(OP_CONSTANT, t_u32, &[v]) };
    let c_i = |b: &mut SpvBuilder, v: i32| -> u32 { b.tc_ty(OP_CONSTANT, t_i32, &[v as u32]) };
    let c_f = |b: &mut SpvBuilder, v: f32| -> u32 { b.tc_ty(OP_CONSTANT, t_f32, &[v.to_bits()]) };

    let c_u0 = c_u(&mut b, 0);
    let c_u1 = c_u(&mut b, 1);
    let c_u2 = c_u(&mut b, 2);
    let c_u3 = c_u(&mut b, 3);
    let c_u4 = c_u(&mut b, 4);
    let c_u5 = c_u(&mut b, 5);
    let c_u6 = c_u(&mut b, 6);
    let c_u7 = c_u(&mut b, 7);
    let c_u8 = c_u(&mut b, 8);
    let c_u9 = c_u(&mut b, 9);
    let c_u10 = c_u(&mut b, 10);
    let c_u11 = c_u(&mut b, 11);
    let c_u12 = c_u(&mut b, 12);
    let c_u16 = c_u(&mut b, 16);
    let c_u24 = c_u(&mut b, 24);
    let c_u31 = c_u(&mut b, 31);
    let c_u32 = c_u(&mut b, 32);
    let c_u128 = c_u(&mut b, 128);
    let c_u255 = c_u(&mut b, 0xff);
    let c_u256 = c_u(&mut b, 256);
    let c_u_wg_a_len = c_u(&mut b, wg_a_words);
    let c_u_wg_c_len = c_u(&mut b, wg_c_words);
    let c_u_sem = c_u(&mut b, 264); // AcquireRelease | WorkgroupMemory
    let c_u_stride_a = c_u(&mut b, 8 * key.stride);
    let c_u_tile_w = c_u(&mut b, tile_w);
    let c_u_tile_h = c_u(&mut b, tile_h);
    let c_u_in_w = c_u(&mut b, in_w);
    let c_u_cq = c_u(&mut b, cq);
    let c_u_oq = c_u(&mut b, oq);
    let c_u_kc = c_u(&mut b, k_chunks);
    let c_u_nt_tot = c_u(&mut b, n_tiles_total);
    let c_u_nt_last = c_u(&mut b, n_tiles_total - 1);
    let c_u_n_tiles = c_u(&mut b, n_tiles);
    let c_u_stride = c_u(&mut b, key.stride);
    let c_i_pad = c_i(&mut b, pad as i32);
    let c_i0 = c_i(&mut b, 0);
    let c_i24 = c_i(&mut b, 24);

    let c_v4u_shl_unpack = b.tc_ty(OP_CONSTANT_COMPOSITE, t_v4u32, &[c_u24, c_u16, c_u8, c_u0]);
    let c_v4u_24 = b.tc_ty(
        OP_CONSTANT_COMPOSITE,
        t_v4u32,
        &[c_u24, c_u24, c_u24, c_u24],
    );
    let c_f0 = c_f(&mut b, 0.0);
    let c_v4f0 = b.tc_ty(OP_CONSTANT_COMPOSITE, t_v4f32, &[c_f0, c_f0, c_f0, c_f0]);
    let c_f_n127 = c_f(&mut b, -127.0);
    let c_f_p127 = c_f(&mut b, 127.0);
    let c_v4f_n127 = b.tc_ty(
        OP_CONSTANT_COMPOSITE,
        t_v4f32,
        &[c_f_n127, c_f_n127, c_f_n127, c_f_n127],
    );
    let c_v4f_p127 = b.tc_ty(
        OP_CONSTANT_COMPOSITE,
        t_v4f32,
        &[c_f_p127, c_f_p127, c_f_p127, c_f_p127],
    );
    let _ = c_f0;

    // Cooperative matrix types (subgroup scope 3)
    let t_mat_a = b.tc(OP_TYPE_COOP_MATRIX_KHR, &[t_i8, c_u3, c_u16, c_u32, c_u0]);
    let t_mat_b = b.tc(OP_TYPE_COOP_MATRIX_KHR, &[t_i8, c_u3, c_u32, c_u16, c_u1]);
    let t_mat_c = b.tc(OP_TYPE_COOP_MATRIX_KHR, &[t_i32, c_u3, c_u16, c_u16, c_u2]);
    let c_zero_c = b.tc_ty(OP_CONSTANT_NULL, t_mat_c, &[]);

    // Pointers & Interface Variables
    let p_in_v3u32 = b.tc(OP_TYPE_POINTER, &[SC_INPUT, t_v3u32]);
    let p_in_u32 = b.tc(OP_TYPE_POINTER, &[SC_INPUT, t_u32]);
    let v_wgid = b.tc_ty(OP_VARIABLE, p_in_v3u32, &[SC_INPUT]);
    let v_lid = b.tc_ty(OP_VARIABLE, p_in_u32, &[SC_INPUT]);
    b.decorate(v_wgid, DEC_BUILTIN, &[BI_WORKGROUP_ID]);
    b.decorate(v_lid, DEC_BUILTIN, &[BI_LOCAL_INVOCATION_INDEX]);

    // Workgroup arrays
    let t_arr_wg_a = b.tc(OP_TYPE_ARRAY, &[t_u32, c_u_wg_a_len]);
    let t_arr_wg_c = b.tc(OP_TYPE_ARRAY, &[t_i32, c_u_wg_c_len]);
    let p_arr_wg_a = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_arr_wg_a]);
    let p_arr_wg_c = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_arr_wg_c]);
    let p_wg_u32 = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_u32]);
    let p_wg_i32 = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_i32]);
    let v_wg_a = b.tc_ty(OP_VARIABLE, p_arr_wg_a, &[SC_WORKGROUP]);
    let v_wg_c = b.tc_ty(OP_VARIABLE, p_arr_wg_c, &[SC_WORKGROUP]);

    // StorageBuffer runtime arrays + structs + globals
    let t_rt_u32 = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_u32]);
    b.decorate(t_rt_u32, DEC_ARRAY_STRIDE, &[4]);
    let t_ssbo_u32_ro = b.tc(OP_TYPE_STRUCT, &[t_rt_u32]);
    b.decorate(t_ssbo_u32_ro, DEC_BLOCK, &[]);
    b.member_decorate(t_ssbo_u32_ro, 0, DEC_OFFSET, &[0]);
    b.member_decorate(t_ssbo_u32_ro, 0, DEC_NON_WRITABLE, &[]);
    let p_ssbo_u32_ro = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_ssbo_u32_ro]);
    let p_sb_u32 = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_u32]);

    let v_src = b.tc_ty(OP_VARIABLE, p_ssbo_u32_ro, &[SC_STORAGE_BUFFER]);
    b.decorate(v_src, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_src, DEC_BINDING, &[0]);

    let v_wts = b.tc_ty(OP_VARIABLE, p_ssbo_u32_ro, &[SC_STORAGE_BUFFER]);
    b.decorate(v_wts, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_wts, DEC_BINDING, &[5]);

    let mut interfaces = vec![v_wgid, v_lid, v_wg_a, v_wg_c, v_src, v_wts];

    let v_pdst = if key.pout {
        let t_ssbo_u32_rw = b.tc(OP_TYPE_STRUCT, &[t_rt_u32]);
        b.decorate(t_ssbo_u32_rw, DEC_BLOCK, &[]);
        b.member_decorate(t_ssbo_u32_rw, 0, DEC_OFFSET, &[0]);
        let p_ssbo_u32_rw = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_ssbo_u32_rw]);
        let v = b.tc_ty(OP_VARIABLE, p_ssbo_u32_rw, &[SC_STORAGE_BUFFER]);
        b.decorate(v, DEC_DESCRIPTOR_SET, &[0]);
        b.decorate(v, DEC_BINDING, &[1]);
        interfaces.push(v);
        Some(v)
    } else {
        None
    };

    let (t_rt_v4f, p_sb_v4f) = if uses_sa || uses_sb || key.fout {
        let rt = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_v4f32]);
        b.decorate(rt, DEC_ARRAY_STRIDE, &[16]);
        let p = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_v4f32]);
        (rt, p)
    } else {
        (0, 0)
    };
    let (v_sa, v_sb) = if uses_sa || uses_sb {
        let t_ro = b.tc(OP_TYPE_STRUCT, &[t_rt_v4f]);
        b.decorate(t_ro, DEC_BLOCK, &[]);
        b.member_decorate(t_ro, 0, DEC_OFFSET, &[0]);
        b.member_decorate(t_ro, 0, DEC_NON_WRITABLE, &[]);
        let p_ro = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_ro]);
        let sa = b.tc_ty(OP_VARIABLE, p_ro, &[SC_STORAGE_BUFFER]);
        b.decorate(sa, DEC_DESCRIPTOR_SET, &[0]);
        b.decorate(sa, DEC_BINDING, &[2]);
        interfaces.push(sa);
        let sb = if uses_sb {
            let sb = b.tc_ty(OP_VARIABLE, p_ro, &[SC_STORAGE_BUFFER]);
            b.decorate(sb, DEC_DESCRIPTOR_SET, &[0]);
            b.decorate(sb, DEC_BINDING, &[3]);
            interfaces.push(sb);
            Some(sb)
        } else {
            None
        };
        (Some(sa), sb)
    } else {
        (None, None)
    };

    let v_dst = if key.fout {
        let t_rw = b.tc(OP_TYPE_STRUCT, &[t_rt_v4f]);
        b.decorate(t_rw, DEC_BLOCK, &[]);
        b.member_decorate(t_rw, 0, DEC_OFFSET, &[0]);
        let p_rw = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_rw]);
        let v = b.tc_ty(OP_VARIABLE, p_rw, &[SC_STORAGE_BUFFER]);
        b.decorate(v, DEC_DESCRIPTOR_SET, &[0]);
        b.decorate(v, DEC_BINDING, &[4]);
        interfaces.push(v);
        Some(v)
    } else {
        None
    };

    // PushConstant struct: 13 words matching variant.rs P
    // 0:w, 1:h, 2:w_off, 3:m_off, 4:b_off, 5:out_scale(f32), 6:c0, 7:c0s, 8:c1, 9:c1s, 10:ow, 11:oh, 12:in_scale(f32)
    let t_pc = b.tc(
        OP_TYPE_STRUCT,
        &[
            t_u32, t_u32, t_u32, t_u32, t_u32, t_f32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32,
            t_f32,
        ],
    );
    b.decorate(t_pc, DEC_BLOCK, &[]);
    for m in 0..13u32 {
        b.member_decorate(t_pc, m, DEC_OFFSET, &[m * 4]);
    }
    let p_pc_struct = b.tc(OP_TYPE_POINTER, &[SC_PUSH_CONSTANT, t_pc]);
    let p_pc_u32 = b.tc(OP_TYPE_POINTER, &[SC_PUSH_CONSTANT, t_u32]);
    let p_pc_f32 = b.tc(OP_TYPE_POINTER, &[SC_PUSH_CONSTANT, t_f32]);
    let v_pc = b.tc_ty(OP_VARIABLE, p_pc_struct, &[SC_PUSH_CONSTANT]);
    interfaces.push(v_pc);

    // Function variable pointers
    let p_fn_matc = b.tc(OP_TYPE_POINTER, &[SC_FUNCTION, t_mat_c]);
    let p_fn_u32 = b.tc(OP_TYPE_POINTER, &[SC_FUNCTION, t_u32]);

    // Entry point and main signature
    let main_id = b.id();
    b.entry_point(EXEC_MODEL_GLCOMPUTE, main_id, "main", &interfaces);
    b.exec_mode(main_id, EXEC_MODE_LOCAL_SIZE, &[128, 1, 1]);

    // Emit function %main
    b.fn_void(OP_FUNCTION, &[t_void, main_id, 0, t_fn]);
    let entry_lbl = b.id();
    b.label(entry_lbl);

    // Function OpVariables MUST appear first in entry block
    let mut acc_vars = [[0u32; 2]; 2];
    for row in acc_vars.iter_mut().take(m_tiles as usize) {
        for slot in row.iter_mut().take(n_tiles as usize) {
            *slot = b.fn_inst(OP_VARIABLE, p_fn_matc, &[SC_FUNCTION]);
        }
    }
    let v_kc = b.fn_inst(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);
    let v_idx = b.fn_inst(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);
    for row in acc_vars.iter().take(m_tiles as usize) {
        for &acc in row.iter().take(n_tiles as usize) {
            b.fn_void(OP_STORE, &[acc, c_zero_c]);
        }
    }

    // Load invariants from BuiltIn + PushConstant
    let wgid = b.fn_inst(OP_LOAD, t_v3u32, &[v_wgid]);
    let wg_x = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[wgid, 0]);
    let wg_y = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[wgid, 1]);
    let wg_z = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[wgid, 2]);
    let lid = b.fn_inst(OP_LOAD, t_u32, &[v_lid]);
    let sg = b.fn_inst(OP_SHR_U, t_u32, &[lid, c_u5]);
    let lane = b.fn_inst(OP_BIT_AND, t_u32, &[lid, c_u31]);

    let ox_wg = b.fn_inst(OP_IMUL, t_u32, &[wg_x, c_u_tile_w]);
    let oy_wg = b.fn_inst(OP_IMUL, t_u32, &[wg_y, c_u_tile_h]);
    let n_tile_base = b.fn_inst(OP_IMUL, t_u32, &[wg_z, c_u_n_tiles]);
    let oy = b.fn_inst(OP_IADD, t_u32, &[oy_wg, sg]);

    let pc_load_u32 = |b: &mut SpvBuilder, idx_c: u32| -> u32 {
        let p = b.fn_inst(OP_ACCESS_CHAIN, p_pc_u32, &[v_pc, idx_c]);
        b.fn_inst(OP_LOAD, t_u32, &[p])
    };
    let pc_load_f32 = |b: &mut SpvBuilder, idx_c: u32| -> u32 {
        let p = b.fn_inst(OP_ACCESS_CHAIN, p_pc_f32, &[v_pc, idx_c]);
        b.fn_inst(OP_LOAD, t_f32, &[p])
    };
    let p_w = pc_load_u32(&mut b, c_u0);
    let p_h = pc_load_u32(&mut b, c_u1);
    let p_w_off = pc_load_u32(&mut b, c_u2);
    let p_m_off = pc_load_u32(&mut b, c_u3);
    let p_b_off = pc_load_u32(&mut b, c_u4);
    let p_out_scale = if key.pout {
        pc_load_f32(&mut b, c_u5)
    } else {
        0
    };
    let p_c0 = if key.epi == Epi::Prelu || needs_lrelu {
        pc_load_u32(&mut b, c_u6)
    } else {
        0
    };
    let p_c0s = if key.epi == Epi::Prelu {
        pc_load_u32(&mut b, c_u7)
    } else {
        0
    };
    let p_c1 = if key.epi == Epi::Prelu {
        pc_load_u32(&mut b, c_u8)
    } else {
        0
    };
    let p_c1s = if key.epi == Epi::Prelu {
        pc_load_u32(&mut b, c_u9)
    } else {
        0
    };
    let p_ow = pc_load_u32(&mut b, c_u10);
    let p_oh = pc_load_u32(&mut b, c_u11);
    let p_in_scale = if needs_packed_skip {
        pc_load_f32(&mut b, c_u12)
    } else {
        0
    };

    let p_w_i = b.fn_inst(OP_BITCAST, t_i32, &[p_w]);
    let p_h_i = b.fn_inst(OP_BITCAST, t_i32, &[p_h]);
    let ox_wg_s = b.fn_inst(OP_IMUL, t_u32, &[ox_wg, c_u_stride]);
    let oy_wg_s = b.fn_inst(OP_IMUL, t_u32, &[oy_wg, c_u_stride]);
    let ox_wg_si = b.fn_inst(OP_BITCAST, t_i32, &[ox_wg_s]);
    let oy_wg_si = b.fn_inst(OP_BITCAST, t_i32, &[oy_wg_s]);
    let gx0 = b.fn_inst(OP_ISUB, t_i32, &[ox_wg_si, c_i_pad]);
    let gy0 = b.fn_inst(OP_ISUB, t_i32, &[oy_wg_si, c_i_pad]);

    // Outer K-chunk loop: for kc in 0..k_chunks
    b.fn_void(OP_STORE, &[v_kc, c_u0]);
    let kc_hdr = b.id();
    let kc_chk = b.id();
    let kc_body = b.id();
    let kc_cnt = b.id();
    let kc_end = b.id();
    b.fn_void(OP_BRANCH, &[kc_hdr]);

    b.label(kc_hdr);
    b.fn_void(OP_LOOP_MERGE, &[kc_end, kc_cnt, 0]);
    b.fn_void(OP_BRANCH, &[kc_chk]);

    b.label(kc_chk);
    let kc_cur = b.fn_inst(OP_LOAD, t_u32, &[v_kc]);
    let kc_cond = b.fn_inst(OP_ULT, t_bool, &[kc_cur, c_u_kc]);
    b.fn_void(OP_BRANCH_CONDITIONAL, &[kc_cond, kc_body, kc_end]);

    b.label(kc_body);
    let q_base = b.fn_inst(OP_IMUL, t_u32, &[kc_cur, c_u8]);

    // Cooperative load of wg_a: idx = lid; idx < wg_a_words; idx += 128
    b.fn_void(OP_STORE, &[v_idx, lid]);
    let ld_hdr = b.id();
    let ld_chk = b.id();
    let ld_body = b.id();
    let ld_then = b.id();
    let ld_merge = b.id();
    let ld_cnt = b.id();
    let ld_end = b.id();
    b.fn_void(OP_BRANCH, &[ld_hdr]);

    b.label(ld_hdr);
    b.fn_void(OP_LOOP_MERGE, &[ld_end, ld_cnt, 0]);
    b.fn_void(OP_BRANCH, &[ld_chk]);

    b.label(ld_chk);
    let idx_cur = b.fn_inst(OP_LOAD, t_u32, &[v_idx]);
    let idx_cond = b.fn_inst(OP_ULT, t_bool, &[idx_cur, c_u_wg_a_len]);
    b.fn_void(OP_BRANCH_CONDITIONAL, &[idx_cond, ld_body, ld_end]);

    b.label(ld_body);
    let pix = b.fn_inst(OP_SHR_U, t_u32, &[idx_cur, c_u3]);
    let q8 = b.fn_inst(OP_BIT_AND, t_u32, &[idx_cur, c_u7]);
    let ly = b.fn_inst(OP_UDIV, t_u32, &[pix, c_u_in_w]);
    let lx = b.fn_inst(OP_UMOD, t_u32, &[pix, c_u_in_w]);
    let lx_i = b.fn_inst(OP_BITCAST, t_i32, &[lx]);
    let ly_i = b.fn_inst(OP_BITCAST, t_i32, &[ly]);
    let gx = b.fn_inst(OP_IADD, t_i32, &[gx0, lx_i]);
    let gy = b.fn_inst(OP_IADD, t_i32, &[gy0, ly_i]);
    let q_global = b.fn_inst(OP_IADD, t_u32, &[q_base, q8]);

    let ok_x0 = b.fn_inst(OP_SGE, t_bool, &[gx, c_i0]);
    let ok_x1 = b.fn_inst(OP_SLT, t_bool, &[gx, p_w_i]);
    let ok_y0 = b.fn_inst(OP_SGE, t_bool, &[gy, c_i0]);
    let ok_y1 = b.fn_inst(OP_SLT, t_bool, &[gy, p_h_i]);
    let ok_q = b.fn_inst(OP_ULT, t_bool, &[q_global, c_u_cq]);
    let ok_x = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_x0, ok_x1]);
    let ok_y = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_y0, ok_y1]);
    let ok_xy = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_x, ok_y]);
    let in_bounds = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_xy, ok_q]);

    b.fn_void(OP_SELECTION_MERGE, &[ld_merge, 0]);
    b.fn_void(OP_BRANCH_CONDITIONAL, &[in_bounds, ld_then, ld_merge]);

    b.label(ld_then);
    let gx_u = b.fn_inst(OP_BITCAST, t_u32, &[gx]);
    let gy_u = b.fn_inst(OP_BITCAST, t_u32, &[gy]);
    let row_off = b.fn_inst(OP_IMUL, t_u32, &[gy_u, p_w]);
    let pix_g = b.fn_inst(OP_IADD, t_u32, &[row_off, gx_u]);
    let q_off = b.fn_inst(OP_IMUL, t_u32, &[pix_g, c_u_cq]);
    let src_idx = b.fn_inst(OP_IADD, t_u32, &[q_off, q_global]);
    let src_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_src, c_u0, src_idx]);
    let loaded_src = b.fn_inst(OP_LOAD, t_u32, &[src_ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
    b.fn_void(OP_BRANCH, &[ld_merge]);

    b.label(ld_merge);
    // Select in merge block via branch phi avoided by simple load-or-zero with conditional branch?
    // Wait: Phi requires predecessor ids; OpSelect can't guard OOB SSBO load. Emit OpPhi explicitly!
    let val_phi = b.id();
    push_inst(
        &mut b.funcs,
        245, // OpPhi
        &[t_u32, val_phi, loaded_src, ld_then, c_u0, ld_body],
    );
    let wg_a_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_a, idx_cur]);
    b.fn_void(
        OP_STORE,
        &[wg_a_ptr, val_phi, MEM_ACCESS_NON_PRIVATE_POINTER],
    );
    b.fn_void(OP_BRANCH, &[ld_cnt]);

    b.label(ld_cnt);
    let idx_next = b.fn_inst(OP_IADD, t_u32, &[idx_cur, c_u128]);
    b.fn_void(OP_STORE, &[v_idx, idx_next]);
    b.fn_void(OP_BRANCH, &[ld_hdr]);

    b.label(ld_end);
    // Workgroup barrier after filling wg_a
    b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);

    // Precompute subgroup y_row base and compute unrolled ky, kx MMA
    let sg_stride = b.fn_inst(OP_IMUL, t_u32, &[sg, c_u_stride]);

    // Cache weight tile pointers / bases and compute unrolled ky, kx MMA
    let mut b_tiles = [0u32; 2];
    for ky in 0..key.k {
        let ly_base = if ky == 0 {
            sg_stride
        } else {
            let c_ky = c_u(&mut b, ky);
            b.fn_inst(OP_IADD, t_u32, &[sg_stride, c_ky])
        };
        let row_wg_off = b.fn_inst(OP_IMUL, t_u32, &[ly_base, c_u_in_w]);
        for kx in 0..key.k {
            let tap = ky * key.k + kx;
            // Weight base for (tap, kc): w_off + ((tap * k_chunks + kc) * n_tiles_total) * 128
            let tap_kc = if tap == 0 {
                kc_cur
            } else {
                let c_tap_kc = c_u(&mut b, tap * k_chunks);
                b.fn_inst(OP_IADD, t_u32, &[c_tap_kc, kc_cur])
            };
            let wt_tile_base = b.fn_inst(OP_IMUL, t_u32, &[tap_kc, c_u_nt_tot]);
            #[allow(clippy::needless_range_loop)]
            for n in 0..n_tiles as usize {
                let raw_nt = if n == 0 {
                    n_tile_base
                } else {
                    let c_n = c_u(&mut b, n as u32);
                    b.fn_inst(OP_IADD, t_u32, &[n_tile_base, c_n])
                };
                let nt_clamped =
                    b.fn_inst(OP_EXT_INST, t_u32, &[glsl, GLSL_UMIN, raw_nt, c_u_nt_last]);
                let nt_abs = b.fn_inst(OP_IADD, t_u32, &[wt_tile_base, nt_clamped]);
                let wt_word_off = b.fn_inst(OP_IMUL, t_u32, &[nt_abs, c_u128]);
                let wt_idx = b.fn_inst(OP_IADD, t_u32, &[p_w_off, wt_word_off]);
                let p_b = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_wts, c_u0, wt_idx]);
                b_tiles[n] = b.fn_inst(
                    OP_COOP_MATRIX_LOAD_KHR,
                    t_mat_b,
                    &[p_b, c_u1, c_u8, MEM_ACCESS_NON_PRIVATE_POINTER],
                );
            }
            #[allow(clippy::needless_range_loop)]
            for m in 0..m_tiles as usize {
                let x_loc = (m as u32) * 16 * key.stride + kx;
                let a_pix = if x_loc == 0 {
                    row_wg_off
                } else {
                    let c_xloc = c_u(&mut b, x_loc);
                    b.fn_inst(OP_IADD, t_u32, &[row_wg_off, c_xloc])
                };
                let a_word = b.fn_inst(OP_IMUL, t_u32, &[a_pix, c_u8]);
                let p_a = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_a, a_word]);
                let mat_a = b.fn_inst(
                    OP_COOP_MATRIX_LOAD_KHR,
                    t_mat_a,
                    &[p_a, c_u0, c_u_stride_a, MEM_ACCESS_NON_PRIVATE_POINTER],
                );
                #[allow(clippy::needless_range_loop)]
                for n in 0..n_tiles as usize {
                    let cur = b.fn_inst(OP_LOAD, t_mat_c, &[acc_vars[m][n]]);
                    let nxt = b.fn_inst(
                        OP_COOP_MATRIX_MUL_ADD_KHR,
                        t_mat_c,
                        &[mat_a, b_tiles[n], cur, COOP_OPERANDS_ALL_SIGNED],
                    );
                    b.fn_void(OP_STORE, &[acc_vars[m][n], nxt]);
                }
            }
        }
    }

    if k_chunks > 1 {
        b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);
    }
    b.fn_void(OP_BRANCH, &[kc_cnt]);

    b.label(kc_cnt);
    let kc_next = b.fn_inst(OP_IADD, t_u32, &[kc_cur, c_u1]);
    b.fn_void(OP_STORE, &[v_kc, kc_next]);
    b.fn_void(OP_BRANCH, &[kc_hdr]);

    b.label(kc_end);

    // Epilogue: store each (m, n) tile to wg_c[sg*256..], read & convert 2 output quads per lane
    let sg_c_base = b.fn_inst(OP_IMUL, t_u32, &[sg, c_u256]);
    let oy_lt_oh = b.fn_inst(OP_ULT, t_bool, &[oy, p_oh]);
    let oy_row_off = b.fn_inst(OP_IMUL, t_u32, &[oy, p_ow]);

    let c_v4_0 = if needs_fmax || needs_lrelu { c_v4f0 } else { 0 };
    let slope_v4 = if needs_lrelu {
        let slope_f = b.fn_inst(OP_BITCAST, t_f32, &[p_c0]);
        b.fn_inst(
            OP_COMPOSITE_CONSTRUCT,
            t_v4f32,
            &[slope_f, slope_f, slope_f, slope_f],
        )
    } else {
        0
    };
    let in_scale_v4 = if needs_packed_skip {
        b.fn_inst(
            OP_COMPOSITE_CONSTRUCT,
            t_v4f32,
            &[p_in_scale, p_in_scale, p_in_scale, p_in_scale],
        )
    } else {
        0
    };
    let out_scale_v4 = if key.pout {
        b.fn_inst(
            OP_COMPOSITE_CONSTRUCT,
            t_v4f32,
            &[p_out_scale, p_out_scale, p_out_scale, p_out_scale],
        )
    } else {
        0
    };

    let wt_vec4_f32 =
        |b: &mut SpvBuilder, base_word: u32, ch_off: u32, stride_w: Option<u32>| -> u32 {
            let mut elems = [0u32; 4];
            for lane_i in 0..4u32 {
                let ch = if lane_i == 0 {
                    ch_off
                } else {
                    let c_l = c_u(b, lane_i);
                    b.fn_inst(OP_IADD, t_u32, &[ch_off, c_l])
                };
                let scaled = match stride_w {
                    Some(s) => b.fn_inst(OP_IMUL, t_u32, &[ch, s]),
                    None => ch,
                };
                let wi = b.fn_inst(OP_IADD, t_u32, &[base_word, scaled]);
                let ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_wts, c_u0, wi]);
                let bits = b.fn_inst(OP_LOAD, t_u32, &[ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                elems[lane_i as usize] = b.fn_inst(OP_BITCAST, t_f32, &[bits]);
            }
            b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4f32, &elems)
        };

    let total_tiles = (m_tiles as usize) * (n_tiles as usize);
    let mut tile_seq = 0usize;
    #[allow(clippy::needless_range_loop)]
    for m in 0..m_tiles as usize {
        for n in 0..n_tiles as usize {
            tile_seq += 1;
            let mat = b.fn_inst(OP_LOAD, t_mat_c, &[acc_vars[m][n]]);
            let p_c_store = b.fn_inst(OP_ACCESS_CHAIN, p_wg_i32, &[v_wg_c, sg_c_base]);
            b.fn_void(
                OP_COOP_MATRIX_STORE_KHR,
                &[p_c_store, mat, c_u0, c_u16, MEM_ACCESS_NON_PRIVATE_POINTER],
            );
            b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);

            for half in 0..2u32 {
                let flat = if half == 0 {
                    lane
                } else {
                    b.fn_inst(OP_IADD, t_u32, &[lane, c_u32])
                };
                let row = b.fn_inst(OP_SHR_U, t_u32, &[flat, c_u2]);
                let q_loc = b.fn_inst(OP_BIT_AND, t_u32, &[flat, c_u3]);
                let m_row_base = (m as u32) * 16;
                let row_off_wg = if m_row_base == 0 {
                    row
                } else {
                    let c_mr = c_u(&mut b, m_row_base);
                    b.fn_inst(OP_IADD, t_u32, &[row, c_mr])
                };
                let ox = b.fn_inst(OP_IADD, t_u32, &[ox_wg, row_off_wg]);

                let n_q_base = (n as u32) * 4;
                let n_plus_q = if n_q_base == 0 {
                    q_loc
                } else {
                    let c_nq = c_u(&mut b, n_q_base);
                    b.fn_inst(OP_IADD, t_u32, &[q_loc, c_nq])
                };
                let n_tile_quads = b.fn_inst(OP_IMUL, t_u32, &[n_tile_base, c_u4]);
                let o_quad = b.fn_inst(OP_IADD, t_u32, &[n_tile_quads, n_plus_q]);

                let ox_lt_ow = b.fn_inst(OP_ULT, t_bool, &[ox, p_ow]);
                let oq_lt_oq = b.fn_inst(OP_ULT, t_bool, &[o_quad, c_u_oq]);
                let valid_xy = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ox_lt_ow, oy_lt_oh]);
                let valid = b.fn_inst(OP_LOGICAL_AND, t_bool, &[valid_xy, oq_lt_oq]);

                let ep_then = b.id();
                let ep_merge = b.id();
                b.fn_void(OP_SELECTION_MERGE, &[ep_merge, 0]);
                b.fn_void(OP_BRANCH_CONDITIONAL, &[valid, ep_then, ep_merge]);

                b.label(ep_then);
                let row16 = b.fn_inst(OP_IMUL, t_u32, &[row, c_u16]);
                let ql4 = b.fn_inst(OP_IMUL, t_u32, &[q_loc, c_u4]);
                let rc_off = b.fn_inst(OP_IADD, t_u32, &[row16, ql4]);
                let c_tile_off = b.fn_inst(OP_IADD, t_u32, &[sg_c_base, rc_off]);
                let mut acc_i = [0u32; 4];
                for k in 0..4u32 {
                    let elem_idx = if k == 0 {
                        c_tile_off
                    } else {
                        let c_k = c_u(&mut b, k);
                        b.fn_inst(OP_IADD, t_u32, &[c_tile_off, c_k])
                    };
                    let pc = b.fn_inst(OP_ACCESS_CHAIN, p_wg_i32, &[v_wg_c, elem_idx]);
                    acc_i[k as usize] =
                        b.fn_inst(OP_LOAD, t_i32, &[pc, MEM_ACCESS_NON_PRIVATE_POINTER]);
                }
                let acc_vi = b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4i32, &acc_i);
                let acc_vf = b.fn_inst(OP_CONVERT_S_TO_F, t_v4f32, &[acc_vi]);

                let o_ch = b.fn_inst(OP_IMUL, t_u32, &[o_quad, c_u4]);
                let mult_v = wt_vec4_f32(&mut b, p_m_off, o_ch, None);
                let bias_v = wt_vec4_f32(&mut b, p_b_off, o_ch, None);
                let scaled = b.fn_inst(OP_FMUL, t_v4f32, &[acc_vf, mult_v]);
                let mut y = b.fn_inst(OP_FADD, t_v4f32, &[scaled, bias_v]);

                let opix = b.fn_inst(OP_IADD, t_u32, &[oy_row_off, ox]);
                let opix_q = b.fn_inst(OP_IMUL, t_u32, &[opix, c_u_oq]);
                let o_idx = b.fn_inst(OP_IADD, t_u32, &[opix_q, o_quad]);

                match key.epi {
                    Epi::None => {}
                    Epi::Relu => {
                        y = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, y, c_v4_0]);
                    }
                    Epi::Prelu => {
                        let c0_v = wt_vec4_f32(&mut b, p_c0, o_ch, Some(p_c0s));
                        let c1_v = wt_vec4_f32(&mut b, p_c1, o_ch, Some(p_c1s));
                        let yc0 = b.fn_inst(OP_FMUL, t_v4f32, &[y, c0_v]);
                        let neg = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, yc0, c_v4_0]);
                        let pos = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, y, c_v4_0]);
                        let neg_scaled = b.fn_inst(OP_FMUL, t_v4f32, &[neg, c1_v]);
                        y = b.fn_inst(OP_FADD, t_v4f32, &[pos, neg_scaled]);
                    }
                    Epi::Lrelu => {
                        let gt = b.fn_inst(OP_FORD_GT, t_v4bool, &[y, c_v4_0]);
                        let ys = b.fn_inst(OP_FMUL, t_v4f32, &[y, slope_v4]);
                        y = b.fn_inst(OP_SELECT, t_v4f32, &[gt, y, ys]);
                    }
                    Epi::Attn => {
                        let sa_ptr =
                            b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4f, &[v_sa.unwrap(), c_u0, o_idx]);
                        let sb_ptr =
                            b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4f, &[v_sb.unwrap(), c_u0, o_idx]);
                        let sa_v =
                            b.fn_inst(OP_LOAD, t_v4f32, &[sa_ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                        let sb_v =
                            b.fn_inst(OP_LOAD, t_v4f32, &[sb_ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                        let sum_ab = b.fn_inst(OP_FADD, t_v4f32, &[sa_v, sb_v]);
                        let th = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_TANH, y]);
                        y = b.fn_inst(OP_FMUL, t_v4f32, &[sum_ab, th]);
                    }
                    Epi::Res | Epi::ResL => {
                        let h_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_src, c_u0, o_idx]);
                        let h_u =
                            b.fn_inst(OP_LOAD, t_u32, &[h_ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                        let h_v4u =
                            b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4u32, &[h_u, h_u, h_u, h_u]);
                        let h_shl = b.fn_inst(OP_SHL, t_v4u32, &[h_v4u, c_v4u_shl_unpack]);
                        let h_shl_i = b.fn_inst(OP_BITCAST, t_v4i32, &[h_shl]);
                        let h_i = b.fn_inst(OP_SHR_S, t_v4i32, &[h_shl_i, c_v4u_24]);
                        let h_f = b.fn_inst(OP_CONVERT_S_TO_F, t_v4f32, &[h_i]);
                        let h_scaled = b.fn_inst(OP_FMUL, t_v4f32, &[h_f, in_scale_v4]);
                        let z = b.fn_inst(OP_FADD, t_v4f32, &[y, h_scaled]);
                        if key.epi == Epi::Res {
                            y = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, z, c_v4_0]);
                        } else {
                            let gt = b.fn_inst(OP_FORD_GT, t_v4bool, &[z, c_v4_0]);
                            let zs = b.fn_inst(OP_FMUL, t_v4f32, &[z, slope_v4]);
                            y = b.fn_inst(OP_SELECT, t_v4f32, &[gt, z, zs]);
                        }
                    }
                    Epi::ResF => {
                        let sa_ptr =
                            b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4f, &[v_sa.unwrap(), c_u0, o_idx]);
                        let h_v =
                            b.fn_inst(OP_LOAD, t_v4f32, &[sa_ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                        let z = b.fn_inst(OP_FADD, t_v4f32, &[y, h_v]);
                        y = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, z, c_v4_0]);
                    }
                    Epi::Add => unreachable!(),
                }

                if let Some(dst_v) = v_dst {
                    let d_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4f, &[dst_v, c_u0, o_idx]);
                    b.fn_void(OP_STORE, &[d_ptr, y, MEM_ACCESS_NON_PRIVATE_POINTER]);
                }
                if let Some(pdst_v) = v_pdst {
                    let q_div = b.fn_inst(OP_FDIV, t_v4f32, &[y, out_scale_v4]);
                    let q_rnd = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_ROUND_EVEN, q_div]);
                    let q_clmp = b.fn_inst(
                        OP_EXT_INST,
                        t_v4f32,
                        &[glsl, GLSL_FCLAMP, q_rnd, c_v4f_n127, c_v4f_p127],
                    );
                    let q_i = b.fn_inst(OP_CONVERT_F_TO_S, t_v4i32, &[q_clmp]);
                    let q_u = b.fn_inst(OP_BITCAST, t_v4u32, &[q_i]);
                    let mut packed = 0u32;
                    for lane_i in 0..4u32 {
                        let e = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[q_u, lane_i]);
                        let masked = b.fn_inst(OP_BIT_AND, t_u32, &[e, c_u255]);
                        let shifted = match lane_i {
                            0 => masked,
                            1 => b.fn_inst(OP_SHL, t_u32, &[masked, c_u8]),
                            2 => b.fn_inst(OP_SHL, t_u32, &[masked, c_u16]),
                            3 => b.fn_inst(OP_SHL, t_u32, &[masked, c_u24]),
                            _ => unreachable!(),
                        };
                        packed = if lane_i == 0 {
                            shifted
                        } else {
                            b.fn_inst(OP_BIT_OR, t_u32, &[packed, shifted])
                        };
                    }
                    let pd_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[pdst_v, c_u0, o_idx]);
                    b.fn_void(OP_STORE, &[pd_ptr, packed, MEM_ACCESS_NON_PRIVATE_POINTER]);
                }

                b.fn_void(OP_BRANCH, &[ep_merge]);
                b.label(ep_merge);
            }

            if tile_seq < total_tiles {
                b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);
            }
        }
    }

    let _ = c_i24;
    b.fn_void(OP_RETURN, &[]);
    b.fn_void(OP_FUNCTION_END, &[]);
    b.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    fn validate_spirv(words: &[u32], label: &str) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
        let Ok(mut child) = Command::new("spirv-val")
            .args(["--target-env", "vulkan1.3", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
        else {
            eprintln!("skipping SPIR-V validation of {label}: spirv-val not installed");
            return;
        };
        child.stdin.take().unwrap().write_all(&bytes).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "spirv-val failed for {label}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn emits_valid_spirv_for_all_model_variants() {
        let cases = [
            // restore1x / restore2x
            (24, 24, 3, 1, Epi::Prelu),
            (32, 32, 3, 1, Epi::Prelu),
            (24, 32, 3, 1, Epi::Prelu),
            (32, 24, 3, 1, Epi::Relu),
            (32, 48, 3, 1, Epi::Relu),
            // RIFE / SPAN / Bundle shapes
            (48, 48, 3, 1, Epi::Relu),
            (48, 48, 1, 1, Epi::Attn),
            (192, 48, 1, 1, Epi::None),
            (32, 32, 3, 1, Epi::Res),
            (32, 32, 3, 1, Epi::ResF),
            (32, 32, 3, 1, Epi::ResL),
            (32, 32, 1, 1, Epi::Attn),
            (128, 32, 1, 1, Epi::None),
            (16, 16, 3, 1, Epi::Lrelu),
            (16, 16, 2, 1, Epi::None),
            (16, 96, 3, 2, Epi::Lrelu),
            (96, 192, 3, 2, Epi::Lrelu),
            (192, 192, 3, 1, Epi::ResL),
            (192, 208, 2, 1, Epi::None),
            (64, 128, 3, 2, Epi::Lrelu),
            (128, 128, 3, 1, Epi::ResL),
            (128, 208, 2, 1, Epi::None),
            (64, 64, 3, 1, Epi::ResL),
            (64, 208, 2, 1, Epi::None),
            (32, 208, 2, 1, Epi::None),
        ];
        for (cin, cout, k, stride, epi) in cases {
            for (fout, pout) in [(false, true), (true, false), (true, true)] {
                let key = Key {
                    cin,
                    cout,
                    k,
                    fin: false,
                    epi,
                    fout,
                    pout,
                    stride,
                    split: 0,
                    px: 1,
                    tile: false,
                };
                assert!(eligible(key), "{key:?} should be eligible");
                let spv = emit_conv(key);
                validate_spirv(&spv, &key.name());
            }
        }
    }

    #[test]
    fn eligibility_and_dispatch_geometry() {
        let mut k = Key {
            cin: 24,
            cout: 24,
            k: 3,
            fin: false,
            epi: Epi::Prelu,
            fout: false,
            pout: true,
            stride: 1,
            split: 0,
            px: 1,
            tile: false,
        };
        assert!(eligible(k));
        assert_eq!(tile_shape(k), (32, 4, 32));
        assert_eq!(dispatch_groups(k, 1920, 1080), [60, 270, 1]);

        k.cin = 3;
        k.fin = true;
        assert!(!eligible(k));

        k.fin = false;
        k.cin = 16;
        k.cout = 16;
        k.stride = 2;
        assert!(eligible(k));
        assert_eq!(tile_shape(k), (16, 4, 16));
        assert_eq!(dispatch_groups(k, 1280, 720), [80, 180, 1]);
    }
}
