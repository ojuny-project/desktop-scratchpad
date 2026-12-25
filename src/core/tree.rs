use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::core::geometry::{place_anchor, place_anchors, place_anchors_at_positions, Point};
use crate::core::ids::{IdGenerator, NodeId, StructureId};

pub const DEFAULT_ANCHOR_CLEARANCE: f64 = 1.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathError {
    Empty,
    Absolute,
    Nul,
    CurrentDirectory,
    ParentDirectory,
    EscapesRoot,
    Separator,
    NameTooLong,
    Io(String),
}

impl fmt::Display for PathError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => write!(formatter, "path is empty"),
            Self::Absolute => write!(formatter, "path is absolute"),
            Self::Nul => write!(formatter, "path contains a NUL byte"),
            Self::CurrentDirectory => write!(formatter, "path contains '.'"),
            Self::ParentDirectory => write!(formatter, "path contains '..'"),
            Self::EscapesRoot => write!(formatter, "path leaves the workspace root"),
            Self::Separator => write!(formatter, "name contains '/'"),
            Self::NameTooLong => write!(formatter, "name is too long"),
            Self::Io(message) => write!(formatter, "path resolution failed: {message}"),
        }
    }
}

impl std::error::Error for PathError {}

pub fn validate_name(name: &str) -> Result<(), PathError> {
    if name.is_empty() {
        return Err(PathError::Empty);
    }
    if name.contains('\0') {
        return Err(PathError::Nul);
    }
    if name.contains('/') {
        return Err(PathError::Separator);
    }
    if name.len() > 255 {
        return Err(PathError::NameTooLong);
    }
    if name == "." {
        return Err(PathError::CurrentDirectory);
    }
    if name == ".." {
        return Err(PathError::ParentDirectory);
    }
    Ok(())
}

pub fn normalize_relative_path(path: &str) -> Result<String, PathError> {
    if path.is_empty() {
        return Err(PathError::Empty);
    }
    if path.contains('\0') {
        return Err(PathError::Nul);
    }
    if path.starts_with('/') {
        return Err(PathError::Absolute);
    }
    let mut components = Vec::new();
    for component in path.split('/') {
        match component {
            "" => continue,
            "." => return Err(PathError::CurrentDirectory),
            ".." => return Err(PathError::ParentDirectory),
            name => {
                if name.len() > 255 {
                    return Err(PathError::NameTooLong);
                }
                components.push(name);
            }
        }
    }
    if components.is_empty() {
        return Err(PathError::Empty);
    }
    Ok(components.join("/"))
}

pub fn validate_relative_path(path: &str) -> Result<(), PathError> {
    normalize_relative_path(path).map(|_| ())
}

pub fn parent_relative_path(relative_path: &str) -> Option<&str> {
    relative_path.rsplit_once('/').map(|(parent, _)| parent)
}

pub fn file_name_from_path(relative_path: &str) -> Option<&str> {
    relative_path
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
}

pub fn resolve_relative_path(root: &Path, relative_path: &str) -> Result<PathBuf, PathError> {
    let normalized = normalize_relative_path(relative_path)?;
    let target = root.join(&normalized);
    if !target.starts_with(root) {
        return Err(PathError::EscapesRoot);
    }
    Ok(target)
}

pub fn resolve_within_root(root: &Path, relative_path: &str) -> Result<PathBuf, PathError> {
    let normalized = normalize_relative_path(relative_path)?;
    let canonical_root =
        std::fs::canonicalize(root).map_err(|error| PathError::Io(error.to_string()))?;
    let target = canonical_root.join(&normalized);
    if !target.starts_with(&canonical_root) {
        return Err(PathError::EscapesRoot);
    }
    if std::fs::symlink_metadata(&target).is_ok() {
        let canonical_target =
            std::fs::canonicalize(&target).map_err(|error| PathError::Io(error.to_string()))?;
        if !canonical_target.starts_with(&canonical_root) {
            return Err(PathError::EscapesRoot);
        }
    } else {
        let mut ancestor = target.parent();
        while let Some(path) = ancestor {
            if std::fs::symlink_metadata(path).is_ok() {
                let canonical_ancestor = std::fs::canonicalize(path)
                    .map_err(|error| PathError::Io(error.to_string()))?;
                if !canonical_ancestor.starts_with(&canonical_root) {
                    return Err(PathError::EscapesRoot);
                }
                break;
            }
            if path == canonical_root.as_path() {
                break;
            }
            ancestor = path.parent();
        }
    }
    Ok(target)
}

pub fn is_within_root(root: &Path, candidate: &Path) -> bool {
    candidate.starts_with(root)
}

pub fn validate_relative_path_within_root(
    root: &Path,
    relative_path: &str,
) -> Result<(), PathError> {
    resolve_within_root(root, relative_path).map(|_| ())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    File,
    Folder,
}

impl NodeKind {
    pub const fn sort_rank(self) -> u8 {
        match self {
            Self::Folder => 0,
            Self::File => 1,
        }
    }

