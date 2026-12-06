# Block Diagram — Feature Specification

Status: implemented. The feature shipped in v1.1.5 (commit `94c9ef2`) and
was extended by rounds 1–8 (committed through `a330aaf`); rounds 9–10 are
implemented and verified but not yet committed. This document consolidates
the original brief, the 13 design grills, and the rulings of rounds 1–10
into one specification. Where a later ruling supersedes an earlier one,
the current rule is stated in the body and the change is recorded in
Appendix A.

Scope: the Diagram tab of the WHAT web client — a block diagram of module
instances from the loaded KDB, drawn and edited interactively. The feature
is client-only; it reads the KDB through `kdbManager` and adds no server
or interpreter surface. (The one related interpreter change, the
hierarchy-link repair, is specified by its own regression checker,
`check_hierarchy.py`.)

## 1. Overview

The Diagram tab shows a nested canvas of module blocks. Each block is one
module *instance*; its ports appear as IO pins on the block's perimeter.
Pins can be single signals or buses (bundles of signals). The user grows
the diagram by *extending* a pin: the module(s) connected through that pin
on the inside (children of the block's module) or the outside (parent,
siblings) are drawn, and the wires for the connections the user chose to
show are drawn with them.

The diagram is a working sketch, not a generated schematic: the user
arranges, resizes, renames, hides, restyles, and re-routes freely, and the
whole state persists with the application session (§13).
The canvas is not text-selectable: dragging never selects block
titles or pin labels (round 22).

## 2. Concepts and data model

All diagram state is plain JSON (`DiagramState`, in
`web-client/src/modules/diagram/diagramTypes.ts`):

- **Block** (`DiagramBlock`): one drawn module instance — `moduleId`,
  canvas position `x/y`, optional user size override `w/h`, optional
  `customName`, a name-label offset (`labelDx/labelDy`), its `pins`, its
  `hiddenPins`, and `parentId` (the block it is nested inside, or `null`
  on the canvas).
- **Pin** (`DiagramPin`): one IO item on a block. A pin has one or more
  **members** (`DiagramPinMember`: global signal id, name, direction,
  msb/lsb). One member = a single signal; several = a bus. The pin's
  label is its `autoName` (the signal name, or the members' common
  prefix for a bus) unless the user renamed it (`customName` wins and is
  never overwritten).
- **Spot** (`PinSpot`): where a pin's knob sits — an edge
  (`left/right/top/bottom`) plus `pos`, an **absolute pixel offset**
  along the edge's pin segment measured from the segment's start corner
  (top for vertical edges, left for horizontal). A pin carries one spot
  per direction class present among its members (§5.2). *History:*
  before round 10, `pos` was a 0..1 fraction of the segment; see §13 for
  the migration.
- **Wire** (`DiagramWire`): a drawn connection segment between two pin
  endpoints (block + pin + signal id at each end). Wires are derived
  from the blocks, the connection cache, and the shown-set (§7); they
  are not stored, except for their per-wire decorations (names, styles,
  routes, hidden ids).
- **Shown-set** (`DiagramState.shownConns`): the set of connection
  pairs (`"minGid:maxGid"`) the user has chosen to draw. Wires exist
  only for pairs in this set (§7.1).
- **Decorations**: `wireNames` (custom wire labels by wire id),
  `blockStyles` / `wireStyles` (user line styles, §10), `wireRoutes`
  (user turn points by wire id, §8.4), `hiddenWires` (wire ids the user
  hid, §9.4).

Derived geometry (in `diagramModel.ts`): a block's rectangle is the
maximum of its user size override, its pin content (per-edge pin counts
× `PIN_ROW_H` = 19 px rows below a 42 px header), and the extent of its
nested children plus padding. Default block width is 236 px.

## 3. Seeding and stickiness

(Grill 6, ruled (b).)

- The diagram is seeded with a single block for the currently selected
  module when the Diagram tab is first opened, or when the diagram is
  empty.
- Afterwards the diagram is **sticky**: changing the hierarchy selection
  does not change the diagram; it only highlights the selected module if
  that module is already drawn (amber border).
- Reseeding is an explicit action ("Diagram from selected module" /
  the ▦+ toolbar action on an empty or replaced diagram).
- **Multiple diagram tabs** (round 16, ruled (b)): every "Add
  Diagram Tab" click opens a **new** diagram tab seeded from the
  current selection — duplicates of the same seed are allowed.
  (Before round 16 there was exactly one diagram; the button
  merely focused it, so diagramming a second module meant
  reseeding and losing the first layout.) Each tab is an
  independent diagram with its own blocks, view (pan/zoom), and
  Revert history; a tab's title is its seed module's leaf name;
  closing a tab discards its diagram. The per-tab "Diagram from
  selected module" action reseeds only that tab.

## 4. Ports and connection classification

A block's IO items are the ports of its module instance (from
`kdbManager.getSignalDefs`). Whether a port's connections are *inner*,
*outer*, or *local* is derived from signal connections
(`kdbManager.getSignalConnections`), never from the KDB's module tree.

For a port `g` (direction `dg`) of module `M` and a connected signal `h`
owned by module `O`:

- `O == M`, `O == def(M)`, or `h` is a constant → **local** (the
  connection is logic inside `M` itself).
- `h` is not a port of `O` → **outer** (a net owned by an enclosing
  module). Outer extension follows one transparent hop through such a
  parent-side net to the sibling ports it reaches.
