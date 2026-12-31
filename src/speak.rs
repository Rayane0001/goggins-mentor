//! Spoken replies: local Pocket TTS (GGML) with a single unified
//! studio voice state, falling back to Piper via ONNX Runtime when Pocket TTS is not installed.

use std::collections::HashMap;
use std::io::{self, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, anyhow, bail};
use base64::prelude::{BASE64_STANDARD, Engine};
use learn_voice::model::{ModelFile, download_model_from, model_path};
use ort::session::Session;
use ort::value::Tensor;
use regex::Regex;
use serde::Deserialize;
use serde_json::json;

/// Natural expressive flow temperature tuned empirically on 6-layer Q8_0.
const POCKET_TEMPERATURE: f32 = 0.65;
const POCKET_SAMPLE_RATE: u32 = 24_000;

struct PocketServer {
    child: Child,
    port: u16,
    voice: String,
    last_used: Instant,
}

impl Drop for PocketServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn find_pocket_voice(voice_dir: &Path, voices_dir: &Path) -> Option<(PathBuf, bool)> {
    let preferred = voices_dir.join("goggins.safetensors");
    if preferred.is_file() {
        return Some((preferred, true));
    }
    if voices_dir.is_dir() {
        let mut files: Vec<PathBuf> = std::fs::read_dir(voices_dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension().and_then(|e| e.to_str()) == Some("safetensors")
                    && p.file_stem()
                        .and_then(|s| s.to_str())
                        .is_some_and(|s| s.starts_with("goggins"))
            })
            .collect();
        files.sort();
        if let Some(first) = files.into_iter().next() {
            return Some((first, true));
        }
    }
    let data_dir = voice_dir.parent()?;
    for name in ["tts/goggins_ref.wav", "tts/ref.wav"] {
        let candidate = data_dir.join(name);
        if candidate.is_file() {
            return Some((candidate, false));
        }
    }
    None
}

fn pocket_paths(voice_dir: &Path) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let root = voice_dir.join("pocket");
    let bin = root.join("bin/tts-server");
    let model = root.join("model.gguf");
    let voices = root.join("voices");
    if !bin.is_file() || !model.is_file() {
        return None;
    }
    find_pocket_voice(voice_dir, &voices)?;
    Some((bin, model, voices))
}

impl PocketServer {
    fn start(voice_dir: &Path, bin: &Path, model: &Path, voices_dir: &Path) -> anyhow::Result<Self> {
        let (voice_path, is_state) = find_pocket_voice(voice_dir, voices_dir)
            .ok_or_else(|| anyhow!("no Goggins voice state or reference wav found"))?;

        let listener = TcpListener::bind("127.0.0.1:0").context("binding port for tts-server")?;
        let port = listener.local_addr()?.port();
        drop(listener);

        let bin_dir = bin.parent().unwrap_or(bin);
        let ld_path = match std::env::var_os("LD_LIBRARY_PATH") {
            Some(cur) if !cur.is_empty() => {
                format!("{}:{}", bin_dir.display(), Path::new(&cur).display())
            }
            _ => bin_dir.display().to_string(),
        };
        let child = Command::new(bin)
            .args(["--model"])
            .arg(model)
            .args(["--host", "127.0.0.1", "--port"])
            .arg(port.to_string())
            .env("LD_LIBRARY_PATH", ld_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .with_context(|| format!("spawning {}", bin.display()))?;

        let mut server = Self {
            child,
            port,
            voice: "goggins".into(),
            last_used: Instant::now(),
        };

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = server.child.try_wait()? {
                bail!("tts-server exited early with {status}");
            }
            if let Ok((200, _)) = http_call(port, "GET", "/health", None, Duration::from_secs(2)) {
                break;
            }
            if Instant::now() >= deadline {
                bail!("timed out waiting for tts-server /health");
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        let bytes = std::fs::read(&voice_path)?;
        let (field, timeout) = if is_state {
            ("state_b64", Duration::from_secs(15))
        } else {
            ("wav_b64", Duration::from_secs(30))
        };
        let body = json!({
            "name": "goggins",
            field: BASE64_STANDARD.encode(bytes),
        })
        .to_string();
        let (st, resp) = http_call(port, "POST", "/v1/audio/voices", Some(&body), timeout)?;
        if st != 200 {
            bail!(
                "registering voice {} failed (HTTP {st}): {}",
                voice_path.display(),
                String::from_utf8_lossy(&resp).trim()
            );
        }
        server.last_used = Instant::now();
        Ok(server)
    }
}

fn pocket_speech_body(text: &str, voice: &str, format: &str) -> String {
    json!({
        "input": text,
        "voice": voice,
        "response_format": format,
        "temperature": POCKET_TEMPERATURE,
    })
    .to_string()
}

fn send_http_request(
    port: u16,
    method: &str,
    path: &str,
    json_body: Option<&str>,
    write_timeout: Duration,
    read_timeout: Duration,
) -> anyhow::Result<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    let _ = stream.set_read_timeout(Some(read_timeout));
    let _ = stream.set_write_timeout(Some(write_timeout));
    let body = json_body.unwrap_or("");
    let req = if json_body.is_some() {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    } else {
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
    };
    stream.write_all(req.as_bytes())?;
    Ok(stream)
}

const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Incrementally reads HTTP response headers, skipping `100 Continue`, and returns
/// `(status, is_chunked, leftover_body_bytes)`.
fn read_http_head<R: Read>(reader: &mut R) -> anyhow::Result<(u16, bool, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        while let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).into_owned();
            let leftover = buf[pos + 4..].to_vec();
            let status: u16 = head
                .lines()
                .next()
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            if status == 100 {
                buf = leftover;
                continue;
            }
            let is_chunked = head.lines().any(|l| {
                let lower = l.to_ascii_lowercase();
                lower.starts_with("transfer-encoding:") && lower.contains("chunked")
            });
            return Ok((status, is_chunked, leftover));
        }
        if buf.len() >= MAX_HEADER_BYTES {
            bail!("HTTP response headers from tts-server exceeded {MAX_HEADER_BYTES} bytes");
        }
        let n = reader.read(&mut tmp)?;
        if n == 0 {
            bail!("malformed HTTP response from tts-server");
        }
        buf.extend_from_slice(&tmp[..n]);
    }
}

