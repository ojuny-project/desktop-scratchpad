# Desktop Scratchpad

Behavioral draft for the application. This document describes user-visible behavior and data rules, not implementation.

## Purpose and window

Desktop Scratchpad is a temporary, GTK-themed file workspace. It opens one window per process and uses the active GTK theme for its controls, icons, fonts, and colors.

The application is intended to run inside an ojuny scratchpad. The scratchpad wrapper owns monitor placement, window shape, and summoning. Hiding and summoning the scratchpad does not close or reset the application. The workspace is not permanent storage.

## Workspace lifetime and source of truth

- Each launch creates a fresh, empty temporary directory. The application owns that directory for its lifetime.
- Every file and folder node on the canvas corresponds to a real entry inside the temporary directory. Creating, deleting, moving, renaming, copying, importing, and reparenting change that tree immediately.
- Grid positions, anchors, expansion state, child order, selection, pan offset, and clipboard state exist only in memory for the current process.
- No layout or metadata files are written into the workspace directory. When the system trash refuses workspace files (for example on an internal or temporary mount), the application uses a reserved hidden session-trash directory inside the temporary workspace. That directory is excluded from the tree, scanning, and saving, and disappears when the workspace is destroyed.
- Closing the application destroys the temporary workspace. A new launch starts empty and restores nothing.
- The workspace is changed when file-tree structure or file contents differ from launch or from the last successful whole-tree save. Changes include internal file operations, edits made through opened applications, and changes made by other applications inside the temporary directory.
- Panning, selecting, zooming, expanding or collapsing folders, reordering children, and moving top-level structures do not mark the workspace as changed. A successful Ctrl+S save clears the changed state. Copy Out does not.

## Canvas, panning, and recentering

- The canvas is a continuous plane with positive and negative coordinates in both directions. There is no grid, no grid background, no snapping, and no Alt placement override.
- Nodes have fixed footprints covering their icon and label. At rest, node footprints do not overlap. Pointer hit testing uses each node's visible interaction box, the union of its icon, rendered label text, and expand control for folders; hovering that box makes it subtly visible, and clicks or drags outside it do not interact with the node.
- Connectors run from each expanded folder to the midpoint of its ring segment, one line per folder rather than one line per child. Ring segments are separated by visible angular gaps and radial ticks at their boundaries. Lines follow nodes continuously during movement.
- Panning is available by dragging empty canvas with the primary button, dragging with the middle button, Space plus primary-button drag anywhere, and scrolling with the wheel or touchpad while Ctrl is not held. Pan offsets are never clamped.
- Zoom is available with Ctrl plus wheel or touchpad scroll, touchpad pinch, Ctrl+plus, Ctrl+minus, Ctrl+0 to reset to 100%, and toolbar zoom controls.
- Pointer zoom keeps the canvas point under the pointer stationary. Keyboard, reset, and toolbar zoom keep the viewport center stationary.
- Zoom ranges from 25% to 400% and starts at 100%. Zoom scales the complete canvas rendering and hit testing, including icons, labels, lines, thumbnails, and footprints.
- Image files render scaled aspect-preserving thumbnails inside the icon box when decodable; undecodable images and non-image files fall back to the theme content-type icon. Thumbnail caches key on path, size, scale, length, and modification time so external image edits refresh the preview.
- Layout coordinates, anchors, ring geometry, and drag thresholds remain in canvas units and do not change with zoom. Zooming does not rearrange anything or mark the workspace as changed.
- Zoom is session-only state and remains in effect while the scratchpad is hidden.
- Recenter centers the bounding box of all visible nodes in the viewport. Descendants of collapsed folders are ignored.
- Recenter is available through a toolbar button, the Home key while the canvas has focus, and a context-menu command on empty canvas.
- If no nodes are visible, Recenter returns the initial canvas origin to the viewport center. Recenter changes only the pan offset and does not change zoom, layout, selection, anchors, or folder state.

## Workspace tree and radial folders

