use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Instant;

use learn_voice::model::{
    active_model_path, download_model_from, legacy_model_path, model_path, model_status, ModelFile,
    LEGACY_SHA_FILE, MODEL_COMMIT, MODEL_FILES,
};
use learn_voice::{download_model, ModelStatus, ParakeetTranscriber, Transcriber, VoiceError};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

struct MockSpec {
    files: Vec<ModelFile>,
    payloads: HashMap<&'static str, Vec<u8>>,
}

fn sha_hex(data: &[u8]) -> &'static str {
    let hex = format!("{:x}", Sha256::digest(data));
    Box::leak(hex.into_boxed_str())
}

fn build_mock_spec(bad_hash_on_second: bool) -> MockSpec {
    let entries: &[(&'static str, &'static str, &[u8])] = &[
        ("encoder-model.int8.onnx", "int8/encoder-model.int8.onnx", b"enc"),
        ("decoder_joint-model.int8.onnx", "int8/decoder_joint-model.int8.onnx", b"dec"),
        ("nemo128.onnx", "nemo128.onnx", b"nemo"),
        ("vocab.txt", "vocab.txt", b"<blk>\n"),
        ("config.json", "config.json", b"{}"),
    ];
    let mut files = Vec::new();
    let mut payloads = HashMap::new();
    for (idx, (local_name, remote_path, data)) in entries.iter().enumerate() {
        let hash = if bad_hash_on_second && idx == 1 {
            Box::leak("f".repeat(64).into_boxed_str())
        } else {
            sha_hex(data)
        };
        files.push(ModelFile { local_name, remote_path, sha256: hash, size: data.len() as u64 });
        payloads.insert(*remote_path, data.to_vec());
    }
    MockSpec { files, payloads }
}

