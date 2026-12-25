use std::collections::HashSet;
use std::fmt;
use std::path::PathBuf;

use crate::core::geometry::Point;
use crate::core::ids::NodeId;
use crate::core::tree::{NodeKind, RemovedSubtree, TreeError, WorkspaceTree};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashRestoreHandle {
    pub original_path: PathBuf,
    pub trash_path: PathBuf,
    pub info_path: Option<PathBuf>,
}

pub trait TrashAvailability {
    fn is_available(&self, handle: &TrashRestoreHandle) -> bool;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct AlwaysAvailableTrash;

impl TrashAvailability for AlwaysAvailableTrash {
    fn is_available(&self, _handle: &TrashRestoreHandle) -> bool {
        true
    }
}

impl TrashAvailability for fn(&TrashRestoreHandle) -> bool {
    fn is_available(&self, handle: &TrashRestoreHandle) -> bool {
        self(handle)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoApplyError {
    Tree(TreeError),
    UnsupportedAction(&'static str),
}

impl fmt::Display for UndoApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tree(error) => write!(formatter, "could not apply undo to the tree: {error}"),
            Self::UnsupportedAction(action) => {
                write!(
                    formatter,
                    "undo action '{action}' has no tree-only application"
                )
            }
        }
    }
}

impl std::error::Error for UndoApplyError {}

impl From<TreeError> for UndoApplyError {
    fn from(error: TreeError) -> Self {
        Self::Tree(error)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UndoValidationError {
    UnknownNode(NodeId),
    NotAFolder(NodeId),
    KindMismatch {
        node: NodeId,
        expected: NodeKind,
        actual: NodeKind,
    },
    NameMismatch {
        node: NodeId,
        expected: String,
        actual: String,
    },
    PathMismatch {
        node: NodeId,
        expected: String,
        actual: Option<String>,
    },
    ParentMismatch {
        node: NodeId,
        expected: Option<NodeId>,
        actual: Option<NodeId>,
    },
    OrderMismatch {
        parent: Option<NodeId>,
        expected: Vec<NodeId>,
        actual: Vec<NodeId>,
    },
    IndexMismatch {
        parent: Option<NodeId>,
        node: NodeId,
        expected: usize,
        actual: Option<usize>,
    },
    IndexOutOfBounds {
        parent: Option<NodeId>,
        index: usize,
        len: usize,
    },
    AnchorMismatch {
        node: NodeId,
        expected: Option<Point>,
        actual: Option<Point>,
    },
    NotEmpty(NodeId),
    PathOccupied(String),
    NodeStillPresent(NodeId),
    ContentRevisionMismatch {
        node: NodeId,
        expected: u64,
        actual: u64,
    },
    SubtreeMismatch {
        node: NodeId,
    },
    InvalidOrder {
        parent: Option<NodeId>,
    },
    MissingContainer(Option<NodeId>),
    MissingOrder(Option<NodeId>),
    MissingOrderIndex(NodeId),
    MissingSnapshotRoot(NodeId),
    EmptyRecord,
    TrashNotRestorable,
    MissingTrashHandle(String),
    TrashUnavailable(String),
    SourceOrderMismatch {
        parent: Option<NodeId>,
        node: NodeId,
    },
}

impl fmt::Display for UndoValidationError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownNode(node) => write!(formatter, "node {node} no longer exists"),
            Self::NotAFolder(node) => write!(formatter, "node {node} is not a folder"),
            Self::KindMismatch {
                node,
                expected,
                actual,
            } => write!(
                formatter,
                "node {node} has kind {actual:?}, expected {expected:?}"
            ),
            Self::NameMismatch {
                node,
                expected,
                actual,
            } => write!(
                formatter,
                "node {node} is named '{actual}', expected '{expected}'"
            ),
            Self::PathMismatch {
                node,
                expected,
                actual,
            } => write!(
                formatter,
                "node {node} has path {actual:?}, expected '{expected}'"
            ),
            Self::ParentMismatch {
                node,
                expected,
                actual,
            } => write!(
                formatter,
                "node {node} has parent {actual:?}, expected {expected:?}"
            ),
            Self::OrderMismatch {
                parent,
                expected,
                actual,
            } => write!(
                formatter,
                "child order for {parent:?} is {actual:?}, expected {expected:?}"
            ),
            Self::IndexMismatch {
                parent,
                node,
                expected,
                actual,
            } => write!(
                formatter,
                "node {node} is at index {actual:?} in {parent:?}, expected {expected}"
            ),
            Self::IndexOutOfBounds { parent, index, len } => write!(
                formatter,
                "index {index} is out of bounds for {parent:?} with {len} entries"
            ),
            Self::AnchorMismatch {
                node,
                expected,
                actual,
            } => write!(
                formatter,
                "node {node} has anchor {actual:?}, expected {expected:?}"
            ),
            Self::NotEmpty(node) => write!(formatter, "folder {node} is not empty"),
            Self::PathOccupied(path) => write!(formatter, "path '{path}' is occupied"),
            Self::NodeStillPresent(node) => write!(formatter, "node {node} still exists"),
            Self::ContentRevisionMismatch {
                node,
                expected,
                actual,
            } => write!(
                formatter,
                "node {node} has content revision {actual}, expected {expected}"
            ),
            Self::SubtreeMismatch { node } => {
                write!(formatter, "subtree for node {node} changed")
            }
            Self::InvalidOrder { parent } => {
                write!(formatter, "invalid ordered child set for {parent:?}")
            }
            Self::MissingContainer(parent) => {
                write!(formatter, "ordered container {parent:?} is missing")
            }
            Self::MissingOrder(parent) => {
                write!(formatter, "no order snapshot for container {parent:?}")
            }
            Self::MissingOrderIndex(node) => {
                write!(formatter, "node {node} has no recorded order index")
            }
            Self::MissingSnapshotRoot(node) => {
                write!(formatter, "subtree snapshot for {node} has no root node")
            }
            Self::EmptyRecord => formatter.write_str("undo record has no entries"),
            Self::TrashNotRestorable => {
                formatter.write_str("trash entry could not be identified for restore")
            }
            Self::MissingTrashHandle(path) => {
                write!(formatter, "no trash handle recorded for '{path}'")
            }
            Self::TrashUnavailable(path) => {
                write!(
                    formatter,
                    "trashed entry for '{path}' is no longer available"
                )
            }
            Self::SourceOrderMismatch { parent, node } => write!(
                formatter,
                "node {node} is not at its recorded source position in {parent:?}"
            ),
        }
    }
}

impl std::error::Error for UndoValidationError {}

#[derive(Clone, Debug, PartialEq)]
pub enum UndoError {
    EmptyStack,
    Validation(UndoValidationError),
}

impl fmt::Display for UndoError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyStack => formatter.write_str("there is nothing to undo"),
            Self::Validation(error) => write!(formatter, "undo refused: {error}"),
        }
    }
}

impl std::error::Error for UndoError {}

