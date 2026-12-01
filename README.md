# GLPH — GamingLaptopPerformanceHub

[![Platform](https://img.shields.io/badge/platform-Windows%2011%20x64-0078D4?style=flat-square)](#supported-hardware)
[![Built with](https://img.shields.io/badge/built%20with-Rust%20%2B%20Slint-DEA584?style=flat-square)](#building-from-source)
[![Release](https://img.shields.io/badge/release-v2.0.0--alpha.1-2EA043?style=flat-square)](https://github.com/Ishtvr/GLPH/releases/latest)
[![License](https://img.shields.io/badge/license-MIT-blue?style=flat-square)](LICENSE)

A lightweight, native Windows hardware telemetry, fan control, and performance tuning hub for gaming laptops — written in **Rust** and **Slint**.  
GLPH runs completely independently of OEM bloatware and third-party monitoring suites, with zero background polling while minimized to the system tray.

---

## Screenshots

### Overview — Live Telemetry & All GPU / CPU / Thermal / Windows Tuning Settings
![GLPH Overview](docs/screenshots/overview.png)

### Dedicated Telemetry Tab (Symmetrical CPU & GPU Sensors, CPU & RTX 50 Hotspot & Cooling)
![GLPH Telemetry Tab](docs/screenshots/telemetry.png)

<details>
<summary><strong>More screenshots (Light Theme, Fan Curves, Optional HP OMEN Plugin & Plugin Manager)</strong></summary>

#### Telemetry — Light Theme
![GLPH Telemetry Light](docs/screenshots/telemetry-light.png)

#### Synchronized Fan Curves (`GLPHService`)
![GLPH Cooling](docs/screenshots/cooling.png)

#### Optional Plugin: HP OMEN Control (4-Zone RGB Keyboard & Native Modes)
![HP OMEN Plugin](docs/screenshots/hp-omen-plugin.png)

#### Plugin Manager (`Settings → Plugins`)
![GLPH Plugin Manager](docs/screenshots/plugins.png)

</details>

---

## Key Features

- **Raise GPU Power Limit / TGP Beyond Stock OEM Limits (Flashless):** Increase the discrete NVIDIA GPU's dynamic TGP ceiling without flashing a custom VBIOS (e.g. raising a stock `115 W` laptop limit up to `140 W` with safe PnP handshake and rollback), alongside Dynamic Boost, core/VRAM clock offsets, and Delta V/F curves with Blackwell drift guard.
- **Native Hardware Telemetry Tab (Symmetrical CPU ↔ GPU Matrix):**
  - **AMD Ryzen CPU:** Core temperature, **CPU Hotspot** with `Δ` spread and `≥ 95 °C` warning highlight, CCD1 / CCD2 temperatures, RAPL package power, Core / SoC rails, PPT / TDC / EDC + active limits, Vcore & SoC voltage, thermal limit, and APERF/MPERF effective clocks.
  - **NVIDIA GeForce GPU:** Exact core temperature (`1/256 °C`), **GPU Hotspot temperature (RTX 20 / 30 / 40 via NVAPI & RTX 50 Blackwell via signed PawnIO `Nvidia.bin` BJT registers)** with `Δ` core-to-hotspot spread and `≥ 95 °C` warning highlight, GDDR6X/GDDR7 memory temperature, core voltage, core/memory clocks, VRAM usage, P-State, throttle reasons, and PCIe link status.
  - **Cooling & Chassis:** Live CPU/GPU fan RPM, chassis IR surface temperature, and active cooling state.
- **Live Polling Rate (`250 ms` – `5 s`):** Switchable live in the Telemetry header and synced with Settings, with `1 min / 5 min / 15 min` chart windows and anti-flicker stale-hold buffering shared with the Overview page.
- **Zero Telemetry in Tray & D3cold Sleep Guard:** Hiding or minimizing GLPH to the tray releases all hardware handles and pauses all timers (`0 %` CPU, `0` dGPU wakeups). On battery or when a Hybrid/Optimus dGPU enters `D3cold`, GPU polling pauses automatically without waking the card.
- **Decoupled Power & Performance Tuning:** Independent **GPU** (clock/VRAM offsets, Delta V/F curves with Blackwell drift guard), **CPU** (PPT/Slow/TDC/EDC/Tctl, PBO, All-Core & Per-Core Curve Optimizer with persistent memory when switching modes), and **Windows** power/refresh-rate presets — safeguarded by a 45 s boot-crash guard and explicit rollback journals.
- **Synchronized Session-0 Cooling Service (`GLPHService`):** Optional LocalSystem background service driving both CPU and GPU fans symmetrically from the highest sensor temperature (`max(CPU, GPU)`) with chassis IR thermal protection.
- **Optional Modular Plugins (`.glph`):** Vendor-specific features (such as **HP OMEN Control** for 4-zone RGB keyboard lighting and native HP OMEN performance modes) ship as optional `.glph` plugin packages so the core app stays lean and vendor-agnostic.

---

## Supported Hardware

GLPH targets Windows x64 gaming laptops with **AMD Ryzen** processors and **NVIDIA GeForce** discrete GPUs:

| Component | Supported Hardware | Telemetry & Control Path | Requirements |
| --- | --- | --- | --- |
| **CPU** | **AMD Ryzen** (Zen 4 / Dragon Range & compatible Ryzen SMU platforms; validated on Ryzen 9 8940HX) | Native Windows load + embedded signed `AMDFamily17.bin` (RAPL, SMN Tctl/CCD, APERF) & `RyzenSMU.bin` (PPT/Slow/TDC/EDC/Tctl, PBO, Curve Optimizer) | [PawnIO 2.2.0](https://pawnio.eu/) kernel driver (offered automatically by installer) |
| **GPU (RTX 20 / 30 / 40)** | **NVIDIA GeForce** Turing, Ampere & Ada Lovelace GPUs | Native `nvapi64.dll` + `nvml.dll` (Core temp, **native Hotspot**, VRAM Junction, Voltage, Clocks, Power, VRAM, P-State, PCIe, Offsets, V/F Curves) | Standard NVIDIA Game Ready / Studio Driver |
| **GPU (RTX 50 Blackwell)** | **NVIDIA GeForce RTX 50-Series** (`GB202`, `GB203`, `GB205`, `GB206`, `GB207`) | Native `nvapi64.dll` + `nvml.dll` (Core temp, GDDR7 Junction, Voltage, Clocks, Power, VRAM, P-State, PCIe) **+ embedded signed `Nvidia.bin`** (`BAR0 + 0xAD0A90..0xAD0AA4` BJT array for **true GPU Hotspot**) | Standard NVIDIA Driver + [PawnIO 2.2.0](https://pawnio.eu/) (for Blackwell Hotspot) |
| **Laptop Fan / OEM Controls** | Generic Windows power & display controls on any laptop; **HP OMEN** fan curves, chassis IR, 4-zone RGB & HP modes via WMI | Native Windows Power/Display APIs; optional **`hp-omen-control` plugin** & `GLPHService` for HP BIOS WMI | Optional `hp-omen-control-2.0.0.glph` plugin (HP OMEN laptops only) |
| **Operating System** | **Windows 11 x64** / **Windows 10 x64** (Build 19041+) | Secure Boot & Memory Integrity (HVCI) compatible | Administrator approval for `PawnIO` / machine install |

> **Experimental Hardware Tuning Notice:** All tuning features — especially **raising the GPU power / TGP limit**, Delta V/F curves, and AMD CPU SMU / Curve Optimizer settings — have so far **only been tested on the reference HP OMEN 16 (`8E35` / Ryzen 9 `8940HX` / RTX 5070 Laptop)** and have **not yet been verified on other laptop models or devices**. Read-only telemetry works broadly across supported AMD/NVIDIA hardware, while write controls on untested hardware should be used cautiously.
>
> **No third-party monitoring app required:** GLPH does **not** depend on HWiNFO, HWMonitor, GPU-Z, LibreHardwareMonitor, or OMEN Gaming Hub. The read-only hardware modules (`AMDFamily17.bin`, `RyzenSMU.bin`, `Nvidia.bin`) are compiled directly into `glph.exe` and talk only to the signed open-source Windows kernel driver **PawnIO 2.2.0**.

---

## Tested Reference Device & Specs

GLPH is developed and hardware-validated on the following reference laptop:

| Specification | Reference System |
| --- | --- |
| **Device** | HP OMEN Gaming Laptop `16-ap0xxx` |
| **Motherboard / BIOS** | HP `8E35` (rev `99.24`) · AMI BIOS `F.13` |
| **Processor (CPU)** | AMD Ryzen 9 `8940HX` (16 Cores / 32 Threads · Zen 4 Dragon Range · SMU `0x546F00` · PM Table `0x540208`) |
| **Graphics (dGPU)** | NVIDIA GeForce **RTX 5070 Laptop GPU** (8 GB GDDR7 · `GB206` · `PCI\VEN_10DE&DEV_2D18` · VBIOS `98.06.2a.40.da` · Driver `621.40`) |
| **Integrated GPU** | AMD Radeon 610M (Hybrid / Optimus D3cold sleep verified) |
| **Memory (RAM)** | 32 GB DDR5-5200 (`2 × 16 GB` SK Hynix `HMCG78AGBSA095N`) |
| **Operating System** | Windows 11 Pro x64 (Build `26200`) with Secure Boot enabled |

Detailed hardware validation notes and safety limits are documented in [docs/HARDWARE_MATRIX.md](docs/HARDWARE_MATRIX.md) and [docs/CPU_SENSORS.md](docs/CPU_SENSORS.md).

---

## Installation Guide

### 1. Download the Latest Release

Go to the [**Releases page**](https://github.com/Ishtvr/GLPH/releases/latest) and download:

- **`GLPH-2.0.0-alpha.1-win64.zip`** *(required — core application, Session-0 cooling service & installer scripts)*
- **`hp-omen-control-2.0.0.glph`** *(optional — only if you use an HP OMEN laptop and want 4-zone RGB lighting & native HP OMEN performance modes)*

### 2. Install GLPH & PawnIO 2.2.0

1. Extract `GLPH-2.0.0-alpha.1-win64.zip` to a temporary folder.
2. Double-click **`Install.cmd`** (or run PowerShell inside the extracted folder):
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File .\install-app.ps1 -InstallPawnIO
   ```
3. **Automatic PawnIO 2.2.0 Driver Setup:**
   - If the signed **PawnIO 2.2.0** kernel driver is not yet installed, `Install.cmd` asks whether to install it automatically (`[Y/N]`).
   - `install-pawnio.ps1` downloads the official signed `PawnIO_setup.exe` (`2.2.0`) from [`namazso/PawnIO.Setup`](https://github.com/namazso/PawnIO.Setup/releases/tag/2.2.0), verifies its exact byte size, **SHA-256 hash**, and **Authenticode signature** before running, and skips cleanly if PawnIO 2.2.0 is already present.
   - Without PawnIO, GLPH still works for standard NVIDIA GPU telemetry (including RTX 20/30/40 Hotspot) and Windows controls; installing PawnIO unlocks **AMD CPU sensors, AMD SMU/Curve Optimizer tuning, and RTX 50 Blackwell GPU Hotspot**.
4. Confirm the Windows UAC prompt — GLPH is installed into the protected `C:\Program Files\GLPH\` directory with Start Menu and Desktop shortcuts.

### 3. *(Optional)* Install the HP OMEN Control Plugin

If you own an **HP OMEN** laptop and downloaded **`hp-omen-control-2.0.0.glph`**:

1. Launch **GLPH**.
2. Open **Settings → Plugins** (`Einstellungen → Plugins`).
3. Click **`+ Add Plugin`** (`+ Plugin hinzufügen`) and select **`hp-omen-control-2.0.0.glph`**.
4. Flip the toggle next to **HP OMEN Control** (`HP OMEN Steuerung`) to **Active** — the **HP OMEN** sidebar tab (4-zone RGB keyboard + Quiet / Balanced / Performance / Unleashed modes) appears immediately without restarting.

### 4. *(Optional)* Install the Session-0 Cooling Service (`GLPHService`)

For synchronized custom fan curves running smoothly in Session 0 before login:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\install-service.ps1 -Mode Install
```

*(You can also enable **Start with Windows (in tray)** directly inside GLPH under **Settings → General**.)*

### Updating & Uninstalling

- **Updating:** Exit GLPH via the tray icon, extract the new release ZIP, and run `Install.cmd` again. Existing presets, fan curves, and installed plugins in `%USERPROFILE%\.performance-hub` / `%USERPROFILE%\.glph` are preserved.
- **Uninstalling:** Exit GLPH from the tray, then run:
  ```powershell
  powershell -NoProfile -ExecutionPolicy Bypass -File .\install-service.ps1 -Mode Remove
  powershell -NoProfile -ExecutionPolicy Bypass -File .\install-startup.ps1 -Mode Remove
  powershell -NoProfile -ExecutionPolicy Bypass -File .\install-app.ps1 -Mode Remove
  ```
  See [docs/RECOVERY.md](docs/RECOVERY.md) for safe rollback and recovery procedures.

---

## Building from Source

Prerequisites: **Windows x64**, **Rust toolchain (`msvc`)**, Visual Studio C++ Build Tools, and Windows SDK.

```powershell
# 1. Stage the pinned signed PawnIO modules (AMDFamily17.bin, RyzenSMU.bin, Nvidia.bin) and LGPL sources
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\prepare-cpu-module.ps1

# 2. Run checks & unit tests
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# 3. Build release binaries (glph.exe & glph-service.exe)
cargo build --release --workspace

# 4. Build the full verifiable release ZIP + optional HP OMEN plugin + SHA256SUMS
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-release.ps1
```

---

## Security, Licenses & Disclaimer

- **GLPH source code:** [MIT License](LICENSE).
- **UI Framework:** [Slint](third-party/Slint/LICENSE.md) (Royalty-free desktop license).
- **Embedded signed hardware modules (`AMDFamily17.bin`, `RyzenSMU.bin`, `Nvidia.bin`):** [PawnIO.Modules](https://github.com/namazso/PawnIO.Modules) (`0.2.11`, **LGPL-2.1-or-later** — corresponding module sources and license texts are shipped in every release archive under `third-party/PawnIO.Modules/`).
- **Disclaimer:** Hardware voltage, power-limit, and fan-curve tuning interacts with low-level firmware and silicon limits. **Use at your own risk.**
- **AI-Assisted Development:** This project is developed with the assistance of AI.
