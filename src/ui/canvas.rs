use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::f64::consts::{FRAC_PI_2, PI, TAU};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use gtk::gdk;
use gtk::glib;
use gtk::glib::prelude::*;
use gtk::graphene;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{cairo, gsk, pango};

use crate::core::geometry::{Point, Rect};
use crate::core::ids::NodeId;
use crate::core::layout::LayoutResult;
use crate::core::metrics::NodeMetrics;
use crate::core::tree::{NodeKind, WorkspaceTree};
use crate::ui::icons;

pub const MIN_ZOOM: f64 = 0.25;
pub const MAX_ZOOM: f64 = 4.0;
pub const DEFAULT_ZOOM: f64 = 1.0;
pub const ZOOM_STEP_FACTOR: f64 = 1.25;

fn clamp_zoom(zoom: f64) -> f64 {
    if !zoom.is_finite() {
        DEFAULT_ZOOM
    } else {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewTransform {
    pub origin: Point,
    pub zoom: f64,
}

impl Default for ViewTransform {
    fn default() -> Self {
        Self {
            origin: Point::ORIGIN,
            zoom: DEFAULT_ZOOM,
        }
    }
}

impl ViewTransform {
    pub fn new(origin: Point, zoom: f64) -> Self {
        Self {
            origin,
            zoom: clamp_zoom(zoom),
        }
    }

    pub fn screen_to_canvas(&self, screen: Point) -> Point {
        Point::new(
            (screen.x - self.origin.x) / self.zoom,
            (screen.y - self.origin.y) / self.zoom,
        )
    }

    pub fn canvas_to_screen(&self, canvas: Point) -> Point {
        Point::new(
            self.origin.x + canvas.x * self.zoom,
            self.origin.y + canvas.y * self.zoom,
        )
    }

    pub fn pan_by_screen(&mut self, delta: Point) {
        self.origin = self.origin.translated(delta);
    }

    pub fn zoom_around_screen(&mut self, screen: Point, new_zoom: f64) -> bool {
        let zoom = clamp_zoom(new_zoom);
        if (zoom - self.zoom).abs() <= f64::EPSILON {
            self.zoom = zoom;
            return false;
        }
        let anchor = self.screen_to_canvas(screen);
        self.zoom = zoom;
        self.origin = Point::new(screen.x - anchor.x * zoom, screen.y - anchor.y * zoom);
        true
    }

    pub fn zoom_around_viewport_center(
        &mut self,
        viewport_width: f64,
        viewport_height: f64,
        new_zoom: f64,
    ) -> bool {
        self.zoom_around_screen(
            Point::new(viewport_width / 2.0, viewport_height / 2.0),
            new_zoom,
        )
    }

    pub fn reset_zoom_around_viewport_center(
        &mut self,
        viewport_width: f64,
        viewport_height: f64,
    ) -> bool {
        self.zoom_around_viewport_center(viewport_width, viewport_height, DEFAULT_ZOOM)
    }

    pub fn recenter(&mut self, viewport_width: f64, viewport_height: f64, bounds: Option<Rect>) {
        let anchor = bounds.map(|rect| rect.center()).unwrap_or(Point::ORIGIN);
        self.origin = Point::new(
            viewport_width / 2.0 - anchor.x * self.zoom,
            viewport_height / 2.0 - anchor.y * self.zoom,
        );
    }

    pub fn percent(&self) -> u32 {
        (self.zoom * 100.0).round() as u32
    }

    pub fn at_min_zoom(&self) -> bool {
        self.zoom <= MIN_ZOOM + 1e-9
    }

    pub fn at_max_zoom(&self) -> bool {
        self.zoom >= MAX_ZOOM - 1e-9
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasMetrics {
    pub node: NodeMetrics,
    pub icon_size: f64,
    pub label_width: f64,
    pub label_height: f64,
    pub padding: f64,
}

impl CanvasMetrics {
    pub fn from_parts(icon_size: f64, label_width: f64, label_height: f64, padding: f64) -> Self {
        let icon_size = icon_size.max(0.0);
        let label_width = label_width.max(0.0);
        let label_height = label_height.max(0.0);
        let padding = padding.max(0.0);
        Self {
            node: NodeMetrics::from_theme(icon_size, label_width, label_height, padding),
            icon_size,
            label_width,
            label_height,
            padding,
        }
    }

    pub fn fallback() -> Self {
        Self::from_parts(48.0, 140.0, 20.0, 8.0)
    }

    pub fn footprint_rect(&self, center: Point) -> Rect {
        self.node.footprint_rect(center)
    }

    pub fn label_text_rect(&self, center: Point, text_width: f64, text_height: f64) -> Rect {
        let label_rect = self.label_rect(center);
        let width = text_width.min(label_rect.width()).max(1.0);
        let height = text_height.min(label_rect.height()).max(1.0);
        let top = label_rect.min.y + ((label_rect.height() - height) / 2.0).max(0.0);
        Rect::from_center_size(
            Point::new(label_rect.center().x, top + height / 2.0),
            width,
            height,
        )
    }

    pub fn icon_rect(&self, center: Point) -> Rect {
        let top = center.y - self.node.footprint_height / 2.0 + self.padding;
        Rect::from_center_size(
            Point::new(center.x, top + self.icon_size / 2.0),
            self.icon_size,
            self.icon_size,
        )
    }

    pub fn label_rect(&self, center: Point) -> Rect {
        let top = center.y - self.node.footprint_height / 2.0 + self.icon_size + 2.0 * self.padding;
        Rect::from_center_size(
            Point::new(center.x, top + self.label_height / 2.0),
            self.label_width,
            self.label_height,
        )
    }

    pub fn expand_control_rect(&self, center: Point) -> Rect {
        expand_control_bounds(&self.node, center)
    }
}

pub fn expand_control_bounds(metrics: &NodeMetrics, center: Point) -> Rect {
    let smallest = metrics.footprint_width.min(metrics.footprint_height);
    let diameter = (smallest * 0.34).max(0.0);
    let control_center = Point::new(
        center.x + metrics.footprint_width / 2.0 - diameter * 0.5,
        center.y - metrics.footprint_height / 2.0 + diameter * 0.5,
    );
    Rect::from_center_size(control_center, diameter, diameter)
}

#[derive(Clone, Debug, PartialEq)]
pub struct CanvasNode {
    pub id: NodeId,
    pub parent: Option<NodeId>,
    pub kind: NodeKind,
    pub name: String,
    pub relative_path: String,
    pub center: Point,
    pub expanded: bool,
    pub has_children: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CanvasRing {
    pub folder: NodeId,
    pub root: NodeId,
    pub center: Point,
    pub radius: f64,
    pub reference_angle: f64,
    pub sector_width: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RingInsertion {
    pub folder: NodeId,
    pub insertion_index: usize,
    pub total_count: usize,
    pub block_len: usize,
    pub reference_angle: f64,
    pub sector_width: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CanvasDragPreview {
    pub dragged: BTreeSet<NodeId>,
    pub positions: BTreeMap<NodeId, Point>,
    pub captured_folder: Option<NodeId>,
    pub target_folder: Option<NodeId>,
    pub target_is_folder_node: bool,
    pub insertion: Option<RingInsertion>,
    pub refused_folder: Option<NodeId>,
    pub free_pointer: Option<Point>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CanvasScene {
    pub nodes: Vec<CanvasNode>,
    pub rings: Vec<CanvasRing>,
    pub selected: BTreeSet<NodeId>,
    pub focus: Option<NodeId>,
    pub hovered: Option<NodeId>,
    pub cut: BTreeSet<NodeId>,
    pub pending: BTreeSet<NodeId>,
    pub drag: Option<CanvasDragPreview>,
    pub selection_box: Option<Rect>,
}

impl CanvasScene {
    pub fn from_layout(tree: &WorkspaceTree, layout: &LayoutResult) -> Self {
        Self::from_layout_with_positions(tree, layout, &HashMap::new())
    }

    pub fn from_layout_with_positions(
        tree: &WorkspaceTree,
        layout: &LayoutResult,
        positions: &HashMap<NodeId, Point>,
    ) -> Self {
        let center_of = |id: NodeId| positions.get(&id).copied().or_else(|| layout.position(id));
        let mut nodes = Vec::new();
        let mut rings = Vec::new();
        for id in tree.visible_nodes() {
            let Some(node) = tree.node(id) else {
                continue;
            };
            let Some(center) = center_of(id) else {
                continue;
            };
            nodes.push(CanvasNode {
                id,
                parent: node.parent,
                kind: node.kind,
                name: node.name.clone(),
                relative_path: node.relative_path.clone(),
                center,
                expanded: node.kind == NodeKind::Folder && node.expanded,
                has_children: node.kind == NodeKind::Folder && !node.children.is_empty(),
            });
            if let Some(radius) = layout.ring_radius(id) {
                let root = top_level_ancestor(tree, id);
                let ring_center = layout.ring_center(id).unwrap_or(center);
                let reference_angle = layout.ring_sector_start(id).unwrap_or(0.0);
                let sector_width = layout.ring_sector_width(id).unwrap_or(TAU);
                rings.push(CanvasRing {
                    folder: id,
                    root,
                    center: ring_center,
                    radius,
                    reference_angle,
                    sector_width,
                });
            }
        }
        Self {
            nodes,
            rings,
            ..Self::default()
        }
    }

    pub fn node(&self, id: NodeId) -> Option<&CanvasNode> {
        self.nodes.iter().find(|node| node.id == id)
    }

    pub fn effective_center(&self, id: NodeId) -> Option<Point> {
        if let Some(preview) = &self.drag {
            if let Some(position) = preview.positions.get(&id) {
                return Some(*position);
            }
        }
        self.node(id).map(|node| node.center)
    }

    pub fn dragged_set(&self) -> BTreeSet<NodeId> {
        self.drag
            .as_ref()
            .map(|drag| drag.dragged.clone())
            .unwrap_or_default()
    }

    pub fn paint_order(&self) -> Vec<NodeId> {
        paint_order(&self.nodes, &self.selected, &self.dragged_set())
    }

    pub fn bounds(&self, metrics: &NodeMetrics) -> Option<Rect> {
        Rect::union_all(self.nodes.iter().filter_map(|node| {
            let center = self.effective_center(node.id)?;
            Some(metrics.footprint_rect(center))
        }))
    }

    pub fn hit_test(&self, metrics: &NodeMetrics, point: Point) -> CanvasHit {
        hit_test_scene(self, metrics, point)
    }
}

pub fn paint_order(
    nodes: &[CanvasNode],
    selected: &BTreeSet<NodeId>,
    dragged: &BTreeSet<NodeId>,
) -> Vec<NodeId> {
    let mut resting = Vec::new();
    let mut selected_layer = Vec::new();
    let mut dragged_layer = Vec::new();
    for node in nodes {
        if dragged.contains(&node.id) {
            dragged_layer.push(node.id);
        } else if selected.contains(&node.id) {
            selected_layer.push(node.id);
        } else {
            resting.push(node.id);
        }
    }
    resting.extend(selected_layer);
    resting.extend(dragged_layer);
    resting
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasHit {
    Node(NodeId),
    ExpandControl(NodeId),
    Empty,
}

pub fn hit_test_scene(scene: &CanvasScene, metrics: &NodeMetrics, point: Point) -> CanvasHit {
    let order = scene.paint_order();
    for id in order.into_iter().rev() {
        let Some(node) = scene.node(id) else {
            continue;
        };
        let center = scene.effective_center(id).unwrap_or(node.center);
        if node.kind == NodeKind::Folder
            && node.has_children
            && expand_control_bounds(metrics, center).contains(point)
        {
            return CanvasHit::ExpandControl(id);
        }
        if metrics.footprint_rect(center).contains(point) {
            return CanvasHit::Node(id);
        }
    }
    CanvasHit::Empty
}

fn hit_test_scene_with_label_sizes(
    scene: &CanvasScene,
    metrics: &CanvasMetrics,
    point: Point,
    label_size: impl Fn(&CanvasNode, f64) -> (f64, f64),
) -> CanvasHit {
    let order = scene.paint_order();
    for id in order.into_iter().rev() {
        let Some(node) = scene.node(id) else {
            continue;
        };
        let center = scene.effective_center(id).unwrap_or(node.center);
        if node.kind == NodeKind::Folder
            && node.has_children
            && expand_control_bounds(&metrics.node, center).contains(point)
        {
            return CanvasHit::ExpandControl(id);
        }
        let (label_width, label_height) = label_size(node, metrics.label_width);
        let mut bounds = metrics.icon_rect(center).union(metrics.label_text_rect(
            center,
            label_width,
            label_height,
        ));
        if node.kind == NodeKind::Folder && node.has_children {
            bounds = bounds.union(metrics.expand_control_rect(center));
        }
        if bounds.contains(point) {
            return CanvasHit::Node(id);
        }
    }
    CanvasHit::Empty
}

pub fn footprint_edge(center: Point, metrics: &NodeMetrics, toward: Point) -> Point {
    let direction = Point::new(toward.x - center.x, toward.y - center.y);
    if direction.length() <= f64::EPSILON {
        return center;
    }
    let half_width = metrics.footprint_width / 2.0;
    let half_height = metrics.footprint_height / 2.0;
    let dx = direction.x.abs();
    let dy = direction.y.abs();
    let mut scale = f64::INFINITY;
    if dx > f64::EPSILON {
        scale = scale.min(half_width / dx);
    }
    if dy > f64::EPSILON {
        scale = scale.min(half_height / dy);
    }
    if !scale.is_finite() {
        return center;
    }
    Point::new(
        center.x + direction.x * scale,
        center.y + direction.y * scale,
    )
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConnectorCurve {
    pub start: Point,
    pub control1: Point,
    pub control2: Point,
    pub end: Point,
}

pub fn connector_curve(
    parent_center: Point,
    child_center: Point,
    metrics: &NodeMetrics,
) -> ConnectorCurve {
    let start = footprint_edge(parent_center, metrics, child_center);
    let end = footprint_edge(child_center, metrics, parent_center);
    let distance = start.distance_to(end);
    let direction = Point::new(
        child_center.x - parent_center.x,
        child_center.y - parent_center.y,
    )
    .normalized()
    .unwrap_or(Point::ORIGIN);
    let normal = Point::new(-direction.y, direction.x);
    let handle = distance * 0.35;
    let bow = distance * 0.08;
    ConnectorCurve {
        start,
        control1: Point::new(
            start.x + direction.x * handle + normal.x * bow,
            start.y + direction.y * handle + normal.y * bow,
        ),
        control2: Point::new(
            end.x - direction.x * handle + normal.x * bow,
            end.y - direction.y * handle + normal.y * bow,
        ),
        end,
    }
}

fn top_level_ancestor(tree: &WorkspaceTree, node: NodeId) -> NodeId {
    let mut current = node;
    while let Some(parent) = tree.parent(current) {
        current = parent;
    }
    current
}

pub fn insertion_marker_angle(insertion: &RingInsertion) -> f64 {
    let total = insertion.total_count.max(1) as f64;
    insertion.reference_angle + insertion.sector_width * insertion.insertion_index as f64 / total
}

pub fn insertion_slot_span(insertion: &RingInsertion) -> (f64, f64) {
    let total = insertion.total_count.max(1) as f64;
    let block = insertion.block_len.max(1) as f64;
    let start_index = insertion.insertion_index as f64;
    let start = insertion.reference_angle + insertion.sector_width * start_index / total;
    let end = insertion.reference_angle + insertion.sector_width * (start_index + block) / total;
    (start, end)
}

pub(crate) struct CanvasState {
    scene: CanvasScene,
    view: ViewTransform,
    metrics: CanvasMetrics,
    width: i32,
    height: i32,
    workspace_root: Option<PathBuf>,
    initialized_view: bool,
}

impl Default for CanvasState {
    fn default() -> Self {
        Self {
            scene: CanvasScene::default(),
            view: ViewTransform::default(),
            metrics: CanvasMetrics::fallback(),
            width: 0,
            height: 0,
            workspace_root: None,
            initialized_view: false,
        }
    }
}

mod imp {
    use super::*;

    #[derive(Clone)]
    pub(crate) struct ThumbnailCacheEntry {
        pub(crate) length: u64,
        pub(crate) modified_nanos: u128,
        pub(crate) size: i32,
        pub(crate) scale: i32,
        pub(crate) texture: Option<gdk::Texture>,
    }

    #[derive(Default)]
    pub struct Canvas {
        pub(crate) state: RefCell<CanvasState>,
        pub icon_cache: RefCell<HashMap<String, gtk::IconPaintable>>,
        pub(crate) thumbnail_cache: RefCell<HashMap<String, ThumbnailCacheEntry>>,
        pub settings_connected: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Canvas {
        const NAME: &'static str = "DesktopScratchpadCanvas";
        type Type = super::Canvas;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.set_css_name("canvas");
        }
    }

    impl ObjectImpl for Canvas {
        fn constructed(&self) {
            self.parent_constructed();
            let canvas = self.obj();
            canvas.set_focusable(true);
            canvas.set_hexpand(true);
            canvas.set_vexpand(true);
            canvas.set_has_tooltip(true);
            canvas.set_cursor_from_name(Some("default"));
            canvas.connect_realize(|canvas| {
                canvas.imp().connect_theme_sources(canvas);
                canvas.refresh_theme_metrics();
            });
        }

        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
            SIGNALS
                .get_or_init(|| {
                    vec![
                        glib::subclass::Signal::builder("view-changed").build(),
                        glib::subclass::Signal::builder("zoom-changed")
                            .param_types([f64::static_type()])
                            .build(),
                        glib::subclass::Signal::builder("metrics-changed").build(),
                    ]
                })
                .as_slice()
        }
    }

    impl WidgetImpl for Canvas {
        fn measure(&self, _orientation: gtk::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (0, 0, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let canvas = self.obj();
            let view_changed = {
                let mut state = self.state.borrow_mut();
                state.width = width;
                state.height = height;
                if !state.initialized_view && width > 0 && height > 0 {
                    state.view.origin = Point::new(width as f64 / 2.0, height as f64 / 2.0);
                    state.initialized_view = true;
                    true
                } else {
                    false
                }
            };
            if view_changed {
                canvas.emit_view_changed();
            }
            canvas.queue_draw();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            draw_canvas(&self.obj(), snapshot);
        }

        fn query_tooltip(
            &self,
            x: i32,
            y: i32,
            _keyboard_tooltip: bool,
            tooltip: &gtk::Tooltip,
        ) -> bool {
            query_canvas_tooltip(&self.obj(), x, y, tooltip)
        }
    }

    impl Canvas {
        fn connect_theme_sources(&self, canvas: &super::Canvas) {
            if self.settings_connected.replace(true) {
                return;
            }
            let settings = canvas.settings();
            let for_font = canvas.clone();
            settings.connect_gtk_font_name_notify(move |_| {
                let _ = for_font.refresh_theme_metrics();
            });
            let for_dpi = canvas.clone();
            settings.connect_gtk_xft_dpi_notify(move |_| {
                let _ = for_dpi.refresh_theme_metrics();
            });
            let icon_theme = gtk::IconTheme::for_display(&canvas.display());
            let for_icons = canvas.clone();
            icon_theme.connect_changed(move |_| {
                for_icons.imp().icon_cache.borrow_mut().clear();
                for_icons.queue_draw();
            });
        }
    }
}

glib::wrapper! {
    pub struct Canvas(ObjectSubclass<imp::Canvas>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

impl Canvas {
    pub fn new() -> Self {
        glib::Object::new::<Self>()
    }

    pub fn connect_view_changed<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("view-changed", false, move |values| {
            if let Some(canvas) = values.first().and_then(|value| value.get::<Canvas>().ok()) {
                f(&canvas);
            }
            None
        })
    }

    pub fn connect_zoom_changed<F: Fn(&Self, f64) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("zoom-changed", false, move |values| {
            let canvas = values.first().and_then(|value| value.get::<Canvas>().ok());
            let zoom = values.get(1).and_then(|value| value.get::<f64>().ok());
            if let (Some(canvas), Some(zoom)) = (canvas, zoom) {
                f(&canvas, zoom);
            }
            None
        })
    }

    pub fn connect_metrics_changed<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("metrics-changed", false, move |values| {
            if let Some(canvas) = values.first().and_then(|value| value.get::<Canvas>().ok()) {
                f(&canvas);
            }
            None
        })
    }

    fn emit_view_changed(&self) {
        self.emit_by_name::<()>("view-changed", &[]);
    }

    fn emit_zoom_changed(&self, zoom: f64) {
        self.emit_by_name::<()>("zoom-changed", &[&zoom]);
    }

    fn emit_metrics_changed(&self) {
        self.emit_by_name::<()>("metrics-changed", &[]);
    }

    pub fn scene(&self) -> CanvasScene {
        self.imp().state.borrow().scene.clone()
    }

    pub fn set_scene(&self, scene: CanvasScene) {
        self.imp().state.borrow_mut().scene = scene;
        self.queue_draw();
    }

    pub fn update_scene(&self, update: impl FnOnce(&mut CanvasScene)) {
        {
            let mut state = self.imp().state.borrow_mut();
            update(&mut state.scene);
        }
        self.queue_draw();
    }

    #[doc(hidden)]
    pub fn snapshot_for_test(&self, snapshot: &gtk::Snapshot) {
        draw_canvas(self, snapshot);
    }

    pub fn set_hovered(&self, node: Option<NodeId>) {
        let changed = {
            let mut state = self.imp().state.borrow_mut();
            if state.scene.hovered == node {
                false
            } else {
                state.scene.hovered = node;
                true
            }
        };
        if changed {
            self.queue_draw();
        }
    }

    pub fn set_selection(&self, selected: BTreeSet<NodeId>, focus: Option<NodeId>) {
        {
            let mut state = self.imp().state.borrow_mut();
            state.scene.selected = selected;
            state.scene.focus = focus;
        }
        self.queue_draw();
    }

    pub fn set_drag_preview(&self, drag: Option<CanvasDragPreview>) {
        self.imp().state.borrow_mut().scene.drag = drag;
        self.queue_draw();
    }

    pub fn set_workspace_root(&self, root: Option<PathBuf>) {
        self.imp().state.borrow_mut().workspace_root = root;
    }

    pub fn workspace_root(&self) -> Option<PathBuf> {
        self.imp().state.borrow().workspace_root.clone()
    }

    pub fn metrics(&self) -> CanvasMetrics {
        self.imp().state.borrow().metrics
    }

    pub fn node_metrics(&self) -> NodeMetrics {
        self.imp().state.borrow().metrics.node
    }

    pub fn view(&self) -> ViewTransform {
        self.imp().state.borrow().view
    }

    pub fn zoom(&self) -> f64 {
        self.imp().state.borrow().view.zoom
    }

    pub fn zoom_percent(&self) -> u32 {
        self.imp().state.borrow().view.percent()
    }

    pub fn viewport_size(&self) -> (f64, f64) {
        let state = self.imp().state.borrow();
        (state.width as f64, state.height as f64)
    }

    pub fn set_view(&self, view: ViewTransform) {
        let (view_changed, zoom_changed, zoom) = {
            let mut state = self.imp().state.borrow_mut();
            let old = state.view;
            state.view = view;
            let zoom_changed = (old.zoom - view.zoom).abs() > f64::EPSILON;
            let view_changed = zoom_changed
                || (old.origin.x - view.origin.x).abs() > f64::EPSILON
                || (old.origin.y - view.origin.y).abs() > f64::EPSILON;
            (view_changed, zoom_changed, view.zoom)
        };
        if view_changed {
            self.queue_draw();
            self.emit_view_changed();
        }
        if zoom_changed {
            self.emit_zoom_changed(zoom);
        }
    }

    fn update_view(&self, update: impl FnOnce(&mut ViewTransform)) {
        let (view_changed, zoom_changed, zoom) = {
            let mut state = self.imp().state.borrow_mut();
            let old = state.view;
            update(&mut state.view);
            let zoom_changed = (old.zoom - state.view.zoom).abs() > f64::EPSILON;
            let view_changed = zoom_changed
                || (old.origin.x - state.view.origin.x).abs() > f64::EPSILON
                || (old.origin.y - state.view.origin.y).abs() > f64::EPSILON;
            (view_changed, zoom_changed, state.view.zoom)
        };
        if view_changed {
            self.queue_draw();
            self.emit_view_changed();
        }
        if zoom_changed {
            self.emit_zoom_changed(zoom);
        }
    }

    pub fn pan_by_screen(&self, delta: Point) {
        self.update_view(|view| view.pan_by_screen(delta));
    }

    pub fn zoom_around_screen(&self, screen: Point, new_zoom: f64) {
        self.update_view(|view| {
            view.zoom_around_screen(screen, new_zoom);
        });
    }

    pub fn zoom_by_factor_around_screen(&self, screen: Point, factor: f64) {
        self.update_view(|view| {
            let next = view.zoom * factor;
            view.zoom_around_screen(screen, next);
        });
    }

    pub fn zoom_in(&self) {
        let (width, height) = self.viewport_size();
        let center = Point::new(width / 2.0, height / 2.0);
        self.zoom_by_factor_around_screen(center, ZOOM_STEP_FACTOR);
    }

    pub fn zoom_out(&self) {
        let (width, height) = self.viewport_size();
        let center = Point::new(width / 2.0, height / 2.0);
        self.zoom_by_factor_around_screen(center, 1.0 / ZOOM_STEP_FACTOR);
    }

    pub fn reset_zoom(&self) {
        let (width, height) = self.viewport_size();
        self.update_view(|view| {
            view.reset_zoom_around_viewport_center(width, height);
        });
    }

    pub fn recenter(&self) {
        let bounds = {
            let state = self.imp().state.borrow();
            state.scene.bounds(&state.metrics.node)
        };
        let (width, height) = self.viewport_size();
        self.update_view(|view| view.recenter(width, height, bounds));
    }

    pub fn screen_to_canvas(&self, screen: Point) -> Point {
        self.imp().state.borrow().view.screen_to_canvas(screen)
    }

    pub fn canvas_to_screen(&self, canvas: Point) -> Point {
        self.imp().state.borrow().view.canvas_to_screen(canvas)
    }

    pub fn hit_test_screen(&self, screen: Point) -> CanvasHit {
        let state = self.imp().state.borrow();
        let canvas_point = state.view.screen_to_canvas(screen);
        hit_test_scene_with_label_sizes(
            &state.scene,
            &state.metrics,
            canvas_point,
            |node, max_width| self.measured_label_size(&node.name, max_width),
        )
    }

    pub fn hit_test_canvas(&self, point: Point) -> CanvasHit {
        let state = self.imp().state.borrow();
        hit_test_scene_with_label_sizes(&state.scene, &state.metrics, point, |node, max_width| {
            self.measured_label_size(&node.name, max_width)
        })
    }

    pub fn nodes_intersecting_canvas_rect(&self, rect: Rect) -> Vec<NodeId> {
        let state = self.imp().state.borrow();
        state
            .scene
            .nodes
            .iter()
            .filter_map(|node| {
                let center = state.scene.effective_center(node.id)?;
                let bounds = content_rect_for(self, &state.metrics, center, node);
                bounds.intersects(rect).then_some(node.id)
            })
            .collect()
    }

    fn measured_label_size(&self, text: &str, max_width: f64) -> (f64, f64) {
        let layout = self.create_pango_layout(Some(text));
        layout.set_single_paragraph_mode(true);
        let (width, height) = layout.pixel_size();
        (
            (width as f64).min(max_width).max(1.0),
            (height as f64).max(1.0),
        )
    }

    pub fn refresh_theme_metrics(&self) -> bool {
        let heading = self.create_pango_layout(Some("Ag"));
        let (_, label_height) = heading.pixel_size();
        let sample = self.create_pango_layout(Some("MMMMMMMMMM"));
        let (label_width, _) = sample.pixel_size();
        let height = (label_height.max(12)) as f64;
        let width = (label_width.max(72)) as f64;
        let icon_size = (height * 1.9).max(24.0);
        let padding = (height * 0.25).max(3.0);
        let metrics = CanvasMetrics::from_parts(icon_size, width, height, padding);
        let changed = {
            let mut state = self.imp().state.borrow_mut();
            if state.metrics != metrics {
                state.metrics = metrics;
                true
            } else {
                false
            }
        };
        if changed {
            self.queue_draw();
            self.emit_metrics_changed();
        }
        changed
    }

    fn cached_node_icon(
        &self,
        theme: &gtk::IconTheme,
        kind: NodeKind,
        relative_path: &str,
        size: i32,
        scale: i32,
    ) -> gtk::IconPaintable {
        let kind_key = match kind {
            NodeKind::Folder => "folder",
            NodeKind::File => "file",
        };
        let key = format!("node|{kind_key}|{relative_path}|{size}|{scale}");
        if let Some(icon) = self.imp().icon_cache.borrow().get(&key) {
            return icon.clone();
        }
        let icon = icons::lookup_node_icon(theme, kind, relative_path, size, scale);
        self.imp().icon_cache.borrow_mut().insert(key, icon.clone());
        icon
    }

    fn cached_thumbnail(
        &self,
        workspace_root: Option<&Path>,
        relative_path: &str,
        size: i32,
        scale: i32,
    ) -> Option<gdk::Texture> {
        let root = workspace_root?;
        let path = root.join(relative_path);
        let metadata = std::fs::metadata(&path).ok()?;
        let modified_nanos = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let key = path.to_string_lossy().into_owned();
        if let Some(entry) = self.imp().thumbnail_cache.borrow().get(&key) {
            if entry.length == metadata.len()
                && entry.modified_nanos == modified_nanos
                && entry.size == size
                && entry.scale == scale
            {
                return entry.texture.clone();
            }
        }
        let pixel_size = size.saturating_mul(scale).max(1);
        let texture =
            gdk::gdk_pixbuf::Pixbuf::from_file_at_scale(&path, pixel_size, pixel_size, true)
                .ok()
                .map(|pixbuf| gdk::Texture::for_pixbuf(&pixbuf));
        self.imp().thumbnail_cache.borrow_mut().insert(
            key,
            imp::ThumbnailCacheEntry {
                length: metadata.len(),
                modified_nanos,
                size,
                scale,
                texture: texture.clone(),
            },
        );
        texture
    }

    fn cached_symbolic_icon(
        &self,
        theme: &gtk::IconTheme,
        icon_name: &str,
        size: i32,
        scale: i32,
    ) -> gtk::IconPaintable {
        let key = format!("sym|{icon_name}|{size}|{scale}");
        if let Some(icon) = self.imp().icon_cache.borrow().get(&key) {
            return icon.clone();
        }
        let icon = icons::lookup_symbolic_icon(theme, icon_name, &[], size, scale);
        self.imp().icon_cache.borrow_mut().insert(key, icon.clone());
        icon
    }
}

#[derive(Clone)]
struct ThemeColors {
    background: gdk::RGBA,
    foreground: gdk::RGBA,
    muted_foreground: gdk::RGBA,
    border: gdk::RGBA,
    accent: gdk::RGBA,
    accent_bg: gdk::RGBA,
    warning: gdk::RGBA,
    error: gdk::RGBA,
}

#[allow(deprecated)]
fn lookup_theme_color(
    style: &gtk::StyleContext,
    names: &[&str],
    fallback: &gdk::RGBA,
) -> gdk::RGBA {
    for name in names {
        if let Some(color) = style.lookup_color(name) {
            return color;
        }
    }
    *fallback
}

impl ThemeColors {
    #[allow(deprecated)]
    fn from_style(style: &gtk::StyleContext) -> Self {
        let base = style.color();
        let background = lookup_theme_color(
            style,
            &["view_bg_color", "theme_base_color", "window_bg_color"],
            &base,
        );
        let foreground = lookup_theme_color(
            style,
            &["view_fg_color", "theme_text_color", "window_fg_color"],
            &base,
        );
        let border =
            lookup_theme_color(style, &["borders", "theme_unfocused_borders"], &foreground);
        let accent = lookup_theme_color(
            style,
            &["accent_color", "theme_selected_bg_color"],
            &foreground,
        );
        let accent_bg = lookup_theme_color(
            style,
            &["accent_bg_color", "theme_selected_bg_color"],
            &accent,
        );
        let warning =
            lookup_theme_color(style, &["warning_color", "warning_bg_color"], &foreground);
        let error = lookup_theme_color(style, &["error_color", "destructive_color"], &foreground);
        let muted_foreground = foreground.with_alpha(0.65);
        Self {
            background,
            foreground,
            muted_foreground,
            border,
            accent,
            accent_bg,
            warning,
            error,
        }
    }
}

fn set_source(cr: &cairo::Context, color: &gdk::RGBA) {
    cr.set_source_rgba(
        color.red() as f64,
        color.green() as f64,
        color.blue() as f64,
        color.alpha() as f64,
    );
}

fn rounded_rect_path(cr: &cairo::Context, rect: Rect, radius: f64) {
    let radius = radius
        .min(rect.width() / 2.0)
        .min(rect.height() / 2.0)
        .max(0.0);
    let x = rect.min.x;
    let y = rect.min.y;
    let width = rect.width();
    let height = rect.height();
    cr.new_sub_path();
    cr.arc(x + width - radius, y + radius, radius, -FRAC_PI_2, 0.0);
    cr.arc(
        x + width - radius,
        y + height - radius,
        radius,
        0.0,
        FRAC_PI_2,
    );
    cr.arc(x + radius, y + height - radius, radius, FRAC_PI_2, PI);
    cr.arc(x + radius, y + radius, radius, PI, PI + FRAC_PI_2);
    cr.close_path();
}

fn branch_highlighted(scene: &CanvasScene, node_id: NodeId) -> bool {
    let dragged = scene.drag.as_ref().map(|drag| &drag.dragged);
    let mut current = Some(node_id);
    while let Some(id) = current {
        if scene.selected.contains(&id) || dragged.is_some_and(|set| set.contains(&id)) {
            return true;
        }
        current = scene.node(id).and_then(|node| node.parent);
    }
    false
}

#[allow(deprecated)]
fn draw_canvas(canvas: &Canvas, snapshot: &gtk::Snapshot) {
    let width = canvas.width() as f64;
    let height = canvas.height() as f64;
    let style = canvas.style_context();
    let colors = ThemeColors::from_style(&style);
    snapshot.append_color(
        &colors.background,
        &graphene::Rect::new(0.0, 0.0, width as f32, height as f32),
    );

    let state = canvas.imp().state.borrow();
    let view = state.view;
    let scene = &state.scene;
    let metrics = state.metrics;
    let workspace_root = state.workspace_root.clone();
    let scale = canvas.scale_factor();
    let icon_theme = gtk::IconTheme::for_display(&canvas.display());

    let screen_bounds = graphene::Rect::new(0.0, 0.0, width as f32, height as f32);
    {
        let cr = snapshot.append_cairo(&screen_bounds);
        cr.translate(view.origin.x, view.origin.y);
        cr.scale(view.zoom, view.zoom);
        draw_guides_and_connectors(&cr, scene, &metrics, &colors);
    }

    let order = scene.paint_order();
    let dragged = scene.dragged_set();
    let free_drag = scene
        .drag
        .as_ref()
        .is_some_and(|drag| drag.captured_folder.is_none());
    snapshot.save();
    snapshot.translate(&graphene::Point::new(
        view.origin.x as f32,
        view.origin.y as f32,
    ));
    snapshot.scale(view.zoom as f32, view.zoom as f32);
    for &id in &order {
        let Some(node) = scene.node(id) else {
            continue;
        };
        let center = scene.effective_center(id).unwrap_or(node.center);
        draw_node(
            canvas,
            snapshot,
            node,
            center,
            &metrics,
            scene,
            &colors,
            &icon_theme,
            workspace_root.as_deref(),
            scale,
            &dragged,
            free_drag,
        );
    }
    snapshot.restore();

    {
        let cr = snapshot.append_cairo(&screen_bounds);
        cr.translate(view.origin.x, view.origin.y);
        cr.scale(view.zoom, view.zoom);
        draw_overlays(canvas, &cr, scene, &metrics, &colors);
    }

    snapshot.save();
    snapshot.translate(&graphene::Point::new(
        view.origin.x as f32,
        view.origin.y as f32,
    ));
    snapshot.scale(view.zoom as f32, view.zoom as f32);
    for &id in &order {
        let Some(node) = scene.node(id) else {
            continue;
        };
        if node.kind != NodeKind::Folder || !node.has_children {
            continue;
        }
        let center = scene.effective_center(id).unwrap_or(node.center);
        let rect = metrics.expand_control_rect(center);
        let icon_name = if node.expanded {
            "pan-down-symbolic"
        } else {
            "pan-end-symbolic"
        };
        let size = rect.width().round().max(1.0) as i32;
        let icon = canvas.cached_symbolic_icon(&icon_theme, icon_name, size, scale);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(rect.min.x as f32, rect.min.y as f32));
        icon.snapshot(snapshot, rect.width(), rect.height());
        snapshot.restore();
    }
    snapshot.restore();

    if scene.nodes.is_empty() {
        draw_empty_hint(canvas, snapshot, width, height, &colors);
    }
}

fn content_rect_for(
    canvas: &Canvas,
    metrics: &CanvasMetrics,
    center: Point,
    node: &CanvasNode,
) -> Rect {
    let (label_width, label_height) = canvas.measured_label_size(&node.name, metrics.label_width);
    let mut bounds =
        metrics
            .icon_rect(center)
            .union(metrics.label_text_rect(center, label_width, label_height));
    if node.kind == NodeKind::Folder && node.has_children {
        bounds = bounds.union(metrics.expand_control_rect(center));
    }
    bounds
}

#[allow(clippy::too_many_arguments)]
fn draw_node(
    canvas: &Canvas,
    snapshot: &gtk::Snapshot,
    node: &CanvasNode,
    center: Point,
    metrics: &CanvasMetrics,
    scene: &CanvasScene,
    colors: &ThemeColors,
    icon_theme: &gtk::IconTheme,
    workspace_root: Option<&Path>,
    scale: i32,
    dragged: &BTreeSet<NodeId>,
    free_drag: bool,
) {
    let selected = scene.selected.contains(&node.id);
    let hovered = scene.hovered == Some(node.id);
    let focused = scene.focus == Some(node.id);
    let cut = scene.cut.contains(&node.id);
    let is_dragged = dragged.contains(&node.id);
    let shadow = is_dragged && free_drag;

    if cut {
        snapshot.push_opacity(0.45);
    }
    if shadow {
        snapshot.push_shadow(&[gsk::Shadow::new(
            colors.foreground.with_alpha(0.28),
            0.0,
            4.0,
            6.0,
        )]);
    }

    if selected || hovered || focused {
        let rect = content_rect_for(canvas, metrics, center, node);
        let background = if selected {
            colors.accent_bg.with_alpha(0.20)
        } else if hovered {
            colors.foreground.with_alpha(0.12)
        } else {
            colors.foreground.with_alpha(0.05)
        };
        let bounds = graphene::Rect::new(
            rect.min.x as f32,
            rect.min.y as f32,
            rect.width() as f32,
            rect.height() as f32,
        );
        let rounded = gsk::RoundedRect::from_rect(bounds, metrics.padding.max(4.0) as f32);
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_color(&background, &bounds);
        snapshot.pop();
    }

    let icon_rect = metrics.icon_rect(center);
    let icon_size = icon_rect.width().round().max(1.0) as i32;
    let thumbnail = if node.kind == NodeKind::File && icons::is_image_path(&node.relative_path) {
        canvas.cached_thumbnail(workspace_root, &node.relative_path, icon_size, scale)
    } else {
        None
    };
    if let Some(texture) = thumbnail {
        let texture_width = texture.width().max(1) as f64;
        let texture_height = texture.height().max(1) as f64;
        let fit = (icon_rect.width() / texture_width).min(icon_rect.height() / texture_height);
        let draw_width = (texture_width * fit).max(1.0);
        let draw_height = (texture_height * fit).max(1.0);
        let draw_rect = Rect::from_center_size(icon_rect.center(), draw_width, draw_height);
        let bounds = graphene::Rect::new(
            draw_rect.min.x as f32,
            draw_rect.min.y as f32,
            draw_rect.width() as f32,
            draw_rect.height() as f32,
        );
        let rounded = gsk::RoundedRect::from_rect(bounds, (metrics.padding * 0.6).max(2.0) as f32);
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_texture(&texture, &bounds);
        snapshot.pop();
    } else {
        let icon =
            canvas.cached_node_icon(icon_theme, node.kind, &node.relative_path, icon_size, scale);
        snapshot.save();
        snapshot.translate(&graphene::Point::new(
            icon_rect.min.x as f32,
            icon_rect.min.y as f32,
        ));
        icon.snapshot(snapshot, icon_rect.width(), icon_rect.height());
        snapshot.restore();
    }

    let label_rect = metrics.label_rect(center);
    let layout = canvas.create_pango_layout(Some(&node.name));
    layout.set_ellipsize(pango::EllipsizeMode::End);
    layout.set_single_paragraph_mode(true);
    layout.set_alignment(pango::Alignment::Center);
    layout.set_width((label_rect.width() * pango::SCALE as f64).round().max(1.0) as i32);
    let (_, layout_height) = layout.pixel_size();
    let label_y = label_rect.min.y + ((label_rect.height() - layout_height as f64) / 2.0).max(0.0);
    snapshot.save();
    snapshot.translate(&graphene::Point::new(
        label_rect.min.x as f32,
        label_y as f32,
    ));
    snapshot.append_layout(&layout, &colors.foreground);
    snapshot.restore();

    if shadow {
        snapshot.pop();
    }
    if cut {
        snapshot.pop();
    }
}

fn draw_guides_and_connectors(
    cr: &cairo::Context,
    scene: &CanvasScene,
    metrics: &CanvasMetrics,
    colors: &ThemeColors,
) {
    let _ = cr.save();
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    let drag = scene.drag.as_ref();

    for ring in &scene.rings {
        let center = scene.effective_center(ring.root).unwrap_or(ring.center);
        let active = drag.is_some_and(|drag| drag.refused_folder == Some(ring.folder));
        let selected = scene.selected.contains(&ring.folder);
        let strong = drag.is_some_and(|drag| {
            drag.captured_folder == Some(ring.folder) || drag.target_folder == Some(ring.folder)
        });
        let color = if active {
            colors.error.with_alpha(0.75)
        } else if selected {
            colors.accent.with_alpha(0.8)
        } else if strong {
            colors.accent.with_alpha(0.55)
        } else {
            colors.border.with_alpha(0.35)
        };
        let radius = ring.radius.max(0.0);
        let full_circle = ring.sector_width >= TAU - 1e-9;
        let gap_angle = if full_circle {
            0.0
        } else {
            let pixel_gap = 14.0 / radius.max(1.0);
            pixel_gap.min(ring.sector_width * 0.25)
        };
        let arc_start = ring.reference_angle + gap_angle / 2.0;
        let arc_end = ring.reference_angle + ring.sector_width.min(TAU) - gap_angle / 2.0;
        set_source(cr, &color);
        cr.set_line_width(if strong || selected || active {
            2.5
        } else {
            1.0
        });
        if full_circle {
            cr.arc(center.x, center.y, radius, 0.0, TAU);
        } else {
            cr.arc(center.x, center.y, radius, arc_start, arc_end);
        }
        let _ = cr.stroke();
        if !full_circle {
            let tick = 7.0;
            let inner = (radius - tick).max(0.0);
            let outer = radius + tick;
            cr.set_line_width(if strong || selected || active {
                2.0
            } else {
                1.2
            });
            for boundary in [arc_start, arc_end] {
                cr.move_to(
                    center.x + inner * boundary.cos(),
                    center.y + inner * boundary.sin(),
                );
                cr.line_to(
                    center.x + outer * boundary.cos(),
                    center.y + outer * boundary.sin(),
                );
            }
            let _ = cr.stroke();
        }
    }

    for ring in &scene.rings {
        let Some(folder) = scene.node(ring.folder) else {
            continue;
        };
        let folder_center = scene.effective_center(ring.folder).unwrap_or(folder.center);
        let ring_center = scene.effective_center(ring.root).unwrap_or(ring.center);
        let stem_angle = angle_around(ring_center, folder_center, ring.reference_angle);
        let offset = Point::from_polar(ring.radius.max(0.0), stem_angle);
        let target = Point::new(ring_center.x + offset.x, ring_center.y + offset.y);
        let start = footprint_edge(folder_center, &metrics.node, target);
        let strong = drag.is_some_and(|drag| {
            drag.captured_folder == Some(ring.folder) || drag.target_folder == Some(ring.folder)
        }) || branch_highlighted(scene, ring.folder);
        let color = if strong {
            colors.accent.with_alpha(0.85)
        } else {
            colors.border
        };
        set_source(cr, &color);
        cr.set_line_width(if strong { 1.8 } else { 1.3 });
        cr.move_to(start.x, start.y);
        cr.line_to(target.x, target.y);
        let _ = cr.stroke();
    }
    let _ = cr.restore();
}

fn angle_around(center: Point, point: Point, fallback: f64) -> f64 {
    let direction = Point::new(point.x - center.x, point.y - center.y);
    if direction.length() > f64::EPSILON {
        direction.angle()
    } else {
        fallback
    }
}

fn draw_overlays(
    canvas: &Canvas,
    cr: &cairo::Context,
    scene: &CanvasScene,
    metrics: &CanvasMetrics,
    colors: &ThemeColors,
) {
    let _ = cr.save();
    cr.set_line_cap(cairo::LineCap::Round);
    cr.set_line_join(cairo::LineJoin::Round);
    let radius = metrics.padding.max(4.0);

    for &id in &scene.paint_order() {
        let Some(node) = scene.node(id) else {
            continue;
        };
        let center = scene.effective_center(id).unwrap_or(node.center);
        let rect = content_rect_for(canvas, metrics, center, node);
        if scene.selected.contains(&id) {
            set_source(cr, &colors.accent);
            cr.set_line_width(2.0);
            cr.set_dash(&[], 0.0);
            rounded_rect_path(cr, rect.expand(1.0), radius);
            let _ = cr.stroke();
        }
        if scene.focus == Some(id) {
            set_source(cr, &colors.accent.with_alpha(0.9));
            cr.set_line_width(1.5);
            cr.set_dash(&[4.0, 3.0], 0.0);
            rounded_rect_path(cr, rect.expand(3.0), radius + 2.0);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
        if scene.hovered == Some(id) && !scene.selected.contains(&id) {
            set_source(cr, &colors.accent.with_alpha(0.45));
            cr.set_line_width(1.4);
            rounded_rect_path(cr, rect.expand(1.0), radius);
            let _ = cr.stroke();
        }
        if scene.pending.contains(&id) {
            set_source(cr, &colors.warning);
            cr.set_line_width(2.0);
            cr.set_dash(&[5.0, 3.0], 0.0);
            rounded_rect_path(cr, rect.expand(3.0), radius + 2.0);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
            let dot_center = Point::new(rect.min.x + 6.0, rect.min.y + 6.0);
            cr.arc(dot_center.x, dot_center.y, 3.0, 0.0, TAU);
            set_source(cr, &colors.warning);
            let _ = cr.fill();
        }
        if node.kind == NodeKind::Folder && node.has_children {
            let control = metrics.expand_control_rect(center);
            let control_center = control.center();
            let control_radius = control.width() / 2.0;
            cr.arc(control_center.x, control_center.y, control_radius, 0.0, TAU);
            set_source(cr, &colors.background);
            let _ = cr.fill_preserve();
            let outline = if scene.focus == Some(id) {
                colors.accent
            } else {
                colors.border
            };
            set_source(cr, &outline);
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        }
    }

    if let Some(rect) = scene.selection_box {
        if rect.width() > 0.5 || rect.height() > 0.5 {
            set_source(cr, &colors.accent.with_alpha(0.12));
            cr.rectangle(rect.min.x, rect.min.y, rect.width(), rect.height());
            let _ = cr.fill_preserve();
            set_source(cr, &colors.accent.with_alpha(0.9));
            cr.set_line_width(1.5);
            cr.set_dash(&[5.0, 3.0], 0.0);
            let _ = cr.stroke();
            cr.set_dash(&[], 0.0);
        }
    }

    if let Some(drag) = scene.drag.as_ref() {
        if let Some(folder) = drag.refused_folder {
            if let Some(node) = scene.node(folder) {
                let center = scene.effective_center(folder).unwrap_or(node.center);
                let rect = content_rect_for(canvas, metrics, center, node);
                set_source(cr, &colors.error);
                cr.set_line_width(2.5);
                cr.set_dash(&[6.0, 4.0], 0.0);
                rounded_rect_path(cr, rect.expand(2.0), radius);
                let _ = cr.stroke();
                cr.set_dash(&[], 0.0);
            }
        }
        if drag.target_is_folder_node {
            if let Some(folder) = drag.target_folder {
                if let Some(node) = scene.node(folder) {
                    let center = scene.effective_center(folder).unwrap_or(node.center);
                    let rect = content_rect_for(canvas, metrics, center, node);
                    set_source(cr, &colors.accent);
                    cr.set_line_width(2.5);
                    rounded_rect_path(cr, rect.expand(2.0), radius);
                    let _ = cr.stroke();
                }
            }
        }
        if let Some(insertion) = &drag.insertion {
            if let Some(ring) = scene
                .rings
                .iter()
                .find(|ring| ring.folder == insertion.folder)
            {
                let center = scene.effective_center(ring.root).unwrap_or(ring.center);
                let ring_radius = ring.radius.max(0.0);
                let (start, end) = insertion_slot_span(insertion);
                set_source(cr, &colors.accent.with_alpha(0.75));
                cr.set_line_width(4.0);
                cr.arc(center.x, center.y, ring_radius, start, end);
                let _ = cr.stroke();

                let marker_angle = insertion_marker_angle(insertion);
                let inner_radius = (ring_radius - 10.0).max(0.0);
                let outer_radius = ring_radius + 10.0;
                let inner = Point::new(
                    center.x + inner_radius * marker_angle.cos(),
                    center.y + inner_radius * marker_angle.sin(),
                );
                let outer = Point::new(
                    center.x + outer_radius * marker_angle.cos(),
                    center.y + outer_radius * marker_angle.sin(),
                );
                set_source(cr, &colors.accent);
                cr.set_line_width(2.0);
                cr.move_to(inner.x, inner.y);
                cr.line_to(outer.x, outer.y);
                let _ = cr.stroke();
            }
        }
    }
    let _ = cr.restore();
}

fn draw_empty_hint(
    canvas: &Canvas,
    snapshot: &gtk::Snapshot,
    width: f64,
    height: f64,
    colors: &ThemeColors,
) {
    let layout = canvas.create_pango_layout(Some(
        "Drop files here, paste files, images, or text, or create a folder.",
    ));
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_alignment(pango::Alignment::Center);
    layout.set_width(((width * 0.6).max(160.0) * pango::SCALE as f64).round() as i32);
    let (layout_width, layout_height) = layout.pixel_size();
    let x = ((width - layout_width as f64) / 2.0).max(0.0);
    let y = ((height - layout_height as f64) / 2.0).max(0.0);
    snapshot.save();
    snapshot.translate(&graphene::Point::new(x as f32, y as f32));
    snapshot.append_layout(&layout, &colors.muted_foreground);
    snapshot.restore();
}

fn query_canvas_tooltip(canvas: &Canvas, x: i32, y: i32, tooltip: &gtk::Tooltip) -> bool {
    let state = canvas.imp().state.borrow();
    let point = state.view.screen_to_canvas(Point::new(x as f64, y as f64));
    match hit_test_scene(&state.scene, &state.metrics.node, point) {
        CanvasHit::ExpandControl(id) => {
            let Some(node) = state.scene.node(id) else {
                return false;
            };
            tooltip.set_text(Some(if node.expanded { "Collapse" } else { "Expand" }));
            true
        }
        CanvasHit::Node(id) => {
            let Some(node) = state.scene.node(id) else {
                return false;
            };
            let kind = if node.kind == NodeKind::Folder {
                "Folder"
            } else {
                "File"
            };
            let name = &node.name;
            let mut text = format!("{name}\n{kind}");
            if node.kind == NodeKind::File {
                if let Some(description) =
                    icons::content_type_description_for_path(&node.relative_path)
                {
                    text.push_str(&format!(" - {description}"));
                }
            }
            tooltip.set_text(Some(&text));
            true
        }
        CanvasHit::Empty => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::layout::layout_tree;

    fn metrics() -> NodeMetrics {
        NodeMetrics::from_footprint(80.0, 60.0)
    }

    fn add_folder(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::Folder, name, parent, 0).unwrap()
    }

    fn add_file(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::File, name, parent, 0).unwrap()
    }

    #[test]
    fn view_transform_roundtrips_and_zooms_around_pointer() {
        let mut view = ViewTransform::new(Point::new(100.0, 50.0), 1.5);
        let screen = Point::new(420.0, 180.0);
        let canvas = view.screen_to_canvas(screen);
        let roundtrip = view.canvas_to_screen(canvas);
        assert!((roundtrip.x - screen.x).abs() < 1e-9);
        assert!((roundtrip.y - screen.y).abs() < 1e-9);

        assert!(view.zoom_around_screen(screen, 2.5));
        let moved = view.canvas_to_screen(canvas);
        assert!((moved.x - screen.x).abs() < 1e-9);
        assert!((moved.y - screen.y).abs() < 1e-9);
        assert_eq!(view.zoom, 2.5);
    }

    #[test]
    fn view_transform_clamps_zoom_and_preserves_center_for_keyboard_zoom() {
        let mut view = ViewTransform::new(Point::new(10.0, 20.0), 1.0);
        let center = Point::new(400.0, 300.0);
        let anchor = view.screen_to_canvas(center);
        assert!(view.zoom_around_viewport_center(800.0, 600.0, 0.01));
        assert_eq!(view.zoom, MIN_ZOOM);
        let canvas_at_center = view.screen_to_canvas(center);
        assert!((canvas_at_center.x - anchor.x).abs() < 1e-9);
        assert!((canvas_at_center.y - anchor.y).abs() < 1e-9);

        assert!(view.zoom_around_viewport_center(800.0, 600.0, 99.0));
        assert_eq!(view.zoom, MAX_ZOOM);
        assert!(view.reset_zoom_around_viewport_center(800.0, 600.0));
        assert_eq!(view.zoom, DEFAULT_ZOOM);
        assert_eq!(view.percent(), 100);
    }

    #[test]
    fn recenter_moves_viewport_center_or_origin_for_empty_scene() {
        let mut view = ViewTransform::new(Point::new(0.0, 0.0), 2.0);
        let bounds = Rect::from_center_size(Point::new(30.0, -20.0), 40.0, 30.0);
        view.recenter(800.0, 600.0, Some(bounds));
        let bounds_center = view.canvas_to_screen(bounds.center());
        assert!((bounds_center.x - 400.0).abs() < 1e-9);
        assert!((bounds_center.y - 300.0).abs() < 1e-9);

        view.recenter(800.0, 600.0, None);
        let origin = view.canvas_to_screen(Point::ORIGIN);
        assert!((origin.x - 400.0).abs() < 1e-9);
        assert!((origin.y - 300.0).abs() < 1e-9);
    }

    #[test]
    fn paint_order_places_resting_then_selected_then_dragged_stably() {
        let nodes = vec![
            CanvasNode {
                id: NodeId::new(3),
                parent: None,
                kind: NodeKind::File,
                name: "c".to_string(),
                relative_path: "c".to_string(),
                center: Point::ORIGIN,
                expanded: false,
                has_children: false,
            },
            CanvasNode {
                id: NodeId::new(1),
                parent: None,
                kind: NodeKind::File,
                name: "a".to_string(),
                relative_path: "a".to_string(),
                center: Point::ORIGIN,
                expanded: false,
                has_children: false,
            },
            CanvasNode {
                id: NodeId::new(2),
                parent: None,
                kind: NodeKind::File,
                name: "b".to_string(),
                relative_path: "b".to_string(),
                center: Point::ORIGIN,
                expanded: false,
                has_children: false,
            },
        ];
        let selected = BTreeSet::from([NodeId::new(1)]);
        let dragged = BTreeSet::from([NodeId::new(2)]);
        assert_eq!(
            paint_order(&nodes, &selected, &dragged),
            vec![NodeId::new(3), NodeId::new(1), NodeId::new(2)]
        );
    }

    #[test]
    fn gdk_pixbuf_loads_png_files_for_thumbnails() {
        let path = std::env::temp_dir().join(format!(
            "desktop-scratchpad-thumbnail-test-{}.png",
            std::process::id()
        ));
        let source =
            gdk::gdk_pixbuf::Pixbuf::new(gdk::gdk_pixbuf::Colorspace::Rgb, true, 8, 4, 4).unwrap();
        source.savev(&path, "png", &[]).unwrap();
        let loaded = gdk::gdk_pixbuf::Pixbuf::from_file_at_scale(&path, 32, 32, true).unwrap();
        let texture = gdk::Texture::for_pixbuf(&loaded);
        assert!(texture.width() > 0 && texture.height() > 0);
        assert!(icons::is_image_path("thumb.png"));
        assert!(icons::is_image_path("photo.JPEG"));
        assert!(!icons::is_image_path("notes.txt"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn hit_testing_uses_content_bounds_instead_of_full_footprint() {
        let mut tree = WorkspaceTree::new();
        let file = add_file(&mut tree, "x", None);
        tree.set_anchor(file, Point::new(0.0, 0.0)).unwrap();
        let node_metrics = NodeMetrics::from_footprint(80.0, 60.0);
        let layout = layout_tree(&tree, &node_metrics);
        let scene = CanvasScene::from_layout(&tree, &layout);
        let metrics = CanvasMetrics::from_parts(32.0, 96.0, 18.0, 4.0);
        let center = Point::new(0.0, 0.0);
        let outside_content = Point::new(metrics.node.footprint_width * 0.45, 0.0);
        assert!(metrics
            .node
            .footprint_rect(center)
            .contains(outside_content));
        assert!(!metrics.icon_rect(center).contains(outside_content));
        assert!(!metrics
            .label_text_rect(center, 16.0, 10.0)
            .contains(outside_content));
        assert_eq!(
            hit_test_scene_with_label_sizes(&scene, &metrics, outside_content, |_, _| (16.0, 10.0)),
            CanvasHit::Empty
        );
        assert_eq!(
            hit_test_scene_with_label_sizes(&scene, &metrics, center, |_, _| (16.0, 10.0)),
            CanvasHit::Node(file)
        );
    }

    #[test]
    fn hit_testing_uses_paint_order_and_expand_controls() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(0.0, 0.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        let child = add_file(&mut tree, "child.txt", Some(folder));
        let layout = layout_tree(&tree, &metrics());
        let scene = CanvasScene::from_layout(&tree, &layout);
        let child_center = scene.node(child).unwrap().center;
        let folder_center = scene.node(folder).unwrap().center;

        assert_eq!(
            scene.hit_test(&metrics(), child_center),
            CanvasHit::Node(child)
        );
        assert_eq!(
            scene.hit_test(&metrics(), folder_center),
            CanvasHit::Node(folder)
        );
        let control = expand_control_bounds(&metrics(), folder_center).center();
        assert_eq!(
            scene.hit_test(&metrics(), control),
            CanvasHit::ExpandControl(folder)
        );
        assert_eq!(
            scene.hit_test(&metrics(), Point::new(2000.0, 2000.0)),
            CanvasHit::Empty
        );

        let mut overlapping = scene.clone();
        overlapping.selected.insert(child);
        overlapping.drag = Some(CanvasDragPreview {
            dragged: BTreeSet::from([folder]),
            positions: BTreeMap::from([(folder, child_center)]),
            ..CanvasDragPreview::default()
        });
        assert_eq!(
            overlapping.hit_test(&metrics(), child_center),
            CanvasHit::Node(folder)
        );
    }

    #[test]
    fn scene_from_layout_generates_visible_nodes_rings_and_connectors() {
        let mut tree = WorkspaceTree::new();
        let folder = add_folder(&mut tree, "folder", None);
        tree.set_anchor(folder, Point::new(50.0, 50.0)).unwrap();
        let hidden = add_file(&mut tree, "hidden.txt", Some(folder));
        let layout_collapsed = layout_tree(&tree, &metrics());
        let collapsed = CanvasScene::from_layout(&tree, &layout_collapsed);
        assert_eq!(collapsed.nodes.len(), 1);
        assert!(collapsed.rings.is_empty());
        assert!(collapsed.node(hidden).is_none());
        assert_eq!(collapsed.nodes[0].center, Point::new(50.0, 50.0));

        tree.set_expanded(folder, true).unwrap();
        let layout_expanded = layout_tree(&tree, &metrics());
        let expanded = CanvasScene::from_layout(&tree, &layout_expanded);
        assert_eq!(expanded.nodes.len(), 2);
        assert_eq!(expanded.rings.len(), 1);
        let ring = &expanded.rings[0];
        assert_eq!(ring.folder, folder);
        assert_eq!(ring.root, folder);
        assert_eq!(ring.center, Point::new(50.0, 50.0));
        assert_eq!(ring.reference_angle, 0.0);
        assert!((ring.sector_width - TAU).abs() < 1e-12);
        let child_center = expanded.node(hidden).unwrap().center;
        assert!(child_center.x < ring.center.x);
        let curve = connector_curve(ring.center, child_center, &metrics());
        let parent_rect = metrics().footprint_rect(ring.center);
        assert!(parent_rect.expand(1e-9).contains(curve.start));
        assert!(curve.start.x < ring.center.x);
        assert!(curve.end.x > child_center.x);
    }

    #[test]
    fn insertion_marker_uses_gap_between_adjacent_slots() {
        let insertion = RingInsertion {
            folder: NodeId::new(1),
            insertion_index: 1,
            total_count: 4,
            block_len: 1,
            reference_angle: 0.0,
            sector_width: TAU,
        };
        assert!((insertion_marker_angle(&insertion) - (TAU / 4.0)).abs() < 1e-12);
        let (start, end) = insertion_slot_span(&insertion);
        assert!((start - TAU / 4.0).abs() < 1e-12);
        assert!((end - TAU / 2.0).abs() < 1e-12);
    }

    #[test]
    fn canvas_metrics_place_icon_label_and_control_inside_footprint() {
        let metrics = CanvasMetrics::from_parts(48.0, 140.0, 20.0, 8.0);
        let center = Point::new(10.0, 20.0);
        let footprint = metrics.footprint_rect(center);
        let icon = metrics.icon_rect(center);
        let label = metrics.label_rect(center);
        let control = metrics.expand_control_rect(center);
        assert!(footprint.expand(1e-9).contains(icon.min));
        assert!(footprint.expand(1e-9).contains(icon.max));
        assert!(footprint.expand(1e-9).contains(label.min));
        assert!(footprint.expand(1e-9).contains(label.max));
        assert!(footprint.expand(1e-9).contains(control.min));
        assert!(footprint.expand(1e-9).contains(control.max));
    }
}
