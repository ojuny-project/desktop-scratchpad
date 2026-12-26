use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use gtk::gdk;
use gtk::gdk::prelude::*;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use async_channel::Receiver;

use crate::config::{Config, ConfigWarning, DragAction};
use crate::core::changed::{ChangeTracker, SaveCapture};
use crate::core::geometry::{Point, Rect};
use crate::core::ids::{NodeId, StructureId};
use crate::core::interaction::{
    DragScene, DropTarget, FocusTarget, InteractionController, PointerRelease,
};
use crate::core::layout::{layout_tree, layout_tree_with_positions, LayoutResult};
use crate::core::metrics::NodeMetrics;
use crate::core::solver::{solve_structures, PinState, StructureInput};
use crate::core::tree::{validate_name, NodeKind, ReconcileReport, WorkspaceTree};
use crate::core::undo::{
    CreateEntriesRecord, CreateFolderRecord, MoveAnchorRecord, MoveEntriesRecord, RenameRecord,
    ReorderRecord, TrashRecord, UndoAction, UndoPlan, UndoRecord, UndoStack,
};
use crate::fs::archive::{self, ExtractMode};
use crate::fs::coordinator::Coordinator;
use crate::fs::jobs::{
    CancellationToken, EntryKind, Job, JobError, JobExecutor, JobId, JobOutcome, JobOutput,
    JobRequest, JobResult, OperationId, TrashEntry,
};
use crate::fs::launch;
use crate::fs::transfer::{CollisionKind, CollisionReport, TransferEngine};
use crate::fs::trash::{TrashAdapter, SESSION_TRASH_DIR_NAME};
use crate::fs::watch::{
    reconcile_scan_result, ScanGeneration, ScanRequest, WatcherConfig, WatcherMessage,
    WorkspaceWatcher,
};
use crate::fs::workspace::{
    cleanup_workspace, create_downloads_link, create_workspace, DownloadsLink,
};
use crate::ui::canvas::{Canvas, CanvasDragPreview, CanvasHit, CanvasScene, RingInsertion};
use crate::ui::chooser::{self, ConflictChoice, FolderChoice};
use crate::ui::clipboard::{self, ClipboardMode, ClipboardResolution, InternalClipboard};
use crate::ui::icons;
use crate::ui::input::{
    next_new_file_name, next_new_folder_name, place_anchor, scroll_zoom_factor, wheel_pan_delta,
    PanTracker,
};
use crate::ui::overlay::{
    self, ClosePromptChoice, InlineEntryHandle, InlineEntryMode, InlineEntryOutcome,
};
use crate::ui::window::MainWindow;

pub const APP_ID: &str = "org.ojuny.DesktopScratchpad";

const FRAME_INTERVAL_MS: u64 = 16;
const ANIMATION_EPSILON: f64 = 0.01;
const ANIMATION_FACTOR: f64 = 0.25;

fn install_css() {
    if let Some(display) = gdk::Display::default() {
        let provider = gtk::CssProvider::new();
        provider.load_from_data(".status-bar { border-top: 1px solid @borders; }\n");
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

struct StartupResources {
    config: Config,
    warnings: Vec<ConfigWarning>,
    workspace_root: PathBuf,
    trash: TrashAdapter,
    coordinator: Arc<Coordinator>,
    watcher: WorkspaceWatcher,
    watcher_rx: Receiver<WatcherMessage>,
    results_rx: Receiver<JobResult>,
}

fn cleanup_after_failed_startup(root: &Path) {
    if let Err(error) = cleanup_workspace(root) {
        eprintln!("desktop-scratchpad: {error}");
    }
}

fn load_startup() -> Result<StartupResources, String> {
    let loaded = crate::config::load();
    let config = loaded.config;
    let parent = config
        .resolved_workspace_parent()
        .map_err(|error| error.to_string())?;
    let workspace_root = create_workspace(parent.as_deref()).map_err(|error| error.to_string())?;
    let engine = match TransferEngine::new(&workspace_root) {
        Ok(engine) => engine,
        Err(error) => {
            cleanup_after_failed_startup(&workspace_root);
            return Err(error.to_string());
        }
    };
    let trash = TrashAdapter::new_with_fallback(workspace_root.join(SESSION_TRASH_DIR_NAME));
    let executor = AppExecutor {
        engine: engine.clone(),
        trash: trash.clone(),
    };
    let coordinator = match Coordinator::new(executor) {
        Ok(coordinator) => Arc::new(coordinator),
        Err(error) => {
            cleanup_after_failed_startup(&workspace_root);
            return Err(error.to_string());
        }
    };
    let results_rx = coordinator.results();
    let (watcher_tx, watcher_rx) = async_channel::unbounded();
    let watcher = match WorkspaceWatcher::start(
        workspace_root.clone(),
        Arc::clone(&coordinator),
        watcher_tx,
        WatcherConfig::default(),
    ) {
        Ok(watcher) => watcher,
        Err(error) => {
            coordinator.shutdown_now();
            cleanup_after_failed_startup(&workspace_root);
            return Err(error.to_string());
        }
    };
    Ok(StartupResources {
        config,
        warnings: loaded.warnings,
        workspace_root,
        trash,
        coordinator,
        watcher,
        watcher_rx,
        results_rx,
    })
}

struct AppExecutor {
    engine: TransferEngine,
    trash: TrashAdapter,
}

impl JobExecutor for AppExecutor {
    fn execute(&self, job: &Job, cancellation: &CancellationToken) -> JobOutcome {
        match &job.request {
            JobRequest::Trash { paths } => match self.trash.trash_paths(paths, cancellation) {
                Ok(outcome) => JobOutcome::Success(JobOutput::Trash(outcome.job_entries())),
                Err(error) => JobOutcome::Failed(JobError::from(error)),
            },
            JobRequest::Restore { entries } => {
                match self.trash.restore_job_entries(entries, cancellation) {
                    Ok(()) => JobOutcome::Success(JobOutput::Unit),
                    Err(error) => JobOutcome::Failed(JobError::from(error)),
                }
            }
            JobRequest::ExtractArchive {
                archive,
                destination_parent,
                mode,
            } => archive::execute_extract_job(archive, destination_parent, *mode, cancellation),
            JobRequest::DecompressFile {
                archive,
                destination_parent,
            } => archive::execute_decompress_job(archive, destination_parent, cancellation),
            _ => self.engine.execute_job(&job.request, cancellation),
        }
    }
}

pub fn build_application() -> adw::Application {
    match load_startup() {
        Ok(resources) => build_application_with(resources),
        Err(message) => {
            eprintln!("desktop-scratchpad: {message}");
            let message = Rc::new(message);
            let application = adw::Application::builder()
                .application_id(APP_ID)
                .flags(gio::ApplicationFlags::NON_UNIQUE)
                .build();
            application.connect_startup(|_| install_css());
            application.connect_activate(move |_| {
                show_startup_error(&message);
            });
            application
        }
    }
}

fn build_application_with(resources: StartupResources) -> adw::Application {
    build_application_with_session(resources, None)
}

fn build_application_with_session(
    resources: StartupResources,
    session_slot: Option<Rc<RefCell<Option<TestSession>>>>,
) -> adw::Application {
    let application = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::NON_UNIQUE)
        .build();
    application.connect_startup(|_| install_css());
    let resources_slot = Rc::new(RefCell::new(Some(resources)));
    application.connect_activate(move |application| {
        if let Some(existing) = application.active_window() {
            existing.present();
            return;
        }
        let Some(resources) = resources_slot.borrow_mut().take() else {
            return;
        };
        let state = create_window(application, resources);
        if let Some(slot) = session_slot.as_ref() {
            *slot.borrow_mut() = Some(TestSession { state });
        }
    });
    application
}

#[doc(hidden)]
pub struct TestApplication {
    application: adw::Application,
    session: Rc<RefCell<Option<TestSession>>>,
}

impl TestApplication {
    pub fn application(&self) -> &adw::Application {
        &self.application
    }

    pub fn session(&self) -> Option<TestSession> {
        self.session.borrow().clone()
    }
}

#[doc(hidden)]
#[derive(Clone)]
pub struct TestSession {
    state: Rc<RefCell<AppState>>,
}

impl TestSession {
    pub fn window(&self) -> MainWindow {
        self.state.borrow().window.clone()
    }

    pub fn workspace_root(&self) -> PathBuf {
        self.state.borrow().workspace_root.clone()
    }

    pub fn is_closed(&self) -> bool {
        self.state.borrow().closed
    }

    pub fn is_busy(&self) -> bool {
        self.state.borrow().is_busy()
    }

    pub fn is_changed(&self) -> bool {
        let state = self.state.borrow();
        state.changed.is_tree_changed(&state.tree)
    }

    pub fn tree_len(&self) -> usize {
        self.state.borrow().tree.len()
    }

    pub fn tree_paths(&self) -> Vec<String> {
        let state = self.state.borrow();
        let mut paths: Vec<String> = state
            .tree
            .nodes()
            .map(|node| node.relative_path.clone())
            .collect();
        paths.sort();
        paths
    }

    pub fn has_path(&self, relative_path: &str) -> bool {
        self.state
            .borrow()
            .tree
            .node_by_path(relative_path)
            .is_some()
    }

    pub fn inline_entry(&self) -> Option<gtk::Entry> {
        self.state
            .borrow()
            .inline
            .as_ref()
            .map(|inline| inline.handle.entry().clone())
    }

    pub fn selection_len(&self) -> usize {
        self.state.borrow().interaction.selection().len()
    }

    pub fn undo_len(&self) -> usize {
        self.state.borrow().undo.len()
    }

    pub fn clipboard_mode(&self) -> Option<ClipboardMode> {
        self.state
            .borrow()
            .clipboard
            .as_ref()
            .map(|payload| payload.mode)
    }

    pub fn cut_preview_len(&self) -> usize {
        self.state.borrow().cut_preview.len()
    }

    pub fn save_chooser_open(&self) -> bool {
        self.state.borrow().save_chooser_open
    }

    pub fn open_empty_context_menu(&self, x: f64, y: f64) {
        self.state.borrow_mut().handle_secondary_press(x, y);
    }

    pub fn activate_canvas_action(&self, name: &str) -> bool {
        let canvas = self.state.borrow().window.canvas().clone();
        gtk::prelude::WidgetExt::activate_action(&canvas, name, None).is_ok()
    }

    pub fn close_context_menu(&self) {
        if let Some(popover) = self.state.borrow_mut().context_popover.take() {
            if popover.parent().is_some() {
                popover.popdown();
            }
        }
    }

    pub fn context_menu_open(&self) -> bool {
        self.state
            .borrow()
            .context_popover
            .as_ref()
            .is_some_and(gtk::prelude::WidgetExt::is_visible)
    }

    pub fn activate_context_action(&self, name: &str) -> bool {
        let popover = self.state.borrow_mut().context_popover.clone();
        let Some(popover) = popover else {
            return false;
        };
        gtk::prelude::WidgetExt::activate_action(&popover, name, None).is_ok()
    }

    pub fn cancel_inline_entry(&self) {
        let inline = self.state.borrow_mut().inline.take();
        if let Some(inline) = inline {
            inline.handle.cancel();
        }
    }

    pub fn open_node_context_menu(&self, relative_path: &str) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(node) = state.tree.node_by_path(relative_path) else {
            return false;
        };
        let center = state
            .window
            .canvas()
            .scene()
            .node(node)
            .map(|node| node.center);
        let Some(center) = center else {
            return false;
        };
        let screen = state.window.canvas().canvas_to_screen(center);
        state.handle_secondary_press(screen.x, screen.y);
        true
    }

    pub fn close_prompt_open(&self) -> bool {
        self.state.borrow().closing_prompt
    }

    pub fn key_press(&self, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        self.state.borrow_mut().handle_key_pressed(key, modifiers)
    }

    pub fn click_path(&self, relative_path: &str, ctrl: bool) -> bool {
        let mut state = self.state.borrow_mut();
        let Some(node) = state.tree.node_by_path(relative_path) else {
            return false;
        };
        let center = state
            .window
            .canvas()
            .scene()
            .node(node)
            .map(|node| node.center);
        let Some(center) = center else {
            return false;
        };
        let screen = state.window.canvas().canvas_to_screen(center);
        let modifiers = if ctrl {
            gdk::ModifierType::CONTROL_MASK
        } else {
            gdk::ModifierType::empty()
        };
        state.handle_primary_press(screen.x, screen.y, modifiers, 1);
        state.handle_primary_release(screen.x, screen.y, modifiers);
        true
    }

    pub fn click_empty_canvas(&self) {
        let mut state = self.state.borrow_mut();
        let modifiers = gdk::ModifierType::empty();
        state.handle_primary_press(4.0, 4.0, modifiers, 1);
        state.handle_primary_release(4.0, 4.0, modifiers);
    }

    pub fn paste_clipboard_candidates(&self, candidates: clipboard::ClipboardCandidates) {
        let resolution = {
            let state = self.state.borrow();
            clipboard::resolve_candidates(
                &candidates,
                state.clipboard.as_ref(),
                &state.workspace_root,
            )
        };
        self.state
            .borrow_mut()
            .handle_clipboard_resolution(None, resolution);
    }
}

#[doc(hidden)]
pub fn build_test_application() -> TestApplication {
    let resources = match load_startup() {
        Ok(resources) => resources,
        Err(message) => panic!("test application startup failed: {message}"),
    };
    let session = Rc::new(RefCell::new(None));
    let application = build_application_with_session(resources, Some(session.clone()));
    TestApplication {
        application,
        session,
    }
}

pub fn run() -> glib::ExitCode {
    match load_startup() {
        Ok(resources) => build_application_with(resources).run(),
        Err(message) => {
            eprintln!("desktop-scratchpad: {message}");
            show_startup_error(&message);
            glib::ExitCode::FAILURE
        }
    }
}

