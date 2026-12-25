use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};

use async_channel::{Receiver, Sender};

use super::jobs::{
    CancellationToken, Job, JobError, JobExecutor, JobId, JobOutcome, JobRequest, JobResult,
    LockMode, OperationId, PathLock,
};

#[derive(Clone, Debug)]
pub struct JobTicket {
    pub job_id: JobId,
    pub operation_id: OperationId,
    pub cancellation: CancellationToken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoordinatorError {
    ShutDown,
    RelativeLockPath(PathBuf),
    SpawnFailed(String),
}

impl fmt::Display for CoordinatorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ShutDown => formatter.write_str("filesystem coordinator is shut down"),
            Self::RelativeLockPath(path) => {
                write!(formatter, "lock path must be absolute: {}", path.display())
            }
            Self::SpawnFailed(message) => {
                write!(formatter, "failed to start filesystem worker: {message}")
            }
        }
    }
}

impl std::error::Error for CoordinatorError {}

struct PendingJob {
    job: Job,
    cancellation: CancellationToken,
}

struct ActiveJob {
    cancellation: CancellationToken,
    locks: Vec<PathLock>,
}

#[derive(Default)]
struct SchedulerState {
    shutting_down: bool,
    pending: VecDeque<PendingJob>,
    active: HashMap<JobId, ActiveJob>,
}

struct Shared {
    state: Mutex<SchedulerState>,
    ready: Condvar,
    result_tx: Sender<JobResult>,
}

impl Shared {
    fn deliver(&self, result: JobResult) {
        let _ = self.result_tx.try_send(result);
    }
}

pub struct Coordinator {
    shared: Arc<Shared>,
    result_rx: Receiver<JobResult>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    next_job_id: AtomicU64,
    worker_count: usize,
}

impl Coordinator {
    pub fn new(executor: impl JobExecutor + 'static) -> Result<Self, CoordinatorError> {
        Self::start(Arc::new(executor), worker_pool_size())
    }

    fn start(
        executor: Arc<dyn JobExecutor>,
        worker_count: usize,
    ) -> Result<Self, CoordinatorError> {
        let (result_tx, result_rx) = async_channel::unbounded();
        let shared = Arc::new(Shared {
            state: Mutex::new(SchedulerState::default()),
            ready: Condvar::new(),
            result_tx,
        });
        let worker_count = worker_count.max(1);
        let mut workers = Vec::with_capacity(worker_count);

        for index in 0..worker_count {
            let worker_shared = Arc::clone(&shared);
            let worker_executor = Arc::clone(&executor);
            let spawned = thread::Builder::new()
                .name(format!("fs-worker-{index}"))
                .spawn(move || worker_loop(worker_shared, worker_executor));
            match spawned {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    {
                        let mut state = lock(&shared.state);
                        state.shutting_down = true;
                        shared.ready.notify_all();
                    }
                    for handle in workers {
                        let _ = handle.join();
                    }
                    return Err(CoordinatorError::SpawnFailed(error.to_string()));
                }
            }
        }

