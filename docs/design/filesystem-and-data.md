# Filesystem and Data Design

This document defines the workspace directory, the in-memory model, filesystem operations, trash, watching and reconciliation, change tracking, save and Copy Out, and undo records. File operations use GIO on Linux.

## Workspace directory

Each process creates one private, uniquely named workspace directory at launch.

- The workspace parent comes from the `workspace_parent` setting.
- When unset, the parent is the system temporary directory, equivalent to creating the workspace with `mktemp -d` semantics.
- When set, the parent must be an absolute path to an existing writable directory.
- The workspace directory name has a `desktop-scratchpad.` prefix and a random suffix generated with exclusive directory creation. It is created with user-only permissions.
- Failure to create the workspace is a startup error. The application reports the error and exits non-zero. It does not silently fall back to another location.
- The workspace root is canonicalized once at startup. All managed paths are relative to this root.
- While running with `downloads_link` enabled, the application creates `~/Downloads/scratchpad-link`, or `~/downloads/scratchpad-link` when only lowercase `downloads` exists, as a symlink to the workspace root. It is created only when the Downloads directory exists and the link path is unused. On close, the link is removed only if it still points to the workspace; an existing unrelated path is never overwritten or removed.

The workspace directory is deleted recursively on close after the close flow completes. Trashed entries are outside the workspace and are not deleted with it. There is no recovery of an abandoned workspace after an abnormal process termination.

## Model and filesystem authority

The workspace tree on disk is authoritative for file names, kinds, membership, and content. The GTK main thread owns the committed session model that mirrors the disk plus interface state.

### Node identity

Each node has a session-only `NodeId` and:

- `kind`: file or folder,
- `name`,
- `relative_path`,
- `parent: Option<NodeId>`,
- ordered `children: Vec<NodeId>` for folders,
- `expanded: bool` for folders,
- `content_revision: u64`,
- optional derived file metadata.

Top-level nodes have no parent. A top-level folder's descendants are still child nodes in the tree; structure membership is derived from the top-level root.

Relative paths use `/` separators and are validated before every operation:

- non-empty,
- not absolute,
- no `.` or `..` components,
- no NUL,
- canonicalized target remains inside the workspace root.

Operations reject sources or targets that resolve through a symlink outside the workspace. The application never follows symlinks during recursive copies or scans.

### Session metadata

The model also stores:

- `anchors: HashMap<NodeId, Point>` for top-level structure roots,
- `selection: BTreeSet<NodeId>` and `focus: Option<NodeId>`,
- per-folder child order inside the tree,
- per-folder expansion state,
- pending drag preview state,
- cut preview and internal clipboard payload,
- undo stack,
- saved snapshot for change tracking.

Anchors, child order, expansion, selection, and previews are not stored on disk.

### Rebuilding and reconciliation

A full scan enumerates the workspace tree without following symlinks. For each directory it records entries and file metadata. The main thread reconciles scan results against the session model:

- A relative path that still exists keeps its `NodeId` and all session metadata. This includes an external atomic replacement that writes a temporary file and renames it over the same path.
- If a surviving file's metadata or watcher content event indicates modification, its `content_revision` advances.
- New paths receive new node identities, default expansion state collapsed, and default sorted insertion into their parent. New top-level structures receive anchors near the viewport center or visible center with collision avoidance.
- Removed paths remove their nodes, descendants, lines, order entries, anchors, and pending preview references.
- External rename to a different path is handled as removal of the old path and creation of the new path. It does not preserve the old node identity or layout.
- Surviving sibling order is preserved. Removed children close their gap.

### Unsupported entries

The application never creates symlinks, sockets, FIFOs, devices, or other special files. Import refuses or skips them with a visible message. If an external application creates an unsupported entry inside the workspace, it is excluded from the tree model and reported as a workspace warning. Whole-tree Save and Copy Out refuse to run while unsupported entries are present so they cannot silently omit data.

## Filesystem operations

All operations run through the worker pool and conflict coordinator described in [architecture.md](architecture.md). A job resolves and validates paths when it starts and revalidates the final commit conditions before renaming or trashing.

### Common rules

- Mutations inside the workspace same filesystem use rename through GIO where possible, preserving data and atomicity.
- Copies use GIO recursive copy into a private staging directory on the destination filesystem, then move staged entries into their final names. Partial copies are removed from staging on failure.
- Copied files keep no source symlinks or special files.
- Errors map to user-facing messages and leave committed model state unchanged unless the filesystem operation already succeeded.
- Unique-name generation for internal collisions uses the stem plus ` (n)` before the extension, starting at 2 for files, and the full name plus ` (n)` for folders. Creation attempts exclusive names to avoid races.

### Create folder

Creates one directory with the requested name inside the target parent. The UI keeps the new node pending until the worker reports success. On success the node receives its default tree order, expansion state collapsed, and an anchor when top-level. A top-level anchor is placed near the viewport center or context click position, adjusted to avoid blocking other anchors. Failure removes the pending node and shows an error.