#[allow(deprecated)]
fn show_startup_error(message: &str) {
    if gtk::init().is_err() {
        return;
    }
    let dialog = gtk::MessageDialog::builder()
        .title("Desktop Scratchpad")
        .modal(true)
        .message_type(gtk::MessageType::Error)
        .buttons(gtk::ButtonsType::Close)
        .text("Could not start Desktop Scratchpad")
        .secondary_text(message)
        .build();
    dialog.connect_response(|dialog, _| dialog.close());
    dialog.present();
    let context = glib::MainContext::default();
    while dialog.is_visible() {
        context.iteration(true);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PressAction {
    Pan,
    Node(NodeId),
    BoxSelect,
}

struct PressState {
    action: PressAction,
}

struct BoxSelectionState {
    start: Point,
    current: Point,
    baseline: BTreeSet<NodeId>,
    baseline_focus: Option<NodeId>,
}

impl BoxSelectionState {
    fn rect(&self) -> Rect {
        Rect::from_min_max(self.start, self.current)
    }
}

#[derive(Default)]
struct ContextState {
    node: Option<NodeId>,
    folder_override: Option<NodeId>,
    click_canvas: Option<Point>,
}

struct ActiveInline {
    handle: InlineEntryHandle,
    anchor_canvas: Point,
}

enum InlineTarget {
    NewFolder {
        parent: Option<NodeId>,
        desired_anchor: Option<Point>,
    },
    NewFile {
        parent: Option<NodeId>,
        desired_anchor: Option<Point>,
    },
    Rename {
        node: NodeId,
        old_name: String,
    },
}

struct PendingJob {
    operation: PendingOperation,
    label: String,
}

enum PendingOperation {
    CreateFolder {
        parent: Option<NodeId>,
        name: String,
        desired_anchor: Option<Point>,
    },
    CreateFile {
        parent: Option<NodeId>,
        name: String,
        desired_anchor: Option<Point>,
        order_before: Vec<NodeId>,
    },
    Rename {
        node: NodeId,
        old_name: String,
        new_name: String,
    },
    Trash {
        entries: Vec<(NodeId, String, PathBuf)>,
    },
    Move {
        items: Vec<NodeId>,
        destination_parent: Option<NodeId>,
        target_order: Option<Vec<NodeId>>,
        desired_anchors: Option<BTreeMap<NodeId, Point>>,
        tree_before: Box<WorkspaceTree>,
        clear_cut: bool,
        opened_root: Option<Point>,
        toast: &'static str,
    },
    RecordCreated {
        target_parent: Option<NodeId>,
        order_before: Vec<NodeId>,
        root_paths: Vec<PathBuf>,
        desired_anchor: Option<Point>,
        clear_cut: bool,
        toast: Option<&'static str>,
    },
    Import {
        target_parent: Option<NodeId>,
        order_before: Vec<NodeId>,
        desired_anchor: Option<Point>,
        move_sources: Option<Vec<PathBuf>>,
    },
    PasteCopy {
        target_parent: Option<NodeId>,
        order_before: Vec<NodeId>,
        desired_anchor: Option<Point>,
    },
    PasteText {
        target_parent: Option<NodeId>,
        order_before: Vec<NodeId>,
        desired_anchor: Option<Point>,
    },
    PasteImage {
        target_parent: Option<NodeId>,
        order_before: Vec<NodeId>,
        desired_anchor: Option<Point>,
    },
    ArchiveExtract {
        target_parent: Option<NodeId>,
        order_before: Vec<NodeId>,
        desired_anchor: Option<Point>,
        toast: &'static str,
    },
    SavePlan {
        destination: PathBuf,
        close_after: bool,
    },
    SaveRun {
        destination: PathBuf,
        replace: bool,
        capture: SaveCapture,
        close_after: bool,
    },
    CopyOutPlan {
        sources: Vec<PathBuf>,
        destination: PathBuf,
    },
    CopyOutRun {
        destination: PathBuf,
        replace: bool,
    },
    DeleteOriginals {
        record: Box<PendingOperation>,
        context: String,
    },
    DeleteWorkspace {
        relative_paths: Vec<String>,
    },
    UndoStep {
        action: UndoAction,
        remaining: VecDeque<UndoAction>,
    },
}

pub(crate) struct AppState {
    window: MainWindow,
    workspace_root: PathBuf,
    config: Config,
    tree: WorkspaceTree,
    metrics: NodeMetrics,
    interaction: InteractionController,
    hovered: Option<NodeId>,
    pointer_screen: Point,
    pointer_canvas: Point,
    pan: PanTracker,
    space_down: bool,
    press: Option<PressState>,
    box_select: Option<BoxSelectionState>,
    downloads_link: Option<DownloadsLink>,
    pub(crate) drag_source_active: bool,
    drag_source_nodes: Vec<NodeId>,
    external_drop_preview: Option<(Option<NodeId>, bool)>,
    context: ContextState,
    context_popover: Option<gtk::PopoverMenu>,
    context_actions: HashMap<String, gio::SimpleAction>,
    cut_preview: BTreeSet<NodeId>,
    clipboard: Option<InternalClipboard>,
    undo: UndoStack,
    changed: ChangeTracker,
    layout: LayoutResult,
    rendered: HashMap<NodeId, Point>,
    structure_targets: HashMap<StructureId, Point>,
    pending_jobs: BTreeMap<JobId, PendingJob>,
    pending_nodes: BTreeSet<NodeId>,
    next_operation_id: u64,
    coordinator: Arc<Coordinator>,
    watcher: Option<WorkspaceWatcher>,
    watcher_min_generation: Option<ScanGeneration>,
    watcher_rx: Receiver<WatcherMessage>,
    results_rx: Receiver<JobResult>,
    trash: TrashAdapter,
    inline: Option<ActiveInline>,
    tick_active: bool,
    session_weak: Weak<RefCell<AppState>>,
    closing_prompt: bool,
    close_after_save: bool,
    allow_close: bool,
    pending_close: bool,
    closing: bool,
    closed: bool,
    accepting_commands: bool,
    save_chooser_open: bool,
    copy_out_chooser_open: bool,
}

impl AppState {
    fn is_busy(&self) -> bool {
        !self.pending_jobs.is_empty()
    }

    fn can_run_commands(&self) -> bool {
        self.accepting_commands
            && !self.closing
            && !self.closed
            && self.inline.is_none()
            && !self.is_busy()
    }

    fn viewport_center_canvas(&self) -> Point {
        let (width, height) = self.window.canvas().viewport_size();
        self.window
            .canvas()
            .screen_to_canvas(Point::new(width / 2.0, height / 2.0))
    }

    fn top_level_anchor_points_excluding(&self, excluded: &[NodeId]) -> Vec<Point> {
        self.tree
            .top_level_nodes()
            .iter()
            .filter(|root| !excluded.contains(root))
            .filter_map(|&root| self.tree.anchor(root))
            .collect()
    }

    fn anchor_clearance(&self) -> f64 {
        self.metrics.radius() * 2.0 + self.metrics.clearance()
    }

    fn container_order(&self, parent: Option<NodeId>) -> Vec<NodeId> {
        match parent {
            Some(folder) => self
                .tree
                .children(folder)
                .map(|children| children.to_vec())
                .unwrap_or_default(),
            None => self.tree.top_level_nodes().to_vec(),
        }
    }

    fn target_directory(&self, parent: Option<NodeId>) -> Result<PathBuf, String> {
        match parent {
            None => Ok(self.workspace_root.clone()),
            Some(folder) => self
                .tree
                .path_of(folder)
                .map(|relative| self.workspace_root.join(relative))
                .ok_or_else(|| "The target folder no longer exists.".to_string()),
        }
    }

    fn absolute_path(&self, node: NodeId) -> Option<PathBuf> {
        self.tree
            .path_of(node)
            .map(|relative| self.workspace_root.join(relative))
    }

    fn rendered_center(&self, node: NodeId) -> Point {
        self.rendered
            .get(&node)
            .copied()
            .or_else(|| self.layout.position(node))
            .or_else(|| self.tree.anchor(node))
            .unwrap_or(Point::ORIGIN)
    }

    fn prune_selection(&mut self) {
        let selected: Vec<NodeId> = self
            .interaction
            .selection()
            .selected()
            .iter()
            .copied()
            .filter(|&node| self.tree.contains(node))
            .collect();
        let focus = self
            .interaction
            .selection()
            .focus()
            .filter(|&node| self.tree.contains(node));
        let selection = self.interaction.selection_mut();
        selection.clear();
        let mut iterator = selected.into_iter();
        if let Some(first) = iterator.next() {
            selection.select_only(first);
            for node in iterator {
                selection.click_node(node, true);
            }
        }
        selection.set_focus(focus);
    }

    fn prune_cut_preview(&mut self) {
        self.cut_preview.retain(|node| self.tree.contains(*node));
    }

    fn cleanup_tree_state(&mut self) {
        self.prune_selection();
        self.prune_cut_preview();
        self.pending_nodes.retain(|node| self.tree.contains(*node));
        if let Some(interaction_focus) = self.interaction.selection().focus() {
            if !self.tree.contains(interaction_focus) {
                self.interaction.selection_mut().set_focus(None);
            }
        }
    }

    fn update_busy_status(&self) {
        let busy = !self.pending_jobs.is_empty();
        self.window.set_busy(busy);
        if busy {
            let label = self
                .pending_jobs
                .values()
                .next()
                .map(|job| job.label.clone())
                .unwrap_or_else(|| "Working".to_string());
            self.window.set_operation(Some(&label));
        } else {
            self.window.set_operation(None);
        }
    }

    fn refresh_context_sensitivity(&self) {
        let busy = self.is_busy() || !self.accepting_commands || self.closing || self.closed;
        let selection_count = self.interaction.selection().len();
        let context_node = self.context.node.filter(|&node| self.tree.contains(node));
        let has_parent = match context_node {
            Some(node) => self.tree.parent(node).is_some(),
            None => self
                .interaction
                .selection()
                .selected()
                .iter()
                .any(|&node| self.tree.parent(node).is_some()),
        };
        let folder_override = self
            .context
            .folder_override
            .filter(|&folder| self.tree.contains(folder));
        let context_node_data = context_node.and_then(|node| self.tree.node(node));
        let context_is_archive = context_node_data.is_some_and(|node| {
            !node.is_folder() && archive::detect_archive_format(Path::new(&node.name)).is_some()
        });
        let context_is_archive_with_stem = context_node_data.is_some_and(|node| {
            !node.is_folder() && archive::archive_stem(Path::new(&node.name)).is_some()
        });
        let context_is_compressed = context_node_data.is_some_and(|node| {
            !node.is_folder()
                && archive::detect_compression_format(Path::new(&node.name)).is_some()
                && archive::decompressed_file_name(Path::new(&node.name)).is_some()
        });
        for (name, action) in &self.context_actions {
            let enabled = match name.as_str() {
                "ctx-recenter" | "open-workspace-folder" => true,
                "ctx-open" => !busy && context_node.is_some(),
                "ctx-open-folder" => {
                    !busy
                        && context_node_data.is_some_and(|node| node.is_folder())
                        && context_node.is_some()
                }
                "ctx-properties" => !busy && context_node.is_some(),
                "ctx-expand" => !busy && context_node_data.is_some_and(|node| node.is_folder()),
                "ctx-new-folder-inside" | "ctx-new-file-inside" | "ctx-paste-into" => {
                    !busy && folder_override.is_some() && self.inline.is_none()
                }
                "ctx-new-folder-here" | "ctx-new-file-here" => {
                    !busy && self.context.node.is_none() && self.inline.is_none()
                }
                "ctx-paste-root" => !busy && self.context.node.is_none(),
                "ctx-rename" => !busy && selection_count == 1 && self.inline.is_none(),
                "ctx-copy" | "ctx-cut" | "ctx-delete" | "ctx-copy-out" => {
                    !busy && selection_count > 0
                }
                "ctx-move-root" => !busy && has_parent,
                "ctx-extract-here" => !busy && context_is_archive,
                "ctx-extract-folder" => !busy && context_is_archive_with_stem,
                "ctx-decompress-here" => !busy && context_is_compressed,
                _ => !busy,
            };
            action.set_enabled(enabled);
        }
    }

    fn refresh_ui(&self) {
        let scene = self.build_scene();
        self.window.canvas().set_scene(scene);
        self.window
            .set_selection_count(self.interaction.selection().len());
        self.update_busy_status();
        self.refresh_context_sensitivity();
        if let Some(inline) = &self.inline {
            let view = self.window.canvas().view();
            inline
                .handle
                .set_anchor(view.canvas_to_screen(inline.anchor_canvas), view.zoom);
        }
    }

    fn build_scene(&self) -> CanvasScene {
        let drag = self.interaction.active_drag();
        let mut preview_tree = self.tree.clone();
        let mut positions: HashMap<NodeId, Point> = HashMap::new();
        let preview_layout;
        let scene_tree;
        if let Some(drag) = drag {
            for (&folder, order) in drag.orders() {
                let children = preview_tree
                    .children(folder)
                    .map(|children| children.to_vec());
                if let Some(children) = children {
                    if children.len() == order.len()
                        && order.iter().all(|node| children.contains(node))
                    {
                        let _ = preview_tree.set_child_order(Some(folder), order);
                    }
                }
            }
            let structure_positions: HashMap<StructureId, Point> = preview_tree
                .top_level_nodes()
                .iter()
                .map(|&root| {
                    let id = StructureId::from_node(root);
                    (
                        id,
                        self.structure_targets
                            .get(&id)
                            .copied()
                            .unwrap_or_else(|| self.tree.anchor_or_origin(root)),
                    )
                })
                .collect();
            preview_layout =
                layout_tree_with_positions(&preview_tree, &self.metrics, &structure_positions);
            let captured = drag.is_captured();
            let dragged_items = drag.items();
            for node in preview_tree.visible_nodes() {
                let preview_position = preview_layout.position(node);
                if let Some(&position) = drag.positions().get(&node) {
                    let resolved = if captured {
                        preview_position.unwrap_or(position)
                    } else {
                        position
                    };
                    positions.insert(node, resolved);
                    continue;
                }
                let mut followed_delta = None;
                if !captured {
                    for &item in dragged_items {
                        if preview_tree.is_descendant_of(node, item) {
                            if let (Some(item_preview), Some(item_position)) =
                                (preview_layout.position(item), drag.position(item))
                            {
                                followed_delta = Some(Point::new(
                                    item_position.x - item_preview.x,
                                    item_position.y - item_preview.y,
                                ));
                                break;
                            }
                        }
                    }
                }
                if let (Some(delta), Some(preview_position)) = (followed_delta, preview_position) {
                    positions.insert(
                        node,
                        Point::new(preview_position.x + delta.x, preview_position.y + delta.y),
                    );
                    continue;
                }
                let position = self.rendered.get(&node).copied().or(preview_position);
                if let Some(position) = position {
                    positions.insert(node, position);
                }
            }
            scene_tree = preview_tree.clone();
        } else {
            preview_layout = self.layout.clone();
            for node in self.tree.visible_nodes() {
                let position = self
                    .rendered
                    .get(&node)
                    .copied()
                    .or_else(|| preview_layout.position(node));
                if let Some(position) = position {
                    positions.insert(node, position);
                }
            }
            scene_tree = self.tree.clone();
        }

        let mut scene =
            CanvasScene::from_layout_with_positions(&scene_tree, &preview_layout, &positions);
        let selection = self.interaction.selection();
        scene.selected = selection.selected().clone();
        scene.focus = selection.focus();
        scene.hovered = self.hovered;
        let mut cut = BTreeSet::new();
        for &root in &self.cut_preview {
            if self.tree.contains(root) {
                for node in self.tree.subtree_node_ids(root) {
                    cut.insert(node);
                }
            }
        }
        scene.cut = cut;
        scene.pending = self.pending_nodes.clone();
        scene.selection_box = self.box_select.as_ref().map(BoxSelectionState::rect);

        if let Some(drag) = drag {
            let target = drag.target();
            let target_folder = target.folder();
            let target_is_folder_node = matches!(target, DropTarget::FolderNode { .. });
            let insertion = match target {
                DropTarget::Ring {
                    folder,
                    insertion_index,
                } => {
                    let total_count = self
                        .tree
                        .children(folder)
                        .map(|children| children.len())
                        .unwrap_or(0)
                        .max(drag.items().len());
                    let (reference_angle, sector_width) = scene
                        .rings
                        .iter()
                        .find(|ring| ring.folder == folder)
                        .map(|ring| (ring.reference_angle, ring.sector_width))
                        .unwrap_or((0.0, std::f64::consts::TAU));
                    Some(RingInsertion {
                        folder,
                        insertion_index,
                        total_count,
                        block_len: drag.items().len(),
                        reference_angle,
                        sector_width,
                    })
                }
                _ => None,
            };
            let refused_folder = drag.refusal().map(|refusal| refusal.target_folder);
            let free_pointer = if drag.is_captured() {
                None
            } else {
                Some(self.pointer_canvas)
            };
            scene.drag = Some(CanvasDragPreview {
                dragged: drag.items().iter().copied().collect(),
                positions: drag
                    .positions()
                    .iter()
                    .map(|(&node, &position)| (node, position))
                    .collect(),
                captured_folder: drag.captured_folder(),
                target_folder,
                target_is_folder_node,
                insertion,
                refused_folder,
                free_pointer,
            });
        } else if let Some((folder, is_node)) = self.external_drop_preview {
            scene.drag = Some(CanvasDragPreview {
                target_folder: folder,
                target_is_folder_node: is_node,
                ..CanvasDragPreview::default()
            });
        }
        scene
    }

    fn drag_scene(&self) -> DragScene {
        let mut layout = self.layout.clone();
        for (&node, &position) in &self.rendered {
            layout.targets.insert(node, position);
        }
        DragScene::from_layout(&self.tree, &layout, self.metrics)
    }

    fn recompute_layout(&mut self) {
        let mut layout_tree_source = self.tree.clone();
        if let Some(drag) = self.interaction.active_drag() {
            for (&folder, order) in drag.orders() {
                let children = layout_tree_source
                    .children(folder)
                    .map(|children| children.to_vec());
                if let Some(children) = children {
                    if children.len() == order.len()
                        && order.iter().all(|node| children.contains(node))
                    {
                        let _ = layout_tree_source.set_child_order(Some(folder), order);
                    }
                }
            }
        }
        let roots: Vec<NodeId> = layout_tree_source.top_level_nodes().to_vec();
        let base_layout = layout_tree(&layout_tree_source, &self.metrics);
        let mut inputs = Vec::with_capacity(roots.len());
        for &root in &roots {
            let structure = StructureId::from_node(root);
            let anchor = self.tree.anchor(root).unwrap_or(Point::ORIGIN);
            let footprint = base_layout
                .structure_footprint(structure)
                .unwrap_or_else(|| self.metrics.radius());
            let rendered = self
                .rendered
                .get(&root)
                .copied()
                .or_else(|| self.structure_targets.get(&structure).copied())
                .unwrap_or(anchor);
            let mut pin = PinState::Passive;
            if let Some(drag) = self.interaction.active_drag() {
                if !drag.is_captured() && drag.items().contains(&root) {
                    if let Some(position) = drag.position(root) {
                        pin = PinState::Dragged(position);
                    }
                }
            }
            inputs.push(StructureInput {
                id: structure,
                anchor,
                footprint,
                rendered,
                pin,
            });
        }
        let solved = solve_structures(&inputs);
        self.structure_targets = solved.targets.clone();
        let layout =
            layout_tree_with_positions(&layout_tree_source, &self.metrics, &solved.targets);
        let old_rendered = std::mem::take(&mut self.rendered);
        for node in layout_tree_source.visible_nodes() {
            let Some(&target) = layout.targets.get(&node) else {
                continue;
            };
            let start = old_rendered
                .get(&node)
                .copied()
                .or_else(|| {
                    layout_tree_source
                        .parent(node)
                        .and_then(|parent| old_rendered.get(&parent).copied())
                })
                .or_else(|| {
                    layout_tree_source
                        .parent(node)
                        .and_then(|parent| layout.targets.get(&parent).copied())
                })
                .unwrap_or(target);
            self.rendered.insert(node, start);
        }
        self.layout = layout;
    }

    fn recompute_and_refresh(&mut self) {
        self.cleanup_tree_state();
        self.recompute_layout();
        self.refresh_ui();
        self.ensure_animation();
    }

    fn advance_animation(&mut self) -> bool {
        let targets = self.layout.targets.clone();
        let mut unsettled = false;
        for (&node, &target) in &targets {
            let current = self.rendered.get(&node).copied().unwrap_or(target);
            let dx = target.x - current.x;
            let dy = target.y - current.y;
            let remaining = (dx * dx + dy * dy).sqrt();
            if remaining > ANIMATION_EPSILON {
                self.rendered.insert(
                    node,
                    Point::new(
                        current.x + dx * ANIMATION_FACTOR,
                        current.y + dy * ANIMATION_FACTOR,
                    ),
                );
                unsettled = true;
            } else {
                self.rendered.insert(node, target);
            }
        }
        if unsettled {
            true
        } else {
            self.rendered.retain(|node, _| targets.contains_key(node));
            false
        }
    }

    fn ensure_animation(&mut self) {
        if self.tick_active || self.closed {
            return;
        }
        let targets = &self.layout.targets;
        let moving = targets.iter().any(|(node, target)| {
            self.rendered
                .get(node)
                .map(|current| current.distance_to(*target) > ANIMATION_EPSILON)
                .unwrap_or(true)
        });
        if !moving {
            return;
        }
        self.tick_active = true;
        let weak = self.session_weak.clone();
        let canvas = self.window.canvas().clone();
        canvas.add_tick_callback(move |_canvas, _clock| {
            let Some(app) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            let mut state = app.borrow_mut();
            let running = state.advance_animation();
            let scene = state.build_scene();
            state.window.canvas().set_scene(scene);
            if running {
                glib::ControlFlow::Continue
            } else {
                state.tick_active = false;
                glib::ControlFlow::Break
            }
        });
    }

    fn submit_job(
        &mut self,
        request: JobRequest,
        operation: PendingOperation,
        label: &str,
    ) -> bool {
        let operation_id = OperationId(self.next_operation_id);
        self.next_operation_id = self.next_operation_id.wrapping_add(1);
        let locks = request.path_locks();
        match self.coordinator.submit_request(operation_id, request) {
            Ok(ticket) => {
                if let Some(watcher) = self.watcher.as_mut() {
                    watcher.register_job(ticket.job_id, ticket.operation_id, &locks);
                }
                self.pending_jobs.insert(
                    ticket.job_id,
                    PendingJob {
                        operation,
                        label: label.to_string(),
                    },
                );
                self.update_busy_status();
                true
            }
            Err(error) => {
                self.show_operation_error(label, &error.to_string());
                false
            }
        }
    }

    fn submit_scan_for_record(&mut self, record: PendingOperation) -> bool {
        self.submit_job(
            JobRequest::ScanWorkspace {
                root: self.workspace_root.clone(),
            },
            record,
            "Refreshing workspace",
        )
    }

    fn show_operation_error(&self, operation: &str, message: &str) {
        let text = format!("{operation}: {message}");
        self.window.show_status_error(&text);
        overlay::show_toast_with_timeout(self.window.toast_overlay(), &text, 5);
    }

    fn handle_job_result(&mut self, result: JobResult) {
        if let Some(watcher) = self.watcher.as_mut() {
            if watcher.handle_job_result(&result) {
                return;
            }
        }
        if let Some(watcher) = self.watcher.as_mut() {
            let _ = watcher.complete_job(result.job_id);
        }
        let Some(pending) = self.pending_jobs.remove(&result.job_id) else {
            self.update_busy_status();
            return;
        };
        self.pending_nodes.clear();
        let label = pending.label.clone();
        let operation = pending.operation;
        match result.outcome {
            JobOutcome::Cancelled => {
                let close_cancelled = matches!(
                    &operation,
                    PendingOperation::SaveRun {
                        close_after: true,
                        ..
                    } | PendingOperation::SavePlan {
                        close_after: true,
                        ..
                    }
                );
                match operation {
                    PendingOperation::DeleteOriginals { record, .. } => {
                        self.window.show_toast("Copied files into workspace");
                        self.submit_scan_for_record(*record);
                    }
                    _ => {
                        if close_cancelled {
                            self.close_after_save = false;
                            self.accepting_commands = true;
                        }
                        if !self.closing {
                            self.window.show_toast("Operation canceled");
                        }
                        self.recompute_and_refresh();
                    }
                }
            }
            JobOutcome::Failed(error) => {
                let is_undo = matches!(operation, PendingOperation::UndoStep { .. });
                match operation {
                    PendingOperation::DeleteOriginals { record, context } => {
                        self.window
                            .show_status_error(&format!("{context}: copied instead ({error})"));
                        self.submit_scan_for_record(*record);
                    }
                    PendingOperation::SavePlan {
                        close_after,
                        destination: _,
                    }
                    | PendingOperation::SaveRun {
                        close_after,
                        destination: _,
                        replace: _,
                        capture: _,
                    } => {
                        self.show_operation_error(&label, &error.to_string());
                        if close_after || self.close_after_save {
                            self.close_after_save = false;
                            self.accepting_commands = true;
                        }
                    }
                    _ => {
                        self.show_operation_error(&label, &error.to_string());
                        if is_undo {
                            self.recompute_and_refresh();
                        } else {
                            self.refresh_ui();
                        }
                    }
                }
            }
            JobOutcome::Success(output) => {
                self.apply_job_success(operation, output);
            }
        }
        self.update_busy_status();
    }

    fn apply_job_success(&mut self, operation: PendingOperation, output: JobOutput) {
        match operation {
            PendingOperation::CreateFolder {
                parent,
                name,
                desired_anchor,
            } => {
                let result = self.tree.insert_node(NodeKind::Folder, name, parent, 1);
                match result {
                    Ok(node) => {
                        if let Some(desired) = desired_anchor {
                            let occupied = self.top_level_anchor_points_excluding(&[node]);
                            let anchor = place_anchor(desired, &occupied, self.anchor_clearance());
                            let _ = self.tree.set_anchor(node, anchor);
                        }
                        if let Some(record) = CreateFolderRecord::capture(&self.tree, node) {
                            self.undo.push(UndoRecord::CreateFolder(record));
                        }
                        self.recompute_and_refresh();
                    }
                    Err(error) => {
                        self.show_operation_error("Create folder", &error.to_string());
                        self.recompute_and_refresh();
                    }
                }
            }
            PendingOperation::CreateFile {
                parent,
                name,
                desired_anchor,
                order_before,
            } => {
                let result = self.tree.insert_node(NodeKind::File, name, parent, 1);
                match result {
                    Ok(node) => {
                        if let Some(desired) = desired_anchor {
                            let occupied = self.top_level_anchor_points_excluding(&[node]);
                            let anchor = place_anchor(desired, &occupied, self.anchor_clearance());
                            let _ = self.tree.set_anchor(node, anchor);
                        }
                        if let Some(record) =
                            CreateEntriesRecord::capture(&self.tree, parent, &[node], order_before)
                        {
                            self.undo.push(UndoRecord::CreateEntries(record));
                        }
                        self.recompute_and_refresh();
                    }
                    Err(error) => {
                        self.show_operation_error("Create file", &error.to_string());
                        self.recompute_and_refresh();
                    }
                }
            }
            PendingOperation::Rename {
                node,
                old_name,
                new_name,
            } => match self.tree.rename_node(node, &new_name) {
                Ok(()) => {
                    if let Some(record) = RenameRecord::capture(&self.tree, node, old_name) {
                        self.undo.push(UndoRecord::Rename(record));
                    }
                    self.recompute_and_refresh();
                }
                Err(error) => {
                    self.show_operation_error("Rename", &error.to_string());
                    self.recompute_and_refresh();
                }
            },
            PendingOperation::Trash { entries } => {
                let mut handles_by_path: HashMap<PathBuf, crate::core::undo::TrashRestoreHandle> =
                    HashMap::new();
                if let JobOutput::Trash(trash_entries) = &output {
                    for entry in trash_entries {
                        handles_by_path.insert(
                            entry.original_path.clone(),
                            crate::core::undo::TrashRestoreHandle {
                                original_path: entry.original_path.clone(),
                                trash_path: entry.trash_path.clone(),
                                info_path: entry.info_path.clone(),
                            },
                        );
                    }
                }
                let mut removed = Vec::new();
                let mut handles = Vec::new();
                let mut all_restorable = true;
                for (node, _relative, absolute) in entries {
                    if let Some(subtree) = self.tree.remove_subtree(node) {
                        let handle = handles_by_path.get(&absolute).cloned();
                        if handle.is_none() {
                            all_restorable = false;
                        }
                        handles.push(handle);
                        removed.push(subtree);
                    }
                }
                let restorable = all_restorable && !removed.is_empty();
                if let Some(record) = TrashRecord::capture(&self.tree, removed, handles, restorable)
                {
                    self.undo.push(UndoRecord::Trash(record));
                }
                self.recompute_and_refresh();
                self.window.show_toast("Moved to Trash");
            }
            PendingOperation::Move {
                items,
                destination_parent,
                target_order,
                desired_anchors,
                tree_before,
                clear_cut,
                opened_root,
                toast,
            } => {
                let mut failed = None;
                for &item in &items {
                    if !self.tree.contains(item) {
                        continue;
                    }
                    let insertion = target_order
                        .as_ref()
                        .and_then(|order| order.iter().position(|&candidate| candidate == item));
                    if let Err(error) = self.tree.reparent(item, destination_parent, insertion) {
                        failed = Some(error.to_string());
                        break;
                    }
                }
                if let Some(order) = target_order.as_ref() {
                    if let Err(error) = self.tree.set_child_order(destination_parent, order) {
                        failed = Some(error.to_string());
                    }
                }
                if failed.is_none() && destination_parent.is_none() {
                    let desired = desired_anchors.unwrap_or_default();
                    let mut occupied = self.top_level_anchor_points_excluding(&items);
                    let fallback = opened_root.unwrap_or_else(|| self.viewport_center_canvas());
                    for &item in &items {
                        if !self.tree.contains(item) {
                            continue;
                        }
                        let base = desired.get(&item).copied().unwrap_or(fallback);
                        let anchor = place_anchor(base, &occupied, self.anchor_clearance());
                        let _ = self.tree.set_anchor(item, anchor);
                        occupied.push(anchor);
                    }
                }
                if let Some(message) = failed {
                    self.show_operation_error("Move", &message);
                } else {
                    if let Some(record) =
                        MoveEntriesRecord::capture(tree_before.as_ref(), &self.tree, &items)
                    {
                        self.undo.push(UndoRecord::MoveEntries(record));
                    }
                    if clear_cut {
                        self.cut_preview.clear();
                        if self
                            .clipboard
                            .as_ref()
                            .is_some_and(|payload| payload.mode == ClipboardMode::Cut)
                        {
                            self.clipboard = None;
                        }
                    }
                    if !toast.is_empty() {
                        self.window.show_toast(toast);
                    }
                }
                self.recompute_and_refresh();
            }
            PendingOperation::RecordCreated {
                target_parent,
                order_before,
                root_paths,
                desired_anchor,
                clear_cut,
                toast,
            } => {
                if let JobOutput::Scan(scan_result) = output {
                    match reconcile_scan_result(
                        &mut self.tree,
                        &scan_result,
                        &ScanRequest::default(),
                    ) {
                        Ok(report) => {
                            let root_ids: Vec<NodeId> = root_paths
                                .iter()
                                .filter_map(|path| {
                                    path.strip_prefix(&self.workspace_root)
                                        .ok()
                                        .and_then(|relative| relative.to_str())
                                        .and_then(|relative| self.tree.node_by_path(relative))
                                })
                                .collect();
                            if target_parent.is_none() && !root_ids.is_empty() {
                                let desired =
                                    desired_anchor.unwrap_or_else(|| self.viewport_center_canvas());
                                self.assign_anchors_to_created(&root_ids, desired, None);
                            }
                            self.assign_anchors_for_report(&report, target_parent.is_none());
                            if let Some(record) = CreateEntriesRecord::capture(
                                &self.tree,
                                target_parent,
                                &root_ids,
                                order_before,
                            ) {
                                self.undo.push(UndoRecord::CreateEntries(record));
                            }
                            if clear_cut {
                                self.cut_preview.clear();
                            }
                            if let Some(message) = toast {
                                self.window.show_toast(message);
                            }
                            self.recompute_and_refresh();
                        }
                        Err(error) => {
                            self.show_operation_error("Reconcile", &error.to_string());
                            self.recompute_and_refresh();
                        }
                    }
                }
            }
            PendingOperation::Import {
                target_parent,
                order_before,
                desired_anchor,
                move_sources,
            } => {
                let paths = match output {
                    JobOutput::Paths(paths) => paths,
                    _ => Vec::new(),
                };
                if paths.is_empty() {
                    self.window.show_toast("No supported files were imported.");
                    self.recompute_and_refresh();
                    return;
                }
                let record = PendingOperation::RecordCreated {
                    target_parent,
                    order_before,
                    root_paths: paths.clone(),
                    desired_anchor,
                    clear_cut: false,
                    toast: Some("Imported"),
                };
                if let Some(sources) = move_sources {
                    if paths.len() == sources.len() {
                        let submitted = self.submit_job(
                            JobRequest::DeleteExternal { paths: sources },
                            PendingOperation::DeleteOriginals {
                                record: Box::new(record),
                                context: "Remove external originals".to_string(),
                            },
                            "Finishing move",
                        );
                        if !submitted {
                            self.show_status_only("Imported files as a copy.");
                        }
                    } else {
                        self.show_status_only(
                            "Some entries were skipped; imported entries were copied.",
                        );
                        self.submit_scan_for_record(record);
                    }
                } else {
                    self.submit_scan_for_record(record);
                }
            }
            PendingOperation::PasteCopy {
                target_parent,
                order_before,
                desired_anchor,
            } => {
                let paths = match output {
                    JobOutput::Paths(paths) => paths,
                    _ => Vec::new(),
                };
                let record = PendingOperation::RecordCreated {
                    target_parent,
                    order_before,
                    root_paths: paths,
                    desired_anchor,
                    clear_cut: false,
                    toast: Some("Pasted"),
                };
                self.submit_scan_for_record(record);
            }
            PendingOperation::PasteText {
                target_parent,
                order_before,
                desired_anchor,
            } => {
                let paths = match output {
                    JobOutput::Paths(paths) => paths,
                    _ => Vec::new(),
                };
                let record = PendingOperation::RecordCreated {
                    target_parent,
                    order_before,
                    root_paths: paths,
                    desired_anchor,
                    clear_cut: false,
                    toast: Some("Pasted text"),
                };
                self.submit_scan_for_record(record);
            }
            PendingOperation::PasteImage {
                target_parent,
                order_before,
                desired_anchor,
            } => {
                let paths = match output {
                    JobOutput::Paths(paths) => paths,
                    _ => Vec::new(),
                };
                let record = PendingOperation::RecordCreated {
                    target_parent,
                    order_before,
                    root_paths: paths,
                    desired_anchor,
                    clear_cut: false,
                    toast: Some("Pasted image"),
                };
                self.submit_scan_for_record(record);
            }
            PendingOperation::ArchiveExtract {
                target_parent,
                order_before,
                desired_anchor,
                toast,
            } => {
                let (paths, skipped) = match output {
                    JobOutput::Paths(paths) => (paths, Vec::new()),
                    JobOutput::PathsWithSkipped { paths, skipped } => (paths, skipped),
                    _ => (Vec::new(), Vec::new()),
                };
                if !skipped.is_empty() {
                    let message = if skipped.len() == 1 {
                        format!("Archive warning: {}", skipped[0])
                    } else {
                        format!(
                            "Archive warning: {} entries skipped (first: {})",
                            skipped.len(),
                            skipped[0]
                        )
                    };
                    self.window.show_toast(&message);
                }
                if paths.is_empty() {
                    if skipped.is_empty() {
                        self.window.show_toast("Archive was empty");
                    }
                    self.recompute_and_refresh();
                    return;
                }
                let record = PendingOperation::RecordCreated {
                    target_parent,
                    order_before,
                    root_paths: paths,
                    desired_anchor,
                    clear_cut: false,
                    toast: Some(toast),
                };
                self.submit_scan_for_record(record);
            }
            PendingOperation::SavePlan {
                destination,
                close_after,
            } => {
                let report = match output {
                    JobOutput::Collision(report) => *report,
                    _ => {
                        self.show_operation_error("Save", "Unexpected save preflight result.");
                        return;
                    }
                };
                if report.has_type_conflicts() {
                    let body = type_conflict_body(&report);
                    self.window
                        .show_error("Cannot replace conflicting entries", &body);
                    if close_after {
                        self.close_after_save = false;
                        self.accepting_commands = true;
                    }
                    self.refresh_ui();
                    return;
                }
                if report.has_conflicts() {
                    let conflicts = conflict_lines(&report);
                    let window = self.window.window().clone();
                    let weak = self.session_weak.clone();
                    let destination_for_callback = destination.clone();
                    chooser::show_conflict_dialog(
                        &window,
                        "Save into existing destination?",
                        &conflicts,
                        &[],
                        move |choice| {
                            let Some(app) = weak.upgrade() else {
                                return;
                            };
                            let mut state = app.borrow_mut();
                            match choice {
                                ConflictChoice::Replace => {
                                    state.start_save_run(
                                        destination_for_callback.clone(),
                                        true,
                                        close_after,
                                    );
                                }
                                ConflictChoice::Cancel => {
                                    if close_after {
                                        state.close_after_save = false;
                                        state.accepting_commands = true;
                                    }
                                    state.refresh_ui();
                                }
                            }
                        },
                    );
                } else {
                    self.start_save_run(destination, false, close_after);
                }
            }
            PendingOperation::SaveRun {
                destination,
                replace,
                capture,
                close_after,
            } => {
                let _ = (destination, replace);
                let cleared = self.changed.complete_save_from_tree(&capture, &self.tree);
                self.close_after_save = false;
                if cleared {
                    self.window.show_toast("Saved workspace");
                } else {
                    self.window
                        .show_toast("Saved; workspace changed during save");
                }
                if close_after {
                    self.allow_close = true;
                    self.pending_close = true;
                } else {
                    self.accepting_commands = true;
                }
                self.refresh_ui();
            }
            PendingOperation::CopyOutPlan {
                sources,
                destination,
            } => {
                let report = match output {
                    JobOutput::Collision(report) => *report,
                    _ => {
                        self.show_operation_error("Copy Out", "Unexpected preflight result.");
                        return;
                    }
                };
                if report.has_type_conflicts() {
                    let body = type_conflict_body(&report);
                    self.window
                        .show_error("Cannot replace conflicting entries", &body);
                    self.refresh_ui();
                    return;
                }
                if report.has_conflicts() {
                    let conflicts = conflict_lines(&report);
                    let window = self.window.window().clone();
                    let weak = self.session_weak.clone();
                    let destination_for_callback = destination.clone();
                    let sources_for_callback = sources.clone();
                    chooser::show_conflict_dialog(
                        &window,
                        "Copy Out into existing destination?",
                        &conflicts,
                        &[],
                        move |choice| {
                            let Some(app) = weak.upgrade() else {
                                return;
                            };
                            let mut state = app.borrow_mut();
                            match choice {
                                ConflictChoice::Replace => {
                                    state.start_copy_out_run(
                                        sources_for_callback.clone(),
                                        destination_for_callback.clone(),
                                        true,
                                    );
                                }
                                ConflictChoice::Cancel => state.refresh_ui(),
                            }
                        },
                    );
                } else {
                    self.start_copy_out_run(sources, destination, false);
                }
            }
            PendingOperation::CopyOutRun {
                destination,
                replace,
            } => {
                let _ = (destination, replace);
                self.window.show_toast("Copied out");
                self.recompute_and_refresh();
            }
            PendingOperation::DeleteOriginals { record, context } => {
                let _ = context;
                self.window.show_toast("Moved into workspace");
                self.submit_scan_for_record(*record);
            }
            PendingOperation::DeleteWorkspace { relative_paths } => {
                for relative in relative_paths {
                    if let Some(node) = self.tree.node_by_path(&relative) {
                        self.tree.remove_subtree(node);
                    }
                }
                self.recompute_and_refresh();
            }
            PendingOperation::UndoStep { action, remaining } => {
                if let Err(error) = UndoPlan::new(vec![action]).apply_to_tree(&mut self.tree) {
                    self.show_operation_error("Undo", &error.to_string());
                    self.recompute_and_refresh();
                    return;
                }
                self.suppress_queued_watcher_scans();
                self.continue_undo(remaining);
            }
        }
    }

    fn show_status_only(&self, message: &str) {
        self.window.show_status_error(message);
    }

    fn sync_downloads_link(&mut self) -> Result<(), String> {
        if self.config.downloads_link {
            if self.downloads_link.is_some() {
                return Ok(());
            }
            let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
                return Ok(());
            };
            if let Some(link) = create_downloads_link(&self.workspace_root, &home)
                .map_err(|error| error.to_string())?
            {
                self.downloads_link = Some(link);
            }
            Ok(())
        } else if let Some(link) = self.downloads_link.as_ref() {
            link.cleanup().map_err(|error| error.to_string())?;
            self.downloads_link = None;
            Ok(())
        } else {
            Ok(())
        }
    }

    fn assign_anchors_to_created(
        &mut self,
        node_ids: &[NodeId],
        desired: Point,
        override_anchors: Option<&[Point]>,
    ) {
        let mut occupied = self.top_level_anchor_points_excluding(node_ids);
        let clearance = self.anchor_clearance();
        for (index, &node) in node_ids.iter().enumerate() {
            if !self.tree.contains(node) {
                continue;
            }
            let desired = override_anchors
                .and_then(|anchors| anchors.get(index).copied())
                .unwrap_or(desired);
            let anchor = place_anchor(desired, &occupied, clearance);
            let _ = self.tree.set_anchor(node, anchor);
            occupied.push(anchor);
        }
    }

    fn assign_anchors_for_report(&mut self, report: &ReconcileReport, skip_existing: bool) {
        if report.created_top_level.is_empty() {
            return;
        }
        let desired = self.viewport_center_canvas();
        let ids: Vec<NodeId> = report
            .created_top_level
            .iter()
            .copied()
            .filter(|&node| {
                self.tree.contains(node)
                    && self
                        .tree
                        .anchor(node)
                        .map(|anchor| anchor == Point::ORIGIN)
                        .unwrap_or(false)
            })
            .collect();
        if !ids.is_empty() {
            if skip_existing {
                let mut occupied = self.top_level_anchor_points_excluding(&ids);
                let clearance = self.anchor_clearance();
                for node in ids {
                    let anchor = place_anchor(desired, &occupied, clearance);
                    let _ = self.tree.set_anchor(node, anchor);
                    occupied.push(anchor);
                }
            } else {
                self.assign_anchors_to_created(&ids, desired, None);
            }
        }
    }

    fn suppress_queued_watcher_scans(&mut self) {
        if let Some(generation) = self
            .watcher
            .as_mut()
            .map(WorkspaceWatcher::invalidate_pending_scans)
        {
            self.watcher_min_generation = Some(generation);
        }
    }

    fn handle_watcher_message(&mut self, message: WatcherMessage) {
        match message {
            WatcherMessage::ScanCompleted {
                generation,
                request,
                result,
            } => {
                if self
                    .watcher_min_generation
                    .is_some_and(|minimum| generation < minimum)
                {
                    return;
                }
                if self.interaction.is_dragging() {
                    self.interaction.cancel();
                }
                match reconcile_scan_result(&mut self.tree, &result, &request) {
                    Ok(report) => {
                        self.assign_anchors_for_report(&report, false);
                        self.recompute_and_refresh();
                    }
                    Err(error) => {
                        self.show_operation_error("Reconcile workspace", &error.to_string());
                    }
                }
            }
            WatcherMessage::ScanFailed { message, .. } => {
                if !self.closing {
                    self.show_status_only(&format!("Workspace scan failed: {message}"));
                }
            }
            WatcherMessage::ScanSubmitFailed { message, .. } => {
                if !self.closing {
                    self.show_status_only(&format!("Could not start workspace scan: {message}"));
                }
            }
            WatcherMessage::MonitorError { path, message } => {
                if !self.closing {
                    self.show_status_only(&format!(
                        "Workspace monitor failed for {}: {message}",
                        path.display()
                    ));
                }
            }
            WatcherMessage::ScanScheduled { .. } | WatcherMessage::StaleScanIgnored { .. } => {}
        }
    }

    fn submit_create_folder(
        &mut self,
        parent: Option<NodeId>,
        name: String,
        desired_anchor: Option<Point>,
    ) {
        if !self.accepting_commands || self.closing || self.closed {
            return;
        }
        let parent_dir = match self.target_directory(parent) {
            Ok(path) => path,
            Err(message) => {
                self.show_operation_error("New folder", &message);
                return;
            }
        };
        let request = JobRequest::CreateFolder {
            parent: parent_dir,
            name: name.clone(),
        };
        let operation = PendingOperation::CreateFolder {
            parent,
            name,
            desired_anchor,
        };
        self.submit_job(request, operation, "Creating folder");
    }

    fn submit_create_file(
        &mut self,
        parent: Option<NodeId>,
        name: String,
        desired_anchor: Option<Point>,
    ) {
        if !self.accepting_commands || self.closing || self.closed {
            return;
        }
        let parent_dir = match self.target_directory(parent) {
            Ok(path) => path,
            Err(message) => {
                self.show_operation_error("New file", &message);
                return;
            }
        };
        let order_before = self.container_order(parent);
        let request = JobRequest::CreateFile {
            parent: parent_dir,
            name: name.clone(),
        };
        let operation = PendingOperation::CreateFile {
            parent,
            name,
            desired_anchor,
            order_before,
        };
        self.submit_job(request, operation, "Creating file");
    }

    fn trigger_new_folder_at(&mut self, target: FocusTarget, desired_anchor: Option<Point>) {
        if !self.can_run_commands() {
            return;
        }
        let parent = target.folder();
        if let Some(folder) = parent {
            if !self.tree.contains(folder) {
                self.show_status_only("The target folder no longer exists.");
                return;
            }
        }
        let name = next_new_folder_name(&self.tree, parent);
        let anchor = desired_anchor.unwrap_or_else(|| self.viewport_center_canvas());
        let anchor_canvas = match parent {
            Some(folder) => self.rendered_center(folder),
            None => anchor,
        };
        let snapshot = self.tree.clone();
        let parent_for_validation = parent;
        let validator = move |text: &str| {
            validate_name(text).map_err(|error| error.to_string())?;
            if snapshot.find_child(parent_for_validation, text).is_some() {
                return Err("A file or folder with that name already exists.".to_string());
            }
            Ok(())
        };
        let weak = self.session_weak.clone();
        let inline_target = InlineTarget::NewFolder {
            parent,
            desired_anchor: if parent.is_none() { Some(anchor) } else { None },
        };
        let view = self.window.canvas().view();
        let screen_position = view.canvas_to_screen(anchor_canvas);
        let overlay_widget = self.window.content_overlay().clone();
        let handle = InlineEntryHandle::show(
            &overlay_widget,
            &name,
            InlineEntryMode::NewFolder,
            true,
            validator,
            move |outcome| {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let mut state = app.borrow_mut();
                state.inline = None;
                match outcome {
                    InlineEntryOutcome::Commit(text) => match &inline_target {
                        InlineTarget::NewFolder {
                            parent,
                            desired_anchor,
                        } => {
                            let (parent, desired_anchor) = (*parent, *desired_anchor);
                            state.submit_create_folder(parent, text, desired_anchor);
                        }
                        InlineTarget::NewFile { .. } | InlineTarget::Rename { .. } => {}
                    },
                    InlineEntryOutcome::Cancel => {}
                }
                state.refresh_ui();
            },
        );
        handle.set_anchor(screen_position, view.zoom);
        self.inline = Some(ActiveInline {
            handle,
            anchor_canvas,
        });
        self.refresh_ui();
    }

    fn trigger_new_file_at(&mut self, target: FocusTarget, desired_anchor: Option<Point>) {
        if !self.can_run_commands() {
            return;
        }
        let parent = target.folder();
        if let Some(folder) = parent {
            if !self.tree.contains(folder) {
                self.show_status_only("The target folder no longer exists.");
                return;
            }
        }
        let name = next_new_file_name(&self.tree, parent);
        let anchor = desired_anchor.unwrap_or_else(|| self.viewport_center_canvas());
        let anchor_canvas = match parent {
            Some(folder) => self.rendered_center(folder),
            None => anchor,
        };
        let snapshot = self.tree.clone();
        let parent_for_validation = parent;
        let validator = move |text: &str| {
            validate_name(text).map_err(|error| error.to_string())?;
            if snapshot.find_child(parent_for_validation, text).is_some() {
                return Err("A file or folder with that name already exists.".to_string());
            }
            Ok(())
        };
        let weak = self.session_weak.clone();
        let inline_target = InlineTarget::NewFile {
            parent,
            desired_anchor: if parent.is_none() { Some(anchor) } else { None },
        };
        let view = self.window.canvas().view();
        let screen_position = view.canvas_to_screen(anchor_canvas);
        let overlay_widget = self.window.content_overlay().clone();
        let handle = InlineEntryHandle::show(
            &overlay_widget,
            &name,
            InlineEntryMode::NewFile,
            true,
            validator,
            move |outcome| {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let mut state = app.borrow_mut();
                state.inline = None;
                match outcome {
                    InlineEntryOutcome::Commit(text) => match &inline_target {
                        InlineTarget::NewFile {
                            parent,
                            desired_anchor,
                        } => {
                            let (parent, desired_anchor) = (*parent, *desired_anchor);
                            state.submit_create_file(parent, text, desired_anchor);
                        }
                        InlineTarget::NewFolder { .. } | InlineTarget::Rename { .. } => {}
                    },
                    InlineEntryOutcome::Cancel => {}
                }
                state.refresh_ui();
            },
        );
        handle.set_anchor(screen_position, view.zoom);
        self.inline = Some(ActiveInline {
            handle,
            anchor_canvas,
        });
        self.refresh_ui();
    }

    fn trigger_rename_node(&mut self, node: NodeId) {
        if !self.can_run_commands() {
            return;
        }
        let Some(data) = self.tree.node(node) else {
            return;
        };
        let old_name = data.name.clone();
        let parent = data.parent;
        let anchor_canvas = self.rendered_center(node);
        let snapshot = self.tree.clone();
        let validator = {
            let old_name = old_name.clone();
            move |text: &str| {
                if text == old_name {
                    return Ok(());
                }
                validate_name(text).map_err(|error| error.to_string())?;
                if snapshot.find_child(parent, text).is_some() {
                    return Err("A file or folder with that name already exists.".to_string());
                }
                Ok(())
            }
        };
        let weak = self.session_weak.clone();
        let inline_target = InlineTarget::Rename {
            node,
            old_name: old_name.clone(),
        };
        let view = self.window.canvas().view();
        let screen_position = view.canvas_to_screen(anchor_canvas);
        let overlay_widget = self.window.content_overlay().clone();
        let handle = InlineEntryHandle::show(
            &overlay_widget,
            &old_name,
            InlineEntryMode::Rename,
            true,
            validator,
            move |outcome| {
                let Some(app) = weak.upgrade() else {
                    return;
                };
                let mut state = app.borrow_mut();
                state.inline = None;
                if let InlineEntryOutcome::Commit(text) = outcome {
                    if let InlineTarget::Rename { node, old_name } = &inline_target {
                        if text != *old_name {
                            state.submit_rename(*node, old_name.clone(), text);
                        }
                    }
                }
                state.refresh_ui();
            },
        );
        handle.set_anchor(screen_position, view.zoom);
        self.inline = Some(ActiveInline {
            handle,
            anchor_canvas,
        });
        self.refresh_ui();
    }

    fn trigger_rename_selected(&mut self) {
        let selection = self.interaction.selection();
        if selection.len() != 1 {
            return;
        }
        let Some(node) = selection.selected().iter().next().copied() else {
            return;
        };
        self.trigger_rename_node(node);
    }

    fn submit_rename(&mut self, node: NodeId, old_name: String, new_name: String) {
        if !self.accepting_commands || self.closing || self.closed {
            return;
        }
        let Some(current_path) = self.absolute_path(node) else {
            return;
        };
        self.pending_nodes.insert(node);
        let Some(parent) = self.tree.parent(node) else {
            let destination = self.workspace_root.join(&new_name);
            let request = JobRequest::Rename {
                source: current_path,
                destination,
            };
            self.submit_job(
                request,
                PendingOperation::Rename {
                    node,
                    old_name,
                    new_name,
                },
                "Renaming",
            );
            return;
        };
        let Some(parent_path) = self.absolute_path(parent) else {
            return;
        };
        let destination = parent_path.join(&new_name);
        let request = JobRequest::Rename {
            source: current_path,
            destination,
        };
        self.submit_job(
            request,
            PendingOperation::Rename {
                node,
                old_name,
                new_name,
            },
            "Renaming",
        );
    }

    fn trigger_delete(&mut self) {
        if !self.can_run_commands() {
            return;
        }
        let selected: Vec<NodeId> = self
            .interaction
            .selection()
            .ordered_selection(&self.tree.visible_nodes());
        let roots = minimal_roots(&self.tree, &selected);
        if roots.is_empty() {
            return;
        }
        let mut names = Vec::new();
        let mut includes_non_empty_folders = false;
        let mut entries = Vec::new();
        for &root in &roots {
            let Some(node) = self.tree.node(root) else {
                continue;
            };
            names.push(node.name.clone());
            if node.kind == NodeKind::Folder && !node.children.is_empty() {
                includes_non_empty_folders = true;
            }
            if let Some(absolute) = self.absolute_path(root) {
                entries.push((root, node.relative_path.clone(), absolute));
            }
        }
        let weak = self.session_weak.clone();
        let window = self.window.window().clone();
        let pending_entries = entries.clone();
        overlay::show_delete_confirmation(&window, &names, includes_non_empty_folders, move || {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let mut state = app.borrow_mut();
            if !state.accepting_commands || state.closing || state.closed {
                return;
            }
            let paths: Vec<PathBuf> = pending_entries
                .iter()
                .map(|(_, _, path)| path.clone())
                .collect();
            state
                .pending_nodes
                .extend(pending_entries.iter().map(|(node, _, _)| *node));
            state.submit_job(
                JobRequest::Trash { paths },
                PendingOperation::Trash {
                    entries: pending_entries.clone(),
                },
                "Moving to Trash",
            );
        });
    }

    fn trigger_copy(&mut self) {
        if !self.can_run_commands() {
            return;
        }
        let selected: Vec<NodeId> = self
            .interaction
            .selection()
            .ordered_selection(&self.tree.visible_nodes());
        let roots = minimal_roots(&self.tree, &selected);
        if roots.is_empty() {
            return;
        }
        let relative_paths: Vec<String> = roots
            .iter()
            .filter_map(|&node| self.tree.path_of(node).map(str::to_string))
            .collect();
        if relative_paths.is_empty() {
            return;
        }
        let uris: Vec<String> = relative_paths
            .iter()
            .filter_map(|relative| launch::workspace_file_uri(&self.workspace_root, relative).ok())
            .collect();
        let payload = InternalClipboard::new(ClipboardMode::Copy, relative_paths);
        let gdk_clipboard = self.window.canvas().display().clipboard();
        if let Err(error) = clipboard::write_internal_files(&gdk_clipboard, &payload, &uris) {
            self.show_operation_error("Copy", &error);
            return;
        }
        self.clipboard = Some(payload);
        self.cut_preview.clear();
        self.refresh_ui();
    }

    fn trigger_cut(&mut self) {
        if !self.can_run_commands() {
            return;
        }
        let selected: Vec<NodeId> = self
            .interaction
            .selection()
            .ordered_selection(&self.tree.visible_nodes());
        let roots = minimal_roots(&self.tree, &selected);
        if roots.is_empty() {
            return;
        }
        let relative_paths: Vec<String> = roots
            .iter()
            .filter_map(|&node| self.tree.path_of(node).map(str::to_string))
            .collect();
        if relative_paths.is_empty() {
            return;
        }
        let uris: Vec<String> = relative_paths
            .iter()
            .filter_map(|relative| launch::workspace_file_uri(&self.workspace_root, relative).ok())
            .collect();
        let payload = InternalClipboard::new(ClipboardMode::Cut, relative_paths);
        let gdk_clipboard = self.window.canvas().display().clipboard();
        if let Err(error) = clipboard::write_internal_files(&gdk_clipboard, &payload, &uris) {
            self.show_operation_error("Cut", &error);
            return;
        }
        self.clipboard = Some(payload);
        self.cut_preview = roots.into_iter().collect();
        self.refresh_ui();
    }

    fn trigger_paste_at(&mut self, target: FocusTarget) {
        if !self.accepting_commands
            || self.closing
            || self.closed
            || self.inline.is_some()
            || self.is_busy()
        {
            return;
        }
        let parent = target.folder();
        if let Some(folder) = parent {
            if !self.tree.contains(folder) {
                self.show_status_only("The target folder no longer exists.");
                return;
            }
        }
        let clipboard = self.window.canvas().display().clipboard();
        let root = self.workspace_root.clone();
        let internal = self.clipboard.clone();
        let weak = self.session_weak.clone();
        clipboard::read_clipboard(clipboard, root, internal, move |resolution| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let mut state = app.borrow_mut();
            state.handle_clipboard_resolution(parent, resolution);
        });
    }

    fn handle_clipboard_resolution(
        &mut self,
        parent: Option<NodeId>,
        resolution: ClipboardResolution,
    ) {
        if !self.accepting_commands || self.closing || self.closed {
            return;
        }
        if let Some(folder) = parent {
            if !self.tree.contains(folder) {
                self.show_status_only("The target folder no longer exists.");
                return;
            }
        }
        let order_before = self.container_order(parent);
        let desired_anchor = if parent.is_none() {
            Some(self.viewport_center_canvas())
        } else {
            None
        };
        match resolution {
            ClipboardResolution::Internal {
                mode,
                relative_paths,
            } => match mode {
                ClipboardMode::Copy => {
                    let sources: Vec<PathBuf> = relative_paths
                        .iter()
                        .map(|relative| self.workspace_root.join(relative))
                        .collect();
                    let destination_dir = match self.target_directory(parent) {
                        Ok(path) => path,
                        Err(message) => {
                            self.show_operation_error("Paste", &message);
                            return;
                        }
                    };
                    self.submit_job(
                        JobRequest::Copy {
                            sources,
                            destination_dir,
                        },
                        PendingOperation::PasteCopy {
                            target_parent: parent,
                            order_before,
                            desired_anchor,
                        },
                        "Pasting",
                    );
                }
                ClipboardMode::Cut => {
                    let items: Vec<NodeId> = relative_paths
                        .iter()
                        .filter_map(|relative| self.tree.node_by_path(relative))
                        .collect();
                    if items.is_empty() {
                        self.show_status_only("The cut entries are no longer in the workspace.");
                        return;
                    }
                    if let Some(folder) = parent {
                        for &item in &items {
                            if self.tree.is_same_or_descendant_of(folder, item) {
                                self.show_operation_error(
                                    "Move",
                                    "Cannot move a folder into itself or one of its descendants.",
                                );
                                return;
                            }
                        }
                    }
                    let sources: Vec<PathBuf> = relative_paths
                        .iter()
                        .map(|relative| self.workspace_root.join(relative))
                        .collect();
                    let destination_dir = match self.target_directory(parent) {
                        Ok(path) => path,
                        Err(message) => {
                            self.show_operation_error("Paste", &message);
                            return;
                        }
                    };
                    let tree_before = self.tree.clone();
                    self.pending_nodes.extend(items.iter().copied());
                    self.submit_job(
                        JobRequest::Move {
                            sources,
                            destination_dir,
                        },
                        PendingOperation::Move {
                            items,
                            destination_parent: parent,
                            target_order: None,
                            desired_anchors: None,
                            tree_before: Box::new(tree_before),
                            clear_cut: true,
                            opened_root: desired_anchor,
                            toast: "Moved",
                        },
                        "Moving",
                    );
                }
            },
            ClipboardResolution::ExternalFiles(paths) => {
                let destination_dir = match self.target_directory(parent) {
                    Ok(path) => path,
                    Err(message) => {
                        self.show_operation_error("Paste", &message);
                        return;
                    }
                };
                self.submit_job(
                    JobRequest::Import {
                        sources: paths,
                        destination_dir,
                    },
                    PendingOperation::Import {
                        target_parent: parent,
                        order_before,
                        desired_anchor,
                        move_sources: None,
                    },
                    "Importing files",
                );
            }
            ClipboardResolution::Image(bytes) => {
                let destination_dir = match self.target_directory(parent) {
                    Ok(path) => path,
                    Err(message) => {
                        self.show_operation_error("Paste", &message);
                        return;
                    }
                };
                self.submit_job(
                    JobRequest::CreateImageFile {
                        destination_dir,
                        bytes,
                    },
                    PendingOperation::PasteImage {
                        target_parent: parent,
                        order_before,
                        desired_anchor,
                    },
                    "Pasting image",
                );
            }
            ClipboardResolution::Text(text) => {
                let destination_dir = match self.target_directory(parent) {
                    Ok(path) => path,
                    Err(message) => {
                        self.show_operation_error("Paste", &message);
                        return;
                    }
                };
                self.submit_job(
                    JobRequest::CreateTextFile {
                        destination_dir,
                        text,
                    },
                    PendingOperation::PasteText {
                        target_parent: parent,
                        order_before,
                        desired_anchor,
                    },
                    "Pasting text",
                );
            }
            ClipboardResolution::Unsupported => {
                self.window
                    .show_toast("Clipboard has no files, image, or text to paste.");
            }
        }
    }

    fn trigger_copy_out(&mut self) {
        if !self.can_run_commands() || self.copy_out_chooser_open {
            return;
        }
        let selected: Vec<NodeId> = self
            .interaction
            .selection()
            .ordered_selection(&self.tree.visible_nodes());
        let roots = minimal_roots(&self.tree, &selected);
        if roots.is_empty() {
            return;
        }
        let sources: Vec<PathBuf> = roots
            .iter()
            .filter_map(|&node| self.absolute_path(node))
            .collect();
        if sources.is_empty() {
            return;
        }
        self.copy_out_chooser_open = true;
        let weak = self.session_weak.clone();
        let window = self.window.window().clone();
        chooser::choose_copy_out_folder(&window, move |choice| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let mut state = app.borrow_mut();
            state.copy_out_chooser_open = false;
            match choice {
                FolderChoice::Selected(path) => {
                    state.begin_copy_out(sources, path);
                }
                FolderChoice::Cancelled => {}
                FolderChoice::Failed(message) => {
                    state.show_operation_error("Copy Out", &message);
                }
            }
        });
    }

    fn begin_copy_out(&mut self, sources: Vec<PathBuf>, destination: PathBuf) {
        if !self.accepting_commands || self.closing || self.closed {
            return;
        }
        let destination = match chooser::validate_destination(&self.workspace_root, &destination) {
            Ok(path) => path,
            Err(message) => {
                self.show_operation_error("Copy Out", &message);
                return;
            }
        };
        self.submit_job(
            JobRequest::PlanCopyOut {
                sources: sources.clone(),
                destination_dir: destination.clone(),
            },
            PendingOperation::CopyOutPlan {
                sources,
                destination,
            },
            "Checking Copy Out destination",
        );
    }

    fn start_copy_out_run(&mut self, sources: Vec<PathBuf>, destination: PathBuf, replace: bool) {
        self.submit_job(
            JobRequest::CopyOut {
                sources,
                destination_dir: destination.clone(),
                replace,
            },
            PendingOperation::CopyOutRun {
                destination,
                replace,
            },
            "Copying out",
        );
    }

    fn trigger_save_flow(&mut self, close_after: bool) {
        if self.save_chooser_open || self.closing || self.closed {
            return;
        }
        if !close_after && !self.accepting_commands {
            return;
        }
        if !close_after && self.is_busy() {
            return;
        }
        self.close_after_save = close_after;
        self.save_chooser_open = true;
        let weak = self.session_weak.clone();
        let window = self.window.window().clone();
        chooser::choose_save_folder(&window, move |choice| {
            let Some(app) = weak.upgrade() else {
                return;
            };
            let mut state = app.borrow_mut();
            state.save_chooser_open = false;
            match choice {
                FolderChoice::Selected(path) => {
                    state.begin_save_plan(path, close_after);
                }
                FolderChoice::Cancelled => {
                    if close_after {
                        state.close_after_save = false;
                        state.accepting_commands = true;
                    }
                }
                FolderChoice::Failed(message) => {
                    if close_after {
                        state.close_after_save = false;
                        state.accepting_commands = true;
                    }
                    state.show_operation_error("Save", &message);
                }
            }
        });
    }

    fn begin_save_plan(&mut self, destination: PathBuf, close_after: bool) {
        if self.closing || self.closed || self.is_busy() {
            return;
        }
        let destination = match chooser::validate_destination(&self.workspace_root, &destination) {
            Ok(path) => path,
            Err(message) => {
                self.show_operation_error("Save", &message);
                if close_after {
                    self.close_after_save = false;
                    self.accepting_commands = true;
                }
                return;
            }
        };
        self.submit_job(
            JobRequest::PlanSave {
                destination_dir: destination.clone(),
            },
            PendingOperation::SavePlan {
                destination,
                close_after,
            },
            "Checking save destination",
        );
    }

    fn start_save_run(&mut self, destination: PathBuf, replace: bool, close_after: bool) {
        let capture = self.changed.begin_save(&self.tree);
        self.submit_job(
            JobRequest::Save {
                workspace_root: self.workspace_root.clone(),
                destination_dir: destination.clone(),
                replace,
            },
            PendingOperation::SaveRun {
                destination,
                replace,
                capture,
                close_after,
            },
            "Saving workspace",
        );
    }

    fn trigger_undo(&mut self) {
        if !self.can_run_commands() {
            return;
        }
        let trash = self.trash.clone();
        let plan = match self.undo.prepare_undo(&self.tree, &trash) {
            Ok(plan) => plan,
            Err(crate::core::undo::UndoError::EmptyStack) => return,
            Err(error) => {
                self.show_status_only(&error.to_string());
                return;
            }
        };
        let actions: VecDeque<UndoAction> = plan.actions().iter().cloned().collect();
        self.continue_undo(actions);
    }

    fn continue_undo(&mut self, mut actions: VecDeque<UndoAction>) {
        while let Some(action) = actions.pop_front() {
            let job_request = match &action {
                UndoAction::Reorder(_) | UndoAction::Anchor(_) => {
                    if let Err(error) =
                        UndoPlan::new(vec![action.clone()]).apply_to_tree(&mut self.tree)
                    {
                        self.show_operation_error("Undo", &error.to_string());
                        self.recompute_and_refresh();
                        return;
                    }
                    continue;
                }
                UndoAction::Copy(_) => {
                    self.show_operation_error("Undo", "Unsupported undo action.");
                    self.recompute_and_refresh();
                    return;
                }
                UndoAction::Move(move_action) => {
                    if move_action.from_parent == move_action.to_parent {
                        JobRequest::Rename {
                            source: self.workspace_root.join(&move_action.from_path),
                            destination: self.workspace_root.join(&move_action.to_path),
                        }
                    } else {
                        let destination_dir = match move_action.to_path.rsplit_once('/') {
                            Some((parent, _)) => self.workspace_root.join(parent),
                            None => self.workspace_root.clone(),
                        };
                        JobRequest::Move {
                            sources: vec![self.workspace_root.join(&move_action.from_path)],
                            destination_dir,
                        }
                    }
                }
                UndoAction::Trash(trash_action) => {
                    let paths: Vec<PathBuf> = trash_action
                        .entries
                        .iter()
                        .map(|entry| self.workspace_root.join(&entry.relative_path))
                        .collect();
                    JobRequest::Trash { paths }
                }
                UndoAction::Restore(restore_action) => {
                    let entries: Vec<TrashEntry> = restore_action
                        .entries
                        .iter()
                        .map(|entry| TrashEntry {
                            original_path: entry.trash.original_path.clone(),
                            trash_path: entry.trash.trash_path.clone(),
                            info_path: entry.trash.info_path.clone(),
                        })
                        .collect();
                    JobRequest::Restore { entries }
                }
            };
            self.submit_job(
                job_request,
                PendingOperation::UndoStep {
                    action,
                    remaining: actions,
                },
                "Undoing",
            );
            return;
        }
        self.undo.commit_successful_undo();
        self.recompute_and_refresh();
    }

    fn trigger_open_node(&mut self, node: NodeId) {
        let Some(data) = self.tree.node(node) else {
            return;
        };
        if data.is_folder() {
            self.toggle_folder(node);
            return;
        }
        let Some(relative) = self.tree.path_of(node).map(str::to_string) else {
            return;
        };
        if let Err(error) = launch::launch_workspace_file(&self.workspace_root, &relative) {
            self.show_operation_error("Open", &error.to_string());
        }
    }

    fn trigger_open_folder(&mut self, node: NodeId) {
        let Some(data) = self.tree.node(node) else {
            return;
        };
        if !data.is_folder() {
            return;
        }
        let Some(relative) = self.tree.path_of(node).map(str::to_string) else {
            return;
        };
        if let Err(error) = launch::launch_workspace_folder(&self.workspace_root, &relative) {
            self.show_operation_error("Open in File Browser", &error.to_string());
        }
    }

    fn trigger_open_workspace_folder(&mut self) {
        if let Err(error) = launch::launch_folder_in_new_window(&self.workspace_root) {
            self.show_operation_error("Open Workspace Folder", &error.to_string());
        }
    }

    fn trigger_properties(&mut self, node: NodeId) {
        let Some(data) = self.tree.node(node) else {
            return;
        };
        let absolute_path = self.absolute_path(node);
        let name = data.name.clone();
        let kind = if data.is_folder() { "Folder" } else { "File" };
        let relative = data.relative_path.clone();
        let absolute = absolute_path
            .as_ref()
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "Unavailable".to_string());
        let content_type = if data.is_folder() {
            "Folder".to_string()
        } else {
            absolute_path
                .as_ref()
                .and_then(|path| icons::content_type_description_for_file(path))
                .or_else(|| icons::content_type_description_for_path(&relative))
                .unwrap_or_else(|| "Unknown".to_string())
        };
        let mut lines = vec![
            format!("Name: {name}"),
            format!("Kind: {kind}"),
            format!("Type: {content_type}"),
            format!("Workspace path: {relative}"),
            format!("Location: {absolute}"),
        ];
        if let Some(path) = absolute_path {
            if let Ok(metadata) = std::fs::metadata(&path) {
                if metadata.is_file() {
                    lines.push(format!("Size: {} bytes", metadata.len()));
                } else if metadata.is_dir() {
                    let count = std::fs::read_dir(&path)
                        .map(|entries| entries.count())
                        .unwrap_or(0);
                    lines.push(format!("Direct entries: {count}"));
                }
                lines.push(format!(
                    "Permissions: {} ({:04o})",
                    format_permissions(metadata.mode()),
                    metadata.mode() & 0o7777
                ));
                lines.push(format!("Owner UID: {}", metadata.uid()));
                lines.push(format!("Group GID: {}", metadata.gid()));
                lines.push(format!("Links: {}", metadata.nlink()));
                lines.push(format!(
                    "Device:Inode: {}:{}",
                    metadata.dev(),
                    metadata.ino()
                ));
                if let Some(modified) = format_file_time(metadata.modified().ok()) {
                    lines.push(format!("Modified: {modified}"));
                }
                if let Some(accessed) = format_file_time(metadata.accessed().ok()) {
                    lines.push(format!("Accessed: {accessed}"));
                }
                if let Some(created) = format_file_time(metadata.created().ok()) {
                    lines.push(format!("Created: {created}"));
                }
            }
        }
        let body = lines.join("\n");
        overlay::show_properties_dialog(self.window.window(), &body);
    }

    fn toggle_folder(&mut self, node: NodeId) {
        if self.tree.toggle_expanded(node).is_ok() {
            self.recompute_and_refresh();
        }
    }

    fn trigger_move_to_root(&mut self) {
        if !self.can_run_commands() {
            return;
        }
        let selected: Vec<NodeId> = self
            .interaction
            .selection()
            .ordered_selection(&self.tree.visible_nodes());
        let items: Vec<NodeId> = minimal_roots(&self.tree, &selected)
            .into_iter()
            .filter(|&node| self.tree.parent(node).is_some())
            .collect();
        if items.is_empty() {
            return;
        }
        let mut sources = Vec::new();
        let mut desired = BTreeMap::new();
        for &item in &items {
            let Some(path) = self.absolute_path(item) else {
                continue;
            };
            sources.push(path);
            desired.insert(item, self.rendered_center(item));
        }
        if sources.is_empty() {
            return;
        }
        let tree_before = self.tree.clone();
        self.pending_nodes.extend(items.iter().copied());
        self.submit_job(
            JobRequest::Move {
                sources,
                destination_dir: self.workspace_root.clone(),
            },
            PendingOperation::Move {
                items,
                destination_parent: None,
                target_order: None,
                desired_anchors: Some(desired),
                tree_before: Box::new(tree_before),
                clear_cut: false,
                opened_root: None,
                toast: "Moved to root",
            },
            "Moving to root",
        );
    }

    fn trigger_extract_archive(&mut self, node: NodeId, mode: ExtractMode) {
        if !self.can_run_commands() {
            return;
        }
        let Some(data) = self.tree.node(node).cloned() else {
            return;
        };
        if data.is_folder() {
            return;
        }
        let Some(archive_path) = self.absolute_path(node) else {
            return;
        };
        let Some(destination_parent) = archive_path.parent().map(Path::to_path_buf) else {
            self.show_operation_error("Extract", "The archive has no parent folder.");
            return;
        };
        if archive::detect_archive_format(&archive_path).is_none() {
            self.show_operation_error("Extract", "Unsupported archive format.");
            return;
        }
        let order_before = self.container_order(data.parent);
        let desired_anchor = if data.parent.is_none() {
            Some(self.viewport_center_canvas())
        } else {
            None
        };
        self.submit_job(
            JobRequest::ExtractArchive {
                archive: archive_path,
                destination_parent,
                mode,
            },
            PendingOperation::ArchiveExtract {
                target_parent: data.parent,
                order_before,
                desired_anchor,
                toast: "Extracted archive",
            },
            "Extracting archive",
        );
    }

    fn trigger_decompress(&mut self, node: NodeId) {
        if !self.can_run_commands() {
            return;
        }
        let Some(data) = self.tree.node(node).cloned() else {
            return;
        };
        if data.is_folder() {
            return;
        }
        let Some(archive_path) = self.absolute_path(node) else {
            return;
        };
        let Some(destination_parent) = archive_path.parent().map(Path::to_path_buf) else {
            self.show_operation_error("Decompress", "The file has no parent folder.");
            return;
        };
        if archive::detect_compression_format(&archive_path).is_none()
            || archive::decompressed_file_name(&archive_path).is_none()
        {
            self.show_operation_error("Decompress", "Unsupported compressed file.");
            return;
        }
        let order_before = self.container_order(data.parent);
        let desired_anchor = if data.parent.is_none() {
            Some(self.viewport_center_canvas())
        } else {
            None
        };
        self.submit_job(
            JobRequest::DecompressFile {
                archive: archive_path,
                destination_parent,
            },
            PendingOperation::ArchiveExtract {
                target_parent: data.parent,
                order_before,
                desired_anchor,
                toast: "Decompressed file",
            },
            "Decompressing file",
        );
    }

    fn commit_drop(&mut self, outcome: crate::core::interaction::DropOutcome) {
        let items = outcome.items.clone();
        if !outcome.needs_filesystem_move {
            if outcome.orders.is_empty()
                && outcome.target == DropTarget::Free
                && items.iter().all(|&item| self.tree.parent(item).is_none())
            {
                self.commit_anchor_drop(&items, &outcome.positions);
                return;
            }
            let mut records = Vec::new();
            for (folder, new_order) in &outcome.orders {
                let Some(old_order) = self.tree.children(*folder).map(|order| order.to_vec())
                else {
                    continue;
                };
                if old_order.as_slice() == new_order.as_slice() {
                    continue;
                }
                if let Err(error) = self.tree.set_child_order(Some(*folder), new_order) {
                    self.show_operation_error("Reorder", &error.to_string());
                    self.recompute_and_refresh();
                    return;
                }
                if let Some(record) =
                    ReorderRecord::capture(&self.tree, *folder, old_order, new_order.clone())
                {
                    records.push(record);
                }
            }
            for record in records {
                self.undo.push(UndoRecord::Reorder(record));
            }
            self.recompute_and_refresh();
            return;
        }
        let destination_parent = outcome.target.folder();
        if let Some(folder) = destination_parent {
            for &item in &items {
                if self.tree.is_same_or_descendant_of(folder, item) {
                    self.show_operation_error(
                        "Drop",
                        "Cannot move a folder into itself or one of its descendants.",
                    );
                    self.recompute_and_refresh();
                    return;
                }
            }
        }
        let mut sources = Vec::new();
        for &item in &items {
            let Some(path) = self.absolute_path(item) else {
                continue;
            };
            sources.push(path);
        }
        if sources.is_empty() {
            return;
        }
        let destination_dir = match self.target_directory(destination_parent) {
            Ok(path) => path,
            Err(message) => {
                self.show_operation_error("Drop", &message);
                return;
            }
        };
        let target_order =
            destination_parent.and_then(|folder| outcome.orders.get(&folder).cloned());
        let desired_anchors = if destination_parent.is_none() {
            Some(outcome.positions.clone())
        } else {
            None
        };
        let tree_before = self.tree.clone();
        self.pending_nodes.extend(items.iter().copied());
        self.submit_job(
            JobRequest::Move {
                sources,
                destination_dir,
            },
            PendingOperation::Move {
                items,
                destination_parent,
                target_order,
                desired_anchors,
                tree_before: Box::new(tree_before),
                clear_cut: false,
                opened_root: None,
                toast: "Moved",
            },
            "Moving",
        );
    }

    fn commit_anchor_drop(&mut self, items: &[NodeId], positions: &BTreeMap<NodeId, Point>) {
        let mut occupied = self.top_level_anchor_points_excluding(items);
        let clearance = self.anchor_clearance();
        let mut records = Vec::new();
        for &item in items {
            let Some(node) = self.tree.node(item) else {
                continue;
            };
            if node.parent.is_some() {
                continue;
            }
            let Some(old_anchor) = self.tree.anchor(item) else {
                continue;
            };
            let desired = positions.get(&item).copied().unwrap_or(old_anchor);
            let new_anchor = place_anchor(desired, &occupied, clearance);
            if new_anchor.distance_to(old_anchor) <= ANIMATION_EPSILON {
                occupied.push(old_anchor);
                continue;
            }
            if self.tree.set_anchor(item, new_anchor).is_ok() {
                occupied.push(new_anchor);
                if let Some(record) = MoveAnchorRecord::capture(&self.tree, item, old_anchor) {
                    records.push(record);
                }
            }
        }
        for record in records {
            self.undo.push(UndoRecord::MoveAnchor(record));
        }
        self.recompute_and_refresh();
    }

    fn handle_clipboard_shortcut(&mut self, key: gdk::Key) -> bool {
        let focus = self.interaction.selection().command_target(&self.tree);
        if key == gdk::Key::c {
            self.trigger_copy();
            true
        } else if key == gdk::Key::x {
            self.trigger_cut();
            true
        } else if key == gdk::Key::v {
            self.trigger_paste_at(focus);
            true
        } else if key == gdk::Key::z {
            self.trigger_undo();
            true
        } else if key == gdk::Key::a {
            let visible = self.tree.visible_nodes();
            self.interaction
                .selection_mut()
                .select_all_visible(&visible);
            self.refresh_ui();
            true
        } else if key == gdk::Key::s {
            self.trigger_save_flow(false);
            true
        } else {
            false
        }
    }

    pub(crate) fn handle_primary_press(
        &mut self,
        x: f64,
        y: f64,
        modifiers: gdk::ModifierType,
        n_press: i32,
    ) {
        self.pointer_screen = Point::new(x, y);
        self.pointer_canvas = self.window.canvas().screen_to_canvas(self.pointer_screen);
        if self.inline.is_some() || !self.accepting_commands || self.closing || self.closed {
            return;
        }
        self.window.canvas().grab_focus();
        let canvas_point = self.pointer_canvas;
        if n_press >= 2 {
            if let CanvasHit::Node(node) = self.window.canvas().hit_test_canvas(canvas_point) {
                self.trigger_open_node(node);
            }
            return;
        }
        if self.space_down {
            self.press = Some(PressState {
                action: PressAction::Pan,
            });
            self.pan.begin(self.pointer_screen);
            return;
        }
        match self.window.canvas().hit_test_canvas(canvas_point) {
            CanvasHit::ExpandControl(node) => {
                self.toggle_folder(node);
            }
            CanvasHit::Node(node) => {
                let scene = self.drag_scene();
                let ctrl = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
                self.interaction
                    .press(&scene, Some(node), canvas_point, ctrl);
                self.press = Some(PressState {
                    action: PressAction::Node(node),
                });
                self.refresh_ui();
            }
            CanvasHit::Empty => {
                if modifiers.contains(gdk::ModifierType::SHIFT_MASK) {
                    let selection = self.interaction.selection();
                    self.box_select = Some(BoxSelectionState {
                        start: canvas_point,
                        current: canvas_point,
                        baseline: selection.selected().clone(),
                        baseline_focus: selection.focus(),
                    });
                    self.press = Some(PressState {
                        action: PressAction::BoxSelect,
                    });
                    self.refresh_ui();
                    return;
                }
                let scene = self.drag_scene();
                self.interaction.press(&scene, None, canvas_point, false);
                self.press = Some(PressState {
                    action: PressAction::Pan,
                });
                self.pan.begin(self.pointer_screen);
                self.refresh_ui();
            }
        }
    }

    pub(crate) fn handle_middle_press(&mut self, x: f64, y: f64) {
        self.pointer_screen = Point::new(x, y);
        self.pointer_canvas = self.window.canvas().screen_to_canvas(self.pointer_screen);
        if self.inline.is_some() {
            return;
        }
        self.press = Some(PressState {
            action: PressAction::Pan,
        });
        self.pan.begin(self.pointer_screen);
    }

    pub(crate) fn handle_pointer_motion(&mut self, x: f64, y: f64, _modifiers: gdk::ModifierType) {
        self.pointer_screen = Point::new(x, y);
        self.pointer_canvas = self.window.canvas().screen_to_canvas(self.pointer_screen);
        if self.inline.is_none() && self.press.is_none() {
            let hovered = match self.window.canvas().hit_test_canvas(self.pointer_canvas) {
                CanvasHit::Node(node) | CanvasHit::ExpandControl(node) => Some(node),
                CanvasHit::Empty => None,
            };
            if hovered != self.hovered {
                self.hovered = hovered;
                self.window.canvas().set_hovered(hovered);
            }
            return;
        }
        let Some(press_action) = self.press.as_ref().map(|press| press.action) else {
            return;
        };
        match press_action {
            PressAction::Pan => {
                let delta = self.pan.delta(self.pointer_screen);
                if delta.x != 0.0 || delta.y != 0.0 {
                    self.window.canvas().pan_by_screen(delta);
                }
            }
            PressAction::Node(_) => {
                if self.inline.is_some() {
                    return;
                }
                let scene = self.drag_scene();
                self.interaction.motion(&scene, self.pointer_canvas);
                if self.interaction.is_dragging() {
                    self.recompute_layout();
                    self.refresh_ui();
                    self.ensure_animation();
                }
            }
            PressAction::BoxSelect => {
                self.update_box_selection(self.pointer_canvas);
                self.refresh_ui();
            }
        }
    }

    pub(crate) fn handle_primary_release(&mut self, x: f64, y: f64, _modifiers: gdk::ModifierType) {
        self.pointer_screen = Point::new(x, y);
        self.pointer_canvas = self.window.canvas().screen_to_canvas(self.pointer_screen);
        let Some(press) = self.press.take() else {
            return;
        };
        self.pan.end();
        if matches!(press.action, PressAction::BoxSelect) {
            self.update_box_selection(self.pointer_canvas);
            self.box_select = None;
            self.refresh_ui();
            return;
        }
        if !matches!(press.action, PressAction::Node(_)) || self.drag_source_active {
            return;
        }
        if self.inline.is_some() {
            return;
        }
        let scene = self.drag_scene();
        let release = self.interaction.release(&scene, self.pointer_canvas);
        match release {
            PointerRelease::Click { .. } | PointerRelease::Idle => {
                self.refresh_ui();
            }
            PointerRelease::Refused(refusal) => {
                self.show_operation_error(
                    "Drop",
                    &format!(
                        "Cannot move {} into that folder.",
                        self.tree
                            .node(refusal.moved)
                            .map(|node| node.name.as_str())
                            .unwrap_or("entry")
                    ),
                );
                self.recompute_and_refresh();
            }
            PointerRelease::Dropped(outcome) => {
                for (&node, &position) in &outcome.positions {
                    self.rendered.insert(node, position);
                }
                self.commit_drop(outcome);
            }
        }
    }

    pub(crate) fn handle_middle_release(&mut self, _x: f64, _y: f64) {
        self.press = None;
        self.pan.end();
    }

    pub(crate) fn handle_secondary_press(&mut self, x: f64, y: f64) {
        if self.inline.is_some() || self.closing || self.closed {
            return;
        }
        self.pointer_screen = Point::new(x, y);
        self.pointer_canvas = self.window.canvas().screen_to_canvas(self.pointer_screen);
        let canvas_point = self.pointer_canvas;
        let hit = self.window.canvas().hit_test_canvas(canvas_point);
        match hit {
            CanvasHit::Node(node) | CanvasHit::ExpandControl(node) => {
                self.interaction.selection_mut().right_click(Some(node));
                let node_data = self.tree.node(node).cloned();
                let folder_override = node_data
                    .as_ref()
                    .filter(|data| data.is_folder())
                    .map(|_| node);
                self.context = ContextState {
                    node: Some(node),
                    folder_override,
                    click_canvas: None,
                };
                self.refresh_ui();
                let menu = self.build_node_menu(node);
                if let Some(previous) = self.context_popover.take() {
                    if previous.parent().is_some() {
                        previous.popdown();
                    }
                }
                let window = self.window.window().clone();
                self.context_popover = Some(overlay::popup_menu_at(
                    self.window.canvas(),
                    &window,
                    &menu,
                    x,
                    y,
                ));
            }
            CanvasHit::Empty => {
                let ring_folder = self.ring_folder_at(canvas_point);
                self.context = ContextState {
                    node: None,
                    folder_override: ring_folder,
                    click_canvas: Some(canvas_point),
                };
                self.refresh_ui();
                let menu = match ring_folder {
                    Some(folder) => self.build_ring_menu(folder),
                    None => self.build_empty_menu(),
                };
                if let Some(previous) = self.context_popover.take() {
                    if previous.parent().is_some() {
                        previous.popdown();
                    }
                }
                let window = self.window.window().clone();
                self.context_popover = Some(overlay::popup_menu_at(
                    self.window.canvas(),
                    &window,
                    &menu,
                    x,
                    y,
                ));
            }
        }
    }

    fn build_node_menu(&self, node: NodeId) -> gio::Menu {
        let menu = gio::Menu::new();
        let Some(data) = self.tree.node(node) else {
            return menu;
        };
        if data.is_folder() {
            let expand_label = if data.expanded { "Collapse" } else { "Expand" };
            menu.append(Some(expand_label), Some("win.ctx-expand"));
            menu.append(Some("Open in File Browser"), Some("win.ctx-open-folder"));
            menu.append(Some("New Folder Inside"), Some("win.ctx-new-folder-inside"));
            menu.append(Some("New File Inside"), Some("win.ctx-new-file-inside"));
            menu.append(Some("Paste Into Folder"), Some("win.ctx-paste-into"));
        } else {
            menu.append(Some("Open"), Some("win.ctx-open"));
            let name_path = Path::new(&data.name);
            if archive::detect_archive_format(name_path).is_some() {
                menu.append(Some("Extract Here"), Some("win.ctx-extract-here"));
                if archive::archive_stem(name_path).is_some() {
                    menu.append(Some("Extract to Folder"), Some("win.ctx-extract-folder"));
                }
            } else if archive::detect_compression_format(name_path).is_some()
                && archive::decompressed_file_name(name_path).is_some()
            {
                menu.append(Some("Decompress Here"), Some("win.ctx-decompress-here"));
            }
        }
        let selection = self.interaction.selection();
        if selection.len() == 1 {
            menu.append(Some("Rename"), Some("win.ctx-rename"));
        }
        menu.append(Some("Copy"), Some("win.ctx-copy"));
        menu.append(Some("Cut"), Some("win.ctx-cut"));
        menu.append(Some("Delete"), Some("win.ctx-delete"));
        menu.append(Some("Copy Out"), Some("win.ctx-copy-out"));
        let has_parent = self.tree.parent(node).is_some()
            || selection
                .selected()
                .iter()
                .any(|&selected| self.tree.parent(selected).is_some());
        if has_parent {
            menu.append(Some("Move to Root"), Some("win.ctx-move-root"));
        }
        menu.append(Some("Properties"), Some("win.ctx-properties"));
        menu
    }

    fn build_ring_menu(&self, folder: NodeId) -> gio::Menu {
        let menu = gio::Menu::new();
        if self.tree.node(folder).is_some() {
            menu.append(Some("New Folder Inside"), Some("win.ctx-new-folder-inside"));
            menu.append(Some("New File Inside"), Some("win.ctx-new-file-inside"));
            menu.append(Some("Paste Into Folder"), Some("win.ctx-paste-into"));
        }
        menu.append(Some("Recenter"), Some("win.ctx-recenter"));
        menu
    }

    fn build_empty_menu(&self) -> gio::Menu {
        let menu = gio::Menu::new();
        menu.append(Some("New Folder Here"), Some("win.ctx-new-folder-here"));
        menu.append(Some("New File Here"), Some("win.ctx-new-file-here"));
        menu.append(Some("Paste at Root"), Some("win.ctx-paste-root"));
        menu.append(Some("Recenter"), Some("win.ctx-recenter"));
        menu
    }

    pub(crate) fn handle_key_pressed(
        &mut self,
        key: gdk::Key,
        modifiers: gdk::ModifierType,
    ) -> bool {
        if key == gdk::Key::space {
            self.space_down = true;
            return true;
        }
        if self.inline.is_some() || self.closing || self.closed {
            return false;
        }
        let ctrl = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
        if key == gdk::Key::Escape {
            if let Some(box_select) = self.box_select.take() {
                let visible = self.tree.visible_nodes();
                let selection = self.interaction.selection_mut();
                selection.set_selected(box_select.baseline, &visible);
                selection.set_focus(box_select.baseline_focus);
                self.press = None;
                self.refresh_ui();
                return true;
            }
            if self.interaction.cancel() {
                self.recompute_and_refresh();
                return true;
            }
            if !self.cut_preview.is_empty()
                || self
                    .clipboard
                    .as_ref()
                    .is_some_and(|payload| payload.mode == ClipboardMode::Cut)
            {
                self.cut_preview.clear();
                if self
                    .clipboard
                    .as_ref()
                    .is_some_and(|payload| payload.mode == ClipboardMode::Cut)
                {
                    self.clipboard = None;
                }
                self.refresh_ui();
                return true;
            }
            return false;
        }
        if key == gdk::Key::Delete {
            self.trigger_delete();
            return true;
        }
        if key == gdk::Key::F2 {
            self.trigger_rename_selected();
            return true;
        }
        if key == gdk::Key::Home {
            self.window.canvas().recenter();
            return true;
        }
        if key == gdk::Key::Return {
            let node = self.interaction.selection().focus().or_else(|| {
                self.interaction
                    .selection()
                    .selected()
                    .iter()
                    .next()
                    .copied()
            });
            if let Some(node) = node {
                self.trigger_open_node(node);
                return true;
            }
            return false;
        }
        if ctrl {
            return self.handle_clipboard_shortcut(key);
        }
        false
    }

    pub(crate) fn handle_key_released(&mut self, key: gdk::Key) {
        if key == gdk::Key::space {
            self.space_down = false;
        }
    }

    pub(crate) fn handle_scroll(&mut self, dx: f64, dy: f64, modifiers: gdk::ModifierType) {
        if self.inline.is_some() {
            return;
        }
        if modifiers.contains(gdk::ModifierType::CONTROL_MASK) {
            let factor = scroll_zoom_factor(dy);
            self.window
                .canvas()
                .zoom_by_factor_around_screen(self.pointer_screen, factor);
        } else {
            let delta = wheel_pan_delta(dx, dy);
            self.window.canvas().pan_by_screen(delta);
        }
    }

    pub(crate) fn handle_pinch(&mut self, center: Option<Point>, scale: f64) {
        if self.inline.is_some() || !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let screen = center.unwrap_or_else(|| {
            let (width, height) = self.window.canvas().viewport_size();
            Point::new(width / 2.0, height / 2.0)
        });
        self.window
            .canvas()
            .zoom_by_factor_around_screen(screen, scale);
    }

    pub(crate) fn drag_out_action_mask(&self) -> gdk::DragAction {
        if self.config.drag_out == DragAction::Move {
            gdk::DragAction::COPY | gdk::DragAction::MOVE
        } else {
            gdk::DragAction::COPY
        }
    }

    pub(crate) fn external_drop_action(&self) -> gdk::DragAction {
        let preferred = if self.drag_source_active {
            self.config.drag_out
        } else {
            self.config.drag_in
        };
        if preferred == DragAction::Move {
            gdk::DragAction::MOVE
        } else {
            gdk::DragAction::COPY
        }
    }

    pub(crate) fn handle_drag_prepare(&mut self, x: f64, y: f64) -> Option<gdk::ContentProvider> {
        if self.inline.is_some() || self.closing || self.closed {
            return None;
        }
        let Some(PressAction::Node(pressed_node)) = self.press.as_ref().map(|press| press.action)
        else {
            return None;
        };
        if !self.interaction.selection().is_selected(pressed_node)
            && self.interaction.pending_node() != Some(pressed_node)
        {
            return None;
        }
        let pointer = self.window.canvas().screen_to_canvas(Point::new(x, y));
        let selected: Vec<NodeId> = self
            .interaction
            .selection()
            .ordered_selection(&self.tree.visible_nodes());
        let roots = minimal_roots(&self.tree, &selected);
        if roots.is_empty() {
            return None;
        }
        let mut uris = Vec::new();
        for &node in &roots {
            if let Some(relative) = self.tree.path_of(node) {
                if let Ok(uri) = launch::workspace_file_uri(&self.workspace_root, relative) {
                    uris.push(uri);
                }
            }
        }
        if uris.is_empty() {
            return None;
        }
        let scene = self.drag_scene();
        if !self.interaction.is_dragging() {
            self.interaction.motion(&scene, pointer);
            if !self.interaction.is_dragging() {
                self.interaction.motion(
                    &scene,
                    pointer.offset(crate::core::interaction::DRAG_START_THRESHOLD + 1.0, 0.0),
                );
            }
        }
        if self.interaction.is_dragging() {
            self.drag_source_active = true;
            self.drag_source_nodes = roots;
            self.recompute_layout();
            self.refresh_ui();
            self.ensure_animation();
        } else {
            return None;
        }
        let uri_list = clipboard::format_uri_list(&uris);
        Some(gdk::ContentProvider::for_bytes(
            clipboard::URI_LIST_MIME,
            &glib::Bytes::from_owned(uri_list.into_bytes()),
        ))
    }

    pub(crate) fn handle_drag_begin(&mut self, drag: &gdk::Drag) {
        if self.config.drag_out == DragAction::Move {
            drag.set_selected_action(gdk::DragAction::MOVE);
        } else {
            drag.set_selected_action(gdk::DragAction::COPY);
        }
        self.drag_source_active = true;
        self.press = None;
        self.pan.end();
    }

    pub(crate) fn handle_drag_end(&mut self, drag: &gdk::Drag, _delete_data: bool) {
        self.drag_source_active = false;
        self.press = None;
        self.pan.end();
        let nodes = std::mem::take(&mut self.drag_source_nodes);
        if self.interaction.is_dragging() {
            self.interaction.cancel();
        }
        let action = drag.selected_action();
        if action == gdk::DragAction::MOVE
            && self.config.drag_out == DragAction::Move
            && !nodes.is_empty()
        {
            let roots = minimal_roots(&self.tree, &nodes);
            let relative_paths: Vec<String> = roots
                .iter()
                .filter_map(|&node| self.tree.path_of(node).map(str::to_string))
                .collect();
            let paths: Vec<PathBuf> = roots
                .iter()
                .filter_map(|&node| self.absolute_path(node))
                .collect();
            if !paths.is_empty() {
                self.pending_nodes.extend(roots.iter().copied());
                self.submit_job(
                    JobRequest::DeleteExternal { paths },
                    PendingOperation::DeleteWorkspace { relative_paths },
                    "Moving out",
                );
            }
        } else if action == gdk::DragAction::COPY
            && self.config.drag_out == DragAction::Move
            && !nodes.is_empty()
            && !self.closing
        {
            self.window.show_toast("Copied out instead of moving");
        }
        self.recompute_and_refresh();
    }

    pub(crate) fn handle_drop_motion(&mut self, x: f64, y: f64) {
        let screen = Point::new(x, y);
        self.pointer_screen = screen;
        self.pointer_canvas = self.window.canvas().screen_to_canvas(screen);
        if self.drag_source_active && self.interaction.is_dragging() {
            let scene = self.drag_scene();
            self.interaction.motion(&scene, self.pointer_canvas);
            self.recompute_layout();
            self.refresh_ui();
            self.ensure_animation();
            return;
        }
        let (folder, is_node) = self.drop_target_at(self.pointer_canvas);
        if self.external_drop_preview != Some((folder, is_node)) {
            self.external_drop_preview = Some((folder, is_node));
            self.refresh_ui();
        }
    }

    pub(crate) fn handle_drop_leave(&mut self) {
        if self.external_drop_preview.is_some() {
            self.external_drop_preview = None;
            self.refresh_ui();
        }
    }

    fn ring_folder_at(&self, point: Point) -> Option<NodeId> {
        let capture_boundary = self.metrics.capture_boundary();
        let mut best: Option<(f64, NodeId)> = None;
        for &folder in self.layout.ring_radii.keys() {
            if !self.tree.is_visible(folder) {
                continue;
            }
            let Some(radius) = self.layout.ring_radius(folder) else {
                continue;
            };
            let mut root = folder;
            while let Some(parent) = self.tree.parent(root) {
                root = parent;
            }
            let center = self.rendered_center(root);
            let radial_offset = (point.distance_to(center) - radius).abs();
            let Some(sector_start) = self.layout.ring_sector_start(folder) else {
                continue;
            };
            let sector_width = self
                .layout
                .ring_sector_width(folder)
                .unwrap_or(std::f64::consts::TAU);
            let direction = Point::new(point.x - center.x, point.y - center.y);
            if direction.length() <= f64::EPSILON {
                continue;
            }
            let relative = (direction.angle() - sector_start).rem_euclid(std::f64::consts::TAU);
            let sector_margin = capture_boundary / radius.max(1.0);
            if relative > sector_width + sector_margin
                && relative < std::f64::consts::TAU - sector_margin
            {
                continue;
            }
            if radial_offset < capture_boundary
                && best
                    .map(|(best_offset, _)| radial_offset < best_offset)
                    .unwrap_or(true)
            {
                best = Some((radial_offset, folder));
            }
        }
        best.map(|(_, folder)| folder)
    }

    fn update_box_selection(&mut self, pointer: Point) {
        let (rect, baseline) = {
            let Some(state) = self.box_select.as_mut() else {
                return;
            };
            state.current = pointer;
            (state.rect(), state.baseline.clone())
        };
        let hits = self.window.canvas().nodes_intersecting_canvas_rect(rect);
        let mut selected = baseline;
        selected.extend(hits);
        let visible = self.tree.visible_nodes();
        self.interaction
            .selection_mut()
            .set_selected(selected, &visible);
    }

    fn drop_target_at(&self, point: Point) -> (Option<NodeId>, bool) {
        match self.window.canvas().hit_test_canvas(point) {
            CanvasHit::Node(node) | CanvasHit::ExpandControl(node) => {
                if self.tree.node(node).is_some_and(|data| data.is_folder()) {
                    return (Some(node), true);
                }
            }
            CanvasHit::Empty => {}
        }
        if let Some(folder) = self.ring_folder_at(point) {
            (Some(folder), false)
        } else {
            (None, false)
        }
    }

    fn finish_internal_drop(&mut self, x: f64, y: f64) -> bool {
        let screen = Point::new(x, y);
        self.pointer_screen = screen;
        self.pointer_canvas = self.window.canvas().screen_to_canvas(screen);
        self.drag_source_active = false;
        self.drag_source_nodes.clear();
        let scene = self.drag_scene();
        let release = self.interaction.release(&scene, self.pointer_canvas);
        match release {
            PointerRelease::Dropped(outcome) => {
                for (&node, &position) in &outcome.positions {
                    self.rendered.insert(node, position);
                }
                self.commit_drop(outcome);
            }
            PointerRelease::Refused(refusal) => {
                self.show_operation_error(
                    "Drop",
                    &format!(
                        "Cannot move {} into that folder.",
                        self.tree
                            .node(refusal.moved)
                            .map(|node| node.name.as_str())
                            .unwrap_or("entry")
                    ),
                );
                self.recompute_and_refresh();
            }
            _ => self.recompute_and_refresh(),
        }
        true
    }

    pub(crate) fn handle_drop_uri_list(&mut self, text: &str, x: f64, y: f64) -> bool {
        if self.drag_source_active {
            return self.finish_internal_drop(x, y);
        }
        let paths = clipboard::paths_from_uri_list(text);
        self.drop_external_files(paths, x, y)
    }

    pub(crate) fn handle_drop_files(&mut self, paths: Vec<PathBuf>, x: f64, y: f64) -> bool {
        if self.drag_source_active {
            return self.finish_internal_drop(x, y);
        }
        let screen = Point::new(x, y);
        self.pointer_screen = screen;
        self.pointer_canvas = self.window.canvas().screen_to_canvas(screen);
        self.drop_external_files(paths, x, y)
    }

    fn drop_external_files(&mut self, paths: Vec<PathBuf>, _x: f64, _y: f64) -> bool {
        self.external_drop_preview = None;
        if paths.is_empty() || !self.accepting_commands || self.closing || self.closed {
            self.refresh_ui();
            return false;
        }
        if self.is_busy() {
            self.show_status_only("Another operation is in progress.");
            return false;
        }
        let (folder, _is_node) = self.drop_target_at(self.pointer_canvas);
        let destination_dir = match self.target_directory(folder) {
            Ok(path) => path,
            Err(message) => {
                self.show_operation_error("Drop", &message);
                return false;
            }
        };
        let order_before = self.container_order(folder);
        let desired_anchor = if folder.is_none() {
            Some(self.pointer_canvas)
        } else {
            None
        };
        let move_sources = if self.config.drag_in == DragAction::Move {
            Some(paths.clone())
        } else {
            None
        };
        self.submit_job(
            JobRequest::Import {
                sources: paths,
                destination_dir,
            },
            PendingOperation::Import {
                target_parent: folder,
                order_before,
                desired_anchor,
                move_sources,
            },
            "Importing files",
        );
        self.refresh_ui();
        true
    }
}

