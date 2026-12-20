use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[cfg(windows)]
mod leech;

pub const PAGE_SIZE: u64 = 4096;
const BATCH: usize = 256;
const STRESS_BATCH: u64 = 16;
const STRESS_PAUSE: Duration = Duration::from_millis(8);
const LEGACY_SPEED_DURATION: Duration = Duration::from_secs(5);
const MAX_SPEED_SECONDS: u64 = 600;
const THROUGHPUT_PAGES: u64 = 65_536;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Full,
    Speed,
    Throughput,
    Stress,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Algorithm {
    #[default]
    Auto,
    AsyncNormal,
    AsyncTiny,
    OldNormal,
    OldTiny,
}

impl Algorithm {
    pub const ALL: [Self; 5] = [
        Self::Auto,
        Self::AsyncNormal,
        Self::AsyncTiny,
        Self::OldNormal,
        Self::OldTiny,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::AsyncNormal => "Async Normal",
            Self::AsyncTiny => "Async Tiny",
            Self::OldNormal => "Old Normal",
            Self::OldTiny => "Old Tiny",
        }
    }
}

pub struct Options {
    pub mode: Mode,
    pub dll: PathBuf,
    pub algorithm: Algorithm,
    pub stress: Duration,
}

#[derive(Clone)]
pub struct Stats {
    pub mode: Mode,
    pub planned_pages: u64,
    pub passed: u64,
    pub failed: u64,
    pub elapsed: Duration,
    pub max_batch_time: Duration,
    pub progress: f32,
    pub finished: bool,
    pub speed_samples: std::sync::Arc<[u64]>,
}

impl Stats {
    pub fn mb_per_sec(&self) -> f64 {
        let secs = self.elapsed.as_secs_f64();
        if secs > 0.0 {
            self.passed as f64 * PAGE_SIZE as f64 / 1_000_000.0 / secs
        } else {
            0.0
        }
    }
}

#[derive(Clone, Copy)]
struct Range {
    first: u64,
    pages: u64,
}

trait Device {
    fn ranges(&mut self) -> Result<Vec<Range>, String>;
    fn read(&mut self, addr: u64, output: &mut [u8; PAGE_SIZE as usize]) -> bool;
    fn scatter(&mut self, addresses: &[u64]) -> Result<u64, String>;
}

#[cfg(windows)]
fn stress_stop_reason(
    batch_failed: u64,
    total_failed: u64,
    read_time: Duration,
) -> Option<&'static str> {
    if read_time >= Duration::from_millis(250) {
        Some("scatter batch took at least 250 ms")
    } else if batch_failed == STRESS_BATCH || total_failed >= 32 {
        Some("an entire batch failed or 32 pages failed in total")
    } else {
        None
    }
}

#[cfg(windows)]
pub fn run(options: Options, stop: &AtomicBool, update: impl FnMut(Stats)) -> Result<bool, String> {
    if stop.load(Ordering::Relaxed) {
        return Ok(false);
    }
    Connection::open(&options.dll)?.run(
        options.mode,
        options.algorithm,
        LEGACY_SPEED_DURATION,
        options.stress,
        stop,
        update,
    )
}

#[cfg(windows)]
pub struct Connection {
    device: leech::Leech,
    algorithm: Option<Algorithm>,
}

#[cfg(windows)]
impl Connection {
    pub fn open(path: &std::path::Path) -> Result<Self, String> {
        Ok(Self {
            device: leech::Leech::open(path, Algorithm::Auto)?,
            algorithm: Some(Algorithm::Auto),
        })
    }

    pub fn existing_device(&self) -> String {
        self.device.existing_device()
    }

    pub fn run(
        &mut self,
        mode: Mode,
        algorithm: Algorithm,
        speed: Duration,
        stress: Duration,
        stop: &AtomicBool,
        update: impl FnMut(Stats),
    ) -> Result<bool, String> {
        if stop.load(Ordering::Relaxed) {
            return Ok(false);
        }
        if self.algorithm != Some(algorithm) {
            self.algorithm = None;
            self.device.set_algorithm(algorithm)?;
            self.algorithm = Some(algorithm);
        }
        run_connected(&mut self.device, mode, speed, stress, stop, update)
    }
}

