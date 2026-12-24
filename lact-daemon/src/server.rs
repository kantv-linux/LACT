#[cfg(feature = "display-info")]
mod display;
pub mod gpu_controller;
pub mod handler;
mod opencl;
mod vulkan;

use self::handler::Handler;
use crate::system;
use lact_schema::{Pong, Request, Response};
use serde::Serialize;
use std::fmt::Debug;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tracing::{instrument, trace};

#[instrument(level = "debug", skip(stream, handler))]
pub async fn handle_stream<T: AsyncRead + AsyncWrite + Unpin>(
    stream: T,
    handler: Handler,
) -> anyhow::Result<()> {
    let mut stream = BufReader::new(stream);

    let mut buf = String::new();
    while stream.read_line(&mut buf).await? != 0 {
        trace!("handling request: {}", buf.trim_end());

        let maybe_request = serde_json::from_str(&buf);
        let response = match maybe_request {
            Ok(request) => {
                match handle_request(request, &handler).await {
                    Ok(response) => response,
                    Err(error) => serde_json::to_vec(&Response::<()>::from(error))?,
                }
            }
            Err(error) => serde_json::to_vec(&Response::<()>::from(
                anyhow::Error::new(error).context("Failed to deserialize"),
            ))?,
        };

        stream.write_all(&response).await?;
        stream.write_all(b"\n").await?;

        buf.clear();
    }

    Ok(())
}

#[instrument(level = "debug", skip(handler))]
async fn handle_request<'a>(
    request: Request<'a>,
    handler: &'a Handler,
) -> anyhow::Result<Vec<u8>> {
    match request {
        Request::Ping => ok_response(ping()),
        Request::SystemInfo => ok_response(system::info().await?),
        Request::ListDevices => ok_response(handler.list_devices().await),
        Request::DeviceInfo {
            id,
            include_api_info,
        } => ok_response(handler.get_device_info(id, include_api_info).await?),
        Request::DeviceApiInfo { id } => ok_response(handler.get_device_api_info(id).await?),
        Request::DeviceStats { id } => ok_response(handler.get_gpu_stats(id).await?),
        Request::DeviceClocksInfo { id } => ok_response(handler.get_clocks_info(id).await?),
        Request::DisplaysInfo { id } => ok_response(handler.get_displays_info(id).await?),
        Request::DevicePowerProfileModes { id } => {
            ok_response(handler.get_power_profile_modes(id).await?)
        }
        Request::GetPowerStates { id } => ok_response(handler.get_power_states(id).await?),
        Request::ProcessList { id } => ok_response(handler.process_list(id).await?),
        Request::GenerateSnapshot => ok_response(handler.generate_snapshot().await?),
    }
}

fn ok_response<T: Serialize + Debug>(data: T) -> anyhow::Result<Vec<u8>> {
    trace!("responding with {data:?}");
    Ok(serde_json::to_vec(&Response::Ok(data))?)
}

fn ping() -> Pong {
    Pong
}