fn format_file_time(time: Option<std::time::SystemTime>) -> Option<String> {
    let duration = time?.duration_since(std::time::UNIX_EPOCH).ok()?;
    let date = glib::DateTime::from_unix_local(duration.as_secs() as i64).ok()?;
    date.format("%Y-%m-%d %H:%M:%S")
        .ok()
        .map(|value| value.to_string())
}

fn format_permissions(mode: u32) -> String {
    let mut text = String::with_capacity(9);
    for shift in [6u32, 3u32, 0u32] {
        let bits = (mode >> shift) & 0o7;
        text.push(if bits & 0o4 != 0 { 'r' } else { '-' });
        text.push(if bits & 0o2 != 0 { 'w' } else { '-' });
        text.push(if bits & 0o1 != 0 { 'x' } else { '-' });
    }
    text
}

fn minimal_roots(tree: &WorkspaceTree, nodes: &[NodeId]) -> Vec<NodeId> {
    let mut roots = Vec::new();
    for &node in nodes {
        if !tree.contains(node) {
            continue;
        }
        let has_selected_ancestor = nodes
            .iter()
            .any(|&candidate| candidate != node && tree.is_descendant_of(node, candidate));
        if !has_selected_ancestor && !roots.contains(&node) {
            roots.push(node);
        }
    }
    roots
}

