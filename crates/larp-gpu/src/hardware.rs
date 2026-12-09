//! Cross-vendor GPU hardware detection, VRAM tiering, and ReBAR capability
//! profiling (ported from Neptune's `hardware.rs`).
//!
//! Classifies the active host D3D12 adapter by vendor (NVIDIA, AMD, Intel),
//! architecture generation, dedicated VRAM tier (`Compact`, `Standard`,
//! `Large`), wave lane width, DXR tier, and ReBAR (`GPU_UPLOAD_HEAP`) support
//! so diagnostics (`larp doctor`) and VRAM-sensitive defaults work across all
//! hardware vendors from a single binary.

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{
    D3D12CreateDevice, D3D12_FEATURE_D3D12_OPTIONS, D3D12_FEATURE_D3D12_OPTIONS1,
    D3D12_FEATURE_D3D12_OPTIONS5, D3D12_FEATURE_D3D12_OPTIONS7, D3D12_FEATURE_D3D12_OPTIONS12,
    D3D12_FEATURE_D3D12_OPTIONS16, D3D12_FEATURE_DATA_D3D12_OPTIONS,
    D3D12_FEATURE_DATA_D3D12_OPTIONS1, D3D12_FEATURE_DATA_D3D12_OPTIONS5,
    D3D12_FEATURE_DATA_D3D12_OPTIONS7, D3D12_FEATURE_DATA_D3D12_OPTIONS12,
    D3D12_FEATURE_DATA_D3D12_OPTIONS16, D3D12_FEATURE_DATA_SHADER_MODEL,
    D3D12_FEATURE_SHADER_MODEL, D3D12_MESH_SHADER_TIER_1, D3D12_RAYTRACING_TIER_1_0,
    D3D12_RAYTRACING_TIER_1_1, D3D_SHADER_MODEL_6_6, ID3D12Device,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
};

/// Dedicated VRAM capacity tier used to size default streaming/cache caps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VramTier {
    /// <= 9.5 GiB dedicated VRAM (6–8 GB class GPUs: RTX 2070S/3070/4060, RX 6600/7600, Arc A750).
    Compact,
    /// 9.5–14.5 GiB dedicated VRAM (10–12 GB class GPUs: RTX 3080/4070, RX 6700 XT/7700 XT).
    Standard,
    /// >= 14.5 GiB dedicated VRAM (16–32 GB class GPUs: RTX 4080/4090/5090, RX 7900 XTX, Arc A770 16GB).
    Large,
}

impl VramTier {
    /// Classifies a dedicated VRAM size in MiB into a tier.
    pub fn from_vram_mb(vram_mb: u64) -> Self {
        if vram_mb < 9_728 {
            Self::Compact
        } else if vram_mb < 14_848 {
            Self::Standard
        } else {
            Self::Large
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Large => "large",
        }
    }
}

/// PCI hardware vendor of the active D3D12 adapter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuVendor {
    Nvidia,
    Amd,
    Intel,
    Unknown(u32),
}

impl GpuVendor {
    pub fn from_vendor_id(vendor_id: u32) -> Self {
        match vendor_id {
            0x10de => Self::Nvidia,
            0x1002 => Self::Amd,
            0x8086 => Self::Intel,
            other => Self::Unknown(other),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Nvidia => "NVIDIA",
            Self::Amd => "AMD",
            Self::Intel => "Intel",
            Self::Unknown(_) => "Unknown",
        }
    }
}

/// Coarse GPU architecture generation inferred from PCI vendor + adapter string.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuGeneration {
    NvidiaBlackwell,
    NvidiaAda,
    NvidiaAmpere,
    NvidiaTuring,
    AmdRdna4,
    AmdRdna3,
    AmdRdna2,
    IntelBattlemage,
    IntelAlchemist,
    Unknown,
}

