//! Read-only NVIDIA Blackwell (GB20x) GPU Hotspot reader via the pinned,
//! cryptographically signed PawnIO `Nvidia.bin` module (`0.2.11`, LGPL-2.1).
//!
//! NVIDIA removed the GPU Hotspot channel from public NVAPI (`0x65FE3AAD` returns
//! `0xFF00` / 255 °C) on Blackwell consumer GPUs, while the on-die 6-channel BJT
//! thermal array remains live at `BAR0 + 0xAD0A90..0xAD0AA4`. `Nvidia.bin`
//! verifies PCI Vendor `0x10DE`, Display Class `0x03`, `PCI_COMMAND_MEMORY`
//! (D3cold safety), and `NV_PMC_BOOT_0` chip ID in `{GB202, GB203, GB205,
//! GB206, GB207}` before mapping strictly those 24 read-only bytes.
use super::cpu_hardware::{EXECUTE, Handle, LOAD, VERSION, driver_identity, ioctl, wide};
use sha2::{Digest, Sha256};
use std::ptr;
use windows_sys::Win32::{
    Foundation::{
        GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE, WAIT_ABANDONED, WAIT_OBJECT_0,
    },
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    },
    System::Threading::{ReleaseMutex, WaitForSingleObject},
};

pub const NVIDIA_MODULE_SHA256: &str =
    "2a51262b7215bf3ea82c0f507bc4af50243141f82542dfe611a885c71ce2629a";
#[cfg(nvidia_sensor_module)]
const MODULE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/nvidia-module.bin"));
#[cfg(not(nvidia_sensor_module))]
const MODULE: &[u8] = &[];

const THERMAL_CHANNEL_COUNT: usize = 6;
const THERMAL_CHANNEL_VALID_BIT: u32 = 1 << 30;
const THERMAL_CHANNEL_VALUE_MASK: u32 = 0xFFFF;
const IOCTL_READ_THERMAL_REGISTERS: &[u8] = b"ioctl_read_thermal_registers";

fn embedded_module_verified() -> bool {
    static VERIFIED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *VERIFIED.get_or_init(|| format!("{:x}", Sha256::digest(MODULE)) == NVIDIA_MODULE_SHA256)
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct BlackwellThermalReading {
    /// Maximum temperature across all valid Blackwell BJT thermal channels (°C).
    pub hotspot_c: Option<f32>,
    /// Individual decoded BJT channel temperatures (`BAR0 + 0xAD0A90..0xAD0AA4`).
    pub channels_c: [Option<f32>; THERMAL_CHANNEL_COUNT],
}

/// Decodes the 6 raw PawnIO output cells returned by `Nvidia.bin`'s
/// `ioctl_read_thermal_registers` (`BAR0 + 0xAD0A90..0xAD0AA4`).
///
/// Matches the `Nvidia.p` and LibreHardwareMonitor PR #2467 contract:
/// bit 30 indicates a valid channel; bits 15:0 hold an unsigned Q8.8 Celsius
/// temperature (`(raw & 0xFFFF) / 256.0`). Implausible values and bus-fault
/// sentinels (`0xFFFFFFFF`, `0xBADFxxxx`) are rejected.
pub fn decode_blackwell_thermal_channels(
    raw_cells: &[u64; THERMAL_CHANNEL_COUNT],
) -> BlackwellThermalReading {
    let mut channels_c = [None; THERMAL_CHANNEL_COUNT];
    let mut hotspot_c: Option<f32> = None;

    for (slot, &cell) in channels_c.iter_mut().zip(raw_cells.iter()) {
        if cell > u64::from(u32::MAX) {
            continue;
        }
        let raw = cell as u32;
        if raw == u32::MAX
            || (raw & 0xFFFF_0000) == 0xBADF_0000
            || (raw & THERMAL_CHANNEL_VALID_BIT) == 0
        {
            continue;
        }
        let temp_c = (raw & THERMAL_CHANNEL_VALUE_MASK) as f32 / 256.0;
        if (1.0..=150.0).contains(&temp_c) {
            *slot = Some(temp_c);
            hotspot_c = Some(hotspot_c.map_or(temp_c, |cur| cur.max(temp_c)));
        }
    }

    BlackwellThermalReading {
        hotspot_c,
        channels_c,
    }
}

fn thermal_registers_packet(bus: u8, device: u8, function: u8) -> [u8; 56] {
    let mut packet = [0u8; 56];
    packet[..IOCTL_READ_THERMAL_REGISTERS.len()].copy_from_slice(IOCTL_READ_THERMAL_REGISTERS);
    packet[32..40].copy_from_slice(&u64::from(bus).to_le_bytes());
    packet[40..48].copy_from_slice(&u64::from(device).to_le_bytes());
    packet[48..56].copy_from_slice(&u64::from(function).to_le_bytes());
    packet
}

struct PciLease<'a>(&'a Handle);
impl Drop for PciLease<'_> {
    fn drop(&mut self) {
        // SAFETY: Released only after a successful WaitForSingleObject on this thread.
        unsafe {
            ReleaseMutex(self.0.0);
        }
    }
}

