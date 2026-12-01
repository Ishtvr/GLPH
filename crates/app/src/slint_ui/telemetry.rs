//! Presentation adapter for the unified Overview telemetry strip and dedicated Telemetrie tab.
use super::*;
use glph_core::CpuHardwareStatus;
use glph_core::telemetry_history::{
    CurrentMetrics, HistorySample, HistoryWindow, TemperatureHistory,
};
use std::fmt::Write;
use std::time::Duration;

const DASH: &str = "—";
/// Maximum SVG curve points emitted per series so 15 min @ 250 ms (3 600 samples)
/// stays silky smooth on the Slint software renderer.
const MAX_SVG_POINTS: usize = 240;

const ROW_LIVE: i32 = 0;
const ROW_MUTED: i32 = 1;
const ROW_UNSUPPORTED: i32 = 2;
const ROW_WARNING: i32 = 3;

pub(super) struct TelemetryUiState {
    history: TemperatureHistory,
    window: HistoryWindow,
    y_ticks: Rc<VecModel<TelemetryTick>>,
    x_ticks: Rc<VecModel<TelemetryTick>>,
    cpu_thermal_rows: Rc<VecModel<SensorMetricRow>>,
    cpu_power_rows: Rc<VecModel<SensorMetricRow>>,
    cpu_clock_rows: Rc<VecModel<SensorMetricRow>>,
    gpu_thermal_rows: Rc<VecModel<SensorMetricRow>>,
    gpu_power_rows: Rc<VecModel<SensorMetricRow>>,
    gpu_memory_rows: Rc<VecModel<SensorMetricRow>>,
}

impl Default for TelemetryUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl TelemetryUiState {
    pub(super) fn new() -> Self {
        Self {
            history: TemperatureHistory::new(),
            window: HistoryWindow::Min5,
            y_ticks: Rc::new(VecModel::default()),
            x_ticks: Rc::new(VecModel::default()),
            cpu_thermal_rows: Rc::new(VecModel::default()),
            cpu_power_rows: Rc::new(VecModel::default()),
            cpu_clock_rows: Rc::new(VecModel::default()),
            gpu_thermal_rows: Rc::new(VecModel::default()),
            gpu_power_rows: Rc::new(VecModel::default()),
            gpu_memory_rows: Rc::new(VecModel::default()),
        }
    }

    pub(super) fn attach(&self, w: &AppWindow) {
        let state = w.global::<TelemetryState>();
        state.set_window_index(self.window.index());
        state.set_y_ticks(self.y_ticks.clone().into());
        state.set_x_ticks(self.x_ticks.clone().into());
        state.set_cpu_thermal_rows(self.cpu_thermal_rows.clone().into());
        state.set_cpu_power_rows(self.cpu_power_rows.clone().into());
        state.set_cpu_clock_rows(self.cpu_clock_rows.clone().into());
        state.set_gpu_thermal_rows(self.gpu_thermal_rows.clone().into());
        state.set_gpu_power_rows(self.gpu_power_rows.clone().into());
        state.set_gpu_memory_rows(self.gpu_memory_rows.clone().into());
        sync_ticks(&self.y_ticks, build_y_ticks(50.0, 90.0));
        sync_ticks(&self.x_ticks, build_x_ticks(self.window));
        state.set_cpu_peak_text(format_peak(None).into());
        state.set_gpu_peak_text(format_peak(None).into());
        state.set_status_pill_kind(1);
        state.set_status_pill_text(t("telemetry.status_paused").into());
    }

    pub(super) fn set_paused(&self, w: &AppWindow, paused: bool) {
        let state = w.global::<TelemetryState>();
        if state.get_telemetry_paused() != paused {
            state.set_telemetry_paused(paused);
        }
        if paused {
            state.set_status_pill_kind(1);
            set_if_changed(
                state.get_status_pill_text(),
                |v| state.set_status_pill_text(v),
                t("telemetry.status_paused").to_owned(),
            );
        }
    }

    pub(super) fn select_window(&mut self, w: &AppWindow, index: i32) {
        let next = HistoryWindow::from_index(index);
        self.window = next;
        w.global::<TelemetryState>().set_window_index(next.index());
        self.render_window(w);
    }

    pub(super) fn push_snapshot(&mut self, w: &AppWindow, s: &Snapshot) {
        self.history.push_snapshot(s);
        self.apply_metrics(w, s);
        self.render_window(w);
    }

    /// Seeds a realistic deterministic 5-minute dual-curve history for `--ui-test` mode.
    pub(super) fn seed_test_history(&mut self, w: &AppWindow, s: &Snapshot) {
        self.history.clear();
        let cpu_end = s
            .cpu
            .as_ref()
            .and_then(|c| c.temperature_c)
            .map_or(68.5_f32, |v| v as f32);
        let gpu_end = s
            .gpu
            .as_ref()
            .and_then(|g| {
                g.temperature_exact_c
                    .or_else(|| g.temperature_c.map(|v| v as f32))
            })
            .unwrap_or(64.0_f32);
        let total_points = 61usize;
        for i in 0..total_points {
            let t = i as f32 / (total_points - 1) as f32;
            let cpu = if i == total_points - 1 {
                cpu_end
            } else {
                let wave = (t * std::f32::consts::TAU * 2.1).sin() * 6.5
                    + (t * std::f32::consts::TAU * 4.7).cos() * 3.0;
                (58.0 + t * 14.0 + wave).clamp(48.0, 88.0)
            };
            let gpu = if i == total_points - 1 {
                gpu_end
            } else {
                let wave = (t * std::f32::consts::TAU * 1.4 - 0.6).sin() * 4.5
                    + (t * std::f32::consts::TAU * 3.2).cos() * 1.6;
                (53.0 + t * 11.5 + wave).clamp(44.0, 78.0)
            };
            self.history
                .push_at(Duration::from_secs(i as u64 * 5), Some(cpu), Some(gpu));
        }
        self.apply_metrics(w, s);
        self.render_window(w);
    }

