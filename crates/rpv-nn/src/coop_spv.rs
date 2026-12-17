//! Runtime probe and pure-Rust SPIR-V 1.6 emitter for `VK_KHR_cooperative_matrix` INT8
//! convolutions (`16x16x32` on NVIDIA Tensor Cores or `16x16x16` on AMD RDNA3/4 WMMA). Falls
//! back safely to the universal `dot4I8Packed` shaders whenever any required feature or shape is absent.

use crate::variant::{Epi, Key};
use ash::vk::{self, TaggedStructure as _};

/// Runtime support state for INT8 subgroup cooperative matrix compute.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CoopMatrixSupport {
    /// Supported INT8 cooperative-matrix K dimension (`32` for 16x16x32, `16` for 16x16x16, or `0`).
    pub k_tile: u32,
    pub need_subgroup_size_control: bool,
}

impl CoopMatrixSupport {
    pub fn enabled(self) -> bool {
        self.k_tile > 0
    }
}

/// Probes whether `pdev` supports Vulkan 1.3+, `VK_KHR_cooperative_matrix` with `16x16x32` or
/// `16x16x16` `SINT8` (`SINT32` accumulator, subgroup scope, compute stage), `vulkanMemoryModel`,
/// `shaderInt8`, `shaderIntegerDotProduct`, and subgroup size 32.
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
    let has_shape = |k_size: u32| {
        mat_props.iter().any(|p| {
            p.m_size == 16
                && p.n_size == 16
                && p.k_size == k_size
                && p.a_type == vk::ComponentTypeKHR::SINT8
                && p.b_type == vk::ComponentTypeKHR::SINT8
                && p.c_type == vk::ComponentTypeKHR::SINT32
                && p.result_type == vk::ComponentTypeKHR::SINT32
                && p.scope == vk::ScopeKHR::SUBGROUP
                && p.saturating_accumulation == vk::FALSE
        })
    };
    let k_tile = if has_shape(32) {
        32
    } else if has_shape(16) {
        16
    } else {
        return denied;
    };

    CoopMatrixSupport {
        k_tile,
        need_subgroup_size_control,
    }
}

/// Whether `cin`/`k`/`stride`/`k_tile` uses 2-tap horizontal K-packing inside `k_tile=32`.
pub fn uses_pack2(cin: u32, k: u32, stride: u32, k_tile: u32) -> bool {
    cin == 16 && k_tile == 32 && stride == 1 && (2..=3).contains(&k)
}

/// Whether `key` is eligible for the INT8 cooperative-matrix path.
pub fn eligible(key: Key) -> bool {
    let min_cout = if key.epi == Epi::Shuffle2xAdd { 12 } else { 16 };
    !key.fin
        && !matches!(key.epi, Epi::Add | Epi::AddY)
        && !(key.epi == Epi::Shuffle2xAdd
            && (key.cout != 12 || key.stride != 1 || key.pout || !key.fout))
        && (1..=3).contains(&key.k)
        && (1..=2).contains(&key.stride)
        && key.cin >= 16
        && key.cout >= min_cout
}

const WG_C_STRIDE: u32 = 20;
const WG_C_PER_SG: u32 = 16 * WG_C_STRIDE; // 320 i32s (padded +4 words for bank conflict avoidance)
const WG_C_WORDS: u32 = 4 * WG_C_PER_SG; // 1280 i32s = 5120 bytes

fn a_words_per_col(stride: u32, k_tile: u32) -> u32 {
    if stride == 1 && k_tile == 32 {
        12
    } else {
        k_tile / 4
    }
}

fn fits_smem(tile_w: u32, tile_h: u32, key: Key, k_tile: u32) -> bool {
    let words_per_col = a_words_per_col(key.stride, k_tile);
    let in_w = (tile_w - 1) * key.stride + key.k;
    let in_h = (tile_h - 1) * key.stride + key.k;
    let wg_a_words = in_w * in_h * words_per_col;
    wg_a_words.max(WG_C_WORDS) * 4 <= 32768
}

/// Workgroup tile shape `(tile_w, tile_h, tile_n)` for `key`, `k_tile` (`32` or `16`), and grid hint (`0`=default, `1`=compact `16x4x16`, `2`=mid `16x4x32`, `3`=tall `tile_h=8`, `4`=narrow `tile_w=16` on `stride=1`).
pub fn tile_shape(key: Key, k_tile: u32, grid_hint: u8) -> (u32, u32, u32) {
    assert!(k_tile == 32 || k_tile == 16);
    if grid_hint == 1 {
        return (16, 4, 16);
    }
    if grid_hint == 2 {
        return if key.cout <= 16 {
            (16, 4, 16)
        } else {
            (16, 4, 32)
        };
    }
    if grid_hint == 3 {
        if key.stride == 1 {
            if !key.cout.is_multiple_of(64) && key.cout <= 32 {
                let tn = if key.cout > 16 { 32 } else { 16 };
                if fits_smem(32, 8, key, k_tile) {
                    return (32, 8, tn);
                }
                if fits_smem(16, 8, key, k_tile) {
                    return (16, 8, tn);
                }
            } else if key.cout == 48 {
                if fits_smem(16, 8, key, k_tile) {
                    return (16, 8, 48);
                }
            } else if key.cout >= 64 && !key.cout.is_multiple_of(32) && key.cout.is_multiple_of(16)
            {
                if fits_smem(32, 4, key, k_tile) {
                    return (32, 4, 48);
                }
                if fits_smem(16, 4, key, k_tile) {
                    return (16, 4, 48);
                }
            } else if key.cout >= 64 && !key.cout.is_multiple_of(64) && key.cout.is_multiple_of(32)
            {
                if fits_smem(32, 8, key, k_tile) {
                    return (32, 8, 32);
                }
                if fits_smem(16, 8, key, k_tile) {
                    return (16, 8, 32);
                }
            }
        } else if key.stride == 2 && key.cout <= 32 {
            let tn = if key.cout > 16 { 32 } else { 16 };
            if fits_smem(16, 8, key, k_tile) {
                return (16, 8, tn);
            }
        }
    }
    if grid_hint == 4 && key.stride == 1 {
        let tn = if key.cout >= 64 {
            if !key.cout.is_multiple_of(32) && key.cout.is_multiple_of(16) {
                48
            } else if !key.cout.is_multiple_of(64) && key.cout.is_multiple_of(32) {
                32
            } else {
                64
            }
        } else if key.cout == 48 {
            48
        } else if key.cout > 16 {
            32
        } else {
            16
        };
        if tn != 48 || key.cout == 48 {
            if fits_smem(16, 8, key, k_tile) {
                return (16, 8, tn);
            }
        } else if fits_smem(16, 4, key, k_tile) {
            return (16, 4, tn);
        }
        return if fits_smem(16, 4, key, k_tile) {
            (16, 4, tn)
        } else {
            (16, 4, tn.min(32))
        };
    }
    let candidates: &[(u32, u32, u32)] = if key.stride == 1 {
        if key.cout >= 64 {
            if !key.cout.is_multiple_of(32) && key.cout.is_multiple_of(16) {
                &[(32, 4, 48), (16, 4, 48)]
            } else if !key.cout.is_multiple_of(64) && key.cout.is_multiple_of(32) {
                &[(32, 4, 32), (16, 4, 32)]
            } else {
                &[(32, 4, 64), (16, 4, 64), (32, 4, 32), (16, 4, 32)]
            }
        } else if key.cout == 48 {
            &[(32, 4, 48), (16, 4, 48)]
        } else if key.cout > 16 {
            &[(32, 4, 32), (16, 4, 32)]
        } else {
            &[(32, 4, 16), (16, 4, 16)]
        }
    } else if key.cout >= 64 {
        if !key.cout.is_multiple_of(32) && key.cout.is_multiple_of(16) {
            &[(16, 4, 48)]
        } else if !key.cout.is_multiple_of(64) && key.cout.is_multiple_of(32) {
            &[(16, 4, 32)]
        } else {
            &[(16, 4, 64), (16, 4, 32)]
        }
    } else if key.cout == 48 {
        &[(16, 4, 48)]
    } else if key.cout > 16 {
        &[(16, 4, 32)]
    } else {
        &[(16, 4, 16)]
    };
    candidates
        .iter()
        .copied()
        .find(|&(tw, th, _tn)| fits_smem(tw, th, key, k_tile))
        .unwrap_or((16, 4, 16))
}

/// Dispatch workgroup counts `[gx, gy, gz]` for an output grid `ow x oh` with optional `small_grid`.
pub fn dispatch_groups(key: Key, k_tile: u32, ow: u32, oh: u32, grid_hint: u8) -> [u32; 3] {
    let (tile_w, tile_h, tile_n) = tile_shape(key, k_tile, grid_hint);
    [
        ow.div_ceil(tile_w),
        oh.div_ceil(tile_h),
        key.cout.div_ceil(tile_n),
    ]
}

/// Dispatch workgroup counts `[gx, gy, gz]` for the vertical 2-layer fused `(30x8)` kernel.
pub fn dispatch_groups_fused2(ow: u32, oh: u32) -> [u32; 3] {
    [ow.div_ceil(30), oh.div_ceil(8), 1]
}

