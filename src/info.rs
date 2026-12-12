//! Utilities for getting system info

use std::error::Error;
use std::sync::LazyLock;

use either::Either;
use nvml_wrapper::enum_wrappers::device::TemperatureSensor;
use nvml_wrapper::{Device, Nvml};
use sysinfo::{Component, Components};
use zoom_sync_core::Board;

#[derive(Clone, Debug, bpaf::Bpaf)]
pub enum CpuMode {
    Label(
        /// Sensor label to search for
        #[bpaf(long("cpu"), argument("LABEL"), fallback("Package".into()), display_fallback)]
        String,
    ),
    Manual(
        /// Manually set CPU temperature
        #[bpaf(short('c'), long("cpu-temp"), argument("TEMP"))]
        u8,
    ),
}

impl CpuMode {
    pub fn either(&self) -> Either<CpuTemp, u8> {
        match self {
            CpuMode::Label(label) => Either::Left(CpuTemp::new(label)),
            CpuMode::Manual(v) => Either::Right(*v),
        }
    }
}

#[derive(Clone, Debug, bpaf::Bpaf)]
pub enum GpuMode {
    Id(
        /// GPU device index (Nvidia via NVML, or Linux amdgpu edge sensor)
        #[bpaf(long("gpu"), argument::<u32>("ID"), fallback(0), display_fallback)]
        u32,
    ),
    Manual(
        /// Manually set GPU temperature
        #[bpaf(short('g'), long("gpu-temp"), argument("TEMP"))]
        u8,
    ),
}

impl GpuMode {
    pub fn either(&self) -> Either<GpuTemp, u8> {
        match self {
            GpuMode::Id(i) => Either::Left(GpuTemp::new(*i)),
            GpuMode::Manual(v) => Either::Right(*v),
        }
    }
}

/// Helper struct to track gpu temperature
pub struct GpuTemp {
    maybe_device: Option<Device<'static>>,
    amd_sensor: Option<Component>,
}

impl GpuTemp {
    /// Construct a new gpu temperature monitor, optionally selecting by device index
    pub fn new(index: u32) -> Self {
        static NVML: LazyLock<Option<Nvml>> = LazyLock::new(|| Nvml::init().ok());
        let maybe_device = NVML
            .as_ref()
            .and_then(|nvml| nvml.device_by_index(index).ok());
        let amd_sensor = if cfg!(target_os = "linux") && maybe_device.is_none() {
            let components: Vec<_> = Components::new_with_refreshed_list().into();
            components
                .into_iter()
                .filter(|c| c.label().starts_with("amdgpu edge"))
                .nth(index as usize)
        } else {
            None
        };
        if maybe_device.is_none() && amd_sensor.is_none() {
            eprintln!("warning: no GPU temperature sensor found for device {index}");
        }
        Self {
            maybe_device,
            amd_sensor,
        }
    }

    // Refresh and poll the current temperature
    pub fn get_temp(&mut self, farenheit: bool) -> Option<u8> {
        self.maybe_device
            .as_ref()
            .and_then(|d| d.temperature(TemperatureSensor::Gpu).ok())
            .map(|v| v as f32)
            .or_else(|| {
                let sensor = self.amd_sensor.as_mut()?;
                sensor.refresh();
                sensor.temperature()
            })
            .map(|v| {
                if farenheit {
                    (v as f64 * 9. / 5. + 32.) as u8
                } else {
                    v as u8
                }
            })
    }
}

pub struct CpuTemp {
    maybe_cpu: Option<Component>,
}

impl CpuTemp {
    // Create a new cpu temp monitor, optionally selecting the component by a label search string
    pub fn new(search_label: &str) -> Self {
        let comps: Vec<_> = Components::new_with_refreshed_list().into();

        // Try to find the specified sensor, or fall back to common alternatives
        let fallbacks = ["Tctl", "Package", "CPU"];
        let mut matched_fallback = None;

        let maybe_cpu = comps
            .into_iter()
            .find(|v| {
                if v.label().contains(search_label) {
                    return true;
                }
                // Check fallbacks while iterating
                if matched_fallback.is_none() {
                    for (i, fb) in fallbacks.iter().enumerate() {
                        if v.label().contains(fb) {
                            matched_fallback = Some(i);
                            break;
                        }
                    }
                }
                false
            })
            .or_else(|| {
                // Didn't find exact match, try fallbacks
                if let Some(fb_idx) = matched_fallback {
                    let comps: Vec<_> = Components::new_with_refreshed_list().into();
                    let fb = fallbacks[fb_idx];
                    return comps.into_iter().find(|v| v.label().contains(fb));
                }
                None
            });

        if maybe_cpu.is_none() {
            let comps: Vec<_> = Components::new_with_refreshed_list().into();
            eprintln!("warning: no cpu temp sensor found");
            if !comps.is_empty() {
                eprintln!("  available sensors:");
                for c in &comps {
                    eprintln!("    - {}", c.label());
                }
            }
        }
        Self { maybe_cpu }
    }

    // Refresh and poll the current temperature
    pub fn get_temp(&mut self, farenheit: bool) -> Option<u8> {
        self.maybe_cpu.as_mut().map(|cpu| {
            cpu.refresh();
            match cpu.temperature() {
                Some(mut temp) => {
                    if farenheit {
                        temp = temp * 9. / 5. + 32.;
                    }
                    temp as u8
                },
                None => 0,
            }
        })
    }
}

pub fn apply_system(
    board: &mut dyn Board,
    farenheit: bool,
    cpu: &mut Either<CpuTemp, u8>,
    gpu: &mut Either<GpuTemp, u8>,
    download: Option<f32>,
) -> Result<(), Box<dyn Error>> {
    let system_info = board
        .as_system_info()
        .ok_or("board does not support system info")?;

    let mut cpu_temp = cpu
        .as_mut()
        .map_left(|c| c.get_temp(farenheit).unwrap_or_default())
        .map_right(|v| *v)
        .into_inner();
    if cpu_temp >= 100 {
        eprintln!("warning: actual cpu temperature at {cpu_temp}, clamping to 99");
        cpu_temp = 99;
    }

    let mut gpu_temp = gpu
        .as_mut()
        .map_left(|g| g.get_temp(farenheit).unwrap_or_default())
        .map_right(|v| *v)
        .into_inner();
    if gpu_temp >= 100 {
        eprintln!("warning: actual gpu temerature at {gpu_temp}. clamping to 99");
        gpu_temp = 99;
    }

    let supports_download = system_info.supports_download();
    if download.is_some() && !supports_download {
        return Err("board does not support download speed".into());
    }
    let download = download.unwrap_or_default();

    system_info
        .set_system_info(cpu_temp, gpu_temp, download)
        .map_err(|e| format!("failed to set system info: {e}"))?;
    println!("updated temperatures: CPU {cpu_temp}, GPU {gpu_temp}");
    if supports_download {
        println!("updated download speed: {download}");
    }

    Ok(())
}
