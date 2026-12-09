//! `larp doctor`: offline preflight checks of this PC's D3D12 hardware,
//! Agility SDK, replacement shaders, NVIDIA shader heap (`0x001ABC0F`),
//! system DLLs, RAM/commit headroom, and optional upscaler DLLs (ported from
//! Neptune's `doctor.rs` and integrated with LarpCity's runtime checks).

use std::path::PathBuf;

use anyhow::{Result, bail};
use larp_gpu::hardware::{AdapterReport, GpuVendor};

const SYSTEM_DLLS: &[(&str, &str)] = &[
    ("d3d12.dll", "Windows 10 or later"),
    ("dxgi.dll", "Windows"),
    ("d3dcompiler_47.dll", "Windows"),
    ("ucrtbase.dll", "Windows"),
    ("xinput1_4.dll", "Windows"),
    ("xaudio2_9.dll", "Windows 10 or later"),
    ("mfplat.dll", "Windows (N editions: install Media Feature Pack)"),
    ("mfreadwrite.dll", "Windows (N editions: install Media Feature Pack)"),
    ("vcruntime140.dll", "VC++ x64 runtime (winget install Microsoft.VCRedist.2015+.x64)"),
    ("vcruntime140_1.dll", "VC++ x64 runtime (winget install Microsoft.VCRedist.2015+.x64)"),
    ("msvcp140.dll", "VC++ x64 runtime (winget install Microsoft.VCRedist.2015+.x64)"),
];

const MIN_COMMIT_GIB: u64 = 16;

fn check_adapter_issues(rep: &AdapterReport) -> Vec<(&'static str, String)> {
    let mut issues = Vec::new();
    let (maj, min) = rep.shader_model;
    if rep.shader_model < (6, 6) {
        issues.push(("FAIL", format!("Shader Model {maj}.{min} (< 6.6 required)")));
    }
    if rep.binding_tier < 3 {
        issues.push(("FAIL", format!("Resource Binding Tier {} (< 3 required)", rep.binding_tier)));
    }
    if !rep.profile.enhanced_barriers {
        issues.push(("FAIL", "Enhanced Barriers unsupported (update GPU driver / Agility SDK)".into()));
    }
    if !rep.mesh_shaders {
        issues.push(("WARN", "Mesh Shaders unsupported".into()));
    }
    if rep.profile.dxr_tier == "none" {
        issues.push(("FAIL", "Hardware Ray Tracing (DXR 1.1) unsupported".into()));
    } else if rep.profile.dxr_tier == "1.0" {
        issues.push(("WARN", "DXR 1.0 only (host RT needs DXR 1.1; indirect lighting will be dark)".into()));
    }
    if !rep.int64_ops {
        issues.push(("WARN", "Int64 shader ops unsupported".into()));
    }
    issues
}