        Ok(Self {
            shared,
            result_rx,
            workers: Mutex::new(workers),
            next_job_id: AtomicU64::new(1),
            worker_count,
        })
    }

    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    pub fn results(&self) -> Receiver<JobResult> {
        self.result_rx.clone()
    }

    pub fn submit(
        &self,
        operation_id: OperationId,
        request: JobRequest,
        locks: Vec<PathLock>,
    ) -> Result<JobTicket, CoordinatorError> {
        let normalized_locks = normalize_locks(locks)?;
        let job_id = JobId(self.next_job_id.fetch_add(1, Ordering::Relaxed));
        let cancellation = CancellationToken::new();
        let job = Job {
            id: job_id,
            operation_id,
            request,
            locks: normalized_locks,
        };

        {
            let mut state = lock(&self.shared.state);
            if state.shutting_down {
                return Err(CoordinatorError::ShutDown);
            }
            state.pending.push_back(PendingJob {
                job,
                cancellation: cancellation.clone(),
            });
            self.shared.ready.notify_all();
        }

        Ok(JobTicket {
            job_id,
            operation_id,
            cancellation,
        })
    }

    pub fn submit_request(
        &self,
        operation_id: OperationId,
        request: JobRequest,
    ) -> Result<JobTicket, CoordinatorError> {
        let locks = request.path_locks();
        self.submit(operation_id, request, locks)
    }

    pub fn cancel(&self, job_id: JobId) -> bool {
        let (found, removed) = {
            let mut state = lock(&self.shared.state);
            if let Some(index) = state
                .pending
                .iter()
                .position(|pending| pending.job.id == job_id)
            {
                let pending = state.pending.remove(index).expect("pending index exists");
                pending.cancellation.cancel();
                self.shared.ready.notify_all();
                (true, Some(pending))
            } else if let Some(active) = state.active.get(&job_id) {
                active.cancellation.cancel();
                (true, None)
            } else {
                (false, None)
            }
        };

        if let Some(pending) = removed {
            self.shared.deliver(JobResult::cancelled(&pending.job));
        }

        found
    }

    pub fn cancel_all(&self) -> usize {
        let (pending, active_count) = {
            let mut state = lock(&self.shared.state);
            let pending: Vec<PendingJob> = state.pending.drain(..).collect();
            for pending_job in &pending {
                pending_job.cancellation.cancel();
            }
            let active_count = state.active.len();
            for active in state.active.values() {
                active.cancellation.cancel();
            }
            self.shared.ready.notify_all();
            (pending, active_count)
        };

        let count = pending.len() + active_count;
        for pending_job in pending {
            self.shared.deliver(JobResult::cancelled(&pending_job.job));
        }
        count
    }

    pub fn shutdown(&self) {
        {
            let mut state = lock(&self.shared.state);
            state.shutting_down = true;
            self.shared.ready.notify_all();
        }
        self.join_workers();
    }

    pub fn shutdown_now(&self) {
        let pending = {
            let mut state = lock(&self.shared.state);
            state.shutting_down = true;
            let pending: Vec<PendingJob> = state.pending.drain(..).collect();
            for pending_job in &pending {
                pending_job.cancellation.cancel();
            }
            for active in state.active.values() {
                active.cancellation.cancel();
            }
            self.shared.ready.notify_all();
            pending
        };

        for pending_job in pending {
            self.shared.deliver(JobResult::cancelled(&pending_job.job));
        }
        self.join_workers();
    }

    fn join_workers(&self) {
        let mut workers = lock(&self.workers);
        for handle in workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for Coordinator {
    fn drop(&mut self) {
        self.shutdown_now();
    }
}

fn worker_pool_size() -> usize {
    thread::available_parallelism()
        .map(|parallelism| parallelism.get().clamp(1, 4))
        .unwrap_or(1)
}

fn worker_loop(shared: Arc<Shared>, executor: Arc<dyn JobExecutor>) {
    while let Some(pending) = take_next_job(&shared) {
        let PendingJob { job, cancellation } = pending;
        let outcome = if cancellation.is_cancelled() {
            JobOutcome::Cancelled
        } else {
            catch_unwind(AssertUnwindSafe(|| executor.execute(&job, &cancellation)))
                .unwrap_or_else(|_| JobOutcome::Failed(JobError::new("Filesystem job panicked")))
        };

        {
            let mut state = lock(&shared.state);
            state.active.remove(&job.id);
            shared.ready.notify_all();
        }

        shared.deliver(JobResult {
            job_id: job.id,
            operation_id: job.operation_id,
            outcome,
        });
    }
}

fn take_next_job(shared: &Shared) -> Option<PendingJob> {
    let mut state = lock(&shared.state);
    loop {
        if let Some(index) = find_dispatchable(&state.pending, &state.active) {
            let pending = state
                .pending
                .remove(index)
                .expect("dispatchable pending job exists");
            state.active.insert(
                pending.job.id,
                ActiveJob {
                    cancellation: pending.cancellation.clone(),
                    locks: pending.job.locks.clone(),
                },
            );
            return Some(pending);
        }

        if state.shutting_down && state.pending.is_empty() {
            return None;
        }

        state = shared
            .ready
            .wait(state)
            .unwrap_or_else(|poisoned| poisoned.into_inner());
    }
}

fn find_dispatchable(
    pending: &VecDeque<PendingJob>,
    active: &HashMap<JobId, ActiveJob>,
) -> Option<usize> {
    for (index, candidate) in pending.iter().enumerate() {
        let blocked_by_active = active
            .values()
            .any(|active_job| locks_conflict(&candidate.job.locks, &active_job.locks));
        if blocked_by_active {
            continue;
        }

        let blocked_by_earlier = pending
            .iter()
            .take(index)
            .any(|earlier| locks_conflict(&candidate.job.locks, &earlier.job.locks));
        if blocked_by_earlier {
            continue;
        }

        return Some(index);
    }
    None
}

fn locks_conflict(left: &[PathLock], right: &[PathLock]) -> bool {
    left.iter().any(|left_lock| {
        right
            .iter()
            .any(|right_lock| lock_conflicts(left_lock, right_lock))
    })
}

fn lock_conflicts(left: &PathLock, right: &PathLock) -> bool {
    if left.mode == LockMode::Read && right.mode == LockMode::Read {
        return false;
    }
    paths_overlap(&left.path, &right.path)
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn normalize_locks(locks: Vec<PathLock>) -> Result<Vec<PathLock>, CoordinatorError> {
    let mut normalized: Vec<PathLock> = Vec::with_capacity(locks.len());
    for lock in locks {
        let path = normalize_lock_path(&lock.path)?;
        if let Some(index) = normalized.iter().position(|existing| existing.path == path) {
            if lock.mode == LockMode::Write {
                normalized[index].mode = LockMode::Write;
            }
        } else {
            normalized.push(PathLock {
                path,
                mode: lock.mode,
            });
        }
    }
    Ok(normalized)
}

fn normalize_lock_path(path: &Path) -> Result<PathBuf, CoordinatorError> {
    if !path.is_absolute() {
        return Err(CoordinatorError::RelativeLockPath(path.to_path_buf()));
    }

    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    Ok(normalized)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use async_channel::Receiver;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::fs::jobs::{
        CancellationToken, Job, JobError, JobExecutor, JobId, JobOutcome, JobOutput, JobRequest,
        JobResult, OperationId, PathLock,
    };

    struct GateState {
        started: Vec<OperationId>,
        released: bool,
    }

    struct TestGate {
        state: Mutex<GateState>,
        changed: Condvar,
    }

    impl TestGate {
        fn new() -> Self {
            Self {
                state: Mutex::new(GateState {
                    started: Vec::new(),
                    released: false,
                }),
                changed: Condvar::new(),
            }
        }

        fn arrive_and_wait(&self, operation_id: OperationId) {
            let mut state = lock(&self.state);
            state.started.push(operation_id);
            self.changed.notify_all();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !state.released && Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let wait = remaining.min(Duration::from_millis(50));
                let (next_state, _) = self
                    .changed
                    .wait_timeout(state, wait)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state = next_state;
            }
        }

        fn started(&self) -> Vec<OperationId> {
            lock(&self.state).started.clone()
        }

        fn release_all(&self) {
            let mut state = lock(&self.state);
            state.released = true;
            self.changed.notify_all();
        }
    }

    fn abs(path: &str) -> PathBuf {
        PathBuf::from(path)
    }

    fn test_coordinator<E: JobExecutor + 'static>(executor: E, workers: usize) -> Coordinator {
        Coordinator::start(Arc::new(executor), workers).expect("start test coordinator")
    }

    fn wait_until(condition: impl Fn() -> bool, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        condition()
    }

    fn result_with_timeout(receiver: &Receiver<JobResult>, timeout: Duration) -> JobResult {
        let deadline = Instant::now() + timeout;
        loop {
            match receiver.try_recv() {
                Ok(result) => return result,
                Err(async_channel::TryRecvError::Empty) => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for job result"
                    );
                    thread::sleep(Duration::from_millis(1));
                }
                Err(async_channel::TryRecvError::Closed) => panic!("result channel closed"),
            }
        }
    }

    fn collect_results(receiver: &Receiver<JobResult>, count: usize) -> Vec<JobResult> {
        (0..count)
            .map(|_| result_with_timeout(receiver, Duration::from_secs(5)))
            .collect()
    }

    #[test]
    fn path_lock_conflicts_follow_ancestor_and_mode_rules() {
        let write_dir = PathLock::write("/ws/folder");
        let write_child = PathLock::write("/ws/folder/child");
        let read_dir = PathLock::read("/ws/folder");
        let read_child = PathLock::read("/ws/folder/child");
        let read_sibling = PathLock::read("/ws/folder2");
        let write_sibling = PathLock::write("/ws/folder2");

        assert!(lock_conflicts(&write_dir, &write_child));
        assert!(lock_conflicts(&write_child, &write_dir));
        assert!(lock_conflicts(&read_dir, &write_child));
        assert!(lock_conflicts(&write_dir, &read_child));
        assert!(lock_conflicts(&write_dir, &write_dir));
        assert!(!lock_conflicts(&read_dir, &read_child));
        assert!(!lock_conflicts(&read_dir, &PathLock::read("/ws/folder")));
        assert!(!lock_conflicts(&read_sibling, &write_dir));
        assert!(!lock_conflicts(&write_sibling, &write_dir));
    }

    #[test]
    fn lock_paths_are_normalized_and_must_be_absolute() {
        let normalized = normalize_locks(vec![PathLock::read("/ws/a/../b/./c")])
            .expect("absolute lock path normalizes");
        assert_eq!(normalized, vec![PathLock::read("/ws/b/c")]);

        let merged = normalize_locks(vec![PathLock::read("/ws/a"), PathLock::write("/ws/a")])
            .expect("duplicate locks merge");
        assert_eq!(merged, vec![PathLock::write("/ws/a")]);

        let rejected = normalize_locks(vec![PathLock::read("relative/path")]);
        assert!(matches!(
            rejected,
            Err(CoordinatorError::RelativeLockPath(_))
        ));
    }

    #[test]
    fn conflicting_jobs_run_in_fifo_order() {
        let gate = Arc::new(TestGate::new());
        let executor_gate = Arc::clone(&gate);
        let coordinator = test_coordinator(
            move |job: &Job, _: &CancellationToken| {
                executor_gate.arrive_and_wait(job.operation_id);
                JobOutcome::Success(JobOutput::Unit)
            },
            4,
        );
        let results = coordinator.results();

        let first = coordinator
            .submit(
                OperationId(1),
                JobRequest::Trash {
                    paths: vec![abs("/ws/tree")],
                },
                vec![PathLock::write("/ws/tree")],
            )
            .expect("submit first job");
        assert!(wait_until(
            || gate.started() == vec![OperationId(1)],
            Duration::from_secs(5)
        ));

        let second = coordinator
            .submit(
                OperationId(2),
                JobRequest::Trash {
                    paths: vec![abs("/ws/tree/child")],
                },
                vec![PathLock::write("/ws/tree/child")],
            )
            .expect("submit second job");
        let third = coordinator
            .submit(
                OperationId(3),
                JobRequest::Trash {
                    paths: vec![abs("/ws/tree")],
                },
                vec![PathLock::write("/ws/tree")],
            )
            .expect("submit third job");

        thread::sleep(Duration::from_millis(50));
        assert_eq!(gate.started(), vec![OperationId(1)]);

        gate.release_all();
        let delivered = collect_results(&results, 3);

        assert_eq!(
            gate.started(),
            vec![OperationId(1), OperationId(2), OperationId(3)]
        );
        assert!(delivered.iter().all(JobResult::is_success));
        let delivered_ids: Vec<JobId> = delivered.iter().map(|result| result.job_id).collect();
        assert!(delivered_ids.contains(&first.job_id));
        assert!(delivered_ids.contains(&second.job_id));
        assert!(delivered_ids.contains(&third.job_id));

        coordinator.shutdown();
    }

    #[test]
    fn disjoint_jobs_run_concurrently() {
        let gate = Arc::new(TestGate::new());
        let executor_gate = Arc::clone(&gate);
        let coordinator = test_coordinator(
            move |job: &Job, _: &CancellationToken| {
                executor_gate.arrive_and_wait(job.operation_id);
                JobOutcome::Success(JobOutput::Unit)
            },
            4,
        );
        let results = coordinator.results();

        coordinator
            .submit(
                OperationId(1),
                JobRequest::Trash {
                    paths: vec![abs("/ws/a")],
                },
                vec![PathLock::write("/ws/a")],
            )
            .expect("submit first job");
        coordinator
            .submit(
                OperationId(2),
                JobRequest::Trash {
                    paths: vec![abs("/ws/b")],
                },
                vec![PathLock::write("/ws/b")],
            )
            .expect("submit second job");

        let both_started = wait_until(|| gate.started().len() == 2, Duration::from_secs(5));
        let started_before_release = gate.started();
        gate.release_all();
        let delivered = collect_results(&results, 2);

        assert!(
            both_started,
            "disjoint jobs did not start together: {started_before_release:?}"
        );
        assert_eq!(started_before_release.len(), 2);
        assert!(delivered.iter().all(JobResult::is_success));

        coordinator.shutdown();
    }

    #[test]
    fn read_locks_share_and_block_conflicting_writes() {
        let gate = Arc::new(TestGate::new());
        let executor_gate = Arc::clone(&gate);
        let coordinator = test_coordinator(
            move |job: &Job, _: &CancellationToken| {
                executor_gate.arrive_and_wait(job.operation_id);
                JobOutcome::Success(JobOutput::Unit)
            },
            4,
        );
        let results = coordinator.results();

        coordinator
            .submit(
                OperationId(1),
                JobRequest::ScanWorkspace {
                    root: abs("/ws/tree"),
                },
                vec![PathLock::read("/ws/tree")],
            )
            .expect("submit first read job");
        coordinator
            .submit(
                OperationId(2),
                JobRequest::ScanWorkspace {
                    root: abs("/ws/tree/file"),
                },
                vec![PathLock::read("/ws/tree/file")],
            )
            .expect("submit second read job");

        assert!(wait_until(
            || gate.started().len() == 2,
            Duration::from_secs(5)
        ));

        coordinator
            .submit(
                OperationId(3),
                JobRequest::Trash {
                    paths: vec![abs("/ws/tree/file")],
                },
                vec![PathLock::write("/ws/tree/file")],
            )
            .expect("submit write job");

        thread::sleep(Duration::from_millis(50));
        assert_eq!(gate.started().len(), 2);

        gate.release_all();
        let delivered = collect_results(&results, 3);

        assert_eq!(gate.started().len(), 3);
        assert_eq!(gate.started()[2], OperationId(3));
        assert!(delivered.iter().all(JobResult::is_success));

        coordinator.shutdown();
    }

    #[test]
    fn crossed_multi_lock_jobs_finish_without_deadlock() {
        let coordinator = test_coordinator(
            |job: &Job, _: &CancellationToken| {
                JobOutcome::Success(JobOutput::Paths(vec![PathBuf::from(format!(
                    "/ws/done/{}",
                    job.operation_id.0
                ))]))
            },
            4,
        );
        let results = coordinator.results();

        coordinator
            .submit(
                OperationId(1),
                JobRequest::Rename {
                    source: abs("/ws/a"),
                    destination: abs("/ws/b"),
                },
                vec![PathLock::write("/ws/a"), PathLock::write("/ws/b")],
            )
            .expect("submit first crossed job");
        coordinator
            .submit(
                OperationId(2),
                JobRequest::Rename {
                    source: abs("/ws/b"),
                    destination: abs("/ws/a"),
                },
                vec![PathLock::write("/ws/b"), PathLock::write("/ws/a")],
            )
            .expect("submit second crossed job");

        let delivered = collect_results(&results, 2);
        assert_eq!(delivered.len(), 2);
        assert!(delivered.iter().all(JobResult::is_success));

        coordinator.shutdown();
    }

    #[test]
    fn results_include_ids_and_output_or_error() {
        let coordinator = test_coordinator(
            |job: &Job, _: &CancellationToken| {
                if job.operation_id == OperationId(1) {
                    JobOutcome::Success(JobOutput::Paths(vec![PathBuf::from(format!(
                        "/out/{}",
                        job.id.0
                    ))]))
                } else {
                    JobOutcome::Failed(JobError::with_cause(
                        "Could not create folder",
                        "Permission denied",
                    ))
                }
            },
            2,
        );
        let results = coordinator.results();

        let first = coordinator
            .submit_request(
                OperationId(1),
                JobRequest::CreateFolder {
                    parent: abs("/ws"),
                    name: "new".to_string(),
                },
            )
            .expect("submit first job");
        let second = coordinator
            .submit_request(
                OperationId(2),
                JobRequest::CreateFolder {
                    parent: abs("/ws"),
                    name: "other".to_string(),
                },
            )
            .expect("submit second job");

        let delivered = collect_results(&results, 2);

        let first_result = delivered
            .iter()
            .find(|result| result.job_id == first.job_id)
            .expect("first result delivered");
        assert_eq!(first_result.operation_id, OperationId(1));
        assert_eq!(
            first_result.output(),
            Some(&JobOutput::Paths(vec![PathBuf::from(format!(
                "/out/{}",
                first.job_id.0
            ))]))
        );
        assert!(first_result.error().is_none());

        let second_result = delivered
            .iter()
            .find(|result| result.job_id == second.job_id)
            .expect("second result delivered");
        assert_eq!(second_result.operation_id, OperationId(2));
        assert_eq!(
            second_result.error().map(|error| error.message.as_str()),
            Some("Could not create folder")
        );
        assert_eq!(
            second_result
                .error()
                .and_then(|error| error.cause.as_deref()),
            Some("Permission denied")
        );
        assert!(second_result.output().is_none());

        coordinator.shutdown();
    }

    #[test]
    fn cancelling_queued_job_delivers_cancelled_and_keeps_running_job() {
        let gate = Arc::new(TestGate::new());
        let executor_gate = Arc::clone(&gate);
        let coordinator = test_coordinator(
            move |job: &Job, _: &CancellationToken| {
                executor_gate.arrive_and_wait(job.operation_id);
                JobOutcome::Success(JobOutput::Unit)
            },
            4,
        );
        let results = coordinator.results();

        let first = coordinator
            .submit(
                OperationId(1),
                JobRequest::Trash {
                    paths: vec![abs("/ws/tree")],
                },
                vec![PathLock::write("/ws/tree")],
            )
            .expect("submit first job");
        assert!(wait_until(
            || gate.started() == vec![OperationId(1)],
            Duration::from_secs(5)
        ));

        let second = coordinator
            .submit(
                OperationId(2),
                JobRequest::Trash {
                    paths: vec![abs("/ws/tree/child")],
                },
                vec![PathLock::write("/ws/tree/child")],
            )
            .expect("submit second job");

        assert!(coordinator.cancel(second.job_id));
        assert!(!coordinator.cancel(second.job_id));
        assert!(!coordinator.cancel(JobId(9999)));

        let cancelled = result_with_timeout(&results, Duration::from_secs(5));
        assert_eq!(cancelled.job_id, second.job_id);
        assert_eq!(cancelled.operation_id, OperationId(2));
        assert!(cancelled.is_cancelled());
        assert_eq!(gate.started(), vec![OperationId(1)]);

        gate.release_all();
        let first_result = result_with_timeout(&results, Duration::from_secs(5));
        assert_eq!(first_result.job_id, first.job_id);
        assert!(first_result.is_success());

        coordinator.shutdown();
    }

    #[test]
    fn cancelling_running_job_signals_token_and_reports_cancelled() {
        let started = Arc::new(AtomicBool::new(false));
        let observed = Arc::new(AtomicBool::new(false));
        let executor_started = Arc::clone(&started);
        let executor_observed = Arc::clone(&observed);
        let coordinator = test_coordinator(
            move |_: &Job, cancellation: &CancellationToken| {
                executor_started.store(true, Ordering::Release);
                let deadline = Instant::now() + Duration::from_secs(5);
                while Instant::now() < deadline {
                    if cancellation.is_cancelled() {
                        executor_observed.store(true, Ordering::Release);
                        return JobOutcome::Cancelled;
                    }
                    thread::sleep(Duration::from_millis(1));
                }
                JobOutcome::Failed(JobError::new("test cancellation timed out"))
            },
            2,
        );
        let results = coordinator.results();

        let ticket = coordinator
            .submit(
                OperationId(1),
                JobRequest::Trash {
                    paths: vec![abs("/ws/a")],
                },
                vec![PathLock::write("/ws/a")],
            )
            .expect("submit running job");
        assert!(wait_until(
            || started.load(Ordering::Acquire),
            Duration::from_secs(5)
        ));

        assert!(coordinator.cancel(ticket.job_id));
        let result = result_with_timeout(&results, Duration::from_secs(5));
        assert_eq!(result.job_id, ticket.job_id);
        assert!(result.is_cancelled());
        assert!(observed.load(Ordering::Acquire));

        coordinator.shutdown();
    }

    #[test]
    fn graceful_shutdown_finishes_pending_jobs_and_rejects_new_work() {
        let coordinator = test_coordinator(
            |job: &Job, _: &CancellationToken| {
                JobOutcome::Success(JobOutput::Paths(vec![PathBuf::from(format!(
                    "/done/{}",
                    job.operation_id.0
                ))]))
            },
            2,
        );
        let results = coordinator.results();

        let first = coordinator
            .submit(
                OperationId(1),
                JobRequest::ScanWorkspace { root: abs("/ws") },
                vec![PathLock::read("/ws")],
            )
            .expect("submit first job");
        let second = coordinator
            .submit(
                OperationId(2),
                JobRequest::Trash {
                    paths: vec![abs("/ws/a")],
                },
                vec![PathLock::write("/ws/a")],
            )
            .expect("submit second job");

        coordinator.shutdown();

        let delivered = collect_results(&results, 2);
        assert_eq!(delivered.len(), 2);
        assert!(delivered.iter().all(JobResult::is_success));
        let delivered_ids: Vec<JobId> = delivered.iter().map(|result| result.job_id).collect();
        assert!(delivered_ids.contains(&first.job_id));
        assert!(delivered_ids.contains(&second.job_id));

        let rejected = coordinator.submit(
            OperationId(3),
            JobRequest::Trash {
                paths: vec![abs("/ws/b")],
            },
            vec![PathLock::write("/ws/b")],
        );
        assert!(matches!(rejected, Err(CoordinatorError::ShutDown)));

        coordinator.shutdown();
    }

    #[test]
    fn shutdown_now_cancels_active_and_queued_jobs() {
        let started = Arc::new(AtomicBool::new(false));
        let queued_executed = Arc::new(AtomicBool::new(false));
        let active_started = Arc::clone(&started);
        let active_queued_executed = Arc::clone(&queued_executed);
        let coordinator = test_coordinator(
            move |job: &Job, cancellation: &CancellationToken| {
                if job.operation_id == OperationId(1) {
                    active_started.store(true, Ordering::Release);
                    let deadline = Instant::now() + Duration::from_secs(5);
                    while Instant::now() < deadline {
                        if cancellation.is_cancelled() {
                            return JobOutcome::Cancelled;
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                    JobOutcome::Failed(JobError::new("test cancellation timed out"))
                } else {
                    active_queued_executed.store(true, Ordering::Release);
                    JobOutcome::Success(JobOutput::Unit)
                }
            },
            4,
        );
        let results = coordinator.results();

        let first = coordinator
            .submit(
                OperationId(1),
                JobRequest::Trash {
                    paths: vec![abs("/ws/a")],
                },
                vec![PathLock::write("/ws/a")],
            )
            .expect("submit active job");
        assert!(wait_until(
            || started.load(Ordering::Acquire),
            Duration::from_secs(5)
        ));
        let second = coordinator
            .submit(
                OperationId(2),
                JobRequest::Trash {
                    paths: vec![abs("/ws/a/child")],
                },
                vec![PathLock::write("/ws/a/child")],
            )
            .expect("submit queued job");

        coordinator.shutdown_now();

        let delivered = collect_results(&results, 2);
        assert!(!queued_executed.load(Ordering::Acquire));
        let first_result = delivered
            .iter()
            .find(|result| result.job_id == first.job_id)
            .expect("active result delivered");
        assert!(first_result.is_cancelled());
        let second_result = delivered
            .iter()
            .find(|result| result.job_id == second.job_id)
            .expect("queued result delivered");
        assert!(second_result.is_cancelled());

        let rejected = coordinator.submit(
            OperationId(3),
            JobRequest::Trash {
                paths: vec![abs("/ws/b")],
            },
            vec![PathLock::write("/ws/b")],
        );
        assert!(matches!(rejected, Err(CoordinatorError::ShutDown)));
    }

    #[test]
    fn default_worker_pool_is_bounded() {
        let coordinator = test_coordinator(
            |_: &Job, _: &CancellationToken| JobOutcome::Success(JobOutput::Unit),
            0,
        );
        assert_eq!(coordinator.worker_count(), 1);
        coordinator.shutdown();

        let bounded =
            Coordinator::new(|_: &Job, _: &CancellationToken| JobOutcome::Success(JobOutput::Unit))
                .expect("start default coordinator");
        assert!((1..=4).contains(&bounded.worker_count()));
        bounded.shutdown();
    }

    #[test]
    fn public_types_are_send() {
        fn assert_send<T: Send>() {}
        fn assert_sync<T: Sync>() {}

        assert_send::<Job>();
        assert_send::<JobRequest>();
        assert_send::<JobResult>();
        assert_send::<JobOutcome>();
        assert_send::<CancellationToken>();
        assert_send::<Coordinator>();
        assert_sync::<Coordinator>();
    }
}