// SPIR-V 1.6 constants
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
const GLSL_FMA: u32 = 50;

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
const OP_FNEGATE: u16 = 127;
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
const OP_IEQUAL: u16 = 170;
const OP_SGE: u16 = 175;
const OP_ULT: u16 = 176;
const OP_SLT: u16 = 177;
const OP_FORD_GT: u16 = 186;
const OP_SHR_U: u16 = 194;
const OP_SHR_S: u16 = 195;
const OP_SHL: u16 = 196;
const OP_BIT_OR: u16 = 197;
const OP_BIT_AND: u16 = 199;
const OP_BIT_FIELD_INSERT: u16 = 201;
const OP_CONTROL_BARRIER: u16 = 224;
const OP_PHI: u16 = 245;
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
/// `VK_KHR_cooperative_matrix` `16x16x{k_tile}` (`32` or `16`) subgroup MMA instructions.
/// When `prelu_neg1` is true, PReLU's negative scale `c0` is known to be `-1.0` everywhere,
/// replacing the `c0` weight load + multiply with exact IEEE-754 `OpFNegate`.
pub fn emit_conv(
    key: Key,
    k_tile: u32,
    prelu_neg1: bool,
    grid_hint: u8,
    pad_src_32: bool,
) -> Vec<u32> {
    assert!(eligible(key), "{key:?} is not eligible for coop_spv");
    assert!(k_tile == 32 || k_tile == 16, "unsupported k_tile={k_tile}");
    let (tile_w, tile_h, tile_n) = tile_shape(key, k_tile, grid_hint);
    let rows_per_sg = tile_h / 4;
    let m_tiles = tile_w / 16;
    let n_tiles = tile_n / 16;
    let b_wpc = k_tile / 4; // 8 (k_tile=32) or 4 (k_tile=16)
    let words_per_col = a_words_per_col(key.stride, k_tile);
    let b_tile_words = 16 * b_wpc; // 128 or 64
    let cq = key.cin.div_ceil(4);
    let src_cq = if pad_src_32 && k_tile == 32 && cq < 8 {
        8
    } else {
        cq
    };
    let oq = key.cout.div_ceil(4);
    let k_chunks = key.cin.div_ceil(k_tile);
    let n_tiles_total = key.cout.div_ceil(16);
    let pack2 = uses_pack2(key.cin, key.k, key.stride, k_tile);
    let taps = if pack2 {
        key.k * key.k.div_ceil(2)
    } else {
        key.k * key.k
    };
    let pad = key.k / 2;
    let in_h = (tile_h - 1) * key.stride + key.k;
    let in_w = (tile_w - 1) * key.stride + key.k;
    let wg_a_words = in_h * in_w * words_per_col;
    let wg_a_v4_len = wg_a_words.div_ceil(4);
    let double_buf =
        key.stride == 1 && k_chunks >= 2 && (2 * wg_a_words).max(WG_C_WORDS) * 4 <= 32768;
    let res_from_smem = matches!(key.epi, Epi::Res | Epi::ResL)
        && k_chunks == 1
        && key.stride == 1
        && key.cin == key.cout
        && (wg_a_words + WG_C_WORDS) * 4 <= 32768;
    let total_wg_a_words = if double_buf {
        2 * wg_a_words
    } else {
        wg_a_words
    };
    let wg_smem_v4_len = if res_from_smem {
        (wg_a_words + WG_C_WORDS).div_ceil(4)
    } else {
        total_wg_a_words.max(WG_C_WORDS).div_ceil(4)
    };

    // Vectorized source load width (LDG.E.128 when cq % 4 == 0, LDG.E.64 when cq % 2 == 0).
    let load_vec: u32 = if src_cq.is_multiple_of(4) && b_wpc.is_multiple_of(4) {
        4
    } else if src_cq.is_multiple_of(2) && b_wpc.is_multiple_of(2) {
        2
    } else {
        1
    };
    // A 24-channel pixel has three vec2 loads and one padded pair. Stage the whole pixel
    // at once so the spatial check and address calculation are shared by all three loads.
    let whole_24 = k_tile == 32 && src_cq == 6;
    let vecs_per_pix = if pack2 || whole_24 {
        1
    } else {
        b_wpc / load_vec
    };
    let src_vecs_per_pix = src_cq / load_vec;
    let total_load_vecs = in_h * in_w * vecs_per_pix;
    let needs_q_check = !pack2 && !whole_24 && src_cq < k_chunks * b_wpc;

    let uses_sa = matches!(key.epi, Epi::Attn | Epi::ResF | Epi::Shuffle2xAdd);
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

    let t_v2u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 2]);
    let t_v3u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 3]);
    let t_v4u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 4]);
    let t_v4i32 = b.tc(OP_TYPE_VECTOR, &[t_i32, 4]);
    let t_v4f32 = b.tc(OP_TYPE_VECTOR, &[t_f32, 4]);
    let t_v4bool = b.tc(OP_TYPE_VECTOR, &[t_bool, 4]);
    let t_fn = b.tc(OP_TYPE_FUNCTION, &[t_void]);

    // Constants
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
    let c_u128 = c_u(&mut b, 128);
    let c_u255 = c_u(&mut b, 0xff);
    let c_u_wg_c_sg_v4 = c_u(&mut b, WG_C_PER_SG / 4);
    let c_u5_stride_c = c_u(&mut b, WG_C_STRIDE / 4);
    let c_u_smem_v4_len = c_u(&mut b, wg_smem_v4_len);
    let c_u_wg_a_v4_len = c_u(&mut b, wg_a_v4_len);
    let c_u_load_vecs = c_u(&mut b, total_load_vecs);
    let c_u_vecs_per_pix = c_u(&mut b, vecs_per_pix);
    let c_u_src_vecs = c_u(&mut b, src_vecs_per_pix);
    let c_u_wpc_v4 = c_u(&mut b, words_per_col / 4);
    let c_u_b_wpc_v4 = c_u(&mut b, b_wpc / 4);
    let c_u_b_tile_v4 = c_u(&mut b, b_tile_words / 4);
    let c_u_taps = c_u(&mut b, taps);
    let c_u_sem = c_u(&mut b, 264); // AcquireRelease | WorkgroupMemory
    let c_u_stride_a_v4 = c_u(&mut b, (words_per_col * key.stride) / 4);
    let c_u_tile_w = c_u(&mut b, tile_w);
    let c_u_tile_h = c_u(&mut b, tile_h);
    let c_u_rows_per_sg = c_u(&mut b, rows_per_sg);
    let c_u_in_w = c_u(&mut b, in_w);
    let c_u_oq = c_u(&mut b, oq);
    let c_u_kc = c_u(&mut b, k_chunks);
    let c_u_nt_tot = c_u(&mut b, n_tiles_total);
    let c_u_nt_last = c_u(&mut b, n_tiles_total - 1);
    let c_u_n_tiles = c_u(&mut b, n_tiles);
    let c_u_stride = c_u(&mut b, key.stride);
    let c_i_pad = c_i(&mut b, pad as i32);
    let c_i0 = c_i(&mut b, 0);
    let c_u_ktile = c_u(&mut b, k_tile);

    let c_v2u0 = b.tc_ty(OP_CONSTANT_NULL, t_v2u32, &[]);
    let c_v4u0 = b.tc_ty(OP_CONSTANT_NULL, t_v4u32, &[]);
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

    // Cooperative matrix types (subgroup scope 3, 16x16x{k_tile})
    let t_mat_a = b.tc(
        OP_TYPE_COOP_MATRIX_KHR,
        &[t_i8, c_u3, c_u16, c_u_ktile, c_u0],
    );
    let t_mat_b = b.tc(
        OP_TYPE_COOP_MATRIX_KHR,
        &[t_i8, c_u3, c_u_ktile, c_u16, c_u1],
    );
    let t_mat_c = b.tc(OP_TYPE_COOP_MATRIX_KHR, &[t_i32, c_u3, c_u16, c_u16, c_u2]);
    let c_zero_c = b.tc_ty(OP_CONSTANT_NULL, t_mat_c, &[]);

    // Pointers & Interface Variables
    let p_in_v3u32 = b.tc(OP_TYPE_POINTER, &[SC_INPUT, t_v3u32]);
    let p_in_u32 = b.tc(OP_TYPE_POINTER, &[SC_INPUT, t_u32]);
    let v_wgid = b.tc_ty(OP_VARIABLE, p_in_v3u32, &[SC_INPUT]);
    let v_lid = b.tc_ty(OP_VARIABLE, p_in_u32, &[SC_INPUT]);
    b.decorate(v_wgid, DEC_BUILTIN, &[BI_WORKGROUP_ID]);
    b.decorate(v_lid, DEC_BUILTIN, &[BI_LOCAL_INVOCATION_INDEX]);

    // Single aliased workgroup array<vec4<u32>> covering both wg_a and wg_c
    let t_arr_wg_smem = b.tc(OP_TYPE_ARRAY, &[t_v4u32, c_u_smem_v4_len]);
    let p_arr_wg_smem = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_arr_wg_smem]);
    let p_wg_v4u32 = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_v4u32]);
    let p_wg_u32 = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_u32]);
    let v_wg_smem = b.tc_ty(OP_VARIABLE, p_arr_wg_smem, &[SC_WORKGROUP]);

    // StorageBuffer runtime arrays + structs + globals
    let t_rt_u32 = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_u32]);
    b.decorate(t_rt_u32, DEC_ARRAY_STRIDE, &[4]);
    let t_ssbo_u32_ro = b.tc(OP_TYPE_STRUCT, &[t_rt_u32]);
    b.decorate(t_ssbo_u32_ro, DEC_BLOCK, &[]);
    b.member_decorate(t_ssbo_u32_ro, 0, DEC_OFFSET, &[0]);
    b.member_decorate(t_ssbo_u32_ro, 0, DEC_NON_WRITABLE, &[]);
    let p_ssbo_u32_ro = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_ssbo_u32_ro]);
    let p_sb_u32 = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_u32]);

    // Binding 0 (`src`): typed by `load_vec` (vec4/vec2/u32) for coalesced wide loads
    let (src_elem_ty, src_ptr_ty, src_zero, v_src) = match load_vec {
        4 => {
            let rt = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_v4u32]);
            b.decorate(rt, DEC_ARRAY_STRIDE, &[16]);
            let st = b.tc(OP_TYPE_STRUCT, &[rt]);
            b.decorate(st, DEC_BLOCK, &[]);
            b.member_decorate(st, 0, DEC_OFFSET, &[0]);
            b.member_decorate(st, 0, DEC_NON_WRITABLE, &[]);
            let p_st = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, st]);
            let p_el = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_v4u32]);
            let v = b.tc_ty(OP_VARIABLE, p_st, &[SC_STORAGE_BUFFER]);
            (t_v4u32, p_el, c_v4u0, v)
        }
        2 => {
            let rt = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_v2u32]);
            b.decorate(rt, DEC_ARRAY_STRIDE, &[8]);
            let st = b.tc(OP_TYPE_STRUCT, &[rt]);
            b.decorate(st, DEC_BLOCK, &[]);
            b.member_decorate(st, 0, DEC_OFFSET, &[0]);
            b.member_decorate(st, 0, DEC_NON_WRITABLE, &[]);
            let p_st = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, st]);
            let p_el = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_v2u32]);
            let v = b.tc_ty(OP_VARIABLE, p_st, &[SC_STORAGE_BUFFER]);
            (t_v2u32, p_el, c_v2u0, v)
        }
        _ => {
            let v = b.tc_ty(OP_VARIABLE, p_ssbo_u32_ro, &[SC_STORAGE_BUFFER]);
            (t_u32, p_sb_u32, c_u0, v)
        }
    };
    b.decorate(v_src, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_src, DEC_BINDING, &[0]);

    let t_rt_v4u = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_v4u32]);
    b.decorate(t_rt_v4u, DEC_ARRAY_STRIDE, &[16]);
    let t_ssbo_v4u_ro = b.tc(OP_TYPE_STRUCT, &[t_rt_v4u]);
    b.decorate(t_ssbo_v4u_ro, DEC_BLOCK, &[]);
    b.member_decorate(t_ssbo_v4u_ro, 0, DEC_OFFSET, &[0]);
    b.member_decorate(t_ssbo_v4u_ro, 0, DEC_NON_WRITABLE, &[]);
    let p_ssbo_v4u_ro = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_ssbo_v4u_ro]);
    let p_sb_v4u32 = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_v4u32]);

    let v_wts = b.tc_ty(OP_VARIABLE, p_ssbo_v4u_ro, &[SC_STORAGE_BUFFER]);
    b.decorate(v_wts, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_wts, DEC_BINDING, &[5]);

    let mut interfaces = vec![v_wgid, v_lid, v_wg_smem, v_src, v_wts];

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

    // PushConstant struct: 13 words matching variant.rs P + coop fields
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

    let main_id = b.id();
    b.entry_point(EXEC_MODEL_GLCOMPUTE, main_id, "main", &interfaces);
    b.exec_mode(main_id, EXEC_MODE_LOCAL_SIZE, &[128, 1, 1]);

    b.fn_void(OP_FUNCTION, &[t_void, main_id, 0, t_fn]);
    let entry_lbl = b.id();
    b.label(entry_lbl);

    // Function OpVariables MUST appear first in entry block
    let mut acc_vars = [[[0u32; 4]; 2]; 2];
    for ry in acc_vars.iter_mut().take(rows_per_sg as usize) {
        for row in ry.iter_mut().take(m_tiles as usize) {
            for slot in row.iter_mut().take(n_tiles as usize) {
                *slot = b.fn_inst(OP_VARIABLE, p_fn_matc, &[SC_FUNCTION]);
            }
        }
    }
    let v_kc = if k_chunks > 1 {
        b.fn_inst(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION])
    } else {
        0
    };
    let v_idx = b.fn_inst(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);

    for ry in acc_vars.iter().take(rows_per_sg as usize) {
        for row in ry.iter().take(m_tiles as usize) {
            for &acc in row.iter().take(n_tiles as usize) {
                b.fn_void(OP_STORE, &[acc, c_zero_c]);
            }
        }
    }

    // Invariants from BuiltIn + PushConstant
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
    let sg_row_base = if rows_per_sg == 1 {
        sg
    } else {
        b.fn_inst(OP_IMUL, t_u32, &[sg, c_u_rows_per_sg])
    };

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
    let p_c0 =
        if (key.epi == Epi::Prelu && !prelu_neg1) || needs_lrelu || key.epi == Epi::Shuffle2xAdd {
            pc_load_u32(&mut b, c_u6)
        } else {
            0
        };
    let p_c0s = if key.epi == Epi::Prelu || key.epi == Epi::Shuffle2xAdd {
        pc_load_u32(&mut b, c_u7)
    } else {
        0
    };
    let p_c1 = if key.epi == Epi::Prelu || key.epi == Epi::Shuffle2xAdd {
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

    // Helper emitting one K-chunk iteration: cooperative wg_a + wg_b loads, barrier, and MMA updates.
    let emit_k_chunk = |b: &mut SpvBuilder, kc_cur: u32| {
        let buf_v4_base = if double_buf {
            let parity = b.fn_inst(OP_BIT_AND, t_u32, &[kc_cur, c_u1]);
            b.fn_inst(OP_IMUL, t_u32, &[parity, c_u_wg_a_v4_len])
        } else {
            0
        };
        let q_vec_base = if k_chunks == 1 || vecs_per_pix == 1 {
            kc_cur
        } else {
            b.fn_inst(OP_IMUL, t_u32, &[kc_cur, c_u_vecs_per_pix])
        };

        // Cooperative load of wg_a (vectorized LDG.E.128 / LDG.E.64 / scalar u32)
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
        let idx_cond = b.fn_inst(OP_ULT, t_bool, &[idx_cur, c_u_load_vecs]);
        b.fn_void(OP_BRANCH_CONDITIONAL, &[idx_cond, ld_body, ld_end]);

        b.label(ld_body);
        let (pix, v_i) = if vecs_per_pix == 1 {
            (idx_cur, c_u0)
        } else {
            (
                b.fn_inst(OP_UDIV, t_u32, &[idx_cur, c_u_vecs_per_pix]),
                b.fn_inst(OP_UMOD, t_u32, &[idx_cur, c_u_vecs_per_pix]),
            )
        };
        let ly = b.fn_inst(OP_UDIV, t_u32, &[pix, c_u_in_w]);
        let lx = b.fn_inst(OP_UMOD, t_u32, &[pix, c_u_in_w]);
        let lx_i = b.fn_inst(OP_BITCAST, t_i32, &[lx]);
        let ly_i = b.fn_inst(OP_BITCAST, t_i32, &[ly]);
        let gx = b.fn_inst(OP_IADD, t_i32, &[gx0, lx_i]);
        let gy = b.fn_inst(OP_IADD, t_i32, &[gy0, ly_i]);
        let q_global = if vecs_per_pix == 1 {
            q_vec_base
        } else {
            b.fn_inst(OP_IADD, t_u32, &[q_vec_base, v_i])
        };

        let ok_x0 = b.fn_inst(OP_SGE, t_bool, &[gx, c_i0]);
        let ok_x1 = b.fn_inst(OP_SLT, t_bool, &[gx, p_w_i]);
        let ok_y0 = b.fn_inst(OP_SGE, t_bool, &[gy, c_i0]);
        let ok_y1 = b.fn_inst(OP_SLT, t_bool, &[gy, p_h_i]);
        let ok_x = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_x0, ok_x1]);
        let ok_y = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_y0, ok_y1]);
        let ok_xy = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_x, ok_y]);
        let in_bounds = if needs_q_check {
            let ok_q = b.fn_inst(OP_ULT, t_bool, &[q_global, c_u_src_vecs]);
            b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_xy, ok_q])
        } else {
            ok_xy
        };

        b.fn_void(OP_SELECTION_MERGE, &[ld_merge, 0]);
        b.fn_void(OP_BRANCH_CONDITIONAL, &[in_bounds, ld_then, ld_merge]);

        b.label(ld_then);
        let gx_u = b.fn_inst(OP_BITCAST, t_u32, &[gx]);
        let gy_u = b.fn_inst(OP_BITCAST, t_u32, &[gy]);
        let row_off = b.fn_inst(OP_IMUL, t_u32, &[gy_u, p_w]);
        let pix_g = b.fn_inst(OP_IADD, t_u32, &[row_off, gx_u]);
        let q_off = b.fn_inst(OP_IMUL, t_u32, &[pix_g, c_u_src_vecs]);
        let src_idx = b.fn_inst(OP_IADD, t_u32, &[q_off, q_global]);
        let mut source = [0; 3];
        let vectors = if whole_24 { 3 } else { 1 };
        for (vector, loaded) in source[..vectors].iter_mut().enumerate() {
            let at = if vector == 0 {
                src_idx
            } else {
                let offset = c_u(b, vector as u32);
                b.fn_inst(OP_IADD, t_u32, &[src_idx, offset])
            };
            let src_ptr = b.fn_inst(OP_ACCESS_CHAIN, src_ptr_ty, &[v_src, c_u0, at]);
            *loaded = b.fn_inst(
                OP_LOAD,
                src_elem_ty,
                &[src_ptr, MEM_ACCESS_NON_PRIVATE_POINTER],
            );
        }
        b.fn_void(OP_BRANCH, &[ld_merge]);

        b.label(ld_merge);
        for value in &mut source[..vectors] {
            let val_phi = b.id();
            push_inst(
                &mut b.funcs,
                OP_PHI,
                &[src_elem_ty, val_phi, *value, ld_then, src_zero, ld_body],
            );
            *value = val_phi;
        }
        let val_phi = source[0];
        let a_wpc_v4 = words_per_col / 4;
        let pix_v4 = if a_wpc_v4 == 1 {
            pix
        } else {
            let c_av4 = c_u(b, a_wpc_v4);
            b.fn_inst(OP_IMUL, t_u32, &[pix, c_av4])
        };
        let pix_v4 = if double_buf {
            b.fn_inst(OP_IADD, t_u32, &[pix_v4, buf_v4_base])
        } else {
            pix_v4
        };
        if whole_24 {
            let wg_a_v4 = pix_v4;
            let s0_0 = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[source[0], 0]);
            let s0_1 = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[source[0], 1]);
            let s1_0 = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[source[1], 0]);
            let s1_1 = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[source[1], 1]);
            let s2_0 = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[source[2], 0]);
            let s2_1 = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[source[2], 1]);
            let v0 = b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4u32, &[s0_0, s0_1, s1_0, s1_1]);
            let v1 = b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4u32, &[s2_0, s2_1, c_u0, c_u0]);
            let ptr0 = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, wg_a_v4]);
            b.fn_void(OP_STORE, &[ptr0, v0, MEM_ACCESS_NON_PRIVATE_POINTER]);
            let wg_a_v4_1 = b.fn_inst(OP_IADD, t_u32, &[wg_a_v4, c_u1]);
            let ptr1 = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, wg_a_v4_1]);
            b.fn_void(OP_STORE, &[ptr1, v1, MEM_ACCESS_NON_PRIVATE_POINTER]);
        } else if load_vec == 4 {
            let wg_a_v4 = if vecs_per_pix == 1 {
                pix_v4
            } else {
                b.fn_inst(OP_IADD, t_u32, &[pix_v4, v_i])
            };
            let wg_a_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, wg_a_v4]);
            b.fn_void(
                OP_STORE,
                &[wg_a_ptr, val_phi, MEM_ACCESS_NON_PRIVATE_POINTER],
            );
            if pack2 {
                let ok_prev = b.fn_inst(OP_ULT, t_bool, &[c_u0, lx]);
                let p_then = b.id();
                let p_merge = b.id();
                b.fn_void(OP_SELECTION_MERGE, &[p_merge, 0]);
                b.fn_void(OP_BRANCH_CONDITIONAL, &[ok_prev, p_then, p_merge]);
                b.label(p_then);
                let c_sub_v4 = c_u(b, a_wpc_v4 - 1);
                let dst_v4 = b.fn_inst(OP_ISUB, t_u32, &[wg_a_v4, c_sub_v4]);
                let wg_a_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, dst_v4]);
                b.fn_void(
                    OP_STORE,
                    &[wg_a_ptr, val_phi, MEM_ACCESS_NON_PRIVATE_POINTER],
                );
                b.fn_void(OP_BRANCH, &[p_merge]);
                b.label(p_merge);

                let c_in_w_m1 = c_u(b, in_w - 1);
                let not_last = b.fn_inst(OP_ULT, t_bool, &[lx, c_in_w_m1]);
                let z_then = b.id();
                let z_merge = b.id();
                b.fn_void(OP_SELECTION_MERGE, &[z_merge, 0]);
                b.fn_void(OP_BRANCH_CONDITIONAL, &[not_last, z_merge, z_then]);
                b.label(z_then);
                let dst_v4 = b.fn_inst(OP_IADD, t_u32, &[wg_a_v4, c_u1]);
                let wg_a_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, dst_v4]);
                b.fn_void(
                    OP_STORE,
                    &[wg_a_ptr, c_v4u0, MEM_ACCESS_NON_PRIVATE_POINTER],
                );
                b.fn_void(OP_BRANCH, &[z_merge]);
                b.label(z_merge);
            }
        } else {
            let c_aw = c_u(b, words_per_col);
            let pix_w = b.fn_inst(OP_IMUL, t_u32, &[pix, c_aw]);
            let pix_w = if double_buf {
                let buf_w_base = b.fn_inst(OP_SHL, t_u32, &[buf_v4_base, c_u2]);
                b.fn_inst(OP_IADD, t_u32, &[pix_w, buf_w_base])
            } else {
                pix_w
            };
            let wg_a_base = if vecs_per_pix == 1 {
                pix_w
            } else {
                let off_w = if load_vec == 1 {
                    v_i
                } else {
                    let c_lv = c_u(b, load_vec);
                    b.fn_inst(OP_IMUL, t_u32, &[v_i, c_lv])
                };
                b.fn_inst(OP_IADD, t_u32, &[pix_w, off_w])
            };
            if load_vec == 1 {
                let v4_i = b.fn_inst(OP_SHR_U, t_u32, &[wg_a_base, c_u2]);
                let comp_i = b.fn_inst(OP_BIT_AND, t_u32, &[wg_a_base, c_u3]);
                let wg_a_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_smem, v4_i, comp_i]);
                b.fn_void(
                    OP_STORE,
                    &[wg_a_ptr, val_phi, MEM_ACCESS_NON_PRIVATE_POINTER],
                );
            } else {
                for lane_i in 0..load_vec {
                    let comp = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[val_phi, lane_i]);
                    let dst_i = if lane_i == 0 {
                        wg_a_base
                    } else {
                        let c_li = c_u(b, lane_i);
                        b.fn_inst(OP_IADD, t_u32, &[wg_a_base, c_li])
                    };
                    let v4_i = b.fn_inst(OP_SHR_U, t_u32, &[dst_i, c_u2]);
                    let comp_i = b.fn_inst(OP_BIT_AND, t_u32, &[dst_i, c_u3]);
                    let wg_a_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_smem, v4_i, comp_i]);
                    b.fn_void(OP_STORE, &[wg_a_ptr, comp, MEM_ACCESS_NON_PRIVATE_POINTER]);
                }
            }
        }
        b.fn_void(OP_BRANCH, &[ld_cnt]);

        b.label(ld_cnt);
        let idx_next = b.fn_inst(OP_IADD, t_u32, &[idx_cur, c_u128]);
        b.fn_void(OP_STORE, &[v_idx, idx_next]);
        b.fn_void(OP_BRANCH, &[ld_hdr]);

        b.label(ld_end);

        // Single workgroup barrier covering wg_a loads before MMA
        b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);

        let mut nt_clamped_arr = [0u32; 4];
        #[allow(clippy::needless_range_loop)]
        for n in 0..n_tiles as usize {
            let raw_nt = if n == 0 {
                n_tile_base
            } else {
                let c_n = c_u(b, n as u32);
                b.fn_inst(OP_IADD, t_u32, &[n_tile_base, c_n])
            };
            nt_clamped_arr[n] =
                b.fn_inst(OP_EXT_INST, t_u32, &[glsl, GLSL_UMIN, raw_nt, c_u_nt_last]);
        }
        let kc_taps = if k_chunks > 1 {
            b.fn_inst(OP_IMUL, t_u32, &[kc_cur, c_u_taps])
        } else {
            0
        };

        let sg_stride_base = b.fn_inst(OP_IMUL, t_u32, &[sg_row_base, c_u_stride]);
        let mut b_tiles = [0u32; 4];
        let kx_pairs = if pack2 { key.k.div_ceil(2) } else { key.k };
        let kx_step = if pack2 { 2 } else { 1 };
        for ky in 0..key.k {
            for kp in 0..kx_pairs {
                let kx = kp * kx_step;
                let tap = ky * kx_pairs + kp;
                let kc_tap_base = if k_chunks == 1 {
                    c_u(b, tap)
                } else if tap == 0 {
                    kc_taps
                } else {
                    let c_tap = c_u(b, tap);
                    b.fn_inst(OP_IADD, t_u32, &[kc_taps, c_tap])
                };
                let tile_global = b.fn_inst(OP_IMUL, t_u32, &[kc_tap_base, c_u_nt_tot]);
                #[allow(clippy::needless_range_loop)]
                for n in 0..n_tiles as usize {
                    let tile_abs = b.fn_inst(OP_IADD, t_u32, &[tile_global, nt_clamped_arr[n]]);
                    let wt_v4_rel = b.fn_inst(OP_IMUL, t_u32, &[tile_abs, c_u_b_tile_v4]);
                    let w_off_v4 = b.fn_inst(OP_SHR_U, t_u32, &[p_w_off, c_u2]);
                    let wt_v4_idx = b.fn_inst(OP_IADD, t_u32, &[w_off_v4, wt_v4_rel]);
                    let p_b = b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4u32, &[v_wts, c_u0, wt_v4_idx]);
                    // Direct cooperative matrix B load from L1-cached storage weights
                    b_tiles[n] = b.fn_inst(
                        OP_COOP_MATRIX_LOAD_KHR,
                        t_mat_b,
                        &[p_b, c_u1, c_u_b_wpc_v4, MEM_ACCESS_NON_PRIVATE_POINTER],
                    );
                }
                for ry in 0..rows_per_sg {
                    let row_off_px = ry * key.stride + ky;
                    let ly_base = if row_off_px == 0 {
                        sg_stride_base
                    } else {
                        let c_rp = c_u(b, row_off_px);
                        b.fn_inst(OP_IADD, t_u32, &[sg_stride_base, c_rp])
                    };
                    let row_wg_off = b.fn_inst(OP_IMUL, t_u32, &[ly_base, c_u_in_w]);
                    #[allow(clippy::needless_range_loop)]
                    for m in 0..m_tiles as usize {
                        let x_loc = (m as u32) * 16 * key.stride + kx;
                        let a_pix = if x_loc == 0 {
                            row_wg_off
                        } else {
                            let c_xl = c_u(b, x_loc);
                            b.fn_inst(OP_IADD, t_u32, &[row_wg_off, c_xl])
                        };
                        let a_v4 = b.fn_inst(OP_IMUL, t_u32, &[a_pix, c_u_wpc_v4]);
                        let a_v4 = if double_buf {
                            b.fn_inst(OP_IADD, t_u32, &[a_v4, buf_v4_base])
                        } else {
                            a_v4
                        };
                        let p_a = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, a_v4]);
                        let mat_a = b.fn_inst(
                            OP_COOP_MATRIX_LOAD_KHR,
                            t_mat_a,
                            &[p_a, c_u0, c_u_stride_a_v4, MEM_ACCESS_NON_PRIVATE_POINTER],
                        );
                        #[allow(clippy::needless_range_loop)]
                        for n in 0..n_tiles as usize {
                            let cur = b.fn_inst(OP_LOAD, t_mat_c, &[acc_vars[ry as usize][m][n]]);
                            let nxt = b.fn_inst(
                                OP_COOP_MATRIX_MUL_ADD_KHR,
                                t_mat_c,
                                &[mat_a, b_tiles[n], cur, COOP_OPERANDS_ALL_SIGNED],
                            );
                            b.fn_void(OP_STORE, &[acc_vars[ry as usize][m][n], nxt]);
                        }
                    }
                }
            }
        }
    };

    if k_chunks == 1 {
        emit_k_chunk(&mut b, c_u0);
        if !res_from_smem {
            // Aliased wg_c overwrites wg_a; wait for all subgroups to finish reading wg_a before epilogue
            b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);
        }
    } else {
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
        emit_k_chunk(&mut b, kc_cur);
        if !double_buf {
            b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);
        }
        b.fn_void(OP_BRANCH, &[kc_cnt]);

        b.label(kc_cnt);
        let kc_next = b.fn_inst(OP_IADD, t_u32, &[kc_cur, c_u1]);
        b.fn_void(OP_STORE, &[v_kc, kc_next]);
        b.fn_void(OP_BRANCH, &[kc_hdr]);

        b.label(kc_end);
        if double_buf {
            b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);
        }
    }

    // Epilogue: store each (ry, m, n) tile to wg_c inside wg_smem, hoisted parameters per n-tile
    let wg_c_sg_base_v4 = b.fn_inst(OP_IMUL, t_u32, &[sg, c_u_wg_c_sg_v4]);
    let sg_c_base_v4 = if res_from_smem {
        b.fn_inst(OP_IADD, t_u32, &[wg_c_sg_base_v4, c_u_wg_a_v4_len])
    } else {
        wg_c_sg_base_v4
    };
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

    let wt_scalar_f32 = |b: &mut SpvBuilder, word_idx: u32| -> u32 {
        let vec_i = b.fn_inst(OP_SHR_U, t_u32, &[word_idx, c_u2]);
        let comp_i = b.fn_inst(OP_BIT_AND, t_u32, &[word_idx, c_u3]);
        let ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_wts, c_u0, vec_i, comp_i]);
        let bits = b.fn_inst(OP_LOAD, t_u32, &[ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
        b.fn_inst(OP_BITCAST, t_f32, &[bits])
    };
    let wt_vec4_f32 =
        |b: &mut SpvBuilder, base_word: u32, ch_off: u32, stride_w: Option<u32>| -> u32 {
            match stride_w {
                None => {
                    let wi = b.fn_inst(OP_IADD, t_u32, &[base_word, ch_off]);
                    let v4_i = b.fn_inst(OP_SHR_U, t_u32, &[wi, c_u2]);
                    let ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4u32, &[v_wts, c_u0, v4_i]);
                    let raw = b.fn_inst(OP_LOAD, t_v4u32, &[ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                    b.fn_inst(OP_BITCAST, t_v4f32, &[raw])
                }
                Some(s) => {
                    // Branchless selection for PReLU stride 0 (scalar broadcast) vs 1 (per-channel)
                    let is_scalar = b.fn_inst(OP_IEQUAL, t_bool, &[s, c_u0]);
                    let base_v4 = b.fn_inst(OP_SHR_U, t_u32, &[base_word, c_u2]);
                    let wi = b.fn_inst(OP_IADD, t_u32, &[base_word, ch_off]);
                    let ch_v4 = b.fn_inst(OP_SHR_U, t_u32, &[wi, c_u2]);
                    let v4_i = b.fn_inst(OP_SELECT, t_u32, &[is_scalar, base_v4, ch_v4]);
                    let ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4u32, &[v_wts, c_u0, v4_i]);
                    let raw = b.fn_inst(OP_LOAD, t_v4u32, &[ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                    let f = b.fn_inst(OP_BITCAST, t_v4f32, &[raw]);
                    let x = b.fn_inst(OP_COMPOSITE_EXTRACT, t_f32, &[f, 0]);
                    let f_sc = b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4f32, &[x, x, x, x]);
                    let v_is_sc = b.fn_inst(
                        OP_COMPOSITE_CONSTRUCT,
                        t_v4bool,
                        &[is_scalar, is_scalar, is_scalar, is_scalar],
                    );
                    b.fn_inst(OP_SELECT, t_v4f32, &[v_is_sc, f_sc, f])
                }
            }
        };

    let q_loc = b.fn_inst(OP_BIT_AND, t_u32, &[lane, c_u3]);
    let flat_row_0 = b.fn_inst(OP_SHR_U, t_u32, &[lane, c_u2]);
    let flat_row_1 = b.fn_inst(OP_IADD, t_u32, &[flat_row_0, c_u8]);
    let sub_lo = b.fn_inst(OP_BIT_AND, t_u32, &[lane, c_u1]);
    let sub_hi = b.fn_inst(OP_IADD, t_u32, &[sub_lo, c_u2]);
    let shuf_row = b.fn_inst(OP_SHR_U, t_u32, &[lane, c_u1]);

    let total_tiles = (n_tiles as usize) * (rows_per_sg as usize) * (m_tiles as usize);
    let mut tile_seq = 0usize;
    let n_tile_quads = b.fn_inst(OP_IMUL, t_u32, &[n_tile_base, c_u4]);

    #[allow(clippy::needless_range_loop)]
    for n in 0..n_tiles as usize {
        if key.epi == Epi::Shuffle2xAdd {
            // cout == 12, n_tiles == 1. Hoist (mult, bias, b1) for both sub0 = lane&1 and sub1 = sub0 + 2.
            let hoist_sub = |b: &mut SpvBuilder, sub: u32| -> ([u32; 3], [u32; 3], [u32; 3]) {
                let mut ms = [0u32; 3];
                let mut bs = [0u32; 3];
                let mut b1s = [0u32; 3];
                for c in 0..3u32 {
                    let ch = if c == 0 {
                        sub
                    } else {
                        let c_c4 = c_u(b, c * 4);
                        b.fn_inst(OP_IADD, t_u32, &[sub, c_c4])
                    };
                    let wm = b.fn_inst(OP_IADD, t_u32, &[p_m_off, ch]);
                    let wb = b.fn_inst(OP_IADD, t_u32, &[p_b_off, ch]);
                    let wb1 = b.fn_inst(OP_IADD, t_u32, &[p_c0s, ch]);
                    ms[c as usize] = wt_scalar_f32(b, wm);
                    bs[c as usize] = wt_scalar_f32(b, wb);
                    b1s[c as usize] = wt_scalar_f32(b, wb1);
                }
                (ms, bs, b1s)
            };
            let sub0 = hoist_sub(&mut b, sub_lo);
            let sub1 = hoist_sub(&mut b, sub_hi);
            let mut ci_ok_arr = [0u32; 4];
            for ci in 0..4u32 {
                let c_ci = c_u(&mut b, ci);
                ci_ok_arr[ci as usize] = b.fn_inst(OP_ULT, t_bool, &[c_ci, p_c1]);
            }
            let hoist_c1_weights = |b: &mut SpvBuilder, sub: u32| -> [[u32; 3]; 4] {
                let mut w_arr = [[c_f0; 3]; 4];
                for ci in 0..4u32 {
                    let ci_ok = ci_ok_arr[ci as usize];
                    let w1_base0 = if ci == 0 {
                        p_c0
                    } else {
                        let c_ci12 = c_u(b, ci * 12);
                        b.fn_inst(OP_IADD, t_u32, &[p_c0, c_ci12])
                    };
                    let w1_sub = b.fn_inst(OP_IADD, t_u32, &[w1_base0, sub]);
                    for c in 0..3u32 {
                        let wi = if c == 0 {
                            w1_sub
                        } else {
                            let c_c4 = c_u(b, c * 4);
                            b.fn_inst(OP_IADD, t_u32, &[w1_sub, c_c4])
                        };
                        let safe_wi = b.fn_inst(OP_SELECT, t_u32, &[ci_ok, wi, c_u0]);
                        w_arr[ci as usize][c as usize] = wt_scalar_f32(b, safe_wi);
                    }
                }
                w_arr
            };
            let c1w0 = hoist_c1_weights(&mut b, sub_lo);
            let c1w1 = hoist_c1_weights(&mut b, sub_hi);
            let out_w2 = b.fn_inst(OP_IMUL, t_u32, &[p_ow, c_u2]);

            for ry in 0..rows_per_sg {
                let sg_row = if ry == 0 {
                    sg_row_base
                } else {
                    let c_ry = c_u(&mut b, ry);
                    b.fn_inst(OP_IADD, t_u32, &[sg_row_base, c_ry])
                };
                let oy = b.fn_inst(OP_IADD, t_u32, &[oy_wg, sg_row]);
                let oy_lt_oh = b.fn_inst(OP_ULT, t_bool, &[oy, p_oh]);
                let oy_row_off = b.fn_inst(OP_IMUL, t_u32, &[oy, p_ow]);
                let oy2 = b.fn_inst(OP_IMUL, t_u32, &[oy, c_u2]);

                #[allow(clippy::needless_range_loop)]
                for m in 0..m_tiles as usize {
                    tile_seq += 1;
                    let mat = b.fn_inst(OP_LOAD, t_mat_c, &[acc_vars[ry as usize][m][n]]);
                    let p_c_store =
                        b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, sg_c_base_v4]);
                    b.fn_void(
                        OP_COOP_MATRIX_STORE_KHR,
                        &[
                            p_c_store,
                            mat,
                            c_u0,
                            c_u5_stride_c,
                            MEM_ACCESS_NON_PRIVATE_POINTER,
                        ],
                    );
                    b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);

                    let m_row_base = (m as u32) * 16;
                    let row_off_wg = if m_row_base == 0 {
                        shuf_row
                    } else {
                        let c_mr = c_u(&mut b, m_row_base);
                        b.fn_inst(OP_IADD, t_u32, &[shuf_row, c_mr])
                    };
                    let ox = b.fn_inst(OP_IADD, t_u32, &[ox_wg, row_off_wg]);
                    let ox_lt_ow = b.fn_inst(OP_ULT, t_bool, &[ox, p_ow]);
                    let valid = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ox_lt_ow, oy_lt_oh]);

                    let ep_then = b.id();
                    let ep_merge = b.id();
                    b.fn_void(OP_SELECTION_MERGE, &[ep_merge, 0]);
                    b.fn_void(OP_BRANCH_CONDITIONAL, &[valid, ep_then, ep_merge]);

                    b.label(ep_then);
                    let opix = b.fn_inst(OP_IADD, t_u32, &[oy_row_off, ox]);
                    let sa_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4f, &[v_sa.unwrap(), c_u0, opix]);
                    let in_px =
                        b.fn_inst(OP_LOAD, t_v4f32, &[sa_ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
                    let row_v4_c = b.fn_inst(OP_IMUL, t_u32, &[shuf_row, c_u5_stride_c]);
                    let c_row_v4 = b.fn_inst(OP_IADD, t_u32, &[sg_c_base_v4, row_v4_c]);
                    let ox2 = b.fn_inst(OP_IMUL, t_u32, &[ox, c_u2]);
                    let sx = sub_lo;
                    let out_x = b.fn_inst(OP_IADD, t_u32, &[ox2, sx]);
                    let ivs = [
                        b.fn_inst(OP_COMPOSITE_EXTRACT, t_f32, &[in_px, 0]),
                        b.fn_inst(OP_COMPOSITE_EXTRACT, t_f32, &[in_px, 1]),
                        b.fn_inst(OP_COMPOSITE_EXTRACT, t_f32, &[in_px, 2]),
                        b.fn_inst(OP_COMPOSITE_EXTRACT, t_f32, &[in_px, 3]),
                    ];

                    for (half, &(sub, (ms, bs, b1s), c1w)) in
                        [(sub_lo, sub0, c1w0), (sub_hi, sub1, c1w1)]
                            .iter()
                            .enumerate()
                    {
                        let mut res = [0u32; 3];
                        for c in 0..3u32 {
                            let vec_off = c_u(&mut b, c);
                            let v4_i = b.fn_inst(OP_IADD, t_u32, &[c_row_v4, vec_off]);
                            let pc = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_smem, v4_i, sub]);
                            let acc_u =
                                b.fn_inst(OP_LOAD, t_u32, &[pc, MEM_ACCESS_NON_PRIVATE_POINTER]);
                            let acc_i = b.fn_inst(OP_BITCAST, t_i32, &[acc_u]);
                            let acc_f = b.fn_inst(OP_CONVERT_S_TO_F, t_f32, &[acc_i]);
                            let scaled = b.fn_inst(OP_FMUL, t_f32, &[acc_f, ms[c as usize]]);
                            res[c as usize] = b.fn_inst(OP_FADD, t_f32, &[scaled, bs[c as usize]]);
                        }
                        // Compute conv1(in_px) in exact shuffle.wgsl order using hoisted weights
                        let mut cacc = [c_f0; 3];
                        for ci in 0..4usize {
                            let ci_ok = ci_ok_arr[ci];
                            for c in 0..3usize {
                                let next = b.fn_inst(
                                    OP_EXT_INST,
                                    t_f32,
                                    &[glsl, GLSL_FMA, c1w[ci][c], ivs[ci], cacc[c]],
                                );
                                cacc[c] = b.fn_inst(OP_SELECT, t_f32, &[ci_ok, next, cacc[c]]);
                            }
                        }
                        let mut out_elems = [0u32; 4];
                        out_elems[3] = c_f0;
                        for c in 0..3usize {
                            let cv = b.fn_inst(OP_FADD, t_f32, &[cacc[c], b1s[c]]);
                            out_elems[c] = b.fn_inst(OP_FADD, t_f32, &[res[c], cv]);
                        }
                        let out_vec = b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4f32, &out_elems);
                        let out_y = if half == 0 {
                            oy2
                        } else {
                            b.fn_inst(OP_IADD, t_u32, &[oy2, c_u1])
                        };
                        let out_row = b.fn_inst(OP_IMUL, t_u32, &[out_y, out_w2]);
                        let dst_idx = b.fn_inst(OP_IADD, t_u32, &[out_row, out_x]);
                        let d_ptr =
                            b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4f, &[v_dst.unwrap(), c_u0, dst_idx]);
                        b.fn_void(OP_STORE, &[d_ptr, out_vec, MEM_ACCESS_NON_PRIVATE_POINTER]);
                    }

                    b.fn_void(OP_BRANCH, &[ep_merge]);
                    b.label(ep_merge);

                    if tile_seq < total_tiles {
                        b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);
                    }
                }
            }
            continue;
        }

        // Standard epilogue: hoist (mult_v, bias_v, c0_v, c1_v) ONCE per (lane, n) outside (ry, m, half)
        let n_q_base = (n as u32) * 4;
        let n_plus_q = if n_q_base == 0 {
            q_loc
        } else {
            let c_nq = c_u(&mut b, n_q_base);
            b.fn_inst(OP_IADD, t_u32, &[q_loc, c_nq])
        };
        let o_quad = b.fn_inst(OP_IADD, t_u32, &[n_tile_quads, n_plus_q]);
        let oq_lt_oq = b.fn_inst(OP_ULT, t_bool, &[o_quad, c_u_oq]);

        let h_hdr = b.id();
        let h_then = b.id();
        let h_merge = b.id();
        b.fn_void(OP_BRANCH, &[h_hdr]);
        b.label(h_hdr);
        b.fn_void(OP_SELECTION_MERGE, &[h_merge, 0]);
        b.fn_void(OP_BRANCH_CONDITIONAL, &[oq_lt_oq, h_then, h_merge]);

        b.label(h_then);
        let o_ch = b.fn_inst(OP_IMUL, t_u32, &[o_quad, c_u4]);
        let mult_loaded = wt_vec4_f32(&mut b, p_m_off, o_ch, None);
        let bias_loaded = wt_vec4_f32(&mut b, p_b_off, o_ch, None);
        let c0_loaded = if key.epi == Epi::Prelu && !prelu_neg1 {
            wt_vec4_f32(&mut b, p_c0, o_ch, Some(p_c0s))
        } else {
            c_v4f0
        };
        let c1_loaded = if key.epi == Epi::Prelu {
            wt_vec4_f32(&mut b, p_c1, o_ch, Some(p_c1s))
        } else {
            c_v4f0
        };
        b.fn_void(OP_BRANCH, &[h_merge]);

        b.label(h_merge);
        let mult_v = b.id();
        let bias_v = b.id();
        push_inst(
            &mut b.funcs,
            OP_PHI,
            &[t_v4f32, mult_v, mult_loaded, h_then, c_v4f0, h_hdr],
        );
        push_inst(
            &mut b.funcs,
            OP_PHI,
            &[t_v4f32, bias_v, bias_loaded, h_then, c_v4f0, h_hdr],
        );
        let c0_v = if key.epi == Epi::Prelu && !prelu_neg1 {
            let id = b.id();
            push_inst(
                &mut b.funcs,
                OP_PHI,
                &[t_v4f32, id, c0_loaded, h_then, c_v4f0, h_hdr],
            );
            id
        } else {
            0
        };
        let c1_v = if key.epi == Epi::Prelu {
            let id = b.id();
            push_inst(
                &mut b.funcs,
                OP_PHI,
                &[t_v4f32, id, c1_loaded, h_then, c_v4f0, h_hdr],
            );
            id
        } else {
            0
        };

        for ry in 0..rows_per_sg {
            let sg_row = if ry == 0 {
                sg_row_base
            } else {
                let c_ry = c_u(&mut b, ry);
                b.fn_inst(OP_IADD, t_u32, &[sg_row_base, c_ry])
            };
            let oy = b.fn_inst(OP_IADD, t_u32, &[oy_wg, sg_row]);
            let oy_lt_oh = b.fn_inst(OP_ULT, t_bool, &[oy, p_oh]);
            let oy_row_off = b.fn_inst(OP_IMUL, t_u32, &[oy, p_ow]);
            let oy_and_oq = b.fn_inst(OP_LOGICAL_AND, t_bool, &[oy_lt_oh, oq_lt_oq]);
            let ly_res_row = if res_from_smem {
                let ly_res = if pad == 0 {
                    sg_row
                } else {
                    let c_pad = c_u(&mut b, pad);
                    b.fn_inst(OP_IADD, t_u32, &[sg_row, c_pad])
                };
                b.fn_inst(OP_IMUL, t_u32, &[ly_res, c_u_in_w])
            } else {
                0
            };

            #[allow(clippy::needless_range_loop)]
            for m in 0..m_tiles as usize {
                tile_seq += 1;
                let mat = b.fn_inst(OP_LOAD, t_mat_c, &[acc_vars[ry as usize][m][n]]);
                let p_c_store = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, sg_c_base_v4]);
                b.fn_void(
                    OP_COOP_MATRIX_STORE_KHR,
                    &[
                        p_c_store,
                        mat,
                        c_u0,
                        c_u5_stride_c,
                        MEM_ACCESS_NON_PRIVATE_POINTER,
                    ],
                );
                b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);

                for (half, row) in [flat_row_0, flat_row_1].into_iter().enumerate() {
                    let _ = half;
                    let m_row_base = (m as u32) * 16;
                    let row_off_wg = if m_row_base == 0 {
                        row
                    } else {
                        let c_mr = c_u(&mut b, m_row_base);
                        b.fn_inst(OP_IADD, t_u32, &[row, c_mr])
                    };
                    let ox = b.fn_inst(OP_IADD, t_u32, &[ox_wg, row_off_wg]);
                    let ox_lt_ow = b.fn_inst(OP_ULT, t_bool, &[ox, p_ow]);
                    let valid = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ox_lt_ow, oy_and_oq]);

                    let ep_then = b.id();
                    let ep_merge = b.id();
                    b.fn_void(OP_SELECTION_MERGE, &[ep_merge, 0]);
                    b.fn_void(OP_BRANCH_CONDITIONAL, &[valid, ep_then, ep_merge]);

                    b.label(ep_then);
                    let row5 = b.fn_inst(OP_IMUL, t_u32, &[row, c_u5_stride_c]);
                    let rc_v4 = b.fn_inst(OP_IADD, t_u32, &[row5, q_loc]);
                    let c_tile_v4 = b.fn_inst(OP_IADD, t_u32, &[sg_c_base_v4, rc_v4]);
                    let pc = b.fn_inst(OP_ACCESS_CHAIN, p_wg_v4u32, &[v_wg_smem, c_tile_v4]);
                    let acc_vu = b.fn_inst(OP_LOAD, t_v4u32, &[pc, MEM_ACCESS_NON_PRIVATE_POINTER]);
                    let acc_vi = b.fn_inst(OP_BITCAST, t_v4i32, &[acc_vu]);
                    let acc_vf = b.fn_inst(OP_CONVERT_S_TO_F, t_v4f32, &[acc_vi]);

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
                            let yc0 = if prelu_neg1 {
                                b.fn_inst(OP_FNEGATE, t_v4f32, &[y])
                            } else {
                                b.fn_inst(OP_FMUL, t_v4f32, &[y, c0_v])
                            };
                            let neg =
                                b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, yc0, c_v4_0]);
                            let pos =
                                b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, y, c_v4_0]);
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
                            let sa_v = b.fn_inst(
                                OP_LOAD,
                                t_v4f32,
                                &[sa_ptr, MEM_ACCESS_NON_PRIVATE_POINTER],
                            );
                            let sb_v = b.fn_inst(
                                OP_LOAD,
                                t_v4f32,
                                &[sb_ptr, MEM_ACCESS_NON_PRIVATE_POINTER],
                            );
                            let sum_ab = b.fn_inst(OP_FADD, t_v4f32, &[sa_v, sb_v]);
                            let th = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_TANH, y]);
                            y = b.fn_inst(OP_FMUL, t_v4f32, &[sum_ab, th]);
                        }
                        Epi::Res | Epi::ResL => {
                            let h_u = if res_from_smem {
                                let lx_res = if pad == 0 {
                                    row_off_wg
                                } else {
                                    let c_pad = c_u(&mut b, pad);
                                    b.fn_inst(OP_IADD, t_u32, &[row_off_wg, c_pad])
                                };
                                let a_pix = b.fn_inst(OP_IADD, t_u32, &[ly_res_row, lx_res]);
                                let c_aw = c_u(&mut b, words_per_col);
                                let a_w = b.fn_inst(OP_IMUL, t_u32, &[a_pix, c_aw]);
                                let a_word = b.fn_inst(OP_IADD, t_u32, &[a_w, o_quad]);
                                let v4_i = b.fn_inst(OP_SHR_U, t_u32, &[a_word, c_u2]);
                                let comp_i = b.fn_inst(OP_BIT_AND, t_u32, &[a_word, c_u3]);
                                let h_ptr = b.fn_inst(
                                    OP_ACCESS_CHAIN,
                                    p_wg_u32,
                                    &[v_wg_smem, v4_i, comp_i],
                                );
                                b.fn_inst(OP_LOAD, t_u32, &[h_ptr, MEM_ACCESS_NON_PRIVATE_POINTER])
                            } else {
                                let h_ptr = if load_vec == 1 {
                                    b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_src, c_u0, o_idx])
                                } else {
                                    let shift = if load_vec == 4 { c_u2 } else { c_u1 };
                                    let mask = if load_vec == 4 { c_u3 } else { c_u1 };
                                    let v_idx = b.fn_inst(OP_SHR_U, t_u32, &[o_idx, shift]);
                                    let v_lane = b.fn_inst(OP_BIT_AND, t_u32, &[o_idx, mask]);
                                    b.fn_inst(
                                        OP_ACCESS_CHAIN,
                                        p_sb_u32,
                                        &[v_src, c_u0, v_idx, v_lane],
                                    )
                                };
                                b.fn_inst(OP_LOAD, t_u32, &[h_ptr, MEM_ACCESS_NON_PRIVATE_POINTER])
                            };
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
                            let h_v = b.fn_inst(
                                OP_LOAD,
                                t_v4f32,
                                &[sa_ptr, MEM_ACCESS_NON_PRIVATE_POINTER],
                            );
                            let z = b.fn_inst(OP_FADD, t_v4f32, &[y, h_v]);
                            y = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, z, c_v4_0]);
                        }
                        Epi::Add | Epi::AddY | Epi::Shuffle2xAdd => unreachable!(),
                    }

                    if let Some(dst_v) = v_dst {
                        let d_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_v4f, &[dst_v, c_u0, o_idx]);
                        b.fn_void(OP_STORE, &[d_ptr, y, MEM_ACCESS_NON_PRIVATE_POINTER]);
                    }
                    if let Some(pdst_v) = v_pdst {
                        let q_div = b.fn_inst(OP_FDIV, t_v4f32, &[y, out_scale_v4]);
                        let q_rnd =
                            b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_ROUND_EVEN, q_div]);
                        let q_clmp = b.fn_inst(
                            OP_EXT_INST,
                            t_v4f32,
                            &[glsl, GLSL_FCLAMP, q_rnd, c_v4f_n127, c_v4f_p127],
                        );
                        let q_i = b.fn_inst(OP_CONVERT_F_TO_S, t_v4i32, &[q_clmp]);
                        let q_u = b.fn_inst(OP_BITCAST, t_v4u32, &[q_i]);
                        let mut packed = {
                            let e0 = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[q_u, 0]);
                            b.fn_inst(OP_BIT_AND, t_u32, &[e0, c_u255])
                        };
                        for (lane_i, c_off) in [(1u32, c_u8), (2u32, c_u16), (3u32, c_u24)] {
                            let e = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[q_u, lane_i]);
                            packed =
                                b.fn_inst(OP_BIT_FIELD_INSERT, t_u32, &[packed, e, c_off, c_u8]);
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
    }

    b.fn_void(OP_RETURN, &[]);
    b.fn_void(OP_FUNCTION_END, &[]);
    b.finish()
}

