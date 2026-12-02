//! "iPhone" tab: puts Decoy's iPhone app on the phone over USB.
//! Signs the .ipa with the user's Apple ID and installs it (isideload, the
//! engine iloader uses), creates a remote pairing (RPPairing) file, copies it
//! into the app (which imports it on launch), then opens the app.
//!
//! Progress goes to the UI as events; when it needs the user (password,
//! two-factor code, which certificate to replace) it sends an "ask" event and
//! waits for the answer the UI posts back through `iphone_answer`.

use std::{path::PathBuf, sync::Arc};

use idevice::{
    IdeviceService, RemoteXpcClient, RsdService,
    afc::opcode::AfcFopenMode,
    core_device::AppServiceClient,
    core_device_proxy::CoreDeviceProxy,
    house_arrest::HouseArrestClient,
    installation_proxy::InstallationProxyClient,
    lockdown::LockdownClient,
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
        callbacks::ExtensionsBehaviorCallbackBox, keyring_storage::KeyringStorage,
        storage::SideloadingStorage,
    },
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};

/// The iPhone app's bundle id. Signing appends the team id
/// (com.slizsy.decoy.ABCDE12345), so installed copies are found by prefix.
const BUNDLE_PREFIX: &str = "com.slizsy.decoy";
/// Where the pairing file lands inside the app; the app imports it on launch.
const PAIRING_DROP: &str = "Documents/decoy-pairing.plist";
/// Windows Credential Manager / macOS Keychain service name.
const KEYRING_SERVICE: &str = "Decoy";
const LABEL: &str = "Decoy";

type Res<T> = Result<T, String>;
pub type Emit = Arc<dyn Fn(Value) + Send + Sync>;

/// One running setup job's link to the UI.
#[derive(Clone)]
pub struct Job {
    emit: Emit,
    answers: Arc<Mutex<mpsc::UnboundedReceiver<Value>>>,
}

impl Job {
    pub fn new(emit: Emit) -> (Self, mpsc::UnboundedSender<Value>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (Job { emit, answers: Arc::new(Mutex::new(rx)) }, tx)
    }

    fn event(&self, v: Value) {
        (self.emit)(v);
    }

    fn step(&self, msg: &str) {
        tracing::info!("iphone: {msg}");
        self.event(json!({"event": "step", "msg": msg}));
    }

    async fn ask(&self, what: &str, extra: Value) -> Res<Value> {
        let mut ev = json!({"event": "ask", "what": what});
        if let (Some(o), Some(e)) = (ev.as_object_mut(), extra.as_object()) {
            o.extend(e.clone());
        }
        self.event(ev);
        let v = self.answers.lock().await.recv().await.ok_or("cancelled")?;
        if v["cancel"].as_bool() == Some(true) {
            return Err("cancelled".into());
        }
        Ok(v)
    }
}

fn report(msg: &str) -> rootcause::Report {
    rootcause::report!("{}", msg).into_dynamic()
}

// ---------- device helpers ----------

async fn mux() -> Res<UsbmuxdConnection> {
    UsbmuxdConnection::default().await.map_err(|_| {
        if cfg!(windows) {
            "can't reach Apple's USB service - install the Apple Devices app (or iTunes)".to_string()
        } else {
            "can't reach Apple's USB service".to_string()
        }
    })
}

pub async fn provider_for(udid: &str) -> Res<UsbmuxdProvider> {
    let dev = mux()
        .await?
        .get_device(udid)
        .await
        .map_err(|_| "that iPhone isn't connected any more - plug it back in and unlock it".to_string())?;
    Ok(dev.to_provider(UsbmuxdAddr::from_env_var().map_err(|e| e.to_string())?, LABEL))
}

/// (name, iOS version), via lockdown. Fails when the phone hasn't trusted us.
pub async fn device_summary(p: &UsbmuxdProvider) -> Res<(String, String)> {
    let mut lockdown = LockdownClient::connect(p).await.map_err(|e| e.to_string())?;
    let pairing = p.get_pairing_file().await.map_err(|e| e.to_string())?;
    lockdown.start_session(&pairing).await.map_err(|e| e.to_string())?;
    let name = lockdown_string(&mut lockdown, "DeviceName").await;
    let ios = lockdown_string(&mut lockdown, "ProductVersion").await;
    Ok((name, ios))
}

async fn lockdown_string(lockdown: &mut LockdownClient, key: &str) -> String {
    lockdown
        .get_value(Some(key), None)
        .await
        .ok()
        .and_then(|v| v.as_string().map(str::to_string))
        .unwrap_or_default()
}

pub async fn list_devices() -> Res<Vec<Value>> {
    let devs = mux().await?.get_devices().await.map_err(|e| e.to_string())?;
    let addr = UsbmuxdAddr::from_env_var().map_err(|e| e.to_string())?;
    let mut out = vec![];
    for d in devs.into_iter().filter(|d| d.connection_type == Connection::Usb) {
        let p = d.to_provider(addr.clone(), LABEL);
        out.push(match device_summary(&p).await {
            Ok((name, ios)) => json!({"udid": d.udid, "name": name, "ios": ios, "trusted": true}),
            Err(_) => json!({"udid": d.udid, "name": "iPhone", "ios": "", "trusted": false}),
        });
    }
    Ok(out)
}

