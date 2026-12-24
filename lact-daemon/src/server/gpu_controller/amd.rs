mod drm;

use super::{CommonControllerInfo, GpuController};
use crate::server::gpu_controller::common::fdinfo::{self, DrmUtilMap};
use amdgpu_sysfs::{
    error::Error,
    gpu_handle::{
        GpuHandle, PowerLevelId, PowerLevelKind, PowerLevels,
        power_profile_mode::PowerProfileModesTable,
    },
    hw_mon::{HwMon, Temperature},
    sysfs::SysFS,
};
use futures::future::LocalBoxFuture;
use anyhow::{Context, anyhow};
#[cfg(feature = "mock")]
use drm::mock::MockDrmProvider;
use drm::{DrmProvider, amdgpu::AmdGpuDrmProvider};
use indexmap::IndexMap;
use lact_schema::{
    ActivePowerStates, AmdCacheInstance, AmdUmaCarveout, CacheInfo, CacheType, ClocksInfo,
    ClockspeedStats, DeviceApiInfo, DeviceFlag, DeviceInfo, DeviceStats, DeviceType, DrmInfo,
    FanStats, LinkInfo, NvidiaThermalInfo, PmfwInfo, PowerState, PowerStates, PowerStats,
    ProcessList, ProcessUtilizationType, TemperatureEntry, TemperatureKey, VoltageStats, VramStats,
};
#[cfg(feature = "display-info")]
use lact_schema::{DisplayConnector, DisplaysInfo};
use libdrm_amdgpu_sys::AMDGPU::{GpuMetrics, MetricsInfo, ThrottlerBit, ThrottlerType};
use libdrm_amdgpu_sys::{LibDrmAmdgpu, PCI};
use std::{
    cell::RefCell,
    cmp,
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};
use std::{collections::BTreeMap, fs};
use tracing::{debug, trace, warn};

/// RDNA3 - minimum family with PMFW
const AMDGPU_FAMILY_GC_11_0_0: u32 = 145;

const MAX_PSTATE_READ_ATTEMPTS: u32 = 5;
const HSA_CACHE_TYPE_DATA: u32 = 0x0000_0001;
const HSA_CACHE_TYPE_INSTRUCTION: u32 = 0x0000_0002;
const HSA_CACHE_TYPE_CPU: u32 = 0x0000_0004;
// const HSA_CACHE_TYPE_HSACU: u32 = 0x0000_0008;

const DRM_VRAM_KEYS: &[&str] = &["drm-memory-vram"];
const DRM_ENGINES: &[(&str, ProcessUtilizationType)] = &[
    ("gfx", ProcessUtilizationType::Graphics),
    ("compute", ProcessUtilizationType::Compute),
    ("dec", ProcessUtilizationType::Decode),
    ("enc", ProcessUtilizationType::Encode),
    ("enc_1", ProcessUtilizationType::Encode),
];

pub struct AmdGpuController {
    handle: GpuHandle,
    drm_handle: Option<Box<dyn DrmProvider>>,
    common: CommonControllerInfo,
    last_drm_util: RefCell<Option<DrmUtilMap>>,
    gpu_pcie_port_bus: Option<PCI::BUS_INFO>,
}

impl AmdGpuController {
    #[allow(unused_variables)]
    pub fn new_from_path(
        common: CommonControllerInfo,
        libdrm_amdgpu: Option<&'static LibDrmAmdgpu>,
    ) -> anyhow::Result<Self> {
        let handle = GpuHandle::new_from_path(common.sysfs_path.clone())
            .map_err(|error| anyhow!("failed to initialize gpu handle: {error}"))?;

        #[allow(unused_labels)]
        let drm_handle: Option<Box<dyn DrmProvider>> = 'drm: {
            #[cfg(feature = "mock")]
            if let Some(mock) = MockDrmProvider::new(&common.sysfs_path) {
                break 'drm Some(Box::new(mock) as Box<dyn DrmProvider>);
            }

            if let Some(libdrm_amdgpu) = libdrm_amdgpu
                && handle.get_driver() == "amdgpu"
                && !cfg!(test)
            {
                let handle = AmdGpuDrmProvider::new(&common, libdrm_amdgpu)
                    .context("Could not get AMD DRM handle")?;
                Some(Box::new(handle))
            } else {
                None
            }
        };