fn conflict_lines(report: &CollisionReport) -> Vec<String> {
    report
        .conflicts
        .iter()
        .map(|conflict| {
            let action = match conflict.kind {
                CollisionKind::FileOverwrite => "replace file",
                CollisionKind::FolderMerge => "merge folder",
            };
            format!("{} ({action})", conflict.relative_path.display())
        })
        .collect()
}

fn type_conflict_body(report: &CollisionReport) -> String {
    let mut lines: Vec<String> = report
        .type_conflicts
        .iter()
        .map(|conflict| {
            let source = match conflict.source_kind {
                EntryKind::File => "file",
                EntryKind::Folder => "folder",
            };
            format!(
                "{}: source {source} conflicts with destination {}",
                conflict.relative_path.display(),
                conflict.target_kind.as_str()
            )
        })
        .collect();
    lines.push("No entries were replaced.".to_string());
    lines.join("\n")
}

fn add_context_action<F>(
    window: &adw::ApplicationWindow,
    weak: &Weak<RefCell<AppState>>,
    name: &str,
    callback: F,
) -> gio::SimpleAction
where
    F: Fn(&mut AppState) + 'static,
{
    let action = gio::SimpleAction::new(name, None);
    let weak = weak.clone();
    action.connect_activate(move |_, _| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let mut state = app.borrow_mut();
        if let Some(popover) = state.context_popover.take() {
            if popover.parent().is_some() {
                popover.popdown();
            }
        }
        callback(&mut state);
    });
    window.add_action(&action);
    action
}

