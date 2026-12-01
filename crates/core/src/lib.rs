//! Hardware-independent policy for GLPH (GamingLaptopPerformanceHub). No OS access or firmware writes.
pub mod app_settings;
pub mod appearance;
pub mod battery;
pub mod ccd;
pub mod color;
pub mod cooling;
pub mod cooling_override;
pub mod cpu;
pub mod curve_editor;
pub mod curve_input;
pub mod curve_view;
pub mod device_defaults;
pub mod fan;
pub mod fan_profile;
pub mod features;
pub mod gpu_power;
pub mod guardian;
pub mod hold;
pub mod hp;
pub mod hp_mode;
pub mod keyboard;
pub mod latest_request;
pub mod lighting_editor;
pub mod message;
pub mod ownership;
pub mod plugins;
pub mod power;
pub mod preset;
pub mod profiles;
pub mod quick_switch;
pub mod readback;
pub mod service;
pub mod supervisor;
pub mod telemetry_history;
pub mod transaction;
pub mod vf;

use serde::{Deserialize, Serialize};

pub const APP_NAME: &str = "GLPH";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Inventory {
    pub manufacturer: String,
    pub model: String,
    pub board: String,
    pub bios: String,
    pub cpus: Vec<String>,
    pub gpus: Vec<String>,
    pub hp_bios_interface_present: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct PowerStatus {
    /// None means Windows could not determine the power source.
    pub ac_connected: Option<bool>,
    pub battery_percent: Option<u8>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct GpuSample {
    pub name: String,
    pub temperature_c: Option<i32>,
    /// High-precision GPU core temperature (°C, 1/256 °C resolution via NVAPI 0x65FE3AAD).
    #[serde(default)]
    pub temperature_exact_c: Option<f32>,
    /// GPU memory junction temperature (°C, e.g. GDDR7 via NVAPI 0x65FE3AAD bit 2).
    #[serde(default)]
    pub memory_temp_c: Option<f32>,
    /// GPU hotspot temperature (°C): native NVAPI `0x65FE3AAD` on Turing/Ampere/Ada,
    /// or read-only signed PawnIO `Nvidia.bin` BJT registers (`BAR0 + 0xAD0A90..0xAD0AA4`)
    /// on Blackwell (RTX 50-series).
    #[serde(default)]
    pub hotspot_temp_c: Option<f32>,
    pub clock_mhz: Option<u32>,
    /// Effective GPU memory clock in MHz.
    #[serde(default)]
    pub memory_clock_mhz: Option<u32>,
    /// Live GPU core voltage in millivolts (via NVAPI 0x465F9BCF).
    #[serde(default)]
    pub voltage_mv: Option<f32>,
    pub power_w: Option<f64>,
    /// GPU core utilization percentage (`0..=100`) from NVML.
    #[serde(default)]
    pub utilization_percent: Option<u8>,
    /// GPU memory controller utilization percentage (`0..=100`) from NVML.
    #[serde(default)]
    pub memory_utilization_percent: Option<u8>,
    /// Dedicated VRAM currently used in MiB.
    #[serde(default)]
    pub vram_used_mb: Option<u32>,
    /// Total dedicated VRAM in MiB.
    #[serde(default)]
    pub vram_total_mb: Option<u32>,
    /// Active NVIDIA performance state (`0` = P0 .. `15` = P15).
    #[serde(default)]
    pub pstate: Option<u8>,
    /// NVML clocks event/throttle bitmask (`nvmlDeviceGetCurrentClocksEventReasons`).
    #[serde(default)]
    pub throttle_reasons: Option<u64>,
    /// Current PCIe link generation (e.g. `4` = Gen4).
    #[serde(default)]
    pub pcie_gen: Option<u8>,
    /// Current PCIe link width (e.g. `8` = x8).
    #[serde(default)]
    pub pcie_width: Option<u8>,
    #[serde(default)]
    pub enforced_limit_w: Option<f64>,
    pub default_limit_w: Option<f64>,
    /// A driver-reported constraint, NOT a measured sustainable TGP.
    pub maximum_limit_w: Option<f64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct CpuSample {
    /// Busy CPU time over the sampling interval; this is not package wattage.
    pub busy_percent: Option<f64>,
    pub logical_processors: Option<u32>,
    /// Requires a verified CPU-family-specific hardware reader; never estimated from load.
    pub package_power_w: Option<f64>,
    /// CPU hardware temperature; see hardware.temperature_kind (Tctl here).
    /// An ACPI thermal zone is never substituted.
    pub temperature_c: Option<f64>,
    /// Explicit provenance/interval for optional, verified hardware readings.
    /// Effective clocks come strictly from direct hardware counters (APERF/MPERF),
    /// never from Windows power-manager estimates.
    pub hardware: Option<CpuHardwareSample>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CpuHardwareSample {
    pub schema: u32,
    pub source: CpuHardwareSource,
    pub temperature_kind: CpuTemperatureKind,
    pub package_power_w: Option<f64>,
    pub temperature_c: Option<f64>,
    pub power_interval_ms: Option<u64>,
    /// Read-only per-logical-processor interval means; never Windows MHz.
    #[serde(default)]
    pub effective_clocks: Option<cpu::CpuEffectiveClocks>,
    /// CCD1 silicon temperature (°C, Zen 4 SMN 0x59B08).
    #[serde(default)]
    pub ccd1_temp_c: Option<f64>,
    /// CCD2 silicon temperature (°C, Zen 4 SMN 0x59B0C).
    #[serde(default)]
    pub ccd2_temp_c: Option<f64>,
    /// Core rail power (W, PM-table 0x540208).
    #[serde(default)]
    pub core_power_w: Option<f64>,
    /// SoC rail power (W, PM-table 0x540208).
    #[serde(default)]
    pub soc_power_w: Option<f64>,
    /// Peak / SVI3 core voltage (V, PM-table 0x540208).
    #[serde(default)]
    pub vcore_v: Option<f64>,
    /// SoC voltage (V, PM-table 0x540208).
    #[serde(default)]
    pub soc_v: Option<f64>,
    /// Live PPT draw (W, PM-table 0x540208).
    #[serde(default)]
    pub ppt_w: Option<f64>,
    /// Active PPT limit (W, PM-table 0x540208).
    #[serde(default)]
    pub ppt_limit_w: Option<f64>,
    /// Live TDC current (A, PM-table 0x540208).
    #[serde(default)]
    pub tdc_a: Option<f64>,
    /// Active TDC limit (A, PM-table 0x540208).
    #[serde(default)]
    pub tdc_limit_a: Option<f64>,
    /// Live EDC current (A, PM-table 0x540208).
    #[serde(default)]
    pub edc_a: Option<f64>,
    /// Active EDC limit (A, PM-table 0x540208).
    #[serde(default)]
    pub edc_limit_a: Option<f64>,
    /// Active Tctl thermal limit (°C, PM-table 0x540208).
    #[serde(default)]
    pub thermal_limit_c: Option<f64>,
    /// Optional Blackwell GPU hotspot temperature (°C) read by the elevated sensor
    /// helper via the signed PawnIO `Nvidia.bin` module when the main UI runs unprivileged.
    #[serde(default)]
    pub gpu_hotspot_temp_c: Option<f32>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuHardwareSource {
    PawnioAmdRapl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CpuTemperatureKind {
    AmdTctl,
}

impl Default for CpuHardwareSample {
    fn default() -> Self {
        Self {
            schema: 1,
            source: CpuHardwareSource::PawnioAmdRapl,
            temperature_kind: CpuTemperatureKind::AmdTctl,
            package_power_w: None,
            temperature_c: None,
            power_interval_ms: None,
            effective_clocks: None,
            ccd1_temp_c: None,
            ccd2_temp_c: None,
            core_power_w: None,
            soc_power_w: None,
            vcore_v: None,
            soc_v: None,
            ppt_w: None,
            ppt_limit_w: None,
            tdc_a: None,
            tdc_limit_a: None,
            edc_a: None,
            edc_limit_a: None,
            thermal_limit_c: None,
            gpu_hotspot_temp_c: None,
            warnings: vec![],
        }
    }
}

impl CpuHardwareSample {
    pub fn validate(&self) -> Result<(), String> {
        let valid_temp =
            |v: Option<f64>| v.is_none_or(|x| x.is_finite() && (0.0..=125.0).contains(&x));
        let valid_power =
            |v: Option<f64>| v.is_none_or(|x| x.is_finite() && (0.0..=300.0).contains(&x));
        let valid_voltage =
            |v: Option<f64>| v.is_none_or(|x| x.is_finite() && (0.0..=2.5).contains(&x));
        let valid_current =
            |v: Option<f64>| v.is_none_or(|x| x.is_finite() && (0.0..=300.0).contains(&x));
        let valid_gpu_temp =
            |v: Option<f32>| v.is_none_or(|x| x.is_finite() && (1.0..=150.0).contains(&x));
        if self.schema != 1
            || !valid_power(self.package_power_w)
            || !valid_temp(self.temperature_c)
            || !valid_temp(self.ccd1_temp_c)
            || !valid_temp(self.ccd2_temp_c)
            || !valid_temp(self.thermal_limit_c)
            || !valid_gpu_temp(self.gpu_hotspot_temp_c)
            || !valid_power(self.core_power_w)
            || !valid_power(self.soc_power_w)
            || !valid_power(self.ppt_w)
            || !valid_power(self.ppt_limit_w)
            || !valid_voltage(self.vcore_v)
            || !valid_voltage(self.soc_v)
            || !valid_current(self.tdc_a)
            || !valid_current(self.tdc_limit_a)
            || !valid_current(self.edc_a)
            || !valid_current(self.edc_limit_a)
            || self
                .power_interval_ms
                .is_some_and(|v| !(150..=10_000).contains(&v))
            || self.package_power_w.is_some() != self.power_interval_ms.is_some()
            || self.warnings.len() > 8
            || self.warnings.iter().any(|w| w.len() > 512)
        {
            return Err(
                "CPU sensor response schema, values or measured interval is invalid".into(),
            );
        }
        if let Some(clocks) = &self.effective_clocks {
            clocks.validate()?;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub inventory: Inventory,
    pub power: PowerStatus,
    #[serde(default)]
    pub cpu: Option<CpuSample>,
    #[serde(default)]
    pub cpu_hardware_status: CpuHardwareStatus,
    /// Diagnostic identity of our approved reader, never a hardware control.
    pub cpu_reader_pid: Option<u32>,
    pub gpu: Option<GpuSample>,
    /// Live chassis IR surface temperature (°C, e.g. HP sensor 0x23), if present.
    #[serde(default)]
    pub chassis_temp_c: Option<u8>,
    /// Active chassis IR surface max-temperature guard (°C), if applicable.
    #[serde(default)]
    pub chassis_max_temp_c: Option<u8>,
    /// Live measured CPU fan speed in RPM (HP WMI 0x20008 / 0x2d).
    #[serde(default)]
    pub cpu_fan_rpm: Option<u32>,
    /// Live measured GPU fan speed in RPM (HP WMI 0x20008 / 0x2d).
    #[serde(default)]
    pub gpu_fan_rpm: Option<u32>,
    /// Active cooling state reported by `GLPHService` (e.g. `"curve"`, `"bios"`, `"max"`).
    #[serde(default)]
    pub cooling_state: Option<String>,
    /// True when the NVIDIA dGPU is confirmed asleep (D3cold) or paused on battery.
    #[serde(default)]
    pub gpu_asleep: bool,
    /// True when telemetry polling is intentionally paused (window hidden/minimized/suspended).
    #[serde(default)]
    pub telemetry_paused: bool,
    /// Set on the first sample after a tray/suspend pause so history curves split cleanly.
    #[serde(default)]
    pub history_gap: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
#[serde(tag = "state", content = "detail", rename_all = "snake_case")]
pub enum CpuHardwareStatus {
    #[default]
    Off,
    Starting,
    Active,
    Paused,
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Profile {
    Quiet,
    Balanced,
    Performance,
    Unleashed,
}

impl Profile {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.to_ascii_lowercase().as_str() {
            "quiet" => Ok(Self::Quiet),
            "balanced" => Ok(Self::Balanced),
            "performance" => Ok(Self::Performance),
            "unleashed" => Ok(Self::Unleashed),
            _ => Err(format!("Unknown profile: {value}")),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ProfilePlan {
    pub profile: Profile,
    pub board: String,
    pub bios: String,
    pub applicable: bool,
    pub requested_features: Vec<&'static str>,
    pub blockers: Vec<&'static str>,
}

/// Phase-1 planning only. There is deliberately no apply method or raw-write escape hatch.
pub fn preview_profile(inventory: &Inventory, profile: Profile) -> ProfilePlan {
    let mut requested_features = vec!["HP performance/thermal profile"];
    if profile == Profile::Unleashed {
        requested_features.extend([
            "OEM-supported custom TGP and Dynamic Boost",
            "Model-specific power budget and heartbeat",
        ]);
    }
    ProfilePlan {
        profile,
        board: inventory.board.clone(),
        bios: inventory.bios.clone(),
        applicable: false,
        requested_features,
        blockers: vec![
            "No model/BIOS combination has validated write support yet",
            "Firmware readback, rollback and AC/resume behavior must be verified first",
        ],
    }
}
