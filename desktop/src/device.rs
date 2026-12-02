//! The phone connection. Talks over USB through Apple's usbmux service and
//! idevice's user-space network stack, so there is no admin prompt and no
//! tunnel service to install (the Python app needed both).
//!
//! iOS only keeps a simulated location while the developer connection that
//! set it stays open, so a worker task owns the connection and the rest of
//! the app sends it commands.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use idevice::{
    IdeviceService, ReadWrite, RsdService,
    core_device_proxy::CoreDeviceProxy,
    dvt::{location_simulation::LocationSimulationClient, remote_server::RemoteServerClient},
    provider::UsbmuxdProvider,
    rsd::RsdHandshake,
    tcp::handle::AdapterHandle,
    usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection},
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::ddi;

/// Re-send the position this often; some iOS versions drift back otherwise.
const RESEND: Duration = Duration::from_secs(5);
const LABEL: &str = "Decoy";

pub type Progress = Arc<dyn Fn(&str) + Send + Sync>;
type Reply<T> = oneshot::Sender<Result<T, String>>;

enum Cmd {
    Connect(Reply<Value>),
    Set(f64, f64, Reply<()>),
    Clear(Reply<()>),
}

#[derive(Clone)]
pub struct Device {
    tx: mpsc::Sender<Cmd>,
    status: Arc<Mutex<Value>>,
}

fn disconnected() -> Value {
    json!({"state": "disconnected", "detail": "", "info": {}})
}

impl Device {
    pub fn start(progress: Progress) -> Self {
        let (tx, rx) = mpsc::channel(32);
        let status = Arc::new(Mutex::new(disconnected()));
        // its own thread + single-threaded runtime: the phone connection's
        // futures aren't Send (and don't need to be), and it keeps device I/O
        // off the UI's runtime
        let st = status.clone();
        std::thread::Builder::new()
            .name("decoy-device".into())
            .spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("device runtime")
                    .block_on(worker(rx, st, progress))
            })
            .expect("device thread");
        Device { tx, status }
    }

    pub fn status(&self) -> Value {
        self.status.lock().unwrap().clone()
    }

    async fn ask<T>(&self, make: impl FnOnce(Reply<T>) -> Cmd) -> Result<T, String> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(make(tx)).await.map_err(|_| "device worker stopped".to_string())?;
        rx.await.map_err(|_| "device worker stopped".to_string())?
    }

    pub async fn connect(&self) -> Result<Value, String> {
        self.ask(Cmd::Connect).await
    }

    pub async fn set(&self, lat: f64, lon: f64) -> Result<(), String> {
        self.ask(|r| Cmd::Set(lat, lon, r)).await
    }

    pub async fn clear(&self) -> Result<(), String> {
        self.ask(Cmd::Clear).await
    }
}

// ---------- worker ----------

async fn worker(mut rx: mpsc::Receiver<Cmd>, status: Arc<Mutex<Value>>, progress: Progress) {
    // a command to redo after the connection broke, and whether it already was
    let mut pending: Option<(Cmd, bool)> = None;
    loop {
        let (cmd, retried) = match pending.take() {
            Some(p) => p,
            None => match rx.recv().await {
                Some(c) => (c, false),
                None => return,
            },
        };
        // nothing to restore when we aren't connected
        let cmd = match cmd {
            Cmd::Clear(r) => {
                let _ = r.send(Ok(()));
                continue;
            }
            other => other,
        };

        *status.lock().unwrap() = json!({"state": "connecting", "detail": "", "info": {}});
        match session(cmd, &mut rx, &status, &progress).await {
            Ok(()) => {}
            Err(SessionEnd::Retry(cmd, why)) if !retried => {
                // dropped mid-use (cable, lock, sleep): reconnect once and redo the command
                warn!("lost the phone ({why}), reconnecting");
                pending = Some((cmd, true));
            }
            Err(SessionEnd::Retry(cmd, why)) => {
                let why = format!("lost the phone ({why}) - replug it and tap the status chip");
                warn!("{why}");
                cmd.fail(&why);
            }
            Err(SessionEnd::Failed(cmd, why)) => {
                warn!("{why}");
                cmd.fail(&why);
            }
        }
        *status.lock().unwrap() = disconnected();
    }
}

enum SessionEnd {
    /// connection broke after it was up; try this command again on a new one
    Retry(Cmd, String),
    /// couldn't connect at all; give up on this command
    Failed(Cmd, String),
}

impl Cmd {
    fn fail(self, why: &str) {
        match self {
            Cmd::Connect(r) => drop(r.send(Err(why.into()))),
            Cmd::Set(_, _, r) | Cmd::Clear(r) => drop(r.send(Err(why.into()))),
        }
    }
}

struct Phone {
    provider: UsbmuxdProvider,
    info: Value,
}

