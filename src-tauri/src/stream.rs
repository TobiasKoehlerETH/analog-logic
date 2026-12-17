use crate::{
    analyzer::{self, DecodeConfig, DecodeResult, LoggedCapture, SignalStats},
    dwf::{self, AnalogConfig},
};
use serde::Serialize;
use std::{
    collections::VecDeque,
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
const MAX_RAW_WINDOW_SAMPLES: usize = 2_000_000;
// The frontend renders at most 2,048 buckets. Keeping a small multiple of
// that resolution preserves zoom detail without cloning tens of thousands of
// buckets for every live snapshot.
const MAX_DISPLAY_BUCKETS: usize = 8_192;

struct Control {
    stop: Arc<AtomicBool>,
    state: Arc<Mutex<State>>,
    worker: Option<JoinHandle<()>>,
}
static CONTROL: OnceLock<Mutex<Option<Control>>> = OnceLock::new();
fn control() -> &'static Mutex<Option<Control>> {
    CONTROL.get_or_init(|| Mutex::new(None))
}
struct State {
    running: bool,
    digital: bool,
    directory: String,
    rate: f64,
    bits: i32,
    total: u64,
    received: u64,
    lost: u64,
    corrupt: u64,
    channels: [VecDeque<f64>; 2],
    capacity: usize,
    window_samples: u64,
    display_bucket_size: usize,
    display_capacity: usize,
    display: VecDeque<DisplayBucket>,
    digital_window: VecDeque<u16>,
    digital_display: VecDeque<DigitalDisplayBucket>,
    digital_bits: i32,
    error: Option<String>,
    sequence: u64,
}

#[derive(Clone)]
struct DisplayBucket {
    sample_start: u64,
    count: usize,
    min: [f64; 2],
    max: [f64; 2],
    gap: bool,
}
#[derive(Clone)]
struct DigitalDisplayBucket {
    sample_start: u64,
    count: usize,
    min: u16,
    max: u16,
    gap: bool,
}
#[derive(Clone, Serialize)]
pub struct Envelope {
    pub start_s: f64,
    pub step_s: f64,
    pub min: Vec<f64>,
    pub max: Vec<f64>,
    pub time_s: Vec<f64>,
    pub valid: Vec<bool>,
}
#[derive(Serialize)]
pub struct StreamView {
    running: bool,
    digital: bool,
    directory: String,
    sample_rate_hz: f64,
    adc_bits: i32,
    total_samples: u64,
    samples_lost: u64,
    samples_corrupt: u64,
    sample_count: usize,
    origin_s: f64,
    duration_s: f64,
    sequence: u64,
    error: Option<String>,
    envelopes: [Envelope; 2],
    digital_bits: i32,
    digital_envelopes: Vec<Envelope>,
    stats: Vec<SignalStats>,
}
#[derive(Serialize)]
pub struct StreamDecoded {
    pub origin_s: f64,
    pub sequence: u64,
    pub results: Vec<Result<DecodeResult, String>>,
}
fn shared() -> Result<Arc<Mutex<State>>, String> {
    control()
        .lock()
        .map_err(err)?
        .as_ref()
        .map(|c| c.state.clone())
        .ok_or("Start the AD3 stream first".into())
}

fn window_sample_count(rate: f64, window_ms: f64) -> Result<u64, String> {
    let count = rate * window_ms / 1000.0;
    if !rate.is_finite()
        || rate <= 0.0
        || !window_ms.is_finite()
        || window_ms <= 0.0
        || !count.is_finite()
        || count < 8.0
        || count > u64::MAX as f64
    {
        return Err(
            "Choose a positive rate and display window containing at least 8 samples.".into(),
        );
    }
    Ok(count.ceil() as u64)
}

fn display_config(window_samples: u64) -> (usize, usize) {
    let bucket_size = window_samples.div_ceil(MAX_DISPLAY_BUCKETS as u64).max(1) as usize;
    let capacity = window_samples
        .div_ceil(bucket_size as u64)
        .min(MAX_DISPLAY_BUCKETS as u64) as usize;
    (bucket_size, capacity.max(1))
}

