//! Public NVIDIA telemetry only. No undocumented power-policy setters.
use glph_core::GpuSample;
use libloading::Library;
use std::{
    ffi::{c_char, c_void},
    mem::size_of,
    ptr,
};

type Handle = *mut c_void;
type StatusFn = unsafe extern "C" fn() -> i32;
type Query = unsafe extern "C" fn(u32) -> *mut c_void;
type EnumGpus = unsafe extern "C" fn(*mut Handle, *mut u32) -> i32;
type NameFn = unsafe extern "C" fn(Handle, *mut c_char) -> i32;
type ThermalFn = unsafe extern "C" fn(Handle, u32, *mut Thermal) -> i32;
type ThermalSensorsFn = unsafe extern "C" fn(Handle, *mut ThermalSensorsV2) -> i32;
type VoltRailsFn = unsafe extern "C" fn(Handle, *mut VoltRailsStatusV1) -> i32;
type BusIdFn = unsafe extern "C" fn(Handle, *mut u32) -> i32;
type ClockFn = unsafe extern "C" fn(Handle, *mut Clocks) -> i32;
type NvmlDevice = unsafe extern "C" fn(u32, *mut Handle) -> i32;
type NvmlName = unsafe extern "C" fn(Handle, *mut c_char, u32) -> i32;
type NvmlValue = unsafe extern "C" fn(Handle, *mut u32) -> i32;
type NvmlU64Value = unsafe extern "C" fn(Handle, *mut u64) -> i32;
type NvmlLimits = unsafe extern "C" fn(Handle, *mut u32, *mut u32) -> i32;
type NvmlUtilizationFn = unsafe extern "C" fn(Handle, *mut NvmlUtilization) -> i32;
type NvmlMemoryFn = unsafe extern "C" fn(Handle, *mut NvmlMemory) -> i32;
type NvmlIndexedValueFn = unsafe extern "C" fn(Handle, i32, *mut u32) -> i32;

/// Public NVML `nvmlUtilization_t` C layout (8 bytes, align 4).
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

/// Public NVML `nvmlMemory_t` C layout (24 bytes, align 8).
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Sensor {
    controller: i32,
    minimum: i32,
    maximum: i32,
    current: i32,
    target: i32,
}
#[repr(C)]
#[derive(Default)]
struct Thermal {
    version: u32,
    count: u32,
    sensors: [Sensor; 3],
}
/// NVAPI `0x65FE3AAD` (`NvAPI_GPU_ThermalGetSensors` v2, 168 bytes).
/// Fixed-point 1/256 °C per sensor bit; `0xFF00` (255.0 °C) is an unsupported sentinel.
#[repr(C)]
struct ThermalSensorsV2 {
    version: u32,
    mask: u32,
    reserved: [u32; 8],
    temperatures: [i32; 32],
}
impl Default for ThermalSensorsV2 {
    fn default() -> Self {
        Self {
            version: size_of::<Self>() as u32 | (2 << 16),
            mask: 0,
            reserved: [0; 8],
            temperatures: [0; 32],
        }
    }
}
/// NVAPI `0x465F9BCF` (`NvAPI_GPU_PerfClientVoltRailsGetStatus` v1, 76 bytes).
#[repr(C)]
struct VoltRailsStatusV1 {
    version: u32,
    flags: u32,
    reserved: [u32; 8],
    voltage_uv: u32,
    reserved2: [u32; 8],
}
impl Default for VoltRailsStatusV1 {
    fn default() -> Self {
        Self {
            version: size_of::<Self>() as u32 | (1 << 16),
            flags: 0,
            reserved: [0; 8],
            voltage_uv: 0,
            reserved2: [0; 8],
        }
    }
}