- The workspace is one tree shown on one canvas. Top-level files and folders have no parent node and no connecting line above them.
- Folders expand and collapse. Expanding a folder shows its immediate children connected to it by lines. Each child folder expands independently.
- Collapsing a folder hides its descendants and their lines. Descendant folders remember their own expansion states, so re-expanding the parent restores the earlier subtree structure.
- New and imported folders start collapsed.
- Each folder keeps an ordered list of its children for the session. The default order is folders first, then files, with each group sorted alphabetically.
- A structure uses concentric radial layers around its top-level root node. The root node is the center. Its visible children lie on the innermost ring around the root, not on a ring centered on each subfolder.
- Every visible node at tree depth d from the structure root lies on concentric ring d at the same radius from the root. Deeper subfolders add larger rings around the same root.
- The root's angular space is partitioned among direct children in child order by weight, where a child's weight grows with the number of visible nodes in its subtree. A folder's sector is subdivided the same way among its children on the next ring, so multiple expanded subfolders occupy separate radial segments of the same outer ring and one folder with many files claims a wider segment than small siblings.
- A sole child folder's sector is capped to at least a quarter circle for sparse contents, then expands with its visible descendant count. With multiple siblings, their weighted shares use the whole parent sector, avoiding unused gaps that force rings to grow.
- Each child node sits at the middle angle of its sector. Ring radii are chosen using the axis-aligned footprint rectangle plus clearance. Adjacent rings are separated by at least the larger of two interaction band widths and one footprint height plus clearance, while same-ring and cross-ring footprint rectangles remain clear.
- Ring guides are drawn with visible gaps and radial tick marks at sector boundaries. Rings at the same depth remain concentric around the structure root.
- A structure with no expanded children contains only its root node. A collapsed folder and a file are leaves.
- Child coordinates are never stored as free positions. Adding, removing, or reordering children recalculates sectors and ring radii, and all children animate to their new slots.
- Expanding a folder calculates its concentric layout from the current child order and count. Collapsing and re-expanding recalculates the same layout rather than restoring earlier coordinates.
- Child order and expansion states are session-only state. Full automatic layout removes the need to preserve child coordinates.
- Expanding or changing a nested folder recalculates the geometry of the top-level structure containing it.

## Anchors, structures, and elastic motion

- A structure is a top-level file, or a top-level folder together with all of its visible and hidden descendants.
- Every structure has an anchor on the canvas. An anchor is the position where the user last placed that structure.
- A structure occupies a footprint that grows and shrinks with its expanded tree. Expanding a folder grows the footprint of its containing structure.
- When another structure's footprint grows into a structure, the whole affected structure is displaced along the shortest clear direction. Displacement chains move whole structures as needed.
- Displacement never changes a structure's anchor. When the obstruction shrinks or disappears, the structure animates back to its anchor without continuing oscillation.
- Structures move only in response to expansion, contraction, reflow, or dragging. There is no gravity, spring pull on idle structures, ambient drift, or automatic recentering.
- Dragging a top-level structure takes it out of elastic displacement and puts it under the pointer. Other structures do not yield to a dragged item and remain in place. A dragged folder ignores its own descendant nodes and rings as capture or drop targets, so an expanded root can be moved without interacting with its contents. Releasing it establishes an adjusted clear position as its new anchor when it is not dropped into a folder.
- Only folder expansion, contraction, and reflow push structures. Dragging an item never displaces other structures.
- Expanding a folder pushes other structures outward to fit the new ring. Collapsing, removing a child, or dragging a child out of a ring shrinks the footprint and allows displaced structures to return elastically.
- Transitions animate smoothly and settle deterministically. New interaction may interrupt an animation and recalculate the settled result.

## Whole-structure movement

- A yielding or pushed structure translates rigidly. Its internal node positions, child order, expansion states, and lines do not deform.
- Internal layout changes occur only when that structure's own folders expand, collapse, gain children, lose children, or reorder children.
- Dragging a folder by its node carries the folder and its entire subtree, including collapsed descendants.
- Dragging a child file that remains captured by its parent ring moves around the ring and does not move the parent structure as a free object.
- A nested branch dragged out by its folder node becomes a separate top-level structure at the drop position unless it is released into another folder.

## Selection and context menus

- Clicking a node selects only that node. Ctrl-click toggles a node in the selection. Ctrl+A selects all visible nodes. Clicking empty canvas clears the selection.
- Dragging an unselected node selects it before the drag begins. Dragging a selected node moves the whole selection.
- Right-clicking a node opens its context menu. Right-clicking a selected node keeps the multi-selection. Right-clicking empty canvas opens the canvas context menu.
- Right-clicking a ring segment opens a menu targeting the folder that owns that segment, offering New Folder Inside, New File Inside, Paste Into Folder, and Recenter. Right-clicking empty canvas outside ring segments targets the root.
- Folder context menus offer Open in File Browser. Every node context menu offers Properties, a built-in dialog with name, kind, MIME type, workspace path, filesystem location, size or direct-entry count, permissions, owner/group IDs, link count, device/inode, and modified/accessed/created times when available.
- Context menus also offer New File Here on empty canvas and New File Inside on folders, opening the same inline name entry with a default `New File.txt` name and numbered conflict suffix.
- Context actions close the popover before advancing focus so inline editors open after focus returns.
- A multi-item drag follows the same membership, capture, extraction, and drop rules for its entries. Selected siblings from the same ring move as an ordered block.