#[tauri::command]
pub async fn start_stream(
    index: i32,
    sample_rate_hz: f64,
    window_ms: f64,
    digital: Option<bool>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        start_with_mode(index, sample_rate_hz, window_ms, digital.unwrap_or(false))
    })
    .await
    .map_err(err)?
}
fn start(index: i32, rate: f64, window_ms: f64) -> Result<(), String> {
    start_with_mode(index, rate, window_ms, false)
}
fn start_with_mode(index: i32, rate: f64, window_ms: f64, digital: bool) -> Result<(), String> {
    let window_samples = window_sample_count(rate, window_ms)?;
    let (display_bucket_size, display_capacity) = display_config(window_samples);
    let mut manager = control().lock().map_err(err)?;
    if let Some(existing) = manager.as_ref() {
        if existing.worker.as_ref().is_some_and(|w| !w.is_finished()) {
            return Err("The stream is already running".into());
        }
    }
    if let Some(mut previous) = manager.take() {
        if let Some(worker) = previous.worker.take() {
            let _ = worker.join();
        }
    }
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../captures")
        .join(format!(
            "stream-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
    fs::create_dir_all(&directory).map_err(err)?;
    let state = Arc::new(Mutex::new(State {
        running: true,
        digital,
        directory: directory.to_string_lossy().into_owned(),
        rate,
        bits: 0,
        total: 0,
        received: 0,
        lost: 0,
        corrupt: 0,
        channels: [VecDeque::new(), VecDeque::new()],
        capacity: window_samples.min(MAX_RAW_WINDOW_SAMPLES as u64) as usize,
        window_samples,
        display_bucket_size,
        display_capacity,
        display: VecDeque::new(),
        digital_window: VecDeque::new(),
        digital_display: VecDeque::new(),
        digital_bits: 0,
        error: None,
        sequence: 0,
    }));
    let stop = Arc::new(AtomicBool::new(false));
    let task_state = state.clone();
    let task_stop = stop.clone();
    let worker = thread::spawn(move || {
        let result = run(index, rate, window_ms, digital, &task_state, &task_stop);
        if let Ok(mut state) = task_state.lock() {
            state.running = false;
            if let Err(e) = result {
                state.error = Some(e);
            }
        }
    });
    *manager = Some(Control {
        stop,
        state,
        worker: Some(worker),
    });
    // Device open/configuration happens in the worker. Return as soon as the
    // shared state is installed so Start remains responsive; worker failures
    // are published in State.error and picked up by stream_snapshot.
    Ok(())
}
fn run(
    index: i32,
    rate: f64,
    window_ms: f64,
    digital: bool,
    state: &Arc<Mutex<State>>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let _owner = analyzer::ACQUISITION
        .try_lock()
        .map_err(|_| "AD3 acquisition is already in use")?;
    let caps = dwf::open_ad3(index, -1)?;
    let result = (|| {
        if digital {
            return run_digital(caps.clone(), rate, window_ms, state, stop);
        }
        let applied = dwf::configure_ad3_analog(AnalogConfig {
            channels: vec![0, 1],
            frequency_hz: rate,
            buffer_size: caps.analog_buffer_max,
            range_v: 10.0,
            offset_v: 0.0,
            acquisition_mode: 3,
            record_length_s: 0.0,
            filter: 0,
            trigger: None,
            coupling: None,
            bandwidth_hz: None,
            attenuation: None,
            impedance_ohm: None,
        })?;
        let directory = {
            let mut s = state.lock().map_err(err)?;
            s.rate = applied.frequency_hz;
            s.bits = caps.analog_bits;
            s.window_samples = window_sample_count(applied.frequency_hz, window_ms)?;
            s.capacity = s.window_samples.min(MAX_RAW_WINDOW_SAMPLES as u64) as usize;
            (s.display_bucket_size, s.display_capacity) = display_config(s.window_samples);
            s.display.clear();
            PathBuf::from(&s.directory)
        };
        let mut data_log = BufWriter::with_capacity(
            1024 * 1024,
            File::create(directory.join("analog.f64le")).map_err(err)?,
        );
        let mut chunks = BufWriter::new(File::create(directory.join("chunks.jsonl")).map_err(err)?);
        fs::write(directory.join("metadata.json"), serde_json::to_vec_pretty(&serde_json::json!({"schema_version":2,"source":"AD3 continuous AnalogIn record","sample_rate_hz":applied.frequency_hz,"adc_bits":caps.analog_bits,"format":"little-endian f64, interleaved A1,A2 volts; chunks.jsonl preserves sample positions and gaps","window_ms":window_ms})).map_err(err)?).map_err(err)?;
        dwf::set_analog_stream_running(true)?;
        let mut last_data = Instant::now();
        let mut last_flush = Instant::now();
        let mut read_buffers = [
            Vec::with_capacity(caps.analog_buffer_max.max(0) as usize),
            Vec::with_capacity(caps.analog_buffer_max.max(0) as usize),
        ];
        let mut packed = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let chunk = dwf::read_analog_stream(applied.frequency_hz, &mut read_buffers)?;
            let count = chunk.channels[0].len();
            if count > 0 || chunk.samples_lost > 0 || chunk.samples_corrupt > 0 {
                last_data = Instant::now();
                packed.clear();
                packed.reserve(count * 16);
                for i in 0..count {
                    packed.extend_from_slice(&chunk.channels[0][i].to_le_bytes());
                    packed.extend_from_slice(&chunk.channels[1][i].to_le_bytes());
                }
                data_log.write_all(&packed).map_err(err)?;
                let mut s = state.lock().map_err(err)?;
                let sample_start = s.total.saturating_add(chunk.samples_lost as u64);
                let gap_samples = chunk.samples_lost as usize
                    + if chunk.samples_corrupt > 0 {
                        count.max(1)
                    } else {
                        0
                    };
                let display_bucket_size = s.display_bucket_size;
                let display_capacity = s.display_capacity;
                s.total = sample_start;
                writeln!(chunks, "{}", serde_json::json!({"sample_start":sample_start,"count":count,"lost_before":chunk.samples_lost,"corrupt":chunk.samples_corrupt,"file_sample_offset":s.received})).map_err(err)?;
                s.total += count as u64;
                s.received += count as u64;
                s.lost += chunk.samples_lost as u64;
                s.corrupt += chunk.samples_corrupt as u64;
                let capacity = s.capacity;
                append_window(
                    &mut s.channels,
                    &chunk.channels,
                    capacity,
                    chunk.samples_lost > 0,
                    chunk.samples_corrupt > 0,
                );
                append_display(
                    &mut s.display,
                    &chunk.channels,
                    sample_start,
                    display_bucket_size,
                    display_capacity,
                    gap_samples,
                    chunk.samples_corrupt > 0,
                );
                s.sequence += 1;
                let mut channels = chunk.channels.into_iter();
                read_buffers = [
                    channels.next().unwrap_or_default(),
                    channels.next().unwrap_or_default(),
                ];
            } else {
                if last_data.elapsed() > Duration::from_secs(5) {
                    return Err("No samples received from AD3 for 5 seconds".into());
                }
                thread::sleep(Duration::from_millis(2));
            }
            if last_flush.elapsed() > Duration::from_secs(1) {
                data_log.flush().map_err(err)?;
                chunks.flush().map_err(err)?;
                last_flush = Instant::now();
            }
        }
        data_log.flush().map_err(err)?;
        chunks.flush().map_err(err)?;
        let (received, total, lost, corrupt, rate, origin, samples) = {
            let s = state.lock().map_err(err)?;
            let origin = s.total.saturating_sub(s.channels[0].len() as u64);
            let samples = s.channels[0]
                .iter()
                .zip(&s.channels[1])
                .map(|(&a, &b)| (a, b))
                .collect::<Vec<_>>();
            (
                s.received, s.total, s.lost, s.corrupt, s.rate, origin, samples,
            )
        };
        fs::write(directory.join("summary.json"), serde_json::to_vec_pretty(&serde_json::json!({"received_samples":received,"timeline_samples":total,"lost":lost,"corrupt":corrupt,"stopped":true})).map_err(err)?).map_err(err)?;
        // A small CSV of the final visible window is convenient for inspection.
        let mut csv = BufWriter::new(File::create(directory.join("last-window.csv")).map_err(err)?);
        writeln!(csv, "time_s,A1_V,A2_V").map_err(err)?;
        for (i, (a, b)) in samples.into_iter().enumerate() {
            writeln!(
                csv,
                "{:.12},{:.9},{:.9}",
                (origin + i as u64) as f64 / rate,
                a,
                b
            )
            .map_err(err)?;
        }
        csv.flush().map_err(err)?;
        Ok(())
    })();
    let halted = if digital {
        dwf::set_digital_stream_running(false)
    } else {
        dwf::set_analog_stream_running(false)
    };
    let closed = dwf::close_ad3();
    result.and(halted).and(closed)
}

fn run_digital(
    caps: dwf::Ad3Capabilities,
    rate: f64,
    window_ms: f64,
    state: &Arc<Mutex<State>>,
    stop: &AtomicBool,
) -> Result<(), String> {
    let applied_rate =
        dwf::configure_ad3_digital(rate, caps.digital_buffer_max, caps.digital_bits)?;
    let bits = caps.digital_bits;
    let directory = {
        let mut s = state.lock().map_err(err)?;
        s.digital = true;
        s.rate = applied_rate;
        s.bits = bits;
        s.digital_bits = bits;
        s.window_samples = window_sample_count(applied_rate, window_ms)?;
        s.capacity = s.window_samples.min(MAX_RAW_WINDOW_SAMPLES as u64) as usize;
        (s.display_bucket_size, s.display_capacity) = display_config(s.window_samples);
        s.digital_window.clear();
        s.digital_display.clear();
        PathBuf::from(&s.directory)
    };
    let mut data_log = BufWriter::with_capacity(
        1024 * 1024,
        File::create(directory.join("digital.u16le")).map_err(err)?,
    );
    let mut chunks = BufWriter::new(File::create(directory.join("chunks.jsonl")).map_err(err)?);
    fs::write(
        directory.join("metadata.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "schema_version": 2,
            "source": "AD3 continuous DigitalIn record",
            "sample_rate_hz": applied_rate,
            "digital_bits": bits,
            "format": "little-endian u16, packed D0..D15; chunks.jsonl preserves sample positions and gaps",
            "window_ms": window_ms
        }))
        .map_err(err)?,
    )
    .map_err(err)?;
    dwf::set_digital_stream_running(true)?;
    let mut last_data = Instant::now();
    let mut last_flush = Instant::now();
    let mut read_buffer = Vec::with_capacity(caps.digital_buffer_max.max(0) as usize);
    while !stop.load(Ordering::Relaxed) {
        let chunk =
            dwf::read_digital_stream(&mut read_buffer, caps.digital_buffer_max.max(1) as usize)?;
        let count = chunk.samples.len();
        if count > 0 || chunk.samples_lost > 0 || chunk.samples_corrupt > 0 {
            last_data = Instant::now();
            for sample in &chunk.samples {
                data_log.write_all(&sample.to_le_bytes()).map_err(err)?;
            }
            let mut s = state.lock().map_err(err)?;
            let sample_start = s.total.saturating_add(chunk.samples_lost as u64);
            let gap_samples = chunk.samples_lost as usize
                + if chunk.samples_corrupt > 0 {
                    count.max(1)
                } else {
                    0
                };
            let display_bucket_size = s.display_bucket_size;
            let display_capacity = s.display_capacity;
            s.total = sample_start;
            writeln!(
                chunks,
                "{}",
                serde_json::json!({
                    "sample_start": sample_start,
                    "count": count,
                    "lost_before": chunk.samples_lost,
                    "corrupt": chunk.samples_corrupt,
                    "file_sample_offset": s.received
                })
            )
            .map_err(err)?;
            s.total += count as u64;
            s.received += count as u64;
            s.lost += chunk.samples_lost as u64;
            s.corrupt += chunk.samples_corrupt as u64;
            let capacity = s.capacity;
            append_digital_window(
                &mut s.digital_window,
                &chunk.samples,
                capacity,
                chunk.samples_lost > 0,
                chunk.samples_corrupt > 0,
            );
            append_digital_display(
                &mut s.digital_display,
                &chunk.samples,
                sample_start,
                display_bucket_size,
                display_capacity,
                gap_samples,
                chunk.samples_corrupt > 0,
            );
            s.sequence += 1;
            read_buffer = chunk.samples;
        } else {
            if last_data.elapsed() > Duration::from_secs(5) {
                return Err("No digital samples received from AD3 for 5 seconds".into());
            }
            thread::sleep(Duration::from_millis(2));
        }
        if last_flush.elapsed() > Duration::from_secs(1) {
            data_log.flush().map_err(err)?;
            chunks.flush().map_err(err)?;
            last_flush = Instant::now();
        }
    }
    data_log.flush().map_err(err)?;
    chunks.flush().map_err(err)?;
    let (received, total, lost, corrupt, rate, origin, samples) = {
        let s = state.lock().map_err(err)?;
        let origin = s.total.saturating_sub(s.digital_window.len() as u64);
        let samples = s.digital_window.iter().copied().collect::<Vec<_>>();
        (
            s.received, s.total, s.lost, s.corrupt, s.rate, origin, samples,
        )
    };
    fs::write(
        directory.join("summary.json"),
        serde_json::to_vec_pretty(&serde_json::json!({
            "received_samples": received,
            "timeline_samples": total,
            "lost": lost,
            "corrupt": corrupt,
            "stopped": true
        }))
        .map_err(err)?,
    )
    .map_err(err)?;
    let mut csv = BufWriter::new(File::create(directory.join("last-window.csv")).map_err(err)?);
    write!(csv, "time_s").map_err(err)?;
    for bit in 0..bits {
        write!(csv, ",D{bit}").map_err(err)?;
    }
    writeln!(csv).map_err(err)?;
    for (index, sample) in samples.into_iter().enumerate() {
        write!(csv, "{:.12}", (origin + index as u64) as f64 / rate).map_err(err)?;
        for bit in 0..bits {
            write!(csv, ",{}", (sample >> bit) & 1).map_err(err)?;
        }
        writeln!(csv).map_err(err)?;
    }
    csv.flush().map_err(err)?;
    Ok(())
}

