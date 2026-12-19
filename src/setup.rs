//! `eco setup`: download the pinned models and pick what of the desktop eco
//! is tied into.

use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};
use reqwest::Client;

#[cfg(target_os = "linux")]
use crate::adapters::desktop_hyprland::Hyprland;
#[cfg(windows)]
use crate::adapters::desktop_windows::{OldLoginScript, ToastName};
use crate::adapters::{digest, http};
use crate::config;
use crate::paths;
use crate::ports::DesktopIntegration;

/// A model file eco downloads, pinned by checksum.
struct Model {
    name: &'static str,
    url: &'static str,
    sha256: &'static str,
    file: &'static str,
}

const MODELS: [Model; 3] = [
    // The export with declared input shapes and no nested sample-rate branches:
    // tract cannot type the branches of the default `silero_vad.onnx`.
    Model {
        name: "Silero VAD",
        url: "https://github.com/snakers4/silero-vad/raw/v6.2.3/src/silero_vad/data/silero_vad_op18_ifless.onnx",
        sha256: "7671cd04b004e9076da0d4a7b1a5aec36adf161c39230c1cb94a4fd5db6bbd28",
        file: paths::VAD_MODEL_FILE,
    },
    // WeSpeaker CAM++ trained on VoxCeleb (Apache-2.0), for telling speakers apart.
    Model {
        name: "WeSpeaker CAM++",
        url: "https://huggingface.co/Wespeaker/wespeaker-voxceleb-campplus/resolve/main/voxceleb_CAM%2B%2B.onnx",
        sha256: "b50810498b5bcf5773d086f6993d344476bd0c88b566a41e8d801aaf8461efad",
        file: paths::SPEAKER_MODEL_FILE,
    },
    // pyannote segmentation 3.0 (MIT, CNRS) exported by sherpa-onnx, for
    // overlap-aware speech segmentation.
    Model {
        name: "pyannote segmentation 3.0",
        url: "https://huggingface.co/csukuangfj/sherpa-onnx-pyannote-segmentation-3-0/resolve/main/model.onnx",
        sha256: "220ad67ca923bef2fa91f2390c786097bf305bceb5e261d4af67b38e938e1079",
        file: paths::SEGMENTATION_MODEL_FILE,
    },
];

/// Download each model unless the package ships it or the one in place already
/// has the pinned checksum; with `cleanup`, the on-device cleanup bundle too,
/// and with `local_stt`, the on-device Whisper bundle.
pub async fn run(cleanup: bool, local_stt: bool) -> Result<Vec<String>> {
    let client = http::client(None)?;
    let mut done = Vec::new();
    for model in &MODELS {
        let shipped = paths::shipped_model(model.file);
        let target = paths::downloaded_model(model.file);
        done.push(ensure(&client, model, shipped.as_deref(), &target).await?);
    }
    if cleanup {
        let dir = crate::adapters::cleanup_tract::model_dir();
        done.push(
            crate::adapters::cleanup_tract::install(&client, &dir)
                .await
                .map_err(|failure| anyhow::anyhow!(failure.0))?,
        );
    }
    if local_stt {
        let dir = crate::adapters::stt_local::model_dir();
        done.push(
            crate::adapters::stt_local::install(&client, &dir)
                .await
                .map_err(|failure| anyhow::anyhow!(failure.why))?,
        );
    }
    Ok(done)
}

/// Say that `model` ships at `shipped`, or download it to `target`.
async fn ensure(
    client: &Client,
    model: &Model,
    shipped: Option<&Path>,
    target: &Path,
) -> Result<String> {
    match shipped {
        Some(shipped) => Ok(format!(
            "{} ships with eco: {}",
            model.name,
            shipped.display()
        )),
        None => fetch(client, model.name, model.sha256, model.url, target).await,
    }
}

/// Download `url` to `target` unless `target` already has `sha256`; nothing is
/// written when the download fails or has another checksum, and a crash while
/// writing leaves the old file or none, never half a model.
async fn fetch(
    client: &Client,
    name: &str,
    sha256: &str,
    url: &str,
    target: &Path,
) -> Result<String> {
    if fs::read(target).is_ok_and(|bytes| digest::matches(&bytes, sha256)) {
        return Ok(format!("{} is up to date", target.display()));
    }
    let bytes = client
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    let found = digest::hex(&bytes);
    if found != sha256 {
        bail!("{name} checksum mismatch: {found}");
    }
    fs::create_dir_all(target.parent().context("model path has a parent")?)?;
    config::replace_file(target, &bytes, 0o644)?;
    Ok(format!("saved {}", target.display()))
}