impl GpuGeneration {
    pub fn detect(vendor: GpuVendor, adapter_name: &str) -> Self {
        let up = adapter_name.to_ascii_uppercase();
        match vendor {
            GpuVendor::Nvidia => {
                if crate::host::is_nvidia_blackwell_description(adapter_name) {
                    Self::NvidiaBlackwell
                } else if up.contains("RTX 40") || up.contains("RTX 4") && up.contains("ADA") {
                    Self::NvidiaAda
                } else if up.contains("RTX 30") || up.contains("RTX A") {
                    Self::NvidiaAmpere
                } else if up.contains("RTX 20") || up.contains("GTX 16") {
                    Self::NvidiaTuring
                } else {
                    Self::Unknown
                }
            }
            GpuVendor::Amd => {
                if up.contains("RX 90") || up.contains("RDNA 4") || up.contains("RDNA4") {
                    Self::AmdRdna4
                } else if up.contains("RX 7") || up.contains("780M") || up.contains("890M") {
                    Self::AmdRdna3
                } else if up.contains("RX 6") || up.contains("680M") {
                    Self::AmdRdna2
                } else {
                    Self::Unknown
                }
            }
            GpuVendor::Intel => {
                if up.contains("ARC B") || up.contains("B580") || up.contains("B570") || up.contains("140V") {
                    Self::IntelBattlemage
                } else if up.contains("ARC A") || up.contains("A770") || up.contains("A750") || up.contains("A580") || up.contains("A380") {
                    Self::IntelAlchemist
                } else {
                    Self::Unknown
                }
            }
            GpuVendor::Unknown(_) => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::NvidiaBlackwell => "Blackwell",
            Self::NvidiaAda => "Ada",
            Self::NvidiaAmpere => "Ampere",
            Self::NvidiaTuring => "Turing",
            Self::AmdRdna4 => "RDNA4",
            Self::AmdRdna3 => "RDNA3",
            Self::AmdRdna2 => "RDNA2",
            Self::IntelBattlemage => "Battlemage",
            Self::IntelAlchemist => "Alchemist",
            Self::Unknown => "Unknown",
        }
    }

    /// Native NVIDIA DLSS Frame Generation multiplier capability.
    pub fn native_dlss_fg_max(self) -> u32 {
        match self {
            Self::NvidiaBlackwell => 4,
            Self::NvidiaAda => 2,
            _ => 0,
        }
    }
}

/// Probed hardware capabilities of the active D3D12 host adapter.
#[derive(Clone, Debug)]
pub struct HardwareProfile {
    pub adapter_name: String,
    pub vendor: GpuVendor,
    pub generation: GpuGeneration,
    pub vendor_id: u32,
    pub device_id: u32,
    pub vram_dedicated_mb: u64,
    pub tier: VramTier,
    pub wave_min: u32,
    pub wave_max: u32,
    pub dxr_tier: &'static str,
    pub gpu_upload_heap: bool,
    pub enhanced_barriers: bool,
}

