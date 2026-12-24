#![warn(clippy::pedantic)]
#![allow(clippy::missing_panics_doc, clippy::missing_errors_doc)]

mod connection;
#[macro_use]
mod macros;

pub use lact_schema as schema;
use lact_schema::{DeviceApiInfo, DisplaysInfo, Pong, ProcessList};

use amdgpu_sysfs::gpu_handle::power_profile_mode::PowerProfileModesTable;
use anyhow::Context;
use connection::{DaemonConnection, unix::UnixConnection};
use schema::{ClocksInfo, DeviceInfo, DeviceListEntry, DeviceStats, PowerStates, Request, Response, SystemInfo};
use serde::de::DeserializeOwned;
use std::{fmt, future::Future, os::unix::net::UnixStream, pin::Pin, rc::Rc};
use tokio::sync::Mutex;
use tracing::trace;

/// Client for the in-process (embedded) read-only backend.
///
/// The connection is a socketpair created at startup: there is no system
/// service, no socket file and no reconnection logic.
#[derive(Clone)]
pub struct DaemonClient {
    stream: Rc<Mutex<Box<dyn DaemonConnection>>>,
    pub embedded: bool,
}

impl DaemonClient {
    pub fn from_stream(stream: UnixStream, embedded: bool) -> anyhow::Result<Self> {
        let connection = UnixConnection::try_from(stream)?;
        Ok(Self {
            stream: Rc::new(Mutex::new(Box::new(connection))),
            embedded,
        })
    }

    fn make_request<'a, T: DeserializeOwned>(
        &'a self,
        request: Request<'a>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<T>> + 'a>> {
        Box::pin(async move {
            let mut stream = self.stream.lock().await;

            let request_payload = serde_json::to_string(&request)?;
            trace!("sending request {request_payload}");

            let response_payload = stream.request(&request_payload).await?;
            let response: Response<T> = serde_json::from_str(&response_payload)
                .context("Could not deserialize response from backend")?;
            match response {
                Response::Ok(data) => Ok(data),
                Response::Error(err) => Err(anyhow::Error::new(err)
                    .context("Got error from backend, end of client boundary")),
            }
        })
    }

    pub async fn ping(&self) -> anyhow::Result<Pong> {
        self.make_request(Request::Ping).await
    }

    pub async fn list_devices(&self) -> anyhow::Result<Vec<DeviceListEntry>> {
        self.make_request(Request::ListDevices).await
    }

    pub async fn get_device_info(
        &self,
        id: &str,
        include_api_info: Option<bool>,
    ) -> anyhow::Result<DeviceInfo> {
        self.make_request(Request::DeviceInfo {
            id,
            include_api_info,
        })
        .await
    }

    request_plain!(get_system_info, SystemInfo, SystemInfo);
    request_plain!(generate_debug_snapshot, GenerateSnapshot, String);
    request_with_id!(get_device_api_info, DeviceApiInfo, DeviceApiInfo);
    request_with_id!(get_device_stats, DeviceStats, DeviceStats);
    request_with_id!(get_device_clocks_info, DeviceClocksInfo, ClocksInfo);
    request_with_id!(
        get_device_power_profile_modes,
        DevicePowerProfileModes,
        PowerProfileModesTable
    );
    request_with_id!(get_power_states, GetPowerStates, PowerStates);
    request_with_id!(get_process_list, ProcessList, ProcessList);
    request_with_id!(get_displays_info, DisplaysInfo, DisplaysInfo);
}

impl fmt::Debug for DaemonClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DaemonClient")
            .field("embedded", &self.embedded)
            .finish_non_exhaustive()
    }
}