        #[cfg(not(test))]
        let gpu_pcie_port_bus = handle
            .get_pci_slot_name()
            .and_then(|name| name.parse::<PCI::BUS_INFO>().ok())
            .map(|bus_info| bus_info.get_gpu_pcie_port_bus());
        #[cfg(test)]
        let gpu_pcie_port_bus: Option<PCI::BUS_INFO> = None;

        Ok(Self {
            handle,
            drm_handle,
            common,
            last_drm_util: RefCell::new(None),
            gpu_pcie_port_bus,
        })
    }

    fn hw_mon_and_then<U>(&self, f: fn(&HwMon) -> Result<U, Error>) -> Option<U> {
        self.handle.hw_monitors.first().and_then(|mon| f(mon).ok())
    }

    fn get_power_states_kind(&self, kind: PowerLevelKind, attempt: u32) -> Vec<PowerState> {
        let levels = self
            .handle
            .get_clock_levels(kind)
            .inspect(|power_levels| trace!("{kind:?} power states: {power_levels:?}"))
            .inspect_err(|err| debug!("could not get {kind:?} power states: {err:#}"))
            .map(Self::normalize_power_level_indexes)
            .unwrap_or_default();

        if attempt < MAX_PSTATE_READ_ATTEMPTS
            && levels
                .levels
                .iter()
                .any(|level| level.value >= u64::from(u16::MAX))
        {
            debug!("GPU reported nonsensical {kind:?} power state values, retrying: {levels:?}");
            return self.get_power_states_kind(kind, attempt + 1);
        }

        levels
            .levels
            .into_iter()
            .map(|level| PowerState {
                enabled: true,
                min_value: None,
                value: level.value,
                id: Some(level.id),
            })
            .collect()
    }

    // workaround for https://gitlab.freedesktop.org/drm/amd/-/work_items/5295
    fn normalize_power_level_indexes<T>(mut power_levels: PowerLevels<T>) -> PowerLevels<T> {
        // first numeric is not 1
        if !matches!(
            power_levels.levels.iter().find_map(|level| match level.id {
                PowerLevelId::Index(index) => Some(index),
                PowerLevelId::Sleep => None,
            }),
            Some(1)
        ) {
            return power_levels;
        }

        for level in &mut power_levels.levels {
            level.id = Self::shift_power_level_index(level.id);
        }
        power_levels.active = power_levels.active.map(Self::shift_power_level_index);
        power_levels
    }

    fn shift_power_level_index(id: PowerLevelId) -> PowerLevelId {
        match id {
            PowerLevelId::Index(index) => PowerLevelId::Index(index.saturating_sub(1)),
            PowerLevelId::Sleep => PowerLevelId::Sleep,
        }
    }

    fn first_hw_mon(&self) -> anyhow::Result<&HwMon> {
        self.handle
            .hw_monitors
            .first()
            .context("GPU has no hardware monitor")
    }

    fn get_clockspeed(&self, metrics: Option<&GpuMetrics>) -> ClockspeedStats {
        let vram_clockspeed = self
            .drm_handle
            .as_ref()
            .and_then(|handle| handle.get_vram_clock().ok())
            .or_else(|| self.hw_mon_and_then(HwMon::get_vram_clockspeed));

        let mut sensors = IndexMap::new();

        let mut target_gpu_clockspeed = None;

        if let Some(metrics) = metrics {
            for (label, value) in [
                ("DCLK", metrics.get_current_dclk()),
                ("DCLK1", metrics.get_current_dclk1()),
                ("FCLK", metrics.get_current_fclk()),
                ("VCLK", metrics.get_current_vclk()),
                ("VCLK1", metrics.get_current_vclk()),
                ("UCLK", metrics.get_current_uclk()),
                ("SOCCLK", metrics.get_current_socclk()),
            ] {
                if let Some(value) = value
                    && value != 0
                    && value != u16::MAX
                {
                    sensors.insert(label.to_owned(), u64::from(value));
                }
            }

            target_gpu_clockspeed = metrics
                .get_current_gfxclk()
                .filter(|value| *value != u16::MAX)
                .map(u64::from);
        }

        ClockspeedStats {
            gpu_clockspeed: self.hw_mon_and_then(HwMon::get_gpu_clockspeed),
            target_gpu_clockspeed,
            vram_clockspeed,
            sensors,
        }
    }

    fn get_full_vbios_version(&self) -> Option<String> {
        if let Some(drm_handle) = &self.drm_handle
            && let Ok(vbios_info) = drm_handle.get_vbios_info()
        {
            return Some(format!("{} [{}]", vbios_info.ver, vbios_info.date));
        }

        self.handle.get_vbios_version().ok()
    }

    fn get_drm_info(&self) -> Option<DrmInfo> {
        let cache_info = self
            .kfd_node_path()
            .inspect(|path| debug!("found KFD node path at '{}'", path.display()))
            .and_then(|path| {
                #[cfg_attr(test, allow(unused_variables))]
                read_cache_info_from_kfd(&path)
                    .inspect_err(|err| {
                        #[cfg(not(test))]
                        warn!("could not read cache info from kfd sysfs: {err:#}");
                    })
                    .ok()
            });

        let uma_carveout = self
            .handle
            .get_uma_carveout_options()
            .and_then(|options| {
                let current = self.handle.get_current_uma_carveout()?;
                Ok(AmdUmaCarveout {
                    options: options.options,
                    current,
                })
            })
            .ok();

        trace!("Reading DRM info");
        let drm_handle = self.drm_handle.as_ref();

        match drm_handle {
            Some(drm_handle) => drm_handle.get_drm_info(&self.handle, cache_info, uma_carveout),
            None => Some(DrmInfo {
                cache_info,
                vram_clock_ratio: 1.0,
                amd_uma_carveout: uma_carveout,
                ..Default::default()
            }),
        }
    }

    fn get_link_info(&self) -> LinkInfo {
        let current_link = self
            .gpu_pcie_port_bus
            .and_then(|bus| bus.get_current_link_info());
        let max_pcie_link = self
            .gpu_pcie_port_bus
            .and_then(|bus| bus.get_max_link_info());
        let max_system_link = self
            .gpu_pcie_port_bus
            .and_then(|bus| bus.get_max_system_link());

        let max_link = if let (Some(max_pcie_link), Some(max_system_link)) =
            (max_pcie_link, max_system_link)
        {
            Some(PCI::LINK {
                r#gen: cmp::min(max_pcie_link.r#gen, max_system_link.r#gen),
                width: cmp::min(max_pcie_link.width, max_system_link.width),
            })
        } else {
            None
        };

        LinkInfo {
            current_width: current_link
                .map(|link| link.width.to_string())
                .or_else(|| self.handle.get_current_link_width().ok()),
            current_speed: current_link
                .map(|link| format!("Gen {}", link.r#gen))
                .or_else(|| self.handle.get_current_link_speed().ok()),
            max_width: max_link
                .map(|link| link.width.to_string())
                .or_else(|| self.handle.get_max_link_width().ok()),
            max_speed: max_link
                .map(|link| format!("Gen {}", link.r#gen))
                .or_else(|| self.handle.get_max_link_speed().ok()),
        }
    }

    fn active_pcie_link_speed(&self) -> Option<String> {
        let current_link = self
            .gpu_pcie_port_bus
            .and_then(|bus| bus.get_current_link_info());

        current_link
            .map(|link| format!("Gen {}", link.r#gen))
            .or_else(|| self.handle.get_current_link_speed().ok())
    }

    fn debugfs_path(&self) -> Option<PathBuf> {
        let slot_id = self.handle.get_pci_slot_name()?;
        let name_search_term = format!("dev={slot_id}");

        for entry in fs::read_dir("/sys/kernel/debug/dri").ok()?.flatten() {
            let debugfs_path = entry.path();
            let name_file_path = debugfs_path.join("name");

            if name_file_path.exists()
                && let Ok(contents) = fs::read_to_string(&name_file_path)
                && contents.contains(&name_search_term)
            {
                return Some(debugfs_path);
            }
        }

        None
    }

    fn vbios_path(&self) -> anyhow::Result<PathBuf> {
        let path = self
            .debugfs_path()
            .context("DebugFS not found")?
            .join("amdgpu_vbios");

        if path.exists() {
            Ok(path)
        } else {
            Err(anyhow!("VBIOS file does not exist in DebugFS"))
        }
    }

    #[cfg(not(test))]
    fn kfd_node_path(&self) -> Option<PathBuf> {
        self.common
            .get_drm_render()
            .ok()
            .and_then(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_owned)
            })
            .and_then(|name| name.strip_prefix("renderD").map(str::to_owned))
            .and_then(|render_minor| {
                let nodes_dir = fs::read_dir("/sys/class/kfd/kfd/topology/nodes").ok()?;
                nodes_dir.into_iter().flatten().find_map(|entry| {
                    fs::read_to_string(entry.path().join("properties"))
                        .ok()
                        .filter(|node_properties| {
                            node_properties
                                .lines()
                                .filter_map(|line| line.split_once(' '))
                                .any(|(key, value)| {
                                    key == "drm_render_minor" && value == render_minor
                                })
                        })
                        .map(|_| entry.path())
                })
            })
    }

    #[cfg(test)]
    fn kfd_node_path(&self) -> Option<PathBuf> {
        self.handle
            .get_path()
            .parent()
            .and_then(|path| path.parent())
            .map(|path| path.join("kfd/topology/nodes/1"))
    }
}

impl GpuController for AmdGpuController {
    fn controller_type(&self) -> &'static str {
        "amd"
    }

    fn controller_info(&self) -> &CommonControllerInfo {
        &self.common
    }

    fn device_type(&self) -> DeviceType {
        self.drm_handle
            .as_ref()
            .and_then(|drm| drm.get_device_type())
            .unwrap_or(DeviceType::Dedicated)
    }

    fn get_info(
        &self,
        unique_vendor: bool,
        include_api_info: bool,
    ) -> LocalBoxFuture<'_, DeviceInfo> {
        Box::pin(async move {
            let api_info = if include_api_info {
                self.get_api_info(unique_vendor).await
            } else {
                DeviceApiInfo::default()
            };

            let pci_info = Some(self.common.pci_info.clone());
            let driver = self.handle.get_driver().to_owned();
            let vbios_version = self.get_full_vbios_version();
            let link_info = self.get_link_info();
            let drm_info = self.get_drm_info();

            let mut flags = vec![];

            if self.vbios_path().is_ok() {
                flags.push(DeviceFlag::DumpableVBios);
            }

            if drm_info
                .as_ref()
                .and_then(|info| info.family_id)
                .is_some_and(|family| family >= AMDGPU_FAMILY_GC_11_0_0)
            {
                flags.push(DeviceFlag::HasPmfw);
            }

            // Custom fan control can only be used if:
            // - There is a fan with a readable speed
            // - The device does not use PMFW (older than RDNA3) OR has a readable PMFW fan curve (with overdrive on RDNA3+)
            if self
                .hw_mon_and_then(HwMon::get_fan_current)
                .or_else(|| self.hw_mon_and_then(HwMon::get_fan_pwm).map(u32::from))
                .or_else(|| {
                    let metrics = GpuMetrics::get_from_sysfs_path(self.handle.get_path()).ok();
                    metrics
                        .as_ref()
                        .and_then(MetricsInfo::get_current_fan_speed)
                        .map(u32::from)
                })
                .is_some()
                && (!flags.contains(&DeviceFlag::HasPmfw) || self.handle.get_fan_curve().is_ok())
            {
                flags.push(DeviceFlag::ConfigurableFanControl);
            }

            DeviceInfo {
                pci_info,
                api_info,
                driver,
                vbios_version,
                link_info,
                drm_info,
                vram_size: self.handle.get_total_vram().ok(),
                flags,
            }
        })
    }

    fn friendly_name(&self) -> Option<String> {
        self.drm_handle
            .as_ref()
            .and_then(|handle| handle.get_device_name())
            .or_else(|| self.common.pci_info.device_pci_info.model.clone())
    }

    #[allow(clippy::too_many_lines)]
    fn get_stats(&self) -> DeviceStats {
        let metrics = GpuMetrics::get_from_sysfs_path(self.handle.get_path()).ok();
        let metrics = metrics.as_ref();

        let pmfw_curve = self.handle.get_fan_curve().ok();
        let pmfw_curve_range = pmfw_curve
            .as_ref()
            .and_then(|curve| curve.allowed_ranges.as_ref())
            .map(|range| &range.speed_range);

        let pwm_max = pmfw_curve_range
            .map(|range| f32::from(*range.end()) / 100.0)
            .or_else(|| {
                self.hw_mon_and_then(HwMon::get_fan_max_pwm)
                    .map(|pwm| f32::from(pwm) / f32::from(u8::MAX))
            });
        let pwm_min = pmfw_curve_range
            .map(|range| f32::from(*range.start()) / 100.0)
            .or_else(|| {
                self.hw_mon_and_then(HwMon::get_fan_min_pwm)
                    .map(|pwm| f32::from(pwm) / f32::from(u8::MAX))
            });

        let mut temps: IndexMap<TemperatureKey, TemperatureEntry> = IndexMap::new();

        if let Ok(hwmon) = self.first_hw_mon() {
            temps = hwmon
                .get_temps()
                .into_iter()
                .map(|(name, value)| {
                    let entry = TemperatureEntry {
                        value,
                        primary: true,
                        display_only: false,
                    };
                    (TemperatureKey::from(name.as_str()), entry)
                })
                .collect();

            temps.sort_by(|a, _, b, _| a.cmp(b));
        }

        let mut power_sensors = HashMap::new();

        let mut throttle_info = None;

        if let Some(metrics) = metrics {
            let extra_temp_sensors = [
                ("soc", metrics.get_temperature_soc().map(|temp| temp / 100)),
                ("vrgfx", metrics.get_temperature_vrgfx()),
                ("vrmem", metrics.get_temperature_vrmem()),
                ("vrsoc", metrics.get_temperature_vrsoc()),
                (
                    "skin",
                    metrics.get_temperature_skin().map(|temp| temp / 100),
                ),
            ];

            for (label, value) in extra_temp_sensors {
                if let Some(value) = value
                    && value != 0
                    && value != u16::MAX
                {
                    temps.insert(
                        TemperatureKey::Other(label.to_owned()),
                        TemperatureEntry {
                            value: Temperature {
                                current: Some(f32::from(value)),
                                crit: None,
                                crit_hyst: None,
                            },
                            primary: false,
                            display_only: true,
                        },
                    );
                }
            }

            let extra_power_sensors = [
                ("apu", metrics.get_average_apu_power()),
                ("core", metrics.get_average_all_core_power()),
                ("gfx", metrics.get_average_gfx_power_u32()),
            ]
            .into_iter()
            .filter(|(_, value)| value.is_some_and(|value| value != 0 && value != u32::MAX))
            .chain(
                [
                    ("soc", metrics.get_average_soc_power()),
                    ("cpu", metrics.get_average_cpu_power()),
                ]
                .into_iter()
                .filter(|(_, value)| value.is_some_and(|value| value != 0 && value != u16::MAX))
                .map(|(label, value)| (label, value.map(u32::from))),
            );

            for (label, value) in extra_power_sensors {
                if let Some(value) = value {
                    power_sensors.insert(label.to_owned(), f64::from(value) / 1000.0);
                }
            }

            throttle_info = metrics.get_throttle_status_info().map(|throttle| {
                let mut grouped_bits: HashMap<ThrottlerType, HashSet<u8>> = HashMap::new();

                for bit in throttle.get_all_throttler() {
                    let throttle_type = ThrottlerType::from(bit);
                    grouped_bits
                        .entry(throttle_type)
                        .or_default()
                        .insert(bit as u8);
                }

                grouped_bits
                    .into_iter()
                    .map(|(throttle_type, bits)| {
                        let mut names: Vec<String> = bits
                            .into_iter()
                            .map(|bit| ThrottlerBit::from(bit).to_string())
                            .collect();
                        names.sort_unstable();
                        (throttle_type.to_string(), names)
                    })
                    .collect()
            });
        }

        let mut voltages = HashMap::new();

        for (label, value) in [
            (
                "northbridge",
                self.hw_mon_and_then(HwMon::get_northbridge_voltage),
            ),
            (
                "mem",
                metrics
                    .and_then(MetricsInfo::get_voltage_mem)
                    .map(u64::from),
            ),
            (
                "soc",
                metrics
                    .and_then(MetricsInfo::get_voltage_soc)
                    .map(u64::from),
            ),
        ] {
            if let Some(value) = value {
                voltages.insert(label.to_owned(), value);
            }
        }

        DeviceStats {
            fan: FanStats {
                control_enabled: false,
                control_mode: None,
                static_speed: None,
                curve: None,
                spindown_delay_ms: None,
                change_threshold: None,
                temperature_key: None,
                auto_threshold: None,
                speed_current: self.hw_mon_and_then(HwMon::get_fan_current).or_else(|| {
                    metrics
                        .and_then(MetricsInfo::get_current_fan_speed)
                        .map(u32::from)
                }),
                speed_max: self.hw_mon_and_then(HwMon::get_fan_max),
                speed_min: self.hw_mon_and_then(HwMon::get_fan_min),
                pwm_current: self
                    .hw_mon_and_then(HwMon::get_fan_pwm)
                    .or_else(|| {
                        metrics
                            .and_then(MetricsInfo::get_fan_pwm)
                            .and_then(|pwm| u8::try_from(pwm).ok())
                    })
                    .map(|pwm| f32::from(pwm) / f32::from(u8::MAX)),
                pwm_max,
                pwm_min,
                temperature_range: pmfw_curve
                    .as_ref()
                    .and_then(|curve| curve.allowed_ranges.as_ref())
                    .map(|range| {
                        (
                            *range.temperature_range.start(),
                            *range.temperature_range.end(),
                        )
                    }),
                pmfw_info: PmfwInfo {
                    acoustic_limit: self.handle.get_fan_acoustic_limit().ok(),
                    acoustic_target: self.handle.get_fan_acoustic_target().ok(),
                    target_temp: self.handle.get_fan_target_temperature().ok(),
                    minimum_pwm: self.handle.get_fan_minimum_pwm().ok(),
                    zero_rpm_enable: self.handle.get_fan_zero_rpm_enable().ok(),
                    zero_rpm_temperature: self.handle.get_fan_zero_rpm_stop_temperature().ok(),
                },
            },
            nvidia_thermal_info: NvidiaThermalInfo::default(),
            active_power_mizer_mode: None,
            supported_power_mizer_modes: None,
            clockspeed: self.get_clockspeed(metrics),
            voltage: VoltageStats {
                gpu: self.hw_mon_and_then(HwMon::get_gpu_voltage),
                sensors: voltages,
            },
            vram: VramStats {
                total: self.handle.get_total_vram().ok(),
                used: self.handle.get_used_vram().ok(),
                gtt_total_usable: self
                    .drm_handle
                    .as_ref()
                    .and_then(|handle| handle.get_gtt_size().ok()),
                gtt_used: self
                    .drm_handle
                    .as_ref()
                    .and_then(|handle| handle.get_gtt_used().ok()),
            },
            power: PowerStats {
                average: self.hw_mon_and_then(HwMon::get_power_average),
                current: self.hw_mon_and_then(HwMon::get_power_input),
                cap_current: self.hw_mon_and_then(HwMon::get_power_cap),
                cap_max: self.hw_mon_and_then(HwMon::get_power_cap_max),
                cap_min: self.hw_mon_and_then(HwMon::get_power_cap_min),
                cap_default: self.hw_mon_and_then(HwMon::get_power_cap_default),
                sensors: power_sensors,
            },
            temps,
            busy_percent: self.handle.get_busy_percent().ok(),
            performance_level: self.handle.get_power_force_performance_level().ok(),
            active_power_states: {
                let active_power_states = ActivePowerStates {
                    core: self
                        .handle
                        .get_core_clock_levels()
                        .inspect_err(|err| debug!("could not get active core power state: {err:#}"))
                        .ok()
                        .map(Self::normalize_power_level_indexes)
                        .and_then(|levels| levels.active),
                    memory: self
                        .handle
                        .get_memory_clock_levels()
                        .inspect_err(|err| {
                            debug!("could not get active memory power state: {err:#}");
                        })
                        .ok()
                        .map(Self::normalize_power_level_indexes)
                        .and_then(|levels| levels.active),
                    pcie: self
                        .handle
                        .get_pcie_clock_levels()
                        .inspect_err(|err| debug!("could not get active PCIe power state: {err:#}"))
                        .ok()
                        .map(Self::normalize_power_level_indexes)
                        .and_then(|levels| levels.active),
                };
                (active_power_states.core.is_some()
                    || active_power_states.memory.is_some()
                    || active_power_states.pcie.is_some())
                .then_some(active_power_states)
            },
            throttle_info,
            active_pcie_link_speed: self.active_pcie_link_speed(),
        }
    }

    fn get_clocks_info(&self) -> anyhow::Result<ClocksInfo> {
        let clocks_table = self
            .handle
            .get_clocks_table()
            .context("Clocks table not available")?;

        Ok(clocks_table.into())
    }

    fn get_power_states(&self) -> PowerStates {
        let core = self.get_power_states_kind(PowerLevelKind::CoreClock, 0);
        let vram = self.get_power_states_kind(PowerLevelKind::MemoryClock, 0);
        PowerStates { core, vram }
    }

    fn get_power_profile_modes(&self) -> anyhow::Result<PowerProfileModesTable> {
        Ok(self.handle.get_power_profile_modes()?)
    }

    fn process_list(&self) -> anyhow::Result<ProcessList> {
        let mut last_total_time_map = self.last_drm_util.borrow_mut();
        fdinfo::read_process_list(
            &self.common,
            DRM_VRAM_KEYS,
            DRM_ENGINES,
            &mut last_total_time_map,
        )
    }

    #[cfg(feature = "display-info")]
    fn populate_displays_info(&self, info: &mut DisplaysInfo) -> anyhow::Result<()> {
        let debugfs = self.debugfs_path().context("Could not get debugfs")?;

        for (connector, info) in &mut info.displays {
            if let DisplayConnector::DisplayPort {
                lanes,
                bandwidth,
                embedded: _,
            } = &mut info.connector_type
            {
                let link_settings_path = debugfs.join(connector).join("link_settings");

                let link_settings = fs::read_to_string(&link_settings_path)
                    .with_context(|| format!("Could not read {}", link_settings_path.display()));

                match link_settings.and_then(|contents| parse_dp_link_settings(&contents)) {
                    Ok(Some((lane_count, lane_bandwidth))) => {
                        *lanes = Some(lane_count);
                        *bandwidth = Some(lane_bandwidth);
                    }
                    Ok(None) => {
                        debug!("display {connector} has no DisplayPort link settings");
                    }
                    Err(err) => {
                        warn!("could not read link settings of {connector}: {err:#}");
                    }
                }
            }
        }

        Ok(())
    }
}

#[cfg(feature = "display-info")]
fn parse_dp_link_settings(contents: &str) -> anyhow::Result<Option<(u16, u32)>> {
    const UHBR_RATE_THRESHOLD: u32 = 1000;

    let mut parts = contents.split_ascii_whitespace().skip(1);

    let lanes = parts
        .next()
        .context("Missing lane count")?
        .parse::<u16>()
        .context("Invalid lane count")?;

    let rate = parts
        .next()
        .context("Missing bandwidth")?
        .strip_prefix("0x")
        .and_then(|value| u32::from_str_radix(value, 16).ok())
        .context("Invalid bandwidth value")?;

    if lanes == 0 || rate == 0 {
        return Ok(None);
    }

    // Ref: https://elixir.bootlin.com/linux/v7.0.10/source/drivers/gpu/drm/amd/display/dc/dc_dp_types.h#L41
    let bandwidth = if rate < UHBR_RATE_THRESHOLD {
        crate::server::display::dp1_rate_to_bandwidth(rate)
    } else {
        crate::server::display::dp2_rate_to_bandwidth(rate)
    };

    Ok(Some((lanes, bandwidth)))
}

fn read_cache_info_from_kfd(node_path: &Path) -> anyhow::Result<CacheInfo> {
    let mut caches: BTreeMap<AmdCacheInstance, u16> = BTreeMap::new();

    let caches_dir = fs::read_dir(node_path.join("caches"))?;
    for entry in caches_dir {
        let entry = entry?;

        let contents = fs::read_to_string(entry.path().join("properties"))
            .context("Could not read cache properties")?;
        let cache_info = contents
            .lines()
            .filter_map(|line| line.split_once(' '))
            .collect::<HashMap<_, _>>();

        if let (Some(cache_type), Some(level), Some(size), Some(sibling_map)) = (
            cache_info.get("type"),
            cache_info.get("level"),
            cache_info.get("size"),
            cache_info.get("sibling_map"),
        ) {
            let level: u8 = level.parse().context("Invalid cache size")?;
            let size: u32 = size.parse().context("Invalid cache size")?;
            let cache_type: u32 = cache_type.parse().context("Invalid cache size")?;
            #[allow(clippy::cast_possible_truncation)]
            let cu_count = sibling_map
                .split(',')
                .take_while(|item| *item == "1")
                .count() as u16;

            let types = [
                (HSA_CACHE_TYPE_DATA, CacheType::Data),
                (HSA_CACHE_TYPE_INSTRUCTION, CacheType::Instruction),
                (HSA_CACHE_TYPE_CPU, CacheType::Cpu),
            ]
            .into_iter()
            .filter(|(mask, _)| cache_type & mask > 0)
            .map(|(_, cache_type)| cache_type)
            .collect();

            let instance = AmdCacheInstance {
                level,
                types,
                size: size * 1024,
                cu_count,
            };
            *caches.entry(instance).or_default() += 1;
        }
    }
    let mut items = caches.into_iter().collect::<Vec<_>>();

    items.sort_by_key(|(instance, _)| {
        (
            instance.level,
            instance.cu_count,
            instance.size,
            instance.types.clone(),
        )
    });

    Ok(CacheInfo::Amd(items))
}

#[cfg(test)]
mod tests {
    use super::*;
    use amdgpu_sysfs::gpu_handle::PowerLevel;

    #[test]
    fn normalize_power_level_indexes_keeps_zero_based_indexes_after_sleep_state() {
        let levels = normalize_indexes(
            vec![
                PowerLevelId::Sleep,
                PowerLevelId::Index(0),
                PowerLevelId::Index(1),
                PowerLevelId::Index(2),
            ],
            Some(PowerLevelId::Index(1)),
        );

        assert_eq!(
            level_ids(&levels),
            [
                PowerLevelId::Sleep,
                PowerLevelId::Index(0),
                PowerLevelId::Index(1),
                PowerLevelId::Index(2)
            ]
        );
        assert_eq!(levels.active, Some(PowerLevelId::Index(1)));
    }

    #[test]
    fn normalize_power_level_indexes_keeps_zero_based_indexes_without_sleep_state() {
        let levels = normalize_indexes(
            vec![
                PowerLevelId::Index(0),
                PowerLevelId::Index(1),
                PowerLevelId::Index(2),
            ],
            Some(PowerLevelId::Index(2)),
        );

        assert_eq!(
            level_ids(&levels),
            [
                PowerLevelId::Index(0),
                PowerLevelId::Index(1),
                PowerLevelId::Index(2)
            ]
        );
        assert_eq!(levels.active, Some(PowerLevelId::Index(2)));
    }

    #[test]
    fn normalize_power_level_indexes_shifts_one_based_indexes_after_sleep_state() {
        let levels = normalize_indexes(
            vec![
                PowerLevelId::Sleep,
                PowerLevelId::Index(1),
                PowerLevelId::Index(2),
                PowerLevelId::Index(3),
            ],
            Some(PowerLevelId::Index(2)),
        );

        assert_eq!(
            level_ids(&levels),
            [
                PowerLevelId::Sleep,
                PowerLevelId::Index(0),
                PowerLevelId::Index(1),
                PowerLevelId::Index(2)
            ]
        );
        assert_eq!(levels.active, Some(PowerLevelId::Index(1)));
    }

    fn normalize_indexes(ids: Vec<PowerLevelId>, active: Option<PowerLevelId>) -> PowerLevels<u64> {
        AmdGpuController::normalize_power_level_indexes(PowerLevels {
            levels: ids
                .into_iter()
                .enumerate()
                .map(|(value, id)| PowerLevel {
                    id,
                    value: value as u64,
                })
                .collect(),
            active,
        })
    }

    fn level_ids<T>(levels: &PowerLevels<T>) -> Vec<PowerLevelId> {
        levels.levels.iter().map(|level| level.id).collect()
    }

    // Output of `cat /sys/kernel/debug/dri/<card>/DP-x/link_settings` on a
    // trained HBR3 link.
    const TRAINED_LINK: &str = "Current:  4  0x14  0  Verified:  4  0x14  16  Reported:  4  0x14  16  Preferred:  0  0x0  0\n";
    // A DP++ (TMDS) connection, e.g. an HDMI monitor behind a passive adapter.
    const UNTRAINED_LINK: &str =
        "Current:  0  0x0  0  Verified:  0  0x0  0  Reported:  0  0x0  0  Preferred:  0  0x0  0\n";

    #[test]
    fn parses_current_link_settings() {
        assert_eq!(
            parse_dp_link_settings(TRAINED_LINK).unwrap(),
            Some((4, 5400))
        );
    }

    #[test]
    fn parses_uhbr_link_settings() {
        let contents = "Current:  4  0x7d0  0  Verified:  4  0x7d0  0  Reported:  4  0x7d0  0  Preferred:  0  0x0  0\n";
        assert_eq!(parse_dp_link_settings(contents).unwrap(), Some((4, 20000)));
    }

    #[test]
    fn zero_link_settings_are_reported_as_unknown() {
        assert_eq!(parse_dp_link_settings(UNTRAINED_LINK).unwrap(), None);
    }

    #[test]
    fn rejects_invalid_link_settings() {
        assert!(parse_dp_link_settings("garbage").is_err());
    }
}
