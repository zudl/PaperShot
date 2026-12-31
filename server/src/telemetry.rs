//! Numbers of this process, in memory only: a restart forgets them.

use std::fmt::Display;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use rustix::time::{ClockId, clock_gettime};

use crate::app::system_clock;

const SLOT: Duration = Duration::from_secs(5 * 60);
const SLOTS: usize = 24 * 12;
const MESSAGES: usize = 8;

#[derive(Clone, Copy)]
pub enum Event {
    Request,
    Error,
    SignInFailed,
}

#[derive(Clone, Copy, Default)]
struct Slot {
    /// Counted from the start of the process, from 1.
    number: u64,
    events: [u32; 3],
    cpu: Duration,
}

#[derive(Clone, Copy)]
pub struct Failure {
    pub reason: &'static str,
    pub times: u32,
    pub last_at: i64,
}

struct State {
    start: Instant,
    started_at: i64,
    slots: [Slot; SLOTS],
    cpu: Duration,
    failures: Vec<Failure>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| {
    Mutex::new(State {
        start: Instant::now(),
        started_at: system_clock(),
        slots: [Slot::default(); SLOTS],
        cpu: Duration::ZERO,
        failures: Vec::new(),
    })
});
static UPLOADS: AtomicU32 = AtomicU32::new(0);

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

impl State {
    fn number(&self) -> u64 {
        self.start.elapsed().as_secs() / SLOT.as_secs() + 1
    }

    fn slot(&mut self) -> &mut Slot {
        let number = self.number();
        let slot = &mut self.slots[number as usize % SLOTS];
        if slot.number != number {
            *slot = Slot {
                number,
                ..Slot::default()
            };
        }
        slot
    }

    fn sample(&mut self) {
        let time = clock_gettime(ClockId::ProcessCPUTime);
        let cpu = Duration::new(time.tv_sec as u64, time.tv_nsec as u32);
        let new = cpu.saturating_sub(self.cpu);
        self.cpu = cpu;
        self.slot().cpu += new;
    }

    fn period(&self, slots: usize) -> Period {
        let oldest = (self.number() + 1).saturating_sub(slots as u64).max(1);
        let mut period = Period::default();
        let mut cpu = Duration::ZERO;
        for slot in self.slots.iter().filter(|slot| slot.number >= oldest) {
            for (sum, events) in period.events.iter_mut().zip(slot.events) {
                *sum += u64::from(events);
            }
            cpu += slot.cpu;
        }
        let begin = SLOT * (oldest - 1) as u32;
        let time = self.start.elapsed().saturating_sub(begin);
        period.cpu_percent = 100.0 * cpu.as_secs_f64() / time.as_secs_f64().max(1.0);
        period
    }
}

#[derive(Default)]
pub struct Period {
    events: [u64; 3],
    pub cpu_percent: f64,
}

impl Period {
    pub fn count(&self, event: Event) -> u64 {
        self.events[event as usize]
    }
}

pub struct Snapshot {
    pub started_at: i64,
    pub hour: Period,
    pub day: Period,
    pub uploads: u32,
    /// Without the pages of the program file; only Linux tells.
    pub memory: Option<u64>,
    /// The latest first.
    pub failures: Vec<Failure>,
}

/// Also marks the start of the process; later once a minute, for the use of the CPU by time.
pub fn sample() {
    state().sample();
}

pub fn count(event: Event) {
    state().slot().events[event as usize] += 1;
}

/// The administrators see only the reason: details can hold a path, an address or the id of a link.
pub fn error(reason: &'static str, details: impl Display) {
    println!("ERROR {details}");
    let mut state = state();
    state.slot().events[Event::Error as usize] += 1;
    let known = state.failures.iter().position(|old| old.reason == reason);
    let times = known.map_or(0, |known| state.failures.remove(known).times);
    state.failures.insert(
        0,
        Failure {
            reason,
            times: times + 1,
            last_at: system_clock(),
        },
    );
    state.failures.truncate(MESSAGES);
}

pub struct Upload;

impl Upload {
    pub fn begin() -> Self {
        UPLOADS.fetch_add(1, Relaxed);
        Self
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        UPLOADS.fetch_sub(1, Relaxed);
    }
}

pub fn snapshot() -> Snapshot {
    let memory = memory();
    let mut state = state();
    state.sample();
    Snapshot {
        started_at: state.started_at,
        hour: state.period(12),
        day: state.period(SLOTS),
        uploads: UPLOADS.load(Relaxed),
        memory,
        failures: state.failures.clone(),
    }
}

fn memory() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("RssAnon:"))?;
    let kib: u64 = line.trim().strip_suffix(" kB")?.parse().ok()?;
    Some(kib * 1024)
}