Undo record: created node identity, parent, insertion index, and anchor when top-level. Undo trashes the created folder after validating it is unchanged and empty of later operations, which LIFO undo guarantees.

### Rename

Renames one entry within its current parent using a filesystem rename. The destination path must not exist. The node keeps its identity, parent, order position, anchor, and expansion state.

Undo record: node identity, old name, new name. Undo renames back after validating the node still has the new name.

### Delete to trash

Delete moves selected entries and their descendants to the system trash through GIO trash.

Before trashing, the trash adapter records enough information to restore the exact trashed entries:

- source paths and node identities,
- expected trash directories for the workspace filesystem and home trash,
- a snapshot of candidate trash metadata before the operation.

After GIO trash returns, the adapter identifies newly created `.trashinfo` entries whose original path and deletion time match the operation and stores their trash file and metadata paths in the undo record. If identification is ambiguous, the delete still succeeds but its undo record is marked non-restorable.

Restore for Undo validates:

- the original path is free,
- the trash file and metadata still exist and still describe the original path,
- no newer entry occupies the restored expected names.

Restore moves the trashed file back through GIO and removes its `.trashinfo` metadata. Any failure leaves the trash entry in place and reports an error.

A delete undo record stores the deleted subtree snapshot needed to restore node identities, parent, order positions, anchors, and expansion states. Trash failure leaves the tree unchanged and shows an error.

### Internal copy and paste

Copying resolves each selected source and builds a staged recursive copy inside the target parent. On completion, each staged top-level entry is renamed to a unique final name. The resulting nodes get new identities and new content revisions. Source entries and metadata remain untouched.

Undo record: created node identities and paths, target parent, insertion indices, and top-level anchors if target was root. Undo moves created entries to the system trash after validating that they still match the created subtree state.

### Internal cut and paste, reparenting, Move to Root

Moving resolves source and destination parents and rejects:

- moving a folder into itself or a descendant,
- target parent inside the moved subtree,
- missing source,
- duplicate destination names.

Inside the workspace, moves use GIO rename. Source and target must share the workspace filesystem, which they do. The operation updates parent and order in one commit after the filesystem rename succeeds. Moved nodes keep identities and content revisions. Source parent ring and target parent ring recalculate. Top-level destinations receive anchors per interaction rules.

Undo record: each moved node identity, source parent and index, target parent and index, old anchors for affected structures, and new anchors when root-level. Undo reverses the filesystem moves and restores order and anchors after validation.

### Ring reorder

Ring reorder changes only session child order. It has no filesystem move and adds an undo record only when released in captured state:

- folder identity,
- order before,
- order after.

Undo restores the previous order after validating that the folder and child set still match. Layout recalculates automatically.

### Top-level anchor move

Moving a top-level structure in free space updates its anchor on release. No filesystem operation occurs. Undo record: structure identity, old anchor, new anchor. Undo restores the old anchor if the structure still exists and its current anchor matches the recorded new anchor.

### Clipboard-created text and image files

Plain-text and image clipboard content creates a new file in the focused target folder using worker staging and an atomic rename into place. The created file receives a new node identity and content revision. Import conflicts use the default unique-name rules.

- Text content is written verbatim as UTF-8 with no added trailing newline. Line endings returned by the clipboard are preserved. Empty text creates nothing.
- Image content is decoded from clipboard image data and encoded as PNG so alpha is preserved and every pasted image has the `.png` extension. Decode or encode failure creates nothing and reports an error.
- Default names are `Pasted Text.txt` and `Pasted Image.png` with numbered suffixes. Target folder insertion and root anchor placement follow the normal import rules.
- Partial staging output is removed on failure. The operation marks the workspace changed and records one `CreateEntries` undo record; Undo moves the created file to the system trash after validation.

### Archive extraction and decompression

Archive extraction and decompression run as worker jobs handled by the application executor.

- Supported archive formats are zip with stored or deflate entries, tar, tar.gz/tgz, tar.xz/txz, tar.bz2/tbz2, and tar.zst/tzst. Supported single-file compression formats are gzip, xz, bzip2, and zstd.
- Detection uses case-insensitive file-name suffixes with longest-suffix priority. Archive stem computation removes the complete recognized suffix.
- Extraction stages output in a private temporary directory in the destination parent on the same filesystem, then moves entries into place by rename. Single-file decompression stages a temporary file and renames it to the unique final name.
- Extract Here moves top-level extracted entries into the archive's parent directory. Extract to Folder creates one unique folder named from the archive stem and moves the staged tree into it. Decompress Here creates one file with the compression suffix removed.
- Unsafe entry paths are skipped and reported: absolute paths, `..` components, empty or invalid paths, entries escaping the staging root, symlinks, hardlinks, devices, FIFOs, and special zip modes. Encrypted zip entries and unsupported zip compression methods fail with a typed error.
- Conflicts never overwrite workspace entries. Unique-name rules from internal copies apply to top-level output and decompressed files.
- Cancellation is checked before entries, between copy chunks, and before commit renames. Failure or cancellation removes staging output and leaves no visible workspace entry.
- The job result returns created top-level paths plus skipped-entry warnings. The main thread reconciles the created entries into the tree, places root entries with collision-avoiding anchors, updates changed state, and records one `CreateEntries` undo record. Undo moves created entries to the system trash after validation.