    fn apply_metrics(&self, w: &AppWindow, s: &Snapshot) {
        let state = w.global::<TelemetryState>();
        let metrics = CurrentMetrics::from_snapshot(s);

        let cpu_name = s.inventory.cpus.first().map(String::as_str).unwrap_or("");
        let gpu_name = s
            .gpu
            .as_ref()
            .map(|g| g.name.as_str())
            .or_else(|| s.inventory.gpus.first().map(String::as_str))
            .unwrap_or("");
        let summary = match (cpu_name.is_empty(), gpu_name.is_empty()) {
            (false, false) => format!("{cpu_name}  ·  {gpu_name}"),
            (false, true) => cpu_name.to_owned(),
            (true, false) => gpu_name.to_owned(),
            (true, true) => String::new(),
        };
        set_if_changed(
            state.get_hardware_summary(),
            |v| state.set_hardware_summary(v),
            summary,
        );
        set_if_changed(
            state.get_cpu_model_short(),
            |v| state.set_cpu_model_short(v),
            cpu_name.to_owned(),
        );
        set_if_changed(
            state.get_gpu_model_short(),
            |v| state.set_gpu_model_short(v),
            gpu_name.to_owned(),
        );

        // Global status pill & bridge warning banner
        let (pill_kind, pill_text, warning_text) = if s.telemetry_paused {
            (1, t("telemetry.status_paused").to_owned(), String::new())
        } else if let CpuHardwareStatus::Error(detail) = &s.cpu_hardware_status {
            (
                2,
                t("telemetry.status_disconnected").to_owned(),
                crate::ui::cpu_error_message(detail).to_owned(),
            )
        } else if s.gpu_asleep {
            (
                1,
                t("telemetry.status_gpu_sleeping").to_owned(),
                String::new(),
            )
        } else {
            (0, t("telemetry.status_active").to_owned(), String::new())
        };
        if state.get_telemetry_paused() != s.telemetry_paused {
            state.set_telemetry_paused(s.telemetry_paused);
        }
        if state.get_status_pill_kind() != pill_kind {
            state.set_status_pill_kind(pill_kind);
        }
        set_if_changed(
            state.get_status_pill_text(),
            |v| state.set_status_pill_text(v),
            pill_text,
        );
        set_if_changed(
            state.get_bridge_warning_text(),
            |v| state.set_bridge_warning_text(v),
            warning_text,
        );

        // Hero CPU readouts
        let (cpu_t, cpu_valid) = format_hero_temp(metrics.cpu_temp_c);
        set_if_changed(
            state.get_cpu_temp_value(),
            |v| state.set_cpu_temp_value(v),
            cpu_t,
        );
        if state.get_cpu_temp_valid() != cpu_valid {
            state.set_cpu_temp_valid(cpu_valid);
        }

        let cpu_hw = s.cpu.as_ref().and_then(|c| c.hardware.as_ref());
        let vcore_short = format_volts(cpu_hw.and_then(|h| h.vcore_v));
        set_if_changed(
            state.get_cpu_voltage_short(),
            |v| state.set_cpu_voltage_short(v),
            vcore_short,
        );

        // Hero GPU readouts & sleeping state
        let gpu_state = if s.gpu_asleep {
            1
        } else if s.gpu.is_none() {
            2
        } else {
            0
        };
        if state.get_gpu_state() != gpu_state {
            state.set_gpu_state(gpu_state);
        }
        let gpu_badge = if s.gpu_asleep {
            "D3cold".to_owned()
        } else if let Some(p) = s.gpu.as_ref().and_then(|g| g.pstate) {
            format!("P{p}")
        } else {
            String::new()
        };
        set_if_changed(
            state.get_gpu_state_badge(),
            |v| state.set_gpu_state_badge(v),
            gpu_badge,
        );

        let (gpu_t, gpu_valid) = if s.gpu_asleep {
            (DASH.to_owned(), false)
        } else {
            format_hero_temp(metrics.gpu_temp_c)
        };
        set_if_changed(
            state.get_gpu_temp_value(),
            |v| state.set_gpu_temp_value(v),
            gpu_t,
        );
        if state.get_gpu_temp_valid() != gpu_valid {
            state.set_gpu_temp_valid(gpu_valid);
        }

        set_if_changed(
            state.get_cpu_power(),
            |v| state.set_cpu_power(v),
            format_watts(metrics.cpu_watts),
        );
        set_if_changed(
            state.get_cpu_clock(),
            |v| state.set_cpu_clock(v),
            format_cpu_clock_ghz(metrics.cpu_clock_ghz),
        );
        set_if_changed(
            state.get_cpu_util(),
            |v| state.set_cpu_util(v),
            format_util_pct(metrics.cpu_util_pct),
        );

        let (gpu_power, gpu_clock, gpu_util, gpu_vram) = if s.gpu_asleep {
            (
                DASH.to_owned(),
                DASH.to_owned(),
                DASH.to_owned(),
                DASH.to_owned(),
            )
        } else {
            let g = s.gpu.as_ref();
            (
                format_watts(metrics.gpu_watts),
                format_gpu_clock_mhz(metrics.gpu_clock_mhz),
                format_util_pct(metrics.gpu_util_pct.map(f32::from)),
                format_vram_gb(
                    g.and_then(|g| g.vram_used_mb),
                    g.and_then(|g| g.vram_total_mb),
                ),
            )
        };
        set_if_changed(state.get_gpu_power(), |v| state.set_gpu_power(v), gpu_power);
        set_if_changed(state.get_gpu_clock(), |v| state.set_gpu_clock(v), gpu_clock);
        set_if_changed(state.get_gpu_util(), |v| state.set_gpu_util(v), gpu_util);
        set_if_changed(
            state.get_gpu_vram_summary(),
            |v| state.set_gpu_vram_summary(v),
            gpu_vram,
        );

        // Structured CPU detail rows
        let (cpu_thermal, cpu_power_rows, cpu_clock_rows) = build_cpu_rows(s, &metrics);
        sync_rows(&self.cpu_thermal_rows, cpu_thermal);
        sync_rows(&self.cpu_power_rows, cpu_power_rows);
        sync_rows(&self.cpu_clock_rows, cpu_clock_rows);

        // Structured GPU detail rows
        let (gpu_thermal, gpu_power_rows, gpu_memory_rows) = build_gpu_rows(s, &metrics);
        sync_rows(&self.gpu_thermal_rows, gpu_thermal);
        sync_rows(&self.gpu_power_rows, gpu_power_rows);
        sync_rows(&self.gpu_memory_rows, gpu_memory_rows);

        // Cooling & Chassis strip
        set_if_changed(
            state.get_fan_cpu_rpm(),
            |v| state.set_fan_cpu_rpm(v),
            format_rpm(s.cpu_fan_rpm),
        );
        set_if_changed(
            state.get_fan_gpu_rpm(),
            |v| state.set_fan_gpu_rpm(v),
            format_rpm(s.gpu_fan_rpm),
        );
        let chassis_ir = s
            .chassis_temp_c
            .map_or_else(|| DASH.to_owned(), |c| format!("{c} °C"));
        let chassis_limit = s
            .chassis_max_temp_c
            .map_or_else(String::new, |lim| format!("Limit {lim} °C"));
        set_if_changed(
            state.get_chassis_ir_temp(),
            |v| state.set_chassis_ir_temp(v),
            chassis_ir,
        );
        set_if_changed(
            state.get_chassis_ir_limit(),
            |v| state.set_chassis_ir_limit(v),
            chassis_limit,
        );
        let cooling_mode = match s.cooling_state.as_deref().map(str::trim) {
            Some("curve") => t("fan.quick.curve").to_owned(),
            Some("bios") => t("fan.quick.auto").to_owned(),
            Some("max") => t("fan.quick.max").to_owned(),
            Some("paused") => t("telemetry.status_paused").to_owned(),
            Some(other) if !other.is_empty() => other.to_owned(),
            _ => DASH.to_owned(),
        };
        set_if_changed(
            state.get_cooling_mode_label(),
            |v| state.set_cooling_mode_label(v),
            cooling_mode,
        );
    }

