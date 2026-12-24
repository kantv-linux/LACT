use super::{
    gpu_controller::{DynGpuController, GpuController},
    system::{self},
};
#[cfg(feature = "display-info")]
use crate::server::display;
use crate::system::run_command;
use crate::{
    bindings::intel::IntelDrm,
    server::gpu_controller::{build_controller_info, init_controller},
    system::DAEMON_VERSION,
};
use amdgpu_sysfs::gpu_handle::power_profile_mode::PowerProfileModesTable;
use anyhow::{Context, anyhow};
use lact_schema::{
    ClocksInfo, DeviceApiInfo, DeviceInfo, DeviceListEntry, DeviceStats, DisplaysInfo, GpuPciInfo,
    PowerStates, ProcessList,
};
use libdrm_amdgpu_sys::LibDrmAmdgpu;
use libflate::gzip;
use nix::libc;
use pciid_parser::Database;
use serde::Serialize;
use serde_json::json;
use std::{
    collections::{BTreeMap, HashMap},
    env,
    fs::{self, File, Permissions},
    io::{BufWriter, Cursor, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::LazyLock,
    time::Duration,
};
use tokio::{process::Command, time::sleep};
use tracing::{debug, error, info, trace, warn};

const CONTROLLERS_LOAD_RETRY_ATTEMPTS: u8 = 5;
const CONTROLLERS_LOAD_RETRY_INTERVAL: u64 = 3;

const SNAPSHOT_GLOBAL_PATHS: &[&str] = &[
    "/sys/module/amdgpu/parameters",
    "/proc/version",
    "/proc/cmdline",
    "/sys/class/kfd/kfd",
    "/etc/os-release",
];
const SNAPSHOT_EXCLUDED_FILENAME_PREFIXES: &[&str] = &[
    "serial_number",
    "autosuspend_delay_ms",
    "new_device",
    "delete_device",
    "remove",
    "rescan",
    "reset",
    "rom",
    "resource",
    "i2c",
    "drm",
    "graphics",
    "pcie_bw",
    "msi_irqs",
    "mtd",
    "intel_pmt",
];

#[derive(Clone)]
pub struct Handler {
    gpu_controllers: std::rc::Rc<tokio::sync::RwLock<BTreeMap<String, DynGpuController>>>,
}

impl Handler {
    /// Load GPU controllers from the default sysfs path.
    ///
    /// # Errors
    /// Returns an error when the controllers cannot be enumerated.
    pub async fn new() -> anyhow::Result<Self> {
        let base_path = drm_base_path();
        let pci_db = read_pci_db();

        Self::with_base_path(&base_path, &pci_db).await
    }

    pub(crate) async fn with_base_path(
        base_path: &Path,
        pci_db: &Database,
    ) -> anyhow::Result<Self> {
        let mut controllers = BTreeMap::new();

        // Sometimes LACT starts too early in the boot process, before the sysfs is initialized.
        // For such scenarios there is a retry logic when no GPUs were found,
        // or if some of the PCI devices don't have a drm entry yet.
        for i in 1..=CONTROLLERS_LOAD_RETRY_ATTEMPTS {
            controllers = load_controllers(base_path, pci_db)?;

            let mut should_retry = false;

            if controllers.is_empty() {
                warn!("no GPUs were found");
                should_retry = true;
            }

            if should_retry {
                info!(
                    "retrying in {CONTROLLERS_LOAD_RETRY_INTERVAL}s (attempt {i}/{CONTROLLERS_LOAD_RETRY_ATTEMPTS})"
                );
                sleep(Duration::from_secs(CONTROLLERS_LOAD_RETRY_INTERVAL)).await;
            } else {
                break;
            }
        }
        info!("initialized {} GPUs", controllers.len());

        let handler = Self {
            gpu_controllers: std::rc::Rc::new(tokio::sync::RwLock::new(controllers)),
        };

        // Eagerly release memory
        // `load_controllers` allocates and deallocates the entire PCI ID database,
        // this tells the os to release it right away, lowering measured memory usage (the actual usage is low regardless as it was already deallocated)
        #[cfg(target_env = "gnu")]
        unsafe {
            libc::malloc_trim(0);
        }

        Ok(handler)
    }

    async fn controller_by_id(
        &self,
        id: &str,
    ) -> anyhow::Result<tokio::sync::RwLockReadGuard<'_, dyn GpuController>> {
        let guard = self.gpu_controllers.read().await;
        tokio::sync::RwLockReadGuard::try_map(guard, |controllers| {
            controllers.get(id).map(Box::as_ref)
        })
        .map_err(|_| anyhow!("Controller '{id}' not found"))
    }

    pub async fn list_devices(&self) -> Vec<DeviceListEntry> {
        let mut entries = Vec::new();

        let controllers = self.gpu_controllers.read().await;

        for (id, controller) in controllers.iter() {
            entries.push(DeviceListEntry {
                id: id.to_owned(),
                name: controller.friendly_name(),
                device_type: controller.device_type(),
            });
        }

        entries
    }

    pub async fn get_device_info(
        &self,
        id: &str,
        include_api_info: Option<bool>,
    ) -> anyhow::Result<DeviceInfo> {
        let controllers = self.gpu_controllers.read().await;
        let controller = controllers
            .get(id)
            .ok_or_else(|| anyhow!("Controller '{id}' not found"))?;

        let unique_vendor = controller_vendor_is_unique(controller, id, &controllers);
        let include_api_info = include_api_info.unwrap_or(true);

        Ok(controller.get_info(unique_vendor, include_api_info).await)
    }

    pub async fn get_device_api_info(&self, id: &str) -> anyhow::Result<DeviceApiInfo> {
        let controllers = self.gpu_controllers.read().await;
        let controller = controllers
            .get(id)
            .ok_or_else(|| anyhow!("Controller '{id}' not found"))?;

        let unique_vendor = controller_vendor_is_unique(controller, id, &controllers);

        Ok(controller.get_api_info(unique_vendor).await)
    }

    pub async fn get_gpu_stats(&self, id: &str) -> anyhow::Result<DeviceStats> {
        Ok(self.controller_by_id(id).await?.get_stats())
    }

    pub async fn get_clocks_info(&self, id: &str) -> anyhow::Result<ClocksInfo> {
        self.controller_by_id(id).await?.get_clocks_info()
    }

    #[cfg(feature = "display-info")]
    pub async fn get_displays_info(&self, id: &str) -> anyhow::Result<DisplaysInfo> {
        let controller = self.controller_by_id(id).await?;
        let common = controller.controller_info();

        let mut info = display::get_base_displays_info(&common.sysfs_path)?;
        if let Err(err) = controller.populate_displays_info(&mut info) {
            warn!("failed to populate displays info: {err:#}");
        }

        Ok(info)
    }

    #[cfg(not(feature = "display-info"))]
    #[expect(clippy::unused_async)]
    pub async fn get_displays_info(&self, _id: &str) -> anyhow::Result<DisplaysInfo> {
        Err(anyhow!("Daemon is compiled without display info support"))
    }

    pub async fn get_power_profile_modes(
        &self,
        id: &str,
    ) -> anyhow::Result<PowerProfileModesTable> {
        let modes_table = self.controller_by_id(id).await?.get_power_profile_modes()?;
        Ok(modes_table)
    }

    pub async fn get_power_states(&self, id: &str) -> anyhow::Result<PowerStates> {
        let states = self.controller_by_id(id).await?.get_power_states();
        Ok(states)
    }

    pub async fn process_list(&self, id: &str) -> anyhow::Result<ProcessList> {
        self.controller_by_id(id).await?.process_list()
    }

    pub async fn generate_snapshot(&self) -> anyhow::Result<String> {
        let datetime = jiff::ZonedDateTime::now().strftime("%Y%m%d-%H%M%S");
        let out_path = format!("/tmp/LACT-v{DAEMON_VERSION}-snapshot-{datetime}.tar.gz");

        let out_file = File::create_new(&out_path)
            .with_context(|| format!("Could not create output file at {out_path}"))?;
        let out_writer = gzip::Encoder::new(BufWriter::new(out_file))
            .context("Could not create GZIP encoder")?;

        let mut archive = tar::Builder::new(out_writer);

        for path in SNAPSHOT_GLOBAL_PATHS {
            let path = Path::new(path);
            add_path_recursively(&mut archive, path, Path::new("/"))?;
        }

        let controllers = self.gpu_controllers.read().await;
        for controller in controllers.values() {
            let controller_path = &controller.controller_info().sysfs_path;

            add_path_recursively(&mut archive, controller_path, controller_path)?;

            let card_path = controller_path.parent().unwrap();
            let card_files = fs::read_dir(card_path)
                .context("Could not read device dir")?
                .flatten();
            for card_entry in card_files {
                if let Ok(metadata) = card_entry.metadata()
                    && metadata.is_file()
                {
                    let full_path = controller_path.join(card_entry.path());
                    add_path_to_archive(&mut archive, &full_path)?;
                }
            }

            let gt_path = card_path.join("gt");
            if gt_path.exists() {
                add_path_recursively(&mut archive, &gt_path, card_path)?;
            }

            let gpu_od_path = controller_path.join("gpu_od");
            if gpu_od_path.exists() {
                add_path_recursively(&mut archive, &gpu_od_path, controller_path)?;
            }
        }

        let service_journal_output =
            run_command("journalctl", &["--no-hostname", "-u", "lactd", "-b"]).await;

        match service_journal_output {
            Ok(output) => {
                if !output.status.success() {
                    warn!("service log output has status code {}", output.status);
                }
                let mut header = tar::Header::new_gnu();
                header.set_size(output.stdout.len().try_into().unwrap());
                header.set_mode(0o644);
                header.set_cksum();

                archive
                    .append_data(&mut header, "lactd.log", Cursor::new(output.stdout))
                    .context("Could not write data to archive")?;
            }
            Err(err) => warn!("could not read service log: {err:#}"),
        }

        let system_info = system::info()
            .await
            .ok()
            .map(|info| serde_json::to_value(info).unwrap());

        let info = json!({
            "system_info": system_info,
            "devices": self.generate_snapshot_device_info().await,
        });
        let info_data = serde_json::to_vec_pretty(&info).unwrap();

        let mut info_header = tar::Header::new_gnu();
        info_header.set_size(info_data.len().try_into().unwrap());
        info_header.set_mode(0o644);
        info_header.set_cksum();

        archive.append_data(&mut info_header, "info.json", Cursor::new(info_data))?;

        if let Ok(clinfo_output) = Command::new("clinfo").arg("--json").output().await {
            let mut clinfo_header = tar::Header::new_gnu();
            clinfo_header.set_size(clinfo_output.stdout.len().try_into().unwrap());
            clinfo_header.set_mode(0o644);
            clinfo_header.set_cksum();

            archive.append_data(
                &mut clinfo_header,
                "clinfo.json",
                Cursor::new(clinfo_output.stdout),
            )?;
        }

        let mut writer = archive.into_inner().context("Could not finish archive")?;
        writer.flush().context("Could not flush output file")?;

        writer
            .finish()
            .into_result()
            .context("Could not finish GZIP archive")?
            .into_inner()?
            .set_permissions(Permissions::from_mode(0o600))
            .context("Could not set permissions on output file")?;

        Ok(out_path)
    }

    pub(crate) async fn generate_snapshot_device_info(
        &self,
    ) -> BTreeMap<String, SnapshotDeviceInfo> {
        let controllers = self.gpu_controllers.read().await;

        let mut map = BTreeMap::new();

        for (id, controller) in controllers.iter() {
            let unique_vendor = controller_vendor_is_unique(controller, id, &controllers);

            let data = SnapshotDeviceInfo {
                pci_info: controller.controller_info().pci_info.clone(),
                info: controller.get_info(unique_vendor, true).await,
                stats: controller.get_stats(),
                clocks_info: controller.get_clocks_info().ok(),
                power_profile_modes: controller.get_power_profile_modes().ok(),
                power_states: controller.get_power_states(),
            };

            map.insert(id.clone(), data);
        }

        map
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "mock", derive(serde::Deserialize))]
pub(crate) struct SnapshotDeviceInfo {
    pub pci_info: GpuPciInfo,
    pub info: DeviceInfo,
    pub stats: DeviceStats,
    #[serde(default)]
    pub clocks_info: Option<ClocksInfo>,
    pub power_profile_modes: Option<PowerProfileModesTable>,
    pub power_states: PowerStates,
}

