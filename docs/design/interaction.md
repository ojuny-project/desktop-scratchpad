# Interaction Design

This document defines user input, selection, dragging, drop results, keyboard and context commands, clipboard behavior, undo behavior, and file opening. Layout geometry and drag thresholds are defined in [layout-and-motion.md](layout-and-motion.md).

## Input routing

The canvas widget owns keyboard focus while no inline entry or dialog is active. Text entries and dialogs consume their own keyboard input. Global shortcuts are installed as GTK application actions so they work when the canvas has focus; Delete, F2, Home, Escape, and Enter are handled by the canvas and context-specific controls.

Pointer input on the canvas is mapped to canvas coordinates through the inverse view transform. Hit testing checks expand controls and node interaction boxes in paint order, with topmost nodes first. Each interaction box is the union of the icon rectangle, rendered label text rectangle, and expand control for folders. Hovering shows the box with a subtle background and accent outline; clicks, drags, and context menus outside the box do not interact with the node.

## Selection

- Primary click on a node selects only that node and makes it the focused node.
- Ctrl-click toggles the node in the selection and makes it focused.
- Ctrl+A selects all visible nodes. Descendants of collapsed folders are not selected.
- Primary click on empty canvas clears the selection and focus.
- Shift-drag on empty canvas draws a selection box. Visible nodes whose interaction boxes intersect the box are added to the existing selection, and Escape cancels the box selection and restores the prior selection.
- Dragging an unselected node selects it before drag movement starts. Dragging a selected node moves the whole selection.
- Right-click on a node opens its context menu. If the node is already selected, the existing multi-selection is preserved. If it is not selected, it becomes the only selection.
- Right-click on empty canvas opens the canvas context menu without changing the node selection.
- Selected siblings from the same ring form an ordered block for ring drags. A multi-item drag applies membership and drop rules to every selected entry; free top-level structures retain their relative offsets while dragged.

## Pointer drags

A node drag is either a captured ring drag or a free drag. Preview state changes are shown live, but filesystem moves are committed only after a successful drop.

### Starting a drag

A drag begins after the platform drag threshold is exceeded.

- Dragging a visible child of a folder starts in captured state on that folder's ring.
- Dragging a top-level structure starts in free drag.
- Dragging a node in free state over a folder node or into its ring capture boundary enters captured state for that folder.
- Dragging a node owned by the current ring past the ring's escape boundary enters free state and detaches it from the folder in the preview.
- Escape cancels the active drag, restores the pre-drag order, parent, anchors, and preview layout, and leaves the workspace unchanged.

### Captured ring drag

- The dragged node stays on its parent folder's ring radius around the structure root. Radial pointer movement does not change the node's distance from the root. The node is constrained to the parent folder's angular sector.
- Crossing a sector-boundary dead band moves the captured drag to a sibling ring segment sharing the same root center and ring radius, allowing drops between adjacent folders on one ring without first leaving the ring.
- Dragging a folder ignores that folder's own descendant nodes and rings as targets, so an expanded root structure can be moved past or over its own content without a self-drop refusal.
- Pointer angle is evaluated relative to the dragged node's grab offset inside the parent folder's sector, so the node does not jump when capture starts.
- The node snaps toward the nearest weighted angular slot in the folder's sectoral child order.
- Reordering uses angular hysteresis: the order changes only after the pointer crosses the midpoint between the current sector slot and an adjacent slot plus an angular margin.
- Reversing an order change requires crossing the corresponding midpoint plus margin on the opposite side. The margin prevents rapid swapping near boundaries.
- An order change recalculates the child sectors and ring for the previewed child order. Siblings animate toward their new slots. The dragged node remains captured.
- Releasing while captured commits the previewed order. A reorder with no membership change updates session child order and adds an undo entry without a filesystem move.
- An ordered block from one ring moves as a contiguous block. Crossing the midpoint inserts or removes the whole block at the new angular position while preserving its internal order.

### Free drag and capture boundaries

- Free drag moves the dragged structure or extracted preview group with the pointer, preserving the initial grab offset. Dragging never pushes or moves other structures; folders and items remain fixed and can be used as drop targets.
- A node starts outside every ring in free state. It enters a folder's ring only after its pointer crosses that folder's capture boundary within the folder's angular sector. Pointer positions in the other angular sectors never capture that folder's ring, including the upper/top segment when another folder owns that wedge.
- A captured node leaves its ring only after the pointer point crosses the escape boundary. The capture and escape boundaries are separated by a dead zone, so small boundary crossings do not toggle membership.
- Entering another ring creates a preview insertion at the matching angular position. Leaving that ring cancels the preview insertion and restores free drag.
- Leaving a ring in preview recalculates the former parent's ring immediately so siblings close ranks and outside structures yield elastically.
- Releasing in free state away from all folders creates or updates a top-level structure anchor at a clear position near the drop point without moving unrelated structures.
- Releasing in free state over a folder node inserts into that folder at the default sorted position. Releasing inside a ring sector inserts at the angular insertion position.
- Releasing a captured folder into another folder moves its complete subtree.

