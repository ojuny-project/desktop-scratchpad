# Testing Design

This document defines automated test layers, required invariants, the headless GTK smoke test, the interactive test matrix, and completion gates.

## Test layers

| Layer | Scope | Runs without display |
| --- | --- | --- |
| Core unit tests | Tree model, ordering, layout geometry, solver, interaction thresholds, undo validation, changed snapshot. | Yes |
| Filesystem integration tests | Workspace creation, scan and reconcile, copy, move, trash and restore, save and Copy Out, watcher coalescing, undo filesystem effects. | Yes, uses temp directories and GIO |
| Headless GTK smoke test | Real `AdwApplication`, window, canvas construction, rendering, command dispatch, settings window, folder chooser cancellation path. | No, runs under a virtual display |
| Interactive verification | Real external drag-and-drop, clipboard interoperability, external applications, compositor behavior, visible animation feel. | No |

Core and filesystem tests are part of `cargo test` and run in the Nix package check. The headless GTK smoke test runs under Xvfb in the development shell and Nix check environment.

## Core unit tests

### Tree and ordering

- Default insertion places folders before files and sorts each group alphabetically.
- Ring insertion inserts at an explicit index and preserves existing order around it.
- Removing a child preserves surviving order and closes the gap.
- External reconciliation preserves identities, expansion, and surviving order for same paths.
- External path rename appears as removal plus creation.
- Structure derivation returns top-level roots plus complete descendants, including collapsed descendants.
- Relative path validation rejects absolute paths, `.`, `..`, NUL, and paths whose canonical target leaves the root.

### Radial layout

- The structure root is the center; direct children share ring 1 at equal radius from the root.
- All visible nodes at depth d share one larger ring d around the same root, not rings centered on subfolders.
- Children partition the parent angular sector into weighted sub-sectors based on visible subtree size, and sit at the middle angles of those sub-sectors.
- Small subfolder sectors are capped to a quarter turn; a single sparse subfolder uses a bounded arc instead of a full ring, while a subtree with many files receives a wider sector.
- A heavy subfolder gets a wider sector than light siblings, preventing an oversized outer ring for that folder.
- Ring radii derive from footprint rectangle clearance with a minimum ring gap; adjacent rings stay visibly separate without disc-spacing inflation.
- Two expanded subfolders place their children on the same outer ring in separate angular sectors.
- Adjacent nodes on a ring, adjacent rings, and the root clearance never overlap by footprint rectangles.
- Dense rings increase R_d to satisfy the angular separation bound.
- Pointer hit testing accepts only the icon rectangle or rendered label text rectangle.
- Collapsed folders hide their descendants and remove deeper rings.
- Expanding a nested folder increases the structure footprint around the root.
- Adding or removing a child recalculates ring radii and sectors.
- Same input tree, expansion, order, and metrics produce identical layout targets.
- Leaf roots and empty folders produce no ring.

### Elastic solver

- Structures with disjoint anchors stay at anchors.
- Growing one structure pushes overlapping structures as whole units without modifying anchors.
- A chain of overlaps settles without any pair of structure discs intersecting.
- Shrinking or dragging away an obstruction returns passive structures to anchors within tolerance.
- A blocked anchor settles at a deterministic clear position and returns when the blocker clears.
- Dragged structures remain at pointer positions and do not move or push passive structures.
- Passive structures remain at their anchors while another structure is dragged over them.
- Identical anchors with different stable identities resolve in stable identity order.
- Iteration reaches tolerance within the test bound for the fixture set.
- Solver outputs do not depend on wall-clock time or frame timing.

### Interaction state machine

