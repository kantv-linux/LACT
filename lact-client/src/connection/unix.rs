use super::{DaemonConnection, request};
use futures::future::BoxFuture;
use std::os::unix::net::UnixStream as StdUnixStream;
use tokio::io::BufReader;
use tokio::net::UnixStream;

pub struct UnixConnection {
    inner: BufReader<UnixStream>,
}

impl From<UnixStream> for UnixConnection {
    fn from(inner: UnixStream) -> Self {
        Self {
            inner: BufReader::new(inner),
        }
    }
}

impl TryFrom<StdUnixStream> for UnixConnection {
    type Error = anyhow::Error;

    fn try_from(value: StdUnixStream) -> Result<Self, Self::Error> {
        Ok(UnixStream::from_std(value)?.into())
    }
}

impl DaemonConnection for UnixConnection {
    fn request<'a>(&'a mut self, payload: &'a str) -> BoxFuture<'a, anyhow::Result<String>> {
        Box::pin(async { request(&mut self.inner, payload).await })
    }
}