## Ring capture, snapping, and free drag

A dragged node is either captured by a folder ring or in free drag.

### Captured drag

- A child dragged from a ring starts captured by that parent's ring.
- While captured, the node stays on the parent's ring radius. Pointer movement inward or outward does not change its distance from the parent.
- The node snaps toward the nearest valid angular slot instead of remaining at an arbitrary angle.
- Dragging around the ring changes the child's order only after the pointer crosses the midpoint between the current slot and an adjacent slot, plus a small angular margin.
- After an order change, the new order remains until the pointer crosses the midpoint on the opposite side. The margin prevents rapid swapping near a boundary.
- When the order changes, the folder recalculates equal angles and radius. Siblings animate into new slots while the dragged node remains under control on the ring.
- Releasing in the captured state commits the current order and settles the node into its calculated slot.
- Dragging an ordered block from the same ring preserves the block's internal order and uses the same midpoint and margin rule.

### Leaving and entering a ring

- Each ring has a visual band with an inner capture boundary and an outer escape boundary. The escape boundary lies farther from the ring centerline than the capture boundary, creating a dead zone between them.
- A captured node stays captured while the pointer remains inside the escape boundary, even if the pointer moves slightly outside the visible band.
- Crossing the inner or outer escape boundary detaches the node from the ring. It enters free drag, follows the pointer with its grab offset, and the remaining siblings immediately recalculate the ring.
- A freely dragged node enters a folder only after crossing that folder's inner capture boundary. Touching the visible edge does not capture it.
- After capture, leaving requires crossing the escape boundary again. This prevents flicker while the pointer rests near a boundary.
- Capture and escape thresholds are based on node footprint size and ring radius rather than fixed pixel distances, so they follow font size and theme metrics. They are evaluated in canvas units, so zooming does not change capture behavior.

### Free drag and drop results

- A top-level structure starts in free drag when dragged on empty canvas. Releasing it away from folders establishes a new anchor at the drop position.
- Releasing a free node outside every folder ring makes it a top-level structure anchored at the drop position.
- Releasing a free node over a folder node or after crossing that folder's capture boundary inserts it into that folder.
- Dropping onto a folder node inserts at the default sorted position. Capturing inside the ring band inserts at the angular position matching the pointer.
- Dragging a child out of a ring and releasing it outside every ring makes it a top-level structure at the drop position. This applies at any nesting depth.
- Releasing a captured node into another folder moves its entire subtree when the node is a folder.
- Dragging a top-level structure into a ring uses the same capture, reorder, and release rules. Moving it back out and releasing it establishes a top-level anchor at the drop position.

## File commands and targets

With no current-directory view, keyboard commands target the focused node:

- If the focused node is a folder, commands such as Paste and New Folder target the inside of that folder.
- If the focused node is a file, they target that file's containing folder, placing the result as a sibling.
- If nothing is selected, they target the workspace root.
- Right-clicking a folder offers Paste Into Folder and New Folder Inside.
- Right-clicking empty canvas targets the root, using the click position for a new top-level folder.

### New Folder

- New Folder creates a folder with an inline name entry open. The default name is `New Folder`, with a numbered suffix when that name already exists.
- A root-level folder receives an anchor near the viewport center, or at the context-menu click position. Multiple folders created together receive distinct anchors.
- A folder created inside another folder becomes a child of that folder, recalculates its ring, and participates in elastic layout.
- Enter commits the name and Escape cancels. An invalid or conflicting name is refused and the entry remains editable.

### Rename

- Rename is available through F2 and the context menu. The name is edited inline; Enter commits and Escape cancels.
- Renaming to an existing name in the same directory is refused and the original name remains.
- Rename does not change membership, anchors, expansion state, or the current child order.

### Delete

