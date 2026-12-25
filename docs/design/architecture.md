# Architecture Design

This document defines crate dependencies, module boundaries, threading, filesystem coordination, GTK integration, and packaging.

## Dependencies

Direct dependencies follow the ojuny GTK application stack and the resolved design decisions:

```toml
gtk = { package = "gtk4", version = "0.9", features = ["v4_10"] }
adw = { package = "libadwaita", version = "0.7", features = ["v1_4"] }
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
async-channel = "2"
zip = { version = "2", default-features = false, features = ["deflate"] }
tar = "0.4"
flate2 = "1"
xz2 = "0.1"
bzip2 = "0.4"
zstd = "0.13"
```

Archive and decompression crates are used only by the filesystem adapter. The zip crate enables stored and deflate entries. Nix builds provide native `liblzma`, `bzip2`, and `zstd` inputs for the compression crates.

The exact minor versions are locked in `Cargo.lock`. GIO and GLib are used through the `gtk::gio` and `gtk::glib` re-exports.

The deterministic layout and elastic solver are implemented in the crate. No physics or graph-layout dependency is used. Worker threads use the standard library plus `async-channel` for result delivery.

## Module layout

```text
src/
  main.rs                 startup, config load, workspace creation, application run
  config.rs               JSON settings schema, load, validation, atomic save
  core/
    mod.rs
    ids.rs                NodeId, StructureId, generation handling
    tree.rs               tree model, child order, insertion, structure derivation
    geometry.rs           Point, Rect, distance, footprint circles, bounding boxes
    metrics.rs            NodeMetrics and theme-derived constants
    layout.rs             recursive radial layout and enclosure radii
    solver.rs             deterministic elastic structure solver
    interaction.rs        selection, drag state machine, ring thresholds, drop rules
    commands.rs           user commands, pending previews, commit and rollback
    undo.rs               undo records, validation, inverse command construction
    changed.rs            snapshots, content revisions, changed-state comparison
  fs/
    mod.rs
    workspace.rs          unique workspace directory creation and cleanup
    scan.rs               non-following tree scan and metadata capture
    jobs.rs               job request and result types
    coordinator.rs        worker pool, path locks, scheduling, cancellation
    transfer.rs           copy, move, import, Copy Out, Save, staging
    archive.rs            archive extraction, single-file decompression, format detection
    trash.rs              GIO trash plus trashinfo capture and restore
    watch.rs              recursive GIO monitors and event coalescing
    launch.rs             default-application launch through GIO
  ui/
    mod.rs
    app.rs                AdwApplication, actions, accelerators, lifecycle
    window.rs             AdwApplicationWindow, toolbar, zoom controls, status
    canvas.rs             custom canvas widget, snapshot rendering, hit testing
    input.rs             pointers, gestures, drag and drop, zoom and pan
    overlay.rs            inline entries, popovers, message dialogs, toast helper
    chooser.rs            folder choosers and conflict dialogs
    clipboard.rs          GTK clipboard content provider and URI-list reader
    preferences.rs        preferences window
    icons.rs              content-type icon lookup and paintables
```

### Dependency direction

```text
ui  ---> core
 |         ^
 v         |
fs  -------+
```

- `core` contains plain Rust data structures and algorithms. It does not import GTK, libadwaita, GIO, or GLib. It can be tested without a display.
- `fs` depends on `core` types and GIO. It performs filesystem work and returns plain job results. It does not touch GTK widgets or main-thread session state.
- `ui` depends on GTK, libadwaita, GIO, `core`, and `fs` job types. It owns the window, input, rendering, dialogs, and main-thread session state.
- `main.rs` owns wiring and startup order. No lower layer depends on `ui`.

## Threading model

### Main thread

The GTK main thread exclusively owns:

- widgets, canvas rendering, animations, and dialogs,
- the committed session model and all session metadata,
- pending command previews and undo stack,
- settings state,
- the changed snapshot and saved snapshot,
- all calls into `core` interaction and layout algorithms.

