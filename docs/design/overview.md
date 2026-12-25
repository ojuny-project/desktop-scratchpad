# Desktop Scratchpad Design Overview

Status: design baseline derived from [DRAFT.md](../../DRAFT.md). Resolved decisions recorded in this document set refine the draft where the two differ, notably the GTK stack, the configurable workspace parent, and the background worker pool.

## Purpose

Desktop Scratchpad is a temporary spatial file workspace. Each process creates one temporary workspace directory and shows one window. Files and folders inside that directory are nodes on a single pannable, zoomable canvas, arranged as trees with automatic radial folder rings. Users import files, organize them in the tree, open and modify them with external applications, copy or move them out, or snapshot the complete workspace tree into a chosen directory.

The application is invoked by an ojuny scratchpad wrapper. The wrapper owns monitor placement, window shape, and summoning. The application owns its window contents, workspace directory, layout, file operations, settings, and session state.

The workspace is temporary. Panning, zoom, anchors, child order, expansion state, selection, clipboard markers, and undo history last only for the process lifetime. A new launch starts with an empty workspace.

## Resolved decisions

| Area | Decision |
| --- | --- |
| Language | Rust 2021. |
| GTK stack | Same stack as other GTK applications in the ojuny ecosystem: `gtk4` 0.9 with feature `v4_10` and `libadwaita` 0.7 with feature `v1_4`. |
| Styling | Use libadwaita application, window, toolbar, dialog, toast, and preference widgets with theme-provided colors, icons, and metrics. The canvas uses theme colors from the active style context and contains no fixed palette. |
| Identity | Package and binary `desktop-scratchpad`; GTK application ID `org.ojuny.DesktopScratchpad`. |
| Build | Cargo project plus a Nix flake exposing the package and a development shell. |
| Target | Linux with Wayland and X11. Nix packaging targets `x86_64-linux` and `aarch64-linux`. |
| Workspace location | Configurable workspace parent. Default is the system temporary directory with `mktemp`-style unique directory creation. |
| Desktop integration | GIO for files, trash, file monitors, clipboard content, drag-and-drop content, and launching default applications. |
| Layout and motion | Deterministic geometric solver in plain Rust with animated presentation. No physics engine dependency. |
| Settings | Per-user JSON file under the XDG configuration directory. |
| Filesystem concurrency | Bounded background worker pool with a path-based conflict coordinator. GTK remains on the main thread. |
| Undo | Session-only metadata undo stack with no redo. Filesystem content is not copied into undo records. |
| Archives | Native extraction and decompression for zip stored/deflate, tar variants, gzip, xz, bzip2, and zstd through the worker pool and staging. |
| Testing | Automated core and filesystem tests plus a display-backed GTK smoke test; interactive drag-and-drop, clipboard, trash, and external-application flows have a manual matrix. |

## Document map

- [interaction.md](interaction.md): input, selection, drag states, ring capture and snapping, drop targets, keyboard commands, context menus, clipboard, undo behavior, opening files.
- [layout-and-motion.md](layout-and-motion.md): canvas coordinates, node footprints, radial ring geometry, structure footprints, deterministic elastic solver, view transform, zoom, pan, recentering.
- [filesystem-and-data.md](filesystem-and-data.md): workspace model, node identity, child order, filesystem operations, trash and restore, file watching, reconciliation, change tracking, save and Copy Out, undo records.
- [ui-and-window.md](ui-and-window.md): libadwaita window structure, toolbar, canvas rendering, visual states, dialogs, preferences, theme usage, scratchpad integration.
- [lifecycle-and-settings.md](lifecycle-and-settings.md): launch, workspace creation and cleanup, settings schema, prompt behavior, hide and show, close flow, crash behavior.
- [architecture.md](architecture.md): crate and module boundaries, worker pool, conflict coordinator, main-loop message flow, GTK adapters, Nix package, build outputs.
- [testing.md](testing.md): automated test layers, headless GTK smoke test, invariants, manual interaction matrix, acceptance gates.

## Terms

- **Node**: one file or folder shown on the canvas.
- **Workspace tree**: the real filesystem tree rooted at the temporary workspace directory.
- **Structure**: a top-level file, or a top-level folder with all its visible and hidden descendants. Structures are the units that own anchors and yield as whole bodies.
- **Anchor**: the canvas position where a structure's root node is placed by the user. Elastic displacement never changes an anchor.
- **Rendered position**: the current canvas position of a structure, which can differ temporarily from its anchor during elastic displacement or dragging.
- **Footprint**: the occupied area of a node or structure used for layout and collision checks.
- **Ring**: the circle around an expanded folder on which its visible children are placed at equal radius and equal angular spacing.
- **Captured drag**: a node drag constrained to a parent's ring band.
- **Free drag**: a node drag that follows the pointer off all rings and can end as a top-level structure or enter another ring.
- **Committed state**: the workspace tree and layout state accepted after successful filesystem work. Drag previews and pending jobs are not committed state.
- **Changed**: the current workspace file tree or file content differs from launch or from the last successful whole-tree save. Layout and view state never affect changed status.
- **Saved snapshot**: the file-tree structure and content revisions recorded by the last successful Ctrl+S save.

## System context

```text
ojuny scratchpad wrapper
  invokes and hides/shows
            |
            v
desktop-scratchpad process
  + GTK/libadwaita window and canvas
  + session model: tree, anchors, order, expansion, selection, undo
  + temporary workspace directory
  + background worker pool and GIO adapters
            |
            v
GIO: files, trash, monitors, clipboard, drag-and-drop, default apps
```

Each invocation is an independent process. The GTK application is non-unique so a second invocation does not activate the first process and does not share its temporary workspace. Hiding and showing the window is controlled outside the process; it does not trigger startup, close, or workspace cleanup.

## Limits recorded by the design

- The workspace is destroyed when the process closes. Trashed entries remain in the system trash according to trash rules.
- Layout, zoom, pan, settings-independent view state, selection, child order, and expansion state are not saved into the workspace or into saved directory copies.
- Undo history is session-only and has no redo.
- Node dragging is the only layout editing operation. Nodes have no separate resize, rotate, or free-form text editing controls.
- Files are edited only by external applications opened through the default-application handler.
- A file-versus-folder collision during save or Copy Out is refused rather than replacing existing target content.
- Operations that modify files outside the workspace are not undoable.
