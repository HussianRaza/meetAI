use anyhow::Result;
use serde::Serialize;
use sqlx::SqlitePool;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tauri::Emitter;
use tokio::sync::mpsc;

use crate::audio::{self, vad::EnergyVad, AudioSource};
use crate::kb::embed::EmbedModel;
use crate::nudge::{self, NudgeSettings};
use crate::stt;

// ── Public structs ────────────────────────────────────────────────────────────

pub struct ActiveSession {
    pub meeting_id: String,
    stop: Arc<AtomicBool>,
    engine: tokio::task::JoinHandle<()>,
    nudge: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Debug, Serialize, Clone)]
pub struct TranscriptSegmentEvent {
    pub meeting_id: String,
    pub source: String,
    pub text: String,
    pub start_ms: u64,
    pub end_ms: u64,
    pub is_final: bool,
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Create a meeting record in the DB and start the audio + nudge pipelines.
pub async fn start_session(
    title: String,
    platform: Option<String>,
    pool: SqlitePool,
    whisper_model: stt::WhisperModel,
    embed_model: EmbedModel,
    data_dir: PathBuf,
    app: tauri::AppHandle,
    nudge_settings: NudgeSettings,
    job_tx: tokio::sync::mpsc::Sender<crate::meeting::JobRequest>,
) -> Result<ActiveSession> {
    let meeting_id = uuid::Uuid::new_v4().to_string();
    let now_ms = now_millis();

    sqlx::query(
        "INSERT INTO meetings (id, title, platform, status, started_at) VALUES (?, ?, ?, 'recording', ?)",
    )
    .bind(&meeting_id)
    .bind(&title)
    .bind(platform.as_deref())
    .bind(now_ms)
    .execute(&pool)
    .await?;

    let stop = Arc::new(AtomicBool::new(false));

    let nudge = nudge::start(
        meeting_id.clone(),
        nudge_settings,
        pool.clone(),
        embed_model,
        stop.clone(),
        app.clone(),
    );

    let engine = launch_engine(
        meeting_id.clone(),
        stop.clone(),
        pool,
        whisper_model,
        data_dir,
        app,
        job_tx,
    );

    Ok(ActiveSession { meeting_id, stop, engine, nudge })
}

/// Stop recording: signal the pipeline, wait for it, update the DB record.
pub async fn stop_session(session: ActiveSession, pool: SqlitePool) -> Result<String> {
    let meeting_id = session.meeting_id.clone();

    // Signal all threads/tasks to stop
    session.stop.store(true, Ordering::Relaxed);

    // Stop nudge engine (fast — it polls every 100 ms)
    if let Some(nudge) = session.nudge {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), nudge).await;
    }

    // Give the audio engine up to 8 s to flush pending Whisper jobs
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        session.engine,
    )
    .await;

    let ended_at = now_millis();
    let (started_at,): (i64,) = sqlx::query_as("SELECT started_at FROM meetings WHERE id=?")
        .bind(&meeting_id)
        .fetch_one(&pool)
        .await
        .unwrap_or((ended_at,));
    let duration_ms = ended_at - started_at;

    sqlx::query(
        "UPDATE meetings SET status='processing', ended_at=?, duration_ms=? WHERE id=?",
    )
    .bind(ended_at)
    .bind(duration_ms)
    .bind(&meeting_id)
    .execute(&pool)
    .await?;

    Ok(meeting_id)
}

// ── Crash recovery ────────────────────────────────────────────────────────────

/// On startup: any meeting still in 'recording' status was interrupted → mark processing.
pub async fn recover_interrupted(pool: &SqlitePool) {
    let result = sqlx::query(
        "UPDATE meetings SET status='processing' WHERE status='recording'",
    )
    .execute(pool)
    .await;
    if let Err(e) = result {
        eprintln!("[session] crash recovery error: {e}");
    }
}

// ── Engine ────────────────────────────────────────────────────────────────────

// ── Engine ────────────────────────────────────────────────────────────────────

struct TranscribeRequest {
    samples: Vec<f32>,
    source: AudioSource,
    start_ms: u64,
    end_ms: u64,
}

