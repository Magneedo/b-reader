//! Background work. Results come back as closures the interface runs between
//! frames, so nothing but the interface thread touches its state.

use std::any::Any;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

/// Requests of one kind wait for each other, never for the other kinds.
#[derive(Clone, Copy)]
pub enum Kind {
    /// What the person asked for: syncs, imports, downloads.
    Action,
    /// Pictures and pages, newest first: what is on screen now matters most.
    Picture,
    /// Short writes to the database, one after the other.
    Write,
}

/// Threads per kind.
const THREADS: [usize; 3] = [4, 4, 1];

type Job = Box<dyn FnOnce() + Send>;
type Reply = Box<dyn FnOnce(&mut dyn Any) + Send>;

#[derive(Default)]
struct Queue {
    jobs: Mutex<(VecDeque<Job>, usize, usize)>,
    ready: Condvar,
}

const PICTURES_WAITING: usize = 64;

fn queues() -> &'static [Queue; 3] {
    static QUEUES: OnceLock<[Queue; 3]> = OnceLock::new();
    QUEUES.get_or_init(Default::default)
}

/// Runs `work` on another thread. Threads start when needed, a few per
/// kind, and end after some seconds without work.
pub fn run(kind: Kind, work: impl FnOnce() + Send + 'static) {
    let queue = &queues()[kind as usize];
    let mut q = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
    match kind {
        Kind::Action | Kind::Write => q.0.push_back(Box::new(work)),
        Kind::Picture => {
            // Scrolled past long ago; asked for again when it comes back.
            q.0.truncate(PICTURES_WAITING - 1);
            q.0.push_front(Box::new(work));
        }
    }
    drop(q);
    if BEGUN.load(Ordering::Acquire) {
        help(kind);
    }
}

static BEGUN: AtomicBool = AtomicBool::new(false);

/// Lets the work start. The platform's shell calls it once the first frame is
/// out, which would only come later with every core busy.
pub fn begin() {
    if BEGUN.swap(true, Ordering::AcqRel) {
        return;
    }
    for kind in [Kind::Action, Kind::Picture, Kind::Write] {
        let waiting = queues()[kind as usize].jobs.lock().map_or(0, |q| q.0.len());
        (0..waiting.min(THREADS[kind as usize])).for_each(|_| help(kind));
    }
}

/// Gets a thread to work on the queue, a new one if all are busy.
fn help(kind: Kind) {
    let queue = &queues()[kind as usize];
    let mut q = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
    let (threads, idle) = (q.1, q.2);
    if idle >= q.0.len() || threads >= THREADS[kind as usize] {
        queue.ready.notify_one();
        return;
    }
    q.1 += 1;
    drop(q);
    let started = std::thread::Builder::new().spawn(move || {
        let mut q = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(job) = q.0.pop_front() {
                drop(q);
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                q = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
                continue;
            }
            q.2 += 1;
            let wait = std::time::Duration::from_secs(10);
            let (guard, late) = queue
                .ready
                .wait_timeout(q, wait)
                .unwrap_or_else(|e| e.into_inner());
            q = guard;
            q.2 -= 1;
            if late.timed_out() && q.0.is_empty() {
                q.1 -= 1;
                return;
            }
        }
    });
    if started.is_err() {
        let mut q = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        q.1 -= 1;
    }
}

/// Whether work goes on or waits.
#[cfg(feature = "kobo")]
pub fn busy() -> bool {
    queues().iter().any(|queue| {
        let q = queue.jobs.lock().unwrap_or_else(|e| e.into_inner());
        !q.0.is_empty() || q.1 > q.2
    })
}

static REPLIES: Mutex<Vec<Reply>> = Mutex::new(Vec::new());
/// Reaches the interface thread; set by the platform's shell.
pub static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Has the interface run `reply` on its state soon.
pub fn reply<T: 'static>(reply: impl FnOnce(&mut T) + Send + 'static) {
    let reply: Reply = Box::new(move |state| {
        if let Some(state) = state.downcast_mut() {
            reply(state);
        }
    });
    let mut all = REPLIES.lock().unwrap_or_else(|e| e.into_inner());
    all.push(reply);
    drop(all);
    wake();
}

/// Has the interface look again: something it shows has changed.
pub fn wake() {
    if let Some(wake) = WAKE.get() {
        wake();
    }
}

/// Replies that arrived since the last call.
pub fn replies() -> Vec<Reply> {
    std::mem::take(&mut *REPLIES.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Waits until everything to be written is, before the app ends.
pub fn finish() {
    begin();
    let (done, wait) = std::sync::mpsc::channel();
    run(Kind::Write, move || {
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(std::time::Duration::from_secs(3));
}