fn http_call(
    port: u16,
    method: &str,
    path: &str,
    json_body: Option<&str>,
    timeout: Duration,
) -> anyhow::Result<(u16, Vec<u8>)> {
    let mut stream = send_http_request(port, method, path, json_body, timeout, timeout)?;
    let (status, is_chunked, leftover) = read_http_head(&mut stream)?;
    let mut body = Cursor::new(leftover).chain(stream);
    let mut payload = Vec::new();
    if is_chunked {
        ChunkedReader::new(&mut body).read_to_end(&mut payload)?;
    } else {
        body.read_to_end(&mut payload)?;
    }
    Ok((status, payload))
}

enum ChunkState {
    ReadingSize,
    ReadingData(usize),
    ReadingDataCrlf,
    Done,
}

/// Incremental HTTP/1.1 `Transfer-Encoding: chunked` decoder handling arbitrary read sizes.
struct ChunkedReader<R: Read> {
    inner: R,
    state: ChunkState,
    line: Vec<u8>,
}

impl<R: Read> ChunkedReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            state: ChunkState::ReadingSize,
            line: Vec::new(),
        }
    }

    fn read_line(&mut self) -> io::Result<Option<String>> {
        let mut byte = [0u8; 1];
        loop {
            match self.inner.read(&mut byte) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated chunked stream from tts-server",
                    ));
                }
                Ok(_) => {
                    self.line.push(byte[0]);
                    if self.line.len() > 4096 {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "chunk header line too long",
                        ));
                    }
                    if self.line.ends_with(b"\n") {
                        let s = String::from_utf8_lossy(&self.line)
                            .trim_end_matches(['\r', '\n'])
                            .to_owned();
                        self.line.clear();
                        return Ok(Some(s));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            match self.state {
                ChunkState::Done => return Ok(0),
                ChunkState::ReadingSize => {
                    let Some(line) = self.read_line()? else {
                        return Ok(0);
                    };
                    let size_s = line.split(';').next().unwrap_or("").trim();
                    let size = usize::from_str_radix(size_s, 16).map_err(|_| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("invalid chunk size from tts-server: {size_s:?}"),
                        )
                    })?;
                    if size == 0 {
                        // Drain optional trailer lines through the terminating blank line.
                        while let Some(trailer) = self.read_line()? {
                            if trailer.is_empty() {
                                break;
                            }
                        }
                        self.state = ChunkState::Done;
                        return Ok(0);
                    }
                    self.state = ChunkState::ReadingData(size);
                }
                ChunkState::ReadingData(rem) => {
                    let take = rem.min(out.len());
                    match self.inner.read(&mut out[..take]) {
                        Ok(0) => {
                            return Err(io::Error::new(
                                io::ErrorKind::UnexpectedEof,
                                "truncated chunk payload from tts-server",
                            ));
                        }
                        Ok(n) => {
                            self.state = if n == rem {
                                ChunkState::ReadingDataCrlf
                            } else {
                                ChunkState::ReadingData(rem - n)
                            };
                            return Ok(n);
                        }
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => return Err(e),
                    }
                }
                ChunkState::ReadingDataCrlf => {
                    let _ = self.read_line()?;
                    self.state = ChunkState::ReadingSize;
                }
            }
        }
    }
}