### Multi-item drops

- A multi-item selection dropped into one folder inserts into that folder in the selection's visible order. The block starts at the angular insertion position when dropped in a ring.
- A multi-item selection released in free space becomes top-level structures anchored around the drop point with distinct, non-conflicting anchors.
- Selected entries that originate from different parents all leave their parents when released free. If the target is a ring, all selected entries enter that folder.
- A drop that would place a folder inside itself or one of its descendants is refused in preview and produces an error on release.

## Pointer pan and zoom

- Primary-button drag on empty canvas pans.
- Shift plus primary-button drag on empty canvas draws a selection box that adds intersecting visible node boxes to the selection.
- Middle-button drag pans regardless of the node under the pointer.
- Space plus primary-button drag pans from anywhere on the canvas.
- Wheel or touchpad scroll pans while Ctrl is not held. Ctrl plus wheel or touchpad scroll zooms around the pointer. Touchpad pinch zooms around the pinch center.
- Ctrl+plus, Ctrl+minus, and toolbar zoom controls zoom around the viewport center. Ctrl+0 resets zoom to 100% around the viewport center.
- Pan offsets are never clamped. Zoom is clamped to the range in [layout-and-motion.md](layout-and-motion.md).
- Panning and zooming do not mark the workspace as changed and do not add undo entries.

## Recenter

Recenter is available from the toolbar, Home while the canvas has focus, and the empty-canvas context menu. It pans so the bounding box of all visible nodes is centered in the viewport. Hidden descendants are ignored. An empty workspace centers the initial canvas origin. Recenter does not change zoom, selection, anchors, child order, or folder state.

## Keyboard and toolbar commands

| Command | Shortcuts | Availability and target |
| --- | --- | --- |
| New Folder | Ctrl+Shift+N | Focused folder, or focused file's parent, or root when nothing is selected. |
| Rename | F2 | Exactly one selected node. |
| Delete | Delete | Selected nodes. Moves entries to system trash after confirmation. |
| Copy | Ctrl+C | Selected nodes. Publishes file URIs and stores internal copy payload. |
| Cut | Ctrl+X | Selected nodes. Marks cut preview, dims nodes, does not change filesystem. |
| Paste | Ctrl+V | Internal copy or cut, external file URIs, clipboard image, or plain text into the focused target, in that precedence order. |
| Move to Root | Context menu | Selected nodes that are currently inside a folder. |
| Copy Out | Toolbar or context menu | Selected entries. Disabled when selection is empty. |
| Save | Ctrl+S | Whole workspace tree. |
| Undo | Ctrl+Z | Top undoable entry when no text entry is active. |
| Recenter | Home, toolbar, empty context menu | Visible workspace content. |
| Zoom In | Ctrl+plus, Ctrl+wheel up, toolbar | Viewport center or pointer. |
| Zoom Out | Ctrl+minus, Ctrl+wheel down, toolbar | Viewport center or pointer. |
| Zoom Reset | Ctrl+0, toolbar | Restores 100%. |
| Open | Enter, double-click, context menu | File opens with default application. Folder toggles expansion. |
| Expand or collapse | Expand control, Enter or double-click on folder | Folder node. |
| Cancel | Escape | Active drag, inline entry, or cut preview. |

## Command targets

With no current-directory view, commands that create or insert entries use the focused node:

| Focus state | New Folder and Paste target |
| --- | --- |
| Focused folder | Inside that folder. |
| Focused file | That file's containing folder, placing results as siblings. |
| No selection or focus | Workspace root. |

Right-clicking a folder offers `Paste Into Folder`, `New Folder Inside`, and `New File Inside`, which override the focus rule for those actions. It also offers `Open in File Browser`, which launches the folder path in a new system file-browser window using the same desktop new-window action as the Open Workspace Folder button. Right-clicking a ring segment targets the owning folder with the same create/paste actions even though the click is outside the folder node box. Every node context menu includes `Properties`, a built-in dialog with MIME type, permissions, ownership, link count, device/inode, and timestamps. Right-clicking empty canvas outside ring segments targets the root and offers `New Folder Here`, `New File Here`, `Paste at Root`, and `Recenter`, using the click position for a new top-level entry.

### New Folder and New File

New Folder opens an inline entry beside the target position. The proposed name is `New Folder`, or the first unused numbered suffix such as `New Folder 2`. Enter commits, Escape cancels, and invalid or conflicting names are refused without closing the entry.

New File opens the same inline entry with `New File.txt`, or a numbered suffix before the extension when that name exists, and creates an empty file in the focused or context-target folder.