type ContextActionCallback = Box<dyn Fn(&mut AppState)>;

fn install_context_actions(app: &Rc<RefCell<AppState>>) {
    let window = app.borrow().window.window().clone();
    let weak = Rc::downgrade(app);
    let mut actions: HashMap<String, gio::SimpleAction> = HashMap::new();
    let entries: Vec<(&str, ContextActionCallback)> = vec![
        (
            "ctx-open",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.trigger_open_node(node);
                }
            }),
        ),
        (
            "ctx-open-folder",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.trigger_open_folder(node);
                }
            }),
        ),
        (
            "ctx-properties",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.trigger_properties(node);
                }
            }),
        ),
        (
            "ctx-expand",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.toggle_folder(node);
                }
            }),
        ),
        (
            "ctx-new-folder-inside",
            Box::new(|state| {
                if let Some(folder) = state.context.folder_override {
                    state.trigger_new_folder_at(FocusTarget::Folder(folder), None);
                }
            }),
        ),
        (
            "ctx-new-file-inside",
            Box::new(|state| {
                if let Some(folder) = state.context.folder_override {
                    state.trigger_new_file_at(FocusTarget::Folder(folder), None);
                }
            }),
        ),
        (
            "ctx-paste-into",
            Box::new(|state| {
                if let Some(folder) = state.context.folder_override {
                    state.trigger_paste_at(FocusTarget::Folder(folder));
                }
            }),
        ),
        (
            "ctx-rename",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.trigger_rename_node(node);
                }
            }),
        ),
        ("ctx-copy", Box::new(|state| state.trigger_copy())),
        ("ctx-cut", Box::new(|state| state.trigger_cut())),
        ("ctx-delete", Box::new(|state| state.trigger_delete())),
        ("ctx-copy-out", Box::new(|state| state.trigger_copy_out())),
        (
            "ctx-move-root",
            Box::new(|state| state.trigger_move_to_root()),
        ),
        (
            "ctx-extract-here",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.trigger_extract_archive(node, ExtractMode::Here);
                }
            }),
        ),
        (
            "ctx-extract-folder",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.trigger_extract_archive(node, ExtractMode::ToFolder);
                }
            }),
        ),
        (
            "ctx-decompress-here",
            Box::new(|state| {
                if let Some(node) = state.context.node {
                    state.trigger_decompress(node);
                }
            }),
        ),
        (
            "ctx-new-folder-here",
            Box::new(|state| {
                let anchor = state.context.click_canvas;
                state.trigger_new_folder_at(FocusTarget::Root, anchor);
            }),
        ),
        (
            "ctx-new-file-here",
            Box::new(|state| {
                let anchor = state.context.click_canvas;
                state.trigger_new_file_at(FocusTarget::Root, anchor);
            }),
        ),
        (
            "ctx-paste-root",
            Box::new(|state| state.trigger_paste_at(FocusTarget::Root)),
        ),
        (
            "ctx-recenter",
            Box::new(|state| state.window.canvas().recenter()),
        ),
        (
            "open-workspace-folder",
            Box::new(|state| state.trigger_open_workspace_folder()),
        ),
    ];
    for (name, callback) in entries {
        let action = add_context_action(&window, &weak, name, move |state| callback(state));
        actions.insert(name.to_string(), action);
    }
    app.borrow_mut().context_actions = actions;
}