struct StreamGuard {
    active_streams: Arc<AtomicUsize>,
    pocket: Arc<Mutex<Option<PocketServer>>>,
}

impl StreamGuard {
    fn acquire(
        active_streams: Arc<AtomicUsize>,
        pocket: Arc<Mutex<Option<PocketServer>>>,
    ) -> Self {
        active_streams.fetch_add(1, Ordering::AcqRel);
        Self {
            active_streams,
            pocket,
        }
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.pocket.try_lock()
            && let Some(srv) = guard.as_mut()
        {
            srv.last_used = Instant::now();
        }
        self.active_streams.fetch_sub(1, Ordering::Release);
    }
}

/// Live mono signed 16-bit LE PCM audio stream; dropping it cancels Pocket TTS immediately.
pub struct PcmStream {
    pub sample_rate: u32,
    reader: Box<dyn Read + Send>,
    _guard: Option<StreamGuard>,
}

impl Read for PcmStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader.read(buf)
    }
}

struct ChannelReader {
    rx: std::sync::mpsc::Receiver<io::Result<Vec<u8>>>,
    buf: Vec<u8>,
    pos: usize,
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.buf.len() {
                let n = out.len().min(self.buf.len() - self.pos);
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                return Ok(n);
            }
            match self.rx.recv() {
                Ok(Ok(bytes)) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    self.buf = bytes;
                    self.pos = 0;
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => return Ok(0),
            }
        }
    }
}

/// Trim trailing silence below amplitude 40 beyond a 100 ms natural tail and fade out 6 ms.
pub fn trim_wav_tail(wav_bytes: &[u8]) -> Vec<u8> {
    if wav_bytes.len() < 44 || &wav_bytes[..4] != b"RIFF" || &wav_bytes[8..12] != b"WAVE" {
        return wav_bytes.to_vec();
    }
    let channels = u16::from_le_bytes(wav_bytes[22..24].try_into().unwrap());
    let rate = u32::from_le_bytes(wav_bytes[24..28].try_into().unwrap());
    let bits = u16::from_le_bytes(wav_bytes[34..36].try_into().unwrap());
    if channels != 1 || bits != 16 || rate == 0 {
        return wav_bytes.to_vec();
    }
    let pcm = &wav_bytes[44..];
    let n_samples = pcm.len() / 2;
    if n_samples == 0 {
        return wav_bytes.to_vec();
    }
    let last_loud = (0..n_samples).rev().find(|&i| {
        let s = i16::from_le_bytes([pcm[i * 2], pcm[i * 2 + 1]]);
        s.unsigned_abs() >= 40
    });
    let keep_samples = match last_loud {
        Some(idx) => (idx + 1 + (rate as usize) / 10).min(n_samples),
        None => n_samples,
    };
    let data_len = keep_samples * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(&wav_bytes[..44]);
    out.extend_from_slice(&pcm[..data_len]);

    let fade = ((rate as usize) * 6 / 1000).min(keep_samples);
    if fade > 1 {
        let start = keep_samples - fade;
        for k in 0..fade {
            let idx = 44 + (start + k) * 2;
            let s = i16::from_le_bytes([out[idx], out[idx + 1]]) as f32;
            let gain = ((fade - 1 - k) as f32) / ((fade - 1) as f32);
            let scaled = (s * gain).clamp(i16::MIN as f32, i16::MAX as f32) as i16;
            out[idx..idx + 2].copy_from_slice(&scaled.to_le_bytes());
        }
    }
    let data_u32 = data_len as u32;
    out[4..8].copy_from_slice(&(36 + data_u32).to_le_bytes());
    out[40..44].copy_from_slice(&data_u32.to_le_bytes());
    out
}

/// Concatenate PCM16 mono WAV buffers with `pause_ms` silence between segments.
pub fn join_wav_chunks(chunks: &[Vec<u8>], pause_ms: u32) -> anyhow::Result<Vec<u8>> {
    anyhow::ensure!(!chunks.is_empty(), "no audio chunks to join");
    let first = &chunks[0];
    if first.len() < 44 || &first[..4] != b"RIFF" {
        bail!("invalid WAV chunk header");
    }
    let rate = u32::from_le_bytes(first[24..28].try_into().unwrap());
    let pause_bytes = ((rate as usize) * (pause_ms as usize) / 1000) * 2;
    let mut pcm = Vec::new();
    for (i, w) in chunks.iter().enumerate() {
        if w.len() < 44 || &w[..4] != b"RIFF" {
            bail!("invalid WAV chunk header");
        }
        if i > 0 && pause_bytes > 0 {
            pcm.resize(pcm.len() + pause_bytes, 0);
        }
        pcm.extend_from_slice(&w[44..]);
    }
    let data = pcm.len() as u32;
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    out.extend_from_slice(&pcm);
    Ok(out)
}

