# UI and Window Design

This document defines the GTK and libadwaita window structure, toolbar, canvas presentation, dialogs, preferences, theme usage, and scratchpad integration.

## GTK stack and application identity

The application uses the same GTK stack as other GTK applications in the ojuny ecosystem:

- Rust 2021.
- `gtk4` 0.9 with feature `v4_10`.
- `libadwaita` 0.7 with feature `v1_4`.
- GIO and GLib through the re-exported `gtk` crates.

Application identity:

- Package and executable: `desktop-scratchpad`.
- GTK application ID: `org.ojuny.DesktopScratchpad`.
- Application type: `adw::Application` with non-unique registration so every invocation owns a separate process, window, and workspace.
- No D-Bus activation, desktop entry, or background service is required. The scratchpad wrapper invokes the executable.

## Window hierarchy

```text
AdwApplicationWindow
  AdwToolbarView
    top bar: AdwHeaderBar
      no centered title widget (window title property remains "Desktop Scratchpad")
      start: New Folder
      end: Recenter, zoom controls, Copy Out, Save, primary menu
    content: AdwToastOverlay
      GtkOverlay
        Canvas widget (custom GtkWidget)
        inline entry overlay (created only while renaming or naming a folder)
    bottom bar: status revealer
      spinner, current operation summary, dismissible error summary
```

The window fills the area assigned by the compositor or scratchpad wrapper. It does not save or restore size, position, maximized state, or monitor placement.

While a filesystem job is active, the status revealer appears with a spinner and short operation label. Transient success and error messages use `AdwToast` inside the overlay. Blocking errors and confirmations use `AdwMessageDialog`. Panning, zooming, selection, and viewing remain usable during jobs.

## Header bar

The header bar uses `AdwHeaderBar` with no centered title widget so the window can shrink to the width of its toolbar controls. The window title property remains `Desktop Scratchpad` for the compositor and task switcher.

Start side:

- New Folder button with a folder-plus icon and tooltip. Disabled while a conflicting command is pending.

End side:

- Recenter button with a target-style icon and tooltip. Always available.
- Open Workspace Folder button with a folder icon and tooltip, launching the workspace root in a new system file-browser window, using new-window flags for known file managers and falling back to the default URI launch. Always available.
- Zoom control group: zoom-out button, percentage label/button that resets to 100%, zoom-in button. Buttons disable at the zoom limits.
- Copy Out button with tooltip. Disabled when selection is empty.
- Save button with tooltip showing Ctrl+S.
- Primary menu button containing Preferences.

Buttons use icon-only presentation with accessible labels and tooltips matching the same pattern as other ojuny GTK applications.

## Canvas presentation

The canvas is one custom `gtk::Widget` subclass. It does not create a child GTK widget per node. All nodes, lines, selection rings, and previews are drawn in the widget's snapshot method using the current view transform.

### Paint order

1. Theme surface background.
2. Subtle ring guides for expanded folders. Guides become stronger for selected folders, the captured folder, and the target folder during a drag. Adjacent ring wedges keep a clear angular gap and do not share boundary ticks.
3. One radial connector stem from each expanded folder's footprint edge to the midpoint of its ring segment. Stems use theme border or accent colors for active/selected branches and never paint over node footprints.
4. Node footprints in stable paint order: resting nodes first, selected nodes above them, the active dragged preview above all.
5. Selection outlines and focus indication.
6. Insertion markers, ring slot previews, and the shift-drag selection box for drag operations.
7. Empty workspace hint when no nodes exist.

### Node visuals

Each node displays:

- A file or folder icon resolved from the active GTK icon theme using the standard GIO entry icon or content-type icon names used by GTK file managers. Canvas nodes use the theme's normal full-color file and folder icons; symbolic variants are used only as a fallback when the active theme does not provide the named icon. Decodable image files draw an aspect-preserving thumbnail in the icon box instead, with the themed icon as fallback.
- A single-line label below the icon, ellipsized at the footprint label width. The full name is available through a tooltip.
- A subtle background or outline derived from theme colors when hovered, selected, or focused.
- A small expand or collapse control on folders with children. It reflects expanded state and remains visible for keyboard and pointer access.
- Reduced opacity for nodes participating in a cut preview.
- A pending visual state while a filesystem command for that node is unresolved.

Node labels and icons are scaled by zoom as part of the canvas transform. Labels are rendered through Pango with the theme font and text scaling.

### Connector lines

Connector lines connect a folder to each visible child. The line starts and ends at footprint edges along the center-to-center direction so it does not cross node visuals. A gentle curve with control points along the radial direction connects the endpoints. Lines follow rendered node positions every frame of a drag, reflow, or elastic settle.

