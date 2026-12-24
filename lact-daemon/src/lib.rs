#![warn(clippy::pedantic)]
#![allow(clippy::missing_panics_doc)]

mod bindings;
mod server;
mod system;
#[cfg(test)]
mod tests;

use anyhow::Context;
use server::{handle_stream, handler::Handler};
use std::os::unix::net::UnixStream as StdUnixStream;
use tokio::net::UnixStream;
use tokio::runtime::LocalOptions;
use tokio::runtime;

/// Run the read-only probe engine on the given stream.
///
/// The daemon is embedded in the calling process (GUI or CLI) and communicates
/// over the provided `UnixStream` pair. It never opens a socket file, requires
/// root, or writes to the GPU or the system.
///
/// # Errors
/// Returns an error when the probe engine cannot initialize.
pub fn run_embedded(stream: StdUnixStream) -> anyhow::Result<()> {
    let rt = runtime::Builder::new_current_thread()
        .enable_all()
        .build_local(LocalOptions::default())
        .expect("Could not initialize tokio runtime");
    rt.block_on(async {
        let handler = Handler::new().await?;
        let stream = UnixStream::try_from(stream).context("Could not adopt stream")?;

        handle_stream(stream, handler).await
    })
}
