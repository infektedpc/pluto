//! Hardware-first wgpu adapter selection (Erin, 2026-12-18:
//! "I don't want any of our programs to use software on my
//! side" / "3d acceleration is what I want").
//!
//! Every Pluto-owned adapter request goes through here:
//!
//! * Default: `HighPerformance`, `force_fallback_adapter:
//!   false` — the real GPU. A CPU adapter is only ever chosen
//!   by wgpu itself when no hardware adapter exists, or by the
//!   loud retry below when the hardware request fails outright.
//! * The chosen adapter is always logged by name, backend and
//!   device type. Software rendering is never silent: a CPU
//!   adapter logs a `SOFTWARE FALLBACK` warning line.
//! * `PLUTO_FORCE_SOFTWARE=1` is the documented, opt-in debug
//!   override (also honoured by the shell startup in
//!   pluto-browser, which otherwise asks libcosmic/iced for
//!   high performance). Nothing else forces software.
//!
//! Test helpers use this too: on a desktop they get the real
//! GPU; in the GPU-less sandbox/CI they get SwiftShader or
//! lavapipe as the only adapter wgpu can offer, logged as the
//! software fallback it is. `PLUTO_REQUIRE_GPU=1` keeps its
//! record-117 meaning at the call sites (missing adapter =
//! hard failure, never a silent skip).

/// Opt-in debug override: force the CPU fallback adapter.
pub fn force_software() -> bool {
    std::env::var_os("PLUTO_FORCE_SOFTWARE").is_some_and(|v| v != "0" && !v.is_empty())
}

/// The adapter options for a given software-forcing decision.
/// Pure, so the policy is unit-testable without env games.
pub fn adapter_options(force_software: bool) -> wgpu::RequestAdapterOptions<'static, 'static> {
    if force_software {
        wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: true,
        }
    } else {
        wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }
    }
}

/// One log line naming the chosen adapter. A CPU adapter is
/// labelled `SOFTWARE FALLBACK` so it can never pass unnoticed
/// in a terminal photo or a pasted log.
pub fn describe_adapter(context: &str, info: &wgpu::AdapterInfo) -> String {
    let kind = if info.device_type == wgpu::DeviceType::Cpu {
        "SOFTWARE FALLBACK (no hardware adapter used)"
    } else {
        "hardware"
    };
    format!(
        "[pluto] gpu ({context}): {} backend={:?} device_type={:?} \
         vendor={:#06x} device={:#06x} — {kind}",
        info.name, info.backend, info.device_type, info.vendor, info.device
    )
}

/// Log the chosen adapter (see [`describe_adapter`]).
pub fn log_adapter(context: &str, info: &wgpu::AdapterInfo) {
    eprintln!("{}", describe_adapter(context, info));
}

/// Request an adapter hardware-first and log what was chosen.
///
/// If the hardware request fails and software was not forced,
/// retry once with the fallback adapter allowed — loudly, so
/// the software path is a visible last resort, never a silent
/// default.
pub async fn request_adapter(
    instance: &wgpu::Instance,
    context: &str,
) -> Result<wgpu::Adapter, wgpu::RequestAdapterError> {
    let forced = force_software();
    if forced {
        eprintln!(
            "[pluto] gpu ({context}): PLUTO_FORCE_SOFTWARE set — \
             software rendering forced by env override"
        );
    }
    match instance.request_adapter(&adapter_options(forced)).await {
        Ok(adapter) => {
            log_adapter(context, &adapter.get_info());
            Ok(adapter)
        }
        Err(err) if !forced => {
            eprintln!(
                "[pluto] gpu ({context}): hardware adapter request \
                 failed ({err:?}); retrying with software fallback"
            );
            let adapter = instance.request_adapter(&adapter_options(true)).await?;
            log_adapter(context, &adapter.get_info());
            Ok(adapter)
        }
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_options_are_hardware_first() {
        let opts = adapter_options(false);
        assert_eq!(
            opts.power_preference,
            wgpu::PowerPreference::HighPerformance
        );
        assert!(!opts.force_fallback_adapter);
    }

    #[test]
    fn forced_software_is_explicit_opt_in() {
        let opts = adapter_options(true);
        assert_eq!(opts.power_preference, wgpu::PowerPreference::LowPower);
        assert!(opts.force_fallback_adapter);
    }

    fn info(device_type: wgpu::DeviceType) -> wgpu::AdapterInfo {
        wgpu::AdapterInfo {
            name: "Test GPU".to_string(),
            vendor: 0x8086,
            device: 0x1234,
            device_type,
            device_pci_bus_id: String::new(),
            driver: String::new(),
            driver_info: String::new(),
            backend: wgpu::Backend::Vulkan,
            subgroup_min_size: 0,
            subgroup_max_size: 0,
            transient_saves_memory: false,
        }
    }

    #[test]
    fn hardware_adapter_logs_as_hardware() {
        let line = describe_adapter("webgl", &info(wgpu::DeviceType::DiscreteGpu));
        assert!(line.contains("Test GPU"), "{line}");
        assert!(line.contains("Vulkan"), "{line}");
        assert!(line.contains("DiscreteGpu"), "{line}");
        assert!(line.ends_with("hardware"), "{line}");
        assert!(!line.contains("SOFTWARE"), "{line}");
    }

    #[test]
    fn cpu_adapter_logs_loudly_as_software_fallback() {
        let line = describe_adapter("webgl", &info(wgpu::DeviceType::Cpu));
        assert!(line.contains("SOFTWARE FALLBACK"), "{line}");
    }
}