fn append_window(
    window: &mut [VecDeque<f64>; 2],
    channels: &[Vec<f64>],
    capacity: usize,
    lost: bool,
    corrupt: bool,
) {
    if lost || corrupt {
        for channel in window.iter_mut() {
            channel.clear();
        }
    }
    if corrupt {
        return;
    }
    for (target, source) in window.iter_mut().zip(channels) {
        let offset = source.len().saturating_sub(capacity);
        let overflow = (target.len() + source.len() - offset).saturating_sub(capacity);
        target.drain(..overflow.min(target.len()));
        target.extend(&source[offset..]);
    }
}

fn append_display(
    display: &mut VecDeque<DisplayBucket>,
    channels: &[Vec<f64>],
    sample_start: u64,
    bucket_size: usize,
    capacity: usize,
    gap_samples: usize,
    corrupt: bool,
) {
    if gap_samples > 0 {
        display.push_back(DisplayBucket {
            sample_start: sample_start.saturating_sub(gap_samples as u64),
            count: gap_samples,
            min: [0.0; 2],
            max: [0.0; 2],
            gap: true,
        });
        while display.len() > capacity {
            display.pop_front();
        }
    }
    if corrupt || channels.len() < 2 {
        return;
    }
    let count = channels[0].len().min(channels[1].len());
    let mut index = 0;
    if let Some(bucket) = display.back_mut().filter(|bucket| {
        !bucket.gap
            && bucket.count < bucket_size
            && bucket.sample_start + bucket.count as u64 == sample_start
    }) {
        let take = (bucket_size - bucket.count).min(count);
        for offset in 0..take {
            let values = [channels[0][offset], channels[1][offset]];
            for channel in 0..2 {
                bucket.min[channel] = bucket.min[channel].min(values[channel]);
                bucket.max[channel] = bucket.max[channel].max(values[channel]);
            }
        }
        bucket.count += take;
        index = take;
    }
    while index < count {
        let end = (index + bucket_size).min(count);
        let first = [channels[0][index], channels[1][index]];
        let mut min = first;
        let mut max = first;
        for offset in (index + 1)..end {
            for channel in 0..2 {
                min[channel] = min[channel].min(channels[channel][offset]);
                max[channel] = max[channel].max(channels[channel][offset]);
            }
        }
        display.push_back(DisplayBucket {
            sample_start: sample_start.saturating_add(index as u64),
            count: end - index,
            min,
            max,
            gap: false,
        });
        while display.len() > capacity {
            display.pop_front();
        }
        index = end;
    }
}

