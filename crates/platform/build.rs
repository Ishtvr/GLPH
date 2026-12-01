//! Optional signed module is staged at build time, never downloaded at runtime.
use sha2::{Digest, Sha256};
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rustc-check-cfg=cfg(cpu_sensor_module)");
    let source = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../.tools/pawnio/modules-0.2.11/AMDFamily17.bin");
    println!("cargo:rerun-if-changed={}", source.display());
    if source.is_file() {
        let bytes = fs::read(&source).expect("Read staged signed CPU module");
        assert_eq!(bytes.len(), 10652, "Unexpected CPU module size");
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            "dae74615761b78bdf064dfb3e136252ddcc6fc727d88f14738d0e5800d427a91",
            "Staged CPU module differs from the audited signed release"
        );
        fs::write(
            PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("cpu-module.bin"),
            bytes,
        )
        .expect("Stage embedded CPU module");
        println!("cargo:rustc-cfg=cpu_sensor_module");
    } else {
        println!(
            "cargo:warning=CPU hardware reader unavailable: run scripts/prepare-cpu-module.ps1 for the pinned signed module"
        );
    }
    // The signed RyzenSMU module of the same release drives CPU limits, PBO and
    // Curve Optimizer through the SMU mailbox.
    println!("cargo:rustc-check-cfg=cfg(smu_module)");
    let smu = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../.tools/pawnio/modules-0.2.11/RyzenSMU.bin");
    println!("cargo:rerun-if-changed={}", smu.display());
    if smu.is_file() {
        let bytes = fs::read(&smu).expect("Read staged signed SMU module");
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            "301d9ca397108e09f31bfbd5ac4c9bb4f352a5de68532c32db3ba7ddcde93450",
            "Staged SMU module differs from the audited signed release"
        );
        fs::write(
            PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("smu-module.bin"),
            bytes,
        )
        .expect("Stage embedded SMU module");
        println!("cargo:rustc-cfg=smu_module");
    }
    // The signed Nvidia module of the same release reads read-only Blackwell
    // (GB202/GB203/GB205/GB206/GB207) BJT thermal channels (BAR0 + 0xAD0A90..0xAD0AA4).
    println!("cargo:rustc-check-cfg=cfg(nvidia_sensor_module)");
    let nvidia = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap())
        .join("../../.tools/pawnio/modules-0.2.11/Nvidia.bin");
    println!("cargo:rerun-if-changed={}", nvidia.display());
    if nvidia.is_file() {
        let bytes = fs::read(&nvidia).expect("Read staged signed NVIDIA module");
        assert_eq!(bytes.len(), 20796, "Unexpected NVIDIA module size");
        assert_eq!(
            format!("{:x}", Sha256::digest(&bytes)),
            "2a51262b7215bf3ea82c0f507bc4af50243141f82542dfe611a885c71ce2629a",
            "Staged NVIDIA module differs from the audited signed release"
        );
        fs::write(
            PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("nvidia-module.bin"),
            bytes,
        )
        .expect("Stage embedded NVIDIA module");
        println!("cargo:rustc-cfg=nvidia_sensor_module");
    } else {
        println!(
            "cargo:warning=NVIDIA Blackwell hotspot reader unavailable: run scripts/prepare-cpu-module.ps1 for the pinned signed module"
        );
    }
}