async fn find_phone() -> Result<Phone, String> {
    let mut mux = UsbmuxdConnection::default().await.map_err(|_| {
        if cfg!(windows) {
            "can't reach Apple's USB service - install the Apple Devices app (or iTunes)".to_string()
        } else {
            "can't reach Apple's USB service".to_string()
        }
    })?;
    let devs = mux.get_devices().await.map_err(|e| e.to_string())?;
    let dev = devs
        .iter()
        .find(|d| d.connection_type == Connection::Usb)
        .ok_or("no iPhone found - plug it in with a cable and unlock it")?;
    let addr = UsbmuxdAddr::from_env_var().map_err(|e| e.to_string())?;
    let provider = dev.to_provider(addr, LABEL);
    let (name, ios) = crate::setup::device_summary(&provider)
        .await
        .map_err(|_| "unlock the iPhone and tap Trust on it, then try again".to_string())?;
    Ok(Phone { provider, info: json!({"name": name, "ios": ios, "udid": dev.udid}) })
}

async fn open_tunnel(provider: &UsbmuxdProvider) -> Result<(AdapterHandle, RsdHandshake), String> {
    let proxy = CoreDeviceProxy::connect(provider)
        .await
        .map_err(|e| format!("couldn't open the developer connection ({e}). Is Developer Mode on?"))?;
    let port = proxy.tunnel_info().server_rsd_port;
    let mut adapter = proxy.create_software_tunnel().map_err(|e| e.to_string())?.to_async_handle();
    let stream = adapter.connect(port).await.map_err(|e| e.to_string())?;
    let hs = RsdHandshake::new(stream).await.map_err(|e| e.to_string())?;
    Ok((adapter, hs))
}

async fn connect_phone(
    progress: &Progress,
) -> Result<(Phone, AdapterHandle, RemoteServerClient<Box<dyn ReadWrite + 'static>>), String> {
    let phone = find_phone().await?;
    let ios = phone.info["ios"].as_str().unwrap_or("").to_string();
    progress("Connecting to the iPhone");
    let (mut adapter, mut hs) = open_tunnel(&phone.provider).await?;
    if ddi::ensure(&phone.provider, &mut adapter, &mut hs, &ios, progress.as_ref()).await? {
        drop((adapter, hs));
        (adapter, hs) = open_tunnel(&phone.provider).await?;
    }
    let mut rs: RemoteServerClient<Box<dyn ReadWrite + 'static>> = RemoteServerClient::connect_rsd(&mut adapter, &mut hs)
        .await
        .map_err(|e| format!("couldn't reach developer services: {e}"))?;
    rs.read_message(0).await.map_err(|e| e.to_string())?;
    Ok((phone, adapter, rs))
}

async fn session(
    first: Cmd,
    rx: &mut mpsc::Receiver<Cmd>,
    status: &Arc<Mutex<Value>>,
    progress: &Progress,
) -> Result<(), SessionEnd> {
    // ---- connect (failures here end the command) ----
    let (phone, _adapter, mut rs) = match connect_phone(progress).await {
        Ok(v) => v,
        Err(e) => return Err(SessionEnd::Failed(first, e)),
    };
    let mut ls = match LocationSimulationClient::new(&mut rs).await {
        Ok(l) => l,
        Err(e) => return Err(SessionEnd::Failed(first, format!("couldn't start location simulation: {e}"))),
    };
    *status.lock().unwrap() = json!({"state": "connected", "detail": "", "info": phone.info});
    info!("connected to {} (iOS {})", phone.info["name"], phone.info["ios"]);

    // ---- serve commands until restored or broken ----
    let mut last: Option<(f64, f64)> = None;
    let mut cmd = Some(first);
    let mut tick = tokio::time::interval(RESEND);
    tick.reset();
    loop {
        let c = match cmd.take() {
            Some(c) => c,
            None => tokio::select! {
                c = rx.recv() => match c {
                    Some(c) => c,
                    None => { let _ = ls.clear().await; return Ok(()); }
                },
                _ = tick.tick() => {
                    if let Some((lat, lon)) = last {
                        if let Err(e) = ls.set(lat, lon).await {
                            warn!("keep-alive resend failed: {e}");
                            // reconnect quietly and put the decoy back
                            let (tx, _rx) = oneshot::channel();
                            return Err(SessionEnd::Retry(Cmd::Set(lat, lon, tx), e.to_string()));
                        }
                    }
                    continue;
                }
            },
        };
        match c {
            Cmd::Connect(r) => {
                let _ = r.send(Ok(phone.info.clone()));
            }
            Cmd::Set(lat, lon, r) => match ls.set(lat, lon).await {
                Ok(()) => {
                    last = Some((lat, lon));
                    tick.reset();
                    let _ = r.send(Ok(()));
                }
                Err(e) => return Err(SessionEnd::Retry(Cmd::Set(lat, lon, r), e.to_string())),
            },
            Cmd::Clear(r) => {
                let res = ls.clear().await.map_err(|e| format!("couldn't restore real GPS: {e}"));
                // the session ends here; say so before answering so callers see it
                *status.lock().unwrap() = disconnected();
                let _ = r.send(res);
                info!("restored real GPS");
                return Ok(());
            }
        }
    }
}