fn append_digital_window(
    window: &mut VecDeque<u16>,
    samples: &[u16],
    capacity: usize,
    lost: bool,
    corrupt: bool,
) {
    if lost || corrupt {
        window.clear();
    }
    if corrupt {
        return;
    }
    let offset = samples.len().saturating_sub(capacity);
    let overflow = (window.len() + samples.len() - offset).saturating_sub(capacity);
    window.drain(..overflow.min(window.len()));
    window.extend(&samples[offset..]);
}

fn append_digital_display(
    display: &mut VecDeque<DigitalDisplayBucket>,
    samples: &[u16],
    sample_start: u64,
    bucket_size: usize,
    capacity: usize,
    gap_samples: usize,
    corrupt: bool,
) {
    if gap_samples > 0 {
        display.push_back(DigitalDisplayBucket {
            sample_start: sample_start.saturating_sub(gap_samples as u64),
            count: gap_samples,
            min: 0,
            max: 0,
            gap: true,
        });
        while display.len() > capacity {
            display.pop_front();
        }
    }
    if corrupt {
        return;
    }
    let mut index = 0;
    if let Some(bucket) = display.back_mut().filter(|bucket| {
        !bucket.gap
            && bucket.count < bucket_size
            && bucket.sample_start + bucket.count as u64 == sample_start
    }) {
        let take = (bucket_size - bucket.count).min(samples.len());
        for &value in &samples[..take] {
            bucket.min &= value;
            bucket.max |= value;
        }
        bucket.count += take;
        index = take;
    }
    while index < samples.len() {
        let end = (index + bucket_size).min(samples.len());
        let mut min = samples[index];
        let mut max = samples[index];
        for &value in &samples[(index + 1)..end] {
            min &= value;
            max |= value;
        }
        display.push_back(DigitalDisplayBucket {
            sample_start: sample_start.saturating_add(index as u64),
            count: end - index,
            min,
            max,
            gap: false,
        });
        while display.len() > capacity {
            display.pop_front();
        }
        index = end;
    }
}