- Delete is available through the Delete key and the context menu.
- Deleting asks for confirmation. Deleting a non-empty folder confirms that its contents are included.
- Delete moves selected entries and their descendants to the system trash. When the platform refuses trash on an internal or temporary mount, Delete falls back to the workspace's reserved hidden session-trash directory so the files leave the tree immediately and remain restorable by Undo.
- If both system trash and session-trash fallback fail, the workspace tree remains unchanged and an error is shown.
- System-trashed entries remain in the system trash after the application closes. Session-trash fallback entries disappear with the temporary workspace when it closes.
- Removing nodes updates or removes their lines, recalculates affected rings, and lets surrounding structures return elastically. Undo restores deleted structures to their previous anchors and child order.

### Copy, cut, and paste

- Ctrl+C records the selected workspace paths internally and publishes their file URIs on the system clipboard.
- Ctrl+X marks the selected nodes as cut and visually dims them. Cut entries are not removed from the tree until they are pasted.
- Ctrl+V checks whether the system clipboard still matches the internal copy or cut payload. If it matches, entries are duplicated for Copy or moved for Cut into the target folder. If it does not match, Paste follows the external import behavior.
- Copy duplicates file contents and folder trees with unique names such as `report (2).pdf`. Source entries remain unchanged.
- Cut and paste moves entries without copying. Pasting a folder into itself or one of its descendants is refused.
- Focused-folder and root target rules determine where entries land. Entries inserted into a folder join its child order and trigger automatic radial layout.
- A successful move clears the cut state. Escape or replacing the pending operation with a new copy or cut clears it.
- Moving out of the workspace or deleting an entry clears any pending cut markers inside it.
- Copy Out, external clipboard paste, and publishing to the system clipboard are always copy operations.

### Move to Root

- The context-menu command Move to Root removes selected nodes from their current folder and makes them top-level structures.
- Moved structures keep their current visible arrangement and receive anchors at those positions, adjusted only to avoid sharing or blocking an anchor.
- Ctrl+X followed by Ctrl+V with no selection also pastes to the workspace root.

### Undo

- Ctrl+Z reverses the most recent undoable action performed in the application. Undo history is session-only and has no redo.
- Undoable actions include New Folder, Rename, Delete, internal Copy and Cut paste operations, ring reordering, reparenting, Move to Root, top-level anchor moves, and copy imports from outside the workspace.
- Undoing Delete restores entries from the system trash to their previous folder, order, and anchors. If a trashed entry is no longer available, Undo fails with an error and changes nothing.
- Undoing New Folder, Copy Paste, or a copy import moves the created entries to the system trash. Undoing Rename restores the previous name. Undoing a move restores the previous parent, order, and anchors.
- Panning, zooming, selecting, expanding or collapsing folders, and hiding or summoning the scratchpad are not undoable.
- Operations that change files outside the workspace are not undoable, including whole-tree save, Copy Out, drag-in Move, drag-out Move, and edits or filesystem changes made by external applications.
- External changes do not add undo entries. If the state required by an undo entry no longer matches the current tree, Ctrl+Z refuses that entry with an error and changes nothing.
- Undo recalculates automatic radial layouts and elastic positions, and updates the workspace changed state against the last successful save.
- Ctrl+Z with no undoable action does nothing.

## Opening files and external modifications

- Double-clicking a file, pressing Enter on a selected file, or choosing Open launches it with the system default application.
- Double-clicking a folder, pressing Enter on a selected folder, or using its expand control toggles expansion. Folders are not opened in an external file manager by this command.
- Choosing Open in File Browser from a folder context menu launches the folder's default file-manager handler.
- The application opens the temporary workspace copy, not a copy previously saved elsewhere. Changes made in the external application affect the workspace file.
- The workspace watches the temporary tree. File content changes mark the workspace as changed even when the file tree is unchanged.
- Files and folders created, deleted, or renamed by another application are reflected in the tree. New paths receive nodes and automatic placement, while removed paths lose their nodes, descendants, and lines.
- An application that saves by replacing a file at the same path preserves the node and its tree position. Transient files that appear and disappear during that save process are ignored.
- External changes are picked up while the scratchpad is hidden and become visible when it is summoned.
- If no handler exists or launching fails, an error is shown and the workspace is unchanged.

## Importing from other applications

- Dropping files or folders from an external file manager copies them into the workspace by default.
- Dropping on empty canvas imports as top-level structures anchored around the drop position. Multiple items receive distinct anchors arranged around that point.
- Dropping on a folder node or inside a folder ring inserts the imported entries into that folder. The folder recalculates its ring and pushes surrounding structures as needed.
- Imported directories are copied recursively and appear as folder nodes.
- Import conflicts create unique names rather than overwriting workspace entries.
- Symlinks and special files are refused or skipped with a visible message. Regular files and directories are copied.
- File URIs pasted from another application are imported the same way as external drops, using the focused-folder target rules and placing root entries near the viewport center.
- External clipboard paste is always a copy.

