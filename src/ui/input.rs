use std::cell::RefCell;
use std::rc::Rc;

use gtk::gdk;
use gtk::glib;
use gtk::glib::prelude::*;
use gtk::prelude::*;

use crate::core::geometry::Point;
use crate::core::ids::NodeId;
use crate::core::interaction::{context_command_target, FocusTarget, SelectionState};
use crate::core::tree::WorkspaceTree;
use crate::ui::app::AppState;
use crate::ui::canvas::Canvas;

pub const WHEEL_PAN_STEP: f64 = 32.0;
pub const ZOOM_SCROLL_FACTOR: f64 = 0.15;
const GOLDEN_ANGLE: f64 = 2.399_963_229_728_653;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PanTracker {
    last: Option<Point>,
}

impl PanTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        self.last.is_some()
    }

    pub fn begin(&mut self, screen: Point) {
        self.last = Some(screen);
    }

    pub fn delta(&mut self, screen: Point) -> Point {
        match self.last {
            Some(previous) => {
                self.last = Some(screen);
                Point::new(screen.x - previous.x, screen.y - previous.y)
            }
            None => {
                self.last = Some(screen);
                Point::ORIGIN
            }
        }
    }

    pub fn end(&mut self) {
        self.last = None;
    }
}

pub fn wheel_pan_delta(dx: f64, dy: f64) -> Point {
    Point::new(dx * WHEEL_PAN_STEP, dy * WHEEL_PAN_STEP)
}

pub fn scroll_zoom_factor(dy: f64) -> f64 {
    (-dy * ZOOM_SCROLL_FACTOR).exp()
}

pub fn place_anchor(desired: Point, occupied: &[Point], clearance: f64) -> Point {
    let clearance = clearance.max(1.0);
    let is_clear = |point: Point| {
        occupied
            .iter()
            .all(|existing| point.distance_to(*existing) >= clearance)
    };
    if is_clear(desired) {
        return desired;
    }
    for step in 1..=20_000usize {
        let radius = clearance * (0.55 + (step as f64).sqrt() * 0.35);
        let angle = step as f64 * GOLDEN_ANGLE;
        let candidate = desired.translated(Point::from_polar(radius, angle));
        if is_clear(candidate) {
            return candidate;
        }
    }
    desired.offset(clearance * 20_000.0, 0.0)
}

pub fn place_anchors(
    desired: Point,
    occupied: &[Point],
    clearance: f64,
    count: usize,
) -> Vec<Point> {
    let mut taken = occupied.to_vec();
    let mut placed = Vec::with_capacity(count);
    for _ in 0..count {
        let anchor = place_anchor(desired, &taken, clearance);
        taken.push(anchor);
        placed.push(anchor);
    }
    placed
}