- Press and drag below the threshold selects without starting a drag.
- Dragging a ring child starts captured; dragging a top-level structure starts free.
- Free dragging captures only a folder whose ring radial band contains the pointer within that folder's angular sector, including the top segment; pointer angles outside the sector do not capture that folder.
- Captured drags stay at ring radius regardless of radial pointer movement.
- Angular order changes only after crossing midpoint plus margin and requires the opposite crossing to reverse.
- Captured drags cross a boundary dead band to sibling ring segments on the same ring.
- Dragging an expanded folder ignores its own descendant nodes and rings and drops freely without self-refusal.
- Capture occurs inside the capture boundary; leaving requires crossing the larger escape boundary.
- Pointer movement inside the dead zone does not toggle capture.
- Captured release commits order with no filesystem move record.
- Leaving a ring switches to free state and removes the preview child from its old parent.
- Re-entering a ring previews insertion at the matching angle.
- Escape cancels drag state and restores pre-drag preview state.
- Drops that explicitly target self or a descendant are refused.
- Focus target rules choose focused folder, focused file's parent, or root.
- Block drag preserves internal order and uses the same thresholds.
- Drag thresholds produce identical results at every zoom level because they are evaluated in canvas units.

### Undo and changed state

- Each undo record kind validates expected node identity, path, parent, order, and name.
- Validation failure leaves the record on top of the stack and makes no change.
- Successful undo does not push a new record.
- Repeated undo unwinds operations in LIFO order.
- Delete and create-undo records route through trash restore or trash creation.
- Changed snapshot ignores anchors, order, expansion, selection, pan, and zoom.
- Changed snapshot detects paths, kinds, and content revisions.
- Undoing back to the saved snapshot makes the workspace unchanged.
- Undoing after an external change that invalidates the record is refused.

## Filesystem integration tests

Tests create isolated fixture roots and set XDG environment paths inside the fixture so trash, config, and workspace locations never touch real user data.

### Workspace lifecycle

- Default workspace parent uses the system temporary directory and creates a unique owner-only directory.
- Configured parent creates the workspace inside that parent.
- Two launches create distinct directories.
- Missing, non-absolute, or unwritable configured parent fails workspace creation.
- Cleanup removes the temporary workspace recursively.
- System trash entries moved from the workspace remain after workspace cleanup.
- The reserved session-trash fallback moves, identifies, restores, and is ignored by workspace scanning.

### Scanning and watching

- Scan does not follow symlinks and reports unsupported entries.
- Reconcile adds new paths with default order and collapsed folders.
- Same-path atomic replacement preserves node identity, layout metadata, and order while advancing content revision.
- External content write advances content revision and changed state.
- External delete removes descendants, lines, and metadata.
- Rapid temporary create and delete within the debounce window does not enter the model.
- A lingering temporary file is reconciled as a node after the quiet window.
- New directories receive monitors; removed directories lose monitors.
- Monitor overflow schedules a full rescan.
- Hidden-state changes are reconciled and visible when the window is shown.

### Copy, move, import, and export

- Internal copy creates unique names such as `report (2).pdf` and preserves source contents.
- Copy failure removes staging output and does not create partial final entries.
- Moving a folder into itself or a descendant is refused.
- Move and reparent preserve content revisions and update parent and order in one commit.
- Move to Root creates distinct anchors at current rendered positions.
- Import copies regular files and directories recursively, skips unsupported entries with a message, and does not modify external originals.
- External import conflict uses unique names.
- Copy Out copies only selected entries, preserves folders and empty folders, and leaves workspace entries.
- Copy Out rejects destinations inside the workspace.
- Save copies root contents without adding an extra top-level folder and preserves empty folders.
- Save and Copy Out Replace overwrite conflicting files, merge folders, leave unrelated target files, and refuse file-versus-folder conflicts before writing.
- A save failure leaves the workspace intact and changed.
- A save with an external content change during copy does not clear changed state.
- Successful save with no concurrent change records the copied snapshot and clears changed state.
- Copy Out does not clear changed state.
- Plain-text clipboard paste creates `Pasted Text.txt` with verbatim UTF-8 and preserved line endings, adds no trailing newline, and applies numbered unique suffixes on conflict.
- Empty plain-text clipboard content creates no file and leaves the workspace unchanged.
- Image clipboard paste creates `Pasted Image.png` with a valid PNG containing alpha when present, normalizes non-PNG image content to PNG, and applies numbered unique suffixes.
- Image decode or write failure creates no node, removes staging output, and shows an error.
- Clipboard text and image creation mark the workspace changed and create a `CreateEntries` undo record that moves the created file to trash on undo.
- Clipboard precedence selects internal payload over file URIs, file URIs over image data, image data over plain text, and reports unsupported content without changes.