    fn render_window(&self, w: &AppWindow) {
        let state = w.global::<TelemetryState>();
        let view = self.history.window(self.window);
        let (y_min, y_max) = nice_y_bounds(view.y_min_c, view.y_max_c);

        let cpu = build_series_paths(&view.samples, y_min, y_max, |s| s.cpu_temp_c);
        let gpu = build_series_paths(&view.samples, y_min, y_max, |s| s.gpu_temp_c);

        set_if_changed(
            state.get_cpu_path(),
            |v| state.set_cpu_path(v),
            cpu.line_path,
        );
        set_if_changed(
            state.get_cpu_area_path(),
            |v| state.set_cpu_area_path(v),
            cpu.area_path,
        );
        set_if_changed(
            state.get_gpu_path(),
            |v| state.set_gpu_path(v),
            gpu.line_path,
        );
        set_if_changed(
            state.get_gpu_area_path(),
            |v| state.set_gpu_area_path(v),
            gpu.area_path,
        );

        match cpu.last_point {
            Some((x, y)) => {
                state.set_cpu_has_point(true);
                state.set_cpu_last_x(x);
                state.set_cpu_last_y(y);
            }
            None => state.set_cpu_has_point(false),
        }
        match gpu.last_point {
            Some((x, y)) => {
                state.set_gpu_has_point(true);
                state.set_gpu_last_x(x);
                state.set_gpu_last_y(y);
            }
            None => state.set_gpu_has_point(false),
        }

        set_if_changed(
            state.get_cpu_peak_text(),
            |v| state.set_cpu_peak_text(v),
            format_peak(view.cpu_peak_c),
        );
        set_if_changed(
            state.get_gpu_peak_text(),
            |v| state.set_gpu_peak_text(v),
            format_peak(view.gpu_peak_c),
        );

        sync_ticks(&self.y_ticks, build_y_ticks(y_min, y_max));
        sync_ticks(&self.x_ticks, build_x_ticks(self.window));
    }
}

fn metric_row(label: &str, value: String, sub_value: String, state: i32) -> SensorMetricRow {
    SensorMetricRow {
        label: label.into(),
        value: value.into(),
        sub_value: sub_value.into(),
        state,
    }
}

fn opt_row(label: &str, value: Option<String>, sub_value: String) -> SensorMetricRow {
    match value {
        Some(v) => metric_row(label, v, sub_value, ROW_LIVE),
        None => metric_row(label, DASH.to_owned(), sub_value, ROW_MUTED),
    }
}

