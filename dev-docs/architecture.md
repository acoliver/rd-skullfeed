# Skullfeed architecture

**Proposed native design · 15 December 2026**  
[Product behavior](design.md) · [Build order and tests](plan.md) · [Engine PR backlog](rd-prs.md)

The first usable build reads an imported edition on one device in airplane mode. Search, local generation, a remote model and multi-device sync are independent capabilities. None is required to open the deck. A phone can produce new content without a home server when a model and retrieval provider are available. A remote model can also serve just the hard questions.

## Ownership

One Rust workspace and lockfile. Start with modules for the boundaries below. Keep optional inference runtimes and the headless server out of the default reader build.

| Owner | Inputs and outputs | Must stay outside |
|---|---|---|
| skullfeed-core | Validated editions, stable IDs, reading commands, events and deterministic projections | GPU, clock reads, HTTP, SQL |
| skullfeed-store | SQLite migrations, import transactions, FTS, content revisions, resumable jobs and sync outbox | Presentation and model decisions |
| skullfeed-client | Real Disunity driver, screen composition, interaction policy, semantic labels, font choices and navigation | Generic UI controls, platform input translation and parallel event loops |
| skullfeed-research | Candidate selection, provider adapters, evidence ledger, generation and validation | Direct UI mutation and database writes outside the store |
| skullfeed-home | Optional LAN service using the same core, store and research code for sync and queued work | A second implementation of curation or conflict resolution |
| Real Disunity (RD) | Hosting, surface lifecycle, rendering, text layout, controls, input, accessibility, host clipboard, timers and bounded CPU jobs | Book, paper, provider or reading concepts |

**Boundary test.** If a chess lesson, game inventory and reader would need the same primitive, check the current RD facade, examples and active upstream work first. If missing, open a focused GitHub PR against acoliver/real-disunity with a reproducer, fix and regression test. Keep the dependent feature visibly unavailable until supported. Never land a local renderer, text shaper, clipboard bridge, input router, kinetic scrolling library, WebView reader or fork of an engine crate as a workaround. Product rules such as the meaning of a swipe, a citation target or a bookmark belong here.

## Native client

