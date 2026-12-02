//! What the web UI calls. Same method names and JSON shapes the Python
//! api.py had, so web/app.js works unchanged across desktop and iPhone.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};
use tracing::{info, warn};

use crate::{
    device::Device,
    geo, logs,
    schedule::Schedule,
    setup::{self, Job},
    startup,
    store::{Settings, Spots, data_dir},
};

const TICK: f64 = 0.3; // seconds between positions while travelling

fn speed(mode: &str) -> f64 {
    match mode {
        "run" => 3.3,
        "bike" => 6.0,
        "drive" => 13.4,
        _ => 1.4,
    }
}

pub type Js = Arc<dyn Fn(String) + Send + Sync>;

/// A setup job running on its own thread (its futures aren't Send).
struct RunningJob {
    cancel: Option<oneshot::Sender<()>>,
    done: Arc<AtomicBool>,
    answers: mpsc::UnboundedSender<Value>,
}

pub struct App {
    pub dev: Device,
    spots: Spots,
    pub settings: Settings,
    schedule: Schedule,
    last: Mutex<Option<(f64, f64)>>,
    travel: Mutex<Option<JoinHandle<()>>>,
    job: Mutex<Option<RunningJob>>,
    ipa: Mutex<Option<PathBuf>>,
    js: Js,
    pub hidden: AtomicBool,
}

fn ok() -> Value {
    json!({"ok": true})
}
fn err(e: impl std::fmt::Display) -> Value {
    json!({"ok": false, "error": e.to_string()})
}
fn f(a: &[Value], i: usize) -> f64 {
    a.get(i).and_then(Value::as_f64).unwrap_or(0.0)
}
fn s(a: &[Value], i: usize) -> String {
    match a.get(i) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(v) => v.to_string(),
    }
}

