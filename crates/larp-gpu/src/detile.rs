//! GPU compute texture detiler (`cs_5_1`), ported from Neptune.
//!
//! Provides a D3D12 compute shader capable of detiling Xbox swizzled surfaces
//! (`SW_256B_*`, `SW_4KB_*`, `SW_64KB_*`, 2D/Array/3D) directly from
//! `larp_formats::texture::GpuFlips`. Opt-in via `LARP_GPU_DETILE=1` so
//! `texevents` / `mips`'s async background-thread coalesced CPU detiler
//! (`Rows4x16` / `Rows2x32`) remains the zero-sync default.

use std::sync::OnceLock;

use larp_formats::texture::GpuFlips;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_COMPUTE_PIPELINE_STATE_DESC, D3D12_SHADER_BYTECODE, ID3D12Device, ID3D12PipelineState,
    ID3D12RootSignature,
};
use windows::core::s;

/// Whether GPU compute detiling is enabled (`LARP_GPU_DETILE=1`).
#[allow(dead_code)]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("LARP_GPU_DETILE").is_some_and(|v| v == "1"))
}

const SOURCE: &str = r#"
#define RS "RootFlags(0), SRV(t0), UAV(u0), RootConstants(num32BitConstants=40, b0)"

ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);

cbuffer Params : register(b0) {
    uint4 pc[10];
};

#define src_mip_base    (pc[5].y)
#define src_slice_size  (pc[5].z)
#define dst_base        (pc[5].w)
#define width           (pc[6].x)
#define height          (pc[6].y)
#define depth           (pc[6].z)
#define elem_bytes      (pc[6].w)
#define dst_row_pitch   (pc[7].x)
#define dst_slice_pitch (pc[7].y)
#define bw              (pc[7].z)
#define bh              (pc[7].w)
#define bd              (pc[8].x)
#define pitch_blks      (pc[8].y)
#define block_log2      (pc[8].z)
#define xor_val         (pc[8].w)
#define tail_x          (pc[9].x)
#define tail_y          (pc[9].y)
#define tail_z          (pc[9].z)
#define slice_flags     (pc[9].w)

uint eval_in_block(uint xt, uint yt, uint zt) {
    uint acc = xor_val;
    [unroll]
    for (uint b = 0; b < 14; ++b) {
        uint mask = 1u << b;
        uint xy = pc[b >> 2u][b & 3u];
        if ((xt & mask) != 0) acc ^= (xy & 0xffffu);
        if ((yt & mask) != 0) acc ^= (xy >> 16);
    }
    [unroll]
    for (uint i = 0; i < 7; ++i) {
        uint idx = 14u + i;
        uint pz = pc[idx >> 2u][idx & 3u];
        uint b0 = i * 2u;
        uint b1 = b0 + 1u;
        if ((zt & (1u << b0)) != 0) acc ^= (pz & 0xffffu);
        if ((zt & (1u << b1)) != 0) acc ^= (pz >> 16);
    }
    return acc;
}

uint tiled_offset(uint x, uint y, uint z) {
    uint slice = ((slice_flags & 0x80000000u) != 0) ? ((bd > 1u) ? (z / bd) : z) : (slice_flags & 0x7fffffffu);
    uint z_coord = ((slice_flags & 0x80000000u) != 0) ? ((bd > 1u) ? (z % bd) : 0u) : 0u;
    uint xt = x + tail_x;
    uint yt = y + tail_y;
    uint zt = z_coord + tail_z;
    uint y_blk = (yt >= bh && bh > 0) ? (yt / bh) : 0u;
    uint x_blk = (xt >= bw && bw > 0) ? (xt / bw) : 0u;
    uint blk_idx = y_blk * pitch_blks + x_blk;
    uint in_blk = eval_in_block(xt, yt, zt);
    return src_mip_base + slice * src_slice_size + (blk_idx << block_log2) + in_blk;
}

