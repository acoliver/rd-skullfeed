# Real Disunity PR backlog

The first two changes address gaps confirmed by source inspection. Reproduce each on current main before implementation. The other entries are test cases, not assumptions about missing functionality.

## Routing

1. Check current [Real Disunity main](https://github.com/acoliver/real-disunity), the pinned revision and [open PRs](https://github.com/acoliver/real-disunity/pulls). If already fixed, test a pin update. If a PR already covers it, link that work.
2. For each remaining shared gap, branch from current Real Disunity main. Add a minimal engine-level failing test, implement the reusable fix in its owning crate and run focused tests and applicable repo checks. No Skullfeed-specific paths, flags or dependencies in RD.
3. Open a regular GitHub pull request against **acoliver/real-disunity → main**. Include a reproducer, before and after behavior, test commands and platform evidence. Link the PR from the dependent Skullfeed work. Reference the existing issue where one is listed below.
4. When merged, update the Skullfeed engine pin and lockfile together in a separate integration change. Rerun the affected checks on desktop and Android and record the first passing SHA. No app-side substitute while waiting.

| Dependency | Status | RD PR | First passing revision |
|---|---|---|---|
| Editorial glyphs | [RD #471](https://github.com/acoliver/real-disunity/issues/471) · source confirmed | Pending | Pending |
| Android clipboard | [RD #472](https://github.com/acoliver/real-disunity/issues/472) · device test pending | Pending | Pending |
| Android retained semantics | [RD #474](https://github.com/acoliver/real-disunity/issues/474) · API 36 emulator shows deck, exposes activity title only | Pending | Pending |

## RD-1 · Allow ordinary editorial Unicode in shared text layout

**Source-confirmed, release dependency for faithful text.** The [pinned TextRun validator](https://github.com/acoliver/real-disunity/blob/664a4627d591533c63714b8fd3d74b38648e4f67/crates/world-simulation/src/ui/text.rs) and [reviewed main](https://github.com/acoliver/real-disunity/blob/7922614d64e2fc91477ba1a9d3a69b1292a8def7/crates/world-simulation/src/ui/text.rs) restrict characters to printable ASCII, space, LF, CR and U+00A0–U+00FF. That covers precomposed ñ but rejects the sample edition’s em dash, curly apostrophe and common scientific symbols. Installing another font alone cannot pass that check.

**Reproduce in world-simulation UI.** Register a test font with verified glyph coverage. Measure and draw “cañón”, then “reader’s guide — Δx ≤ 2”, then a combining accent. Capture the first UnsupportedShaping error for each run. Run the same case in a lesson label and a linked text span. No app data required.

**PR scope.** Extend the shared text owner to handle supported simple glyphs beyond Latin-1 with explicit missing-glyph behavior. Agree separately on shaping, fallback faces and complex scripts. Keep measurement, draw, hit testing and span slicing on the same layout. Never imply that merely removing validation implements shaping.

**Accept when** covered punctuation renders, wraps and copies exactly, UTF-8 boundaries remain valid across links, measurements match the rendered lines, and unsupported combinations report a deterministic error. Verify both Canvas and draw-list paths with a bounded atlas. Until then preserve original bytes, expose export and mark affected blocks. Do not sanitize the corpus into ASCII.

## RD-2 · Implement Android clipboard through the existing host

**Source-confirmed, release dependency for Copy.** In the [pinned host](https://github.com/acoliver/real-disunity/blob/664a4627d591533c63714b8fd3d74b38648e4f67/crates/scene-viewer/src/retained/clipboard.rs) and [reviewed main](https://github.com/acoliver/real-disunity/blob/7922614d64e2fc91477ba1a9d3a69b1292a8def7/crates/scene-viewer/src/retained/clipboard.rs), native Android initialization selects HostClipboard::Unavailable. Windowless MemoryClipboard is a test facility.

**Reproduce in scene-viewer.** In a foreground NativeActivity, invoke the existing host clipboard through a user-initiated Copy action on “cañón”. Record the typed result and try pasting into another application.

**PR scope.** Supply the native implementation under the existing Clipboard contract. Keep platform handles, permitted foreground access and activity recreation inside RD. Preserve typed unavailability and desktop behavior. No background polling.

**Accept when** explicit copy works across applications on a real Android device, an explicit paste into a text field succeeds where permitted, pause/resume and denied access are safe, and windowless tests stay deterministic. Disable unavailable clipboard commands and retain file export meanwhile.

## Capability probes before opening further PRs

| Probe | What to exercise | Escalate only on a demonstrated failure |
|---|---|---|
| Read-only selection | Use [UiRouter text controls](https://github.com/acoliver/real-disunity/blob/664a4627d591533c63714b8fd3d74b38648e4f67/crates/world-simulation/src/ui/interaction.rs). Drag across two wrapped, linked paragraphs, copy without editing, then resize. A text field’s selection is insufficient proof. | Request shared range hit testing and selection geometry from world-simulation UI. The app maps ranges to original blocks and citations. |
| Nested gestures | Exercise [UiScrollView](https://github.com/acoliver/real-disunity/blob/664a4627d591533c63714b8fd3d74b38648e4f67/crates/world-simulation/src/ui/scroll.rs) on a tall reader with a wide table. Test fast drag, second touch, OS back edge, pointer cancellation, wheel and focus reveal. | Request generic pointer cancellation, drag arbitration or inertia only for the failing case. An interrupted gesture commits zero decisions. |
| Accessibility and IME | Publish the [semantic tree](https://github.com/acoliver/real-disunity/blob/664a4627d591533c63714b8fd3d74b38648e4f67/crates/scene-viewer/src/retained/accessibility.rs). Verify TalkBack focus order, actions, link labels, search composition and focus retention across rotation. | Propose platform mapping under the retained host for missing actions. Skullfeed owns spoken content, labels and reading order. |
| Long lists and idle rendering | Scroll 2,000 mixed-height entries with bounded visible nodes. Trace remeasurements, image copies, GPU wakeups and timer activity while idle and backgrounded. | If the bottleneck survives bounded app composition, attach a generic inventory-list reproduction to the appropriate UI or presentation owner. No alternate GPU path. |

Keep product-specific work in Skullfeed even if another reader might reuse it. Markdown interpretation, evidence citations, formula explanations, model routing, recommendation policy, reading anchors and sync have no place in RD.
