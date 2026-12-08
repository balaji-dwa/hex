//! Registers the Chrome Native Messaging host manifest (and optional External
//! Extension descriptor) for Chromium-based browsers on macOS so signed-in
//! Slipstream members get zero-manual-step Chrome bridge wiring.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use super::HOST_NAME;

/// Deterministic 32-char Chrome extension ID derived from the public `"key"`
/// in `extensions/hex-chrome-bridge/manifest.json`.
pub(crate) const BUNDLED_EXTENSION_ID: &str = "dnlklhplompplhhcekmhocbohfhjmihe";

const CHROMIUM_SUPPORT_DIRS: &[&str] = &[
    "Google/Chrome",
    "Google/Chrome Beta",
    "Google/Chrome Canary",
    "Google/Chrome for Testing",
    "Chromium",
    "Arc/User Data",
    "BraveSoftware/Brave-Browser",
];

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct InstallReport {
    pub(crate) host_manifests: Vec<PathBuf>,
    pub(crate) external_extensions: Vec<PathBuf>,
}

pub(crate) fn valid_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte))
}

/// Resolves the bundled unpacked extension folder inside `Hex.app/Contents/Resources`
/// (or the repo checkout in dev builds).
#[allow(
    dead_code,
    reason = "surfaced by diagnostics and local install verification"
)]
pub(crate) fn bundled_extension_dir() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(resources) = exe
            .parent()
            .and_then(Path::parent)
            .map(|contents| contents.join("Resources").join("hex-chrome-bridge"))
        && resources.join("manifest.json").is_file()
    {
        return Some(resources);
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("extensions")
        .join("hex-chrome-bridge");
    dev.join("manifest.json").is_file().then_some(dev)
}

/// Auto-registers the Native Messaging host manifest (and External Extension
/// descriptor when an update URL is configured) across all installed Chromium
/// browser support folders for the current macOS user.
#[cfg(not(test))]
pub(crate) fn ensure_installed() -> InstallReport {
    let Ok(hex_binary) = std::env::current_exe() else {
        return InstallReport::default();
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return InstallReport::default();
    };
    let app_support = home.join("Library").join("Application Support");
    let extra_id = std::env::var("HEX_CHROME_EXTENSION_ID")
        .ok()
        .filter(|id| valid_extension_id(id));
    let update_url = std::env::var("HEX_CHROME_EXTENSION_UPDATE_URL")
        .ok()
        .or_else(|| option_env!("HEX_CHROME_EXTENSION_UPDATE_URL").map(str::to_owned))
        .filter(|url| url.starts_with("https://"));

    ensure_installed_in(
        &hex_binary,
        &app_support,
        extra_id.as_deref(),
        update_url.as_deref(),
    )
}

pub(crate) fn ensure_installed_in(
    hex_binary: &Path,
    app_support_root: &Path,
    extra_extension_id: Option<&str>,
    external_update_url: Option<&str>,
) -> InstallReport {
    let mut report = InstallReport::default();
    let mut origins = vec![format!("chrome-extension://{BUNDLED_EXTENSION_ID}/")];
    if let Some(extra) = extra_extension_id
        && valid_extension_id(extra)
        && extra != BUNDLED_EXTENSION_ID
    {
        origins.push(format!("chrome-extension://{extra}/"));
    }

    let manifest_body = serde_json::json!({
        "name": HOST_NAME,
        "description": "Hex Chrome bridge",
        "path": hex_binary.to_string_lossy(),
        "type": "stdio",
        "allowed_origins": origins,
    });
    let Ok(manifest_bytes) = serde_json::to_vec_pretty(&manifest_body) else {
        return report;
    };

    let external_bytes = external_update_url
        .filter(|url| url.starts_with("https://"))
        .and_then(|url| {
            serde_json::to_vec_pretty(&serde_json::json!({ "external_update_url": url })).ok()
        });

    for rel in CHROMIUM_SUPPORT_DIRS {
        let browser_dir = app_support_root.join(rel);
        if !browser_dir.is_dir() {
            continue;
        }
        let hosts_dir = browser_dir.join("NativeMessagingHosts");
        let host_file = hosts_dir.join(format!("{HOST_NAME}.json"));
        if write_if_changed(&hosts_dir, &host_file, &manifest_bytes).is_ok() {
            report.host_manifests.push(host_file);
        }
        if let Some(ext_bytes) = &external_bytes {
            let ext_dir = browser_dir.join("External Extensions");
            let ext_file = ext_dir.join(format!("{BUNDLED_EXTENSION_ID}.json"));
            if write_if_changed(&ext_dir, &ext_file, ext_bytes).is_ok() {
                report.external_extensions.push(ext_file);
            }
        }
    }
    report
}

fn write_if_changed(dir: &Path, path: &Path, bytes: &[u8]) -> io::Result<()> {
    if fs::read(path).ok().as_deref() == Some(bytes) {
        return Ok(());
    }
    if !dir.exists() {
        fs::create_dir_all(dir)?;
    }
    let tmp = dir.join(format!(".{}.tmp.{}", HOST_NAME, std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o644)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;
    let write_result = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    if let Err(error) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installs_host_and_external_extension_for_present_browsers_only() {
        let root =
            std::env::temp_dir().join(format!("hex-chrome-install-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let chrome_dir = root.join("Google/Chrome");
        let arc_dir = root.join("Arc/User Data");
        fs::create_dir_all(&chrome_dir).unwrap();
        fs::create_dir_all(&arc_dir).unwrap();

        let binary = Path::new("/Applications/Hex.app/Contents/MacOS/hex");
        let update_url = "https://clients2.google.com/service/update2/crx";
        let report = ensure_installed_in(binary, &root, None, Some(update_url));

        assert_eq!(report.host_manifests.len(), 2);
        assert_eq!(report.external_extensions.len(), 2);
        assert!(!root.join("BraveSoftware").exists());

        let host_json: serde_json::Value =
            serde_json::from_slice(&fs::read(&report.host_manifests[0]).unwrap()).unwrap();
        assert_eq!(host_json["name"], HOST_NAME);
        assert_eq!(host_json["path"], binary.to_string_lossy().as_ref());
        assert_eq!(
            host_json["allowed_origins"],
            serde_json::json!([format!("chrome-extension://{BUNDLED_EXTENSION_ID}/")])
        );

        let ext_json: serde_json::Value =
            serde_json::from_slice(&fs::read(&report.external_extensions[0]).unwrap()).unwrap();
        assert_eq!(ext_json["external_update_url"], update_url);

        // Idempotent second run keeps identical contents.
        let second = ensure_installed_in(binary, &root, None, Some(update_url));
        assert_eq!(second, report);

        let _ = fs::remove_dir_all(&root);
    }
}
