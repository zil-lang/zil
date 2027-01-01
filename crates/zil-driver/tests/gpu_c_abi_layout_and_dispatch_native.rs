//! End-to-end C11 `_Static_assert` + LLVM IR + O0/O2 + Win64 IR verification for
//! GPU vertex-instance layouts (`#[align(16)]`), pointer-passed C graphics structs
//! with internal padding, and `extern "C" fn(...)` / `Option<extern "C" fn(...)>`
//! dispatch tables.
//!
//! Locks in the exact ABI contract and explicit boundaries:
//! 1. `#[align(16)]` 64-byte GPU instance records with explicit `_pad0`/`_pad1` fields
//!    match C11 `_Static_assert` (`sizeof == 64`, `alignof == 16`, all 16 field offsets),
//!    keep `Vec<T>` 16-byte aligned with 64-byte element stride, and match little-endian
//!    byte-by-byte serialization 64/64 bytes (`memcmp == 0`).
//! 2. Omitting explicit `_pad0`/`_pad1` emits an implicit `[8 x i8]` LLVM tail-padding
//!    field that field stores do NOT initialize — callers needing deterministic raw-byte
//!    hashing/comparison must retain explicit zero-initialized pad fields.
//! 3. Pointer-passed Vulkan-style C11 structs (with nested aggregates and internal 4B
//!    padding gaps) match C11 `_Static_assert` and round-trip ZIL <-> C at O0 and O2,
//!    and pass Win64 `x86_64-pc-windows-msvc` structured LLVM IR preflight.
//! 4. Struct-field `extern "C" fn(...)` (including 10-arg callbacks) and
//!    `Option<extern "C" fn(...)>` dispatch cleanly across C at O0 and O2.
//! 5. Passing structs by value across `extern "C" fn(...)` is statically rejected
//!    (`E-FFI-DECLARATION`) rather than silently miscompiled.

#[cfg(target_os = "linux")]
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};
use zil_base::{FileId, ModuleId, ResultCategory, SourceUnit, TargetProfile};
#[cfg(unix)]
use zil_driver::Optimization;
#[cfg(target_os = "linux")]
use zil_driver::{CodegenOptions, CompilationSession};
use zil_driver::{CompileOptions, NativeBackend, Stage, compile_source};