/// Piper's "joe" (CC0): the deepest US male voice measured, standing in when Pocket TTS is absent.
const BASE_URL: &str = "https://huggingface.co/rhasspy/piper-voices/resolve/890beba2eedb4aa016bdea94cd4f8b0b47dfd359/en/en_US/joe/medium";
const FILES: &[ModelFile] = &[
    ModelFile {
        local_name: "voice.onnx",
        remote_path: "en_US-joe-medium.onnx",
        sha256: "abf4b998e34045cbd00eaf050de2de620f81ded6eb8b85a24b022a1c2b3f08d2",
        size: 63_221_984,
    },
    ModelFile {
        local_name: "voice.onnx.json",
        remote_path: "en_US-joe-medium.onnx.json",
        sha256: "9b91a652090ffa8a49e36569afa9acc8ead2b3a22a950e8e6ca11914f3e85d56",
        size: 6_284,
    },
];

#[derive(Deserialize)]
struct Config {
    audio: Audio,
    inference: Inference,
    phoneme_id_map: HashMap<String, Vec<i64>>,
}

#[derive(Deserialize)]
struct Audio {
    sample_rate: u32,
}

#[derive(Deserialize)]
struct Inference {
    noise_scale: f32,
    length_scale: f32,
    noise_w: f32,
}

struct Voice {
    session: Session,
    config: Config,
    last_used: Instant,
}

/// The speaking voice, preferring local Pocket TTS and falling back to Piper.
#[derive(Clone, Default)]
pub struct Speaker {
    pocket: Arc<Mutex<Option<PocketServer>>>,
    active_streams: Arc<AtomicUsize>,
    voice: Arc<Mutex<Option<Voice>>>,
    download: Arc<tokio::sync::Mutex<()>>,
}

/// Where the voice files live: learn-voice's installer always names the folder after its own speech model.
fn files_dir(voice_dir: &Path) -> PathBuf {
    model_path(&voice_dir.join("piper"))
}

impl Speaker {
    /// Ensure a speaking backend is ready (no-op when Pocket TTS is installed locally).
    pub async fn ensure(&self, voice_dir: &Path) -> anyhow::Result<()> {
        if pocket_paths(voice_dir).is_some() {
            return Ok(());
        }
        let _one = self.download.lock().await;
        let dir = files_dir(voice_dir);
        if FILES.iter().all(|f| dir.join(f.local_name).is_file()) {
            return Ok(());
        }
        download_model_from(&voice_dir.join("piper"), BASE_URL, FILES, |_| {})
            .await
            .map_err(|e| anyhow!("Could not download the speaking voice: {e}"))
    }

    fn pocket_endpoint(&self, voice_dir: &Path) -> Option<anyhow::Result<(u16, String)>> {
        let (bin, model, voices_dir) = pocket_paths(voice_dir)?;
        let mut guard = self.pocket.lock().unwrap_or_else(PoisonError::into_inner);
        let dead = guard
            .as_mut()
            .is_some_and(|s| s.child.try_wait().ok().flatten().is_some());
        if dead {
            *guard = None;
        }
        if guard.is_none() {
            match PocketServer::start(voice_dir, &bin, &model, &voices_dir) {
                Ok(srv) => *guard = Some(srv),
                Err(e) => return Some(Err(e)),
            }
        }
        let srv = guard.as_mut().expect("pocket started");
        srv.last_used = Instant::now();
        Some(Ok((srv.port, srv.voice.clone())))
    }

    fn invalidate_pocket(&self, port: u16) {
        let mut guard = self.pocket.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.as_ref().is_some_and(|s| s.port == port) {
            *guard = None;
        }
    }