### Drag preview

- Captured drags render the dragged node on the parent ring at its snapped angular slot. An insertion marker shows the adjacent gap used by the hysteresis state. The preview ring guide highlights the captured folder.
- Free drags render the dragged structure at the pointer with a raised shadow. A distinct drop highlight marks a folder node under the pointer or a ring capture target.
- The original parent layout is previewed without an extracted entry while a child is in free drag. Re-entering a ring previews insertion into that ring.
- Escape restores the preview to committed state immediately.

### Empty state

An empty workspace draws a centered, non-interactive hint in muted theme colors:

```text
Drop files here, paste files, images, or text, or create a folder.
```

The hint disappears as soon as the tree contains a node.

## Theme usage

Libadwaita is the chosen widget and styling layer, matching other ojuny GTK applications. The application follows the libadwaita system style, accent color, icon theme, font settings, and high-contrast style.

- No hard-coded colors appear in canvas drawing. Colors for background, foreground, borders, accents, selection, warning, and error states come from the active style context or libadwaita named colors.
- Custom CSS uses named theme colors such as `@accent_bg_color`, `@accent_color`, `@window_fg_color`, and `@borders`; it does not set palettes.
- Canvas node icons come from the active icon theme's standard file and folder icons, matching standard GIO icon names. Header, toolbar, and expand-control icons use the theme's symbolic UI icons.
- Icon appearance follows the GTK icon theme. A file explorer that uses a different icon source or custom folder color variants does not change the icons used by this application.
- Font metrics drive node footprints and text layout.
- A style or font change updates canvas metrics, recalculates layout, and redraws.

Third-party GTK themes that libadwaita does not support are not reproduced. This is the accepted consequence of using the ojuny GTK application stack.

## Inline entries

New Folder and Rename use one reusable inline entry overlay:

- The entry is a themed `GtkEntry` placed over the canvas at the node's screen position or the target creation point.
- The entry is transformed with the canvas pan and zoom so it stays aligned with the node.
- Existing names are selected for quick replacement.
- Invalid or conflicting names show an error style and message and keep the entry open.
- Enter commits, Escape cancels, and focus loss behaves like Cancel for New Folder and like leaving the entry open with an error for invalid Rename input.
- While an inline entry is active, canvas shortcuts do not fire and pointer drags on other nodes are ignored.

## Dialogs and file choosers

- Delete confirmation: an `AdwMessageDialog` naming the selected entries and warning when folders with contents are included. Buttons are Cancel and Delete.
- Save and Copy Out conflict dialog: an `AdwMessageDialog` listing conflicts and offering Cancel and Replace. File-versus-folder conflicts show an error dialog instead and offer no Replace action.
- Error dialog: an `AdwMessageDialog` with the failed operation and user-facing error text.
- Close prompt: an `AdwMessageDialog` with Save, Discard, and Cancel.
- Folder chooser for Ctrl+S and Copy Out: async `GtkFileDialog::select_folder`. The chosen folder is validated before submitting a job.
- Folder chooser for the workspace parent setting: the same file dialog, applying to the next launch.

## Preferences

Preferences open in an `AdwPreferencesWindow` using libadwaita 1.4 widgets. All rows use theme styling and accessible labels.

Workspace and drag groups:

- Drag into workspace: `AdwComboRow` with Copy and Move.
- Drag out of workspace: `AdwComboRow` with Copy and Move.
- Ask before closing with unsaved items: `AdwSwitchRow`.
- Workspace parent: `AdwEntryRow` showing the configured absolute path or an empty value for the system temporary directory, with a folder-choose button. A short explanatory row states that this setting applies to the next launch.

Changes to the first three settings apply immediately and are written to the user config. Workspace parent changes apply to the next process launch and never move the current workspace.

## Tooltips and context feedback

- Hover tooltips show the full node name and kind. Files also show their content type description when available.
- Folder expand controls have Expand or Collapse tooltips.
- Context menu items use the labels defined in [interaction.md](interaction.md).
- Errors caused by refused drops, invalid renames, failed undo validation, or failed trash operations appear in a dialog or toast and do not silently disappear.

## Scratchpad wrapper integration

The scratchpad wrapper is external to the application. The wrapper:

- invokes the `desktop-scratchpad` executable,
- controls monitor placement and window geometry,
- hides and shows the existing window,

The application does not request layer-shell placement, save window geometry, or create a tray icon. Hiding the window does not close the process and does not trigger workspace cleanup. Because instances are non-unique, the wrapper is responsible for ensuring it summons the process it started rather than launching a second one.