impl HardwareProfile {
    /// Probes capabilities from a live D3D12 device and its DXGI adapter descriptor.
    pub fn probe(device: &ID3D12Device, desc: Option<&DXGI_ADAPTER_DESC1>) -> Self {
        let (adapter_name, vendor_id, device_id, vram_dedicated_mb) = match desc {
            Some(d) => {
                let len = d.Description.iter().position(|&c| c == 0).unwrap_or(d.Description.len());
                (
                    String::from_utf16_lossy(&d.Description[..len]),
                    d.VendorId,
                    d.DeviceId,
                    (d.DedicatedVideoMemory as u64) >> 20,
                )
            }
            None => (String::from("Unknown D3D12 Adapter"), 0, 0, 0),
        };
        let vendor = GpuVendor::from_vendor_id(vendor_id);
        let generation = GpuGeneration::detect(vendor, &adapter_name);
        let tier = VramTier::from_vram_mb(vram_dedicated_mb);

        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: plain CheckFeatureSupport query into correctly sized struct.
        let o1_ok = unsafe {
            device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
                .is_ok()
        };
        let (wave_min, wave_max) = if o1_ok { (o1.WaveLaneCountMin, o1.WaveLaneCountMax) } else { (32, 32) };

        let mut o5 = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
        // SAFETY: plain CheckFeatureSupport query into correctly sized struct.
        let o5_ok = unsafe {
            device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut o5).cast(), size_of_val(&o5) as u32)
                .is_ok()
        };
        let dxr_tier = if !o5_ok {
            "none"
        } else if o5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_1.0 {
            "1.1"
        } else if o5.RaytracingTier.0 >= D3D12_RAYTRACING_TIER_1_0.0 {
            "1.0"
        } else {
            "none"
        };

        let mut o12 = D3D12_FEATURE_DATA_D3D12_OPTIONS12::default();
        // SAFETY: plain CheckFeatureSupport query into correctly sized struct.
        let enhanced_barriers = unsafe {
            device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS12, (&raw mut o12).cast(), size_of_val(&o12) as u32)
                .is_ok()
                && o12.EnhancedBarriersSupported.as_bool()
        };

        let mut o16 = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
        // SAFETY: plain CheckFeatureSupport query into correctly sized struct.
        let gpu_upload_heap = unsafe {
            device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS16, (&raw mut o16).cast(), size_of_val(&o16) as u32)
                .is_ok()
                && o16.GPUUploadHeapSupported.as_bool()
        };

        Self {
            adapter_name,
            vendor,
            generation,
            vendor_id,
            device_id,
            vram_dedicated_mb,
            tier,
            wave_min,
            wave_max,
            dxr_tier,
            gpu_upload_heap,
            enhanced_barriers,
        }
    }

    /// Recommended NVIDIA shader heap (`0x001ABC0F`) in MiB for this GPU tier.
    pub fn recommended_nv_shader_heap_mb(&self) -> u32 {
        match self.tier {
            VramTier::Compact => 1024,
            VramTier::Standard | VramTier::Large => 2048,
        }
    }

    /// Recommended conservative `stream_budget` in MiB for `Compact` (<= 8 GB) GPUs.
    pub fn recommended_stream_budget_mb(&self) -> Option<u64> {
        match self.tier {
            VramTier::Compact if self.vram_dedicated_mb <= 6_400 => Some(1500),
            VramTier::Compact => Some(2200),
            VramTier::Standard | VramTier::Large => None,
        }
    }

    /// One-line human-readable summary badge for startup logs and `larp doctor`.
    pub fn badge(&self) -> String {
        format!(
            "{} ({} {}, {} MiB [{}], wave {}-{}, DXR {}, ReBAR={})",
            self.adapter_name,
            self.vendor.as_str(),
            self.generation.as_str(),
            self.vram_dedicated_mb,
            self.tier.as_str(),
            self.wave_min,
            self.wave_max,
            self.dxr_tier,
            if self.gpu_upload_heap { "yes" } else { "no" },
        )
    }
}

static PROFILE: OnceLock<HardwareProfile> = OnceLock::new();

/// Records the active adapter's hardware profile once during host device init.
pub(crate) fn record_profile(profile: HardwareProfile) {
    let badge = profile.badge();
    if PROFILE.set(profile).is_ok() {
        tracing::info!(profile = %badge, "hardware profile");
    }
}

/// Returns the recorded hardware profile once the host D3D12 device has started.
pub fn profile() -> Option<&'static HardwareProfile> {
    PROFILE.get()
}

/// Offline preflight probe report for one DXGI hardware adapter (`larp doctor`).
#[derive(Clone, Debug)]
pub struct AdapterReport {
    pub profile: HardwareProfile,
    pub shader_model: (u32, u32),
    pub binding_tier: i32,
    pub mesh_shaders: bool,
    pub int64_ops: bool,
}