    fn pocket_wav(&self, voice_dir: &Path, text: &str) -> Option<anyhow::Result<Vec<u8>>> {
        let (port, voice) = match self.pocket_endpoint(voice_dir)? {
            Ok(ep) => ep,
            Err(e) => return Some(Err(e)),
        };
        let body = pocket_speech_body(text, &voice, "wav");
        match http_call(
            port,
            "POST",
            "/v1/audio/speech",
            Some(&body),
            Duration::from_secs(60),
        ) {
            Ok((200, resp)) => {
                if let Ok(mut guard) = self.pocket.try_lock()
                    && let Some(srv) = guard.as_mut()
                    && srv.port == port
                {
                    srv.last_used = Instant::now();
                }
                Some(Ok(trim_wav_tail(&resp)))
            }
            Ok((st, resp)) => {
                self.invalidate_pocket(port);
                Some(Err(anyhow!(
                    "tts-server speech failed (HTTP {st}): {}",
                    String::from_utf8_lossy(&resp).trim()
                )))
            }
            Err(e) => {
                self.invalidate_pocket(port);
                Some(Err(e))
            }
        }
    }

    /// Stream `text` continuously as raw mono signed 16-bit LE PCM. Call [`Speaker::ensure`] first.
    pub fn stream_pcm(&self, voice_dir: &Path, text: &str) -> anyhow::Result<PcmStream> {
        if pocket_paths(voice_dir).is_some() {
            let guard = StreamGuard::acquire(self.active_streams.clone(), self.pocket.clone());
            let (port, voice) = self
                .pocket_endpoint(voice_dir)
                .expect("pocket_paths checked above")?;
            let body = pocket_speech_body(text, &voice, "pcm");
            let mut tcp = match send_http_request(
                port,
                "POST",
                "/v1/audio/speech",
                Some(&body),
                Duration::from_secs(15),
                Duration::from_secs(60),
            ) {
                Ok(s) => s,
                Err(e) => {
                    self.invalidate_pocket(port);
                    return Err(e);
                }
            };
            let (status, is_chunked, leftover) = match read_http_head(&mut tcp) {
                Ok(h) => h,
                Err(e) => {
                    self.invalidate_pocket(port);
                    return Err(e);
                }
            };
            let chain = Cursor::new(leftover).chain(tcp);
            if status != 200 {
                self.invalidate_pocket(port);
                let mut err_bytes = Vec::new();
                if is_chunked {
                    let _ = ChunkedReader::new(chain).read_to_end(&mut err_bytes);
                } else {
                    let _ = chain.take(4096).read_to_end(&mut err_bytes);
                }
                bail!(
                    "tts-server speech failed (HTTP {status}): {}",
                    String::from_utf8_lossy(&err_bytes).trim()
                );
            }
            let reader: Box<dyn Read + Send> = if is_chunked {
                Box::new(ChunkedReader::new(chain))
            } else {
                Box::new(chain)
            };
            return Ok(PcmStream {
                sample_rate: POCKET_SAMPLE_RATE,
                reader,
                _guard: Some(guard),
            });
        }

        // Piper fallback: emit synthesized chunks over a bounded channel.
        let chunks = split_script_chunks(text, 450);
        if chunks.is_empty() {
            bail!("text contains no spoken text");
        }
        let rate = {
            let mut guard = self.voice.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.is_none() {
                *guard = Some(load(&files_dir(voice_dir))?);
            }
            guard.as_ref().expect("voice loaded").config.audio.sample_rate
        };
        let voice_arc = self.voice.clone();
        let (tx, rx) = sync_channel::<io::Result<Vec<u8>>>(8);
        std::thread::spawn(move || {
            for (i, chunk) in chunks.iter().enumerate() {
                let res = (|| -> anyhow::Result<Vec<u8>> {
                    let mut guard = voice_arc.lock().unwrap_or_else(PoisonError::into_inner);
                    let voice = guard.as_mut().ok_or_else(|| anyhow!("voice unloaded"))?;
                    let ids = ids(&voice.config.phoneme_id_map, &phonemes(chunk)?)?;
                    let inf = &voice.config.inference;
                    let n = ids.len() as i64;
                    let outputs = voice.session.run(ort::inputs![
                        "input" => Tensor::from_array(([1usize, ids.len()], ids))?,
                        "input_lengths" => Tensor::from_array(([1usize], vec![n]))?,
                        "scales" => Tensor::from_array(([3usize], vec![inf.noise_scale, inf.length_scale, inf.noise_w]))?,
                    ])?;
                    let (_, samples) = outputs[0].try_extract_tensor::<f32>()?;
                    voice.last_used = Instant::now();
                    let pause = if i > 0 { (rate as usize) * 180 / 1000 } else { 0 };
                    let mut bytes = Vec::with_capacity((pause + samples.len()) * 2);
                    bytes.resize(pause * 2, 0);
                    for s in samples {
                        bytes.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
                    }
                    Ok(bytes)
                })();
                match res {
                    Ok(bytes) => {
                        if tx.send(Ok(bytes)).is_err() {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx.send(Err(io::Error::other(format!("{e:#}"))));
                        break;
                    }
                }
            }
        });
        Ok(PcmStream {
            sample_rate: rate,
            reader: Box::new(ChannelReader {
                rx,
                buf: Vec::new(),
                pos: 0,
            }),
            _guard: None,
        })
    }

    /// `text` spoken as a PCM16 mono WAV file. Call [`Speaker::ensure`] first.
    pub fn wav(&self, voice_dir: &Path, text: &str) -> anyhow::Result<Vec<u8>> {
        if let Some(res) = self.pocket_wav(voice_dir, text) {
            return res;
        }
        let mut guard = self.voice.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(load(&files_dir(voice_dir))?);
        }
        let voice = guard.as_mut().expect("voice loaded above");
        let ids = ids(&voice.config.phoneme_id_map, &phonemes(text)?)?;
        let inf = &voice.config.inference;
        let n = ids.len() as i64;
        let outputs = voice.session.run(ort::inputs![
            "input" => Tensor::from_array(([1usize, ids.len()], ids))?,
            "input_lengths" => Tensor::from_array(([1usize], vec![n]))?,
            "scales" => Tensor::from_array(([3usize], vec![inf.noise_scale, inf.length_scale, inf.noise_w]))?,
        ])?;
        let (_, samples) = outputs[0].try_extract_tensor::<f32>()?;
        let out = wav(samples, voice.config.audio.sample_rate);
        voice.last_used = Instant::now();
        Ok(out)
    }

