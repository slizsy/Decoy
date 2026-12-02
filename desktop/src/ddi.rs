//! Apple's developer disk image: location simulation lives on it, and iOS
//! drops it on every reboot. Downloaded once (same public source the iPhone
//! app uses), then mounted. iOS 26.4+ takes it as a cryptex, earlier versions
//! as a personalized image, the same split DeveloperImage.swift makes.

use std::path::PathBuf;

use idevice::{
    IdeviceService,
    cryptexd::{self, Cryptex1Assets},
    mobile_image_mounter::ImageMounter,
    provider::{IdeviceProvider, UsbmuxdProvider},
    rsd::RsdHandshake,
    tcp::handle::AdapterHandle,
};

use crate::store::data_dir;

const SOURCE: &str = "https://github.com/doronz88/DeveloperDiskImage/raw/refs/heads/main/PersonalizedImages/";

pub fn uses_cryptex(ios: &str) -> bool {
    let mut v = ios.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let (major, minor) = (v.next().unwrap_or(0), v.next().unwrap_or(0));
    major > 26 || (major == 26 && minor >= 4)
}

fn folder(cryptex: bool) -> &'static str {
    if cryptex { "Xcode_iOS_DDI_Cryptex" } else { "Xcode_iOS_DDI_Personalized" }
}

fn files(cryptex: bool) -> &'static [&'static str] {
    if cryptex {
        &["BuildManifest.plist", "Image.dmg", "Image.dmg.trustcache", "Image.dmg.cryptex_info", "Image.dmg.root_hash"]
    } else {
        &["BuildManifest.plist", "Image.dmg", "Image.dmg.trustcache"]
    }
}

async fn download(cryptex: bool, progress: &(dyn Fn(&str) + Send + Sync)) -> Result<PathBuf, String> {
    let dir = data_dir().join("DDI").join(folder(cryptex));
    let done = dir.join(".complete");
    if done.exists() {
        return Ok(dir);
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| e.to_string())?;
    let list = files(cryptex);
    for (i, name) in list.iter().enumerate() {
        progress(&format!("Downloading the developer image ({}/{})", i + 1, list.len()));
        let url = format!("{SOURCE}{}/{name}", folder(cryptex));
        let resp = reqwest::get(&url).await.map_err(|e| format!("download failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("download failed ({}) for {name}", resp.status()));
        }
        let bytes = resp.bytes().await.map_err(|e| format!("download failed: {e}"))?;
        tokio::fs::write(dir.join(name), &bytes).await.map_err(|e| e.to_string())?;
    }
    tokio::fs::write(&done, b"").await.map_err(|e| e.to_string())?;
    Ok(dir)
}

/// Makes sure the image is mounted. Returns true when it mounted it just
/// now, in which case the caller must redo its RSD handshake: the services
/// the image adds only show up in a fresh one.
pub async fn ensure(
    provider: &UsbmuxdProvider,
    adapter: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
    ios: &str,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<bool, String> {
    if uses_cryptex(ios) {
        if cryptexd::installed_ddi(adapter, handshake).await.ok().flatten().is_some() {
            return Ok(false);
        }
        let dir = download(true, progress).await?;
        progress("Installing the developer image on the iPhone");
        let assets = Cryptex1Assets::load(&dir)
            .await
            .map_err(|e| format!("developer image files are unreadable: {e}"))?;
        cryptexd::install_ddi(adapter, handshake, &assets)
            .await
            .map_err(|e| format!("couldn't install the developer image: {e}"))?;
        return Ok(true);
    }

    let mut mounter = ImageMounter::connect(provider)
        .await
        .map_err(|e| format!("couldn't reach the image mounter: {e}"))?;
    if !mounter.copy_devices().await.map_err(|e| e.to_string())?.is_empty() {
        return Ok(false);
    }
    let dir = download(false, progress).await?;
    progress("Mounting the developer image on the iPhone");
    let read = |n: &str| std::fs::read(dir.join(n)).map_err(|e| format!("can't read {n}: {e}"));
    let (image, trust, manifest) = (read("Image.dmg")?, read("Image.dmg.trustcache")?, read("BuildManifest.plist")?);
    let chip = chip_id(provider).await?;
    mounter
        .mount_personalized(provider, image, trust, &manifest, None, chip)
        .await
        .map_err(|e| format!("couldn't mount the developer image: {e}"))?;
    Ok(true)
}

async fn chip_id(provider: &UsbmuxdProvider) -> Result<u64, String> {
    use idevice::lockdown::LockdownClient;
    let mut lockdown = LockdownClient::connect(provider).await.map_err(|e| e.to_string())?;
    let pairing = provider.get_pairing_file().await.map_err(|e| e.to_string())?;
    lockdown.start_session(&pairing).await.map_err(|e| e.to_string())?;
    lockdown
        .get_value(Some("UniqueChipID"), None)
        .await
        .map_err(|e| e.to_string())?
        .as_unsigned_integer()
        .filter(|id| *id != 0)
        .ok_or_else(|| "couldn't read the iPhone's chip id".to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn cryptex_split() {
        assert!(!super::uses_cryptex("17.4"));
        assert!(!super::uses_cryptex("26.3.1"));
        assert!(super::uses_cryptex("26.4"));
        assert!(super::uses_cryptex("27.0"));
    }
}