/// Emits a validated SPIR-V 1.6 compute module fusing two sequential `ch -> ch` `3x3 s=1 p=1`
/// PReLU packed-INT8 convolutions (`ch ∈ {24, 32}`) with the intermediate (`34 x 10 x 8`) kept
/// strictly inside workgroup shared memory (`wg_mid`) and zero-padded at image edges and cols
/// `32..33` / unused quads.
pub fn emit_conv2_fused(ch: u32, k_tile: u32, neg1_a: bool, neg1_b: bool) -> Vec<u32> {
    assert!(ch == 24 || ch == 32, "unsupported fused2 channels={ch}");
    assert!(k_tile == 32 || k_tile == 16, "unsupported k_tile={k_tile}");
    let cq = ch / 4; // 6 or 8
    let k_chunks = ch.div_ceil(k_tile); // 1 for k_tile=32; 2 for k_tile=16
    let words_per_col = k_tile / 4; // 8 or 4
    let b_tile_words = 16 * words_per_col; // 128 or 64
    let n_tiles = 2u32;
    let in_w = 34u32;
    let in_h = 12u32;
    let wg_a_words = in_w * in_h * words_per_col;
    let mid_w = 34u32;
    let mid_h = 10u32;
    let mid_wpc = 8u32; // padded to 32 bytes/pixel for m=1..2 L2 coop loads
    let wg_mid_words = mid_w * mid_h * mid_wpc; // 2720 words

    let load_vec: u32 = if ch == 32 { 4 } else { 2 };
    let vecs_per_pix = words_per_col / load_vec;
    let src_vecs_per_pix = cq / load_vec;
    let total_load_vecs = in_w * in_h * vecs_per_pix;
    let needs_q_check = cq < k_chunks * words_per_col;

    let mut b = SpvBuilder::new();
    b.cap(CAP_SHADER);
    b.cap(CAP_INT8);
    b.cap(CAP_VULKAN_MEMORY_MODEL);
    b.cap(CAP_COOP_MATRIX_KHR);
    b.ext("SPV_KHR_cooperative_matrix");
    b.ext("SPV_KHR_vulkan_memory_model");
    let glsl = b.ext_inst_import("GLSL.std.450");
    b.memory_model(ADDR_LOGICAL, MEM_VULKAN);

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

    let t_v2u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 2]);
    let t_v3u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 3]);
    let t_v4u32 = b.tc(OP_TYPE_VECTOR, &[t_u32, 4]);
    let t_v4i32 = b.tc(OP_TYPE_VECTOR, &[t_i32, 4]);
    let t_v4f32 = b.tc(OP_TYPE_VECTOR, &[t_f32, 4]);
    let t_fn = b.tc(OP_TYPE_FUNCTION, &[t_void]);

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
    let c_u13 = c_u(&mut b, 13);
    let c_u14 = c_u(&mut b, 14);
    let c_u15 = c_u(&mut b, 15);
    let c_u16 = c_u(&mut b, 16);
    let c_u17 = c_u(&mut b, 17);
    let c_u18 = c_u(&mut b, 18);
    let c_u19 = c_u(&mut b, 19);
    let c_u20 = c_u(&mut b, WG_C_STRIDE);
    let c_u24 = c_u(&mut b, 24);
    let c_u30 = c_u(&mut b, 30);
    let c_u31 = c_u(&mut b, 31);
    let c_u32 = c_u(&mut b, 32);
    let c_u128 = c_u(&mut b, 128);
    let c_u160 = c_u(&mut b, 160);
    let c_u255 = c_u(&mut b, 0xff);
    let c_u_wg_c_sg = c_u(&mut b, WG_C_PER_SG);
    let c_u_wg_a_len = c_u(&mut b, wg_a_words);
    let c_u_wg_mid_len = c_u(&mut b, wg_mid_words);
    let c_u_wg_c_len = c_u(&mut b, WG_C_WORDS);
    let c_u_load_vecs = c_u(&mut b, total_load_vecs);
    let c_u_vecs_per_pix = c_u(&mut b, vecs_per_pix);
    let c_u_src_vecs = c_u(&mut b, src_vecs_per_pix);
    let c_u_wpc = c_u(&mut b, words_per_col);
    let c_u_b_tile_w = c_u(&mut b, b_tile_words);
    let c_u_taps = c_u(&mut b, 9);
    let c_u_sem = c_u(&mut b, 264);
    let c_u_in_w = c_u(&mut b, in_w);
    let c_u_mid_w = c_u(&mut b, mid_w);
    let c_u_cq = c_u(&mut b, cq);
    let c_u_kc = c_u(&mut b, k_chunks);
    let c_u_nt_tot = c_u(&mut b, n_tiles);
    let c_u_ktile = c_u(&mut b, k_tile);
    let c_i0 = c_i(&mut b, 0);
    let c_i1 = c_i(&mut b, 1);
    let c_i2 = c_i(&mut b, 2);

    let c_v2u0 = b.tc_ty(OP_CONSTANT_NULL, t_v2u32, &[]);
    let c_v4u0 = b.tc_ty(OP_CONSTANT_NULL, t_v4u32, &[]);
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

    let t_mat_a = b.tc(
        OP_TYPE_COOP_MATRIX_KHR,
        &[t_i8, c_u3, c_u16, c_u_ktile, c_u0],
    );
    let t_mat_b = b.tc(
        OP_TYPE_COOP_MATRIX_KHR,
        &[t_i8, c_u3, c_u_ktile, c_u16, c_u1],
    );
    let t_mat_c = b.tc(OP_TYPE_COOP_MATRIX_KHR, &[t_i32, c_u3, c_u16, c_u16, c_u2]);
    let c_zero_c = b.tc_ty(OP_CONSTANT_NULL, t_mat_c, &[]);

    let p_in_v3u32 = b.tc(OP_TYPE_POINTER, &[SC_INPUT, t_v3u32]);
    let p_in_u32 = b.tc(OP_TYPE_POINTER, &[SC_INPUT, t_u32]);
    let v_wgid = b.tc_ty(OP_VARIABLE, p_in_v3u32, &[SC_INPUT]);
    let v_lid = b.tc_ty(OP_VARIABLE, p_in_u32, &[SC_INPUT]);
    b.decorate(v_wgid, DEC_BUILTIN, &[BI_WORKGROUP_ID]);
    b.decorate(v_lid, DEC_BUILTIN, &[BI_LOCAL_INVOCATION_INDEX]);

    let t_arr_wg_a = b.tc(OP_TYPE_ARRAY, &[t_u32, c_u_wg_a_len]);
    let t_arr_wg_mid = b.tc(OP_TYPE_ARRAY, &[t_u32, c_u_wg_mid_len]);
    let t_arr_wg_c = b.tc(OP_TYPE_ARRAY, &[t_i32, c_u_wg_c_len]);
    let p_arr_wg_a = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_arr_wg_a]);
    let p_arr_wg_mid = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_arr_wg_mid]);
    let p_arr_wg_c = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_arr_wg_c]);
    let p_wg_u32 = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_u32]);
    let p_wg_i32 = b.tc(OP_TYPE_POINTER, &[SC_WORKGROUP, t_i32]);
    let v_wg_a = b.tc_ty(OP_VARIABLE, p_arr_wg_a, &[SC_WORKGROUP]);
    let v_wg_mid = b.tc_ty(OP_VARIABLE, p_arr_wg_mid, &[SC_WORKGROUP]);
    let v_wg_c = b.tc_ty(OP_VARIABLE, p_arr_wg_c, &[SC_WORKGROUP]);

    let t_rt_u32 = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_u32]);
    b.decorate(t_rt_u32, DEC_ARRAY_STRIDE, &[4]);
    let t_ssbo_u32_ro = b.tc(OP_TYPE_STRUCT, &[t_rt_u32]);
    b.decorate(t_ssbo_u32_ro, DEC_BLOCK, &[]);
    b.member_decorate(t_ssbo_u32_ro, 0, DEC_OFFSET, &[0]);
    b.member_decorate(t_ssbo_u32_ro, 0, DEC_NON_WRITABLE, &[]);
    let p_ssbo_u32_ro = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_ssbo_u32_ro]);
    let t_ssbo_u32_rw = b.tc(OP_TYPE_STRUCT, &[t_rt_u32]);
    b.decorate(t_ssbo_u32_rw, DEC_BLOCK, &[]);
    b.member_decorate(t_ssbo_u32_rw, 0, DEC_OFFSET, &[0]);
    let p_ssbo_u32_rw = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_ssbo_u32_rw]);
    let p_sb_u32 = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_u32]);

    let (src_elem_ty, src_ptr_ty, src_zero, v_src) = match load_vec {
        4 => {
            let rt = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_v4u32]);
            b.decorate(rt, DEC_ARRAY_STRIDE, &[16]);
            let st = b.tc(OP_TYPE_STRUCT, &[rt]);
            b.decorate(st, DEC_BLOCK, &[]);
            b.member_decorate(st, 0, DEC_OFFSET, &[0]);
            b.member_decorate(st, 0, DEC_NON_WRITABLE, &[]);
            let p_st = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, st]);
            let p_el = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_v4u32]);
            let v = b.tc_ty(OP_VARIABLE, p_st, &[SC_STORAGE_BUFFER]);
            (t_v4u32, p_el, c_v4u0, v)
        }
        _ => {
            let rt = b.tc(OP_TYPE_RUNTIME_ARRAY, &[t_v2u32]);
            b.decorate(rt, DEC_ARRAY_STRIDE, &[8]);
            let st = b.tc(OP_TYPE_STRUCT, &[rt]);
            b.decorate(st, DEC_BLOCK, &[]);
            b.member_decorate(st, 0, DEC_OFFSET, &[0]);
            b.member_decorate(st, 0, DEC_NON_WRITABLE, &[]);
            let p_st = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, st]);
            let p_el = b.tc(OP_TYPE_POINTER, &[SC_STORAGE_BUFFER, t_v2u32]);
            let v = b.tc_ty(OP_VARIABLE, p_st, &[SC_STORAGE_BUFFER]);
            (t_v2u32, p_el, c_v2u0, v)
        }
    };
    b.decorate(v_src, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_src, DEC_BINDING, &[0]);

    let v_pdst = b.tc_ty(OP_VARIABLE, p_ssbo_u32_rw, &[SC_STORAGE_BUFFER]);
    b.decorate(v_pdst, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_pdst, DEC_BINDING, &[1]);

    let v_wts = b.tc_ty(OP_VARIABLE, p_ssbo_u32_ro, &[SC_STORAGE_BUFFER]);
    b.decorate(v_wts, DEC_DESCRIPTOR_SET, &[0]);
    b.decorate(v_wts, DEC_BINDING, &[5]);

    let t_pc = b.tc(
        OP_TYPE_STRUCT,
        &[
            t_u32, t_u32, t_u32, t_u32, t_u32, t_f32, t_u32, t_u32, t_u32, t_u32, t_u32, t_u32,
            t_u32, t_u32, t_u32, t_f32, t_u32, t_u32, t_u32, t_u32,
        ],
    );
    b.decorate(t_pc, DEC_BLOCK, &[]);
    for m in 0..20u32 {
        b.member_decorate(t_pc, m, DEC_OFFSET, &[m * 4]);
    }
    let p_pc_struct = b.tc(OP_TYPE_POINTER, &[SC_PUSH_CONSTANT, t_pc]);
    let p_pc_u32 = b.tc(OP_TYPE_POINTER, &[SC_PUSH_CONSTANT, t_u32]);
    let p_pc_f32 = b.tc(OP_TYPE_POINTER, &[SC_PUSH_CONSTANT, t_f32]);
    let v_pc = b.tc_ty(OP_VARIABLE, p_pc_struct, &[SC_PUSH_CONSTANT]);

    let interfaces = [
        v_wgid, v_lid, v_wg_a, v_wg_mid, v_wg_c, v_src, v_wts, v_pdst, v_pc,
    ];

    let p_fn_matc = b.tc(OP_TYPE_POINTER, &[SC_FUNCTION, t_mat_c]);
    let p_fn_u32 = b.tc(OP_TYPE_POINTER, &[SC_FUNCTION, t_u32]);

    let main_id = b.id();
    b.entry_point(EXEC_MODEL_GLCOMPUTE, main_id, "main", &interfaces);
    b.exec_mode(main_id, EXEC_MODE_LOCAL_SIZE, &[128, 1, 1]);

    b.fn_void(OP_FUNCTION, &[t_void, main_id, 0, t_fn]);
    let entry_lbl = b.id();
    b.label(entry_lbl);

    let mut acc1_b0 = [[[0u32; 2]; 2]; 2];
    for ry in &mut acc1_b0 {
        for row in ry {
            for slot in row {
                *slot = b.fn_inst(OP_VARIABLE, p_fn_matc, &[SC_FUNCTION]);
            }
        }
    }
    let mut acc1_b1 = [[0u32; 2]; 2];
    for row in &mut acc1_b1 {
        for slot in row {
            *slot = b.fn_inst(OP_VARIABLE, p_fn_matc, &[SC_FUNCTION]);
        }
    }
    let mut acc2 = [[[0u32; 2]; 2]; 2];
    for ry in &mut acc2 {
        for row in ry {
            for slot in row {
                *slot = b.fn_inst(OP_VARIABLE, p_fn_matc, &[SC_FUNCTION]);
            }
        }
    }
    let v_kc = if k_chunks > 1 {
        b.fn_inst(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION])
    } else {
        0
    };
    let v_idx = b.fn_inst(OP_VARIABLE, p_fn_u32, &[SC_FUNCTION]);

    for &acc in acc1_b0
        .iter()
        .flatten()
        .flatten()
        .chain(acc1_b1.iter().flatten())
        .chain(acc2.iter().flatten().flatten())
    {
        b.fn_void(OP_STORE, &[acc, c_zero_c]);
    }

    let wgid = b.fn_inst(OP_LOAD, t_v3u32, &[v_wgid]);
    let wg_x = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[wgid, 0]);
    let wg_y = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[wgid, 1]);
    let lid = b.fn_inst(OP_LOAD, t_u32, &[v_lid]);
    let sg = b.fn_inst(OP_SHR_U, t_u32, &[lid, c_u5]);
    let lane = b.fn_inst(OP_BIT_AND, t_u32, &[lid, c_u31]);

    let ox_wg = b.fn_inst(OP_IMUL, t_u32, &[wg_x, c_u30]);
    let oy_wg = b.fn_inst(OP_IMUL, t_u32, &[wg_y, c_u8]);
    let sg_row_base = b.fn_inst(OP_IMUL, t_u32, &[sg, c_u2]); // sg * 2 (rows 0..7)
    let sg_umin1 = b.fn_inst(OP_EXT_INST, t_u32, &[glsl, GLSL_UMIN, sg, c_u1]);
    let b1_row_base = b.fn_inst(OP_IADD, t_u32, &[sg_umin1, c_u8]); // 8 for sg=0, 9 for sg>=1
    let sg_lt_2 = b.fn_inst(OP_ULT, t_bool, &[sg, c_u2]);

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
    let p_w1_off = pc_load_u32(&mut b, c_u2);
    let p_m1_off = pc_load_u32(&mut b, c_u3);
    let p_b1_off = pc_load_u32(&mut b, c_u4);
    let p_s1_out = pc_load_f32(&mut b, c_u5);
    let p_c0_1 = if !neg1_a {
        pc_load_u32(&mut b, c_u6)
    } else {
        0
    };
    let p_c0s_1 = pc_load_u32(&mut b, c_u7);
    let p_c1_1 = pc_load_u32(&mut b, c_u8);
    let p_c1s_1 = pc_load_u32(&mut b, c_u9);
    let p_ow = pc_load_u32(&mut b, c_u10);
    let p_oh = pc_load_u32(&mut b, c_u11);
    let p_w2_off = pc_load_u32(&mut b, c_u12);
    let p_m2_off = pc_load_u32(&mut b, c_u13);
    let p_b2_off = pc_load_u32(&mut b, c_u14);
    let p_s2_out = pc_load_f32(&mut b, c_u15);
    let p_c0_2 = if !neg1_b {
        pc_load_u32(&mut b, c_u16)
    } else {
        0
    };
    let p_c0s_2 = pc_load_u32(&mut b, c_u17);
    let p_c1_2 = pc_load_u32(&mut b, c_u18);
    let p_c1s_2 = pc_load_u32(&mut b, c_u19);

    let p_w_i = b.fn_inst(OP_BITCAST, t_i32, &[p_w]);
    let p_h_i = b.fn_inst(OP_BITCAST, t_i32, &[p_h]);
    let ox_wg_i = b.fn_inst(OP_BITCAST, t_i32, &[ox_wg]);
    let oy_wg_i = b.fn_inst(OP_BITCAST, t_i32, &[oy_wg]);
    let gx0_l1 = b.fn_inst(OP_ISUB, t_i32, &[ox_wg_i, c_i2]);
    let gy0_l1 = b.fn_inst(OP_ISUB, t_i32, &[oy_wg_i, c_i2]);
    let gx0_mid = b.fn_inst(OP_ISUB, t_i32, &[ox_wg_i, c_i1]);
    let gy0_mid = b.fn_inst(OP_ISUB, t_i32, &[oy_wg_i, c_i1]);

    // Layer 1 K-chunk body: load 34x12 halo into wg_a, compute Batch 0 (rows 0..8) and Batch 1 (rows 8..10)
    let emit_l1_k_chunk = |b: &mut SpvBuilder, kc_cur: u32| {
        let q_vec_base = if k_chunks == 1 || vecs_per_pix == 1 {
            kc_cur
        } else {
            b.fn_inst(OP_IMUL, t_u32, &[kc_cur, c_u_vecs_per_pix])
        };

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
        let idx_cond = b.fn_inst(OP_ULT, t_bool, &[idx_cur, c_u_load_vecs]);
        b.fn_void(OP_BRANCH_CONDITIONAL, &[idx_cond, ld_body, ld_end]);

        b.label(ld_body);
        let (pix, v_i) = if vecs_per_pix == 1 {
            (idx_cur, c_u0)
        } else {
            (
                b.fn_inst(OP_UDIV, t_u32, &[idx_cur, c_u_vecs_per_pix]),
                b.fn_inst(OP_UMOD, t_u32, &[idx_cur, c_u_vecs_per_pix]),
            )
        };
        let ly = b.fn_inst(OP_UDIV, t_u32, &[pix, c_u_in_w]);
        let lx = b.fn_inst(OP_UMOD, t_u32, &[pix, c_u_in_w]);
        let lx_i = b.fn_inst(OP_BITCAST, t_i32, &[lx]);
        let ly_i = b.fn_inst(OP_BITCAST, t_i32, &[ly]);
        let gx = b.fn_inst(OP_IADD, t_i32, &[gx0_l1, lx_i]);
        let gy = b.fn_inst(OP_IADD, t_i32, &[gy0_l1, ly_i]);
        let q_global = if vecs_per_pix == 1 {
            q_vec_base
        } else {
            b.fn_inst(OP_IADD, t_u32, &[q_vec_base, v_i])
        };

        let ok_x0 = b.fn_inst(OP_SGE, t_bool, &[gx, c_i0]);
        let ok_x1 = b.fn_inst(OP_SLT, t_bool, &[gx, p_w_i]);
        let ok_y0 = b.fn_inst(OP_SGE, t_bool, &[gy, c_i0]);
        let ok_y1 = b.fn_inst(OP_SLT, t_bool, &[gy, p_h_i]);
        let ok_x = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_x0, ok_x1]);
        let ok_y = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_y0, ok_y1]);
        let ok_xy = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_x, ok_y]);
        let in_bounds = if needs_q_check {
            let ok_q = b.fn_inst(OP_ULT, t_bool, &[q_global, c_u_src_vecs]);
            b.fn_inst(OP_LOGICAL_AND, t_bool, &[ok_xy, ok_q])
        } else {
            ok_xy
        };

        b.fn_void(OP_SELECTION_MERGE, &[ld_merge, 0]);
        b.fn_void(OP_BRANCH_CONDITIONAL, &[in_bounds, ld_then, ld_merge]);

        b.label(ld_then);
        let gx_u = b.fn_inst(OP_BITCAST, t_u32, &[gx]);
        let gy_u = b.fn_inst(OP_BITCAST, t_u32, &[gy]);
        let row_off = b.fn_inst(OP_IMUL, t_u32, &[gy_u, p_w]);
        let pix_g = b.fn_inst(OP_IADD, t_u32, &[row_off, gx_u]);
        let q_off = b.fn_inst(OP_IMUL, t_u32, &[pix_g, c_u_src_vecs]);
        let src_idx = b.fn_inst(OP_IADD, t_u32, &[q_off, q_global]);
        let src_ptr = b.fn_inst(OP_ACCESS_CHAIN, src_ptr_ty, &[v_src, c_u0, src_idx]);
        let loaded_src = b.fn_inst(
            OP_LOAD,
            src_elem_ty,
            &[src_ptr, MEM_ACCESS_NON_PRIVATE_POINTER],
        );
        b.fn_void(OP_BRANCH, &[ld_merge]);

        b.label(ld_merge);
        let val_phi = b.id();
        push_inst(
            &mut b.funcs,
            OP_PHI,
            &[src_elem_ty, val_phi, loaded_src, ld_then, src_zero, ld_body],
        );
        let c_lv = c_u(b, load_vec);
        let wg_a_base = b.fn_inst(OP_IMUL, t_u32, &[idx_cur, c_lv]);
        for lane_i in 0..load_vec {
            let comp = b.fn_inst(OP_COMPOSITE_EXTRACT, t_u32, &[val_phi, lane_i]);
            let dst_i = if lane_i == 0 {
                wg_a_base
            } else {
                let c_li = c_u(b, lane_i);
                b.fn_inst(OP_IADD, t_u32, &[wg_a_base, c_li])
            };
            let wg_a_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_a, dst_i]);
            b.fn_void(OP_STORE, &[wg_a_ptr, comp, MEM_ACCESS_NON_PRIVATE_POINTER]);
        }
        b.fn_void(OP_BRANCH, &[ld_cnt]);

        b.label(ld_cnt);
        let idx_next = b.fn_inst(OP_IADD, t_u32, &[idx_cur, c_u128]);
        b.fn_void(OP_STORE, &[v_idx, idx_next]);
        b.fn_void(OP_BRANCH, &[ld_hdr]);

        b.label(ld_end);
        b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);

        let kc_taps = if k_chunks > 1 {
            b.fn_inst(OP_IMUL, t_u32, &[kc_cur, c_u_taps])
        } else {
            0
        };
        let mut b_tiles = [0u32; 2];
        for ky in 0..3u32 {
            for kx in 0..3u32 {
                let tap = ky * 3 + kx;
                let kc_tap_base = if k_chunks == 1 {
                    c_u(b, tap)
                } else if tap == 0 {
                    kc_taps
                } else {
                    let c_tap = c_u(b, tap);
                    b.fn_inst(OP_IADD, t_u32, &[kc_taps, c_tap])
                };
                let tile_global = b.fn_inst(OP_IMUL, t_u32, &[kc_tap_base, c_u_nt_tot]);
                for (n, bt) in b_tiles.iter_mut().enumerate() {
                    let tile_abs = if n == 0 {
                        tile_global
                    } else {
                        let c_n = c_u(b, n as u32);
                        b.fn_inst(OP_IADD, t_u32, &[tile_global, c_n])
                    };
                    let wt_rel = b.fn_inst(OP_IMUL, t_u32, &[tile_abs, c_u_b_tile_w]);
                    let wt_idx = b.fn_inst(OP_IADD, t_u32, &[p_w1_off, wt_rel]);
                    let p_b = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_wts, c_u0, wt_idx]);
                    *bt = b.fn_inst(
                        OP_COOP_MATRIX_LOAD_KHR,
                        t_mat_b,
                        &[p_b, c_u1, c_u_wpc, MEM_ACCESS_NON_PRIVATE_POINTER],
                    );
                }

                // Batch 0 (ry = 0..2 -> rows sg*2 .. sg*2 + 1)
                for ry in 0..2u32 {
                    let rp = ry + ky;
                    let ly_base = if rp == 0 {
                        sg_row_base
                    } else {
                        let c_rp = c_u(b, rp);
                        b.fn_inst(OP_IADD, t_u32, &[sg_row_base, c_rp])
                    };
                    let row_wg_off = b.fn_inst(OP_IMUL, t_u32, &[ly_base, c_u_in_w]);
                    #[allow(clippy::needless_range_loop)]
                    for m in 0..2usize {
                        let x_loc = (m as u32) * 16 + kx;
                        let a_pix = if x_loc == 0 {
                            row_wg_off
                        } else {
                            let c_xl = c_u(b, x_loc);
                            b.fn_inst(OP_IADD, t_u32, &[row_wg_off, c_xl])
                        };
                        let a_word = b.fn_inst(OP_IMUL, t_u32, &[a_pix, c_u_wpc]);
                        let p_a = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_a, a_word]);
                        let mat_a = b.fn_inst(
                            OP_COOP_MATRIX_LOAD_KHR,
                            t_mat_a,
                            &[p_a, c_u0, c_u_wpc, MEM_ACCESS_NON_PRIVATE_POINTER],
                        );
                        for (n, &bt) in b_tiles.iter().enumerate() {
                            let cur = b.fn_inst(OP_LOAD, t_mat_c, &[acc1_b0[ry as usize][m][n]]);
                            let nxt = b.fn_inst(
                                OP_COOP_MATRIX_MUL_ADD_KHR,
                                t_mat_c,
                                &[mat_a, bt, cur, COOP_OPERANDS_ALL_SIGNED],
                            );
                            b.fn_void(OP_STORE, &[acc1_b0[ry as usize][m][n], nxt]);
                        }
                    }
                }

                // Batch 1 (rows 8..10, clamped to row 9 for sg >= 2)
                let ly_b1 = if ky == 0 {
                    b1_row_base
                } else {
                    let c_ky = c_u(b, ky);
                    b.fn_inst(OP_IADD, t_u32, &[b1_row_base, c_ky])
                };
                let row_wg_b1 = b.fn_inst(OP_IMUL, t_u32, &[ly_b1, c_u_in_w]);
                #[allow(clippy::needless_range_loop)]
                for m in 0..2usize {
                    let x_loc = (m as u32) * 16 + kx;
                    let a_pix = if x_loc == 0 {
                        row_wg_b1
                    } else {
                        let c_xl = c_u(b, x_loc);
                        b.fn_inst(OP_IADD, t_u32, &[row_wg_b1, c_xl])
                    };
                    let a_word = b.fn_inst(OP_IMUL, t_u32, &[a_pix, c_u_wpc]);
                    let p_a = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_a, a_word]);
                    let mat_a = b.fn_inst(
                        OP_COOP_MATRIX_LOAD_KHR,
                        t_mat_a,
                        &[p_a, c_u0, c_u_wpc, MEM_ACCESS_NON_PRIVATE_POINTER],
                    );
                    for (n, &bt) in b_tiles.iter().enumerate() {
                        let cur = b.fn_inst(OP_LOAD, t_mat_c, &[acc1_b1[m][n]]);
                        let nxt = b.fn_inst(
                            OP_COOP_MATRIX_MUL_ADD_KHR,
                            t_mat_c,
                            &[mat_a, bt, cur, COOP_OPERANDS_ALL_SIGNED],
                        );
                        b.fn_void(OP_STORE, &[acc1_b1[m][n], nxt]);
                    }
                }
            }
        }
    };

    if k_chunks == 1 {
        emit_l1_k_chunk(&mut b, c_u0);
    } else {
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
        emit_l1_k_chunk(&mut b, kc_cur);
        b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);
        b.fn_void(OP_BRANCH, &[kc_cnt]);

        b.label(kc_cnt);
        let kc_next = b.fn_inst(OP_IADD, t_u32, &[kc_cur, c_u1]);
        b.fn_void(OP_STORE, &[v_kc, kc_next]);
        b.fn_void(OP_BRANCH, &[kc_hdr]);

        b.label(kc_end);
    }

    // Helpers for weight scalar/vec4 loading and PReLU + int8 pack
    let sg_c_base = b.fn_inst(OP_IMUL, t_u32, &[sg, c_u_wg_c_sg]);
    let q_loc = b.fn_inst(OP_BIT_AND, t_u32, &[lane, c_u3]);
    let flat_row_0 = b.fn_inst(OP_SHR_U, t_u32, &[lane, c_u2]);
    let flat_row_1 = b.fn_inst(OP_IADD, t_u32, &[flat_row_0, c_u8]);

    let wt_scalar_f32 = |b: &mut SpvBuilder, word_idx: u32| -> u32 {
        let ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_wts, c_u0, word_idx]);
        let bits = b.fn_inst(OP_LOAD, t_u32, &[ptr, MEM_ACCESS_NON_PRIVATE_POINTER]);
        b.fn_inst(OP_BITCAST, t_f32, &[bits])
    };
    let wt_vec4_f32 =
        |b: &mut SpvBuilder, base_word: u32, ch_off: u32, stride_w: Option<u32>| -> u32 {
            let mut elems = [0u32; 4];
            for (lane_i, elem) in elems.iter_mut().enumerate() {
                let ch_i = if lane_i == 0 {
                    ch_off
                } else {
                    let c_li = c_u(b, lane_i as u32);
                    b.fn_inst(OP_IADD, t_u32, &[ch_off, c_li])
                };
                let scaled = match stride_w {
                    Some(s) => b.fn_inst(OP_IMUL, t_u32, &[ch_i, s]),
                    None => ch_i,
                };
                let wi = b.fn_inst(OP_IADD, t_u32, &[base_word, scaled]);
                *elem = wt_scalar_f32(b, wi);
            }
            b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4f32, &elems)
        };

    let hoist_prelu_params = |b: &mut SpvBuilder,
                              o_quad: u32,
                              oq_lt_cq: u32,
                              neg1: bool,
                              p_m: u32,
                              p_b: u32,
                              p_c0: u32,
                              p_c0s: u32,
                              p_c1: u32,
                              p_c1s: u32|
     -> (u32, u32, u32, u32) {
        let h_hdr = b.id();
        let h_then = b.id();
        let h_merge = b.id();
        b.fn_void(OP_BRANCH, &[h_hdr]);
        b.label(h_hdr);
        b.fn_void(OP_SELECTION_MERGE, &[h_merge, 0]);
        b.fn_void(OP_BRANCH_CONDITIONAL, &[oq_lt_cq, h_then, h_merge]);

        b.label(h_then);
        let o_ch = b.fn_inst(OP_IMUL, t_u32, &[o_quad, c_u4]);
        let mult_loaded = wt_vec4_f32(b, p_m, o_ch, None);
        let bias_loaded = wt_vec4_f32(b, p_b, o_ch, None);
        let c0_loaded = if !neg1 {
            wt_vec4_f32(b, p_c0, o_ch, Some(p_c0s))
        } else {
            c_v4f0
        };
        let c1_loaded = wt_vec4_f32(b, p_c1, o_ch, Some(p_c1s));
        b.fn_void(OP_BRANCH, &[h_merge]);

        b.label(h_merge);
        let mult_v = b.id();
        let bias_v = b.id();
        push_inst(
            &mut b.funcs,
            OP_PHI,
            &[t_v4f32, mult_v, mult_loaded, h_then, c_v4f0, h_hdr],
        );
        push_inst(
            &mut b.funcs,
            OP_PHI,
            &[t_v4f32, bias_v, bias_loaded, h_then, c_v4f0, h_hdr],
        );
        let c0_v = if !neg1 {
            let id = b.id();
            push_inst(
                &mut b.funcs,
                OP_PHI,
                &[t_v4f32, id, c0_loaded, h_then, c_v4f0, h_hdr],
            );
            id
        } else {
            0
        };
        let c1_v = b.id();
        push_inst(
            &mut b.funcs,
            OP_PHI,
            &[t_v4f32, c1_v, c1_loaded, h_then, c_v4f0, h_hdr],
        );
        (mult_v, bias_v, c0_v, c1_v)
    };

    let eval_prelu_pack = |b: &mut SpvBuilder,
                           row: u32,
                           neg1: bool,
                           mult_v: u32,
                           bias_v: u32,
                           c0_v: u32,
                           c1_v: u32,
                           out_scale_v4: u32|
     -> u32 {
        let row20 = b.fn_inst(OP_IMUL, t_u32, &[row, c_u20]);
        let ql4 = b.fn_inst(OP_IMUL, t_u32, &[q_loc, c_u4]);
        let rc_off = b.fn_inst(OP_IADD, t_u32, &[row20, ql4]);
        let c_tile_off = b.fn_inst(OP_IADD, t_u32, &[sg_c_base, rc_off]);
        let mut acc_i = [0u32; 4];
        for (k, slot) in acc_i.iter_mut().enumerate() {
            let elem_idx = if k == 0 {
                c_tile_off
            } else {
                let c_k = c_u(b, k as u32);
                b.fn_inst(OP_IADD, t_u32, &[c_tile_off, c_k])
            };
            let pc = b.fn_inst(OP_ACCESS_CHAIN, p_wg_i32, &[v_wg_c, elem_idx]);
            *slot = b.fn_inst(OP_LOAD, t_i32, &[pc, MEM_ACCESS_NON_PRIVATE_POINTER]);
        }
        let acc_vi = b.fn_inst(OP_COMPOSITE_CONSTRUCT, t_v4i32, &acc_i);
        let acc_vf = b.fn_inst(OP_CONVERT_S_TO_F, t_v4f32, &[acc_vi]);
        let scaled = b.fn_inst(OP_FMUL, t_v4f32, &[acc_vf, mult_v]);
        let y = b.fn_inst(OP_FADD, t_v4f32, &[scaled, bias_v]);
        let yc0 = if neg1 {
            b.fn_inst(OP_FNEGATE, t_v4f32, &[y])
        } else {
            b.fn_inst(OP_FMUL, t_v4f32, &[y, c0_v])
        };
        let neg = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, yc0, c_v4f0]);
        let pos = b.fn_inst(OP_EXT_INST, t_v4f32, &[glsl, GLSL_FMAX, y, c_v4f0]);
        let neg_scaled = b.fn_inst(OP_FMUL, t_v4f32, &[neg, c1_v]);
        let prelu_y = b.fn_inst(OP_FADD, t_v4f32, &[pos, neg_scaled]);

        let q_div = b.fn_inst(OP_FDIV, t_v4f32, &[prelu_y, out_scale_v4]);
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
        packed
    };

    // Layer 1 epilogue: acc1_b0 + acc1_b1 -> wg_mid (34x10x8), explicitly zeroing OOB and o_quad >= cq
    let s1_out_v4 = b.fn_inst(
        OP_COMPOSITE_CONSTRUCT,
        t_v4f32,
        &[p_s1_out, p_s1_out, p_s1_out, p_s1_out],
    );
    let total_l1_tiles = 12usize;
    let mut l1_seq = 0usize;
    for n in 0..2usize {
        let o_quad = if n == 0 {
            q_loc
        } else {
            b.fn_inst(OP_IADD, t_u32, &[q_loc, c_u4])
        };
        let oq_lt_cq = b.fn_inst(OP_ULT, t_bool, &[o_quad, c_u_cq]);
        let (mult_v, bias_v, c0_v, c1_v) = hoist_prelu_params(
            &mut b, o_quad, oq_lt_cq, neg1_a, p_m1_off, p_b1_off, p_c0_1, p_c0s_1, p_c1_1, p_c1s_1,
        );

        for slot in 0..3usize {
            let (row_mid, is_batch1) = match slot {
                0 => (sg_row_base, false),
                1 => (b.fn_inst(OP_IADD, t_u32, &[sg_row_base, c_u1]), false),
                _ => (b.fn_inst(OP_IADD, t_u32, &[sg, c_u8]), true),
            };
            let row_mid_i = b.fn_inst(OP_BITCAST, t_i32, &[row_mid]);
            let gy_mid = b.fn_inst(OP_IADD, t_i32, &[gy0_mid, row_mid_i]);
            let gy_ok0 = b.fn_inst(OP_SGE, t_bool, &[gy_mid, c_i0]);
            let gy_ok1 = b.fn_inst(OP_SLT, t_bool, &[gy_mid, p_h_i]);
            let gy_ok = b.fn_inst(OP_LOGICAL_AND, t_bool, &[gy_ok0, gy_ok1]);
            let gy_and_oq = b.fn_inst(OP_LOGICAL_AND, t_bool, &[gy_ok, oq_lt_cq]);
            let row_mid_pix = b.fn_inst(OP_IMUL, t_u32, &[row_mid, c_u_mid_w]);

            for m in 0..2usize {
                l1_seq += 1;
                let acc_var = match slot {
                    0 => acc1_b0[0][m][n],
                    1 => acc1_b0[1][m][n],
                    _ => acc1_b1[m][n],
                };
                let mat = b.fn_inst(OP_LOAD, t_mat_c, &[acc_var]);
                let p_c_store = b.fn_inst(OP_ACCESS_CHAIN, p_wg_i32, &[v_wg_c, sg_c_base]);
                b.fn_void(
                    OP_COOP_MATRIX_STORE_KHR,
                    &[p_c_store, mat, c_u0, c_u20, MEM_ACCESS_NON_PRIVATE_POINTER],
                );
                b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);

                let sg_merge_lbl = if is_batch1 {
                    let sg_then_lbl = b.id();
                    let m_lbl = b.id();
                    b.fn_void(OP_SELECTION_MERGE, &[m_lbl, 0]);
                    b.fn_void(OP_BRANCH_CONDITIONAL, &[sg_lt_2, sg_then_lbl, m_lbl]);
                    b.label(sg_then_lbl);
                    m_lbl
                } else {
                    0
                };

                for row in [flat_row_0, flat_row_1] {
                    let col_mid = if m == 0 {
                        row
                    } else {
                        b.fn_inst(OP_IADD, t_u32, &[row, c_u16])
                    };
                    let col_mid_i = b.fn_inst(OP_BITCAST, t_i32, &[col_mid]);
                    let gx_mid = b.fn_inst(OP_IADD, t_i32, &[gx0_mid, col_mid_i]);
                    let gx_ok0 = b.fn_inst(OP_SGE, t_bool, &[gx_mid, c_i0]);
                    let gx_ok1 = b.fn_inst(OP_SLT, t_bool, &[gx_mid, p_w_i]);
                    let gx_ok = b.fn_inst(OP_LOGICAL_AND, t_bool, &[gx_ok0, gx_ok1]);
                    let in_bounds = b.fn_inst(OP_LOGICAL_AND, t_bool, &[gx_ok, gy_and_oq]);

                    let ep_hdr = b.id();
                    let ep_then = b.id();
                    let ep_merge = b.id();
                    b.fn_void(OP_BRANCH, &[ep_hdr]);
                    b.label(ep_hdr);
                    b.fn_void(OP_SELECTION_MERGE, &[ep_merge, 0]);
                    b.fn_void(OP_BRANCH_CONDITIONAL, &[in_bounds, ep_then, ep_merge]);

                    b.label(ep_then);
                    let packed_loaded =
                        eval_prelu_pack(&mut b, row, neg1_a, mult_v, bias_v, c0_v, c1_v, s1_out_v4);
                    b.fn_void(OP_BRANCH, &[ep_merge]);

                    b.label(ep_merge);
                    let packed_phi = b.id();
                    push_inst(
                        &mut b.funcs,
                        OP_PHI,
                        &[t_u32, packed_phi, packed_loaded, ep_then, c_u0, ep_hdr],
                    );

                    let mid_pix = b.fn_inst(OP_IADD, t_u32, &[row_mid_pix, col_mid]);
                    let mid_base = b.fn_inst(OP_IMUL, t_u32, &[mid_pix, c_u8]);
                    let mid_idx = b.fn_inst(OP_IADD, t_u32, &[mid_base, o_quad]);
                    let p_mid = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_mid, mid_idx]);
                    b.fn_void(
                        OP_STORE,
                        &[p_mid, packed_phi, MEM_ACCESS_NON_PRIVATE_POINTER],
                    );
                }

                if is_batch1 {
                    b.fn_void(OP_BRANCH, &[sg_merge_lbl]);
                    b.label(sg_merge_lbl);
                }
                if l1_seq < total_l1_tiles {
                    b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);
                }
            }
        }
    }

    // Zero-initialize wg_mid padding columns 32..33 (10 * 2 * 8 = 160 words across 128 threads)
    let zero_mid_word = |b: &mut SpvBuilder, idx: u32| {
        let r = b.fn_inst(OP_UDIV, t_u32, &[idx, c_u16]);
        let rem = b.fn_inst(OP_UMOD, t_u32, &[idx, c_u16]);
        let col_sub = b.fn_inst(OP_SHR_U, t_u32, &[rem, c_u3]);
        let col = b.fn_inst(OP_IADD, t_u32, &[col_sub, c_u32]);
        let w = b.fn_inst(OP_BIT_AND, t_u32, &[idx, c_u7]);
        let row_pix = b.fn_inst(OP_IMUL, t_u32, &[r, c_u_mid_w]);
        let pix = b.fn_inst(OP_IADD, t_u32, &[row_pix, col]);
        let base = b.fn_inst(OP_IMUL, t_u32, &[pix, c_u8]);
        let mid_idx = b.fn_inst(OP_IADD, t_u32, &[base, w]);
        let p_mid = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_mid, mid_idx]);
        b.fn_void(OP_STORE, &[p_mid, c_u0, MEM_ACCESS_NON_PRIVATE_POINTER]);
    };
    zero_mid_word(&mut b, lid);
    let lid_hi = b.fn_inst(OP_IADD, t_u32, &[lid, c_u128]);
    let hi_ok = b.fn_inst(OP_ULT, t_bool, &[lid_hi, c_u160]);
    let z_then = b.id();
    let z_merge = b.id();
    b.fn_void(OP_SELECTION_MERGE, &[z_merge, 0]);
    b.fn_void(OP_BRANCH_CONDITIONAL, &[hi_ok, z_then, z_merge]);
    b.label(z_then);
    zero_mid_word(&mut b, lid_hi);
    b.fn_void(OP_BRANCH, &[z_merge]);
    b.label(z_merge);

    // Workgroup barrier: all wg_mid writes visible to Layer 2 and all wg_c accesses finished
    b.fn_void(OP_CONTROL_BARRIER, &[c_u2, c_u2, c_u_sem]);

    // Layer 2: wg_mid -> acc2 (2 rows/sg -> 8 output rows, 30 output cols)
    for kc in 0..k_chunks {
        for ky in 0..3u32 {
            for kx in 0..3u32 {
                let tap = ky * 3 + kx;
                let kc_tap_base = kc * 9 + tap;
                let mut b_tiles = [0u32; 2];
                for (n, bt) in b_tiles.iter_mut().enumerate() {
                    let tile_abs = kc_tap_base * n_tiles + (n as u32);
                    let wt_rel = c_u(&mut b, tile_abs * b_tile_words);
                    let wt_idx = b.fn_inst(OP_IADD, t_u32, &[p_w2_off, wt_rel]);
                    let p_b = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_wts, c_u0, wt_idx]);
                    *bt = b.fn_inst(
                        OP_COOP_MATRIX_LOAD_KHR,
                        t_mat_b,
                        &[p_b, c_u1, c_u_wpc, MEM_ACCESS_NON_PRIVATE_POINTER],
                    );
                }
                for ry in 0..2u32 {
                    let rp = ry + ky;
                    let ly_mid = if rp == 0 {
                        sg_row_base
                    } else {
                        let c_rp = c_u(&mut b, rp);
                        b.fn_inst(OP_IADD, t_u32, &[sg_row_base, c_rp])
                    };
                    let row_pix = b.fn_inst(OP_IMUL, t_u32, &[ly_mid, c_u_mid_w]);
                    #[allow(clippy::needless_range_loop)]
                    for m in 0..2usize {
                        let col_mid = (m as u32) * 16 + kx;
                        let a_pix = if col_mid == 0 {
                            row_pix
                        } else {
                            let c_cm = c_u(&mut b, col_mid);
                            b.fn_inst(OP_IADD, t_u32, &[row_pix, c_cm])
                        };
                        let a_word0 = b.fn_inst(OP_IMUL, t_u32, &[a_pix, c_u8]);
                        let a_word = if kc == 0 {
                            a_word0
                        } else {
                            b.fn_inst(OP_IADD, t_u32, &[a_word0, c_u4])
                        };
                        let p_a = b.fn_inst(OP_ACCESS_CHAIN, p_wg_u32, &[v_wg_mid, a_word]);
                        let mat_a = b.fn_inst(
                            OP_COOP_MATRIX_LOAD_KHR,
                            t_mat_a,
                            &[p_a, c_u0, c_u8, MEM_ACCESS_NON_PRIVATE_POINTER],
                        );
                        for (n, &bt) in b_tiles.iter().enumerate() {
                            let cur = b.fn_inst(OP_LOAD, t_mat_c, &[acc2[ry as usize][m][n]]);
                            let nxt = b.fn_inst(
                                OP_COOP_MATRIX_MUL_ADD_KHR,
                                t_mat_c,
                                &[mat_a, bt, cur, COOP_OPERANDS_ALL_SIGNED],
                            );
                            b.fn_void(OP_STORE, &[acc2[ry as usize][m][n], nxt]);
                        }
                    }
                }
            }
        }
    }

    // Layer 2 epilogue: acc2 -> v_pdst (discarding m=1, row >= 14 -> col >= 30)
    let s2_out_v4 = b.fn_inst(
        OP_COMPOSITE_CONSTRUCT,
        t_v4f32,
        &[p_s2_out, p_s2_out, p_s2_out, p_s2_out],
    );
    let total_l2_tiles = 8usize;
    let mut l2_seq = 0usize;
    #[allow(clippy::needless_range_loop)]
    for n in 0..2usize {
        let o_quad = if n == 0 {
            q_loc
        } else {
            b.fn_inst(OP_IADD, t_u32, &[q_loc, c_u4])
        };
        let oq_lt_cq = b.fn_inst(OP_ULT, t_bool, &[o_quad, c_u_cq]);
        let (mult_v, bias_v, c0_v, c1_v) = hoist_prelu_params(
            &mut b, o_quad, oq_lt_cq, neg1_b, p_m2_off, p_b2_off, p_c0_2, p_c0s_2, p_c1_2, p_c1s_2,
        );

        for ry in 0..2u32 {
            let sg_row = if ry == 0 {
                sg_row_base
            } else {
                b.fn_inst(OP_IADD, t_u32, &[sg_row_base, c_u1])
            };
            let oy = b.fn_inst(OP_IADD, t_u32, &[oy_wg, sg_row]);
            let oy_lt_oh = b.fn_inst(OP_ULT, t_bool, &[oy, p_oh]);
            let oy_row_off = b.fn_inst(OP_IMUL, t_u32, &[oy, p_ow]);
            let oy_and_oq = b.fn_inst(OP_LOGICAL_AND, t_bool, &[oy_lt_oh, oq_lt_cq]);

            #[allow(clippy::needless_range_loop)]
            for m in 0..2usize {
                l2_seq += 1;
                let mat = b.fn_inst(OP_LOAD, t_mat_c, &[acc2[ry as usize][m][n]]);
                let p_c_store = b.fn_inst(OP_ACCESS_CHAIN, p_wg_i32, &[v_wg_c, sg_c_base]);
                b.fn_void(
                    OP_COOP_MATRIX_STORE_KHR,
                    &[p_c_store, mat, c_u0, c_u20, MEM_ACCESS_NON_PRIVATE_POINTER],
                );
                b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);

                for row in [flat_row_0, flat_row_1] {
                    let row_off_wg = if m == 0 {
                        row
                    } else {
                        b.fn_inst(OP_IADD, t_u32, &[row, c_u16])
                    };
                    let ox = b.fn_inst(OP_IADD, t_u32, &[ox_wg, row_off_wg]);
                    let ox_lt_ow = b.fn_inst(OP_ULT, t_bool, &[ox, p_ow]);
                    let in_bounds = b.fn_inst(OP_LOGICAL_AND, t_bool, &[ox_lt_ow, oy_and_oq]);
                    let valid = if m == 1 {
                        let col_lt_30 = b.fn_inst(OP_ULT, t_bool, &[row_off_wg, c_u30]);
                        b.fn_inst(OP_LOGICAL_AND, t_bool, &[in_bounds, col_lt_30])
                    } else {
                        in_bounds
                    };

                    let ep_then = b.id();
                    let ep_merge = b.id();
                    b.fn_void(OP_SELECTION_MERGE, &[ep_merge, 0]);
                    b.fn_void(OP_BRANCH_CONDITIONAL, &[valid, ep_then, ep_merge]);

                    b.label(ep_then);
                    let packed =
                        eval_prelu_pack(&mut b, row, neg1_b, mult_v, bias_v, c0_v, c1_v, s2_out_v4);
                    let opix = b.fn_inst(OP_IADD, t_u32, &[oy_row_off, ox]);
                    let opix_q = b.fn_inst(OP_IMUL, t_u32, &[opix, c_u_cq]);
                    let o_idx = b.fn_inst(OP_IADD, t_u32, &[opix_q, o_quad]);
                    let pd_ptr = b.fn_inst(OP_ACCESS_CHAIN, p_sb_u32, &[v_pdst, c_u0, o_idx]);
                    b.fn_void(OP_STORE, &[pd_ptr, packed, MEM_ACCESS_NON_PRIVATE_POINTER]);
                    b.fn_void(OP_BRANCH, &[ep_merge]);

                    b.label(ep_merge);
                }

                if l2_seq < total_l2_tiles {
                    b.fn_void(OP_CONTROL_BARRIER, &[c_u3, c_u2, c_u_sem]);
                }
            }
        }
    }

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
    fn emits_valid_spirv_for_all_model_variants_both_ktiles() {
        let cases = [
            // restore1x / restore2x
            (24, 24, 3, 1, Epi::Prelu),
            (32, 32, 3, 1, Epi::Prelu),
            (64, 64, 3, 1, Epi::Prelu),
            (24, 32, 3, 1, Epi::Prelu),
            (32, 24, 3, 1, Epi::Relu),
            (32, 48, 3, 1, Epi::Relu),
            (32, 12, 3, 1, Epi::Shuffle2xAdd),
            (64, 12, 3, 1, Epi::Shuffle2xAdd),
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
            // Non-vec4 cq test (28 -> cq=7)
            (28, 32, 3, 2, Epi::Lrelu),
            // CamFlow v1 shapes
            (20, 48, 3, 2, Epi::Lrelu),
            (48, 96, 3, 2, Epi::Lrelu),
            (96, 96, 3, 1, Epi::ResL),
            (96, 208, 2, 1, Epi::None),
            (32, 32, 3, 2, Epi::Lrelu),
            (32, 96, 2, 1, Epi::None),
        ];
        for k_tile in [32u32, 16] {
            for (cin, cout, k, stride, epi) in cases {
                let io_modes: &[(bool, bool)] = if epi == Epi::Shuffle2xAdd {
                    &[(true, false)]
                } else {
                    &[(false, true), (true, false), (true, true)]
                };
                for &(fout, pout) in io_modes {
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
                    let prelu_modes: &[bool] = if epi == Epi::Prelu {
                        &[false, true]
                    } else {
                        &[false]
                    };
                    for &neg1 in prelu_modes {
                        let spv = emit_conv(key, k_tile, neg1, 0, false);
                        validate_spirv(&spv, &format!("{} k{k_tile} neg1={neg1}", key.name()));
                    }
                }
            }
        }
        // Validate compact (16, 4, 16) small-grid emission across CamFlow small layers.
        for (cin, cout, k, stride, epi) in [
            (20, 48, 3, 2, Epi::Lrelu),
            (48, 96, 3, 2, Epi::Lrelu),
            (96, 96, 3, 1, Epi::ResL),
            (96, 208, 2, 1, Epi::None),
            (32, 64, 3, 2, Epi::Lrelu),
            (64, 64, 3, 1, Epi::ResL),
            (64, 208, 2, 1, Epi::None),
        ] {
            let key = Key {
                cin,
                cout,
                k,
                fin: false,
                epi,
                fout: false,
                pout: true,
                stride,
                split: 0,
                px: 1,
                tile: false,
            };
            let spv = emit_conv(key, 32, false, 1, false);
            validate_spirv(&spv, &format!("{} small k32", key.name()));
        }
        // Validate 32-byte padded input emission for CamFlow block conv0.0.
        for (cin, cout) in [(20, 48), (28, 32)] {
            let key = Key {
                cin,
                cout,
                k: 3,
                fin: false,
                epi: Epi::Lrelu,
                fout: false,
                pout: true,
                stride: 2,
                split: 0,
                px: 1,
                tile: false,
            };
            let spv = emit_conv(key, 32, false, 1, true);
            validate_spirv(&spv, &format!("{} pad32 k32", key.name()));
        }
        // Validate tall tile_h=8 emission for both k_tiles (including cout=96 k2 s1 and stride=2).
        for (cin, cout, k, stride, epi) in [
            (16, 16, 3, 1, Epi::Lrelu),
            (24, 24, 3, 1, Epi::Prelu),
            (32, 32, 3, 1, Epi::Prelu),
            (32, 32, 3, 1, Epi::ResL),
            (32, 96, 2, 1, Epi::None),
            (32, 32, 3, 2, Epi::Lrelu),
        ] {
            let key = Key {
                cin,
                cout,
                k,
                fin: false,
                epi,
                fout: false,
                pout: true,
                stride,
                split: 0,
                px: 1,
                tile: false,
            };
            for kt in [32u32, 16] {
                let spv = emit_conv(key, kt, epi == Epi::Prelu, 3, false);
                validate_spirv(&spv, &format!("{} tall k{kt}", key.name()));
            }
        }
        // Validate narrow tile_w=16 (grid_hint=4) emission on stride=1.
        for (cin, cout, k, epi) in [
            (64, 64, 3, Epi::ResL),
            (96, 96, 3, Epi::ResL),
            (32, 48, 3, Epi::Lrelu),
            (32, 80, 2, Epi::None),
            (64, 208, 2, Epi::None),
        ] {
            let key = Key {
                cin,
                cout,
                k,
                fin: false,
                epi,
                fout: false,
                pout: true,
                stride: 1,
                split: 0,
                px: 1,
                tile: false,
            };
            for kt in [32u32, 16] {
                let spv = emit_conv(key, kt, false, 4, false);
                validate_spirv(&spv, &format!("{} narrow16 k{kt}", key.name()));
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
        assert_eq!(tile_shape(k, 32, 0), (32, 4, 32));
        assert_eq!(dispatch_groups(k, 32, 1920, 1080, 0), [60, 270, 1]);
        assert_eq!(tile_shape(k, 32, 1), (16, 4, 16));
        assert_eq!(tile_shape(Key { cout: 96, ..k }, 32, 0), (32, 4, 32));
        assert_eq!(tile_shape(Key { cout: 48, ..k }, 32, 3), (16, 8, 48));
        assert_eq!(
            tile_shape(
                Key {
                    cin: 64,
                    cout: 208,
                    k: 2,
                    ..k
                },
                32,
                3
            ),
            (32, 4, 48)
        );
        assert_eq!(
            tile_shape(
                Key {
                    cin: 64,
                    cout: 64,
                    ..k
                },
                32,
                4
            ),
            (16, 8, 64)
        );

        k.cin = 32;
        k.cout = 12;
        k.epi = Epi::Shuffle2xAdd;
        k.fout = true;
        k.pout = false;
        assert!(eligible(k));
        assert_eq!(tile_shape(k, 32, 0), (32, 4, 16));

        k.cin = 3;
        k.fin = true;
        k.epi = Epi::Relu;
        assert!(!eligible(k));

        k.fin = false;
        k.cin = 16;
        k.cout = 16;
        k.stride = 2;
        assert!(eligible(k));
        assert_eq!(tile_shape(k, 32, 0), (16, 4, 16));
        assert_eq!(dispatch_groups(k, 32, 1280, 720, 0), [80, 180, 1]);
    }

    #[test]
    fn emits_valid_spirv_for_fused2_all_variants() {
        assert_eq!(dispatch_groups_fused2(1920, 1080), [64, 135, 1]);
        assert_eq!(dispatch_groups_fused2(17, 13), [1, 2, 1]);
        assert_eq!(dispatch_groups_fused2(31, 19), [2, 3, 1]);
        for ch in [24u32, 32] {
            for k_tile in [32u32, 16] {
                for (neg1_a, neg1_b) in [(false, false), (true, true), (true, false), (false, true)]
                {
                    let spv = emit_conv2_fused(ch, k_tile, neg1_a, neg1_b);
                    validate_spirv(
                        &spv,
                        &format!("fused2 ch{ch} k{k_tile} neg1=({neg1_a},{neg1_b})"),
                    );
                }
            }
        }
    }
}
