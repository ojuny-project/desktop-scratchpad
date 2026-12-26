# Layout and Motion

This document defines canvas geometry, node footprints, radial folder layout, structure footprints, the deterministic elastic solver, animation, and the view transform. All geometry is in canvas units. Screen pixels are obtained through the view transform.

## Coordinates and node footprint

Canvas coordinates are continuous floating-point values with no grid, clamping, or snapping. Positive x points right and positive y points down.

Every node uses one `NodeMetrics` footprint derived from the active font and icon metrics:

- a themed icon box,
- a one-line label region with a maximum width; longer names ellipsize and expose the full name through a tooltip,
- theme padding around icon and label.

All nodes in a session share the same footprint rectangle `W x H`. The rectangle does not change when a folder expands or collapses. If theme font or text scaling changes the metrics, the application recomputes footprints and recalculates layout from the current anchors and tree state.

For collision and ring calculations each node has a collision disc centered on the node:

```text
r = sqrt(W^2 + H^2) / 2
```

The footprint rectangle lies inside the disc. Using one disc per node guarantees that two footprints cannot intersect whenever their discs do not overlap.

A constant clearance `g`, proportional to `r`, separates discs from each other and from parent nodes.

## Concentric radial layout

Each top-level structure root is the center of its own concentric tree. Only visible descendants participate. A folder is expanded when its children and lines are shown; a collapsed folder and a file are leaves.

### Depth rings

Every visible node at tree depth `d` from the structure root lies on concentric ring `d` around that same root center:

- The root node is at depth `0`.
- Direct visible children of the root are at depth `1` on ring 1 around the root.
- Grandchildren are at depth `2` on ring 2 around the same root, not on a circle centered on their immediate subfolder.
- Each further layer creates a larger concentric ring around the structure root.

All nodes at the same depth share one radius `R_d` from the structure root.

Ring radii are chosen from the footprint rectangles and clearance `g` rather than from circumscribed collision discs:

```text
clear_x = W + g
clear_y = H + g
min_ring_gap = max(2 * escape_boundary, H + g)
```

Two nodes are clear when `|dx| >= clear_x` or `|dy| >= clear_y`. Each `R_d` is at least `R_(d-1) + min_ring_gap` and is the smallest radius that keeps every depth-`d` node rectangle clear of every other depth-`d` node and of every node on an earlier ring. The minimum gap keeps adjacent rings visually separate and keeps capture bands from overlapping, while angular constraints grow rings only as far as rectangle clearance requires.

### Angular sectors

- The root's angular space is the full circle. Each child gets a share proportional to its visible subtree node count.
- Each child center sits at the middle angle of its weighted share.
- A sole child folder's sector is capped to `max(90 degrees, descendant_count * 45 degrees)`, so a sparse single subfolder uses a bounded arc while a dense one expands.
- When a folder has multiple children, their weighted shares use the full parent sector. A folder's sector is partitioned among its own children on the next ring by the same weighted rule, and each grandchild center sits at the middle angle of its sub-share.
- Multiple expanded subfolders occupy separate radial segments of the same deeper ring. This recursion repeats for nested subfolders. Angular order follows child order counterclockwise.

Layout records for each folder with visible children: the ring center (the structure root position), the children ring radius, the folder's sector start angle, and its sector width. Child slot angles are the centers of weighted sub-sectors inside that sector. Ring guides leave a clear angular gap and draw radial tick marks at sector boundaries so segments are visible. Each folder draws one radial stem from its footprint edge to the midpoint of its ring segment instead of an individual connector to every child.

### Child order and insertion

The default child order is folders before files, each group sorted alphabetically by name. A newly discovered or inserted child without an explicit ring insertion position is inserted at its default sorted position relative to the existing children. Rename does not reorder children.

- Dropping or pasting into a folder node inserts using the default sorted position.
- Capturing in a ring inserts a dragged entry or ordered block at the angular insertion index matching the pointer inside the folder's sector.
- Ring reordering changes the child order immediately in preview and commits the order on release.
- External reconciliation inserts newly discovered children using the default sorted position and removes missing children without reordering survivors.

### Recalculation

The full recursive concentric layout is derived data. It is recalculated whenever visible structure changes:

- folder expansion or collapse,
- adding or removing a child,
- ring reorder,
- rename that changes label metrics,
- reparenting,
- reconciliation of external changes,
- undo restoring order, membership, or expansion,
- font or icon metrics changing.

A recomputation produces new node target positions, ring radii, and angular sectors. Presentation animates from previously rendered positions to the new targets. No child coordinate is stored as user state.

## Structure footprints

A structure is a top-level node plus all visible descendants. Its footprint is a disc centered on the top-level node's rendered root position with radius:

```text
S(structure) = max(r, R_max_depth + r)
```

where `R_max_depth` is the largest visible ring radius in the structure.

The anchor of a structure is the canvas position assigned to its top-level node. A structure's visible arrangement is the concentric radial layout rooted at that node, translated so the top-level node sits at the structure's rendered position.

Collapsed descendants do not contribute to ring depth, so collapsing a folder shrinks its structure footprint. Expanding grows it. Reparenting a child out of a structure shrinks the old structure and grows or creates the new structure.

## Elastic solver

The solver arranges structure footprints so they do not overlap while structures return toward their anchors. It operates on structure discs only. Internal node positions come from radial layout.

### Inputs

For each structure `i`:

- `anchor_i`: canvas position of its top-level node,
- `footprint_i`: radius `S_i`,
- `rendered_i`: position at the start of the solve,
- pin state: pinned at a target position, dragged at a pointer position, or passive.