fn build_cpu_rows(
    s: &Snapshot,
    metrics: &CurrentMetrics,
) -> (
    Vec<SensorMetricRow>,
    Vec<SensorMetricRow>,
    Vec<SensorMetricRow>,
) {
    let cpu = s.cpu.as_ref();
    let hw = cpu.and_then(|c| c.hardware.as_ref());

    // On AMD Zen 4 (Dragon Range), SMN 0x59800 (Tctl) is the hottest die point
    // (CPU Hotspot), while CCD1/CCD2 (SMN 0x59B08/0x59B0C) are the core chiplets.
    let tctl_c = cpu.and_then(|c| c.temperature_c).filter(|v| v.is_finite());
    let ccd1_c = hw.and_then(|h| h.ccd1_temp_c).filter(|v| v.is_finite());
    let ccd2_c = hw.and_then(|h| h.ccd2_temp_c).filter(|v| v.is_finite());
    let ccd_max_c = match (ccd1_c, ccd2_c) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    let cpu_die_c = ccd_max_c.or(tctl_c);
    let cpu_hotspot_c = match (tctl_c, ccd_max_c) {
        (Some(t), Some(c)) => Some(t.max(c)),
        (Some(t), None) => Some(t),
        (None, Some(c)) => Some(c),
        (None, None) => None,
    };
    let cpu_hotspot_row = if let Some(hs) = cpu_hotspot_c {
        let delta_sub = cpu_die_c
            .map(|die| hs - die)
            .filter(|d| d.is_finite() && *d >= 0.1)
            .map(|d| format!("Δ +{} °C", crate::i18n::number(&format!("{d:.1}"))))
            .unwrap_or_default();
        let state = if hs >= 95.0 { ROW_WARNING } else { ROW_LIVE };
        metric_row(
            t("telemetry.row_ccd1"),
            format_temp_1dec(hs),
            delta_sub,
            state,
        )
    } else {
        opt_row(t("telemetry.row_ccd1"), None, String::new())
    };
    let ccd_pair = match (ccd1_c, ccd2_c) {
        (Some(a), Some(b)) => Some(format!(
            "{} / {} °C",
            crate::i18n::number(&format!("{a:.1}")),
            crate::i18n::number(&format!("{b:.1}"))
        )),
        (Some(a), None) => Some(format_temp_1dec(a)),
        (None, Some(b)) => Some(format_temp_1dec(b)),
        (None, None) => None,
    };

    let thermal = vec![
        opt_row(
            t("telemetry.row_pkg_tctl"),
            cpu_die_c.map(format_temp_1dec),
            String::new(),
        ),
        cpu_hotspot_row,
        opt_row(t("telemetry.row_ccd2"), ccd_pair, String::new()),
    ];

    let ppt_val = hw
        .and_then(|h| h.ppt_w)
        .or_else(|| cpu.and_then(|c| c.package_power_w));
    let ppt_limit_val = hw
        .and_then(|h| h.ppt_limit_w)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|lim| format!("{} W", lim.round() as i32));

    let core_soc = match (
        hw.and_then(|h| h.core_power_w),
        hw.and_then(|h| h.soc_power_w),
    ) {
        (Some(c), Some(soc)) if c.is_finite() && soc.is_finite() => Some(format!(
            "{} / {} W",
            crate::i18n::number(&format!("{c:.1}")),
            crate::i18n::number(&format!("{soc:.1}"))
        )),
        (Some(c), None) if c.is_finite() => Some(format_watts_1dec(c)),
        _ => None,
    };

    let avg_clock_sub = hw
        .and_then(|h| h.effective_clocks.as_ref())
        .and_then(|clocks| {
            let vals: Vec<f64> = clocks
                .processors
                .iter()
                .map(|p| p.effective_mhz)
                .filter(|v| v.is_finite() && *v > 0.0)
                .collect();
            (!vals.is_empty()).then(|| vals.iter().sum::<f64>() / vals.len() as f64)
        })
        .map(|avg_mhz| {
            format!(
                "{} {} GHz",
                t("telemetry.avg_prefix"),
                crate::i18n::number(&format!("{:.2}", avg_mhz / 1000.0))
            )
        })
        .unwrap_or_default();

    let soc_v_sub = hw
        .and_then(|h| h.soc_v)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| format!("SoC {}", format_volts(Some(v))))
        .unwrap_or_default();

    // 5 rows aligned 1:1 with GPU (Power, Power limit, Clock, Voltage, Core/SoC power).
    let power = vec![
        opt_row(
            t("telemetry.row_ppt"),
            ppt_val.filter(|v| v.is_finite()).map(format_watts_1dec),
            String::new(),
        ),
        opt_row(
            t("telemetry.row_core_soc_power"),
            ppt_limit_val,
            String::new(),
        ),
        opt_row(
            t("telemetry.row_eff_clock"),
            metrics.cpu_clock_ghz.map(|v| format_cpu_clock_ghz(Some(v))),
            avg_clock_sub,
        ),
        opt_row(
            t("telemetry.row_vcore"),
            hw.and_then(|h| h.vcore_v)
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| format_volts(Some(v))),
            soc_v_sub,
        ),
        opt_row(t("telemetry.row_vsoc"), core_soc, String::new()),
    ];

    let tdc_edc = match (hw.and_then(|h| h.tdc_a), hw.and_then(|h| h.edc_a)) {
        (Some(tdc), Some(edc)) if tdc.is_finite() && edc.is_finite() => {
            Some(format!("{} / {} A", tdc.round() as i32, edc.round() as i32))
        }
        (Some(tdc), None) if tdc.is_finite() => Some(format!("{} A", tdc.round() as i32)),
        (None, Some(edc)) if edc.is_finite() => Some(format!("{} A", edc.round() as i32)),
        _ => None,
    };
    let tdc_edc_sub = match (
        hw.and_then(|h| h.tdc_limit_a),
        hw.and_then(|h| h.edc_limit_a),
    ) {
        (Some(tl), Some(el)) if tl.is_finite() && el.is_finite() && tl > 0.0 && el > 0.0 => {
            format!("Limit {}/{} A", tl.round() as i32, el.round() as i32)
        }
        _ => String::new(),
    };

    // 3 rows aligned 1:1 with GPU Load & Status.
    let status_rows = vec![
        opt_row(
            t("telemetry.row_cpu_load"),
            metrics.cpu_util_pct.map(|v| format_util_pct(Some(v))),
            String::new(),
        ),
        opt_row(
            t("telemetry.row_thermal_limit"),
            hw.and_then(|h| h.thermal_limit_c)
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|v| format!("{} °C", v.round() as i32)),
            String::new(),
        ),
        opt_row(t("telemetry.row_tdc_edc"), tdc_edc, tdc_edc_sub),
    ];

    (thermal, power, status_rows)
}