pub fn run() -> Result<()> {
    let mut failures = 0usize;
    let mut warnings = 0usize;

    println!("larp doctor (Neptune x LarpCity preflight)\n");

    // 1. Executable & sibling runtime files
    let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("larp.exe"));
    let exe_dir = exe.parent().map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    println!("[Runtime Folder]");
    println!("  exe             : {}", exe.display());
    if exe_dir.join("msvcp140.dll").is_file() {
        println!("  [WARN] msvcp140.dll found beside larp.exe — run larp.exe from Larp\\bin\\ separate from the game folder to avoid VC++ mutex ABI crashes.");
        warnings += 1;
    }

    let agility_dll = exe_dir.join("D3D12").join("D3D12Core.dll");
    if agility_dll.is_file() {
        println!("  agility sdk     : OK ({})", agility_dll.display());
    } else {
        println!("  agility sdk     : OS System32 runtime (no D3D12\\D3D12Core.dll beside exe)");
    }

    let replace_dir = exe_dir.join("shader-replace");
    if replace_dir.is_dir() {
        let count = std::fs::read_dir(&replace_dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("dxil")))
                    .count()
            })
            .unwrap_or(0);
        println!("  shader-replace  : OK ({count} compiled .dxil files)");
    } else {
        println!("  [FAIL] shader-replace folder missing beside exe ({})", replace_dir.display());
        failures += 1;
    }

    for (label, rel) in [
        ("DLSS folder", "dlss"),
        ("FSR folder", "fsr"),
        ("Streamline", "streamline"),
    ] {
        let p = exe_dir.join(rel);
        let status = if p.is_dir() { "present" } else { "not configured (optional)" };
        println!("  {label:<15} : {status}");
    }

    // 2. System32 DLLs
    println!("\n[System DLLs]");
    let sys32 = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32");
    let mut missing_dlls = 0usize;
    for &(dll, hint) in SYSTEM_DLLS {
        if !sys32.join(dll).is_file() {
            println!("  [FAIL] missing {dll} ({hint})");
            missing_dlls += 1;
            failures += 1;
        }
    }
    if missing_dlls == 0 {
        println!("  all {} required System32 DLLs present", SYSTEM_DLLS.len());
    }

    // 3. System RAM & Windows Commit Limit
    println!("\n[Memory]");
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: initialized struct with valid dwLength.
        if unsafe { GlobalMemoryStatusEx(&mut status) } != 0 {
            let ram_gib = status.ullTotalPhys >> 30;
            let avail_ram_gib = status.ullAvailPhys >> 30;
            let commit_gib = status.ullTotalPageFile >> 30;
            let avail_commit_gib = status.ullAvailPageFile >> 30;
            println!(
                "  RAM             : {ram_gib} GiB total ({avail_ram_gib} GiB free)"
            );
            println!(
                "  Commit limit    : {commit_gib} GiB total ({avail_commit_gib} GiB free)"
            );
            if commit_gib < MIN_COMMIT_GIB {
                println!("  [WARN] commit limit below {MIN_COMMIT_GIB} GiB; enable an SSD pagefile.");
                warnings += 1;
            }
        }
    }

    // 4. D3D12 Hardware Adapters & NVIDIA Shader Heap
    println!("\n[GPU Adapters]");
    match larp_gpu::hardware::enumerate_adapters() {
        Ok(adapters) if adapters.is_empty() => {
            println!("  [FAIL] no hardware D3D12 adapters found");
            failures += 1;
        }
        Ok(adapters) => {
            for (idx, rep) in adapters.iter().enumerate() {
                println!("  #{idx}: {}", rep.profile.badge());
                println!(
                    "      SM {}.{}, Binding Tier {}, Mesh Shaders={}, Int64={}",
                    rep.shader_model.0,
                    rep.shader_model.1,
                    rep.binding_tier,
                    rep.mesh_shaders,
                    rep.int64_ops,
                );
                if let Some(sb) = rep.profile.recommended_stream_budget_mb() {
                    println!("      recommendation: Compact VRAM tier — use --console series-s --stream-budget {sb}");
                }
                for (sev, msg) in check_adapter_issues(rep) {
                    println!("      [{sev}] {msg}");
                    if sev == "FAIL" && idx == 0 {
                        failures += 1;
                    } else if sev == "WARN" && idx == 0 {
                        warnings += 1;
                    }
                }
                #[cfg(windows)]
                if idx == 0 && rep.profile.vendor == GpuVendor::Nvidia {
                    let own = crate::nvprofile::own_name();
                    let rec = rep.profile.recommended_nv_shader_heap_mb();
                    match crate::nvprofile::query_heap_mb(&own).flatten() {
                        Some(mb) if mb >= rec => {
                            println!("      NVIDIA heap     : OK ({mb} MiB for {own})");
                        }
                        Some(mb) => {
                            println!(
                                "      [WARN] NVIDIA shader heap is {mb} MiB for {own}; run as Admin: {own} nv-profile --mb {rec}"
                            );
                            warnings += 1;
                        }
                        None => {
                            println!(
                                "      [WARN] NVIDIA shader heap at driver default 512 MiB for {own}; run as Admin: {own} nv-profile --mb {rec}"
                            );
                            warnings += 1;
                        }
                    }
                }
            }
        }
        Err(e) => {
            println!("  [FAIL] adapter probe error: {e}");
            failures += 1;
        }
    }

    println!("\nSummary: {failures} failure(s), {warnings} warning(s).");
    if failures > 0 {
        bail!("doctor found {failures} blocking issue(s)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_gpu::hardware::{GpuGeneration, HardwareProfile, VramTier};

    #[test]
    fn doctor_flags_missing_dxr_and_enhanced_barriers() {
        let rep = AdapterReport {
            profile: HardwareProfile {
                adapter_name: "Test GPU".into(),
                vendor: GpuVendor::Nvidia,
                generation: GpuGeneration::NvidiaAda,
                vendor_id: 0x10de,
                device_id: 0x2786,
                vram_dedicated_mb: 12_010,
                tier: VramTier::Standard,
                wave_min: 32,
                wave_max: 32,
                dxr_tier: "none",
                gpu_upload_heap: true,
                enhanced_barriers: false,
            },
            shader_model: (6, 5),
            binding_tier: 2,
            mesh_shaders: false,
            int64_ops: false,
        };
        let issues = check_adapter_issues(&rep);
        assert!(issues.iter().any(|(s, m)| *s == "FAIL" && m.contains("Shader Model")));
        assert!(issues.iter().any(|(s, m)| *s == "FAIL" && m.contains("Enhanced Barriers")));
        assert!(issues.iter().any(|(s, m)| *s == "FAIL" && m.contains("DXR")));
    }
}