- A root folder or file receives an anchor near the viewport center, or at the context-menu click position, with collision avoidance against existing anchors.
- A folder created inside another folder is inserted at the default sorted child position, recalculates the parent ring, and participates in elastic layout.
- A created file receives the same undoable `CreateEntries` treatment as other created entries.

### Rename

Rename opens an inline editor on the node label with the current name selected. Enter commits and Escape cancels. A name that is empty, contains `/`, is `.` or `..`, exceeds filesystem limits, or collides with an existing sibling is refused and the original name remains. Rename preserves membership, anchor, expansion state, child order, and node identity.

### Delete

Delete opens a confirmation dialog naming the selected count; deleting a non-empty folder states that its contents are included. On confirmation, selected roots and their descendants move to the system trash. When the platform rejects trash on an internal or temporary mount, the operation falls back to a reserved hidden session-trash directory inside the temporary workspace. Cancel leaves everything unchanged. Trash or fallback failure shows an error and leaves the workspace unchanged.

Delete removes nodes, lines, and subtree state from the live layout and adds one undoable trash operation. System-trashed entries remain in the system trash after the application closes; session-trash fallback entries are removed with the temporary workspace.

### Cut, Copy, and Paste

- Ctrl+C records the selected workspace paths internally and publishes their file URIs on the system clipboard in the format defined below.
- Ctrl+X records a cut payload and visually dims the selected nodes. The filesystem is not modified until paste. It replaces any previous cut state and clears copy state. Escape clears the cut state.
- Ctrl+V reads the system clipboard on the canvas and resolves its content in this precedence order:
  1. Internal copy or cut payload whose token and URIs still match.
  2. External file URIs or file-list content, imported as copies.
  3. Clipboard image data, written as a PNG file.
  4. Non-empty plain text, written as a UTF-8 text file.
  5. Unsupported or empty content, which shows a brief status message and changes nothing.
- Clipboard image data takes priority over plain text when an application provides both. File URIs take priority over image data and text when a file manager provides a file list alongside text.
- Internal copy duplicates files recursively and inserts the copies into the target using unique names such as `report (2).pdf`. It adds one undo entry covering all created entries and the target order.
- Internal cut paste moves entries into the target. It refuses if a moved folder is an ancestor of the target. It adds one undo entry covering source parent, target parent, order, and anchors.
- Plain-text paste creates a new file in the target folder named `Pasted Text.txt`, or the first unused suffix such as `Pasted Text (2).txt`. The file contains the clipboard text verbatim as UTF-8, preserves line endings as returned by the clipboard, and adds no trailing newline. Empty text creates no file.
- Image paste creates a new file named `Pasted Image.png`, or the first unused suffix such as `Pasted Image (2).png`. The clipboard image is read as a GDK texture and encoded as PNG, preserving alpha and normalizing non-PNG image clipboard data to one file type and extension.
- Clipboard-created text and image files are staged and committed through the worker pool. A write or image-decode failure shows an error and creates no node. They mark the workspace changed and add one `CreateEntries` undo record, so Ctrl+Z moves the created file to the system trash after validation.
- Entries inserted into a folder use the target ring insertion rules. Entries inserted at the root receive anchors around the viewport center or drop location with collision avoidance.
- Moving entries out of the workspace or deleting them clears pending cut previews for those entries and their descendants.
- External paste always copies, regardless of the drag-in setting.
- Clipboard URI publication lets other applications copy workspace files while the process is alive. Closing the process invalidates those URIs.
- While an inline New Folder or Rename entry is focused, Ctrl+V is handled by the GTK text entry and inserts text into the name field. Canvas clipboard resolution does not run there.

### Move to Root

Move to Root removes selected entries from their current folders and makes them top-level structures. Each moved structure receives an anchor at its current visible root position, adjusted to distinct non-overlapping anchors if necessary. The operation recalculates source rings and adds one undo entry.

### Archive extraction and decompression

- Recognized archive files offer `Extract Here` and `Extract to Folder` in the node context menu. Recognized single-file compressed files offer `Decompress Here`.
- Double-click, Enter, and Open continue to launch the default external application for the workspace file URI.
- Detection is case-insensitive and uses the longest matching file-name suffix. Archives: `.zip`, `.tar`, `.tar.gz`, `.tgz`, `.tar.xz`, `.txz`, `.tar.bz2`, `.tbz2`, `.tar.zst`, `.tzst`. Single-file compression: `.gz`, `.xz`, `.bz2`, `.zst` when the name is not a tar suffix.
- Extract Here runs against the archive's containing folder. Top-level entries that conflict receive unique names. Extract to Folder creates one unique folder named after the archive stem in the archive's containing folder and extracts inside it. Decompress Here writes the file with its compression suffix removed and a unique name on conflict.
- Unsafe paths, `..` traversal, symlinks, hardlinks, special entries, encrypted zip entries, and unsupported zip compression methods are skipped or refused with a visible warning or error. Safe regular files and directories are extracted.
- Extraction and decompression stage output on the destination filesystem, commit by rename, and run through the worker pool with cancellation checks. Success reconciles created entries, assigns automatic placement and root anchors, marks the workspace changed, and adds one CreateEntries undo record.
- Skipped entries produce a visible warning. Failure leaves no visible workspace entries.

