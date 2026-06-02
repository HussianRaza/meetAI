//! System ("other party") audio capture.
//!
//! Linux:   PulseAudio/PipeWire monitor source — cpal ALSA monitor first,
//!          `parec` subprocess fallback for PipeWire-pulse (Arch default).
//! Windows: WASAPI loopback on the default render device.
//! Other:   unsupported — reports `system-audio-status { ok: false }`.
//!
//! All backends share the `capture_loop(tx, stop, app)` contract: they run on a
//! dedicated `std::thread`, send `(AudioSource::System, Vec<f32>, sample_rate)`
//! into the pipeline (which resamples to 16 kHz), and block until `stop` is set.
//! Each backend emits `system-audio-status` exactly once so the UI can warn the
//! user when only the microphone is being captured.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tauri::Emitter;
use tokio::sync::mpsc;

use super::AudioSource;

#[derive(Clone, serde::Serialize)]
struct SystemAudioStatus {
    ok: bool,
    backend: String, // "wasapi" | "cpal" | "parec" | "none"
    detail: String,
}

fn emit_status(app: &tauri::AppHandle, ok: bool, backend: &str, detail: &str) {
    let _ = app.emit(
        "system-audio-status",
        SystemAudioStatus {
            ok,
            backend: backend.to_string(),
            detail: detail.to_string(),
        },
    );
}

/// Run on a dedicated std::thread. Blocks until `stop` is set.
pub fn capture_loop(
    tx: mpsc::Sender<(AudioSource, Vec<f32>, u32)>,
    stop: Arc<AtomicBool>,
    app: tauri::AppHandle,
) {
    #[cfg(target_os = "linux")]
    linux::capture_loop(tx, stop, app);

    #[cfg(target_os = "windows")]
    windows_loopback::capture_loop(tx, stop, app);

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (tx, stop);
        emit_status(
            &app,
            false,
            "none",
            "System audio capture is not supported on this platform; only your microphone is recorded.",
        );
    }
}