#[cfg(all(test, not(miri)))]
pub(crate) fn read_pci_db() -> Database {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../tests/snapshots/pci.ids");
    Database::read_from_file(&path).unwrap()
}

#[cfg(all(test, miri))]
pub(crate) fn read_pci_db() -> Database {
    let bytes = include_bytes!("../../../tests/snapshots/pci.ids");
    Database::parse_db(std::io::Cursor::new(bytes)).unwrap()
}

#[cfg(not(test))]
pub(crate) fn read_pci_db() -> Database {
    let result = if let Some(db_path) = env::var("LACT_PCI_DB_PATH")
        .ok()
        .filter(|value| !value.is_empty())
    {
        Database::read_from_file(db_path)
    } else {
        Database::read()
    };
    result.unwrap_or_else(|err| {
        warn!("could not read PCI ID database: {err}, device information will be limited");
        Database {
            vendors: HashMap::new(),
            classes: HashMap::new(),
        }
    })
}

pub(crate) static AMD_DRM: LazyLock<Option<LibDrmAmdgpu>> = LazyLock::new(|| {
    // SAFETY: We use global LazyLock to make sure it's safe.
    #[allow(unused_unsafe)]
    // Loading of shared libaries is unsafe
    // https://github.com/Umio-Yasuno/libdrm-amdgpu-sys-rs/issues/12
    // https://docs.rs/libloading/0.8.8/libloading/struct.Library.html#method.new
    match unsafe { LibDrmAmdgpu::new() } {
        Ok(drm) => {
            info!("AMDGPU DRM initialized");
            Some(drm)
        }
        Err(err) => {
            error!("failed to initialize AMDGPU DRM: {err}, some functionality will be missing");
            None
        }
    }
});