    /// Synthesize a multi-sentence script into a single PCM16 mono WAV with natural paragraph pauses.
    pub fn wav_script(&self, voice_dir: &Path, script: &str) -> anyhow::Result<Vec<u8>> {
        if pocket_paths(voice_dir).is_some() {
            let chunks = split_script_chunks(script, 900);
            if chunks.is_empty() {
                bail!("script contains no spoken text");
            }
            let mut wavs = Vec::with_capacity(chunks.len());
            for chunk in &chunks {
                let res = self
                    .pocket_wav(voice_dir, chunk)
                    .expect("pocket_paths checked above")?;
                wavs.push(res);
            }
            return join_wav_chunks(&wavs, 180);
        }
        let chunks = split_script_chunks(script, 450);
        if chunks.is_empty() {
            bail!("script contains no spoken text");
        }
        let mut guard = self.voice.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(load(&files_dir(voice_dir))?);
        }
        let voice = guard.as_mut().expect("voice loaded above");
        let rate = voice.config.audio.sample_rate;
        let pause = (rate as usize) / 4;
        let mut all_samples: Vec<f32> = Vec::new();
        for (i, chunk) in chunks.iter().enumerate() {
            let ids = ids(&voice.config.phoneme_id_map, &phonemes(chunk)?)?;
            let inf = &voice.config.inference;
            let n = ids.len() as i64;
            let outputs = voice.session.run(ort::inputs![
                "input" => Tensor::from_array(([1usize, ids.len()], ids))?,
                "input_lengths" => Tensor::from_array(([1usize], vec![n]))?,
                "scales" => Tensor::from_array(([3usize], vec![inf.noise_scale, inf.length_scale, inf.noise_w]))?,
            ])?;
            let (_, samples) = outputs[0].try_extract_tensor::<f32>()?;
            if i > 0 {
                all_samples.resize(all_samples.len() + pause, 0.0);
            }
            all_samples.extend_from_slice(samples);
        }
        voice.last_used = Instant::now();
        Ok(wav(&all_samples, rate))
    }

    /// Drops loaded speaking engines if idle for at least `idle`, not busy, and no stream is active.
    pub fn unload_if_idle(&self, idle: Duration) -> bool {
        let mut unloaded = false;
        if self.active_streams.load(Ordering::Acquire) == 0
            && let Ok(mut pguard) = self.pocket.try_lock()
            && pguard.as_ref().is_some_and(|s| s.last_used.elapsed() >= idle)
        {
            let dropped = pguard.take();
            drop(pguard);
            drop(dropped);
            unloaded = true;
        }
        if let Ok(mut guard) = self.voice.try_lock()
            && guard.as_ref().is_some_and(|v| v.last_used.elapsed() >= idle)
        {
            let dropped = guard.take();
            drop(guard);
            drop(dropped);
            unloaded = true;
        }
        unloaded
    }
}