#[tauri::command]
pub async fn stop_stream() -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(stop_blocking)
        .await
        .map_err(err)?
}
pub fn stop_blocking() -> Result<(), String> {
    // Do not hold the manager lock while the worker flushes and closes the
    // device. Snapshots use this lock only to clone the shared state handle;
    // releasing it here keeps the final waveform visible during shutdown.
    let worker = {
        let mut manager = control().lock().map_err(err)?;
        manager.as_mut().and_then(|control| {
            control.stop.store(true, Ordering::Relaxed);
            control.worker.take()
        })
    };
    if let Some(worker) = worker {
        worker.join().map_err(|_| "Stream worker panicked")?;
    }
    Ok(())
}
#[tauri::command]
pub async fn stream_snapshot(
    start_s: Option<f64>,
    span_s: Option<f64>,
    pixels: usize,
) -> Result<StreamView, String> {
    tauri::async_runtime::spawn_blocking(move || snapshot(start_s, span_s, pixels))
        .await
        .map_err(err)?
}
fn snapshot(
    start_s: Option<f64>,
    span_s: Option<f64>,
    pixels: usize,
) -> Result<StreamView, String> {
    let shared = shared()?;
    let s = shared.lock().map_err(err)?;
    if s.digital {
        let display: Vec<DigitalDisplayBucket> = s.digital_display.iter().cloned().collect();
        let count = display
            .iter()
            .filter(|bucket| !bucket.gap)
            .map(|bucket| bucket.count)
            .sum::<usize>();
        let origin_sample = display
            .first()
            .map(|bucket| bucket.sample_start)
            .unwrap_or(s.total);
        let origin = origin_sample as f64 / s.rate;
        let display_end = display
            .last()
            .map(|bucket| bucket.sample_start.saturating_add(bucket.count as u64))
            .unwrap_or(origin_sample);
        let duration = display_end.saturating_sub(origin_sample) as f64 / s.rate;
        let bits = s.digital_bits.max(0) as usize;
        let stats = (0..bits)
            .map(|bit| {
                let min_v = display
                    .iter()
                    .filter(|bucket| !bucket.gap)
                    .map(|bucket| ((bucket.min >> bit) & 1) as f64)
                    .reduce(f64::min)
                    .unwrap_or(0.0);
                let max_v = display
                    .iter()
                    .filter(|bucket| !bucket.gap)
                    .map(|bucket| ((bucket.max >> bit) & 1) as f64)
                    .reduce(f64::max)
                    .unwrap_or(0.0);
                SignalStats {
                    min_v,
                    max_v,
                    mean_v: (min_v + max_v) / 2.0,
                }
            })
            .collect();
        let mut view = StreamView {
            running: s.running,
            digital: true,
            directory: s.directory.clone(),
            sample_rate_hz: s.rate,
            adc_bits: s.bits,
            total_samples: s.total,
            samples_lost: s.lost,
            samples_corrupt: s.corrupt,
            sample_count: count,
            origin_s: origin,
            duration_s: duration,
            sequence: s.sequence,
            error: s.error.clone(),
            envelopes: [empty_envelope(), empty_envelope()],
            digital_bits: s.digital_bits,
            digital_envelopes: (0..bits).map(|_| empty_envelope()).collect(),
            stats,
        };
        drop(s);
        let start = start_s.unwrap_or(0.0).max(0.0);
        let span = span_s
            .unwrap_or(view.duration_s)
            .max(1.0 / view.sample_rate_hz);
        for bit in 0..bits {
            view.digital_envelopes[bit] = digital_envelope_display(
                &display,
                bit,
                view.sample_rate_hz,
                origin,
                start,
                span,
                pixels.clamp(64, 4096),
            );
        }
        return Ok(view);
    }
    let display: Vec<DisplayBucket> = s.display.iter().cloned().collect();
    let count = display
        .iter()
        .filter(|bucket| !bucket.gap)
        .map(|bucket| bucket.count)
        .sum::<usize>();
    let origin_sample = display
        .first()
        .map(|bucket| bucket.sample_start)
        .unwrap_or(s.total);
    let origin = origin_sample as f64 / s.rate;
    let display_end = display
        .last()
        .map(|bucket| bucket.sample_start.saturating_add(bucket.count as u64))
        .unwrap_or(origin_sample);
    let duration = display_end.saturating_sub(origin_sample) as f64 / s.rate;
    let stats = (0..2)
        .map(|channel| {
            let min_v = display
                .iter()
                .filter(|bucket| !bucket.gap)
                .map(|bucket| bucket.min[channel])
                .reduce(f64::min)
                .unwrap_or(0.0);
            let max_v = display
                .iter()
                .filter(|bucket| !bucket.gap)
                .map(|bucket| bucket.max[channel])
                .reduce(f64::max)
                .unwrap_or(0.0);
            SignalStats {
                min_v,
                max_v,
                mean_v: (min_v + max_v) / 2.0,
            }
        })
        .collect();
    let mut view = StreamView {
        running: s.running,
        digital: false,
        directory: s.directory.clone(),
        sample_rate_hz: s.rate,
        adc_bits: s.bits,
        total_samples: s.total,
        samples_lost: s.lost,
        samples_corrupt: s.corrupt,
        sample_count: count,
        origin_s: origin,
        duration_s: duration,
        sequence: s.sequence,
        error: s.error.clone(),
        envelopes: [
            Envelope {
                start_s: 0.0,
                step_s: 0.0,
                min: vec![],
                max: vec![],
                time_s: vec![],
                valid: vec![],
            },
            Envelope {
                start_s: 0.0,
                step_s: 0.0,
                min: vec![],
                max: vec![],
                time_s: vec![],
                valid: vec![],
            },
        ],
        digital_bits: 0,
        digital_envelopes: vec![],
        stats,
    };
    drop(s);
    let start = start_s.unwrap_or(0.0).max(0.0);
    let span = span_s
        .unwrap_or(view.duration_s)
        .max(1.0 / view.sample_rate_hz);
    for i in 0..2 {
        view.envelopes[i] = envelope_display(
            &display,
            i,
            view.sample_rate_hz,
            origin,
            start,
            span,
            pixels.clamp(64, 4096),
        );
    }
    Ok(view)
}

