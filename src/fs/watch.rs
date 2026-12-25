use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use async_channel::Sender;
use gtk::gio;
use gtk::gio::prelude::*;
use gtk::glib;

use super::coordinator::{Coordinator, JobTicket};
use super::jobs::{
    EntryKind as JobEntryKind, JobId, JobOutcome, JobOutput, JobRequest, JobResult, LockMode,
    OperationId, PathLock, ScanResult,
};
use super::scan::{ScanReconciler, ScanSnapshot};
use crate::core::tree::{
    normalize_relative_path, NodeKind, ObservedEntry, ReconcileReport, TreeError, WorkspaceTree,
};

pub const DEFAULT_QUIET_WINDOW: Duration = Duration::from_millis(200);
pub const DEFAULT_SCAN_OPERATION_BASE: u64 = 1u64 << 63;
pub const DEFAULT_MONITOR_RATE_LIMIT_MS: i32 = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WatchError {
    RootNotAbsolute(PathBuf),
    RootInspectFailed { path: PathBuf, cause: String },
    RootNotDirectory(PathBuf),
    MonitorFailed { path: PathBuf, cause: String },
}

impl fmt::Display for WatchError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RootNotAbsolute(path) => write!(
                formatter,
                "workspace root must be an absolute path: {}",
                path.display()
            ),
            Self::RootInspectFailed { path, cause } => write!(
                formatter,
                "could not inspect workspace root {}: {cause}",
                path.display()
            ),
            Self::RootNotDirectory(path) => write!(
                formatter,
                "workspace root is not a directory: {}",
                path.display()
            ),
            Self::MonitorFailed { path, cause } => write!(
                formatter,
                "could not monitor workspace directory {}: {cause}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for WatchError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatcherConfig {
    pub quiet_window: Duration,
    pub scan_operation_base: u64,
    pub monitor_rate_limit_ms: i32,
}