pub(crate) static INTEL_DRM: LazyLock<Option<IntelDrm>> = LazyLock::new(|| {
    // SAFETY: We use global LazyLock to make sure it's safe.
    match unsafe { IntelDrm::new("libdrm_intel.so.1") } {
        Ok(drm) => {
            info!("Intel DRM initialized");
            Some(drm)
        }
        Err(err) => {
            error!("failed to initialize Intel DRM: {err}");
            None
        }
    }
});

fn load_controllers(
    base_path: &Path,
    pci_db: &Database,
) -> anyhow::Result<BTreeMap<String, DynGpuController>> {
    let mut controllers = BTreeMap::new();

    for entry in base_path
        .read_dir()
        .map_err(|error| anyhow!("Failed to read sysfs: {error}"))?
    {
        let entry = entry?;

        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow!("non-utf path"))?;
        if name.starts_with("card") && !name.contains('-') {
            trace!("trying gpu controller at {:?}", entry.path());
            let device_path = entry.path().join("device");

            let info = match build_controller_info(device_path.clone(), pci_db) {
                Ok(info) => info,
                Err(err) => {
                    error!(
                        "could not read GPU info at '{}': {err:#}",
                        device_path.display()
                    );
                    continue;
                }
            };
            let id = info.build_id();

            match init_controller(info) {
                Ok(controller) => {
                    let info = controller.controller_info();

                    info!(
                        "initialized {} controller for GPU {id} at '{}' ({})",
                        controller.controller_type(),
                        info.sysfs_path.display(),
                        info.pci_info
                            .device_pci_info
                            .model
                            .as_deref()
                            .unwrap_or("<Unknown>"),
                    );

                    controllers.insert(id, controller);
                }
                Err(err) => {
                    error!(
                        "could not initialize GPU controller at '{}': {err:#}",
                        device_path.display()
                    );
                }
            }
        }
    }

    Ok(controllers)
}