fn build_gpu_rows(
    s: &Snapshot,
    metrics: &CurrentMetrics,
) -> (
    Vec<SensorMetricRow>,
    Vec<SensorMetricRow>,
    Vec<SensorMetricRow>,
) {
    let asleep = s.gpu_asleep;
    let g = (!asleep).then_some(s.gpu.as_ref()).flatten();

    let core_temp_c = g.and_then(|g| {
        g.temperature_exact_c
            .map(f64::from)
            .or_else(|| g.temperature_c.map(f64::from))
    });
    let core_temp = core_temp_c.map(format_temp_1dec);

    let hotspot_row = if asleep || g.is_none() {
        metric_row(
            t("telemetry.row_gpu_hotspot"),
            DASH.to_owned(),
            String::new(),
            ROW_MUTED,
        )
    } else if let Some(hs) = g.and_then(|g| g.hotspot_temp_c) {
        let hs_f64 = f64::from(hs);
        let delta_sub = core_temp_c
            .map(|core| hs_f64 - core)
            .filter(|delta| delta.is_finite() && *delta >= 0.1)
            .map(|delta| format!("Δ +{} °C", crate::i18n::number(&format!("{delta:.1}"))))
            .unwrap_or_default();
        let row_state = if hs >= 95.0 { ROW_WARNING } else { ROW_LIVE };
        metric_row(
            t("telemetry.row_gpu_hotspot"),
            format_temp_1dec(hs_f64),
            delta_sub,
            row_state,
        )
    } else {
        // Honest fallback when neither NVAPI nor PawnIO Blackwell BJT sensors are available.
        metric_row(
            t("telemetry.row_gpu_hotspot"),
            String::new(),
            String::new(),
            ROW_UNSUPPORTED,
        )
    };

    let mem_junc_row = if asleep || g.is_none() {
        metric_row(
            t("telemetry.row_gpu_mem_junc"),
            DASH.to_owned(),
            String::new(),
            ROW_MUTED,
        )
    } else if let Some(mt) = g.and_then(|g| g.memory_temp_c) {
        metric_row(
            t("telemetry.row_gpu_mem_junc"),
            format_temp_1dec(f64::from(mt)),
            String::new(),
            ROW_LIVE,
        )
    } else {
        metric_row(
            t("telemetry.row_gpu_mem_junc"),
            String::new(),
            String::new(),
            ROW_UNSUPPORTED,
        )
    };

    let thermal = vec![
        opt_row(t("telemetry.row_gpu_core"), core_temp, String::new()),
        hotspot_row,
        mem_junc_row,
    ];

    let tgp_val = g
        .and_then(|g| g.enforced_limit_w)
        .map(|w| format!("{} W", w.round() as i32));
    let tgp_sub = g
        .and_then(|g| g.maximum_limit_w.or(g.default_limit_w))
        .map_or_else(String::new, |max_w| {
            format!("Max {} W", max_w.round() as i32)
        });

    // 5 rows aligned 1:1 with CPU (Power, Power limit, Clock, Voltage, Memory clock).
    let power = vec![
        opt_row(
            t("telemetry.row_gpu_power"),
            g.and_then(|g| g.power_w)
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(format_watts_1dec),
            String::new(),
        ),
        opt_row(t("telemetry.row_gpu_tgp"), tgp_val, tgp_sub),
        opt_row(
            t("telemetry.row_gpu_core_clock"),
            g.and_then(|g| g.clock_mhz)
                .map(|m| format_gpu_clock_mhz(Some(m))),
            String::new(),
        ),
        opt_row(
            t("telemetry.row_gpu_voltage"),
            g.and_then(|g| g.voltage_mv)
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|mv| format!("{} mV", mv.round() as i32)),
            String::new(),
        ),
        opt_row(
            t("telemetry.row_gpu_mem_clock"),
            g.and_then(|g| g.memory_clock_mhz)
                .map(|m| format_gpu_clock_mhz(Some(m))),
            String::new(),
        ),
    ];

    let (load_val, load_sub) = if asleep {
        (None, String::new())
    } else {
        let gpu_load = metrics.gpu_util_pct.map(|u| format!("{u} %"));
        let mem_sub = g
            .and_then(|g| g.memory_utilization_percent)
            .map(|mem_u| format!("VRAM {mem_u} %"))
            .unwrap_or_default();
        (gpu_load, mem_sub)
    };

    let vram_val = if asleep {
        None
    } else {
        g.and_then(|g| {
            let text = format_vram_gb(g.vram_used_mb, g.vram_total_mb);
            (text != DASH).then_some(text)
        })
    };

    let (pstate_val, pstate_state) = if asleep {
        (t("telemetry.sleeping_short").to_owned(), ROW_MUTED)
    } else if let Some(g) = g {
        let ps = g
            .pstate
            .map_or_else(|| DASH.to_owned(), |p| format!("P{p}"));
        let (throttle_label, is_warn) = format_throttle(g.throttle_reasons);
        (
            format!("{ps} · {throttle_label}"),
            if is_warn { ROW_WARNING } else { ROW_LIVE },
        )
    } else {
        (DASH.to_owned(), ROW_MUTED)
    };

    let pcie_sub = g
        .and_then(|g| match (g.pcie_gen, g.pcie_width) {
            (Some(pcie_gen), Some(width)) if pcie_gen > 0 && width > 0 => {
                Some(format!("Gen{pcie_gen} ×{width}"))
            }
            _ => None,
        })
        .unwrap_or_default();

    // 3 rows aligned 1:1 with CPU Load & Status.
    let memory = vec![
        opt_row(t("telemetry.row_gpu_load"), load_val, load_sub),
        opt_row(t("telemetry.row_gpu_vram"), vram_val, String::new()),
        metric_row(
            t("telemetry.row_gpu_pstate"),
            pstate_val,
            pcie_sub,
            pstate_state,
        ),
    ];

    (thermal, power, memory)
}

fn format_throttle(reasons: Option<u64>) -> (&'static str, bool) {
    let Some(mask) = reasons else {
        return (t("telemetry.throttle_none"), false);
    };
    // Thermal slowdown bits: HW Slowdown (0x8), SW Thermal (0x20), HW Thermal (0x40), HW Power Brake (0x80)
    const THERMAL_OR_HW_MASK: u64 = 0x08 | 0x20 | 0x40 | 0x80;
    if mask & THERMAL_OR_HW_MASK != 0 {
        (t("telemetry.throttle_active"), true)
    } else {
        (t("telemetry.throttle_none"), false)
    }
}

fn set_if_changed(
    current: slint::SharedString,
    set: impl FnOnce(slint::SharedString),
    next: String,
) {
    if current.as_str() != next.as_str() {
        set(next.into());
    }
}

fn sync_ticks(model: &VecModel<TelemetryTick>, next: Vec<TelemetryTick>) {
    if model.row_count() == next.len() {
        for (idx, item) in next.into_iter().enumerate() {
            if model.row_data(idx).as_ref() != Some(&item) {
                model.set_row_data(idx, item);
            }
        }
    } else {
        model.set_vec(next);
    }
}

fn sync_rows(model: &VecModel<SensorMetricRow>, next: Vec<SensorMetricRow>) {
    if model.row_count() == next.len() {
        for (idx, item) in next.into_iter().enumerate() {
            if model.row_data(idx).as_ref() != Some(&item) {
                model.set_row_data(idx, item);
            }
        }
    } else {
        model.set_vec(next);
    }
}

pub(crate) fn format_temp_1dec(v: f64) -> String {
    if v.is_finite() {
        format!("{} °C", crate::i18n::number(&format!("{v:.1}")))
    } else {
        DASH.to_owned()
    }
}

pub(crate) fn format_watts_1dec(v: f64) -> String {
    if v.is_finite() && v >= 0.0 {
        format!("{} W", crate::i18n::number(&format!("{v:.1}")))
    } else {
        DASH.to_owned()
    }
}