// ── Linux: PulseAudio/PipeWire ──────────────────────────────────────────────────

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use std::io::Read;
    use std::process::{Command, Stdio};

    pub fn capture_loop(
        tx: mpsc::Sender<(AudioSource, Vec<f32>, u32)>,
        stop: Arc<AtomicBool>,
        app: tauri::AppHandle,
    ) {
        if let Some(device) = find_monitor_device() {
            capture_via_cpal(device, tx, stop, app);
        } else {
            capture_via_parec(tx, stop, app);
        }
    }

    fn find_monitor_device() -> Option<cpal::Device> {
        let host = cpal::default_host();
        host.input_devices().ok()?.find(|d| {
            d.name()
                .map(|n| n.to_lowercase().contains("monitor"))
                .unwrap_or(false)
        })
    }

    fn capture_via_cpal(
        device: cpal::Device,
        tx: mpsc::Sender<(AudioSource, Vec<f32>, u32)>,
        stop: Arc<AtomicBool>,
        app: tauri::AppHandle,
    ) {
        let name = device.name().unwrap_or_default();
        let config = match device.default_input_config() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[system] config error for {name}: {e}");
                emit_status(&app, false, "none", &format!("Monitor device error: {e}"));
                return;
            }
        };

        let sample_rate = config.sample_rate().0;
        let channels = config.channels() as usize;

        let build_result = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                let tx2 = tx.clone();
                let stop2 = stop.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[f32], _| {
                        if stop2.load(Ordering::Relaxed) {
                            return;
                        }
                        let _ = tx2.try_send((
                            AudioSource::System,
                            super::super::to_mono(data, channels),
                            sample_rate,
                        ));
                    },
                    |e| eprintln!("[system/cpal] stream error: {e}"),
                    None,
                )
            }
            cpal::SampleFormat::I16 => {
                let tx2 = tx.clone();
                let stop2 = stop.clone();
                device.build_input_stream(
                    &config.into(),
                    move |data: &[i16], _| {
                        if stop2.load(Ordering::Relaxed) {
                            return;
                        }
                        let f32s: Vec<f32> =
                            data.iter().map(|&s| s as f32 / 32_768.0).collect();
                        let _ = tx2.try_send((
                            AudioSource::System,
                            super::super::to_mono(&f32s, channels),
                            sample_rate,
                        ));
                    },
                    |e| eprintln!("[system/cpal] stream error: {e}"),
                    None,
                )
            }
            fmt => {
                eprintln!("[system/cpal] unsupported sample format: {fmt:?}");
                emit_status(
                    &app,
                    false,
                    "none",
                    &format!("Unsupported monitor sample format: {fmt:?}"),
                );
                return;
            }
        };

        let stream = match build_result {
            Ok(s) => s,
            Err(e) => {
                eprintln!("[system/cpal] build stream error: {e}");
                emit_status(&app, false, "none", &format!("Monitor stream error: {e}"));
                return;
            }
        };
        if let Err(e) = stream.play() {
            eprintln!("[system/cpal] play error: {e}");
            emit_status(&app, false, "none", &format!("Monitor stream error: {e}"));
            return;
        }

        eprintln!("[system/cpal] capturing monitor '{name}' at {sample_rate}Hz, {channels}ch");
        emit_status(&app, true, "cpal", &format!("Capturing system audio from '{name}'."));

        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        eprintln!("[system/cpal] capture stopped");
    }

    /// Return the monitor source for the active default sink (follows BT/HDMI/etc.).
    fn default_sink_monitor() -> Option<String> {
        let out = Command::new("pactl").args(["info"]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let sink = text
            .lines()
            .find(|l| l.starts_with("Default Sink:"))?
            .split_once(':')?
            .1
            .trim()
            .to_owned();
        if sink.is_empty() {
            None
        } else {
            Some(format!("{sink}.monitor"))
        }
    }

    fn find_pa_monitor() -> Option<String> {
        if let Some(m) = default_sink_monitor() {
            return Some(m);
        }
        let out = Command::new("pactl")
            .args(["list", "sources", "short"])
            .output()
            .ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        text.lines()
            .filter(|l| l.contains("monitor"))
            .filter_map(|l| l.split_whitespace().nth(1).map(str::to_owned))
            .next()
    }

    fn capture_via_parec(
        tx: mpsc::Sender<(AudioSource, Vec<f32>, u32)>,
        stop: Arc<AtomicBool>,
        app: tauri::AppHandle,
    ) {
        let monitor = match find_pa_monitor() {
            Some(m) => m,
            None => {
                eprintln!("[system/parec] no monitor source found via pactl");
                emit_status(
                    &app,
                    false,
                    "none",
                    "No system-audio monitor found (PulseAudio/PipeWire). Only your microphone is recorded.",
                );
                return;
            }
        };

        eprintln!("[system/parec] capturing from {monitor}");

        let mut child = match Command::new("parec")
            .args([
                "--device",
                &monitor,
                "--format=float32le",
                "--rate=16000",
                "--channels=1",
                "--latency-msec=50",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                eprintln!("[system/parec] failed to spawn: {e}");
                emit_status(
                    &app,
                    false,
                    "none",
                    "`parec` not available — system audio cannot be captured. Only your microphone is recorded.",
                );
                return;
            }
        };

        let mut stdout = match child.stdout.take() {
            Some(s) => s,
            None => {
                eprintln!("[system/parec] no stdout handle");
                let _ = child.kill();
                emit_status(&app, false, "none", "System-audio capture failed to start.");
                return;
            }
        };

        emit_status(&app, true, "parec", &format!("Capturing system audio from {monitor}."));

        // 4096 bytes = 1024 f32 samples = 64 ms at 16 kHz mono
        let mut buf = vec![0u8; 4096];

        loop {
            if stop.load(Ordering::Relaxed) {
                let _ = child.kill();
                break;
            }

            match stdout.read(&mut buf) {
                Ok(0) => {
                    eprintln!("[system/parec] EOF");
                    break;
                }
                Ok(n) => {
                    let n_aligned = n & !3; // round down to multiple of 4
                    if n_aligned == 0 {
                        continue;
                    }
                    let samples: Vec<f32> = buf[..n_aligned]
                        .chunks_exact(4)
                        .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                        .collect();
                    let _ = tx.try_send((AudioSource::System, samples, 16000));
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    eprintln!("[system/parec] read error: {e}");
                    break;
                }
            }
        }

        let _ = child.wait();
        eprintln!("[system/parec] capture stopped");
    }
}

// ── Windows: WASAPI loopback ────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
mod windows_loopback {
    use super::*;
    use std::collections::VecDeque;
    use wasapi::{
        get_default_device, initialize_mta, Direction, SampleType, ShareMode,
    };