fn load(dir: &Path) -> anyhow::Result<Voice> {
    let json = std::fs::read_to_string(dir.join("voice.onnx.json"))
        .context("The speaking voice is not installed")?;
    let config = serde_json::from_str(&json).context("reading the speaking voice's settings")?;
    let session = Session::builder()?
        .with_intra_threads(2)
        .and_then(|b| b.with_inter_threads(1))
        .and_then(|b| b.with_intra_op_spinning(false))
        .and_then(|b| b.with_inter_op_spinning(false))
        .map_err(|e| anyhow!("configuring the speaking voice: {e}"))?
        .commit_from_file(dir.join("voice.onnx"))
        .context("loading the speaking voice")?;
    Ok(Voice {
        session,
        config,
        last_used: Instant::now(),
    })
}

/// Phonemes of `text`, clause by clause so the punctuation that shapes the speech stays in.
fn phonemes(text: &str) -> anyhow::Result<String> {
    static CLAUSE: OnceLock<Regex> = OnceLock::new();
    let clause = CLAUSE.get_or_init(|| Regex::new(r"([^.,!?;:]*)([.,!?;:]*)").unwrap());
    let mut out = String::new();
    for c in clause.captures_iter(text) {
        let words = c[1].trim();
        if !words.is_empty() {
            let run = Command::new("espeak-ng")
                .args(["-q", "--ipa", "-v", "en-us", "--", words])
                .output()
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => {
                        anyhow!("Speaking needs espeak-ng on the computer that runs Goggins. Install the espeak-ng package.")
                    }
                    _ => anyhow!("Could not run espeak-ng: {e}"),
                })?;
            if !run.status.success() {
                bail!(
                    "espeak-ng failed: {}",
                    String::from_utf8_lossy(&run.stderr).trim()
                );
            }
            let ipa = String::from_utf8_lossy(&run.stdout);
            out.push_str(&ipa.split_whitespace().collect::<Vec<_>>().join(" "));
        }
        if let Some(p) = c[2].chars().next() {
            out.push(p);
            out.push(' ');
        }
    }
    Ok(out.trim_end().to_owned())
}

/// Piper's input: start, then each known phoneme followed by the pad, then end.
fn ids(map: &HashMap<String, Vec<i64>>, phonemes: &str) -> anyhow::Result<Vec<i64>> {
    let id = |k: &str| {
        map.get(k)
            .with_context(|| format!("voice settings lack {k:?}"))
    };
    let mut out = id("^")?.clone();
    let pad = id("_")?;
    out.extend(pad);
    for c in phonemes.chars() {
        if let Some(i) = map.get(c.encode_utf8(&mut [0; 4]) as &str) {
            out.extend(i);
            out.extend(pad);
        }
    }
    out.extend(id("$")?);
    Ok(out)
}