- `h` is a port of `O`:
  - `h` drives `g` → **inner** iff `dg == OUTPUT`;
  - `h` loads `g` → **inner** iff `dg == INPUT`;
  - INOUT: drivers classify outer, loads classify inner.
  - Otherwise the connection is **outer**.

## 5. Buses

### 5.1 Formation (Grill 1, user's mechanism)

- A bus **seeds** from same-prefix signals whose declarations are on
  **adjacent source lines**.
- Another same-prefix signal **joins** the bus if it connects, inner or
  outer, to the **same module** as the bus's members.
- Adjacency plus connectivity define the bus — prefix shape alone does
  not. Signals that meet neither rule stay single pins.

### 5.2 Mixed directions and knobs (Grill 2; round-1 Issue 4)

- A bus may mix input, output, and inout members; grouping is
  direction-agnostic.
- The bus is one object (one name, one membership, one editor) but
  carries **one knob spot per direction class present**.
- Dragging any part of a bus — label or any knob — moves **all** of its
  spots together as a rigid set. Knobs are drag handles in their own
  right. The set is a **rigid chain on the perimeter arc** (round 23,
  ruled (a)): the grabbed knob follows the pointer exactly (its own
  projection is the round-11 one — the nearest perimeter spot to its
  translated drag-start anchor), and every companion keeps its arc
  distance from the grabbed knob. The spacing between a bus's knobs
  is therefore invariant at all times — across edges, around
  corners, and at segment-end clamps. This supersedes both the
  round-11 plane translation (independent per-knob projection let
  the spacing drift, and at a clamp could pile a companion under
  the grabbed knob — the round-22 fallback patched only that pile)
  and the fallback itself: under the chain, gaps never change
  during a drag, so there is nothing to collide with.
- The knob-to-knob arc distances (**gaps**) are derived from the
  spots: order the knobs along the arc and cut at the largest
  gap — the **seam**, the empty stretch of perimeter, which is not
  a knob spacing. The signal selection panel shows one spacing
  field per gap (round 23); editing a gap re-seats the knobs
  after it along the arc, keeping their own gaps, and the seam
  absorbs the change (every gap and the seam stay at least 4 px).
  Resizing a block likewise re-seats each multi-knob pin's
  companions on the new rectangle at their pre-resize gaps, the
  seam absorbing the perimeter change — spacing survives resizes
  too.
- Pin drags (label or knob) have a **5 screen-px dead zone**: below
  it nothing moves and the merge dwell cannot arm, so a plain click
  merely selects the pin (round 11).
- Default arrangement (round-1 amendment 2): IO items spread half and
  half over the left and right edges in declaration order. The item
  is the **pin**: all of a bus's direction knobs stay consecutive on
  the same edge, and the pin's name labels that group — a companion
  knob never sits alone and nameless on another edge (round 11,
  superseding the per-knob spread). The label is centred on the
  span of the pin's knobs **on the label's own edge** (round 15,
  ruled (a)): a bus with knobs for two or three directions carries
  its name midway between the outermost of them, not beside the
  first one; a pin whose knobs straddle two edges (possible in
  saved or merged states) keeps its label centred over the knobs
  on the label edge alone. There is **no direction-to-side
  rule**; the spread is a default only, never forced — the user can
  drag any IO to any edge.

### 5.3 Editing (Grill 5; round-1 Issue 1; round-2 item 5)