No blocking filesystem operation runs on the main thread. Reading settings and creating the workspace occur once at startup before the main loop. Copy, move, trash, scan, import, export, and save operations are worker jobs.

### Worker pool

The coordinator owns a fixed pool of worker threads with size `max(1, min(4, available_parallelism))`.

Workers execute `Job` values with GIO and return `JobResult` values. Job values and results contain only `Send` data: paths, operation identifiers, snapshots, trash handles, errors, and counters. Workers never hold pointers to GTK objects or UI state.

Result delivery uses an `async-channel` consumed on the GTK main loop, following the pump pattern used by other ojuny GTK applications. Main-thread handlers apply result messages through the model recomputation and command commit path.

### Path locks and scheduling

Every job declares locks before it is queued:

- `Read(path)` for source contents and scans,
- `Write(path)` for modification, creation, deletion, rename source and destination, trash, and destination writes.

Path lock rules:

- Locks apply to absolute paths and cover descendants of a directory path.
- Ancestor and descendant paths conflict when either side requests a write.
- Read-read pairs do not conflict.
- Read-write and write-write pairs conflict.
- A job whose requested locks conflict with an active or earlier queued conflicting job waits in FIFO order.
- A job holding locks for many paths acquires all requested locks atomically from the scheduler. It does not deadlock by partial acquisition.

Disjoint operations run concurrently in the pool. Examples:

- Copying two disjoint entries inside the workspace can copy file contents concurrently.
- Trashing one entry and copying another disjoint entry can overlap.
- Save reads the workspace root and writes the chosen destination, conflicting with every workspace tree mutation.
- Any mutation of a directory conflicts with operations on its children.
- Full rescans take read locks across the workspace and reconcile only after writers finish.

Workers receive a cancellation token checked between file chunks and before commit renames. A canceled job removes its staging output and reports cancellation. Committed renames are not interrupted mid-rename.

### External changes and job races

External applications do not participate in path locks. The coordinator therefore treats jobs as best-effort against external races:

- Each job revalidates source and destination state immediately before commit.
- A validation failure aborts the job before its final rename when possible.
- Watcher events for a job's locked paths are absorbed into that job's completion message.
- After every job and after debounce windows, reconciliation compares disk with the model. Disk remains authoritative.
- Stale watcher generations are ignored when a newer full rescan has already been applied.

## Main-loop data flow

```text
GTK input event
  -> canvas converts screen coordinates to canvas coordinates
  -> core interaction updates selection, preview, capture state, or command intent
  -> core layout and solver compute target positions
  -> canvas redraws; frame clock animates toward targets

Commit-triggering action
  -> core validates and builds pending command
  -> coordinator queues job with locks
  -> main thread shows pending state and disables conflicting actions
  -> worker returns JobResult
  -> main thread reconciles changed paths or full tree
  -> on success commits pending model change, updates undo stack and changed state
  -> on failure discards preview, reconciles disk state, shows error
```

Pure session operations such as selection, child reorder commit, anchor release, zoom, pan, and expansion do not submit filesystem jobs. They update the model directly and recalculate layout.

### Preview and commit rules

- Reparenting, imports, deletes, renames, and creation use a pending command with a visible preview or pending state.
- The committed tree changes only after the filesystem job succeeds and the model is reconciled.
- On failure the pending preview is removed, the model reconciles with disk, and the error is shown.
- Drag previews live in interaction state and never own filesystem truth.
- A mutation on the same structure is rejected or queued while a conflicting pending command is unresolved.

## Watcher architecture

The watcher manager keeps one `gio::FileMonitor` per workspace directory. It owns:

- a map from directory path to monitor,
- monitor subscriptions for new directories discovered by reconciliation or events,
- a debounce timer on the GLib main context,
- dirty path and full-rescan flags.