## Archive extraction and decompression

- Recognized archive files offer Extract Here and Extract to Folder in the node context menu. Recognized single-file compressed files offer Decompress Here.
- Open, double-click, and Enter continue to launch the default external application.
- Supported archives are zip with stored or deflate entries, tar, tar.gz, tar.xz, tar.bz2, and tar.zst with their common short suffixes. Supported single-file compression formats are gzip, xz, bzip2, and zstd. Detection is case-insensitive and uses the longest matching suffix.
- Extract Here extracts safe archive entries into the archive's parent folder using unique names for conflicts. Extract to Folder creates one unique folder named after the archive stem and extracts inside it. Decompress Here creates the decompressed file with the compression suffix removed and a unique name on conflict.
- Extraction and decompression run in the worker pool through staging on the destination filesystem and commit by rename. Unsafe entry paths, symlinks, hardlinks, special files, and encrypted or unsupported zip compression are skipped or refused with a visible warning or error.
- A successful extraction or decompression reconciles the created entries into the tree, places them automatically, marks the workspace changed, and adds one CreateEntries undo record.

## Taking files out

- Dragging selected entries out of the application offers their file URIs to the external target. With Copy, the external target copies them and workspace originals remain. With Move, workspace originals are removed only after the external target accepts the move.
- Canceled external drops and external targets that choose copy leave the workspace unchanged.
- Dragging a folder out includes its complete subtree.
- Ctrl+C followed by pasting into another application copies files while the application and its temporary directory remain alive. Closing the application invalidates those clipboard URIs.
- Copy Out copies the selected entries into a chosen destination directory immediately. It does not move or remove workspace entries and is not affected by the drag-out setting.
- Copy Out requires a selection. It rejects a destination that is the workspace root or inside it.
- Copy Out uses the same target collision policy as whole-tree save.

## Saving and Copy Out collision policy

- Ctrl+S opens a directory chooser every time. There is no remembered save destination.
- The chosen directory receives the contents of the workspace root, preserving relative folder structure and empty folders. The workspace root itself is not copied as an extra folder.
- Layout, anchors, child order, expansion state, selection, and pan offset are not saved.
- The destination may not be the workspace root or a directory inside it.
- Before copying, the target is checked for collisions. If conflicts exist, the user chooses Replace or Cancel.
- Replace overwrites conflicting target files and merges matching folders. A file-versus-folder conflict is refused without deleting target content. Unrelated entries already in the destination are never deleted.
- Saving is a snapshot copy, not a synchronization link. Changing the saved directory or the workspace afterward does not update the other.
- A failed save reports the error, stops being treated as successful, and leaves the workspace intact and changed.
- On success, the workspace remains open and intact, and becomes unchanged. Subsequent file-tree changes or content changes made through opened applications mark it changed again.

## Closing the application

- Hiding the scratchpad does not close the application. The workspace, layout, file handles, and clipboard state remain alive.
- The close prompt setting is enabled by default.
- When the prompt is enabled, closing asks Save, Discard, or Cancel only when the workspace contains at least one file or folder and has changed since launch or the last successful Ctrl+S.
- Save runs the Ctrl+S flow and closes after success. Discard removes the temporary directory and closes. Cancel returns to the workspace.
- A clean workspace or an empty workspace closes without a prompt even when the setting is enabled.
- When the prompt is disabled, closing always removes the temporary workspace immediately without asking.
- Closing removes the temporary directory. Layout and other session state are lost.

## Settings

Settings are stored per user outside the workspace, persist across launches, and apply immediately:

- Drag into workspace: Copy by default, or Move.
- Drag out of workspace: Copy by default, or Move.
- Ask before closing with unsaved items: On by default, or Off.
- Create Downloads shortcut: On by default, or Off. When on, the running workspace is linked as `~/Downloads/scratchpad-link`, or `~/downloads/scratchpad-link` when only lowercase `downloads` exists. The symlink is removed on close when it still points to the workspace; an existing unrelated path is never overwritten or removed.

For drag-in Move, external originals are removed only after the drop is accepted and the copy into the workspace succeeds. For drag-out Move, workspace originals are removed only after the external target accepts the move. If the other side cannot perform the configured move action, the drop falls back to copying and reports that.