pub fn next_new_folder_name(tree: &WorkspaceTree, parent: Option<NodeId>) -> String {
    let base = "New Folder";
    let siblings: Vec<String> = match parent {
        Some(folder) => tree
            .children(folder)
            .map(|children| {
                children
                    .iter()
                    .filter_map(|&child| tree.node(child).map(|node| node.name.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        None => tree
            .top_level_nodes()
            .iter()
            .filter_map(|&child| tree.node(child).map(|node| node.name.clone()))
            .collect(),
    };
    if !siblings.iter().any(|name| name == base) {
        return base.to_string();
    }
    let mut number = 2u64;
    loop {
        let candidate = format!("{base} {number}");
        if !siblings.iter().any(|name| name == &candidate) {
            return candidate;
        }
        number = number.saturating_add(1);
    }
}

pub fn next_new_file_name(tree: &WorkspaceTree, parent: Option<NodeId>) -> String {
    let base_stem = "New File";
    let extension = "txt";
    let siblings: Vec<String> = match parent {
        Some(folder) => tree
            .children(folder)
            .map(|children| {
                children
                    .iter()
                    .filter_map(|&child| tree.node(child).map(|node| node.name.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        None => tree
            .top_level_nodes()
            .iter()
            .filter_map(|&child| tree.node(child).map(|node| node.name.clone()))
            .collect(),
    };
    let first = format!("{base_stem}.{extension}");
    if !siblings.iter().any(|name| name == &first) {
        return first;
    }
    let mut number = 2u64;
    loop {
        let candidate = format!("{base_stem} {number}.{extension}");
        if !siblings.iter().any(|name| name == &candidate) {
            return candidate;
        }
        number = number.saturating_add(1);
    }
}

pub fn command_target_from_context(
    override_folder: Option<NodeId>,
    tree: &WorkspaceTree,
    selection: &SelectionState,
) -> FocusTarget {
    context_command_target(override_folder, tree, selection)
}

pub(crate) fn install_canvas_controllers(canvas: &Canvas, app: Rc<RefCell<AppState>>) {
    let source = gtk::DragSource::new();
    source.set_button(gdk::BUTTON_PRIMARY);
    source.set_icon(None::<&gdk::Texture>, 0, 0);
    {
        let app = app.clone();
        source.connect_prepare(move |source, x, y| {
            let (provider, mask) = {
                let mut state = app.borrow_mut();
                let mask = state.drag_out_action_mask();
                let provider = state.handle_drag_prepare(x, y);
                (provider, mask)
            };
            source.set_actions(mask);
            provider
        });
    }
    {
        let app = app.clone();
        source.connect_drag_begin(move |_, drag| {
            app.borrow_mut().handle_drag_begin(drag);
        });
    }
    {
        let app = app.clone();
        source.connect_drag_end(move |_, drag, delete_data| {
            app.borrow_mut().handle_drag_end(drag, delete_data);
        });
    }
    canvas.add_controller(source.clone());

    let primary = gtk::GestureClick::new();
    primary.set_button(gdk::BUTTON_PRIMARY);
    {
        let app = app.clone();
        primary.connect_pressed(move |gesture, n_press, x, y| {
            let modifiers = gesture.current_event_state();
            app.borrow_mut()
                .handle_primary_press(x, y, modifiers, n_press);
        });
    }
    {
        let app = app.clone();
        primary.connect_released(move |gesture, _, x, y| {
            let modifiers = gesture.current_event_state();
            app.borrow_mut().handle_primary_release(x, y, modifiers);
        });
    }
    canvas.add_controller(primary);

    let middle = gtk::GestureClick::new();
    middle.set_button(gdk::BUTTON_MIDDLE);
    {
        let app = app.clone();
        middle.connect_pressed(move |_, _, x, y| {
            app.borrow_mut().handle_middle_press(x, y);
        });
    }
    {
        let app = app.clone();
        middle.connect_released(move |_, _, x, y| {
            app.borrow_mut().handle_middle_release(x, y);
        });
    }
    canvas.add_controller(middle);

    let secondary = gtk::GestureClick::new();
    secondary.set_button(gdk::BUTTON_SECONDARY);
    {
        let app = app.clone();
        secondary.connect_pressed(move |_, _, x, y| {
            app.borrow_mut().handle_secondary_press(x, y);
        });
    }
    canvas.add_controller(secondary);

    let motion = gtk::EventControllerMotion::new();
    {
        let app = app.clone();
        motion.connect_motion(move |controller, x, y| {
            let modifiers = controller.current_event_state();
            app.borrow_mut().handle_pointer_motion(x, y, modifiers);
        });
    }
    canvas.add_controller(motion);

    let scroll = gtk::EventControllerScroll::new(
        gtk::EventControllerScrollFlags::HORIZONTAL | gtk::EventControllerScrollFlags::VERTICAL,
    );
    {
        let app = app.clone();
        scroll.connect_scroll(move |controller, dx, dy| {
            let modifiers = controller.current_event_state();
            app.borrow_mut().handle_scroll(dx, dy, modifiers);
            glib::Propagation::Stop
        });
    }
    canvas.add_controller(scroll);

    let pinch = gtk::GestureZoom::new();
    {
        let app = app.clone();
        pinch.connect_scale_changed(move |gesture, scale| {
            let center = gesture.bounding_box_center().map(|(x, y)| Point::new(x, y));
            app.borrow_mut().handle_pinch(center, scale);
        });
    }
    canvas.add_controller(pinch);

    let keyboard = gtk::EventControllerKey::new();
    {
        let app = app.clone();
        let source = source.clone();
        keyboard.connect_key_pressed(move |_, key, _, modifiers| {
            let handled = app.borrow_mut().handle_key_pressed(key, modifiers);
            if handled && key == gdk::Key::Escape {
                let dragging = app.borrow().drag_source_active;
                if dragging {
                    source.drag_cancel();
                }
            }
            if handled {
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
    }
    {
        let app = app.clone();
        keyboard.connect_key_released(move |_, key, _, _| {
            app.borrow_mut().handle_key_released(key);
        });
    }
    canvas.add_controller(keyboard);

    let uri_target = gtk::DropTarget::new(
        glib::Type::STRING,
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    {
        let app = app.clone();
        uri_target.connect_enter(move |_, _, _| app.borrow().external_drop_action());
    }
    {
        let app = app.clone();
        uri_target.connect_motion(move |_, x, y| {
            let mut state = app.borrow_mut();
            state.handle_drop_motion(x, y);
            state.external_drop_action()
        });
    }
    {
        let app = app.clone();
        uri_target.connect_leave(move |_| {
            app.borrow_mut().handle_drop_leave();
        });
    }
    {
        let app = app.clone();
        uri_target.connect_drop(move |_, value, x, y| {
            let Ok(text) = value.get::<String>() else {
                return false;
            };
            app.borrow_mut().handle_drop_uri_list(&text, x, y)
        });
    }
    canvas.add_controller(uri_target);

    let file_target = gtk::DropTarget::new(
        gdk::FileList::static_type(),
        gdk::DragAction::COPY | gdk::DragAction::MOVE,
    );
    {
        let app = app.clone();
        file_target.connect_enter(move |_, _, _| app.borrow().external_drop_action());
    }
    {
        let app = app.clone();
        file_target.connect_motion(move |_, x, y| {
            let mut state = app.borrow_mut();
            state.handle_drop_motion(x, y);
            state.external_drop_action()
        });
    }
    {
        let app = app.clone();
        file_target.connect_leave(move |_| {
            app.borrow_mut().handle_drop_leave();
        });
    }
    {
        let app = app.clone();
        file_target.connect_drop(move |_, value, x, y| {
            let Ok(list) = value.get::<gdk::FileList>() else {
                return false;
            };
            let paths = list
                .files()
                .into_iter()
                .filter_map(|file| file.path())
                .collect();
            app.borrow_mut().handle_drop_files(paths, x, y)
        });
    }
    canvas.add_controller(file_target);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tree::NodeKind;

    #[test]
    fn pan_tracker_reports_successive_screen_deltas() {
        let mut pan = PanTracker::new();
        assert!(!pan.is_active());
        pan.begin(Point::new(10.0, 20.0));
        assert!(pan.is_active());
        assert_eq!(pan.delta(Point::new(15.0, 12.0)), Point::new(5.0, -8.0));
        assert_eq!(pan.delta(Point::new(20.0, 12.0)), Point::new(5.0, 0.0));
        pan.end();
        assert!(!pan.is_active());
    }

    #[test]
    fn scroll_zoom_factor_maps_positive_scroll_to_zoom_out() {
        assert!(scroll_zoom_factor(1.0) < 1.0);
        assert!(scroll_zoom_factor(-1.0) > 1.0);
        assert!((scroll_zoom_factor(0.0) - 1.0).abs() < 1e-12);
        assert_eq!(wheel_pan_delta(1.0, -2.0), Point::new(32.0, -64.0));
    }

    #[test]
    fn placement_avoids_occupied_anchors_and_spreads_multiple_items() {
        let occupied = vec![Point::new(0.0, 0.0)];
        let first = place_anchor(Point::new(0.0, 0.0), &occupied, 50.0);
        assert!(first.distance_to(Point::new(0.0, 0.0)) >= 50.0);

        let placed = place_anchors(Point::new(10.0, 10.0), &occupied, 50.0, 3);
        assert_eq!(placed.len(), 3);
        for (index, point) in placed.iter().enumerate() {
            assert!(point.distance_to(Point::new(0.0, 0.0)) >= 50.0);
            for other in placed.iter().skip(index + 1) {
                assert!(point.distance_to(*other) >= 50.0);
            }
        }
    }

    #[test]
    fn new_folder_name_skips_existing_numbered_names() {
        let mut tree = WorkspaceTree::new();
        assert_eq!(next_new_folder_name(&tree, None), "New Folder");
        let folder = tree
            .insert_node(NodeKind::Folder, "New Folder", None, 0)
            .unwrap();
        assert_eq!(next_new_folder_name(&tree, None), "New Folder 2");
        tree.insert_node(NodeKind::Folder, "New Folder 2", None, 0)
            .unwrap();
        assert_eq!(next_new_folder_name(&tree, None), "New Folder 3");
        assert_eq!(next_new_folder_name(&tree, Some(folder)), "New Folder");
    }

    #[test]
    fn new_file_name_skips_existing_numbered_names() {
        let mut tree = WorkspaceTree::new();
        assert_eq!(next_new_file_name(&tree, None), "New File.txt");
        let folder = tree
            .insert_node(NodeKind::Folder, "folder", None, 0)
            .unwrap();
        tree.insert_node(NodeKind::File, "New File.txt", None, 0)
            .unwrap();
        assert_eq!(next_new_file_name(&tree, None), "New File 2.txt");
        tree.insert_node(NodeKind::File, "New File 2.txt", None, 0)
            .unwrap();
        assert_eq!(next_new_file_name(&tree, None), "New File 3.txt");
        assert_eq!(next_new_file_name(&tree, Some(folder)), "New File.txt");
    }

    #[test]
    fn context_target_override_wins_over_focus() {
        let mut tree = WorkspaceTree::new();
        let folder = tree
            .insert_node(NodeKind::Folder, "folder", None, 0)
            .unwrap();
        let file = tree
            .insert_node(NodeKind::File, "file.txt", None, 0)
            .unwrap();
        let mut selection = SelectionState::new();
        selection.select_only(file);
        assert_eq!(
            command_target_from_context(None, &tree, &selection),
            FocusTarget::Root
        );
        assert_eq!(
            command_target_from_context(Some(folder), &tree, &selection),
            FocusTarget::Folder(folder)
        );
    }
}