Events schedule a coalesced rescan job through the coordinator. The scan captures directories and file metadata. The main thread reconciles the resulting snapshot using the rules in [filesystem-and-data.md](filesystem-and-data.md). Monitor overflow or root removal forces a full rescan.

## Layout and animation integration

`core::layout` computes target local positions and branch enclosure radii recursively from the committed or preview tree. `core::solver` computes settled top-level structure positions from anchors, footprints, pins, and current positions.

The canvas keeps rendered positions separate from target positions. A `gtk::TickCallback` advances animations only while residuals are above epsilon. Pointer events update interaction previews and targets immediately. GSK snapshot rendering applies the pan and zoom transform through the widget's snapshot.

## Clipboard and drag-and-drop integration

- Clipboard writes use `gdk::Clipboard` with a `gdk::ContentProvider` that exposes `text/uri-list` and an internal token MIME type, with URI-list data in that exact format.
- Clipboard reads inspect content asynchronously in precedence order:
  1. internal token MIME plus matching workspace `text/uri-list` payload,
  2. `GdkFileList` or `text/uri-list` file content,
  3. clipboard image content read as a `GdkTexture` and encoded to PNG bytes on the GTK main thread,
  4. non-empty `text/plain` UTF-8 text,
  5. unsupported or empty content.
- Text and PNG bytes are captured on the main thread and passed as `Send` payloads to the worker pool. Workers stage the new file, commit it by rename, and return the created path; no filesystem write runs on the GTK main loop.
- Image decode failures and text read failures produce an error result without creating a node. The internal-versus-external and MIME-precedence decision is exposed as a pure helper so it can be tested without a compositor.
- External drops use a `gtk::DropTarget` accepting file-list and URI-list content. Drop motion is converted to canvas coordinates for capture previews. Dropped image files remain normal file imports through their file URIs.
- Node drags use a `gtk::DragSource` so dragging outside the window works without handing off between gesture systems. The canvas installs its own local drop target and renders the active preview while the pointer is inside the window; the default drag icon is suppressed or minimized for internal motion. External targets receive workspace file URIs.
- Drag actions are selected from the configured Copy or Move preference. Canceled or copy-only external targets leave workspace originals unchanged.

## Undo architecture

`core::undo` stores metadata records only. Interaction commands produce records after successful commit. Undo itself is represented as a command; the coordinator schedules any required filesystem move, restore, or trash job. On success the main thread removes the top record. On validation or job failure the record remains and nothing commits.

Undo and redo are distinct: this design has no redo stack.

## Configuration architecture

`config.rs` owns the settings struct, defaults, enum parsing, load rules, validation, and atomic save. The UI preferences window edits the settings struct and calls save on each change. Workspace creation reads `workspace_parent` only during startup.

## Errors and panics

- Public fallible operations return typed errors with a user-facing message and an optional underlying cause.
- UI boundaries convert errors into dialogs, toasts, or status strip text.
- Filesystem workers never panic on expected I/O errors.
- GTK callbacks avoid borrowing state across asynchronous boundaries.
- A panic in the main thread terminates the process. A workspace left behind is not recovered on next launch.

## Packaging and build

The repository contains a Cargo project and a Nix flake.

Flake outputs:

- `packages.<system>.default` and `packages.<system>.desktop-scratchpad`: Rust package built with `rustPlatform.buildRustPackage`, `cargoLock.lockFile`, GTK 4 and libadwaita build inputs, `pkg-config`, `wrapGAppsHook4`, and check execution.
- `devShells.<system>.default`: Rust toolchain, pkg-config, GTK 4, libadwaita, GIO/GLib development files, and the headless display tooling needed for the GTK smoke test.

Supported Nix systems are `x86_64-linux` and `aarch64-linux`. The package declares `mainProgram = "desktop-scratchpad"`, the GPL-3.0-or-later license from the repository, and Linux platforms.

No desktop entry, icon installation, D-Bus service, or system module is required by this repository. The ojuny patch that wires the scratchpad supplies those integration pieces.
