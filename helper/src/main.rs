//! decoy-helper: sets up Decoy's iPhone app from the computer, over USB.
//!
//! Desktop Decoy (api.py) runs this as a child process. It speaks JSON lines:
//! every line on stdout is an event (`{"event": "...", ...}`), and when it
//! needs something from the user (password, 2FA code, which certificate to
//! revoke) it emits an `ask` event and reads one JSON line from stdin.
//!
//!   decoy-helper devices
//!   decoy-helper app-status <udid>
//!   decoy-helper install    <udid> <ipa> <apple-id>     (signs + installs, then pair + launch)
//!   decoy-helper pair       <udid> [bundle-id]          (RPPairing file -> app's Documents)
//!   decoy-helper launch     <udid> [bundle-id]
//!   decoy-helper saved-account
//!   decoy-helper forget     <apple-id>

use std::{path::PathBuf, sync::Arc};

use idevice::{
    IdeviceService, RemoteXpcClient, RsdService,
    afc::opcode::AfcFopenMode,
    core_device::AppServiceClient,
    core_device_proxy::CoreDeviceProxy,
    house_arrest::HouseArrestClient,
    installation_proxy::InstallationProxyClient,
    provider::{IdeviceProvider, UsbmuxdProvider},
    remote_pairing::{RemotePairingClient, RpPairingFile},
    rsd::RsdHandshake,
    usbmuxd::{Connection, UsbmuxdAddr, UsbmuxdConnection},
};
use isideload::{
    anisette::remote_v3::RemoteV3AnisetteProvider,
    auth::apple_account::{AppleAccount, TwoFactorCallbackParams, TwoFactorCallbackResponse},
    dev::{certificates::DevelopmentCertificate, developer_session::DeveloperSession},
    sideload::{SideloaderBuilder, TeamSelection, builder::MaxCertsBehavior},
    util::{
        callbacks::ExtensionsBehaviorCallbackBox, device::IdeviceInfo,
        keyring_storage::KeyringStorage, storage::SideloadingStorage,
    },
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

/// Bundle id the iPhone app is built with. Signing appends the team id
/// (com.slizsy.decoy.ABCDE12345), so installed copies are found by prefix.
const BUNDLE_PREFIX: &str = "com.slizsy.decoy";
/// Where the pairing file lands inside the app; the app imports it on launch.
const PAIRING_DROP: &str = "Documents/decoy-pairing.plist";
/// Windows Credential Manager / macOS Keychain service name.
const KEYRING_SERVICE: &str = "Decoy";
const LABEL: &str = "decoy-helper";

type Res<T> = Result<T, String>;

// ---------- output / input ----------

fn emit(v: Value) {
    use std::io::Write;
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn dbg(msg: &str) {
    emit(json!({"event": "log", "msg": msg}));
}

fn step(msg: &str) {
    emit(json!({"event": "step", "msg": msg}));
}

fn progress(pct: f32) {
    emit(json!({"event": "progress", "pct": pct.clamp(0.0, 1.0)}));
}

/// Lines from stdin, read on a plain thread so async code can await them.
#[derive(Clone)]
struct Input(Arc<Mutex<mpsc::UnboundedReceiver<String>>>);

impl Input {
    fn start() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut line = String::new();
            loop {
                line.clear();
                match stdin.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tx.send(line.trim().to_string()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Input(Arc::new(Mutex::new(rx)))
    }

    /// Emit an `ask` event and wait for the answer line (a JSON object).
    async fn ask(&self, what: &str, extra: Value) -> Res<Value> {
        let mut ev = json!({"event": "ask", "what": what});
        if let (Some(o), Some(e)) = (ev.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        emit(ev);
        let line = self
            .0
            .lock()
            .await
            .recv()
            .await
            .ok_or("cancelled".to_string())?;
        let v: Value = serde_json::from_str(&line).map_err(|e| format!("bad answer: {e}"))?;
        if v.get("cancel").and_then(Value::as_bool) == Some(true) {
            return Err("cancelled".into());
        }
        Ok(v)
    }
}

// ---------- device helpers ----------

async fn provider_for(udid: &str) -> Res<UsbmuxdProvider> {
    let mut mux = UsbmuxdConnection::default()
        .await
        .map_err(|e| format!("can't reach Apple's USB service ({e}). On Windows, install the Apple Devices app"))?;
    let dev = mux
        .get_device(udid)
        .await
        .map_err(|_| "that iPhone isn't connected any more - plug it back in and unlock it".to_string())?;
    let addr = UsbmuxdAddr::from_env_var().map_err(|e| e.to_string())?;
    Ok(dev.to_provider(addr, LABEL))
}

async fn list_devices() -> Res<Value> {
    let mut mux = UsbmuxdConnection::default()
        .await
        .map_err(|e| format!("can't reach Apple's USB service ({e}). On Windows, install the Apple Devices app"))?;
    let devs = mux.get_devices().await.map_err(|e| e.to_string())?;
    let addr = UsbmuxdAddr::from_env_var().map_err(|e| e.to_string())?;
    let mut out = vec![];
    for d in devs.into_iter().filter(|d| d.connection_type == Connection::Usb) {
        let p = d.to_provider(addr.clone(), LABEL);
        let (name, ios, trusted) = match device_summary(&p).await {
            Ok((n, v)) => (n, v, true),
            Err(_) => ("iPhone".to_string(), String::new(), false),
        };
        out.push(json!({"udid": d.udid, "name": name, "ios": ios, "trusted": trusted}));
    }
    Ok(json!(out))
}

async fn device_summary(p: &UsbmuxdProvider) -> Res<(String, String)> {
    use idevice::lockdown::LockdownClient;
    let mut lockdown = LockdownClient::connect(p).await.map_err(|e| e.to_string())?;
    let pairing = p.get_pairing_file().await.map_err(|e| e.to_string())?;
    lockdown.start_session(&pairing).await.map_err(|e| e.to_string())?;
    let get = async |lockdown: &mut LockdownClient, k: &str| -> String {
        lockdown
            .get_value(Some(k), None)
            .await
            .ok()
            .and_then(|v| v.as_string().map(str::to_string))
            .unwrap_or_default()
    };
    let name = get(&mut lockdown, "DeviceName").await;
    let ios = get(&mut lockdown, "ProductVersion").await;
    Ok((name, ios))
}

/// The installed Decoy app, if any: (bundle id, version).
async fn find_app(p: &UsbmuxdProvider) -> Res<Option<(String, String)>> {
    let mut ip = InstallationProxyClient::connect(p).await.map_err(|e| e.to_string())?;
    let apps = ip.get_apps(Some("User"), None).await.map_err(|e| e.to_string())?;
    let mut found: Vec<(String, String)> = apps
        .into_iter()
        .filter(|(id, _)| id == BUNDLE_PREFIX || id.starts_with(&format!("{BUNDLE_PREFIX}.")))
        .map(|(id, info)| {
            let ver = info
                .as_dictionary()
                .and_then(|d| d.get("CFBundleShortVersionString"))
                .and_then(|v| v.as_string())
                .unwrap_or("")
                .to_string();
            (id, ver)
        })
        .collect();
    found.sort();
    Ok(found.into_iter().next())
}

async fn app_bundle(p: &UsbmuxdProvider, given: Option<&str>) -> Res<String> {
    if let Some(b) = given {
        return Ok(b.to_string());
    }
    find_app(p)
        .await?
        .map(|(id, _)| id)
        .ok_or("Decoy isn't installed on this iPhone yet".into())
}

// ---------- pairing file ----------

/// Creates an RPPairing file over USB (the phone may ask to Trust this
/// computer) and drops it into the app's Documents, where the app imports it.
async fn pair(p: &UsbmuxdProvider, bundle: &str) -> Res<()> {
    step("Creating the pairing file (tap Trust on the iPhone if it asks)");
    let proxy = CoreDeviceProxy::connect(p)
        .await
        .map_err(|e| format!("couldn't open the developer tunnel: {e}. Is Developer Mode on?"))?;
    dbg("core device proxy up");
    let rsd_port = proxy.tunnel_info().server_rsd_port;
    let mut adapter = proxy
        .create_software_tunnel()
        .map_err(|e| e.to_string())?
        .to_async_handle();
    let rsd = adapter.connect(rsd_port).await.map_err(|e| e.to_string())?;
    dbg("rsd connected");
    let handshake = RsdHandshake::new(rsd).await.map_err(|e| e.to_string())?;
    dbg("rsd handshake done");
    let ts = handshake
        .services
        .get("com.apple.internal.dt.coredevice.untrusted.tunnelservice")
        .ok_or("this iPhone doesn't offer remote pairing (needs iOS 17.4 or newer)")?;
    let stream = adapter.connect(ts.port).await.map_err(|e| e.to_string())?;
    let mut conn = RemoteXpcClient::new(stream).await.map_err(|e| e.to_string())?;
    conn.do_handshake().await.map_err(|e| e.to_string())?;
    dbg("xpc handshake done");
    let _ = conn.recv_root().await;
    dbg("starting rppairing");

    let host = format!(
        "Decoy-{}",
        std::env::var("COMPUTERNAME")
            .or_else(|_| std::env::var("HOSTNAME"))
            .unwrap_or_else(|_| "PC".into())
    );
    let mut rpf = RpPairingFile::generate(&host);
    let mut rpc = RemotePairingClient::new(conn, &host);
    rpc.connect(&mut rpf, async || "000000".to_string())
        .await
        .map_err(|e| format!("pairing was refused: {e:?}"))?;
    let bytes = rpf.to_bytes();

    step("Copying the pairing file into Decoy on the iPhone");
    let ha = HouseArrestClient::connect(p).await.map_err(|e| e.to_string())?;
    let mut afc = ha
        .vend_documents(bundle.to_string())
        .await
        .map_err(|e| format!("couldn't open Decoy's files on the phone: {e}"))?;
    let mut f = afc
        .open(PAIRING_DROP, AfcFopenMode::WrOnly)
        .await
        .map_err(|e| e.to_string())?;
    f.write_entire(&bytes).await.map_err(|e| e.to_string())?;
    f.close().await.map_err(|e| e.to_string())?;
    emit(json!({"event": "paired"}));
    Ok(())
}

// ---------- launching ----------

/// Opens the app on the phone. Needs the developer disk image mounted (the
/// iPhone app mounts it itself on first connect, desktop Decoy does on
/// connect); without it this reports `launched: false` and the UI asks the
/// user to tap the icon.
async fn launch(p: &UsbmuxdProvider, bundle: &str) -> Res<bool> {
    step("Opening Decoy on the iPhone");
    let proxy = CoreDeviceProxy::connect(p).await.map_err(|e| e.to_string())?;
    let rsd_port = proxy.tunnel_info().server_rsd_port;
    let mut adapter = proxy
        .create_software_tunnel()
        .map_err(|e| e.to_string())?
        .to_async_handle();
    let rsd = adapter.connect(rsd_port).await.map_err(|e| e.to_string())?;
    let mut handshake = RsdHandshake::new(rsd).await.map_err(|e| e.to_string())?;
    if !handshake
        .services
        .contains_key(AppServiceClient::<Box<dyn idevice::ReadWrite>>::rsd_service_name().as_ref())
    {
        return Ok(false);
    }
    let mut asc = AppServiceClient::connect_rsd(&mut adapter, &mut handshake)
        .await
        .map_err(|e| e.to_string())?;
    asc.launch_application(bundle, &[], true, false, None, None, None)
        .await
        .map_err(|e| e.to_string())?;
    Ok(true)
}

/// pair + launch, reporting each part without failing the whole setup on launch.
async fn finish_setup(p: &UsbmuxdProvider, bundle: &str) -> Res<()> {
    pair(p, bundle).await?;
    let launched = match launch(p, bundle).await {
        Ok(l) => l,
        Err(e) => {
            emit(json!({"event": "log", "msg": format!("couldn't open the app remotely: {e}")}));
            false
        }
    };
    emit(json!({"event": "done", "bundle": bundle, "launched": launched}));
    Ok(())
}

// ---------- Apple ID + install ----------

fn store() -> KeyringStorage {
    KeyringStorage::new(KEYRING_SERVICE.to_string())
}

async fn install(udid: &str, ipa: PathBuf, apple_id: &str, input: Input) -> Res<()> {
    if !ipa.exists() {
        return Err(format!("can't find {}", ipa.display()));
    }
    let p = provider_for(udid).await?;
    // fail early (before the Apple ID dance) if the phone isn't trusting us
    IdeviceInfo::from_device(&p)
        .await
        .map_err(|_| "unlock the iPhone and tap Trust, then try again".to_string())?;

    let saved_key = format!("password:{apple_id}");
    let password = match store().retrieve(&saved_key).ok().flatten().filter(|s| !s.is_empty()) {
        Some(pw) => pw,
        None => {
            let a = input.ask("password", json!({"apple_id": apple_id})).await?;
            let pw = a["password"].as_str().unwrap_or("").to_string();
            if a["remember"].as_bool() == Some(true) {
                let _ = store().store(&saved_key, &pw);
                let _ = store().store("apple-id", apple_id);
            }
            pw
        }
    };

    step("Signing in to your Apple ID");
    let tf_input = input.clone();
    let two_factor = move |params: TwoFactorCallbackParams| {
        let input = tf_input.clone();
        async move {
            let numbers: Vec<Value> = params
                .numbers
                .iter()
                .map(|n| json!({"id": n.id, "number": n.number_with_dial_code}))
                .collect();
            let a = input
                .ask(
                    "2fa",
                    json!({"sms": params.sms, "unknown": params.unknown,
                           "numbers": numbers, "error": params.last_error}),
                )
                .await
                .map_err(|e| isideload_report(&e))?;
            Ok(match a["action"].as_str().unwrap_or("code") {
                "devices" => TwoFactorCallbackResponse::SendToDevices,
                "resend" => TwoFactorCallbackResponse::ResendCode,
                "sms" => TwoFactorCallbackResponse::SendSms(a["id"].as_u64().unwrap_or(1) as u32),
                _ => TwoFactorCallbackResponse::SubmitCode(
                    a["code"].as_str().unwrap_or("").trim().to_string(),
                ),
            })
        }
    };

    let anisette = RemoteV3AnisetteProvider::default()
        .map_err(|e| format!("{e}"))?
        .set_storage(Box::new(store()));
    let mut account: AppleAccount = match AppleAccount::builder(apple_id)
        .anisette_provider(anisette)
        .login(&password, two_factor)
        .await
    {
        Ok(a) => a,
        Err(e) => {
            // a wrong saved password would otherwise fail forever
            let _ = store().delete(&saved_key);
            return Err(format!("Apple ID sign-in failed: {e}"));
        }
    };

    let dev_session = DeveloperSession::from_account(&mut account)
        .await
        .map_err(|e| format!("couldn't open your developer account: {e}"))?;

    let certs_input = input.clone();
    let pick_certs = move |certs: Vec<DevelopmentCertificate>| {
        let input = certs_input.clone();
        async move {
            let list: Vec<Value> = certs
                .iter()
                .map(|c| json!({
                    "serial": c.serial_number, "name": c.name, "machine": c.machine_name,
                }))
                .collect();
            let a = input
                .ask("revoke", json!({"certs": list}))
                .await
                .map_err(|e| isideload_report(&e))?;
            let serials: Vec<String> = a["serials"]
                .as_array()
                .map(|v| v.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            Ok(if serials.is_empty() { None } else { Some(serials) })
        }
    };

    let mut sideloader = SideloaderBuilder::<_, ExtensionsBehaviorCallbackBox>::new(
        dev_session,
        apple_id.to_string(),
    )
    .team_selection(TeamSelection::First)
    .max_certs_behavior(MaxCertsBehavior::Prompt(pick_certs))
    .storage(Box::new(store()))
    .machine_name("Decoy".to_string())
    .build();

    step("Signing and installing Decoy (this takes a minute)");
    sideloader
        .install_app(
            &p,
            ipa,
            false,
            Some(async |pct: f32| progress(pct)),
            None,
        )
        .await
        .map_err(|e| format!("install failed: {e}"))?;
    emit(json!({"event": "installed"}));

    let bundle = app_bundle(&p, None).await?;
    finish_setup(&p, &bundle).await
}

/// isideload's callbacks return rootcause reports.
fn isideload_report(msg: &str) -> rootcause::Report {
    rootcause::report!("{}", msg).into_dynamic()
}

// ---------- main ----------

#[tokio::main]
async fn main() {
    rustls::crypto::ring::default_provider()
        .install_default()
        .expect("rustls crypto provider");
    let _ = isideload::init();
    // library logs go to stderr so stdout stays pure JSON
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_max_level(if std::env::var_os("DECOY_DEBUG").is_some() {
            tracing::Level::DEBUG
        } else {
            tracing::Level::INFO
        })
        .init();

    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize| args.get(i).map(String::as_str);
    let input = Input::start();

    let result: Res<()> = async {
        match arg(0) {
            Some("devices") => {
                emit(json!({"event": "devices", "devices": list_devices().await?}));
                Ok(())
            }
            Some("app-status") => {
                let p = provider_for(arg(1).ok_or("udid?")?).await?;
                let app = find_app(&p).await?;
                emit(json!({
                    "event": "app",
                    "installed": app.is_some(),
                    "bundle": app.as_ref().map(|a| &a.0),
                    "version": app.as_ref().map(|a| &a.1),
                }));
                Ok(())
            }
            Some("install") => {
                let udid = arg(1).ok_or("udid?")?;
                let ipa = PathBuf::from(arg(2).ok_or("ipa?")?);
                let apple_id = arg(3).ok_or("apple id?")?;
                install(udid, ipa, apple_id, input).await
            }
            Some("pair") => {
                let p = provider_for(arg(1).ok_or("udid?")?).await?;
                let bundle = app_bundle(&p, arg(2)).await?;
                finish_setup(&p, &bundle).await
            }
            Some("launch") => {
                let p = provider_for(arg(1).ok_or("udid?")?).await?;
                let bundle = app_bundle(&p, arg(2)).await?;
                let launched = launch(&p, &bundle).await?;
                emit(json!({"event": "done", "bundle": bundle, "launched": launched}));
                Ok(())
            }
            Some("saved-account") => {
                let id = store().retrieve("apple-id").ok().flatten().filter(|s| !s.is_empty());
                emit(json!({"event": "account", "apple_id": id}));
                Ok(())
            }
            Some("forget") => {
                let id = arg(1).ok_or("apple id?")?;
                let _ = store().delete(&format!("password:{id}"));
                let _ = store().delete("apple-id");
                emit(json!({"event": "done"}));
                Ok(())
            }
            _ => Err("usage: decoy-helper devices|app-status|install|pair|launch|saved-account|forget".into()),
        }
    }
    .await;

    if let Err(e) = result {
        emit(json!({"event": "error", "msg": e}));
        std::process::exit(1);
    }
}