pub(crate) fn format_volts(value: Option<f64>) -> String {
    match value {
        Some(v) if v.is_finite() && v > 0.0 => {
            format!("{} V", crate::i18n::number(&format!("{v:.3}")))
        }
        _ => DASH.to_owned(),
    }
}

pub(crate) fn format_vram_gb(used_mb: Option<u32>, total_mb: Option<u32>) -> String {
    match (used_mb, total_mb) {
        (Some(u), Some(tot)) if tot > 0 => {
            let u_gb = f64::from(u) / 1024.0;
            let t_gb = f64::from(tot) / 1024.0;
            format!(
                "{} / {} GB",
                crate::i18n::number(&format!("{u_gb:.1}")),
                crate::i18n::number(&format!("{t_gb:.1}"))
            )
        }
        _ => DASH.to_owned(),
    }
}

pub(crate) fn format_rpm(rpm: Option<u32>) -> String {
    let unit = t("telemetry.unit_rpm");
    match rpm {
        Some(v) if v >= 1000 => format!("{} {:03} {unit}", v / 1000, v % 1000),
        Some(v) => format!("{v} {unit}"),
        None => DASH.to_owned(),
    }
}

pub(crate) fn format_watts(value: Option<f32>) -> String {
    match value {
        Some(v) if v.is_finite() && v >= 0.0 => format!("{} W", v.round() as i32),
        _ => DASH.to_owned(),
    }
}

/// CPU clock formatted in GHz with EXACTLY 2 decimal places (localized decimal separator).
pub(crate) fn format_cpu_clock_ghz(value: Option<f32>) -> String {
    match value {
        Some(v) if v.is_finite() && v >= 0.0 => {
            format!("{} GHz", crate::i18n::number(&format!("{v:.2}")))
        }
        _ => DASH.to_owned(),
    }
}

/// GPU clock formatted in whole MHz with readable thousands grouping (e.g. `2 115 MHz`).
pub(crate) fn format_gpu_clock_mhz(value: Option<u32>) -> String {
    match value {
        Some(v) if v >= 1000 => format!("{} {:03} MHz", v / 1000, v % 1000),
        Some(v) => format!("{v} MHz"),
        None => DASH.to_owned(),
    }
}

pub(crate) fn format_util_pct(value: Option<f32>) -> String {
    match value {
        Some(v) if v.is_finite() => format!("{} %", v.round().clamp(0.0, 100.0) as i32),
        _ => DASH.to_owned(),
    }
}

pub(crate) fn format_hero_temp(value: Option<f32>) -> (String, bool) {
    match value {
        Some(v) if v.is_finite() => (format!("{}", v.round() as i32), true),
        _ => (DASH.to_owned(), false),
    }
}

pub(crate) fn format_peak(value: Option<f32>) -> String {
    match value {
        Some(v) if v.is_finite() => format!("{} {} °C", t("telemetry.peak"), v.round() as i32),
        _ => format!("{} {DASH}", t("telemetry.peak")),
    }
}

/// Rounds bounds cleanly to 10 °C grid steps with at least a 40 °C span.
pub(crate) fn nice_y_bounds(raw_min: f32, raw_max: f32) -> (f32, f32) {
    if !raw_min.is_finite() || !raw_max.is_finite() || raw_max <= raw_min {
        return (50.0, 90.0);
    }
    let mut lo = ((raw_min / 10.0).floor() * 10.0).clamp(10.0, 80.0);
    let mut hi = ((raw_max / 10.0).ceil() * 10.0).clamp(lo + 20.0, 110.0);
    while hi - lo < 40.0 {
        if hi < 100.0 {
            hi += 10.0;
        } else if lo > 20.0 {
            lo -= 10.0;
        } else {
            break;
        }
    }
    (lo, hi)
}

pub(crate) fn build_y_ticks(y_min: f32, y_max: f32) -> Vec<TelemetryTick> {
    let span = (y_max - y_min).max(10.0);
    let step = if span > 60.0 { 20.0 } else { 10.0 };
    let mut ticks = Vec::new();
    let mut v = y_min;
    while v <= y_max + 0.01 {
        let pos = ((v - y_min) / span).clamp(0.0, 1.0);
        ticks.push(TelemetryTick {
            position: pos,
            label: format!("{}°", v.round() as i32).into(),
        });
        v += step;
    }
    ticks
}

pub(crate) fn build_x_ticks(window: HistoryWindow) -> Vec<TelemetryTick> {
    let labels = window.x_axis_ticks();
    let count = labels.len().max(2);
    labels
        .iter()
        .enumerate()
        .map(|(i, label)| TelemetryTick {
            position: i as f32 / (count - 1) as f32,
            label: (*label).into(),
        })
        .collect()
}

pub(crate) struct SeriesPath {
    pub(crate) line_path: String,
    pub(crate) area_path: String,
    /// `(x_norm, y_norm)` of the latest valid point in `0..1` (`y_norm`: 0=bottom, 1=top).
    pub(crate) last_point: Option<(f32, f32)>,
}

/// Decimates a contiguous point segment to at most `max_pts` vertices while
/// preserving first, last, and local min/max extrema per bucket so spikes never disappear.
fn decimate_segment(pts: Vec<(f32, f32)>, max_pts: usize) -> Vec<(f32, f32)> {
    let n = pts.len();
    if n <= max_pts || max_pts < 4 {
        return pts;
    }
    let interior = n - 2;
    let buckets = ((max_pts - 2) / 2).max(1);
    let mut out = Vec::with_capacity(max_pts);
    out.push(pts[0]);
    for b in 0..buckets {
        let start = 1 + (b * interior) / buckets;
        let end = 1 + ((b + 1) * interior) / buckets;
        if start >= end {
            continue;
        }
        let mut min_idx = start;
        let mut max_idx = start;
        for (idx, pt) in pts.iter().enumerate().take(end).skip(start) {
            if pt.1 < pts[min_idx].1 {
                min_idx = idx;
            }
            if pt.1 > pts[max_idx].1 {
                max_idx = idx;
            }
        }
        if min_idx == max_idx {
            out.push(pts[min_idx]);
        } else if min_idx < max_idx {
            out.push(pts[min_idx]);
            out.push(pts[max_idx]);
        } else {
            out.push(pts[max_idx]);
            out.push(pts[min_idx]);
        }
    }
    out.push(pts[n - 1]);
    out
}

