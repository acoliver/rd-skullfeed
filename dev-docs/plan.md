# Delivery plan

[Architecture](architecture.md) · [Interaction contract](design.md#interaction-contract) · [RD PR backlog](rd-prs.md)

This is a proposed implementation backlog. The HTML prototype demonstrates intent. Native builds and device benchmarks remain outstanding.

## Agent-runnable verification

An agent on the Linux development box runs every harness below and judges only captured frames and traces. The human tests on physical hardware only after agent gates pass. Follow the rd-chess pattern: one `cargo xtask` entry point (check, build, test, offscreen, window, emulator, ci), stdlib Python harnesses that write evidence to a fresh `--output` directory, an explicit Vulkan ICD requirement so GPU checks are never skipped, and Xvfb allocated with `-displayfd` so window input and `.xwd` captures stay on a private display and target the reader window. The emulator gate boots the host-native x86_64 system image (arm64 AVDs are FATAL on this x86_64 QEMU host); the physical-device arm64 check remains the human's final pass. A logged command alone never proves a visible move; a passing capture, frame diff and state readback do.

The Linux stack substitutes lavapipe for macOS Metal in offscreen runs. The Android path installs a headless x86_64 system image with an emulator, driven through `adb` for install, `adb shell input` gestures, `screencap` frames and logcat. IME composition, TalkBack, thermal behavior, real clipboard across applications, sleep and resume, and 16 KB page-size behavior stay with the human on a device; everything before that is agent work.

## 0 · Prove engine capabilities first

1. Record the Chess pin, current RD main SHA, toolchain, phone model, physical memory and Android build. Inspect the pin before selecting features. Create a minimal desktop window and Android launcher sharing one retained driver.
2. Draw one real card and a reader with headings, linked text, a wide table and a formula. Feed actual sample strings, including the em dash. Verify hit targets, selection, copy, keyboard, IME, TalkBack, resizing, sleep and surface recreation.
3. Run [the RD probes](rd-prs.md). Record each as supported, upstream pending with reference, or reproducible gap. First verify the two source-confirmed cases on current RD main. Capture a screen, trace and smallest failing input. Submit each confirmed shared fix as a regular GitHub PR against acoliver/real-disunity main and link it here.
4. Advance independent work on import, state, sync and model evaluation while a capability is pending. Never count a disabled control as passing. Native release requires passing reader fidelity and accessibility checks.
5. Wire the agent gates before feature work. `xtask ci` runs Rust tests, offscreen render acceptance under lavapipe and the Xvfb window harness with real injected pointer and keyboard input, comparing captures of the drawn card and reader against references. An `xtask emulator` step builds an x86_64 debug APK for the emulator and a separate arm64 APK for hardware, boots the headless image, installs it and drives tap, swipe and rotation through adb, capturing screencap frames and verifying deck, reader and persisted state after Home and resume. Each stage's exit tests split into agent gates run here and the final human pass on a physical device; a stage is not done until its agent gates pass on committed revisions.

## 1 · Ship the offline vertical slice

Implement stable work and occurrence IDs, Markdown import, SQLite migrations and event replay first. Then connect deck, reader, Library and History. Use [the sample edition](sample-edition.md), a second synthetic edition with aliases and an altered copy with a new revision. No provider calls.

- Import twice, retain six occurrences, export exact bytes, reject malformed boundaries without changing the previous revision.
- Tap and return without deciding. Save without reading. Skip without losing a bookmark. Right opens the intended section offline. Undo after an intervening event must preserve unrelated state.
- Resume after process death, rotate midway through a paragraph and verify a More jump cannot count earlier paragraphs as read. Confirm reading a summary never marks the source book read.
- Test 320×640 through 430×930, landscape, desktop, 200% type, focus-only use, reduced motion and 2,000 entries. Record P50/P95 for warm cached-card display, input response and frame time. Initial goals are under 1 second warm, under 100 ms response and 60 Hz dragging on target hardware.

## 2 · Make real imports routine

Support Android Open/Share, desktop file import and optional inbox observation. Keep catalog-only entries searchable and clearly distinct from downloaded content. Handle reordered sections, translated aliases, heading changes, missing bodies and spoiler boundaries. Reject active markup. Update anchors on revised content and preserve earlier raw files. Test empty, offline, partial and corrupt inputs. An external producer remains independent.

## 3 · Add optional capabilities independently

These tracks share the stage 1 store and command contracts. No track requires completion of another.

| Track | First working slice | Exit test |
|---|---|---|
| A · Sync | Pair phone and desktop with one home service, reconcile preexisting local history and restore a backup | Save offline on phone and skip the same appearance on desktop. Replay in both orders with lost acknowledgments, undo and duplicate batches. Compare state and paragraph anchors. Revoke device access. |
| B · Retrieval | Local evidence first, then opt-in Exa MCP discovery and authenticated provider support. Add specialist metadata sources independently. | Replay test responses for no key, success, throttling, no tools, empty response and unavailable network. No silent billable substitution, invented URL or UI stall. |
| C · Inference | Replay identical evidence through a fake provider, one small local model and one configurable host. No live retrieval dependency. | Unplug host, cancel generation, switch entry, force memory pressure and revise the underlying text. No lost work, duplicate output or stale insertion. Run the quality trial below. |

## 4 · Produce new material on the phone or host

Combine B and C after their independent checks. Build one entry with verifiable citations and a worked example, then a full five-book and one-paper edition. Use one producer per feed. Maintain persistent candidate reservations and job checkpoints. Test interrupted downloads, throttling halfway through a draft, duplicate candidates and a power interruption before publication. Publish exactly once. Compare at least ten shadow editions with the editorial profile before enabling automatic production. Keep the current source untouched.

## Model trial and release decision

Run the extract-only comparison from the workspace root:

```sh
cargo run --offline --locked -p skullfeed --example extract_baseline > extract-baseline.json
cargo test --offline --locked -p skullfeed --test extract_baseline
```

The [synthetic tasks](../skullfeed/fixtures/extract-baseline/tasks.json) use local retrieval terms chosen for each task. The runner records the ordered evidence, attribution, input digests and cited byte ranges. The test pins the combined input digest so a retrieval change requires review before comparing runs. Keep expected outcomes, arithmetic references and spoiler markers out of model prompts. The baseline quotes text for 25 tasks and abstains on five empty evidence sets. Those counts measure execution, not answer quality. The arithmetic passages already include the totals.

Use five permissioned or synthetic editions, six tasks per edition. Hold evidence, output limits and prompts constant. Include Spanish-language material, two conflicting sources, a missing answer, a spoiler trap, an intuitive explanation and a worked numerical example per edition. Separate source discovery quality from generation quality by freezing the evidence for generation. Do not treat the reference prose as ground truth.

1. Compare the small candidates listed in [the architecture](architecture.md#model-selection-and-scheduling) on the actual phone. Compare a larger candidate and the remote baseline on identical tasks. Include a deterministic extract-only baseline. Avoid loading multiple models simultaneously.
2. Record exact weight digest, runtime, quantization, context, peak memory with RD active, first useful output, sustained tokens per second, elapsed time, battery, thermal status and frame times over ten consecutive requests. Record actual retrieval cost per accepted entry separately.
3. Blind-review factual support, clarity and usefulness. Proposed minimum for general follow-ups is 27 useful answers out of 30, zero fabricated references, zero unmarked spoilers and zero incorrect worked calculations. A failure excludes the model from that task pending review. Require independent arithmetic checks and explicit abstention when evidence runs out.
4. Prefer the smallest passing model that leaves the reader responsive. Publish results by task. If no phone model passes, keep deterministic summaries and opt-in remote assistance available. Pruning a large MoE or training a student belongs in a later experiment with a separate held-out set and license review.

For each stage deliver the tested revision, runnable build, reproduction commands, device matrix, measurements, known failures and upstream references. A browser screenshot is design evidence only.