/// Persistent read-only PawnIO session for Blackwell GPU BJT thermal channels.
/// Automatically unmaps BAR0 inside `Nvidia.p::unload()` when dropped (e.g.
/// when entering tray, D3cold sleep, or GPU pause).
pub struct BlackwellThermalReader {
    driver: Handle,
    pci: Handle,
    bdf: (u8, u8, u8),
}

impl BlackwellThermalReader {
    /// Opens and validates the signed PawnIO `Nvidia.bin` module for the given
    /// PCI `(bus, device, function)`. Returns `Err` silently if unprivileged,
    /// PawnIO is absent, or the GPU is not a supported Blackwell chip (`GB20x`).
    pub fn try_open(bdf: (u8, u8, u8)) -> Result<Self, String> {
        if MODULE.is_empty() {
            return Err("Staged signed NVIDIA PawnIO module is not embedded".into());
        }
        if bdf.1 > 0x1F || bdf.2 > 0x07 {
            return Err("NVIDIA PCI device/function index is out of range".into());
        }
        driver_identity()?;
        // SAFETY: Fixed kernel device path; owned handle closed on Drop.
        let handle = unsafe {
            CreateFileW(
                wide("\\\\?\\GLOBALROOT\\Device\\PawnIO").as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(format!(
                "NVIDIA thermal reader requires administrator rights: {}",
                std::io::Error::last_os_error()
            ));
        }
        let driver = Handle(handle);
        let mut version = [0u8; 4];
        if ioctl(&driver, VERSION, &[], &mut version)? != 4
            || u32::from_le_bytes(version) != 0x0002_0200
        {
            return Err("PawnIO version differs from the measured 2.2.0 ABI".into());
        }
        if !embedded_module_verified() {
            return Err("Embedded NVIDIA PawnIO module differs from its signed release".into());
        }
        ioctl(&driver, LOAD, MODULE, &mut [])
            .map_err(|e| format!("NVIDIA PawnIO module load failed: {e}"))?;
        let pci = super::control_lease::create_or_open_mutex("Global\\Access_PCI")?;
        let reader = Self {
            driver,
            pci: Handle(pci),
            bdf,
        };
        // Probe once if the GPU is currently awake and unpaused so non-Blackwell
        // GPUs (Ada/Ampere/Turing, where Nvidia.p returns STATUS_NOT_SUPPORTED)
        // don't keep an unused kernel mapping resident.
        if super::dgpu::nvidia_gpu_awake() == Some(true)
            && !super::control_lease::gpu_pause_active()
            && let Err(err) = reader.sample()
            && !err.contains("PCI mutex")
        {
            return Err(err);
        }
        Ok(reader)
    }

    /// Reads the 6 Blackwell BJT thermal channels and returns their hotspot max.
    /// Never touches the GPU while sleeping (`D3cold`) or during a PnP pause.
    pub fn sample(&self) -> Result<BlackwellThermalReading, String> {
        if super::dgpu::nvidia_gpu_awake() == Some(false) {
            return Err("NVIDIA GPU is asleep (D3cold)".into());
        }
        if super::control_lease::gpu_pause_active() {
            return Err("NVIDIA GPU telemetry is paused for a hardware transaction".into());
        }
        // SAFETY: Valid cross-session mutex handle created in `try_open`.
        let wait = unsafe { WaitForSingleObject(self.pci.0, 100) };
        if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
            return Err("NVIDIA thermal reader could not acquire the shared PCI mutex".into());
        }
        let _pci = PciLease(&self.pci);
        let packet = thermal_registers_packet(self.bdf.0, self.bdf.1, self.bdf.2);
        let mut response = [0u8; THERMAL_CHANNEL_COUNT * 8];
        let count = ioctl(&self.driver, EXECUTE, &packet, &mut response)?;
        if count as usize != response.len() {
            return Err(format!(
                "NVIDIA thermal reader returned {count} bytes instead of {}",
                response.len()
            ));
        }
        let mut cells = [0u64; THERMAL_CHANNEL_COUNT];
        for (dst, chunk) in cells.iter_mut().zip(response.chunks_exact(8)) {
            *dst = u64::from_le_bytes(chunk.try_into().unwrap());
        }
        let reading = decode_blackwell_thermal_channels(&cells);
        if reading.hotspot_c.is_none() {
            return Err("NVIDIA Blackwell thermal registers reported no valid channels".into());
        }
        Ok(reading)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thermal_packet_matches_pawnio_execute_abi() {
        let packet = thermal_registers_packet(1, 0, 0);
        assert_eq!(&packet[..28], b"ioctl_read_thermal_registers");
        assert_eq!(&packet[28..32], &[0, 0, 0, 0]);
        assert_eq!(u64::from_le_bytes(packet[32..40].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(packet[40..48].try_into().unwrap()), 0);
        assert_eq!(u64::from_le_bytes(packet[48..56].try_into().unwrap()), 0);

        let packet2 = thermal_registers_packet(0x81, 0x05, 0x02);
        assert_eq!(
            u64::from_le_bytes(packet2[32..40].try_into().unwrap()),
            0x81
        );
        assert_eq!(u64::from_le_bytes(packet2[40..48].try_into().unwrap()), 5);
        assert_eq!(u64::from_le_bytes(packet2[48..56].try_into().unwrap()), 2);
    }

    #[test]
    fn decodes_valid_blackwell_bjt_channels_and_picks_maximum() {
        // Bit 30 (0x4000_0000) valid; Q8.8 fixed-point Celsius in bits 15:0.
        let ch0 = 0x4000_0000u64 | (74u64 * 256 + 128); // 74.5 °C
        let ch1 = 0x4000_0000u64 | (68u64 * 256); // 68.0 °C
        let ch2 = 99u64 * 256; // invalid (bit 30 clear) -> ignored
        let ch3 = 0x4000_0000u64 | (78u64 * 256 + 64); // 78.25 °C -> hotspot max
        let ch4 = 0xBADF_0100u64; // bus fault sentinel -> ignored
        let ch5 = 0xFFFF_FFFFu64; // disconnected sentinel -> ignored

        let reading = decode_blackwell_thermal_channels(&[ch0, ch1, ch2, ch3, ch4, ch5]);
        assert_eq!(reading.channels_c[0], Some(74.5));
        assert_eq!(reading.channels_c[1], Some(68.0));
        assert_eq!(reading.channels_c[2], None);
        assert_eq!(reading.channels_c[3], Some(78.25));
        assert_eq!(reading.channels_c[4], None);
        assert_eq!(reading.channels_c[5], None);
        assert_eq!(reading.hotspot_c, Some(78.25));
    }

    #[test]
    fn rejects_implausible_and_high_bit_corrupted_channels() {
        let zero = 0x4000_0000u64; // 0.0 °C -> below 1.0 °C floor
        let hot = 0x4000_0000u64 | (200u64 * 256); // 200.0 °C -> above 150.0 °C cap
        let high_bits = (1u64 << 40) | 0x4000_0000u64 | (60u64 * 256);
        let reading = decode_blackwell_thermal_channels(&[zero, hot, high_bits, 0, 0, 0]);
        assert_eq!(reading.hotspot_c, None);
        assert!(reading.channels_c.iter().all(Option::is_none));
    }

    #[test]
    #[cfg(nvidia_sensor_module)]
    fn embedded_nvidia_module_matches_pinned_sha256() {
        assert_eq!(MODULE.len(), 20_796);
        assert!(embedded_module_verified());
    }
}