#[cfg(windows)]
fn run_connected(
    device: &mut impl Device,
    mode: Mode,
    speed: Duration,
    stress: Duration,
    stop: &AtomicBool,
    mut update: impl FnMut(Stats),
) -> Result<bool, String> {
    if matches!(mode, Mode::Speed | Mode::Full)
        && (!(1..=MAX_SPEED_SECONDS).contains(&speed.as_secs()) || speed.subsec_nanos() != 0)
    {
        return Err("Speed Test duration must be a whole number of seconds from 1 to 600".into());
    }
    let ranges = device.ranges()?;
    let total_pages = ranges
        .iter()
        .try_fold(0u64, |sum, range| sum.checked_add(range.pages))
        .filter(|&n| n > 0)
        .ok_or("No complete physical memory pages available")?;
    let stages: &[Mode] = match mode {
        Mode::Full => &[Mode::Speed, Mode::Throughput, Mode::Stress],
        Mode::Speed => &[Mode::Speed],
        Mode::Throughput => &[Mode::Throughput],
        Mode::Stress => &[Mode::Stress],
    };
    let mut buffer = [0; PAGE_SIZE as usize];
    let mut addresses = [0; BATCH];
    for &mode in stages {
        let target = match mode {
            Mode::Throughput => THROUGHPUT_PAGES.min(total_pages),
            _ => u64::MAX,
        };
        let duration = match mode {
            Mode::Speed => Some(speed),
            Mode::Stress => Some(stress),
            _ => None,
        };
        let start = Instant::now();
        let mut last_update = start;
        let mut tried = 0;
        let mut speed_counts = vec![
            0;
            if mode == Mode::Speed {
                speed.as_secs() as usize
            } else {
                0
            }
        ];
        let mut stats = Stats {
            mode,
            planned_pages: if mode == Mode::Throughput { target } else { 0 },
            passed: 0,
            failed: 0,
            elapsed: Duration::ZERO,
            max_batch_time: Duration::ZERO,
            progress: 0.0,
            finished: false,
            speed_samples: std::sync::Arc::default(),
        };
        update(stats.clone());
        while !stop.load(Ordering::Relaxed)
            && tried < target
            && duration.is_none_or(|limit| stats.elapsed < limit)
        {
            let count = match mode {
                Mode::Speed => 1,
                Mode::Stress => STRESS_BATCH,
                _ => (target - tried).min(BATCH as u64),
            };
            for (offset, address) in addresses[..count as usize].iter_mut().enumerate() {
                let page = (tried + offset as u64) % total_pages;
                *address = page_address(&ranges, page);
            }
            let read_started = (mode == Mode::Stress).then(Instant::now);
            let passed = if mode == Mode::Speed {
                u64::from(device.read(addresses[0], &mut buffer))
            } else {
                device.scatter(&addresses[..count as usize])?
            };
            let read_time = read_started.map(|start| start.elapsed());
            if let Some(time) = read_time {
                stats.max_batch_time = stats.max_batch_time.max(time);
            }
            if mode == Mode::Speed {
                speed_counts[stats.elapsed.as_secs() as usize] += passed;
            }
            stats.passed += passed;
            stats.failed += count - passed;
            tried += count;
            stats.elapsed = start.elapsed();
            stats.progress = duration.map_or_else(
                || tried as f32 / target as f32,
                |limit| (stats.elapsed.as_secs_f32() / limit.as_secs_f32()).min(1.0),
            );
            if let Some(read_time) = read_time
                && let Some(reason) = stress_stop_reason(count - passed, stats.failed, read_time)
            {
                let error = format!(
                    "Stress Test stopped: {reason}. Failed Pages: {}",
                    stats.failed
                );
                update(stats);
                return Err(error);
            }
            let completed_seconds = (stats.elapsed.as_secs() as usize).min(speed_counts.len());
            let sample_due = completed_seconds > stats.speed_samples.len();
            if sample_due {
                stats.speed_samples = std::sync::Arc::from(&speed_counts[..completed_seconds]);
            }
            if sample_due || last_update.elapsed() >= Duration::from_millis(100) {
                update(stats.clone());
                last_update = Instant::now();
            }
            if mode == Mode::Stress && !stop.load(Ordering::Relaxed) {
                let remaining = stress.saturating_sub(start.elapsed());
                if !remaining.is_zero() {
                    std::thread::sleep(STRESS_PAUSE.min(remaining));
                }
                stats.elapsed = start.elapsed();
            }
        }
        let cancelled = stop.load(Ordering::Relaxed);
        stats.finished = !cancelled;
        if stats.finished {
            stats.progress = 1.0;
        }
        update(stats);
        if cancelled {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(not(windows))]
pub fn run(_: Options, _: &AtomicBool, _: impl FnMut(Stats)) -> Result<bool, String> {
    Err("DMA benchmarking requires Windows".into())
}

fn page_address(ranges: &[Range], mut page: u64) -> u64 {
    for range in ranges {
        if page < range.pages {
            return range.first + page * PAGE_SIZE;
        }
        page -= range.pages;
    }
    unreachable!("page index is bounded by the total map page count")
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn stress_stops_on_failed_or_slow_batches() {
        assert!(stress_stop_reason(1, 31, Duration::from_millis(249)).is_none());
        assert!(stress_stop_reason(STRESS_BATCH, STRESS_BATCH, Duration::ZERO).is_some());
        assert!(stress_stop_reason(1, 32, Duration::ZERO).is_some());
        assert!(stress_stop_reason(0, 0, Duration::from_millis(250)).is_some());
    }

    #[test]
    fn missing_dll_cannot_produce_measurements() {
        let options = Options {
            mode: Mode::Speed,
            dll: PathBuf::new(),
            algorithm: Algorithm::Auto,
            stress: Duration::from_secs(1),
        };
        assert!(
            run(options, &AtomicBool::new(false), |_| panic!(
                "unexpected measurement"
            ))
            .is_err()
        );
    }
}