impl Default for WatcherConfig {
    fn default() -> Self {
        Self {
            quiet_window: DEFAULT_QUIET_WINDOW,
            scan_operation_base: DEFAULT_SCAN_OPERATION_BASE,
            monitor_rate_limit_ms: DEFAULT_MONITOR_RATE_LIMIT_MS,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScanGeneration(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WatchEventKind {
    Created,
    Deleted,
    Changed,
    AttributeChanged,
    ChangesDoneHint,
    Moved,
    MovedIn,
    MovedOut,
    Overflow,
    RootRemoved,
    RootMoved,
    Unmounted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchEvent {
    pub kind: WatchEventKind,
    pub path: Option<String>,
    pub other_path: Option<String>,
}

impl WatchEvent {
    pub fn new(kind: WatchEventKind, path: Option<String>) -> Self {
        Self {
            kind,
            path,
            other_path: None,
        }
    }

    pub fn created(path: impl Into<String>) -> Self {
        Self::new(WatchEventKind::Created, Some(path.into()))
    }

    pub fn deleted(path: impl Into<String>) -> Self {
        Self::new(WatchEventKind::Deleted, Some(path.into()))
    }

    pub fn changed(path: impl Into<String>) -> Self {
        Self::new(WatchEventKind::Changed, Some(path.into()))
    }

    pub fn attribute_changed(path: impl Into<String>) -> Self {
        Self::new(WatchEventKind::AttributeChanged, Some(path.into()))
    }

    pub fn changes_done_hint(path: impl Into<String>) -> Self {
        Self::new(WatchEventKind::ChangesDoneHint, Some(path.into()))
    }

    pub fn moved(from: impl Into<String>, to: impl Into<String>) -> Self {
        Self {
            kind: WatchEventKind::Moved,
            path: Some(from.into()),
            other_path: Some(to.into()),
        }
    }

    pub fn moved_in(path: impl Into<String>) -> Self {
        Self::new(WatchEventKind::MovedIn, Some(path.into()))
    }

    pub fn moved_out(path: impl Into<String>) -> Self {
        Self::new(WatchEventKind::MovedOut, Some(path.into()))
    }

    pub fn overflow() -> Self {
        Self::new(WatchEventKind::Overflow, None)
    }

    pub fn root_removed() -> Self {
        Self::new(WatchEventKind::RootRemoved, None)
    }

    pub fn root_moved() -> Self {
        Self::new(WatchEventKind::RootMoved, None)
    }

    pub fn unmounted() -> Self {
        Self::new(WatchEventKind::Unmounted, None)
    }

    pub fn is_full_rescan(&self) -> bool {
        matches!(
            self.kind,
            WatchEventKind::Overflow
                | WatchEventKind::RootRemoved
                | WatchEventKind::RootMoved
                | WatchEventKind::Unmounted
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EventDisposition {
    Queued,
    FullRescanQueued,
    PairCancelled,
    Absorbed {
        job_id: JobId,
        operation_id: OperationId,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanRequest {
    pub full_rescan: bool,
    pub dirty_paths: Vec<String>,
    pub content_paths: Vec<String>,
}

impl ScanRequest {
    pub fn is_empty(&self) -> bool {
        !self.full_rescan && self.dirty_paths.is_empty() && self.content_paths.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobWatchCompletion {
    pub job_id: JobId,
    pub operation_id: OperationId,
    pub dirty_paths: Vec<String>,
    pub content_paths: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct EventCoalescer {
    quiet_window: Duration,
    deadline: Option<Instant>,
    full_rescan: bool,
    dirty_paths: BTreeSet<String>,
    content_paths: BTreeSet<String>,
    created_paths: BTreeSet<String>,
}

impl EventCoalescer {
    pub fn new(quiet_window: Duration) -> Self {
        Self {
            quiet_window,
            deadline: None,
            full_rescan: false,
            dirty_paths: BTreeSet::new(),
            content_paths: BTreeSet::new(),
            created_paths: BTreeSet::new(),
        }
    }

    pub fn quiet_window(&self) -> Duration {
        self.quiet_window
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    pub fn has_pending(&self) -> bool {
        self.full_rescan || !self.dirty_paths.is_empty()
    }

    pub fn full_rescan(&self) -> bool {
        self.full_rescan
    }

    pub fn dirty_paths(&self) -> Vec<String> {
        self.dirty_paths.iter().cloned().collect()
    }

    pub fn content_paths(&self) -> Vec<String> {
        self.content_paths.iter().cloned().collect()
    }

    pub fn created_paths(&self) -> Vec<String> {
        self.created_paths.iter().cloned().collect()
    }

    pub fn is_due(&self, now: Instant) -> bool {
        self.has_pending() && self.deadline.is_some_and(|deadline| now >= deadline)
    }

    pub fn force_full_rescan(&mut self, now: Instant) {
        self.full_rescan = true;
        self.dirty_paths.clear();
        self.content_paths.clear();
        self.created_paths.clear();
        self.deadline = Some(match self.deadline {
            Some(existing) => existing.min(now),
            None => now,
        });
    }

    pub fn record_created(&mut self, path: &str, now: Instant) -> EventDisposition {
        self.dirty_paths.insert(path.to_string());
        self.created_paths.insert(path.to_string());
        self.schedule(now);
        EventDisposition::Queued
    }

    pub fn record_removed(&mut self, path: &str, now: Instant) -> EventDisposition {
        let was_created = self.is_created_or_under_created(path);
        self.remove_subtree(path);
        if was_created {
            self.schedule(now);
            EventDisposition::PairCancelled
        } else {
            self.dirty_paths.insert(path.to_string());
            self.schedule(now);
            EventDisposition::Queued
        }
    }

    pub fn record_changed(&mut self, path: &str, now: Instant) -> EventDisposition {
        self.dirty_paths.insert(path.to_string());
        if !self.is_created_or_under_created(path) {
            self.content_paths.insert(path.to_string());
        }
        self.schedule(now);
        EventDisposition::Queued
    }

    pub fn take_due(&mut self, now: Instant) -> Option<ScanRequest> {
        let deadline = self.deadline?;
        if now < deadline {
            return None;
        }
        self.deadline = None;
        if self.full_rescan {
            self.full_rescan = false;
            self.dirty_paths.clear();
            self.content_paths.clear();
            self.created_paths.clear();
            return Some(ScanRequest {
                full_rescan: true,
                dirty_paths: Vec::new(),
                content_paths: Vec::new(),
            });
        }
        self.created_paths.clear();
        if self.dirty_paths.is_empty() && self.content_paths.is_empty() {
            return None;
        }
        let dirty_paths: Vec<String> = std::mem::take(&mut self.dirty_paths).into_iter().collect();
        let content_paths: Vec<String> = std::mem::take(&mut self.content_paths)
            .into_iter()
            .collect();
        Some(ScanRequest {
            full_rescan: false,
            dirty_paths,
            content_paths,
        })
    }

    fn schedule(&mut self, now: Instant) {
        if self.full_rescan {
            if self.deadline.is_none() {
                self.deadline = Some(now);
            }
            return;
        }
        if self.has_pending() {
            self.deadline = Some(now + self.quiet_window);
        } else {
            self.deadline = None;
        }
    }

    fn is_created_or_under_created(&self, path: &str) -> bool {
        self.created_paths.iter().any(|created| {
            path == created
                || path
                    .strip_prefix(created)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    fn remove_subtree(&mut self, path: &str) {
        let prefix = format!("{path}/");
        self.dirty_paths
            .retain(|candidate| candidate != path && !candidate.starts_with(&prefix));
        self.content_paths
            .retain(|candidate| candidate != path && !candidate.starts_with(&prefix));
        self.created_paths
            .retain(|candidate| candidate != path && !candidate.starts_with(&prefix));
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanGenerationTracker {
    next: u64,
    latest_applied: Option<ScanGeneration>,
}

impl ScanGenerationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next_generation(&mut self) -> ScanGeneration {
        self.next = self.next.saturating_add(1);
        ScanGeneration(self.next)
    }

    pub fn latest_applied(&self) -> Option<ScanGeneration> {
        self.latest_applied
    }

    pub fn is_stale(&self, generation: ScanGeneration) -> bool {
        self.latest_applied
            .is_some_and(|latest| generation <= latest)
    }

    pub fn accept(&mut self, generation: ScanGeneration) -> bool {
        if self.is_stale(generation) {
            return false;
        }
        self.latest_applied = Some(generation);
        true
    }
}

#[derive(Clone, Debug)]
struct ActiveJobWatch {
    operation_id: OperationId,
    scopes: Vec<String>,
    dirty_paths: BTreeSet<String>,
    content_paths: BTreeSet<String>,
}

#[derive(Clone, Debug, Default)]
pub struct InFlightJobs {
    jobs: BTreeMap<JobId, ActiveJobWatch>,
}

impl InFlightJobs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(
        &mut self,
        root: &Path,
        job_id: JobId,
        operation_id: OperationId,
        locks: &[PathLock],
    ) {
        let mut scopes = Vec::new();
        for lock in locks {
            if lock.mode != LockMode::Write {
                continue;
            }
            if let Some(scope) = relative_lock_scope(root, &lock.path) {
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }
        self.jobs.insert(
            job_id,
            ActiveJobWatch {
                operation_id,
                scopes,
                dirty_paths: BTreeSet::new(),
                content_paths: BTreeSet::new(),
            },
        );
    }

    pub fn contains(&self, job_id: JobId) -> bool {
        self.jobs.contains_key(&job_id)
    }

    pub fn absorb_path(&mut self, path: &str, content: bool) -> Option<(JobId, OperationId)> {
        for (&job_id, job) in self.jobs.iter_mut() {
            if job.scopes.iter().any(|scope| scope_covers(scope, path)) {
                job.dirty_paths.insert(path.to_string());
                if content {
                    job.content_paths.insert(path.to_string());
                }
                return Some((job_id, job.operation_id));
            }
        }
        None
    }

    pub fn complete(&mut self, job_id: JobId) -> Option<JobWatchCompletion> {
        self.jobs.remove(&job_id).map(|job| JobWatchCompletion {
            job_id,
            operation_id: job.operation_id,
            dirty_paths: job.dirty_paths.into_iter().collect(),
            content_paths: job.content_paths.into_iter().collect(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathEffect {
    Create,
    Remove,
    Change,
}

#[derive(Clone, Debug)]
pub struct WatchState {
    coalescer: EventCoalescer,
    in_flight: InFlightJobs,
    generations: ScanGenerationTracker,
}

impl WatchState {
    pub fn new(quiet_window: Duration) -> Self {
        Self {
            coalescer: EventCoalescer::new(quiet_window),
            in_flight: InFlightJobs::new(),
            generations: ScanGenerationTracker::new(),
        }
    }

    pub fn has_pending(&self) -> bool {
        self.coalescer.has_pending()
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        self.coalescer.deadline()
    }

    pub fn force_full_rescan(&mut self, now: Instant) {
        self.coalescer.force_full_rescan(now);
    }

    pub fn take_ready_scan(&mut self, now: Instant) -> Option<ScanRequest> {
        self.coalescer.take_due(now)
    }

    pub fn register_job(
        &mut self,
        root: &Path,
        job_id: JobId,
        operation_id: OperationId,
        locks: &[PathLock],
    ) {
        self.in_flight.register(root, job_id, operation_id, locks);
    }

    pub fn complete_job(&mut self, job_id: JobId) -> Option<JobWatchCompletion> {
        self.in_flight.complete(job_id)
    }

    pub fn is_in_flight_job(&self, job_id: JobId) -> bool {
        self.in_flight.contains(job_id)
    }

    pub fn next_scan_generation(&mut self) -> ScanGeneration {
        self.generations.next_generation()
    }

    pub fn accept_scan_generation(&mut self, generation: ScanGeneration) -> bool {
        self.generations.accept(generation)
    }

    pub fn latest_applied_generation(&self) -> Option<ScanGeneration> {
        self.generations.latest_applied()
    }

    pub fn is_stale_generation(&self, generation: ScanGeneration) -> bool {
        self.generations.is_stale(generation)
    }

    pub fn record_event(&mut self, now: Instant, event: WatchEvent) -> EventDisposition {
        match event.kind {
            WatchEventKind::Overflow
            | WatchEventKind::RootRemoved
            | WatchEventKind::RootMoved
            | WatchEventKind::Unmounted => {
                self.coalescer.force_full_rescan(now);
                EventDisposition::FullRescanQueued
            }
            WatchEventKind::Moved => {
                if event.path.is_none() && event.other_path.is_none() {
                    self.coalescer.force_full_rescan(now);
                    return EventDisposition::FullRescanQueued;
                }
                let mut outcomes = Vec::new();
                if let Some(from) = event.path.as_deref() {
                    outcomes.push(self.record_path_event(now, PathEffect::Remove, from));
                }
                if let Some(to) = event.other_path.as_deref() {
                    outcomes.push(self.record_path_event(now, PathEffect::Create, to));
                }
                combine_dispositions(&outcomes)
            }
            WatchEventKind::MovedIn => match event.path.as_deref() {
                Some(path) => self.record_path_event(now, PathEffect::Create, path),
                None => {
                    self.coalescer.force_full_rescan(now);
                    EventDisposition::FullRescanQueued
                }
            },
            WatchEventKind::MovedOut => match event.path.as_deref() {
                Some(path) => self.record_path_event(now, PathEffect::Remove, path),
                None => {
                    self.coalescer.force_full_rescan(now);
                    EventDisposition::FullRescanQueued
                }
            },
            WatchEventKind::Created => match event.path.as_deref() {
                Some(path) => self.record_path_event(now, PathEffect::Create, path),
                None => {
                    self.coalescer.force_full_rescan(now);
                    EventDisposition::FullRescanQueued
                }
            },
            WatchEventKind::Deleted => match event.path.as_deref() {
                Some(path) => self.record_path_event(now, PathEffect::Remove, path),
                None => {
                    self.coalescer.force_full_rescan(now);
                    EventDisposition::FullRescanQueued
                }
            },
            WatchEventKind::Changed
            | WatchEventKind::AttributeChanged
            | WatchEventKind::ChangesDoneHint => match event.path.as_deref() {
                Some(path) => self.record_path_event(now, PathEffect::Change, path),
                None => {
                    self.coalescer.force_full_rescan(now);
                    EventDisposition::FullRescanQueued
                }
            },
        }
    }

    fn record_path_event(
        &mut self,
        now: Instant,
        effect: PathEffect,
        raw_path: &str,
    ) -> EventDisposition {
        let path = match normalize_relative_path(raw_path) {
            Ok(path) => path,
            Err(_) => {
                self.coalescer.force_full_rescan(now);
                return EventDisposition::FullRescanQueued;
            }
        };
        let content = matches!(effect, PathEffect::Change);
        if let Some((job_id, operation_id)) = self.in_flight.absorb_path(&path, content) {
            return EventDisposition::Absorbed {
                job_id,
                operation_id,
            };
        }
        match effect {
            PathEffect::Create => self.coalescer.record_created(&path, now),
            PathEffect::Remove => self.coalescer.record_removed(&path, now),
            PathEffect::Change => self.coalescer.record_changed(&path, now),
        }
    }
}

impl Default for WatchState {
    fn default() -> Self {
        Self::new(DEFAULT_QUIET_WINDOW)
    }
}

fn combine_dispositions(outcomes: &[EventDisposition]) -> EventDisposition {
    if outcomes.is_empty() {
        return EventDisposition::PairCancelled;
    }
    if outcomes
        .iter()
        .any(|outcome| matches!(outcome, EventDisposition::FullRescanQueued))
    {
        return EventDisposition::FullRescanQueued;
    }
    if outcomes
        .iter()
        .any(|outcome| matches!(outcome, EventDisposition::Queued))
    {
        return EventDisposition::Queued;
    }
    if let Some(outcome) = outcomes
        .iter()
        .find(|outcome| matches!(outcome, EventDisposition::Absorbed { .. }))
    {
        return *outcome;
    }
    EventDisposition::PairCancelled
}

fn scope_covers(scope: &str, path: &str) -> bool {
    if scope.is_empty() || path == scope {
        return true;
    }
    path.strip_prefix(scope)
        .is_some_and(|rest| rest.starts_with('/'))
}

fn relative_lock_scope(root: &Path, lock_path: &Path) -> Option<String> {
    let normalized_root = normalize_absolute_lexical(root)?;
    let normalized_lock = normalize_absolute_lexical(lock_path)?;
    if normalized_lock == normalized_root {
        return Some(String::new());
    }
    if let Ok(relative) = normalized_lock.strip_prefix(&normalized_root) {
        return relative_path_string(relative);
    }
    if normalized_root.starts_with(&normalized_lock) {
        return Some(String::new());
    }
    None
}

fn normalize_absolute_lexical(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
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
    Some(normalized)
}

fn relative_path_string(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?.to_string()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if parts.is_empty() {
        Some(String::new())
    } else {
        normalize_relative_path(&parts.join("/")).ok()
    }
}

#[derive(Clone, Debug)]
pub enum WatcherMessage {
    ScanScheduled {
        generation: ScanGeneration,
        request: ScanRequest,
        ticket: JobTicket,
    },
    ScanCompleted {
        generation: ScanGeneration,
        request: ScanRequest,
        result: ScanResult,
    },
    StaleScanIgnored {
        generation: ScanGeneration,
    },
    ScanFailed {
        generation: ScanGeneration,
        request: ScanRequest,
        message: String,
    },
    ScanSubmitFailed {
        request: ScanRequest,
        message: String,
    },
    MonitorError {
        path: PathBuf,
        message: String,
    },
}

pub fn directories_from_snapshot(snapshot: &ScanSnapshot) -> Vec<String> {
    snapshot
        .entries
        .iter()
        .filter(|entry| entry.kind == NodeKind::Folder)
        .map(|entry| entry.relative_path.clone())
        .collect()
}

pub fn directories_from_scan_result(result: &ScanResult) -> Vec<String> {
    result
        .entries
        .iter()
        .filter(|entry| entry.kind == JobEntryKind::Folder)
        .filter_map(|entry| entry.relative_path.to_str().map(str::to_string))
        .collect()
}

pub fn advance_content_for_watch_hints(
    tree: &mut WorkspaceTree,
    report: &mut ReconcileReport,
    hints: &ScanRequest,
) -> Result<(), TreeError> {
    for raw_path in &hints.content_paths {
        let path = normalize_relative_path(raw_path).map_err(TreeError::InvalidPath)?;
        let Some(node_id) = tree.node_by_path(&path) else {
            continue;
        };
        if report.created.contains(&node_id) || report.content_changed.contains(&node_id) {
            continue;
        }
        let Some(node) = tree.node(node_id) else {
            continue;
        };
        if node.kind != NodeKind::File {
            continue;
        }
        tree.advance_content_revision(node_id)?;
        report.content_changed.push(node_id);
    }
    Ok(())
}

pub fn reconcile_snapshot_with_hints(
    reconciler: &mut ScanReconciler,
    tree: &mut WorkspaceTree,
    snapshot: &ScanSnapshot,
    hints: &ScanRequest,
) -> Result<ReconcileReport, TreeError> {
    let mut report = reconciler.reconcile(tree, snapshot)?;
    advance_content_for_watch_hints(tree, &mut report, hints)?;
    Ok(report)
}

pub fn reconcile_scan_result(
    tree: &mut WorkspaceTree,
    result: &ScanResult,
    hints: &ScanRequest,
) -> Result<ReconcileReport, TreeError> {
    let mut observed = Vec::with_capacity(result.entries.len());
    for entry in &result.entries {
        let Some(relative_path) = entry.relative_path.to_str() else {
            continue;
        };
        let kind = match entry.kind {
            JobEntryKind::File => NodeKind::File,
            JobEntryKind::Folder => NodeKind::Folder,
        };
        observed.push(ObservedEntry::new(relative_path, kind));
    }
    let mut report = tree.reconcile(&observed)?;
    advance_content_for_watch_hints(tree, &mut report, hints)?;
    Ok(report)
}

struct PendingScan {
    generation: ScanGeneration,
    request: ScanRequest,
}

struct WatcherInner {
    root: PathBuf,
    config: WatcherConfig,
    state: WatchState,
    monitors: HashMap<String, gio::FileMonitor>,
    timer: Option<glib::SourceId>,
    coordinator: std::sync::Arc<Coordinator>,
    events: Sender<WatcherMessage>,
    next_operation_id: u64,
    pending_scans: HashMap<JobId, PendingScan>,
    hidden: bool,
    stopped: bool,
}

impl WatcherInner {
    fn send(&self, message: WatcherMessage) {
        let _ = self.events.try_send(message);
    }

    fn attach_monitor(
        &mut self,
        rc: &Rc<RefCell<WatcherInner>>,
        relative: &str,
    ) -> Result<(), WatchError> {
        if self.monitors.contains_key(relative) {
            return Ok(());
        }
        let path = if relative.is_empty() {
            self.root.clone()
        } else {
            self.root.join(relative)
        };
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Ok(());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => {
                return Err(WatchError::MonitorFailed {
                    path,
                    cause: error.to_string(),
                });
            }
        }
        let file = gio::File::for_path(&path);
        let monitor = file
            .monitor_directory(
                gio::FileMonitorFlags::WATCH_MOVES,
                None::<&gio::Cancellable>,
            )
            .map_err(|error| WatchError::MonitorFailed {
                path: path.clone(),
                cause: error.to_string(),
            })?;
        monitor.set_rate_limit(self.config.monitor_rate_limit_ms);
        let weak = Rc::downgrade(rc);
        monitor.connect_changed(move |_monitor, changed_file, other_file, event_type| {
            let Some(rc) = weak.upgrade() else {
                return;
            };
            let file_path = changed_file.path();
            let other_path = other_file.and_then(|file| file.path());
            {
                let mut inner = rc.borrow_mut();
                inner.handle_gio_event(
                    &rc,
                    file_path.as_deref(),
                    other_path.as_deref(),
                    event_type,
                );
            }
            arm_timer(&rc);
        });
        self.monitors.insert(relative.to_string(), monitor);
        Ok(())
    }

    fn release_monitor(&mut self, relative: &str) {
        if let Some(monitor) = self.monitors.remove(relative) {
            let _ = monitor.cancel();
        }
    }

    fn release_monitors_under(&mut self, relative: &str) {
        let mut keys = Vec::new();
        for key in self.monitors.keys() {
            if relative.is_empty()
                || key.as_str() == relative
                || key
                    .strip_prefix(relative)
                    .is_some_and(|rest| rest.starts_with('/'))
            {
                keys.push(key.clone());
            }
        }
        keys.sort();
        for key in keys {
            self.release_monitor(&key);
        }
    }

    fn release_all_monitors(&mut self) {
        let monitors: Vec<gio::FileMonitor> =
            self.monitors.drain().map(|(_, monitor)| monitor).collect();
        for monitor in monitors {
            let _ = monitor.cancel();
        }
    }

    fn sync_directories(
        &mut self,
        rc: &Rc<RefCell<WatcherInner>>,
        directories: &[String],
    ) -> Result<(), WatchError> {
        if self.stopped {
            return Ok(());
        }
        let mut desired = BTreeSet::new();
        desired.insert(String::new());
        for directory in directories {
            if directory.is_empty() {
                continue;
            }
            if let Ok(normalized) = normalize_relative_path(directory) {
                desired.insert(normalized);
            }
        }
        let mut stale = Vec::new();
        for key in self.monitors.keys() {
            if !desired.contains(key) {
                stale.push(key.clone());
            }
        }
        stale.sort();
        for key in stale {
            self.release_monitor(&key);
        }
        let mut first_error = None;
        for directory in desired {
            if self.monitors.contains_key(&directory) {
                continue;
            }
            if let Err(error) = self.attach_monitor(rc, &directory) {
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn handle_gio_event(
        &mut self,
        rc: &Rc<RefCell<WatcherInner>>,
        file_path: Option<&Path>,
        other_path: Option<&Path>,
        event_type: gio::FileMonitorEvent,
    ) {
        if self.stopped {
            return;
        }
        self.update_monitors_for_raw_event(rc, file_path, other_path, event_type);
        if let Some(event) = map_gio_event(&self.root, file_path, other_path, event_type) {
            let _ = self.state.record_event(Instant::now(), event);
        }
    }

    fn update_monitors_for_raw_event(
        &mut self,
        rc: &Rc<RefCell<WatcherInner>>,
        file_path: Option<&Path>,
        other_path: Option<&Path>,
        event_type: gio::FileMonitorEvent,
    ) {
        match event_type {
            gio::FileMonitorEvent::Created | gio::FileMonitorEvent::MovedIn => {
                if let Some(path) = file_path {
                    self.attach_if_directory(rc, path);
                }
            }
            gio::FileMonitorEvent::Deleted | gio::FileMonitorEvent::MovedOut => {
                if let Some(path) = file_path {
                    self.detach_for_path(path);
                }
            }
            gio::FileMonitorEvent::Moved | gio::FileMonitorEvent::Renamed => {
                if let Some(path) = file_path {
                    self.detach_for_path(path);
                }
                if let Some(path) = other_path {
                    self.attach_if_directory(rc, path);
                }
            }
            gio::FileMonitorEvent::PreUnmount | gio::FileMonitorEvent::Unmounted => {
                self.release_all_monitors();
            }
            _ => {}
        }
    }

    fn attach_if_directory(&mut self, rc: &Rc<RefCell<WatcherInner>>, path: &Path) {
        if !is_real_directory(path) {
            return;
        }
        let relative = match classify_workspace_path(&self.root, path) {
            ClassifiedPath::Root => String::new(),
            ClassifiedPath::Inside(relative) => relative,
            ClassifiedPath::Outside => return,
        };
        if let Err(error) = self.attach_monitor(rc, &relative) {
            self.send(WatcherMessage::MonitorError {
                path: path.to_path_buf(),
                message: error.to_string(),
            });
        }
    }

    fn detach_for_path(&mut self, path: &Path) {
        match classify_workspace_path(&self.root, path) {
            ClassifiedPath::Root => self.release_all_monitors(),
            ClassifiedPath::Inside(relative) => self.release_monitors_under(&relative),
            ClassifiedPath::Outside => {}
        }
    }

    fn schedule_due(&mut self, now: Instant) {
        if self.stopped {
            return;
        }
        while let Some(request) = self.state.take_ready_scan(now) {
            let generation = self.state.next_scan_generation();
            let operation_id = OperationId(self.next_operation_id);
            self.next_operation_id = self.next_operation_id.wrapping_add(1);
            let job_request = JobRequest::ScanWorkspace {
                root: self.root.clone(),
            };
            match self.coordinator.submit_request(operation_id, job_request) {
                Ok(ticket) => {
                    self.pending_scans.insert(
                        ticket.job_id,
                        PendingScan {
                            generation,
                            request: request.clone(),
                        },
                    );
                    self.send(WatcherMessage::ScanScheduled {
                        generation,
                        request,
                        ticket,
                    });
                }
                Err(error) => {
                    self.send(WatcherMessage::ScanSubmitFailed {
                        request,
                        message: error.to_string(),
                    });
                }
            }
        }
    }

    fn handle_job_result(&mut self, rc: &Rc<RefCell<WatcherInner>>, result: &JobResult) -> bool {
        let Some(pending) = self.pending_scans.remove(&result.job_id) else {
            return false;
        };
        match &result.outcome {
            JobOutcome::Success(JobOutput::Scan(scan_result)) => {
                if self.state.accept_scan_generation(pending.generation) {
                    let directories = directories_from_scan_result(scan_result);
                    if let Err(error) = self.sync_directories(rc, &directories) {
                        self.send(WatcherMessage::MonitorError {
                            path: self.root.clone(),
                            message: error.to_string(),
                        });
                    }
                    self.send(WatcherMessage::ScanCompleted {
                        generation: pending.generation,
                        request: pending.request,
                        result: scan_result.clone(),
                    });
                } else {
                    self.send(WatcherMessage::StaleScanIgnored {
                        generation: pending.generation,
                    });
                }
            }
            JobOutcome::Success(_) => {
                self.send(WatcherMessage::ScanFailed {
                    generation: pending.generation,
                    request: pending.request,
                    message: "scan job returned unexpected output".to_string(),
                });
            }
            JobOutcome::Failed(error) => {
                self.send(WatcherMessage::ScanFailed {
                    generation: pending.generation,
                    request: pending.request,
                    message: error.to_string(),
                });
            }
            JobOutcome::Cancelled => {
                self.send(WatcherMessage::ScanFailed {
                    generation: pending.generation,
                    request: pending.request,
                    message: "scan job canceled".to_string(),
                });
            }
        }
        true
    }
}

impl Drop for WatcherInner {
    fn drop(&mut self) {
        self.stopped = true;
        if let Some(timer) = self.timer.take() {
            timer.remove();
        }
        let monitors: Vec<gio::FileMonitor> =
            self.monitors.drain().map(|(_, monitor)| monitor).collect();
        for monitor in monitors {
            let _ = monitor.cancel();
        }
    }
}

pub struct WorkspaceWatcher {
    inner: Rc<RefCell<WatcherInner>>,
}

impl WorkspaceWatcher {
    pub fn start(
        root: PathBuf,
        coordinator: std::sync::Arc<Coordinator>,
        events: Sender<WatcherMessage>,
        config: WatcherConfig,
    ) -> Result<Self, WatchError> {
        if !root.is_absolute() {
            return Err(WatchError::RootNotAbsolute(root));
        }
        match fs::symlink_metadata(&root) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_dir() {
                    return Err(WatchError::RootNotDirectory(root));
                }
            }
            Err(error) => {
                return Err(WatchError::RootInspectFailed {
                    path: root,
                    cause: error.to_string(),
                });
            }
        }
        let directories = collect_directories_no_follow(&root)?;
        let quiet_window = config.quiet_window;
        let inner = Rc::new(RefCell::new(WatcherInner {
            root,
            state: WatchState::new(quiet_window),
            config,
            monitors: HashMap::new(),
            timer: None,
            coordinator,
            events,
            next_operation_id: 0,
            pending_scans: HashMap::new(),
            hidden: false,
            stopped: false,
        }));
        {
            let mut borrowed = inner.borrow_mut();
            borrowed.next_operation_id = borrowed.config.scan_operation_base;
            for directory in directories {
                borrowed.attach_monitor(&inner, &directory)?;
            }
        }
        Ok(Self { inner })
    }

    pub fn root(&self) -> PathBuf {
        self.inner.borrow().root.clone()
    }

    pub fn monitored_directories(&self) -> Vec<String> {
        let mut directories: Vec<String> = self.inner.borrow().monitors.keys().cloned().collect();
        directories.sort();
        directories
    }

    pub fn sync_directories(&mut self, directories: &[String]) -> Result<(), WatchError> {
        let rc = Rc::clone(&self.inner);
        let mut inner = rc.borrow_mut();
        inner.sync_directories(&rc, directories)
    }

    pub fn register_job(&mut self, job_id: JobId, operation_id: OperationId, locks: &[PathLock]) {
        let rc = Rc::clone(&self.inner);
        let mut inner = rc.borrow_mut();
        let root = inner.root.clone();
        inner.state.register_job(&root, job_id, operation_id, locks);
    }

    pub fn complete_job(&mut self, job_id: JobId) -> Option<JobWatchCompletion> {
        self.inner.borrow_mut().state.complete_job(job_id)
    }

    pub fn is_scan_job(&self, job_id: JobId) -> bool {
        self.inner.borrow().pending_scans.contains_key(&job_id)
    }

    pub fn handle_job_result(&mut self, result: &JobResult) -> bool {
        let rc = Rc::clone(&self.inner);
        let mut inner = rc.borrow_mut();
        inner.handle_job_result(&rc, result)
    }

    pub fn request_full_rescan(&mut self) {
        let rc = Rc::clone(&self.inner);
        {
            let mut inner = rc.borrow_mut();
            inner.state.force_full_rescan(Instant::now());
        }
        arm_timer(&rc);
    }

    pub fn invalidate_pending_scans(&mut self) -> ScanGeneration {
        let generation = {
            let mut inner = self.inner.borrow_mut();
            let generation = inner.state.next_scan_generation();
            inner.state.accept_scan_generation(generation);
            generation
        };
        self.request_full_rescan();
        generation
    }

    pub fn request_hidden_state_rescan(&mut self) {
        self.request_full_rescan();
    }

    pub fn report_monitor_overflow(&mut self) {
        let rc = Rc::clone(&self.inner);
        {
            let mut inner = rc.borrow_mut();
            let now = Instant::now();
            let _ = inner.state.record_event(now, WatchEvent::overflow());
        }
        arm_timer(&rc);
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        self.inner.borrow_mut().hidden = hidden;
    }

    pub fn is_hidden(&self) -> bool {
        self.inner.borrow().hidden
    }

    pub fn stop(&mut self) {
        let rc = Rc::clone(&self.inner);
        let monitors = {
            let mut inner = rc.borrow_mut();
            inner.stopped = true;
            if let Some(timer) = inner.timer.take() {
                timer.remove();
            }
            inner
                .monitors
                .drain()
                .map(|(_, monitor)| monitor)
                .collect::<Vec<_>>()
        };
        for monitor in monitors {
            let _ = monitor.cancel();
        }
    }
}

fn arm_timer(rc: &Rc<RefCell<WatcherInner>>) {
    let weak = Rc::downgrade(rc);
    let mut inner = rc.borrow_mut();
    if inner.stopped {
        return;
    }
    if let Some(existing) = inner.timer.take() {
        existing.remove();
    }
    let Some(deadline) = inner.state.next_deadline() else {
        return;
    };
    let delay = deadline
        .saturating_duration_since(Instant::now())
        .max(Duration::from_millis(1));
    let id = glib::timeout_add_local_once(delay, move || {
        let Some(rc) = weak.upgrade() else {
            return;
        };
        {
            let mut inner = rc.borrow_mut();
            inner.timer = None;
            inner.schedule_due(Instant::now());
        }
        arm_timer(&rc);
    });
    inner.timer = Some(id);
}

enum ClassifiedPath {
    Root,
    Inside(String),
    Outside,
}

fn classify_workspace_path(root: &Path, path: &Path) -> ClassifiedPath {
    if path == root {
        return ClassifiedPath::Root;
    }
    let Ok(relative) = path.strip_prefix(root) else {
        return ClassifiedPath::Outside;
    };
    if relative.as_os_str().is_empty() {
        return ClassifiedPath::Root;
    }
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => match part.to_str() {
                Some(part) => parts.push(part),
                None => return ClassifiedPath::Outside,
            },
            Component::CurDir => {}
            _ => return ClassifiedPath::Outside,
        }
    }
    if parts.is_empty() {
        return ClassifiedPath::Root;
    }
    match normalize_relative_path(&parts.join("/")) {
        Ok(normalized) => ClassifiedPath::Inside(normalized),
        Err(_) => ClassifiedPath::Outside,
    }
}

fn map_gio_event(
    root: &Path,
    file_path: Option<&Path>,
    other_path: Option<&Path>,
    event_type: gio::FileMonitorEvent,
) -> Option<WatchEvent> {
    use gio::FileMonitorEvent as MonitorEvent;

    match event_type {
        MonitorEvent::Changed => path_event(root, file_path, WatchEventKind::Changed),
        MonitorEvent::ChangesDoneHint => {
            path_event(root, file_path, WatchEventKind::ChangesDoneHint)
        }
        MonitorEvent::AttributeChanged => {
            path_event(root, file_path, WatchEventKind::AttributeChanged)
        }
        MonitorEvent::Created => path_event(root, file_path, WatchEventKind::Created),
        MonitorEvent::Deleted => match file_path.map(|path| classify_workspace_path(root, path)) {
            Some(ClassifiedPath::Root) => Some(WatchEvent::root_removed()),
            Some(ClassifiedPath::Inside(relative)) => Some(WatchEvent::deleted(relative)),
            _ => None,
        },
        MonitorEvent::Moved | MonitorEvent::Renamed => {
            let source = file_path.map(|path| classify_workspace_path(root, path));
            let destination = other_path.map(|path| classify_workspace_path(root, path));
            match (source, destination) {
                (Some(ClassifiedPath::Root), _) | (_, Some(ClassifiedPath::Root)) => {
                    Some(WatchEvent::root_moved())
                }
                (Some(ClassifiedPath::Inside(from)), Some(ClassifiedPath::Inside(to))) => {
                    if from == to {
                        Some(WatchEvent::changed(from))
                    } else {
                        Some(WatchEvent::moved(from, to))
                    }
                }
                (Some(ClassifiedPath::Inside(from)), _) => Some(WatchEvent::moved_out(from)),
                (_, Some(ClassifiedPath::Inside(to))) => Some(WatchEvent::moved_in(to)),
                _ => None,
            }
        }
        MonitorEvent::MovedIn => match file_path.map(|path| classify_workspace_path(root, path)) {
            Some(ClassifiedPath::Root) => Some(WatchEvent::root_moved()),
            Some(ClassifiedPath::Inside(relative)) => Some(WatchEvent::moved_in(relative)),
            _ => None,
        },
        MonitorEvent::MovedOut => match file_path.map(|path| classify_workspace_path(root, path)) {
            Some(ClassifiedPath::Root) => Some(WatchEvent::root_moved()),
            Some(ClassifiedPath::Inside(relative)) => Some(WatchEvent::moved_out(relative)),
            _ => None,
        },
        MonitorEvent::PreUnmount | MonitorEvent::Unmounted => Some(WatchEvent::unmounted()),
        _ => Some(WatchEvent::overflow()),
    }
}

fn path_event(root: &Path, file_path: Option<&Path>, kind: WatchEventKind) -> Option<WatchEvent> {
    let path = file_path?;
    match classify_workspace_path(root, path) {
        ClassifiedPath::Inside(relative) => Some(WatchEvent::new(kind, Some(relative))),
        ClassifiedPath::Root | ClassifiedPath::Outside => None,
    }
}

fn is_real_directory(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(metadata) => !metadata.file_type().is_symlink() && metadata.is_dir(),
        Err(_) => false,
    }
}

fn collect_directories_no_follow(root: &Path) -> Result<Vec<String>, WatchError> {
    let mut directories = vec![String::new()];
    collect_directories_recursive(root, "", &mut directories)?;
    directories.sort();
    directories.dedup();
    Ok(directories)
}

fn collect_directories_recursive(
    directory: &Path,
    relative: &str,
    directories: &mut Vec<String>,
) -> Result<(), WatchError> {
    let reader = match fs::read_dir(directory) {
        Ok(reader) => reader,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(WatchError::MonitorFailed {
                path: directory.to_path_buf(),
                cause: error.to_string(),
            });
        }
    };
    for entry in reader {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        let Ok(metadata) = fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let child_relative = if relative.is_empty() {
            name
        } else {
            format!("{relative}/{name}")
        };
        directories.push(child_relative.clone());
        collect_directories_recursive(&path, &child_relative, directories)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::jobs::{CancellationToken, EntryKind, Job, JobError, ScannedEntry};
    use crate::fs::scan::scan_workspace;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TEST_CONTEXT_LOCK: Mutex<()> = Mutex::new(());

    fn lock_test_context() -> MutexGuard<'static, ()> {
        TEST_CONTEXT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    struct TempFixture {
        path: PathBuf,
    }

    impl TempFixture {
        fn new(label: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let unique = format!(
                "desktop-scratchpad-{label}-test-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(unique);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn test_coordinator() -> Arc<Coordinator> {
        Arc::new(
            Coordinator::new(|job: &Job, _: &CancellationToken| match &job.request {
                JobRequest::ScanWorkspace { root } => match scan_workspace(root) {
                    Ok(snapshot) => JobOutcome::Success(JobOutput::Scan(snapshot.to_scan_result())),
                    Err(error) => JobOutcome::Failed(JobError::new(error.to_string())),
                },
                _ => JobOutcome::Success(JobOutput::Unit),
            })
            .expect("start test coordinator"),
        )
    }

    fn pump_until(
        context: &glib::MainContext,
        timeout: Duration,
        mut condition: impl FnMut() -> bool,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            context.iteration(false);
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        condition()
    }

    #[test]
    fn rapid_create_delete_pair_is_cancelled_inside_quiet_window() {
        let mut state = WatchState::new(Duration::from_millis(200));
        let start = Instant::now();

        assert_eq!(
            state.record_event(start, WatchEvent::created("tmp.txt")),
            EventDisposition::Queued
        );
        assert!(state.has_pending());
        assert_eq!(
            state.record_event(
                start + Duration::from_millis(50),
                WatchEvent::deleted("tmp.txt")
            ),
            EventDisposition::PairCancelled
        );
        assert!(!state.has_pending());
        assert!(state
            .take_ready_scan(start + Duration::from_millis(400))
            .is_none());
    }

    #[test]
    fn created_directory_subtree_deleted_in_window_is_cancelled() {
        let mut state = WatchState::new(Duration::from_millis(200));
        let start = Instant::now();

        state.record_event(start, WatchEvent::created("tmpdir"));
        state.record_event(
            start + Duration::from_millis(10),
            WatchEvent::created("tmpdir/file.txt"),
        );
        assert_eq!(
            state.record_event(
                start + Duration::from_millis(20),
                WatchEvent::deleted("tmpdir")
            ),
            EventDisposition::PairCancelled
        );
        assert!(!state.has_pending());
        assert!(state
            .take_ready_scan(start + Duration::from_millis(300))
            .is_none());
    }

    #[test]
    fn events_coalesce_and_extend_the_quiet_window() {
        let mut state = WatchState::new(Duration::from_millis(200));
        let start = Instant::now();

        state.record_event(start, WatchEvent::created("first.txt"));
        state.record_event(
            start + Duration::from_millis(150),
            WatchEvent::changed("second.txt"),
        );
        assert!(state
            .take_ready_scan(start + Duration::from_millis(200))
            .is_none());
        let request = state
            .take_ready_scan(start + Duration::from_millis(350))
            .expect("quiet window elapsed");
        assert!(!request.full_rescan);
        assert_eq!(
            request.dirty_paths,
            vec!["first.txt".to_string(), "second.txt".to_string()]
        );
        assert_eq!(request.content_paths, vec!["second.txt".to_string()]);
        assert!(state
            .take_ready_scan(start + Duration::from_secs(1))
            .is_none());
    }

    #[test]
    fn lingering_temporary_file_is_scanned_and_reconciled_after_quiet_window() {
        let fixture = TempFixture::new("lingering");
        let root = fixture.path().join("workspace");
        fs::create_dir_all(&root).unwrap();
        let mut state = WatchState::new(Duration::from_millis(200));
        let start = Instant::now();

        state.record_event(start, WatchEvent::created("draft.tmp"));
        assert!(state
            .take_ready_scan(start + Duration::from_millis(199))
            .is_none());
        fs::write(root.join("draft.tmp"), b"still here").unwrap();

        let request = state
            .take_ready_scan(start + Duration::from_millis(200))
            .expect("lingering file scheduled for scan");
        assert!(!request.full_rescan);
        assert_eq!(request.dirty_paths, vec!["draft.tmp".to_string()]);

        let snapshot = scan_workspace(&root).unwrap();
        let mut tree = WorkspaceTree::new();
        let report = snapshot.reconcile(&mut tree).unwrap();
        assert!(tree.node_by_path("draft.tmp").is_some());
        assert_eq!(report.created.len(), 1);
    }

    #[test]
    fn moved_created_file_cancels_source_and_keeps_destination() {
        let mut state = WatchState::new(Duration::from_millis(200));
        let start = Instant::now();

        state.record_event(start, WatchEvent::created("temp.tmp"));
        assert_eq!(
            state.record_event(
                start + Duration::from_millis(20),
                WatchEvent::moved("temp.tmp", "final.txt")
            ),
            EventDisposition::Queued
        );
        let request = state
            .take_ready_scan(start + Duration::from_millis(220))
            .unwrap();
        assert_eq!(request.dirty_paths, vec!["final.txt".to_string()]);
        assert_eq!(request.content_paths, Vec::<String>::new());
    }

    #[test]
    fn overflow_root_and_hidden_rescans_force_immediate_full_rescan() {
        let start = Instant::now();
        for event in [
            WatchEvent::overflow(),
            WatchEvent::root_removed(),
            WatchEvent::root_moved(),
            WatchEvent::unmounted(),
        ] {
            let mut state = WatchState::new(Duration::from_millis(200));
            state.record_event(start, WatchEvent::created("temp.tmp"));
            let when = start + Duration::from_millis(50);
            assert_eq!(
                state.record_event(when, event),
                EventDisposition::FullRescanQueued
            );
            let request = state
                .take_ready_scan(when)
                .expect("full rescan is immediate");
            assert!(request.full_rescan);
            assert!(request.dirty_paths.is_empty());
            assert!(state
                .take_ready_scan(when + Duration::from_secs(1))
                .is_none());
        }

        let mut state = WatchState::new(Duration::from_millis(200));
        let when = start + Duration::from_secs(2);
        state.force_full_rescan(when);
        let request = state
            .take_ready_scan(when)
            .expect("hidden-state rescan entry point is immediate");
        assert!(request.full_rescan);
    }

    #[test]
    fn in_flight_job_write_lock_absorbs_events_until_completion() {
        let mut state = WatchState::new(Duration::from_millis(200));
        let start = Instant::now();
        let root = Path::new("/ws");
        state.register_job(
            root,
            JobId(7),
            OperationId(3),
            &[PathLock::write("/ws/folder")],
        );
        assert_eq!(
            state.record_event(start, WatchEvent::created("folder/file.txt")),
            EventDisposition::Absorbed {
                job_id: JobId(7),
                operation_id: OperationId(3),
            }
        );
        assert_eq!(
            state.record_event(
                start + Duration::from_millis(5),
                WatchEvent::changed("folder/file.txt"),
            ),
            EventDisposition::Absorbed {
                job_id: JobId(7),
                operation_id: OperationId(3),
            }
        );
        assert!(!state.has_pending());
        assert!(state
            .take_ready_scan(start + Duration::from_secs(1))
            .is_none());

        let completion = state.complete_job(JobId(7)).expect("job completion");
        assert_eq!(completion.job_id, JobId(7));
        assert_eq!(completion.operation_id, OperationId(3));
        assert_eq!(completion.dirty_paths, vec!["folder/file.txt".to_string()]);
        assert_eq!(
            completion.content_paths,
            vec!["folder/file.txt".to_string()]
        );
        assert!(!state.is_in_flight_job(JobId(7)));
    }

    #[test]
    fn read_locks_and_other_paths_are_not_absorbed() {
        let mut state = WatchState::new(Duration::from_millis(200));
        let start = Instant::now();
        let root = Path::new("/ws");
        state.register_job(
            root,
            JobId(1),
            OperationId(1),
            &[PathLock::read("/ws/note.txt")],
        );
        assert_eq!(
            state.record_event(start, WatchEvent::changed("note.txt")),
            EventDisposition::Queued
        );

        let mut state = WatchState::new(Duration::from_millis(200));
        state.register_job(
            root,
            JobId(2),
            OperationId(2),
            &[PathLock::write("/ws/folder")],
        );
        assert_eq!(
            state.record_event(start, WatchEvent::created("other/file.txt")),
            EventDisposition::Queued
        );
        assert!(state.complete_job(JobId(2)).is_some());
    }

    #[test]
    fn stale_scan_generations_are_rejected_after_newer_generation_applies() {
        let mut tracker = ScanGenerationTracker::new();
        let first = tracker.next_generation();
        let second = tracker.next_generation();
        assert!(first < second);
        assert!(!tracker.is_stale(first));
        assert!(tracker.accept(second));
        assert!(tracker.is_stale(first));
        assert!(!tracker.accept(first));
        assert_eq!(tracker.latest_applied(), Some(second));
        let third = tracker.next_generation();
        assert!(tracker.accept(third));
        assert!(tracker.is_stale(second));
        assert_eq!(tracker.latest_applied(), Some(third));
    }

    #[test]
    fn scan_hints_advance_content_revision_without_double_bumping() {
        let mut tree = WorkspaceTree::new();
        let result = ScanResult {
            root: PathBuf::from("/workspace"),
            entries: vec![ScannedEntry {
                relative_path: PathBuf::from("note.txt"),
                kind: EntryKind::File,
            }],
            unsupported: Vec::new(),
        };
        let hints = ScanRequest {
            full_rescan: false,
            dirty_paths: vec!["note.txt".to_string()],
            content_paths: vec!["note.txt".to_string()],
        };

        let first = reconcile_scan_result(&mut tree, &result, &hints).unwrap();
        let id = tree.node_by_path("note.txt").unwrap();
        assert_eq!(tree.node(id).unwrap().content_revision, 1);
        assert!(first.content_changed.is_empty());

        let second = reconcile_scan_result(&mut tree, &result, &hints).unwrap();
        assert_eq!(tree.node(id).unwrap().content_revision, 2);
        assert_eq!(second.content_changed, vec![id]);

        let untouched = ScanRequest {
            full_rescan: false,
            dirty_paths: vec!["note.txt".to_string()],
            content_paths: Vec::new(),
        };
        let third = reconcile_scan_result(&mut tree, &result, &untouched).unwrap();
        assert_eq!(tree.node(id).unwrap().content_revision, 2);
        assert!(third.content_changed.is_empty());
    }

    #[test]
    fn gio_watcher_monitors_real_directories_and_skips_symlinks() {
        let _context_guard = lock_test_context();
        let fixture = TempFixture::new("gio-monitors");
        let root = fixture.path().join("workspace");
        let outside = fixture.path().join("outside");
        fs::create_dir_all(root.join("alpha")).unwrap();
        fs::create_dir_all(root.join("beta").join("inner")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let context = glib::MainContext::default();

        let outcome = (|| -> Result<(), String> {
            let coordinator = test_coordinator();
            let (events_tx, _events_rx) = async_channel::unbounded();
            let mut watcher = WorkspaceWatcher::start(
                root.clone(),
                coordinator,
                events_tx,
                WatcherConfig::default(),
            )
            .map_err(|error| error.to_string())?;

            let initial: BTreeSet<String> = watcher.monitored_directories().into_iter().collect();
            assert!(initial.contains(""));
            assert!(initial.contains("alpha"));
            assert!(initial.contains("beta"));
            assert!(initial.contains("beta/inner"));
            assert!(!initial.contains("link"));

            fs::create_dir_all(root.join("gamma")).unwrap();
            watcher
                .sync_directories(&["gamma".to_string()])
                .map_err(|error| error.to_string())?;
            let synced: BTreeSet<String> = watcher.monitored_directories().into_iter().collect();
            let expected: BTreeSet<String> =
                [String::new(), "gamma".to_string()].into_iter().collect();
            assert_eq!(synced, expected);

            fs::create_dir_all(root.join("delta")).unwrap();
            assert!(pump_until(&context, Duration::from_secs(5), || watcher
                .monitored_directories()
                .iter()
                .any(|directory| directory == "delta")));
            fs::remove_dir_all(root.join("delta")).unwrap();
            assert!(pump_until(&context, Duration::from_secs(5), || !watcher
                .monitored_directories()
                .iter()
                .any(|directory| directory == "delta")));

            watcher.stop();
            Ok(())
        })();
        assert!(outcome.is_ok(), "{outcome:?}");
    }

    #[test]
    fn gio_watcher_schedules_coalesced_scan_and_delivers_result() {
        let _context_guard = lock_test_context();
        let fixture = TempFixture::new("gio-scan");
        let root = fixture.path().join("workspace");
        fs::create_dir_all(&root).unwrap();
        let context = glib::MainContext::default();

        let outcome = (|| -> Result<(), String> {
            let coordinator = test_coordinator();
            let results = coordinator.results();
            let (events_tx, events_rx) = async_channel::unbounded();
            let mut watcher = WorkspaceWatcher::start(
                root.clone(),
                Arc::clone(&coordinator),
                events_tx,
                WatcherConfig {
                    quiet_window: Duration::from_millis(40),
                    ..WatcherConfig::default()
                },
            )
            .map_err(|error| error.to_string())?;

            fs::write(root.join("created.txt"), b"new").map_err(|error| error.to_string())?;

            let scheduled = {
                let mut found = None;
                let ready = pump_until(&context, Duration::from_secs(5), || {
                    while let Ok(message) = events_rx.try_recv() {
                        if matches!(message, WatcherMessage::ScanScheduled { .. }) {
                            found = Some(message);
                        }
                    }
                    found.is_some()
                });
                if !ready {
                    return Err("timed out waiting for scheduled scan".to_string());
                }
                found.expect("scheduled message")
            };
            let job_id = match scheduled {
                WatcherMessage::ScanScheduled { ticket, .. } => ticket.job_id,
                _ => unreachable!(),
            };

            let result = {
                let mut found = None;
                let ready = pump_until(&context, Duration::from_secs(5), || {
                    while let Ok(result) = results.try_recv() {
                        if result.job_id == job_id {
                            found = Some(result);
                        }
                    }
                    found.is_some()
                });
                if !ready {
                    return Err("timed out waiting for scan job result".to_string());
                }
                found.expect("scan job result")
            };
            assert!(watcher.handle_job_result(&result));

            let completed = {
                let mut found = None;
                let ready = pump_until(&context, Duration::from_secs(1), || {
                    while let Ok(message) = events_rx.try_recv() {
                        if matches!(message, WatcherMessage::ScanCompleted { .. }) {
                            found = Some(message);
                        }
                    }
                    found.is_some()
                });
                if !ready {
                    return Err("timed out waiting for scan completion".to_string());
                }
                found.expect("scan completed message")
            };
            match completed {
                WatcherMessage::ScanCompleted { result, .. } => {
                    assert!(result
                        .entries
                        .iter()
                        .any(|entry| entry.relative_path == Path::new("created.txt")));
                }
                _ => unreachable!(),
            }

            watcher.stop();
            Ok(())
        })();
        assert!(outcome.is_ok(), "{outcome:?}");
    }
}