### Copy Out

Copy Out requires a non-empty selection and opens a folder chooser. The chosen directory may not be the workspace root or inside it. Selected entries are copied immediately with their folder trees and names. Workspace entries remain. Copy Out is always a copy, ignores the drag-out setting, does not clear changed state, and is not undoable. Target collisions use the save collision dialog.

## Context menus

Node context menu actions depend on the node kind and state:

- Open, for files; Expand or Collapse, for folders.
- Extract Here and Extract to Folder, for recognized archive files.
- Decompress Here, for recognized single-file compressed files.
- New Folder Inside and Paste Into Folder, for folders.
- Rename, Copy, Cut, Delete.
- Copy Out.
- Move to Root, when the node has a parent folder.

Empty-canvas context menu:

- New Folder Here.
- Paste at Root.
- Recenter.

Context menus are GTK popover menus using theme styling. Actions that are inapplicable are hidden or insensitive.

## External drag and drop

- File and folder drops from other applications are accepted as `GdkFileList` or `text/uri-list` payloads.
- With drag-in set to Copy, imported data is copied into the workspace and external originals remain. With drag-in set to Move, the external originals are removed only after the drop is accepted and the copy into the workspace succeeds. If the source cannot perform a move, the drop falls back to copy and reports that.
- Drops on empty canvas create top-level structures anchored around the drop point. Drops on folder nodes or inside ring capture boundaries insert into the folder.
- Directories import recursively. Conflicts use unique names. Symlinks and special files are refused or skipped with a visible message.
- Dragging items internally moves them instead of copying them, whether the internal drop arrives through URI-list or file-list content.
- Dragging selected entries out of the window starts a GTK drag source offering file URIs. The configured drag-out action is the preferred action. External targets that accept Move cause workspace originals to be removed only after the drag succeeds with a move action. Canceled drags and targets selecting Copy leave the workspace unchanged.
- If the external target cannot accept Move, the drop falls back to Copy and reports that.
- Dragging a folder out offers its complete subtree.

## Opening files and external changes

- Enter, double-click, or the Open context action on a file calls the default application for the workspace file URI. The edited file is the temporary workspace copy.
- Enter, double-click, or the expand control on a folder toggles expansion.
- Filesystem changes made by external applications inside the workspace are reconciled into the tree and canvas as defined in [filesystem-and-data.md](filesystem-and-data.md). Content modifications mark the workspace changed.
- External changes are not undoable and do not create undo entries. An application saving through a same-path replacement preserves the node identity and tree state while updating its content revision.
- If no default application exists or launching fails, an error is shown and nothing changes.

## Undo behavior

Ctrl+Z acts when focus is not inside an inline text editor or dialog field. It requests reversal of the top undoable entry.

- Undoable: New Folder, Rename, Delete, internal Copy Paste, internal Cut Paste, ring reorder, reparenting, Move to Root, top-level anchor moves, archive extraction and decompression, and copy imports from outside the workspace.
- Undoing Delete restores from the system trash. Undoing creation operations moves created entries to the system trash. Undoing Rename restores the previous name. Undoing moves and reorders restores prior parents, order, and anchors.
- Not undoable: panning, zooming, selection, folder expansion or collapse, cut markers, whole-tree save, Copy Out, drag-in Move, drag-out Move, edits in external applications, and external filesystem changes.
- Before performing undo, the core validates the entry's expected node identities, paths, parents, order, and trash records against current state. A mismatch refuses the undo with an error and no change. The entry remains at the top of the stack.
- Undo never pushes a new undo entry. A successful undo removes the top entry.
- While an undo job is pending, the affected state is treated as pending preview; on failure the preview reverts and the entry remains.
- After undo, layouts recalculate, elastic structures settle, and changed state is recomputed against the saved snapshot.

## Empty and pending states

- An empty workspace shows a centered, non-interactive hint on the canvas describing drop, paste, and New Folder actions. The hint uses muted theme colors and disappears when the first node exists.
- While a filesystem command is pending, conflicting commands are insensitive and a status indicator identifies the operation. Panning, zooming, selecting, and viewing remain available.
- Failed commands display an error through the status surface or a dialog, make no committed model change, and leave the workspace as close to its pre-command state as the filesystem permits.