- The pin editor lists a bus's members with checkboxes; **Shift-click
  selects a range** (the range takes the clicked checkbox's new state).
  **Select all** / **Deselect all** buttons set every checkbox at
  once (round 12).
- **Split**: signals removed from a bus form **one new bus together**
  (not one pin each, not singles). The new IO takes the **next
  available slot on the same edge** as the source pin, after the
  source's remaining knobs: each of its knobs keeps a full row
  (PIN_ROW_H) of clearance from every knob already on that edge, so
  it never lands on top of another IO. (Round 11 placed it exactly
  one row after the source's last knob, which is usually the NEXT
  pin's first knob — the two knobs coincided, and the coincident
  knob read as a stray companion with nothing in it.) If the edge
  has no room, the IO appends after the last knob on the edge and
  the block grows to fit it. The new IO carries knobs only for the
  removed members' directions, all on that edge; it never inherits
  a companion knob on another edge from the source bus (round 11).
- **Merge**: dragging one pin onto another merges them into one bus —
  but only after a **2-second dwell**: the dragged pin must be held
  within 16 px of the target for the full 2 s, with a progress ring
  shown around the target knob. Releasing early, or releasing anywhere
  else, just repositions the pin. A cancelled dwell leaves no trace —
  the ring disappears on release (round 9).
- Merge and split are per-block edits; they persist with the diagram.

## 6. Extension

### 6.1 Availability (Grill 3, ruled (a))

Inner extension exists exactly when the port connects to at least one
child instance inside (as driver, load, or either for inout). A port
whose connections are all local logic cannot extend inward, for any
direction. A port driven inside this module cannot extend inward along
that driven connection.

### 6.2 The extend menu (rounds 5–6)

- Extension is triggered by a **single left click on a pin's knob**
  (round 12; a press that actually drags still drags the IO — the
  click that follows a moved drag is suppressed).
- If exactly one module is reachable on exactly one side, it is drawn
  immediately, with no menu.
- Otherwise an in-place menu lists the connected modules per side
  ("Inside" / "Outside"). Clicking a module draws **only that module**.
  A side with more than one module also offers **"Draw all (N)"**, which
  preserves the original fan-out behaviour (Grill 4) explicitly.
- If no module connects on either side, a message says so.
- *History:* v1 used a knob double-click whose inner/outer half was
  decided by the click point against the block rectangle (round 5
  replaced it with a double-click menu); round 6 moved the menu to
  right-click and added the per-module picker; round 12 moved the
  trigger to left click.

### 6.3 What an extension draws (Grill 4 as qualified by round 7)

- The picked module is drawn as a block (nested per §7), with all of
  its IO pins.
- Only the clicked pin's connections to the drawn module enter the
  shown-set (§7.1) — drawing a block never draws all of its wires.
- Extending later through another pin adds that pin's connections too,
  even when both blocks are already drawn.
- "Draw all" adds the clicked pin's connections to **every** module it
  draws.
- A bus member that reaches none of the drawn modules stays unextended.

## 7. Nesting and layout

(Round-1 Issue 2, ruled (a) — revises Grill 7's flat canvas.)

- A block drawn by inner extension is **nested inside** the extending
  block; a block drawn by outer extension **wraps** the extending block
  (the new parent encloses it, and net-follow targets become siblings
  inside the new parent).
- A container's rectangle encloses its drawn descendants and auto-grows
  to fit them; its floor is its own pin content. Children are placed
  with a 118 px inset on the left (room for the parent's left IO names)
  and, when the block has any IO on its right edge, a symmetric 118 px
  reserve on the right (round-7 Thread B).
- A newly drawn block is **arranged before it is finally placed**:
  provisional placement, IO arrangement at the provisional size,
  then re-placement at the arranged size. After placement, drawn
  siblings inside the affected parent are pushed clear of each
  other, and a top-level block that has grown into a canvas
  neighbour shifts that neighbour — with its whole subtree —
  aside, cascading; a new sub-block never overlaps a sibling or a
  neighbour (round 11).
- Dragging a container carries its contents. A nested block's drag is
  clamped inside its parent.
- Deleting a container **promotes its children out one level** (they
  are not deleted with it).
- Block dragging in general follows Grill 9: blocks drag freely with
  their wires following, bounded by the hierarchy relation — a block
  stays within its container (or on the canvas, for top-level blocks).

## 8. Wires

### 8.1 Which wires are drawn (round-7 Thread A, ruled (a))

- A wire is drawn only for a connection pair in the shown-set (§6.3).
- A wire is drawn only if it connects a pin at **both** ends. Segments
  that would terminate inside a container (a child IO whose signal
  stays inside the parent without reaching a parent pin) are never
  drawn — there are no termination dots. (*History:* round 2 segmented
  such wires at the parent pin and dotted the unterminated ones; round
  7 removed the dots and the non-pin-to-pin segments entirely.)
- Sibling↔sibling connections inside one parent, and top-level
  connections, are drawn directly.
- **Bus wires (round 13):** resolved wires that share both
  endpoint pins and both endpoint directions — the member
  signals of one bus-to-bus connection — merge into ONE bus
  wire: it draws (thicker), selects, styles and routes as a
  single object, and its label names the bus and the member
  count (e.g. `biu_pad_ ×49`). Connections from one bus to
  *different* IOs stay separate wires (one per endpoint
  pin/direction pair). Single-signal wires keep their
  signal-pair ids, so their stored routes, styles and names are
  unaffected; a bus wire's id is derived from its endpoint pins
  and directions, and its route/style/name are stored under
  that id.

### 8.2 Boundary segmentation (round 2, ruled (a))

A shown connection that crosses container boundaries is drawn as
segments that climb from each end toward the lowest common container:
each crossed container must carry the signal on a pin, and the wire
stops at that pin; the outward leg is the container's own segment. If a
crossed container does not carry the signal on a pin, nothing is drawn
for that leg (per §8.1). If the carrying pin is hidden, the leg is not
drawn.

### 8.3 Routing and crossing hops (rounds 2–3)

- Wires are **orthogonal polylines** (segments at ±90°). The wire's
  endpoints **are the knobs themselves** — there is no stub: the
  first and last segments leave along the edge normal and turn at
  the routing channel, so moving an IO never spawns a spurious
  segment from a stub-end direction knob (round 11; the 16 px stub
  of rounds 2–10 is removed).
- At every proper vertical×horizontal crossing, the **vertical** wire
  hops over the horizontal one with a semicircular arc (radius 5 px).
  Endpoints touching do not count as crossings. The same path builder
  serves the canvas and the SVG export; drawio edges use
  `jumpStyle=arc`.
- Wire name labels are **not drawn by default**; a label shows only for
  a user-set custom name, or while the wire is selected.

### 8.4 Manual routing (round 5, ruled (b); rounds 8–9, 12, 14–15)

- Double-clicking a wire segment adds **two turn points**,
  coincident at the click point (the click's projection on the
  segment) (rounds 27–28, directives) — one point bounded
  nothing, and the pair is placed by hand: drag one knob of
  the stack out (stack cycling, round 25) to stretch the
  knob-bounded piece to the wanted size and place, then slide
  it (see the segment-slide rule below). (Round 27 briefly
  placed the pair at the segment's thirds; round 28 made them
  coincide at the click.)
  Double-clicking an unrouted wire materializes its auto-route corners
  as the starting points, so the shape does not change.
- Dragging a turn point moves it; Delete removes a selected turn
  point; double-clicking a turn point also removes it. The wire's
  right-click menu offers **Reset route**.
- Dragging a segment slides it **only when both ends of the grabbed
  rendered segment are stored turn points** (round 15, ruled (a)):
  the two bounding points translate together. A segment that
  touches a pin, or that is bounded by a corner the route builder
  inserted to join two stored points (a turn with no knob on it),
  does not move at all — the drag merely selects the wire. Before
  round 15, such a drag slid the nearest knob along the pin's axis
  and left the visible turn knob-less, which read as the segment
  refusing to move while its knobs wandered. This supersedes the
  round-12 rule for first/last segments (free waypoint sliding
  along the pin's departure axis with the routing channel in tow);
  the round-12 guarantee that a segment drag never changes the
  wire's segment count stands. Since round 19 the slide is a
  joint motion of its two end knobs under the AND allow-check
  below: it propagates outward through the route instead of
  deforming the next segment, and if the check drops its only
  component the segment does not move at all.
- Turn points are stored per wire id, in canvas coordinates, with the
  session. The first and last legs always re-attach to the pins
  orthogonally, so blocks can still move and resize under a routed
  wire. Stale routes (wire id no longer exists) are dropped.
- A segment drag commits nothing until the pointer has moved **5 screen
  px** from the press point, so a jitter click-drag cannot silently
  freeze an auto-route into a manual one (round 8); after the
  threshold, the full delta from the drag start applies.
- When a move displaces **both** ends of a routed wire by the
  same delta (a block drag whose subtree contains both ends), the
  stored turn points translate rigidly with them (round 9).
- When a move displaces **one** end — a block drag, an IO (pin)
  drag, or a resize that moves a pin — the route adapts by the
  **knob slide** (round 17, ruled (a); replaces the round-14
  follow): the knob nearest the moved end takes the pin's new
  coordinate on its incoming leg's cross axis and keeps its
  channel coordinate; every other knob stays where it was. No
  knob is ever created or merged by a move, the knob count is
  invariant, and every leg stays axis-aligned, so the drawn path
  turns only at knobs — no junction corner, no stub. (The
  round-14 follow translated a whole channel run and left one
  knob-less junction corner where the run rejoined.) If both
  ends are displaced by *different* deltas and the slide leaves
  a previously aligned route misaligned — the route has too few
  turns for the new geometry — the wire returns to auto-routing
  rather than stranding.
- Internal wires follow the block (round 21, ruling a): a routed
  wire whose two endpoint blocks both lie inside a dragged
  block's subtree translates by the drag's exact delta — it is
  never recomputed from its IO anchors, so it moves with the
  block by construction even where a pin anchor's motion would
  differ from the block's. Wires crossing the subtree boundary
  keep the knob slide above. Block motion caused by an extension
  itself (overlap resolution, neighbour shifts, re-placement)
  adapts routes the same way: every routed wire's endpoints are
  snapshotted before the extension and adapted to the blocks'
  final positions.
- Deleting a turn point removes exactly the clicked knob,
  and only when the knob is **redundant** (round 26, ruled
  (a)): it coincides with a neighbour (a zero-length segment),
  or its two segments run on the same axis line — the pin legs
  count as the end knobs' other segment. Removing a redundant
  knob never changes the drawn path. A genuine corner knob
  refuses the delete, so a knob delete can never wipe the
  route (round 17's parity cascade — one deletion returning
  the whole wire to auto-routing — is superseded for
  deletions; parity still governs the stranded-route check on
  block moves). Clearing a route is Reset route's job; a
  corner becomes deletable by dragging it onto its neighbour
  or onto the straight line first.
- Dragging a **turn knob** moves the wire's segments, not just
  the knob (round 18, ruled (a)): the dragged knob takes the
  full pointer delta, and the motion propagates outward knob
  by knob — each neighbour takes only the component of the
  incoming motion perpendicular to the segment joining them
  (that segment slides), while the along-axis component
  extends or shrinks the segment. Every segment between stored
  knobs stays axis-aligned, so no joiner corner is ever
  created mid-route; a segment that is diagonal in the stored
  points (a legacy route) or zero-length transfers nothing.
  The segment drag's 5-screen-px commit threshold applies, so
  a plain click on a knob only selects it. An end knob moves
  freely in both axes; its pin leg keeps the single derived
  re-attachment corner, which follows the knob.
- **The AND allow-check** governs knob and segment drags
  (round 19, ruled (a)): the motion is decomposed into x and y
  components, and a component applies only if *every* segment
  in the chain allows it — a segment allows the component along
  its axis (the knob extends or shrinks it) or perpendicular to
  its axis when the segment can move along, its far knob
  accepting the component under the same check, out to the pin
  legs. A pin leg's far end is the IO node, which cannot move,
  so the leg votes as a segment with a fixed far end (round 20):
  it allows only the components its existing parts can absorb
  by extending or shrinking — a **straight** leg declines the
  perpendicular component (taking it would bend the leg, a turn
  without a knob), a true **L** leg allows both components
  (each extends or shrinks one part while the other part rides
  the derived corner). The vote applies to the end knobs'
  propagated displacements too, not just the dragged knob's.
  A component that would deform a **diagonal** stored segment
  (its two endpoints would move differently in that component)
  is dropped from the whole drag, so the knob slides along the
  allowed direction only. A **zero-length** segment — two
  coincident knobs, or a knob sitting on its pin — has no
  direction and does not restrict direction (round 25): it
  never votes, so a knob stacked on another is judged only by
  its real segments and can leave the stack in any direction
  they allow; the segment it leaves behind may be left
  diagonal-stored until the route is edited. No segment is ever deformed by a
  drag, and no turn is created or moved; on a route that
  already carries a diagonal segment, a knob next to it may
  move only single-axis, or not at all, until the route is
  cleaned up (delete a turn point, or reset the route). On
  axis-aligned routes the check never bites and behaviour is
  exactly round 18's.
- **Pick priority:** a control knob that overlaps an IO node
  is picked before the IO node (round 18) — every routed
  wire's knobs carry hit targets in the canvas's top layer,
  and grabbing one selects its wire and starts the knob drag.
- **Stacked knobs and the magnetic snap** (round 25, ruled
  (a)): a press physically lands on the topmost knob of a
  coincident stack, so successive presses on the same stack
  *cycle* which knob is grabbed — every knob of the stack is
  reachable with the plain mouse (cycle to one, slide it
  along its own segment's axis; cycle to the other, slide it
  along its axis). While a knob is dragged, coming within
  10 screen px of another stored knob of the same wire snaps
  the drag delta exactly onto it, so a stack can be formed
  precisely by hand; the AND check still decides (a snap the
  wire cannot take does not happen), and a knob the drag
  starts coincident with is not a snap target, so leaving a
  stack stays free.
- A wire's **label** sits at the arc-length midpoint of its
  drawn path (round 14), on canvas and in the SVG export, so
  the text follows when segments or turn points are dragged.
  (Before round 14 it sat at the midpoint of the two endpoint
  knobs and stayed behind — often not on the wire at all.)

## 9. Block operations

### 9.1 Move, resize, rename (Grills 9–11; round-1 Issue 3; round 10)

- A block drags by its body; its name label carries its own offset
  (Grill 11): dragging the label repositions it around the block, and
  moving the block carries the label's offset along.
- Block title = instance leaf name; subtitle = definition (module)
  name (Grill 10). Titles and pin labels are user-editable; renames are
  sticky (§13).
- **Resize**: drag any edge or corner of the selected block. Clicking
  empty canvas clears the selection and hides the resize handles
  (round 2).
- **Resize anchoring (round 10)**: pin positions are absolute offsets
  (§2), so resizing never changes a pin's position relative to the
  edge opposite the one being dragged. When the west or north edge
  moves, the parallel-edge pins' offsets shift by the same delta so
  their absolute positions are invariant.
- **Resize floors**: a block cannot shrink below its pin content, its
  children's extent (containers), or — for the edge being dragged —
  the nearest parallel-edge pin's position plus a **14 px margin**.

### 9.2 Delete (Grill 8, ruled (b))

A selected block can be removed (toolbar button or Delete key). Blocks
it drew stay; its wires vanish. Deleting a container promotes its
children (§7).

### 9.3 IO arrangement (round 3, ruled (b))

When a block is drawn, its IOs are arranged to minimize crossings: a
barycenter seed (edge by the direction of the pin's wire targets, order
by target position) followed by a local-search polish (neighbour swaps
and edge moves kept only when the true cost on the actual orthogonal
routes drops; cost = wire crossings + wires passing through blocks,
weighted ×5; at most 8 passes / 1200 evaluations). Only the new block's
IOs move; a bus's direction knobs stay adjacent as one unit; fan-out
blocks are arranged sequentially. The same routine backs a per-block
**Arrange IOs** toolbar button. Manually routed wires keep their shape
(apart from endpoint re-attachment).

### 9.4 Hide and show (round-1 Issue 5, ruled (b); round 10)

- Any IO can be hidden (pin editor's Hide button, or Delete with the
  pin selected); any wire can be hidden (select it, Delete). Hidden
  IOs take their wires with them.
- Selecting a block shows its **IO panel**: every drawn IO with a Hide
  button, then the block's hidden IOs with Unhide, then its hidden
  wires with Unhide. The panel body is click-through (its buttons and
  scroll strip stay live) so it never blocks the canvas or the block's
  own knobs.
- Selecting a block also shows its **sub-block panel** (round 23,
  Thread B, ruled (a)): the block's direct sub-blocks, each with
  Hide, and its hidden sub-blocks with Unhide — mirroring the IO
  panel. Round 24 (ruled (a)): the panel lists **all** of the
  module's sub-blocks — the hierarchy's child instances, drawn or
  not, merged with the drawn children in hierarchy order — and
  appears whenever the module has any sub-blocks at all. An
  undrawn sub-block's row carries **Draw**, which places the
  block inside the parent by the extension placement machinery
  (free-space placement, overlap resolution, neighbour shifts,
  route adaptation) but adds **no wires**: the shown-set is
  untouched, and the block is wired up afterwards by extending
  its IOs as usual. Hiding a sub-block hides its whole subtree and every
  wire touching it; the parent keeps its size (rectangles are
  computed from the full block set, hidden children included, so
  hiding never rearranges the layout) and unhiding restores
  exactly what was there. Exports skip hidden blocks. The hidden
  set (`hiddenBlocks`, module ids) persists with the diagram in
  the session.
- Hidden state persists with the diagram in the session.
- Re-extending through an IO **un-hides** any hidden wire the
  extension (re)draws (round 15): hiding a wire and then extending
  its IO again brings the wire back, instead of the extension
  reporting the connection as already drawn while the wire stayed
  invisible. The panel's Unhide remains the other restore path.
- Wire names are editable in place (double-click the wire's label, or
  the wire menu's Rename) and sticky.

## 10. Styles (round 4, ruled (c))

- Right-clicking a block or a wire opens an in-place style menu:
  a block's menu also carries **Delete block** (the toolbar button
  and the Delete key remain the other two paths; the block's wires
  go with it and its children promote one level, §9). The menu's
  style controls: line
  pattern (solid / dashed / dotted) and a preset colour row (7 colours
  plus Auto/default).
- For wires the menu has a scope toggle: **this segment** or **whole
  net** (every segment connected to the clicked one). Default scope is
  whole net.
- There are **no automatic dash rules**: net wires render solid by
  default, and the hierarchy highlight is a solid amber border.
  Selection is blue and takes precedence over user styles; an explicit
  user colour takes precedence over the amber highlight.
- Styles persist per object with the diagram in the session, and the
  exports honour them (§12).

## 11. Revert

(Round 6, user add-on.)

- A **Revert** toolbar button (and Ctrl/Cmd+Z) undoes the last
  committed diagram action — including expansions, moves, drags (one
  entry per gesture), edits, and merges.
- The undo stack is capped at 50 entries and is **in-memory only**: it
  survives switching away from and back to the Diagram tab (round 7),
  but not a page reload or a session restore; reseeding or restoring a
  session clears it.

## 12. Export (Grill 13, ruled (a))

One Export menu offers both formats, always for the **whole diagram**
(not just the viewport):

- **drawio XML**: editable shapes and connectors, with names and
  positions as arranged, manual-route waypoints as `mxPoint`s,
  `jumpStyle=arc` on edges, and user styles as stroke/dash properties.
- **SVG**: a static snapshot, using the same path builder as the canvas
  (crossing hops included) and honouring user styles and custom names.

## 13. Persistence and migration

(Grill 12, ruled (b) + user amendment.)

- Diagram state — blocks, positions, sizes, bus edits, names, hidden
  items, shown-set, routes, styles — is saved **with the session** (the
  app's session save/restore), **not in or with the KDB**.
- Renames are sticky: a user-renamed block or IO name is never
  overwritten by auto labels.
- The view (pan/zoom) is kept while the app runs and survives tab
  switches; it is not part of the saved session.
- The connection data wires are computed from is cached per KDB
  and **shared by all diagram tabs** (round 17), so a tab's wires
  render immediately when it is switched to; the cache is dropped
  when the KDB changes. (Before round 17 each tab instance warmed
  its own cache on mount, and on a large KDB the switched-to tab
  sat blank for seconds.)
- With multiple diagram tabs (round 16), the session carries a
  **diagrams list** — one entry per tab: tab id, tab label, and
  the tab's diagram state. A session saved before round 16
  carries a single `diagram`; on restore it migrates to a
  one-tab list.
- **Migrations** (`normalizeDiagramState`, applied to states
  arriving from outside — session restore, reseed — and never to
  the diagram's own edits (round 17): the coincident-knob healing
  below used to re-run after every drag step and pushed the
  neighbouring knob a full row ahead of the one being dragged):
  - pre-round-1 pins (single edge/pos) are converted to per-direction
    spots, and the round-1+ fields default;
  - a state with no `shownConns` (pre-round-7) derives its wire set,
    and the first extension snapshots the derived pairs into an
    explicit shown-set;
  - a state with `spotVersion` absent/1 (pre-round-10) has its
    fractional pin offsets converted to absolute pixels. The
    conversion is exact: a block's rectangle sizes depend only on its
    per-edge pin counts, never on pin positions, so the pre-migration
    rectangles give the true segment lengths;
  - coincident knobs heal (round 13): states saved while the
    round-11 split placement was live can carry two knobs at
    (nearly) the same spot on one edge — the split-off IO sat
    exactly on the next pin's knob, one buried under the other.
    Each edge is walked in position order and any spot within
    half a row of its predecessor moves a full row past it.

## 14. Regression coverage

The regression suite is `check_diagram.py` (browser end-to-end against
a real server and the cva6 KDB; 110 cases, all passing) plus
`check_hierarchy.py` (2 cases) for the hierarchy repair. Every
user-found issue in rounds 1–22 is pinned by at least one case.
The round-13 bus-wire grouping is additionally verified on the
C910 KDB (49 member wires collapse to one bus wire), and the
suite carries a C910 tab-switch case (round 17).

Known coverage gaps (as of round 14):

1. **Bus split**: a single-member removal and the new IO's
   placement (next available slot, clear of every other knob) are
   asserted (rounds 11–12); that several removed signals form ONE
   new bus together is still not asserted.
2. **Spot migration**: no case loads a pre-round-10 saved session and
   verifies pin positions survive the fraction→absolute conversion.
3. **Reload restore**: session save/restore is covered through the
   app's in-page path; a full browser reload restoring the diagram is
   not asserted.
4. **Revert** is covered for expansion and block move only, not for
   delete, hide, merge, style, or route edits.
5. **Exports** are checked for generation and headline content, not
   for waypoint/style fidelity inside the file.
6. **Scale**: all cases run on cva6; there is no large-design case.

## Appendix A — Ruling history

Original grills (2026-12-01, all ruled before the build):

| # | Topic | Ruling |
|---|-------|--------|
| 1 | Bus formation | (user) seeds from same-prefix signals on adjacent source lines; joins on same-module inner/outer connection |
| 2 | Bus directions | mixed directions allowed; one knob per direction class; buses and singles draggable |
| 3 | Inner extension | (a) only when the port connects to a child instance inside; never for local-logic-only connections |
| 4 | Extension fan-out | (a) draw all connected modules at once — *qualified by round 6 (picker) and round 7 (shown-set)* |
| 5 | Bus editing | (a) removed signals form one new bus; merging allowed by drag-overlap — *merge mechanism replaced by the 2 s dwell, round 1* |
| 6 | Diagram lifetime | (b) sticky; seeded once; selection only highlights; explicit reseed |
| 7 | Canvas | (a) flat — *superseded by round-1 Issue 2 (true nesting)* |
| 8 | Block delete | (b) per-block delete; drawn blocks stay; wires vanish |
| 9 | Block dragging | (a) draggable, wires follow, bounded by the hierarchy relation |
| 10 | Block names | (c) title = instance leaf name, subtitle = definition name |
| 11 | Name dragging | (b) the name is a movable label; the body drag carries its offset |
| 12 | Persistence | (b) + amendment: saved with the session, not the KDB; renames sticky |
| 13 | Export | (a) both drawio XML and SVG from one menu; whole diagram |

Rounds (user-reported issues, grilled where marked):

| Round | Items and rulings |
|-------|--------------------|
| 1 | IO drag (grill: (c) 2 s dwell merge; knobs become drag handles); nesting (grill: (a) true nesting); resize (grill: (a) free resize); mixed-bus knobs (grill: (a) per-direction spots, rigid-set drag; amendment 2: no direction-to-side rule, half/half default spread); hide IOs/wires + wire rename (grill: (b) restorable via the selected block's hidden list) |
| 2 | Directives: click-empty-canvas deselects; wire labels off by default; orthogonal wires; shift-range member selection. Grill: (a) wires segment at the parent pin — *dots removed by round 7* |
| 3 | Directive: crossing hops on vertical wires. Grill: (b) IO arrangement = barycenter + local-search polish |
| 4 | Grill: (c) right-click style menu — pattern + colour + net scope; automatic dash rules removed |
| 5 | Static-mode FST fix (root-caused defect, no grill). Extend menu on knob double-click (assistant's suggestion, accepted). Grill: (b) manual routing = explicit turn points |
| 6 | Extend picker (grill: (a) per-module menu; Draw all keeps fan-out); directive: menu moves to single right-click; user add-on: Revert button |
| 7 | Grill Thread A: (a) wires are an explicit shown-set; dot-terminated wires never drawn. Grill Thread B: (a) symmetric 118 px right reserve. Issue: view + revert history survive tab switches |
| 8 | Route-freeze fix (user-approved): 5 px commit threshold on segment drags |
| 9 | Routed wires move with their parent block (both-ends rule); dwell ring clears on cancel |
| 10 | Resize anchoring via absolute pin offsets + 14 px pin margin; IO panel for any selected block |
| 11 | c910 set, all ruled as recommended: (a) pin-as-one-item spread (a bus's knobs stay together, named); (a) split-off IO to the next slot on the same edge, no inherited companion; (a) 5 screen-px pin-drag dead zone; (a) wire stub removed — the knob is the endpoint; (b) bus drags translate rigidly in the plane with perimeter re-projection (the posed arc-shear mechanism: one perimeter-arc delta moves a left-edge knob up around the top corner and a right-edge knob down around the bottom); (a) arrange-before-place + sibling push-down + top-level neighbour shift |
| 12 | Directives: wire segment drags never create segments (first/last legs constrained to the pin's departure axis, channel slides as one run); pin editor gains Select all / Deselect all; extend menu moves from right click to LEFT click on the knob; split-off IO takes the next AVAILABLE slot on the same edge with a full row of clearance (block grows if the edge is full) — the round-11 next-slot rule landed it exactly on the next pin's knob |
| 13 | Directives: a bus-to-bus connection draws as ONE bus wire (member wires merge per endpoint pin/direction pair; different IOs stay separate); coincident knobs in saved diagrams heal on load |
| 14 | Wire label moves to the drawn path's arc-length midpoint (canvas + SVG export); block drags: a routed wire with only one end in the dragged subtree follows at that end (channel run + sweep absorption), ruled (a) over whole-route-follows and drop-route |
| 15 | Segment drags gated to knob-bounded segments, ruled (a) over promote-on-grab and every-turn-a-knob (pin-adjacent and joiner-corner segments no longer move; the round-12 first/last-leg channel slide is superseded); bus label centred on its knob span (label edge only); re-extending through an IO un-hides the wires it redraws (a hidden wire could not be drawn again); block right-click menu gains Delete block |
| 16 | Multiple diagram tabs, ruled (b) over one-tab-per-seed: every "Add Diagram Tab" click opens a new tab seeded from the current selection, duplicates allowed; per-tab state, view, and Revert history; tab title = seed leaf name; sessions save a diagrams list (pre-round-16 single-diagram sessions migrate) |
| 17 | Knob-slide route adaptation (user's mechanism, cascade question ruled (a)): moves create and merge no knobs — the knob nearest a moved end slides along its channel; knobs never merge, count invariant; a stranded route (move) or a parity-breaking knob deletion returns the wire to auto-routing; the round-14 follow is superseded. Plus: connection cache shared across tabs keyed by KDB (wires no longer blank on tab switch); normalize/healing gated to outside states (a knob drag no longer pushes neighbouring knobs) |
| 18 | Knob drags move the wire's segments, ruled (a) over channel-constrained end knobs and free end knobs: the dragged knob takes the full delta and the motion propagates outward, each neighbour taking only the perpendicular component for its joining segment (slides) while the along-axis component extends/shrinks it; end knobs move freely, their pin legs keeping the one derived re-attachment corner. Plus: pick priority — a control knob overlapping an IO node is picked before the IO node (hit targets for every routed wire's knobs in the top layer) |
| 19 | The AND allow-check, ruled (a) over propagation-stop and block-the-drag: a knob or segment drag's motion is decomposed per axis and a component applies only if every segment in the chain allows it (along-axis = extend/shrink; perpendicular = the segment can move along, checked recursively to the pin legs, which allow everything). A component that would deform a diagonal stored segment is dropped from the whole drag; a zero-length segment allows only a pure single-axis exit. Segment drags pass the same check and now propagate instead of leaving the next segment diagonal — the source of the diagonal segments the check guards against |
| 20 | The pin legs vote in the AND check (directive): round 19's exemption is revoked — the IO node cannot move, so a pin leg allows only the components its existing parts absorb by extending/shrinking. A straight leg declines the perpendicular component (previously an end knob dragged perpendicular to a straight leg bent it, creating its derived corner — a turn without a knob); an L leg allows both; a zero-length leg allows a single-axis exit only. The r18 end-knob case and the phase-1 route-drag-point case now assert the declined components |
| 27 | Double-click adds two knobs (directive): so the piece between them is knob-bounded and slidable in place; the one-knob add bounded nothing. The pg7/pg8/pg9 cases built on 3-knob routes delete one added knob (collinear, round 26) after the double-click to restore their geometry |
| 28 | The two knobs coincide at the click point (directive, refines 27's thirds): the pair is a stack at the click's projection; the user stretches it by dragging one knob out (stack cycling) and then slides the piece. Case r27-dblclick-two-knobs asserts the coincidence, the stretch, and the slide |
| 26 | Knob deletion minimized, ruled (a) over delete-and-join-diagonally and delete-a-pair: a delete removes exactly the clicked knob and only when it is redundant (coincident with a neighbour, or its two segments on the same axis line, pin legs counting for end knobs); a genuine corner refuses. The round-17 parity cascade (one deletion wiping the whole route) is removed for deletions |
| 25 | Zero-length segments never vote + stack cycling, ruled (a), plus a magnetic snap: two coincident knobs (or a knob on its pin) form a zero-length segment, which has no direction and so does not restrict direction — rounds 19/20's minor-component drop for diagonal exits from a stack and the zero-length leg's single-axis exit are removed; a stacked knob is judged only by its real segments (it may leave a diagonal-stored segment behind). Because a press lands on the topmost knob of a stack, successive presses cycle the grabbed knob, so both axes of an L corner become reachable once an added knob is stacked on the corner knob. The snap: within 10 screen px of another knob of the same wire, a knob drag's delta snaps exactly onto it (the AND check still decides; a knob the drag starts on is not a target) |
| 21 | Internal wires follow the block (ruled a): a routed wire whose two endpoint blocks lie inside a dragged block's subtree translates by the drag's exact delta, never recomputed from its IO anchors; wires crossing the subtree boundary keep the knob slide. Block motion caused by an extension itself (overlap resolution, neighbour shifts, re-placement) adapts routes from an endpoint snapshot taken before the extension |
| 22 | Companion knobs never vanish: when a pin drag's segment-end clamp would pile a companion onto the grabbed knob's spot, the companion keeps its drag-start arc offset from the grabbed knob (nudged by full rows until clear) instead of stacking; the grabbed knob's own projection is unchanged. Plus: the diagram canvas is not text-selectable, so drags no longer select titles/labels |
| 23 | Thread A (a): a bus's companion spacing is fixed at all times — pin drags translate the knobs as a rigid chain on the perimeter arc (the grabbed knob follows the pointer; companions keep their arc distances across edges and clamps), resizes re-seat companions at their previous gaps with the seam absorbing the change, and the signal selection panel edits each gap. Thread B (a): the selected block gains a sub-block panel listing its direct sub-blocks with hide/show; a hidden sub-block's subtree and wires disappear, the parent keeps its size, and exports skip hidden blocks |
| 24 | The sub-block panel lists all of the selected module's sub-blocks regardless of whether they are drawn (hierarchy child instances merged with the drawn children, hierarchy order); undrawn rows carry Draw — (a) the block only, no wires (the shown-set is untouched) |

## Appendix B — Key parameters

| Parameter | Value | Where |
|-----------|-------|-------|
| Default block width | 236 px | `diagramModel.ts` |
| Header height | 42 px | `diagramModel.ts` |
| Pin row height | 19 px | `diagramModel.ts` |
| Child inset (left / right reserve) | 118 px | `diagramModel.ts` |
| Container padding | 16 px | `diagramModel.ts` |
| Merge dwell | 2 s within 16 px | `BlockDiagramWindow.tsx` |
| Crossing hop radius | 5 px | `diagramModel.ts` |
| Wire stub length | none — the knob is the endpoint (round 11) | `diagramModel.ts` |
| Route-drag commit threshold | 5 screen px | `BlockDiagramWindow.tsx` |
| Pin-drag commit threshold | 5 screen px | `BlockDiagramWindow.tsx` |
| Resize pin margin | 14 px | `diagramModel.ts` (`PIN_EDGE_MARGIN`) |
| Arrangement cost | crossings + 5 × through-block; ≤8 passes, ≤1200 evals | `diagramModel.ts` |
| Undo stack cap | 50 | `BlockDiagramWindow.tsx` |
| Style colours | 7 presets + Auto | `diagramTypes.ts` |
