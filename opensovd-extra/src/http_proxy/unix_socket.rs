// SPDX-FileCopyrightText: Copyright (c) 2026 Contributors to the Eclipse Foundation
// SPDX-License-Identifier: Apache-2.0

//! The connector of an upstream reached over a Unix domain socket.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use http::Uri;
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;

/// Connects every request to one socket, whatever its authority.
#[derive(Clone)]
pub struct Connector {
    socket: String,
    connect_timeout: Duration,
}

impl Connector {
    pub const fn new(socket: String, connect_timeout: Duration) -> Self {
        Self {
            socket,
            connect_timeout,
        }
    }

    async fn connect(&self) -> io::Result<UnixStream> {
        let path = match self.socket.strip_prefix('@') {
            Some(name) => format!("\0{name}"),
            None => self.socket.clone(),
        };
        tokio::time::timeout(self.connect_timeout, UnixStream::connect(path))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timed out"))?
    }
}

impl tower::Service<Uri> for Connector {
    type Response = TokioIo<UnixStream>;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send>>;

    fn poll_ready(&mut self, _: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _: Uri) -> Self::Future {
        let connector = self.clone();
        Box::pin(async move { connector.connect().await.map(TokioIo::new) })
    }
}
