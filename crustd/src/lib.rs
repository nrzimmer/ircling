//! The daemon: stays connected to IRC, keeps the log and serves the clients.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::{mpsc, Arc};
use std::time::Duration;
use std::{fs, thread};

use crust_proto::files;
use tokio::net::TcpListener;
use tokio::runtime::Runtime;
use tokio::sync::{oneshot, Semaphore};

use crate::config::Config;
use crate::core::{Core, Input};
use crate::disk::Disk;
use crate::server::Shared;
use crate::store::Store;

pub mod config;
mod core;
mod disk;
pub mod report;
mod server;
mod store;

/// Variable with an address to listen on in place of the one in the configuration. Unlike that one, it can be open
/// to the network, as a container needs.
pub const LISTEN: &str = "CRUSTD_LISTEN";

pub struct Daemon {
    pub address: SocketAddr,
    pub token: String,
    runtime: Runtime,
    core: mpsc::Sender<Input>,
    core_thread: Option<thread::JoinHandle<()>>,
    /// Closed when the core ends
    ended: oneshot::Receiver<()>,
}

impl Daemon {
    /// Starts with the configuration in a file and the log and token in the folder `data`. The `listen` of the
    /// configuration can only be an address of this computer, but the one given here can be any.
    pub fn start(config_path: PathBuf, data: &Path, listen: Option<SocketAddr>) -> Result<Self, String> {
        let config = Config::load(&config_path)?.ok_or_else(|| format!("{} doesn't exist", config_path.display()))?;
        if listen.is_none() && !config.listen.ip().is_loopback() {
            return Err(format!(
                "Refusing to listen on {}: the token and the conversations would pass without encryption. Use 127.0.0.1 and a proxy with TLS. \
                 In a container, set {LISTEN}.",
                config.listen
            ));
        }
        let listen = listen.unwrap_or(config.listen);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("Failed to start: {e}"))?;

        // Before opening the log, so that a second daemon stops here
        let listener = runtime
            .block_on(TcpListener::bind(listen))
            .map_err(|e| format!("Failed to listen on {listen}: {e}"))?;
        let address = listener.local_addr().map_err(|e| e.to_string())?;

        let token = load_token(&files::token(data)).map_err(|e| format!("Failed to create the token: {e}"))?;
        let log_path = data.join("log.db");
        let store = files::create_private(&log_path)
            .map_err(|e| e.to_string())
            .and_then(|()| Store::open(&log_path, |host| config.network_of(host)).map_err(|e| e.to_string()))
            .map_err(|e| format!("Failed to open {}: {e}", log_path.display()))?;
        let core = Core::new(config_path, config.max_lines, store, Disk::new(data, config.disk_warning)).map_err(|e| format!("Failed to read the log: {e}"))?;

        let (sender, receiver) = mpsc::channel();
        let (alive, ended) = oneshot::channel();
        let core_thread = thread::spawn(move || {
            let _alive: oneshot::Sender<()> = alive;
            core.run(receiver);
        });

        let mut allowed_origins = config.allowed_origins;
        allowed_origins.extend(["127.0.0.1", "localhost"].map(|host| format!("http://{host}:{}", address.port())));
        let shared = Shared {
            token: token.clone(),
            allowed_origins,
            core: sender.clone(),
            sessions: AtomicU64::new(1),
            connected: AtomicUsize::new(0),
            strangers: Arc::new(Semaphore::new(server::MAX_STRANGERS)),
        };
        let router = server::router(Arc::new(shared));
        runtime.spawn(async move { axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await });

        Ok(Self {
            address,
            token,
            runtime,
            core: sender,
            core_thread: Some(core_thread),
            ended,
        })
    }

    /// Waits for a signal to stop. Fails if the daemon stops by itself.
    pub fn wait(&mut self) -> Result<(), String> {
        let ended = &mut self.ended;
        self.runtime.block_on(async {
            #[cfg(unix)]
            let mut terminate =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).map_err(|e| format!("Failed to wait for signals: {e}"))?;
            #[cfg(unix)]
            let terminate = terminate.recv();
            #[cfg(not(unix))]
            let terminate = std::future::pending::<()>();
            tokio::select! {
                _ = tokio::signal::ctrl_c() => Ok(()),
                _ = terminate => Ok(()),
                _ = ended => Err("The daemon stopped unexpectedly".to_string()),
            }
        })
    }

    /// Leaves IRC and closes everything.
    pub fn stop(mut self) {
        let _ = self.core.send(Input::Shutdown);
        if let Some(thread) = self.core_thread.take() {
            let _ = thread.join();
        }
        // Time for the clients to receive the last messages
        self.runtime.shutdown_timeout(Duration::from_millis(500));
    }
}

/// Reads the secret of the clients, creating it the first time.
fn load_token(path: &Path) -> std::io::Result<String> {
    if let Ok(token) = fs::read_to_string(path) {
        let token = token.trim();
        if !token.is_empty() {
            files::make_private(path)?;
            return Ok(token.to_string());
        }
    }
    let mut bytes = [0u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| std::io::Error::other("no random numbers"))?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    files::create_private(path)?;
    files::write_private(path, format!("{token}\n").as_bytes())?;
    Ok(token)
}