    pub fn capture_loop(
        tx: mpsc::Sender<(AudioSource, Vec<f32>, u32)>,
        stop: Arc<AtomicBool>,
        app: tauri::AppHandle,
    ) {
        if let Err(e) = run(&tx, &stop, &app) {
            eprintln!("[system/wasapi] {e}");
            emit_status(
                &app,
                false,
                "none",
                &format!("System audio (WASAPI loopback) unavailable: {e}. Only your microphone is recorded."),
            );
        }
        eprintln!("[system/wasapi] capture stopped");
    }

    fn run(
        tx: &mpsc::Sender<(AudioSource, Vec<f32>, u32)>,
        stop: &Arc<AtomicBool>,
        app: &tauri::AppHandle,
    ) -> Result<(), String> {
        // COM must be initialised on this capture thread. Ignore the result:
        // a failure here surfaces as an error on the first WASAPI call below.
        let _ = initialize_mta();

        // Loopback captures the audio rendered to the default output device.
        let device =
            get_default_device(&Direction::Render).map_err(|e| format!("no render device: {e}"))?;
        let mut audio_client = device
            .get_iaudioclient()
            .map_err(|e| format!("get_iaudioclient: {e}"))?;

        let format = audio_client
            .get_mixformat()
            .map_err(|e| format!("get_mixformat: {e}"))?;

        let sample_rate = format.get_samplespersec();
        let channels = format.get_nchannels() as usize;
        let block_align = format.get_blockalign() as usize;
        let sample_type = format.get_subformat().map_err(|e| format!("subformat: {e}"))?;
        let bits = format.get_bitspersample();

        let (_def_time, min_time) = audio_client
            .get_periods()
            .map_err(|e| format!("get_periods: {e}"))?;

        // Last arg `true` => loopback capture.
        audio_client
            .initialize_client(
                &format,
                min_time,
                &Direction::Capture,
                &ShareMode::Shared,
                true,
            )
            .map_err(|e| format!("initialize_client: {e}"))?;

        let h_event = audio_client
            .set_get_eventhandle()
            .map_err(|e| format!("set_get_eventhandle: {e}"))?;
        let capture_client = audio_client
            .get_audiocaptureclient()
            .map_err(|e| format!("get_audiocaptureclient: {e}"))?;

        audio_client
            .start_stream()
            .map_err(|e| format!("start_stream: {e}"))?;

        eprintln!(
            "[system/wasapi] loopback at {sample_rate}Hz, {channels}ch, {bits}bit, {sample_type:?}"
        );
        emit_status(app, true, "wasapi", "Capturing system audio via WASAPI loopback.");

        let mut queue: VecDeque<u8> = VecDeque::new();

        while !stop.load(Ordering::Relaxed) {
            capture_client
                .read_from_device_to_deque(&mut queue)
                .map_err(|e| format!("read: {e}"))?;

            if queue.len() >= block_align {
                let frames = queue.len() / block_align;
                let bytes: Vec<u8> = queue.drain(..frames * block_align).collect();
                let mono = bytes_to_mono(&bytes, channels, bits, &sample_type);
                if !mono.is_empty() {
                    let _ = tx.try_send((AudioSource::System, mono, sample_rate));
                }
            }

            // Wake on the next buffer period; bounded so we stay responsive to `stop`.
            if h_event.wait_for_event(200).is_err() {
                // timeout — loop and re-check stop
            }
        }

        let _ = audio_client.stop_stream();
        Ok(())
    }

    /// Convert interleaved WASAPI bytes (f32 or i16) to mono f32 in [-1, 1].
    fn bytes_to_mono(
        bytes: &[u8],
        channels: usize,
        bits: u16,
        sample_type: &SampleType,
    ) -> Vec<f32> {
        if channels == 0 {
            return Vec::new();
        }
        let samples: Vec<f32> = match (sample_type, bits) {
            (SampleType::Float, 32) => bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect(),
            (SampleType::Int, 16) => bytes
                .chunks_exact(2)
                .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32_768.0)
                .collect(),
            (SampleType::Int, 32) => bytes
                .chunks_exact(4)
                .map(|b| {
                    i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0
                })
                .collect(),
            _ => return Vec::new(),
        };
        super::super::to_mono(&samples, channels)
    }
}