/// Enumerates all non-software D3D12 adapters in high-performance preference
/// order without starting the title (used by `larp doctor`).
pub fn enumerate_adapters() -> Result<Vec<AdapterReport>, String> {
    // SAFETY: plain DXGI factory enumeration.
    let factory: IDXGIFactory6 = unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
        .map_err(|e| format!("CreateDXGIFactory2 failed: {e}"))?;
    let mut reports = Vec::new();
    for idx in 0.. {
        // SAFETY: enumerating adapters until DXGI_ERROR_NOT_FOUND.
        let Ok(adapter) = (unsafe {
            factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(idx, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)
        }) else {
            break;
        };
        // SAFETY: live adapter descriptor query.
        let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
            continue;
        };
        if (desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32) != 0 {
            continue;
        }
        let mut dev: Option<ID3D12Device> = None;
        // SAFETY: temporary probe device dropped at end of iteration.
        let Ok(()) = (unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut dev) }) else {
            continue;
        };
        let Some(dev) = dev else {
            continue;
        };
        let profile = HardwareProfile::probe(&dev, Some(&desc));

        let mut sm = D3D12_FEATURE_DATA_SHADER_MODEL { HighestShaderModel: D3D_SHADER_MODEL_6_6 };
        // SAFETY: CheckFeatureSupport with matching struct size.
        let shader_model = if unsafe {
            dev.CheckFeatureSupport(D3D12_FEATURE_SHADER_MODEL, (&raw mut sm).cast(), size_of_val(&sm) as u32)
                .is_ok()
        } {
            let v = sm.HighestShaderModel.0 as u32;
            (v >> 4, v & 0xf)
        } else {
            (0, 0)
        };

        let mut o0 = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
        // SAFETY: CheckFeatureSupport with matching struct size.
        let binding_tier = if unsafe {
            dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS, (&raw mut o0).cast(), size_of_val(&o0) as u32)
                .is_ok()
        } {
            o0.ResourceBindingTier.0
        } else {
            0
        };

        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        // SAFETY: CheckFeatureSupport with matching struct size.
        let int64_ops = unsafe {
            dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS1, (&raw mut o1).cast(), size_of_val(&o1) as u32)
                .is_ok()
                && o1.Int64ShaderOps.as_bool()
        };

        let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        // SAFETY: CheckFeatureSupport with matching struct size.
        let mesh_shaders = unsafe {
            dev.CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS7, (&raw mut o7).cast(), size_of_val(&o7) as u32)
                .is_ok()
                && o7.MeshShaderTier.0 >= D3D12_MESH_SHADER_TIER_1.0
        };

        reports.push(AdapterReport {
            profile,
            shader_model,
            binding_tier,
            mesh_shaders,
            int64_ops,
        });
    }
    Ok(reports)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vram_tier_classifies_common_gpu_capacities() {
        assert_eq!(VramTier::from_vram_mb(6_144), VramTier::Compact);
        assert_eq!(VramTier::from_vram_mb(7_989), VramTier::Compact);
        assert_eq!(VramTier::from_vram_mb(10_240), VramTier::Standard);
        assert_eq!(VramTier::from_vram_mb(12_010), VramTier::Standard);
        assert_eq!(VramTier::from_vram_mb(16_384), VramTier::Large);
        assert_eq!(VramTier::from_vram_mb(24_576), VramTier::Large);
    }

    #[test]
    fn generation_and_vendor_detect_cross_vendor_gpus() {
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Nvidia, "NVIDIA GeForce RTX 5090"),
            GpuGeneration::NvidiaBlackwell
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Nvidia, "NVIDIA GeForce RTX 4070"),
            GpuGeneration::NvidiaAda
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Nvidia, "NVIDIA GeForce RTX 3080"),
            GpuGeneration::NvidiaAmpere
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Nvidia, "NVIDIA GeForce RTX 2070 SUPER"),
            GpuGeneration::NvidiaTuring
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Amd, "AMD Radeon RX 9070 XT"),
            GpuGeneration::AmdRdna4
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Amd, "AMD Radeon RX 7900 XTX"),
            GpuGeneration::AmdRdna3
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Amd, "AMD Radeon RX 6700 XT"),
            GpuGeneration::AmdRdna2
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Intel, "Intel(R) Arc(TM) B580 Graphics"),
            GpuGeneration::IntelBattlemage
        );
        assert_eq!(
            GpuGeneration::detect(GpuVendor::Intel, "Intel(R) Arc(TM) A770 Graphics"),
            GpuGeneration::IntelAlchemist
        );
    }

    #[test]
    fn compact_gpus_recommend_conservative_budgets() {
        let p = HardwareProfile {
            adapter_name: "NVIDIA GeForce RTX 2070 SUPER".into(),
            vendor: GpuVendor::Nvidia,
            generation: GpuGeneration::NvidiaTuring,
            vendor_id: 0x10de,
            device_id: 0x1e84,
            vram_dedicated_mb: 7_989,
            tier: VramTier::Compact,
            wave_min: 32,
            wave_max: 32,
            dxr_tier: "1.1",
            gpu_upload_heap: false,
            enhanced_barriers: true,
        };
        assert_eq!(p.recommended_nv_shader_heap_mb(), 1024);
        assert_eq!(p.recommended_stream_budget_mb(), Some(2200));
        assert!(p.badge().contains("RTX 2070 SUPER"));
        assert!(p.badge().contains("compact"));
    }
}
