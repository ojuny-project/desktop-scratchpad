use std::collections::BTreeSet;
use std::fmt;

use crate::core::ids::NodeId;
use crate::core::tree::{TreeError, WorkspaceTree};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommandId(u64);

impl CommandId {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl fmt::Display for CommandId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "command:{}", self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CommandKind {
    CreateFolder,
    CreateFile,
    Rename,
    Trash,
    CopyEntries,
    MoveEntries,
    ImportEntries,
    Reorder,
    MoveAnchor,
    Undo,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandScope {
    pub nodes: BTreeSet<NodeId>,
    pub paths: Vec<String>,
}

impl CommandScope {
    pub fn new(
        nodes: impl IntoIterator<Item = NodeId>,
        paths: impl IntoIterator<Item = String>,
    ) -> Self {
        let mut normalized: Vec<String> = paths
            .into_iter()
            .map(|path| normalize_scope_path(&path))
            .collect();
        normalized.sort();
        normalized.dedup();
        Self {
            nodes: nodes.into_iter().collect(),
            paths: normalized,
        }
    }

    pub fn from_nodes(nodes: impl IntoIterator<Item = NodeId>) -> Self {
        Self::new(nodes, Vec::new())
    }

    pub fn from_paths(paths: impl IntoIterator<Item = String>) -> Self {
        Self::new(Vec::new(), paths)
    }

    pub fn with_node(mut self, node: NodeId) -> Self {
        self.nodes.insert(node);
        self
    }

    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        let path: String = path.into();
        let normalized = normalize_scope_path(&path);
        if !self.paths.contains(&normalized) {
            self.paths.push(normalized);
            self.paths.sort();
        }
        self
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty() && self.paths.is_empty()
    }

    pub fn conflicts_with(&self, other: &Self) -> bool {
        if !self.nodes.is_disjoint(&other.nodes) {
            return true;
        }
        self.paths.iter().any(|first| {
            other
                .paths
                .iter()
                .any(|second| paths_overlap(first, second))
        })
    }
}

fn normalize_scope_path(path: &str) -> String {
    path.trim_matches('/').to_string()
}

fn paths_overlap(first: &str, second: &str) -> bool {
    if first.is_empty() || second.is_empty() {
        return true;
    }
    is_same_or_descendant_path(first, second) || is_same_or_descendant_path(second, first)
}

fn is_same_or_descendant_path(ancestor: &str, candidate: &str) -> bool {
    candidate == ancestor
        || (candidate.len() > ancestor.len()
            && candidate.starts_with(ancestor)
            && candidate.as_bytes()[ancestor.len()] == b'/')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CommandError {
    UnknownCommand(CommandId),
    Conflict {
        pending: CommandId,
        pending_kind: CommandKind,
        requested_kind: CommandKind,
    },
}

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownCommand(id) => write!(formatter, "unknown pending command {id}"),
            Self::Conflict {
                pending,
                pending_kind,
                requested_kind,
            } => write!(
                formatter,
                "command {pending:?} is still pending while {pending_kind:?} conflicts with {requested_kind:?}"
            ),
        }
    }
}

impl std::error::Error for CommandError {}

#[derive(Clone, Debug)]
pub struct PendingCommand {
    id: CommandId,
    kind: CommandKind,
    scope: CommandScope,
    preview: WorkspaceTree,
}

impl PendingCommand {
    pub fn id(&self) -> CommandId {
        self.id
    }

    pub fn kind(&self) -> CommandKind {
        self.kind
    }

    pub fn scope(&self) -> &CommandScope {
        &self.scope
    }

    pub fn preview(&self) -> &WorkspaceTree {
        &self.preview
    }

    pub fn preview_mut(&mut self) -> &mut WorkspaceTree {
        &mut self.preview
    }