### Copy imports from outside the workspace

Imports from external drops or clipboard file URIs that use Copy are staged on the workspace filesystem and renamed into the target. Imported entries get new identities and content revisions. External originals remain. Import conflicts use unique names. Imports on a folder target insert into its order; root imports get distinct anchors around the drop point or viewport center.

Undo record: created entries, target parent, insertion indices, anchors. Undo moves created entries to the system trash after validation.

Drag-in Move and drag-out Move are not undoable because they modify paths outside application control.

## File watching and reconciliation

The watcher uses GIO directory monitors for every directory in the workspace tree.

- The watcher manager adds monitors for new directories and releases monitors for removed directories.
- Monitor events are coalesced during a quiet window of roughly 200 ms before a rescan job is scheduled.
- Rapid create and delete events for editor temporary files coalesce within that window and do not enter the model. A temporary file that remains after the quiet window is treated as a real file.
- A monitor overflow or root move triggers a full rescan.
- Rescan jobs acquire read locks through the coordinator so they do not observe paths mid-commit of an internal operation.
- Events caused by in-flight internal jobs for their locked paths are absorbed into the job result and do not trigger a duplicate reconciliation. After every filesystem job, the main thread reconciles from the job's resulting state and any pending watcher events.

Content change detection uses watcher write/attribute events and metadata comparison across rescans. A file modification increments content revision even if file-tree structure is unchanged. Directory modification timestamps are not used as content revisions because child changes are represented by tree structure.

## Changed state and saved snapshot

A workspace is changed when its file tree structure or file content differs from launch or from the last successful whole-tree save.

The tracked snapshot is a map from relative path to:

- entry kind,
- content revision for files.

Anchors, child order, expansion, selection, pan, zoom, cut state, and pending previews are excluded.

Rules:

- At launch the saved snapshot is empty, matching the empty workspace.
- Every successful filesystem tree mutation enters the tree through reconciliation or job application and updates node content revisions for new or modified files.
- External content changes advance content revisions.
- Internal renames and moves preserve content revisions; path changes still alter the snapshot keys.
- Panning, zooming, selection, expansion, child reorder, anchor moves, and cut markers do not change the snapshot comparison.
- A successful Ctrl+S records the snapshot that was captured and copied. It clears changed state only if the live snapshot still matches that captured snapshot and no relevant external event arrived during the save.
- Copy Out does not change the saved snapshot.
- Undo restores tree structure, identities, content revisions, order, and anchors from records. Changed state is recomputed against the saved snapshot, so undoing back to the saved tree makes the workspace unchanged.

## Save and Copy Out

### Destination validation

Both operations reject a destination that is the workspace root or inside it. The destination must exist and be a directory. The destination path is canonicalized for validation.

### Preflight

The planner builds a list of source entries and destination paths.

- No conflict: proceed.
- Conflicting file: Replace overwrites it; Cancel stops.
- Conflicting folder with a source folder: merge contents recursively.
- File versus folder conflict in either direction: refuse the operation. Target content is never deleted to resolve a type conflict.
- Matching existing directories are merged. Unrelated existing destination entries are left untouched.

If any type conflict exists, the operation is refused before writes even if Replace was selected for other conflicts.

### Execution

Save copies the contents of the workspace root into the chosen directory, preserving relative paths and empty folders. The workspace root is not copied as an extra directory level. Copy Out copies the selected top-level entries and their subtrees.

Files are staged as private temporary names in the destination directory and renamed into place. New folders are created as needed. A batch failure stops further copying, reports the failure, and is not reported as success. Successfully replaced files are not rolled back. The workspace stays open and intact in all cases.

Save captures the tree and content snapshot when the copy plan starts. Success records that captured snapshot and clears changed state only when the live snapshot is still equal. An external change or a concurrent mutation during save leaves the workspace changed after the operation.

Save and Copy Out are not undoable.

## Undo records

The undo stack is an ordered vector of metadata records. It is cleared on close and has no persistence and no redo.

Record kinds:

- `CreateFolder`: node, parent, insertion index, root anchor.
- `Rename`: node, old name, new name.
- `Trash`: removed subtree snapshots, parent/order positions, anchors, expansion states, trash restore handles.
- `CreateEntries`: created nodes and paths for copy paste and copy imports, target parent and order before, root anchors.
- `MoveEntries`: moved nodes, source and target parent/order positions, anchors before and after for affected structures.
- `Reorder`: folder, old child order, new child order.
- `MoveAnchor`: structure, old anchor, new anchor.

Validation before undo compares expected identities, paths, kinds, names, parent, and order with current state. A failed validation or failed filesystem operation leaves the record at the top of the stack and changes nothing. Successful undo does not push a new record.

Trash availability is checked before an undo that needs restoration. If a trashed entry was removed or changed outside the application, restore fails with a visible error and no partial restore.