fn apply_metrics_changed(app: Rc<RefCell<AppState>>, canvas: Canvas) {
    let Ok(mut state) = app.try_borrow_mut() else {
        let app_for_idle = app.clone();
        let canvas_for_idle = canvas.clone();
        glib::idle_add_local_once(move || {
            apply_metrics_changed(app_for_idle, canvas_for_idle);
        });
        return;
    };
    let metrics = canvas.metrics().node;
    if state.metrics != metrics {
        state.metrics = metrics;
        state.recompute_and_refresh();
    }
}

fn apply_view_changed(app: &Rc<RefCell<AppState>>) {
    let Ok(state) = app.try_borrow() else {
        let app_for_idle = app.clone();
        glib::idle_add_local_once(move || apply_view_changed(&app_for_idle));
        return;
    };
    if let Some(inline) = &state.inline {
        let view = state.window.canvas().view();
        inline
            .handle
            .set_anchor(view.canvas_to_screen(inline.anchor_canvas), view.zoom);
    }
}

fn wire_application(app: &Rc<RefCell<AppState>>) {
    let (window, canvas) = {
        let state = app.borrow();
        (state.window.clone(), state.window.canvas().clone())
    };
    canvas.insert_action_group("win", Some(window.window()));
    canvas.set_workspace_root(Some(app.borrow().workspace_root.clone()));
    {
        let mut state = app.borrow_mut();
        state.recompute_layout();
        state.refresh_ui();
    }

    let weak = Rc::downgrade(app);
    window.set_new_folder_handler(move || {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let mut state = app.borrow_mut();
        let target = state.interaction.selection().command_target(&state.tree);
        state.trigger_new_folder_at(target, None);
    });
    let weak = Rc::downgrade(app);
    window.set_copy_out_handler(move || {
        if let Some(app) = weak.upgrade() {
            app.borrow_mut().trigger_copy_out();
        }
    });
    let weak = Rc::downgrade(app);
    window.set_save_handler(move || {
        if let Some(app) = weak.upgrade() {
            app.borrow_mut().trigger_save_flow(false);
        }
    });
    let weak = Rc::downgrade(app);
    window.set_config_change_hook(move |config| {
        if let Some(app) = weak.upgrade() {
            let mut state = app.borrow_mut();
            state.config = config.clone();
            if let Err(error) = state.sync_downloads_link() {
                state.show_operation_error("Downloads shortcut", &error);
            }
        }
    });

    let weak = Rc::downgrade(app);
    canvas.connect_metrics_changed(move |canvas| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let canvas = canvas.clone();
        if app.try_borrow_mut().is_ok() {
            apply_metrics_changed(app, canvas);
        } else {
            glib::idle_add_local_once(move || apply_metrics_changed(app, canvas));
        }
    });
    let weak = Rc::downgrade(app);
    canvas.connect_view_changed(move |_| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        if app.try_borrow().is_ok() {
            apply_view_changed(&app);
        } else {
            glib::idle_add_local_once(move || apply_view_changed(&app));
        }
    });

    install_context_actions(app);
    crate::ui::input::install_canvas_controllers(&canvas, app.clone());
    {
        let weak = Rc::downgrade(app);
        window.window().connect_close_request(move |_| {
            let Some(app) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            handle_close_request(&app)
        });
    }
    {
        let weak = Rc::downgrade(app);
        window
            .window()
            .connect_notify_local(Some("visible"), move |window, _| {
                if let Some(app) = weak.upgrade() {
                    let mut state = app.borrow_mut();
                    if let Some(watcher) = state.watcher.as_mut() {
                        if window.is_visible() {
                            watcher.set_hidden(false);
                            watcher.request_hidden_state_rescan();
                        } else {
                            watcher.set_hidden(true);
                        }
                    }
                }
            });
    }
    if let Some(application) = window.window().application() {
        application.set_accels_for_action("win.new-folder", &["<Control><Shift>n"]);
        application.set_accels_for_action("win.save", &["<Control>s"]);
    }
    start_pumps(app);
}

