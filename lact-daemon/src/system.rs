use anyhow::{Context, anyhow};
use lact_schema::{SystemInfo, VersionInfo};
use nix::sys::utsname::uname;
use os_release::OsRelease;
use std::{
    env, fs,
    io,
    process::Output,
    sync::LazyLock,
};
use tokio::process::Command;
use tracing::{debug, error};

const PP_OVERDRIVE_MASK: u64 = 0x4000;
pub const PP_FEATURE_MASK_PATH: &str = "/sys/module/amdgpu/parameters/ppfeaturemask";
pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");

pub static IS_FLATBOX: LazyLock<bool> =
    LazyLock::new(|| env::var("FLATBOX_ENV").as_deref() == Ok("1"));

pub async fn info() -> anyhow::Result<SystemInfo> {
    let kernel_version = uname().map_or_else(
        |err| {
            error!("could not fetch kernel version: {err}");
            "<Unknown>".to_owned()
        },
        |info| info.release().to_string_lossy().into_owned(),
    );

    let amdgpu_overdrive_enabled = read_current_mask().ok().map(|mask| (mask & PP_OVERDRIVE_MASK) > 0);

    let os_release = get_os_release().inspect_err(|err| error!("Could not detect distro: {err}"));

    Ok(SystemInfo {
        version: VersionInfo::current(),
        kernel_version,
        distro: os_release.map(|release| release.name).ok(),
        amdgpu_overdrive_enabled,
        // The overdrive configurator detection is only relevant for the (removed) overdrive
        // toggle. This tool is read-only, so the field is always reported as unknown.
        amdgpu_params_configurator: None,
    })
}

/// Read-only helper used by [`info`] to report whether the amdgpu overdrive feature bit is set.
fn read_current_mask() -> anyhow::Result<u64> {
    let ppfeaturemask = fs::read_to_string(PP_FEATURE_MASK_PATH)?;
    let ppfeaturemask = ppfeaturemask
        .trim()
        .strip_prefix("0x")
        .context("Invalid ppfeaturemask")?;

    u64::from_str_radix(ppfeaturemask, 16).context("Invalid ppfeaturemask")
}

pub fn get_os_release() -> io::Result<OsRelease> {
    let release = if *IS_FLATBOX {
        OsRelease::new_from("/run/host/root/etc/os-release")
    } else {
        OsRelease::new()
    };
    debug!("read os-release info: {release:?}");
    release
}

pub async fn run_command(exec: &str, args: &[&str]) -> anyhow::Result<Output> {
    debug!("running {exec} with args {args:?}");

    let mut command;
    if *IS_FLATBOX {
        let host_path = env::var("FLATBOX_HOST_PATH").context("FLATBOX_HOST_PATH not present")?;

        command = Command::new("nsenter");
        command
            .args([
                "--target",
                "1",
                "--all",
                "--",
                "env",
                &format!("PATH={host_path}"),
            ])
            .arg(exec)
            .args(args);
    } else {
        command = Command::new(exec);
        command.args(args);
    }

    let output = command.output().await.context("Could not run command")?;
    if output.status.success() {
        Ok(output)
    } else {
        let stdout = String::from_utf8(output.stdout).context("stdout is not valid UTF-8")?;
        let stderr = String::from_utf8(output.stderr).context("stderr is not valid UTF-8")?;
        Err(anyhow!("Command exited with error: {stdout}\n{stderr}"))
    }
}