impl App {
    pub fn new(js: Js) -> Arc<Self> {
        let progress_js = js.clone();
        let dev = Device::start(Arc::new(move |msg: &str| {
            info!("{msg}");
            progress_js(format!("decoy.onToast({})", json!({"msg": msg, "kind": "info"})));
        }));
        let app = Arc::new(App {
            dev,
            spots: Spots::load(),
            settings: Settings::load(),
            schedule: Schedule::load(),
            last: Mutex::new(None),
            travel: Mutex::new(None),
            job: Mutex::new(None),
            ipa: Mutex::new(None),
            js,
            hidden: AtomicBool::new(false),
        });
        let sched = app.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(15));
            loop {
                every.tick().await;
                for item in sched.schedule.due(chrono::Local::now().naive_local()) {
                    sched.clone().fire_scheduled(item).await;
                }
            }
        });
        app
    }

    pub fn push(&self, func: &str, payload: Value) {
        (self.js)(format!("{func}({payload})"));
    }

    pub async fn call(self: &Arc<Self>, name: &str, a: &[Value]) -> Value {
        match name {
            "status" => self.dev.status(),
            "connect" => match self.dev.connect().await {
                Ok(info) => json!({"ok": true, "info": info}),
                Err(e) => err(e),
            },
            "setup_status" => json!({"platform": "desktop"}),
            "tunnel_service_status" => json!({"installed": false, "unneeded": true}),
            "logs" => logs::since(a.first().and_then(Value::as_u64).unwrap_or(0)),

            "set_location" => self.set_location(f(a, 0), f(a, 1)).await,
            "jitter" => {
                let (lat, lon) = (f(a, 0), f(a, 1));
                match self.dev.set(lat, lon).await {
                    Ok(()) => {
                        *self.last.lock().unwrap() = Some((lat, lon));
                        ok()
                    }
                    Err(_) => json!({"ok": false}),
                }
            }
            "clear_location" => self.clear_location().await,
            "last_location" => match *self.last.lock().unwrap() {
                Some((lat, lon)) => json!({"lat": lat, "lon": lon}),
                None => Value::Null,
            },

            "list_spots" => self.spots.all(),
            "add_spot" => self.spots.add(&s(a, 0), f(a, 1), f(a, 2)),
            "rename_spot" => {
                self.spots.rename(&s(a, 0), &s(a, 1));
                ok()
            }
            "remove_spot" => {
                self.spots.remove(&s(a, 0));
                ok()
            }

            "start_travel" => self.start_travel(a.first().cloned().unwrap_or_default(), &s(a, 1)),
            "stop_travel" => {
                self.stop_travel();
                ok()
            }

            "list_schedule" => self.schedule.all(),
            "add_schedule" => match self.schedule.add(a.first().unwrap_or(&Value::Null)) {
                Ok(item) => json!({"ok": true, "item": item}),
                Err(e) => err(e),
            },
            "toggle_schedule" => {
                self.schedule.set_enabled(&s(a, 0), a.get(1).and_then(Value::as_bool).unwrap_or(false));
                ok()
            }
            "remove_schedule" => {
                self.schedule.remove(&s(a, 0));
                ok()
            }

            "app_settings" => json!({
                "platform": std::env::consts::OS,
                "background": self.settings.get_bool("background"),
                "startup": startup::enabled(),
            }),
            "set_app_setting" => {
                let on = a.get(1).and_then(Value::as_bool).unwrap_or(false);
                match s(a, 0).as_str() {
                    "background" => {
                        self.settings.set("background", json!(on));
                        ok()
                    }
                    "startup" => match startup::set(on) {
                        Ok(()) => ok(),
                        Err(e) => err(e),
                    },
                    other => err(format!("unknown setting {other}")),
                }
            }

            "iphone_status" => self.iphone_status().await,
            "iphone_install" => {
                let apple_id = s(a, 0).trim().to_string();
                if !apple_id.contains('@') {
                    return err("enter the email of your Apple ID");
                }
                let Some(ipa) = self.ipa_path() else { return err("choose the Decoy.ipa file first") };
                self.start_job(move |job, udid| async move { setup::install(&job, &udid, ipa, &apple_id).await })
                    .await
            }
            "iphone_pair" => self.start_job(|job, udid| async move { setup::pair_only(&job, &udid).await }).await,
            "iphone_launch" => self.start_job(|job, udid| async move { setup::launch_only(&job, &udid).await }).await,
            "iphone_answer" => match &*self.job.lock().unwrap() {
                Some(j) if !j.done.load(Ordering::Relaxed) => {
                    let _ = j.answers.send(a.first().cloned().unwrap_or_default());
                    ok()
                }
                _ => err("nothing is waiting for an answer"),
            },
            "iphone_cancel" => {
                if let Some(mut j) = self.job.lock().unwrap().take() {
                    if !j.done.load(Ordering::Relaxed) {
                        if let Some(c) = j.cancel.take() {
                            let _ = c.send(());
                        }
                        self.push("decoy.onIphone", json!({"event": "error", "msg": "cancelled"}));
                    }
                }
                ok()
            }
            "iphone_forget" => {
                setup::forget(s(a, 0).trim());
                ok()
            }
            "iphone_choose_ipa" => {
                let picked = rfd::AsyncFileDialog::new()
                    .set_title("Choose Decoy.ipa")
                    .add_filter("iPhone app", &["ipa"])
                    .pick_file()
                    .await;
                match picked {
                    Some(f) => {
                        let p = f.path().to_path_buf();
                        *self.ipa.lock().unwrap() = Some(p.clone());
                        json!({"ok": true, "ipa": p})
                    }
                    None => err("no file picked"),
                }
            }

            other => err(format!("unknown call {other}")),
        }
    }

    // ---- position ----

    async fn set_location(&self, lat: f64, lon: f64) -> Value {
        self.stop_travel();
        match self.dev.set(lat, lon).await {
            Ok(()) => {
                *self.last.lock().unwrap() = Some((lat, lon));
                ok()
            }
            Err(e) => err(e),
        }
    }

    pub async fn clear_location(&self) -> Value {
        self.stop_travel();
        *self.last.lock().unwrap() = None;
        match self.dev.clear().await {
            Ok(()) => ok(),
            Err(e) => err(e),
        }
    }

    // ---- travel ----

    fn start_travel(self: &Arc<Self>, waypoints: Value, mode: &str) -> Value {
        self.stop_travel();
        let pts: Vec<geo::Pt> = waypoints
            .as_array()
            .map(|v| {
                v.iter()
                    .filter_map(|p| Some((p.get(0)?.as_f64()?, p.get(1)?.as_f64()?)))
                    .collect()
            })
            .unwrap_or_default();
        if pts.len() < 2 {
            return err("drop at least two points for a route");
        }
        let steps = geo::walk(&pts, speed(mode), TICK);
        let app = self.clone();
        let handle = tokio::spawn(async move {
            for (lat, lon, done) in steps {
                if let Err(e) = app.dev.set(lat, lon).await {
                    app.push("decoy.onToast", json!({"msg": format!("travel stopped: {e}"), "kind": "error"}));
                    app.push("decoy.onTravel", json!({"done": done, "stopped": true}));
                    return;
                }
                *app.last.lock().unwrap() = Some((lat, lon));
                app.push("decoy.onTravel", json!({"lat": lat, "lon": lon, "done": done, "stopped": false}));
                tokio::time::sleep(Duration::from_secs_f64(TICK)).await;
            }
            app.push("decoy.onTravel", json!({"done": 1.0, "finished": true}));
        });
        *self.travel.lock().unwrap() = Some(handle);
        ok()
    }

    fn stop_travel(&self) {
        if let Some(h) = self.travel.lock().unwrap().take() {
            h.abort();
        }
    }

    // ---- schedule ----

    async fn fire_scheduled(self: Arc<Self>, item: Value) {
        let name = item["name"].as_str().unwrap_or("scheduled move").to_string();
        info!("schedule: firing {name}");
        let res = if item["action"] == "restore" {
            self.clear_location().await
        } else {
            match (item["lat"].as_f64(), item["lon"].as_f64()) {
                (Some(lat), Some(lon)) => self.set_location(lat, lon).await,
                _ => err("this schedule has no place"),
            }
        };
        if res["ok"] == true {
            self.push("decoy.onScheduled", item);
        } else {
            let msg = format!("{name}: {}", res["error"].as_str().unwrap_or("failed"));
            warn!("schedule: {msg}");
            self.push("decoy.onToast", json!({"msg": msg, "kind": "error"}));
        }
    }

    // ---- iPhone tab ----

    /// The .ipa to install: one the user picked, else the one built into this exe.
    fn ipa_path(&self) -> Option<PathBuf> {
        if let Some(p) = self.ipa.lock().unwrap().clone() {
            return Some(p);
        }
        let bytes = crate::BUNDLED_IPA?;
        let p = data_dir().join("Decoy.ipa");
        let current = std::fs::metadata(&p).map(|m| m.len() == bytes.len() as u64).unwrap_or(false);
        if !current && std::fs::write(&p, bytes).is_err() {
            return None;
        }
        Some(p)
    }

    fn job_busy(&self) -> bool {
        matches!(&*self.job.lock().unwrap(), Some(j) if !j.done.load(Ordering::Relaxed))
    }

    async fn iphone_status(&self) -> Value {
        let ipa = self.ipa_path();
        let mut st = json!({
            "helper": true, "ipa": ipa, "busy": self.job_busy(),
            "devices": [], "app": null, "account": setup::saved_account(), "error": null,
        });
        if st["busy"] == true {
            return st;
        }
        match setup::list_devices().await {
            Ok(devs) => {
                if let Some(phone) = devs.iter().find(|d| d["trusted"] == true) {
                    let udid = phone["udid"].as_str().unwrap_or_default().to_string();
                    if let Ok(p) = setup::provider_for(&udid).await {
                        if let Ok(app) = setup::find_app(&p).await {
                            st["app"] = json!({
                                "installed": app.is_some(),
                                "bundle": app.as_ref().map(|a| &a.0),
                                "version": app.as_ref().map(|a| &a.1),
                            });
                        }
                    }
                }
                st["devices"] = json!(devs);
            }
            Err(e) => st["error"] = json!(e),
        }
        st
    }

    async fn start_job<F, Fut>(self: &Arc<Self>, run: F) -> Value
    where
        F: FnOnce(Job, String) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), String>> + 'static,
    {
        if self.job_busy() {
            return err("setup is already running");
        }
        let devs = match setup::list_devices().await {
            Ok(d) => d,
            Err(e) => return err(e),
        };
        let Some(udid) = devs.iter().find(|d| d["trusted"] == true).and_then(|d| d["udid"].as_str()) else {
            return err("plug in your iPhone, unlock it, and tap Trust");
        };
        let udid = udid.to_string();
        let js = self.js.clone();
        let (job, answers) = Job::new(Arc::new(move |ev: Value| js(format!("decoy.onIphone({ev})"))));
        let app = self.clone();
        let (cancel, cancelled) = oneshot::channel::<()>();
        let done = Arc::new(AtomicBool::new(false));
        let done_flag = done.clone();
        let spawned = std::thread::Builder::new().name("decoy-setup".into()).spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build();
            if let Ok(rt) = rt {
                rt.block_on(async move {
                    tokio::select! {
                        r = run(job, udid) => if let Err(e) = r {
                            warn!("iphone: {e}");
                            app.push("decoy.onIphone", json!({"event": "error", "msg": e}));
                        },
                        _ = cancelled => {}
                    }
                });
            }
            done_flag.store(true, Ordering::Relaxed);
        });
        if let Err(e) = spawned {
            return err(e);
        }
        *self.job.lock().unwrap() = Some(RunningJob { cancel: Some(cancel), done, answers });
        ok()
    }
}