/// What `eco setup` ties eco into: Hyprland, which loads eco's rules.
#[cfg(target_os = "linux")]
pub fn desktop() -> Vec<Box<dyn DesktopIntegration>> {
    vec![Box::new(Hyprland::new(
        paths::hypr_bindings(),
        paths::shipped("hypr/eco.lua"),
    ))]
}

/// What `eco setup` ties eco into: nothing yet on macOS, which it says.
#[cfg(target_os = "macos")]
pub fn desktop() -> Vec<Box<dyn DesktopIntegration>> {
    vec![Box::new(crate::adapters::unsupported::Unsupported)]
}

/// What `eco setup` ties eco into: Windows, which names its notifications
/// "eco" and no longer starts it at login. The installer lists it in the Start
/// menu.
#[cfg(windows)]
pub fn desktop() -> Vec<Box<dyn DesktopIntegration>> {
    vec![
        Box::new(OldLoginScript::new(paths::startup_dir())),
        Box::new(ToastName),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::http::testing::serve_once;

    /// The SHA-256 of `abc`.
    const ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    async fn fetch_from(status: u16, body: &[u8], target: &Path) -> (Result<String>, String) {
        let (base, seen) = serve_once(status, body.to_vec()).await;
        let client = http::client(None).unwrap();
        let done = fetch(
            &client,
            "Test model",
            ABC,
            &format!("{base}/model.onnx"),
            target,
        )
        .await;
        let head = seen.lock().unwrap().head.clone();
        (done, head)
    }

    #[tokio::test]
    async fn a_shipped_model_is_not_downloaded() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("model.onnx");
        let (base, seen) = serve_once(200, b"abc".to_vec()).await;
        let model = Model {
            name: "Test model",
            url: Box::leak(format!("{base}/model.onnx").into_boxed_str()),
            sha256: ABC,
            file: "model.onnx",
        };
        let client = http::client(None).unwrap();
        let shipped = Path::new("share/eco/models/model.onnx");
        let done = ensure(&client, &model, Some(shipped), &target).await;
        assert_eq!(
            done.unwrap(),
            format!("Test model ships with eco: {}", shipped.display())
        );
        assert!(seen.lock().unwrap().head.is_empty());
        assert!(!target.exists());
        let done = ensure(&client, &model, None, &target).await;
        assert_eq!(done.unwrap(), format!("saved {}", target.display()));
    }

    #[test]
    fn digests_are_lowercase_hex() {
        assert_eq!(
            digest::hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[tokio::test]
    async fn a_missing_model_is_downloaded_into_a_new_directory() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("models/model.onnx");
        let (done, head) = fetch_from(200, b"abc", &target).await;
        assert_eq!(done.unwrap(), format!("saved {}", target.display()));
        assert!(head.starts_with("GET /v1/model.onnx "), "{head}");
        assert_eq!(fs::read(&target).unwrap(), b"abc");
    }

    #[tokio::test]
    async fn a_model_with_the_pinned_checksum_is_not_fetched_again() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("model.onnx");
        fs::write(&target, b"abc").unwrap();
        let (done, head) = fetch_from(200, b"abc", &target).await;
        assert_eq!(done.unwrap(), format!("{} is up to date", target.display()));
        assert!(head.is_empty(), "requested {head}");
    }

    #[tokio::test]
    async fn a_model_with_another_checksum_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("model.onnx");
        fs::write(&target, b"old").unwrap();
        let (done, head) = fetch_from(200, b"abc", &target).await;
        assert_eq!(done.unwrap(), format!("saved {}", target.display()));
        assert!(!head.is_empty());
        assert_eq!(fs::read(&target).unwrap(), b"abc");
    }

    #[tokio::test]
    async fn a_download_with_the_wrong_checksum_writes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let missing = directory.path().join("missing.onnx");
        let (done, _) = fetch_from(200, b"evil", &missing).await;
        let error = done.unwrap_err().to_string();
        assert!(
            error.starts_with("Test model checksum mismatch: "),
            "{error}"
        );
        assert!(!missing.exists());

        let kept = directory.path().join("kept.onnx");
        fs::write(&kept, b"old").unwrap();
        let (done, _) = fetch_from(200, b"evil", &kept).await;
        assert!(done.is_err());
        assert_eq!(fs::read(&kept).unwrap(), b"old");
    }

    #[tokio::test]
    async fn an_http_error_is_reported_and_writes_nothing() {
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("model.onnx");
        for status in [404, 500] {
            let (done, _) = fetch_from(status, b"abc", &target).await;
            let error = done.unwrap_err().to_string();
            assert!(error.contains(&status.to_string()), "{error}");
            assert!(!target.exists());
        }
    }
}
