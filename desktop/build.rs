// Embeds the iPhone app (ios/Decoy.ipa) into the exe when it's there, so the
// iPhone tab can install it without a separate download. CI puts it there.
fn main() {
    println!("cargo::rustc-check-cfg=cfg(bundled_ipa)");
    let ipa = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../ios/Decoy.ipa");
    println!("cargo::rerun-if-changed={}", ipa.display());
    println!("cargo::rerun-if-changed=../web");
    if ipa.exists() {
        println!("cargo::rustc-cfg=bundled_ipa");
        println!("cargo::rustc-env=DECOY_IPA={}", ipa.canonicalize().unwrap().display());
    }
    #[cfg(windows)]
    {
        // exe icon
        let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets/Decoy.ico");
        if ico.exists() {
            let mut res = winresource::WindowsResource::new();
            res.set_icon(ico.to_str().unwrap());
            res.set("ProductName", "Decoy");
            res.set("FileDescription", "Decoy");
            let _ = res.compile();
        }
    }
}