fn empty_envelope() -> Envelope {
    Envelope {
        start_s: 0.0,
        step_s: 0.0,
        min: vec![],
        max: vec![],
        time_s: vec![],
        valid: vec![],
    }
}

fn envelope_display(
    display: &[DisplayBucket],
    channel: usize,
    rate: f64,
    origin: f64,
    start: f64,
    span: f64,
    pixels: usize,
) -> Envelope {
    let range_start = ((origin + start).max(0.0) * rate).floor() as u64;
    let range_end = ((origin + start + span).max(0.0) * rate).ceil() as u64;
    let first = display
        .iter()
        .position(|bucket| bucket.sample_start.saturating_add(bucket.count as u64) > range_start);
    let Some(first) = first else {
        return Envelope {
            start_s: 0.0,
            step_s: 0.0,
            min: vec![],
            max: vec![],
            time_s: vec![],
            valid: vec![],
        };
    };
    let last = display[first..]
        .iter()
        .position(|bucket| bucket.sample_start >= range_end)
        .map(|offset| first + offset)
        .unwrap_or(display.len());
    if first >= last {
        return Envelope {
            start_s: 0.0,
            step_s: 0.0,
            min: vec![],
            max: vec![],
            time_s: vec![],
            valid: vec![],
        };
    }
    let step_buckets = (last - first).div_ceil(pixels).max(1);
    let has_gap = display[first..last].iter().any(|bucket| bucket.gap);
    let mut result = Envelope {
        start_s: display[first].sample_start as f64 / rate - origin,
        step_s: 0.0,
        min: vec![],
        max: vec![],
        time_s: vec![],
        valid: vec![],
    };
    let mut index = first;
    while index < last {
        if display[index].gap {
            if has_gap {
                result
                    .time_s
                    .push(display[index].sample_start as f64 / rate - origin);
            }
            result.min.push(0.0);
            result.max.push(0.0);
            if has_gap {
                result.valid.push(false);
            }
            index += 1;
            continue;
        }
        let group_end = (index + step_buckets).min(last);
        let group_end = display[index..group_end]
            .iter()
            .position(|bucket| bucket.gap)
            .map(|offset| index + offset)
            .unwrap_or(group_end);
        if group_end == index {
            index += 1;
            continue;
        }
        let group = &display[index..group_end];
        if has_gap {
            result
                .time_s
                .push(group[0].sample_start as f64 / rate - origin);
        }
        result.min.push(
            group
                .iter()
                .map(|bucket| bucket.min[channel])
                .fold(f64::INFINITY, f64::min),
        );
        result.max.push(
            group
                .iter()
                .map(|bucket| bucket.max[channel])
                .fold(f64::NEG_INFINITY, f64::max),
        );
        if has_gap {
            result.valid.push(true);
        }
        index = group_end;
    }
    result.step_s = step_buckets as f64 * group_bucket_size(display, first) as f64 / rate;
    result
}