fn create_window(
    application: &adw::Application,
    resources: StartupResources,
) -> Rc<RefCell<AppState>> {
    let window = MainWindow::with_config(
        application,
        resources.config.clone(),
        resources.warnings.clone(),
    );
    let state = AppState {
        window,
        workspace_root: resources.workspace_root,
        config: resources.config,
        tree: WorkspaceTree::new(),
        metrics: NodeMetrics::from_footprint(1.0, 1.0),
        interaction: InteractionController::new(),
        hovered: None,
        pointer_screen: Point::ORIGIN,
        pointer_canvas: Point::ORIGIN,
        pan: PanTracker::new(),
        space_down: false,
        press: None,
        box_select: None,
        downloads_link: None,
        drag_source_active: false,
        drag_source_nodes: Vec::new(),
        external_drop_preview: None,
        context: ContextState::default(),
        context_popover: None,
        context_actions: HashMap::new(),
        cut_preview: BTreeSet::new(),
        clipboard: None,
        undo: UndoStack::new(),
        changed: ChangeTracker::new(),
        layout: LayoutResult::default(),
        rendered: HashMap::new(),
        structure_targets: HashMap::new(),
        pending_jobs: BTreeMap::new(),
        pending_nodes: BTreeSet::new(),
        next_operation_id: 1,
        coordinator: resources.coordinator,
        watcher: Some(resources.watcher),
        watcher_min_generation: None,
        watcher_rx: resources.watcher_rx,
        results_rx: resources.results_rx,
        trash: resources.trash,
        inline: None,
        tick_active: false,
        session_weak: Weak::new(),
        closing_prompt: false,
        close_after_save: false,
        allow_close: false,
        pending_close: false,
        closing: false,
        closed: false,
        accepting_commands: true,
        save_chooser_open: false,
        copy_out_chooser_open: false,
    };
    let app = Rc::new(RefCell::new(state));
    app.borrow_mut().session_weak = Rc::downgrade(&app);
    let startup_downloads_error = app.borrow_mut().sync_downloads_link().err();
    let metrics = app.borrow().window.canvas().metrics().node;
    {
        let mut state = app.borrow_mut();
        state.metrics = metrics;
    }
    wire_application(&app);
    {
        let mut state = app.borrow_mut();
        state.recompute_and_refresh();
    }
    {
        let window = app.borrow().window.clone();
        window.present();
        window.canvas().grab_focus();
        window.show_startup_warnings();
        if let Some(message) = startup_downloads_error {
            window.show_toast(&format!("Downloads shortcut: {message}"));
        }
    }
    app
}

