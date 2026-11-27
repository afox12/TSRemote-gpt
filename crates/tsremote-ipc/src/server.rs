//! Accept loop for a named pipe.

use std::future::Future;
use std::time::Duration;

use tokio::net::windows::named_pipe::NamedPipeServer;
use tokio::sync::watch;
use tsremote_platform::pipe::{PeerIdentity, PipeAccess, PipeListener, client_identity};

/// A named pipe that is ready to accept clients.
pub struct PipeServer {
    listener: PipeListener,
    first: NamedPipeServer,
}

impl PipeServer {
    /// Creates the pipe. Fails when a pipe with this name already exists,
    /// for example because another instance of the service is running.
    pub fn bind(
        name: &str,
        access: &PipeAccess,
        max_instances: usize,
    ) -> tsremote_platform::Result<Self> {
        let mut listener = PipeListener::new(name, access, max_instances)?;
        let first = listener.create()?;
        Ok(Self { listener, first })
    }

    pub fn name(&self) -> &str {
        self.listener.name()
    }

    /// Serves clients until `shutdown` turns true.
    ///
    /// For every client the identity is read from its access token *before*
    /// the handler runs; a client that cannot be identified is dropped.
    pub async fn run<F, Fut>(self, mut shutdown: watch::Receiver<bool>, handler: F)
    where
        F: Fn(NamedPipeServer, PeerIdentity) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let Self {
            mut listener,
            first,
        } = self;
        let name = listener.name().to_owned();
        let mut server = first;
        loop {
            if *shutdown.borrow() {
                return;
            }
            tokio::select! {
                connected = server.connect() => {
                    // Create the next instance first so that clients never
                    // find the pipe missing while this one is handed over.
                    let next = listener.create();
                    match connected {
                        Err(e) => {
                            tracing::warn!(pipe = %name, error = %e, "pipe client failed to connect");
                        }
                        Ok(()) => match client_identity(&server) {
                            Ok(peer) => {
                                tokio::spawn(handler(server, peer));
                            }
                            Err(e) => {
                                tracing::warn!(pipe = %name, error = %e, "cannot identify pipe client; dropping it");
                            }
                        },
                    }
                    server = match next {
                        Ok(next) => next,
                        Err(e) => {
                            // Every instance is in use: wait for one to free up.
                            tracing::warn!(pipe = %name, error = %e, "cannot create a pipe instance");
                            loop {
                                tokio::select! {
                                    () = tokio::time::sleep(Duration::from_millis(200)) => {}
                                    _ = shutdown.changed() => {}
                                }
                                if *shutdown.borrow() {
                                    return;
                                }
                                if let Ok(next) = listener.create() {
                                    break next;
                                }
                            }
                        }
                    };
                }
                changed = shutdown.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
        }
    }
}