/// The installed Decoy app, if any: (bundle id, version).
pub async fn find_app(p: &UsbmuxdProvider) -> Res<Option<(String, String)>> {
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

async fn app_bundle(p: &UsbmuxdProvider) -> Res<String> {
    find_app(p).await?.map(|(id, _)| id).ok_or("Decoy isn't installed on this iPhone yet".into())
}

// ---------- pairing file ----------

/// Creates an RPPairing file over USB (the phone asks to Trust this computer)
/// and drops it into the app's Documents, where the app imports it.
pub async fn pair(job: &Job, p: &UsbmuxdProvider, bundle: &str) -> Res<()> {
    job.step("Creating the pairing file - unlock the iPhone and tap Trust when it asks");
    let proxy = CoreDeviceProxy::connect(p)
        .await
        .map_err(|e| format!("couldn't open the developer connection ({e}). Is Developer Mode on?"))?;
    let port = proxy.tunnel_info().server_rsd_port;
    let mut adapter = proxy.create_software_tunnel().map_err(|e| e.to_string())?.to_async_handle();
    let rsd = adapter.connect(port).await.map_err(|e| e.to_string())?;
    let handshake = RsdHandshake::new(rsd).await.map_err(|e| e.to_string())?;
    let ts = handshake
        .services
        .get("com.apple.internal.dt.coredevice.untrusted.tunnelservice")
        .ok_or("this iPhone doesn't offer remote pairing (needs iOS 17.4 or newer)")?;
    let stream = adapter.connect(ts.port).await.map_err(|e| e.to_string())?;
    let mut conn = RemoteXpcClient::new(stream).await.map_err(|e| e.to_string())?;
    conn.do_handshake().await.map_err(|e| e.to_string())?;
    let _ = conn.recv_root().await;

    let host = format!(
        "Decoy-{}",
        std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_else(|_| "PC".into())
    );
    let mut rpf = RpPairingFile::generate(&host);
    let mut rpc = RemotePairingClient::new(conn, &host);
    rpc.connect(&mut rpf, async || "000000".to_string()).await.map_err(|e| {
        format!("the iPhone didn't accept the pairing ({e:?}). Keep it unlocked and tap Trust right away, then try again")
    })?;
    let bytes = rpf.to_bytes();

    job.step("Copying the pairing file into Decoy on the iPhone");
    let ha = HouseArrestClient::connect(p).await.map_err(|e| e.to_string())?;
    let mut afc = ha
        .vend_documents(bundle.to_string())
        .await
        .map_err(|e| format!("couldn't open Decoy's files on the phone: {e}"))?;
    let mut f = afc.open(PAIRING_DROP, AfcFopenMode::WrOnly).await.map_err(|e| e.to_string())?;
    f.write_entire(&bytes).await.map_err(|e| e.to_string())?;
    f.close().await.map_err(|e| e.to_string())?;
    job.event(json!({"event": "paired"}));
    Ok(())
}

// ---------- launching ----------

/// Opens the app on the phone. Needs the developer disk image mounted;
/// without it, returns false and the UI asks the user to tap the icon.
pub async fn launch(job: &Job, p: &UsbmuxdProvider, bundle: &str) -> Res<bool> {
    job.step("Opening Decoy on the iPhone");
    let proxy = CoreDeviceProxy::connect(p).await.map_err(|e| e.to_string())?;
    let port = proxy.tunnel_info().server_rsd_port;
    let mut adapter = proxy.create_software_tunnel().map_err(|e| e.to_string())?.to_async_handle();
    let rsd = adapter.connect(port).await.map_err(|e| e.to_string())?;
    let mut handshake = RsdHandshake::new(rsd).await.map_err(|e| e.to_string())?;
    let name = AppServiceClient::<Box<dyn idevice::ReadWrite + 'static>>::rsd_service_name();
    if !handshake.services.contains_key(name.as_ref()) {
        return Ok(false);
    }
    let mut asc: AppServiceClient<Box<dyn idevice::ReadWrite + 'static>> =
        AppServiceClient::connect_rsd(&mut adapter, &mut handshake).await.map_err(|e| e.to_string())?;
    asc.launch_application(bundle, &[], true, false, None, None, None).await.map_err(|e| e.to_string())?;
    Ok(true)
}

/// pair + launch; a failed launch doesn't fail the setup.
pub async fn finish(job: &Job, p: &UsbmuxdProvider, bundle: &str) -> Res<()> {
    pair(job, p, bundle).await?;
    let launched = launch(job, p, bundle).await.unwrap_or_else(|e| {
        tracing::warn!("couldn't open the app remotely: {e}");
        false
    });
    job.event(json!({"event": "done", "bundle": bundle, "launched": launched}));
    Ok(())
}

pub async fn pair_only(job: &Job, udid: &str) -> Res<()> {
    let p = provider_for(udid).await?;
    let bundle = app_bundle(&p).await?;
    finish(job, &p, &bundle).await
}

pub async fn launch_only(job: &Job, udid: &str) -> Res<()> {
    let p = provider_for(udid).await?;
    let bundle = app_bundle(&p).await?;
    let launched = launch(job, &p, &bundle).await?;
    job.event(json!({"event": "done", "bundle": bundle, "launched": launched}));
    Ok(())
}

// ---------- Apple ID + install ----------

fn store() -> KeyringStorage {
    KeyringStorage::new(KEYRING_SERVICE.to_string())
}

pub fn saved_account() -> Option<String> {
    store().retrieve("apple-id").ok().flatten().filter(|s| !s.is_empty())
}

pub fn forget(apple_id: &str) {
    let _ = store().delete(&format!("password:{apple_id}"));
    let _ = store().delete("apple-id");
}

pub async fn install(job: &Job, udid: &str, ipa: PathBuf, apple_id: &str) -> Res<()> {
    if !ipa.exists() {
        return Err(format!("can't find {}", ipa.display()));
    }
    let p = provider_for(udid).await?;
    device_summary(&p).await.map_err(|_| "unlock the iPhone and tap Trust, then try again".to_string())?;

    let saved_key = format!("password:{apple_id}");
    let password = match store().retrieve(&saved_key).ok().flatten().filter(|s| !s.is_empty()) {
        Some(pw) => pw,
        None => {
            let a = job.ask("password", json!({"apple_id": apple_id})).await?;
            let pw = a["password"].as_str().unwrap_or("").to_string();
            if a["remember"].as_bool() == Some(true) {
                let _ = store().store(&saved_key, &pw);
                let _ = store().store("apple-id", apple_id);
            }
            pw
        }
    };

    job.step("Signing in to your Apple ID");
    let tf_job = job.clone();
    let two_factor = move |params: TwoFactorCallbackParams| {
        let job = tf_job.clone();
        async move {
            let numbers: Vec<Value> = params
                .numbers
                .iter()
                .map(|n| json!({"id": n.id, "number": n.number_with_dial_code}))
                .collect();
            let a = job
                .ask("2fa", json!({"sms": params.sms, "unknown": params.unknown, "numbers": numbers, "error": params.last_error}))
                .await
                .map_err(|e| report(&e))?;
            Ok(match a["action"].as_str().unwrap_or("code") {
                "devices" => TwoFactorCallbackResponse::SendToDevices,
                "resend" => TwoFactorCallbackResponse::ResendCode,
                "sms" => TwoFactorCallbackResponse::SendSms(a["id"].as_u64().unwrap_or(1) as u32),
                _ => TwoFactorCallbackResponse::SubmitCode(a["code"].as_str().unwrap_or("").trim().to_string()),
            })
        }
    };

    let anisette = RemoteV3AnisetteProvider::default().map_err(|e| format!("{e}"))?.set_storage(Box::new(store()));
    let mut account = match AppleAccount::builder(apple_id).anisette_provider(anisette).login(&password, two_factor).await {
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

    let cert_job = job.clone();
    let pick_certs = move |certs: Vec<DevelopmentCertificate>| {
        let job = cert_job.clone();
        async move {
            let list: Vec<Value> = certs
                .iter()
                .map(|c| json!({"serial": c.serial_number, "name": c.name, "machine": c.machine_name}))
                .collect();
            let a = job.ask("revoke", json!({"certs": list})).await.map_err(|e| report(&e))?;
            let serials: Vec<String> = a["serials"]
                .as_array()
                .map(|v| v.iter().filter_map(|s| s.as_str().map(str::to_string)).collect())
                .unwrap_or_default();
            Ok(if serials.is_empty() { None } else { Some(serials) })
        }
    };

    let mut sideloader = SideloaderBuilder::<_, ExtensionsBehaviorCallbackBox>::new(dev_session, apple_id.to_string())
        .team_selection(TeamSelection::First)
        .max_certs_behavior(MaxCertsBehavior::Prompt(pick_certs))
        .storage(Box::new(store()))
        .machine_name("Decoy".to_string())
        .build();

    job.step("Signing and installing Decoy (this takes a minute)");
    let prog_job = job.clone();
    sideloader
        .install_app(
            &p,
            ipa,
            false,
            Some(move |pct: f32| {
                prog_job.event(json!({"event": "progress", "pct": pct.clamp(0.0, 1.0)}));
                std::future::ready(())
            }),
            None,
        )
        .await
        .map_err(|e| format!("install failed: {e}"))?;
    job.event(json!({"event": "installed"}));

    let bundle = app_bundle(&p).await?;
    finish(job, &p, &bundle).await
}