fn spawn_file_server(
    routes: HashMap<String, (u16, Vec<u8>)>,
    expected_requests: usize,
) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = thread::spawn(move || {
        for _ in 0..expected_requests {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/");
            let (status, body) = routes.get(path).cloned().unwrap_or((404, b"not found".to_vec()));
            let reason = if status == 200 { "OK" } else { "Error" };
            let head = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (format!("http://{addr}"), handle)
}

fn seed_legacy_v3(dir: &Path) {
    let legacy = legacy_model_path(dir);
    fs::create_dir_all(&legacy).unwrap();
    for name in ["encoder-model.int8.onnx", "decoder_joint-model.int8.onnx", "nemo128.onnx", "vocab.txt"] {
        fs::write(legacy.join(name), b"v3").unwrap();
    }
    fs::write(dir.join(LEGACY_SHA_FILE), "oldsha").unwrap();
}

fn assert_no_temp_files(dir: &Path) {
    let left: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(left.is_empty(), "leftover temp entries: {left:?}");
}

#[test]
fn missing_model_reports_missing() {
    let dir = TempDir::new().unwrap();
    assert_eq!(model_status(dir.path()), ModelStatus::Missing);
    assert!(active_model_path(dir.path()).is_none());
}

#[test]
fn legacy_v3_reports_upgrade_available_and_remains_usable() {
    let dir = TempDir::new().unwrap();
    seed_legacy_v3(dir.path());
    assert_eq!(model_status(dir.path()), ModelStatus::UpgradeAvailable);
    assert_eq!(active_model_path(dir.path()), Some(legacy_model_path(dir.path())));
}

#[test]
fn manifest_pins_full_commit_and_all_five_files() {
    assert_eq!(MODEL_COMMIT.len(), 40);
    assert_eq!(MODEL_FILES.len(), 5);
    assert!(MODEL_FILES.iter().all(|f| f.sha256.len() == 64 && f.size > 0));
}

#[tokio::test]
async fn checksum_mismatch_rejected_over_http() {
    let dir = TempDir::new().unwrap();
    let spec = build_mock_spec(true);
    let routes = spec.payloads.iter().map(|(k, v)| (format!("/{k}"), (200, v.clone()))).collect();
    let (url, srv) = spawn_file_server(routes, 2);

    let err = download_model_from(dir.path(), &url, &spec.files, |_| {}).await.unwrap_err();
    assert!(matches!(err, VoiceError::ChecksumMismatch));
    assert_eq!(model_status(dir.path()), ModelStatus::Missing);
    assert!(!model_path(dir.path()).exists());
    assert_no_temp_files(dir.path());
    srv.join().unwrap();
}

#[tokio::test]
async fn atomic_install_succeeds_and_removes_legacy_v3() {
    let dir = TempDir::new().unwrap();
    seed_legacy_v3(dir.path());
    let spec = build_mock_spec(false);
    let routes = spec.payloads.iter().map(|(k, v)| (format!("/{k}"), (200, v.clone()))).collect();
    let (url, srv) = spawn_file_server(routes, spec.files.len());

    let mut progress = Vec::new();
    download_model_from(dir.path(), &url, &spec.files, |pct| progress.push(pct)).await.unwrap();

    assert_eq!(model_status(dir.path()), ModelStatus::Ready);
    assert_eq!(active_model_path(dir.path()), Some(model_path(dir.path())));
    assert_eq!(progress.first().copied(), Some(0));
    assert_eq!(progress.last().copied(), Some(100));
    for f in &spec.files {
        assert!(model_path(dir.path()).join(f.local_name).is_file());
    }
    assert!(!legacy_model_path(dir.path()).exists(), "legacy v3 folder should be removed");
    assert!(!dir.path().join(LEGACY_SHA_FILE).exists(), "legacy sha file should be removed");
    assert_no_temp_files(dir.path());
    srv.join().unwrap();
}

#[tokio::test]
async fn failed_upgrade_keeps_legacy_v3_and_can_be_retried() {
    let dir = TempDir::new().unwrap();
    seed_legacy_v3(dir.path());
    let spec = build_mock_spec(false);

    let mut fail_routes: HashMap<String, (u16, Vec<u8>)> =
        spec.payloads.iter().map(|(k, v)| (format!("/{k}"), (200, v.clone()))).collect();
    fail_routes.insert("/int8/decoder_joint-model.int8.onnx".into(), (500, b"err".to_vec()));
    let (fail_url, fail_srv) = spawn_file_server(fail_routes, 2);

    let err = download_model_from(dir.path(), &fail_url, &spec.files, |_| {}).await.unwrap_err();
    assert!(matches!(err, VoiceError::Download(ref msg) if msg.contains("HTTP 500")));
    assert_eq!(model_status(dir.path()), ModelStatus::UpgradeAvailable);
    assert!(legacy_model_path(dir.path()).is_dir());
    assert!(!model_path(dir.path()).exists());
    assert_no_temp_files(dir.path());
    fail_srv.join().unwrap();

    let ok_routes = spec.payloads.iter().map(|(k, v)| (format!("/{k}"), (200, v.clone()))).collect();
    let (ok_url, ok_srv) = spawn_file_server(ok_routes, spec.files.len());
    download_model_from(dir.path(), &ok_url, &spec.files, |_| {}).await.unwrap();
    assert_eq!(model_status(dir.path()), ModelStatus::Ready);
    assert!(!legacy_model_path(dir.path()).exists());
    assert_no_temp_files(dir.path());
    ok_srv.join().unwrap();
}

#[test]
fn download_future_is_send() {
    fn assert_send<F: Send>(_: F) {}
    assert_send(download_model(Path::new("/tmp/nonexistent-voice-check"), |_| {}));
}

fn default_app_voice_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("LEARN_VOICE_MODEL_DIR") {
        return PathBuf::from(p);
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap()).join(".local/share"));
    base.join("dev.learnapp.desktop").join("voice-model")
}

#[tokio::test]
#[ignore = "requires downloaded Parakeet Ultra int8 model"]
async fn transcribe_wav_fixture_with_real_model() {
    let dir = default_app_voice_dir();
    if !matches!(model_status(&dir), ModelStatus::Ready) {
        let mut last = 255;
        download_model(&dir, |pct| {
            if pct != last && (pct % 10 == 0 || pct >= 95) {
                println!("download progress: {pct}%");
                last = pct;
            }
        })
        .await
        .expect("real model download");
    }
    assert_eq!(model_status(&dir), ModelStatus::Ready);

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample.wav");
    assert!(fs::metadata(&fixture).unwrap().len() < 200 * 1024);
    let samples = transcribe_rs::audio::read_wav_samples(&fixture).unwrap();

    let mut transcriber = ParakeetTranscriber::load(&dir).expect("load Parakeet Ultra");
    let t0 = Instant::now();
    let text = transcriber.transcribe(&samples, &[]).expect("transcribe fixture");
    let elapsed = t0.elapsed();

    println!("measured transcription time: {:.3}s, text: {:?}", elapsed.as_secs_f64(), text);
    assert!(!text.is_empty(), "expected non-empty transcription");
    let lower = text.to_lowercase();
    assert!(lower.contains("binary") && lower.contains("search"), "unexpected transcript: {text:?}");
}