fn launch_engine(
    meeting_id: String,
    stop: Arc<AtomicBool>,
    pool: SqlitePool,
    whisper_model: stt::WhisperModel,
    data_dir: PathBuf,
    app: tauri::AppHandle,
    job_tx: tokio::sync::mpsc::Sender<crate::meeting::JobRequest>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // Channel: mic/sys threads → pipeline task (large buffer to survive brief spikes)
        let (audio_tx, mut audio_rx) =
            mpsc::channel::<(AudioSource, Vec<f32>, u32)>(2048);

        // Start mic capture thread
        let mic_tx = audio_tx.clone();
        let mic_stop = stop.clone();
        std::thread::spawn(move || audio::mic::capture_loop(mic_tx, mic_stop));

        // Start system audio capture thread (emits `system-audio-status` with the
        // backend used, or ok:false if no loopback/monitor source is available)
        let sys_tx = audio_tx.clone();
        let sys_stop = stop.clone();
        let sys_app = app.clone();
        std::thread::spawn(move || audio::system::capture_loop(sys_tx, sys_stop, sys_app));

        // Drop the original sender so channel closes when both threads exit
        drop(audio_tx);

        // Open WAV writer on a sync thread
        let wav_dir = data_dir.join("recordings");
        let wav_path = wav_dir.join(format!("{}.wav", meeting_id));
        tokio::fs::create_dir_all(&wav_dir).await.ok();

        let (wav_tx, wav_rx) = std::sync::mpsc::sync_channel::<Vec<f32>>(512);
        std::thread::spawn(move || {
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: 16000,
                bits_per_sample: 32,
                sample_format: hound::SampleFormat::Float,
            };
            if let Ok(mut w) = hound::WavWriter::create(&wav_path, spec) {
                for chunk in wav_rx.iter() {
                    for s in chunk {
                        let _ = w.write_sample(s);
                    }
                }
                let _ = w.finalize();
            }
        });

        // Channel: pipeline task → sequential transcriber task
        let (transcribe_tx, mut transcribe_rx) = mpsc::channel::<TranscribeRequest>(512);

        // Spawn sequential transcription processor task
        let pool_clone = pool.clone();
        let whisper_clone = whisper_model.clone();
        let app_clone = app.clone();
        let meeting_id_clone = meeting_id.clone();

        let transcriber_handle = tokio::spawn(async move {
            while let Some(req) = transcribe_rx.recv().await {
                let source_label = match req.source {
                    AudioSource::Mic => "you",
                    AudioSource::System => "speaker",
                }
                .to_string();

                match stt::transcribe(&whisper_clone, req.samples).await {
                    Ok(text) if !text.is_empty() => {
                        let event = TranscriptSegmentEvent {
                            meeting_id: meeting_id_clone.clone(),
                            source: source_label.clone(),
                            text: text.clone(),
                            start_ms: req.start_ms,
                            end_ms: req.end_ms,
                            is_final: true,
                        };
                        let _ = app_clone.emit("transcript-segment", &event);

                        let created_at = now_millis();
                        let _ = sqlx::query(
                            "INSERT INTO transcript_segments \
                             (meeting_id, source, text, start_ms, end_ms, is_final, created_at) \
                             VALUES (?, ?, ?, ?, ?, 1, ?)",
                        )
                        .bind(&meeting_id_clone)
                        .bind(&source_label)
                        .bind(&text)
                        .bind(req.start_ms as i64)
                        .bind(req.end_ms as i64)
                        .bind(created_at)
                        .execute(&pool_clone)
                        .await;
                    }
                    Ok(_) => {} // empty segment
                    Err(e) => eprintln!("[whisper] transcription error: {e}"),
                }
            }
            eprintln!("[session] transcription queue finished for {meeting_id_clone}");
        });

        // Per-source VAD state (both always at 16 kHz after resampling)
        let mut mic_vad = EnergyVad::new(16000);
        let mut sys_vad = EnergyVad::new(16000);

        let start_time = std::time::Instant::now();
        let mut mic_samples_fed = 0usize;
        let mut sys_samples_fed = 0usize;

        // Process loop
        loop {
            let stopped = stop.load(Ordering::Relaxed);

            // Drain the channel (non-blocking when stopped)
            let received = if stopped {
                audio_rx.try_recv().ok().map(Some)
            } else {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    audio_rx.recv(),
                )
                .await
                {
                    Ok(msg) => Some(msg),
                    Err(_) => None, // timeout — loop again to check stop flag
                }
            };

            match received {
                Some(Some((source, samples, rate))) => {
                    let resampled = audio::resample_to_16k(&samples, rate);
                    // Feed WAV writer
                    let _ = wav_tx.try_send(resampled.clone());

                    let elapsed_secs = start_time.elapsed().as_secs_f64();
                    let expected_samples = (elapsed_secs * 16000.0) as usize;

                    match source {
                        AudioSource::Mic => {
                            let current_len = resampled.len();
                            if expected_samples > mic_samples_fed + current_len {
                                let gap = expected_samples - mic_samples_fed - current_len;
                                if gap >= 160 {
                                    let silence = vec![0.0f32; gap];
                                    let segments = mic_vad.process(&silence);
                                    dispatch_segments(segments, &source, &transcribe_tx).await;
                                    mic_samples_fed += gap;
                                }
                            }
                            let segments = mic_vad.process(&resampled);
                            dispatch_segments(segments, &source, &transcribe_tx).await;
                            mic_samples_fed += current_len;
                        }
                        AudioSource::System => {
                            let current_len = resampled.len();
                            if expected_samples > sys_samples_fed + current_len {
                                let gap = expected_samples - sys_samples_fed - current_len;
                                if gap >= 160 {
                                    let silence = vec![0.0f32; gap];
                                    let segments = sys_vad.process(&silence);
                                    dispatch_segments(segments, &source, &transcribe_tx).await;
                                    sys_samples_fed += gap;
                                }
                            }
                            let segments = sys_vad.process(&resampled);
                            dispatch_segments(segments, &source, &transcribe_tx).await;
                            sys_samples_fed += current_len;
                        }
                    }
                }
                Some(None) => {
                    // Channel closed (both capture threads exited)
                    break;
                }
                None => {
                    // Timeout or nothing while stopped
                    if stopped {
                        break;
                    }
                }
            }
        }

        // Flush in-progress speech
        for (vad, source) in [
            (&mut mic_vad, AudioSource::Mic),
            (&mut sys_vad, AudioSource::System),
        ] {
            if let Some(seg) = vad.flush() {
                dispatch_one(seg, &source, &transcribe_tx).await;
            }
        }

        // Drop WAV sender → WAV writer thread finalises the file
        drop(wav_tx);

        // Drop transcribe_tx so the receiver channel closes once all requests are sent
        drop(transcribe_tx);

        // Await the transcription processor task to finish processing everything
        let _ = transcriber_handle.await;

        // Enqueue post-meeting jobs AFTER transcription is 100% complete
        let _ = job_tx.send(crate::meeting::JobRequest {
            meeting_id: meeting_id.clone(),
            kind: crate::meeting::JobKind::Embed,
        }).await;

        let _ = job_tx.send(crate::meeting::JobRequest {
            meeting_id: meeting_id.clone(),
            kind: crate::meeting::JobKind::Summarize,
        }).await;

        eprintln!("[session] engine exited and post-meeting jobs enqueued for {meeting_id}");
    })
}

// ── Helpers ───────────────────────────────────────────────────────────────────

async fn dispatch_segments(
    segments: Vec<audio::vad::SpeechSegment>,
    source: &AudioSource,
    transcribe_tx: &mpsc::Sender<TranscribeRequest>,
) {
    for seg in segments {
        dispatch_one(seg, source, transcribe_tx).await;
    }
}

async fn dispatch_one(
    seg: audio::vad::SpeechSegment,
    source: &AudioSource,
    transcribe_tx: &mpsc::Sender<TranscribeRequest>,
) {
    let _ = transcribe_tx
        .send(TranscribeRequest {
            samples: seg.samples,
            source: source.clone(),
            start_ms: seg.start_ms,
            end_ms: seg.end_ms,
        })
        .await;
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}