fn digital_envelope_display(
    display: &[DigitalDisplayBucket],
    bit: usize,
    rate: f64,
    origin: f64,
    start: f64,
    span: f64,
    pixels: usize,
) -> Envelope {
    let range_start = ((origin + start).max(0.0) * rate).floor() as u64;
    let range_end = ((origin + start + span).max(0.0) * rate).ceil() as u64;
    let first = display
        .iter()
        .position(|bucket| bucket.sample_start.saturating_add(bucket.count as u64) > range_start);
    let Some(first) = first else {
        return empty_envelope();
    };
    let last = display[first..]
        .iter()
        .position(|bucket| bucket.sample_start >= range_end)
        .map(|offset| first + offset)
        .unwrap_or(display.len());
    if first >= last {
        return empty_envelope();
    }
    let step_buckets = (last - first).div_ceil(pixels).max(1);
    let has_gap = display[first..last].iter().any(|bucket| bucket.gap);
    let mut result = Envelope {
        start_s: display[first].sample_start as f64 / rate - origin,
        step_s: 0.0,
        min: vec![],
        max: vec![],
        time_s: vec![],
        valid: vec![],
    };
    let mut index = first;
    while index < last {
        if display[index].gap {
            if has_gap {
                result
                    .time_s
                    .push(display[index].sample_start as f64 / rate - origin);
            }
            result.min.push(0.0);
            result.max.push(0.0);
            if has_gap {
                result.valid.push(false);
            }
            index += 1;
            continue;
        }
        let group_end = (index + step_buckets).min(last);
        let group_end = display[index..group_end]
            .iter()
            .position(|bucket| bucket.gap)
            .map(|offset| index + offset)
            .unwrap_or(group_end);
        if group_end == index {
            index += 1;
            continue;
        }
        let group = &display[index..group_end];
        if has_gap {
            result
                .time_s
                .push(group[0].sample_start as f64 / rate - origin);
        }
        result.min.push(
            group
                .iter()
                .map(|bucket| ((bucket.min >> bit) & 1) as f64)
                .fold(f64::INFINITY, f64::min),
        );
        result.max.push(
            group
                .iter()
                .map(|bucket| ((bucket.max >> bit) & 1) as f64)
                .fold(f64::NEG_INFINITY, f64::max),
        );
        if has_gap {
            result.valid.push(true);
        }
        index = group_end;
    }
    result.step_s = step_buckets as f64 * digital_group_bucket_size(display, first) as f64 / rate;
    result
}

fn digital_group_bucket_size(display: &[DigitalDisplayBucket], first: usize) -> usize {
    display
        .get(first)
        .and_then(|bucket| {
            display
                .get(first + 1)
                .map(|next| next.sample_start - bucket.sample_start)
        })
        .unwrap_or(display[first].count as u64)
        .max(1) as usize
}