fn add_path_recursively(
    archive: &mut tar::Builder<impl Write>,
    entry_path: &Path,
    prefix: &Path,
) -> anyhow::Result<()> {
    if let Ok(entries) = fs::read_dir(entry_path) {
        for entry in entries.flatten() {
            if entry.file_name().to_str().is_some_and(|name| {
                SNAPSHOT_EXCLUDED_FILENAME_PREFIXES
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
            }) {
                debug!("skipping path '{}'", entry.path().display());
                continue;
            }

            match entry.metadata() {
                Ok(metadata) => {
                    // Skip symlinks
                    if metadata.is_symlink() {
                        continue;
                    }

                    let full_path = prefix.join(entry.path());
                    if metadata.is_file() {
                        add_path_to_archive(archive, &full_path)?;
                    } else if metadata.is_dir() {
                        add_path_recursively(archive, &full_path, prefix)?;
                    }
                }
                Err(err) => {
                    warn!(
                        "could not include file '{}' in snapshot: {err}",
                        entry.path().display()
                    );
                }
            }
        }
    } else if let Ok(metadata) = fs::metadata(entry_path)
        && metadata.is_file()
    {
        let full_path = prefix.join(entry_path);
        add_path_to_archive(archive, &full_path)?;
    }

    Ok(())
}

fn add_path_to_archive(
    archive: &mut tar::Builder<impl Write>,
    full_path: &Path,
) -> anyhow::Result<()> {
    let archive_path = full_path
        .strip_prefix("/")
        .context("Path should always start at root")?;

    if let Ok(metadata) = std::fs::metadata(full_path) {
        debug!("adding {full_path:?} to snapshot");
        match std::fs::read(full_path) {
            Ok(data) => {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len().try_into().unwrap());
                header.set_mode(metadata.mode());
                header.set_uid(metadata.uid().into());
                header.set_gid(metadata.gid().into());
                header.set_cksum();

                archive
                    .append_data(&mut header, archive_path, Cursor::new(data))
                    .context("Could not write data to archive")?;
            }
            Err(err) => {
                warn!("file {full_path:?} exists, but could not be added to snapshot: {err}");
            }
        }
    } else {
        trace!("{full_path:?} does not exist, not adding to snapshot");
    }
    Ok(())
}

fn drm_base_path() -> PathBuf {
    match env::var("_LACT_DRM_SYSFS_PATH") {
        Ok(custom_path) => PathBuf::from(custom_path),
        Err(_) => PathBuf::from("/sys/class/drm"),
    }
}

fn controller_vendor_is_unique(
    controller: &DynGpuController,
    id: &str,
    controllers: &BTreeMap<String, DynGpuController>,
) -> bool {
    let vendor_id = &controller
        .controller_info()
        .pci_info
        .device_pci_info
        .vendor_id;

    !controllers.iter().any(|(other_id, controller)| {
        other_id != id
            && controller
                .controller_info()
                .pci_info
                .device_pci_info
                .vendor_id
                == *vendor_id
    })
}