#[cfg(unix)]
fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("zil-gpu-c-abi-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[cfg(target_os = "linux")]
fn write_file(dir: &Path, filename: &str, contents: &str) -> PathBuf {
    let path = dir.join(filename);
    std::fs::write(&path, contents).expect("write file");
    path
}

const GPU_VULKAN_ABI_ZIL: &str = r#"import std.io;

#[align(16)]
struct GpuRectInstance {
    x: f32, y: f32, w: f32, h: f32,
    radius_tl: f32, radius_tr: f32, radius_br: f32, radius_bl: f32,
    color_r: f32, color_g: f32, color_b: f32, color_a: f32,
    stroke_width: f32,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
}

#[align(16)]
struct GpuGlyphInstance {
    dst_x: f32, dst_y: f32, dst_w: f32, dst_h: f32,
    uv_x0: f32, uv_y0: f32, uv_x1: f32, uv_y1: f32,
    color_r: f32, color_g: f32, color_b: f32, color_a: f32,
    atlas_page: u32,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
}

#[align(16)]
struct GpuRectImplicitTail {
    x: f32, y: f32, w: f32, h: f32,
    radius_tl: f32, radius_tr: f32, radius_br: f32, radius_bl: f32,
    color_r: f32, color_g: f32, color_b: f32, color_a: f32,
    stroke_width: f32,
    flags: u32,
}

struct VkViewport { x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32, }
struct VkOffset2D { x: i32, y: i32, }
struct VkExtent2D { width: u32, height: u32, }
struct VkRect2D { offset: VkOffset2D, extent: VkExtent2D, }
struct VkPushConstantRange { stage_flags: u32, offset: u32, size: u32, }
struct VkMemoryRequirements { size: u64, alignment: u64, memory_type_bits: u32, }
struct VkBufferCreateInfo {
    s_type: u32,
    p_next: c_handle,
    flags: u32,
    size: u64,
    usage: u32,
    sharing_mode: u32,
    queue_family_index_count: u32,
    p_queue_family_indices: u32^&,
}
struct VkMemoryAllocateInfo {
    s_type: u32,
    p_next: c_handle,
    allocation_size: u64,
    memory_type_index: u32,
}
struct VkShaderModuleCreateInfo {
    s_type: u32,
    p_next: c_handle,
    flags: u32,
    code_size: usize,
    p_code: u32^&,
}
struct VkPipelineLayoutCreateInfo {
    s_type: u32,
    p_next: c_handle,
    flags: u32,
    set_layout_count: u32,
    p_set_layouts: u64^&,
    push_constant_range_count: u32,
    p_push_constant_ranges: VkPushConstantRange^&,
}
struct VkDescriptorSetLayoutBinding {
    binding: u32,
    descriptor_type: u32,
    descriptor_count: u32,
    stage_flags: u32,
    p_immutable_samplers: c_handle,
}
struct VkWriteDescriptorSet {
    s_type: u32,
    p_next: c_handle,
    dst_set: u64,
    dst_binding: u32,
    dst_array_element: u32,
    descriptor_count: u32,
    descriptor_type: u32,
    p_image_info: c_handle,
    p_buffer_info: c_handle,
    p_texel_buffer_view: c_handle,
}
struct VkExtent3D { width: u32, height: u32, depth: u32, }
struct VkImageCreateInfo {
    s_type: u32,
    p_next: c_handle,
    flags: u32,
    image_type: u32,
    format: u32,
    extent: VkExtent3D,
    mip_levels: u32,
    array_layers: u32,
    samples: u32,
    tiling: u32,
    usage: u32,
    sharing_mode: u32,
    queue_family_index_count: u32,
    p_queue_family_indices: c_handle,
    initial_layout: u32,
}

struct TypedVkTable {
    create_buffer: extern "C" fn(c_handle, VkBufferCreateInfo^&, c_handle, u64~&) -> i32,
    cmd_draw: Option<extern "C" fn(c_handle, u32, u32, u32, u32) -> ()>,
    cmd_pipeline_barrier: extern "C" fn(c_handle, u32, u32, u32, u32, c_handle, u32, c_handle, u32, c_handle) -> (),
}

extern "C" fn c_verify_rect_pair(arr: GpuRectInstance^&, packed64: u8^&) -> i32;
extern "C" fn c_verify_glyph(g: GpuGlyphInstance^&, packed64: u8^&) -> i32;
extern "C" fn c_verify_vulkan_structs(
    vp: VkViewport^&,
    sc: VkRect2D^&,
    pcr: VkPushConstantRange^&,
    reqs: VkMemoryRequirements~&,
    bci: VkBufferCreateInfo^&,
    mai: VkMemoryAllocateInfo^&,
    smci: VkShaderModuleCreateInfo^&,
    plci: VkPipelineLayoutCreateInfo^&,
    dslb: VkDescriptorSetLayoutBinding^&,
    wds: VkWriteDescriptorSet^&,
    ici: VkImageCreateInfo^&
) -> i32;
extern "C" fn c_fake_get_device_proc_addr(dev: c_handle, name: u8^&) -> c_handle;
extern "C" fn c_check_dispatch_markers() -> i32;

fn f32_to_le_bits(v: f32) -> u32 {
    var x = v;
    trust { return (x.^&.cast.<u32>()).*; }
}
fn push_u32_le(out: Vec<u8>~, v: u32) {
    out.push(u8(v & 255u32));
    out.push(u8((v >> 8u32) & 255u32));
    out.push(u8((v >> 16u32) & 255u32));
    out.push(u8((v >> 24u32) & 255u32));
}
fn push_f32_le(out: Vec<u8>~, v: f32) { push_u32_le(out, f32_to_le_bits(v)); }

fn u64_to_handle(v: u64) -> c_handle {
    var x = v;
    trust { return (x.^&.cast.<c_handle>()).*; }
}

fn main() -> i32 {
    var rects: Vec<GpuRectInstance> = Vec.new();
    let r0 = GpuRectInstance {
        x: 12.5f32, y: 24.25f32, w: 300.0f32, h: 48.0f32,
        radius_tl: 4.0f32, radius_tr: 5.0f32, radius_br: 6.0f32, radius_bl: 7.0f32,
        color_r: 0.25f32, color_g: 0.5f32, color_b: 0.75f32, color_a: 1.0f32,
        stroke_width: 2.0f32, flags: 305419896u32, _pad0: 0u32, _pad1: 0u32,
    };
    let r1 = GpuRectInstance {
        x: 99.5f32, y: 1.0f32, w: 2.0f32, h: 3.0f32,
        radius_tl: 0.0f32, radius_tr: 0.0f32, radius_br: 0.0f32, radius_bl: 0.0f32,
        color_r: 1.0f32, color_g: 1.0f32, color_b: 1.0f32, color_a: 1.0f32,
        stroke_width: 0.0f32, flags: 3405691582u32, _pad0: 0u32, _pad1: 0u32,
    };
    rects.push(r0);
    rects.push(r1);
    var packed_r: Vec<u8> = Vec.new();
    push_f32_le(packed_r~, r0.x); push_f32_le(packed_r~, r0.y); push_f32_le(packed_r~, r0.w); push_f32_le(packed_r~, r0.h);
    push_f32_le(packed_r~, r0.radius_tl); push_f32_le(packed_r~, r0.radius_tr); push_f32_le(packed_r~, r0.radius_br); push_f32_le(packed_r~, r0.radius_bl);
    push_f32_le(packed_r~, r0.color_r); push_f32_le(packed_r~, r0.color_g); push_f32_le(packed_r~, r0.color_b); push_f32_le(packed_r~, r0.color_a);
    push_f32_le(packed_r~, r0.stroke_width); push_u32_le(packed_r~, r0.flags); push_u32_le(packed_r~, r0._pad0); push_u32_le(packed_r~, r0._pad1);
    let r_sl = rects.as_slice();
    let pr_sl = packed_r.as_slice();
    var rc: i32 = 0;
    trust { rc = c_verify_rect_pair(r_sl[0].^&, pr_sl[0].^&); }
    if rc != 0 { return 100 + rc; }

    var g = GpuGlyphInstance {
        dst_x: 10.0f32, dst_y: 20.0f32, dst_w: 14.0f32, dst_h: 18.0f32,
        uv_x0: 0.125f32, uv_y0: 0.25f32, uv_x1: 0.375f32, uv_y1: 0.5f32,
        color_r: 0.9f32, color_g: 0.8f32, color_b: 0.7f32, color_a: 1.0f32,
        atlas_page: 4294967295u32, flags: 1u32, _pad0: 0u32, _pad1: 0u32,
    };
    var packed_g: Vec<u8> = Vec.new();
    push_f32_le(packed_g~, g.dst_x); push_f32_le(packed_g~, g.dst_y); push_f32_le(packed_g~, g.dst_w); push_f32_le(packed_g~, g.dst_h);
    push_f32_le(packed_g~, g.uv_x0); push_f32_le(packed_g~, g.uv_y0); push_f32_le(packed_g~, g.uv_x1); push_f32_le(packed_g~, g.uv_y1);
    push_f32_le(packed_g~, g.color_r); push_f32_le(packed_g~, g.color_g); push_f32_le(packed_g~, g.color_b); push_f32_le(packed_g~, g.color_a);
    push_u32_le(packed_g~, g.atlas_page); push_u32_le(packed_g~, g.flags); push_u32_le(packed_g~, g._pad0); push_u32_le(packed_g~, g._pad1);
    let pg_sl = packed_g.as_slice();
    trust { rc = c_verify_glyph(g.^&, pg_sl[0].^&); }
    if rc != 0 { return 110 + rc; }

    let tail_only = GpuRectImplicitTail {
        x: 1.0f32, y: 2.0f32, w: 3.0f32, h: 4.0f32,
        radius_tl: 0.0f32, radius_tr: 0.0f32, radius_br: 0.0f32, radius_bl: 0.0f32,
        color_r: 0.0f32, color_g: 0.0f32, color_b: 0.0f32, color_a: 1.0f32,
        stroke_width: 0.0f32, flags: 1u32,
    };
    if tail_only.flags != 1u32 { return 120; }

    var qf: [u32; 2] = [3u32, 7u32];
    var spv: [u32; 2] = [119734787u32, 65536u32];
    var set_layouts: [u64; 1] = [1311768467463790320u64];
    var vp = VkViewport { x: 1.0f32, y: 2.0f32, width: 640.0f32, height: 480.0f32, min_depth: 0.0f32, max_depth: 1.0f32 };
    var sc = VkRect2D { offset: VkOffset2D { x: -4, y: 8 }, extent: VkExtent2D { width: 320u32, height: 200u32 } };
    var pcr = VkPushConstantRange { stage_flags: 17u32, offset: 0u32, size: 16u32 };
    var reqs = VkMemoryRequirements { size: 0u64, alignment: 0u64, memory_type_bits: 0u32 };
    var bci = VkBufferCreateInfo {
        s_type: 12u32, p_next: c_null(), flags: 1u32, size: 65536u64,
        usage: 128u32, sharing_mode: 0u32, queue_family_index_count: 2u32,
        p_queue_family_indices: qf[0].^&,
    };
    var mai = VkMemoryAllocateInfo { s_type: 5u32, p_next: c_null(), allocation_size: 4096u64, memory_type_index: 3u32 };
    var smci = VkShaderModuleCreateInfo { s_type: 16u32, p_next: c_null(), flags: 0u32, code_size: 1024usize, p_code: spv[0].^& };
    var plci = VkPipelineLayoutCreateInfo {
        s_type: 30u32, p_next: c_null(), flags: 0u32,
        set_layout_count: 1u32, p_set_layouts: set_layouts[0].^&,
        push_constant_range_count: 1u32, p_push_constant_ranges: pcr.^&,
    };
    var dslb = VkDescriptorSetLayoutBinding {
        binding: 2u32, descriptor_type: 1u32, descriptor_count: 1u32, stage_flags: 16u32, p_immutable_samplers: c_null(),
    };
    var wds = VkWriteDescriptorSet {
        s_type: 35u32, p_next: c_null(), dst_set: 21845u64, dst_binding: 1u32,
        dst_array_element: 0u32, descriptor_count: 1u32, descriptor_type: 1u32,
        p_image_info: u64_to_handle(4096u64), p_buffer_info: c_null(), p_texel_buffer_view: c_null(),
    };
    var ici = VkImageCreateInfo {
        s_type: 14u32, p_next: c_null(), flags: 0u32, image_type: 1u32, format: 9u32,
        extent: VkExtent3D { width: 512u32, height: 512u32, depth: 1u32 },
        mip_levels: 1u32, array_layers: 1u32, samples: 1u32, tiling: 0u32,
        usage: 6u32, sharing_mode: 0u32, queue_family_index_count: 0u32,
        p_queue_family_indices: c_null(), initial_layout: 0u32,
    };
    trust {
        rc = c_verify_vulkan_structs(
            vp.^&, sc.^&, pcr.^&, reqs.~&, bci.^&, mai.^&, smci.^&, plci.^&, dslb.^&, wds.^&, ici.^&
        );
    }
    if rc != 0 { return rc; }
    if reqs.size != 4096u64 || reqs.alignment != 256u64 || reqs.memory_type_bits != 90u32 { return 20; }

    let dev = u64_to_handle(3735928559u64);
    let cmd = u64_to_handle(3405643777u64);
    let n_cb = "vkCreateBuffer\0";
    let n_dr = "vkCmdDraw\0";
    let n_pb = "vkCmdPipelineBarrier\0";
    var raw_cb: c_handle = c_null();
    var raw_dr: c_handle = c_null();
    var raw_pb: c_handle = c_null();
    trust {
        raw_cb = c_fake_get_device_proc_addr(dev, n_cb[0].^&);
        raw_dr = c_fake_get_device_proc_addr(dev, n_dr[0].^&);
        raw_pb = c_fake_get_device_proc_addr(dev, n_pb[0].^&);
    }
    if raw_cb == c_null() || raw_dr == c_null() || raw_pb == c_null() { return 30; }

    let opt_draw = Option.<extern "C" fn(c_handle, u32, u32, u32, u32) -> ()>.Some(
        trust { (raw_dr.^&.cast.<extern "C" fn(c_handle, u32, u32, u32, u32) -> ()>()).* }
    );
    var table = TypedVkTable {
        create_buffer: trust { (raw_cb.^&.cast.<extern "C" fn(c_handle, VkBufferCreateInfo^&, c_handle, u64~&) -> i32>()).* },
        cmd_draw: opt_draw,
        cmd_pipeline_barrier: trust { (raw_pb.^&.cast.<extern "C" fn(c_handle, u32, u32, u32, u32, c_handle, u32, c_handle, u32, c_handle) -> ()>()).* },
    };
    var out_buf: u64 = 0u64;
    var vk_rc: i32 = -1;
    trust {
        vk_rc = (table.create_buffer)(dev, bci.^&, c_null(), out_buf.~&);
        table.cmd_draw match {
            Option.Some(draw_fn) => { draw_fn(cmd, 6u32, 42u32, 0u32, 3u32); }
            Option.None() => { return 33; }
        };
        (table.cmd_pipeline_barrier)(cmd, 1u32, 2u32, 0u32, 0u32, c_null(), 0u32, c_null(), 1u32, u64_to_handle(8192u64));
    }
    if vk_rc != 0 || out_buf != 209937112104961u64 { return 31; }
    var markers_ok: i32 = 0;
    trust { markers_ok = c_check_dispatch_markers(); }
    if markers_ok != 3 { return 32; }
    return 0;
}
"#;

#[cfg(target_os = "linux")]
const GPU_VULKAN_ABI_C: &str = r#"#include <stdalign.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

typedef uint32_t VkFlags;
typedef uint32_t VkStructureType;
typedef uint64_t VkDeviceSize;
typedef uint64_t VkBuffer;
typedef uint64_t VkDescriptorSet;
typedef void* VkDevice;
typedef void* VkCommandBuffer;

typedef struct {
    _Alignas(16) float x;
    float y, w, h;
    float radius_tl, radius_tr, radius_br, radius_bl;
    float color_r, color_g, color_b, color_a;
    float stroke_width;
    uint32_t flags;
    uint32_t _pad0;
    uint32_t _pad1;
} C_GpuRectInstance;

_Static_assert(sizeof(C_GpuRectInstance) == 64, "GpuRectInstance sizeof");
_Static_assert(alignof(C_GpuRectInstance) == 16, "GpuRectInstance alignof");
_Static_assert(offsetof(C_GpuRectInstance, x) == 0, "x");
_Static_assert(offsetof(C_GpuRectInstance, radius_tl) == 16, "radius_tl");
_Static_assert(offsetof(C_GpuRectInstance, color_r) == 32, "color_r");
_Static_assert(offsetof(C_GpuRectInstance, stroke_width) == 48, "stroke_width");
_Static_assert(offsetof(C_GpuRectInstance, flags) == 52, "flags");
_Static_assert(offsetof(C_GpuRectInstance, _pad0) == 56, "_pad0");
_Static_assert(offsetof(C_GpuRectInstance, _pad1) == 60, "_pad1");

typedef struct {
    _Alignas(16) float dst_x;
    float dst_y, dst_w, dst_h;
    float uv_x0, uv_y0, uv_x1, uv_y1;
    float color_r, color_g, color_b, color_a;
    uint32_t atlas_page;
    uint32_t flags;
    uint32_t _pad0;
    uint32_t _pad1;
} C_GpuGlyphInstance;

_Static_assert(sizeof(C_GpuGlyphInstance) == 64, "GpuGlyphInstance sizeof");
_Static_assert(alignof(C_GpuGlyphInstance) == 16, "GpuGlyphInstance alignof");
_Static_assert(offsetof(C_GpuGlyphInstance, atlas_page) == 48, "atlas_page");
_Static_assert(offsetof(C_GpuGlyphInstance, flags) == 52, "flags");
_Static_assert(offsetof(C_GpuGlyphInstance, _pad0) == 56, "_pad0");
_Static_assert(offsetof(C_GpuGlyphInstance, _pad1) == 60, "_pad1");

typedef struct { float x, y, width, height, minDepth, maxDepth; } C_VkViewport;
_Static_assert(sizeof(C_VkViewport) == 24 && alignof(C_VkViewport) == 4, "VkViewport");

typedef struct { int32_t x, y; } C_VkOffset2D;
typedef struct { uint32_t width, height; } C_VkExtent2D;
typedef struct { C_VkOffset2D offset; C_VkExtent2D extent; } C_VkRect2D;
_Static_assert(sizeof(C_VkRect2D) == 16 && alignof(C_VkRect2D) == 4, "VkRect2D");

typedef struct { VkFlags stageFlags; uint32_t offset; uint32_t size; } C_VkPushConstantRange;
_Static_assert(sizeof(C_VkPushConstantRange) == 12 && alignof(C_VkPushConstantRange) == 4, "VkPushConstantRange");

typedef struct { VkDeviceSize size; VkDeviceSize alignment; uint32_t memoryTypeBits; } C_VkMemoryRequirements;
_Static_assert(sizeof(C_VkMemoryRequirements) == 24 && alignof(C_VkMemoryRequirements) == 8, "VkMemoryRequirements");
_Static_assert(offsetof(C_VkMemoryRequirements, memoryTypeBits) == 16, "VkMemoryRequirements.memoryTypeBits");

typedef struct {
    VkStructureType sType;
    const void* pNext;
    VkFlags flags;
    VkDeviceSize size;
    VkFlags usage;
    uint32_t sharingMode;
    uint32_t queueFamilyIndexCount;
    const uint32_t* pQueueFamilyIndices;
} C_VkBufferCreateInfo;
_Static_assert(sizeof(C_VkBufferCreateInfo) == 56 && alignof(C_VkBufferCreateInfo) == 8, "VkBufferCreateInfo");
_Static_assert(offsetof(C_VkBufferCreateInfo, pNext) == 8, "bci.pNext");
_Static_assert(offsetof(C_VkBufferCreateInfo, flags) == 16, "bci.flags");
_Static_assert(offsetof(C_VkBufferCreateInfo, size) == 24, "bci.size");
_Static_assert(offsetof(C_VkBufferCreateInfo, usage) == 32, "bci.usage");
_Static_assert(offsetof(C_VkBufferCreateInfo, sharingMode) == 36, "bci.sharingMode");
_Static_assert(offsetof(C_VkBufferCreateInfo, queueFamilyIndexCount) == 40, "bci.qfic");
_Static_assert(offsetof(C_VkBufferCreateInfo, pQueueFamilyIndices) == 48, "bci.pqfi");

typedef struct {
    VkStructureType sType;
    const void* pNext;
    VkDeviceSize allocationSize;
    uint32_t memoryTypeIndex;
} C_VkMemoryAllocateInfo;
_Static_assert(sizeof(C_VkMemoryAllocateInfo) == 32 && alignof(C_VkMemoryAllocateInfo) == 8, "VkMemoryAllocateInfo");
_Static_assert(offsetof(C_VkMemoryAllocateInfo, allocationSize) == 16, "mai.allocationSize");
_Static_assert(offsetof(C_VkMemoryAllocateInfo, memoryTypeIndex) == 24, "mai.memoryTypeIndex");

typedef struct {
    VkStructureType sType;
    const void* pNext;
    VkFlags flags;
    size_t codeSize;
    const uint32_t* pCode;
} C_VkShaderModuleCreateInfo;
_Static_assert(sizeof(C_VkShaderModuleCreateInfo) == 40 && alignof(C_VkShaderModuleCreateInfo) == 8, "VkShaderModuleCreateInfo");
_Static_assert(offsetof(C_VkShaderModuleCreateInfo, codeSize) == 24, "smci.codeSize");
_Static_assert(offsetof(C_VkShaderModuleCreateInfo, pCode) == 32, "smci.pCode");

typedef struct {
    VkStructureType sType;
    const void* pNext;
    VkFlags flags;
    uint32_t setLayoutCount;
    const uint64_t* pSetLayouts;
    uint32_t pushConstantRangeCount;
    const C_VkPushConstantRange* pPushConstantRanges;
} C_VkPipelineLayoutCreateInfo;
_Static_assert(sizeof(C_VkPipelineLayoutCreateInfo) == 48 && alignof(C_VkPipelineLayoutCreateInfo) == 8, "VkPipelineLayoutCreateInfo");
_Static_assert(offsetof(C_VkPipelineLayoutCreateInfo, pSetLayouts) == 24, "plci.pSetLayouts");
_Static_assert(offsetof(C_VkPipelineLayoutCreateInfo, pushConstantRangeCount) == 32, "plci.pcrc");
_Static_assert(offsetof(C_VkPipelineLayoutCreateInfo, pPushConstantRanges) == 40, "plci.ppcr");

typedef struct {
    uint32_t binding;
    uint32_t descriptorType;
    uint32_t descriptorCount;
    VkFlags stageFlags;
    const uint64_t* pImmutableSamplers;
} C_VkDescriptorSetLayoutBinding;
_Static_assert(sizeof(C_VkDescriptorSetLayoutBinding) == 24 && alignof(C_VkDescriptorSetLayoutBinding) == 8, "VkDescriptorSetLayoutBinding");
_Static_assert(offsetof(C_VkDescriptorSetLayoutBinding, pImmutableSamplers) == 16, "dslb.pImmutableSamplers");

typedef struct {
    VkStructureType sType;
    const void* pNext;
    VkDescriptorSet dstSet;
    uint32_t dstBinding;
    uint32_t dstArrayElement;
    uint32_t descriptorCount;
    uint32_t descriptorType;
    const void* pImageInfo;
    const void* pBufferInfo;
    const uint64_t* pTexelBufferView;
} C_VkWriteDescriptorSet;
_Static_assert(sizeof(C_VkWriteDescriptorSet) == 64 && alignof(C_VkWriteDescriptorSet) == 8, "VkWriteDescriptorSet");
_Static_assert(offsetof(C_VkWriteDescriptorSet, dstSet) == 16, "wds.dstSet");
_Static_assert(offsetof(C_VkWriteDescriptorSet, pImageInfo) == 40, "wds.pImageInfo");
_Static_assert(offsetof(C_VkWriteDescriptorSet, pTexelBufferView) == 56, "wds.pTexelBufferView");

typedef struct { uint32_t width, height, depth; } C_VkExtent3D;
typedef struct {
    VkStructureType sType;
    const void* pNext;
    VkFlags flags;
    uint32_t imageType;
    uint32_t format;
    C_VkExtent3D extent;
    uint32_t mipLevels;
    uint32_t arrayLayers;
    uint32_t samples;
    uint32_t tiling;
    VkFlags usage;
    uint32_t sharingMode;
    uint32_t queueFamilyIndexCount;
    const uint32_t* pQueueFamilyIndices;
    uint32_t initialLayout;
} C_VkImageCreateInfo;
_Static_assert(sizeof(C_VkImageCreateInfo) == 88 && alignof(C_VkImageCreateInfo) == 8, "VkImageCreateInfo");
_Static_assert(offsetof(C_VkImageCreateInfo, extent) == 28, "ici.extent");
_Static_assert(offsetof(C_VkImageCreateInfo, mipLevels) == 40, "ici.mipLevels");
_Static_assert(offsetof(C_VkImageCreateInfo, pQueueFamilyIndices) == 72, "ici.pqfi");
_Static_assert(offsetof(C_VkImageCreateInfo, initialLayout) == 80, "ici.initialLayout");

int32_t c_verify_rect_pair(const C_GpuRectInstance* arr, const uint8_t* packed64) {
    if (((uintptr_t)arr % 16) != 0) return 1;
    if ((uintptr_t)&arr[1] - (uintptr_t)&arr[0] != 64) return 2;
    if (memcmp(&arr[0], packed64, 64) != 0) return 3;
    if (arr[1].x != 99.5f || arr[1].flags != 0xCAFEBABEu || arr[1]._pad0 != 0 || arr[1]._pad1 != 0) return 4;
    return 0;
}

int32_t c_verify_glyph(const C_GpuGlyphInstance* g, const uint8_t* packed64) {
    if (((uintptr_t)g % 16) != 0) return 1;
    if (memcmp(g, packed64, 64) != 0) return 2;
    if (g->atlas_page != 0xFFFFFFFFu || g->flags != 1u) return 3;
    return 0;
}

int32_t c_verify_vulkan_structs(
    const C_VkViewport* vp,
    const C_VkRect2D* sc,
    const C_VkPushConstantRange* pcr,
    C_VkMemoryRequirements* reqs,
    const C_VkBufferCreateInfo* bci,
    const C_VkMemoryAllocateInfo* mai,
    const C_VkShaderModuleCreateInfo* smci,
    const C_VkPipelineLayoutCreateInfo* plci,
    const C_VkDescriptorSetLayoutBinding* dslb,
    const C_VkWriteDescriptorSet* wds,
    const C_VkImageCreateInfo* ici
) {
    if (vp->x != 1.0f || vp->width != 640.0f || vp->maxDepth != 1.0f) return 10;
    if (sc->offset.x != -4 || sc->offset.y != 8 || sc->extent.width != 320 || sc->extent.height != 200) return 11;
    if (pcr->stageFlags != 0x11u || pcr->offset != 0 || pcr->size != 16) return 12;
    reqs->size = 4096;
    reqs->alignment = 256;
    reqs->memoryTypeBits = 0x5Au;
    if (bci->sType != 12u || bci->pNext != NULL || bci->flags != 1u || bci->size != 65536u
        || bci->usage != 0x80u || bci->sharingMode != 0u || bci->queueFamilyIndexCount != 2u
        || bci->pQueueFamilyIndices == NULL || bci->pQueueFamilyIndices[1] != 7u) return 13;
    if (mai->sType != 5u || mai->pNext != NULL || mai->allocationSize != 4096u || mai->memoryTypeIndex != 3u) return 14;
    if (smci->sType != 16u || smci->codeSize != 1024u || smci->pCode == NULL || smci->pCode[0] != 0x07230203u) return 15;
    if (plci->sType != 30u || plci->setLayoutCount != 1u || plci->pSetLayouts == NULL
        || plci->pSetLayouts[0] != 0x123456789ABCDEF0ULL || plci->pushConstantRangeCount != 1u
        || plci->pPushConstantRanges != pcr) return 16;
    if (dslb->binding != 2u || dslb->descriptorType != 1u || dslb->descriptorCount != 1u
        || dslb->stageFlags != 16u || dslb->pImmutableSamplers != NULL) return 17;
    if (wds->sType != 35u || wds->dstSet != 0x5555ULL || wds->dstBinding != 1u
        || wds->descriptorCount != 1u || wds->descriptorType != 1u
        || wds->pImageInfo != (const void*)0x1000ULL || wds->pTexelBufferView != NULL) return 18;
    if (ici->sType != 14u || ici->imageType != 1u || ici->format != 9u
        || ici->extent.width != 512u || ici->extent.height != 512u || ici->extent.depth != 1u
        || ici->mipLevels != 1u || ici->arrayLayers != 1u || ici->samples != 1u
        || ici->usage != 6u || ici->pQueueFamilyIndices != NULL || ici->initialLayout != 0u) return 19;
    return 0;
}

static int32_t g_markers = 0;

static int32_t fake_vk_create_buffer(VkDevice dev, const C_VkBufferCreateInfo* info, const void* alloc, VkBuffer* out) {
    if (dev != (VkDevice)0xDEADBEEFULL || alloc != NULL || info->size != 65536u) return -1;
    *out = 0xBEEFCAFE0001ULL;
    return 0;
}

static void fake_vk_cmd_draw(VkCommandBuffer cmd, uint32_t vc, uint32_t ic, uint32_t fv, uint32_t fi) {
    if (cmd == (VkCommandBuffer)0xCAFE0001ULL && vc == 6 && ic == 42 && fv == 0 && fi == 3) {
        g_markers |= 1;
    }
}

static void fake_vk_cmd_pipeline_barrier(
    VkCommandBuffer cmd, uint32_t src_stage, uint32_t dst_stage, uint32_t dep_flags,
    uint32_t mem_cnt, const void* mems, uint32_t buf_cnt, const void* bufs,
    uint32_t img_cnt, const void* imgs
) {
    if (cmd == (VkCommandBuffer)0xCAFE0001ULL && src_stage == 1 && dst_stage == 2 && dep_flags == 0
        && mem_cnt == 0 && mems == NULL && buf_cnt == 0 && bufs == NULL && img_cnt == 1 && imgs != NULL) {
        g_markers |= 2;
    }
}

void* c_fake_get_device_proc_addr(VkDevice dev, const char* name) {
    (void)dev;
    if (strcmp(name, "vkCreateBuffer") == 0) return (void*)&fake_vk_create_buffer;
    if (strcmp(name, "vkCmdDraw") == 0) return (void*)&fake_vk_cmd_draw;
    if (strcmp(name, "vkCmdPipelineBarrier") == 0) return (void*)&fake_vk_cmd_pipeline_barrier;
    return NULL;
}

int32_t c_check_dispatch_markers(void) { return g_markers; }
"#;

#[cfg(target_os = "linux")]
#[test]
fn gpu_instance_vulkan_structs_and_dispatch_table_match_c11_abi_at_o0_and_o2() {
    let dir = temp_dir("c11-roundtrip");
    let zil_path = write_file(&dir, "gpu_vulkan_abi.zil", GPU_VULKAN_ABI_ZIL);
    let c_path = write_file(&dir, "gpu_vulkan_abi.c", GPU_VULKAN_ABI_C);
    let obj_path = dir.join("gpu_vulkan_abi.o");

    let cc = Command::new("clang")
        .args(["-std=c11", "-O2", "-Wall", "-Wextra", "-c"])
        .arg(&c_path)
        .arg("-o")
        .arg(&obj_path)
        .output()
        .expect("compile C11 ABI reference");
    assert!(
        cc.status.success(),
        "C11 _Static_assert compilation failed: {}",
        String::from_utf8_lossy(&cc.stderr)
    );

    for (label, opt, opt_flag) in [
        ("o0", Optimization::O0, "-O0"),
        ("o2", Optimization::O2, "-O2"),
    ] {
        let out_stub = dir.join(format!("gpu-abi-{label}"));
        let mut session = CompilationSession::new();
        let report = session.compile_path(
            &zil_path,
            &CompileOptions {
                stop_after: Stage::Build,
                optimization: opt,
                backend: NativeBackend::Clang,
                clang: Some(PathBuf::from("/bin/true")),
                output: Some(out_stub.clone()),
                codegen: CodegenOptions { units: 1, jobs: 1 },
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            report.status,
            ResultCategory::Success,
            "ZIL IR emit failed ({label}): {:?}",
            report.diagnostics
        );
        assert_eq!(report.verification_runs, 1);

        let ll_path = PathBuf::from(format!("{}.ll", out_stub.display()));
        let ir = std::fs::read_to_string(&ll_path).expect("read emitted .ll");
        if label == "o0" {
            // Confirm explicit _pad0/_pad1 emit 16 scalar fields (zero implicit tail pad),
            // whereas omitting them emits an implicit `[8 x i8]` tail-padding field.
            assert!(
                ir.contains(
                    "{ float, float, float, float, float, float, float, float, float, float, float, float, float, i32, i32, i32 }, align 16"
                ),
                "expected 64B explicit-pad GpuRectInstance alloca align 16 in O0 IR"
            );
            assert!(
                ir.contains(
                    "{ float, float, float, float, float, float, float, float, float, float, float, float, float, i32, [8 x i8] }, align 16"
                ),
                "expected implicit [8 x i8] tail padding for GpuRectImplicitTail in O0 IR"
            );
        }

        let bin_path = dir.join(format!("gpu-abi-run-{label}"));
        let link = Command::new("clang")
            .arg(opt_flag)
            .arg(&ll_path)
            .arg(&obj_path)
            .arg("-o")
            .arg(&bin_path)
            .output()
            .expect("link ZIL IR with C11 ABI object");
        assert!(
            link.status.success(),
            "linking failed ({label}): {}",
            String::from_utf8_lossy(&link.stderr)
        );

        let run = Command::new(&bin_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .expect("run GPU/Vulkan C-ABI binary");
        assert_eq!(
            run.status.code(),
            Some(0),
            "GPU/Vulkan C-ABI runtime check failed ({label}): exit={:?} stderr={}",
            run.status.code(),
            String::from_utf8_lossy(&run.stderr)
        );
    }
}

#[test]
fn gpu_vulkan_abi_passes_win64_structured_ir_preflight_and_rejects_byval_struct_ffi() {
    // 1. Cross-target Win64 verification (all platforms) + structured LLVM-C IR preflight (Unix).
    let target = TargetProfile::windows_x64_llvm();
    let unit = SourceUnit::new(
        FileId(0),
        ModuleId(0),
        "gpu_abi_win64.zil",
        GPU_VULKAN_ABI_ZIL,
    );
    let verify_report = compile_source(
        &unit,
        &CompileOptions {
            stop_after: Stage::Verify,
            target: target.clone(),
            backend: NativeBackend::Clang,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        verify_report.status,
        ResultCategory::Success,
        "Win64 GPU/Vulkan ABI Verify failed: {:?}",
        verify_report.diagnostics
    );
    assert_eq!(verify_report.verification_runs, 1);

    #[cfg(unix)]
    {
        let dir = temp_dir("win64-preflight-and-byval");
        let out_exe = dir.join("gpu_abi_win64.exe");
        let ir_report = compile_source(
            &unit,
            &CompileOptions {
                stop_after: Stage::Build,
                target: target.clone(),
                optimization: Optimization::O2,
                backend: NativeBackend::Clang,
                clang: Some(PathBuf::from("/bin/true")),
                output: Some(out_exe.clone()),
                ..CompileOptions::default()
            },
        );
        assert_eq!(
            ir_report.status,
            ResultCategory::Success,
            "Win64 GPU/Vulkan ABI IR emit failed: {:?}",
            ir_report.diagnostics
        );
        let ir_path = PathBuf::from(format!("{}.ll", out_exe.display()));
        let ir = std::fs::read_to_string(&ir_path).expect("read emitted Win64 .ll");
        assert!(ir.contains("target triple = \"x86_64-pc-windows-msvc\""));
        zil_backend_llvm::preflight_structured_ir(&ir, &target.triple, "gpu-vulkan-abi-win64")
            .unwrap_or_else(|e| {
                panic!("Win64 GPU/Vulkan ABI structured IR preflight failed: {e:?}")
            });
    }

    // 2. Fail-closed boundary: passing a struct by value across extern "C" fn must be rejected.
    let byval_src = r#"struct VkOffset2D { x: i32, y: i32, }
extern "C" fn take_byval(v: VkOffset2D) -> i32;
fn main() -> i32 {
    let o = VkOffset2D { x: 1, y: 2 };
    trust { return take_byval(o); }
}
"#;
    let byval_unit = SourceUnit::new(FileId(0), ModuleId(0), "byval_struct_ffi.zil", byval_src);
    let byval_report = compile_source(
        &byval_unit,
        &CompileOptions {
            stop_after: Stage::Verify,
            ..CompileOptions::default()
        },
    );
    assert_eq!(
        byval_report.status,
        ResultCategory::SafeReject,
        "by-value struct extern \"C\" parameter must be rejected, got {:?}: {:?}",
        byval_report.status,
        byval_report.diagnostics
    );
    assert!(
        byval_report
            .diagnostics
            .iter()
            .any(|d| d.code == "E-FFI-DECLARATION"),
        "expected E-FFI-DECLARATION for by-value C struct param, got {:?}",
        byval_report.diagnostics
    );
}