impl From<UndoValidationError> for UndoError {
    fn from(error: UndoValidationError) -> Self {
        Self::Validation(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeExpectation {
    pub node: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub relative_path: String,
    pub parent: Option<NodeId>,
}

impl NodeExpectation {
    pub fn capture(tree: &WorkspaceTree, node: NodeId) -> Option<Self> {
        let data = tree.node(node)?;
        Some(Self {
            node,
            kind: data.kind,
            name: data.name.clone(),
            relative_path: data.relative_path.clone(),
            parent: data.parent,
        })
    }

    pub fn validate(&self, tree: &WorkspaceTree) -> Result<(), UndoValidationError> {
        validate_node_fields(
            tree,
            self.node,
            self.kind,
            &self.name,
            &self.relative_path,
            self.parent,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeSnapshot {
    pub node: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub relative_path: String,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub content_revision: u64,
}

impl NodeSnapshot {
    pub fn capture(tree: &WorkspaceTree, node: NodeId) -> Option<Self> {
        let data = tree.node(node)?;
        Some(Self {
            node,
            kind: data.kind,
            name: data.name.clone(),
            relative_path: data.relative_path.clone(),
            parent: data.parent,
            children: data.children.clone(),
            content_revision: data.content_revision,
        })
    }

    pub fn capture_subtree(tree: &WorkspaceTree, root: NodeId) -> Option<Vec<Self>> {
        if !tree.contains(root) {
            return None;
        }
        let mut snapshots = Vec::new();
        for node in tree.subtree_node_ids(root) {
            snapshots.push(Self::capture(tree, node)?);
        }
        Some(snapshots)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContainerOrder {
    pub parent: Option<NodeId>,
    pub order: Vec<NodeId>,
}

impl ContainerOrder {
    pub fn capture(tree: &WorkspaceTree, parent: Option<NodeId>) -> Option<Self> {
        let order = container_order(tree, parent)?;
        Some(Self { parent, order })
    }

    pub fn validate(&self, tree: &WorkspaceTree) -> Result<(), UndoValidationError> {
        let actual = container_order_checked(tree, self.parent)?;
        if actual != self.order {
            return Err(UndoValidationError::OrderMismatch {
                parent: self.parent,
                expected: self.order.clone(),
                actual,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnchorSnapshot {
    pub root: NodeId,
    pub anchor: Option<Point>,
}

impl AnchorSnapshot {
    pub fn capture(tree: &WorkspaceTree, root: NodeId) -> Option<Self> {
        tree.node(root)?;
        Some(Self {
            root,
            anchor: tree.anchor(root),
        })
    }

    pub fn validate(&self, tree: &WorkspaceTree) -> Result<(), UndoValidationError> {
        if !tree.contains(self.root) {
            return Err(UndoValidationError::UnknownNode(self.root));
        }
        let actual = tree.anchor(self.root);
        if actual != self.anchor {
            return Err(UndoValidationError::AnchorMismatch {
                node: self.root,
                expected: self.anchor,
                actual,
            });
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateFolderRecord {
    pub node: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub relative_path: String,
    pub parent: Option<NodeId>,
    pub insertion_index: usize,
    pub root_anchor: Option<Point>,
    pub order_after: Vec<NodeId>,
}

impl CreateFolderRecord {
    pub fn capture(tree: &WorkspaceTree, node: NodeId) -> Option<Self> {
        let data = tree.node(node)?;
        if data.kind != NodeKind::Folder {
            return None;
        }
        let parent = data.parent;
        let order_after = container_order(tree, parent)?;
        let insertion_index = order_after.iter().position(|&child| child == node)?;
        Some(Self {
            node,
            kind: data.kind,
            name: data.name.clone(),
            relative_path: data.relative_path.clone(),
            parent,
            insertion_index,
            root_anchor: tree.anchor(node),
            order_after,
        })
    }

    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        _trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        if self.kind != NodeKind::Folder {
            return Err(UndoValidationError::KindMismatch {
                node: self.node,
                expected: NodeKind::Folder,
                actual: self.kind,
            });
        }
        validate_node_fields(
            tree,
            self.node,
            self.kind,
            &self.name,
            &self.relative_path,
            self.parent,
        )?;
        let data = tree
            .node(self.node)
            .ok_or(UndoValidationError::UnknownNode(self.node))?;
        if !data.children.is_empty() {
            return Err(UndoValidationError::NotEmpty(self.node));
        }
        validate_order(tree, self.parent, &self.order_after)?;
        let actual_index = index_in_container(tree, self.parent, self.node);
        if actual_index != Some(self.insertion_index) {
            return Err(UndoValidationError::IndexMismatch {
                parent: self.parent,
                node: self.node,
                expected: self.insertion_index,
                actual: actual_index,
            });
        }
        let actual_anchor = tree.anchor(self.node);
        if actual_anchor != self.root_anchor {
            return Err(UndoValidationError::AnchorMismatch {
                node: self.node,
                expected: self.root_anchor,
                actual: actual_anchor,
            });
        }
        Ok(())
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        self.validate(tree, trash)?;
        Ok(UndoPlan {
            actions: vec![UndoAction::Trash(TrashAction {
                entries: vec![TrashActionEntry {
                    node: self.node,
                    kind: self.kind,
                    relative_path: self.relative_path.clone(),
                }],
            })],
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenameRecord {
    pub node: NodeId,
    pub kind: NodeKind,
    pub parent: Option<NodeId>,
    pub old_name: String,
    pub new_name: String,
    pub old_path: String,
    pub new_path: String,
    pub index: usize,
    pub order_after: Vec<NodeId>,
}

impl RenameRecord {
    pub fn capture(
        tree: &WorkspaceTree,
        node: NodeId,
        old_name: impl Into<String>,
    ) -> Option<Self> {
        let old_name = old_name.into();
        let data = tree.node(node)?;
        let parent = data.parent;
        let old_path = match parent {
            Some(parent_id) => {
                let parent_node = tree.node(parent_id)?;
                format!("{}/{}", parent_node.relative_path, old_name)
            }
            None => old_name.clone(),
        };
        let order_after = container_order(tree, parent)?;
        let index = order_after.iter().position(|&child| child == node)?;
        Some(Self {
            node,
            kind: data.kind,
            parent,
            old_name,
            new_name: data.name.clone(),
            old_path,
            new_path: data.relative_path.clone(),
            index,
            order_after,
        })
    }

    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        _trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        validate_node_fields(
            tree,
            self.node,
            self.kind,
            &self.new_name,
            &self.new_path,
            self.parent,
        )?;
        validate_order(tree, self.parent, &self.order_after)?;
        let actual_index = index_in_container(tree, self.parent, self.node);
        if actual_index != Some(self.index) {
            return Err(UndoValidationError::IndexMismatch {
                parent: self.parent,
                node: self.node,
                expected: self.index,
                actual: actual_index,
            });
        }
        if self.old_path != self.new_path && tree.node_by_path(&self.old_path).is_some() {
            return Err(UndoValidationError::PathOccupied(self.old_path.clone()));
        }
        Ok(())
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        self.validate(tree, trash)?;
        Ok(UndoPlan {
            actions: vec![UndoAction::Move(MoveAction {
                node: self.node,
                kind: self.kind,
                name: self.old_name.clone(),
                from_path: self.new_path.clone(),
                to_path: self.old_path.clone(),
                from_parent: self.parent,
                to_parent: self.parent,
                to_index: self.index,
            })],
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreatedEntry {
    pub node: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub relative_path: String,
    pub parent: Option<NodeId>,
    pub insertion_index: usize,
    pub root_anchor: Option<Point>,
    pub subtree: Vec<NodeSnapshot>,
}

impl CreatedEntry {
    fn validate(
        &self,
        tree: &WorkspaceTree,
        target_parent: Option<NodeId>,
    ) -> Result<(), UndoValidationError> {
        validate_node_fields(
            tree,
            self.node,
            self.kind,
            &self.name,
            &self.relative_path,
            target_parent,
        )?;
        let container = container_order_checked(tree, target_parent)?;
        let actual_index = container.iter().position(|&child| child == self.node);
        if actual_index != Some(self.insertion_index) {
            return Err(UndoValidationError::IndexMismatch {
                parent: target_parent,
                node: self.node,
                expected: self.insertion_index,
                actual: actual_index,
            });
        }
        let actual_anchor = tree.anchor(self.node);
        if actual_anchor != self.root_anchor {
            return Err(UndoValidationError::AnchorMismatch {
                node: self.node,
                expected: self.root_anchor,
                actual: actual_anchor,
            });
        }
        validate_subtree_snapshot(tree, self.node, &self.subtree)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CreateEntriesRecord {
    pub target_parent: Option<NodeId>,
    pub entries: Vec<CreatedEntry>,
    pub order_before: Vec<NodeId>,
    pub order_after: Vec<NodeId>,
}

impl CreateEntriesRecord {
    pub fn capture(
        tree: &WorkspaceTree,
        target_parent: Option<NodeId>,
        roots: &[NodeId],
        order_before: Vec<NodeId>,
    ) -> Option<Self> {
        if roots.is_empty() {
            return None;
        }
        let order_after = container_order(tree, target_parent)?;
        let mut entries = Vec::with_capacity(roots.len());
        for &root in roots {
            let data = tree.node(root)?;
            if data.parent != target_parent {
                return None;
            }
            let insertion_index = order_after.iter().position(|&child| child == root)?;
            let subtree = NodeSnapshot::capture_subtree(tree, root)?;
            entries.push(CreatedEntry {
                node: root,
                kind: data.kind,
                name: data.name.clone(),
                relative_path: data.relative_path.clone(),
                parent: target_parent,
                insertion_index,
                root_anchor: tree.anchor(root),
                subtree,
            });
        }
        Some(Self {
            target_parent,
            entries,
            order_before,
            order_after,
        })
    }

    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        _trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        if self.entries.is_empty() {
            return Err(UndoValidationError::EmptyRecord);
        }
        validate_order(tree, self.target_parent, &self.order_after)?;
        for entry in &self.entries {
            if entry.parent != self.target_parent {
                return Err(UndoValidationError::ParentMismatch {
                    node: entry.node,
                    expected: self.target_parent,
                    actual: entry.parent,
                });
            }
            entry.validate(tree, self.target_parent)?;
        }
        Ok(())
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        self.validate(tree, trash)?;
        Ok(UndoPlan {
            actions: vec![UndoAction::Trash(TrashAction {
                entries: self
                    .entries
                    .iter()
                    .map(|entry| TrashActionEntry {
                        node: entry.node,
                        kind: entry.kind,
                        relative_path: entry.relative_path.clone(),
                    })
                    .collect(),
            })],
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrashedEntry {
    pub subtree: RemovedSubtree,
    pub trash_handle: Option<TrashRestoreHandle>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TrashRecord {
    pub entries: Vec<TrashedEntry>,
    pub restorable: bool,
    pub remaining_orders: Vec<ContainerOrder>,
    pub restore_orders: Vec<ContainerOrder>,
}

impl TrashRecord {
    pub fn capture(
        tree_after: &WorkspaceTree,
        removed: Vec<RemovedSubtree>,
        trash_handles: Vec<Option<TrashRestoreHandle>>,
        restorable: bool,
    ) -> Option<Self> {
        if removed.is_empty() || removed.len() != trash_handles.len() {
            return None;
        }
        let mut parents: Vec<Option<NodeId>> = Vec::new();
        for subtree in &removed {
            if !parents.contains(&subtree.parent) {
                parents.push(subtree.parent);
            }
        }
        let mut remaining_orders = Vec::with_capacity(parents.len());
        for &parent in &parents {
            remaining_orders.push(ContainerOrder::capture(tree_after, parent)?);
        }
        let mut entries: Vec<TrashedEntry> = removed
            .into_iter()
            .zip(trash_handles)
            .map(|(subtree, trash_handle)| TrashedEntry {
                subtree,
                trash_handle,
            })
            .collect();
        let mut restore_orders = Vec::with_capacity(parents.len());
        for &parent in &parents {
            let best_order = entries
                .iter()
                .filter(|entry| entry.subtree.parent == parent)
                .map(|entry| &entry.subtree.sibling_order_before)
                .max_by_key(|order| order.len())
                .cloned()?;
            restore_orders.push(ContainerOrder {
                parent,
                order: best_order,
            });
        }
        for entry in &mut entries {
            let restore_order = restore_orders
                .iter()
                .find(|order| order.parent == entry.subtree.parent)?;
            let index = restore_order
                .order
                .iter()
                .position(|&child| child == entry.subtree.root)?;
            entry.subtree.index = Some(index);
        }
        Some(Self {
            entries,
            restorable,
            remaining_orders,
            restore_orders,
        })
    }

    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        if self.entries.is_empty() {
            return Err(UndoValidationError::EmptyRecord);
        }
        if !self.restorable {
            return Err(UndoValidationError::TrashNotRestorable);
        }
        for order in &self.remaining_orders {
            order.validate(tree)?;
        }
        let mut seen_paths: HashSet<String> = HashSet::new();
        for entry in &self.entries {
            let root = entry
                .subtree
                .root_node()
                .ok_or(UndoValidationError::MissingSnapshotRoot(entry.subtree.root))?;
            let relative_path = root.relative_path.clone();
            if !seen_paths.insert(relative_path.clone()) {
                return Err(UndoValidationError::SubtreeMismatch {
                    node: entry.subtree.root,
                });
            }
            for snapshot in &entry.subtree.nodes {
                if tree.contains(snapshot.id) {
                    return Err(UndoValidationError::NodeStillPresent(snapshot.id));
                }
            }
            if tree.node_by_path(&relative_path).is_some() {
                return Err(UndoValidationError::PathOccupied(relative_path));
            }
            if let Some(parent_id) = entry.subtree.parent {
                let parent = tree
                    .node(parent_id)
                    .ok_or(UndoValidationError::UnknownNode(parent_id))?;
                if parent.kind != NodeKind::Folder {
                    return Err(UndoValidationError::NotAFolder(parent_id));
                }
            }
            let remaining = self
                .remaining_orders
                .iter()
                .find(|order| order.parent == entry.subtree.parent)
                .ok_or(UndoValidationError::MissingOrder(entry.subtree.parent))?;
            let restore_order = self
                .restore_orders
                .iter()
                .find(|order| order.parent == entry.subtree.parent)
                .ok_or(UndoValidationError::MissingOrder(entry.subtree.parent))?;
            if remaining
                .order
                .iter()
                .any(|child| !restore_order.order.contains(child))
            {
                return Err(UndoValidationError::InvalidOrder {
                    parent: entry.subtree.parent,
                });
            }
            let index = entry
                .subtree
                .index
                .ok_or(UndoValidationError::MissingOrderIndex(entry.subtree.root))?;
            if index >= restore_order.order.len() {
                return Err(UndoValidationError::IndexOutOfBounds {
                    parent: entry.subtree.parent,
                    index,
                    len: restore_order.order.len(),
                });
            }
            if restore_order.order.get(index) != Some(&entry.subtree.root) {
                return Err(UndoValidationError::IndexMismatch {
                    parent: entry.subtree.parent,
                    node: entry.subtree.root,
                    expected: index,
                    actual: restore_order
                        .order
                        .iter()
                        .position(|&child| child == entry.subtree.root),
                });
            }
            let handle = entry
                .trash_handle
                .as_ref()
                .ok_or_else(|| UndoValidationError::MissingTrashHandle(relative_path.clone()))?;
            if !trash.is_available(handle) {
                return Err(UndoValidationError::TrashUnavailable(relative_path));
            }
        }
        Ok(())
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        self.validate(tree, trash)?;
        let mut sorted: Vec<&TrashedEntry> = self.entries.iter().collect();
        sorted.sort_by_key(|entry| (entry.subtree.parent, entry.subtree.index));
        let mut entries = Vec::with_capacity(sorted.len());
        for entry in sorted {
            let root = entry
                .subtree
                .root_node()
                .ok_or(UndoValidationError::MissingSnapshotRoot(entry.subtree.root))?;
            let index = entry
                .subtree
                .index
                .ok_or(UndoValidationError::MissingOrderIndex(entry.subtree.root))?;
            let trash_handle = entry.trash_handle.clone().ok_or_else(|| {
                UndoValidationError::MissingTrashHandle(root.relative_path.clone())
            })?;
            entries.push(RestoreActionEntry {
                node: root.id,
                kind: root.kind,
                relative_path: root.relative_path.clone(),
                parent: entry.subtree.parent,
                index,
                anchor: entry.subtree.anchor,
                subtree: entry.subtree.clone(),
                trash: trash_handle,
            });
        }
        Ok(UndoPlan {
            actions: vec![UndoAction::Restore(RestoreAction { entries })],
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MovedEntry {
    pub node: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub source_parent: Option<NodeId>,
    pub source_index: usize,
    pub source_path: String,
    pub target_parent: Option<NodeId>,
    pub target_index: usize,
    pub target_path: String,
    pub old_anchor: Option<Point>,
    pub new_anchor: Option<Point>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct MoveEntriesRecord {
    pub entries: Vec<MovedEntry>,
    pub orders_before: Vec<ContainerOrder>,
    pub orders_after: Vec<ContainerOrder>,
    pub anchors_before: Vec<AnchorSnapshot>,
    pub anchors_after: Vec<AnchorSnapshot>,
}

impl MoveEntriesRecord {
    pub fn capture(
        tree_before: &WorkspaceTree,
        tree_after: &WorkspaceTree,
        moved_nodes: &[NodeId],
    ) -> Option<Self> {
        if moved_nodes.is_empty() {
            return None;
        }
        let mut entries = Vec::with_capacity(moved_nodes.len());
        let mut affected_parents: Vec<Option<NodeId>> = Vec::new();
        for &node in moved_nodes {
            let before = tree_before.node(node)?;
            let after = tree_after.node(node)?;
            let source_parent = before.parent;
            let target_parent = after.parent;
            let source_order = container_order(tree_before, source_parent)?;
            let target_order = container_order(tree_after, target_parent)?;
            let source_index = source_order.iter().position(|&child| child == node)?;
            let target_index = target_order.iter().position(|&child| child == node)?;
            entries.push(MovedEntry {
                node,
                kind: after.kind,
                name: after.name.clone(),
                source_parent,
                source_index,
                source_path: before.relative_path.clone(),
                target_parent,
                target_index,
                target_path: after.relative_path.clone(),
                old_anchor: tree_before.anchor(node),
                new_anchor: tree_after.anchor(node),
            });
            if !affected_parents.contains(&source_parent) {
                affected_parents.push(source_parent);
            }
            if !affected_parents.contains(&target_parent) {
                affected_parents.push(target_parent);
            }
        }
        let mut orders_before = Vec::with_capacity(affected_parents.len());
        let mut orders_after = Vec::with_capacity(affected_parents.len());
        for &parent in &affected_parents {
            orders_before.push(ContainerOrder::capture(tree_before, parent)?);
            orders_after.push(ContainerOrder::capture(tree_after, parent)?);
        }
        let anchors_before = moved_nodes
            .iter()
            .map(|&node| AnchorSnapshot::capture(tree_before, node))
            .collect::<Option<Vec<_>>>()?;
        let anchors_after = moved_nodes
            .iter()
            .map(|&node| AnchorSnapshot::capture(tree_after, node))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            entries,
            orders_before,
            orders_after,
            anchors_before,
            anchors_after,
        })
    }

    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        _trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        if self.entries.is_empty() {
            return Err(UndoValidationError::EmptyRecord);
        }
        for order in &self.orders_after {
            order.validate(tree)?;
        }
        for anchor in &self.anchors_after {
            anchor.validate(tree)?;
        }
        for order in &self.orders_before {
            container_order_checked(tree, order.parent)?;
        }
        for anchor in &self.anchors_before {
            if !tree.contains(anchor.root) {
                return Err(UndoValidationError::UnknownNode(anchor.root));
            }
        }
        for entry in &self.entries {
            validate_node_fields(
                tree,
                entry.node,
                entry.kind,
                &entry.name,
                &entry.target_path,
                entry.target_parent,
            )?;
            let target_order = container_order_checked(tree, entry.target_parent)?;
            let actual_index = target_order.iter().position(|&child| child == entry.node);
            if actual_index != Some(entry.target_index) {
                return Err(UndoValidationError::IndexMismatch {
                    parent: entry.target_parent,
                    node: entry.node,
                    expected: entry.target_index,
                    actual: actual_index,
                });
            }
            let actual_anchor = tree.anchor(entry.node);
            if actual_anchor != entry.new_anchor {
                return Err(UndoValidationError::AnchorMismatch {
                    node: entry.node,
                    expected: entry.new_anchor,
                    actual: actual_anchor,
                });
            }
            if let Some(parent_id) = entry.source_parent {
                let parent = tree
                    .node(parent_id)
                    .ok_or(UndoValidationError::UnknownNode(parent_id))?;
                if parent.kind != NodeKind::Folder {
                    return Err(UndoValidationError::NotAFolder(parent_id));
                }
            }
            let expected_source_path = match entry.source_parent {
                Some(parent_id) => {
                    let parent = tree
                        .node(parent_id)
                        .ok_or(UndoValidationError::UnknownNode(parent_id))?;
                    format!("{}/{}", parent.relative_path, entry.name)
                }
                None => entry.name.clone(),
            };
            if expected_source_path != entry.source_path {
                return Err(UndoValidationError::PathMismatch {
                    node: entry.node,
                    expected: entry.source_path.clone(),
                    actual: Some(expected_source_path),
                });
            }
            if entry.source_path != entry.target_path
                && tree.node_by_path(&entry.source_path).is_some()
            {
                return Err(UndoValidationError::PathOccupied(entry.source_path.clone()));
            }
            let before = self
                .orders_before
                .iter()
                .find(|order| order.parent == entry.source_parent)
                .ok_or(UndoValidationError::MissingOrder(entry.source_parent))?;
            if before.order.get(entry.source_index) != Some(&entry.node) {
                return Err(UndoValidationError::SourceOrderMismatch {
                    parent: entry.source_parent,
                    node: entry.node,
                });
            }
        }
        Ok(())
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        self.validate(tree, trash)?;
        let mut ordered: Vec<&MovedEntry> = self.entries.iter().collect();
        ordered.sort_by_key(|entry| (entry.source_parent, entry.source_index));
        let mut actions = Vec::new();
        for entry in ordered {
            actions.push(UndoAction::Move(MoveAction {
                node: entry.node,
                kind: entry.kind,
                name: entry.name.clone(),
                from_path: entry.target_path.clone(),
                to_path: entry.source_path.clone(),
                from_parent: entry.target_parent,
                to_parent: entry.source_parent,
                to_index: entry.source_index,
            }));
        }
        for order in &self.orders_before {
            actions.push(UndoAction::Reorder(ReorderAction {
                parent: order.parent,
                order: order.order.clone(),
            }));
        }
        for anchor in &self.anchors_before {
            actions.push(UndoAction::Anchor(AnchorAction {
                root: anchor.root,
                anchor: anchor.anchor,
            }));
        }
        Ok(UndoPlan { actions })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReorderRecord {
    pub folder: NodeId,
    pub folder_path: String,
    pub old_order: Vec<NodeId>,
    pub new_order: Vec<NodeId>,
    pub children_after: Vec<NodeExpectation>,
}

impl ReorderRecord {
    pub fn capture(
        tree: &WorkspaceTree,
        folder: NodeId,
        old_order: Vec<NodeId>,
        new_order: Vec<NodeId>,
    ) -> Option<Self> {
        let folder_node = tree.node(folder)?;
        if folder_node.kind != NodeKind::Folder {
            return None;
        }
        if tree.children(folder)? != new_order.as_slice() {
            return None;
        }
        let children_after = new_order
            .iter()
            .map(|&child| NodeExpectation::capture(tree, child))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            folder,
            folder_path: folder_node.relative_path.clone(),
            old_order,
            new_order,
            children_after,
        })
    }

    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        _trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        let folder_node = tree
            .node(self.folder)
            .ok_or(UndoValidationError::UnknownNode(self.folder))?;
        if folder_node.kind != NodeKind::Folder {
            return Err(UndoValidationError::KindMismatch {
                node: self.folder,
                expected: NodeKind::Folder,
                actual: folder_node.kind,
            });
        }
        if folder_node.relative_path != self.folder_path {
            return Err(UndoValidationError::PathMismatch {
                node: self.folder,
                expected: self.folder_path.clone(),
                actual: Some(folder_node.relative_path.clone()),
            });
        }
        if folder_node.children != self.new_order {
            return Err(UndoValidationError::OrderMismatch {
                parent: Some(self.folder),
                expected: self.new_order.clone(),
                actual: folder_node.children.clone(),
            });
        }
        if !is_permutation(&self.old_order, &self.new_order) {
            return Err(UndoValidationError::InvalidOrder {
                parent: Some(self.folder),
            });
        }
        if self.children_after.len() != self.new_order.len() {
            return Err(UndoValidationError::InvalidOrder {
                parent: Some(self.folder),
            });
        }
        for (expectation, expected_id) in self.children_after.iter().zip(&self.new_order) {
            if expectation.node != *expected_id || expectation.parent != Some(self.folder) {
                return Err(UndoValidationError::InvalidOrder {
                    parent: Some(self.folder),
                });
            }
            expectation.validate(tree)?;
        }
        Ok(())
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        self.validate(tree, trash)?;
        Ok(UndoPlan {
            actions: vec![UndoAction::Reorder(ReorderAction {
                parent: Some(self.folder),
                order: self.old_order.clone(),
            })],
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MoveAnchorRecord {
    pub structure: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub relative_path: String,
    pub old_anchor: Point,
    pub new_anchor: Point,
    pub top_level_order: Vec<NodeId>,
}

impl MoveAnchorRecord {
    pub fn capture(tree: &WorkspaceTree, structure: NodeId, old_anchor: Point) -> Option<Self> {
        let data = tree.node(structure)?;
        if data.parent.is_some() {
            return None;
        }
        let new_anchor = tree.anchor(structure)?;
        Some(Self {
            structure,
            kind: data.kind,
            name: data.name.clone(),
            relative_path: data.relative_path.clone(),
            old_anchor,
            new_anchor,
            top_level_order: tree.top_level_nodes().to_vec(),
        })
    }

    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        _trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        validate_node_fields(
            tree,
            self.structure,
            self.kind,
            &self.name,
            &self.relative_path,
            None,
        )?;
        validate_order(tree, None, &self.top_level_order)?;
        let actual_anchor = tree.anchor(self.structure);
        if actual_anchor != Some(self.new_anchor) {
            return Err(UndoValidationError::AnchorMismatch {
                node: self.structure,
                expected: Some(self.new_anchor),
                actual: actual_anchor,
            });
        }
        Ok(())
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        self.validate(tree, trash)?;
        Ok(UndoPlan {
            actions: vec![UndoAction::Anchor(AnchorAction {
                root: self.structure,
                anchor: Some(self.old_anchor),
            })],
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UndoRecord {
    CreateFolder(CreateFolderRecord),
    Rename(RenameRecord),
    Trash(TrashRecord),
    CreateEntries(CreateEntriesRecord),
    MoveEntries(MoveEntriesRecord),
    Reorder(ReorderRecord),
    MoveAnchor(MoveAnchorRecord),
}

impl UndoRecord {
    pub fn validate(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<(), UndoValidationError> {
        match self {
            Self::CreateFolder(record) => record.validate(tree, trash),
            Self::Rename(record) => record.validate(tree, trash),
            Self::Trash(record) => record.validate(tree, trash),
            Self::CreateEntries(record) => record.validate(tree, trash),
            Self::MoveEntries(record) => record.validate(tree, trash),
            Self::Reorder(record) => record.validate(tree, trash),
            Self::MoveAnchor(record) => record.validate(tree, trash),
        }
    }

    pub fn plan(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoValidationError> {
        match self {
            Self::CreateFolder(record) => record.plan(tree, trash),
            Self::Rename(record) => record.plan(tree, trash),
            Self::Trash(record) => record.plan(tree, trash),
            Self::CreateEntries(record) => record.plan(tree, trash),
            Self::MoveEntries(record) => record.plan(tree, trash),
            Self::Reorder(record) => record.plan(tree, trash),
            Self::MoveAnchor(record) => record.plan(tree, trash),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MoveAction {
    pub node: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub from_path: String,
    pub to_path: String,
    pub from_parent: Option<NodeId>,
    pub to_parent: Option<NodeId>,
    pub to_index: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CopyAction {
    pub from_path: String,
    pub to_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashActionEntry {
    pub node: NodeId,
    pub kind: NodeKind,
    pub relative_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashAction {
    pub entries: Vec<TrashActionEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RestoreActionEntry {
    pub node: NodeId,
    pub kind: NodeKind,
    pub relative_path: String,
    pub parent: Option<NodeId>,
    pub index: usize,
    pub anchor: Option<Point>,
    pub subtree: RemovedSubtree,
    pub trash: TrashRestoreHandle,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RestoreAction {
    pub entries: Vec<RestoreActionEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReorderAction {
    pub parent: Option<NodeId>,
    pub order: Vec<NodeId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AnchorAction {
    pub root: NodeId,
    pub anchor: Option<Point>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UndoAction {
    Move(MoveAction),
    Copy(CopyAction),
    Trash(TrashAction),
    Restore(RestoreAction),
    Reorder(ReorderAction),
    Anchor(AnchorAction),
}

#[derive(Clone, Debug, PartialEq)]
pub struct UndoPlan {
    pub actions: Vec<UndoAction>,
}

impl UndoPlan {
    pub fn new(actions: Vec<UndoAction>) -> Self {
        Self { actions }
    }

    pub fn actions(&self) -> &[UndoAction] {
        &self.actions
    }

    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }

    pub fn apply_to_tree(&self, tree: &mut WorkspaceTree) -> Result<(), UndoApplyError> {
        for action in &self.actions {
            match action {
                UndoAction::Move(action) => apply_move(tree, action)?,
                UndoAction::Copy(_) => {
                    return Err(UndoApplyError::UnsupportedAction("copy"));
                }
                UndoAction::Trash(action) => {
                    for entry in &action.entries {
                        tree.remove_subtree(entry.node)
                            .ok_or(UndoApplyError::Tree(TreeError::UnknownNode(entry.node)))?;
                    }
                }
                UndoAction::Restore(action) => {
                    let mut ordered: Vec<&RestoreActionEntry> = action.entries.iter().collect();
                    ordered.sort_by_key(|entry| (entry.subtree.parent, entry.index));
                    for entry in ordered {
                        let mut subtree = entry.subtree.clone();
                        subtree.index = Some(entry.index);
                        tree.restore_subtree(subtree)?;
                    }
                }
                UndoAction::Reorder(action) => {
                    tree.set_child_order(action.parent, &action.order)?;
                }
                UndoAction::Anchor(action) => {
                    if !tree.contains(action.root) {
                        return Err(UndoApplyError::Tree(TreeError::UnknownNode(action.root)));
                    }
                    if let Some(anchor) = action.anchor {
                        tree.set_anchor(action.root, anchor)?;
                    } else {
                        tree.remove_anchor(action.root);
                    }
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct UndoStack {
    records: Vec<UndoRecord>,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn clear(&mut self) {
        self.records.clear();
    }

    pub fn push(&mut self, record: UndoRecord) {
        self.records.push(record);
    }

    pub fn peek(&self) -> Option<&UndoRecord> {
        self.records.last()
    }

    pub fn records(&self) -> &[UndoRecord] {
        &self.records
    }

    pub fn prepare_undo(
        &self,
        tree: &WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> Result<UndoPlan, UndoError> {
        let record = self.records.last().ok_or(UndoError::EmptyStack)?;
        record.plan(tree, trash).map_err(UndoError::Validation)
    }

    pub fn commit_successful_undo(&mut self) -> Option<UndoRecord> {
        self.records.pop()
    }
}

fn validate_node_fields(
    tree: &WorkspaceTree,
    node_id: NodeId,
    kind: NodeKind,
    name: &str,
    relative_path: &str,
    parent: Option<NodeId>,
) -> Result<(), UndoValidationError> {
    let node = tree
        .node(node_id)
        .ok_or(UndoValidationError::UnknownNode(node_id))?;
    if node.kind != kind {
        return Err(UndoValidationError::KindMismatch {
            node: node_id,
            expected: kind,
            actual: node.kind,
        });
    }
    if node.name != name {
        return Err(UndoValidationError::NameMismatch {
            node: node_id,
            expected: name.to_string(),
            actual: node.name.clone(),
        });
    }
    if node.relative_path != relative_path {
        return Err(UndoValidationError::PathMismatch {
            node: node_id,
            expected: relative_path.to_string(),
            actual: Some(node.relative_path.clone()),
        });
    }
    if node.parent != parent {
        return Err(UndoValidationError::ParentMismatch {
            node: node_id,
            expected: parent,
            actual: node.parent,
        });
    }
    Ok(())
}

fn validate_subtree_snapshot(
    tree: &WorkspaceTree,
    root: NodeId,
    snapshots: &[NodeSnapshot],
) -> Result<(), UndoValidationError> {
    let Some(first) = snapshots.first() else {
        return Err(UndoValidationError::SubtreeMismatch { node: root });
    };
    if first.node != root {
        return Err(UndoValidationError::SubtreeMismatch { node: root });
    }
    for snapshot in snapshots {
        let node = tree
            .node(snapshot.node)
            .ok_or(UndoValidationError::UnknownNode(snapshot.node))?;
        if node.kind != snapshot.kind {
            return Err(UndoValidationError::KindMismatch {
                node: snapshot.node,
                expected: snapshot.kind,
                actual: node.kind,
            });
        }
        if node.name != snapshot.name {
            return Err(UndoValidationError::NameMismatch {
                node: snapshot.node,
                expected: snapshot.name.clone(),
                actual: node.name.clone(),
            });
        }
        if node.relative_path != snapshot.relative_path {
            return Err(UndoValidationError::PathMismatch {
                node: snapshot.node,
                expected: snapshot.relative_path.clone(),
                actual: Some(node.relative_path.clone()),
            });
        }
        if node.parent != snapshot.parent {
            return Err(UndoValidationError::ParentMismatch {
                node: snapshot.node,
                expected: snapshot.parent,
                actual: node.parent,
            });
        }
        if node.children != snapshot.children {
            return Err(UndoValidationError::OrderMismatch {
                parent: Some(snapshot.node),
                expected: snapshot.children.clone(),
                actual: node.children.clone(),
            });
        }
        if node.content_revision != snapshot.content_revision {
            return Err(UndoValidationError::ContentRevisionMismatch {
                node: snapshot.node,
                expected: snapshot.content_revision,
                actual: node.content_revision,
            });
        }
    }
    let expected_ids: Vec<NodeId> = snapshots.iter().map(|snapshot| snapshot.node).collect();
    let actual_ids = tree.subtree_node_ids(root);
    if actual_ids != expected_ids {
        return Err(UndoValidationError::SubtreeMismatch { node: root });
    }
    Ok(())
}

fn container_order(tree: &WorkspaceTree, parent: Option<NodeId>) -> Option<Vec<NodeId>> {
    match parent {
        Some(parent_id) => {
            let node = tree.node(parent_id)?;
            if node.kind != NodeKind::Folder {
                return None;
            }
            Some(node.children.clone())
        }
        None => Some(tree.top_level_nodes().to_vec()),
    }
}

fn container_order_checked(
    tree: &WorkspaceTree,
    parent: Option<NodeId>,
) -> Result<Vec<NodeId>, UndoValidationError> {
    match parent {
        Some(parent_id) => {
            let node = tree
                .node(parent_id)
                .ok_or(UndoValidationError::UnknownNode(parent_id))?;
            if node.kind != NodeKind::Folder {
                return Err(UndoValidationError::NotAFolder(parent_id));
            }
            Ok(node.children.clone())
        }
        None => Ok(tree.top_level_nodes().to_vec()),
    }
}

fn validate_order(
    tree: &WorkspaceTree,
    parent: Option<NodeId>,
    expected: &[NodeId],
) -> Result<(), UndoValidationError> {
    let actual = container_order_checked(tree, parent)?;
    if actual != expected {
        return Err(UndoValidationError::OrderMismatch {
            parent,
            expected: expected.to_vec(),
            actual,
        });
    }
    Ok(())
}

fn index_in_container(tree: &WorkspaceTree, parent: Option<NodeId>, node: NodeId) -> Option<usize> {
    match parent {
        Some(parent_id) => tree
            .children(parent_id)
            .and_then(|children| children.iter().position(|&child| child == node)),
        None => tree
            .top_level_nodes()
            .iter()
            .position(|&child| child == node),
    }
}

fn is_permutation(first: &[NodeId], second: &[NodeId]) -> bool {
    if first.len() != second.len() {
        return false;
    }
    let mut seen = HashSet::with_capacity(first.len());
    for id in first {
        if !second.contains(id) || !seen.insert(*id) {
            return false;
        }
    }
    true
}

fn apply_move(tree: &mut WorkspaceTree, action: &MoveAction) -> Result<(), UndoApplyError> {
    let node = tree
        .node(action.node)
        .ok_or(UndoApplyError::Tree(TreeError::UnknownNode(action.node)))?;
    if node.name != action.name {
        tree.rename_node(action.node, &action.name)?;
    }
    let current_parent = tree.parent(action.node);
    if current_parent != action.to_parent {
        tree.reparent(action.node, action.to_parent, Some(action.to_index))?;
    } else {
        let current_index = index_in_container(tree, action.to_parent, action.node);
        if current_index != Some(action.to_index) {
            tree.reorder_child(action.to_parent, action.node, action.to_index)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::Folder, name, parent, 0).unwrap()
    }

    fn file(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>, revision: u64) -> NodeId {
        tree.insert_node(NodeKind::File, name, parent, revision)
            .unwrap()
    }

    fn trash_handle(relative_path: &str) -> TrashRestoreHandle {
        TrashRestoreHandle {
            original_path: PathBuf::from(format!("/workspace/{relative_path}")),
            trash_path: PathBuf::from(format!("/trash/{relative_path}")),
            info_path: Some(PathBuf::from(format!("/trash/{relative_path}.trashinfo"))),
        }
    }

    fn apply_top(
        stack: &mut UndoStack,
        tree: &mut WorkspaceTree,
        trash: &dyn TrashAvailability,
    ) -> UndoRecord {
        let plan = stack.prepare_undo(tree, trash).unwrap();
        plan.apply_to_tree(tree).unwrap();
        stack.commit_successful_undo().unwrap()
    }

    #[test]
    fn create_folder_record_validates_state_and_plans_trash() {
        let mut tree = WorkspaceTree::new();
        let existing = file(&mut tree, "existing.txt", None, 1);
        let created = folder(&mut tree, "New Folder", None);
        tree.set_anchor(created, Point::new(10.0, 20.0)).unwrap();
        let record = CreateFolderRecord::capture(&tree, created).unwrap();

        record.validate(&tree, &AlwaysAvailableTrash).unwrap();
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        match plan.actions() {
            [UndoAction::Trash(action)] => {
                assert_eq!(action.entries.len(), 1);
                assert_eq!(action.entries[0].node, created);
                assert_eq!(action.entries[0].relative_path, "New Folder");
            }
            other => panic!("unexpected actions: {other:?}"),
        }

        let mut wrong = record.clone();
        wrong.node = NodeId::new(9999);
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::UnknownNode(_))
        ));
        wrong = record.clone();
        wrong.name = "Other".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::NameMismatch { .. })
        ));
        wrong = record.clone();
        wrong.relative_path = "Other".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));
        wrong = record.clone();
        wrong.parent = Some(existing);
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::ParentMismatch { .. })
        ));
        wrong = record.clone();
        wrong.order_after = vec![existing, created];
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));
        wrong = record.clone();
        wrong.root_anchor = Some(Point::new(0.0, 0.0));
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::AnchorMismatch { .. })
        ));
        wrong = record.clone();
        wrong.kind = NodeKind::File;
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::KindMismatch { .. })
        ));

        let child = file(&mut tree, "inside.txt", Some(created), 1);
        assert_eq!(
            record.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::NotEmpty(created))
        );
        tree.remove_subtree(child).unwrap();

        let extra = folder(&mut tree, "Aaa", None);
        assert!(matches!(
            record.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
                | Err(UndoValidationError::IndexMismatch { .. })
        ));
        tree.remove_subtree(extra).unwrap();

        let mut stack = UndoStack::new();
        stack.push(UndoRecord::CreateFolder(record));
        let popped = apply_top(&mut stack, &mut tree, &AlwaysAvailableTrash);
        assert!(matches!(popped, UndoRecord::CreateFolder(_)));
        assert!(!tree.contains(created));
        assert!(tree.contains(existing));
        assert!(stack.is_empty());
    }

    #[test]
    fn rename_record_validates_state_and_plans_move() {
        let mut tree = WorkspaceTree::new();
        let parent = folder(&mut tree, "docs", None);
        let node = file(&mut tree, "draft.txt", Some(parent), 2);
        tree.rename_node(node, "final.txt").unwrap();
        let record = RenameRecord::capture(&tree, node, "draft.txt").unwrap();

        record.validate(&tree, &AlwaysAvailableTrash).unwrap();
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        match plan.actions() {
            [UndoAction::Move(action)] => {
                assert_eq!(action.from_path, "docs/final.txt");
                assert_eq!(action.to_path, "docs/draft.txt");
                assert_eq!(action.name, "draft.txt");
            }
            other => panic!("unexpected actions: {other:?}"),
        }

        let mut wrong = record.clone();
        wrong.node = NodeId::new(9999);
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::UnknownNode(_))
        ));
        wrong = record.clone();
        wrong.new_name = "other.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::NameMismatch { .. })
        ));
        wrong = record.clone();
        wrong.new_path = "docs/other.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));
        wrong = record.clone();
        wrong.parent = None;
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::ParentMismatch { .. })
        ));
        wrong = record.clone();
        wrong.order_after = Vec::new();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));
        wrong = record.clone();
        wrong.kind = NodeKind::Folder;
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::KindMismatch { .. })
        ));

        plan.apply_to_tree(&mut tree).unwrap();
        assert_eq!(tree.node(node).unwrap().name, "draft.txt");
        assert_eq!(tree.path_of(node), Some("docs/draft.txt"));
    }

    #[test]
    fn create_entries_record_validates_created_subtrees_and_plans_trash() {
        let mut tree = WorkspaceTree::new();
        let existing = file(&mut tree, "existing.txt", None, 1);
        let created_file = file(&mut tree, "copy.txt", None, 4);
        let record =
            CreateEntriesRecord::capture(&tree, None, &[created_file], vec![existing]).unwrap();

        record.validate(&tree, &AlwaysAvailableTrash).unwrap();
        assert_eq!(record.order_after, vec![created_file, existing]);
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        match plan.actions() {
            [UndoAction::Trash(action)] => {
                assert_eq!(action.entries.len(), 1);
                assert_eq!(action.entries[0].node, created_file);
            }
            other => panic!("unexpected actions: {other:?}"),
        }

        let mut wrong = record.clone();
        wrong.entries[0].node = NodeId::new(9999);
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::UnknownNode(_))
        ));
        wrong = record.clone();
        wrong.entries[0].name = "other.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::NameMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].relative_path = "other.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].parent = Some(existing);
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::ParentMismatch { .. })
        ));
        wrong = record.clone();
        wrong.order_after = vec![existing];
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].kind = NodeKind::Folder;
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::KindMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].root_anchor = Some(Point::new(1.0, 2.0));
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::AnchorMismatch { .. })
        ));

        let mut edited_tree = tree.clone();
        edited_tree.advance_content_revision(created_file).unwrap();
        assert!(matches!(
            record.validate(&edited_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::ContentRevisionMismatch { .. })
        ));

        let mut copied_tree = WorkspaceTree::new();
        let copied_folder = folder(&mut copied_tree, "copied", None);
        let copied_child = file(&mut copied_tree, "inside.txt", Some(copied_folder), 1);
        let folder_record =
            CreateEntriesRecord::capture(&copied_tree, None, &[copied_folder], Vec::new()).unwrap();
        copied_tree.remove_subtree(copied_child).unwrap();
        assert!(matches!(
            folder_record.validate(&copied_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::UnknownNode(_))
                | Err(UndoValidationError::SubtreeMismatch { .. })
                | Err(UndoValidationError::OrderMismatch { .. })
        ));

        plan.apply_to_tree(&mut tree).unwrap();
        assert!(!tree.contains(created_file));
        assert_eq!(tree.top_level_nodes(), &[existing]);
    }

    #[test]
    fn trash_record_validates_state_checks_availability_and_plans_restore() {
        let mut tree = WorkspaceTree::new();
        let dir = folder(&mut tree, "dir", None);
        let first = file(&mut tree, "a.txt", Some(dir), 3);
        let second = file(&mut tree, "b.txt", Some(dir), 1);
        let removed = tree.remove_subtree(first).unwrap();
        let handle = trash_handle("dir/a.txt");
        let record =
            TrashRecord::capture(&tree, vec![removed], vec![Some(handle.clone())], true).unwrap();

        record.validate(&tree, &AlwaysAvailableTrash).unwrap();
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        match plan.actions() {
            [UndoAction::Restore(action)] => {
                assert_eq!(action.entries.len(), 1);
                assert_eq!(action.entries[0].node, first);
                assert_eq!(action.entries[0].relative_path, "dir/a.txt");
                assert_eq!(action.entries[0].trash, handle);
            }
            other => panic!("unexpected actions: {other:?}"),
        }

        let mut wrong = record.clone();
        wrong.restorable = false;
        assert_eq!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::TrashNotRestorable)
        );
        let unavailable: fn(&TrashRestoreHandle) -> bool = |_| false;
        assert_eq!(
            record.validate(&tree, &unavailable),
            Err(UndoValidationError::TrashUnavailable(
                "dir/a.txt".to_string()
            ))
        );
        wrong = record.clone();
        wrong.entries[0].trash_handle = None;
        assert_eq!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::MissingTrashHandle(
                "dir/a.txt".to_string()
            ))
        );
        wrong = record.clone();
        let mut present_tree = tree.clone();
        present_tree
            .restore_subtree(record.entries[0].subtree.clone())
            .unwrap();
        wrong.remaining_orders[0].order = vec![first, second];
        assert_eq!(
            wrong.validate(&present_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::NodeStillPresent(first))
        );

        let mut external_tree = tree.clone();
        file(&mut external_tree, "c.txt", Some(dir), 1);
        assert!(matches!(
            record.validate(&external_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));

        let mut restored_tree = tree.clone();
        plan.apply_to_tree(&mut restored_tree).unwrap();
        assert_eq!(restored_tree.children(dir).unwrap(), &[first, second]);
        assert_eq!(restored_tree.path_of(first), Some("dir/a.txt"));
        assert_eq!(restored_tree.node(first).unwrap().content_revision, 3);

        let mut folder_tree = WorkspaceTree::new();
        let box_id = folder(&mut folder_tree, "box", None);
        folder_tree
            .set_anchor(box_id, Point::new(33.0, 44.0))
            .unwrap();
        folder_tree.set_expanded(box_id, true).unwrap();
        let leaf = file(&mut folder_tree, "leaf.txt", Some(box_id), 2);
        let removed_box = folder_tree.remove_subtree(box_id).unwrap();
        let box_record = TrashRecord::capture(
            &folder_tree,
            vec![removed_box],
            vec![Some(trash_handle("box"))],
            true,
        )
        .unwrap();
        let box_plan = box_record
            .plan(&folder_tree, &AlwaysAvailableTrash)
            .unwrap();
        box_plan.apply_to_tree(&mut folder_tree).unwrap();
        assert_eq!(folder_tree.node_by_path("box"), Some(box_id));
        assert_eq!(folder_tree.anchor(box_id), Some(Point::new(33.0, 44.0)));
        assert!(folder_tree.is_expanded(box_id));
        assert_eq!(folder_tree.path_of(leaf), Some("box/leaf.txt"));
    }

    #[test]
    fn trash_record_restores_multiple_entries_in_original_order() {
        let mut tree = WorkspaceTree::new();
        let dir = folder(&mut tree, "dir", None);
        let first = file(&mut tree, "a.txt", Some(dir), 1);
        let second = file(&mut tree, "b.txt", Some(dir), 1);
        let third = file(&mut tree, "c.txt", Some(dir), 1);

        let removed_second = tree.remove_subtree(second).unwrap();
        let removed_first = tree.remove_subtree(first).unwrap();
        let record = TrashRecord::capture(
            &tree,
            vec![removed_first, removed_second],
            vec![
                Some(trash_handle("dir/a.txt")),
                Some(trash_handle("dir/b.txt")),
            ],
            true,
        )
        .unwrap();
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        let mut restored = tree.clone();
        plan.apply_to_tree(&mut restored).unwrap();
        assert_eq!(restored.children(dir).unwrap(), &[first, second, third]);
    }

    #[test]
    fn trash_record_restores_ascending_sibling_removals_in_original_order() {
        let mut tree = WorkspaceTree::new();
        let dir = folder(&mut tree, "dir", None);
        let first = file(&mut tree, "a.txt", Some(dir), 1);
        let second = file(&mut tree, "b.txt", Some(dir), 1);
        let third = file(&mut tree, "c.txt", Some(dir), 1);

        let removed_first = tree.remove_subtree(first).unwrap();
        let removed_third = tree.remove_subtree(third).unwrap();
        assert_eq!(tree.children(dir).unwrap(), &[second]);
        let record = TrashRecord::capture(
            &tree,
            vec![removed_first, removed_third],
            vec![
                Some(trash_handle("dir/a.txt")),
                Some(trash_handle("dir/c.txt")),
            ],
            true,
        )
        .unwrap();
        record.validate(&tree, &AlwaysAvailableTrash).unwrap();
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        let mut restored = tree.clone();
        plan.apply_to_tree(&mut restored).unwrap();
        assert_eq!(restored.children(dir).unwrap(), &[first, second, third]);
    }

    #[test]
    fn trash_undo_validation_refuses_occupied_path_without_mutating_tree() {
        let mut tree = WorkspaceTree::new();
        let removed_node = file(&mut tree, "gone.txt", None, 1);
        let removed = tree.remove_subtree(removed_node).unwrap();
        let record = TrashRecord::capture(
            &tree,
            vec![removed],
            vec![Some(trash_handle("gone.txt"))],
            true,
        )
        .unwrap();
        let replacement = file(&mut tree, "gone.txt", None, 2);
        let before = tree.clone();
        let mut stack = UndoStack::new();
        stack.push(UndoRecord::Trash(record));
        let error = stack
            .prepare_undo(&tree, &AlwaysAvailableTrash)
            .unwrap_err();
        assert!(matches!(
            error,
            UndoError::Validation(
                UndoValidationError::PathOccupied(_) | UndoValidationError::OrderMismatch { .. }
            )
        ));
        assert_eq!(stack.len(), 1);
        assert_eq!(tree.top_level_nodes(), before.top_level_nodes());
        assert!(tree.contains(replacement));
        assert!(!tree.contains(removed_node));
    }

    struct MoveFixture {
        before: WorkspaceTree,
        after: WorkspaceTree,
        record: MoveEntriesRecord,
        alpha: NodeId,
        leaf: NodeId,
        folder: NodeId,
        sibling: NodeId,
    }

    fn move_entries_fixture() -> MoveFixture {
        let mut before = WorkspaceTree::new();
        let folder_id = folder(&mut before, "folder", None);
        before
            .set_anchor(folder_id, Point::new(100.0, 120.0))
            .unwrap();
        let alpha = file(&mut before, "alpha.txt", None, 2);
        before.set_anchor(alpha, Point::new(10.0, 20.0)).unwrap();
        let leaf = file(&mut before, "leaf.txt", Some(folder_id), 1);
        let sibling = file(&mut before, "sibling.txt", Some(folder_id), 1);

        let mut after = before.clone();
        after.reparent(alpha, Some(folder_id), Some(0)).unwrap();
        after.reparent(leaf, None, Some(1)).unwrap();
        after.set_anchor(leaf, Point::new(70.0, 80.0)).unwrap();
        let record = MoveEntriesRecord::capture(&before, &after, &[alpha, leaf]).unwrap();
        MoveFixture {
            before,
            after,
            record,
            alpha,
            leaf,
            folder: folder_id,
            sibling,
        }
    }

    #[test]
    fn move_entries_record_validates_and_restores_parents_order_and_anchors() {
        let MoveFixture {
            before,
            after,
            record,
            alpha,
            leaf,
            folder: folder_id,
            sibling,
        } = move_entries_fixture();

        record.validate(&after, &AlwaysAvailableTrash).unwrap();
        let plan = record.plan(&after, &AlwaysAvailableTrash).unwrap();
        assert!(plan
            .actions()
            .iter()
            .any(|action| matches!(action, UndoAction::Move(_))));
        assert!(plan
            .actions()
            .iter()
            .any(|action| matches!(action, UndoAction::Reorder(_))));
        assert!(plan
            .actions()
            .iter()
            .any(|action| matches!(action, UndoAction::Anchor(_))));

        let mut wrong = record.clone();
        wrong.entries[0].node = NodeId::new(9999);
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::UnknownNode(_))
        ));
        wrong = record.clone();
        wrong.entries[0].kind = NodeKind::Folder;
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::KindMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].name = "wrong.txt".to_string();
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::NameMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].target_path = "folder/wrong.txt".to_string();
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].target_parent = None;
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::ParentMismatch { .. })
        ));
        wrong = record.clone();
        wrong.orders_after[0].order = Vec::new();
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));
        wrong = record.clone();
        wrong.anchors_after[0].anchor = Some(Point::new(1.0, 2.0));
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::AnchorMismatch { .. })
        ));
        wrong = record.clone();
        wrong.entries[0].source_path = "wrong/alpha.txt".to_string();
        assert!(matches!(
            wrong.validate(&after, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));

        let mut external_tree = after.clone();
        external_tree.reparent(sibling, None, None).unwrap();
        assert!(matches!(
            record.validate(&external_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));

        let mut restored = after.clone();
        plan.apply_to_tree(&mut restored).unwrap();
        assert_eq!(restored.top_level_nodes(), before.top_level_nodes());
        assert_eq!(
            restored.children(folder_id).unwrap(),
            before.children(folder_id).unwrap()
        );
        assert_eq!(restored.parent(alpha), None);
        assert_eq!(restored.path_of(alpha), Some("alpha.txt"));
        assert_eq!(restored.anchor(alpha), Some(Point::new(10.0, 20.0)));
        assert_eq!(restored.parent(leaf), Some(folder_id));
        assert_eq!(restored.path_of(leaf), Some("folder/leaf.txt"));
        assert_eq!(restored.anchor(leaf), None);
        assert_eq!(restored.anchor(folder_id), Some(Point::new(100.0, 120.0)));
    }

    #[test]
    fn reorder_record_validates_children_and_restores_old_order() {
        let mut tree = WorkspaceTree::new();
        let ring = folder(&mut tree, "ring", None);
        let first = file(&mut tree, "a.txt", Some(ring), 1);
        let second = file(&mut tree, "b.txt", Some(ring), 1);
        let third = file(&mut tree, "c.txt", Some(ring), 1);
        tree.set_child_order(Some(ring), &[third, first, second])
            .unwrap();
        let record = ReorderRecord::capture(
            &tree,
            ring,
            vec![first, second, third],
            vec![third, first, second],
        )
        .unwrap();

        record.validate(&tree, &AlwaysAvailableTrash).unwrap();
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        match plan.actions() {
            [UndoAction::Reorder(action)] => {
                assert_eq!(action.parent, Some(ring));
                assert_eq!(action.order, vec![first, second, third]);
            }
            other => panic!("unexpected actions: {other:?}"),
        }

        let mut wrong = record.clone();
        wrong.folder = NodeId::new(9999);
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::UnknownNode(_))
        ));
        wrong = record.clone();
        wrong.folder_path = "other".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));
        wrong = record.clone();
        wrong.old_order = vec![first, second];
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::InvalidOrder { .. })
        ));
        wrong = record.clone();
        wrong.children_after[0].parent = None;
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::InvalidOrder { .. })
        ));
        wrong = record.clone();
        wrong.children_after[0].name = "wrong.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::NameMismatch { .. })
        ));
        wrong = record.clone();
        wrong.children_after[0].relative_path = "wrong.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));

        let mut external_tree = tree.clone();
        external_tree
            .set_child_order(Some(ring), &[first, second, third])
            .unwrap();
        assert!(matches!(
            record.validate(&external_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));

        plan.apply_to_tree(&mut tree).unwrap();
        assert_eq!(tree.children(ring).unwrap(), &[first, second, third]);
    }

    #[test]
    fn move_anchor_record_validates_and_restores_old_anchor() {
        let mut tree = WorkspaceTree::new();
        let top = file(&mut tree, "top.txt", None, 1);
        let old_anchor = Point::new(5.0, 6.0);
        let new_anchor = Point::new(40.0, -10.0);
        tree.set_anchor(top, new_anchor).unwrap();
        let record = MoveAnchorRecord::capture(&tree, top, old_anchor).unwrap();

        record.validate(&tree, &AlwaysAvailableTrash).unwrap();
        let plan = record.plan(&tree, &AlwaysAvailableTrash).unwrap();
        match plan.actions() {
            [UndoAction::Anchor(action)] => {
                assert_eq!(action.root, top);
                assert_eq!(action.anchor, Some(old_anchor));
            }
            other => panic!("unexpected actions: {other:?}"),
        }

        let mut wrong = record.clone();
        wrong.structure = NodeId::new(9999);
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::UnknownNode(_))
        ));
        wrong = record.clone();
        wrong.name = "other.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::NameMismatch { .. })
        ));
        wrong = record.clone();
        wrong.relative_path = "other.txt".to_string();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::PathMismatch { .. })
        ));
        wrong = record.clone();
        wrong.top_level_order = Vec::new();
        assert!(matches!(
            wrong.validate(&tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));

        let mut stale_tree = tree.clone();
        stale_tree.set_anchor(top, Point::new(1.0, 2.0)).unwrap();
        assert!(matches!(
            record.validate(&stale_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::AnchorMismatch { .. })
        ));

        let mut extra_tree = tree.clone();
        folder(&mut extra_tree, "aaa", None);
        assert!(matches!(
            record.validate(&extra_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::OrderMismatch { .. })
        ));

        let mut nested_tree = tree.clone();
        let box_id = folder(&mut nested_tree, "box", None);
        nested_tree.reparent(top, Some(box_id), None).unwrap();
        let mut wrong = record.clone();
        wrong.relative_path = "box/top.txt".to_string();
        assert!(matches!(
            wrong.validate(&nested_tree, &AlwaysAvailableTrash),
            Err(UndoValidationError::ParentMismatch { .. })
        ));

        plan.apply_to_tree(&mut tree).unwrap();
        assert_eq!(tree.anchor(top), Some(old_anchor));
    }

    #[test]
    fn failed_validation_keeps_record_and_successful_undo_does_not_push_or_redo() {
        let mut tree = WorkspaceTree::new();
        let node = file(&mut tree, "one.txt", None, 1);
        tree.rename_node(node, "two.txt").unwrap();
        let first = RenameRecord::capture(&tree, node, "one.txt").unwrap();
        tree.rename_node(node, "three.txt").unwrap();
        let second = RenameRecord::capture(&tree, node, "two.txt").unwrap();

        let mut stack = UndoStack::new();
        stack.push(UndoRecord::Rename(first));
        stack.push(UndoRecord::Rename(second));
        assert_eq!(stack.len(), 2);

        let popped = apply_top(&mut stack, &mut tree, &AlwaysAvailableTrash);
        assert!(matches!(popped, UndoRecord::Rename(_)));
        assert_eq!(tree.node(node).unwrap().name, "two.txt");
        assert_eq!(stack.len(), 1);

        let mut stale_tree = tree.clone();
        stale_tree.rename_node(node, "external.txt").unwrap();
        let error = stack
            .prepare_undo(&stale_tree, &AlwaysAvailableTrash)
            .unwrap_err();
        assert!(matches!(error, UndoError::Validation(_)));
        assert_eq!(stack.len(), 1);
        assert!(stack.peek().is_some());
        assert_eq!(tree.node(node).unwrap().name, "two.txt");

        let popped = apply_top(&mut stack, &mut tree, &AlwaysAvailableTrash);
        assert!(matches!(popped, UndoRecord::Rename(_)));
        assert_eq!(tree.node(node).unwrap().name, "one.txt");
        assert!(stack.is_empty());
        assert_eq!(
            stack.prepare_undo(&tree, &AlwaysAvailableTrash),
            Err(UndoError::EmptyStack)
        );
    }

    #[test]
    fn unavailable_trash_keeps_delete_record_on_top() {
        let mut tree = WorkspaceTree::new();
        let removed_node = file(&mut tree, "gone.txt", None, 1);
        let removed = tree.remove_subtree(removed_node).unwrap();
        let mut record = TrashRecord::capture(
            &tree,
            vec![removed],
            vec![Some(trash_handle("gone.txt"))],
            true,
        )
        .unwrap();
        let mut stack = UndoStack::new();
        stack.push(UndoRecord::Trash(record.clone()));

        let blocked: fn(&TrashRestoreHandle) -> bool = |_| false;
        let error = stack.prepare_undo(&tree, &blocked).unwrap_err();
        assert!(matches!(
            error,
            UndoError::Validation(UndoValidationError::TrashUnavailable(_))
        ));
        assert_eq!(stack.len(), 1);
        assert!(!tree.contains(removed_node));

        record.restorable = false;
        stack.clear();
        stack.push(UndoRecord::Trash(record));
        let error = stack
            .prepare_undo(&tree, &AlwaysAvailableTrash)
            .unwrap_err();
        assert!(matches!(
            error,
            UndoError::Validation(UndoValidationError::TrashNotRestorable)
        ));
        assert_eq!(stack.len(), 1);
    }
}