/// Builds smooth monotone cubic Bézier (`C`) SVG commands (zero overshoot) for a
/// temperature series, cleanly splitting segments across missing (`None`) gaps
/// and large time discontinuities (e.g. tray pause), and decimating to `<= 240` points.
pub(crate) fn build_series_paths(
    samples: &[HistorySample],
    y_min: f32,
    y_max: f32,
    extract: impl Fn(&HistorySample) -> Option<f32>,
) -> SeriesPath {
    let span = (y_max - y_min).max(1.0);
    let mut segments: Vec<Vec<(f32, f32)>> = Vec::new();
    let mut current: Vec<(f32, f32)> = Vec::new();
    let mut last_point = None;
    let mut prev_age_s: Option<f64> = None;

    for sample in samples {
        if let Some(temp) = extract(sample).filter(|v| v.is_finite()) {
            // Split segment on large pause gap (> 15 s) so tray resume never draws a fake diagonal.
            if let Some(prev_age) = prev_age_s
                && (prev_age - sample.age_s) > 15.0
                && !current.is_empty()
            {
                segments.push(std::mem::take(&mut current));
            }
            let xn = sample.x_norm.clamp(0.0, 1.0);
            let yn = ((temp - y_min) / span).clamp(0.0, 1.0);
            current.push((xn * 1000.0, (1.0 - yn) * 1000.0));
            last_point = Some((xn, yn));
            prev_age_s = Some(sample.age_s);
        } else {
            if !current.is_empty() {
                segments.push(std::mem::take(&mut current));
            }
            prev_age_s = None;
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }

    let total_pts: usize = segments.iter().map(Vec::len).sum();
    let mut line_path = String::new();
    let mut area_path = String::new();

    for seg in segments {
        if seg.len() < 2 {
            continue;
        }
        let budget = if total_pts > MAX_SVG_POINTS {
            ((seg.len() * MAX_SVG_POINTS) / total_pts).max(4)
        } else {
            seg.len()
        };
        let seg = decimate_segment(seg, budget);
        let seg_cmd = monotone_cubic_segment(&seg);
        if !line_path.is_empty() {
            line_path.push(' ');
        }
        line_path.push_str(&seg_cmd);

        if !area_path.is_empty() {
            area_path.push(' ');
        }
        let first_x = seg[0].0;
        let last_x = seg[seg.len() - 1].0;
        let _ = write!(
            area_path,
            "{seg_cmd} L {last_x:.2} 1000.00 L {first_x:.2} 1000.00 Z"
        );
    }

    SeriesPath {
        line_path,
        area_path,
        last_point,
    }
}

/// Fritsch-Carlson monotone Hermite spline emitted as SVG cubic Bézier (`C`)
/// commands so curves stay smooth without ever overshooting measured temperatures.
fn monotone_cubic_segment(pts: &[(f32, f32)]) -> String {
    let n = pts.len();
    let mut out = String::with_capacity(n * 34);
    let _ = write!(out, "M {:.2} {:.2}", pts[0].0, pts[0].1);
    if n == 2 {
        let _ = write!(out, " L {:.2} {:.2}", pts[1].0, pts[1].1);
        return out;
    }

    let mut dx = vec![0.0_f32; n - 1];
    let mut slope = vec![0.0_f32; n - 1];
    for i in 0..n - 1 {
        let d = (pts[i + 1].0 - pts[i].0).max(0.001);
        dx[i] = d;
        slope[i] = (pts[i + 1].1 - pts[i].1) / d;
    }

    let mut tangents = vec![0.0_f32; n];
    tangents[0] = slope[0];
    tangents[n - 1] = slope[n - 2];
    for i in 1..n - 1 {
        if slope[i - 1] * slope[i] <= 0.0 {
            tangents[i] = 0.0;
        } else {
            tangents[i] = (slope[i - 1] + slope[i]) * 0.5;
        }
    }

    // Clamp tangents for strict monotonicity (Fritsch-Carlson condition).
    for i in 0..n - 1 {
        if slope[i].abs() < 1e-6 {
            tangents[i] = 0.0;
            tangents[i + 1] = 0.0;
        } else {
            let a = tangents[i] / slope[i];
            let b = tangents[i + 1] / slope[i];
            let sum_sq = a * a + b * b;
            if sum_sq > 9.0 {
                let scale = 3.0 / sum_sq.sqrt();
                tangents[i] = scale * a * slope[i];
                tangents[i + 1] = scale * b * slope[i];
            }
        }
    }

    for i in 0..n - 1 {
        let h = dx[i];
        let c1x = pts[i].0 + h / 3.0;
        let c1y = (pts[i].1 + tangents[i] * h / 3.0).clamp(0.0, 1000.0);
        let c2x = pts[i + 1].0 - h / 3.0;
        let c2y = (pts[i + 1].1 - tangents[i + 1] * h / 3.0).clamp(0.0, 1000.0);
        let _ = write!(
            out,
            " C {c1x:.2} {c1y:.2} {c2x:.2} {c2y:.2} {:.2} {:.2}",
            pts[i + 1].0,
            pts[i + 1].1
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_table_cells_per_user_spec() {
        assert_eq!(format_watts(Some(48.4)), "48 W");
        assert_eq!(format_watts(Some(86.6)), "87 W");
        assert_eq!(format_watts(None), "—");

        let cpu_clk = format_cpu_clock_ghz(Some(3.84));
        assert!(
            cpu_clk == "3,84 GHz" || cpu_clk == "3.84 GHz",
            "expected 2-decimal GHz, got {cpu_clk}"
        );
        let cpu_clk_whole = format_cpu_clock_ghz(Some(4.0));
        assert!(
            cpu_clk_whole == "4,00 GHz" || cpu_clk_whole == "4.00 GHz",
            "must keep exactly 2 decimals: {cpu_clk_whole}"
        );
        assert_eq!(format_cpu_clock_ghz(None), "—");

        assert_eq!(format_gpu_clock_mhz(Some(2115)), "2 115 MHz");
        assert_eq!(format_gpu_clock_mhz(Some(850)), "850 MHz");
        assert_eq!(format_gpu_clock_mhz(None), "—");

        assert_eq!(format_util_pct(Some(34.4)), "34 %");
        assert_eq!(format_util_pct(Some(78.0)), "78 %");
        assert_eq!(format_util_pct(None), "—");
    }

    #[test]
    fn x_axis_ticks_are_strictly_duration_never_wall_clock() {
        for window in [
            HistoryWindow::Sec60,
            HistoryWindow::Min5,
            HistoryWindow::Min15,
        ] {
            let ticks = build_x_ticks(window);
            assert_eq!(ticks.len(), 5);
            assert!((ticks[0].position - 0.0).abs() < 1e-5);
            assert!((ticks[4].position - 1.0).abs() < 1e-5);
            assert_eq!(ticks[4].label.as_str(), "0:00");
            for tick in &ticks {
                // Must be m:ss or -m:ss (1 colon only, never HH:MM:SS).
                assert_eq!(
                    tick.label.matches(':').count(),
                    1,
                    "bad tick: {}",
                    tick.label
                );
            }
        }
    }

    #[test]
    fn series_paths_split_across_gaps_and_decimate_large_windows() {
        let samples = vec![
            HistorySample {
                age_s: 60.0,
                x_norm: 0.0,
                cpu_temp_c: Some(60.0),
                gpu_temp_c: None,
            },
            HistorySample {
                age_s: 45.0,
                x_norm: 0.25,
                cpu_temp_c: Some(72.0),
                gpu_temp_c: None,
            },
            HistorySample {
                age_s: 30.0,
                x_norm: 0.5,
                cpu_temp_c: None,
                gpu_temp_c: None,
            },
            HistorySample {
                age_s: 15.0,
                x_norm: 0.75,
                cpu_temp_c: Some(70.0),
                gpu_temp_c: None,
            },
            HistorySample {
                age_s: 0.0,
                x_norm: 1.0,
                cpu_temp_c: Some(75.0),
                gpu_temp_c: None,
            },
        ];
        let path = build_series_paths(&samples, 50.0, 90.0, |s| s.cpu_temp_c);
        assert_eq!(path.line_path.matches('M').count(), 2);
        assert_eq!(path.area_path.matches('Z').count(), 2);
        let (lx, ly) = path.last_point.expect("last point");
        assert!((lx - 1.0).abs() < 1e-5);
        assert!((ly - 0.625).abs() < 1e-5);

        // 15 min @ 250 ms = 3600 points must decimate to <= MAX_SVG_POINTS curves.
        let dense: Vec<HistorySample> = (0..3600)
            .map(|i| {
                let x = i as f32 / 3599.0;
                HistorySample {
                    age_s: (3599 - i) as f64 * 0.25,
                    x_norm: x,
                    cpu_temp_c: Some(60.0 + (x * 20.0).sin() * 10.0),
                    gpu_temp_c: None,
                }
            })
            .collect();
        let decimated = build_series_paths(&dense, 40.0, 90.0, |s| s.cpu_temp_c);
        assert!(decimated.line_path.matches(" C ").count() <= MAX_SVG_POINTS);
    }

    #[test]
    fn gpu_hotspot_row_shows_delta_and_warns_above_95c() {
        let mut snap = Snapshot {
            gpu: Some(glph_core::GpuSample {
                name: "NVIDIA GeForce RTX 5070 Laptop GPU".into(),
                temperature_c: Some(64),
                temperature_exact_c: Some(64.2),
                hotspot_temp_c: Some(74.8),
                memory_temp_c: Some(68.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let metrics = CurrentMetrics::from_snapshot(&snap);
        let (thermal, _, _) = build_gpu_rows(&snap, &metrics);
        assert_eq!(thermal[1].state, ROW_LIVE);
        assert!(thermal[1].value.as_str().contains("74"));
        assert!(thermal[1].sub_value.as_str().starts_with("Δ +10"));

        snap.gpu.as_mut().unwrap().hotspot_temp_c = Some(98.5);
        let (hot_thermal, _, _) = build_gpu_rows(&snap, &metrics);
        assert_eq!(hot_thermal[1].state, ROW_WARNING);
        assert!(hot_thermal[1].sub_value.as_str().starts_with("Δ +34"));
    }

    #[test]
    fn cpu_and_gpu_sensor_matrices_are_symmetrical_and_show_cpu_hotspot() {
        let mut snap = Snapshot {
            cpu: Some(glph_core::CpuSample {
                temperature_c: Some(68.8),
                hardware: Some(glph_core::CpuHardwareSample {
                    ccd1_temp_c: Some(62.0),
                    ccd2_temp_c: Some(47.5),
                    ppt_w: Some(48.5),
                    ppt_limit_w: Some(80.0),
                    vcore_v: Some(1.185),
                    soc_v: Some(1.050),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            gpu: Some(glph_core::GpuSample {
                name: "NVIDIA GeForce RTX 5070 Laptop GPU".into(),
                temperature_c: Some(64),
                temperature_exact_c: Some(64.2),
                hotspot_temp_c: Some(74.8),
                memory_temp_c: Some(68.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        let metrics = CurrentMetrics::from_snapshot(&snap);
        let (cpu_th, cpu_pw, cpu_st) = build_cpu_rows(&snap, &metrics);
        let (gpu_th, gpu_pw, gpu_st) = build_gpu_rows(&snap, &metrics);

        // Every section has identical row counts across CPU & GPU for 1:1 horizontal alignment.
        assert_eq!((cpu_th.len(), cpu_pw.len(), cpu_st.len()), (3, 5, 3));
        assert_eq!((gpu_th.len(), gpu_pw.len(), gpu_st.len()), (3, 5, 3));

        // CPU Row 0 = CPU core/CCD max (62.0 °C), Row 1 = Hotspot (68.8 °C, Δ +6.8 °C).
        assert!(cpu_th[0].value.as_str().contains("62"));
        assert!(cpu_th[1].value.as_str().contains("68"));
        assert!(cpu_th[1].sub_value.as_str().starts_with("Δ +6"));
        assert_eq!(cpu_th[1].state, ROW_LIVE);

        // CPU Hotspot >= 95 °C triggers warning state.
        snap.cpu.as_mut().unwrap().temperature_c = Some(96.0);
        let (hot_cpu_th, _, _) = build_cpu_rows(&snap, &metrics);
        assert_eq!(hot_cpu_th[1].state, ROW_WARNING);
    }
}