fn group_bucket_size(display: &[DisplayBucket], first: usize) -> usize {
    display
        .get(first)
        .and_then(|bucket| {
            display
                .get(first + 1)
                .map(|next| next.sample_start - bucket.sample_start)
        })
        .unwrap_or(display[first].count as u64)
        .max(1) as usize
}
fn envelope(values: &[f64], rate: f64, start: f64, span: f64, pixels: usize) -> Envelope {
    let first = ((start * rate).floor() as usize).min(values.len());
    let last = (((start + span) * rate).ceil() as usize).min(values.len());
    let step = last.saturating_sub(first).div_ceil(pixels).max(1);
    let mut result = Envelope {
        start_s: first as f64 / rate,
        step_s: step as f64 / rate,
        min: vec![],
        max: vec![],
        time_s: vec![],
        valid: vec![],
    };
    for chunk in values[first..last.max(first)].chunks(step) {
        result
            .min
            .push(chunk.iter().copied().fold(f64::INFINITY, f64::min));
        result
            .max
            .push(chunk.iter().copied().fold(f64::NEG_INFINITY, f64::max));
    }
    result
}
#[tauri::command]
pub async fn decode_stream(configs: Vec<Option<DecodeConfig>>) -> Result<StreamDecoded, String> {
    if configs.len() != 2 {
        return Err("Two decoder configurations are required".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let shared = shared()?;
        let s = shared.lock().map_err(err)?;
        if s.channels[0].is_empty() {
            return Err("Waiting for clean analog samples".into());
        }
        let origin = s.total.saturating_sub(s.channels[0].len() as u64) as f64 / s.rate;
        let sequence = s.sequence;
        let logged = LoggedCapture {
            capture: dwf::AnalogCapture {
                sample_rate_hz: s.rate,
                channels: s
                    .channels
                    .iter()
                    .map(|c| c.iter().copied().collect())
                    .collect(),
                samples_lost: 0,
                samples_corrupt: 0,
            },
            adc_bits: s.bits,
            directory: s.directory.clone(),
            stats: vec![],
        };
        drop(s);
        let results = configs
            .into_iter()
            .map(|config| match config {
                Some(config) => analyzer::decode_logged(&logged, &config),
                None => Err("Decoder off".into()),
            })
            .collect();
        Ok(StreamDecoded {
            origin_s: origin,
            sequence,
            results,
        })
    })
    .await
    .map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires a connected AD3"]
    fn live_stream_start_stop_and_restart() {
        let device = dwf::discover_ad3()
            .unwrap()
            .into_iter()
            .next()
            .expect("AD3 attached");
        for pass in 0..2 {
            start(device.index, 1_000_000.0, 100.0).unwrap();
            thread::sleep(Duration::from_millis(500));
            let first = snapshot(None, None, 1000).unwrap();
            thread::sleep(Duration::from_millis(500));
            let second = snapshot(None, None, 1000).unwrap();
            let stop_at = Instant::now();
            stop_blocking().unwrap();
            let stopped = snapshot(None, None, 1000).unwrap();
            println!(
                "pass={pass} first={} second={} stopped={} lost={} corrupt={} stop_ms={} log={}",
                first.total_samples,
                second.total_samples,
                stopped.total_samples,
                stopped.samples_lost,
                stopped.samples_corrupt,
                stop_at.elapsed().as_millis(),
                stopped.directory
            );
            assert!(first.running && second.running);
            assert!(second.total_samples > first.total_samples);
            assert!(!stopped.running);
            assert!(stopped.error.is_none(), "{:?}", stopped.error);
            assert!(stopped.sample_count <= 100_000);
            assert!(stopped
                .envelopes
                .iter()
                .all(|e| !e.min.is_empty() && e.min.len() <= 1000));
            assert!(PathBuf::from(&stopped.directory)
                .join("last-window.csv")
                .exists());
            thread::sleep(Duration::from_millis(50));
            assert_eq!(
                snapshot(None, None, 1000).unwrap().total_samples,
                stopped.total_samples
            );
        }
    }
    #[test]
    fn bounded_window_keeps_latest_and_discards_gaps() {
        let mut window = [VecDeque::new(), VecDeque::new()];
        append_window(
            &mut window,
            &[vec![1., 2., 3.], vec![11., 12., 13.]],
            4,
            false,
            false,
        );
        append_window(
            &mut window,
            &[vec![4., 5., 6.], vec![14., 15., 16.]],
            4,
            false,
            false,
        );
        assert_eq!(
            window[0].iter().copied().collect::<Vec<_>>(),
            vec![3., 4., 5., 6.]
        );
        append_window(&mut window, &[vec![9.], vec![19.]], 4, true, false);
        assert_eq!(window[1].iter().copied().collect::<Vec<_>>(), vec![19.]);
        append_window(&mut window, &[vec![8.], vec![18.]], 4, false, true);
        assert!(window[0].is_empty());
    }
    #[test]
    fn high_rate_live_window_uses_display_buckets() {
        let samples = window_sample_count(100_000_000.0, 100.0).unwrap();
        assert_eq!(samples, 10_000_000);
        let (bucket_size, capacity) = display_config(samples);
        assert!(bucket_size > 1);
        assert!(capacity <= MAX_DISPLAY_BUCKETS);

        let mut display = VecDeque::new();
        append_display(
            &mut display,
            &[vec![0.0, 3.3, 0.0], vec![1.0, 1.0, 1.0]],
            100,
            bucket_size,
            capacity,
            0,
            false,
        );
        let display_view: Vec<_> = display.iter().cloned().collect();
        let result = envelope_display(
            &display_view,
            0,
            100_000_000.0,
            100.0 / 100_000_000.0,
            0.0,
            3.0 / 100_000_000.0,
            100,
        );
        assert_eq!(result.max.iter().copied().fold(0.0, f64::max), 3.3);
    }
    #[test]
    fn analog_display_preserves_valid_samples_across_gaps() {
        let mut display = VecDeque::new();
        append_display(
            &mut display,
            &[vec![0.0, 1.0, 0.0, 1.0], vec![0.0, 1.0, 0.0, 1.0]],
            0,
            2,
            10,
            0,
            false,
        );
        append_display(
            &mut display,
            &[vec![2.0, 3.0], vec![2.0, 3.0]],
            6,
            2,
            10,
            2,
            false,
        );
        let captured: Vec<_> = display.iter().cloned().collect();
        let result = envelope_display(&captured, 0, 1.0, 0.0, 0.0, 8.0, 10);
        assert_eq!(result.valid, vec![true, true, false, true]);
        assert_eq!(result.time_s, vec![0.0, 2.0, 4.0, 6.0]);
        assert_eq!(result.max[3], 3.0);
    }
    #[test]
    fn envelopes_preserve_single_sample_pulses_and_zoom() {
        let mut values = vec![0.; 10000];
        values[5001] = 3.3;
        let result = envelope(&values, 1e6, 0., 0.01, 500);
        assert!(result.min.len() <= 500);
        assert_eq!(result.max.iter().copied().fold(0., f64::max), 3.3);
        let zoom = envelope(&values, 1e6, 0.005, 0.00001, 500);
        assert_eq!(zoom.step_s, 1e-6);
        assert_eq!(zoom.max[1], 3.3);
    }
    #[test]
    fn digital_envelopes_unpack_bits_and_discard_gaps() {
        let mut display = VecDeque::new();
        append_digital_display(
            &mut display,
            &[0b01, 0b11, 0b10, 0b00],
            100,
            2,
            10,
            0,
            false,
        );
        let captured: Vec<_> = display.iter().cloned().collect();
        let bit_zero =
            digital_envelope_display(&captured, 0, 1_000_000.0, 0.0001, 0.0, 0.000004, 10);
        assert_eq!(bit_zero.min, vec![1.0, 0.0]);
        assert_eq!(bit_zero.max, vec![1.0, 0.0]);
        let bit_one =
            digital_envelope_display(&captured, 1, 1_000_000.0, 0.0001, 0.0, 0.000004, 10);
        assert_eq!(bit_one.min, vec![0.0, 0.0]);
        assert_eq!(bit_one.max, vec![1.0, 1.0]);
        append_digital_display(&mut display, &[0b11], 105, 2, 10, 1, false);
        assert!(display.iter().any(|bucket| bucket.gap));
        assert_eq!(display.back().unwrap().sample_start, 105);
        append_digital_display(&mut display, &[], 106, 2, 10, 1, true);
        assert!(display.back().unwrap().gap);
    }
    #[test]
    fn stop_without_start_is_safe() {
        stop_blocking().unwrap();
    }
}
