//! Saved spots and app settings, as JSON in the per-user app-data folder.
//! Same files and folder the old Python app used, so nothing is lost.

use std::{
    path::PathBuf,
    sync::Mutex,
};

use serde_json::{Value, json};

pub fn data_dir() -> PathBuf {
    // %APPDATA%\Decoy, ~/Library/Application Support/Decoy, ~/.local/share/Decoy
    let base = dirs::data_dir().unwrap_or_else(|| PathBuf::from(".")).join("Decoy");
    let _ = std::fs::create_dir_all(&base);
    base
}

pub fn read_json(name: &str) -> Option<Value> {
    let text = std::fs::read_to_string(data_dir().join(name)).ok()?;
    serde_json::from_str(&text).ok()
}

/// Atomic-ish write: temp file, then rename over the old one.
pub fn write_json(name: &str, v: &Value) {
    let path = data_dir().join(name);
    let tmp = path.with_extension("tmp");
    if let Ok(text) = serde_json::to_string_pretty(v) {
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

pub fn short_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let mixed = (n as u64) ^ ((n >> 64) as u64) ^ (std::process::id() as u64).rotate_left(17);
    format!("{:08x}", mixed.wrapping_mul(0x9E3779B97F4A7C15) >> 32)
}

// ---------- spots ----------

pub struct Spots(Mutex<Vec<Value>>);

impl Spots {
    pub fn load() -> Self {
        let items = match read_json("spots.json") {
            Some(Value::Array(a)) => a,
            _ => vec![
                json!({"id": "eiffel00", "name": "Eiffel Tower", "lat": 48.8584, "lon": 2.2945}),
                json!({"id": "shibuya0", "name": "Shibuya Crossing", "lat": 35.6595, "lon": 139.7005}),
                json!({"id": "vegas000", "name": "Las Vegas Strip", "lat": 36.1147, "lon": -115.1728}),
            ],
        };
        Spots(Mutex::new(items))
    }

    pub fn all(&self) -> Value {
        Value::Array(self.0.lock().unwrap().clone())
    }

    pub fn add(&self, name: &str, lat: f64, lon: f64) -> Value {
        let name = name.trim();
        let item = json!({
            "id": short_id(),
            "name": if name.is_empty() { "Unnamed" } else { name },
            "lat": lat, "lon": lon,
        });
        let mut v = self.0.lock().unwrap();
        v.push(item.clone());
        write_json("spots.json", &Value::Array(v.clone()));
        item
    }

    pub fn rename(&self, id: &str, name: &str) {
        let name = name.trim();
        if name.is_empty() {
            return;
        }
        let mut v = self.0.lock().unwrap();
        for it in v.iter_mut().filter(|it| it["id"] == id) {
            it["name"] = json!(name);
        }
        write_json("spots.json", &Value::Array(v.clone()));
    }

    pub fn remove(&self, id: &str) {
        let mut v = self.0.lock().unwrap();
        v.retain(|it| it["id"] != id);
        write_json("spots.json", &Value::Array(v.clone()));
    }
}

// ---------- settings ----------

pub struct Settings(Mutex<Value>);

impl Settings {
    pub fn load() -> Self {
        let mut v = json!({"background": true});
        if let Some(Value::Object(saved)) = read_json("settings.json") {
            for (k, val) in saved {
                v[k] = val;
            }
        }
        Settings(Mutex::new(v))
    }

    pub fn get_bool(&self, key: &str) -> bool {
        self.0.lock().unwrap()[key].as_bool().unwrap_or(false)
    }

    pub fn set(&self, key: &str, value: Value) {
        let mut v = self.0.lock().unwrap();
        v[key] = value;
        write_json("settings.json", &v);
    }
}