[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 dtid : SV_DispatchThreadID) {
    uint y = dtid.y;
    uint z = dtid.z;
    if (y >= height || z >= depth) {
        return;
    }
    uint row_off = dst_base + z * dst_slice_pitch + y * dst_row_pitch;
    if (elem_bytes == 16u) {
        if (dtid.x >= width) return;
        uint soff = tiled_offset(dtid.x, y, z);
        dst.Store4(row_off + dtid.x * 16u, src.Load4(soff));
    } else if (elem_bytes == 8u) {
        if (dtid.x >= width) return;
        uint soff = tiled_offset(dtid.x, y, z);
        dst.Store2(row_off + dtid.x * 8u, src.Load2(soff));
    } else if (elem_bytes == 4u) {
        if (dtid.x >= width) return;
        uint soff = tiled_offset(dtid.x, y, z);
        dst.Store(row_off + dtid.x * 4u, src.Load(soff));
    } else if (elem_bytes == 2u) {
        uint x0 = dtid.x * 2u;
        if (x0 >= width) return;
        uint s0 = tiled_offset(x0, y, z);
        uint w0 = (src.Load(s0 & ~3u) >> ((s0 & 3u) * 8u)) & 0xffffu;
        uint w1 = 0u;
        if (x0 + 1u < width) {
            uint s1 = tiled_offset(x0 + 1u, y, z);
            w1 = (src.Load(s1 & ~3u) >> ((s1 & 3u) * 8u)) & 0xffffu;
        }
        dst.Store(row_off + x0 * 2u, w0 | (w1 << 16));
    } else if (elem_bytes == 1u) {
        uint x0 = dtid.x * 4u;
        if (x0 >= width) return;
        uint packed = 0u;
        [unroll]
        for (uint k = 0u; k < 4u; ++k) {
            if (x0 + k < width) {
                uint sk = tiled_offset(x0 + k, y, z);
                uint b = (src.Load(sk & ~3u) >> ((sk & 3u) * 8u)) & 0xffu;
                packed |= (b << (k * 8u));
            }
        }
        dst.Store(row_off + x0, packed);
    }
}
"#;

/// Packed 40-DWORD root constants passed to the `cs_5_1` compute detiler.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
#[allow(dead_code)]
pub(crate) struct DetileParams {
    pub(crate) flips_xy: [u32; 14],
    pub(crate) flips_z: [u32; 7],
    pub(crate) src_mip_base: u32,
    pub(crate) src_slice_size: u32,
    pub(crate) dst_base: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) depth: u32,
    pub(crate) elem_bytes: u32,
    pub(crate) dst_row_pitch: u32,
    pub(crate) dst_slice_pitch: u32,
    pub(crate) bw: u32,
    pub(crate) bh: u32,
    pub(crate) bd: u32,
    pub(crate) pitch_blks: u32,
    pub(crate) block_log2: u32,
    pub(crate) xor_val: u32,
    pub(crate) tail_x: u32,
    pub(crate) tail_y: u32,
    pub(crate) tail_z: u32,
    pub(crate) slice_flags: u32,
}

const _: () = assert!(size_of::<DetileParams>() == 40 * 4);

impl DetileParams {
    #[allow(dead_code, clippy::too_many_arguments)]
    pub(crate) fn pack(
        gpu_flips: &GpuFlips,
        src_mip_base: u32,
        src_slice_size: u32,
        dst_base: u32,
        width: u32,
        height: u32,
        depth: u32,
        elem_bytes: u32,
        dst_row_pitch: u32,
        dst_slice_pitch: u32,
        pitch_blks: u32,
        tail: [u32; 3],
        slice: u32,
        is_3d: bool,
    ) -> Self {
        let mut flips_xy = [0u32; 14];
        for i in 0..14 {
            let fx = gpu_flips.flips[0][i] & 0xffff;
            let fy = gpu_flips.flips[1][i] & 0xffff;
            flips_xy[i] = fx | (fy << 16);
        }
        let mut flips_z = [0u32; 7];
        for (i, dst) in flips_z.iter_mut().enumerate() {
            let f0 = gpu_flips.flips[2][i * 2] & 0xffff;
            let f1 = gpu_flips.flips[2][i * 2 + 1] & 0xffff;
            *dst = f0 | (f1 << 16);
        }
        Self {
            flips_xy,
            flips_z,
            src_mip_base,
            src_slice_size,
            dst_base,
            width,
            height,
            depth,
            elem_bytes,
            dst_row_pitch,
            dst_slice_pitch,
            bw: gpu_flips.block_dims[0],
            bh: gpu_flips.block_dims[1],
            bd: gpu_flips.block_dims[2],
            pitch_blks,
            block_log2: gpu_flips.block_log2,
            xor_val: gpu_flips.xor,
            tail_x: tail[0],
            tail_y: tail[1],
            tail_z: tail[2],
            slice_flags: if is_3d { 0x8000_0000 } else { slice & 0x7fff_ffff },
        }
    }

