//! Microphone audio capture using `cpal`.

use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream, StreamConfig, StreamError};

use crate::VoiceError;

/// Owns a `cpal` input stream on a dedicated thread so `CaptureStream` is `Send + Sync`.
pub struct CaptureStream {
    stop_tx: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
    pub sample_rate: u32,
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        drop(self.stop_tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl CaptureStream {
    pub fn start(
        on_mono: impl FnMut(&[f32]) + Send + 'static,
        on_err: impl FnMut(VoiceError) + Send + 'static,
    ) -> Result<Self, VoiceError> {
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<u32, VoiceError>>(1);
        let (stop_tx, stop_rx) = mpsc::channel::<()>();

        let thread = std::thread::spawn(move || match open_stream(on_mono, on_err) {
            Ok((stream, rate)) => {
                let _ = init_tx.send(Ok(rate));
                let _ = stop_rx.recv();
                drop(stream);
            }
            Err(e) => {
                let _ = init_tx.send(Err(e));
            }
        });

        let sample_rate = init_rx
            .recv()
            .map_err(|_| VoiceError::Engine("audio thread terminated unexpectedly".into()))??;
        Ok(Self { stop_tx: Some(stop_tx), thread: Some(thread), sample_rate })
    }
}

fn open_stream(
    mut on_mono: impl FnMut(&[f32]) + Send + 'static,
    on_err: impl FnMut(VoiceError) + Send + 'static,
) -> Result<(Stream, u32), VoiceError> {
    let host = cpal::default_host();
    let device = host.default_input_device().ok_or(VoiceError::NoMicrophone)?;
    let supported = device
        .default_input_config()
        .map_err(|e| map_cpal_err(&e.to_string()))?;

    let channels = supported.channels() as usize;
    let sample_rate = supported.sample_rate().0;
    let config: StreamConfig = supported.clone().into();
    let err_cb = Arc::new(Mutex::new(on_err));
    let err_fn = {
        let err_cb = err_cb.clone();
        move |err: StreamError| {
            let mapped = match err {
                StreamError::DeviceNotAvailable => VoiceError::NoMicrophone,
                other => map_cpal_err(&other.to_string()),
            };
            if let Ok(mut cb) = err_cb.lock() {
                cb(mapped);
            }
        }
    };

    let stream = match supported.sample_format() {
        SampleFormat::F32 => device.build_input_stream(
            &config,
            move |data: &[f32], _| on_mono(&to_mono_f32(data, channels)),
            err_fn,
            None,
        ),
        SampleFormat::I16 => device.build_input_stream(
            &config,
            move |data: &[i16], _| {
                let f: Vec<f32> = data.iter().map(|&s| s as f32 / i16::MAX as f32).collect();
                on_mono(&to_mono_f32(&f, channels));
            },
            err_fn,
            None,
        ),
        other => return Err(VoiceError::Engine(format!("unsupported sample format: {other:?}"))),
    }
    .map_err(|e| map_cpal_err(&e.to_string()))?;

    stream.play().map_err(|e| map_cpal_err(&e.to_string()))?;
    Ok((stream, sample_rate))
}

fn to_mono_f32(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    interleaved
        .chunks(channels)
        .map(|frame| frame.iter().sum::<f32>() / frame.len() as f32)
        .collect()
}

fn map_cpal_err(msg: &str) -> VoiceError {
    let lower = msg.to_lowercase();
    if lower.contains("permission") || lower.contains("denied") {
        VoiceError::PermissionDenied
    } else if lower.contains("no such device") || lower.contains("disconnected") || lower.contains("not available") {
        VoiceError::NoMicrophone
    } else {
        VoiceError::Engine(msg.to_string())
    }
}