    pub const fn is_folder(self) -> bool {
        matches!(self, Self::Folder)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NodeMetadata {
    pub size: u64,
    pub modified: Option<SystemTime>,
}

impl NodeMetadata {
    pub fn new(size: u64, modified: Option<SystemTime>) -> Self {
        Self { size, modified }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub id: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub relative_path: String,
    pub parent: Option<NodeId>,
    pub children: Vec<NodeId>,
    pub expanded: bool,
    pub content_revision: u64,
    pub metadata: Option<NodeMetadata>,
}

impl Node {
    pub fn is_folder(&self) -> bool {
        self.kind.is_folder()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Structure {
    pub id: StructureId,
    pub root: NodeId,
    pub nodes: Vec<NodeId>,
}

impl Structure {
    pub fn contains(&self, node: NodeId) -> bool {
        self.nodes.contains(&node)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservedEntry {
    pub relative_path: String,
    pub kind: NodeKind,
    pub metadata: Option<NodeMetadata>,
}

impl ObservedEntry {
    pub fn new(relative_path: impl Into<String>, kind: NodeKind) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind,
            metadata: None,
        }
    }

    pub fn with_metadata(mut self, metadata: NodeMetadata) -> Self {
        self.metadata = Some(metadata);
        self
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReconcileReport {
    pub created: Vec<NodeId>,
    pub removed: Vec<NodeId>,
    pub content_changed: Vec<NodeId>,
    pub created_top_level: Vec<NodeId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemovedSubtree {
    pub root: NodeId,
    pub parent: Option<NodeId>,
    pub index: Option<usize>,
    pub anchor: Option<Point>,
    pub sibling_order_before: Vec<NodeId>,
    pub nodes: Vec<Node>,
}

impl RemovedSubtree {
    pub fn root_node(&self) -> Option<&Node> {
        self.nodes.iter().find(|node| node.id == self.root)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeError {
    UnknownNode(NodeId),
    UnknownParent(NodeId),
    NotAFolder(NodeId),
    NotTopLevel(NodeId),
    InvalidName(PathError),
    InvalidPath(PathError),
    NameConflict(String),
    WouldCreateCycle,
    NotAChild(NodeId),
    NodeAlreadyExists(NodeId),
    InvalidChildOrder,
    MissingParent(String),
    DuplicateObservedPath(String),
    IndexOutOfBounds {
        parent: Option<NodeId>,
        index: usize,
        len: usize,
    },
}

impl fmt::Display for TreeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownNode(node) => write!(formatter, "unknown node {node}"),
            Self::UnknownParent(node) => write!(formatter, "unknown parent {node}"),
            Self::NotAFolder(node) => write!(formatter, "{node} is not a folder"),
            Self::NotTopLevel(node) => write!(formatter, "{node} is not a top-level node"),
            Self::InvalidName(error) => write!(formatter, "invalid name: {error}"),
            Self::InvalidPath(error) => write!(formatter, "invalid path: {error}"),
            Self::NameConflict(name) => write!(formatter, "name already exists: {name}"),
            Self::WouldCreateCycle => write!(formatter, "move would create a cycle"),
            Self::NotAChild(node) => write!(formatter, "{node} is not a child of the folder"),
            Self::NodeAlreadyExists(node) => write!(formatter, "node already exists: {node}"),
            Self::InvalidChildOrder => write!(formatter, "child order does not match the folder"),
            Self::MissingParent(path) => write!(formatter, "missing parent path: {path}"),
            Self::DuplicateObservedPath(path) => write!(formatter, "duplicate path: {path}"),
            Self::IndexOutOfBounds { parent, index, len } => match parent {
                Some(parent) => write!(
                    formatter,
                    "index {index} is out of bounds for folder {parent} with {len} children"
                ),
                None => write!(
                    formatter,
                    "index {index} is out of bounds for root with {len} children"
                ),
            },
        }
    }
}

impl std::error::Error for TreeError {}

#[derive(Clone, Debug)]
pub struct WorkspaceTree {
    nodes: HashMap<NodeId, Node>,
    top_level: Vec<NodeId>,
    anchors: HashMap<NodeId, Point>,
    ids: IdGenerator,
    next_content_revision: u64,
    retired_file_revisions: HashMap<String, u64>,
    anchor_center: Point,
    anchor_clearance: f64,
}

impl WorkspaceTree {
    pub fn new() -> Self {
        Self {
            nodes: HashMap::new(),
            top_level: Vec::new(),
            anchors: HashMap::new(),
            ids: IdGenerator::new(),
            next_content_revision: 1,
            retired_file_revisions: HashMap::new(),
            anchor_center: Point::ORIGIN,
            anchor_clearance: DEFAULT_ANCHOR_CLEARANCE,
        }
    }

    pub fn next_node_id(&mut self) -> NodeId {
        self.ids.next_node()
    }

    pub fn allocate_content_revision(&mut self) -> u64 {
        let revision = self.next_content_revision.max(1);
        self.next_content_revision = revision.saturating_add(1);
        revision
    }

    pub fn node(&self, id: NodeId) -> Option<&Node> {
        self.nodes.get(&id)
    }

    pub fn contains(&self, id: NodeId) -> bool {
        self.nodes.contains_key(&id)
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn nodes(&self) -> impl Iterator<Item = &Node> {
        self.nodes.values()
    }

    pub fn top_level_nodes(&self) -> &[NodeId] {
        &self.top_level
    }

    pub fn children(&self, node: NodeId) -> Option<&[NodeId]> {
        self.nodes.get(&node).map(|node| node.children.as_slice())
    }

    pub fn parent(&self, node: NodeId) -> Option<NodeId> {
        self.nodes.get(&node).and_then(|node| node.parent)
    }

    pub fn path_of(&self, node: NodeId) -> Option<&str> {
        self.nodes
            .get(&node)
            .map(|node| node.relative_path.as_str())
    }

    pub fn node_by_path(&self, relative_path: &str) -> Option<NodeId> {
        let normalized = normalize_relative_path(relative_path).ok()?;
        self.nodes
            .values()
            .find(|node| node.relative_path.as_str() == normalized.as_str())
            .map(|node| node.id)
    }

    pub fn find_child(&self, parent: Option<NodeId>, name: &str) -> Option<NodeId> {
        let siblings = self.sibling_ids(parent)?;
        siblings.iter().copied().find(|&id| {
            self.nodes
                .get(&id)
                .map(|node| node.name == name)
                .unwrap_or(false)
        })
    }

    pub fn insert_node(
        &mut self,
        kind: NodeKind,
        name: impl Into<String>,
        parent: Option<NodeId>,
        content_revision: u64,
    ) -> Result<NodeId, TreeError> {
        let name = name.into();
        validate_name(&name).map_err(TreeError::InvalidName)?;
        self.validate_parent(parent)?;
        self.ensure_name_available(parent, &name, None)?;
        let index = self.default_insertion_index(parent, kind, &name);
        self.create_node(kind, name, parent, index, content_revision, None)
    }

    pub fn insert_node_at(
        &mut self,
        kind: NodeKind,
        name: impl Into<String>,
        parent: Option<NodeId>,
        index: usize,
        content_revision: u64,
    ) -> Result<NodeId, TreeError> {
        let name = name.into();
        validate_name(&name).map_err(TreeError::InvalidName)?;
        self.validate_parent(parent)?;
        self.ensure_name_available(parent, &name, None)?;
        let len = self.sibling_len(parent);
        if index > len {
            return Err(TreeError::IndexOutOfBounds { parent, index, len });
        }
        self.create_node(kind, name, parent, index, content_revision, None)
    }

    pub fn rename_node(&mut self, id: NodeId, new_name: &str) -> Result<(), TreeError> {
        validate_name(new_name).map_err(TreeError::InvalidName)?;
        let (parent, old_path) = {
            let node = self.nodes.get(&id).ok_or(TreeError::UnknownNode(id))?;
            (node.parent, node.relative_path.clone())
        };
        self.ensure_name_available(parent, new_name, Some(id))?;
        let parent_path = match parent {
            Some(parent_id) => Some(
                self.nodes
                    .get(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?
                    .relative_path
                    .clone(),
            ),
            None => None,
        };
        let new_path = match parent_path {
            Some(path) => format!("{path}/{new_name}"),
            None => new_name.to_string(),
        };
        let subtree = self.subtree_node_ids(id);
        let retired_files: Vec<(String, u64)> = subtree
            .iter()
            .filter_map(|&node_id| {
                let node = self.nodes.get(&node_id)?;
                (node.kind == NodeKind::File)
                    .then(|| (node.relative_path.clone(), node.content_revision))
            })
            .collect();
        for (path, revision) in retired_files {
            self.retire_file_revision(&path, revision);
        }
        for node_id in subtree {
            let node = match self.nodes.get_mut(&node_id) {
                Some(node) => node,
                None => continue,
            };
            if node_id == id {
                node.name = new_name.to_string();
                node.relative_path = new_path.clone();
            } else if let Some(suffix) = node
                .relative_path
                .strip_prefix(old_path.as_str())
                .filter(|suffix| suffix.starts_with('/'))
            {
                node.relative_path = format!("{new_path}{suffix}");
            }
        }
        Ok(())
    }

    pub fn set_expanded(&mut self, id: NodeId, expanded: bool) -> Result<(), TreeError> {
        let node = self.nodes.get_mut(&id).ok_or(TreeError::UnknownNode(id))?;
        if node.kind != NodeKind::Folder {
            return Err(TreeError::NotAFolder(id));
        }
        node.expanded = expanded;
        Ok(())
    }

    pub fn toggle_expanded(&mut self, id: NodeId) -> Result<bool, TreeError> {
        let node = self.nodes.get(&id).ok_or(TreeError::UnknownNode(id))?;
        if node.kind != NodeKind::Folder {
            return Err(TreeError::NotAFolder(id));
        }
        let expanded = !node.expanded;
        self.set_expanded(id, expanded)?;
        Ok(expanded)
    }

    pub fn is_expanded(&self, id: NodeId) -> bool {
        self.nodes
            .get(&id)
            .map(|node| node.kind == NodeKind::Folder && node.expanded)
            .unwrap_or(false)
    }

    pub fn set_content_revision(&mut self, id: NodeId, revision: u64) -> Result<(), TreeError> {
        let node = self.nodes.get_mut(&id).ok_or(TreeError::UnknownNode(id))?;
        node.content_revision = revision;
        self.observe_content_revision(revision);
        Ok(())
    }

    pub fn advance_content_revision(&mut self, id: NodeId) -> Result<u64, TreeError> {
        let revision = {
            let node = self.nodes.get_mut(&id).ok_or(TreeError::UnknownNode(id))?;
            node.content_revision = node.content_revision.saturating_add(1);
            node.content_revision
        };
        self.observe_content_revision(revision);
        Ok(revision)
    }

    pub fn set_metadata(
        &mut self,
        id: NodeId,
        metadata: Option<NodeMetadata>,
    ) -> Result<(), TreeError> {
        let node = self.nodes.get_mut(&id).ok_or(TreeError::UnknownNode(id))?;
        node.metadata = metadata;
        Ok(())
    }

    pub fn anchor(&self, root: NodeId) -> Option<Point> {
        self.anchors.get(&root).copied()
    }

    pub fn anchor_or_origin(&self, root: NodeId) -> Point {
        self.anchors.get(&root).copied().unwrap_or(Point::ORIGIN)
    }

    pub fn anchors(&self) -> &HashMap<NodeId, Point> {
        &self.anchors
    }

    pub fn set_anchor(&mut self, root: NodeId, anchor: Point) -> Result<(), TreeError> {
        let node = self.nodes.get(&root).ok_or(TreeError::UnknownNode(root))?;
        if node.parent.is_some() {
            return Err(TreeError::NotTopLevel(root));
        }
        self.anchors.insert(root, anchor);
        Ok(())
    }

    pub fn remove_anchor(&mut self, root: NodeId) -> Option<Point> {
        self.anchors.remove(&root)
    }

    pub fn anchor_center(&self) -> Point {
        self.anchor_center
    }

    pub fn anchor_clearance(&self) -> f64 {
        self.anchor_clearance
    }

    pub fn set_anchor_placement(&mut self, center: Point, clearance: f64) {
        self.anchor_center = center;
        self.anchor_clearance = clearance.max(1.0);
    }

    pub fn top_level_anchor_points(&self) -> Vec<Point> {
        self.top_level_anchor_points_excluding(&[])
    }

    pub fn top_level_anchor_points_excluding(&self, excluded: &[NodeId]) -> Vec<Point> {
        self.top_level
            .iter()
            .filter(|root| !excluded.contains(root))
            .filter_map(|root| self.anchors.get(root).copied())
            .collect()
    }

    pub fn place_top_level_anchor(&self, desired: Point) -> Point {
        place_anchor(
            desired,
            &self.top_level_anchor_points(),
            self.anchor_clearance,
        )
    }

    pub fn place_top_level_anchors(&self, desired: Point, count: usize) -> Vec<Point> {
        place_anchors(
            desired,
            &self.top_level_anchor_points(),
            self.anchor_clearance,
            count,
        )
    }

    pub fn move_to_root_anchors(
        &self,
        roots: &[NodeId],
        rendered_positions: &HashMap<NodeId, Point>,
    ) -> BTreeMap<NodeId, Point> {
        let occupied = self.top_level_anchor_points_excluding(roots);
        let desired: Vec<Point> = roots
            .iter()
            .map(|root| {
                rendered_positions
                    .get(root)
                    .copied()
                    .unwrap_or(self.anchor_center)
            })
            .collect();
        let placed = place_anchors_at_positions(&desired, &occupied, self.anchor_clearance);
        roots.iter().copied().zip(placed).collect()
    }

    pub fn move_to_root_with_anchors(
        &mut self,
        roots: &[NodeId],
        rendered_positions: &HashMap<NodeId, Point>,
    ) -> Result<BTreeMap<NodeId, Point>, TreeError> {
        let anchors = self.move_to_root_anchors(roots, rendered_positions);
        for &root in roots {
            if self.parent(root).is_some() {
                self.reparent(root, None, None)?;
            }
        }
        for (&root, &anchor) in &anchors {
            self.set_anchor(root, anchor)?;
        }
        Ok(anchors)
    }

    pub fn is_descendant_of(&self, node: NodeId, ancestor: NodeId) -> bool {
        let mut current = node;
        while let Some(parent) = self.parent(current) {
            if parent == ancestor {
                return true;
            }
            current = parent;
        }
        false
    }

    pub fn is_same_or_descendant_of(&self, node: NodeId, ancestor: NodeId) -> bool {
        node == ancestor || self.is_descendant_of(node, ancestor)
    }

    pub fn top_level_root(&self, node: NodeId) -> Option<NodeId> {
        let mut current = node;
        loop {
            let current_node = self.nodes.get(&current)?;
            match current_node.parent {
                Some(parent) => current = parent,
                None => return Some(current),
            }
        }
    }

    pub fn structure_for(&self, node: NodeId) -> Option<StructureId> {
        self.top_level_root(node).map(StructureId::from_node)
    }

    pub fn subtree_node_ids(&self, root: NodeId) -> Vec<NodeId> {
        let mut ids = Vec::new();
        if self.nodes.contains_key(&root) {
            self.collect_subtree(root, &mut ids);
        }
        ids
    }

    pub fn descendants(&self, root: NodeId) -> Vec<NodeId> {
        let mut ids = self.subtree_node_ids(root);
        if ids.first() == Some(&root) {
            ids.remove(0);
        }
        ids
    }

    pub fn structures(&self) -> Vec<Structure> {
        self.top_level
            .iter()
            .map(|&root| Structure {
                id: StructureId::from_node(root),
                root,
                nodes: self.subtree_node_ids(root),
            })
            .collect()
    }

    pub fn structure_nodes(&self, root: NodeId) -> Vec<NodeId> {
        self.subtree_node_ids(root)
    }

    pub fn is_visible(&self, node: NodeId) -> bool {
        let Some(node_data) = self.nodes.get(&node) else {
            return false;
        };
        let mut ancestor = node_data.parent;
        while let Some(parent_id) = ancestor {
            let Some(parent) = self.nodes.get(&parent_id) else {
                return false;
            };
            if parent.kind != NodeKind::Folder || !parent.expanded {
                return false;
            }
            ancestor = parent.parent;
        }
        true
    }

    pub fn visible_children(&self, folder: NodeId) -> &[NodeId] {
        match self.nodes.get(&folder) {
            Some(node) if node.kind == NodeKind::Folder && node.expanded => {
                node.children.as_slice()
            }
            _ => &[],
        }
    }

    pub fn visible_nodes(&self) -> Vec<NodeId> {
        let mut visible = Vec::new();
        for &root in &self.top_level {
            self.collect_visible(root, &mut visible);
        }
        visible
    }

    pub fn remove_subtree(&mut self, id: NodeId) -> Option<RemovedSubtree> {
        let (parent, index, anchor, sibling_order_before) = {
            let node = self.nodes.get(&id)?;
            let parent = node.parent;
            let sibling_order_before = match parent {
                Some(parent_id) => self
                    .nodes
                    .get(&parent_id)
                    .map(|parent_node| parent_node.children.clone())
                    .unwrap_or_default(),
                None => self.top_level.clone(),
            };
            let index = match parent {
                Some(parent_id) => self
                    .nodes
                    .get(&parent_id)
                    .and_then(|parent_node| parent_node.children.iter().position(|&c| c == id)),
                None => self.top_level.iter().position(|&c| c == id),
            };
            let anchor = self.anchors.get(&id).copied();
            (parent, index, anchor, sibling_order_before)
        };
        let ids = self.subtree_node_ids(id);
        let removed_nodes: Vec<Node> = ids
            .iter()
            .filter_map(|node_id| self.nodes.get(node_id).cloned())
            .collect();
        for node in &removed_nodes {
            if node.kind == NodeKind::File {
                self.retire_file_revision(&node.relative_path, node.content_revision);
            }
        }
        match parent {
            Some(parent_id) => {
                if let Some(parent_node) = self.nodes.get_mut(&parent_id) {
                    if let Some(position) =
                        parent_node.children.iter().position(|&child| child == id)
                    {
                        parent_node.children.remove(position);
                    }
                }
            }
            None => {
                if let Some(position) = self.top_level.iter().position(|&child| child == id) {
                    self.top_level.remove(position);
                }
            }
        }
        for node_id in &ids {
            self.nodes.remove(node_id);
            self.anchors.remove(node_id);
        }
        Some(RemovedSubtree {
            root: id,
            parent,
            index,
            anchor,
            sibling_order_before,
            nodes: removed_nodes,
        })
    }

    pub fn restore_subtree(&mut self, snapshot: RemovedSubtree) -> Result<NodeId, TreeError> {
        if self.nodes.contains_key(&snapshot.root) {
            return Err(TreeError::NodeAlreadyExists(snapshot.root));
        }
        if let Some(parent_id) = snapshot.parent {
            let parent = self
                .nodes
                .get(&parent_id)
                .ok_or(TreeError::UnknownParent(parent_id))?;
            if parent.kind != NodeKind::Folder {
                return Err(TreeError::NotAFolder(parent_id));
            }
        }
        for node in &snapshot.nodes {
            if self.nodes.contains_key(&node.id) {
                return Err(TreeError::NodeAlreadyExists(node.id));
            }
        }
        let len = self.sibling_len(snapshot.parent);
        let index = snapshot.index.unwrap_or(len);
        if index > len {
            return Err(TreeError::IndexOutOfBounds {
                parent: snapshot.parent,
                index,
                len,
            });
        }
        let anchor = snapshot.anchor;
        let parent = snapshot.parent;
        let root = snapshot.root;
        for node in &snapshot.nodes {
            if node.kind == NodeKind::File {
                self.observe_content_revision(node.content_revision);
            }
        }
        for node in snapshot.nodes {
            self.nodes.insert(node.id, node);
        }
        match parent {
            Some(parent_id) => {
                let parent = self
                    .nodes
                    .get_mut(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?;
                parent.children.insert(index, root);
            }
            None => {
                self.top_level.insert(index, root);
            }
        }
        if let Some(anchor) = anchor {
            self.anchors.insert(root, anchor);
        } else if parent.is_none() {
            let occupied = self.top_level_anchor_points_excluding(&[root]);
            let placed = place_anchor(self.anchor_center, &occupied, self.anchor_clearance);
            self.anchors.insert(root, placed);
        }
        Ok(root)
    }

    pub fn reparent(
        &mut self,
        id: NodeId,
        new_parent: Option<NodeId>,
        index: Option<usize>,
    ) -> Result<usize, TreeError> {
        let (old_parent, old_path, name, subtree, kind) = {
            let node = self.nodes.get(&id).ok_or(TreeError::UnknownNode(id))?;
            (
                node.parent,
                node.relative_path.clone(),
                node.name.clone(),
                self.subtree_node_ids(id),
                node.kind,
            )
        };
        let new_root_anchor = if old_parent.is_some() && new_parent.is_none() {
            let occupied = self.top_level_anchor_points_excluding(&[id]);
            Some(place_anchor(
                self.anchor_center,
                &occupied,
                self.anchor_clearance,
            ))
        } else {
            None
        };
        if let Some(parent_id) = new_parent {
            let parent = self
                .nodes
                .get(&parent_id)
                .ok_or(TreeError::UnknownParent(parent_id))?;
            if parent.kind != NodeKind::Folder {
                return Err(TreeError::NotAFolder(parent_id));
            }
            if parent_id == id || self.is_descendant_of(parent_id, id) {
                return Err(TreeError::WouldCreateCycle);
            }
        }
        self.ensure_name_available(new_parent, &name, Some(id))?;
        let final_len = if old_parent == new_parent {
            self.sibling_len(new_parent).saturating_sub(1)
        } else {
            self.sibling_len(new_parent)
        };
        if let Some(requested_index) = index {
            if requested_index > final_len {
                return Err(TreeError::IndexOutOfBounds {
                    parent: new_parent,
                    index: requested_index,
                    len: final_len,
                });
            }
        }
        match old_parent {
            Some(parent_id) => {
                if let Some(parent) = self.nodes.get_mut(&parent_id) {
                    if let Some(position) = parent.children.iter().position(|&child| child == id) {
                        parent.children.remove(position);
                    }
                }
            }
            None => {
                if let Some(position) = self.top_level.iter().position(|&child| child == id) {
                    self.top_level.remove(position);
                }
            }
        }
        let insert_index = match index {
            Some(requested_index) => requested_index,
            None => self.default_insertion_index(new_parent, kind, &name),
        };
        match new_parent {
            Some(parent_id) => {
                let parent = self
                    .nodes
                    .get_mut(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?;
                parent.children.insert(insert_index, id);
            }
            None => self.top_level.insert(insert_index, id),
        }
        let new_path = match new_parent {
            Some(parent_id) => {
                let parent = self
                    .nodes
                    .get(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?;
                format!("{}/{name}", parent.relative_path)
            }
            None => name,
        };
        if old_parent != new_parent {
            let retired_files: Vec<(String, u64)> = subtree
                .iter()
                .filter_map(|&node_id| {
                    let node = self.nodes.get(&node_id)?;
                    (node.kind == NodeKind::File)
                        .then(|| (node.relative_path.clone(), node.content_revision))
                })
                .collect();
            for (path, revision) in retired_files {
                self.retire_file_revision(&path, revision);
            }
        }
        for node_id in subtree {
            let Some(node) = self.nodes.get_mut(&node_id) else {
                continue;
            };
            if node_id == id {
                node.parent = new_parent;
                node.relative_path = new_path.clone();
            } else if let Some(suffix) = node
                .relative_path
                .strip_prefix(old_path.as_str())
                .filter(|suffix| suffix.starts_with('/'))
            {
                node.relative_path = format!("{new_path}{suffix}");
            }
        }
        match (old_parent, new_parent) {
            (None, Some(_)) => {
                self.anchors.remove(&id);
            }
            (Some(_), None) => {
                if let Some(anchor) = new_root_anchor {
                    self.anchors.insert(id, anchor);
                }
            }
            _ => {}
        }
        Ok(insert_index)
    }

    pub fn reorder_child(
        &mut self,
        parent: Option<NodeId>,
        child: NodeId,
        new_index: usize,
    ) -> Result<(), TreeError> {
        self.validate_container(parent)?;
        let len = self.sibling_len(parent);
        if new_index >= len {
            return Err(TreeError::IndexOutOfBounds {
                parent,
                index: new_index,
                len,
            });
        }
        let current_index = self
            .sibling_ids(parent)
            .and_then(|siblings| siblings.iter().position(|&candidate| candidate == child))
            .ok_or(TreeError::NotAChild(child))?;
        if current_index == new_index {
            return Ok(());
        }
        match parent {
            Some(parent_id) => {
                let folder = self
                    .nodes
                    .get_mut(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?;
                folder.children.remove(current_index);
                folder.children.insert(new_index, child);
            }
            None => {
                self.top_level.remove(current_index);
                self.top_level.insert(new_index, child);
            }
        }
        Ok(())
    }

    pub fn set_child_order(
        &mut self,
        parent: Option<NodeId>,
        order: &[NodeId],
    ) -> Result<(), TreeError> {
        self.validate_container(parent)?;
        let current: Vec<NodeId> = match self.sibling_ids(parent) {
            Some(siblings) => siblings.to_vec(),
            None => Vec::new(),
        };
        if order.len() != current.len() {
            return Err(TreeError::InvalidChildOrder);
        }
        let mut seen = HashSet::with_capacity(order.len());
        for &child in order {
            if !current.contains(&child) || !seen.insert(child) {
                return Err(TreeError::InvalidChildOrder);
            }
        }
        match parent {
            Some(parent_id) => {
                let folder = self
                    .nodes
                    .get_mut(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?;
                folder.children = order.to_vec();
            }
            None => {
                self.top_level = order.to_vec();
            }
        }
        Ok(())
    }

    pub fn reconcile(&mut self, observed: &[ObservedEntry]) -> Result<ReconcileReport, TreeError> {
        let mut observed_by_path: HashMap<String, ObservedEntry> =
            HashMap::with_capacity(observed.len());
        for entry in observed {
            let normalized =
                normalize_relative_path(&entry.relative_path).map_err(TreeError::InvalidPath)?;
            if observed_by_path.contains_key(&normalized) {
                return Err(TreeError::DuplicateObservedPath(normalized));
            }
            let mut entry = entry.clone();
            entry.relative_path = normalized.clone();
            observed_by_path.insert(normalized, entry);
        }

        let mut existing: Vec<(NodeId, String, NodeKind, Option<NodeId>)> = self
            .nodes
            .values()
            .map(|node| (node.id, node.relative_path.clone(), node.kind, node.parent))
            .collect();
        existing.sort_by(|first, second| {
            path_depth(&first.1)
                .cmp(&path_depth(&second.1))
                .then_with(|| first.1.cmp(&second.1))
        });

        let mut kept: HashMap<NodeId, bool> = HashMap::with_capacity(existing.len());
        for &(id, ref path, kind, parent) in &existing {
            let parent_kept = parent
                .map(|parent_id| kept.get(&parent_id).copied().unwrap_or(false))
                .unwrap_or(true);
            let same_kind = observed_by_path
                .get(path)
                .map(|entry| entry.kind == kind)
                .unwrap_or(false);
            kept.insert(id, parent_kept && same_kind);
        }

        let mut report = ReconcileReport::default();
        let removal_roots: Vec<NodeId> = existing
            .iter()
            .filter_map(|(id, _, _, parent)| {
                let is_kept = kept.get(id).copied().unwrap_or(false);
                let parent_kept = (*parent)
                    .map(|parent_id| kept.get(&parent_id).copied().unwrap_or(false))
                    .unwrap_or(true);
                (!is_kept && parent_kept).then_some(*id)
            })
            .collect();
        for id in removal_roots {
            if self.remove_subtree(id).is_some() {
                report.removed.push(id);
            }
        }

        for &(id, ref path, kind, _) in &existing {
            if !kept.get(&id).copied().unwrap_or(false) {
                continue;
            }
            let Some(entry) = observed_by_path.get(path) else {
                continue;
            };
            let Some(metadata) = entry.metadata.clone() else {
                continue;
            };
            let metadata_changed = self
                .nodes
                .get(&id)
                .map(|node| node.metadata.as_ref() != Some(&metadata))
                .unwrap_or(false);
            if metadata_changed {
                let mut changed_revision = None;
                if let Some(node) = self.nodes.get_mut(&id) {
                    node.metadata = Some(metadata);
                    if kind == NodeKind::File {
                        node.content_revision = node.content_revision.saturating_add(1);
                        changed_revision = Some(node.content_revision);
                    }
                }
                if let Some(revision) = changed_revision {
                    self.observe_content_revision(revision);
                    report.content_changed.push(id);
                }
            }
        }

        let kept_paths: HashSet<String> = existing
            .iter()
            .filter(|(id, _, _, _)| kept.get(id).copied().unwrap_or(false))
            .map(|(_, path, _, _)| path.to_string())
            .collect();
        let mut sorted_observed: Vec<&ObservedEntry> = observed_by_path.values().collect();
        sorted_observed.sort_by(|first, second| {
            path_depth(&first.relative_path)
                .cmp(&path_depth(&second.relative_path))
                .then_with(|| first.relative_path.cmp(&second.relative_path))
        });
        for entry in sorted_observed {
            if kept_paths.contains(&entry.relative_path) {
                continue;
            }
            let name = file_name_from_path(&entry.relative_path)
                .ok_or(TreeError::InvalidName(PathError::Empty))?
                .to_string();
            validate_name(&name).map_err(TreeError::InvalidName)?;
            let parent_id = match parent_relative_path(&entry.relative_path) {
                Some(parent_path) => {
                    let parent_id = self
                        .node_by_path(parent_path)
                        .ok_or_else(|| TreeError::MissingParent(parent_path.to_string()))?;
                    let parent = self
                        .nodes
                        .get(&parent_id)
                        .ok_or(TreeError::UnknownParent(parent_id))?;
                    if parent.kind != NodeKind::Folder {
                        return Err(TreeError::NotAFolder(parent_id));
                    }
                    Some(parent_id)
                }
                None => None,
            };
            self.ensure_name_available(parent_id, &name, None)?;
            let index = self.default_insertion_index(parent_id, entry.kind, &name);
            let id = self.create_node(
                entry.kind,
                name,
                parent_id,
                index,
                0,
                entry.metadata.clone(),
            )?;
            report.created.push(id);
            if parent_id.is_none() {
                report.created_top_level.push(id);
            }
        }
        Ok(report)
    }

    fn sibling_ids(&self, parent: Option<NodeId>) -> Option<&[NodeId]> {
        match parent {
            Some(parent_id) => self
                .nodes
                .get(&parent_id)
                .map(|node| node.children.as_slice()),
            None => Some(self.top_level.as_slice()),
        }
    }

    fn sibling_len(&self, parent: Option<NodeId>) -> usize {
        self.sibling_ids(parent)
            .map(|siblings| siblings.len())
            .unwrap_or(0)
    }

    fn validate_parent(&self, parent: Option<NodeId>) -> Result<(), TreeError> {
        if let Some(parent_id) = parent {
            let node = self
                .nodes
                .get(&parent_id)
                .ok_or(TreeError::UnknownParent(parent_id))?;
            if node.kind != NodeKind::Folder {
                return Err(TreeError::NotAFolder(parent_id));
            }
        }
        Ok(())
    }

    fn validate_container(&self, parent: Option<NodeId>) -> Result<(), TreeError> {
        match parent {
            Some(parent_id) => {
                let node = self
                    .nodes
                    .get(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?;
                if node.kind != NodeKind::Folder {
                    return Err(TreeError::NotAFolder(parent_id));
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    fn ensure_name_available(
        &self,
        parent: Option<NodeId>,
        name: &str,
        exclude: Option<NodeId>,
    ) -> Result<(), TreeError> {
        let Some(siblings) = self.sibling_ids(parent) else {
            return Ok(());
        };
        for &sibling_id in siblings {
            if Some(sibling_id) == exclude {
                continue;
            }
            if let Some(sibling) = self.nodes.get(&sibling_id) {
                if sibling.name == name {
                    return Err(TreeError::NameConflict(name.to_string()));
                }
            }
        }
        Ok(())
    }

    fn default_insertion_index(&self, parent: Option<NodeId>, kind: NodeKind, name: &str) -> usize {
        let Some(siblings) = self.sibling_ids(parent) else {
            return 0;
        };
        for (index, &sibling_id) in siblings.iter().enumerate() {
            if let Some(sibling) = self.nodes.get(&sibling_id) {
                if compare_sort_key(kind, name, sibling.kind, &sibling.name) == Ordering::Less {
                    return index;
                }
            }
        }
        siblings.len()
    }

    fn create_node(
        &mut self,
        kind: NodeKind,
        name: String,
        parent: Option<NodeId>,
        index: usize,
        content_revision: u64,
        metadata: Option<NodeMetadata>,
    ) -> Result<NodeId, TreeError> {
        let parent_path = match parent {
            Some(parent_id) => {
                let parent_node = self
                    .nodes
                    .get(&parent_id)
                    .ok_or(TreeError::UnknownParent(parent_id))?;
                if parent_node.kind != NodeKind::Folder {
                    return Err(TreeError::NotAFolder(parent_id));
                }
                Some(parent_node.relative_path.clone())
            }
            None => None,
        };
        let len = self.sibling_len(parent);
        if index > len {
            return Err(TreeError::IndexOutOfBounds { parent, index, len });
        }
        let relative_path = match parent_path {
            Some(path) => format!("{path}/{name}"),
            None => name.clone(),
        };
        let content_revision =
            self.reserve_new_node_revision(kind, &relative_path, content_revision);
        let top_level_anchor = if parent.is_none() {
            let occupied = self.top_level_anchor_points();
            Some(place_anchor(
                self.anchor_center,
                &occupied,
                self.anchor_clearance,
            ))
        } else {
            None
        };
        let id = self.ids.next_node();
        let node = Node {
            id,
            kind,
            name,
            relative_path,
            parent,
            children: Vec::new(),
            expanded: false,
            content_revision,
            metadata,
        };
        self.nodes.insert(id, node);
        match parent {
            Some(parent_id) => {
                if let Some(parent_node) = self.nodes.get_mut(&parent_id) {
                    parent_node.children.insert(index, id);
                }
            }
            None => {
                self.top_level.insert(index, id);
                if let Some(anchor) = top_level_anchor {
                    self.anchors.insert(id, anchor);
                }
            }
        }
        Ok(id)
    }

    fn observe_content_revision(&mut self, revision: u64) {
        let next = revision.saturating_add(1);
        if next > self.next_content_revision {
            self.next_content_revision = next;
        }
    }

    fn retire_file_revision(&mut self, relative_path: &str, revision: u64) {
        let entry = self
            .retired_file_revisions
            .entry(relative_path.to_string())
            .or_insert(0);
        if revision > *entry {
            *entry = revision;
        }
        self.observe_content_revision(revision);
    }

    fn reserve_new_node_revision(
        &mut self,
        kind: NodeKind,
        relative_path: &str,
        requested: u64,
    ) -> u64 {
        if kind != NodeKind::File {
            self.observe_content_revision(requested);
            return requested;
        }
        let retired = self
            .retired_file_revisions
            .get(relative_path)
            .copied()
            .unwrap_or(0);
        if requested == 0 || requested <= retired {
            let floor = retired.saturating_add(1);
            let allocated = self.allocate_content_revision().max(floor);
            self.observe_content_revision(allocated);
            allocated
        } else {
            self.observe_content_revision(requested);
            requested
        }
    }

    fn collect_subtree(&self, node: NodeId, ids: &mut Vec<NodeId>) {
        let Some(data) = self.nodes.get(&node) else {
            return;
        };
        ids.push(node);
        for &child in &data.children {
            self.collect_subtree(child, ids);
        }
    }

    fn collect_visible(&self, node: NodeId, visible: &mut Vec<NodeId>) {
        let Some(data) = self.nodes.get(&node) else {
            return;
        };
        visible.push(node);
        if data.kind == NodeKind::Folder && data.expanded {
            for &child in &data.children {
                self.collect_visible(child, visible);
            }
        }
    }
}

impl Default for WorkspaceTree {
    fn default() -> Self {
        Self::new()
    }
}

fn compare_sort_key(
    first_kind: NodeKind,
    first_name: &str,
    second_kind: NodeKind,
    second_name: &str,
) -> Ordering {
    first_kind
        .sort_rank()
        .cmp(&second_kind.sort_rank())
        .then_with(|| first_name.to_lowercase().cmp(&second_name.to_lowercase()))
        .then_with(|| first_name.cmp(second_name))
}

fn path_depth(path: &str) -> usize {
    path.bytes().filter(|&byte| byte == b'/').count() + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::Folder, name, parent, 0).unwrap()
    }

    fn file(tree: &mut WorkspaceTree, name: &str, parent: Option<NodeId>) -> NodeId {
        tree.insert_node(NodeKind::File, name, parent, 0).unwrap()
    }

    #[test]
    fn default_insertion_places_folders_before_files_and_sorts_groups() {
        let mut tree = WorkspaceTree::new();
        let parent = folder(&mut tree, "parent", None);
        let file_z = file(&mut tree, "zebra", Some(parent));
        let file_a = file(&mut tree, "apple", Some(parent));
        let folder_b = folder(&mut tree, "beta", Some(parent));
        let folder_a = folder(&mut tree, "alpha", Some(parent));
        let file_m = file(&mut tree, "mango", Some(parent));
        let folder_c = folder(&mut tree, "gamma", Some(parent));
        assert_eq!(
            tree.children(parent).unwrap(),
            &[folder_a, folder_b, folder_c, file_a, file_m, file_z]
        );
    }

    #[test]
    fn explicit_index_insertion_preserves_surrounding_order() {
        let mut tree = WorkspaceTree::new();
        let parent = folder(&mut tree, "parent", None);
        let first = file(&mut tree, "first", Some(parent));
        let second = file(&mut tree, "second", Some(parent));
        let third = file(&mut tree, "third", Some(parent));
        let inserted = tree
            .insert_node_at(NodeKind::File, "inserted", Some(parent), 1, 0)
            .unwrap();
        let head = tree
            .insert_node_at(NodeKind::File, "head", Some(parent), 0, 0)
            .unwrap();
        assert_eq!(
            tree.children(parent).unwrap(),
            &[head, first, inserted, second, third]
        );
    }

    #[test]
    fn removal_preserves_surviving_order_and_closes_gap() {
        let mut tree = WorkspaceTree::new();
        let parent = folder(&mut tree, "parent", None);
        let first = file(&mut tree, "a", Some(parent));
        let middle = file(&mut tree, "b", Some(parent));
        let last = file(&mut tree, "c", Some(parent));
        let removed = tree.remove_subtree(middle).unwrap();
        assert_eq!(removed.parent, Some(parent));
        assert_eq!(removed.index, Some(1));
        assert!(!tree.contains(middle));
        assert_eq!(tree.children(parent).unwrap(), &[first, last]);
    }

    #[test]
    fn reconciliation_preserves_identity_expansion_and_surviving_order() {
        let mut tree = WorkspaceTree::new();
        let root = folder(&mut tree, "root", None);
        let sub = folder(&mut tree, "sub", Some(root));
        let first = file(&mut tree, "b", Some(sub));
        let second = file(&mut tree, "a", Some(sub));
        tree.set_expanded(root, true).unwrap();
        tree.set_child_order(Some(sub), &[first, second]).unwrap();
        tree.set_metadata(first, Some(NodeMetadata::new(10, None)))
            .unwrap();
        let root_anchor = Point::new(12.0, -3.0);
        tree.set_anchor(root, root_anchor).unwrap();
        let first_revision = tree.node(first).unwrap().content_revision;
        let observed = vec![
            ObservedEntry::new("root", NodeKind::Folder),
            ObservedEntry::new("root/sub", NodeKind::Folder),
            ObservedEntry::new("root/sub/b", NodeKind::File)
                .with_metadata(NodeMetadata::new(20, None)),
            ObservedEntry::new("root/sub/a", NodeKind::File),
            ObservedEntry::new("root/sub/c", NodeKind::File),
        ];
        let report = tree.reconcile(&observed).unwrap();
        assert_eq!(tree.node_by_path("root"), Some(root));
        assert_eq!(tree.node_by_path("root/sub"), Some(sub));
        assert_eq!(tree.node_by_path("root/sub/b"), Some(first));
        assert_eq!(tree.node_by_path("root/sub/a"), Some(second));
        assert!(tree.is_expanded(root));
        assert_eq!(&tree.children(sub).unwrap()[..2], &[first, second]);
        let third = tree.node_by_path("root/sub/c").unwrap();
        assert_eq!(tree.children(sub).unwrap(), &[first, second, third]);
        assert_eq!(tree.anchor(root), Some(root_anchor));
        assert_eq!(
            tree.node(first).unwrap().content_revision,
            first_revision + 1
        );
        assert_eq!(report.content_changed, vec![first]);
        assert_eq!(report.created, vec![third]);
        assert!(report.removed.is_empty());
    }

    #[test]
    fn external_path_rename_is_removal_plus_creation() {
        let mut tree = WorkspaceTree::new();
        let old = file(&mut tree, "old.txt", None);
        let observed = vec![ObservedEntry::new("new.txt", NodeKind::File)];
        let report = tree.reconcile(&observed).unwrap();
        assert_eq!(report.removed, vec![old]);
        assert!(!tree.contains(old));
        let new_id = tree.node_by_path("new.txt").unwrap();
        assert_ne!(new_id, old);
        assert_eq!(report.created, vec![new_id]);
        assert_eq!(report.created_top_level, vec![new_id]);
    }

    #[test]
    fn structure_derivation_includes_collapsed_descendants() {
        let mut tree = WorkspaceTree::new();
        let root = folder(&mut tree, "root", None);
        let child = folder(&mut tree, "child", Some(root));
        let grandchild = file(&mut tree, "leaf.txt", Some(child));
        let top_file = file(&mut tree, "top.txt", None);
        assert!(!tree.is_expanded(root));
        assert!(!tree.is_expanded(child));
        let structures = tree.structures();
        assert_eq!(structures.len(), 2);
        let root_structure = structures
            .iter()
            .find(|structure| structure.root == root)
            .unwrap();
        assert_eq!(root_structure.id, StructureId::from_node(root));
        assert_eq!(root_structure.nodes, vec![root, child, grandchild]);
        assert!(root_structure.contains(grandchild));
        let file_structure = structures
            .iter()
            .find(|structure| structure.root == top_file)
            .unwrap();
        assert_eq!(file_structure.nodes, vec![top_file]);
        assert_eq!(
            tree.structure_for(grandchild),
            Some(StructureId::from_node(root))
        );
    }

    #[test]
    fn relative_path_validation_rejects_invalid_shapes() {
        assert_eq!(normalize_relative_path("a//b/"), Ok("a/b".to_string()));
        assert_eq!(validate_relative_path("dir/file.txt"), Ok(()));
        assert_eq!(validate_relative_path(""), Err(PathError::Empty));
        assert_eq!(
            validate_relative_path("/absolute"),
            Err(PathError::Absolute)
        );
        assert_eq!(
            validate_relative_path("."),
            Err(PathError::CurrentDirectory)
        );
        assert_eq!(
            validate_relative_path("a/./b"),
            Err(PathError::CurrentDirectory)
        );
        assert_eq!(
            validate_relative_path(".."),
            Err(PathError::ParentDirectory)
        );
        assert_eq!(
            validate_relative_path("a/../b"),
            Err(PathError::ParentDirectory)
        );
        assert_eq!(validate_relative_path("a\0b"), Err(PathError::Nul));
    }

    #[test]
    fn resolve_within_root_rejects_canonical_escape_through_symlink() {
        let unique = format!(
            "desktop-scratchpad-tree-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let base = std::env::temp_dir().join(unique);
        let root = base.join("root");
        let outside = base.join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        let result = resolve_within_root(&root, "escape/file.txt");
        assert_eq!(result, Err(PathError::EscapesRoot));
        assert_eq!(
            validate_relative_path_within_root(&root, "escape/file.txt"),
            Err(PathError::EscapesRoot)
        );
        let inside = resolve_within_root(&root, "inside/file.txt").unwrap();
        assert_eq!(inside, root.canonicalize().unwrap().join("inside/file.txt"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn reparent_rejects_cycles_and_updates_paths() {
        let mut tree = WorkspaceTree::new();
        let outer = folder(&mut tree, "outer", None);
        let inner = folder(&mut tree, "inner", Some(outer));
        let leaf = file(&mut tree, "leaf.txt", Some(inner));
        assert_eq!(
            tree.reparent(outer, Some(inner), None),
            Err(TreeError::WouldCreateCycle)
        );
        assert_eq!(
            tree.reparent(outer, Some(outer), None),
            Err(TreeError::WouldCreateCycle)
        );
        let moved = tree.reparent(leaf, None, None).unwrap();
        assert_eq!(moved, 1);
        assert_eq!(tree.path_of(leaf), Some("leaf.txt"));
        assert_eq!(tree.parent(leaf), None);
        assert!(tree.anchor(leaf).is_some());
        assert!(tree.children(inner).unwrap().is_empty());
    }

    #[test]
    fn top_level_anchors_distribute_new_nodes_near_center_without_conflict() {
        let mut tree = WorkspaceTree::new();
        let center = Point::new(100.0, 50.0);
        tree.set_anchor_placement(center, 40.0);
        let first = folder(&mut tree, "first", None);
        let second = file(&mut tree, "second.txt", None);
        let third = folder(&mut tree, "third", None);
        assert_eq!(tree.anchor(first), Some(center));
        let second_anchor = tree.anchor(second).unwrap();
        let third_anchor = tree.anchor(third).unwrap();
        assert!(second_anchor.distance_to(center) >= 40.0);
        assert!(third_anchor.distance_to(center) >= 40.0);
        assert!(second_anchor.distance_to(third_anchor) >= 40.0);
    }

    #[test]
    fn move_to_root_anchors_follow_rendered_positions_and_avoid_collisions() {
        let mut tree = WorkspaceTree::new();
        tree.set_anchor_placement(Point::new(0.0, 0.0), 40.0);
        let container = folder(&mut tree, "container", None);
        tree.set_anchor(container, Point::new(500.0, 500.0))
            .unwrap();
        let first = file(&mut tree, "a.txt", Some(container));
        let second = file(&mut tree, "b.txt", Some(container));
        let rendered = HashMap::from([
            (first, Point::new(10.0, 20.0)),
            (second, Point::new(10.0, 20.0)),
        ]);
        let anchors = tree
            .move_to_root_with_anchors(&[first, second], &rendered)
            .unwrap();
        assert_eq!(tree.parent(first), None);
        assert_eq!(tree.parent(second), None);
        assert_eq!(anchors.get(&first).copied(), Some(Point::new(10.0, 20.0)));
        let first_anchor = anchors[&first];
        let second_anchor = anchors[&second];
        assert!(first_anchor.distance_to(second_anchor) >= 40.0);
        assert!(first_anchor.distance_to(Point::new(500.0, 500.0)) >= 40.0);
        assert_eq!(tree.anchor(first), Some(first_anchor));
        assert_eq!(tree.anchor(second), Some(second_anchor));
    }

    #[test]
    fn recreated_and_inserted_files_never_reuse_retired_revisions() {
        let mut tree = WorkspaceTree::new();
        let old = file(&mut tree, "note.txt", None);
        let old_revision = tree.node(old).unwrap().content_revision;
        assert_eq!(old_revision, 1);
        tree.remove_subtree(old).unwrap();
        let report = tree
            .reconcile(&[ObservedEntry::new("note.txt", NodeKind::File)])
            .unwrap();
        let recreated = report.created[0];
        let recreated_revision = tree.node(recreated).unwrap().content_revision;
        assert!(recreated_revision > old_revision);
        tree.remove_subtree(recreated).unwrap();
        let inserted = tree
            .insert_node(NodeKind::File, "note.txt", None, 1)
            .unwrap();
        let inserted_revision = tree.node(inserted).unwrap().content_revision;
        assert!(inserted_revision > recreated_revision);
        tree.reconcile(&[ObservedEntry::new("note.txt", NodeKind::File)
            .with_metadata(NodeMetadata::new(5, None))])
            .unwrap();
        assert_eq!(
            tree.node(inserted).unwrap().content_revision,
            inserted_revision + 1
        );
    }

    #[test]
    fn reconciled_new_files_receive_distinct_monotonic_revisions() {
        let mut tree = WorkspaceTree::new();
        let report = tree
            .reconcile(&[
                ObservedEntry::new("a.txt", NodeKind::File),
                ObservedEntry::new("b.txt", NodeKind::File),
                ObservedEntry::new("c.txt", NodeKind::File),
            ])
            .unwrap();
        let revisions: Vec<u64> = report
            .created
            .iter()
            .map(|&id| tree.node(id).unwrap().content_revision)
            .collect();
        assert_eq!(revisions.len(), 3);
        assert!(revisions.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
