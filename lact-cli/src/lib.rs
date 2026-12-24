mod subcommands;

use crate::subcommands::{info, list_gpus, snapshot, stats};
use anyhow::{Context, Result, bail};
use lact_client::DaemonClient;
use lact_schema::{
    args::cli::{CliArgs, CliCommand},
    clean_gpu_name,
};
use std::os::unix::net::UnixStream;

pub fn run(args: CliArgs) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async move {
        let client = create_embedded_connection()?;

        let ctx = CliContext {
            client,
            args: &args,
        };

        match &args.subcommand {
            CliCommand::List => list_gpus(ctx).await,
            CliCommand::Info => info(ctx).await,
            CliCommand::Stats => stats(ctx).await,
            CliCommand::Snapshot => snapshot(ctx).await,
        }
    })
}

fn create_embedded_connection() -> Result<DaemonClient> {
    let (server_stream, client_stream) = UnixStream::pair()?;
    client_stream.set_nonblocking(true)?;
    server_stream.set_nonblocking(true)?;

    std::thread::spawn(move || {
        if let Err(err) = lact_daemon::run_embedded(server_stream) {
            eprintln!("Builtin backend error: {err}");
        }
    });

    DaemonClient::from_stream(client_stream, true).context("Could not create client")
}

struct CliContext<'a> {
    args: &'a CliArgs,
    client: DaemonClient,
}

impl CliContext<'_> {
    async fn current_gpu_id(&self) -> anyhow::Result<String> {
        let entries = self
            .client
            .list_devices()
            .await
            .context("Could not list GPUs")?;
        if entries.is_empty() {
            bail!("No GPUs detected");
        }

        match self.args.gpu_id {
            Some(ref id) => {
                let id = if let Ok(index) = id.parse::<usize>() {
                    entries
                        .get(index)
                        .with_context(|| format!("Could not get GPU {id}"))?
                        .id
                        .clone()
                } else if entries.iter().any(|entry| entry.id == *id) {
                    id.clone()
                } else {
                    bail!("GPU with id {id} not found")
                };

                Ok(id)
            }
            None => {
                let first_entry = entries.first().unwrap();
                if entries.len() > 1 {
                    eprintln!(
                        "GPU id not specified, selecting {}",
                        first_entry
                            .name
                            .as_deref()
                            .map(clean_gpu_name)
                            .unwrap_or("<Unknown>")
                    );
                }
                Ok(first_entry.id.clone())
            }
        }
    }
}
