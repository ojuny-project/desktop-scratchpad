use std::collections::BTreeMap;

use crate::core::tree::{NodeKind, WorkspaceTree};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SnapshotEntry {
    pub kind: NodeKind,
    pub content_revision: Option<u64>,
}

impl SnapshotEntry {
    pub const fn file(content_revision: u64) -> Self {
        Self {
            kind: NodeKind::File,
            content_revision: Some(content_revision),
        }
    }

    pub const fn folder() -> Self {
        Self {
            kind: NodeKind::Folder,
            content_revision: None,
        }
    }
}

pub type WorkspaceSnapshot = BTreeMap<String, SnapshotEntry>;

pub fn snapshot_from_tree(tree: &WorkspaceTree) -> WorkspaceSnapshot {
    let mut snapshot = WorkspaceSnapshot::new();
    for node in tree.nodes() {
        let entry = match node.kind {
            NodeKind::File => SnapshotEntry::file(node.content_revision),
            NodeKind::Folder => SnapshotEntry::folder(),
        };
        snapshot.insert(node.relative_path.clone(), entry);
    }
    snapshot
}

pub fn is_changed(live: &WorkspaceSnapshot, saved: &WorkspaceSnapshot) -> bool {
    live != saved
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveCapture {
    snapshot: WorkspaceSnapshot,
}

impl SaveCapture {
    pub fn from_tree(tree: &WorkspaceTree) -> Self {
        Self {
            snapshot: snapshot_from_tree(tree),
        }
    }

    pub fn from_snapshot(snapshot: WorkspaceSnapshot) -> Self {
        Self { snapshot }
    }

    pub fn snapshot(&self) -> &WorkspaceSnapshot {
        &self.snapshot
    }

    pub fn into_snapshot(self) -> WorkspaceSnapshot {
        self.snapshot
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChangeTracker {
    saved: WorkspaceSnapshot,
}

impl ChangeTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_saved_snapshot(saved: WorkspaceSnapshot) -> Self {
        Self { saved }
    }

    pub fn saved_snapshot(&self) -> &WorkspaceSnapshot {
        &self.saved
    }

    pub fn is_changed(&self, live: &WorkspaceSnapshot) -> bool {
        is_changed(live, &self.saved)
    }

    pub fn is_tree_changed(&self, tree: &WorkspaceTree) -> bool {
        let live = snapshot_from_tree(tree);
        self.is_changed(&live)
    }

    pub fn begin_save(&self, tree: &WorkspaceTree) -> SaveCapture {
        SaveCapture::from_tree(tree)
    }

    pub fn complete_save(&mut self, capture: &SaveCapture, live: &WorkspaceSnapshot) -> bool {
        let cleared = capture.snapshot == *live;
        self.saved = capture.snapshot.clone();
        cleared
    }

    pub fn complete_save_from_tree(&mut self, capture: &SaveCapture, tree: &WorkspaceTree) -> bool {
        let live = snapshot_from_tree(tree);
        self.complete_save(capture, &live)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::geometry::Point;
    use crate::core::tree::ObservedEntry;

    #[test]
    fn snapshot_records_paths_kinds_and_file_revisions_without_folder_revisions() {
        let mut tree = WorkspaceTree::new();
        let folder = tree.insert_node(NodeKind::Folder, "docs", None, 9).unwrap();
        let file = tree
            .insert_node(NodeKind::File, "note.txt", Some(folder), 3)
            .unwrap();

        let snapshot = snapshot_from_tree(&tree);

        assert_eq!(snapshot.len(), 2);
        assert_eq!(snapshot.get("docs"), Some(&SnapshotEntry::folder()));
        assert_eq!(snapshot.get("docs/note.txt"), Some(&SnapshotEntry::file(3)));
        assert!(!snapshot.contains_key("note.txt"));
        assert_eq!(tree.node(file).unwrap().content_revision, 3);
    }

    #[test]
    fn snapshot_ignores_anchors_order_expansion_selection_pan_and_zoom() {
        let mut tree = WorkspaceTree::new();
        let folder = tree
            .insert_node(NodeKind::Folder, "folder", None, 0)
            .unwrap();
        let first = tree
            .insert_node(NodeKind::File, "a.txt", Some(folder), 1)
            .unwrap();
        let second = tree
            .insert_node(NodeKind::File, "b.txt", Some(folder), 1)
            .unwrap();
        let saved = snapshot_from_tree(&tree);
        let tracker = ChangeTracker::from_saved_snapshot(saved.clone());

        tree.set_anchor(folder, Point::new(140.0, -80.0)).unwrap();
        tree.set_expanded(folder, true).unwrap();
        tree.set_child_order(Some(folder), &[second, first])
            .unwrap();

        assert_eq!(snapshot_from_tree(&tree), saved);
        assert!(!tracker.is_tree_changed(&tree));
    }

    #[test]
    fn snapshot_detects_paths_kinds_and_content_revisions() {
        let mut tree = WorkspaceTree::new();
        let file = tree
            .insert_node(NodeKind::File, "report.txt", None, 1)
            .unwrap();
        let saved = snapshot_from_tree(&tree);

        tree.advance_content_revision(file).unwrap();
        let edited = snapshot_from_tree(&tree);
        assert!(is_changed(&edited, &saved));
        assert_eq!(edited.get("report.txt"), Some(&SnapshotEntry::file(2)));

        tree.rename_node(file, "renamed.txt").unwrap();
        let renamed = snapshot_from_tree(&tree);
        assert!(is_changed(&renamed, &saved));
        assert!(renamed.contains_key("renamed.txt"));
        assert!(!renamed.contains_key("report.txt"));

        tree.reconcile(&[ObservedEntry::new("renamed.txt", NodeKind::Folder)])
            .unwrap();
        let kind_changed = snapshot_from_tree(&tree);
        assert_eq!(
            kind_changed.get("renamed.txt"),
            Some(&SnapshotEntry::folder())
        );
        assert!(is_changed(&kind_changed, &edited));
    }

    #[test]
    fn save_success_clears_changed_only_when_live_snapshot_matches_capture() {
        let mut tree = WorkspaceTree::new();
        let file = tree
            .insert_node(NodeKind::File, "note.txt", None, 1)
            .unwrap();
        let mut tracker = ChangeTracker::new();
        assert!(tracker.is_tree_changed(&tree));

        let pending = tracker.begin_save(&tree);
        tree.insert_node(NodeKind::File, "during-save.txt", None, 1)
            .unwrap();
        tree.advance_content_revision(file).unwrap();

        assert!(!tracker.complete_save_from_tree(&pending, &tree));
        assert!(tracker.is_tree_changed(&tree));
        assert_eq!(tracker.saved_snapshot(), pending.snapshot());

        let next_capture = tracker.begin_save(&tree);
        assert!(tracker.complete_save_from_tree(&next_capture, &tree));
        assert!(!tracker.is_tree_changed(&tree));
        assert_eq!(tracker.saved_snapshot(), &snapshot_from_tree(&tree));
    }

    #[test]
    fn undo_back_to_saved_snapshot_makes_workspace_unchanged() {
        let mut tree = WorkspaceTree::new();
        let folder = tree
            .insert_node(NodeKind::Folder, "folder", None, 0)
            .unwrap();
        let file = tree
            .insert_node(NodeKind::File, "draft.txt", Some(folder), 1)
            .unwrap();
        let tracker = ChangeTracker::from_saved_snapshot(snapshot_from_tree(&tree));

        tree.rename_node(file, "final.txt").unwrap();
        assert!(tracker.is_tree_changed(&tree));

        tree.rename_node(file, "draft.txt").unwrap();
        assert!(!tracker.is_tree_changed(&tree));

        let removed = tree.remove_subtree(file).unwrap();
        assert!(tracker.is_tree_changed(&tree));

        tree.restore_subtree(removed).unwrap();
        assert!(!tracker.is_tree_changed(&tree));
    }

    #[test]
    fn failed_save_keeps_saved_snapshot_and_changed_state() {
        let mut tree = WorkspaceTree::new();
        tree.insert_node(NodeKind::File, "one.txt", None, 1)
            .unwrap();
        let tracker = ChangeTracker::from_saved_snapshot(snapshot_from_tree(&tree));
        tree.insert_node(NodeKind::File, "two.txt", None, 1)
            .unwrap();
        let saved_before = tracker.saved_snapshot().clone();
        let capture = tracker.begin_save(&tree);
        assert_eq!(capture.snapshot(), &snapshot_from_tree(&tree));

        assert_eq!(tracker.saved_snapshot(), &saved_before);
        assert!(tracker.is_tree_changed(&tree));
    }

    #[test]
    fn external_content_write_advances_changed_state() {
        use crate::core::tree::NodeMetadata;

        let mut tree = WorkspaceTree::new();
        tree.insert_node(NodeKind::File, "note.txt", None, 1)
            .unwrap();
        let tracker = ChangeTracker::from_saved_snapshot(snapshot_from_tree(&tree));
        tree.reconcile(&[ObservedEntry::new("note.txt", NodeKind::File)
            .with_metadata(NodeMetadata::new(20, None))])
            .unwrap();

        assert!(tracker.is_tree_changed(&tree));
    }

    #[test]
    fn copy_out_does_not_alter_the_saved_snapshot() {
        let mut tree = WorkspaceTree::new();
        tree.insert_node(NodeKind::File, "one.txt", None, 1)
            .unwrap();
        let mut tracker = ChangeTracker::new();
        let capture = tracker.begin_save(&tree);
        assert!(tracker.complete_save_from_tree(&capture, &tree));
        let saved_before_copy_out = tracker.saved_snapshot().clone();

        tree.insert_node(NodeKind::File, "two.txt", None, 1)
            .unwrap();
        let _exported = snapshot_from_tree(&tree);

        assert_eq!(tracker.saved_snapshot(), &saved_before_copy_out);
        assert!(tracker.is_tree_changed(&tree));
    }

    #[test]
    fn external_delete_and_recreate_of_same_path_marks_workspace_changed() {
        let mut tree = WorkspaceTree::new();
        let original = tree
            .insert_node(NodeKind::File, "note.txt", None, 1)
            .unwrap();
        let original_revision = tree.node(original).unwrap().content_revision;
        let saved = snapshot_from_tree(&tree);
        let tracker = ChangeTracker::from_saved_snapshot(saved.clone());

        tree.reconcile(&[]).unwrap();
        let report = tree
            .reconcile(&[ObservedEntry::new("note.txt", NodeKind::File)])
            .unwrap();
        assert_eq!(report.created.len(), 1);
        let recreated = report.created[0];
        assert_ne!(recreated, original);
        let recreated_revision = tree.node(recreated).unwrap().content_revision;
        assert_ne!(recreated_revision, original_revision);
        assert!(tracker.is_tree_changed(&tree));
        assert_ne!(snapshot_from_tree(&tree), saved);
    }
}