### Archive extraction and decompression

- Format and stem detection cover all supported tar, zip, and single-file compression suffixes, case-insensitively, longest suffix first.
- Zip Extract to Folder and Extract Here cover stored and deflate entries, nested directories, and collision-safe unique top-level names.
- Unsafe paths, symlinks, hardlinks, devices, FIFOs, and staging conflicts are skipped and reported with visible warnings.
- Tar, tar.gz, tar.xz, tar.bz2, and tar.zst extraction preserve file contents and directory structure.
- Single-file gzip, xz, bzip2, and zstd decompression remove the compression suffix, preserve contents, and choose unique names on conflict.
- Encrypted zip entries and unsupported zip compression methods fail with a typed error and leave no visible output.
- Cancellation removes staging output and commits nothing.
- Context actions appear only for recognized formats, invoke worker extraction, reconcile created entries with automatic placement, mark the workspace changed, and create one undo entry whose undo moves created entries to trash.

### Trash and restore

These tests require GIO trash support on the fixture filesystem. They run in a fixture with `XDG_DATA_HOME` and workspace on the same filesystem.

- Delete moves a file and a non-empty folder to system trash; original paths disappear.
- Trash failure leaves the workspace unchanged.
- Undo restores files to the original folder and order.
- Restore fails without partial changes if the original path is occupied or the trash entry is missing.
- Delete undo restores top-level anchors and expansion state.

### Coordinator and jobs

- Conflicting write locks serialize jobs in FIFO order.
- Disjoint write jobs run concurrently in the pool.
- Read locks share with read locks and conflict with writes on the same or ancestor path.
- Jobs that would acquire overlapping locks do not deadlock.
- Cancellation removes staging output and commits nothing.
- Worker results never touch GTK types.
- Main-thread responsiveness test uses a large synthetic copy fixture and asserts the UI main loop can process pan and zoom updates while the worker is active.

## Headless GTK smoke test

The headless test runs the real GTK stack under Xvfb through `xvfb-run` or an equivalent virtual display wrapper.

It covers:

- `AdwApplication` startup with non-unique registration and test application ID or temporary resource path.
- Constructing the main window, toolbar, status surface, and canvas without a scratchpad wrapper.
- Rendering an empty canvas and a canvas with sample nodes to a snapshot without GTK warnings or panics.
- Dispatching keyboard actions for New Folder, Rename, Copy, Cut, Paste, Delete cancellation, Undo, Recenter, zoom in/out/reset, and Save cancellation.
- Applying synthetic clipboard text and image payloads through the clipboard adapter to create text and image nodes with the expected names, content, undo records, and changed state.
- Opening and closing the preferences window and verifying all four settings rows exist.
- Applying zoom and pan, then checking inverse coordinate conversion.
- Opening and canceling the folder chooser without filesystem changes.
- Canceling the close prompt and closing a clean window with workspace cleanup.

Real compositor drag-and-drop, system clipboard handoff, and external application launch are not asserted in the headless test.

## Manual interactive matrix

Run this matrix on a live Wayland session and a live X11 session, with the scratchpad wrapper when available.