/// Split a Markdown script into speakable chunks of at most `max_chars` characters.
pub fn split_script_chunks(script: &str, max_chars: usize) -> Vec<String> {
    let mut plain_lines = Vec::new();
    let mut in_fence = false;
    for line in script.lines() {
        let t = line.trim();
        if t.starts_with("```") || t.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence || t.is_empty() {
            continue;
        }
        let stripped = t
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '>', ' '])
            .replace(['*', '`', '_'], "");
        if stripped.chars().any(char::is_alphanumeric) {
            plain_lines.push(stripped);
        }
    }
    let joined = plain_lines.join(" ");
    let mut chunks = Vec::new();
    let mut cur = String::new();
    for sentence in joined.split_inclusive(['.', '!', '?', '\n']) {
        let s = sentence.trim();
        if s.is_empty() {
            continue;
        }
        if s.chars().count() > max_chars {
            if !cur.is_empty() {
                chunks.push(std::mem::take(&mut cur));
            }
            let mut piece = String::new();
            for word in s.split_whitespace() {
                if !piece.is_empty() && piece.chars().count() + word.len() + 1 > max_chars {
                    chunks.push(std::mem::take(&mut piece));
                }
                if !piece.is_empty() {
                    piece.push(' ');
                }
                piece.push_str(word);
            }
            if !piece.is_empty() {
                chunks.push(piece);
            }
            continue;
        }
        if !cur.is_empty() && cur.chars().count() + s.chars().count() + 1 > max_chars {
            chunks.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(s);
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

/// PCM16 mono WAV bytes.
fn wav(samples: &[f32], rate: u32) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    for part in [b"RIFF".as_slice(), &(36 + data).to_le_bytes(), b"WAVEfmt "] {
        out.extend(part);
    }
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    for s in samples {
        out.extend(((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_pad_each_known_phoneme_and_skip_unknown() {
        let map: HashMap<String, Vec<i64>> = [("^", 1), ("$", 2), ("_", 0), ("a", 5), (".", 10)]
            .map(|(k, v)| (k.into(), vec![v]))
            .into();
        assert_eq!(ids(&map, "a?.").unwrap(), [1, 0, 5, 0, 10, 0, 2]);
    }

    #[test]
    fn wav_header_matches_samples() {
        let w = wav(&[0.0, 1.0, -2.0], 22_050);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 6);
        assert_eq!(&w[44..], [0, 0, 0xff, 0x7f, 0x01, 0x80]);
    }

    #[test]
    fn phonemes_keep_clause_punctuation() {
        let p = phonemes("Stay hard. Now, get up!").unwrap();
        assert!(
            p.contains(". ") && p.contains(", ") && p.ends_with('!'),
            "{p}"
        );
        assert!(!p.contains("  "), "{p}");
    }

    /// Needs the voice files from the benchmark: /tmp/kbench/data/en_US-joe-medium.onnx(.json).
    #[test]
    #[ignore]
    fn speaks_with_the_real_voice() {
        let voice_dir = tempfile::tempdir().unwrap();
        let dir = files_dir(voice_dir.path());
        std::fs::create_dir_all(&dir).unwrap();
        for (from, to) in [
            ("en_US-joe-medium.onnx", "voice.onnx"),
            ("en_US-joe-medium.onnx.json", "voice.onnx.json"),
        ] {
            std::fs::copy(Path::new("/tmp/kbench/data").join(from), dir.join(to)).unwrap();
        }
        let w = Speaker::default()
            .wav(voice_dir.path(), "Get up. The run happens at six.")
            .unwrap();
        let seconds = (w.len() - 44) as f64 / 2.0 / 22_050.0;
        assert!((1.0..6.0).contains(&seconds), "{seconds}s");
    }

    #[test]
    fn unload_if_idle_noop_when_empty() {
        assert!(!Speaker::default().unload_if_idle(Duration::ZERO));
    }

    #[test]
    fn unload_if_idle_respects_active_streams() {
        let speaker = Speaker::default();
        let child = Command::new("sleep").arg("5").spawn().unwrap();
        *speaker.pocket.lock().unwrap() = Some(PocketServer {
            child,
            port: 1,
            voice: "goggins".into(),
            last_used: Instant::now() - Duration::from_secs(600),
        });
        let guard = StreamGuard::acquire(speaker.active_streams.clone(), speaker.pocket.clone());
        assert!(!speaker.unload_if_idle(Duration::ZERO));
        drop(guard);
        assert!(speaker.unload_if_idle(Duration::ZERO));
    }

    #[test]
    fn chunked_reader_handles_small_reads_and_extensions() {
        let raw = b"5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\nX-End: ok\r\n\r\n";
        let mut reader = ChunkedReader::new(Cursor::new(raw.as_slice()));
        let mut out = Vec::new();
        let mut buf = [0u8; 2];
        loop {
            let n = reader.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
        }
        assert_eq!(out, b"hello world");
    }

    #[test]
    fn chunked_reader_errors_on_truncation() {
        let raw = b"5\r\nhel";
        let mut reader = ChunkedReader::new(Cursor::new(raw.as_slice()));
        let mut out = Vec::new();
        assert!(reader.read_to_end(&mut out).is_err());
    }

    #[test]
    fn trim_wav_tail_preserves_header_and_speech() {
        let mut samples = vec![0.5f32; 100];
        samples.extend(vec![0.0f32; 10_000]);
        let full = wav(&samples, 1_000);
        let trimmed = trim_wav_tail(&full);
        assert_eq!(&trimmed[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(trimmed[24..28].try_into().unwrap()), 1_000);
        let data_len = u32::from_le_bytes(trimmed[40..44].try_into().unwrap()) as usize;
        assert_eq!(data_len, (100 + 100) * 2);
        assert_eq!(trimmed.len(), 44 + data_len);
        assert_eq!(
            u32::from_le_bytes(trimmed[4..8].try_into().unwrap()) as usize,
            36 + data_len
        );
        // Very last sample faded cleanly to zero.
        let last = i16::from_le_bytes([trimmed[trimmed.len() - 2], trimmed[trimmed.len() - 1]]);
        assert_eq!(last, 0);
    }

    #[test]
    fn join_wav_chunks_inserts_pause() {
        let a = wav(&[0.5, 0.5], 24_000);
        let b = wav(&[-0.5, -0.5], 24_000);
        let joined = join_wav_chunks(&[a, b], 100).unwrap();
        assert_eq!(&joined[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(joined[24..28].try_into().unwrap()), 24_000);
        let expected_samples = 2 + 2_400 + 2;
        assert_eq!(
            u32::from_le_bytes(joined[40..44].try_into().unwrap()),
            (expected_samples * 2) as u32
        );
    }
}