/// Decodes a 1/256 °C fixed-point NVAPI `0x65FE3AAD` temperature, filtering
/// out `0xFF00` (`255.0 °C` Blackwell unsupported sentinel) and implausible values.
fn decode_nvapi_thermal_c(raw: i32) -> Option<f32> {
    if raw <= 0 || raw >= 0xFA00 {
        return None;
    }
    let temp = raw as f32 / 256.0;
    (1.0..=150.0).contains(&temp).then_some(temp)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThermalSensorLayout {
    Blackwell,
    Ada,
    Legacy,
}

fn classify_thermal_layout(gpu_name: &str) -> ThermalSensorLayout {
    let lower = gpu_name.to_ascii_lowercase();
    if lower.contains("rtx 50") || lower.contains("blackwell") {
        ThermalSensorLayout::Blackwell
    } else if lower.contains("rtx 40") || lower.contains("ada") {
        ThermalSensorLayout::Ada
    } else {
        ThermalSensorLayout::Legacy
    }
}

/// Extracts `(temperature_exact_c, hotspot_temp_c, memory_temp_c)` from the
/// NVAPI `0x65FE3AAD` v2 sensor array according to GPU architecture:
/// - Blackwell (RTX 50 / RTX PRO Blackwell): `[1]` = exact core, `[2]` = GDDR7 memory;
///   hotspot is omitted by NVIDIA from NVAPI (`[0] == 0xFF00`) and read via PawnIO `Nvidia.bin`.
/// - Ada (RTX 40): `[0]` = exact core, `[1]` = hotspot, `[7]` = memory junction.
/// - Turing/Ampere (RTX 20/30 & older): `[0]` = exact core, `[1]` = hotspot, `[9]` = memory junction.
fn extract_nvapi_thermal_sensors(
    layout: ThermalSensorLayout,
    temps: &[i32; 32],
) -> (Option<f32>, Option<f32>, Option<f32>) {
    match layout {
        ThermalSensorLayout::Blackwell => (
            decode_nvapi_thermal_c(temps[1]),
            None,
            decode_nvapi_thermal_c(temps[2]),
        ),
        ThermalSensorLayout::Ada => (
            decode_nvapi_thermal_c(temps[0]),
            decode_nvapi_thermal_c(temps[1]),
            decode_nvapi_thermal_c(temps[7]),
        ),
        ThermalSensorLayout::Legacy => (
            decode_nvapi_thermal_c(temps[0]),
            decode_nvapi_thermal_c(temps[1]),
            decode_nvapi_thermal_c(temps[9]),
        ),
    }
}

/// Probes the highest contiguous sensor bitmask supported by `NvAPI_GPU_ThermalGetSensors`
/// (`0x65FE3AAD`), matching LibreHardwareMonitor so Ada (bit 7) and Ampere/Turing (bit 9)
/// thermal channels are queried without returning an error.
unsafe fn probe_thermal_sensors_mask(getter: ThermalSensorsFn, gpu: Handle) -> u32 {
    let mut supported_bits = 0u32;
    for bit in 0..32u32 {
        let mut ts = ThermalSensorsV2 {
            mask: 1u32 << bit,
            ..Default::default()
        };
        // SAFETY: Live single-GPU handle and initialized versioned repr(C) struct.
        if unsafe { getter(gpu, &mut ts) } == 0 {
            supported_bits = bit + 1;
            continue;
        }
        break;
    }
    match supported_bits {
        0 => 0,
        32 => u32::MAX,
        n => (1u32 << n) - 1,
    }
}
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Domain {
    present: u32,
    frequency: u32,
}
#[repr(C)]
#[derive(Default)]
struct Clocks {
    version: u32,
    clock_type: u32,
    domains: [Domain; 32],
}

pub(super) fn system_library(name: &str) -> Result<Library, String> {
    // SAFETY: Only fixed driver DLL names are used. Restrict search to System32,
    // preventing DLL loading from the working directory or PATH.
    unsafe { libloading::os::windows::Library::load_with_flags(name, 0x00000800) }
        .map(Into::into)
        .map_err(|e| format!("{name}: {e}"))
}
pub(super) fn text_buffer(buffer: &[c_char]) -> String {
    let bytes: Vec<u8> = buffer
        .iter()
        .take_while(|b| **b != 0)
        .map(|b| *b as u8)
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn same_gpu_name(first: &str, second: &str) -> bool {
    first.trim_start_matches("NVIDIA ") == second.trim_start_matches("NVIDIA ")
}

fn nvapi_session_lost(status: i32) -> bool {
    matches!(status, -4 | -6 | -8 | -10)
}
fn nvml_session_lost(status: i32) -> bool {
    // 1 = UNINITIALIZED, 11 = DRIVER_NOT_LOADED, 15 = GPU_IS_LOST,
    // 18 = RESET_REQUIRED, 999 = UNKNOWN (e.g. after dGPU PnP restart).
    matches!(status, 1 | 11 | 15 | 18 | 999)
}

struct Nvapi {
    _library: Library,
    unload: StatusFn,
    gpu: Handle,
    name: String,
    pci_bdf: Option<(u8, u8, u8)>,
    thermal_layout: ThermalSensorLayout,
    thermal_sensors_mask: u32,
    thermal: ThermalFn,
    thermal_sensors: Option<ThermalSensorsFn>,
    volt_rails: Option<VoltRailsFn>,
    clocks: ClockFn,
}
impl Nvapi {
    fn new() -> Result<Self, String> {
        let library = system_library("nvapi64.dll")?;
        // SAFETY: Function IDs and C ABIs match NVIDIA's public nvapi headers.
        // Typed pointers never outlive the library retained in Self.
        unsafe {
            let query: Query = *library
                .get(b"nvapi_QueryInterface\0")
                .map_err(|e| e.to_string())?;
            let get = |id| {
                let p = query(id);
                if p.is_null() {
                    Err(format!("Missing NVAPI function {id:#x}"))
                } else {
                    Ok(p)
                }
            };
            let init: StatusFn = std::mem::transmute(get(0x0150e828)?);
            let unload: StatusFn = std::mem::transmute(get(0xd22bdd7e)?);
            let enumerate: EnumGpus = std::mem::transmute(get(0xe5ac921f)?);
            let name_fn: NameFn = std::mem::transmute(get(0xceee8e9f)?);
            let bus_id_fn: Option<BusIdFn> = {
                let p = query(0x1be0b8e5);
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let bus_slot_fn: Option<BusIdFn> = {
                let p = query(0x2a0a350f);
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let thermal: ThermalFn = std::mem::transmute(get(0xe3640a56)?);
            let thermal_sensors: Option<ThermalSensorsFn> = {
                let p = query(0x65fe3aad);
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let volt_rails: Option<VoltRailsFn> = {
                let p = query(0x465f9bcf);
                (!p.is_null()).then(|| std::mem::transmute(p))
            };
            let clocks: ClockFn = std::mem::transmute(get(0xdcb616c3)?);
            let status = init();
            if status != 0 {
                return Err(format!("NVAPI initialization: {status}"));
            }
            let mut gpus = [ptr::null_mut(); 64];
            let mut count = 0;
            let status = enumerate(gpus.as_mut_ptr(), &mut count);
            if status != 0 || count != 1 || gpus[0].is_null() {
                unload();
                return Err(format!("NVAPI GPU enumeration: {status}, count {count}"));
            }
            let mut name = [0; 64];
            if name_fn(gpus[0], name.as_mut_ptr()) != 0 {
                unload();
                return Err("NVAPI GPU identity unavailable".into());
            }
            let name = text_buffer(&name);
            let thermal_layout = classify_thermal_layout(&name);
            let thermal_sensors_mask = thermal_sensors
                .map(|getter| probe_thermal_sensors_mask(getter, gpus[0]))
                .unwrap_or(0);
            let pci_bdf = match (bus_id_fn, bus_slot_fn) {
                (Some(bus_fn), Some(slot_fn)) => {
                    let (mut bus, mut slot) = (0u32, 0u32);
                    if bus_fn(gpus[0], &mut bus) == 0
                        && slot_fn(gpus[0], &mut slot) == 0
                        && bus <= 0xFF
                        && slot <= 0x1F
                    {
                        Some((bus as u8, slot as u8, 0u8))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            Ok(Self {
                _library: library,
                unload,
                gpu: gpus[0],
                name,
                pci_bdf,
                thermal_layout,
                thermal_sensors_mask,
                thermal,
                thermal_sensors,
                volt_rails,
                clocks,
            })
        }
    }
    fn sample(&self) -> (GpuSample, bool) {
        let mut sample = GpuSample {
            name: self.name.clone(),
            ..Default::default()
        };
        let mut thermal = Thermal {
            version: size_of::<Thermal>() as u32 | (2 << 16),
            ..Default::default()
        };
        let mut clocks = Clocks {
            version: size_of::<Clocks>() as u32 | (3 << 16),
            ..Default::default()
        };
        // SAFETY: Driver handle and function pointers are owned by this live instance.
        // Structures are repr(C), versioned and initialized, including reserved fields.
        unsafe {
            let status = (self.thermal)(self.gpu, 0, &mut thermal);
            if status == 0 {
                sample.temperature_c = thermal
                    .sensors
                    .iter()
                    .take((thermal.count as usize).min(3))
                    .find(|s| s.target == 1)
                    .map(|s| s.current);
            } else {
                sample
                    .warnings
                    .push(format!("NVAPI temperature unavailable: {status}"));
                if nvapi_session_lost(status) {
                    return (sample, true);
                }
            }
            if let Some(getter) = self.thermal_sensors
                && self.thermal_sensors_mask != 0
            {
                let mut ts = ThermalSensorsV2 {
                    mask: self.thermal_sensors_mask,
                    ..Default::default()
                };
                if getter(self.gpu, &mut ts) == 0 {
                    let (exact, hotspot, memory) =
                        extract_nvapi_thermal_sensors(self.thermal_layout, &ts.temperatures);
                    sample.temperature_exact_c = exact;
                    sample.hotspot_temp_c = hotspot;
                    sample.memory_temp_c = memory;
                }
            }
            if let Some(getter) = self.volt_rails {
                let mut vr = VoltRailsStatusV1::default();
                if getter(self.gpu, &mut vr) == 0 && (100_000..=2_000_000).contains(&vr.voltage_uv)
                {
                    sample.voltage_mv = Some(vr.voltage_uv as f32 / 1000.0);
                }
            }
            let status = (self.clocks)(self.gpu, &mut clocks);
            if status == 0 {
                if clocks.domains[0].present & 1 != 0 {
                    sample.clock_mhz = Some(clocks.domains[0].frequency / 1000);
                }
                if clocks.domains[4].present & 1 != 0 {
                    sample.memory_clock_mhz = Some(clocks.domains[4].frequency / 1000);
                }
            } else {
                sample
                    .warnings
                    .push(format!("NVAPI clock unavailable: {status}"));
            }
            if nvapi_session_lost(status) {
                return (sample, true);
            }
        }
        (sample, false)
    }
}
impl Drop for Nvapi {
    fn drop(&mut self) {
        unsafe {
            (self.unload)();
        }
    }
}

struct Nvml {
    _library: Library,
    shutdown: StatusFn,
    gpu: Handle,
    name: String,
    power: NvmlValue,
    utilization: Option<NvmlUtilizationFn>,
    memory_info: Option<NvmlMemoryFn>,
    pstate: Option<NvmlValue>,
    throttle_reasons: Option<NvmlU64Value>,
    pcie_gen: Option<NvmlValue>,
    pcie_width: Option<NvmlValue>,
    temperature: Option<NvmlIndexedValueFn>,
    clock_info: Option<NvmlIndexedValueFn>,
    enforced_limit: Option<NvmlValue>,
    default_limit: NvmlValue,
    constraints: NvmlLimits,
    /// Static VBIOS limits cached once per live NVML session to avoid two
    /// redundant driver calls on every live telemetry tick.
    cached_default_limit_w: Option<f64>,
    cached_maximum_limit_w: Option<f64>,
}
impl Nvml {
    fn new(expected_name: Option<&str>) -> Result<Self, String> {
        let library = system_library("nvml.dll")?;
        // SAFETY: These are the documented NVML C signatures; DLL lifetime is retained.
        unsafe {
            let init: StatusFn = *library.get(b"nvmlInit_v2\0").map_err(|e| e.to_string())?;
            let shutdown: StatusFn = *library.get(b"nvmlShutdown\0").map_err(|e| e.to_string())?;
            let device: NvmlDevice = *library
                .get(b"nvmlDeviceGetHandleByIndex_v2\0")
                .map_err(|e| e.to_string())?;
            let name_fn: NvmlName = *library
                .get(b"nvmlDeviceGetName\0")
                .map_err(|e| e.to_string())?;
            let power = *library
                .get(b"nvmlDeviceGetPowerUsage\0")
                .map_err(|e| e.to_string())?;
            let utilization = library
                .get::<NvmlUtilizationFn>(b"nvmlDeviceGetUtilizationRates\0")
                .ok()
                .map(|f| *f);
            let memory_info = library
                .get::<NvmlMemoryFn>(b"nvmlDeviceGetMemoryInfo\0")
                .ok()
                .map(|f| *f);
            let pstate = library
                .get::<NvmlValue>(b"nvmlDeviceGetPerformanceState\0")
                .ok()
                .map(|f| *f);
            let throttle_reasons = library
                .get::<NvmlU64Value>(b"nvmlDeviceGetCurrentClocksEventReasons\0")
                .or_else(|_| {
                    library.get::<NvmlU64Value>(b"nvmlDeviceGetCurrentClocksThrottleReasons\0")
                })
                .ok()
                .map(|f| *f);
            let pcie_gen = library
                .get::<NvmlValue>(b"nvmlDeviceGetCurrPcieLinkGeneration\0")
                .ok()
                .map(|f| *f);
            let pcie_width = library
                .get::<NvmlValue>(b"nvmlDeviceGetCurrPcieLinkWidth\0")
                .ok()
                .map(|f| *f);
            let temperature = library
                .get::<NvmlIndexedValueFn>(b"nvmlDeviceGetTemperature\0")
                .ok()
                .map(|f| *f);
            let clock_info = library
                .get::<NvmlIndexedValueFn>(b"nvmlDeviceGetClockInfo\0")
                .ok()
                .map(|f| *f);
            let enforced_limit = library
                .get::<NvmlValue>(b"nvmlDeviceGetEnforcedPowerLimit\0")
                .ok()
                .map(|f| *f);
            let default_limit: NvmlValue = *library
                .get(b"nvmlDeviceGetPowerManagementDefaultLimit\0")
                .map_err(|e| e.to_string())?;
            let constraints: NvmlLimits = *library
                .get(b"nvmlDeviceGetPowerManagementLimitConstraints\0")
                .map_err(|e| e.to_string())?;
            let status = init();
            if status != 0 {
                return Err(format!("NVML initialization: {status}"));
            }
            let mut gpu = ptr::null_mut();
            let status = device(0, &mut gpu);
            if status != 0 || gpu.is_null() {
                shutdown();
                return Err(format!("NVML GPU enumeration: {status}"));
            }
            let mut name = [0; 96];
            let status = name_fn(gpu, name.as_mut_ptr(), name.len() as u32);
            if status != 0 {
                shutdown();
                return Err(format!("NVML identity: {status}"));
            }
            let name = text_buffer(&name);
            if expected_name.is_some_and(|expected| !same_gpu_name(expected, &name)) {
                shutdown();
                return Err("NVML/NVAPI GPU names differ; power readings were not combined".into());
            }
            let mut default_mw = 0u32;
            let cached_default_limit_w =
                (default_limit(gpu, &mut default_mw) == 0).then(|| f64::from(default_mw) / 1000.0);
            let (mut min_mw, mut max_mw) = (0u32, 0u32);
            let cached_maximum_limit_w = (constraints(gpu, &mut min_mw, &mut max_mw) == 0)
                .then(|| f64::from(max_mw) / 1000.0);
            Ok(Self {
                _library: library,
                shutdown,
                gpu,
                name,
                power,
                utilization,
                memory_info,
                pstate,
                throttle_reasons,
                pcie_gen,
                pcie_width,
                temperature,
                clock_info,
                enforced_limit,
                default_limit,
                constraints,
                cached_default_limit_w,
                cached_maximum_limit_w,
            })
        }
    }
    fn sample(&self, sample: &mut GpuSample) -> bool {
        if sample.name.is_empty() {
            sample.name = self.name.clone();
        }
        sample.default_limit_w = self.cached_default_limit_w;
        sample.maximum_limit_w = self.cached_maximum_limit_w;
        // SAFETY: All out parameters have the exact documented C layouts.
        unsafe {
            let mut power_mw = 0;
            let status = (self.power)(self.gpu, &mut power_mw);
            if status == 0 {
                sample.power_w = Some(f64::from(power_mw) / 1000.0);
            } else {
                sample
                    .warnings
                    .push(format!("NVML power unavailable: {status}"));
                if nvml_session_lost(status) {
                    return true;
                }
            }
            if let Some(getter) = self.utilization {
                let mut util = NvmlUtilization::default();
                let status = getter(self.gpu, &mut util);
                if status == 0 {
                    if util.gpu <= 100 {
                        sample.utilization_percent = Some(util.gpu as u8);
                    }
                    if util.memory <= 100 {
                        sample.memory_utilization_percent = Some(util.memory as u8);
                    }
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
            if let Some(getter) = self.memory_info {
                let mut mem = NvmlMemory::default();
                let status = getter(self.gpu, &mut mem);
                if status == 0 && mem.total > 0 {
                    sample.vram_used_mb = Some((mem.used / 1_048_576) as u32);
                    sample.vram_total_mb = Some((mem.total / 1_048_576) as u32);
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
            if let Some(getter) = self.pstate {
                let mut ps = 0u32;
                let status = getter(self.gpu, &mut ps);
                if status == 0 && ps <= 15 {
                    sample.pstate = Some(ps as u8);
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
            if let Some(getter) = self.throttle_reasons {
                let mut reasons = 0u64;
                let status = getter(self.gpu, &mut reasons);
                if status == 0 {
                    sample.throttle_reasons = Some(reasons);
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
            if let Some(getter) = self.pcie_gen {
                let mut link_gen = 0u32;
                if getter(self.gpu, &mut link_gen) == 0 && (1..=6).contains(&link_gen) {
                    sample.pcie_gen = Some(link_gen as u8);
                }
            }
            if let Some(getter) = self.pcie_width {
                let mut width = 0u32;
                if getter(self.gpu, &mut width) == 0 && (1..=32).contains(&width) {
                    sample.pcie_width = Some(width as u8);
                }
            }
            // Fallback temperature if NVAPI was unavailable or failed this tick.
            if sample.temperature_c.is_none()
                && let Some(getter) = self.temperature
            {
                let mut temp = 0u32;
                let status = getter(self.gpu, 0 /* NVML_TEMPERATURE_GPU */, &mut temp);
                if status == 0 && (1..=150).contains(&temp) {
                    sample.temperature_c = Some(temp as i32);
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
            // Fallback graphics clock if NVAPI was unavailable or failed this tick.
            if sample.clock_mhz.is_none()
                && let Some(getter) = self.clock_info
            {
                let mut clock = 0u32;
                let status = getter(self.gpu, 0 /* NVML_CLOCK_GRAPHICS */, &mut clock);
                if status == 0 && clock <= 6000 {
                    sample.clock_mhz = Some(clock);
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
            // Fallback memory clock if NVAPI did not provide domain[4].
            if sample.memory_clock_mhz.is_none()
                && let Some(getter) = self.clock_info
            {
                let mut clock = 0u32;
                let status = getter(self.gpu, 2 /* NVML_CLOCK_MEM */, &mut clock);
                if status == 0 && clock <= 30_000 {
                    sample.memory_clock_mhz = Some(clock);
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
            if let Some(getter) = self.enforced_limit {
                let mut value = 0;
                let status = getter(self.gpu, &mut value);
                if status == 0 && value > 0 {
                    sample.enforced_limit_w = Some(f64::from(value) / 1000.0);
                } else if nvml_session_lost(status) {
                    return true;
                }
            }
        }
        false
    }
}
impl Drop for Nvml {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
        }
    }
}

/// The fan controller needs only one temperature. Keeping the full NVAPI and
/// NVML dashboard sessions resident added about 27 MB on the reference system.
/// This session uses only the public NVAPI thermal ABI, with its DLL and shutdown
/// lifetime retained on the same thread and an unambiguous single-GPU target.
pub(super) struct GpuTemperature {
    nvapi: Nvapi,
}
impl GpuTemperature {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            nvapi: Nvapi::new()?,
        })
    }
    pub fn sample(&self) -> Result<i32, String> {
        let mut thermal = Thermal {
            version: size_of::<Thermal>() as u32 | (2 << 16),
            ..Default::default()
        };
        // SAFETY: Live single-GPU session, public versioned repr(C) structure.
        let status = unsafe { (self.nvapi.thermal)(self.nvapi.gpu, 0, &mut thermal) };
        if status != 0 || !(1..=3).contains(&thermal.count) {
            return Err(format!(
                "NVAPI fan temperature unavailable: status {status}, count {}",
                thermal.count
            ));
        }
        thermal
            .sensors
            .iter()
            .take(thermal.count as usize)
            .find(|sensor| sensor.target == 1 && (1..=125).contains(&sensor.current))
            .map(|sensor| sensor.current)
            .ok_or("NVAPI GPU temperature missing or invalid".into())
    }
}

/// Enforced power limit and draw only, for "Keep preset". Open it for one
/// read in a disposable process, never retained in the dashboard: a retained
/// session crashed the dashboard inside `nvml.dll` (access violation while
/// reading device state; the trigger is not identified).
pub struct GpuLimitProbe {
    _library: Library,
    shutdown: StatusFn,
    gpu: Handle,
    enforced: NvmlValue,
    power: NvmlValue,
}
impl GpuLimitProbe {
    pub fn new() -> Result<Self, String> {
        let library = system_library("nvml.dll")?;
        // SAFETY: Documented NVML C signatures; the DLL lifetime is retained.
        unsafe {
            let init: StatusFn = *library.get(b"nvmlInit_v2\0").map_err(|e| e.to_string())?;
            let shutdown: StatusFn = *library.get(b"nvmlShutdown\0").map_err(|e| e.to_string())?;
            let device: NvmlDevice = *library
                .get(b"nvmlDeviceGetHandleByIndex_v2\0")
                .map_err(|e| e.to_string())?;
            let enforced: NvmlValue = *library
                .get(b"nvmlDeviceGetEnforcedPowerLimit\0")
                .map_err(|e| e.to_string())?;
            let power: NvmlValue = *library
                .get(b"nvmlDeviceGetPowerUsage\0")
                .map_err(|e| e.to_string())?;
            let status = init();
            if status != 0 {
                return Err(format!("NVML initialization: {status}"));
            }
            let mut gpu = ptr::null_mut();
            let status = device(0, &mut gpu);
            if status != 0 || gpu.is_null() {
                shutdown();
                return Err(format!("NVML GPU enumeration: {status}"));
            }
            Ok(Self {
                _library: library,
                shutdown,
                gpu,
                enforced,
                power,
            })
        }
    }
    /// (enforced limit, draw) in milliwatts.
    pub fn read(&self) -> Result<(u32, u32), String> {
        let (mut limit, mut draw) = (0, 0);
        // SAFETY: Live handle and exact documented u32 out parameters.
        let status = unsafe { (self.enforced)(self.gpu, &mut limit) };
        if status != 0 {
            return Err(format!("NVML enforced power limit unavailable: {status}"));
        }
        // SAFETY: As above.
        let status = unsafe { (self.power)(self.gpu, &mut draw) };
        if status != 0 {
            return Err(format!("NVML power unavailable: {status}"));
        }
        Ok((limit, draw))
    }
}
impl Drop for GpuLimitProbe {
    fn drop(&mut self) {
        unsafe {
            (self.shutdown)();
        }
    }
}

/// Board-agnostic one-shot NVML query of `(default_limit_mw, min_limit_mw, max_limit_mw)`
/// for verifying flashless GPU Dynamic Boost TGP ceiling changes after a
/// dGPU PnP restart on any discrete NVIDIA GPU.
pub fn read_nvml_power_limits() -> Result<(u32, u32, u32), String> {
    read_nvml_power_limits_for(None)
}

/// Board-agnostic one-shot NVML query of `(default_limit_mw, min_limit_mw, max_limit_mw)`
/// used by device-defaults discovery on any NVIDIA laptop.
pub(super) fn read_any_nvml_power_limits() -> Result<(u32, u32, u32), String> {
    read_nvml_power_limits_for(None)
}

fn read_nvml_power_limits_for(expected_name: Option<&str>) -> Result<(u32, u32, u32), String> {
    let nvml = Nvml::new(expected_name)?;
    let (mut default_mw, mut min_mw, mut max_mw) = (0u32, 0u32, 0u32);
    // SAFETY: Live NVML device handle and exact documented u32 out parameters.
    unsafe {
        let status = (nvml.default_limit)(nvml.gpu, &mut default_mw);
        if status != 0 {
            return Err(format!("NVML default power limit unavailable: {status}"));
        }
        let status = (nvml.constraints)(nvml.gpu, &mut min_mw, &mut max_mw);
        if status != 0 {
            return Err(format!("NVML power constraints unavailable: {status}"));
        }
    }
    Ok((default_mw, min_mw, max_mw))
}

/// Construct and use on a single worker thread. No unsafe Send/Sync implementation.
pub struct Nvidia {
    nvapi: Option<Nvapi>,
    nvml: Option<Nvml>,
    blackwell_thermal: Option<super::nvidia_thermal::BlackwellThermalReader>,
    warnings: Vec<String>,
    session_lost: bool,
}
impl Default for Nvidia {
    fn default() -> Self {
        Self::new()
    }
}
impl Nvidia {
    pub fn new() -> Self {
        let mut warnings = vec![];
        let nvapi = match Nvapi::new() {
            Ok(api) => Some(api),
            Err(e) => {
                warnings.push(e);
                None
            }
        };
        let nvml = match Nvml::new(nvapi.as_ref().map(|api| api.name.as_str())) {
            Ok(api) => Some(api),
            Err(e) => {
                warnings.push(e);
                None
            }
        };
        let needs_blackwell_hotspot = nvapi
            .as_ref()
            .is_none_or(|api| api.thermal_layout == ThermalSensorLayout::Blackwell);
        let blackwell_thermal = if needs_blackwell_hotspot {
            nvapi
                .as_ref()
                .and_then(|api| api.pci_bdf)
                .or_else(super::dgpu::nvidia_gpu_pci_bdf)
                .and_then(|bdf| super::nvidia_thermal::BlackwellThermalReader::try_open(bdf).ok())
        } else {
            None
        };
        Self {
            nvapi,
            nvml,
            blackwell_thermal,
            warnings,
            session_lost: false,
        }
    }
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
    pub fn needs_reconnect(&self) -> bool {
        self.session_lost
    }
    pub fn sample(&mut self) -> Option<GpuSample> {
        if self.nvapi.is_none() && self.nvml.is_none() {
            self.session_lost = true;
            return None;
        }
        let (mut sample, mut lost) = self
            .nvapi
            .as_ref()
            .map(|api| api.sample())
            .unwrap_or_default();
        if let Some(nvml) = self.nvml.as_ref().filter(|_| !lost) {
            lost |= nvml.sample(&mut sample);
        }
        if !lost
            && sample.hotspot_temp_c.is_none()
            && let Some(bw) = self.blackwell_thermal.as_ref()
            && let Ok(reading) = bw.sample()
        {
            sample.hotspot_temp_c = reading.hotspot_c;
        }
        self.session_lost = lost;
        if lost {
            self.warnings.extend(sample.warnings.iter().cloned());
        }
        Some(sample)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reconnects_on_lost_session_but_not_unsupported_sensors() {
        assert!(nvapi_session_lost(-10));
        assert!(nvapi_session_lost(-8));
        assert!(!nvapi_session_lost(-104));
        assert!(nvml_session_lost(15));
        assert!(nvml_session_lost(11));
        assert!(nvml_session_lost(18));
        assert!(nvml_session_lost(999));
        assert!(!nvml_session_lost(3));
    }
    #[test]
    fn public_nvapi_structures_have_exact_abi_sizes() {
        assert_eq!(size_of::<Thermal>(), 68);
        assert_eq!(size_of::<ThermalSensorsV2>(), 168);
        assert_eq!(size_of::<VoltRailsStatusV1>(), 76);
        assert_eq!(size_of::<Clocks>(), 264);
        assert_eq!(size_of::<NvmlUtilization>(), 8);
        assert_eq!(size_of::<NvmlMemory>(), 24);
        assert_eq!(std::mem::align_of::<NvmlUtilization>(), 4);
        assert_eq!(std::mem::offset_of!(NvmlUtilization, gpu), 0);
        assert_eq!(std::mem::offset_of!(NvmlUtilization, memory), 4);
        assert_eq!(decode_nvapi_thermal_c(0xFF00), None);
        assert_eq!(decode_nvapi_thermal_c(0), None);
        assert!((decode_nvapi_thermal_c(13224).unwrap() - 51.65625).abs() < 0.01);
        assert_eq!(decode_nvapi_thermal_c(14336), Some(56.0));
    }
    #[test]
    fn refuses_to_combine_different_gpu_models() {
        assert!(same_gpu_name(
            "GeForce RTX 5070 Laptop GPU",
            "NVIDIA GeForce RTX 5070 Laptop GPU"
        ));
        assert!(same_gpu_name(
            "NVIDIA GeForce RTX 5070 Laptop GPU",
            "GeForce RTX 5070 Laptop GPU"
        ));
        assert!(!same_gpu_name(
            "GeForce RTX 5070 Laptop GPU",
            "NVIDIA GeForce RTX 5070 Ti Laptop GPU"
        ));
    }

    #[test]
    fn nvapi_thermal_layout_maps_blackwell_ada_and_ampere_correctly() {
        assert_eq!(
            classify_thermal_layout("NVIDIA GeForce RTX 5070 Laptop GPU"),
            ThermalSensorLayout::Blackwell
        );
        assert_eq!(
            classify_thermal_layout("NVIDIA RTX PRO 6000 Blackwell"),
            ThermalSensorLayout::Blackwell
        );
        assert_eq!(
            classify_thermal_layout("NVIDIA GeForce RTX 4090"),
            ThermalSensorLayout::Ada
        );
        assert_eq!(
            classify_thermal_layout("NVIDIA GeForce RTX 3080"),
            ThermalSensorLayout::Legacy
        );

        let mut bw = [0i32; 32];
        bw[0] = 0xFF00; // Blackwell sentinel
        bw[1] = 52 * 256; // 52.0 °C core
        bw[2] = 60 * 256; // 60.0 °C GDDR7
        assert_eq!(
            extract_nvapi_thermal_sensors(ThermalSensorLayout::Blackwell, &bw),
            (Some(52.0), None, Some(60.0))
        );

        let mut ada = [0i32; 32];
        ada[0] = 61 * 256; // core
        ada[1] = 73 * 256; // hotspot
        ada[7] = 68 * 256; // memory junction
        assert_eq!(
            extract_nvapi_thermal_sensors(ThermalSensorLayout::Ada, &ada),
            (Some(61.0), Some(73.0), Some(68.0))
        );

        let mut amp = [0i32; 32];
        amp[0] = 65 * 256;
        amp[1] = 79 * 256;
        amp[9] = 84 * 256;
        assert_eq!(
            extract_nvapi_thermal_sensors(ThermalSensorLayout::Legacy, &amp),
            (Some(65.0), Some(79.0), Some(84.0))
        );
    }
}