| Area | Check |
| --- | --- |
| Launch | Workspace directory is created under default or configured parent with owner-only permissions. Empty hint is visible. |
| Hide and summon | Hiding and showing keeps nodes, layout, zoom, pan, selection, and pending cut state. |
| Pan | Empty primary drag, middle drag, Space-primary drag, wheel, and touchpad scroll pan without limits. |
| Zoom | Ctrl-wheel, pinch, Ctrl-plus/minus, Ctrl+0, and toolbar controls zoom around the correct point with bounds enforced; ring guides, folder-to-segment stems, overlays, thumbnails, icons, and labels remain aligned at every zoom. |
| Radial folders | Direct children appear on ring 1 around the root; nested descendants appear on larger concentric rings around the same root, with expanded subfolders split into separate angular sectors of the outer ring. |
| Elastic motion | Expanding pushes whole nearby structures; collapsing returns them smoothly to anchors; dragging a structure over another does not push or move the other structure, and folders stay fixed as drop targets. |
| Ring capture | Dragging in a folder's ring sector snaps within that sector, requires midpoint plus margin to reorder, uses the dead zone at boundaries, and extracts only past the escape boundary. |
| Internal drag | Dragging items inside the window moves or reorders them without creating copies, and dropping an item onto a folder succeeds without the folder moving away. |
| Context menu | Right-clicking empty canvas and creating a folder works; node actions such as rename, copy, cut, delete, extract, and preferences are active. |
| Extraction | Dragging a nested child out and releasing on empty canvas creates a top-level structure; dropping on another ring inserts there. |
| Import | External file and folder drops show copy preview and insert correctly; Move setting removes originals only after success; cancel leaves both sides unchanged. |
| Export | Drag-out Copy keeps workspace files; drag-out Move removes workspace files only after external acceptance; Copy Out copies selection. |
| Clipboard | Ctrl+C pastes into an external file manager while the process lives; external file-manager copy pastes into the workspace as a copy; internal copy/cut/paste use the intended targets; plain text creates `Pasted Text.txt`; a screenshot paste creates `Pasted Image.png` as PNG; inline entries still paste text into the name field. |
| Archives | Zip, tar, tar.gz, tar.xz, tar.bz2, tar.zst, gzip, xz, bzip2, and zstd files expose the correct extract/decompress action; safe entries appear in the workspace; unsafe entries are skipped with a warning; encrypted/unsupported archives error without output; Ctrl+Z removes the extracted result to trash. |
| Open and modify | Double-click opens a file in the default application; saving from that application updates changed state; atomic-save replacement keeps tree position; created and deleted files reconcile. |
| Delete and undo | Delete confirmation moves entries to system trash; file manager shows them in trash; Ctrl+Z restores; missing trash entry fails cleanly. |
| Undo | Rename, copy, cut move, reorder, anchor move, and New Folder undo in LIFO order with visible errors on invalid state. |
| Save | Ctrl+S always opens the chooser; Replace and Cancel collision outcomes match the design; clean and changed state update as specified. |
| Close prompt | Dirty workspace prompts only when non-empty and enabled; Save, Discard, and Cancel behave correctly; clean and empty workspaces close without prompt; disabled setting closes without prompt. |
| Theme | System light/dark style, accent changes, icon theme, font changes, and high contrast render with readable canvas colors. |
| Scratchpad | The wrapper can position and shape the window; the application does not persist or fight window geometry. |

## Required invariants and acceptance gates

A build is acceptable when all of the following hold:

- `cargo fmt --check` passes.
- `cargo clippy --all-targets -- -D warnings` passes.
- `cargo test` runs core and filesystem integration tests successfully.
- The headless GTK smoke test passes under the virtual display.
- `nix build` produces `desktop-scratchpad` with checks enabled.
- Every layout test asserts no overlapping nodes within rings, between adjacent rings, and within structure discs at rest; depth-d nodes share one radius around the root.
- Every filesystem mutation test covers both success and failure without committed model divergence.
- Undo tests cover every record kind and stale-state refusal.
- Changed-state tests cover save, Copy Out, external edits, and undo back to the saved snapshot.
- No test reads or writes real user config, trash, or workspace directories.
- Manual interactive checks cover real drag-and-drop, clipboard, external applications, and compositor behavior on Wayland and X11.