Expansion and contraction use pinned or passive structure solves so growing footprints push other whole structures outward. Dragged structures use a dragged pin that follows the pointer but is excluded from collision separation: dragging an item never moves or pushes other structures, so a folder remains in place while an item is dragged over it. All other structures keep their anchors and rendered positions. A free drop assigns the dragged structure a clear anchor without moving unrelated structures.

### Settled-position rule

The solver computes a deterministic set of positions satisfying, for every pair of structures `i != j`:

```text
distance(pos_i, pos_j) >= S_i + S_j
```

Pinned structures keep their pinned positions. Passive structures are attracted toward their anchors and separated from overlaps. The plane is unbounded, so a valid arrangement exists for any finite set of discs.

### Iterative algorithm

The implementation uses projected relaxation over the pure layout state:

1. Initialize passive structures at their current rendered positions.
2. Repeat for a bounded number of iterations:
   1. Move each passive structure a small fraction toward its anchor. Pinned and dragged structures do not move.
   2. For every overlapping pair in stable identity order, skipping pairs that contain a dragged structure:
      - If one is pinned, move the passive structure along the center-to-center vector by the full penetration depth.
      - If both are passive, move each by half the penetration depth in opposite directions.
      - If centers coincide, choose the direction from the stable structure identity ordering.
   3. Stop when maximum penetration and anchor residual are below tolerance.
3. If the iteration limit is reached with remaining penetration, continue with the same deterministic order until penetration is below tolerance. Anchor attraction may be disabled in the fallback phase.

Gauss-Seidel ordering uses stable structure identity order so a given input always produces the same settled positions. Pairwise separation is evaluated against already-updated positions in the current iteration. The exact relaxation factor and tolerances are constants in the solver module and are covered by convergence tests.

### Behavior consequences

- A growing structure pushes other whole structures outward. Displacement propagates through chains.
- A shrinking structure removes constraints. Anchor attraction pulls displaced structures back elastically until an overlap would occur.
- Dragging moves chosen structures under the pointer without displacing any other structure. A folder stays fixed while an item is dragged onto it, allowing a folder drop. On release into free space, the dropped structure receives a clear anchor while unrelated structures stay put.
- No attraction runs on idle structures once settled. There is no gravity, continuous spring oscillation, or autonomous camera motion.

## Animation

The solver produces target positions. Presentation keeps a rendered position for every structure and node and moves rendered positions toward targets.

- Animations run on the GTK frame clock only while positions differ from targets.
- Motion uses a critically damped or eased critically damped response with no overshoot at rest. Exact duration and stiffness are presentation constants.
- Expansion and collapse animate child nodes between the parent center and their ring slots. The structure footprint updates at the start of the transition so outside structures yield while children unfold.
- Collapse removes descendants from collision and lines at the start of the retract transition; the final hidden state has no footprints for them.
- A new drag, drop, zoom-independent layout change, or undo during an animation retargets the solver from the current rendered positions.
- After all rendered positions are within epsilon of targets, the animation clock stops.

Tests assert settled target positions from the solver, not animation timing.

## Ring thresholds

Thresholds are defined for the dragged node center, after subtracting the initial grab offset from the pointer. Let `d` be the distance from the dragged node center to the structure root (the ring center), `R` the folder's children ring radius, and `B` the visual band half-width measured from the ring centerline. For nested folders, the band applies only inside the folder's angular sector.

```text
B = max(0.6 * H, 0.25 * W)
hysteresis_margin = 0.1 * B
capture_boundary = B - min(hysteresis_margin, B / 2)
escape_boundary  = B + min(hysteresis_margin, B / 2)
```

Values are clamped so both boundaries remain positive and the capture boundary is smaller than the escape boundary. `B` is derived from node footprint dimensions so bands stay modest relative to ring separation.

- A free node enters capture when `abs(d - R) < capture_boundary`.
- A captured node leaves capture when `abs(d - R) > escape_boundary`.
- The region between the two boundaries is the dead zone.

`hysteresis_margin` scales with `B`. Because the node center stays at `R` while captured, a captured drag does not move radially.

Angular reorder hysteresis uses the angular gap between adjacent slots:

- Crossing from the current slot toward an adjacent slot changes order only after passing `gap / 2 + angular_margin`.
- The margin is 8 percent of the angular gap and is bounded so it cannot exceed half a gap.
- Sector-boundary switching has its own angular dead band of up to 15 percent of the folder's sector width or one clearance radius, whichever is smaller. A captured node changes to a sibling ring segment on the same ring only after crossing that band, reducing snapping at segment joins.
- In a full circle, crossing remains cyclic. In a bounded sector, edge slots stop at the end of the sector.

## View transform

Let `view_origin` be the screen position of canvas point `(0, 0)`, and `zoom` a positive scale factor.

```text
screen = view_origin + canvas * zoom
canvas = (screen - view_origin) / zoom
```

Panning changes `view_origin`. Zooming scales around a fixed screen point `p`:

```text
canvas_anchor = (p - view_origin) / old_zoom
new_view_origin = p - canvas_anchor * new_zoom
```

Zoom range is 25% to 100% to 400%, starting at 100%. Zoom scales rendering and inverse hit testing of icons, labels, lines, and footprints. Layout coordinates, anchors, ring radii, solver footprints, and drag thresholds are not rewritten by zoom.

Thresholds are evaluated in canvas units after converting pointer coordinates, so capture behavior is invariant under zoom.

## Recenter

Recenter computes the axis-aligned bounding box of visible node footprint rectangles in merged layout targets, ignoring hidden descendants. It pans so the bounding-box center maps to the viewport center at unchanged zoom. For an empty visible set it maps canvas origin `(0, 0)` to the viewport center. Recenter does not alter anchors, structure positions, selection, expansion, or zoom.