    pub fn into_preview(self) -> WorkspaceTree {
        self.preview
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandCommit {
    pub id: CommandId,
    pub kind: CommandKind,
    pub scope: CommandScope,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandRollback {
    pub id: CommandId,
    pub kind: CommandKind,
    pub scope: CommandScope,
}

#[derive(Clone, Debug)]
pub struct PendingCommands {
    next_id: u64,
    pending: Option<PendingCommand>,
}

impl Default for PendingCommands {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingCommands {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            pending: None,
        }
    }

    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub fn pending_id(&self) -> Option<CommandId> {
        self.pending.as_ref().map(|command| command.id)
    }

    pub fn pending(&self) -> Option<&PendingCommand> {
        self.pending.as_ref()
    }

    pub fn preview(&self) -> Option<&WorkspaceTree> {
        self.pending.as_ref().map(PendingCommand::preview)
    }

    pub fn begin(
        &mut self,
        kind: CommandKind,
        scope: CommandScope,
        preview: WorkspaceTree,
    ) -> Result<CommandId, CommandError> {
        if let Some(existing) = &self.pending {
            return Err(CommandError::Conflict {
                pending: existing.id,
                pending_kind: existing.kind,
                requested_kind: kind,
            });
        }
        let id = CommandId::new(self.next_id.max(1));
        self.next_id = id.raw().saturating_add(1);
        self.pending = Some(PendingCommand {
            id,
            kind,
            scope,
            preview,
        });
        Ok(id)
    }

    pub fn update_preview(
        &mut self,
        id: CommandId,
        preview: WorkspaceTree,
    ) -> Result<(), CommandError> {
        let pending = self
            .pending
            .as_mut()
            .ok_or(CommandError::UnknownCommand(id))?;
        if pending.id != id {
            return Err(CommandError::UnknownCommand(id));
        }
        pending.preview = preview;
        Ok(())
    }

    pub fn commit(
        &mut self,
        id: CommandId,
        live_tree: &mut WorkspaceTree,
    ) -> Result<CommandCommit, CommandError> {
        let pending = self.take(id)?;
        *live_tree = pending.preview;
        Ok(CommandCommit {
            id: pending.id,
            kind: pending.kind,
            scope: pending.scope,
        })
    }

    pub fn rollback(&mut self, id: CommandId) -> Result<CommandRollback, CommandError> {
        let pending = self.take(id)?;
        Ok(CommandRollback {
            id: pending.id,
            kind: pending.kind,
            scope: pending.scope,
        })
    }

    fn take(&mut self, id: CommandId) -> Result<PendingCommand, CommandError> {
        if self.pending.as_ref().map(PendingCommand::id) != Some(id) {
            return Err(CommandError::UnknownCommand(id));
        }
        self.pending.take().ok_or(CommandError::UnknownCommand(id))
    }
}

pub fn build_preview<F>(committed: &WorkspaceTree, mutate: F) -> Result<WorkspaceTree, TreeError>
where
    F: FnOnce(&mut WorkspaceTree) -> Result<(), TreeError>,
{
    let mut preview = committed.clone();
    mutate(&mut preview)?;
    Ok(preview)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tree::NodeKind;

    fn tree_with_file() -> (WorkspaceTree, NodeId) {
        let mut tree = WorkspaceTree::new();
        let folder = tree.insert_node(NodeKind::Folder, "docs", None, 0).unwrap();
        let file = tree
            .insert_node(NodeKind::File, "draft.txt", Some(folder), 1)
            .unwrap();
        (tree, file)
    }

    #[test]
    fn pending_preview_does_not_mutate_committed_tree_until_commit() {
        let (committed, file) = tree_with_file();
        let preview =
            build_preview(&committed, |tree| tree.rename_node(file, "final.txt")).unwrap();
        let mut commands = PendingCommands::new();
        let scope = CommandScope::from_paths(["docs/draft.txt".to_string()]);
        let id = commands
            .begin(CommandKind::Rename, scope.clone(), preview)
            .unwrap();
        assert!(commands.is_pending());
        assert_eq!(commands.pending_id(), Some(id));
        assert_eq!(commands.pending().unwrap().kind(), CommandKind::Rename);
        assert_eq!(commands.pending().unwrap().scope(), &scope);
        assert_eq!(
            commands.preview().unwrap().path_of(file),
            Some("docs/final.txt")
        );
        assert_eq!(committed.path_of(file), Some("docs/draft.txt"));

        let mut live = committed.clone();
        let commit = commands.commit(id, &mut live).unwrap();
        assert_eq!(commit.id, id);
        assert_eq!(commit.kind, CommandKind::Rename);
        assert_eq!(commit.scope, scope);
        assert!(!commands.is_pending());
        assert_eq!(live.path_of(file), Some("docs/final.txt"));
    }

    #[test]
    fn rollback_discards_preview_without_mutating_committed_tree() {
        let (committed, file) = tree_with_file();
        let preview =
            build_preview(&committed, |tree| tree.rename_node(file, "final.txt")).unwrap();
        let mut commands = PendingCommands::new();
        let id = commands
            .begin(
                CommandKind::Rename,
                CommandScope::from_nodes([file]),
                preview,
            )
            .unwrap();
        let replacement =
            build_preview(&committed, |tree| tree.rename_node(file, "other.txt")).unwrap();
        commands.update_preview(id, replacement).unwrap();
        assert_eq!(
            commands.preview().unwrap().path_of(file),
            Some("docs/other.txt")
        );

        let mut live = committed.clone();
        let rollback = commands.rollback(id).unwrap();
        assert_eq!(rollback.id, id);
        assert_eq!(rollback.kind, CommandKind::Rename);
        assert_eq!(live.path_of(file), Some("docs/draft.txt"));
        assert!(!commands.is_pending());
        assert_eq!(
            commands.commit(id, &mut live),
            Err(CommandError::UnknownCommand(id))
        );
        assert_eq!(live.path_of(file), Some("docs/draft.txt"));
    }

    #[test]
    fn pending_command_conflicts_with_new_begin_until_commit_or_rollback() {
        let (committed, file) = tree_with_file();
        let preview =
            build_preview(&committed, |tree| tree.rename_node(file, "final.txt")).unwrap();
        let mut commands = PendingCommands::new();
        let first = commands
            .begin(
                CommandKind::Rename,
                CommandScope::from_paths(["docs/draft.txt".to_string()]),
                preview,
            )
            .unwrap();
        let error = commands
            .begin(
                CommandKind::MoveEntries,
                CommandScope::from_paths(["docs".to_string()]),
                committed.clone(),
            )
            .unwrap_err();
        assert_eq!(
            error,
            CommandError::Conflict {
                pending: first,
                pending_kind: CommandKind::Rename,
                requested_kind: CommandKind::MoveEntries,
            }
        );
        assert_eq!(commands.pending_id(), Some(first));
        assert_eq!(
            commands.rollback(CommandId::new(999)),
            Err(CommandError::UnknownCommand(CommandId::new(999)))
        );
        commands.rollback(first).unwrap();
        let second = commands
            .begin(
                CommandKind::MoveEntries,
                CommandScope::from_paths(["docs".to_string()]),
                committed.clone(),
            )
            .unwrap();
        assert!(second > first);
    }

    #[test]
    fn command_scopes_detect_node_path_ancestor_and_root_conflicts() {
        let node = NodeId::new(3);
        let by_node = CommandScope::from_nodes([node]);
        let same_node = CommandScope::new([node], Vec::new());
        let unknown_node = CommandScope::from_nodes([NodeId::new(4)]);
        assert!(by_node.conflicts_with(&same_node));
        assert!(!by_node.conflicts_with(&unknown_node));
        let ancestor = CommandScope::from_paths(["dir".to_string()]);
        let descendant = CommandScope::from_paths(["dir/nested/file.txt".to_string()]);
        let sibling = CommandScope::from_paths(["dir2/file.txt".to_string()]);
        assert!(ancestor.conflicts_with(&descendant));
        assert!(!ancestor.conflicts_with(&sibling));
        let root = CommandScope::from_paths(["/".to_string()]);
        assert!(root.conflicts_with(&descendant));
        assert!(CommandScope::default().is_empty());
    }
}