fn handle_close_request(app: &Rc<RefCell<AppState>>) -> glib::Propagation {
    let inline = {
        let mut state = app.borrow_mut();
        if state.allow_close {
            return glib::Propagation::Proceed;
        }
        if state.closing_prompt || state.closing {
            return glib::Propagation::Stop;
        }
        state.accepting_commands = false;
        state.interaction.cancel();
        state.pan.end();
        state.press = None;
        state.box_select = None;
        state.inline.take()
    };
    if let Some(inline) = inline {
        inline.handle.cancel();
    }
    let mut state = app.borrow_mut();
    state.inline = None;
    state.coordinator.cancel_all();
    state.pending_jobs.clear();
    state.update_busy_status();
    let prompt = state.config.prompt_on_close
        && !state.tree.is_empty()
        && state.changed.is_tree_changed(&state.tree);
    if prompt {
        state.closing_prompt = true;
        let window = state.window.window().clone();
        let app_clone = app.clone();
        drop(state);
        overlay::show_close_prompt(&window, move |choice| {
            let mut state = app_clone.borrow_mut();
            state.closing_prompt = false;
            match choice {
                ClosePromptChoice::Save => {
                    drop(state);
                    app_clone.borrow_mut().trigger_save_flow(true);
                }
                ClosePromptChoice::Discard => {
                    state.allow_close = true;
                    state.pending_close = true;
                    drop(state);
                    finish_close(&app_clone);
                }
                ClosePromptChoice::Cancel => {
                    state.accepting_commands = true;
                    if let Some(watcher) = state.watcher.as_mut() {
                        watcher.request_full_rescan();
                    }
                    state.refresh_ui();
                }
            }
        });
    } else {
        state.allow_close = true;
        state.pending_close = true;
        let app_idle = app.clone();
        drop(state);
        glib::idle_add_local_once(move || finish_close(&app_idle));
    }
    glib::Propagation::Stop
}

fn finish_close(app: &Rc<RefCell<AppState>>) {
    let mut state = app.borrow_mut();
    if !state.allow_close || !state.pending_close || state.closing {
        return;
    }
    state.closing = true;
    if let Some(mut watcher) = state.watcher.take() {
        watcher.stop();
    }
    state.coordinator.cancel_all();
    let clipboard = state.window.canvas().display().clipboard();
    clipboard::clear_clipboard(&clipboard);
    state.coordinator.shutdown_now();
    if let Some(link) = state.downloads_link.take() {
        if let Err(error) = link.cleanup() {
            eprintln!("desktop-scratchpad: {error}");
        }
    }
    if let Err(error) = cleanup_workspace(&state.workspace_root) {
        eprintln!("desktop-scratchpad: {error}");
    }
    state.closed = true;
    let window = state.window.window().clone();
    drop(state);
    window.close();
}

fn start_pumps(app: &Rc<RefCell<AppState>>) {
    let weak = Rc::downgrade(app);
    glib::timeout_add_local(Duration::from_millis(FRAME_INTERVAL_MS), move || {
        let Some(app) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let mut processed = 0usize;
        let mut close_ready = false;
        while processed < 128 {
            let result = { app.borrow().results_rx.try_recv().ok() };
            if let Some(result) = result {
                let mut state = app.borrow_mut();
                state.handle_job_result(result);
                if state.allow_close && state.pending_close && !state.closing {
                    close_ready = true;
                }
                processed += 1;
                if close_ready {
                    break;
                }
                continue;
            }
            let message = { app.borrow().watcher_rx.try_recv().ok() };
            if let Some(message) = message {
                let mut state = app.borrow_mut();
                state.handle_watcher_message(message);
                processed += 1;
                continue;
            }
            break;
        }
        if close_ready {
            finish_close(&app);
        }
        if app.borrow().closed {
            glib::ControlFlow::Break
        } else {
            glib::ControlFlow::Continue
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tree::NodeKind;

    #[test]
    fn minimal_roots_drops_descendants_when_ancestor_selected() {
        let mut tree = WorkspaceTree::new();
        let folder = tree
            .insert_node(NodeKind::Folder, "folder", None, 0)
            .unwrap();
        let child = tree
            .insert_node(NodeKind::File, "child.txt", Some(folder), 1)
            .unwrap();
        let other = tree
            .insert_node(NodeKind::File, "other.txt", None, 1)
            .unwrap();
        assert_eq!(
            minimal_roots(&tree, &[folder, child, other]),
            vec![folder, other]
        );
    }

    #[test]
    fn conflict_helpers_describe_files_and_type_conflicts() {
        let report = CollisionReport {
            destination_dir: PathBuf::from("/dest"),
            entries: Vec::new(),
            conflicts: vec![crate::fs::transfer::Collision {
                source_path: PathBuf::from("/ws/a.txt"),
                relative_path: PathBuf::from("a.txt"),
                destination_path: PathBuf::from("/dest/a.txt"),
                kind: CollisionKind::FileOverwrite,
            }],
            type_conflicts: vec![crate::fs::transfer::TypeConflict {
                source_path: PathBuf::from("/ws/type"),
                relative_path: PathBuf::from("type"),
                destination_path: PathBuf::from("/dest/type"),
                source_kind: EntryKind::File,
                target_kind: crate::fs::transfer::TargetKind::Folder,
            }],
        };
        assert_eq!(conflict_lines(&report), vec!["a.txt (replace file)"]);
        let body = type_conflict_body(&report);
        assert!(body.contains("file conflicts with destination folder"));
        assert!(body.contains("No entries were replaced"));
    }
}