Start from [rd-chess at 4d7f819](https://github.com/acoliver/rd-chess/tree/4d7f819fc639bd5b102d98b2eaa9415300ece840) and its [engine revision](https://github.com/acoliver/rd-chess/blob/4d7f819fc639bd5b102d98b2eaa9415300ece840/engine-revision). Pin [worldrunner](https://github.com/acoliver/real-disunity/blob/7922614d64e2fc91477ba1a9d3a69b1292a8def7/crates/worldrunner/Cargo.toml) at that SHA and record every change. Disable defaults and start with scene-viewer, ui and world, as Chess does for its viewer. The ui feature enables simulation. Prefer facade types to direct engine crate dependencies. Use the Android launcher pattern with a distinct package and storage root. Follow [Chess packaging](https://github.com/acoliver/rd-chess/blob/4d7f819fc639bd5b102d98b2eaa9415300ece840/android/README.md) for arm64-v8a. Share one driver between Android, macOS and Linux. Keep OS file picking, share intents and model installation at the application boundary.

| Need | First implementation | Verification |
|---|---|---|
| Window and lifecycle | RetainedHost, RetainedDriver, RetainedEvent and RetainedInput via scene::viewer. Follow the [2D world example](https://github.com/acoliver/real-disunity/blob/7922614d64e2fc91477ba1a9d3a69b1292a8def7/docs/rust-games.md). | Resize, suspend, rotate and recreate the surface without dropping an action or reimporting. |
| Interactive UI | One World with Canvas and RectTransform. Use UiLayoutGroup, UiControl, UiRouter, UiTextField, UiScrollView and UiLinkId from [worldrunner::ui](https://github.com/acoliver/real-disunity/blob/7922614d64e2fc91477ba1a9d3a69b1292a8def7/crates/world-simulation/src/ui/mod.rs). Extract world UI and append it to the normal render plan. | Navigation, controls, search preedit, focus, hit tests and accessibility refer to the same object identities. |
| Art and feedback | Use engine graphics and textures for story art. For detached, non-interactive decoration only, follow [UiDrawList](https://github.com/acoliver/real-disunity/blob/7922614d64e2fc91477ba1a9d3a69b1292a8def7/docs/immediate-ui.md), UiOverlay::from_presentation and RetainedUpdate::Ui. | Avoid duplicate drawing of controls. Reuse overlays until dirty. Profile image snapshot copies while dragging. |
| Reading | Reuse FontBook, TextRun, TextSpan, LineMetrics and measured UTF-8 source ranges. Let the engine wrap, clip and scroll. Map the current visible range to document anchors. | Preserve accents and source offsets across reflow. Test unsupported characters before submitting a run. |
| Accessible actions | Build UiSemantics and publish through set_accessibility. Route RetainedEvent::Accessibility through the router. Use the same commands for touch, keyboard and spoken actions. | On-device TalkBack and desktop screen reader tests. A populated tree alone is insufficient. |
| Asynchronous work | Host timers for brief UI deadlines. Use WorkQueue for bounded CPU tasks, drain on WorkReady and cancel obsolete tickets. Persist longer work independently. | No network request, model load, bulk indexing or blocking SQL on a frame callback. Verify host wakeup from idle. |

The [facade](https://github.com/acoliver/real-disunity/blob/7922614d64e2fc91477ba1a9d3a69b1292a8def7/crates/worldrunner/src/lib.rs) is the integration contract. Engine internals linked here identify owners for proposals. Recheck upstream before upgrading. A feature visible on engine main may be absent at the pin.

### One swipe, one durable decision

1. The retained host reports pointer motion, cancellation, keyboard or accessibility input. Route through RD first. The deck owns direction thresholds only while the card has the gesture. The reader gives the scroll view priority. Never route a table drag into a deck decision.
2. Resolve a command against the displayed occurrence ID and its view generation. Ignore repeats, cancelled pointers and stale releases after rotation. A second device must not change which work a swipe targets.
3. Show immediate motion. The store commits the event UUID, projection and pending outbox entry in one transaction. On failure restore the card and make retry explicit. A retry reuses its UUID. No silent advance on disk-full.
4. Right opens the cached section. An optional follow-up creates a separate job. Up pins the entire summary and left dismisses only this appearance. Neither implies completion. Undo compensates the event by ID.
5. Apply committed state to the retained UI. Coalesce anchor checkpoints during reading and flush on navigation and pause. A work completion may populate cache after navigation but cannot replace another card or move the reader.

### Document model

Parse Markdown into ordered blocks with stable section anchors, UTF-8 ranges, evidence references and typed payloads for prose, headings, lists, tables, equations and source links. Store original bytes for export. Skullfeed decides row content, formula meaning, which blocks to materialize and which paragraph to resume. RD owns text layout, glyph positions, hit testing, clipping, selection mechanics and scroll behavior. Use a bounded set of visible blocks and overscan. Preserve focus and selection when recycling nodes. Never persist an engine object handle. Resume by occurrence, revision, section, block and relative source position. On changed text fall back to a matching heading with an explanatory notice.

Keep formulas as original text plus a human-readable explanation. A table uses engine layout and horizontal scrolling. Preserve original Unicode even when it cannot render. Show a precise unsupported-block message and allow original export. A missing glyph is a release test failure for the target corpus. No silent transliteration or rasterized paragraphs.

## Services and data flow

One SQLite database per installation. Use [the event and revision contract](design.md#local-storage-and-synchronization) for both standalone and paired mode. Pairing is optional. On first pairing upload existing events by UUID and reconcile editions by content hash and stable work identity before applying the server snapshot. Never replace a populated phone with a blank server. Store the cursor only after durable application. Support disconnect and continued local use. Keep personal catalogs, credentials, generated material and raw research outside Git.

| Capability | No configuration | Optional configuration | When unavailable |
|---|---|---|---|
| Read | Bundled sample or local import | Synced inbox | Show cached work and pending changes |
| Retrieve | Exa hosted MCP without a key after network opt-in | Personal Exa key or alternative provider | Local search, cached evidence, retry later |
| Generate | No installed model required | User-selected phone model or compatible endpoint | Authored card and preselected More section |
| Sync | Local SQLite | Paired home service | Durable outbox |
| Prepare editions | Explicit import | One selected producer per feed, phone or host | Resume a checkpointed draft |

### Search and evidence

Define application-level operations SearchProvider.search(query, limit, cancellation) and fetch(url, budget, cancellation). Return ranked candidates, canonical URL, retrieval time, source type, evidence snippets and provider attribution. Represent throttling, offline state, unsupported capability and empty results separately. Never assume the presence of an API key implies a particular quota.

- Discover tools on [Exa hosted MCP](https://exa.ai/mcp) at https://mcp.exa.ai/mcp. Use web_search_exa and web_fetch_exa when advertised. Anonymous access is best effort. Respect retry delays, bound attempts and daily budgets, deduplicate requests, then offer a user key. Do not rotate identities or switch to paid calls without consent.
- Keep authenticated REST and MCP transports interchangeable behind the same interface. Allow Open Library for books, Crossref for identifiers and arXiv for paper discovery. A metadata record establishes identity, never an argument or experimental result. Opening Android search is a user action only.
- Keep credentials in the device credential store or the configured host. Do not sync secrets. Send a focused query, never the whole reading history. Distinguish local inference from network retrieval in settings. Respect provider terms, retention and source rights. Retain permitted excerpts, attribution and hashes, not arbitrary full pages.
- Rust selects candidates, resolves aliases and language constraints, checks against coverage, gathers evidence, and verifies required fields and arithmetic. A model proposes structured claims and prose. Resolve every cited passage, assess support and flag conflicting evidence. Reject unsupported facts, invented references and spoiler leaks. Insufficient material leaves a draft. Only publish a complete validated edition atomically.

### Model selection and scheduling

Expose InferenceProvider.capabilities, generate(request, evidence, limits, cancellation) and unload. Capabilities include context, output budget, language, structured output and streaming. Record model ID, quantization, runtime version, prompt version, evidence hashes and document revision. Use those fields in the cache key. Split work into source extraction, consolidation, card writing and verification. Require evidence IDs per factual paragraph. Check numbers independently. Use the same prompts and evidence to compare providers.

| Trial | Intended role |
|---|---|
| LFM2.5-350M | Optional ranking and extraction baseline |
| Qwen3.5-0.8B, LFM2.5-1.2B Instruct, Qwen3.5-2B | First small-model comparison for grounded summaries and search queries |
| Qwen3.5-4B via GGUF and Gemma 4 E2B/E4B via LiteRT-LM | Quality and memory comparison if device headroom allows |
| Existing self-hosted Qwen4-35B-A3B via OpenAI-compatible endpoint | Optional full editions, difficult papers, contradictions and follow-ups |

No default winner or speed promise. Install at most the chosen weights on demand. Check model license, expected size, digest, available storage, runtime and sustained memory first. Keep downloads resumable. A phone model handles only tasks it passes. If the user permits remote work, route failed tasks with the minimum relevant evidence. Otherwise retain a pending request. Never ship an endpoint credential. Expert pruning and distillation are separate research experiments. The active parameter count of a mixture of experts does not describe its resident weight budget.

Persist job ID, task, owner, revision, attempt, deadline, cursor and output hash. Prefer one generation at a time, yielding to interactive work. On Android schedule deferred work through platform background scheduling with charging, network and battery constraints. Treat timing as opportunistic. Checkpoint at source and section boundaries. Pause on heat, memory pressure or cancellation. RD's frame loop is not a background daemon. A fixed publication cadence belongs on an always-on producer. Keep the existing external producer independent. Do not assume its attachments are remotely accessible.

## Failure boundaries

A missing engine capability blocks its affected release test. A failed model blocks the draft only. A failed host leaves the local reader usable. A failed import preserves the last good revision. A stale response cannot silently overwrite corrected source material. Record failures with opaque IDs and timings, without prompt contents, tokens or personal titles in shared logs.