    #[allow(dead_code)]
    pub(crate) fn groups(&self) -> (u32, u32, u32) {
        let gx = match self.elem_bytes {
            1 => self.width.div_ceil(32),
            2 => self.width.div_ceil(16),
            _ => self.width.div_ceil(8),
        };
        (gx.max(1), self.height.div_ceil(8).max(1), self.depth.max(1))
    }
}

#[allow(dead_code)]
pub(crate) struct Pass {
    pub(crate) root: ID3D12RootSignature,
    pub(crate) pso: ID3D12PipelineState,
}

/// Compiles the `cs_5_1` detile HLSL blob (usable both for runtime pipeline
/// creation and offline compilation unit tests).
pub(crate) fn compile_bytecode() -> windows::core::Result<Vec<u8>> {
    let mut code = None;
    let mut errors = None;
    // SAFETY: valid HLSL string and out pointers.
    let compiled = unsafe {
        D3DCompile(
            SOURCE.as_ptr().cast(),
            SOURCE.len(),
            s!("detile.hlsl"),
            None,
            None,
            s!("main"),
            s!("cs_5_1"),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    let blob_bytes = |b: &windows::Win32::Graphics::Direct3D::ID3DBlob| -> Vec<u8> {
        // SAFETY: valid compiled/error blob.
        unsafe { std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize()) }.to_vec()
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            tracing::warn!("detile compute compile: {}", String::from_utf8_lossy(&blob_bytes(&errors)));
        }
        return Err(e);
    }
    Ok(blob_bytes(&code.ok_or_else(windows::core::Error::empty)?))
}

#[allow(dead_code)]
pub(crate) fn compile_pass(device: &ID3D12Device) -> windows::core::Result<Pass> {
    let bytes = compile_bytecode()?;
    // SAFETY: compiled DXBC with embedded root signature.
    unsafe {
        let root: ID3D12RootSignature = device.CreateRootSignature(0, &bytes)?;
        let pso = device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: bytes.as_ptr().cast(),
                BytecodeLength: bytes.len(),
            },
            ..Default::default()
        })?;
        Ok(Pass { root, pso })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_formats::texture::{Desc, Dimension, Layout, Swizzle};

    #[test]
    fn detile_compute_shader_compiles_cleanly() {
        let bc = compile_bytecode().expect("cs_5_1 detile shader must compile");
        assert!(bc.len() > 256);
        assert_eq!(&bc[..4], b"DXBC");
    }

    #[test]
    fn detile_params_pack_and_groups_match_layout() {
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d,
            width: 512,
            height: 512,
            depth: 1,
            mips: 4,
            element_bytes: 16,
            block: 4,
            samples: 1,
            swizzle: Swizzle::SW_64KB_S,
        })
        .unwrap();
        let gf = layout.gpu_flips().unwrap();
        let m = &layout.mips[0];
        let p = DetileParams::pack(
            &gf,
            m.offset as u32,
            layout.slice_size as u32,
            0,
            m.width,
            m.height,
            1,
            16,
            m.width * 16,
            m.width * m.height * 16,
            m.pitch / gf.block_dims[0],
            [0, 0, 0],
            0,
            false,
        );
        assert_eq!(p.groups(), (m.width.div_ceil(8), m.height.div_ceil(8), 1));
        assert_eq!(p.block_log2, 16);
    }
}
