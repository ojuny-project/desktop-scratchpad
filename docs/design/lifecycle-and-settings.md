# Lifecycle and Settings Design

This document defines process startup, workspace creation and cleanup, persisted settings, close behavior, hiding and showing, and failure handling.

## Process lifecycle

### Startup

1. Load the user config from the XDG configuration directory. Missing fields take defaults. Invalid field values fall back to defaults for the affected field and surface a warning after the window opens. Invalid JSON syntax uses all defaults and surfaces a warning. The application does not overwrite an invalid file until the user changes a setting.
2. Resolve the workspace parent. An unset value or the empty string means the system temporary directory. A configured path must be absolute, existing, and a writable directory.
3. Create the unique workspace directory. On failure, show a startup error when a display is available, write the error to standard error, and exit non-zero. Do not fall back to another location.
4. Start the filesystem adapters, worker pool, coordinator, and recursive monitor.
5. Build the GTK application window and canvas with the empty session model.
6. Enter the GTK main loop.

Startup performs no network access and requires no daemon.

### Hidden and shown state

The scratchpad wrapper hides and shows the existing window through the windowing environment. The process, GTK main loop, worker pool, GIO monitors, workspace directory, and all session state remain alive.

External filesystem changes are reconciled while hidden. File content changes made by external applications still advance content revisions and changed state.

### Close request

A close request can arrive from the window close control, compositor close action, or process termination signal handled by the application. The close flow is:

1. Cancel active drag previews and inline entries.
2. Stop accepting new mutating commands. Wait for active filesystem jobs to finish or cancel them cleanly between copy chunks so the workspace directory is not removed under an active transfer.
3. Recompute changed state from current tree and content revisions.
4. If the close prompt setting is enabled, the workspace contains at least one file or folder, and the workspace is changed, show Save, Discard, and Cancel.
   - Save runs the Ctrl+S chooser and save flow. On successful save, continue closing. On failed or canceled save, remain open unless the user explicitly chooses Discard.
   - Discard continues closing without saving.
   - Cancel returns to the workspace.
5. If the prompt is disabled, the workspace is clean, or the workspace is empty, continue closing without a prompt.
6. Clear clipboard ownership markers, stop monitors, shut down the worker pool, remove the Downloads shortcut symlink if it still points to the workspace, and delete the temporary workspace directory recursively.
7. Exit the GTK application.

If cleanup of the workspace directory fails, the failure is reported on standard error. The process still exits. A workspace left behind by forced termination is not detected or deleted by a later launch.

### Trash and clipboard after close

- Entries moved to the system trash remain in the trash after close. They are not deleted when the temporary workspace directory is removed.
- System clipboard file URIs point to files in the temporary workspace. Closing the process invalidates those URIs. External applications that already copied the files are unaffected.
- Undo history, layout, zoom, pan, selection, and clipboard markers are discarded at close.

## Workspace creation

Workspace creation has `mktemp`-style semantics:

- Default parent: system temporary directory.
- Configured parent: the `workspace_parent` setting.
- Directory name: `desktop-scratchpad.` followed by a random suffix generated with exclusive create.
- Permissions: owner-only access.
- The full path is canonicalized and kept as the workspace root for the process.

Examples:

```text
Default: /tmp/desktop-scratchpad.a8f3k2
Configured parent: /home/user/scratch/desktop-scratchpad.9x2m4q
```

The exact random suffix and default parent path are provided by the platform temporary-directory and unique-creation facilities rather than hard-coded.

Configured workspace parents can be on any writable filesystem. Moving entries to the system trash may fail on filesystems without usable trash support or space. Delete then shows an error and leaves the workspace unchanged, as defined in [filesystem-and-data.md](filesystem-and-data.md).

## Settings file

Settings are stored per user at:

```text
$XDG_CONFIG_HOME/desktop-scratchpad/config.json
```

When `XDG_CONFIG_HOME` is unset or empty, the path is `~/.config/desktop-scratchpad/config.json`. The file is outside every workspace.

Schema:

```json
{
  "drag_in": "copy",
  "drag_out": "copy",
  "prompt_on_close": true,
  "downloads_link": true,
  "workspace_parent": null
}
```

| Key | Type and values | Default | Applies |
| --- | --- | --- | --- |
| `drag_in` | `"copy"` or `"move"` | `"copy"` | Immediately to the next external drag-in. |
| `drag_out` | `"copy"` or `"move"` | `"copy"` | Immediately to the next drag-out. |
| `prompt_on_close` | boolean | `true` | Immediately to the next close request. |
| `downloads_link` | boolean | `true` | Immediately creates or removes the `~/Downloads/scratchpad-link` (or `~/downloads/scratchpad-link`) symlink for the running workspace. |
| `workspace_parent` | null, empty string, or absolute directory path | null | Next process launch. Never moves the current workspace. |

Loading rules:

- Missing keys use defaults.
- Unknown keys are ignored.
- A wrong value type or unsupported enum value uses the default for that key and adds a warning.
- Invalid JSON syntax uses all defaults and adds a warning.
- `workspace_parent` is not validated during config loading. It is validated when a launch creates its workspace. An invalid configured value fails startup with an error.

Saving rules:

- Writes pretty-printed JSON to a temporary file in the config directory and renames it over the config file.
- Creates the config directory when needed.
- Settings changes are applied in memory before saving and remain active even if writing the config file fails; the write failure is shown as an error.
- Settings written by the application contain all five keys.

## Close prompt semantics

The close prompt is controlled by `prompt_on_close`, default enabled.

When enabled, the prompt appears only when both conditions hold:

- the workspace contains at least one file or folder,
- the workspace is changed relative to launch or the last successful Ctrl+S save.

A clean workspace, including one restored to the saved snapshot by Undo, closes without a prompt. An empty workspace closes without a prompt even if earlier operations marked it changed. Moving every entry out of the workspace leaves it empty and therefore closes without a prompt.

When disabled, close always proceeds without prompting and deletes the temporary workspace.

Saving from the close prompt uses the normal Ctrl+S flow: directory chooser, conflict preflight, and background copy. The workspace is deleted only after the save succeeds and the close sequence continues.

## Changed state at lifecycle boundaries

- Launch: empty tree equals empty saved snapshot, so the workspace starts unchanged.
- Successful save: the copied snapshot becomes the saved snapshot when the live snapshot still matches it.
- Failed save: the workspace stays intact and changed.
- Copy Out: no effect on changed state.
- Hiding and showing: no effect on changed state.
- External content modification: marks changed.
- Undo: recomputes changed state against the saved snapshot.

## Error reporting

- Startup workspace or config-parent failures: error dialog when a display exists and standard-error output, then non-zero exit.
- Config read or parse warnings: non-blocking warning after window construction.
- Job failures: visible error toast or dialog depending on whether the failure blocks a user-initiated flow.
- Close cleanup failures: standard-error output.
- No failure is silently ignored or reported only to a log file.
